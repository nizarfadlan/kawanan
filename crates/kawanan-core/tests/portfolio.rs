//! Frozen development selection, component risk and executable portfolio accounting.
mod bt_common;

use bt_common::*;
use kawanan_core::backtest::evaluate::{ComponentSizing, Evaluation};
use kawanan_core::backtest::num::{digest, mean, var};
use kawanan_core::backtest::portfolio::{
    ConstructArgs, PortfolioPlan, construct_portfolio, evaluate_portfolio,
    validate_portfolio_development,
};
use kawanan_core::backtest::types::PortfolioSizingMode;
use kawanan_core::backtest::{
    BacktestConfig, GateConfig, PairStrategy, PortfolioConfig, SizingMode,
};
use kawanan_core::bars::Bars;
use kawanan_core::dsl::strategy::Strategy;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

struct Cand<'a> {
    symbol: &'a str,
    values: &'a [f64],
    score: f64,
    timestamps: Option<Vec<i64>>,
    strategy: Option<kawanan_core::backtest::AnyStrategy>,
    cluster: i64,
    targets: Option<BTreeMap<String, f64>>,
}

fn cand<'a>(symbol: &'a str, values: &'a [f64]) -> Cand<'a> {
    Cand {
        symbol,
        values,
        score: 1.0,
        timestamps: None,
        strategy: None,
        cluster: -1,
        targets: None,
    }
}

impl Cand<'_> {
    fn build(self) -> Evaluation {
        let strategy = self.strategy.unwrap_or_else(|| rule("close > 0").into());
        let mut ev = Evaluation::new(strategy, self.symbol);
        ev.returns = Some(self.values.to_vec());
        ev.return_timestamps = Some(
            self.timestamps
                .unwrap_or_else(|| (0..self.values.len() as i64).collect()),
        );
        ev.passed = true;
        ev.score = self.score;
        ev.cluster = self.cluster;
        ev.target_weights = self
            .targets
            .unwrap_or_else(|| BTreeMap::from([(self.symbol.to_string(), 1.0)]));
        ev.next_position = 1;
        ev
    }
}

fn streams(n: usize) -> (Vec<f64>, Vec<f64>) {
    let all = normals(97, 2 * n, 0.0, 1.0);
    let (mut a, mut b) = (all[..n].to_vec(), all[n..].to_vec());
    let (ma, mb) = (mean(&a), mean(&b));
    a.iter_mut().for_each(|x| *x -= ma);
    b.iter_mut().for_each(|x| *x -= mb);
    let k =
        a.iter().zip(&b).map(|(x, y)| x * y).sum::<f64>() / a.iter().map(|x| x * x).sum::<f64>();
    for (y, x) in b.iter_mut().zip(&a) {
        *y -= k * x;
    }
    (
        a.iter().map(|x| 0.002 + x * 0.01).collect(),
        b.iter().map(|x| 0.002 + x * 0.01).collect(),
    )
}

fn pbars(symbol: &str, prices: &[f64]) -> Bars {
    Bars {
        symbol: symbol.into(),
        interval: "1d".into(),
        ts: (0..prices.len() as i64).collect(),
        open: prices.to_vec(),
        high: prices.iter().map(|p| p * 1.001).collect(),
        low: prices.iter().map(|p| p * 0.999).collect(),
        close: prices.to_vec(),
        volume: vec![1.0; prices.len()],
        source: "synthetic".into(),
    }
}

fn loose() -> PortfolioConfig {
    PortfolioConfig {
        max_gross_exposure: 1.0,
        max_symbol_exposure: 1.0,
        target_annual_vol: 100.0,
        ..Default::default()
    }
}

fn args(dev_end: i64) -> ConstructArgs {
    ConstructArgs::new(dev_end)
}

fn with_holdout(dev_end: i64, hs: i64, he: i64) -> ConstructArgs {
    ConstructArgs {
        holdout_start: Some(hs),
        holdout_end: Some(he),
        ..ConstructArgs::new(dev_end)
    }
}

fn key(e: &Evaluation) -> String {
    format!("{}|{}", e.symbol, e.strategy.id())
}

