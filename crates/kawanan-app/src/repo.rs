//! Research storage: runs, strategies, frozen portfolios (port of the non-execution half of `store.py`).
//! Every method is scoped by `user_id`. `MemRepo` backs `kwn demo` and the tests; `PgRepo` lives in
//! `pg/` and implements the same trait over the plan's tables. Execution storage is `exec::store`.
use std::collections::HashMap;

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct RunRecord {
    pub id: i64,
    pub hunt_id: Option<Uuid>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub provider: String,
    pub model: String,
    pub source: String,
    pub symbols: Vec<String>,
    pub tested: i32,
    pub winners: i32,
    pub status: String,
    pub usage: Value,
    pub report_md: Option<String>,
}

/// One persisted evaluation (`strategies` table). `result` is `Evaluation::to_dict()`.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct StrategyRow {
    pub key: String,
    pub id: String,
    pub symbol: String,
    pub run_id: i64,
    pub name: String,
    pub agent: String,
    pub generation: i32,
    pub kind: String,
    pub spec: Value,
    pub result: Value,
    pub equity: Value,
    pub passed: bool,
    pub score: f64,
    pub sharpe_oos: f64,
    pub dsr: f64,
    pub first_seen: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub times_validated: i32,
}

impl StrategyRow {
    /// Validates and flattens an `Evaluation::to_dict()` result (same checks as `Store.upsert`).
    pub fn from_result(
        run_id: i64,
        result: &Value,
        equity: &[f64],
        now: DateTime<Utc>,
    ) -> Result<StrategyRow> {
        let s = |k: &str| {
            result[k]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| anyhow!("strategy result is missing {k:?}"))
        };
        let f = |k: &str| {
            result[k]
                .as_f64()
                .ok_or_else(|| anyhow!("strategy result is missing {k:?}"))
        };
        let spec = result["spec"].clone();
        let kind = result
            .get("kind")
            .and_then(Value::as_str)
            .or_else(|| spec.get("kind").and_then(Value::as_str))
            .unwrap_or("single")
            .to_string();
        if !["single", "pair"].contains(&kind.as_str())
            || spec
                .get("kind")
                .and_then(Value::as_str)
                .is_some_and(|k| k != kind)
        {
            bail!("Invalid strategy kind");
        }
        let (id, symbol) = (s("id")?, s("symbol")?);
        let mut result = result.clone();
        result["kind"] = json!(kind);
        Ok(StrategyRow {
            key: format!("{symbol}|{id}"),
            id,
            symbol,
            run_id,
            name: s("name")?,
            agent: s("agent")?,
            generation: result["generation"]
                .as_i64()
                .ok_or_else(|| anyhow!("strategy result is missing \"generation\""))?
                as i32,
            kind,
            spec,
            sharpe_oos: result["out_of_sample"]["sharpe"].as_f64().unwrap_or(0.0),
            dsr: f("dsr")?,
            passed: result["passed"]
                .as_bool()
                .ok_or_else(|| anyhow!("strategy result is missing \"passed\""))?,
            score: f("score")?,
            result,
            equity: json!(equity),
            first_seen: now,
            updated_at: now,
            times_validated: 1,
        })
    }
}

/// Terminal state of a run.
pub struct RunSummary<'a> {
    pub tested: i32,
    pub winners: i32,
    pub status: &'a str,
    pub usage: &'a Value,
    pub report_md: Option<&'a str>,
}

