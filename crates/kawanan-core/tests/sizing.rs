mod bt_common;

use bt_common::*;
use kawanan_core::backtest::engine::{SimInput, run_backtest, simulate};
use kawanan_core::backtest::num::{mean, std, var};
use kawanan_core::backtest::sizing::{fit_kelly, volatility_sizes};
use serde_json::json;

fn simulate_prices(
    prices: &[f64],
    sizes: Option<&[f64]>,
    cost: f64,
) -> kawanan_core::backtest::engine::SimOut {
    let n = prices.len();
    let (yes, no) = (vec![true; n], vec![false; n]);
    let input = SimInput {
        open: prices,
        high: prices,
        low: prices,
        close: prices,
        entry_l: &yes,
        exit_l: &no,
        entry_s: &no,
        exit_s: &no,
        use_exit_l: true,
        use_exit_s: false,
        stop_loss: 0.0,
        take_profit: 0.0,
        max_hold: 0,
        cost,
    };
    simulate(&input, sizes).unwrap()
}

#[test]
fn quarter_kelly_uses_sample_variance_and_training_only() {
    let mut returns = [-0.1, 0.1, 0.2, 0.9, -0.8];
    let expected = 0.25 * mean(&returns[..3]) / var(&returns[..3], 1);
    assert_close(
        fit_kelly(&returns[..3], 0.25, 1.0).unwrap(),
        expected,
        1e-12,
    );
    returns[3] = 50.0;
    returns[4] = -0.999;
    assert_close(
        fit_kelly(&returns[..3], 0.25, 1.0).unwrap(),
        expected,
        1e-12,
    );
    assert_eq!(fit_kelly(&[0.01, 0.02, 0.03], 0.25, 0.4).unwrap(), 0.4);
    assert_close(
        fit_kelly(&[f64::NAN, -0.1, 0.1, 0.2], 0.25, 1.0).unwrap(),
        expected,
        1e-12,
    );
}

#[test]
fn kelly_without_positive_estimable_edge_is_cash() {
    for r in [
        vec![],
        vec![0.1],
        vec![f64::NAN, f64::INFINITY],
        vec![-0.1, -0.2],
        vec![-0.1, 0.1],
        vec![0.1, 0.1],
    ] {
        assert_eq!(fit_kelly(&r, 0.25, 1.0).unwrap(), 0.0, "{r:?}");
    }
}

#[test]
fn kelly_rejects_invalid_risk_parameters() {
    for (fraction, maximum) in [
        (0.0, 1.0),
        (1.1, 1.0),
        (f64::NAN, 1.0),
        (0.25, 0.0),
        (0.25, 1.1),
    ] {
        assert!(
            fit_kelly(&[0.1, 0.2], fraction, maximum).is_err(),
            "{fraction} {maximum}"
        );
    }
}

#[test]
fn volatility_sizing_is_causal_and_falls_in_volatile_regime() {
    let changes: Vec<f64> = (0..5)
        .flat_map(|_| [0.01, -0.01])
        .chain((0..5).flat_map(|_| [0.10, -0.10]))
        .collect();
    let mut close = vec![100.0];
    for c in &changes {
        close.push(close.last().unwrap() * (1.0 + c));
    }
    let sizes = volatility_sizes(&close, 4, 0.10, 252.0, 0.8).unwrap();
    assert_eq!(&sizes[..4], &[0.0; 4]);
    assert_close(
        sizes[4],
        0.10 / (252f64.sqrt() * std(&changes[..4], 1)),
        1e-9,
    );
    assert!(sizes[14] < sizes[4]);
    let m = close.len();
    let mut changed = close.clone();
    for (k, c) in changed.iter_mut().enumerate().skip(12) {
        *c *= 2.0 + 6.0 * (k - 12) as f64 / (m - 13) as f64;
    }
    assert_eq!(
        volatility_sizes(&changed, 4, 0.10, 252.0, 0.8).unwrap()[..12],
        sizes[..12]
    );
    assert_eq!(
        volatility_sizes(&[1.0; 10], 3, 0.10, 252.0, 1.0).unwrap(),
        vec![0.0; 10]
    );
}

