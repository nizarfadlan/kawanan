//! Concrete providers (port of `llm/providers.py`). Raw HTTP, no vendor SDKs.
//! One struct covers every provider; [`SPECS`] is the registry (name, base URL, key envs, default model).
use std::time::Duration;

use async_trait::async_trait;
use parking_lot::Mutex;
use rand::Rng;
use serde_json::{Value, json};

use super::base::{
    KeyLookup, LlmError, LlmProvider, LlmResult, Meta, ToolCall, ToolMessage, ToolSpec, ToolTurn,
    Usage,
};
use crate::config::LlmConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Gemini,
    Anthropic,
    OpenAi,
}

pub struct ProviderSpec {
    pub name: &'static str,
    pub family: Family,
    pub default_model: Option<&'static str>,
    pub default_base: &'static str,
    pub key_envs: &'static [&'static str],
    pub needs_key: bool,
    /// Ask OpenAI-style endpoints for `response_format: json_object` unless `llm.json_mode` says otherwise.
    pub json_default: bool,
}

const fn compat(
    name: &'static str,
    base: &'static str,
    keys: &'static [&'static str],
    needs_key: bool,
    default_model: Option<&'static str>,
) -> ProviderSpec {
    ProviderSpec {
        name,
        family: Family::OpenAi,
        default_model,
        default_base: base,
        key_envs: keys,
        needs_key,
        json_default: false,
    }
}

pub static SPECS: [ProviderSpec; 13] = [
    ProviderSpec {
        name: "gemini",
        family: Family::Gemini,
        default_model: Some("gemini-4-neon"),
        default_base: "https://generativelanguage.googleapis.com/v1beta",
        key_envs: &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        needs_key: true,
        json_default: false,
    },
    ProviderSpec {
        name: "openai",
        family: Family::OpenAi,
        default_model: None,
        default_base: "https://api.openai.com/v1",
        key_envs: &["OPENAI_API_KEY"],
        needs_key: true,
        json_default: true,
    },
    ProviderSpec {
        name: "anthropic",
        family: Family::Anthropic,
        default_model: Some("claude-opus-5-5"),
        default_base: "https://api.anthropic.com",
        key_envs: &["ANTHROPIC_API_KEY"],
        needs_key: true,
        json_default: false,
    },
    compat(
        "openrouter",
        "https://openrouter.ai/api/v1",
        &["OPENROUTER_API_KEY"],
        true,
        None,
    ),
    compat(
        "vercel",
        "https://ai-gateway.vercel.sh/v1",
        &["AI_GATEWAY_API_KEY"],
        true,
        Some("google/gemini-4-neon"),
    ),
    compat(
        "groq",
        "https://api.groq.com/openai/v1",
        &["GROQ_API_KEY"],
        true,
        None,
    ),
    compat(
        "deepseek",
        "https://api.deepseek.com/v1",
        &["DEEPSEEK_API_KEY"],
        true,
        None,
    ),
    compat("xai", "https://api.x.ai/v1", &["XAI_API_KEY"], true, None),
    compat(
        "together",
        "https://api.together.xyz/v1",
        &["TOGETHER_API_KEY"],
        true,
        None,
    ),
    compat(
        "mistral",
        "https://api.mistral.ai/v1",
        &["MISTRAL_API_KEY"],
        true,
        None,
    ),
    compat(
        "ollama",
        "http://localhost:11434/v1",
        &["OLLAMA_API_KEY"],
        false,
        None,
    ),
    compat(
        "lmstudio",
        "http://localhost:1234/v1",
        &["LMSTUDIO_API_KEY"],
        false,
        None,
    ),
    compat(
        "custom",
        "http://localhost:8000/v1",
        &["CUSTOM_LLM_API_KEY"],
        false,
        None,
    ),
];

pub fn spec(name: &str) -> Option<&'static ProviderSpec> {
    SPECS.iter().find(|s| s.name == name)
}

pub struct HttpProvider {
    spec: &'static ProviderSpec,
    cfg: LlmConfig,
    model: String,
    keys: KeyLookup,
    client: reqwest::Client,
    usage: Mutex<Usage>,
    retry_scale: f64,
}

impl HttpProvider {
    pub fn new(
        spec: &'static ProviderSpec,
        cfg: &LlmConfig,
        keys: KeyLookup,
        client: reqwest::Client,
    ) -> LlmResult<Self> {
        let model = cfg
            .model
            .clone()
            .filter(|m| !m.is_empty())
            .or_else(|| spec.default_model.map(String::from))
            .ok_or_else(|| {
                LlmError(format!(
                    "Provider '{}' needs a model id: set llm.model in kwn.yaml or KWN_MODEL",
                    spec.name
                ))
            })?;
        Ok(HttpProvider {
            spec,
            cfg: cfg.clone(),
            model,
            keys,
            client,
            usage: Mutex::new(Usage::default()),
            retry_scale: 1.0,
        })
    }

