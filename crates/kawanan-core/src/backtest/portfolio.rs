//! Development-only portfolio selection and self-financing, frozen-allocation replay.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::cv::evaluate_cpcv;
use super::engine::{Signals, signals as single_signals};
use super::evaluate::{ComponentSizing, Evaluation};
use super::gate::{distinct_in_order, intersect_sorted};
use super::metrics::summarize;
use super::num::{digest, dot, mean, psum, var};
use super::pairs::{pair_decision, pair_signals, pair_simulate, take_rows};
use super::sizing::volatility_sizes;
use super::types::{
    AnyStrategy, BacktestConfig, BtError, GateConfig, PortfolioConfig, PortfolioSizingMode, Result,
    SizingMode, parse_strategy,
};
use crate::bars::Bars;
use crate::dsl::Evaluator;

fn digest_value(v: &Value) -> Result<String> {
    digest(v).map_err(BtError::value)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortfolioMember {
    pub key: String,
    pub symbol: String,
    pub kind: String,
    pub spec: Value,
    pub sizing: ComponentSizing,
}

fn one_d() -> String {
    "1d".into()
}
fn unknown() -> String {
    "unknown".into()
}
fn schema_v2() -> i64 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortfolioPlan {
    pub strategies: Vec<PortfolioMember>,
    pub capital_weights: BTreeMap<String, f64>,
    pub config: Value,
    pub development_end: i64,
    #[serde(default)]
    pub run_id: Option<i64>,
    #[serde(default = "unknown")]
    pub source: String,
    #[serde(default)]
    pub feed: Option<String>,
    #[serde(default)]
    pub adjustment: Option<String>,
    #[serde(default = "one_d")]
    pub interval: String,
    #[serde(default)]
    pub holdout_start: Option<i64>,
    #[serde(default)]
    pub holdout_end: Option<i64>,
    #[serde(default)]
    pub development_start: Option<i64>,
    #[serde(default)]
    pub validation: Value,
    #[serde(default)]
    pub eligible: bool,
    #[serde(default)]
    pub reasons: Vec<String>,
    #[serde(default)]
    pub target_weights: BTreeMap<String, f64>,
    #[serde(default)]
    pub component_contributions: BTreeMap<String, BTreeMap<String, f64>>,
    #[serde(skip)]
    pub timestamps: Vec<i64>,
    #[serde(skip)]
    pub component_returns: HashMap<String, Vec<f64>>,
    #[serde(default = "schema_v2")]
    pub schema_version: i64,
}

impl PortfolioPlan {
    pub fn selected_keys(&self) -> Vec<String> {
        self.strategies.iter().map(|m| m.key.clone()).collect()
    }

    pub fn is_cash(&self) -> bool {
        !self.capital_weights.values().any(|w| *w != 0.0)
    }

    fn identity(&self) -> Value {
        json!({
            "schema_version": self.schema_version,
            "strategies": self.strategies,
            "capital_weights": self.capital_weights,
            "config": self.config,
            "development_start": self.development_start,
            "development_end": self.development_end,
            "holdout_start": self.holdout_start,
            "holdout_end": self.holdout_end,
            "run_id": self.run_id,
            "source": self.source,
            "feed": self.feed,
            "adjustment": self.adjustment,
            "interval": self.interval,
        })
    }

    /// Content identity (first 24 hex of the sha256 of the canonical identity JSON).
    pub fn id(&self) -> Result<String> {
        Ok(digest_value(&self.identity())?[..24].to_string())
    }

    /// Compact artifact: no prices, full return arrays, or credential-bearing metadata.
    pub fn to_dict(&self) -> Result<Value> {
        let mut result = self.identity();
        let obj = result.as_object_mut().unwrap();
        obj.insert("id".into(), json!(self.id()?));
        obj.insert("validation".into(), self.validation.clone());
        obj.insert("eligible".into(), json!(self.eligible));
        obj.insert("reasons".into(), json!(self.reasons));
        obj.insert("target_weights".into(), json!(self.target_weights));
        obj.insert(
            "component_contributions".into(),
            json!(self.component_contributions),
        );
        let hash = digest_value(&result)?;
        result
            .as_object_mut()
            .unwrap()
            .insert("payload_hash".into(), json!(hash));
        Ok(result)
    }

    pub fn from_value(payload: &Value) -> Result<PortfolioPlan> {
        let mut data = payload
            .as_object()
            .cloned()
            .ok_or_else(|| BtError::value("portfolio payload must be an object"))?;
        let checksum = data.remove("payload_hash");
        if checksum.as_ref().and_then(Value::as_str)
            != Some(digest_value(&Value::Object(data.clone()))?.as_str())
        {
            return Err(BtError::value("portfolio payload checksum mismatch"));
        }
        let expected_id = data.remove("id");
        if data.get("schema_version").and_then(Value::as_i64) != Some(2) {
            return Err(BtError::value("unsupported portfolio schema_version"));
        }
        let plan: PortfolioPlan = serde_json::from_value(Value::Object(data))
            .map_err(|e| BtError::value(e.to_string()))?;
        if Some(plan.id()?.as_str()) != expected_id.as_ref().and_then(Value::as_str) {
            return Err(BtError::value("portfolio identity mismatch"));
        }
        let cfg: PortfolioConfig = serde_json::from_value(plan.config.clone())
            .map_err(|e| BtError::value(e.to_string()))?;
        cfg.validate().map_err(BtError::value)?;
        let keys = plan.selected_keys();
        let unique: BTreeSet<&String> = keys.iter().collect();
        let weight_keys: BTreeSet<&String> = plan.capital_weights.keys().collect();
        if keys.len() != unique.len() || unique != weight_keys {
            return Err(BtError::value("portfolio member/weight keys do not match"));
        }
        for member in &plan.strategies {
            let z = &member.sizing;
            let valid = z.scale.is_finite()
                && (0.0..=1.0).contains(&z.scale)
                && z.max_exposure.is_finite()
                && (0.0..=1.0).contains(&z.max_exposure)
                && z.target_annual_vol.is_finite()
                && z.target_annual_vol > 0.0
                && z.volatility_lookback >= 2;
            if !valid {
                return Err(BtError::value("invalid portfolio member sizing"));
            }
            let strategy = parse_strategy(&member.spec).map_err(BtError::value)?;
            if member.kind != strategy.kind() {
                return Err(BtError::value("portfolio strategy kind mismatch"));
            }
            if member.key != format!("{}|{}", member.symbol, strategy.id()) {
                return Err(BtError::value("portfolio strategy key mismatch"));
            }
            if let AnyStrategy::Pair(p) = &strategy
                && member.symbol != format!("{}/{}", p.symbol_a, p.symbol_b)
            {
                return Err(BtError::value("portfolio pair symbol mismatch"));
            }
        }
        if plan
            .capital_weights
            .values()
            .any(|w| !w.is_finite() || !(0.0 < *w && *w <= 1.0))
        {
            return Err(BtError::value(
                "portfolio capital weights must be positive and at most one",
            ));
        }
        if plan
            .holdout_start
            .is_some_and(|hs| hs < plan.development_end)
        {
            return Err(BtError::value("portfolio holdout overlaps development"));
        }
        if plan
            .holdout_end
            .is_some_and(|he| plan.holdout_start.is_none_or(|hs| he <= hs))
        {
            return Err(BtError::value("invalid portfolio holdout bounds"));
        }
        Ok(plan)
    }
}

#[derive(Debug, Clone)]
pub struct PortfolioEvaluation {
    pub portfolio_id: String,
    pub timestamps: Vec<i64>,
    pub returns: Vec<f64>,
    pub equity: Vec<f64>,
    pub exposure: BTreeMap<String, Vec<f64>>,
    pub component_contributions: BTreeMap<String, BTreeMap<String, Vec<f64>>>,
    pub turnover: Vec<f64>,
    pub transaction_costs: Vec<f64>,
    pub target_weights: BTreeMap<String, f64>,
    pub metrics: Value,
    pub development_end: i64,
    pub holdout_start: Option<i64>,
    pub holdout_end: Option<i64>,
    pub valid: bool,
    pub reasons: Vec<String>,
}

impl PortfolioEvaluation {
    pub fn to_dict(&self) -> Value {
        json!({
            "portfolio_id": self.portfolio_id,
            "start": self.timestamps.first(),
            "end": self.timestamps.last(),
            "observations": self.timestamps.len(),
            "metrics": self.metrics,
            "target_weights": self.target_weights,
            "turnover": psum(&self.turnover),
            "transaction_costs": psum(&self.transaction_costs),
            "development_end": self.development_end,
            "holdout_start": self.holdout_start,
            "holdout_end": self.holdout_end,
            "valid": self.valid,
            "reasons": self.reasons,
        })
    }
}

fn eval_key(ev: &Evaluation) -> String {
    format!("{}|{}", ev.symbol, ev.strategy.id())
}

fn legs_of(member: &PortfolioMember) -> Result<Vec<String>> {
    if member.kind == "pair" {
        let s = |k: &str| {
            member
                .spec
                .get(k)
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| BtError::key(format!("'{k}'")))
        };
        Ok(vec![s("symbol_a")?, s("symbol_b")?])
    } else {
        Ok(vec![member.symbol.clone()])
    }
}