#[test]
fn public_simulation_boundaries_reject_invalid_sizes() {
    let bad: [Vec<f64>; 5] = [
        vec![1.0; 3],
        vec![0.0, 0.0, f64::NAN, 0.0],
        vec![0.0, 0.0, f64::INFINITY, 0.0],
        vec![0.0, -0.1, 0.0, 0.0],
        vec![0.0, 1.01, 0.0, 0.0],
    ];
    for sizes in bad {
        let p = [100.0; 4];
        let (yes, no) = (vec![true; 4], vec![false; 4]);
        let input = SimInput {
            open: &p,
            high: &p,
            low: &p,
            close: &p,
            entry_l: &yes,
            exit_l: &no,
            entry_s: &no,
            exit_s: &no,
            use_exit_l: true,
            use_exit_s: false,
            stop_loss: 0.0,
            take_profit: 0.0,
            max_hold: 0,
            cost: 0.0,
        };
        assert!(
            simulate(&input, Some(&sizes))
                .unwrap_err()
                .msg
                .contains("position_size")
        );
        let e = run_backtest(
            &toy(&p),
            &rule("close > 0"),
            0.0,
            0.0,
            true,
            None,
            Some(&sizes),
            1.0,
        )
        .unwrap_err();
        assert!(e.msg.contains("position_size"), "{e}");
    }
}

#[test]
fn configured_maximum_is_enforced_before_simulation() {
    let e = run_backtest(
        &toy(&[100.0; 4]),
        &rule("close > 0"),
        0.0,
        0.0,
        true,
        None,
        Some(&[0.5; 4]),
        0.4,
    )
    .unwrap_err();
    assert!(
        e.msg
            .contains("position_size must be finite and in [0, max_exposure]")
    );
    let e = run_backtest(
        &toy(&[100.0; 4]),
        &rule("close > 0"),
        0.0,
        0.0,
        true,
        None,
        Some(&[0.5; 4]),
        0.0,
    )
    .unwrap_err();
    assert!(e.msg.contains("max_exposure"));
}