#[async_trait]
pub trait Repo: Send + Sync {
    // runs
    async fn start_run(
        &self,
        user: Uuid,
        hunt_id: Option<Uuid>,
        provider: &str,
        model: &str,
        source: &str,
        symbols: &[String],
    ) -> Result<i64>;
    async fn finish_run(&self, user: Uuid, run_id: i64, summary: &RunSummary<'_>) -> Result<()>;
    /// Newest first.
    async fn runs(&self, user: Uuid, hunt_id: Option<Uuid>, limit: i64) -> Result<Vec<RunRecord>>;
    async fn get_run(&self, user: Uuid, run_id: i64) -> Result<Option<RunRecord>>;

    // strategies
    /// Insert, or refresh an existing `(symbol, id)`: keeps `first_seen`, bumps `times_validated`.
    async fn upsert_strategy(
        &self,
        user: Uuid,
        run_id: i64,
        result: &Value,
        equity: &[f64],
    ) -> Result<()>;
    /// Single-symbol strategies only, best score first.
    async fn leaderboard(
        &self,
        user: Uuid,
        limit: i64,
        symbol: Option<&str>,
        winners_only: bool,
    ) -> Result<Vec<StrategyRow>>;
    /// Any kind, by `key` or bare `id`, best score first.
    async fn get_strategy(&self, user: Uuid, key_or_id: &str) -> Result<Option<StrategyRow>>;
    /// `(tested, winners)` over every stored strategy.
    async fn counts(&self, user: Uuid) -> Result<(i64, i64)>;

    // portfolios (immutable)
    /// Idempotent for an identical payload; a different payload under the same id is an error.
    async fn save_portfolio(&self, user: Uuid, run_id: i64, payload: &Value) -> Result<()>;
    async fn get_portfolio(&self, user: Uuid, id: &str) -> Result<Option<Value>>;
    /// Newest first, with the owning run's status.
    async fn list_portfolios(&self, user: Uuid, limit: i64) -> Result<Vec<Value>>;
    async fn portfolio_run_status(&self, user: Uuid, id: &str) -> Result<Option<String>>;
    /// Newest portfolio of a run with status `ok` (optionally of a specific run).
    async fn latest_portfolio(&self, user: Uuid, run_id: Option<i64>) -> Result<Option<Value>>;
    /// Max integer `validation.final_holdout.consumed_end` across saved portfolios.
    async fn consumed_holdout_end(&self, user: Uuid) -> Result<Option<i64>>;
}

/// Pure helper shared by `MemRepo` and `PgRepo`.
pub fn consumed_end_of(payload: &Value) -> Option<i64> {
    payload["validation"]["final_holdout"]["consumed_end"].as_i64()
}

#[derive(Default)]
struct UserData {
    runs: Vec<RunRecord>,
    strategies: HashMap<String, StrategyRow>,
    /// insertion order = creation order
    portfolios: Vec<(String, i64, Value)>,
}

#[derive(Default)]
struct Inner {
    next_run: i64,
    users: HashMap<Uuid, UserData>,
}

/// In-memory `Repo` (ids are global like the Postgres `bigserial`).
#[derive(Default)]
pub struct MemRepo {
    inner: Mutex<Inner>,
}

impl MemRepo {
    pub fn new() -> Self {
        Self::default()
    }
}

fn run_mut(d: &mut UserData, run_id: i64) -> Result<&mut RunRecord> {
    d.runs
        .iter_mut()
        .find(|r| r.id == run_id)
        .ok_or_else(|| anyhow!("run {run_id} not found"))
}

#[async_trait]
impl Repo for MemRepo {
    async fn start_run(
        &self,
        user: Uuid,
        hunt_id: Option<Uuid>,
        provider: &str,
        model: &str,
        source: &str,
        symbols: &[String],
    ) -> Result<i64> {
        let mut g = self.inner.lock();
        g.next_run += 1;
        let id = g.next_run;
        g.users.entry(user).or_default().runs.push(RunRecord {
            id,
            hunt_id,
            started_at: Utc::now(),
            finished_at: None,
            provider: provider.into(),
            model: model.into(),
            source: source.into(),
            symbols: symbols.to_vec(),
            tested: 0,
            winners: 0,
            status: "running".into(),
            usage: Value::Null,
            report_md: None,
        });
        Ok(id)
    }

    async fn finish_run(&self, user: Uuid, run_id: i64, summary: &RunSummary<'_>) -> Result<()> {
        let mut g = self.inner.lock();
        let run = run_mut(g.users.entry(user).or_default(), run_id)?;
        run.finished_at = Some(Utc::now());
        run.tested = summary.tested;
        run.winners = summary.winners;
        run.status = summary.status.into();
        run.usage = summary.usage.clone();
        run.report_md = summary.report_md.map(str::to_string);
        Ok(())
    }

    async fn runs(&self, user: Uuid, hunt_id: Option<Uuid>, limit: i64) -> Result<Vec<RunRecord>> {
        let g = self.inner.lock();
        let Some(d) = g.users.get(&user) else {
            return Ok(vec![]);
        };
        Ok(d.runs
            .iter()
            .rev()
            .filter(|r| hunt_id.is_none() || r.hunt_id == hunt_id)
            .take(limit.max(0) as usize)
            .cloned()
            .collect())
    }

    async fn get_run(&self, user: Uuid, run_id: i64) -> Result<Option<RunRecord>> {
        Ok(self
            .inner
            .lock()
            .users
            .get(&user)
            .and_then(|d| d.runs.iter().find(|r| r.id == run_id).cloned()))
    }