fn strategy_legs(ev: &Evaluation) -> Vec<String> {
    match &ev.strategy {
        AnyStrategy::Pair(p) => vec![p.symbol_a.clone(), p.symbol_b.clone()],
        AnyStrategy::Single(_) => vec![ev.symbol.clone()],
    }
}

fn cap_scale<'a>(
    contributions: impl Iterator<Item = &'a BTreeMap<String, f64>>,
    cfg: &PortfolioConfig,
    gross: Option<f64>,
) -> f64 {
    let mut by_symbol: BTreeMap<&str, f64> = BTreeMap::new();
    for legs in contributions {
        for (s, w) in legs {
            *by_symbol.entry(s).or_insert(0.0) += w.abs();
        }
    }
    let total_gross = gross.unwrap_or_else(|| by_symbol.values().sum());
    let mut scale = 1.0f64.min(if total_gross != 0.0 {
        cfg.max_gross_exposure / total_gross
    } else {
        1.0
    });
    for amount in by_symbol.values() {
        if *amount > 0.0 {
            scale = scale.min(cfg.max_symbol_exposure / amount);
        }
    }
    scale
}

/// Inputs that identify a frozen portfolio besides the evaluations and the config.
#[derive(Debug, Clone)]
pub struct ConstructArgs {
    pub development_end: i64,
    pub run_id: Option<i64>,
    pub source: String,
    pub feed: Option<String>,
    pub adjustment: Option<String>,
    pub interval: String,
    pub holdout_start: Option<i64>,
    pub holdout_end: Option<i64>,
}

