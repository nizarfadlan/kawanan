//! Performance metrics and overfitting statistics (PSR / Deflated Sharpe Ratio).
#![allow(clippy::excessive_precision)] // AS241 coefficients are kept verbatim from the reference.
use super::num::{mean, psum, std, var};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[allow(clippy::approx_constant)]
pub const EULER_GAMMA: f64 = 0.5772156649015329;
const SQRT2: f64 = std::f64::consts::SQRT_2;

/// `NormalDist().cdf`
pub fn norm_cdf(x: f64) -> f64 {
    0.5 * libm::erfc(-x / SQRT2)
}

/// `NormalDist().inv_cdf` (Wichura AS241), for `0 < p < 1`.
pub fn norm_inv_cdf(p: f64) -> f64 {
    let q = p - 0.5;
    if q.abs() <= 0.425 {
        let r = 0.180625 - q * q;
        let num = (((((((2.5090809287301226727e+3 * r + 3.3430575583588128105e+4) * r
            + 6.7265770927008700853e+4)
            * r
            + 4.5921953931549871457e+4)
            * r
            + 1.3731693765509461125e+4)
            * r
            + 1.9715909503065514427e+3)
            * r
            + 1.3314166789178437745e+2)
            * r
            + 3.3871328727963666080e+0)
            * q;
        let den = ((((((5.2264952788528545610e+3 * r + 2.8729085735721942674e+4) * r
            + 3.9307895800092710610e+4)
            * r
            + 2.1213794301586595867e+4)
            * r
            + 5.3941960214247511077e+3)
            * r
            + 6.8718700749205790830e+2)
            * r
            + 4.2313330701600911252e+1)
            * r
            + 1.0;
        return num / den;
    }
    let mut r = if q <= 0.0 { p } else { 1.0 - p };
    r = (-r.ln()).sqrt();
    let (num, den);
    if r <= 5.0 {
        r -= 1.6;
        num = (((((((7.7454501427834140764e-4 * r + 2.2723844989269184583e-2) * r
            + 2.4178072517745061177e-1)
            * r
            + 1.2704582524523683826e+0)
            * r
            + 3.6478483247632046050e+0)
            * r
            + 5.7694972214606914055e+0)
            * r
            + 4.6303378461565452959e+0)
            * r)
            + 1.4234371107496835773e+0;
        den = (((((((1.0507500716444168432e-9 * r + 5.4759380849953449460e-4) * r
            + 1.5198666563616457197e-2)
            * r
            + 1.4810397642748007459e-1)
            * r
            + 6.8976733498510000455e-1)
            * r
            + 1.6763848301838038494e+0)
            * r
            + 2.0531916266377588219e+0)
            * r)
            + 1.0;
    } else {
        r -= 5.0;
        num = (((((((2.0103343992922881327e-7 * r + 2.7115555687434875782e-5) * r
            + 1.2426609473880784386e-3)
            * r
            + 2.6532189526576123093e-2)
            * r
            + 2.9656057182850489123e-1)
            * r
            + 1.7848265399172913358e+0)
            * r
            + 5.4637849111641143699e+0)
            * r)
            + 6.6579046435011037772e+0;
        den = (((((((2.0442631033899397856e-15 * r + 1.4215117583164458887e-7) * r
            + 1.8463183175100546818e-5)
            * r
            + 7.8686913114561329910e-4)
            * r
            + 1.4875361290850614853e-2)
            * r
            + 1.3692988092273580531e-1)
            * r
            + 5.9983220655588793769e-1)
            * r)
            + 1.0;
    }
    let x = num / den;
    if q < 0.0 { -x } else { x }
}

fn finite(r: &[f64]) -> Vec<f64> {
    r.iter().copied().filter(|x| x.is_finite()).collect()
}

pub fn sharpe(returns: &[f64], periods_per_year: f64) -> f64 {
    let r = finite(returns);
    if r.len() < 3 {
        return 0.0;
    }
    let sd = std(&r, 1);
    if sd <= 1e-12 {
        return 0.0;
    }
    mean(&r) / sd * periods_per_year.sqrt()
}

pub fn sortino(returns: &[f64], periods_per_year: f64) -> f64 {
    let r = finite(returns);
    if r.len() < 3 {
        return 0.0;
    }
    let sq: Vec<f64> = r.iter().map(|x| x.min(0.0).powi(2)).collect();
    let downside = mean(&sq).sqrt();
    if downside <= 1e-12 {
        return 0.0;
    }
    mean(&r) / downside * periods_per_year.sqrt()
}

