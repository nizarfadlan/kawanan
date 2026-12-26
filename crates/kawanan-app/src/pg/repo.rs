use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use chrono::Utc;
use serde_json::Value;
use uuid::Uuid;

use super::PgRepo;
use crate::repo::{Repo, RunRecord, RunSummary, StrategyRow};

const RUN_COLS: &str = "id, hunt_id, started_at, finished_at, provider, model, source, symbols, tested, winners, status, coalesce(usage, 'null'::jsonb) AS usage, report_md";
const STRATEGY_COLS: &str = "key, id, symbol, run_id, name, agent, generation, kind, spec, result, equity, passed, score, sharpe_oos, dsr, first_seen, updated_at, times_validated";

#[async_trait]
impl Repo for PgRepo {
    async fn start_run(
        &self,
        user: Uuid,
        hunt_id: Option<Uuid>,
        provider: &str,
        model: &str,
        source: &str,
        symbols: &[String],
    ) -> Result<i64> {
        Ok(sqlx::query_scalar(
            "INSERT INTO runs (user_id, hunt_id, provider, model, source, symbols, status) VALUES ($1,$2,$3,$4,$5,$6,'running') RETURNING id",
        )
        .bind(user)
        .bind(hunt_id)
        .bind(provider)
        .bind(model)
        .bind(source)
        .bind(symbols)
        .fetch_one(&self.pool)
        .await?)
    }

    async fn finish_run(&self, user: Uuid, run_id: i64, s: &RunSummary<'_>) -> Result<()> {
        let n = sqlx::query("UPDATE runs SET finished_at = now(), tested = $3, winners = $4, status = $5, usage = $6, report_md = $7 WHERE user_id = $1 AND id = $2")
            .bind(user)
            .bind(run_id)
            .bind(s.tested)
            .bind(s.winners)
            .bind(s.status)
            .bind(s.usage)
            .bind(s.report_md)
            .execute(&self.pool)
            .await?
            .rows_affected();
        if n == 0 {
            bail!("run {run_id} not found");
        }
        Ok(())
    }