impl ConstructArgs {
    pub fn new(development_end: i64) -> Self {
        ConstructArgs {
            development_end,
            run_id: None,
            source: "unknown".into(),
            feed: None,
            adjustment: None,
            interval: "1d".into(),
            holdout_start: None,
            holdout_end: None,
        }
    }
}

fn overlap_indices(a: &[i64], b: &[i64]) -> (Vec<usize>, Vec<usize>) {
    let (mut i, mut j) = (0, 0);
    let (mut ia, mut ib) = (vec![], vec![]);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                ia.push(i);
                ib.push(j);
                i += 1;
                j += 1;
            }
        }
    }
    (ia, ib)
}

fn pick(v: &[f64], idx: &[usize]) -> Vec<f64> {
    idx.iter().map(|i| v[*i]).collect()
}

fn corrcoef(a: &[f64], b: &[f64]) -> f64 {
    let (ma, mb) = (mean(a), mean(b));
    let ac: Vec<f64> = a.iter().map(|x| x - ma).collect();
    let bc: Vec<f64> = b.iter().map(|x| x - mb).collect();
    dot(&ac, &bc) / (dot(&ac, &ac) * dot(&bc, &bc)).sqrt()
}

/// Freeze selection using only exact development timestamps before the exclusive cutoff.
pub fn construct_portfolio(
    evaluations: &mut [Evaluation],
    cfg: &PortfolioConfig,
    args: ConstructArgs,
) -> Result<PortfolioPlan> {
    if args.interval != "1d" {
        return Err(BtError::value(
            "portfolio allocation supports daily bars only",
        ));
    }
    if args
        .holdout_start
        .is_some_and(|hs| hs < args.development_end)
    {
        return Err(BtError::value("portfolio holdout overlaps development"));
    }
    if args
        .holdout_end
        .is_some_and(|he| args.holdout_start.is_none_or(|hs| he <= hs))
    {
        return Err(BtError::value("invalid portfolio holdout bounds"));
    }
    let development_end = args.development_end;
    let mut plan = PortfolioPlan {
        strategies: vec![],
        capital_weights: BTreeMap::new(),
        config: serde_json::to_value(cfg).map_err(|e| BtError::value(e.to_string()))?,
        development_end,
        run_id: args.run_id,
        source: args.source,
        feed: args.feed,
        adjustment: args.adjustment,
        interval: args.interval,
        holdout_start: args.holdout_start,
        holdout_end: args.holdout_end,
        development_start: None,
        validation: json!({}),
        eligible: false,
        reasons: vec![],
        target_weights: BTreeMap::new(),
        component_contributions: BTreeMap::new(),
        timestamps: vec![],
        component_returns: HashMap::new(),
        schema_version: 2,
    };
    let mut ordered: Vec<usize> = (0..evaluations.len())
        .filter(|&i| {
            evaluations[i].passed
                && evaluations[i].error.is_none()
                && evaluations[i].score.is_finite()
        })
        .collect();
    ordered.sort_by(|&a, &b| {
        evaluations[b]
            .score
            .total_cmp(&evaluations[a].score)
            .then_with(|| eval_key(&evaluations[a]).cmp(&eval_key(&evaluations[b])))
    });
    let candidates = distinct_in_order(evaluations, &ordered);
    let evals: &[Evaluation] = evaluations;
    let mut retained: Vec<usize> = vec![];
    let mut streams: HashMap<String, (Vec<i64>, Vec<f64>)> = HashMap::new();
    let mut common: Vec<i64> = vec![];
    let mut rejected = Map::new();
    let minimum = 60.max(cfg.min_overlap_bars);
    for &ci in &candidates {
        let ev = &evals[ci];
        let key = eval_key(ev);
        let (Some(rts), Some(rv)) = (&ev.return_timestamps, &ev.returns) else {
            rejected.insert(key, json!("missing timestamped development returns"));
            continue;
        };
        if rts.len() != rv.len() || rts.windows(2).any(|w| w[1] <= w[0]) {
            rejected.insert(key, json!("invalid return timestamp axis"));
            continue;
        }
        let keep = rts.partition_point(|t| *t < development_end);
        let (ts, values) = (rts[..keep].to_vec(), rv[..keep].to_vec());
        if ts.len() < minimum
            || values.iter().any(|v| !v.is_finite())
            || !ev.score.is_finite()
            || var(&values, 1) <= 1e-12
        {
            rejected.insert(
                key,
                json!("insufficient, nonfinite, or constant development stream"),
            );
            continue;
        }
        let mut compatible = true;
        for &oi in &retained {
            let (ots, oval) = &streams[&eval_key(&evals[oi])];
            let (ia, ib) = overlap_indices(&ts, ots);
            if ia.len() < minimum {
                compatible = false;
                break;
            }
            let (va, vb) = (pick(&values, &ia), pick(oval, &ib));
            if var(&va, 1) <= 1e-12 || var(&vb, 1) <= 1e-12 {
                compatible = false;
                break;
            }
            let correlation = corrcoef(&va, &vb);
            if !correlation.is_finite() || correlation.abs() > cfg.max_abs_correlation {
                compatible = false;
                break;
            }
        }
        let shared = if retained.is_empty() {
            ts.clone()
        } else {
            intersect_sorted(&common, &ts)
        };
        if !compatible || shared.len() < minimum {
            rejected.insert(key, json!("correlation or exact common-overlap limit"));
            continue;
        }
        retained.push(ci);
        streams.insert(key, (ts, values));
        common = shared;
        if retained.len() >= cfg.max_strategies {
            break;
        }
    }
    if !retained.is_empty() {
        let matrix: Vec<Vec<f64>> = retained
            .iter()
            .map(|&i| {
                let (ts, vals) = &streams[&eval_key(&evals[i])];
                common
                    .iter()
                    .map(|c| vals[ts.partition_point(|x| x < c)])
                    .collect()
            })
            .collect();
        let variance: Vec<f64> = matrix.iter().map(|r| var(r, 1)).collect();
        let means: Vec<f64> = matrix.iter().map(|r| mean(r)).collect();
        let valid: Vec<bool> = (0..matrix.len())
            .map(|i| variance[i] > 1e-12 && means[i] > 0.0)
            .collect();
        let mut weights = vec![0.0f64; matrix.len()];
        if cfg.sizing_mode == PortfolioSizingMode::FractionalKelly {
            for i in 0..weights.len() {
                if valid[i] {
                    weights[i] = 1.0f64.min(cfg.kelly_fraction * means[i] / variance[i]);
                }
            }
        } else if valid.iter().any(|v| *v) {
            for i in 0..weights.len() {
                if valid[i] {
                    weights[i] = 1.0 / variance[i].sqrt();
                }
            }
            let s = psum(&weights);
            let k = cfg.max_gross_exposure / s;
            weights.iter_mut().for_each(|w| *w *= k);
        }
        // np.cov(matrix, ddof=1)
        let k = matrix.len();
        let centered: Vec<Vec<f64>> = matrix
            .iter()
            .zip(&means)
            .map(|(r, m)| r.iter().map(|x| x - m).collect())
            .collect();
        let denom = (common.len() - 1) as f64;
        let cov: Vec<Vec<f64>> = (0..k)
            .map(|i| {
                (0..k)
                    .map(|j| dot(&centered[i], &centered[j]) / denom)
                    .collect()
            })
            .collect();
        let cw: Vec<f64> = (0..k).map(|i| dot(&cov[i], &weights)).collect();
        let annual_vol = (dot(&weights, &cw) * 252.0).max(0.0).sqrt();
        if annual_vol > 0.0 {
            let f = 1.0f64.min(cfg.target_annual_vol / annual_vol);
            weights.iter_mut().for_each(|w| *w *= f);
        }
        // A pair's future beta is unknown: reserve each possible leg, never net opposing components.
        let bounds: BTreeMap<String, BTreeMap<String, f64>> = retained
            .iter()
            .zip(&weights)
            .map(|(&i, w)| {
                (
                    eval_key(&evals[i]),
                    strategy_legs(&evals[i])
                        .into_iter()
                        .map(|s| (s, *w))
                        .collect(),
                )
            })
            .collect();
        let f = cap_scale(bounds.values(), cfg, Some(psum(&weights)));
        weights.iter_mut().for_each(|w| *w *= f);
        for ((&i, &weight), values) in retained.iter().zip(&weights).zip(&matrix) {
            if weight <= 0.0 {
                continue;
            }
            let ev = &evals[i];
            let key = eval_key(ev);
            plan.strategies.push(PortfolioMember {
                key: key.clone(),
                symbol: ev.symbol.clone(),
                kind: ev.strategy.kind().to_string(),
                spec: ev.strategy.spec(),
                sizing: ev.component_sizing.clone(),
            });
            plan.capital_weights.insert(key.clone(), weight);
            plan.component_returns.insert(key.clone(), values.clone());
            let targets: BTreeMap<String, f64> = if !ev.target_weights.is_empty() {
                ev.target_weights.clone()
            } else if ev.strategy.kind() == "single" {
                BTreeMap::from([(ev.symbol.clone(), ev.next_position as f64)])
            } else {
                BTreeMap::new()
            };
            plan.component_contributions.insert(
                key,
                targets.into_iter().map(|(s, t)| (s, weight * t)).collect(),
            );
        }
        let scale = cap_scale(plan.component_contributions.values(), cfg, None);
        if scale < 1.0 {
            for w in plan.capital_weights.values_mut() {
                *w *= scale;
            }
            for legs in plan.component_contributions.values_mut() {
                for w in legs.values_mut() {
                    *w *= scale;
                }
            }
        }
        plan.development_start = common.first().copied();
        plan.timestamps = common.clone();
        for legs in plan.component_contributions.values() {
            for (s, w) in legs {
                *plan.target_weights.entry(s.clone()).or_insert(0.0) += w;
            }
        }
    }
    plan.validation = json!({
        "development": {"status": "not_evaluated", "passed": false, "observations": common.len(), "rejected": rejected},
        "final_holdout": {"status": "not_evaluated"},
    });
    plan.reasons = vec![
        if plan.is_cash() {
            "cash: no positive eligible development allocation"
        } else {
            "final holdout not evaluated"
        }
        .to_string(),
    ];
    Ok(plan)
}

