mod bt_common;

use bt_common::*;
use kawanan_core::backtest::pairs::{
    align_pair, evaluate_pair_strategy, pair_simulate, run_pair_backtest,
};
use kawanan_core::backtest::{AnyStrategy, BacktestConfig, PairStrategy, parse_strategy};
use kawanan_core::bars::Bars;
use std::collections::HashMap;

fn make_bars(symbol: &str, close: &[f64], ts: Option<Vec<i64>>) -> Bars {
    let mut b = bars_from(symbol, close, None, None, None, None);
    if let Some(ts) = ts {
        b.ts = ts;
    }
    b
}

fn oscillating(n: usize) -> (Bars, Bars) {
    let b: Vec<f64> = (0..n).map(|t| (4.0 + 0.003 * t as f64).exp()).collect();
    let a: Vec<f64> = (0..n)
        .map(|t| (0.2 + b[t].ln() + 0.025 * (t as f64 * 0.7).sin()).exp())
        .collect();
    (make_bars("A", &a, None), make_bars("B", &b, None))
}

fn strategy(max_hold: Option<usize>) -> PairStrategy {
    let mut p = PairStrategy::new("A", "B");
    p.hedge_lookback = 20;
    p.entry_z = 1.2;
    p.exit_z = 0.3;
    p.max_hold_bars = max_hold;
    p
}

#[test]
fn alignment_intersects_without_filling() {
    let a = make_bars("A", &[10.0, 11.0, 12.0], Some(vec![0, DAY_MS, 2 * DAY_MS]));
    let b = make_bars("B", &[20.0, 22.0], Some(vec![0, 2 * DAY_MS]));
    let (aa, bb) = align_pair(&a, &b).unwrap();
    assert_eq!(aa.ts, bb.ts);
    assert_eq!(aa.close, [10.0, 12.0]);
    assert_eq!(bb.close, [20.0, 22.0]);
}

#[test]
fn bad_timestamps_rejected() {
    for ts in [vec![0, 0], vec![DAY_MS, 0], vec![-1, 0]] {
        let a = make_bars("A", &[10.0, 11.0], Some(ts));
        let e = align_pair(&a, &make_bars("B", &[20.0, 21.0], None)).unwrap_err();
        assert!(e.msg.contains("timestamps"), "{e}");
    }
}

#[test]
fn invalid_prices_and_interval_rejected() {
    let (mut a, b) = oscillating(300);
    a.open[0] = f64::NAN;
    assert!(align_pair(&a, &b).unwrap_err().msg.contains("OHLC"));
    let (a, mut b) = oscillating(300);
    b.interval = "1h".into();
    assert!(align_pair(&a, &b).unwrap_err().msg.contains("daily"));
}

#[test]
fn zero_variance_and_forbidden_short_remain_flat() {
    let flat = run_pair_backtest(
        &make_bars("A", &[10.0; 60], None),
        &make_bars("B", &[20.0; 60], None),
        &strategy(None),
        1.0,
        1.0,
        true,
        None,
        1.0,
    )
    .unwrap();
    assert!(flat.returns.iter().all(|r| *r == 0.0));
    let (a, b) = oscillating(300);
    let no_short = run_pair_backtest(&a, &b, &strategy(None), 1.0, 1.0, false, None, 1.0).unwrap();
    assert!(no_short.exposure.iter().all(|e| *e == [0.0, 0.0]));
    assert!(no_short.event_start.is_empty());
}

#[test]
fn next_open_fills_freeze_shares_and_exact_turnover_costs() {
    let (a, b) = oscillating(300);
    let result = run_pair_backtest(&a, &b, &strategy(None), 10.0, 0.0, true, None, 1.0).unwrap();
    let first = result.event_start[0] as usize;
    assert!(first > 20);
    assert!(result.zscore[first - 1].abs() >= 1.2);
    let direction: i8 = if result.zscore[first - 1] < 0.0 {
        1
    } else {
        -1
    };
    assert_eq!(result.position[first], direction);
    let beta = result.beta[first - 1];
    let d = direction as f64;
    assert_all_close(
        &result.exposure[first],
        &[d / (1.0 + beta.abs()), d * -beta / (1.0 + beta.abs())],
        1e-9,
    );
    assert_close(result.returns[first], -0.001 / 1.001, 1e-9);
    assert!(result.exposure[first][0] * result.exposure[first][1] < 0.0);
    let gross = run_pair_backtest(&a, &b, &strategy(None), 0.0, 0.0, true, None, 1.0).unwrap();
    let last = |r: &[f64]| *r.last().unwrap();
    assert!(last(&result.equity) < last(&gross.equity));
    assert!(
        result
            .stress_returns
            .iter()
            .map(|r| 1.0 + r)
            .product::<f64>()
            < last(&result.equity)
    );
    let end = result.event_end[0] as usize;
    for t in first + 1..end {
        let shares = |i: usize| {
            [
                result.exposure[i][0] * result.equity[i] / a.close[i],
                result.exposure[i][1] * result.equity[i] / b.close[i],
            ]
        };
        assert_all_close(&shares(t), &shares(t - 1), 1e-9);
    }
}