    async fn runs(&self, user: Uuid, hunt_id: Option<Uuid>, limit: i64) -> Result<Vec<RunRecord>> {
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {RUN_COLS} FROM runs WHERE user_id = $1 AND ($2::uuid IS NULL OR hunt_id = $2) ORDER BY id DESC LIMIT $3")))
            .bind(user)
            .bind(hunt_id)
            .bind(limit.max(0))
            .fetch_all(&self.pool)
            .await?)
    }

    async fn get_run(&self, user: Uuid, run_id: i64) -> Result<Option<RunRecord>> {
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {RUN_COLS} FROM runs WHERE user_id = $1 AND id = $2"
        )))
        .bind(user)
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    async fn upsert_strategy(
        &self,
        user: Uuid,
        run_id: i64,
        result: &Value,
        equity: &[f64],
    ) -> Result<()> {
        let r = StrategyRow::from_result(run_id, result, equity, Utc::now())?;
        sqlx::query(
            "INSERT INTO strategies (user_id, key, id, symbol, run_id, name, agent, generation, kind, spec, result, equity, passed, score, sharpe_oos, dsr, first_seen, updated_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$17)
             ON CONFLICT (user_id, key) DO UPDATE SET
               run_id = EXCLUDED.run_id, name = EXCLUDED.name, agent = EXCLUDED.agent, generation = EXCLUDED.generation,
               kind = EXCLUDED.kind, spec = EXCLUDED.spec, result = EXCLUDED.result, equity = EXCLUDED.equity,
               passed = EXCLUDED.passed, score = EXCLUDED.score, sharpe_oos = EXCLUDED.sharpe_oos, dsr = EXCLUDED.dsr,
               updated_at = EXCLUDED.updated_at, times_validated = strategies.times_validated + 1",
        )
        .bind(user)
        .bind(&r.key)
        .bind(&r.id)
        .bind(&r.symbol)
        .bind(run_id)
        .bind(&r.name)
        .bind(&r.agent)
        .bind(r.generation)
        .bind(&r.kind)
        .bind(&r.spec)
        .bind(&r.result)
        .bind(&r.equity)
        .bind(r.passed)
        .bind(r.score)
        .bind(r.sharpe_oos)
        .bind(r.dsr)
        .bind(r.first_seen)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn leaderboard(
        &self,
        user: Uuid,
        limit: i64,
        symbol: Option<&str>,
        winners_only: bool,
    ) -> Result<Vec<StrategyRow>> {
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {STRATEGY_COLS} FROM strategies WHERE user_id = $1 AND kind = 'single' AND (NOT $2 OR passed) AND ($3::text IS NULL OR symbol = $3)
             ORDER BY score DESC, key LIMIT $4"
        )))
        .bind(user)
        .bind(winners_only)
        .bind(symbol)
        .bind(limit.max(0))
        .fetch_all(&self.pool)
        .await?)
    }

    async fn get_strategy(&self, user: Uuid, key_or_id: &str) -> Result<Option<StrategyRow>> {
        Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {STRATEGY_COLS} FROM strategies WHERE user_id = $1 AND (key = $2 OR id = $2) ORDER BY score DESC LIMIT 1")))
            .bind(user)
            .bind(key_or_id)
            .fetch_optional(&self.pool)
            .await?)
    }

    async fn counts(&self, user: Uuid) -> Result<(i64, i64)> {
        Ok(sqlx::query_as(
            "SELECT count(*), count(*) FILTER (WHERE passed) FROM strategies WHERE user_id = $1",
        )
        .bind(user)
        .fetch_one(&self.pool)
        .await?)
    }

    async fn save_portfolio(&self, user: Uuid, run_id: i64, payload: &Value) -> Result<()> {
        let id = payload["id"]
            .as_str()
            .ok_or_else(|| anyhow!("portfolio payload has no id"))?;
        let inserted = sqlx::query("INSERT INTO portfolios (user_id, id, run_id, payload) VALUES ($1,$2,$3,$4) ON CONFLICT (user_id, id) DO NOTHING")
            .bind(user)
            .bind(id)
            .bind(run_id)
            .bind(payload)
            .execute(&self.pool)
            .await?
            .rows_affected();
        if inserted == 0 && self.get_portfolio(user, id).await?.as_ref() != Some(payload) {
            bail!("A frozen portfolio cannot be changed");
        }
        Ok(())
    }

    async fn get_portfolio(&self, user: Uuid, id: &str) -> Result<Option<Value>> {
        Ok(
            sqlx::query_scalar("SELECT payload FROM portfolios WHERE user_id = $1 AND id = $2")
                .bind(user)
                .bind(id)
                .fetch_optional(&self.pool)
                .await?,
        )
    }

    async fn list_portfolios(&self, user: Uuid, limit: i64) -> Result<Vec<Value>> {
        Ok(sqlx::query_scalar(
            "SELECT payload FROM portfolios WHERE user_id = $1 ORDER BY seq DESC LIMIT $2",
        )
        .bind(user)
        .bind(limit.max(0))
        .fetch_all(&self.pool)
        .await?)
    }

    async fn portfolio_run_status(&self, user: Uuid, id: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar("SELECT r.status FROM portfolios p JOIN runs r ON r.id = p.run_id WHERE p.user_id = $1 AND p.id = $2").bind(user).bind(id).fetch_optional(&self.pool).await?)
    }

    async fn latest_portfolio(&self, user: Uuid, run_id: Option<i64>) -> Result<Option<Value>> {
        Ok(sqlx::query_scalar(
            "SELECT p.payload FROM portfolios p JOIN runs r ON r.id = p.run_id
             WHERE p.user_id = $1 AND r.status = 'ok' AND ($2::bigint IS NULL OR p.run_id = $2) ORDER BY p.seq DESC LIMIT 1",
        )
        .bind(user)
        .bind(run_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    async fn consumed_holdout_end(&self, user: Uuid) -> Result<Option<i64>> {
        // Integer JSON numbers only, as `consumed_end_of` does.
        Ok(sqlx::query_scalar(
            "SELECT max((payload #>> '{validation,final_holdout,consumed_end}')::bigint) FROM portfolios
             WHERE user_id = $1 AND jsonb_typeof(payload #> '{validation,final_holdout,consumed_end}') = 'number'
               AND (payload #>> '{validation,final_holdout,consumed_end}') ~ '^-?[0-9]{1,18}$'",
        )
        .bind(user)
        .fetch_one(&self.pool)
        .await?)
    }
}
