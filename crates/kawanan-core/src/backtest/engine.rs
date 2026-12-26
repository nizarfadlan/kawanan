//! Event-accurate bar backtester.
//!
//! Execution model (deliberately conservative, no look-ahead):
//!   * Signals are computed on the CLOSE of bar t.
//!   * Orders fill at the OPEN of bar t+1 (gaps are paid, not skipped).
//!   * Stop-loss / take-profit are checked intrabar against high/low; if both could trigger in the
//!     same bar the stop is assumed to hit first. A gap through the stop fills at the open.
//!   * Every change in position pays (fee + slippage) per unit of turnover; a long->short flip pays twice.
//!
//! Exit semantics when exit_long / exit_short is null:
//!   * with max_hold_bars -> hold for max_hold_bars (event trades)
//!   * without            -> exit when the entry condition stops being true (state trades)
use std::sync::Arc;

use super::types::{BtError, Result};
use crate::bars::Bars;
use crate::dsl::Evaluator;
use crate::dsl::strategy::Strategy;

pub struct SimInput<'a> {
    pub open: &'a [f64],
    pub high: &'a [f64],
    pub low: &'a [f64],
    pub close: &'a [f64],
    pub entry_l: &'a [bool],
    pub exit_l: &'a [bool],
    pub entry_s: &'a [bool],
    pub exit_s: &'a [bool],
    pub use_exit_l: bool,
    pub use_exit_s: bool,
    pub stop_loss: f64,
    pub take_profit: f64,
    pub max_hold: usize,
    pub cost: f64,
}

#[derive(Debug, Clone)]
pub struct SimOut {
    pub equity: Vec<f64>,
    pub position: Vec<i8>,
    pub trade_rets: Vec<f64>,
    pub n_trades: usize,
    /// Direction decided at the last close (executed at the next open).
    pub desired: i8,
    pub exposure: Vec<f64>,
    pub entries: Vec<i64>,
    pub exits: Vec<i64>,
}

/// Decide at close t what to hold from the next open; shared by unit and sized simulations.
#[inline]
fn decide(pos: i8, held: usize, t: usize, s: &SimInput) -> i8 {
    let mut desired;
    if pos == 1 {
        desired = 1;
        let leave = if s.use_exit_l {
            s.exit_l[t]
        } else {
            s.max_hold == 0 && !s.entry_l[t]
        };
        if leave || (s.max_hold > 0 && held >= s.max_hold) {
            desired = 0;
        }
        if s.entry_s[t] && !s.entry_l[t] {
            desired = -1;
        }
    } else if pos == -1 {
        desired = -1;
        let leave = if s.use_exit_s {
            s.exit_s[t]
        } else {
            s.max_hold == 0 && !s.entry_s[t]
        };
        if leave || (s.max_hold > 0 && held >= s.max_hold) {
            desired = 0;
        }
        if s.entry_l[t] && !s.entry_s[t] {
            desired = 1;
        }
    } else if s.entry_l[t] && !s.entry_s[t] {
        desired = 1;
    } else if s.entry_s[t] && !s.entry_l[t] {
        desired = -1;
    } else {
        desired = 0;
    }
    desired
}

/// Intrabar stop/take check: returns the exit price when triggered (stop checked first).
#[inline]
fn stop_take(pos: i8, s: &SimInput, t: usize, entry_px: f64) -> Option<f64> {
    let (sl, tp) = (s.stop_loss, s.take_profit);
    if pos == 1 {
        if sl > 0.0 && s.low[t] <= entry_px * (1.0 - sl) {
            return Some(s.open[t].min(entry_px * (1.0 - sl)));
        } else if tp > 0.0 && s.high[t] >= entry_px * (1.0 + tp) {
            return Some(s.open[t].max(entry_px * (1.0 + tp)));
        }
    } else if sl > 0.0 && s.high[t] >= entry_px * (1.0 + sl) {
        return Some(s.open[t].max(entry_px * (1.0 + sl)));
    } else if tp > 0.0 && s.low[t] <= entry_px * (1.0 - tp) {
        return Some(s.open[t].min(entry_px * (1.0 - tp)));
    }
    None
}

