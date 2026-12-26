//! Yahoo Finance chart API (IDX `.JK`, stocks, FX). OHLC are split/dividend adjusted via `adjclose`
//! (`auto_adjust=True` in the Python `yfinance` call).
use anyhow::{Result, anyhow, bail};
use kawanan_core::bars::{Bars, Row};
use serde_json::Value;

use super::binance::date_ms;

pub const BASE_URL: &str = "https://query1.finance.yahoo.com";

fn yahoo_interval(interval: &str) -> &str {
    match interval {
        "1w" => "1wk",
        other => other,
    }
}

pub fn parse_chart(body: &Value, symbol: &str, interval: &str) -> Result<Bars> {
    let chart = &body["chart"];
    if let Some(err) = chart.get("error").filter(|e| !e.is_null()) {
        bail!(
            "Yahoo error for {symbol}: {}",
            err["description"].as_str().unwrap_or("unknown")
        );
    }
    let result = chart["result"]
        .get(0)
        .ok_or_else(|| anyhow!("Yahoo returned no data for {symbol}"))?;
    let ts = result["timestamp"]
        .as_array()
        .ok_or_else(|| anyhow!("Yahoo returned no data for {symbol}"))?;
    let quote = &result["indicators"]["quote"][0];
    let adj = result["indicators"]["adjclose"][0]["adjclose"].as_array();
    let col = |name: &str, i: usize| {
        quote[name]
            .get(i)
            .and_then(Value::as_f64)
            .unwrap_or(f64::NAN)
    };
    let rows: Vec<Row> = ts
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let close = col("close", i);
            let factor = adj
                .and_then(|a| a.get(i))
                .and_then(Value::as_f64)
                .map_or(1.0, |a| a / close);
            let factor = if factor.is_finite() { factor } else { 1.0 };
            Some(Row {
                ts: t.as_i64()? * 1000,
                open: col("open", i) * factor,
                high: col("high", i) * factor,
                low: col("low", i) * factor,
                close: close * factor,
                volume: col("volume", i),
            })
        })
        .collect();
    let bars = Bars::from_rows(symbol, interval, "yahoo", rows);
    if bars.is_empty() {
        bail!("Yahoo returned no data for {symbol}");
    }
    Ok(bars)
}

pub async fn load_yahoo(
    http: &reqwest::Client,
    base: &str,
    symbol: &str,
    interval: &str,
    start: Option<&str>,
    end: Option<&str>,
    now_ms: i64,
) -> Result<Bars> {
    let p1 = date_ms(start)?.map_or(0, |m| m / 1000);
    let p2 = date_ms(end)?.unwrap_or(now_ms) / 1000;
    let resp = http
        .get(format!(
            "{base}/v8/finance/chart/{symbol}?{}",
            super::query_string(&[
                ("period1", p1.to_string()),
                ("period2", p2.to_string()),
                ("interval", yahoo_interval(interval).to_string()),
                ("includeAdjustedClose", "true".into())
            ])
        ))
        .send()
        .await?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| anyhow!("Yahoo HTTP {status} for {symbol}: {e}"))?;
    parse_chart(&body, symbol, interval)
}
