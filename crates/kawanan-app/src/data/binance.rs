//! Public Binance spot klines (no API key) and the Binance-shaped Ajaib klines endpoint.
//! Both paginate by `startTime`, exactly as `load_binance` in `data/sources.py`.
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, NaiveDate, NaiveDateTime};
use kawanan_core::bars::{Bars, Row};
use serde_json::Value;

use super::AjaibCreds;

pub const BINANCE_ENDPOINTS: [&str; 2] =
    ["https://api.binance.com", "https://data-api.binance.vision"];
const PAGE: usize = 1000;

/// `YYYY-MM-DD` or an ISO datetime (naive = UTC) -> epoch ms.
pub fn date_ms(s: Option<&str>) -> Result<Option<i64>> {
    let Some(s) = s.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if let Ok(d) = DateTime::parse_from_rfc3339(s) {
        return Ok(Some(d.timestamp_millis()));
    }
    if let Ok(d) = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S")
        .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S"))
    {
        return Ok(Some(d.and_utc().timestamp_millis()));
    }
    let d = NaiveDate::parse_from_str(s, "%Y-%m-%d").map_err(|_| anyhow!("invalid date {s:?}"))?;
    Ok(Some(
        d.and_hms_opt(0, 0, 0)
            .expect("midnight")
            .and_utc()
            .timestamp_millis(),
    ))
}

fn num(v: &Value) -> f64 {
    v.as_str()
        .and_then(|s| s.parse().ok())
        .or_else(|| v.as_f64())
        .unwrap_or(f64::NAN)
}

/// Rows of `[open_time, o, h, l, c, v, close_time, ...]`; keeps `close_time` for completeness filtering.
fn parse_klines(rows: &[Value]) -> Result<Vec<(Row, i64)>> {
    rows.iter()
        .map(|r| {
            let a = r
                .as_array()
                .filter(|a| a.len() >= 7)
                .ok_or_else(|| anyhow!("unexpected kline row {r}"))?;
            let row = Row {
                ts: a[0]
                    .as_i64()
                    .ok_or_else(|| anyhow!("kline open time is not an integer"))?,
                open: num(&a[1]),
                high: num(&a[2]),
                low: num(&a[3]),
                close: num(&a[4]),
                volume: num(&a[5]),
            };
            Ok((row, a[6].as_i64().unwrap_or(i64::MAX)))
        })
        .collect()
}

/// One page request; `Ok(rows)` or the error text of the last failed attempt.
type Fetch<'a> = dyn Fn(i64) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Vec<Value>>> + Send + 'a>>
    + Send
    + Sync
    + 'a;