/// Unit-size simulation, recording actual execution events alongside.
pub fn simulate_unit(s: &SimInput) -> SimOut {
    let n = s.close.len();
    let mut equity = vec![1.0; n];
    let mut position = vec![0i8; n];
    let mut trade_rets = Vec::new();
    let mut entries = Vec::new();
    let mut exits = Vec::new();
    let mut entry_index = 0usize;
    let mut eq = 1.0f64;
    let mut pos = 0i8;
    let mut desired = 0i8;
    let mut entry_px = 0.0f64;
    let mut trade_start_eq = 1.0f64;
    let mut held = 0usize;
    let cost = s.cost;
    for t in 1..n {
        let mut start_px = s.close[t - 1];
        // 1) execute yesterday's decision at today's open
        if desired != pos {
            if pos != 0 {
                eq *= 1.0 + pos as f64 * (s.open[t] / s.close[t - 1] - 1.0);
                eq *= 1.0 - cost;
                trade_rets.push(eq / trade_start_eq - 1.0);
                entries.push(entry_index as i64);
                exits.push(t as i64);
            }
            if desired != 0 {
                eq *= 1.0 - cost;
                trade_start_eq = eq / (1.0 - cost); // trade P&L includes its entry cost
                entry_px = s.open[t];
                entry_index = t;
                held = 0;
            }
            pos = desired;
            start_px = s.open[t];
        }
        // 2) intrabar stop-loss / take-profit, then mark to close
        if pos != 0 {
            held += 1;
            let mut exited = false;
            if let Some(px) = stop_take(pos, s, t, entry_px) {
                eq *= if pos == 1 {
                    px / start_px
                } else {
                    1.0 - (px / start_px - 1.0)
                };
                exited = true;
            }
            if exited {
                eq *= 1.0 - cost;
                trade_rets.push(eq / trade_start_eq - 1.0);
                entries.push(entry_index as i64);
                exits.push(t as i64);
                pos = 0;
            } else {
                eq *= 1.0 + pos as f64 * (s.close[t] / start_px - 1.0);
            }
        }
        if eq < 0.0 {
            eq = 0.0;
        }
        equity[t] = eq;
        position[t] = pos;
        // 3) decide at the close what to hold from the next open
        desired = decide(pos, held, t, s);
    }
    // mark an open trade at the final close
    if pos != 0 {
        trade_rets.push(eq / trade_start_eq - 1.0);
        entries.push(entry_index as i64);
        exits.push(n as i64 - 1);
    }
    let exposure = position.iter().map(|p| *p as f64).collect();
    let n_trades = trade_rets.len();
    SimOut {
        equity,
        position,
        trade_rets,
        n_trades,
        desired,
        exposure,
        entries,
        exits,
    }
}

