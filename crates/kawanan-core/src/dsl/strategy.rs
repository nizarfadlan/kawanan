//! Strategy spec: the JSON contract between LLM agents, the backtester and a trading bot
//! (port of `dsl/strategy.py`, including pydantic's coercions and validators).
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha1::{Digest, Sha1};

use super::parse::parse;

pub const RULE_FIELDS: [&str; 4] = ["entry_long", "exit_long", "entry_short", "exit_short"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Value")]
pub struct Strategy {
    pub name: String,
    pub thesis: String,
    pub agent: String,
    pub generation: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_long: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_long: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry_short: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_short: Option<String>,
    /// fraction, e.g. 0.05 = 5%
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_loss: Option<f64>,
    /// fraction, e.g. 0.10 = 10%
    #[serde(skip_serializing_if = "Option::is_none")]
    pub take_profit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_hold_bars: Option<usize>,
}

impl TryFrom<Value> for Strategy {
    type Error = String;
    fn try_from(v: Value) -> Result<Self, String> {
        Strategy::from_value(&v)
    }
}

fn string_field(
    o: &Map<String, Value>,
    key: &str,
    default: &str,
    max: usize,
) -> Result<String, String> {
    match o.get(key) {
        None => Ok(default.to_string()),
        Some(Value::String(s)) if s.chars().count() <= max => Ok(s.clone()),
        Some(Value::String(_)) => Err(format!(
            "{key}: String should have at most {max} characters"
        )),
        Some(_) => Err(format!("{key}: Input should be a valid string")),
    }
}

fn int_of(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .or_else(|| n.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(*b as i64),
        _ => None,
    }
}

fn float_of(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        Value::Bool(b) => Some(*b as u8 as f64),
        _ => None,
    }
}

fn fraction(o: &Map<String, Value>, key: &str) -> Result<Option<f64>, String> {
    let v = match o.get(key) {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::String(s)) if s.is_empty() => return Ok(None),
        Some(v) => v,
    };
    let mut f = float_of(v).ok_or_else(|| format!("{key}: Input should be a valid number"))?;
    if f == 0.0 {
        return Ok(None);
    }
    if f >= 1.0 {
        f /= 100.0; // agents sometimes send percent (5 -> 5%)
    }
    if !(0.0005..=0.9).contains(&f) {
        return Err(format!(
            "{key}: stop_loss/take_profit must be between 0.05% and 90%"
        ));
    }
    Ok(Some(f))
}

