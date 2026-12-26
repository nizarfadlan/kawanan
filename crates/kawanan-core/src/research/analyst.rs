//! Quant Analyst: turns raw bars into a live research brief the LLM agents reason over.
//!
//! No LLM here - pure statistics, so agents get hard numbers instead of vibes: trend, volatility
//! regime, autocorrelation, variance ratio, Hurst exponent, mean-reversion half-life, several
//! fair-value estimates with mispricing z-scores, and calendar seasonality.
use serde_json::{Map, Value, json};

use crate::backtest::num::{mean, py_repr, round_to, std, var};
use crate::bars::Bars;
use crate::dsl::indicators as ind;

/// The brief is the JSON object the agents see (same keys as the Python dict).
pub type Brief = Value;

fn f(x: f64, nd: usize) -> Value {
    if x.is_finite() {
        json!(round_to(x, nd))
    } else {
        Value::Null
    }
}

fn f4(x: f64) -> Value {
    f(x, 4)
}

fn finite(x: &[f64]) -> Vec<f64> {
    x.iter().copied().filter(|v| v.is_finite()).collect()
}

/// Variance-of-lagged-differences estimator. <0.5 mean-reverting, ~0.5 random walk, >0.5 trending.
pub fn hurst_exponent(log_prices: &[f64], max_lag: usize) -> f64 {
    let x = finite(log_prices);
    let hi = max_lag.min(x.len() / 4);
    let lags: Vec<usize> = (2..hi).collect();
    if lags.len() < 5 {
        return f64::NAN;
    }
    let mut lx = vec![];
    let mut ly = vec![];
    for &lag in &lags {
        let d: Vec<f64> = (lag..x.len()).map(|i| x[i] - x[i - lag]).collect();
        let tau = std(&d, 0);
        if tau > 0.0 {
            lx.push((lag as f64).ln());
            ly.push(tau.ln());
        }
    }
    if lx.len() < 5 {
        return f64::NAN;
    }
    // slope of the least-squares line (np.polyfit(.., 1)[0])
    let (mx, my) = (mean(&lx), mean(&ly));
    let num: f64 = lx.iter().zip(&ly).map(|(a, b)| (a - mx) * (b - my)).sum();
    let den: f64 = lx.iter().map(|a| (a - mx) * (a - mx)).sum();
    num / den
}

/// Ornstein-Uhlenbeck mean-reversion half-life in bars (inf if not mean reverting).
pub fn half_life(log_prices: &[f64]) -> f64 {
    let x = finite(log_prices);
    if x.len() < 30 {
        return f64::NAN;
    }
    let y: Vec<f64> = x.windows(2).map(|w| w[1] - w[0]).collect();
    let xs = &x[..x.len() - 1];
    let m = mean(xs);
    let xl: Vec<f64> = xs.iter().map(|v| v - m).collect();
    let xx = crate::backtest::num::dot(&xl, &xl);
    let beta = if xx > 0.0 {
        crate::backtest::num::dot(&xl, &y) / xx
    } else {
        0.0
    };
    if beta >= 0.0 {
        return f64::INFINITY;
    }
    -(2.0f64.ln()) / beta
}

pub fn variance_ratio(returns: &[f64], q: usize) -> f64 {
    let r = finite(returns);
    if r.len() < q * 10 {
        return f64::NAN;
    }
    let v1 = var(&r, 1);
    let rq: Vec<f64> = r.windows(q).map(|w| w.iter().sum()).collect();
    let vq = var(&rq, 1);
    if v1 > 0.0 {
        vq / (q as f64 * v1)
    } else {
        f64::NAN
    }
}

fn autocorr(r: &[f64], lag: usize) -> f64 {
    let r = finite(r);
    if r.len() <= lag + 10 {
        return f64::NAN;
    }
    let (a, b) = (&r[lag..], &r[..r.len() - lag]);
    let (ma, mb) = (mean(a), mean(b));
    let (mut sab, mut saa, mut sbb) = (0.0, 0.0, 0.0);
    for (x, y) in a.iter().zip(b) {
        sab += (x - ma) * (y - mb);
        saa += (x - ma) * (x - ma);
        sbb += (y - mb) * (y - mb);
    }
    sab / (saa * sbb).sqrt()
}

