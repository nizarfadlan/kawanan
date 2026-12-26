//! Training-only Kelly fits and causal close-time volatility targets.
use super::num::{mean, var};
use super::types::{BtError, Result};
use crate::dsl::indicators::rolling_std;

fn exposure_limit(max_exposure: f64) -> Result<()> {
    if !max_exposure.is_finite() || !(0.0 < max_exposure && max_exposure <= 1.0) {
        return Err(BtError::value("max_exposure must be in (0, 1]"));
    }
    Ok(())
}

/// Fit once on retained training net unit returns; reuse the scalar unchanged out of sample.
pub fn fit_kelly(returns: &[f64], fraction: f64, max_exposure: f64) -> Result<f64> {
    exposure_limit(max_exposure)?;
    if !fraction.is_finite() || !(0.0 < fraction && fraction <= 1.0) {
        return Err(BtError::value("fraction must be in (0, 1]"));
    }
    let valid: Vec<f64> = returns.iter().copied().filter(|x| x.is_finite()).collect();
    if valid.len() < 2 {
        return Ok(0.0);
    }
    let m = mean(&valid);
    let v = var(&valid, 1);
    if !m.is_finite() || !v.is_finite() || m <= 0.0 || v <= 1e-12 {
        return Ok(0.0);
    }
    Ok((fraction * m / v).clamp(0.0, max_exposure))
}

/// Size at close t using only its last `lookback` completed close-to-close returns.
/// The result is a decision series: `sizes[t]` is executed at open t+1, not at close t.
pub fn volatility_sizes(
    close: &[f64],
    lookback: usize,
    target_annual_vol: f64,
    periods_per_year: f64,
    max_exposure: f64,
) -> Result<Vec<f64>> {
    exposure_limit(max_exposure)?;
    if lookback < 2 {
        return Err(BtError::value("lookback must be an integer of at least 2"));
    }
    if !target_annual_vol.is_finite() || target_annual_vol <= 0.0 {
        return Err(BtError::value(
            "target_annual_vol must be positive and finite",
        ));
    }
    if !periods_per_year.is_finite() || periods_per_year <= 0.0 {
        return Err(BtError::value(
            "periods_per_year must be positive and finite",
        ));
    }
    if close.iter().any(|p| !p.is_finite() || *p <= 0.0) {
        return Err(BtError::value(
            "close prices must be positive, finite and one-dimensional",
        ));
    }
    let n = close.len();
    let mut sizes = vec![0.0; n];
    if n <= lookback {
        return Ok(sizes);
    }
    let mut returns = vec![f64::NAN; n];
    for t in 1..n {
        returns[t] = close[t] / close[t - 1] - 1.0;
    }
    let deviation = rolling_std(&returns, lookback);
    let scale = target_annual_vol / periods_per_year.sqrt();
    for t in 0..n {
        let d = deviation[t];
        if d.is_finite() && d > 1e-12 {
            sizes[t] = (scale / d).min(max_exposure);
        }
    }
    Ok(sizes)
}
