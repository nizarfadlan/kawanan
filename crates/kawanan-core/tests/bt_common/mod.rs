#![allow(dead_code)]
//! Helpers shared by the backtest integration tests.
use kawanan_core::bars::Bars;
use kawanan_core::dsl::strategy::Strategy;
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde_json::Value;

pub const DAY_MS: i64 = 86_400_000;

pub fn st(v: Value) -> Strategy {
    Strategy::from_value(&v).unwrap_or_else(|e| panic!("bad strategy {v}: {e}"))
}

pub fn rule(entry_long: &str) -> Strategy {
    st(serde_json::json!({ "entry_long": entry_long }))
}

pub fn bars_from(
    symbol: &str,
    close: &[f64],
    opens: Option<&[f64]>,
    highs: Option<&[f64]>,
    lows: Option<&[f64]>,
    volume: Option<&[f64]>,
) -> Bars {
    let n = close.len();
    let o: Vec<f64> = opens.map_or_else(|| close.to_vec(), <[f64]>::to_vec);
    let h: Vec<f64> = highs.map_or_else(
        || (0..n).map(|i| o[i].max(close[i])).collect(),
        <[f64]>::to_vec,
    );
    let l: Vec<f64> = lows.map_or_else(
        || (0..n).map(|i| o[i].min(close[i])).collect(),
        <[f64]>::to_vec,
    );
    Bars {
        symbol: symbol.into(),
        interval: "1d".into(),
        ts: (0..n as i64).map(|i| i * DAY_MS).collect(),
        open: o,
        high: h,
        low: l,
        close: close.to_vec(),
        volume: volume.map_or_else(|| vec![1.0; n], <[f64]>::to_vec),
        source: "test".into(),
    }
}

pub fn toy(close: &[f64]) -> Bars {
    bars_from("TOY", close, None, None, None, None)
}

/// Standard normal draws (Box-Muller) from a seeded ChaCha8 stream.
pub fn normals(seed: u64, n: usize, mean: f64, sd: f64) -> Vec<f64> {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    (0..n)
        .map(|_| {
            let (u1, u2): (f64, f64) = (1.0 - rng.random::<f64>(), rng.random::<f64>());
            mean + sd * (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
        })
        .collect()
}

pub fn approx(a: f64, b: f64, rel: f64) -> bool {
    (a - b).abs() <= rel * a.abs().max(b.abs()).max(1e-300) + 1e-15
}

#[track_caller]
pub fn assert_close(a: f64, b: f64, rel: f64) {
    assert!(approx(a, b, rel), "{a} !~ {b} (rel {rel})");
}

#[track_caller]
pub fn assert_all_close(a: &[f64], b: &[f64], rel: f64) {
    assert_eq!(a.len(), b.len(), "length mismatch");
    for (x, y) in a.iter().zip(b) {
        assert_close(*x, *y, rel);
    }
}
