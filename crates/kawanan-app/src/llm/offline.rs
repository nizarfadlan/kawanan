//! Offline 'quant template' provider (port of `llm/offline.py`): no API key, no network, deterministic with a seed.
//!
//! It plays every agent persona with a library of classic quant templates whose parameters are sampled and
//! biased by the live research brief, and it evolves leaders by mutation. Exact values differ from Python
//! (different RNG); the templates, thresholds and mutation rules are the same.
use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use kawanan_core::dsl::strategy::py_float as pf;
use parking_lot::Mutex;
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::base::{LlmProvider, LlmResult, Meta, Usage};

type Spec = Map<String, Value>;
type Rand = ChaCha8Rng;

fn ch<T: Copy>(rng: &mut Rand, xs: &[T]) -> T {
    xs[rng.random_range(0..xs.len())]
}

fn pick_f(rng: &mut Rand, xs: &[f64]) -> f64 {
    ch(rng, xs)
}

fn spec(name: impl Into<String>, thesis: impl Into<String>) -> Spec {
    let mut s = Spec::new();
    s.insert("name".into(), Value::String(name.into()));
    s.insert("thesis".into(), Value::String(thesis.into()));
    s
}

fn put(s: &mut Spec, k: &str, v: impl Into<Value>) {
    s.insert(k.into(), v.into());
}

/// `{n}` of a Python float: `2.0`, `0.05`, ...
fn opt_f(rng: &mut Rand, xs: &[Option<f64>]) -> Value {
    ch(rng, xs).map_or(Value::Null, Value::from)
}

fn opt_i(rng: &mut Rand, xs: &[Option<i64>]) -> Value {
    ch(rng, xs).map_or(Value::Null, Value::from)
}

fn momentum(rng: &mut Rand, short: bool) -> Spec {
    let mut st;
    match rng.random_range(0..4) {
        0 => {
            let (f, s) = ch(rng, &[(10, 50), (20, 100), (20, 50), (50, 200), (10, 30)]);
            let a = ch(rng, &[15, 20, 25]);
            st = spec(
                format!("EMA {f}/{s} trend + ADX>{a}"),
                "Time-series momentum: trends persist once established and confirmed by trend strength.",
            );
            put(
                &mut st,
                "entry_long",
                format!("ema(close,{f}) > ema(close,{s}) and adx(14) > {a}"),
            );
            if short {
                put(
                    &mut st,
                    "entry_short",
                    format!("ema(close,{f}) < ema(close,{s}) and adx(14) > {a}"),
                );
            }
        }
        1 => {
            let n = ch(rng, &[20, 40, 60, 120]);
            let th = pick_f(rng, &[0.0, 0.02, 0.05]);
            st = spec(
                format!("ROC({n}) momentum"),
                "Recent winners keep winning over medium horizons.",
            );
            put(
                &mut st,
                "entry_long",
                format!("roc(close,{n}) > {}", pf(th)),
            );
            put(&mut st, "exit_long", format!("roc(close,{n}) < 0"));
            if short {
                put(
                    &mut st,
                    "entry_short",
                    format!("roc(close,{n}) < -{}", pf(th)),
                );
                put(&mut st, "exit_short", format!("roc(close,{n}) > 0"));
            }
        }
        2 => {
            let (n, m) = ch(rng, &[(20, 10), (55, 20), (40, 20), (100, 50)]);
            st = spec(
                format!("Donchian {n}/{m} breakout"),
                "Turtle-style breakouts capture the start of new trends.",
            );
            put(
                &mut st,
                "entry_long",
                format!("close > lag(highest(high,{n}),1)"),
            );
            put(
                &mut st,
                "exit_long",
                format!("close < lag(lowest(low,{m}),1)"),
            );
            if short {
                put(
                    &mut st,
                    "entry_short",
                    format!("close < lag(lowest(low,{n}),1)"),
                );
                put(
                    &mut st,
                    "exit_short",
                    format!("close > lag(highest(high,{m}),1)"),
                );
            }
        }
        _ => {
            let n = ch(rng, &[50, 100, 200]);
            st = spec(
                format!("Price above SMA{n} with rising slope"),
                "Only hold when both price and the regression slope confirm the trend.",
            );
            put(
                &mut st,
                "entry_long",
                format!(
                    "close > sma(close,{n}) and linreg_slope(close,{}) > 0",
                    n / 2
                ),
            );
            if short {
                put(
                    &mut st,
                    "entry_short",
                    format!(
                        "close < sma(close,{n}) and linreg_slope(close,{}) < 0",
                        n / 2
                    ),
                );
            }
        }
    }
    let sl = opt_f(rng, &[None, Some(0.05), Some(0.08), Some(0.1)]);
    put(&mut st, "stop_loss", sl);
    st
}

