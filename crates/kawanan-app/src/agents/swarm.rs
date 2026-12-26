//! The swarm: N specialist agents research in parallel, every idea is validated before backtesting.
use std::sync::Arc;
use std::time::Instant;

use futures::future::join_all;
use kawanan_core::backtest::types::BacktestConfig;
use kawanan_core::dsl::Strategy;
use serde_json::Value;
use tokio::sync::Semaphore;

use super::personas::get_persona;
use super::prompts::{system_prompt, user_prompt};
use crate::config::SwarmConfig;
use crate::llm::{LlmProvider, Meta, extract_json};

#[derive(Debug, Clone, Default)]
pub struct AgentReport {
    pub agent: String,
    pub proposed: usize,
    pub valid: Vec<Strategy>,
    pub invalid: Vec<String>,
    pub error: Option<String>,
    pub seconds: f64,
}

#[derive(Debug, Clone)]
pub enum SwarmEvent {
    AgentStart {
        symbol: String,
        agent: String,
        generation: i64,
    },
    AgentDone {
        symbol: String,
        agent: String,
        generation: i64,
        report: AgentReport,
    },
}

/// Returns (valid, invalid reasons, number proposed). Valid strategies are tagged with `agent`/`generation`.
pub fn parse_strategies(
    text: &str,
    agent: &str,
    generation: i64,
) -> Result<(Vec<Strategy>, Vec<String>, usize), String> {
    let data = extract_json(text)?;
    let items: Vec<Value> = match match &data {
        Value::Object(o) => o.get("strategies").cloned().unwrap_or(Value::Array(vec![])),
        other => other.clone(),
    } {
        Value::Array(a) => a,
        obj @ Value::Object(_) => vec![obj],
        _ => vec![],
    };
    let (mut valid, mut invalid) = (Vec::new(), Vec::new());
    for item in &items {
        let Some(obj) = item.as_object() else {
            invalid.push("not an object".into());
            continue;
        };
        let mut obj = obj.clone();
        obj.insert("agent".into(), agent.into());
        obj.insert("generation".into(), generation.into());
        match Strategy::from_value(&Value::Object(obj)) {
            Ok(s) => valid.push(s),
            Err(msg) => {
                let name = item.get("name").and_then(Value::as_str).unwrap_or("?");
                invalid.push(format!(
                    "{name}: {}",
                    msg.chars().take(300).collect::<String>()
                ));
            }
        }
    }
    Ok((valid, invalid, items.len()))
}

type Emit = Arc<dyn Fn(SwarmEvent) + Send + Sync>;

pub struct Swarm {
    provider: Arc<dyn LlmProvider>,
    cfg: SwarmConfig,
    bt: BacktestConfig,
    symbol: String,
    emit: Option<Emit>,
    sem: Arc<Semaphore>,
}

impl Swarm {
    pub fn new(
        provider: Arc<dyn LlmProvider>,
        cfg: SwarmConfig,
        bt: BacktestConfig,
        symbol: &str,
    ) -> Self {
        let sem = Arc::new(Semaphore::new(cfg.concurrency.max(1)));
        Swarm {
            provider,
            cfg,
            bt,
            symbol: symbol.into(),
            emit: None,
            sem,
        }
    }

    pub fn on_event(mut self, f: impl Fn(SwarmEvent) + Send + Sync + 'static) -> Self {
        self.emit = Some(Arc::new(f));
        self
    }

    fn emit(&self, e: SwarmEvent) {
        if let Some(f) = &self.emit {
            f(e);
        }
    }

    async fn run_agent(
        &self,
        agent: &str,
        brief: &Value,
        n: usize,
        generation: i64,
        leaders: &[Value],
        failures: &[Value],
    ) -> AgentReport {
        let persona = get_persona(agent);
        let mut rep = AgentReport {
            agent: agent.into(),
            ..Default::default()
        };
        let t0 = Instant::now();
        {
            let _permit = self.sem.acquire().await.expect("semaphore never closed");
            self.emit(SwarmEvent::AgentStart {
                symbol: self.symbol.clone(),
                agent: agent.into(),
                generation,
            });
            let user = user_prompt(
                brief,
                n,
                self.bt.allow_short,
                self.bt.fee_bps + self.bt.slippage_bps,
                generation,
                leaders,
                failures,
            );
            let meta = Meta {
                persona: agent.into(),
                n,
                brief: brief.clone(),
                generation,
                allow_short: self.bt.allow_short,
                leaders: leaders.to_vec(),
            };
            // one bad agent never kills the desk
            let out = match self
                .provider
                .complete(&system_prompt(&persona), &user, &meta)
                .await
            {
                Ok(text) => parse_strategies(&text, agent, generation)
                    .map_err(|e| format!("ValueError: {e}")),
                Err(e) => Err(format!("LlmError: {e}")),
            };
            match out {
                Ok((valid, invalid, proposed)) => {
                    (rep.valid, rep.invalid, rep.proposed) = (valid, invalid, proposed)
                }
                Err(e) => {
                    tracing::warn!("agent {agent} failed: {e}");
                    rep.error = Some(e);
                }
            }
        }
        rep.seconds = t0.elapsed().as_secs_f64();
        self.emit(SwarmEvent::AgentDone {
            symbol: self.symbol.clone(),
            agent: agent.into(),
            generation,
            report: rep.clone(),
        });
        rep
    }

    /// After generation 1 the `evolver` joins automatically when there are leaders to evolve.
    pub async fn research(
        &self,
        brief: &Value,
        generation: i64,
        leaders: &[Value],
        failures: &[Value],
    ) -> Vec<AgentReport> {
        let mut agents = self.cfg.agents.clone();
        if generation > 1 && !leaders.is_empty() && !agents.iter().any(|a| a == "evolver") {
            agents.push("evolver".into());
        }
        let n = self.cfg.strategies_per_agent;
        join_all(
            agents
                .iter()
                .map(|a| self.run_agent(a, brief, n, generation, leaders, failures)),
        )
        .await
    }
}