fn map1(k: &str, v: f64) -> BTreeMap<String, f64> {
    BTreeMap::from([(k.to_string(), v)])
}

fn rebuild_hash(v: &mut Value) {
    let obj = v.as_object_mut().unwrap();
    obj.remove("payload_hash");
    let h = digest(&Value::Object(obj.clone())).unwrap();
    obj.insert("payload_hash".into(), json!(h));
}

fn bcfg(fee: f64, slip: f64) -> BacktestConfig {
    BacktestConfig {
        fee_bps: fee,
        slippage_bps: slip,
        ..Default::default()
    }
}

#[test]
fn score_ties_and_distinct_clusters_are_deterministic() {
    let (a, b) = streams(120);
    let mk = || {
        let first = Cand {
            score: 2.0,
            cluster: 4,
            ..cand("AAA", &a)
        }
        .build();
        let variant = Cand {
            score: 2.0,
            cluster: 4,
            strategy: Some(rule("close > 1").into()),
            ..cand("AAA", &b)
        }
        .build();
        let other = Cand {
            score: 3.0,
            ..cand("BBB", &b)
        }
        .build();
        (first, variant, other)
    };
    let (first, variant, other) = mk();
    let expected = if key(&first) <= key(&variant) {
        key(&first)
    } else {
        key(&variant)
    };
    let cfg = PortfolioConfig {
        max_strategies: 2,
        max_abs_correlation: 1.0,
        ..loose()
    };
    let mut forward = vec![variant, first, other];
    let plan = construct_portfolio(&mut forward, &cfg, args(120)).unwrap();
    let (first, variant, other) = mk();
    let mut reverse = vec![other.clone(), first, variant];
    let rev = construct_portfolio(&mut reverse, &cfg, args(120)).unwrap();
    assert_eq!(plan.selected_keys(), [key(&other), expected.clone()]);
    assert_eq!(rev.id().unwrap(), plan.id().unwrap());
    assert_eq!(
        forward
            .iter()
            .find(|e| key(e) == expected)
            .unwrap()
            .variants,
        2
    );
}

#[test]
fn correlations_use_exact_dates_not_trailing_lengths_or_display_equity() {
    let (a, b) = streams(180);
    // Same returns on common dates despite unrelated leading and trailing observations.
    let first = cand("AAA", &a[..120]).build();
    let duplicate = Cand {
        timestamps: Some((40..160).collect()),
        score: 0.5,
        ..cand("BBB", &a[40..160])
    }
    .build();
    let offset = Cand {
        timestamps: Some((20..140).collect()),
        score: 0.4,
        ..cand("CCC", &b[20..140])
    }
    .build();
    let mut evals = vec![offset, duplicate, first];
    for e in evals.iter_mut() {
        e.equity_curve = vec![1.0, 2.0, 3.0];
    }
    let plan = construct_portfolio(&mut evals, &loose(), args(140)).unwrap();
    let symbols: Vec<_> = plan.strategies.iter().map(|m| m.symbol.as_str()).collect();
    assert_eq!(symbols, ["AAA", "CCC"]);
    assert_eq!(plan.timestamps, (20..120).collect::<Vec<i64>>());
    let rejected = plan.validation["development"]["rejected"]
        .as_object()
        .unwrap();
    assert!(rejected.keys().next().unwrap().contains("BBB|"));
}

#[test]
fn exclusive_cutoff_keeps_tail_changes_out_of_membership_and_weights() {
    let (a, b) = streams(120);
    let mut changed_values = a[..80].to_vec();
    changed_values.extend(b[80..].iter().map(|x| x * -100.0));
    let p1 = construct_portfolio(&mut [cand("AAA", &a).build()], &loose(), args(80)).unwrap();
    let p2 = construct_portfolio(
        &mut [cand("AAA", &changed_values).build()],
        &loose(),
        args(80),
    )
    .unwrap();
    assert_eq!(p1.id().unwrap(), p2.id().unwrap());
    assert_eq!(p1.capital_weights, p2.capital_weights);
    assert_eq!(*p1.timestamps.last().unwrap(), 79);
}

