//! The Robustness Gate: only strategies that survive every test are called winners.
//!
//! Tests (all configurable in `gate:`):
//!   1. enough trades to mean anything
//!   2. Sharpe in-sample AND on the unseen out-of-sample period
//!   3. max drawdown cap
//!   4. walk-forward stability: positive Sharpe in most time slices, not one lucky year
//!   5. cost stress: still profitable with 2x fees + slippage
//!   6. Deflated Sharpe Ratio: adjusts for how many strategies the swarm tried (anti data-mining)
//!   7. CPCV: median Sharpe and positive-path share across purged combinatorial paths
use std::collections::HashMap;

use super::evaluate::Evaluation;
use super::metrics::{deflated_sharpe, effective_trials};
use super::num::py_repr;
use super::types::GateConfig;

pub fn raw_score(ev: &Evaluation) -> f64 {
    let Some(full) = ev.full.as_ref().filter(|_| ev.error.is_none()) else {
        return -99.0;
    };
    let oos = ev.out_of_sample.as_ref().map_or(0.0, |s| s.sharpe);
    let ins = ev.in_sample.as_ref().map_or(0.0, |s| s.sharpe).min(3.0);
    let calmar = full.calmar.clamp(-3.0, 3.0);
    (0.5 * oos + 0.3 * ins + 0.2 * calmar) * (0.5 + 0.5 * ev.wf_positive())
}

/// Cluster independent ideas only on their exact shared observation timestamps.
pub fn trial_universe(evals: &mut [Evaluation]) -> (Vec<f64>, usize) {
    let mut valid: Vec<usize> = vec![];
    for (i, ev) in evals.iter_mut().enumerate() {
        if ev.error.is_some() || ev.returns.as_ref().is_none_or(|r| r.len() <= 10) {
            continue;
        }
        let ok = match (&ev.return_timestamps, &ev.returns) {
            (Some(ts), Some(r)) => ts.len() == r.len() && ts.windows(2).all(|w| w[1] > w[0]),
            _ => false,
        };
        if !ok {
            let e = "ValueError: return timestamps missing, duplicated, or misaligned".to_string();
            ev.reasons = vec![format!("evaluation/cluster error: {e}")];
            ev.error = Some(e);
            continue;
        }
        valid.push(i);
    }
    if valid.is_empty() {
        return (vec![], 0);
    }
    let mut common: Vec<i64> = evals[valid[0]].return_timestamps.clone().unwrap();
    for &i in &valid[1..] {
        let ts = evals[i].return_timestamps.as_ref().unwrap();
        common = intersect_sorted(&common, ts);
    }
    if common.len() <= 10 {
        for &i in &valid {
            let e =
                "ValueError: insufficient exact timestamp overlap for trial clustering".to_string();
            evals[i].reasons = vec![format!("evaluation/cluster error: {e}")];
            evals[i].error = Some(e);
        }
        return (vec![], 0);
    }
    let matrix: Vec<Vec<f64>> = valid
        .iter()
        .map(|&i| {
            let ev = &evals[i];
            let (ts, r) = (
                ev.return_timestamps.as_ref().unwrap(),
                ev.returns.as_ref().unwrap(),
            );
            common
                .iter()
                .map(|c| r[ts.partition_point(|x| x < c)])
                .collect()
        })
        .collect();
    let (srs, n, labels) = effective_trials(&matrix, 0.7);
    for (&i, label) in valid.iter().zip(labels) {
        evals[i].cluster = label;
    }
    (srs, n)
}

/// `np.intersect1d` for sorted unique inputs.
pub fn intersect_sorted(a: &[i64], b: &[i64]) -> Vec<i64> {
    let (mut i, mut j) = (0, 0);
    let mut out = vec![];
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}

#[derive(Hash, PartialEq, Eq)]
enum IdeaKey {
    Cluster(String, i64),
    Id(String, String),
}

/// Best evaluation per (symbol, idea cluster) taken from `order` (indices, best first), each annotated
/// with how many variants it represents. Returns the indices of the best ones in first-seen order.
pub fn distinct_in_order(evals: &mut [Evaluation], order: &[usize]) -> Vec<usize> {
    let mut best: Vec<(IdeaKey, usize, usize)> = vec![]; // key, index, count
    let mut pos: HashMap<IdeaKey, usize> = HashMap::new();
    for &i in order {
        let e = &evals[i];
        let key = || {
            if e.cluster >= 0 {
                IdeaKey::Cluster(e.symbol.clone(), e.cluster)
            } else {
                IdeaKey::Id(e.symbol.clone(), e.strategy.id())
            }
        };
        let k = key();
        match pos.get(&k) {
            Some(&p) => best[p].2 += 1,
            None => {
                pos.insert(key(), best.len());
                best.push((k, i, 1));
            }
        }
    }
    best.into_iter()
        .map(|(_, i, c)| {
            evals[i].variants = c;
            i
        })
        .collect()
}

