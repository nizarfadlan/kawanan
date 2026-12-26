//! Port of the LLM parts of `tests/test_llm_and_pipeline.py`, plus the offline provider and swarm concurrency.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use kawanan_app::agents::{Swarm, parse_strategies};
use kawanan_app::config::{LlmConfig, SwarmConfig};
use kawanan_app::llm::providers::{HttpProvider, spec};
use kawanan_app::llm::{
    KeyLookup, LlmProvider, LlmResult, Meta, OfflineProvider, extract_json, get_provider,
};
use kawanan_core::backtest::types::BacktestConfig;
use kawanan_core::dsl::Strategy;
use serde_json::{Value, json};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn strats() -> Value {
    json!({"strategies": [
        {"name": "Dip buyer", "thesis": "oversold bounce", "entry_long": "rsi(close,2) < 10", "exit_long": "rsi(close,2) > 60"},
        {"name": "Broken", "entry_long": "import os"},
        {"name": "Trend", "entry_long": "ema(close,20) > ema(close,100)", "stop_loss": 0.08},
    ]})
}

fn keys(pairs: &'static [(&str, &str)]) -> KeyLookup {
    Arc::new(move |k| {
        pairs
            .iter()
            .find(|(n, _)| *n == k)
            .map(|(_, v)| v.to_string())
    })
}

fn provider(name: &str, cfg: &LlmConfig, k: KeyLookup) -> HttpProvider {
    HttpProvider::new(spec(name).unwrap(), cfg, k, reqwest::Client::new())
        .unwrap()
        .with_retry_scale(0.0)
}

#[test]
fn extract_json_variants() {
    assert_eq!(
        extract_json("```json\n{\"a\": 1}\n```").unwrap(),
        json!({"a": 1})
    );
    assert_eq!(
        extract_json("Sure! Here you go: {\"a\": [1,2]} hope it helps").unwrap(),
        json!({"a": [1, 2]})
    );
    assert_eq!(extract_json("[1, 2]").unwrap(), json!([1, 2]));
    assert!(extract_json("no json here").is_err());
    assert!(extract_json("").is_err());
}

#[test]
fn parse_strategies_keeps_valid_drops_invalid() {
    let (valid, invalid, n) = parse_strategies(&strats().to_string(), "tester", 2).unwrap();
    assert_eq!((n, valid.len(), invalid.len()), (3, 2, 1));
    assert!(
        valid
            .iter()
            .all(|s| s.agent == "tester" && s.generation == 2)
    );
    assert!(invalid[0].starts_with("Broken: "));
}

#[tokio::test]
async fn gemini_request_and_response() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/models/gemini-4-neon:generateContent"))
        .and(header("x-goog-api-key", "test-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "candidates": [{"content": {"parts": [{"text": "thinking...", "thought": true}, {"text": strats().to_string()}]}}],
            "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 50},
        })))
        .mount(&server)
        .await;
    let cfg = LlmConfig {
        base_url: Some(server.uri()),
        thinking_level: Some("low".into()),
        ..Default::default()
    };
    let p = provider("gemini", &cfg, keys(&[("GEMINI_API_KEY", "test-key")]));
    let text = p.complete("sys", "user", &Meta::default()).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        strats(),
        "thought parts are dropped"
    );
    assert_eq!(
        (
            p.usage().input_tokens,
            p.usage().output_tokens,
            p.usage().calls
        ),
        (100, 50, 1)
    );
    let body: Value = server.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    assert_eq!(
        body["generationConfig"]["responseMimeType"],
        "application/json"
    );
    assert_eq!(
        body["generationConfig"]["thinkingConfig"],
        json!({"thinkingLevel": "low"})
    );
    assert_eq!(body["systemInstruction"]["parts"][0]["text"], "sys");
}