/// What happens after shock bars? Forward `horizon`-bar return (entered at the next bar) after
/// returns more than `z_threshold` rolling standard deviations below / above their mean.
pub fn event_study(
    close: &[f64],
    returns: &[f64],
    z_threshold: f64,
    horizon: usize,
    lookback: usize,
) -> Value {
    let z = ind::zscore(returns, lookback);
    let n = close.len();
    let mut out = Map::new();
    for (label, down) in [("after_big_down_bar", true), ("after_big_up_bar", false)] {
        let idx: Vec<usize> = (0..n)
            .filter(|&i| {
                if down {
                    z[i] < -z_threshold
                } else {
                    z[i] > z_threshold
                }
            })
            .filter(|i| i + 1 + horizon < n)
            .collect();
        if idx.len() < 15 {
            out.insert(label.into(), json!({"events": idx.len()}));
            continue;
        }
        let fwd: Vec<f64> = idx
            .iter()
            .map(|&i| close[i + 1 + horizon] / close[i + 1] - 1.0)
            .collect();
        let sd = std(&fwd, 1);
        let m = mean(&fwd);
        let hits = fwd.iter().filter(|v| **v > 0.0).count() as f64 / fwd.len() as f64;
        out.insert(
            label.into(),
            json!({
                "events": idx.len(), "fwd_bars": horizon, "mean_fwd_return_bps": f(m * 1e4, 1),
                "hit_rate": f(hits, 2),
                "t_stat": if sd > 0.0 { f(m / (sd / (fwd.len() as f64).sqrt()), 2) } else { Value::Null },
            }),
        );
    }
    out.insert(
        "definition".into(),
        json!(format!(
            "z = zscore(ret,{lookback}); event when |z| > {}; entry next bar, hold {horizon} bars",
            py_repr(z_threshold)
        )),
    );
    Value::Object(out)
}

fn bars_per_day(bars: &Bars) -> f64 {
    if bars.len() < 3 {
        return 1.0;
    }
    let tail = &bars.ts[bars.ts.len().saturating_sub(200)..];
    let mut d: Vec<f64> = tail.windows(2).map(|w| (w[1] - w[0]) as f64).collect();
    d.sort_by(|a, b| a.total_cmp(b));
    let m = d.len();
    let step = if m % 2 == 1 {
        d[m / 2]
    } else {
        (d[m / 2 - 1] + d[m / 2]) / 2.0
    };
    if step > 0.0 {
        (86_400_000.0 / step).max(1e-9)
    } else {
        1.0
    }
}

fn last(v: &[f64]) -> f64 {
    *v.last().unwrap()
}

