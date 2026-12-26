//! Parity with the Python reference: evaluation scorecards + gate, pair evaluation, portfolio plan and replay.
mod bt_common;

use kawanan_core::backtest::evaluate::{ComponentSizing, Evaluation};
use kawanan_core::backtest::pairs::evaluate_pair_strategy;
use kawanan_core::backtest::portfolio::{
    ConstructArgs, construct_portfolio, evaluate_portfolio, validate_portfolio_development,
};
use kawanan_core::backtest::{
    AnyStrategy, BacktestConfig, GateConfig, PairStrategy, PortfolioConfig, apply_gate,
    evaluate_many, parse_strategy,
};
use kawanan_core::bars::{Bars, Row};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;

fn golden(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name)
}

fn load_json(name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(golden(name)).unwrap()).unwrap()
}

fn load_bars(file: &str) -> Bars {
    let symbol = file
        .trim_start_matches("bars_")
        .trim_end_matches(".csv")
        .to_uppercase()
        .replacen("DEMO_", "DEMO-", 1);
    let mut rdr = csv::Reader::from_path(golden(file)).unwrap();
    let rows: Vec<Row> = rdr
        .records()
        .map(|r| {
            let r = r.unwrap();
            let f = |i: usize| r[i].parse::<f64>().unwrap();
            Row {
                ts: chrono::DateTime::parse_from_rfc3339(&r[0])
                    .unwrap()
                    .timestamp_millis(),
                open: f(1),
                high: f(2),
                low: f(3),
                close: f(4),
                volume: f(5),
            }
        })
        .collect();
    Bars::from_rows(&symbol, "1d", "synthetic", rows)
}

/// Collect every mismatch: numbers within `tol` (relative, floor 1), everything else exact.
fn diff(path: &str, a: &Value, b: &Value, tol: f64, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap(), y.as_f64().unwrap());
            if (x - y).abs() > tol * y.abs().max(1.0) {
                out.push(format!("{path}: {x} != {y}"));
            }
        }
        (Value::Object(x), Value::Object(y)) => {
            for k in x.keys().chain(y.keys().filter(|k| !x.contains_key(*k))) {
                match (x.get(k), y.get(k)) {
                    (Some(p), Some(q)) => diff(&format!("{path}.{k}"), p, q, tol, out),
                    _ => out.push(format!("{path}.{k}: key missing on one side")),
                }
            }
        }
        (Value::Array(x), Value::Array(y)) => {
            if x.len() != y.len() {
                out.push(format!("{path}: len {} != {}", x.len(), y.len()));
            } else {
                for (i, (p, q)) in x.iter().zip(y).enumerate() {
                    diff(&format!("{path}[{i}]"), p, q, tol, out);
                }
            }
        }
        (Value::String(x), Value::String(y)) => {
            if squash_floats(x) != squash_floats(y) {
                out.push(format!("{path}: {a} != {b}"));
            }
        }
        _ => {
            if a != b {
                out.push(format!("{path}: {a} != {b}"));
            }
        }
    }
}

/// Reasons embed `repr(float)`; BLAS-vs-naive dot products may differ in the last digits, so round long decimals.
fn squash_floats(s: &str) -> String {
    let mut out = String::new();
    let b: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < b.len() {
        let start = i;
        if b[i] == '-' && i + 1 < b.len() && b[i + 1].is_ascii_digit() {
            i += 1;
        }
        if b[i].is_ascii_digit() {
            while i < b.len() && (b[i].is_ascii_digit() || b[i] == '.') {
                i += 1;
            }
            let tok: String = b[start..i].iter().collect();
            match tok.split_once('.') {
                Some((_, frac)) if frac.len() >= 10 => {
                    out.push_str(&format!("{:.9}", tok.parse::<f64>().unwrap()))
                }
                _ => out.push_str(&tok),
            }
        } else {
            out.push(b[start]);
            i = start + 1;
        }
    }
    out
}