async fn paginate(
    fetch: &Fetch<'_>,
    start_ms: i64,
    max_bars: usize,
    now_ms: i64,
    what: &str,
) -> Result<Vec<Row>> {
    let (mut cursor, mut fetched) = (start_ms, 0usize);
    let mut out: Vec<(Row, i64)> = vec![];
    while fetched < max_bars {
        let rows = fetch(cursor).await?;
        if rows.is_empty() {
            break;
        }
        let parsed = parse_klines(&rows)?;
        fetched += parsed.len();
        cursor = parsed.last().expect("non-empty").0.ts + 1;
        let short = parsed.len() < PAGE;
        out.extend(parsed);
        if short {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if out.is_empty() {
        bail!("{what} returned no data");
    }
    // drop the still-forming candle
    Ok(out
        .into_iter()
        .filter(|(_, close_time)| *close_time < now_ms)
        .map(|(r, _)| r)
        .collect())
}

#[derive(Clone, Copy)]
pub struct KlineQuery<'a> {
    pub symbol: &'a str,
    pub interval: &'a str,
    pub start: Option<&'a str>,
    pub end: Option<&'a str>,
    pub max_bars: usize,
    /// bars closing at or after this instant are still forming and dropped
    pub now_ms: i64,
}

/// Symbol: `BTCUSDT` or `BTC/USDT`. `bases` are tried in order (the first that answers sticks).
pub async fn load_binance(
    http: &reqwest::Client,
    bases: &[&str],
    q: &KlineQuery<'_>,
) -> Result<Bars> {
    let KlineQuery {
        symbol,
        interval,
        start,
        end,
        max_bars,
        now_ms,
    } = *q;
    let pair = symbol.replace(['/', '-'], "").to_uppercase();
    let start_ms = date_ms(start)?.unwrap_or(1_500_000_000_000);
    let end_ms = date_ms(end)?;
    let chosen = parking_lot::Mutex::new(None::<usize>);
    let fetch = |cursor: i64| -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<Value>>> + Send + '_>,
    > {
        let (pair, chosen) = (&pair, &chosen);
        Box::pin(async move {
            let mut query = vec![
                ("symbol", pair.clone()),
                ("interval", interval.to_string()),
                ("startTime", cursor.to_string()),
                ("limit", PAGE.to_string()),
            ];
            if let Some(e) = end_ms {
                query.push(("endTime", e.to_string()));
            }
            let order: Vec<usize> = match *chosen.lock() {
                Some(i) => vec![i],
                None => (0..bases.len()).collect(),
            };
            let mut last = anyhow!("no endpoint configured");
            for i in order {
                let attempt = async {
                    let resp = http
                        .get(format!(
                            "{}/api/v3/klines?{}",
                            bases[i],
                            super::query_string(&query)
                        ))
                        .send()
                        .await?
                        .error_for_status()?;
                    Ok::<Vec<Value>, anyhow::Error>(resp.json().await?)
                };
                match attempt.await {
                    Ok(rows) => {
                        *chosen.lock() = Some(i);
                        return Ok(rows);
                    }
                    Err(e) => last = e,
                }
            }
            Err(anyhow!("Binance request failed for {pair}: {last}"))
        })
    };
    let rows = paginate(
        &fetch,
        start_ms,
        max_bars,
        now_ms,
        &format!("Binance {pair} {interval}"),
    )
    .await?;
    Ok(Bars::from_rows(symbol, interval, "binance", rows))
}

/// Ajaib Coin Exchange klines (signed GET). Symbols look like `BTC_USDT`.
pub async fn load_ajaib(
    http: &reqwest::Client,
    base: &str,
    creds: Option<&AjaibCreds>,
    q: &KlineQuery<'_>,
) -> Result<Bars> {
    let KlineQuery {
        symbol,
        interval,
        start,
        end,
        max_bars,
        now_ms,
    } = *q;
    if !["1m", "15m", "1h", "4h", "1d", "1w"].contains(&interval) {
        bail!("ajaib supports intervals 1m,15m,1h,4h,1d,1w");
    }
    let creds =
        creds.ok_or_else(|| anyhow!("ajaib market data needs the user's Ajaib credentials"))?;
    let key = crate::exec::ajaib::parse_key(&creds.private_key_pem)?;
    let pair = symbol.to_uppercase();
    let start_ms = date_ms(start)?.unwrap_or(1_500_000_000_000);
    let end_ms = date_ms(end)?;
    let fetch = |cursor: i64| -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Vec<Value>>> + Send + '_>,
    > {
        let (pair, key) = (&pair, &key);
        Box::pin(async move {
            let mut params = vec![
                ("symbol", pair.clone()),
                ("interval", interval.to_string()),
                ("startTime", cursor.to_string()),
                ("limit", PAGE.to_string()),
                (
                    "timestamp",
                    chrono::Utc::now().timestamp_millis().to_string(),
                ),
                ("recvWindow", "5000".to_string()),
            ];
            if let Some(e) = end_ms {
                params.push(("endTime", e.to_string()));
            }
            let query = crate::exec::ajaib::signed_query(key, &params);
            let resp = http
                .get(format!("{base}/v1/klines?{query}"))
                .header("X-MBX-APIKEY", &creds.api_key)
                .send()
                .await?
                .error_for_status()
                .map_err(|e| anyhow!("Ajaib request failed for {pair}: {e}"))?;
            Ok(resp.json().await?)
        })
    };
    let rows = paginate(
        &fetch,
        start_ms,
        max_bars,
        now_ms,
        &format!("Ajaib {pair} {interval}"),
    )
    .await?;
    Ok(Bars::from_rows(symbol, interval, "ajaib", rows))
}
