//! Provider-agnostic LLM interface (port of `llm/base.py`): every model is `complete(system, user) -> text`,
//! plus an optional native tool loop with fail-closed validation.
use std::collections::HashSet;
use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::BoxFuture;
use serde::Serialize;
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct LlmError(pub String);

impl LlmError {
    pub fn new(msg: impl Into<String>) -> Self {
        LlmError(msg.into())
    }
}

pub type LlmResult<T> = Result<T, LlmError>;

/// Resolves an API-key name (env var name or `llm.<ENV>` secret) to its value.
pub type KeyLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Per-call context for providers that need it (the offline provider plays personas from it).
#[derive(Debug, Clone, Default)]
pub struct Meta {
    pub persona: String,
    pub n: usize,
    pub brief: Value,
    pub generation: i64,
    pub allow_short: bool,
    pub leaders: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Default)]
pub struct ToolTurn {
    pub text: String,
    pub calls: Vec<ToolCall>,
    /// Provider-native assistant message, replayed verbatim on the next turn.
    pub native: Value,
}

type Handler = Arc<dyn Fn(Value) -> BoxFuture<'static, anyhow::Result<Value>> + Send + Sync>;

#[derive(Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub handler: Handler,
}

impl ToolSpec {
    pub fn new<F, Fut>(name: &str, description: &str, parameters: Value, f: F) -> Self
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = anyhow::Result<Value>> + Send + 'static,
    {
        ToolSpec {
            name: name.into(),
            description: description.into(),
            parameters,
            handler: Arc::new(move |args| Box::pin(f(args))),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolMessage {
    User(String),
    Assistant {
        text: String,
        calls: Vec<ToolCall>,
        native: Value,
    },
    Tool {
        call_id: String,
        name: String,
        result: Value,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct ToolBudget {
    pub max_tool_rounds: usize,
    pub max_tool_calls: usize,
}

impl Default for ToolBudget {
    fn default() -> Self {
        ToolBudget {
            max_tool_rounds: 2,
            max_tool_calls: 4,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

const SUPPORTED_KEYS: [&str; 14] = [
    "type",
    "description",
    "title",
    "enum",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
];

/// Validate the JSON-schema subset supported by application tools; fail closed otherwise.
pub fn validate_arguments(value: &Value, schema: &Value) -> LlmResult<()> {
    let schema = schema
        .as_object()
        .ok_or_else(|| LlmError::new("Malformed tool arguments"))?;
    let kind = schema.get("type").and_then(Value::as_str).unwrap_or("");
    let ok = match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "null" => value.is_null(),
        _ => false,
    };
    if !ok {
        return Err(LlmError::new("Malformed tool arguments"));
    }
    if schema.keys().any(|k| !SUPPORTED_KEYS.contains(&k.as_str())) {
        return Err(LlmError::new("Unsupported tool argument schema"));
    }
    let bound = |k: &str| schema.get(k).and_then(Value::as_f64);
    if let Some(n) = value
        .as_f64()
        .filter(|_| matches!(kind, "integer" | "number"))
        && (!n.is_finite()
            || n < bound("minimum").unwrap_or(f64::NEG_INFINITY)
            || n > bound("maximum").unwrap_or(f64::INFINITY))
    {
        return Err(LlmError::new("Numeric tool argument outside bounds"));
    }
    let len = match value {
        Value::String(s) => Some((s.chars().count() as f64, "minLength", "maxLength")),
        Value::Array(a) => Some((a.len() as f64, "minItems", "maxItems")),
        _ => None,
    };
    if let Some((len, lo, hi)) = len
        && (len < bound(lo).unwrap_or(0.0) || len > bound(hi).unwrap_or(f64::INFINITY))
    {
        return Err(LlmError::new("Tool argument length outside bounds"));
    }
    if let Some(choices) = schema.get("enum").and_then(Value::as_array)
        && !choices.contains(value)
    {
        return Err(LlmError::new("Invalid tool argument choice"));
    }
    match value {
        Value::Object(obj) => {
            let empty = Map::new();
            let props = schema
                .get("properties")
                .and_then(Value::as_object)
                .unwrap_or(&empty);
            let required = schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str);
            if required.into_iter().any(|r| !obj.contains_key(r))
                || obj.keys().any(|k| !props.contains_key(k))
            {
                return Err(LlmError::new("Unexpected or missing tool arguments"));
            }
            for (k, v) in obj {
                validate_arguments(v, &props[k])?;
            }
        }
        Value::Array(items) => {
            let item_schema = schema
                .get("items")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()));
            for item in items {
                validate_arguments(item, &item_schema)?;
            }
        }
        _ => {}
    }
    Ok(())
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn name(&self) -> &str;
    fn model(&self) -> &str;
    fn usage(&self) -> Usage;

    fn describe(&self) -> String {
        format!("{}:{}", self.name(), self.model())
    }

    /// Return the model's text answer.
    async fn complete(&self, system: &str, user: &str, meta: &Meta) -> LlmResult<String>;

    async fn tool_turn(
        &self,
        _system: &str,
        _transcript: &[ToolMessage],
        _tools: &[ToolSpec],
    ) -> LlmResult<ToolTurn> {
        Err(LlmError(format!(
            "{} does not support native tools",
            self.name()
        )))
    }

    async fn complete_with_tools(
        &self,
        system: &str,
        user: &str,
        tools: &[ToolSpec],
        budget: ToolBudget,
    ) -> LlmResult<String> {
        let registry: std::collections::HashMap<&str, &ToolSpec> =
            tools.iter().map(|t| (t.name.as_str(), t)).collect();
        if registry.len() != tools.len() {
            return Err(LlmError::new("Duplicate tool names"));
        }
        let mut transcript = vec![ToolMessage::User(user.to_string())];
        let mut seen: HashSet<String> = HashSet::new();
        let mut count = 0;
        for round in 0..=budget.max_tool_rounds {
            let turn = self.tool_turn(system, &transcript, tools).await?;
            if turn.calls.is_empty() {
                return Ok(turn.text);
            }
            if round == budget.max_tool_rounds || count + turn.calls.len() > budget.max_tool_calls {
                return Err(LlmError::new("Tool budget exceeded"));
            }
            for call in &turn.calls {
                let Some(tool) = registry
                    .get(call.name.as_str())
                    .filter(|_| !call.id.is_empty() && !seen.contains(&call.id))
                else {
                    return Err(LlmError::new("Unknown tool or invalid call ID"));
                };
                seen.insert(call.id.clone());
                validate_arguments(&call.arguments, &tool.parameters)?;
            }
            transcript.push(ToolMessage::Assistant {
                text: turn.text.clone(),
                calls: turn.calls.clone(),
                native: turn.native.clone(),
            });
            for call in &turn.calls {
                let result = (registry[call.name.as_str()].handler)(call.arguments.clone()).await;
                // the cause may hold secrets; it never reaches the model or the caller
                let result = result.map_err(|e| {
                    tracing::debug!("tool {} failed: {e:#}", call.name);
                    LlmError(format!("Tool {} failed", call.name))
                })?;
                transcript.push(ToolMessage::Tool {
                    call_id: call.id.clone(),
                    name: call.name.clone(),
                    result,
                });
            }
            count += turn.calls.len();
        }
        Err(LlmError::new("Tool budget exceeded"))
    }
}

/// Pull the first JSON object/array out of a model reply (handles code fences and chatter).
pub fn extract_json(text: &str) -> Result<Value, String> {
    if text.is_empty() {
        return Err("empty model reply".into());
    }
    let mut candidates: Vec<&str> = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find("```") {
        let body = &rest[i + 3..];
        let Some(j) = body.find("```") else { break };
        let inner = &body[..j];
        let inner = inner.strip_prefix("json").unwrap_or(inner);
        candidates.push(inner.trim_start());
        rest = &body[j + 3..];
    }
    candidates.push(text);
    for cand in candidates {
        let cand = cand.trim();
        if let Ok(v) = serde_json::from_str(cand) {
            return Ok(v);
        }
        for (open, close) in [('{', '}'), ('[', ']')] {
            if let (Some(i), Some(j)) = (cand.find(open), cand.rfind(close))
                && j > i
                && let Ok(v) = serde_json::from_str(&cand[i..=j])
            {
                return Ok(v);
            }
        }
    }
    Err("no valid JSON found in model reply".into())
}