    /// Scale the retry back-off (tests use 0.0).
    pub fn with_retry_scale(mut self, scale: f64) -> Self {
        self.retry_scale = scale;
        self
    }

    pub fn api_key(&self) -> LlmResult<Option<String>> {
        let envs: Vec<&str> = match &self.cfg.api_key_env {
            Some(e) => vec![e.as_str()],
            None => self.spec.key_envs.to_vec(),
        };
        if let Some(k) = envs
            .iter()
            .filter(|e| !e.is_empty())
            .find_map(|e| (self.keys)(e).filter(|k| !k.is_empty()))
        {
            return Ok(Some(k));
        }
        if self.spec.needs_key {
            let names: Vec<&str> = envs.into_iter().filter(|e| !e.is_empty()).collect();
            return Err(LlmError(format!(
                "No API key for '{}'. Set {} in your env/.env",
                self.spec.name,
                names.join(" or ")
            )));
        }
        Ok(None)
    }

    fn base(&self) -> String {
        self.cfg
            .base_url
            .as_deref()
            .unwrap_or(self.spec.default_base)
            .trim_end_matches('/')
            .to_string()
    }

    /// POST with exponential back-off on rate limits / transient server errors.
    async fn post(&self, url: &str, headers: &[(&str, String)], body: &Value) -> LlmResult<Value> {
        let name = self.spec.name;
        let mut last = String::new();
        for attempt in 0..=self.cfg.max_retries {
            let mut req = self
                .client
                .post(url)
                .timeout(Duration::from_secs_f64(self.cfg.timeout_s))
                .json(body);
            for (k, v) in headers {
                req = req.header(*k, v);
            }
            match req.send().await {
                Err(e) => last = e.to_string(),
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if status < 400 {
                        self.usage.lock().calls += 1;
                        return resp
                            .json()
                            .await
                            .map_err(|e| LlmError(format!("{name}: invalid JSON response: {e}")));
                    }
                    let text = resp.text().await.unwrap_or_default();
                    if ![408, 409, 429, 500, 502, 503, 504, 529].contains(&status) {
                        return Err(LlmError(format!(
                            "{name} HTTP {status}: {}",
                            text.chars().take(500).collect::<String>()
                        )));
                    }
                    last = format!(
                        "{name} HTTP {status}: {}",
                        text.chars().take(200).collect::<String>()
                    );
                }
            }
            if attempt < self.cfg.max_retries {
                let secs = (2f64.powi(attempt as i32) + rand::rng().random::<f64>()).min(30.0)
                    * self.retry_scale;
                tokio::time::sleep(Duration::from_secs_f64(secs)).await;
            }
        }
        Err(LlmError(format!(
            "{name} failed after {} attempts: {last}",
            self.cfg.max_retries + 1
        )))
    }

    fn add_usage(&self, input: Option<&Value>, output: Option<&Value>) {
        let n = |v: Option<&Value>| v.and_then(Value::as_u64).unwrap_or(0);
        let mut u = self.usage.lock();
        u.input_tokens += n(input);
        u.output_tokens += n(output);
    }

    async fn complete_gemini(&self, system: &str, user: &str) -> LlmResult<String> {
        let mut gcfg = json!({"maxOutputTokens": self.cfg.max_output_tokens});
        if let Some(t) = self.cfg.temperature {
            gcfg["temperature"] = json!(t);
        }
        if self.cfg.json_mode != Some(false) {
            gcfg["responseMimeType"] = json!("application/json");
        }
        if let Some(level) = self.cfg.thinking_level.as_deref().filter(|l| !l.is_empty()) {
            gcfg["thinkingConfig"] = json!({"thinkingLevel": level});
        }
        let body = json!({
            "systemInstruction": {"parts": [{"text": system}]},
            "contents": [{"role": "user", "parts": [{"text": user}]}],
            "generationConfig": gcfg,
        });
        let key = self.api_key()?.unwrap_or_default();
        let url = format!("{}/models/{}:generateContent", self.base(), self.model);
        let data = self
            .post(
                &url,
                &[
                    ("x-goog-api-key", key),
                    ("Content-Type", "application/json".into()),
                ],
                &body,
            )
            .await?;
        let um = &data["usageMetadata"];
        self.add_usage(um.get("promptTokenCount"), um.get("candidatesTokenCount"));
        let Some(parts) = data
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
        else {
            let reason = match data.get("promptFeedback").filter(|v| !v.is_null()) {
                Some(f) => f.to_string(),
                None => data
                    .pointer("/candidates/0/finishReason")
                    .map_or("None".into(), |r| r.as_str().unwrap_or("None").to_string()),
            };
            return Err(LlmError(format!("gemini returned no content ({reason})")));
        };
        Ok(gemini_text(parts))
    }

    async fn complete_openai(&self, system: &str, user: &str) -> LlmResult<String> {
        let mut body = json!({
            "model": self.model,
            "messages": [{"role": "system", "content": system}, {"role": "user", "content": user}],
        });
        if let Some(t) = self.cfg.temperature {
            body["temperature"] = json!(t);
        }
        if self.cfg.json_mode.unwrap_or(self.spec.json_default) {
            body["response_format"] = json!({"type": "json_object"});
        }
        let mut headers = vec![("Content-Type", "application/json".to_string())];
        if let Some(k) = self.api_key()? {
            headers.push(("Authorization", format!("Bearer {k}")));
        }
        let data = self
            .post(
                &format!("{}/chat/completions", self.base()),
                &headers,
                &body,
            )
            .await?;
        self.add_usage(
            data.pointer("/usage/prompt_tokens"),
            data.pointer("/usage/completion_tokens"),
        );
        let Some(content) = data.pointer("/choices/0/message/content") else {
            return Err(LlmError(format!(
                "{}: unexpected response {}",
                self.spec.name,
                data.to_string().chars().take(300).collect::<String>()
            )));
        };
        Ok(match content {
            Value::String(s) => s.clone(),
            // some gateways return content parts
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect(),
            _ => String::new(),
        })
    }

    async fn complete_anthropic(&self, system: &str, user: &str) -> LlmResult<String> {
        let mut body = json!({
            "model": self.model,
            "max_tokens": self.cfg.max_output_tokens,
            "system": system,
            "messages": [{"role": "user", "content": user}],
        });
        if let Some(t) = self.cfg.temperature {
            body["temperature"] = json!(t.min(1.0));
        }
        let headers = [
            ("x-api-key", self.api_key()?.unwrap_or_default()),
            ("anthropic-version", "2023-06-01".to_string()),
            ("Content-Type", "application/json".to_string()),
        ];
        let data = self
            .post(&format!("{}/v1/messages", self.base()), &headers, &body)
            .await?;
        self.add_usage(
            data.pointer("/usage/input_tokens"),
            data.pointer("/usage/output_tokens"),
        );
        let blocks = data
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect())
    }
}