fn t_stat(v: &Value) -> Value {
    v.get("t_stat").cloned().unwrap_or(Value::Null)
}

/// Python `str()` of a JSON scalar as interpolated in an f-string.
fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Number(n) if n.is_f64() => pf(n.as_f64().unwrap()),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn shock_reversal(rng: &mut Rand, short: bool, brief: &Value) -> Spec {
    let es = &brief["event_study"];
    let (down, up) = (&es["after_big_down_bar"], &es["after_big_up_bar"]);
    let th = pick_f(rng, &[1.5, 1.8, 2.0, 2.5]);
    let hold = ch(rng, &[2, 3, 5]);
    let mut st = spec(
        format!(
            "Shock reversal: buy {}-sigma down bars, hold {hold}",
            pf(th)
        ),
        format!(
            "Event study shows forced selling overshoots: after shock down-bars the next bars recover (t={}).",
            py_str(&t_stat(down))
        ),
    );
    let mut entry = format!("zscore(ret,20) < -{}", pf(th));
    if rng.random::<f64>() < 0.5 {
        entry += &format!(" and close > sma(close,{})", ch(rng, &[100, 200]));
        let name = format!("{} (uptrend only)", st["name"].as_str().unwrap());
        put(&mut st, "name", name);
    }
    put(&mut st, "entry_long", entry);
    put(&mut st, "max_hold_bars", hold);
    let exit = if rng.random::<f64>() < 0.3 {
        Value::from("ret > 0.0")
    } else {
        Value::Null
    };
    put(&mut st, "exit_long", exit);
    if short && up["t_stat"].as_f64().unwrap_or(0.0) < -2.0 {
        put(
            &mut st,
            "entry_short",
            format!("zscore(ret,20) > {}", pf(th)),
        );
    }
    let sl = opt_f(rng, &[None, Some(0.05), Some(0.08)]);
    put(&mut st, "stop_loss", sl);
    st
}

fn evidence(brief: &Value, key: &str) -> f64 {
    brief["event_study"][key]["t_stat"].as_f64().unwrap_or(0.0)
}

