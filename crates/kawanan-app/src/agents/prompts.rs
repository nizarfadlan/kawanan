//! Prompt builders. Short, strict, JSON-only - works on frontier and small local models alike.
use kawanan_core::dsl::{STRATEGY_JSON_SCHEMA_HINT, reference};
use serde::Serialize;
use serde_json::{Value, json};

use super::personas::Persona;

pub fn system_prompt(persona: &Persona) -> String {
    format!(
        r#"You are the {title} on an autonomous AI quant research desk.
MANDATE: {mandate}

You design rule-based trading strategies for ONE instrument using a strict expression language.
Signals are evaluated at each bar's close and filled at the next bar's open. Costs are charged on every trade.

{dsl}

Each strategy is a JSON object:
{schema}

Exit semantics: if exit_long is null and max_hold_bars is set, the trade is held for max_hold_bars bars
(event trades); if both are null the long closes when entry_long stops being true (same for short).
stop_loss/take_profit are fractions of entry price (0.05 = 5%). max_hold_bars force-closes old trades.

Quality bar (a robustness gate will reject anything else):
- Fewer parameters beat more parameters. Prefer round, common values (10, 20, 50, 100, 200).
- Every strategy needs a real economic thesis, not curve fitting.
- Must trade often enough to be statistically meaningful (20+ trades over the history), but not every bar.
- Must survive 2x trading costs and work out-of-sample.
- Make the strategies in one answer genuinely different from each other.

Reply with ONLY a JSON object: {{"strategies": [ ... ]}}"#,
        title = persona.title,
        mandate = persona.mandate,
        dsl = reference(),
        schema = STRATEGY_JSON_SCHEMA_HINT,
    )
}

fn round(v: f64, places: i32) -> f64 {
    let f = 10f64.powi(places);
    (v * f).round_ties_even() / f
}

fn compact(result: &Value) -> Value {
    let metric = |section: &str, key: &str, places: i32| {
        round(result[section][key].as_f64().unwrap_or(0.0), places)
    };
    let spec: serde_json::Map<String, Value> = result["spec"]
        .as_object()
        .map(|o| {
            o.iter()
                .filter(|(k, _)| !matches!(k.as_str(), "agent" | "generation" | "parent_id"))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        })
        .unwrap_or_default();
    let reasons: Vec<&Value> = result["reasons"]
        .as_array()
        .map(|r| r.iter().take(3).collect())
        .unwrap_or_default();
    json!({
        "spec": spec,
        "sharpe_in": metric("in_sample", "sharpe", 2),
        "sharpe_out": metric("out_of_sample", "sharpe", 2),
        "max_dd": metric("full", "max_drawdown", 3),
        "trades": result["full"]["trades"].as_i64().unwrap_or(0),
        "walk_forward_positive": round(result["wf_positive"].as_f64().unwrap_or(0.0), 2),
        "rejected_because": reasons,
    })
}

/// `json.dumps(v, indent=1)`
fn dumps(v: &impl Serialize) -> String {
    let mut buf = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
    v.serialize(&mut serde_json::Serializer::with_formatter(&mut buf, fmt))
        .expect("serializable");
    String::from_utf8(buf).expect("utf8 json")
}

pub fn user_prompt(
    brief: &Value,
    n: usize,
    allow_short: bool,
    cost_bps: f64,
    generation: i64,
    leaders: &[Value],
    failures: &[Value],
) -> String {
    let interval = match &brief["interval"] {
        Value::String(s) => s.clone(),
        Value::Null => "None".into(),
        other => other.to_string(),
    };
    let mut parts = vec![
        format!("LIVE MARKET RESEARCH BRIEF:\n{}", dumps(brief)),
        format!(
            "CONSTRAINTS: interval={interval}, short selling {}, round-trip cost ~{:.0} bps.",
            if allow_short {
                "ALLOWED"
            } else {
                "NOT allowed"
            },
            2.0 * cost_bps
        ),
    ];
    if !leaders.is_empty() {
        let c: Vec<Value> = leaders.iter().map(compact).collect();
        parts.push(format!(
            "CURRENT LEADERBOARD (beat these - improve or find different edges):\n{}",
            dumps(&c)
        ));
    }
    if !failures.is_empty() {
        let c: Vec<Value> = failures.iter().map(compact).collect();
        parts.push(format!(
            "RECENT REJECTS (learn from why they failed, do not repeat them):\n{}",
            dumps(&c)
        ));
    }
    parts.push(format!(
        "GENERATION {generation}: propose exactly {n} strategies as JSON."
    ));
    parts.join("\n\n")
}