enum RtSignals {
    Pair { beta: Vec<f64>, z: Vec<f64> },
    Single(Signals),
}

struct Runtime {
    key: String,
    strategy: AnyStrategy,
    columns: Vec<usize>,
    sig: RtSignals,
    sizes: Vec<f64>,
    desired: i8,
    direction: i8,
    pending_weights: Option<[f64; 2]>,
    entry_price: f64,
    held: usize,
}

fn single_decision(rt: &Runtime, t: usize, allow_short: bool) -> i8 {
    let (AnyStrategy::Single(strategy), RtSignals::Single(s)) = (&rt.strategy, &rt.sig) else {
        return 0;
    };
    let mh = strategy.max_hold_bars.filter(|m| *m > 0);
    if rt.direction == 1 {
        let leave = if s.use_xl {
            s.xl[t]
        } else {
            mh.is_none() && !s.el[t]
        };
        let result = if leave || mh.is_some_and(|m| rt.held >= m) {
            0
        } else {
            1
        };
        return if allow_short && s.es[t] && !s.el[t] {
            -1
        } else {
            result
        };
    }
    if rt.direction == -1 {
        let leave = if s.use_xs {
            s.xs[t]
        } else {
            mh.is_none() && !s.es[t]
        };
        let result = if leave || mh.is_some_and(|m| rt.held >= m) {
            0
        } else {
            -1
        };
        return if s.el[t] && !s.es[t] { 1 } else { result };
    }
    if s.el[t] && !s.es[t] {
        1
    } else if allow_short && s.es[t] && !s.el[t] {
        -1
    } else {
        0
    }
}

