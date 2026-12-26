//! Deterministic synthetic market generator (port of `data/synthetic.py`): regime-switching
//! prices with fat tails plus PLANTED EDGES (calendar drift, overreaction rebound, range
//! mean reversion). Not real data; values differ from numpy's but the structure is the same.
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::bars::Bars;

const MS_PER_DAY: i64 = 86_400_000;
pub const DEFAULT_START_MS: i64 = 1_420_070_400_000;

fn interval_ms(iv: &str) -> i64 {
    match iv {
        "1m" => 60_000,
        "5m" => 300_000,
        "15m" => 900_000,
        "30m" => 1_800_000,
        "1h" => 3_600_000,
        "4h" => 14_400_000,
        "1w" => 7 * MS_PER_DAY,
        _ => MS_PER_DAY,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Planted {
    pub calendar_effect: String,
    pub calendar_drift_bps: f64,
    pub overreaction_rebound: String,
    pub range_regime_mean_reversion: bool,
}

#[derive(Debug, Clone)]
pub struct Synthetic {
    pub bars: Bars,
    /// 0 bull, 1 bear, 2 range, 3 shock
    pub regimes: Vec<u8>,
    pub planted: Planted,
}

fn seed_for(symbol: &str, seed: Option<i64>) -> u64 {
    let d = Sha256::digest(symbol.as_bytes());
    let h = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) as u64;
    match seed {
        None => h,
        Some(s) => (h ^ s as u64) & 0xFFFF_FFFF,
    }
}

struct Rand(ChaCha8Rng);

impl Rand {
    fn u(&mut self) -> f64 {
        self.0.random::<f64>()
    }
    fn normal(&mut self) -> f64 {
        let u1 = 1.0 - self.u(); // (0,1]
        (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * self.u()).cos()
    }
    /// Student-t with 4 dof (chi2(4) = -2 ln(u1 u2)).
    fn t4(&mut self) -> f64 {
        let chi = -2.0 * ((1.0 - self.u()) * (1.0 - self.u())).ln();
        self.normal() / (chi / 4.0).sqrt()
    }
}

fn is_weekend(day: i64) -> bool {
    (day + 3).rem_euclid(7) >= 5
}

fn business_days(start_ms: i64, n: usize) -> Vec<i64> {
    let mut d = start_ms.div_euclid(MS_PER_DAY);
    while is_weekend(d) {
        d += 1;
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(d * MS_PER_DAY);
        d += 1;
        while is_weekend(d) {
            d += 1;
        }
    }
    out
}

pub fn generate_bars(symbol: &str, n: usize, interval: &str, seed: Option<i64>) -> Bars {
    generate(symbol, n, interval, seed, DEFAULT_START_MS).bars
}

pub fn generate(
    symbol: &str,
    n: usize,
    interval: &str,
    seed: Option<i64>,
    start_ms: i64,
) -> Synthetic {
    let mut rng = Rand(ChaCha8Rng::seed_from_u64(seed_for(symbol, seed)));
    let step = interval_ms(interval);
    let day_frac = step as f64 / MS_PER_DAY as f64;
    let scale = day_frac.sqrt();

    let mu = [0.0012, -0.0010, 0.0, -0.002].map(|m| m * day_frac);
    let sig = [0.011, 0.016, 0.009, 0.035].map(|s| s * scale);
    let phi = [0.10, 0.08, -0.25, 0.0];
    let trans = [
        [0.985, 0.004, 0.009, 0.002],
        [0.006, 0.978, 0.012, 0.004],
        [0.008, 0.006, 0.983, 0.003],
        [0.10, 0.25, 0.15, 0.50],
    ];
    let ts: Vec<i64> = if step == MS_PER_DAY {
        business_days(start_ms, n)
    } else {
        (0..n as i64).map(|i| start_ms + step * i).collect()
    };
    let (bucket, edge_bucket, edge_label): (Vec<i64>, i64, String) = if step >= MS_PER_DAY {
        let eb = rng.0.random_range(0..5) as i64;
        let names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        (
            ts.iter()
                .map(|t| (t.div_euclid(MS_PER_DAY) + 3).rem_euclid(7))
                .collect(),
            eb,
            format!("dow={}", names[eb as usize]),
        )
    } else {
        let eb = rng.0.random_range(0..24) as i64;
        (
            ts.iter()
                .map(|t| t.div_euclid(3_600_000).rem_euclid(24))
                .collect(),
            eb,
            format!("hour={eb:02}"),
        )
    };
    let mag = 0.0030 + (0.0040 - 0.0030) * rng.u();
    let sign = if rng.u() < 0.75 { 1.0 } else { -1.0 };
    let edge_size = mag * scale * sign;
    let calendar: Vec<f64> = bucket
        .iter()
        .map(|b| if *b == edge_bucket { edge_size } else { 0.0 })
        .collect();

    let mut regime = vec![0u8; n];
    let mut r = vec![0.0; n];
    let mut logp = vec![0.0; n];
    if n > 0 {
        logp[0] = (50.0 + 150.0 * rng.u()).ln();
    }
    let mut anchor = logp.first().copied().unwrap_or(0.0);
    let mut state = 0usize;
    let (mut rebound_left, mut rebound_amt) = (0, 0.0);
    let shocks: Vec<f64> = (0..n).map(|_| rng.t4() / 2f64.sqrt()).collect();
    let u: Vec<f64> = (0..n).map(|_| rng.u()).collect();
    for t in 1..n {
        let mut cum = 0.0;
        let mut next = 3;
        for (j, p) in trans[state].iter().enumerate() {
            cum += p;
            if cum >= u[t] {
                next = j;
                break;
            }
        }
        state = next;
        regime[t] = state as u8;
        let mut rt = mu[state] + phi[state] * r[t - 1] + sig[state] * shocks[t] + calendar[t];
        if rebound_left > 0 {
            rt += rebound_amt;
            rebound_left -= 1;
        }
        if shocks[t] < -1.8 && state != 3 {
            rebound_left = 3;
            rebound_amt = 0.30 * sig[state] * -shocks[t];
        }
        if state == 2 {
            rt += -0.08 * (logp[t - 1] - anchor);
        } else {
            anchor = 0.97 * anchor + 0.03 * logp[t - 1];
        }
        r[t] = rt;
        logp[t] = logp[t - 1] + rt;
    }
    let close: Vec<f64> = logp.iter().map(|l| l.exp()).collect();
    let gap: Vec<f64> = (0..n)
        .map(|i| rng.normal() * 0.25 * sig[regime[i] as usize])
        .collect();
    let mut open = vec![0.0; n];
    for i in 0..n {
        open[i] = if i == 0 {
            close[0]
        } else {
            close[i - 1] * gap[i].exp()
        };
    }
    let w0: Vec<f64> = (0..n)
        .map(|i| (rng.normal() * 0.6).abs() * sig[regime[i] as usize])
        .collect();
    let w1: Vec<f64> = (0..n)
        .map(|i| (rng.normal() * 0.6).abs() * sig[regime[i] as usize])
        .collect();
    let high: Vec<f64> = (0..n)
        .map(|i| open[i].max(close[i]) * w0[i].exp())
        .collect();
    let low: Vec<f64> = (0..n)
        .map(|i| open[i].min(close[i]) * (-w1[i]).exp())
        .collect();
    let volume: Vec<f64> = (0..n)
        .map(|i| (13.0 + 0.3 * rng.normal() + 20.0 * r[i].abs()).exp())
        .collect();

    let planted = Planted {
        calendar_effect: edge_label,
        calendar_drift_bps: (edge_size * 1e4 * 10.0).round() / 10.0,
        overreaction_rebound: "after >1.8 sigma down bar, +3 bar recovery".into(),
        range_regime_mean_reversion: true,
    };
    let bars = Bars {
        symbol: symbol.into(),
        interval: interval.into(),
        ts,
        open,
        high,
        low,
        close,
        volume,
        source: "synthetic".into(),
    };
    Synthetic {
        bars,
        regimes: regime,
        planted,
    }
}