/// Best evaluation per (symbol, idea cluster); returns their indices.
pub fn distinct(evals: &mut [Evaluation]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..evals.len()).collect();
    order.sort_by(|a, b| evals[*b].score.total_cmp(&evals[*a].score));
    distinct_in_order(evals, &order)
}

/// Score + pass/fail every evaluation.
///
/// `trial_sharpes`: per-period Sharpes of every independent idea tried on this symbol. Default: computed
/// from `evals` with correlation clustering. Used by the Deflated Sharpe Ratio (multiple-testing control).
pub fn apply_gate(evals: &mut [Evaluation], cfg: &GateConfig, trial_sharpes: Option<&[f64]>) {
    let owned;
    let (trial_sharpes, n_eff): (&[f64], usize) = match trial_sharpes {
        Some(t) => (t, t.len()),
        None => {
            let (s, n) = trial_universe(evals);
            owned = s;
            (&owned, n)
        }
    };
    for ev in evals.iter_mut() {
        if ev.error.is_some() || ev.returns.is_none() {
            ev.passed = false;
            ev.score = -99.0;
            ev.dsr = 0.0;
            if ev.reasons.is_empty() {
                ev.reasons = vec![format!("error: {}", ev.error.as_deref().unwrap_or("None"))];
            }
            continue;
        }
        ev.dsr = deflated_sharpe(ev.returns.as_ref().unwrap(), trial_sharpes);
        ev.trials_eff = n_eff;
        let mut reasons: Vec<String> = vec![];
        let (cpcv_median, cpcv_positive) = (ev.cpcv_median_sharpe, ev.cpcv_positive_paths);
        let cpcv_ok = match (cpcv_median, cpcv_positive) {
            (Some(m), Some(p)) => {
                m.is_finite()
                    && p.is_finite()
                    && m >= cfg.min_cpcv_median_sharpe
                    && p >= cfg.min_cpcv_positive_paths
            }
            _ => false,
        };
        if !cpcv_ok {
            let r = |x: Option<f64>| x.map_or("None".to_string(), py_repr);
            reasons.push(format!(
                "CPCV: median Sharpe {} / positive paths {} below {:.2} / {:.0}%",
                r(cpcv_median),
                r(cpcv_positive),
                cfg.min_cpcv_median_sharpe,
                cfg.min_cpcv_positive_paths * 100.0
            ));
        }
        let (Some(f), Some(i), Some(o)) = (
            ev.full.clone(),
            ev.in_sample.clone(),
            ev.out_of_sample.clone(),
        ) else {
            ev.reasons = vec!["error: missing metrics".into()];
            ev.passed = false;
            ev.score = -99.0;
            continue;
        };
        let wf = ev.wf_positive();
        if f.trades < cfg.min_trades {
            reasons.push(format!(
                "too few trades ({} < {})",
                f.trades, cfg.min_trades
            ));
        }
        if i.sharpe < cfg.min_sharpe_is {
            reasons.push(format!(
                "in-sample Sharpe {:.2} < {}",
                i.sharpe,
                py_repr(cfg.min_sharpe_is)
            ));
        }
        if o.sharpe < cfg.min_sharpe_oos {
            reasons.push(format!(
                "out-of-sample Sharpe {:.2} < {}",
                o.sharpe,
                py_repr(cfg.min_sharpe_oos)
            ));
        }
        if f.max_drawdown > cfg.max_drawdown {
            reasons.push(format!(
                "max drawdown {:.0}% > {:.0}%",
                f.max_drawdown * 100.0,
                cfg.max_drawdown * 100.0
            ));
        }
        if wf < cfg.min_wf_positive {
            reasons.push(format!(
                "walk-forward: only {:.0}% of periods profitable",
                wf * 100.0
            ));
        }
        if ev.stress_sharpe < cfg.min_stress_sharpe {
            reasons.push(format!(
                "dies under 2x costs (Sharpe {:.2})",
                ev.stress_sharpe
            ));
        }
        if ev.dsr < cfg.min_dsr {
            reasons.push(format!(
                "deflated Sharpe {:.2} < {} (likely luck)",
                ev.dsr,
                py_repr(cfg.min_dsr)
            ));
        }
        ev.checks = [
            ("trades", f.trades >= cfg.min_trades),
            ("sharpe_is", i.sharpe >= cfg.min_sharpe_is),
            ("sharpe_oos", o.sharpe >= cfg.min_sharpe_oos),
            ("drawdown", f.max_drawdown <= cfg.max_drawdown),
            ("walk_forward", wf >= cfg.min_wf_positive),
            ("cost_stress", ev.stress_sharpe >= cfg.min_stress_sharpe),
            ("cpcv", cpcv_ok),
            ("deflated_sharpe", ev.dsr >= cfg.min_dsr),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        ev.passed = reasons.is_empty();
        ev.reasons = reasons;
        ev.score = raw_score(ev) * ev.dsr.max(0.0);
    }
}