fn mean_reversion(rng: &mut Rand, short: bool, brief: &Value) -> Spec {
    if evidence(brief, "after_big_down_bar") > 2.0 && rng.random::<f64>() < 0.4 {
        return shock_reversal(rng, short, brief);
    }
    let mut st;
    match rng.random_range(0..4) {
        0 => {
            let n = ch(rng, &[2, 3, 5, 14]);
            let lo = ch(rng, &[10, 20, 25, 30]);
            let ex = ch(rng, &[50, 60, 70]);
            let tr = ch(rng, &[100, 200]);
            st = spec(
                format!("RSI({n})<{lo} dip-buy above SMA{tr}"),
                "Short-term oversold dips inside a long-term uptrend tend to revert up.",
            );
            put(
                &mut st,
                "entry_long",
                format!("rsi(close,{n}) < {lo} and close > sma(close,{tr})"),
            );
            put(&mut st, "exit_long", format!("rsi(close,{n}) > {ex}"));
            if short {
                put(
                    &mut st,
                    "entry_short",
                    format!("rsi(close,{n}) > {} and close < sma(close,{tr})", 100 - lo),
                );
                put(
                    &mut st,
                    "exit_short",
                    format!("rsi(close,{n}) < {}", 100 - ex),
                );
            }
        }
        1 => {
            let n = ch(rng, &[10, 20, 30]);
            let z = pick_f(rng, &[1.5, 2.0, 2.5]);
            let zs = pf(z);
            st = spec(
                format!("Z-score({n}) fade at {zs} sigma"),
                "Statistical overreactions revert to the rolling mean.",
            );
            put(&mut st, "entry_long", format!("zscore(close,{n}) < -{zs}"));
            put(&mut st, "exit_long", format!("zscore(close,{n}) > 0"));
            if short {
                put(&mut st, "entry_short", format!("zscore(close,{n}) > {zs}"));
                put(&mut st, "exit_short", format!("zscore(close,{n}) < 0"));
            }
        }
        2 => {
            let n = ch(rng, &[20, 30]);
            let k = pf(pick_f(rng, &[2.0, 2.5]));
            st = spec(
                format!("Bollinger({n},{k}) snap-back"),
                "Closes outside the bands are stretched and snap back to the mid-band.",
            );
            put(
                &mut st,
                "entry_long",
                format!("close < bb_lower(close,{n},{k})"),
            );
            put(&mut st, "exit_long", format!("close > sma(close,{n})"));
            if short {
                put(
                    &mut st,
                    "entry_short",
                    format!("close > bb_upper(close,{n},{k})"),
                );
                put(&mut st, "exit_short", format!("close < sma(close,{n})"));
            }
        }
        _ => {
            let n = ch(rng, &[5, 14]);
            let lo = ch(rng, &[10, 20]);
            st = spec(
                format!("Stochastic({n}) oversold"),
                "Closing near the bottom of the recent range signals exhaustion.",
            );
            put(&mut st, "entry_long", format!("stoch_k({n}) < {lo}"));
            put(&mut st, "exit_long", format!("stoch_k({n}) > 50"));
            if short {
                put(
                    &mut st,
                    "entry_short",
                    format!("stoch_k({n}) > {}", 100 - lo),
                );
                put(&mut st, "exit_short", format!("stoch_k({n}) < 50"));
            }
        }
    }
    let mh = opt_i(rng, &[None, Some(10), Some(20)]);
    put(&mut st, "max_hold_bars", mh);
    let sl = opt_f(rng, &[None, Some(0.05), Some(0.08)]);
    put(&mut st, "stop_loss", sl);
    st
}

fn vol_breakout(rng: &mut Rand, short: bool) -> Spec {
    let mut st;
    if rng.random_range(0..2) == 0 {
        let n = ch(rng, &[10, 20]);
        let m = ch(rng, &[60, 100]);
        let c = pf(pick_f(rng, &[0.7, 0.8]));
        let b = ch(rng, &[10, 20]);
        st = spec(
            format!("Vol squeeze {n}/{m} + {b}-bar breakout"),
            "Volatility compression precedes expansion; trade the direction of the breakout.",
        );
        let squeeze = format!("lag(stdev(ret,{n}),1) < lag(stdev(ret,{m}),1) * {c}");
        put(
            &mut st,
            "entry_long",
            format!("{squeeze} and close > lag(highest(close,{b}),1)"),
        );
        put(&mut st, "exit_long", format!("close < sma(close,{b})"));
        if short {
            put(
                &mut st,
                "entry_short",
                format!("{squeeze} and close < lag(lowest(close,{b}),1)"),
            );
            put(&mut st, "exit_short", format!("close > sma(close,{b})"));
        }
    } else {
        let n = ch(rng, &[20, 50]);
        let k = pf(pick_f(rng, &[1.0, 1.5, 2.0]));
        st = spec(
            format!("ATR channel breakout ({n}, {k}x)"),
            "A move of more than k ATRs from the mean is an impulse that tends to continue.",
        );
        put(
            &mut st,
            "entry_long",
            format!("close > ema(close,{n}) + {k} * atr(14)"),
        );
        put(&mut st, "exit_long", format!("close < ema(close,{n})"));
        if short {
            put(
                &mut st,
                "entry_short",
                format!("close < ema(close,{n}) - {k} * atr(14)"),
            );
            put(&mut st, "exit_short", format!("close > ema(close,{n})"));
        }
    }
    let sl = opt_f(rng, &[None, Some(0.06), Some(0.1)]);
    put(&mut st, "stop_loss", sl);
    st
}