pub fn analyze(bars: &Bars, periods_per_year: f64) -> Brief {
    let c = &bars.close;
    let n = c.len();
    let logp: Vec<f64> = c.iter().map(|x| x.ln()).collect();
    let mut r = vec![0.0; n];
    for t in 1..n {
        r[t] = c[t] / c[t - 1] - 1.0;
    }
    let bpd = bars_per_day(bars);
    let ret_over = |k: f64| -> Value {
        let k = k.round_ties_even() as usize;
        if 0 < k && k < n {
            f4(c[n - 1] / c[n - 1 - k] - 1.0)
        } else {
            Value::Null
        }
    };
    let vol_20 = ind::rolling_std(&r, 20);
    let vol_series = finite(&vol_20);
    let vol_pct = match vol_series.last() {
        Some(l) => vol_series.iter().filter(|v| **v <= *l).count() as f64 / vol_series.len() as f64,
        None => f64::NAN,
    };
    let ann = periods_per_year.sqrt();
    let sma50 = ind::sma(c, 50);
    let sma200 = ind::sma(c, 200);
    let slope100 = ind::rolling_linreg(&logp, 100, true);
    let lookback = n.min(750);
    let recent_logp = &logp[n - lookback..];
    let recent_r = &r[n - lookback..];

    let fv_reg = last(&ind::fair_value(c, 100));
    let fv_ema = last(&ind::ema(c, 50));
    let hlc3: Vec<f64> = (0..n)
        .map(|i| (bars.high[i] + bars.low[i] + bars.close[i]) / 3.0)
        .collect();
    let fv_vwap = if bars.volume.iter().sum::<f64>() > 0.0 {
        last(&ind::rolling_vwap(&hlc3, &bars.volume, 50))
    } else {
        f64::NAN
    };
    let estimates: Vec<f64> = [fv_reg, fv_ema, fv_vwap]
        .into_iter()
        .filter(|v| v.is_finite())
        .collect();
    let composite = if estimates.is_empty() {
        f64::NAN
    } else {
        mean(&estimates)
    };
    let gap = ind::fv_gap(c, 60);
    let z20 = ind::zscore(c, 20);

    let hurst = hurst_exponent(recent_logp, 50);
    let vr = variance_ratio(recent_r, 5);
    let ac1 = autocorr(recent_r, 1);
    let hl_src = &recent_logp[recent_logp.len().saturating_sub(250)..];
    let hl = half_life(hl_src);

    let (s200, s50) = (last(&sma200), last(&sma50));
    let trend_up = s200.is_finite() && c[n - 1] > s200 && s50 > s200;
    let trend_dn = s200.is_finite() && c[n - 1] < s200 && s50 < s200;
    let trend = if trend_up {
        "uptrend"
    } else if trend_dn {
        "downtrend"
    } else {
        "range/transition"
    };
    let vol_regime = if vol_pct > 0.8 {
        "high"
    } else if vol_pct < 0.2 {
        "low"
    } else {
        "normal"
    };
    let character = if hurst.is_finite() && vr.is_finite() {
        if hurst > 0.55 || vr > 1.1 {
            "trending (momentum-friendly)"
        } else if hurst < 0.45 || vr < 0.9 {
            "mean-reverting (fade extremes)"
        } else {
            "near random walk (edges are thin)"
        }
    } else {
        "unknown"
    };

    let mut seasonality = Map::new();
    let stat = |rr: &[f64]| json!({"mean_bps": f(mean(rr) * 1e4, 2), "t_stat": f(mean(rr) / (std(rr, 1) / (rr.len() as f64).sqrt()), 2)});
    if bpd <= 1.5 {
        let names = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
        let dow: Vec<i64> = bars
            .ts
            .iter()
            .map(|t| (t.div_euclid(86_400_000) + 3).rem_euclid(7))
            .collect();
        for (d, name) in names.iter().enumerate() {
            let rr: Vec<f64> = (1..n)
                .filter(|&i| dow[i] == d as i64 && r[i].is_finite())
                .map(|i| r[i])
                .collect();
            if rr.len() >= 30 {
                seasonality.insert((*name).into(), stat(&rr));
            }
        }
    } else {
        let hour: Vec<i64> = bars
            .ts
            .iter()
            .map(|t| t.div_euclid(3_600_000).rem_euclid(24))
            .collect();
        for h in 0..24i64 {
            let rr: Vec<f64> = (1..n).filter(|&i| hour[i] == h).map(|i| r[i]).collect();
            if rr.len() >= 30 {
                seasonality.insert(format!("{h:02}h"), stat(&rr));
            }
        }
    }

    let tail = finite(&r[n - lookback..]);
    let (mu, sd) = (mean(&tail), std(&tail, 0));
    let moment = |p: f64| {
        mean(
            &tail
                .iter()
                .map(|x| ((x - mu) / sd).powf(p))
                .collect::<Vec<_>>(),
        )
    };
    let skew = if sd > 0.0 { moment(3.0) } else { 0.0 };
    let kurt = if sd > 0.0 { moment(4.0) } else { 3.0 };
    let eq = &c[n - n.min(periods_per_year as usize)..];
    let mut peak = f64::NEG_INFINITY;
    let mdd_1y = eq
        .iter()
        .map(|e| {
            peak = peak.max(*e);
            1.0 - e / peak
        })
        .fold(f64::NEG_INFINITY, f64::max);

    let all_r = finite(&r);
    let nanstd = std(&all_r, 0);
    let ratio = |a: f64, b: f64| f4(a / b - 1.0);
    json!({
        "symbol": bars.symbol, "interval": bars.interval, "source": bars.source,
        "bars": n, "from": bars.start_date(), "to": bars.end_date(), "last_price": f(c[n - 1], 6),
        "returns": {"1w": ret_over(5.0 * bpd), "1m": ret_over(21.0 * bpd), "3m": ret_over(63.0 * bpd), "1y": ret_over(252.0 * bpd)},
        "volatility": {"ann_vol_20": f4(last(&vol_20) * ann), "ann_vol_full": f4(nanstd * ann), "vol_percentile": f(vol_pct, 2), "regime": vol_regime},
        "trend": {
            "state": trend, "price_vs_sma200": ratio(c[n - 1], s200), "sma50_vs_sma200": ratio(s50, s200),
            "slope_100_ann": f4(last(&slope100) * periods_per_year),
            "adx_14": f(last(&ind::adx(&bars.high, &bars.low, c, 14)), 1),
        },
        "market_character": {"hurst": f(hurst, 3), "variance_ratio_5": f(vr, 3), "autocorr_lag1": f(ac1, 3), "half_life_bars": f(hl, 1), "verdict": character},
        "fair_value": {
            "regression_100": f(fv_reg, 6), "ema_50": f(fv_ema, 6), "vwap_50": f(fv_vwap, 6), "composite": f(composite, 6),
            "gap_vs_composite": if composite != 0.0 { ratio(c[n - 1], composite) } else { Value::Null },
            "mispricing_z_60": f(last(&gap), 2), "zscore_20": f(last(&z20), 2),
            "rsi_14": f(last(&ind::wilder_rsi(c, 14)), 1),
        },
        "risk": {"skew": f(skew, 2), "kurtosis": f(kurt, 2), "max_drawdown_1y": f4(mdd_1y)},
        "seasonality": Value::Object(seasonality),
        "event_study": event_study(c, &r, 1.8, 3, 20),
    })
}