pub fn max_drawdown(equity: &[f64]) -> f64 {
    if equity.is_empty() {
        return 0.0;
    }
    let mut peak = f64::NEG_INFINITY;
    let mut worst = f64::NEG_INFINITY;
    for &e in equity {
        peak = peak.max(e);
        let dd = if peak > 0.0 { 1.0 - e / peak } else { 0.0 };
        if dd.is_nan() {
            return f64::NAN; // np.max propagates NaN
        }
        worst = worst.max(dd);
    }
    worst
}

pub fn cagr(equity: &[f64], periods_per_year: f64) -> f64 {
    if equity.len() < 2 || equity[0] <= 0.0 {
        return 0.0;
    }
    let years = (equity.len() - 1) as f64 / periods_per_year;
    if years <= 0.0 {
        return 0.0;
    }
    let growth = equity[equity.len() - 1] / equity[0];
    if growth <= 0.0 {
        return -1.0;
    }
    growth.powf(1.0 / years) - 1.0
}

/// Metrics for one return stream (full sample, in-sample or out-of-sample slice).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub total_return: f64,
    pub cagr: f64,
    pub ann_vol: f64,
    pub sharpe: f64,
    pub sortino: f64,
    pub max_drawdown: f64,
    pub calmar: f64,
    pub trades: i64,
    pub win_rate: f64,
    pub profit_factor: f64,
    pub avg_trade: f64,
    pub exposure: f64,
    pub turnover_per_year: f64,
}

impl Summary {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("serializable")
    }
}

pub fn summarize(
    returns: &[f64],
    position: &[i8],
    trade_returns: &[f64],
    periods_per_year: f64,
) -> Summary {
    let mut equity = Vec::with_capacity(returns.len() + 1);
    equity.push(1.0);
    let mut acc = 1.0;
    for r in returns {
        acc *= 1.0 + r;
        equity.push(acc);
    }
    let ann_vol = if returns.len() > 2 {
        std(returns, 1) * periods_per_year.sqrt()
    } else {
        0.0
    };
    let mdd = max_drawdown(&equity);
    let c = cagr(&equity, periods_per_year);
    let wins: Vec<f64> = trade_returns.iter().copied().filter(|x| *x > 0.0).collect();
    let losses: Vec<f64> = trade_returns.iter().copied().filter(|x| *x < 0.0).collect();
    let loss_sum = psum(&losses);
    let pf = if !losses.is_empty() && loss_sum < 0.0 {
        psum(&wins) / -loss_sum
    } else if !wins.is_empty() {
        f64::INFINITY
    } else {
        0.0
    };
    let turnover = if position.len() > 1 {
        let d: Vec<f64> = position
            .windows(2)
            .map(|w| (w[1] as f64 - w[0] as f64).abs())
            .collect();
        psum(&d)
    } else {
        0.0
    };
    let years = (returns.len() as f64 / periods_per_year).max(1e-9);
    let nt = trade_returns.len();
    Summary {
        total_return: equity[equity.len() - 1] - 1.0,
        cagr: c,
        ann_vol,
        sharpe: sharpe(returns, periods_per_year),
        sortino: sortino(returns, periods_per_year),
        max_drawdown: mdd,
        calmar: if mdd > 1e-9 { c / mdd } else { 0.0 },
        trades: nt as i64,
        win_rate: if nt > 0 {
            wins.len() as f64 / nt as f64
        } else {
            0.0
        },
        profit_factor: pf.min(99.0),
        avg_trade: if nt > 0 { mean(trade_returns) } else { 0.0 },
        exposure: if position.is_empty() {
            0.0
        } else {
            position.iter().filter(|p| **p != 0).count() as f64 / position.len() as f64
        },
        turnover_per_year: turnover / years,
    }
}

fn moments(returns: &[f64]) -> (f64, f64, f64) {
    let r = finite(returns);
    if r.len() < 4 || std(&r, 0) <= 1e-12 {
        return (0.0, 0.0, 3.0);
    }
    let m = mean(&r);
    let s0 = std(&r, 0);
    let sr = m / std(&r, 1);
    let z: Vec<f64> = r.iter().map(|x| (x - m) / s0).collect();
    let z3: Vec<f64> = z.iter().map(|x| x.powf(3.0)).collect();
    let z4: Vec<f64> = z.iter().map(|x| x.powf(4.0)).collect();
    (sr, mean(&z3), mean(&z4))
}

pub fn per_period_sharpe(returns: &[f64]) -> f64 {
    moments(returns).0
}