fn round_to(v: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    (v * f).round_ties_even() / f
}

fn fair_value(rng: &mut Rand, short: bool, brief: &Value) -> Spec {
    let hl = match brief["market_character"]["half_life_bars"].as_f64() {
        Some(v) if v != 0.0 => v,
        _ => 30.0,
    };
    let base = if hl.is_infinite() || hl > 120.0 {
        60
    } else {
        20i64.max(((hl * 2.0 / 10.0).round_ties_even() as i64) * 10)
    };
    let mut st;
    match rng.random_range(0..3) {
        0 => {
            let n = ch(rng, &[base, 40, 60, 100]);
            let z = pf(pick_f(rng, &[1.5, 2.0, 2.5]));
            st = spec(
                format!("Fair-value gap({n}) at {z} sigma"),
                "Price far below its regression fair value is mispriced and converges back.",
            );
            put(&mut st, "entry_long", format!("fv_gap(close,{n}) < -{z}"));
            put(&mut st, "exit_long", format!("fv_gap(close,{n}) > 0"));
            if short {
                put(&mut st, "entry_short", format!("fv_gap(close,{n}) > {z}"));
                put(&mut st, "exit_short", format!("fv_gap(close,{n}) < 0"));
            }
        }
        1 => {
            let n = ch(rng, &[20, 50]);
            let d = pick_f(rng, &[0.03, 0.05, 0.08]);
            st = spec(
                format!("VWAP({n}) discount {}%", (d * 100.0).round_ties_even()),
                "Deep discounts to volume-weighted value attract buyers.",
            );
            put(
                &mut st,
                "entry_long",
                format!("close < vwap({n}) * {}", pf(round_to(1.0 - d, 3))),
            );
            put(&mut st, "exit_long", format!("close > vwap({n})"));
            if short {
                put(
                    &mut st,
                    "entry_short",
                    format!("close > vwap({n}) * {}", pf(round_to(1.0 + d, 3))),
                );
                put(&mut st, "exit_short", format!("close < vwap({n})"));
            }
        }
        _ => {
            let n = ch(rng, &[50, 100]);
            let k = pf(pick_f(rng, &[2.0, 3.0]));
            st = spec(
                format!("Fair value ({n}) - {k} ATR"),
                "Volatility-scaled mispricing vs trend fair value.",
            );
            put(
                &mut st,
                "entry_long",
                format!("close < fair_value(close,{n}) - {k} * atr(14)"),
            );
            put(
                &mut st,
                "exit_long",
                format!("close > fair_value(close,{n})"),
            );
            if short {
                put(
                    &mut st,
                    "entry_short",
                    format!("close > fair_value(close,{n}) + {k} * atr(14)"),
                );
                put(
                    &mut st,
                    "exit_short",
                    format!("close < fair_value(close,{n})"),
                );
            }
        }
    }
    let mh = opt_i(rng, &[None, Some(20), Some(40)]);
    put(&mut st, "max_hold_bars", mh);
    let sl = opt_f(rng, &[None, Some(0.08), Some(0.12)]);
    put(&mut st, "stop_loss", sl);
    st
}

