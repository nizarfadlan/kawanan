//! IDX bars through the user's Stockbit session (`idx` crate, `ihsg-cli`). Stockbit picks the bar
//! size from the requested window, so only daily bars are supported here.
use anyhow::{Result, bail};
use chrono::{NaiveDate, Utc};
use idx::model::{Interval, Period, Symbol};
use idx::providers::Provider;
use idx::providers::stockbit::Stockbit;
use kawanan_core::bars::{Bars, Row};

fn period_for(start: Option<NaiveDate>, today: NaiveDate) -> Period {
    let Some(s) = start else { return Period::Max };
    let days = (today - s).num_days();
    [
        (31, Period::M1),
        (93, Period::M3),
        (186, Period::M6),
        (366, Period::Y1),
        (731, Period::Y2),
        (1827, Period::Y5),
        (3653, Period::Y10),
    ]
    .into_iter()
    .find(|(max, _)| days <= *max)
    .map_or(Period::Max, |(_, p)| p)
}

pub async fn load_stockbit(
    provider: &Stockbit,
    symbol: &str,
    interval: &str,
    start: Option<&str>,
) -> Result<Bars> {
    if interval != "1d" {
        bail!("stockbit data supports only interval '1d'");
    }
    let start = super::binance::date_ms(start)?
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|d| d.date_naive());
    let sym = Symbol::parse(symbol).map_err(|e| anyhow::anyhow!("{e}"))?;
    let history = provider
        .history(
            &sym,
            period_for(start, Utc::now().date_naive()),
            Interval::Day1,
        )
        .await
        .map_err(|e| anyhow::anyhow!("stockbit history for {symbol}: {e}"))?;
    let rows = history
        .data
        .candles
        .iter()
        .map(|c| Row {
            ts: c.time.timestamp_millis(),
            open: c.open,
            high: c.high,
            low: c.low,
            close: c.close,
            volume: c.volume as f64,
        })
        .collect();
    let bars = Bars::from_rows(symbol, interval, "stockbit", rows);
    if bars.is_empty() {
        bail!("Stockbit returned no data for {symbol}");
    }
    Ok(bars)
}
