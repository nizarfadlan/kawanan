//! Causal rolling log-spread research with fixed-share, next-open fills.
use std::collections::{BTreeMap, HashMap};

use super::cv::{evaluate_cpcv, invalid_fold_message};
use super::evaluate::{ComponentSizing, Evaluation, downsample, slice_trades};
use super::gate::intersect_sorted;
use super::metrics::{per_period_sharpe, sharpe, summarize};
use super::num::{array_split, dot, mean, psum, std};
use super::sizing::{fit_kelly, volatility_sizes};
use super::types::{BacktestConfig, BtError, PairStrategy, Result, SizingMode};
use crate::bars::Bars;

/// Gather rows `idx` of every column.
pub fn take_rows(bars: &Bars, idx: &[usize]) -> Bars {
    Bars {
        symbol: bars.symbol.clone(),
        interval: bars.interval.clone(),
        ts: idx.iter().map(|i| bars.ts[*i]).collect(),
        open: idx.iter().map(|i| bars.open[*i]).collect(),
        high: idx.iter().map(|i| bars.high[*i]).collect(),
        low: idx.iter().map(|i| bars.low[*i]).collect(),
        close: idx.iter().map(|i| bars.close[*i]).collect(),
        volume: idx.iter().map(|i| bars.volume[*i]).collect(),
        source: bars.source.clone(),
    }
}

