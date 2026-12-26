//! Causal technical indicators (port of `dsl/indicators.py`). NaN marks warm-up; operation order
//! matches the Python/numba code so results agree to rounding.
const NAN: f64 = f64::NAN;

pub fn rolling_mean(x: &[f64], n: usize) -> Vec<f64> {
    let m = x.len();
    let mut out = vec![NAN; m];
    let (mut s, mut bad) = (0.0, 0i64);
    for i in 0..m {
        let v = x[i];
        if v.is_nan() {
            bad += 1;
        } else {
            s += v;
        }
        if i >= n {
            let o = x[i - n];
            if o.is_nan() {
                bad -= 1;
            } else {
                s -= o;
            }
        }
        if i + 1 >= n && bad == 0 {
            out[i] = s / n as f64;
        }
    }
    out
}

pub fn rolling_std(x: &[f64], n: usize) -> Vec<f64> {
    let m = x.len();
    let mut out = vec![NAN; m];
    if n < 2 {
        return out;
    }
    for i in (n - 1)..m {
        let w = &x[i + 1 - n..=i];
        if w.iter().any(|v| v.is_nan()) {
            continue;
        }
        let mut s = 0.0;
        for v in w {
            s += v;
        }
        let mu = s / n as f64;
        let mut ss = 0.0;
        for v in w {
            let d = v - mu;
            ss += d * d;
        }
        out[i] = (ss / (n - 1) as f64).sqrt();
    }
    out
}