#[test]
fn future_prices_cannot_change_earlier_fit_or_fills() {
    let (mut a, b) = oscillating(300);
    let original = run_pair_backtest(&a, &b, &strategy(None), 2.0, 3.0, true, None, 1.0).unwrap();
    for t in 100..a.len() {
        a.close[t] *= 1.1;
        a.open[t] *= 1.1;
    }
    let changed = run_pair_backtest(&a, &b, &strategy(None), 2.0, 3.0, true, None, 1.0).unwrap();
    for t in 0..100 {
        for (x, y) in [
            (original.beta[t], changed.beta[t]),
            (original.zscore[t], changed.zscore[t]),
        ] {
            assert!((x.is_nan() && y.is_nan()) || approx(x, y, 1e-9));
        }
        assert_close(original.returns[t], changed.returns[t], 1e-9);
        assert_all_close(&original.exposure[t], &changed.exposure[t], 1e-9);
    }
}

#[test]
fn holding_limit_and_terminal_event_intervals() {
    let (a, b) = oscillating(300);
    let r = run_pair_backtest(&a, &b, &strategy(Some(2)), 0.0, 0.0, true, None, 1.0).unwrap();
    assert!(!r.event_start.is_empty());
    assert!(
        r.event_end
            .iter()
            .zip(&r.event_start)
            .all(|(e, s)| e >= s && e - s <= 2)
    );
    assert_eq!(r.trade_returns.len(), r.event_start.len());
}

#[test]
fn evaluator_and_parser_keep_pair_leg_contract() {
    let (a, b) = oscillating(300);
    let AnyStrategy::Pair(pair) = parse_strategy(&strategy(None).spec()).unwrap() else {
        panic!("expected a pair")
    };
    let map = HashMap::from([("A".to_string(), a.clone()), ("B".to_string(), b.clone())]);
    let ev = evaluate_pair_strategy(&map, &pair, &BacktestConfig::default(), 252.0);
    assert!(ev.error.is_none(), "{:?}", ev.error);
    assert_eq!(ev.symbol, "A/B");
    assert_eq!((ev.current_position, ev.next_position), (0, 0));
    assert_eq!(ev.target_weights.keys().collect::<Vec<_>>(), ["A", "B"]);
    assert_eq!(ev.return_timestamps.as_deref().unwrap(), &a.ts[21..]);
    assert_eq!(
        ev.returns.as_ref().unwrap().len(),
        ev.return_timestamps.as_ref().unwrap().len()
    );
    let full = ev.full.as_ref().unwrap();
    assert!(full.trades > 0);
    assert_ne!(ev.stress_sharpe, full.sharpe);
    let short = HashMap::from([
        ("A".to_string(), a.slice(0, Some(21))),
        ("B".to_string(), b.slice(0, Some(21))),
    ]);
    let bad = evaluate_pair_strategy(&short, &pair, &BacktestConfig::default(), 252.0);
    assert!(bad.error.unwrap().contains("insufficient common"));
}

#[test]
fn pair_cpcv_rejects_insufficient_usable_training_rows() {
    let b: Vec<f64> = (0..200).map(|t| (4.0 + 0.003 * t as f64).exp()).collect();
    let a: Vec<f64> = (0..200)
        .map(|t| (0.2 + b[t].ln() + 0.025 * (t as f64 * 0.7).sin()).exp())
        .collect();
    let mut pair = PairStrategy::new("A", "B");
    pair.hedge_lookback = 145;
    pair.entry_z = 99.0;
    pair.exit_z = 0.3;
    let cfg = BacktestConfig {
        cpcv_groups: 3,
        cpcv_test_groups: 1,
        cpcv_embargo_fraction: 0.0,
        ..Default::default()
    };
    let map = HashMap::from([
        ("A".to_string(), make_bars("A", &a, None)),
        ("B".to_string(), make_bars("B", &b, None)),
    ]);
    let ev = evaluate_pair_strategy(&map, &pair, &cfg, 252.0);
    assert!(
        ev.error
            .unwrap()
            .contains("fewer than 60 usable training observations")
    );
}

#[test]
fn reversal_costs_and_invalid_fit_preserve_active_trade() {
    let a = make_bars("A", &[10.0; 26], None);
    let b = make_bars("B", &[20.0; 26], None);
    let (mut beta, mut z) = (vec![f64::NAN; 26], vec![f64::NAN; 26]);
    beta[20] = 1.0;
    z[20] = -3.0;
    beta[23] = 1.0;
    z[23] = 3.0;
    let r = pair_simulate(
        &a,
        &b,
        &strategy(None),
        &beta,
        &z,
        10.0 / 10000.0,
        true,
        &[1.0; 26],
    )
    .unwrap();
    assert_eq!(&r.position[21..24], &[1, 1, 1]);
    assert_eq!(r.position[24], -1);
    assert_close(r.turnover[24], 1.0 + 0.999 / 1.001, 1e-9);
    assert_eq!(r.event_start, [21, 24]);
    assert_eq!(r.event_end, [24, 25]);
    assert!(r.current_targets["A"] < 0.0 && 0.0 < r.current_targets["B"]);
}