/// Intersect validated daily UTC millisecond observations without filling gaps.
pub fn align_pair(bars_a: &Bars, bars_b: &Bars) -> Result<(Bars, Bars)> {
    for bars in [bars_a, bars_b] {
        if bars.interval != "1d" {
            return Err(BtError::value("pairs require daily (1d) bars"));
        }
        if bars.ts.iter().any(|t| *t < 0) || bars.ts.windows(2).any(|w| w[1] <= w[0]) {
            return Err(BtError::value(
                "pair timestamps must be strictly increasing unique UTC milliseconds",
            ));
        }
        for col in [&bars.open, &bars.high, &bars.low, &bars.close] {
            if col.iter().any(|v| !v.is_finite() || *v <= 0.0) {
                return Err(BtError::value(
                    "pair OHLC prices must be positive and finite",
                ));
            }
        }
    }
    let (mut ia, mut ib) = (vec![], vec![]);
    let (mut i, mut j) = (0, 0);
    while i < bars_a.ts.len() && j < bars_b.ts.len() {
        match bars_a.ts[i].cmp(&bars_b.ts[j]) {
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
    Ok((take_rows(bars_a, &ia), take_rows(bars_b, &ib)))
}

#[derive(Debug, Clone, Default)]
pub struct PairBacktestResult {
    pub timestamps: Vec<i64>,
    pub returns: Vec<f64>,
    pub equity: Vec<f64>,
    /// Close holdings / NAV, columns A and B.
    pub exposure: Vec<[f64; 2]>,
    /// Internal spread direction, never a scalar symbol holding.
    pub position: Vec<i8>,
    pub beta: Vec<f64>,
    pub zscore: Vec<f64>,
    pub turnover: Vec<f64>,
    pub trade_returns: Vec<f64>,
    /// Untrimmed aligned bar coordinates.
    pub event_start: Vec<i64>,
    pub event_end: Vec<i64>,
    pub current_targets: BTreeMap<String, f64>,
    pub next_targets: BTreeMap<String, f64>,
    pub stress_returns: Vec<f64>,
}

/// Rolling OLS log-price hedge ratio and spread z-score using only bars before `t`.
pub fn pair_signals(a: &Bars, b: &Bars, strategy: &PairStrategy) -> (Vec<f64>, Vec<f64>) {
    let n = a.len();
    let mut betas = vec![f64::NAN; n];
    let mut zs = vec![f64::NAN; n];
    let la: Vec<f64> = a.close.iter().map(|x| x.ln()).collect();
    let lb: Vec<f64> = b.close.iter().map(|x| x.ln()).collect();
    let lookback = strategy.hedge_lookback;
    for t in lookback..n {
        let x = &lb[t - lookback..t];
        let y = &la[t - lookback..t];
        let mx = mean(x);
        let my = mean(y);
        let xc: Vec<f64> = x.iter().map(|v| v - mx).collect();
        let variance = dot(&xc, &xc);
        if variance <= 1e-12 {
            continue;
        }
        let yc: Vec<f64> = y.iter().map(|v| v - my).collect();
        let beta = dot(&xc, &yc) / variance;
        let alpha = my - beta * mx;
        let residuals: Vec<f64> = x
            .iter()
            .zip(y)
            .map(|(xv, yv)| yv - alpha - beta * xv)
            .collect();
        let sd = std(&residuals, 1);
        if sd <= 1e-12 || !(sd + beta + alpha).is_finite() {
            continue;
        }
        betas[t] = beta;
        zs[t] = (la[t] - alpha - beta * lb[t] - mean(&residuals)) / sd;
    }
    (betas, zs)
}

/// Next-open target direction (and the leg weights when it changes) from the close-t z-score.
pub fn pair_decision(
    direction: i8,
    held: usize,
    z: f64,
    beta: f64,
    strategy: &PairStrategy,
    allow_short: bool,
) -> (i8, Option<[f64; 2]>) {
    let mut target = direction;
    if let Some(m) = strategy.max_hold_bars
        && held >= m
    {
        return (0, None);
    }
    if z.is_finite() && beta.is_finite() {
        if z <= -strategy.entry_z {
            target = 1;
        } else if z >= strategy.entry_z {
            target = -1;
        } else if (direction == 1 && z >= -strategy.exit_z)
            || (direction == -1 && z <= strategy.exit_z)
        {
            target = 0;
        }
        if target != 0 && target != direction {
            let t = target as f64;
            let d = 1.0 + beta.abs();
            let w = [t * 1.0 / d, t * -beta / d];
            if !allow_short && w.iter().any(|x| *x < 0.0) {
                return (if direction != 0 { 0 } else { direction }, None);
            }
            return (target, Some(w));
        }
    }
    (target, None)
}

#[allow(clippy::too_many_arguments)]
pub fn pair_simulate(
    a: &Bars,
    b: &Bars,
    strategy: &PairStrategy,
    betas: &[f64],
    zs: &[f64],
    cost: f64,
    allow_short: bool,
    sizes: &[f64],
) -> Result<PairBacktestResult> {
    let n = a.len();
    let mut equity = vec![1.0; n];
    let mut returns = vec![0.0; n];
    let mut exposures = vec![[0.0f64; 2]; n];
    let mut turnover = vec![0.0; n];
    let mut positions = vec![0i8; n];
    let mut shares = [0.0f64; 2];
    let (mut cash, mut direction, mut pending, mut entry, mut trade_nav) =
        (1.0f64, 0i8, 0i8, -1i64, 1.0f64);
    let mut pending_weights: Option<[f64; 2]> = None;
    let mut pending_size = 0.0f64;
    let (mut starts, mut ends, mut trades) = (vec![], vec![], vec![]);
    for t in 0..n {
        let opens = [a.open[t], b.open[t]];
        let closes = [a.close[t], b.close[t]];
        let mut nav = cash + (shares[0] * opens[0] + shares[1] * opens[1]);
        if pending != direction {
            if direction != 0 {
                let closing = (shares[0] * opens[0]).abs() + (shares[1] * opens[1]).abs();
                nav -= closing * cost;
                turnover[t] += if t > 0 {
                    closing / equity[t - 1]
                } else {
                    closing
                };
                cash = nav;
                shares = [0.0; 2];
                starts.push(entry);
                ends.push(t as i64);
                trades.push(nav / trade_nav - 1.0);
            }
            if pending != 0 {
                trade_nav = nav;
                let notional = nav * pending_size / (1.0 + cost * pending_size);
                let w = pending_weights
                    .ok_or_else(|| BtError::value("pair entry without hedge weights"))?;
                shares = [w[0] * notional / opens[0], w[1] * notional / opens[1]];
                let fee = ((shares[0] * opens[0]).abs() + (shares[1] * opens[1]).abs()) * cost;
                cash = nav - (shares[0] * opens[0] + shares[1] * opens[1]) - fee;
                turnover[t] += if t > 0 {
                    notional / equity[t - 1]
                } else {
                    notional
                };
                entry = t as i64;
            }
            direction = pending;
        }
        nav = cash + (shares[0] * closes[0] + shares[1] * closes[1]);
        if nav <= 0.0 || !nav.is_finite() {
            return Err(BtError::value(
                "pair account exhausted by fixed-share exposure",
            ));
        }
        equity[t] = nav;
        returns[t] = if t > 0 {
            nav / equity[t - 1] - 1.0
        } else {
            nav - 1.0
        };
        exposures[t] = [shares[0] * closes[0] / nav, shares[1] * closes[1] / nav];
        positions[t] = direction;
        let held = if direction != 0 {
            (t as i64 - entry + 1) as usize
        } else {
            0
        };
        let (p, w) = pair_decision(direction, held, zs[t], betas[t], strategy, allow_short);
        pending = p;
        pending_weights = w;
        pending_size = if pending != 0 { sizes[t] } else { 0.0 };
        if pending_size == 0.0 {
            pending = 0;
            pending_weights = None;
        }
    }
    let last = exposures[n - 1];
    let syms = [a.symbol.clone(), b.symbol.clone()];
    let current: BTreeMap<String, f64> = syms.iter().cloned().zip(last).collect();
    let next_values = if pending == direction {
        last
    } else if pending != 0 {
        let w = pending_weights.unwrap_or([0.0; 2]);
        [w[0] * pending_size, w[1] * pending_size]
    } else {
        [0.0; 2]
    };
    let next_targets: BTreeMap<String, f64> = syms.iter().cloned().zip(next_values).collect();
    if direction != 0 {
        let fee = ((shares[0] * a.close[n - 1]).abs() + (shares[1] * b.close[n - 1]).abs()) * cost;
        turnover[n - 1] += last[0].abs() + last[1].abs();
        equity[n - 1] -= fee;
        returns[n - 1] = equity[n - 1] / equity[n - 2] - 1.0;
        starts.push(entry);
        ends.push(n as i64 - 1);
        trades.push(equity[n - 1] / trade_nav - 1.0);
    }
    Ok(PairBacktestResult {
        timestamps: a.ts.clone(),
        returns,
        equity,
        exposure: exposures,
        position: positions,
        beta: betas.to_vec(),
        zscore: zs.to_vec(),
        turnover,
        trade_returns: trades,
        event_start: starts,
        event_end: ends,
        current_targets: current,
        next_targets,
        stress_returns: vec![],
    })
}

/// Replay explicit pair decisions with frozen shares and actual both-leg turnover.
#[allow(clippy::too_many_arguments)]
pub fn run_pair_backtest(
    bars_a: &Bars,
    bars_b: &Bars,
    strategy: &PairStrategy,
    fee_bps: f64,
    slippage_bps: f64,
    allow_short: bool,
    position_size: Option<&[f64]>,
    max_exposure: f64,
) -> Result<PairBacktestResult> {
    if bars_a.symbol != strategy.symbol_a || bars_b.symbol != strategy.symbol_b {
        return Err(BtError::value(
            "pair bars do not match ordered strategy symbols",
        ));
    }
    if !(fee_bps + slippage_bps).is_finite() || fee_bps < 0.0 || slippage_bps < 0.0 {
        return Err(BtError::value("pair costs must be finite and nonnegative"));
    }
    if !max_exposure.is_finite() || !(0.0 < max_exposure && max_exposure <= 1.0) {
        return Err(BtError::value("max_exposure must be in (0, 1]"));
    }
    let (a, b) = align_pair(bars_a, bars_b)?;
    if a.len() < strategy.hedge_lookback + 2 {
        return Err(BtError::value(
            "insufficient common observations for pair hedge lookback",
        ));
    }
    let ones;
    let sizes: &[f64] = match position_size {
        None => {
            ones = vec![1.0; a.len()];
            &ones
        }
        Some(s) => {
            if s.len() != a.len() {
                return Err(BtError::value(
                    "position_size must have one value per aligned bar",
                ));
            }
            if s.iter()
                .any(|x| !x.is_finite() || *x < 0.0 || *x > max_exposure)
            {
                return Err(BtError::value(
                    "position_size must be finite and in [0, max_exposure]",
                ));
            }
            s
        }
    };
    let (betas, zs) = pair_signals(&a, &b, strategy);
    let cost = (fee_bps + slippage_bps) / 10000.0;
    let mut result = pair_simulate(&a, &b, strategy, &betas, &zs, cost, allow_short, sizes)?;
    result.stress_returns = pair_simulate(
        &a,
        &b,
        strategy,
        &betas,
        &zs,
        cost * 2.0,
        allow_short,
        sizes,
    )?
    .returns;
    Ok(result)
}

fn evaluate_pair_inner(
    ev: &mut Evaluation,
    bars_by_symbol: &HashMap<String, Bars>,
    strategy: &PairStrategy,
    cfg: &BacktestConfig,
    ppy: f64,
) -> Result<()> {
    let get = |s: &str| {
        bars_by_symbol
            .get(s)
            .ok_or_else(|| BtError::key(format!("'{s}'")))
    };
    let (a, b) = align_pair(get(&strategy.symbol_a)?, get(&strategy.symbol_b)?)?;
    if a.len() < strategy.hedge_lookback + 2 {
        return Err(BtError::value(
            "insufficient common observations for pair hedge lookback",
        ));
    }
    let n = a.len();
    let (betas, zs) = pair_signals(&a, &b, strategy);
    let unit_sizes = vec![1.0; n];
    let cost = cfg.cost();
    let unit = pair_simulate(
        &a,
        &b,
        strategy,
        &betas,
        &zs,
        cost,
        cfg.allow_short,
        &unit_sizes,
    )?;
    let start = strategy.hedge_lookback + 1;
    let split = ((unit.returns.len() - start) as f64 * (1.0 - cfg.oos_fraction)) as usize;
    let mut s = 1.0;
    let sizes: Vec<f64> = match cfg.sizing_mode {
        SizingMode::Unit => unit_sizes.clone(),
        SizingMode::FractionalKelly => {
            let fitted = fit_kelly(
                &unit.returns[start..start + split],
                cfg.kelly_fraction,
                cfg.max_exposure,
            )?;
            s = fitted;
            vec![fitted; n]
        }
        SizingMode::VolatilityTarget => {
            s = cfg.max_exposure;
            volatility_sizes(
                &unit.equity,
                cfg.volatility_lookback,
                cfg.target_annual_vol,
                ppy,
                cfg.max_exposure,
            )?
        }
    };
    ev.component_sizing = ComponentSizing::from_cfg(cfg, s);
    let mut res = pair_simulate(&a, &b, strategy, &betas, &zs, cost, cfg.allow_short, &sizes)?;
    res.stress_returns = pair_simulate(
        &a,
        &b,
        strategy,
        &betas,
        &zs,
        cost * 2.0,
        cfg.allow_short,
        &sizes,
    )?
    .returns;
    let rets = &res.returns[start..];
    let pos = &res.position[start..];
    let mut full = summarize(rets, pos, &res.trade_returns, ppy);
    full.turnover_per_year = psum(&res.turnover[start..]) * ppy / rets.len() as f64;
    ev.full = Some(full);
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
    ev.wf_sharpes = array_split(rets.len(), cfg.wf_folds.max(2))
        .into_iter()
        .map(|(x, y)| sharpe(&rets[x..y], ppy))
        .collect();
    ev.stress_sharpe = sharpe(&res.stress_returns[start..], ppy);
    ev.sr_per_period = per_period_sharpe(rets);
    ev.returns = Some(rets.to_vec());
    ev.return_timestamps = Some(res.timestamps[start..].to_vec());
    let mut eq = vec![1.0];
    let mut acc = 1.0;
    for r in rets {
        acc *= 1.0 + r;
        eq.push(acc);
    }
    ev.equity_curve = downsample(&eq, 240);
    ev.target_weights = res.next_targets.clone();

    let score_group = |training: &[usize], testing: &[usize]| -> Result<Vec<f64>> {
        if training.iter().filter(|i| **i >= start).count() < 60 {
            return Err(BtError::value(
                "CPCV fold has fewer than 60 usable training observations",
            ));
        }
        if testing.iter().filter(|i| **i >= start).count() < 20 {
            return Err(BtError::value(
                "CPCV group has fewer than 20 usable scored bars",
            ));
        }
        let kelly;
        let fold_sizes: &[f64] = match cfg.sizing_mode {
            SizingMode::Unit => &unit_sizes,
            SizingMode::FractionalKelly => {
                let tr: Vec<f64> = training
                    .iter()
                    .filter(|i| **i >= start)
                    .map(|i| unit.returns[*i])
                    .collect();
                kelly = vec![fit_kelly(&tr, cfg.kelly_fraction, cfg.max_exposure)?; n];
                &kelly
            }
            SizingMode::VolatilityTarget => &sizes,
        };
        let (first, last) = (testing[0], *testing.last().unwrap());
        let left = first.saturating_sub(1);
        let group = pair_simulate(
            &a.slice(left, Some(last + 1)),
            &b.slice(left, Some(last + 1)),
            strategy,
            &betas[left..=last],
            &zs[left..=last],
            cost,
            cfg.allow_short,
            &fold_sizes[left..=last],
        )?;
        Ok(if first > 0 {
            group.returns[1..].to_vec()
        } else {
            group.returns
        })
    };
    let cpcv = evaluate_cpcv(
        &a.ts,
        &unit.event_start,
        &unit.event_end,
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

/// Build a pair scorecard without labelling its legs as a single LONG/SHORT.
pub fn evaluate_pair_strategy(
    bars_by_symbol: &HashMap<String, Bars>,
    strategy: &PairStrategy,
    cfg: &BacktestConfig,
    ppy: f64,
) -> Evaluation {
    let mut ev = Evaluation::new(
        strategy.clone(),
        &format!("{}/{}", strategy.symbol_a, strategy.symbol_b),
    );
    if let Err(e) = evaluate_pair_inner(&mut ev, bars_by_symbol, strategy, cfg, ppy) {
        let msg = e.typed();
        ev.reasons = vec![format!("error: {msg}")];
        ev.error = Some(msg);
    }
    ev
}

/// Exact-timestamp intersection of every pair leg, used by development validation.
pub fn common_timestamps(bars: &[&Bars]) -> Vec<i64> {
    let mut it = bars.iter();
    let Some(first) = it.next() else {
        return vec![];
    };
    it.fold(first.ts.clone(), |acc, b| intersect_sorted(&acc, &b.ts))
}