fn gemini_text(parts: &[Value]) -> String {
    parts
        .iter()
        .filter(|p| !p["thought"].as_bool().unwrap_or(false))
        .filter_map(|p| p["text"].as_str())
        .collect()
}

fn build_messages(family: Family, transcript: &[ToolMessage]) -> Vec<Value> {
    let mut messages: Vec<Value> = Vec::new();
    for m in transcript {
        match (m, family) {
            (ToolMessage::Assistant { native, .. }, _) => messages.push(native.clone()),
            (ToolMessage::User(t), Family::Gemini) => {
                messages.push(json!({"role": "user", "parts": [{"text": t}]}))
            }
            (ToolMessage::User(t), _) => messages.push(json!({"role": "user", "content": t})),
            (
                ToolMessage::Tool {
                    call_id,
                    name,
                    result,
                },
                Family::Gemini,
            ) => {
                let part = json!({"functionResponse": {"name": name, "id": call_id, "response": {"result": result}}});
                match messages.last_mut().filter(|l| l["role"] == "user") {
                    Some(last) => last["parts"]
                        .as_array_mut()
                        .expect("user turn has parts")
                        .push(part),
                    None => messages.push(json!({"role": "user", "parts": [part]})),
                }
            }
            (
                ToolMessage::Tool {
                    call_id, result, ..
                },
                Family::Anthropic,
            ) => {
                let block = json!({"type": "tool_result", "tool_use_id": call_id, "content": result.to_string()});
                match messages
                    .last_mut()
                    .filter(|l| l["role"] == "user")
                    .and_then(|l| l["content"].as_array_mut())
                {
                    Some(content) => content.push(block),
                    None => messages.push(json!({"role": "user", "content": [block]})),
                }
            }
            (
                ToolMessage::Tool {
                    call_id, result, ..
                },
                Family::OpenAi,
            ) => messages.push(
                json!({"role": "tool", "content": result.to_string(), "tool_call_id": call_id}),
            ),
        }
    }
    messages
}