#[test]
fn unit_simulation_preserves_exact_legacy_arithmetic() {
    let prices = [100.0, 100.0, 100.0, 110.0, 90.0, 95.0];
    let result = simulate_prices(&prices, None, 0.001);
    let mut expected = vec![1.0; 6];
    expected[2] = 1.0 - 0.001;
    for t in 3..6 {
        expected[t] = expected[t - 1] * (1.0 + (prices[t] / prices[t - 1] - 1.0));
    }
    assert_eq!(result.equity, expected);
    assert_eq!(result.position, [0, 0, 1, 1, 1, 1]);
    assert_eq!(result.trade_rets, [expected[5] - 1.0]);
    assert_eq!((result.n_trades, result.desired), (1, 1));
    let public = run_backtest(
        &toy(&prices),
        &rule("close > 0"),
        5.0,
        5.0,
        true,
        None,
        None,
        1.0,
    )
    .unwrap();
    assert_eq!(public.equity, expected);
    assert_eq!(public.exposure, [0.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
    assert_eq!(public.trade_entry_indices, [2]);
    assert_eq!(public.trade_exit_indices, [5]);
}

#[test]
fn reductions_increases_and_exit_pay_actual_share_turnover() {
    let cost = 0.01;
    let sizes = [0.0, 0.5, 0.25, 0.75, 0.0, 0.0, 0.0];
    let r = run_backtest(
        &toy(&[100.0; 7]),
        &rule("close > 0"),
        100.0,
        0.0,
        true,
        None,
        Some(&sizes),
        1.0,
    )
    .unwrap();
    let nav2 = 1.0 / (1.0 + cost * 0.5);
    let held2 = 0.5 * nav2;
    let held3 = 0.25 * (nav2 - cost * held2) / (1.0 - cost * 0.25);
    let nav3 = nav2 - cost * (held2 - held3);
    let held4 = 0.75 * (nav3 + cost * held3) / (1.0 + cost * 0.75);
    let nav4 = nav3 - cost * (held4 - held3);
    let nav5 = nav4 - cost * held4;
    assert_all_close(&r.equity, &[1.0, 1.0, nav2, nav3, nav4, nav5, nav5], 1e-9);
    assert_all_close(&r.exposure, &[0.0, 0.0, 0.5, 0.25, 0.75, 0.0, 0.0], 1e-9);
    assert_eq!(r.position, [0, 0, 1, 1, 1, 0, 0]);
    assert_eq!(r.n_trades, 1);
    assert_all_close(&r.trade_returns, &[nav5 - 1.0], 1e-9);
    assert_eq!(
        (r.trade_entry_indices.clone(), r.trade_exit_indices.clone()),
        (vec![2], vec![5])
    );
}

#[test]
fn gap_marks_carried_shares_then_rebalances_instead_of_resetting_weight_for_free() {
    let b = bars_from(
        "SIZE",
        &[100.0, 100.0, 120.0, 110.0],
        Some(&[100.0, 100.0, 100.0, 110.0]),
        Some(&[100.0, 100.0, 120.0, 110.0]),
        Some(&[100.0, 100.0, 100.0, 110.0]),
        None,
    );
    let cost = 0.01;
    let r = run_backtest(
        &b,
        &rule("close > 0"),
        100.0,
        0.0,
        true,
        None,
        Some(&[0.5; 4]),
        1.0,
    )
    .unwrap();
    let entry_notional = 0.5 / (1.0 + cost * 0.5);
    let cash = 1.0 - entry_notional * (1.0 + cost);
    let nav2 = cash + entry_notional * 1.2;
    let carried3 = entry_notional * 1.1;
    let pre3 = cash + carried3;
    let target3 = 0.5 * (pre3 - cost * carried3) / (1.0 - cost * 0.5);
    let nav3 = pre3 - cost * (carried3 - target3);
    assert_all_close(&r.equity[2..], &[nav2, nav3], 1e-9);
    assert_close(r.exposure[2], entry_notional * 1.2 / nav2, 1e-9);
    assert_close(r.exposure[3], 0.5, 1e-9);
}

#[test]
fn weighted_gap_stop_records_actual_event() {
    for short in [false, true] {
        let b = toy(&[100.0, 100.0, 100.0, if short { 120.0 } else { 80.0 }]);
        let s = if short {
            st(json!({"entry_short": "close > 0", "stop_loss": 0.1}))
        } else {
            st(json!({"entry_long": "close > 0", "stop_loss": 0.1}))
        };
        let r = run_backtest(&b, &s, 0.0, 0.0, true, None, Some(&[0.5; 4]), 1.0).unwrap();
        assert_close(*r.equity.last().unwrap(), 0.9, 1e-9);
        assert_eq!(*r.position.last().unwrap(), 0);
        assert_eq!(
            (r.trade_entry_indices, r.trade_exit_indices),
            (vec![2], vec![3])
        );
    }
}

#[test]
fn intrabar_entry_and_stop_is_not_lost_from_event_labels() {
    for sized in [false, true] {
        let b = bars_from(
            "SIZE",
            &[100.0; 4],
            None,
            Some(&[100.0, 100.0, 120.0, 100.0]),
            Some(&[100.0, 100.0, 80.0, 100.0]),
            Some(&[0.0, 1.0, 0.0, 0.0]),
        );
        let s = st(json!({"entry_long": "volume == 1", "stop_loss": 0.1, "take_profit": 0.1}));
        let sz = [0.5; 4];
        let r = run_backtest(
            &b,
            &s,
            0.0,
            0.0,
            true,
            None,
            if sized { Some(&sz[..]) } else { None },
            1.0,
        )
        .unwrap();
        assert_close(
            *r.equity.last().unwrap(),
            if sized { 0.95 } else { 0.9 },
            1e-9,
        );
        assert_eq!(r.position, [0; 4]);
        assert_eq!(
            (r.trade_entry_indices, r.trade_exit_indices),
            (vec![2], vec![2])
        );
    }
}

#[test]
fn reversal_closes_then_opens_with_both_costs_and_separate_sign_trades() {
    let cost = 0.01;
    let b = bars_from(
        "SIZE",
        &[100.0; 5],
        None,
        None,
        None,
        Some(&[0.0, 1.0, 2.0, 2.0, 2.0]),
    );
    let s = st(json!({"entry_long": "volume == 1", "entry_short": "volume == 2"}));
    let r = run_backtest(&b, &s, 100.0, 0.0, true, None, Some(&[0.5; 5]), 1.0).unwrap();
    let long_nav = 1.0 / (1.0 + 0.5 * cost);
    let after_close = long_nav * (1.0 - 0.5 * cost);
    let short_nav = after_close / (1.0 + 0.5 * cost);
    assert_all_close(&r.equity, &[1.0, 1.0, long_nav, short_nav, short_nav], 1e-9);
    assert_eq!(r.position, [0, 0, 1, -1, -1]);
    assert_eq!(r.n_trades, 2);
    assert_all_close(
        &r.trade_returns,
        &[after_close - 1.0, short_nav / after_close - 1.0],
        1e-9,
    );
    assert_eq!(
        (r.trade_entry_indices, r.trade_exit_indices),
        (vec![2, 3], vec![3, 4])
    );
}