#[track_caller]
fn assert_matches(what: &str, a: &Value, b: &Value, tol: f64) {
    let mut out = vec![];
    diff(what, a, b, tol, &mut out);
    assert!(
        out.is_empty(),
        "{} mismatches:\n{}",
        out.len(),
        out.iter().take(25).cloned().collect::<Vec<_>>().join("\n")
    );
}

fn cfgs(settings: &Value) -> (BacktestConfig, GateConfig, f64) {
    (
        serde_json::from_value(settings["backtest"].clone()).unwrap(),
        serde_json::from_value(settings["gate"].clone()).unwrap(),
        settings["periods_per_year"].as_f64().unwrap(),
    )
}

#[test]
fn evaluations_and_gate_match_python() {
    let g = load_json("evaluations.json");
    let (cfg, gate, ppy) = cfgs(&g["settings"]);
    let bars = load_bars(g["bars_file"].as_str().unwrap());
    assert_eq!(bars.symbol, g["symbol"].as_str().unwrap());
    let cases = g["cases"].as_array().unwrap();
    let strategies: Vec<_> = cases
        .iter()
        .map(|c| kawanan_core::dsl::strategy::Strategy::from_value(&c["strategy"]).unwrap())
        .collect();
    let mut evals = evaluate_many(&bars, &strategies, &cfg, ppy, 0, None);
    apply_gate(&mut evals, &gate, None);
    let mut failures = vec![];
    for (ev, case) in evals.iter().zip(cases) {
        let mut out = vec![];
        diff("", &ev.to_dict(), &case["evaluation"], 1e-7, &mut out);
        if !out.is_empty() {
            failures.push(format!(
                "{} ({}): {}",
                ev.strategy.name(),
                ev.strategy.id(),
                out.iter().take(6).cloned().collect::<Vec<_>>().join("; ")
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} evaluations differ:\n{}",
        failures.len(),
        cases.len(),
        failures.join("\n")
    );
    assert!(
        evals.iter().any(|e| e.passed),
        "fixture should contain at least one winner"
    );
}

fn dev_bars(files: &[Value], end_ts: i64) -> HashMap<String, Bars> {
    files
        .iter()
        .map(|f| {
            let b = load_bars(f.as_str().unwrap());
            let keep = b.ts.partition_point(|t| *t < end_ts);
            (b.symbol.clone(), b.slice(0, Some(keep)))
        })
        .collect()
}

#[test]
fn pair_evaluation_matches_python() {
    let g = load_json("pairs.json");
    let (cfg, gate, ppy) = cfgs(
        &serde_json::json!({"backtest": g["backtest"], "gate": g["gate"], "periods_per_year": g["periods_per_year"]}),
    );
    let bars = dev_bars(
        g["bars_files"].as_array().unwrap(),
        g["bars_slice"]["development_end_ts_ms"].as_i64().unwrap(),
    );
    let pair = PairStrategy::from_value(&g["pair_strategy"]).unwrap();
    let mut ev = [evaluate_pair_strategy(&bars, &pair, &cfg, ppy)];
    apply_gate(&mut ev, &gate, None);
    assert_matches("pair", &ev[0].to_dict(), &g["evaluation"], 1e-7);
}

fn candidate(c: &Value) -> Evaluation {
    let e = &c["evaluation"];
    let strategy = parse_strategy(&e["spec"]).unwrap();
    let mut ev = Evaluation::new(strategy, e["symbol"].as_str().unwrap());
    ev.passed = e["passed"].as_bool().unwrap();
    ev.score = e["score"].as_f64().unwrap_or(f64::NAN);
    ev.cluster = e["cluster"].as_i64().unwrap();
    ev.variants = e["variants"].as_u64().unwrap() as usize;
    ev.next_position = e["next_position"].as_i64().unwrap() as i8;
    ev.error = e["error"].as_str().map(str::to_string);
    ev.target_weights = serde_json::from_value(e["target_weights"].clone()).unwrap();
    ev.component_sizing =
        serde_json::from_value::<ComponentSizing>(e["component_sizing"].clone()).unwrap();
    ev.returns = serde_json::from_value(c["returns"].clone()).unwrap();
    ev.return_timestamps = serde_json::from_value(c["return_timestamps"].clone()).unwrap();
    ev
}

#[test]
fn portfolio_plan_and_replay_match_python() {
    let g = load_json("portfolio.json");
    let i = &g["inputs"];
    let o = &g["output"];
    let cfg: BacktestConfig = serde_json::from_value(i["backtest"].clone()).unwrap();
    let gate: GateConfig = serde_json::from_value(i["gate"].clone()).unwrap();
    let ppy = i["periods_per_year"].as_f64().unwrap();
    let pcfg: PortfolioConfig = serde_json::from_value(i["portfolio_config"].clone()).unwrap();
    pcfg.validate().unwrap();
    let dev_end = i["development_end_ts_ms"].as_i64().unwrap();
    let mut evals: Vec<Evaluation> = i["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .map(candidate)
        .collect();
    let args = ConstructArgs {
        run_id: i["run_id"].as_i64(),
        source: i["source"].as_str().unwrap().into(),
        interval: i["interval"].as_str().unwrap().into(),
        holdout_start: i["holdout_start"].as_i64(),
        holdout_end: i["holdout_end"].as_i64(),
        ..ConstructArgs::new(dev_end)
    };
    let mut plan = construct_portfolio(&mut evals, &pcfg, args).unwrap();
    let want = &o["plan"];
    assert_eq!(plan.id().unwrap(), o["plan_id"].as_str().unwrap());
    assert_eq!(
        plan.selected_keys(),
        o["selected_keys"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap().to_string())
            .collect::<Vec<_>>()
    );
    let got = plan.to_dict().unwrap();
    for key in [
        "schema_version",
        "strategies",
        "config",
        "development_start",
        "development_end",
        "holdout_start",
        "holdout_end",
        "run_id",
        "source",
        "interval",
        "id",
    ] {
        assert_matches(key, &got[key], &want[key], 1e-9);
    }
    for key in [
        "capital_weights",
        "target_weights",
        "component_contributions",
    ] {
        assert_matches(key, &got[key], &want[key], 1e-9);
    }

    let files = i["bars_files"].as_object().unwrap();
    let full: HashMap<String, Bars> = files
        .values()
        .map(|f| load_bars(f.as_str().unwrap()))
        .map(|b| (b.symbol.clone(), b))
        .collect();
    let dev: HashMap<String, Bars> = full
        .iter()
        .map(|(k, b)| {
            (
                k.clone(),
                b.slice(0, Some(b.ts.partition_point(|t| *t < dev_end))),
            )
        })
        .collect();
    let validation = validate_portfolio_development(&plan, &dev, &cfg, &gate, ppy);
    let want_dev = &want["validation"]["development"];
    let subset = serde_json::Map::from_iter(
        want_dev
            .as_object()
            .unwrap()
            .iter()
            .filter(|(k, _)| validation.get(k.as_str()).is_some())
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    assert_matches(
        "validation.development",
        &validation,
        &Value::Object(subset),
        1e-7,
    );
    plan.validation = serde_json::json!({"development": validation});

    if o["holdout_error"].is_null() {
        let r = evaluate_portfolio(&plan, &full, &cfg, ppy, false).unwrap();
        let mut d = r.to_dict();
        d["returns"] = serde_json::json!(r.returns);
        d["timestamps"] = serde_json::json!(r.timestamps);
        assert_matches("holdout", &d, &o["holdout_evaluation"], 1e-7);
    } else {
        assert!(evaluate_portfolio(&plan, &full, &cfg, ppy, false).is_err());
    }
    let _ = AnyStrategy::Single;
}

#[test]
fn analyst_brief_matches_python() {
    let g = load_json("evaluations.json");
    let bars = load_bars(g["bars_file"].as_str().unwrap());
    let brief =
        kawanan_core::research::analyze(&bars, g["settings"]["periods_per_year"].as_f64().unwrap());
    // the brief is rounded to 1-6 digits, so a 1-ulp difference may flip the last printed digit
    assert_matches("brief", &brief, &g["brief"], 2e-4);
}