#[test]
fn invalid_streams_are_cash() {
    let ones = vec![1.0; 120];
    let ramp59: Vec<f64> = (0..59).map(|i| i as f64 * 0.001).collect();
    let mut with_nan: Vec<f64> = (0..119).map(|i| i as f64 * 0.001).collect();
    with_nan.insert(0, f64::NAN);
    let ramp120: Vec<f64> = (0..120).map(|i| i as f64 * 0.001).collect();
    let cases: Vec<(Vec<f64>, Vec<i64>)> = vec![
        (ones, (0..120).collect()),
        (ramp59, (0..59).collect()),
        (with_nan, (0..120).collect()),
        (ramp120, vec![0; 120]),
    ];
    for (values, ts) in &cases {
        let mut e = [Cand {
            timestamps: Some(ts.clone()),
            ..cand("AAA", values)
        }
        .build()];
        let plan = construct_portfolio(&mut e, &PortfolioConfig::default(), args(200)).unwrap();
        assert!(plan.is_cash());
        assert!(plan.strategies.is_empty());
        assert!(
            !plan.validation["development"]["rejected"]
                .as_object()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn pair_and_opposing_single_components_cannot_net_away_symbol_caps() {
    let (a, b) = streams(120);
    let mut pair = PairStrategy::new("AAA", "BBB");
    pair.hedge_lookback = 20;
    let pair_id = pair.id();
    let pair_ev = Cand {
        strategy: Some(pair.into()),
        targets: Some(BTreeMap::from([
            ("AAA".into(), 0.25),
            ("BBB".into(), -0.75),
        ])),
        ..cand("AAA/BBB", &a)
    }
    .build();
    let single = Cand {
        targets: Some(map1("AAA", -1.0)),
        ..cand("AAA", &b)
    }
    .build();
    let cfg = PortfolioConfig {
        target_annual_vol: 100.0,
        ..Default::default()
    };
    let plan = construct_portfolio(&mut [pair_ev, single], &cfg, args(120)).unwrap();
    let component = &plan.component_contributions[&format!("AAA/BBB|{pair_id}")];
    assert_close(component["AAA"] / component["BBB"], -1.0 / 3.0, 1e-9);
    let all: Vec<_> = plan.component_contributions.values().collect();
    assert!(
        all.iter()
            .map(|l| l.get("AAA").map_or(0.0, |w| w.abs()))
            .sum::<f64>()
            <= 0.1 + 1e-12
    );
    assert!(
        all.iter()
            .flat_map(|l| l.values())
            .map(|w| w.abs())
            .sum::<f64>()
            <= 0.5 + 1e-12
    );
    assert_close(
        plan.target_weights["AAA"],
        all.iter()
            .map(|l| l.get("AAA").copied().unwrap_or(0.0))
            .sum(),
        1e-9,
    );
}

#[test]
fn kelly_multiplier_and_negative_expectancy_cash() {
    let a: Vec<f64> = (0..60).flat_map(|_| [-0.02, 0.021]).collect();
    let cfg = PortfolioConfig {
        kelly_fraction: 0.25,
        ..loose()
    };
    let plan = construct_portfolio(&mut [cand("AAA", &a).build()], &cfg, args(120)).unwrap();
    assert_close(
        *plan.capital_weights.values().next().unwrap(),
        0.25 * mean(&a) / var(&a, 1),
        1e-9,
    );
    let neg: Vec<f64> = a.iter().map(|x| -x.abs()).collect();
    assert!(
        construct_portfolio(&mut [cand("AAA", &neg).build()], &cfg, args(120))
            .unwrap()
            .is_cash()
    );
    let zero = PortfolioConfig {
        kelly_fraction: 0.0,
        ..loose()
    };
    assert!(
        construct_portfolio(&mut [cand("AAA", &a).build()], &zero, args(120))
            .unwrap()
            .is_cash()
    );
    assert!(
        construct_portfolio(&mut [], &cfg, args(120))
            .unwrap()
            .is_cash()
    );
}

fn cov2(a: &[f64], b: &[f64]) -> [[f64; 2]; 2] {
    let (ma, mb) = (mean(a), mean(b));
    let n = a.len() as f64 - 1.0;
    let c = |x: &[f64], mx: f64, y: &[f64], my: f64| {
        x.iter()
            .zip(y)
            .map(|(p, q)| (p - mx) * (q - my))
            .sum::<f64>()
            / n
    };
    [
        [c(a, ma, a, ma), c(a, ma, b, mb)],
        [c(b, mb, a, ma), c(b, mb, b, mb)],
    ]
}

#[test]
fn inverse_volatility_and_downward_portfolio_vol_target() {
    let (a, b) = streams(120);
    let mb = mean(&b);
    let b: Vec<f64> = b.iter().map(|x| mb + (x - mb) * 2.0).collect();
    let mk = || vec![cand("AAA", &a).build(), cand("BBB", &b).build()];
    let cfg = PortfolioConfig {
        sizing_mode: PortfolioSizingMode::VolatilityTarget,
        ..loose()
    };
    let plan = construct_portfolio(&mut mk(), &cfg, args(120)).unwrap();
    let (wa, wb) = (
        plan.capital_weights[&format!("AAA|{}", rule("close > 0").id())],
        plan.capital_weights[&format!("BBB|{}", rule("close > 0").id())],
    );
    assert_close(wa / wb, var(&b, 1).sqrt() / var(&a, 1).sqrt(), 1e-9);
    assert_close(wa + wb, 1.0, 1e-9);
    let tight = PortfolioConfig {
        sizing_mode: PortfolioSizingMode::VolatilityTarget,
        max_symbol_exposure: 1.0,
        max_gross_exposure: 1.0,
        target_annual_vol: 0.01,
        ..Default::default()
    };
    let limited = construct_portfolio(&mut mk(), &tight, args(120)).unwrap();
    let w: Vec<f64> = limited.capital_weights.values().copied().collect(); // AAA, BBB (sorted keys)
    let c = cov2(&a, &b);
    let vol = (w[0] * (c[0][0] * w[0] + c[0][1] * w[1]) + w[1] * (c[1][0] * w[0] + c[1][1] * w[1]))
        * 252.0;
    assert_close(vol.sqrt(), 0.01, 1e-9);
}

#[test]
fn allocation_requires_joint_common_dates_not_only_pairwise_overlap() {
    let (a, b) = streams(180);
    let c = normals(81, 180, 0.003, 0.01);
    let mut inputs = vec![
        Cand {
            score: 3.0,
            ..cand("A", &a[..120])
        }
        .build(),
        Cand {
            score: 2.0,
            timestamps: Some((40..160).collect()),
            ..cand("B", &b[..120])
        }
        .build(),
        Cand {
            score: 1.0,
            timestamps: Some((80..200).collect()),
            ..cand("C", &c[..120])
        }
        .build(),
    ];
    let cfg = PortfolioConfig {
        max_abs_correlation: 1.0,
        ..loose()
    };
    let plan = construct_portfolio(&mut inputs, &cfg, args(200)).unwrap();
    assert_eq!(plan.strategies.len(), 2);
    assert_eq!(plan.timestamps, (40..120).collect::<Vec<i64>>());
}

fn single_plan(
    values: &[f64],
    strat: Option<Strategy>,
    hs: i64,
    he: i64,
) -> (PortfolioPlan, Evaluation) {
    let mut c = cand("AAA", values);
    if let Some(s) = strat {
        c.strategy = Some(s.into());
    }
    let ev = c.build();
    let cfg = PortfolioConfig {
        target_annual_vol: 100.0,
        ..Default::default()
    };
    let plan = construct_portfolio(&mut [ev.clone()], &cfg, with_holdout(120, hs, he)).unwrap();
    (plan, ev)
}

fn one(sym: &str, b: Bars) -> HashMap<String, Bars> {
    HashMap::from([(sym.to_string(), b)])
}

#[test]
fn full_resolution_replay_charges_entries_resizing_and_terminal_exit() {
    let (a, _) = streams(120);
    let (plan, ev) = single_plan(&a, None, 120, 125);
    let mut prices = vec![100.0; 120];
    prices.extend([100.0, 110.0, 90.0, 105.0, 100.0]);
    let history = one("AAA", pbars("AAA", &prices));
    let result = evaluate_portfolio(&plan, &history, &bcfg(10.0, 0.0), 252.0, false).unwrap();
    let free = evaluate_portfolio(&plan, &history, &bcfg(0.0, 0.0), 252.0, false).unwrap();
    assert_eq!(result.timestamps, (120..125).collect::<Vec<i64>>());
    assert_eq!(result.returns.len(), 5);
    assert!(result.transaction_costs[0] > 0.0);
    assert!(result.transaction_costs[2] > 0.0); // resizing after the prior price move
    assert!(*result.transaction_costs.last().unwrap() > 0.0);
    assert!(result.equity.last().unwrap() < free.equity.last().unwrap());
    let mut acc = 1.0;
    for (r, e) in result.returns.iter().zip(&result.equity[1..]) {
        acc *= 1.0 + r;
        assert_close(acc, *e, 1e-9);
    }
    assert!(
        result.exposure["AAA"]
            .iter()
            .all(|x| x.abs() <= 0.1 + 1e-12)
    );
    assert_close(plan.capital_weights[&key(&ev)], 0.1, 1e-9);
}

#[test]
fn stop_roundtrip_same_bar_pays_both_sides_and_starts_holdout_flat() {
    let (a, _) = streams(120);
    let s = st(json!({"entry_long": "close > 0", "stop_loss": 0.05}));
    let cfg = PortfolioConfig {
        target_annual_vol: 100.0,
        ..Default::default()
    };
    let mut ev = [cand("AAA", &a).build()];
    ev[0].strategy = s.into();
    let plan = construct_portfolio(&mut ev, &cfg, with_holdout(120, 120, 121)).unwrap();
    let mut history = pbars("AAA", &[100.0; 121]);
    *history.low.last_mut().unwrap() = 90.0;
    let result =
        evaluate_portfolio(&plan, &one("AAA", history), &bcfg(10.0, 0.0), 252.0, false).unwrap();
    assert!(result.returns[0] < -0.005);
    assert!(result.turnover[0] > 0.19);
    assert_eq!(result.exposure["AAA"][0], 0.0);
    assert!(result.transaction_costs[0] > 0.00019);
}

#[test]
fn pair_replay_preserves_component_hedge_and_charges_both_legs() {
    let n = 160;
    let b: Vec<f64> = (0..n).map(|x| (4.0 + x as f64 * 0.002).exp()).collect();
    let a: Vec<f64> = (0..n)
        .map(|x| (1.0 + 0.8 * b[x].ln() + 0.04 * (x as f64 / 3.0).sin()).exp())
        .collect();
    let mut pair = PairStrategy::new("AAA", "BBB");
    pair.hedge_lookback = 20;
    pair.entry_z = 1.0;
    pair.exit_z = 0.2;
    let pair_id = pair.id();
    let (training, _) = streams(120);
    let mut ev = [Cand {
        strategy: Some(pair.into()),
        targets: Some(BTreeMap::from([("AAA".into(), 0.6), ("BBB".into(), -0.4)])),
        ..cand("AAA/BBB", &training)
    }
    .build()];
    let cfg = PortfolioConfig {
        target_annual_vol: 100.0,
        ..Default::default()
    };
    let plan = construct_portfolio(&mut ev, &cfg, with_holdout(120, 120, n as i64)).unwrap();
    let bars = HashMap::from([
        ("AAA".to_string(), pbars("AAA", &a)),
        ("BBB".to_string(), pbars("BBB", &b)),
    ]);
    let result = evaluate_portfolio(&plan, &bars, &bcfg(5.0, 5.0), 252.0, false).unwrap();
    let legs = &result.component_contributions[&format!("AAA/BBB|{pair_id}")];
    let (la, lb) = (&legs["AAA"], &legs["BBB"]);
    let held: Vec<usize> = (0..la.len())
        .filter(|i| la[*i].abs() > 0.0 && lb[*i].abs() > 0.0)
        .collect();
    assert!(!held.is_empty());
    // During an uninterrupted trade the share ratio, unlike marked weights, remains frozen.
    let ratio: Vec<f64> = held
        .iter()
        .map(|i| (la[*i] / a[120 + i]) / (lb[*i] / b[120 + i]))
        .collect();
    assert!(ratio.windows(2).any(|w| (w[1] - w[0]).abs() < 1e-10));
    assert!((0..la.len()).all(|i| la[i].abs() + lb[i].abs() <= 0.5 + 1e-12));
    assert!(la.iter().all(|x| x.abs() <= 0.1 + 1e-12) && lb.iter().all(|x| x.abs() <= 0.1 + 1e-12));
    assert!(result.transaction_costs.iter().sum::<f64>() > 0.0);
}

#[test]
fn cash_replay_and_compact_artifact_identity() {
    let a = ConstructArgs {
        run_id: Some(17),
        source: "binance".into(),
        feed: Some("iex".into()),
        adjustment: Some("split".into()),
        ..with_holdout(120, 120, 125)
    };
    let plan = construct_portfolio(&mut [], &PortfolioConfig::default(), a).unwrap();
    let text = serde_json::to_string(&plan.to_dict().unwrap()).unwrap();
    let payload: Value = serde_json::from_str(&text).unwrap();
    let restored = PortfolioPlan::from_value(&payload).unwrap();
    assert_eq!(restored.id().unwrap(), plan.id().unwrap());
    assert!(restored.is_cash());
    let replay = evaluate_portfolio(
        &restored,
        &one("AAA", pbars("AAA", &[100.0; 125])),
        &BacktestConfig::default(),
        252.0,
        false,
    )
    .unwrap();
    assert_eq!(replay.equity, vec![1.0; 6]);
    assert_eq!(replay.transaction_costs.iter().sum::<f64>(), 0.0);
    assert!(payload.get("returns").is_none() && payload.get("timestamps").is_none());
    assert!(replay.to_dict().get("returns").is_none());
}

fn nonempty_plan() -> PortfolioPlan {
    let (a, _) = streams(120);
    let a_args = ConstructArgs {
        source: "binance".into(),
        feed: Some("iex".into()),
        adjustment: Some("split".into()),
        ..args(120)
    };
    construct_portfolio(
        &mut [cand("AAA", &a).build()],
        &PortfolioConfig::default(),
        a_args,
    )
    .unwrap()
}

#[test]
fn nonempty_artifact_roundtrip_and_tamper_rejection() {
    let plan = nonempty_plan();
    let payload: Value =
        serde_json::from_str(&serde_json::to_string(&plan.to_dict().unwrap()).unwrap()).unwrap();
    let restored = PortfolioPlan::from_value(&payload).unwrap();
    assert_eq!(restored.to_dict().unwrap(), payload);
    for (field, value) in [
        (
            "capital_weights",
            json!({plan.selected_keys()[0].clone(): 0.9}),
        ),
        ("eligible", json!(true)),
        ("source", json!("yahoo")),
    ] {
        let mut altered = payload.clone();
        altered[field] = value;
        assert!(
            PortfolioPlan::from_value(&altered)
                .unwrap_err()
                .msg
                .contains("checksum"),
            "{field}"
        );
    }
    let mut tamper = payload.clone();
    tamper["id"] = json!("wrong");
    rebuild_hash(&mut tamper);
    assert!(
        PortfolioPlan::from_value(&tamper)
            .unwrap_err()
            .msg
            .contains("identity")
    );
}

#[test]
fn serialized_payload_does_not_alias_frozen_plan() {
    let plan = nonempty_plan();
    let original = plan.id().unwrap();
    let mut payload = plan.to_dict().unwrap();
    payload["capital_weights"][plan.selected_keys()[0].as_str()] = json!(0.9);
    payload["strategies"][0]["spec"]["entry_long"] = json!("close < 0");
    assert_eq!(plan.id().unwrap(), original);
}

#[test]
fn perfect_negative_correlation_is_not_diversification() {
    let (a, _) = streams(120);
    let opposite: Vec<f64> = a.iter().map(|x| 0.004 - x).collect();
    let mut evs = [
        Cand {
            score: 2.0,
            ..cand("A", &a)
        }
        .build(),
        cand("B", &opposite).build(),
    ];
    let plan = construct_portfolio(&mut evs, &loose(), args(120)).unwrap();
    assert_eq!(
        plan.strategies
            .iter()
            .map(|m| m.symbol.as_str())
            .collect::<Vec<_>>(),
        ["A"]
    );
}

#[test]
fn replay_future_prices_do_not_change_earlier_returns_or_targets() {
    let (a, _) = streams(120);
    let cfg = PortfolioConfig::default();
    let plan = construct_portfolio(
        &mut [cand("AAA", &a).build()],
        &cfg,
        with_holdout(120, 120, 130),
    )
    .unwrap();
    let mut prices = vec![100.0; 120];
    prices.extend((0..10).map(|i| 100.0 + 10.0 * i as f64 / 9.0));
    let mut changed = prices.clone();
    changed[126..].iter_mut().for_each(|p| *p *= 1.5);
    let bc = BacktestConfig::default();
    let first =
        evaluate_portfolio(&plan, &one("AAA", pbars("AAA", &prices)), &bc, 252.0, false).unwrap();
    let second = evaluate_portfolio(
        &plan,
        &one("AAA", pbars("AAA", &changed)),
        &bc,
        252.0,
        false,
    )
    .unwrap();
    assert_eq!(first.returns[..6], second.returns[..6]);
    assert_eq!(first.exposure["AAA"][..6], second.exposure["AAA"][..6]);
}

#[test]
fn targets_only_replays_frozen_members_past_research_holdout_dates() {
    let (a, _) = streams(120);
    let plan = construct_portfolio(
        &mut [cand("AAA", &a).build()],
        &PortfolioConfig::default(),
        with_holdout(120, 120, 130),
    )
    .unwrap();
    let mut prices = vec![100.0; 120];
    prices.extend((0..40).map(|i| 100.0 + 10.0 * i as f64 / 39.0));
    let r = evaluate_portfolio(
        &plan,
        &one("AAA", pbars("AAA", &prices)),
        &BacktestConfig::default(),
        252.0,
        true,
    )
    .unwrap();
    assert_eq!((r.timestamps[0], *r.timestamps.last().unwrap()), (1, 159));
    assert_close(
        r.target_weights["AAA"],
        plan.capital_weights[&plan.selected_keys()[0]],
        1e-9,
    );
}

#[test]
fn replay_uses_frozen_component_sizing_at_entry() {
    let (values, _) = streams(120);
    let mut ev = cand("AAA", &values).build();
    ev.component_sizing = ComponentSizing {
        mode: SizingMode::FractionalKelly,
        scale: 0.2,
        target_annual_vol: 0.1,
        volatility_lookback: 20,
        max_exposure: 1.0,
    };
    let cfg = PortfolioConfig {
        target_annual_vol: 100.0,
        ..Default::default()
    };
    let plan = construct_portfolio(&mut [ev.clone()], &cfg, with_holdout(120, 120, 140)).unwrap();
    let base = vec![100.0; 140];
    let mut changed = base.clone();
    for (i, p) in changed[120..].iter_mut().enumerate() {
        *p = 100.0 + 100.0 * i as f64 / 19.0;
    }
    let bc = bcfg(0.0, 0.0);
    let first =
        evaluate_portfolio(&plan, &one("AAA", pbars("AAA", &base)), &bc, 252.0, false).unwrap();
    let second = evaluate_portfolio(
        &plan,
        &one("AAA", pbars("AAA", &changed)),
        &bc,
        252.0,
        false,
    )
    .unwrap();
    let k = plan.selected_keys()[0].clone();
    let expected = plan.capital_weights[&k] * 0.2;
    assert_eq!(plan.strategies[0].sizing, ev.component_sizing);
    assert!((first.component_contributions[&k]["AAA"][0] - expected).abs() < 1e-9);
    assert!((second.component_contributions[&k]["AAA"][0] - expected).abs() < 1e-9);
}

#[test]
fn volatility_component_sizing_reduces_high_volatility_exposure() {
    let (values, _) = streams(120);
    let mut ev = cand("AAA", &values).build();
    ev.component_sizing = ComponentSizing {
        mode: SizingMode::VolatilityTarget,
        scale: 1.0,
        target_annual_vol: 0.1,
        volatility_lookback: 20,
        max_exposure: 1.0,
    };
    let cfg = PortfolioConfig {
        target_annual_vol: 100.0,
        ..Default::default()
    };
    let a = ConstructArgs {
        holdout_start: Some(100),
        ..args(100)
    };
    let plan = construct_portfolio(&mut [ev], &cfg, a).unwrap();
    let mut prices = vec![100.0; 180];
    for i in 1..prices.len() {
        let sign = if i % 2 == 1 { 1.0 } else { -1.0 };
        let change = if i < 130 {
            0.001 + sign * 0.0005
        } else {
            sign * 0.04
        };
        prices[i] = prices[i - 1] * (1.0 + change);
    }
    let r = evaluate_portfolio(
        &plan,
        &one("AAA", pbars("AAA", &prices)),
        &bcfg(0.0, 0.0),
        252.0,
        false,
    )
    .unwrap();
    let exposure = &r.component_contributions[&plan.selected_keys()[0]]["AAA"];
    assert!(exposure[10] > exposure[70]);
}

#[test]
fn portfolio_artifacts_reject_legacy_schema_and_invalid_component_sizing() {
    let plan = nonempty_plan();
    let mut legacy = plan.to_dict().unwrap();
    legacy["schema_version"] = json!(1);
    rebuild_hash(&mut legacy);
    assert!(
        PortfolioPlan::from_value(&legacy)
            .unwrap_err()
            .msg
            .contains("unsupported portfolio schema_version")
    );

    let mut invalid = plan.clone();
    invalid.strategies[0].sizing.scale = 1.1;
    let e = PortfolioPlan::from_value(&invalid.to_dict().unwrap()).unwrap_err();
    assert!(e.msg.contains("invalid portfolio member sizing"), "{e}");
}

#[test]
fn portfolio_development_validation_runs_cpcv_and_handles_cash() {
    let (a, b) = streams(400);
    let cfg = PortfolioConfig {
        max_strategies: 2,
        ..loose()
    };
    let plan = construct_portfolio(
        &mut [cand("AAA", &a).build(), cand("BBB", &b).build()],
        &cfg,
        args(400),
    )
    .unwrap();
    let series = |f: fn(f64) -> f64| -> Vec<f64> {
        let mut p = 100.0;
        (0..400)
            .map(|t| {
                p *= 1.0 + 0.001 + 0.01 * f(t as f64);
                p
            })
            .collect()
    };
    let bars = HashMap::from([
        (
            "AAA".to_string(),
            pbars("AAA", &series(|t| (t * 0.13).sin())),
        ),
        (
            "BBB".to_string(),
            pbars("BBB", &series(|t| (t * 0.17).cos())),
        ),
    ]);
    let v = validate_portfolio_development(
        &plan,
        &bars,
        &BacktestConfig::default(),
        &GateConfig::default(),
        252.0,
    );
    let cash_plan = construct_portfolio(&mut [], &PortfolioConfig::default(), args(400)).unwrap();
    let cash = validate_portfolio_development(
        &cash_plan,
        &HashMap::new(),
        &BacktestConfig::default(),
        &GateConfig::default(),
        252.0,
    );
    assert_eq!(plan.strategies.len(), 2);
    assert_eq!(v["folds"].as_array().unwrap().len(), 15, "{v}");
    assert_eq!(v["cpcv_path_sharpes"].as_array().unwrap().len(), 5);
    assert!(
        v["folds"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["valid"] == json!(true))
    );
    assert_eq!(
        cash,
        json!({"status": "cash", "passed": false, "observations": 0})
    );
}
