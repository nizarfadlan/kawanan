//! Turn one strategy into a full scorecard: in-sample, out-of-sample, walk-forward, cost stress.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::cv::{evaluate_cpcv, invalid_fold_message};
use super::engine::{
    Signals, SimInput, run_backtest, signals as build_signals, simulate_sized, simulate_unit,
};
use super::metrics::{Summary, per_period_sharpe, sharpe, summarize};
use super::num::{array_split, round_to};
use super::sizing::{fit_kelly, volatility_sizes};
use super::types::{AnyStrategy, BacktestConfig, BtError, Result, SizingMode};
use crate::bars::Bars;
use crate::dsl::strategy::{RULE_FIELDS, Strategy};
use crate::dsl::{Evaluator, max_lookback};

/// How a component is sized; frozen into portfolio artifacts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ComponentSizing {
    pub mode: SizingMode,
    pub scale: f64,
    pub target_annual_vol: f64,
    pub volatility_lookback: usize,
    pub max_exposure: f64,
}

impl Default for ComponentSizing {
    fn default() -> Self {
        ComponentSizing {
            mode: SizingMode::Unit,
            scale: 1.0,
            target_annual_vol: 0.10,
            volatility_lookback: 20,
            max_exposure: 1.0,
        }
    }
}

impl ComponentSizing {
    pub fn from_cfg(cfg: &BacktestConfig, scale: f64) -> Self {
        ComponentSizing {
            mode: cfg.sizing_mode,
            scale,
            target_annual_vol: cfg.target_annual_vol,
            volatility_lookback: cfg.volatility_lookback,
            max_exposure: cfg.max_exposure,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Evaluation {
    pub strategy: AnyStrategy,
    pub symbol: String,
    pub full: Option<Summary>,
    pub in_sample: Option<Summary>,
    pub out_of_sample: Option<Summary>,
    pub wf_sharpes: Vec<f64>,
    pub stress_sharpe: f64,
    pub benchmark_sharpe: f64,
    pub sr_per_period: f64,
    pub returns: Option<Vec<f64>>,
    pub return_timestamps: Option<Vec<i64>>,
    pub equity_curve: Vec<f64>,
    pub target_weights: BTreeMap<String, f64>,
    pub component_sizing: ComponentSizing,
    pub cpcv_path_sharpes: Vec<f64>,
    pub cpcv_median_sharpe: Option<f64>,
    pub cpcv_positive_paths: Option<f64>,
    pub final_holdout: Option<Value>,
    pub current_position: i8,
    pub next_position: i8,
    pub error: Option<String>,
    // filled by the gate
    pub dsr: f64,
    pub trials_eff: usize,
    pub cluster: i64,
    pub variants: usize,
    pub checks: BTreeMap<String, bool>,
    pub passed: bool,
    pub score: f64,
    pub reasons: Vec<String>,
}

impl Evaluation {
    pub fn new(strategy: impl Into<AnyStrategy>, symbol: &str) -> Self {
        Evaluation {
            strategy: strategy.into(),
            symbol: symbol.to_string(),
            full: None,
            in_sample: None,
            out_of_sample: None,
            wf_sharpes: vec![],
            stress_sharpe: 0.0,
            benchmark_sharpe: 0.0,
            sr_per_period: 0.0,
            returns: None,
            return_timestamps: None,
            equity_curve: vec![],
            target_weights: BTreeMap::new(),
            component_sizing: ComponentSizing::default(),
            cpcv_path_sharpes: vec![],
            cpcv_median_sharpe: None,
            cpcv_positive_paths: None,
            final_holdout: None,
            current_position: 0,
            next_position: 0,
            error: None,
            dsr: 0.0,
            trials_eff: 0,
            cluster: -1,
            variants: 1,
            checks: BTreeMap::new(),
            passed: false,
            score: 0.0,
            reasons: vec![],
        }
    }

    pub fn wf_positive(&self) -> f64 {
        if self.wf_sharpes.is_empty() {
            0.0
        } else {
            self.wf_sharpes.iter().filter(|s| **s > 0.0).count() as f64
                / self.wf_sharpes.len() as f64
        }
    }

    pub fn to_dict(&self) -> Value {
        let m = |s: &Option<Summary>| s.as_ref().map_or_else(|| json!({}), Summary::to_value);
        json!({
            "id": self.strategy.id(),
            "kind": self.strategy.kind(),
            "symbol": self.symbol,
            "name": self.strategy.name(),
            "agent": self.strategy.agent(),
            "generation": self.strategy.generation(),
            "spec": self.strategy.spec(),
            "full": m(&self.full),
            "in_sample": m(&self.in_sample),
            "out_of_sample": m(&self.out_of_sample),
            "wf_sharpes": self.wf_sharpes,
            "wf_positive": self.wf_positive(),
            "stress_sharpe": self.stress_sharpe,
            "benchmark_sharpe": self.benchmark_sharpe,
            "dsr": self.dsr,
            "trials_eff": self.trials_eff,
            "cluster": self.cluster,
            "variants": self.variants,
            "checks": self.checks,
            "passed": self.passed,
            "score": self.score,
            "reasons": self.reasons,
            "current_position": self.current_position,
            "next_position": self.next_position,
            "target_weights": self.target_weights,
            "component_sizing": self.component_sizing,
            "cpcv_path_sharpes": self.cpcv_path_sharpes,
            "cpcv_median_sharpe": self.cpcv_median_sharpe,
            "cpcv_positive_paths": self.cpcv_positive_paths,
            "final_holdout": self.final_holdout,
            "error": self.error,
        })
    }

    /// Candidate metadata without exposing final-holdout results.
    pub fn selection_dict(&self) -> Value {
        let mut v = self.to_dict();
        v.as_object_mut().unwrap().remove("final_holdout");
        v
    }
}

/// Approximate per-trade returns inside a slice from position runs.
pub fn slice_trades(returns: &[f64], position: &[i8]) -> Vec<f64> {
    let n = position.len();
    let mut out = vec![];
    let mut t = 0;
    while t < n {
        if position[t] != 0 {
            let side = position[t];
            let s = t;
            while t < n && position[t] == side {
                t += 1;
            }
            let end = if t + 1 < n { t + 1 } else { n };
            let mut acc = 1.0;
            for r in &returns[s..end] {
                acc *= 1.0 + r;
            }
            out.push(acc - 1.0);
        } else {
            t += 1;
        }
    }
    out
}

pub fn downsample(equity: &[f64], points: usize) -> Vec<f64> {
    let n = equity.len();
    if n <= points {
        return equity.iter().map(|x| round_to(*x, 5)).collect();
    }
    // np.linspace(0, n-1, points).astype(int)
    let step = (n - 1) as f64 / (points - 1) as f64;
    (0..points)
        .map(|i| {
            let idx = if i == points - 1 {
                n - 1
            } else {
                (i as f64 * step) as usize
            };
            round_to(equity[idx], 5)
        })
        .collect()
}

/// Net returns of one CPCV test group `[start, stop]`, started flat and liquidated at the end.
pub fn score_cpcv_group(
    bars: &Bars,
    strategy: &Strategy,
    sig: &Signals,
    cfg: &BacktestConfig,
    start: usize,
    stop: usize,
    sizes: Option<&[f64]>,
) -> Result<Vec<f64>> {
    let left = start.saturating_sub(2);
    let offset = start - left;
    let w = left..stop + 1;
    let cost = cfg.cost();
    let input = SimInput {
        open: &bars.open[w.clone()],
        high: &bars.high[w.clone()],
        low: &bars.low[w.clone()],
        close: &bars.close[w.clone()],
        entry_l: &sig.el[w.clone()],
        exit_l: &sig.xl[w.clone()],
        entry_s: &sig.es[w.clone()],
        exit_s: &sig.xs[w.clone()],
        use_exit_l: sig.use_xl,
        use_exit_s: sig.use_xs,
        stop_loss: strategy.stop_loss.unwrap_or(0.0),
        take_profit: strategy.take_profit.unwrap_or(0.0),
        max_hold: strategy.max_hold_bars.unwrap_or(0),
        cost,
    };
    let (mut equity, last_pos, liquidation_exposure) = match sizes {
        None => {
            let o = simulate_unit(&input);
            let lp = *o.position.last().unwrap();
            (o.equity, lp, if lp != 0 { 1.0 } else { 0.0 })
        }
        Some(sz) => {
            let o = simulate_sized(&input, &sz[w]);
            let lp = *o.position.last().unwrap();
            let ex = o.exposure.last().unwrap().abs();
            (o.equity, lp, ex)
        }
    };
    if last_pos != 0 {
        if cost * liquidation_exposure >= 1.0 {
            return Err(BtError::value(
                "terminal liquidation cost exhausts the test account",
            ));
        }
        *equity.last_mut().unwrap() *= 1.0 - cost * liquidation_exposure;
    }
    if start == 0 {
        let mut out = vec![0.0];
        out.extend((1..equity.len()).map(|i| equity[i] / equity[i - 1] - 1.0));
        return Ok(out);
    }
    Ok((offset..equity.len())
        .map(|i| equity[i] / equity[i - 1] - 1.0)
        .collect())
}

fn warmup_of(strategy: &Strategy) -> Result<usize> {
    RULE_FIELDS
        .iter()
        .filter_map(|f| strategy.rule(f))
        .map(max_lookback)
        .max()
        .ok_or_else(|| BtError::value("max() iterable argument is empty"))
}

#[derive(Debug, Clone, PartialEq)]
pub struct SignalOnly {
    pub current_position: i8,
    pub next_position: i8,
    pub target_weights: BTreeMap<String, f64>,
}

fn sizing_for(
    unit_returns: &[f64],
    bars: &Bars,
    cfg: &BacktestConfig,
    ppy: f64,
) -> Result<(Option<Vec<f64>>, f64)> {
    match cfg.sizing_mode {
        SizingMode::Unit => Ok((None, 1.0)),
        SizingMode::FractionalKelly => {
            let fitted = fit_kelly(unit_returns, cfg.kelly_fraction, cfg.max_exposure)?;
            Ok((Some(vec![fitted; bars.len()]), fitted))
        }
        SizingMode::VolatilityTarget => {
            let s = volatility_sizes(
                &bars.close,
                cfg.volatility_lookback,
                cfg.target_annual_vol,
                ppy,
                cfg.max_exposure,
            )?;
            Ok((Some(s), cfg.max_exposure))
        }
    }
}

/// Compute current/next targets without validation folds or ranking metrics.
pub fn signal_only(
    bars: &Bars,
    strategy: &Strategy,
    cfg: &BacktestConfig,
    ppy: f64,
) -> Result<SignalOnly> {
    let n = bars.len();
    let warmup = warmup_of(strategy)?;
    if warmup as f64 >= n as f64 * 0.5 || n < 3 {
        return Err(BtError::value(format!(
            "insufficient bars for signal evaluation ({n} available)"
        )));
    }
    let evaluator = Evaluator::new(bars);
    let unit = run_backtest(
        bars,
        strategy,
        cfg.fee_bps,
        cfg.slippage_bps,
        cfg.allow_short,
        Some(&evaluator),
        None,
        1.0,
    )?;
    let start = warmup.min(n - 2);
    let split = ((unit.returns.len() - (start + 1)) as f64 * (1.0 - cfg.oos_fraction)) as usize;
    let (sizes, _) = sizing_for(&unit.returns[start + 1..start + 1 + split], bars, cfg, ppy)?;
    let sized;
    let result = match &sizes {
        None => &unit,
        Some(sz) => {
            sized = run_backtest(
                bars,
                strategy,
                cfg.fee_bps,
                cfg.slippage_bps,
                cfg.allow_short,
                Some(&evaluator),
                Some(sz),
                cfg.max_exposure,
            )?;
            &sized
        }
    };
    let size = sizes.as_ref().map_or(1.0, |s| *s.last().unwrap());
    let mut tw = BTreeMap::new();
    tw.insert(bars.symbol.clone(), result.next_position as f64 * size);
    Ok(SignalOnly {
        current_position: *result.position.last().unwrap(),
        next_position: result.next_position,
        target_weights: tw,
    })
}

fn evaluate_inner(
    ev: &mut Evaluation,
    bars: &Bars,
    strategy: &Strategy,
    cfg: &BacktestConfig,
    ppy: f64,
    evaluator: &Evaluator,
) -> Result<()> {
    let n = bars.len();
    let warmup = warmup_of(strategy)?;
    if warmup as f64 >= n as f64 * 0.5 {
        return Err(BtError::value(format!(
            "indicator look-back ({warmup} bars) too long for {n} bars of data"
        )));
    }
    if n < 3 {
        return Err(BtError::value(format!(
            "insufficient bars for evaluation ({n} available)"
        )));
    }
    let unit = run_backtest(
        bars,
        strategy,
        cfg.fee_bps,
        cfg.slippage_bps,
        cfg.allow_short,
        Some(evaluator),
        None,
        1.0,
    )?;
    let start = warmup.min(n - 2);
    let split = ((unit.returns.len() - (start + 1)) as f64 * (1.0 - cfg.oos_fraction)) as usize;
    let train = &unit.returns[start + 1..start + 1 + split];
    let (sizes, s) = sizing_for(train, bars, cfg, ppy)?;
    ev.component_sizing = ComponentSizing::from_cfg(cfg, s);
    let sized;
    let res = match &sizes {
        None => &unit,
        Some(sz) => {
            sized = run_backtest(
                bars,
                strategy,
                cfg.fee_bps,
                cfg.slippage_bps,
                cfg.allow_short,
                Some(evaluator),
                Some(sz),
                cfg.max_exposure,
            )?;
            &sized
        }
    };
    let rets = &res.returns[start + 1..];
    let pos = &res.position[start + 1..];
    ev.full = Some(summarize(rets, pos, &res.trade_returns, ppy));
    ev.in_sample = Some(summarize(
        &rets[..split],
        &pos[..split],
        &slice_trades(&rets[..split], &pos[..split]),
        ppy,
    ));
    ev.out_of_sample = Some(summarize(
        &rets[split..],
        &pos[split..],
        &slice_trades(&rets[split..], &pos[split..]),
        ppy,
    ));
    let folds = cfg.wf_folds.max(2);
    ev.wf_sharpes = array_split(rets.len(), folds)
        .into_iter()
        .map(|(a, b)| round_to(sharpe(&rets[a..b], ppy), 3))
        .collect();
    let stressed = run_backtest(
        bars,
        strategy,
        cfg.fee_bps * 2.0,
        cfg.slippage_bps * 2.0,
        cfg.allow_short,
        Some(evaluator),
        sizes.as_deref(),
        cfg.max_exposure,
    )?;
    ev.stress_sharpe = sharpe(&stressed.returns[start + 1..], ppy);
    let c = &bars.close[start..];
    let bh: Vec<f64> = (0..c.len() - 1).map(|i| (c[i + 1] - c[i]) / c[i]).collect();
    ev.benchmark_sharpe = sharpe(&bh, ppy);
    ev.sr_per_period = per_period_sharpe(rets);
    ev.returns = Some(rets.to_vec());
    ev.return_timestamps = Some(bars.ts[start + 1..].to_vec());
    let eq = &res.equity[start..];
    ev.equity_curve = if eq[0] > 0.0 {
        downsample(&eq.iter().map(|x| x / eq[0]).collect::<Vec<_>>(), 240)
    } else {
        downsample(eq, 240)
    };
    ev.current_position = *res.position.last().unwrap();
    ev.next_position = res.next_position;
    let last_size = sizes.as_ref().map_or(1.0, |s| *s.last().unwrap());
    ev.target_weights =
        BTreeMap::from([(bars.symbol.clone(), ev.next_position as f64 * last_size)]);

    let sig = build_signals(evaluator, strategy, cfg.allow_short)?;
    let score_group = |training: &[usize], testing: &[usize]| -> Result<Vec<f64>> {
        let valid_training: Vec<usize> = training.iter().copied().filter(|i| *i > start).collect();
        if valid_training.len() < 60 {
            return Err(BtError::value(
                "CPCV fold has fewer than 60 usable training observations",
            ));
        }
        if testing.iter().filter(|i| **i > start).count() < 20 {
            return Err(BtError::value(
                "CPCV group has fewer than 20 usable scored bars",
            ));
        }
        let kelly;
        let fold_sizes: Option<&[f64]> = match cfg.sizing_mode {
            SizingMode::Unit => None,
            SizingMode::FractionalKelly => {
                let tr: Vec<f64> = valid_training.iter().map(|i| unit.returns[*i]).collect();
                kelly = vec![fit_kelly(&tr, cfg.kelly_fraction, cfg.max_exposure)?; n];
                Some(&kelly)
            }
            SizingMode::VolatilityTarget => sizes.as_deref(),
        };
        score_cpcv_group(
            bars,
            strategy,
            &sig,
            cfg,
            testing[0],
            *testing.last().unwrap(),
            fold_sizes,
        )
    };
    let cpcv = evaluate_cpcv(
        &bars.ts,
        &unit.trade_entry_indices,
        &unit.trade_exit_indices,
        cfg,
        ppy,
        &score_group,
    )?;
    if cpcv.median_sharpe.is_none() || cpcv.positive_paths.is_none() {
        return Err(BtError::value(format!(
            "CPCV invalid fold(s): {}",
            invalid_fold_message(&cpcv)
        )));
    }
    ev.cpcv_path_sharpes = cpcv.path_sharpes;
    ev.cpcv_median_sharpe = cpcv.median_sharpe;
    ev.cpcv_positive_paths = cpcv.positive_paths;
    Ok(())
}

/// Invalid strategies are recorded on the evaluation, never crash the swarm.
pub fn evaluate_strategy(
    bars: &Bars,
    strategy: &Strategy,
    cfg: &BacktestConfig,
    ppy: f64,
    evaluator: Option<&Evaluator>,
) -> Evaluation {
    let mut ev = Evaluation::new(strategy.clone(), &bars.symbol);
    let local;
    let evaluator = match evaluator {
        Some(e) => e,
        None => {
            local = Evaluator::new(bars);
            &local
        }
    };
    if let Err(e) = evaluate_inner(&mut ev, bars, strategy, cfg, ppy, evaluator) {
        let msg = e.typed();
        ev.reasons = vec![format!("error: {msg}")];
        ev.error = Some(msg);
    }
    ev
}