#[tokio::test]
async fn openai_compatible_and_anthropic() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("authorization", "Bearer k1"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"choices": [{"message": {"content": strats().to_string()}}]}),
            ),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", "k2"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"content": [{"type": "text", "text": strats().to_string()}]}),
            ),
        )
        .mount(&server)
        .await;
    let k = keys(&[("OPENROUTER_API_KEY", "k1"), ("ANTHROPIC_API_KEY", "k2")]);
    let cfg = LlmConfig {
        base_url: Some(server.uri()),
        model: Some("google/gemini-4-neon".into()),
        ..Default::default()
    };
    let p = provider("openrouter", &cfg, k.clone());
    let text = p.complete("s", "u", &Meta::default()).await.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), strats());

    let cfg = LlmConfig {
        base_url: Some(server.uri()),
        temperature: Some(1.7),
        ..Default::default()
    };
    let p = provider("anthropic", &cfg, k);
    let text = p.complete("s", "u", &Meta::default()).await.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), strats());
    let reqs = server.received_requests().await.unwrap();
    let body: Value = reqs.last().unwrap().body_json().unwrap();
    assert_eq!(
        (body["system"].as_str(), body["temperature"].as_f64()),
        (Some("s"), Some(1.0)),
        "temperature is capped at 1"
    );
    assert!(body["max_tokens"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn retries_then_fails() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503).set_body_string("overloaded"))
        .expect(2)
        .mount(&server)
        .await;
    let cfg = LlmConfig {
        base_url: Some(server.uri()),
        max_retries: 1,
        ..Default::default()
    };
    let p = provider("gemini", &cfg, keys(&[("GEMINI_API_KEY", "x")]));
    let e = p.complete("s", "u", &Meta::default()).await.unwrap_err();
    assert!(e.0.starts_with("gemini failed after 2 attempts"), "{e}");
}

#[tokio::test]
async fn non_retryable_status_fails_immediately() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(400).set_body_string("bad"))
        .expect(1)
        .mount(&server)
        .await;
    let cfg = LlmConfig {
        base_url: Some(server.uri()),
        ..Default::default()
    };
    let p = provider("gemini", &cfg, keys(&[("GEMINI_API_KEY", "x")]));
    assert_eq!(
        p.complete("s", "u", &Meta::default()).await.unwrap_err().0,
        "gemini HTTP 400: bad"
    );
}

#[test]
fn missing_key_and_unknown_provider() {
    let none: KeyLookup = Arc::new(|_| None);
    let cfg = |p: &str, m: Option<&str>| LlmConfig {
        provider: p.into(),
        model: m.map(String::from),
        ..Default::default()
    };
    // openai has no default model
    assert!(
        get_provider(&cfg("openai", None), None, none.clone(), None)
            .err()
            .unwrap()
            .0
            .contains("needs a model id")
    );
    let e = get_provider(&cfg("nope", None), None, none.clone(), None)
        .err()
        .unwrap();
    assert!(
        e.0.starts_with("Unknown provider 'nope'. Available: "),
        "{e}"
    );
    let p = provider("openai", &cfg("openai", Some("m")), none.clone());
    assert_eq!(
        p.api_key().unwrap_err().0,
        "No API key for 'openai'. Set OPENAI_API_KEY in your env/.env"
    );
    // key-less local providers are fine, and a custom key env wins over the defaults
    assert_eq!(
        provider("ollama", &cfg("ollama", Some("m")), none)
            .api_key()
            .unwrap(),
        None
    );
    let c = LlmConfig {
        model: Some("m".into()),
        api_key_env: Some("MY_KEY".into()),
        ..Default::default()
    };
    let p = provider(
        "openai",
        &c,
        keys(&[("OPENAI_API_KEY", "ignored"), ("MY_KEY", "mine")]),
    );
    assert_eq!(p.api_key().unwrap().as_deref(), Some("mine"));
    assert_eq!(
        get_provider(&cfg("OFFLINE", None), Some(1), Arc::new(|_| None), None)
            .unwrap()
            .describe(),
        "offline:quant-templates-v1"
    );
}

