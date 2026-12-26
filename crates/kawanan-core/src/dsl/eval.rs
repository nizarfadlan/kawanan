//! Function table and evaluator (port of `dsl/expr.py` FUNCTIONS / `Evaluator`).
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use chrono::Datelike;

use super::indicators as ind;
use super::parse::{ArgExpr, BinOp, CallExpr, Cmp, Expr, ExprError, VARIABLES, Var, parse};
use crate::bars::Bars;

/// Value of a (sub)expression: scalar or per-bar series, numeric or boolean (numpy dtype analogue).
#[derive(Debug, Clone)]
pub enum Val {
    S(f64),
    SB(bool),
    A(Arc<[f64]>),
    B(Arc<[bool]>),
}

pub enum Arg<'a> {
    S(&'a [f64]),
    I(usize),
    F(f64),
}

type FnImpl = fn(&Bars, &[Arg<'_>]) -> Val;

pub struct FnSpec {
    pub name: &'static str,
    /// one char per arg: s=series expr, i=int period, f=float constant
    pub args: &'static str,
    pub doc: &'static str,
    pub f: FnImpl,
}

fn s<'a>(a: &'a [Arg<'a>], i: usize) -> &'a [f64] {
    match &a[i] {
        Arg::S(x) => x,
        _ => unreachable!(),
    }
}
fn iv(a: &[Arg], i: usize) -> usize {
    match a[i] {
        Arg::I(x) => x,
        _ => unreachable!(),
    }
}
fn fv(a: &[Arg], i: usize) -> f64 {
    match a[i] {
        Arg::F(x) => x,
        _ => unreachable!(),
    }
}
fn arr(v: Vec<f64>) -> Val {
    Val::A(v.into())
}
fn barr(v: Vec<bool>) -> Val {
    Val::B(v.into())
}
fn truthy(v: f64) -> bool {
    v != 0.0 && !v.is_nan()
}
fn zip(a: &[f64], b: &[f64], f: impl Fn(f64, f64) -> f64) -> Vec<f64> {
    a.iter().zip(b).map(|(x, y)| f(*x, *y)).collect()
}
fn bb(x: &[f64], n: usize, k: f64, sign: f64) -> Vec<f64> {
    let m = ind::rolling_mean(x, n);
    let sd = ind::rolling_std(x, n);
    (0..x.len()).map(|i| m[i] + sign * k * sd[i]).collect()
}
fn macd(x: &[f64], f: usize, sl: usize) -> Vec<f64> {
    zip(&ind::ema(x, f), &ind::ema(x, sl), |a, b| a - b)
}

#[allow(unused_variables)]
pub static FUNCTIONS: &[FnSpec] = &[
    FnSpec {
        name: "sma",
        args: "si",
        doc: "simple moving average",
        f: |b, a| arr(ind::sma(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "ema",
        args: "si",
        doc: "exponential moving average",
        f: |b, a| arr(ind::ema(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "wilder",
        args: "si",
        doc: "Wilder smoothing",
        f: |b, a| arr(ind::wilder_smooth(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "rsi",
        args: "si",
        doc: "relative strength index 0-100",
        f: |b, a| arr(ind::wilder_rsi(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "zscore",
        args: "si",
        doc: "rolling z-score",
        f: |b, a| arr(ind::zscore(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "roc",
        args: "si",
        doc: "rate of change (fraction)",
        f: |b, a| arr(ind::roc(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "pct_rank",
        args: "si",
        doc: "percentile rank in window 0-1",
        f: |b, a| arr(ind::rolling_pct_rank(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "macd",
        args: "sii",
        doc: "MACD line ema(fast)-ema(slow)",
        f: |b, a| arr(macd(s(a, 0), iv(a, 1), iv(a, 2))),
    },
    FnSpec {
        name: "macd_signal",
        args: "siii",
        doc: "MACD signal line",
        f: |b, a| arr(ind::ema(&macd(s(a, 0), iv(a, 1), iv(a, 2)), iv(a, 3))),
    },
    FnSpec {
        name: "stoch_k",
        args: "i",
        doc: "stochastic %K 0-100",
        f: |b, a| arr(ind::stoch_k(&b.high, &b.low, &b.close, iv(a, 0))),
    },
    FnSpec {
        name: "adx",
        args: "i",
        doc: "trend strength 0-100",
        f: |b, a| arr(ind::adx(&b.high, &b.low, &b.close, iv(a, 0))),
    },
    FnSpec {
        name: "stdev",
        args: "si",
        doc: "rolling standard deviation",
        f: |b, a| arr(ind::rolling_std(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "atr",
        args: "i",
        doc: "average true range",
        f: |b, a| arr(ind::atr(&b.high, &b.low, &b.close, iv(a, 0))),
    },
    FnSpec {
        name: "highest",
        args: "si",
        doc: "rolling max (includes current bar)",
        f: |b, a| arr(ind::rolling_max(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "lowest",
        args: "si",
        doc: "rolling min (includes current bar)",
        f: |b, a| arr(ind::rolling_min(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "bb_upper",
        args: "sif",
        doc: "Bollinger upper band",
        f: |b, a| arr(bb(s(a, 0), iv(a, 1), fv(a, 2), 1.0)),
    },
    FnSpec {
        name: "bb_lower",
        args: "sif",
        doc: "Bollinger lower band",
        f: |b, a| arr(bb(s(a, 0), iv(a, 1), fv(a, 2), -1.0)),
    },
    FnSpec {
        name: "fair_value",
        args: "si",
        doc: "rolling regression fair value",
        f: |b, a| arr(ind::fair_value(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "fv_gap",
        args: "si",
        doc: "mispricing z-score vs fair value",
        f: |b, a| arr(ind::fv_gap(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "linreg_slope",
        args: "si",
        doc: "rolling regression slope",
        f: |b, a| arr(ind::rolling_linreg(s(a, 0), iv(a, 1), true)),
    },
    FnSpec {
        name: "vwap",
        args: "i",
        doc: "rolling volume-weighted average price",
        f: |b, a| {
            let p: Vec<f64> = (0..b.len())
                .map(|i| (b.high[i] + b.low[i] + b.close[i]) / 3.0)
                .collect();
            arr(ind::rolling_vwap(&p, &b.volume, iv(a, 0)))
        },
    },
    FnSpec {
        name: "lag",
        args: "si",
        doc: "value n bars ago",
        f: |b, a| arr(ind::lag(s(a, 0), iv(a, 1))),
    },
    FnSpec {
        name: "diff",
        args: "si",
        doc: "x - lag(x,n)",
        f: |b, a| arr(zip(s(a, 0), &ind::lag(s(a, 0), iv(a, 1)), |x, l| x - l)),
    },
    FnSpec {
        name: "rising",
        args: "si",
        doc: "x > lag(x,n)",
        f: |b, a| {
            barr(
                s(a, 0)
                    .iter()
                    .zip(ind::lag(s(a, 0), iv(a, 1)))
                    .map(|(x, l)| *x > l)
                    .collect(),
            )
        },
    },
    FnSpec {
        name: "falling",
        args: "si",
        doc: "x < lag(x,n)",
        f: |b, a| {
            barr(
                s(a, 0)
                    .iter()
                    .zip(ind::lag(s(a, 0), iv(a, 1)))
                    .map(|(x, l)| *x < l)
                    .collect(),
            )
        },
    },
    FnSpec {
        name: "streak",
        args: "si",
        doc: "condition true for each of the last n bars",
        f: |b, a| {
            let c: Vec<f64> = s(a, 0).iter().map(|v| truthy(*v) as u8 as f64).collect();
            barr(
                ind::rolling_mean(&c, iv(a, 1))
                    .iter()
                    .map(|v| *v >= 1.0 - 1e-12)
                    .collect(),
            )
        },
    },
    FnSpec {
        name: "cross_above",
        args: "ss",
        doc: "a crosses above b on this bar",
        f: |b, a| {
            let (x, y) = (s(a, 0), s(a, 1));
            let (lx, ly) = (ind::lag(x, 1), ind::lag(y, 1));
            barr(
                (0..x.len())
                    .map(|i| x[i] > y[i] && lx[i] <= ly[i])
                    .collect(),
            )
        },
    },
    FnSpec {
        name: "cross_below",
        args: "ss",
        doc: "a crosses below b on this bar",
        f: |b, a| {
            let (x, y) = (s(a, 0), s(a, 1));
            let (lx, ly) = (ind::lag(x, 1), ind::lag(y, 1));
            barr(
                (0..x.len())
                    .map(|i| x[i] < y[i] && lx[i] >= ly[i])
                    .collect(),
            )
        },
    },
    FnSpec {
        name: "abs",
        args: "s",
        doc: "absolute value",
        f: |b, a| arr(s(a, 0).iter().map(|v| v.abs()).collect()),
    },
    FnSpec {
        name: "log",
        args: "s",
        doc: "natural log",
        f: |b, a| {
            arr(s(a, 0)
                .iter()
                .map(|v| if v.ln().is_finite() { v.ln() } else { f64::NAN })
                .collect())
        },
    },
    FnSpec {
        name: "max",
        args: "ss",
        doc: "element-wise max",
        f: |b, a| arr(zip(s(a, 0), s(a, 1), f64::max)),
    },
    FnSpec {
        name: "min",
        args: "ss",
        doc: "element-wise min",
        f: |b, a| arr(zip(s(a, 0), s(a, 1), f64::min)),
    },
];

pub fn lookup(name: &str) -> Option<&'static FnSpec> {
    FUNCTIONS.iter().find(|f| f.name == name)
}

/// Human/LLM-readable language reference (injected into agent prompts).
pub fn reference() -> String {
    let vars: Vec<String> = VARIABLES
        .iter()
        .map(|(k, v, _)| format!("{k} ({v})"))
        .collect();
    let mut lines = vec![
        format!("VARIABLES: {}", vars.join(", ")),
        "FUNCTIONS:".to_string(),
    ];
    for f in FUNCTIONS {
        let sig: Vec<&str> = f
            .args
            .chars()
            .map(|c| match c {
                's' => "x",
                'i' => "n",
                _ => "k",
            })
            .collect();
        lines.push(format!("  {}({}) - {}", f.name, sig.join(", "), f.doc));
    }
    lines.push("OPERATORS: + - * /  < <= > >= == !=  and or not  (parentheses allowed)".into());
    lines.push(
        "RULES: periods (n) must be integer literals 1..1000; no other syntax is allowed.".into(),
    );
    lines.join("\n")
}

// ---------------------------------------------------------------- Val helpers

enum Op<'a> {
    Sc(f64),
    Sl(Cow<'a, [f64]>),
}
enum BOp<'a> {
    Sc(bool),
    Sl(Cow<'a, [bool]>),
}

impl Val {
    fn num(&self) -> Op<'_> {
        match self {
            Val::S(v) => Op::Sc(*v),
            Val::SB(b) => Op::Sc(*b as u8 as f64),
            Val::A(a) => Op::Sl(Cow::Borrowed(a)),
            Val::B(b) => Op::Sl(Cow::Owned(b.iter().map(|x| *x as u8 as f64).collect())),
        }
    }
    fn boolean(&self) -> BOp<'_> {
        match self {
            Val::S(v) => BOp::Sc(truthy(*v)),
            Val::SB(b) => BOp::Sc(*b),
            Val::A(a) => BOp::Sl(Cow::Owned(a.iter().map(|v| truthy(*v)).collect())),
            Val::B(b) => BOp::Sl(Cow::Borrowed(b)),
        }
    }
    /// Series of floats of length n (scalars broadcast; booleans become 0/1).
    pub fn to_series(&self, n: usize) -> Arc<[f64]> {
        match self {
            Val::A(a) => a.clone(),
            v => match v.num() {
                Op::Sc(x) => vec![x; n].into(),
                Op::Sl(c) => c.into_owned().into(),
            },
        }
    }
    /// Series of bools (numpy `_as_bool`), scalars broadcast to n.
    pub fn to_bool_series(&self, n: usize) -> Arc<[bool]> {
        match self {
            Val::B(b) => b.clone(),
            v => match v.boolean() {
                BOp::Sc(x) => vec![x; n].into(),
                BOp::Sl(c) => c.into_owned().into(),
            },
        }
    }
}

fn zip_f(a: &Val, b: &Val, f: impl Fn(f64, f64) -> f64) -> Val {
    match (a.num(), b.num()) {
        (Op::Sc(x), Op::Sc(y)) => Val::S(f(x, y)),
        (Op::Sc(x), Op::Sl(y)) => arr(y.iter().map(|y| f(x, *y)).collect()),
        (Op::Sl(x), Op::Sc(y)) => arr(x.iter().map(|x| f(*x, y)).collect()),
        (Op::Sl(x), Op::Sl(y)) => arr(x.iter().zip(y.iter()).map(|(x, y)| f(*x, *y)).collect()),
    }
}

fn zip_cmp(a: &Val, b: &Val, f: impl Fn(f64, f64) -> bool) -> Val {
    match (a.num(), b.num()) {
        (Op::Sc(x), Op::Sc(y)) => Val::SB(f(x, y)),
        (Op::Sc(x), Op::Sl(y)) => barr(y.iter().map(|y| f(x, *y)).collect()),
        (Op::Sl(x), Op::Sc(y)) => barr(x.iter().map(|x| f(*x, y)).collect()),
        (Op::Sl(x), Op::Sl(y)) => barr(x.iter().zip(y.iter()).map(|(x, y)| f(*x, *y)).collect()),
    }
}

fn zip_b(a: &Val, b: &Val, f: impl Fn(bool, bool) -> bool) -> Val {
    match (a.boolean(), b.boolean()) {
        (BOp::Sc(x), BOp::Sc(y)) => Val::SB(f(x, y)),
        (BOp::Sc(x), BOp::Sl(y)) => barr(y.iter().map(|y| f(x, *y)).collect()),
        (BOp::Sl(x), BOp::Sc(y)) => barr(x.iter().map(|x| f(*x, y)).collect()),
        (BOp::Sl(x), BOp::Sl(y)) => barr(x.iter().zip(y.iter()).map(|(x, y)| f(*x, *y)).collect()),
    }
}

/// numpy.isclose defaults (rtol=1e-5, atol=1e-8).
pub fn isclose(a: f64, b: f64) -> bool {
    if a == b {
        return true;
    }
    if !a.is_finite() || !b.is_finite() {
        return false;
    }
    (a - b).abs() <= 1e-8 + 1e-5 * b.abs()
}

// ---------------------------------------------------------------- Evaluator

/// Evaluates expressions on one dataset with an indicator cache shared by all strategies.
/// All methods take `&self` (interior mutexes), so one evaluator can be shared across threads.
pub struct Evaluator<'a> {
    bars: &'a Bars,
    n: usize,
    cache: Mutex<HashMap<String, Val>>,
    vars: Mutex<HashMap<Var, Arc<[f64]>>>,
    conditions: Mutex<HashMap<String, Arc<[bool]>>>,
}

impl<'a> Evaluator<'a> {
    pub fn new(bars: &'a Bars) -> Self {
        Self {
            bars,
            n: bars.len(),
            cache: Default::default(),
            vars: Default::default(),
            conditions: Default::default(),
        }
    }

    pub fn bars(&self) -> &'a Bars {
        self.bars
    }

    pub fn var(&self, v: Var) -> Arc<[f64]> {
        if let Some(x) = self.vars.lock().unwrap().get(&v) {
            return x.clone();
        }
        let b = self.bars;
        let n = self.n;
        let out: Vec<f64> = match v {
            Var::Open => b.open.clone(),
            Var::High => b.high.clone(),
            Var::Low => b.low.clone(),
            Var::Close => b.close.clone(),
            Var::Volume => b.volume.clone(),
            Var::Hl2 => (0..n).map(|i| (b.high[i] + b.low[i]) / 2.0).collect(),
            Var::Hlc3 => (0..n)
                .map(|i| (b.high[i] + b.low[i] + b.close[i]) / 3.0)
                .collect(),
            Var::Ret => (0..n)
                .map(|i| {
                    if i == 0 {
                        f64::NAN
                    } else {
                        b.close[i] / b.close[i - 1] - 1.0
                    }
                })
                .collect(),
            Var::Dow => {
                b.ts.iter()
                    .map(|t| (t.div_euclid(86_400_000) + 3).rem_euclid(7) as f64)
                    .collect()
            }
            Var::Hour => {
                b.ts.iter()
                    .map(|t| t.div_euclid(3_600_000).rem_euclid(24) as f64)
                    .collect()
            }
            Var::Month => {
                b.ts.iter()
                    .map(|t| {
                        chrono::DateTime::from_timestamp_millis(*t)
                            .map(|d| d.month() as f64)
                            .unwrap_or(f64::NAN)
                    })
                    .collect()
            }
        };
        let out: Arc<[f64]> = out.into();
        self.vars.lock().unwrap().insert(v, out.clone());
        out
    }

    /// Evaluate to a per-bar value (scalars broadcast).
    pub fn eval(&self, expr: &str) -> Result<Val, ExprError> {
        let p = parse(expr)?;
        Ok(match self.eval_expr(&p.expr) {
            Val::S(x) => arr(vec![x; self.n]),
            Val::SB(x) => barr(vec![x; self.n]),
            v => v,
        })
    }

    /// Evaluate to a float series (booleans as 0/1).
    pub fn eval_f64(&self, expr: &str) -> Result<Arc<[f64]>, ExprError> {
        Ok(self.eval(expr)?.to_series(self.n))
    }

    /// Boolean condition series; `None` for a missing/blank expression.
    pub fn condition(&self, expr: &str) -> Result<Option<Arc<[bool]>>, ExprError> {
        if expr.trim().is_empty() {
            return Ok(None);
        }
        if let Some(h) = self.conditions.lock().unwrap().get(expr) {
            return Ok(Some(h.clone()));
        }
        let hit = self.eval(expr)?.to_bool_series(self.n);
        let mut c = self.conditions.lock().unwrap();
        if c.len() > 20000 {
            c.clear();
        }
        c.insert(expr.to_string(), hit.clone());
        Ok(Some(hit))
    }

    fn eval_expr(&self, e: &Expr) -> Val {
        match e {
            Expr::Const(v) => Val::S(*v),
            Expr::Var(v) => Val::A(self.var(*v)),
            Expr::BoolOp { and, vals } => {
                let mut it = vals.iter().map(|v| self.eval_expr(v));
                let mut out = it.next().unwrap();
                for v in it {
                    out = if *and {
                        zip_b(&out, &v, |a, b| a && b)
                    } else {
                        zip_b(&out, &v, |a, b| a || b)
                    };
                }
                out
            }
            Expr::Not(x) => {
                let v = self.eval_expr(x);
                zip_b(&v, &v, |a, _| !a)
            }
            Expr::Neg(x) => match self.eval_expr(x).num() {
                Op::Sc(v) => Val::S(-v),
                Op::Sl(c) => arr(c.iter().map(|v| -v).collect()),
            },
            Expr::Pos(x) => self.eval_expr(x),
            Expr::Bin(op, a, b) => {
                let (a, b) = (self.eval_expr(a), self.eval_expr(b));
                let f: fn(f64, f64) -> f64 = match op {
                    BinOp::Add => |x, y| x + y,
                    BinOp::Sub => |x, y| x - y,
                    BinOp::Mul => |x, y| x * y,
                    BinOp::Div => |x, y| x / y,
                };
                match zip_f(&a, &b, f) {
                    Val::A(r) => arr(r
                        .iter()
                        .map(|v| if v.is_finite() { *v } else { f64::NAN })
                        .collect()),
                    v => v,
                }
            }
            Expr::Cmp(first, rest) => {
                let mut left = self.eval_expr(first);
                let mut result: Option<Val> = None;
                for (op, comp) in rest {
                    let right = self.eval_expr(comp);
                    let r = match op {
                        Cmp::Lt => zip_cmp(&left, &right, |a, b| a < b),
                        Cmp::Le => zip_cmp(&left, &right, |a, b| a <= b),
                        Cmp::Gt => zip_cmp(&left, &right, |a, b| a > b),
                        Cmp::Ge => zip_cmp(&left, &right, |a, b| a >= b),
                        Cmp::Eq => zip_cmp(&left, &right, isclose),
                        Cmp::Ne => zip_cmp(&left, &right, |a, b| {
                            !isclose(a, b) && !a.is_nan() && !b.is_nan()
                        }),
                    };
                    result = Some(match result {
                        None => r,
                        Some(prev) => zip_b(&prev, &r, |a, b| a && b),
                    });
                    left = right;
                }
                result.unwrap()
            }
            Expr::Call(c) => self.call(c),
        }
    }

    fn call(&self, c: &CallExpr) -> Val {
        if let Some(h) = self.cache.lock().unwrap().get(&c.key) {
            return h.clone();
        }
        let series: Vec<Option<Arc<[f64]>>> = c
            .args
            .iter()
            .map(|a| match a {
                ArgExpr::S(e) => Some(self.eval_expr(e).to_series(self.n)),
                _ => None,
            })
            .collect();
        let args: Vec<Arg> = c
            .args
            .iter()
            .zip(&series)
            .map(|(a, s)| match a {
                ArgExpr::S(_) => Arg::S(s.as_ref().unwrap()),
                ArgExpr::I(i) => Arg::I(*i),
                ArgExpr::F(f) => Arg::F(*f),
            })
            .collect();
        let res = (c.spec.f)(self.bars, &args);
        self.cache
            .lock()
            .unwrap()
            .insert(c.key.clone(), res.clone());
        res
    }
}