impl Strategy {
    pub fn from_value(v: &Value) -> Result<Strategy, String> {
        let o = v.as_object().ok_or("strategy spec must be an object")?;
        let name = string_field(o, "name", "unnamed", 120)?;
        let thesis = string_field(o, "thesis", "", 1200)?;
        let agent = string_field(o, "agent", "manual", usize::MAX)?;
        let generation = match o.get("generation") {
            None => 1,
            Some(g) => int_of(g).ok_or("generation: Input should be a valid integer")?,
        };
        let parent_id = match o.get("parent_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err("parent_id: Input should be a valid string".into()),
        };
        let mut rules: [Option<String>; 4] = Default::default();
        for (slot, f) in rules.iter_mut().zip(RULE_FIELDS) {
            *slot = match o.get(f) {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
                Some(_) => return Err(format!("{f}: rules must be strings")),
            };
        }
        let stop_loss = fraction(o, "stop_loss")?;
        let take_profit = fraction(o, "take_profit")?;
        let max_hold_bars = match o.get("max_hold_bars") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s.is_empty() => None,
            Some(h) => {
                let i = match h {
                    Value::Number(n) if n.as_f64().is_some() && n.as_i64().is_none() => {
                        n.as_f64().unwrap().trunc() as i64
                    }
                    h => int_of(h).ok_or("max_hold_bars: Input should be a valid integer")?,
                };
                match i {
                    0 => None,
                    i if i < 1 => return Err("max_hold_bars: max_hold_bars must be >= 1".into()),
                    i => Some(i as usize),
                }
            }
        };
        let [entry_long, exit_long, entry_short, exit_short] = rules;
        if entry_long.is_none() && entry_short.is_none() {
            return Err("strategy needs entry_long and/or entry_short".into());
        }
        let s = Strategy {
            name,
            thesis,
            agent,
            generation,
            parent_id,
            entry_long,
            exit_long,
            entry_short,
            exit_short,
            stop_loss,
            take_profit,
            max_hold_bars,
        };
        for f in RULE_FIELDS {
            if let Some(expr) = s.rule(f) {
                parse(expr).map_err(|e| format!("{f}: {e}"))?;
            }
        }
        Ok(s)
    }

    pub fn rule(&self, field: &str) -> Option<&str> {
        match field {
            "entry_long" => self.entry_long.as_deref(),
            "exit_long" => self.exit_long.as_deref(),
            "entry_short" => self.entry_short.as_deref(),
            "exit_short" => self.exit_short.as_deref(),
            _ => None,
        }
    }

    /// Content hash of the trading logic (name/thesis excluded) -> dedupes identical ideas.
    pub fn id(&self) -> String {
        let s = |o: &Option<String>| o.as_deref().map_or("null".to_string(), py_str);
        let f = |o: Option<f64>| o.map_or("null".to_string(), py_float);
        // keys sorted alphabetically, Python json.dumps separators
        let core = format!(
            "{{\"entry_long\": {}, \"entry_short\": {}, \"exit_long\": {}, \"exit_short\": {}, \"max_hold_bars\": {}, \"stop_loss\": {}, \"take_profit\": {}}}",
            s(&self.entry_long),
            s(&self.entry_short),
            s(&self.exit_long),
            s(&self.exit_short),
            self.max_hold_bars
                .map_or("null".to_string(), |h| h.to_string()),
            f(self.stop_loss),
            f(self.take_profit),
        );
        let digest = Sha1::digest(core.as_bytes());
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()[..12]
            .to_string()
    }

    pub fn direction(&self) -> &'static str {
        match (&self.entry_long, &self.entry_short) {
            (Some(_), Some(_)) => "long_short",
            (Some(_), None) => "long",
            _ => "short",
        }
    }

    /// `model_dump(exclude_none=True)`.
    pub fn spec(&self) -> Value {
        serde_json::to_value(self).expect("strategy serializes")
    }
}

/// Python `json.dumps` string (ensure_ascii).
fn py_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            '\u{8}' => o.push_str("\\b"),
            '\u{c}' => o.push_str("\\f"),
            c if (' '..='~').contains(&c) => o.push(c),
            c => {
                let mut b = [0u16; 2];
                for u in c.encode_utf16(&mut b) {
                    o.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
    }
    o.push('"');
    o
}

/// Python `repr(float)`.
pub fn py_float(f: f64) -> String {
    let a = f.abs();
    if a != 0.0 && !(1e-4..1e16).contains(&a) {
        let e = format!("{f:e}"); // shortest digits, e.g. 1.5e-5
        let (m, exp) = e.split_once('e').unwrap();
        let exp: i32 = exp.parse().unwrap();
        return format!("{m}e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs());
    }
    let s = format!("{f}");
    if s.contains('.') { s } else { format!("{s}.0") }
}

pub const STRATEGY_JSON_SCHEMA_HINT: &str = r#"{
  "name": "short descriptive name",
  "thesis": "1-2 sentences: which inefficiency/mispricing this exploits and why it should persist",
  "entry_long": "expression or null",
  "exit_long": "expression or null (null = hold max_hold_bars, or exit when entry_long turns false)",
  "entry_short": "expression or null",
  "exit_short": "expression or null",
  "stop_loss": 0.05,
  "take_profit": null,
  "max_hold_bars": null
}"#;
