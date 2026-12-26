mod bt_common;

use bt_common::*;
use kawanan_core::backtest::engine::{Signals, run_backtest};
use kawanan_core::backtest::evaluate::{Evaluation, evaluate_strategy, score_cpcv_group};
use kawanan_core::backtest::gate::apply_gate;
use kawanan_core::backtest::metrics::{
    Summary, deflated_sharpe, effective_trials, max_drawdown, probabilistic_sharpe, sharpe,
};
use kawanan_core::backtest::num::{mean, std};
use kawanan_core::backtest::{BacktestConfig, GateConfig, evaluate_many};
use kawanan_core::synthetic::generate_bars;
use serde_json::json;
use std::sync::Arc;

fn bars() -> kawanan_core::bars::Bars {
    generate_bars("BT", 1500, "1d", None)
}

fn bt(
    b: &kawanan_core::bars::Bars,
    s: &kawanan_core::dsl::strategy::Strategy,
    fee: f64,
    slip: f64,
) -> kawanan_core::backtest::BacktestResult {
    run_backtest(b, s, fee, slip, true, None, None, 1.0).unwrap()
}

#[test]
fn always_long_equals_buy_and_hold() {
    let b = bars();
    let r = bt(&b, &rule("close > 0"), 0.0, 0.0);
    // signal at close of bar 1 -> fill at open of bar 2
    assert_close(
        *r.equity.last().unwrap(),
        b.close[b.len() - 1] / b.open[2],
        1e-10,
    );
    assert_eq!(r.n_trades, 1);
}

#[test]
fn costs_are_charged() {
    let b = bars();
    let free = *bt(&b, &rule("close > 0"), 0.0, 0.0).equity.last().unwrap();
    let paid = *bt(&b, &rule("close > 0"), 5.0, 5.0).equity.last().unwrap();
    assert_close(paid, free * (1.0 - 0.001), 1e-10);
}

fn cpcv_entry_before_group_start(size: Option<f64>) {
    let b = toy(&[100.0; 24]);
    let (start, stop) = (8, 14);
    let mut entry = vec![false; 24];
    entry[start - 1] = true;
    let empty: Arc<[bool]> = Arc::from(vec![false; 24]);
    let sig = Signals {
        el: Arc::from(entry),
        xl: empty.clone(),
        es: empty.clone(),
        xs: empty,
        use_xl: false,
        use_xs: false,
    };
    let cfg = BacktestConfig {
        fee_bps: 6.0,
        slippage_bps: 4.0,
        ..Default::default()
    };
    let s = st(json!({"entry_long": "close > 0", "max_hold_bars": 1}));
    let sizes = size.map(|x| vec![x; 24]);
    let returns = score_cpcv_group(&b, &s, &sig, &cfg, start, stop, sizes.as_deref()).unwrap();
    let cost = (cfg.fee_bps + cfg.slippage_bps) / 1e4;
    let (entry_ret, exit_ret) = match size {
        None => (-cost, -cost),
        Some(z) => (-(z * cost) / (1.0 + z * cost), -z * cost),
    };
    assert_close(returns[0], entry_ret, 1e-9);
    assert_close(returns[1], exit_ret, 1e-9);
}

#[test]
fn cpcv_scores_entry_before_group_start_unit() {
    cpcv_entry_before_group_start(None);
}

#[test]
fn cpcv_scores_entry_before_group_start_sized() {
    cpcv_entry_before_group_start(Some(0.5));
}

#[test]
fn single_cpcv_rejects_group_with_too_few_scored_bars() {
    let b = toy(&[100.0; 250]);
    let ev = evaluate_strategy(
        &b,
        &rule("sma(close,25) > 101"),
        &BacktestConfig::default(),
        252.0,
        None,
    );
    assert!(
        ev.error
            .as_deref()
            .unwrap()
            .contains("fewer than 20 usable scored bars"),
        "{:?}",
        ev.error
    );
}

#[test]
fn stop_loss_fills_at_stop_or_gap() {
    // enter at open of bar 2 (=100); bar 3 low touches 90 -> 5% stop fills at 95
    let s = st(json!({"entry_long": "close > 0", "exit_long": "close < 0", "stop_loss": 0.05}));
    let b = bars_from(
        "TOY",
        &[100.0, 100.0, 100.0, 97.0, 97.0],
        Some(&[100.0, 100.0, 100.0, 99.0, 97.0]),
        None,
        Some(&[100.0, 100.0, 100.0, 90.0, 97.0]),
        None,
    );
    assert_close(bt(&b, &s, 0.0, 0.0).equity[3], 0.95, 1e-9);
    // gap below the stop fills at the open, not at the stop
    let b = bars_from(
        "TOY",
        &[100.0, 100.0, 100.0, 80.0, 80.0],
        Some(&[100.0, 100.0, 100.0, 85.0, 80.0]),
        None,
        Some(&[100.0, 100.0, 100.0, 79.0, 80.0]),
        None,
    );
    assert_close(bt(&b, &s, 0.0, 0.0).equity[3], 0.85, 1e-9);
}

#[test]
fn max_hold_without_exit_holds_n_bars() {
    let b = toy(&[100.0, 100.0, 101.0, 102.0, 103.0, 104.0, 105.0, 106.0]);
    let s = st(json!({"entry_long": "dow == dow and close == 100", "max_hold_bars": 3}));
    let r = bt(&b, &s, 0.0, 0.0);
    assert_eq!(r.position.iter().filter(|p| **p != 0).count(), 3);
}

#[test]
fn short_profits_when_price_falls() {
    let b = toy(&[100.0, 100.0, 90.0, 80.0, 70.0]);
    let r = bt(&b, &st(json!({"entry_short": "close > 0"})), 0.0, 0.0);
    assert!(*r.equity.last().unwrap() > 1.0);
}