#[tokio::test]
async fn swarm_with_mocked_llm() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"candidates": [{"content": {"parts": [{"text": strats().to_string()}]}}]}),
        ))
        .mount(&server)
        .await;
    let cfg = LlmConfig {
        base_url: Some(server.uri()),
        ..Default::default()
    };
    let p: Arc<dyn LlmProvider> =
        Arc::new(provider("gemini", &cfg, keys(&[("GEMINI_API_KEY", "x")])));
    let scfg = SwarmConfig {
        agents: vec!["momentum_hunter".into(), "my_custom_agent".into()],
        strategies_per_agent: 3,
        ..Default::default()
    };
    let events = Arc::new(AtomicUsize::new(0));
    let ev = events.clone();
    let swarm = Swarm::new(p, scfg, BacktestConfig::default(), "X").on_event(move |_| {
        ev.fetch_add(1, Ordering::SeqCst);
    });
    let reports = swarm
        .research(&json!({"symbol": "X", "interval": "1d"}), 1, &[], &[])
        .await;
    assert!(
        reports.len() == 2
            && reports
                .iter()
                .all(|r| r.valid.len() == 2 && r.invalid.len() == 1 && r.error.is_none())
    );
    assert_eq!(events.load(Ordering::SeqCst), 4);
}

struct Probe {
    active: AtomicUsize,
    peak: AtomicUsize,
    fail: bool,
}

#[async_trait]
impl LlmProvider for Probe {
    fn name(&self) -> &str {
        "probe"
    }
    fn model(&self) -> &str {
        "p"
    }
    fn usage(&self) -> kawanan_app::llm::Usage {
        Default::default()
    }
    async fn complete(&self, _: &str, _: &str, meta: &Meta) -> LlmResult<String> {
        let now = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        self.active.fetch_sub(1, Ordering::SeqCst);
        if self.fail && meta.persona == "regime_switcher" {
            return Err(kawanan_app::llm::LlmError::new("boom"));
        }
        Ok(strats().to_string())
    }
}

#[tokio::test]
async fn swarm_bounds_concurrency_and_isolates_failures() {
    let probe = Arc::new(Probe {
        active: 0.into(),
        peak: 0.into(),
        fail: true,
    });
    let scfg = SwarmConfig {
        concurrency: 2,
        ..Default::default()
    };
    let swarm = Swarm::new(probe.clone(), scfg, BacktestConfig::default(), "X");
    let reports = swarm.research(&json!({}), 1, &[], &[]).await;
    assert_eq!(reports.len(), 6);
    assert_eq!(probe.peak.load(Ordering::SeqCst), 2);
    let bad: Vec<_> = reports.iter().filter(|r| r.error.is_some()).collect();
    assert_eq!(bad.len(), 1);
    assert_eq!(bad[0].error.as_deref(), Some("LlmError: boom"));
    assert!(
        reports
            .iter()
            .filter(|r| r.error.is_none())
            .all(|r| r.valid.len() == 2)
    );
}

#[tokio::test]
async fn evolver_joins_after_generation_one_with_leaders() {
    let swarm = Swarm::new(
        Arc::new(OfflineProvider::new(Some(7))),
        SwarmConfig::default(),
        BacktestConfig::default(),
        "X",
    );
    let leader = json!({"id": "abc", "spec": {"name": "L", "entry_long": "rsi(close,14) < 30", "exit_long": "rsi(close,14) > 50", "stop_loss": 0.05}});
    assert_eq!(
        swarm
            .research(&json!({}), 1, std::slice::from_ref(&leader), &[])
            .await
            .len(),
        6
    );
    let reps = swarm
        .research(&json!({}), 2, std::slice::from_ref(&leader), &[])
        .await;
    assert_eq!(reps.len(), 7);
    assert_eq!(reps[6].agent, "evolver");
    assert!(
        reps[6]
            .valid
            .iter()
            .all(|s| s.parent_id.as_deref() == Some("abc")),
        "{:?}",
        reps[6]
    );
}

fn brief() -> Value {
    json!({
        "symbol": "DEMO-C", "interval": "1d", "source": "synthetic",
        "event_study": {"after_big_down_bar": {"t_stat": 3.1}, "after_big_up_bar": {"t_stat": -2.5}},
        "market_character": {"half_life_bars": 25.0},
        "seasonality": {"Mon": {"mean_bps": 12.0, "t_stat": 2.8}, "Fri": {"mean_bps": -5.0, "t_stat": -2.2}},
    })
}