fn regime(rng: &mut Rand, short: bool) -> Spec {
    let mut st;
    match rng.random_range(0..3) {
        0 => {
            let n = ch(rng, &[100, 200]);
            let m = ch(rng, &[10, 20]);
            let z = pf(pick_f(rng, &[1.0, 1.5, 2.0]));
            st = spec(
                format!("Buy-the-dip in uptrend (SMA{n}, z{m}<-{z})"),
                "In confirmed uptrends, pullbacks are bought; outside them, stay flat.",
            );
            put(
                &mut st,
                "entry_long",
                format!("close > sma(close,{n}) and zscore(close,{m}) < -{z}"),
            );
            put(&mut st, "exit_long", format!("zscore(close,{m}) > 0"));
            if short {
                put(
                    &mut st,
                    "entry_short",
                    format!("close < sma(close,{n}) and zscore(close,{m}) > {z}"),
                );
                put(&mut st, "exit_short", format!("zscore(close,{m}) < 0"));
            }
        }
        1 => {
            let a = ch(rng, &[20, 25, 30]);
            let n = ch(rng, &[20, 50]);
            st = spec(
                format!("ADX>{a} trend regime follow (EMA{n})"),
                "Follow trends only when the regime is strongly trending; sit out chop.",
            );
            put(
                &mut st,
                "entry_long",
                format!("adx(14) > {a} and close > ema(close,{n}) and rising(ema(close,{n}),5)"),
            );
            put(&mut st, "exit_long", format!("close < ema(close,{n})"));
            if short {
                put(
                    &mut st,
                    "entry_short",
                    format!(
                        "adx(14) > {a} and close < ema(close,{n}) and falling(ema(close,{n}),5)"
                    ),
                );
                put(&mut st, "exit_short", format!("close > ema(close,{n})"));
            }
        }
        _ => {
            let n = ch(rng, &[50, 100]);
            st = spec(
                format!("Calm-uptrend carry (SMA{n})"),
                "Low-volatility uptrends have the best risk-adjusted drift.",
            );
            put(
                &mut st,
                "entry_long",
                format!("close > sma(close,{n}) and stdev(ret,20) < stdev(ret,100)"),
            );
            put(
                &mut st,
                "exit_long",
                format!("close < sma(close,{n}) or stdev(ret,20) > stdev(ret,100) * 1.5"),
            );
        }
    }
    let sl = opt_f(rng, &[None, Some(0.06), Some(0.1)]);
    put(&mut st, "stop_loss", sl);
    st
}

fn seasonality(rng: &mut Rand, short: bool, brief: &Value) -> Spec {
    let empty = Map::new();
    let seas = brief["seasonality"].as_object().unwrap_or(&empty);
    let abs_t = |v: &Value| v["t_stat"].as_f64().unwrap_or(0.0).abs();
    let mut ranked: Vec<(&String, &Value)> = seas.iter().collect();
    ranked.sort_by(|a, b| abs_t(b.1).total_cmp(&abs_t(a.1)));
    const NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    if let Some(&(key, _)) = ranked.first() {
        if let Some(day) = NAMES.iter().position(|d| d == key) {
            let (name, stats) = ranked[rng.random_range(0..2).min(ranked.len() - 1)];
            let day = NAMES.iter().position(|d| d == name).unwrap_or(day);
            let long = stats["mean_bps"].as_f64().unwrap_or(0.0) >= 0.0 || !short;
            let mut prev = (day + 6) % 7;
            if !matches!(brief["source"].as_str(), Some("binance" | "ajaib")) && day == 0 {
                prev = 4; // Friday close -> Monday
            }
            let side = if long { "entry_long" } else { "entry_short" };
            let n = ch(rng, &[50, 100, 200]);
            let filt = if long && rng.random::<f64>() < 0.5 {
                format!(" and close > sma(close,{n})")
            } else {
                String::new()
            };
            let mut st = spec(
                format!("{name} effect ({})", if long { "long" } else { "short" }),
                format!(
                    "{name} returns show a persistent calendar bias (t={}).",
                    py_str(&t_stat(stats))
                ),
            );
            put(&mut st, side, format!("dow == {prev}{filt}"));
            put(&mut st, "max_hold_bars", 1);
            return st;
        }
        if let Ok(h) = key.get(..2).unwrap_or("").parse::<i64>() {
            let mut st = spec(
                format!("{h:02}h session drift"),
                "Intraday session flow creates a time-of-day drift.",
            );
            put(
                &mut st,
                "entry_long",
                format!("hour == {}", (h - 1).rem_euclid(24)),
            );
            put(&mut st, "max_hold_bars", 1);
            return st;
        }
    }
    regime(rng, short)
}

/// Is the digit run starting at `i` a standalone number (not part of an identifier or a decimal tail)?
fn num_end(b: &[u8], i: usize) -> Option<usize> {
    if !b[i].is_ascii_digit()
        || (i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'.'))
    {
        return None;
    }
    let mut j = i;
    while j < b.len() && b[j].is_ascii_digit() {
        j += 1;
    }
    if j + 1 < b.len() && b[j] == b'.' && b[j + 1].is_ascii_digit() {
        j += 1;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
    }
    Some(j)
}