#[test]
fn metrics_basics() {
    let r = normals(0, 2000, 0.001, 0.01);
    assert_close(
        sharpe(&r, 252.0),
        mean(&r) / std(&r, 1) * 252f64.sqrt(),
        1e-12,
    );
    assert_close(max_drawdown(&[1.0, 2.0, 1.0, 3.0]), 0.5, 1e-12);
    assert!(probabilistic_sharpe(&r, 0.0) > 0.95);
    let noise: Vec<Vec<f64>> = (0..200)
        .map(|i| normals(1000 + i, 1000, 0.0, 0.01))
        .collect();
    let trials: Vec<f64> = noise.iter().map(|x| mean(x) / std(x, 0)).collect();
    // the best of 200 random strategies looks great but deflates to luck
    let best = trials
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .unwrap()
        .0;
    assert!(probabilistic_sharpe(&noise[best], 0.0) > 0.9);
    assert!(deflated_sharpe(&noise[best], &trials) < 0.6);
}

#[test]
fn effective_trials_clusters_duplicates() {
    let base: Vec<Vec<f64>> = (0..5).map(|i| normals(10 + i, 500, 0.0, 0.01)).collect();
    let mut dupes = vec![];
    for rep in 0..4u64 {
        for (i, row) in base.iter().enumerate() {
            let noise = normals(100 + rep * 10 + i as u64, 500, 0.0, 0.001);
            dupes.push(
                row.iter()
                    .zip(noise)
                    .map(|(a, b)| a + b)
                    .collect::<Vec<_>>(),
            );
        }
    }
    let (_, n, _) = effective_trials(&dupes, 0.7);
    assert_eq!(n, 5);
}

#[test]
fn evaluate_and_gate() {
    let b = bars();
    let cfg = BacktestConfig::default();
    let mut strategies: Vec<_> = [10, 20, 30, 40]
        .iter()
        .map(|n| st(json!({"name": format!("z{n}"), "entry_long": format!("zscore(close,{n}) < -2"), "exit_long": format!("zscore(close,{n}) > 0")})))
        .collect();
    strategies.push(st(
        json!({"name": "bad", "entry_long": "close > sma(close, 999)"}),
    ));
    let mut evals = evaluate_many(&b, &strategies, &cfg, 252.0, 1, None);
    apply_gate(&mut evals, &GateConfig::default(), None);
    let bad = evals.last().unwrap();
    assert!(bad.error.is_some() && !bad.passed); // look-back longer than half the data
    for e in &evals[..evals.len() - 1] {
        assert!(e.error.is_none(), "{:?}", e.error);
        assert!(e.full.is_some() && e.in_sample.is_some() && e.out_of_sample.is_some());
        assert_eq!(e.wf_sharpes.len(), cfg.wf_folds);
        assert!((0.0..=1.0).contains(&e.dsr));
        assert_eq!(e.passed, e.reasons.is_empty());
    }
}

#[test]
fn parallel_matches_serial() {
    let b = bars();
    let cfg = BacktestConfig::default();
    let strategies: Vec<_> = (10..110)
        .map(|n| {
            st(json!({"name": format!("s{n}"), "entry_long": format!("close > sma(close,{n})")}))
        })
        .collect();
    let a = evaluate_many(&b, &strategies, &cfg, 252.0, 1, None);
    let p = evaluate_many(&b, &strategies, &cfg, 252.0, 2, None);
    let sh = |v: &[Evaluation]| {
        v.iter()
            .map(|e| e.full.as_ref().map(|f| (f.sharpe * 1e10).round()))
            .collect::<Vec<_>>()
    };
    assert_eq!(sh(&a), sh(&p));
}

#[test]
fn single_strategy_evaluation() {
    let b = bars();
    let ev = evaluate_strategy(
        &b,
        &st(json!({"entry_long": "rsi(close,2) < 10", "max_hold_bars": 3})),
        &BacktestConfig::default(),
        252.0,
        None,
    );
    assert!(ev.error.is_none(), "{:?}", ev.error);
    assert!(ev.full.unwrap().trades > 10 && ev.equity_curve.len() > 10);
}

#[test]
fn gate_requires_cpcv_metrics() {
    let mut ev = Evaluation::new(rule("close > 0"), "X");
    ev.returns = Some((0..100).map(|i| -0.001 + 0.003 * i as f64 / 99.0).collect());
    ev.return_timestamps = Some((0..100).collect());
    ev.full = Some(Summary {
        trades: 30,
        max_drawdown: 0.0,
        calmar: 1.0,
        ..Default::default()
    });
    ev.in_sample = Some(Summary {
        sharpe: 1.0,
        ..Default::default()
    });
    ev.out_of_sample = Some(Summary {
        sharpe: 1.0,
        ..Default::default()
    });
    ev.wf_sharpes = vec![1.0, 1.0];
    ev.stress_sharpe = 1.0;
    ev.cpcv_median_sharpe = Some(-0.1);
    ev.cpcv_positive_paths = Some(0.8);
    let gate = GateConfig {
        min_dsr: 0.0,
        ..Default::default()
    };
    let mut evs = [ev];
    apply_gate(&mut evs, &gate, None);
    assert!(!evs[0].checks["cpcv"]);
    assert!(evs[0].reasons.iter().any(|r| r.starts_with("CPCV:")));
    assert_eq!(
        evs[0].reasons[0],
        "CPCV: median Sharpe -0.1 / positive paths 0.8 below 0.00 / 60%"
    );

    evs[0].cpcv_median_sharpe = Some(0.1);
    apply_gate(&mut evs, &gate, None);
    assert!(evs[0].checks["cpcv"]);
}