#[tokio::test]
async fn offline_is_deterministic_and_always_valid() {
    let personas = [
        "momentum_hunter",
        "mean_reversion_sniper",
        "volatility_breakout",
        "fair_value_arbitrageur",
        "regime_switcher",
        "seasonality_miner",
        "custom",
    ];
    for short in [false, true] {
        for persona in personas {
            for generation in 1..4 {
                let meta = Meta {
                    persona: persona.into(),
                    n: 40,
                    brief: brief(),
                    generation,
                    allow_short: short,
                    leaders: vec![],
                };
                let (a, b) = (OfflineProvider::new(Some(7)), OfflineProvider::new(Some(7)));
                let ta = a.complete("", "", &meta).await.unwrap();
                assert_eq!(
                    ta,
                    b.complete("", "", &meta).await.unwrap(),
                    "same seed, same ideas"
                );
                let (valid, invalid, n) = parse_strategies(&ta, persona, generation).unwrap();
                assert_eq!((n, invalid.len()), (40, 0), "{persona}: {invalid:?}");
                assert_eq!(valid.len(), 40);
                if !short {
                    assert!(
                        valid.iter().all(|s| s.entry_short.is_none()),
                        "{persona} proposed a short with allow_short=false"
                    );
                }
            }
        }
    }
    let other = OfflineProvider::new(Some(8))
        .complete(
            "",
            "",
            &Meta {
                persona: "momentum_hunter".into(),
                n: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let same = OfflineProvider::new(Some(7))
        .complete(
            "",
            "",
            &Meta {
                persona: "momentum_hunter".into(),
                n: 10,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_ne!(other, same);
}

#[tokio::test]
async fn offline_targets_the_planted_shock_reversal_and_mutations_stay_valid() {
    let meta = Meta {
        persona: "mean_reversion_sniper".into(),
        n: 60,
        brief: brief(),
        generation: 1,
        allow_short: false,
        leaders: vec![],
    };
    let text = OfflineProvider::new(Some(3))
        .complete("", "", &meta)
        .await
        .unwrap();
    let (valid, _, _) = parse_strategies(&text, "m", 1).unwrap();
    assert!(valid.iter().any(|s| {
        s.entry_long
            .as_deref()
            .is_some_and(|e| e.starts_with("zscore(ret,20) < -"))
    }));

    let seed_spec = json!({"name": "S [x]", "thesis": "t", "entry_long": "zscore(close,10) < -2.0 and dow == 3", "exit_long": "zscore(close,10) > 0",
                           "entry_short": "zscore(close,10) > 2.0", "stop_loss": 0.05});
    let meta = Meta {
        persona: "evolver".into(),
        n: 200,
        brief: brief(),
        generation: 2,
        allow_short: true,
        leaders: vec![json!({"id": "p", "spec": seed_spec})],
    };
    let text = OfflineProvider::new(Some(5))
        .complete("", "", &meta)
        .await
        .unwrap();
    let items = extract_json(&text).unwrap()["strategies"]
        .as_array()
        .unwrap()
        .clone();
    for item in &items {
        Strategy::from_value(item).unwrap_or_else(|e| panic!("{item}: {e}"));
        assert!(item["name"].as_str().unwrap().starts_with("S ["), "{item}");
        assert!(
            item["thesis"]
                .as_str()
                .unwrap()
                .starts_with("Evolved from a leader: ")
        );
        assert!(
            item["entry_long"]
                .as_str()
                .is_none_or(|e| e.contains("dow == 3") || e.is_empty()),
            "fixed literals survive: {item}"
        );
    }
    assert!(
        items.iter().any(|i| i["entry_long"]
            .as_str()
            .is_some_and(|e| !e.contains("-2.0") && e.contains("dow == 3"))),
        "parameters get re-tuned"
    );
}