fn is_fixed_literal(prefix: &str) -> bool {
    let p = prefix.trim_end();
    p.strip_suffix("==").is_some_and(|p| {
        let p = p.trim_end();
        ["dow", "hour", "month"].iter().any(|w| p.ends_with(w))
    })
}

/// Re-tune numeric literals. The same literal maps to the same new value across all rules of a strategy,
/// so `zscore(close,10)` in entry and exit stays consistent.
fn mutate_expr(expr: &str, rng: &mut Rand, mapping: &mut HashMap<String, String>) -> String {
    let b = expr.as_bytes();
    let mut out = String::with_capacity(expr.len());
    let mut i = 0;
    while i < b.len() {
        let Some(j) = num_end(b, i) else {
            let c = expr[i..].chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
            continue;
        };
        let txt = &expr[i..j];
        if is_fixed_literal(&expr[..i]) {
            out.push_str(txt);
        } else if let Some(new) = mapping.get(txt) {
            out.push_str(new);
        } else {
            let new = if txt.contains('.') {
                let mut v: f64 = txt.parse().unwrap();
                v *= if 0.5 < v && v < 1.5 {
                    rng.random_range(0.98..1.02)
                } else {
                    rng.random_range(0.8..1.25)
                };
                pf(round_to(v, if 0.5 < v && v < 1.5 { 3 } else { 2 }))
            } else {
                let v: i64 = txt.parse().unwrap_or(i64::MAX);
                if v <= 1 {
                    txt.to_string()
                } else {
                    ((v as f64 * rng.random_range(0.7..1.4)).round_ties_even() as i64)
                        .clamp(2, 400)
                        .to_string()
                }
            };
            mapping.insert(txt.to_string(), new.clone());
            out.push_str(&new);
        }
        i = j;
    }
    out
}

fn truthy_str(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(|s| !s.is_empty())
}

pub fn mutate(spec: &Value, rng: &mut Rand) -> Spec {
    let mut child = Spec::new();
    for k in [
        "entry_long",
        "exit_long",
        "entry_short",
        "exit_short",
        "stop_loss",
        "take_profit",
        "max_hold_bars",
    ] {
        child.insert(k.into(), spec.get(k).cloned().unwrap_or(Value::Null));
    }
    let roll: f64 = rng.random();
    let how = if roll < 0.6 {
        let mut mapping = HashMap::new();
        for k in ["entry_long", "exit_long", "entry_short", "exit_short"] {
            if let Some(e) = child[k]
                .as_str()
                .filter(|e| !e.is_empty())
                .map(String::from)
            {
                child.insert(k.into(), Value::String(mutate_expr(&e, rng, &mut mapping)));
            }
        }
        "re-tuned parameters".to_string()
    } else if roll < 0.75
        && truthy_str(child.get("entry_long"))
        && truthy_str(child.get("entry_short"))
    {
        let side = ch(rng, &["long", "short"]);
        child.insert(format!("entry_{side}"), Value::Null);
        child.insert(format!("exit_{side}"), Value::Null);
        format!("dropped the {side} side")
    } else if roll < 0.9 {
        let n = ch(rng, &[100, 200]);
        if let Some(e) = child["entry_long"]
            .as_str()
            .filter(|e| !e.is_empty())
            .map(String::from)
        {
            child.insert(
                "entry_long".into(),
                format!("({e}) and close > sma(close,{n})").into(),
            );
        }
        if let Some(e) = child["entry_short"]
            .as_str()
            .filter(|e| !e.is_empty())
            .map(String::from)
        {
            child.insert(
                "entry_short".into(),
                format!("({e}) and close < sma(close,{n})").into(),
            );
        }
        format!("added SMA{n} regime filter")
    } else {
        let sl = ch(rng, &[0.04, 0.06, 0.08, 0.12]);
        child.insert("stop_loss".into(), sl.into());
        let mh = opt_i(rng, &[None, Some(10), Some(20), Some(40)]);
        child.insert("max_hold_bars".into(), mh);
        "new risk management".to_string()
    };
    let name = spec
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("strategy");
    let base: String = match (name.ends_with(']'), name.find('[')) {
        (true, Some(i)) => name[..i].trim_end().to_string(),
        _ => name.to_string(),
    }
    .chars()
    .take(70)
    .collect();
    child.insert("name".into(), format!("{base} [{how}]").into());
    let thesis = spec.get("thesis").and_then(Value::as_str).unwrap_or("");
    let parent_thesis = thesis
        .strip_prefix("Evolved from a leader: ")
        .and_then(|r| r.split_once(". ").filter(|(head, _)| !head.contains('.')))
        .map_or(thesis, |(_, tail)| tail);
    let tail: String = parent_thesis.chars().take(200).collect();
    child.insert(
        "thesis".into(),
        format!("Evolved from a leader: {how}. {tail}").into(),
    );
    child
}