/// Fractional-NAV simulation: `sizes[t]` (decided at close t) is the NAV fraction held from open t+1.
pub fn simulate_sized(s: &SimInput, sizes: &[f64]) -> SimOut {
    let n = s.close.len();
    let cost = s.cost;
    let mut equity = vec![1.0; n];
    let mut position = vec![0i8; n];
    let mut exposure = vec![0.0; n];
    let mut trade_rets = Vec::new();
    let mut entries = Vec::new();
    let mut exits = Vec::new();
    let mut cash = 1.0f64;
    let mut quantity = 0.0f64;
    let mut pos = 0i8;
    let mut desired = 0i8;
    let mut entry_px = 0.0f64;
    let mut entry_index = 0usize;
    let mut trade_start_eq = 1.0f64;
    let mut held = 0usize;
    for t in 1..n {
        let mut px = s.open[t];
        let mut nav = cash + quantity * px;
        let target_pos = if sizes[t - 1] > 0.0 && nav > 0.0 {
            desired
        } else {
            0
        };
        if pos != target_pos {
            if pos != 0 {
                cash += quantity * px - cost * (quantity * px).abs();
                quantity = 0.0;
                trade_rets.push(cash / trade_start_eq - 1.0);
                entries.push(entry_index as i64);
                exits.push(t as i64);
            }
            if target_pos != 0 {
                trade_start_eq = cash;
                let weight = target_pos as f64 * sizes[t - 1];
                // Target the post-cost NAV fraction, so even a 100% allocation cannot borrow fees.
                let notional = weight * cash / (1.0 + cost * weight.abs());
                quantity = notional / px;
                cash -= notional + cost * notional.abs();
                entry_px = px;
                entry_index = t;
                held = 0;
            }
            pos = target_pos;
        } else if pos != 0 {
            let carried = quantity * px;
            let weight = pos as f64 * sizes[t - 1];
            let direction = if weight * nav >= carried { 1.0 } else { -1.0 };
            let notional =
                weight * (nav + direction * cost * carried) / (1.0 + direction * cost * weight);
            let turnover = notional - carried;
            cash -= turnover + cost * turnover.abs();
            quantity = notional / px;
        }
        if pos != 0 {
            held += 1;
            if let Some(p) = stop_take(pos, s, t, entry_px) {
                px = p;
                cash += quantity * px - cost * (quantity * px).abs();
                quantity = 0.0;
                trade_rets.push(cash / trade_start_eq - 1.0);
                entries.push(entry_index as i64);
                exits.push(t as i64);
                pos = 0;
            }
        }
        nav = cash + quantity * s.close[t];
        if nav <= 0.0 {
            if pos != 0 {
                trade_rets.push(-1.0);
                entries.push(entry_index as i64);
                exits.push(t as i64);
            }
            nav = 0.0;
            cash = 0.0;
            quantity = 0.0;
            pos = 0;
        }
        equity[t] = nav;
        position[t] = pos;
        exposure[t] = if nav > 0.0 {
            quantity * s.close[t] / nav
        } else {
            0.0
        };
        desired = decide(pos, held, t, s);
        if sizes[t] == 0.0 || nav <= 0.0 {
            desired = 0;
        }
    }
    if pos != 0 {
        trade_rets.push(equity[n - 1] / trade_start_eq - 1.0);
        entries.push(entry_index as i64);
        exits.push(n as i64 - 1);
    }
    let n_trades = trade_rets.len();
    SimOut {
        equity,
        position,
        trade_rets,
        n_trades,
        desired,
        exposure,
        entries,
        exits,
    }
}

pub fn validate_sizes(sizes: &[f64], n: usize, max_exposure: f64) -> Result<()> {
    if !max_exposure.is_finite() || !(0.0 < max_exposure && max_exposure <= 1.0) {
        return Err(BtError::value("max_exposure must be in (0, 1]"));
    }
    if sizes.len() != n {
        return Err(BtError::value("position_size must have one value per bar"));
    }
    if sizes
        .iter()
        .any(|x| !x.is_finite() || *x < 0.0 || *x > max_exposure)
    {
        return Err(BtError::value(
            "position_size must be finite and in [0, max_exposure]",
        ));
    }
    Ok(())
}