fn flat_sum_prod(q: &[Vec<f64>], p: &[f64]) -> f64 {
    let v: Vec<f64> = q
        .iter()
        .flat_map(|row| row.iter().zip(p).map(|(a, b)| a * b))
        .collect();
    psum(&v)
}

fn traded_signed(a: &[Vec<f64>], b: &[Vec<f64>], p: &[f64]) -> (f64, f64) {
    let signed: Vec<f64> = a
        .iter()
        .zip(b)
        .flat_map(|(ra, rb)| ra.iter().zip(rb).zip(p).map(|((x, y), p)| (x - y) * p))
        .collect();
    let abs: Vec<f64> = signed.iter().map(|x| x.abs()).collect();
    (psum(&signed), psum(&abs))
}

/// One downward basket scale, accounting for fees against post-trade NAV.
fn limited_quantities(
    proposed: &[Vec<f64>],
    carried: &[Vec<f64>],
    prices: &[f64],
    nav: f64,
    cost: f64,
    cfg: &PortfolioConfig,
) -> Vec<Vec<f64>> {
    let nsym = prices.len();
    let notionals: Vec<Vec<f64>> = proposed
        .iter()
        .map(|r| r.iter().zip(prices).map(|(q, p)| (q * p).abs()).collect())
        .collect();
    let total = psum(&notionals.iter().flatten().copied().collect::<Vec<_>>());
    let col_max = (0..nsym)
        .map(|c| notionals.iter().map(|r| r[c]).sum::<f64>())
        .fold(0.0f64, f64::max);
    let required = (total / cfg.max_gross_exposure).max(col_max / cfg.max_symbol_exposure);
    if required == 0.0 {
        return proposed.to_vec();
    }
    let scaled = |s: f64| -> Vec<Vec<f64>> {
        proposed
            .iter()
            .map(|r| r.iter().map(|q| q * s).collect())
            .collect()
    };
    let feasible = |s: f64| {
        let (_, abs) = traded_signed(&scaled(s), carried, prices);
        required * s <= nav - cost * abs
    };
    if feasible(1.0) {
        return proposed.to_vec();
    }
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    for _ in 0..48 {
        let mid = (lo + hi) / 2.0;
        if feasible(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    scaled(lo)
}

/// Replay a flat account; warm causal signals only, never fit or reselect on supplied prices.
///
/// Single positions rebalance at opens. Pair shares stay fixed between strategy events,
/// except global proportional risk reductions. Costs include resizing, stops and liquidation.
pub fn evaluate_portfolio(
    plan: &PortfolioPlan,
    bars_by_symbol: &HashMap<String, Bars>,
    cfg: &BacktestConfig,
    ppy: f64,
    targets_only: bool,
) -> Result<PortfolioEvaluation> {
    if !ppy.is_finite() || ppy <= 0.0 {
        return Err(BtError::value(
            "periods per year must be positive and finite",
        ));
    }
    let limits: PortfolioConfig =
        serde_json::from_value(plan.config.clone()).map_err(|e| BtError::value(e.to_string()))?;
    limits.validate().map_err(BtError::value)?;
    let mut symbol_set: BTreeSet<String> = BTreeSet::new();
    for m in &plan.strategies {
        symbol_set.extend(legs_of(m)?);
    }
    if symbol_set.is_empty() {
        symbol_set = bars_by_symbol.keys().cloned().collect();
    }
    if symbol_set.is_empty() {
        return Err(BtError::value(
            "portfolio replay needs a timestamp axis, including for cash",
        ));
    }
    let symbols: Vec<String> = symbol_set.into_iter().collect();
    let mut common: Option<Vec<i64>> = None;
    for s in &symbols {
        let bars = bars_by_symbol
            .get(s)
            .ok_or_else(|| BtError::key(format!("'{s}'")))?;
        if bars.interval != "1d" || bars.len() < 2 || bars.ts.windows(2).any(|w| w[1] <= w[0]) {
            return Err(BtError::value(
                "portfolio bars need increasing unique daily timestamps",
            ));
        }
        for col in [&bars.open, &bars.high, &bars.low, &bars.close] {
            if col.iter().any(|v| !v.is_finite() || *v <= 0.0) {
                return Err(BtError::value(
                    "portfolio prices must be positive and finite",
                ));
            }
        }
        common = Some(match common {
            None => bars.ts.clone(),
            Some(c) => intersect_sorted(&c, &bars.ts),
        });
    }
    let common = common
        .filter(|c| c.len() >= 2)
        .ok_or_else(|| BtError::value("insufficient exact shared portfolio sessions"))?;
    let aligned: HashMap<String, Bars> = symbols
        .iter()
        .map(|s| {
            let bars = &bars_by_symbol[s];
            let ix: Vec<usize> = common
                .iter()
                .map(|c| bars.ts.partition_point(|x| x < c))
                .collect();
            (s.clone(), take_rows(bars, &ix))
        })
        .collect();
    let nt = common.len();
    let opens: Vec<Vec<f64>> = (0..nt)
        .map(|t| symbols.iter().map(|s| aligned[s].open[t]).collect())
        .collect();
    let closes: Vec<Vec<f64>> = (0..nt)
        .map(|t| symbols.iter().map(|s| aligned[s].close[t]).collect())
        .collect();
    let cost = cfg.cost();
    let col_of = |s: &str| symbols.iter().position(|x| x == s).unwrap();
    let mut runtimes: Vec<Runtime> = vec![];
    for member in &plan.strategies {
        let strategy = parse_strategy(&member.spec).map_err(BtError::value)?;
        let legs = legs_of(member)?;
        let sig = match &strategy {
            AnyStrategy::Pair(p) => {
                let (beta, z) = pair_signals(&aligned[&legs[0]], &aligned[&legs[1]], p);
                RtSignals::Pair { beta, z }
            }
            AnyStrategy::Single(s) => {
                let ev = Evaluator::new(&aligned[&legs[0]]);
                RtSignals::Single(single_signals(&ev, s, cfg.allow_short)?)
            }
        };
        let z = &member.sizing;
        let sizes = if z.mode == SizingMode::VolatilityTarget {
            let prices: Vec<f64> = match (&strategy, &sig) {
                (AnyStrategy::Pair(p), RtSignals::Pair { beta, z }) => {
                    pair_simulate(
                        &aligned[&legs[0]],
                        &aligned[&legs[1]],
                        p,
                        beta,
                        z,
                        cost,
                        cfg.allow_short,
                        &vec![1.0; nt],
                    )?
                    .equity
                }
                _ => aligned[&legs[0]].close.clone(),
            };
            volatility_sizes(
                &prices,
                z.volatility_lookback,
                z.target_annual_vol,
                ppy,
                z.max_exposure,
            )?
        } else {
            vec![z.scale; nt]
        };
        runtimes.push(Runtime {
            key: member.key.clone(),
            strategy,
            columns: legs.iter().map(|s| col_of(s)).collect(),
            sig,
            sizes,
            desired: 0,
            direction: 0,
            pending_weights: None,
            entry_price: 0.0,
            held: 0,
        });
    }
    let selected: Vec<usize> = if targets_only {
        (1..nt).collect()
    } else {
        (0..nt)
            .filter(|&i| {
                let lo = plan
                    .holdout_start
                    .map_or(common[i] > common[0], |hs| common[i] >= hs);
                let hi = plan.holdout_end.is_none_or(|he| common[i] < he);
                lo && hi
            })
            .collect()
    };
    if selected.is_empty() || selected[0] == 0 {
        return Err(BtError::value(
            "portfolio replay needs a prior completed decision bar",
        ));
    }
    let (n, count, nsym) = (selected.len(), runtimes.len(), symbols.len());
    let mut quantities = vec![vec![0.0f64; nsym]; count];
    let mut contributions = vec![vec![vec![0.0f64; nsym]; count]; n];
    let (mut equity, mut returns) = (vec![1.0f64; n + 1], vec![0.0f64; n]);
    let (mut turnover, mut fees_paid) = (vec![0.0f64; n], vec![0.0f64; n]);
    let mut cash = 1.0f64;
    let weight_of = |key: &str| {
        plan.capital_weights
            .get(key)
            .copied()
            .ok_or_else(|| BtError::key(format!("'{key}'")))
    };
    for (k, &t) in selected.iter().enumerate() {
        for rt in runtimes.iter_mut() {
            if let (AnyStrategy::Pair(p), RtSignals::Pair { beta, z }) = (&rt.strategy, &rt.sig) {
                let (d, nw) = pair_decision(
                    rt.direction,
                    rt.held,
                    z[t - 1],
                    beta[t - 1],
                    p,
                    cfg.allow_short,
                );
                rt.desired = d;
                if nw.is_some() {
                    rt.pending_weights = nw;
                }
            } else {
                rt.desired = single_decision(rt, t - 1, cfg.allow_short);
            }
        }
        let nav = cash + flat_sum_prod(&quantities, &opens[t]);
        let mut proposed = quantities.clone();
        for (j, rt) in runtimes.iter_mut().enumerate() {
            let weight = weight_of(&rt.key)?;
            let cols = rt.columns.clone();
            if rt.desired == 0 {
                proposed[j].iter_mut().for_each(|q| *q = 0.0);
            } else if matches!(rt.strategy, AnyStrategy::Pair(_)) {
                if rt.desired != rt.direction {
                    let pw = rt
                        .pending_weights
                        .ok_or_else(|| BtError::value("pair entry without hedge weights"))?;
                    for (i, c) in cols.iter().enumerate() {
                        proposed[j][*c] = nav * weight * rt.sizes[t - 1] * pw[i] / opens[t][*c];
                    }
                }
            } else {
                proposed[j][cols[0]] =
                    nav * weight * rt.sizes[t - 1] * rt.desired as f64 / opens[t][cols[0]];
            }
            if rt.direction != rt.desired {
                rt.entry_price = opens[t][cols[0]];
                rt.held = 0;
            }
            rt.direction = rt.desired;
        }
        let proposed = limited_quantities(&proposed, &quantities, &opens[t], nav, cost, &limits);
        let (signed, traded) = traded_signed(&proposed, &quantities, &opens[t]);
        cash -= signed + cost * traded;
        quantities = proposed;
        turnover[k] = traded / equity[k];
        fees_paid[k] = cost * traded;
        for (j, rt) in runtimes.iter_mut().enumerate() {
            if rt.direction == 0 {
                continue;
            }
            rt.held += 1;
            let AnyStrategy::Single(strategy) = &rt.strategy else {
                continue;
            };
            let col = rt.columns[0];
            let bars = &aligned[&symbols[col]];
            let (entry, side) = (rt.entry_price, rt.direction as f64);
            let open = opens[t][col];
            let mut exit_price = None;
            let sl = strategy.stop_loss.filter(|x| *x != 0.0);
            let tp = strategy.take_profit.filter(|x| *x != 0.0);
            if let Some(sl) = sl.filter(|sl| {
                (rt.direction == 1 && bars.low[t] <= entry * (1.0 - sl))
                    || (rt.direction == -1 && bars.high[t] >= entry * (1.0 + sl))
            }) {
                let stop = entry * (1.0 - side * sl);
                exit_price = Some(if rt.direction == 1 {
                    open.min(stop)
                } else {
                    open.max(stop)
                });
            } else if let Some(tp) = tp.filter(|tp| {
                (rt.direction == 1 && bars.high[t] >= entry * (1.0 + tp))
                    || (rt.direction == -1 && bars.low[t] <= entry * (1.0 - tp))
            }) {
                let take = entry * (1.0 + side * tp);
                exit_price = Some(if rt.direction == 1 {
                    open.max(take)
                } else {
                    open.min(take)
                });
            }
            if let Some(px) = exit_price {
                let amount = quantities[j][col] * px;
                cash += amount - cost * amount.abs();
                turnover[k] += amount.abs() / equity[k];
                fees_paid[k] += cost * amount.abs();
                quantities[j].iter_mut().for_each(|q| *q = 0.0);
                rt.direction = 0;
            }
        }
        let nav = cash + flat_sum_prod(&quantities, &closes[t]);
        // Gaps and intraday changes can breach limits; reduce the whole basket, not individual legs.
        let reduced = limited_quantities(&quantities, &quantities, &closes[t], nav, cost, &limits);
        let (signed, traded) = traded_signed(&reduced, &quantities, &closes[t]);
        cash -= signed + cost * traded;
        quantities = reduced;
        turnover[k] += traded / equity[k];
        fees_paid[k] += cost * traded;
        let nav = cash + flat_sum_prod(&quantities, &closes[t]);
        if nav <= 0.0 || !nav.is_finite() {
            return Err(BtError::value("portfolio account exhausted"));
        }
        for j in 0..count {
            for c in 0..nsym {
                contributions[k][j][c] = quantities[j][c] * closes[t][c] / nav;
            }
        }
        equity[k + 1] = nav;
        returns[k] = nav / equity[k] - 1.0;
    }
    let mut projected: BTreeMap<String, BTreeMap<String, f64>> = BTreeMap::new();
    let t = *selected.last().unwrap();
    for (j, rt) in runtimes.iter().enumerate() {
        let weight = weight_of(&rt.key)?;
        let member = &plan.strategies[j];
        let values: Vec<f64> =
            if let (AnyStrategy::Pair(p), RtSignals::Pair { beta, z }) = (&rt.strategy, &rt.sig) {
                let (desired, nw) =
                    pair_decision(rt.direction, rt.held, z[t], beta[t], p, cfg.allow_short);
                if desired == rt.direction {
                    rt.columns
                        .iter()
                        .map(|c| contributions[n - 1][j][*c])
                        .collect()
                } else if desired != 0 {
                    let w = nw.ok_or_else(|| BtError::value("pair entry without hedge weights"))?;
                    vec![weight * rt.sizes[t] * w[0], weight * rt.sizes[t] * w[1]]
                } else {
                    vec![0.0; 2]
                }
            } else {
                vec![weight * rt.sizes[t] * single_decision(rt, t, cfg.allow_short) as f64]
            };
        projected.insert(
            rt.key.clone(),
            legs_of(member)?.into_iter().zip(values).collect(),
        );
    }
    let scale = cap_scale(projected.values(), &limits, None);
    let mut targets: BTreeMap<String, f64> = BTreeMap::new();
    for legs in projected.values() {
        for (s, v) in legs {
            *targets.entry(s.clone()).or_insert(0.0) += v * scale;
        }
    }
    // Research ends flat; targets above describe the next decision, not the liquidated account.
    let last_t = *selected.last().unwrap();
    let terminal = psum(
        &quantities
            .iter()
            .flatten()
            .zip(closes[last_t].iter().cycle())
            .map(|(q, p)| (q * p).abs())
            .collect::<Vec<_>>(),
    );
    fees_paid[n - 1] += cost * terminal;
    turnover[n - 1] += terminal / equity[n - 1];
    equity[n] -= cost * terminal;
    returns[n - 1] = equity[n] / equity[n - 1] - 1.0;
    let exposure: BTreeMap<String, Vec<f64>> = symbols
        .iter()
        .enumerate()
        .map(|(c, s)| {
            (
                s.clone(),
                (0..n)
                    .map(|k| {
                        psum(
                            &(0..count)
                                .map(|j| contributions[k][j][c])
                                .collect::<Vec<_>>(),
                        )
                    })
                    .collect(),
            )
        })
        .collect();
    let component_paths: BTreeMap<String, BTreeMap<String, Vec<f64>>> = runtimes
        .iter()
        .enumerate()
        .map(|(j, rt)| {
            (
                rt.key.clone(),
                rt.columns
                    .iter()
                    .map(|c| {
                        (
                            symbols[*c].clone(),
                            (0..n).map(|k| contributions[k][j][*c]).collect(),
                        )
                    })
                    .collect(),
            )
        })
        .collect();
    let active: Vec<i8> = (0..n)
        .map(|k| i8::from(contributions[k].iter().flatten().any(|x| x.abs() > 0.0)))
        .collect();
    let summary = summarize(&returns, &active, &[], ppy);
    let mut metrics = summary.to_value();
    let m = metrics.as_object_mut().unwrap();
    for k in ["trades", "win_rate", "profit_factor", "avg_trade"] {
        m.remove(k);
    }
    m.insert(
        "turnover_per_year".into(),
        json!(psum(&turnover) * ppy / n as f64),
    );
    Ok(PortfolioEvaluation {
        portfolio_id: plan.id()?,
        timestamps: selected.iter().map(|i| common[*i]).collect(),
        returns,
        equity,
        exposure,
        component_contributions: component_paths,
        turnover,
        transaction_costs: fees_paid,
        target_weights: targets,
        metrics,
        development_end: plan.development_end,
        holdout_start: plan.holdout_start,
        holdout_end: plan.holdout_end,
        valid: true,
        reasons: vec![],
    })
}

fn validate_inner(
    plan: &PortfolioPlan,
    development_bars: &HashMap<String, Bars>,
    cfg: &BacktestConfig,
    gate: &GateConfig,
    ppy: f64,
) -> Result<Value> {
    let mut plan = plan.clone();
    plan.holdout_start = None;
    plan.holdout_end = None;
    let metrics = evaluate_portfolio(&plan, development_bars, cfg, ppy, false)?.metrics;
    let mut symbols: BTreeSet<String> = BTreeSet::new();
    for m in &plan.strategies {
        symbols.extend(legs_of(m)?);
    }
    let mut ts: Option<Vec<i64>> = None;
    for s in &symbols {
        let b = development_bars
            .get(s)
            .ok_or_else(|| BtError::key(format!("'{s}'")))?;
        ts = Some(match ts {
            None => b.ts.clone(),
            Some(t) => intersect_sorted(&t, &b.ts),
        });
    }
    let ts = ts.unwrap_or_default();
    let score_group = |_training: &[usize], testing: &[usize]| -> Result<Vec<f64>> {
        let (first, last) = (testing[0], *testing.last().unwrap());
        let mut p = plan.clone();
        p.holdout_start = Some(if first > 0 { ts[first] } else { ts[1] });
        p.holdout_end = Some(ts[last] + 1);
        let replay = evaluate_portfolio(&p, development_bars, cfg, ppy, false)?;
        Ok(if first == 0 {
            let mut v = vec![0.0];
            v.extend(replay.returns);
            v
        } else {
            replay.returns
        })
    };
    let cpcv = evaluate_cpcv(&ts, &[], &[], cfg, ppy, &score_group)?;
    let passed = cpcv
        .median_sharpe
        .is_some_and(|m| m >= gate.min_cpcv_median_sharpe)
        && cpcv
            .positive_paths
            .is_some_and(|p| p >= gate.min_cpcv_positive_paths);
    let invalid = cpcv.folds.iter().any(|f| !f.valid);
    Ok(json!({
        "status": if invalid { "invalid" } else if passed { "passed" } else { "failed" },
        "passed": passed,
        "observations": ts.len(),
        "metrics": metrics,
        "cpcv_path_sharpes": cpcv.path_sharpes,
        "cpcv_median_sharpe": cpcv.median_sharpe,
        "cpcv_positive_paths": cpcv.positive_paths,
        "folds": cpcv.folds.iter().map(|f| json!({"test_groups": f.test_groups, "valid": f.valid, "error": f.error})).collect::<Vec<_>>(),
        "weights": "frozen_full_development",
    }))
}

/// CPCV over development bars with the frozen weights (`validation.development`).
pub fn validate_portfolio_development(
    plan: &PortfolioPlan,
    development_bars: &HashMap<String, Bars>,
    cfg: &BacktestConfig,
    gate: &GateConfig,
    ppy: f64,
) -> Value {
    if plan.is_cash() {
        return json!({"status": "cash", "passed": false, "observations": 0});
    }
    validate_inner(plan, development_bars, cfg, gate, ppy)
        .unwrap_or_else(|e| json!({"status": "invalid", "passed": false, "error": e.msg}))
}
