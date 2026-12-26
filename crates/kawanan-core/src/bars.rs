//! Columnar OHLCV container.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Bars {
    pub symbol: String,
    pub interval: String,
    /// Epoch milliseconds (UTC).
    pub ts: Vec<i64>,
    pub open: Vec<f64>,
    pub high: Vec<f64>,
    pub low: Vec<f64>,
    pub close: Vec<f64>,
    pub volume: Vec<f64>,
    pub source: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Row {
    pub ts: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

impl Bars {
    pub fn len(&self) -> usize {
        self.ts.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ts.is_empty()
    }

    pub fn slice(&self, start: usize, stop: Option<usize>) -> Bars {
        let n = self.len();
        let stop = stop.unwrap_or(n).min(n);
        let start = start.min(stop);
        Bars {
            symbol: self.symbol.clone(),
            interval: self.interval.clone(),
            ts: self.ts[start..stop].to_vec(),
            open: self.open[start..stop].to_vec(),
            high: self.high[start..stop].to_vec(),
            low: self.low[start..stop].to_vec(),
            close: self.close[start..stop].to_vec(),
            volume: self.volume[start..stop].to_vec(),
            source: self.source.clone(),
        }
    }

    pub fn tail(&self, n: usize) -> Bars {
        self.slice(self.len().saturating_sub(n), None)
    }

    pub fn start_date(&self) -> String {
        self.ts.first().map(|t| date_of(*t)).unwrap_or_default()
    }
    pub fn end_date(&self) -> String {
        self.ts.last().map(|t| date_of(*t)).unwrap_or_default()
    }

    /// Sort, de-duplicate (keep last), drop non-positive/NaN closes, repair high/low.
    pub fn from_rows(symbol: &str, interval: &str, source: &str, mut rows: Vec<Row>) -> Bars {
        rows.retain(|r| r.close.is_finite() && r.close > 0.0);
        // stable sort keeps input order among equal ts, so "keep last" works
        rows.sort_by_key(|r| r.ts);
        let mut out: Vec<Row> = Vec::with_capacity(rows.len());
        for r in rows {
            match out.last_mut() {
                Some(l) if l.ts == r.ts => *l = r,
                _ => out.push(r),
            }
        }
        let mut b = Bars {
            symbol: symbol.into(),
            interval: interval.into(),
            source: source.into(),
            ..Default::default()
        };
        for r in out {
            let open = if r.open.is_nan() { r.close } else { r.open };
            let vol = if r.volume.is_nan() { 0.0 } else { r.volume };
            let high = open.max(r.high).max(r.close);
            let low = open.min(r.low).min(r.close);
            b.ts.push(r.ts);
            b.open.push(open);
            b.high.push(high);
            b.low.push(low);
            b.close.push(r.close);
            b.volume.push(vol);
        }
        b
    }

    pub fn validate(&self) -> Result<(), String> {
        let n = self.len();
        for (name, c) in [
            ("open", &self.open),
            ("high", &self.high),
            ("low", &self.low),
            ("close", &self.close),
            ("volume", &self.volume),
        ] {
            if c.len() != n {
                return Err(format!("Bars column {name:?} has wrong length"));
            }
        }
        Ok(())
    }
}

fn date_of(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}
