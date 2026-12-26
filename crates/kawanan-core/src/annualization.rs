//! Annualisation factor per bar interval (port of `config.py::infer_periods_per_year`).
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Market {
    Crypto,
    Idx,
    #[default]
    Generic,
}

impl Market {
    /// (trading days per year, trading hours per day)
    fn calendar(self) -> (f64, f64) {
        match self {
            Market::Crypto => (365.0, 24.0),
            Market::Idx => (242.0, 16.0 / 3.0), // 5h20m session
            Market::Generic => (252.0, 6.5),
        }
    }
}

pub fn infer_periods_per_year(interval: &str, market: Market) -> f64 {
    let iv = interval.trim();
    if iv.to_lowercase().ends_with("mo") {
        return 12.0;
    }
    let Some(unit) = iv.chars().last() else {
        return 252.0;
    };
    let head = &iv[..iv.len() - unit.len_utf8()];
    let n: f64 = if head.is_empty() {
        1.0
    } else {
        head.parse().unwrap_or(1.0)
    };
    let (days, hours) = market.calendar();
    match unit {
        'd' | 'D' => days / n,
        'w' | 'W' => 52.0 / n,
        'h' | 'H' => days * hours / n,
        'M' => 12.0,
        'm' => days * hours * 60.0 / n,
        _ => 252.0,
    }
}
