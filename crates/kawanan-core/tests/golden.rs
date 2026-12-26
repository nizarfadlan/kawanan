use std::path::PathBuf;

use kawanan_core::bars::{Bars, Row};
use kawanan_core::dsl::{Evaluator, parse};
use serde_json::Value;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden")
}

fn load(name: &str) -> Bars {
    let mut rd = csv::Reader::from_path(dir().join(format!("bars_{name}.csv"))).unwrap();
    let rows = rd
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
    Bars::from_rows(&name.to_uppercase().replace('_', "-"), "1d", "golden", rows)
}

fn read(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir().join(name)).unwrap()).unwrap()
}

#[test]
fn indicators_match_python() {
    let bars = load("demo_a");
    let ev = Evaluator::new(&bars);
    let g = read("indicators.json");
    let mut bad = vec![];
    for (expr, want) in g.as_object().unwrap() {
        let got = ev.eval_f64(expr).unwrap_or_else(|e| panic!("{expr}: {e}"));
        let want = want.as_array().unwrap();
        assert_eq!(got.len(), want.len(), "{expr}");
        for (i, (a, b)) in got.iter().zip(want).enumerate() {
            let ok = match b.as_f64() {
                None => a.is_nan(),
                Some(b) => (a - b).abs() <= 1e-9 * b.abs().max(1.0),
            };
            if !ok {
                bad.push(format!("{expr}[{i}]: {a} vs {b}"));
                break;
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn expressions_match_python() {
    for e in read("expressions.json").as_array().unwrap() {
        let expr = e["expr"].as_str().unwrap();
        let r = parse(expr);
        match e["ok"].as_bool().unwrap() {
            true => assert!(r.is_ok(), "{expr}: {:?}", r.err()),
            false => assert_eq!(
                r.err().map(|x| x.0),
                e["error"].as_str().map(String::from),
                "{expr}"
            ),
        }
    }
}