/// `None` = malformed provider response.
fn parse_turn(family: Family, data: &Value, transcript_len: usize) -> Option<ToolTurn> {
    match family {
        Family::Gemini => {
            let native = data.pointer("/candidates/0/content")?.clone();
            let parts = native.get("parts")?.as_array()?;
            let mut calls = Vec::new();
            for (i, p) in parts.iter().enumerate() {
                if let Some(fc) = p.get("functionCall") {
                    calls.push(ToolCall {
                        id: fc
                            .get("id")
                            .and_then(Value::as_str)
                            .map_or_else(|| format!("gemini-{transcript_len}-{i}"), String::from),
                        name: fc.get("name")?.as_str()?.to_string(),
                        arguments: fc.get("args").cloned().unwrap_or_else(|| json!({})),
                    });
                }
            }
            Some(ToolTurn {
                text: gemini_text(parts),
                calls,
                native,
            })
        }
        Family::Anthropic => {
            let parts = data.get("content")?.as_array()?;
            let mut calls = Vec::new();
            let mut text = String::new();
            for p in parts {
                match p.get("type")?.as_str()? {
                    "tool_use" => calls.push(ToolCall {
                        id: p.get("id")?.as_str()?.to_string(),
                        name: p.get("name")?.as_str()?.to_string(),
                        arguments: p.get("input")?.clone(),
                    }),
                    "text" => text.push_str(p.get("text")?.as_str()?),
                    _ => {}
                }
            }
            Some(ToolTurn {
                text,
                calls,
                native: json!({"role": "assistant", "content": parts}),
            })
        }
        Family::OpenAi => {
            let native = data.pointer("/choices/0/message")?.clone();
            let mut calls = Vec::new();
            for p in native
                .get("tool_calls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                calls.push(ToolCall {
                    id: p.get("id")?.as_str()?.to_string(),
                    name: p.pointer("/function/name")?.as_str()?.to_string(),
                    arguments: serde_json::from_str(p.pointer("/function/arguments")?.as_str()?)
                        .ok()?,
                });
            }
            let text = native
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Some(ToolTurn {
                text,
                calls,
                native,
            })
        }
    }
}

#[async_trait]
impl LlmProvider for HttpProvider {
    fn name(&self) -> &str {
        self.spec.name
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn usage(&self) -> Usage {
        *self.usage.lock()
    }

    async fn complete(&self, system: &str, user: &str, _meta: &Meta) -> LlmResult<String> {
        match self.spec.family {
            Family::Gemini => self.complete_gemini(system, user).await,
            Family::OpenAi => self.complete_openai(system, user).await,
            Family::Anthropic => self.complete_anthropic(system, user).await,
        }
    }

    async fn tool_turn(
        &self,
        system: &str,
        transcript: &[ToolMessage],
        tools: &[ToolSpec],
    ) -> LlmResult<ToolTurn> {
        let family = self.spec.family;
        let messages = build_messages(family, transcript);
        let declarations: Vec<Value> =
            tools.iter().map(|t| json!({"name": t.name, "description": t.description, "parameters": t.parameters})).collect();
        let key = self.api_key()?;
        let mut headers = vec![("Content-Type", "application/json".to_string())];
        let (url, body) = match family {
            Family::Gemini => {
                headers.push(("x-goog-api-key", key.unwrap_or_default()));
                (
                    format!("{}/models/{}:generateContent", self.base(), self.model),
                    json!({
                        "systemInstruction": {"parts": [{"text": system}]},
                        "contents": messages,
                        "tools": [{"functionDeclarations": declarations}],
                        "generationConfig": {"maxOutputTokens": self.cfg.max_output_tokens},
                    }),
                )
            }
            Family::Anthropic => {
                headers.push(("x-api-key", key.unwrap_or_default()));
                headers.push(("anthropic-version", "2023-06-01".into()));
                (
                    format!("{}/v1/messages", self.base()),
                    json!({
                        "model": self.model,
                        "system": system,
                        "messages": messages,
                        "max_tokens": self.cfg.max_output_tokens,
                        "tools": tools.iter().map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.parameters})).collect::<Vec<_>>(),
                    }),
                )
            }
            Family::OpenAi => {
                if let Some(k) = key {
                    headers.push(("Authorization", format!("Bearer {k}")));
                }
                let mut all = vec![json!({"role": "system", "content": system})];
                all.extend(messages);
                (
                    format!("{}/chat/completions", self.base()),
                    json!({
                        "model": self.model,
                        "messages": all,
                        "tools": declarations.iter().map(|d| json!({"type": "function", "function": d})).collect::<Vec<_>>(),
                    }),
                )
            }
        };
        let data = self.post(&url, &headers, &body).await?;
        let (usage, input, output) = match family {
            Family::Gemini => ("usageMetadata", "promptTokenCount", "candidatesTokenCount"),
            Family::Anthropic => ("usage", "input_tokens", "output_tokens"),
            Family::OpenAi => ("usage", "prompt_tokens", "completion_tokens"),
        };
        self.add_usage(
            data.get(usage).and_then(|u| u.get(input)),
            data.get(usage).and_then(|u| u.get(output)),
        );
        parse_turn(family, &data, transcript.len())
            .ok_or_else(|| LlmError::new("Malformed native tool response"))
    }
}