/// Unit sizes retain the original unit-size arithmetic and timing exactly.
pub fn simulate(input: &SimInput, position_size: Option<&[f64]>) -> Result<SimOut> {
    match position_size {
        None => Ok(simulate_unit(input)),
        Some(sizes) => {
            validate_sizes(sizes, input.close.len(), 1.0)?;
            Ok(simulate_sized(input, sizes))
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BacktestResult {
    pub equity: Vec<f64>,
    pub returns: Vec<f64>,
    pub position: Vec<i8>,
    pub trade_returns: Vec<f64>,
    pub n_trades: usize,
    pub next_position: i8,
    pub exposure: Vec<f64>,
    pub trade_entry_indices: Vec<i64>,
    pub trade_exit_indices: Vec<i64>,
}

/// Entry/exit masks of a strategy. `use_xl`/`use_xs` tell whether an explicit exit rule exists.
#[derive(Debug, Clone)]
pub struct Signals {
    pub el: Arc<[bool]>,
    pub xl: Arc<[bool]>,
    pub es: Arc<[bool]>,
    pub xs: Arc<[bool]>,
    pub use_xl: bool,
    pub use_xs: bool,
}

pub fn signals(ev: &Evaluator, strategy: &Strategy, allow_short: bool) -> Result<Signals> {
    let n = ev.bars().len();
    let cond = |e: &Option<String>| -> Result<Option<Arc<[bool]>>> {
        match e {
            Some(s) => ev.condition(s).map_err(BtError::expr),
            None => Ok(None),
        }
    };
    let falses: Arc<[bool]> = Arc::from(vec![false; n]);
    let el = cond(&strategy.entry_long)?;
    let xl = cond(&strategy.exit_long)?;
    let (es, xs) = if allow_short {
        (cond(&strategy.entry_short)?, cond(&strategy.exit_short)?)
    } else {
        (None, None)
    };
    Ok(Signals {
        use_xl: xl.is_some(),
        use_xs: xs.is_some(),
        el: el.unwrap_or_else(|| falses.clone()),
        xl: xl.unwrap_or_else(|| falses.clone()),
        es: es.unwrap_or_else(|| falses.clone()),
        xs: xs.unwrap_or(falses),
    })
}

pub fn sim_input<'a>(
    bars: &'a Bars,
    sig: &'a Signals,
    strategy: &Strategy,
    cost: f64,
) -> SimInput<'a> {
    SimInput {
        open: &bars.open,
        high: &bars.high,
        low: &bars.low,
        close: &bars.close,
        entry_l: &sig.el,
        exit_l: &sig.xl,
        entry_s: &sig.es,
        exit_s: &sig.xs,
        use_exit_l: sig.use_xl,
        use_exit_s: sig.use_xs,
        stop_loss: strategy.stop_loss.unwrap_or(0.0),
        take_profit: strategy.take_profit.unwrap_or(0.0),
        max_hold: strategy.max_hold_bars.unwrap_or(0),
        cost,
    }
}

/// `max_exposure` bounds `position_size` (default 1.0).
#[allow(clippy::too_many_arguments)]
pub fn run_backtest(
    bars: &Bars,
    strategy: &Strategy,
    fee_bps: f64,
    slippage_bps: f64,
    allow_short: bool,
    evaluator: Option<&Evaluator>,
    position_size: Option<&[f64]>,
    max_exposure: f64,
) -> Result<BacktestResult> {
    if let Some(sizes) = position_size {
        validate_sizes(sizes, bars.close.len(), max_exposure)?;
    }
    let local;
    let ev = match evaluator {
        Some(e) => e,
        None => {
            local = Evaluator::new(bars);
            &local
        }
    };
    let sig = signals(ev, strategy, allow_short)?;
    let cost = (fee_bps + slippage_bps) / 1e4;
    let input = sim_input(bars, &sig, strategy, cost);
    let out = match position_size {
        None => simulate_unit(&input),
        Some(sizes) => simulate_sized(&input, sizes),
    };
    let n = out.equity.len();
    let mut rets = vec![0.0; n];
    for t in 1..n {
        rets[t] = if out.equity[t - 1] > 0.0 {
            out.equity[t] / out.equity[t - 1] - 1.0
        } else {
            0.0
        };
    }
    Ok(BacktestResult {
        equity: out.equity,
        returns: rets,
        position: out.position,
        trade_returns: out.trade_rets,
        n_trades: out.n_trades,
        next_position: out.desired,
        exposure: out.exposure,
        trade_entry_indices: out.entries,
        trade_exit_indices: out.exits,
    })
}