fn pct(x: &Value) -> String {
    match x.as_f64() {
        None => "n/a".into(),
        Some(v) => format!("{:+.1}%", v * 100.0),
    }
}

/// Python `str()` of a JSON scalar as f-strings print it.
fn show(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Number(n) if n.is_f64() => py_repr(n.as_f64().unwrap()),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub fn brief_markdown(b: &Brief) -> String {
    let fv = &b["fair_value"];
    let mc = &b["market_character"];
    let mut lines = vec![
        format!(
            "### {} ({}, {} bars {} -> {})",
            show(&b["symbol"]),
            show(&b["interval"]),
            show(&b["bars"]),
            show(&b["from"]),
            show(&b["to"])
        ),
        format!(
            "- Price {} | trend: **{}** | vol regime: **{}** (ann vol {})",
            show(&b["last_price"]),
            show(&b["trend"]["state"]),
            show(&b["volatility"]["regime"]),
            show(&b["volatility"]["ann_vol_20"])
        ),
        format!(
            "- Character: **{}** (Hurst {}, VR5 {}, AC1 {}, half-life {} bars)",
            show(&mc["verdict"]),
            show(&mc["hurst"]),
            show(&mc["variance_ratio_5"]),
            show(&mc["autocorr_lag1"]),
            show(&mc["half_life_bars"])
        ),
        format!(
            "- Fair value (composite) {} -> price is {} vs fair; mispricing z {}, RSI14 {}",
            show(&fv["composite"]),
            pct(&fv["gap_vs_composite"]),
            show(&fv["mispricing_z_60"]),
            show(&fv["rsi_14"])
        ),
    ];
    let es = &b["event_study"]["after_big_down_bar"];
    if !es["t_stat"].is_null() && es.get("t_stat").is_some() {
        lines.push(format!(
            "- After shock down-bars: {} bps over next {} bars (t={}, {} events, hit rate {})",
            show(&es["mean_fwd_return_bps"]),
            show(&es["fwd_bars"]),
            show(&es["t_stat"]),
            show(&es["events"]),
            show(&es["hit_rate"])
        ));
    }
    lines.join("\n")
}