pub struct OfflineProvider {
    seed: Option<u64>,
    /// Simulated LLM think-time in seconds (live demo visuals).
    latency: Option<(f64, f64)>,
    usage: Mutex<Usage>,
}

impl OfflineProvider {
    pub fn new(seed: Option<u64>) -> Self {
        OfflineProvider {
            seed,
            latency: None,
            usage: Mutex::new(Usage::default()),
        }
    }

    pub fn with_latency(mut self, min_s: f64, max_s: f64) -> Self {
        self.latency = Some((min_s, max_s));
        self
    }

    pub fn generate(&self, meta: &Meta) -> Vec<Value> {
        let persona = if meta.persona.is_empty() {
            "momentum_hunter"
        } else {
            &meta.persona
        };
        let n = if meta.n == 0 { 5 } else { meta.n };
        let base_seed = self
            .seed
            .unwrap_or_else(|| rand::rng().random_range(0..1u64 << 30));
        let key = format!(
            "{base_seed}:{persona}:{}:{}",
            meta.generation,
            meta.brief["symbol"].as_str().unwrap_or("None")
        );
        let digest = Sha256::digest(key.as_bytes());
        let mut rng = Rand::seed_from_u64(u64::from_le_bytes(digest[..8].try_into().unwrap()));
        let (short, brief) = (meta.allow_short, &meta.brief);
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            if !meta.leaders.is_empty() && (persona == "evolver" || rng.random::<f64>() < 0.4) {
                let parent = &meta.leaders[rng.random_range(0..meta.leaders.len())];
                let mut child = mutate(parent.get("spec").unwrap_or(parent), &mut rng);
                child.insert(
                    "parent_id".into(),
                    parent.get("id").cloned().unwrap_or(Value::Null),
                );
                out.push(Value::Object(child));
                continue;
            }
            let st = match persona {
                "momentum_hunter" => momentum(&mut rng, short),
                "mean_reversion_sniper" => mean_reversion(&mut rng, short, brief),
                "volatility_breakout" => vol_breakout(&mut rng, short),
                "fair_value_arbitrageur" => fair_value(&mut rng, short, brief),
                "regime_switcher" => regime(&mut rng, short),
                "seasonality_miner" => seasonality(&mut rng, short, brief),
                _ => match rng.random_range(0..4) {
                    0 => momentum(&mut rng, short),
                    1 => mean_reversion(&mut rng, short, &json!({})),
                    2 => vol_breakout(&mut rng, short),
                    _ => regime(&mut rng, short),
                },
            };
            out.push(Value::Object(st));
        }
        out
    }
}

#[async_trait]
impl LlmProvider for OfflineProvider {
    fn name(&self) -> &str {
        "offline"
    }

    fn model(&self) -> &str {
        "quant-templates-v1"
    }

    fn usage(&self) -> Usage {
        *self.usage.lock()
    }

    async fn complete(&self, _system: &str, _user: &str, meta: &Meta) -> LlmResult<String> {
        self.usage.lock().calls += 1;
        if let Some((lo, hi)) = self.latency {
            // separate RNG: same ideas with or without latency
            let secs = rand::rng().random_range(lo..=hi.max(lo));
            tokio::time::sleep(Duration::from_secs_f64(secs)).await;
        }
        Ok(json!({"strategies": self.generate(meta)}).to_string())
    }
}