    async fn upsert_strategy(
        &self,
        user: Uuid,
        run_id: i64,
        result: &Value,
        equity: &[f64],
    ) -> Result<()> {
        let row = StrategyRow::from_result(run_id, result, equity, Utc::now())?;
        let mut g = self.inner.lock();
        let map = &mut g.users.entry(user).or_default().strategies;
        match map.get_mut(&row.key) {
            Some(old) => {
                let (first_seen, times) = (old.first_seen, old.times_validated + 1);
                *old = StrategyRow {
                    first_seen,
                    times_validated: times,
                    ..row
                };
            }
            None => {
                map.insert(row.key.clone(), row);
            }
        }
        Ok(())
    }

    async fn leaderboard(
        &self,
        user: Uuid,
        limit: i64,
        symbol: Option<&str>,
        winners_only: bool,
    ) -> Result<Vec<StrategyRow>> {
        let g = self.inner.lock();
        let Some(d) = g.users.get(&user) else {
            return Ok(vec![]);
        };
        let mut rows: Vec<StrategyRow> = d
            .strategies
            .values()
            .filter(|s| {
                s.kind == "single"
                    && (!winners_only || s.passed)
                    && symbol.is_none_or(|y| s.symbol == y)
            })
            .cloned()
            .collect();
        rows.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.key.cmp(&b.key)));
        rows.truncate(limit.max(0) as usize);
        Ok(rows)
    }

    async fn get_strategy(&self, user: Uuid, key_or_id: &str) -> Result<Option<StrategyRow>> {
        let g = self.inner.lock();
        let Some(d) = g.users.get(&user) else {
            return Ok(None);
        };
        Ok(d.strategies
            .values()
            .filter(|s| s.key == key_or_id || s.id == key_or_id)
            .max_by(|a, b| a.score.total_cmp(&b.score))
            .cloned())
    }

    async fn counts(&self, user: Uuid) -> Result<(i64, i64)> {
        let g = self.inner.lock();
        let Some(d) = g.users.get(&user) else {
            return Ok((0, 0));
        };
        Ok((
            d.strategies.len() as i64,
            d.strategies.values().filter(|s| s.passed).count() as i64,
        ))
    }

    async fn save_portfolio(&self, user: Uuid, run_id: i64, payload: &Value) -> Result<()> {
        let id = payload["id"]
            .as_str()
            .ok_or_else(|| anyhow!("portfolio payload has no id"))?;
        let mut g = self.inner.lock();
        let list = &mut g.users.entry(user).or_default().portfolios;
        match list.iter().find(|(i, _, _)| i == id) {
            Some((_, _, old)) if old == payload => Ok(()),
            Some(_) => bail!("A frozen portfolio cannot be changed"),
            None => {
                list.push((id.to_string(), run_id, payload.clone()));
                Ok(())
            }
        }
    }

    async fn get_portfolio(&self, user: Uuid, id: &str) -> Result<Option<Value>> {
        Ok(self.inner.lock().users.get(&user).and_then(|d| {
            d.portfolios
                .iter()
                .find(|(i, _, _)| i == id)
                .map(|(_, _, p)| p.clone())
        }))
    }

    async fn list_portfolios(&self, user: Uuid, limit: i64) -> Result<Vec<Value>> {
        let g = self.inner.lock();
        let Some(d) = g.users.get(&user) else {
            return Ok(vec![]);
        };
        Ok(d.portfolios
            .iter()
            .rev()
            .take(limit.max(0) as usize)
            .map(|(_, _, p)| p.clone())
            .collect())
    }

    async fn portfolio_run_status(&self, user: Uuid, id: &str) -> Result<Option<String>> {
        let g = self.inner.lock();
        let Some(d) = g.users.get(&user) else {
            return Ok(None);
        };
        let Some((_, run_id, _)) = d.portfolios.iter().find(|(i, _, _)| i == id) else {
            return Ok(None);
        };
        Ok(d.runs
            .iter()
            .find(|r| r.id == *run_id)
            .map(|r| r.status.clone()))
    }

    async fn latest_portfolio(&self, user: Uuid, run_id: Option<i64>) -> Result<Option<Value>> {
        let g = self.inner.lock();
        let Some(d) = g.users.get(&user) else {
            return Ok(None);
        };
        let ok_run = |id: i64| d.runs.iter().any(|r| r.id == id && r.status == "ok");
        Ok(d.portfolios
            .iter()
            .rev()
            .find(|(_, r, _)| run_id.is_none_or(|w| w == *r) && ok_run(*r))
            .map(|(_, _, p)| p.clone()))
    }

    async fn consumed_holdout_end(&self, user: Uuid) -> Result<Option<i64>> {
        let g = self.inner.lock();
        Ok(g.users.get(&user).and_then(|d| {
            d.portfolios
                .iter()
                .filter_map(|(_, _, p)| consumed_end_of(p))
                .max()
        }))
    }
}