fn rolling_ext(x: &[f64], n: usize, max: bool) -> Vec<f64> {
    let m = x.len();
    let mut out = vec![NAN; m];
    for i in (n - 1)..m {
        let w = &x[i + 1 - n..=i];
        if w.iter().any(|v| v.is_nan()) {
            continue;
        }
        let mut best = if max {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
        for &v in w {
            if (max && v > best) || (!max && v < best) {
                best = v;
            }
        }
        out[i] = best;
    }
    out
}

pub fn rolling_max(x: &[f64], n: usize) -> Vec<f64> {
    rolling_ext(x, n, true)
}

pub fn rolling_min(x: &[f64], n: usize) -> Vec<f64> {
    rolling_ext(x, n, false)
}

/// Exponential moving average starting at the first valid value.
pub fn ewm(x: &[f64], alpha: f64, min_periods: usize) -> Vec<f64> {
    let mut out = vec![NAN; x.len()];
    let (mut started, mut val, mut count) = (false, 0.0, 0usize);
    for (i, &v) in x.iter().enumerate() {
        if v.is_nan() {
            continue;
        }
        if !started {
            val = v;
            started = true;
        } else {
            val = alpha * v + (1.0 - alpha) * val;
        }
        count += 1;
        if count >= min_periods {
            out[i] = val;
        }
    }
    out
}

pub fn wilder_rsi(x: &[f64], n: usize) -> Vec<f64> {
    let m = x.len();
    let mut out = vec![NAN; m];
    let (mut avg_g, mut avg_l, mut seen) = (0.0, 0.0, 0usize);
    let nf = n as f64;
    for i in 1..m {
        if x[i].is_nan() || x[i - 1].is_nan() {
            continue;
        }
        let ch = x[i] - x[i - 1];
        let g = if ch > 0.0 { ch } else { 0.0 };
        let lo = if ch < 0.0 { -ch } else { 0.0 };
        seen += 1;
        if seen <= n {
            avg_g += g / nf;
            avg_l += lo / nf;
            if seen < n {
                continue;
            }
        } else {
            avg_g = (avg_g * (nf - 1.0) + g) / nf;
            avg_l = (avg_l * (nf - 1.0) + lo) / nf;
        }
        out[i] = if avg_l == 0.0 {
            if avg_g > 0.0 { 100.0 } else { 50.0 }
        } else {
            100.0 - 100.0 / (1.0 + avg_g / avg_l)
        };
    }
    out
}

pub fn true_range(high: &[f64], low: &[f64], close: &[f64]) -> Vec<f64> {
    let m = close.len();
    let mut out = vec![0.0; m];
    if m == 0 {
        return out;
    }
    out[0] = high[0] - low[0];
    for i in 1..m {
        let a = high[i] - low[i];
        let b = (high[i] - close[i - 1]).abs();
        let c = (low[i] - close[i - 1]).abs();
        out[i] = a.max(b.max(c));
    }
    out
}

pub fn wilder_smooth(x: &[f64], n: usize) -> Vec<f64> {
    let mut out = vec![NAN; x.len()];
    let (mut acc, mut seen) = (0.0, 0usize);
    let nf = n as f64;
    for (i, &v) in x.iter().enumerate() {
        if v.is_nan() {
            continue;
        }
        seen += 1;
        if seen <= n {
            acc += v / nf;
            if seen == n {
                out[i] = acc;
            }
        } else {
            acc = (acc * (nf - 1.0) + v) / nf;
            out[i] = acc;
        }
    }
    out
}

pub fn adx(high: &[f64], low: &[f64], close: &[f64], n: usize) -> Vec<f64> {
    let m = close.len();
    let mut plus_dm = vec![0.0; m];
    let mut minus_dm = vec![0.0; m];
    for i in 1..m {
        let up = high[i] - high[i - 1];
        let dn = low[i - 1] - low[i];
        if up > dn && up > 0.0 {
            plus_dm[i] = up;
        }
        if dn > up && dn > 0.0 {
            minus_dm[i] = dn;
        }
    }
    let atr_ = wilder_smooth(&true_range(high, low, close), n);
    let pdi: Vec<f64> = wilder_smooth(&plus_dm, n)
        .iter()
        .zip(&atr_)
        .map(|(p, a)| 100.0 * p / a)
        .collect();
    let mdi: Vec<f64> = wilder_smooth(&minus_dm, n)
        .iter()
        .zip(&atr_)
        .map(|(p, a)| 100.0 * p / a)
        .collect();
    let mut dx = vec![NAN; m];
    for i in 0..m {
        let s = pdi[i] + mdi[i];
        if !s.is_nan() && s > 0.0 {
            dx[i] = 100.0 * (pdi[i] - mdi[i]).abs() / s;
        }
    }
    wilder_smooth(&dx, n)
}

/// Rolling OLS of y on time: fitted value at the window end (or the slope).
pub fn rolling_linreg(y: &[f64], n: usize, want_slope: bool) -> Vec<f64> {
    let m = y.len();
    let mut out = vec![NAN; m];
    let nf = n as f64;
    let sx = (n * n.saturating_sub(1)) as f64 / 2.0;
    let sxx = ((n.saturating_sub(1)) * n * (2 * n - 1)) as f64 / 6.0;
    let den = nf * sxx - sx * sx;
    if den == 0.0 {
        return out;
    }
    for i in (n - 1)..m {
        let (mut sy, mut sxy) = (0.0, 0.0);
        let mut ok = true;
        for k in 0..n {
            let v = y[i + 1 - n + k];
            if v.is_nan() {
                ok = false;
                break;
            }
            sy += v;
            sxy += k as f64 * v;
        }
        if !ok {
            continue;
        }
        let slope = (nf * sxy - sx * sy) / den;
        out[i] = if want_slope {
            slope
        } else {
            (sy - slope * sx) / nf + slope * (nf - 1.0)
        };
    }
    out
}

pub fn rolling_pct_rank(x: &[f64], n: usize) -> Vec<f64> {
    let m = x.len();
    let mut out = vec![NAN; m];
    for i in (n - 1)..m {
        let cur = x[i];
        if cur.is_nan() {
            continue;
        }
        let w = &x[i + 1 - n..=i];
        if w.iter().any(|v| v.is_nan()) {
            continue;
        }
        out[i] = w.iter().filter(|v| **v <= cur).count() as f64 / n as f64;
    }
    out
}

pub fn lag(x: &[f64], n: usize) -> Vec<f64> {
    let mut out = vec![NAN; x.len()];
    if n < x.len() {
        out[n..].copy_from_slice(&x[..x.len() - n]);
    }
    out
}

pub fn sma(x: &[f64], n: usize) -> Vec<f64> {
    rolling_mean(x, n)
}

pub fn ema(x: &[f64], n: usize) -> Vec<f64> {
    ewm(x, 2.0 / (n as f64 + 1.0), n)
}

fn finite_or_nan(mut v: Vec<f64>) -> Vec<f64> {
    for x in &mut v {
        if !x.is_finite() {
            *x = NAN;
        }
    }
    v
}

pub fn zscore(x: &[f64], n: usize) -> Vec<f64> {
    let sd = rolling_std(x, n);
    let mu = rolling_mean(x, n);
    finite_or_nan((0..x.len()).map(|i| (x[i] - mu[i]) / sd[i]).collect())
}

pub fn roc(x: &[f64], n: usize) -> Vec<f64> {
    let l = lag(x, n);
    x.iter().zip(&l).map(|(a, b)| a / b - 1.0).collect()
}

pub fn atr(high: &[f64], low: &[f64], close: &[f64], n: usize) -> Vec<f64> {
    wilder_smooth(&true_range(high, low, close), n)
}

pub fn fair_value(x: &[f64], n: usize) -> Vec<f64> {
    rolling_linreg(x, n, false)
}

/// Mispricing z-score: distance from the rolling regression fair value, in residual std units.
pub fn fv_gap(x: &[f64], n: usize) -> Vec<f64> {
    let fv = rolling_linreg(x, n, false);
    let resid: Vec<f64> = x.iter().zip(&fv).map(|(a, b)| a - b).collect();
    let sd = rolling_std(&resid, n);
    finite_or_nan(resid.iter().zip(&sd).map(|(r, s)| r / s).collect())
}

pub fn rolling_vwap(price: &[f64], volume: &[f64], n: usize) -> Vec<f64> {
    let pv: Vec<f64> = price.iter().zip(volume).map(|(p, v)| p * v).collect();
    let pv = rolling_mean(&pv, n);
    let vv = rolling_mean(volume, n);
    finite_or_nan(pv.iter().zip(&vv).map(|(a, b)| a / b).collect())
}

pub fn stoch_k(high: &[f64], low: &[f64], close: &[f64], n: usize) -> Vec<f64> {
    let hh = rolling_max(high, n);
    let ll = rolling_min(low, n);
    finite_or_nan(
        (0..close.len())
            .map(|i| 100.0 * (close[i] - ll[i]) / (hh[i] - ll[i]))
            .collect(),
    )
}