/// PSR (Bailey & Lopez de Prado 2012): P(true per-period Sharpe > sr_benchmark).
pub fn probabilistic_sharpe(returns: &[f64], sr_benchmark: f64) -> f64 {
    let (sr, skew, kurt) = moments(returns);
    let t = returns.iter().filter(|x| x.is_finite()).count();
    if t < 4 {
        return 0.0;
    }
    let denom = 1.0 - skew * sr + (kurt - 1.0) / 4.0 * sr * sr;
    if denom <= 1e-12 {
        return 0.0;
    }
    norm_cdf((sr - sr_benchmark) * ((t - 1) as f64).sqrt() / denom.sqrt())
}

/// Expected maximum per-period Sharpe among N unskilled trials (False Strategy Theorem).
pub fn expected_max_sharpe(trial_sharpes: &[f64]) -> f64 {
    let s = finite(trial_sharpes);
    let n = s.len();
    if n < 2 {
        return 0.0;
    }
    let v = var(&s, 1);
    if v <= 0.0 {
        return 0.0;
    }
    let nf = n as f64;
    let a = norm_inv_cdf(1.0 - 1.0 / nf);
    let b = norm_inv_cdf(1.0 - 1.0 / (nf * std::f64::consts::E));
    v.sqrt() * ((1.0 - EULER_GAMMA) * a + EULER_GAMMA * b)
}

/// DSR (Bailey & Lopez de Prado 2014): PSR against the Sharpe you'd expect from luck alone.
pub fn deflated_sharpe(returns: &[f64], trial_sharpes: &[f64]) -> f64 {
    probabilistic_sharpe(returns, expected_max_sharpe(trial_sharpes))
}

/// Greedy correlation clustering (Lopez de Prado 2019). Returns (cluster Sharpes, n_clusters, label per row;
/// -1 = flat / no returns).
pub fn effective_trials(matrix: &[Vec<f64>], corr_threshold: f64) -> (Vec<f64>, usize, Vec<i64>) {
    let rows = matrix.len();
    if rows == 0 {
        return (vec![], 0, vec![]);
    }
    let m: Vec<Vec<f64>> = matrix
        .iter()
        .map(|row| {
            row.iter()
                .map(|x| {
                    if x.is_nan() {
                        0.0
                    } else if *x == f64::INFINITY {
                        f64::MAX
                    } else if *x == f64::NEG_INFINITY {
                        f64::MIN
                    } else {
                        *x
                    }
                })
                .collect()
        })
        .collect();
    let sd: Vec<f64> = m.iter().map(|r| std(r, 0)).collect();
    let live: Vec<bool> = sd.iter().map(|s| *s > 1e-12).collect();
    let srs: Vec<f64> = m.iter().map(|r| per_period_sharpe(r)).collect();
    let mut labels = vec![-1i64; rows];
    let idx: Vec<usize> = (0..rows).filter(|i| live[*i]).collect();
    if idx.len() < 2 {
        for i in &idx {
            labels[*i] = 0;
        }
        return (srs, rows, labels);
    }
    let t = m[0].len();
    let z: Vec<Vec<f64>> = idx
        .iter()
        .map(|&i| {
            let mu = mean(&m[i]);
            m[i].iter().map(|x| (x - mu) / sd[i]).collect()
        })
        .collect();
    let k = idx.len();
    let corr = |i: usize, j: usize| super::num::dot(&z[i], &z[j]) / t as f64;
    let mut unassigned: Vec<usize> = (0..k).collect();
    let mut is_un = vec![true; k];
    let mut cluster_srs: Vec<f64> = vec![];
    let mut order: Vec<usize> = (0..k).collect();
    order.sort_by(|a, b| srs[idx[*b]].abs().total_cmp(&srs[idx[*a]].abs()));
    for i in order {
        if !is_un[i] {
            continue;
        }
        let members: Vec<usize> = unassigned
            .iter()
            .copied()
            .filter(|&j| corr(i, j) >= corr_threshold)
            .collect();
        for &j in &members {
            is_un[j] = false;
            labels[idx[j]] = cluster_srs.len() as i64;
        }
        unassigned.retain(|j| is_un[*j]);
        let vals: Vec<f64> = members.iter().map(|&j| srs[idx[j]]).collect();
        cluster_srs.push(mean(&vals));
    }
    let n = cluster_srs.len();
    (cluster_srs, n, labels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_dist_matches_python() {
        assert!((norm_inv_cdf(0.975) - 1.9599639845400536).abs() < 1e-14);
        assert!((norm_inv_cdf(0.999) - 3.090232306167813).abs() < 1e-14);
        assert!((norm_inv_cdf(0.01) + 2.3263478740408408).abs() < 1e-14);
        assert!((norm_inv_cdf(1.0 - 1e-9) - 5.997807019601638).abs() < 1e-12);
        assert!((norm_cdf(1.0) - 0.8413447460685429).abs() < 1e-15);
    }
}
