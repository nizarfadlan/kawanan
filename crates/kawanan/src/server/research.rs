//! Read-side research routes: runs, strategies, portfolios, research brief, ad-hoc backtest.
use axum::Json;
use axum::extract::State;
use chrono::{DateTime, Utc};
use kawanan_app::config::{DataConfig, DataSource};
use kawanan_app::repo::{Repo, RunRecord, StrategyRow};
use kawanan_core::backtest::{apply_gate, evaluate_many};
use kawanan_core::dsl::Strategy;
use kawanan_core::research::analyst::analyze;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::auth::AuthUser;
use super::error::{ApiError, ApiJson, ApiPath, ApiQuery, ApiResult, ErrorBody};
use super::services::{PlanReplay, plan_market};
use super::state::S;

#[derive(Serialize, ToSchema)]
pub struct RunOut {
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
    #[schema(value_type = Object)]
    pub usage: Value,
    /// Only on `GET /runs/{id}`.
    pub report_md: Option<String>,
}

impl RunOut {
    fn of(r: RunRecord, with_report: bool) -> Self {
        Self {
            id: r.id,
            hunt_id: r.hunt_id,
            started_at: r.started_at,
            finished_at: r.finished_at,
            provider: r.provider,
            model: r.model,
            source: r.source,
            symbols: r.symbols,
            tested: r.tested,
            winners: r.winners,
            status: r.status,
            usage: r.usage,
            report_md: if with_report { r.report_md } else { None },
        }
    }
}

#[derive(Deserialize)]
struct RunsQuery {
    hunt_id: Option<Uuid>,
    limit: Option<i64>,
}

#[utoipa::path(get, path = "/runs", tag = "runs", params(("hunt_id" = Option<Uuid>, Query), ("limit" = Option<i64>, Query)), responses((status = 200, body = Vec<RunOut>)))]
async fn list_runs(
    State(st): State<S>,
    u: AuthUser,
    ApiQuery(q): ApiQuery<RunsQuery>,
) -> ApiResult<Json<Vec<RunOut>>> {
    let rows = st
        .repo
        .runs(u.id, q.hunt_id, q.limit.unwrap_or(50).clamp(1, 500))
        .await?;
    Ok(Json(
        rows.into_iter().map(|r| RunOut::of(r, false)).collect(),
    ))
}

#[utoipa::path(get, path = "/runs/{id}", tag = "runs", params(("id" = i64, Path)), responses((status = 200, body = RunOut), (status = 404, body = ErrorBody)))]
async fn get_run(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<i64>,
) -> ApiResult<Json<RunOut>> {
    Ok(Json(RunOut::of(
        st.repo
            .get_run(u.id, id)
            .await?
            .ok_or_else(|| ApiError::not_found("run"))?,
        true,
    )))
}

#[derive(Serialize, ToSchema)]
pub struct StrategyOut {
    pub key: String,
    pub id: String,
    pub symbol: String,
    pub run_id: i64,
    pub name: String,
    pub agent: String,
    pub generation: i32,
    pub kind: String,
    #[schema(value_type = Object)]
    pub spec: Value,
    /// `Evaluation` document (metrics, walk-forward, stress, CPCV, DSR, gate reasons); absent in lists.
    #[schema(value_type = Option<Object>)]
    pub result: Option<Value>,
    #[schema(value_type = Option<Vec<f64>>)]
    pub equity: Option<Value>,
    pub passed: bool,
    pub score: f64,
    pub sharpe_oos: f64,
    pub dsr: f64,
    pub first_seen: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub times_validated: i32,
}

impl StrategyOut {
    fn of(s: StrategyRow, detail: bool) -> Self {
        Self {
            key: s.key,
            id: s.id,
            symbol: s.symbol,
            run_id: s.run_id,
            name: s.name,
            agent: s.agent,
            generation: s.generation,
            kind: s.kind,
            spec: s.spec,
            result: detail.then_some(s.result),
            equity: detail.then_some(s.equity),
            passed: s.passed,
            score: s.score,
            sharpe_oos: s.sharpe_oos,
            dsr: s.dsr,
            first_seen: s.first_seen,
            updated_at: s.updated_at,
            times_validated: s.times_validated,
        }
    }
}

#[derive(Deserialize)]
struct StrategiesQuery {
    symbol: Option<String>,
    passed: Option<bool>,
    top: Option<i64>,
}

#[utoipa::path(get, path = "/strategies", tag = "strategies",
    params(("symbol" = Option<String>, Query), ("passed" = Option<bool>, Query, description = "true: only winners"), ("top" = Option<i64>, Query)),
    responses((status = 200, body = Vec<StrategyOut>)))]
async fn list_strategies(
    State(st): State<S>,
    u: AuthUser,
    ApiQuery(q): ApiQuery<StrategiesQuery>,
) -> ApiResult<Json<Vec<StrategyOut>>> {
    let rows = st
        .repo
        .leaderboard(
            u.id,
            q.top.unwrap_or(50).clamp(1, 500),
            q.symbol.as_deref(),
            q.passed == Some(true),
        )
        .await?;
    Ok(Json(
        rows.into_iter()
            .map(|s| StrategyOut::of(s, false))
            .collect(),
    ))
}

#[utoipa::path(get, path = "/strategies/{key}", tag = "strategies", params(("key" = String, Path)), responses((status = 200, body = StrategyOut), (status = 404, body = ErrorBody)))]
async fn get_strategy(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(key): ApiPath<String>,
) -> ApiResult<Json<StrategyOut>> {
    Ok(Json(StrategyOut::of(
        st.repo
            .get_strategy(u.id, &key)
            .await?
            .ok_or_else(|| ApiError::not_found("strategy"))?,
        true,
    )))
}

#[utoipa::path(get, path = "/portfolios", tag = "portfolios", responses((status = 200, body = Vec<serde_json::Value>)))]
async fn list_portfolios(State(st): State<S>, u: AuthUser) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(st.repo.list_portfolios(u.id, 100).await?))
}

#[utoipa::path(get, path = "/portfolios/latest", tag = "portfolios", responses((status = 200, body = serde_json::Value), (status = 404, body = ErrorBody)))]
async fn latest_portfolio(State(st): State<S>, u: AuthUser) -> ApiResult<Json<Value>> {
    Ok(Json(
        st.repo
            .latest_portfolio(u.id, None)
            .await?
            .ok_or_else(|| ApiError::not_found("portfolio"))?,
    ))
}

#[utoipa::path(get, path = "/portfolios/{id}", tag = "portfolios", params(("id" = String, Path)), responses((status = 200, body = serde_json::Value), (status = 404, body = ErrorBody)))]
async fn get_portfolio(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        st.repo
            .get_portfolio(u.id, &id)
            .await?
            .ok_or_else(|| ApiError::not_found("portfolio"))?,
    ))
}

/// What the stored portfolio would hold now: its frozen plan replayed on the latest completed bars.
#[utoipa::path(get, path = "/portfolios/{id}/signals", tag = "portfolios", params(("id" = String, Path)),
    responses((status = 200, body = serde_json::Value), (status = 404, body = ErrorBody), (status = 502, body = ErrorBody)))]
async fn portfolio_signals(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<String>,
) -> ApiResult<Json<Value>> {
    let payload = st
        .repo
        .get_portfolio(u.id, &id)
        .await?
        .ok_or_else(|| ApiError::not_found("portfolio"))?;
    let replay = PlanReplay {
        svc: st.services(),
        user: u.id,
        offline: true,
    };
    match replay.signals(&id, plan_market(&payload)).await {
        Ok(Some(v)) => Ok(Json(v)),
        Ok(None) => Err(ApiError::not_found("portfolio")),
        Err(e) => {
            tracing::warn!("signals failed: {e:#}");
            Err(ApiError::new(
                axum::http::StatusCode::BAD_GATEWAY,
                format!("signals unavailable: {e}"),
            ))
        }
    }
}

fn data_cfg(st: &S, source: &str, symbol: &str, interval: Option<&str>) -> ApiResult<DataConfig> {
    let source: DataSource = serde_json::from_value(Value::String(source.to_ascii_lowercase()))
        .map_err(|_| {
            ApiError::bad_request(
                "source must be one of synthetic, binance, ajaib, yahoo, stockbit",
            )
        })?;
    if source == DataSource::Csv {
        return Err(ApiError::bad_request(
            "csv sources are not available over the API",
        ));
    }
    let defaults = &st.svc.settings.data;
    Ok(DataConfig {
        source,
        symbols: vec![symbol.to_string()],
        interval: interval.unwrap_or("1d").to_string(),
        start: defaults.start.clone(),
        market: None,
        ..DataConfig::default()
    })
}

#[derive(Deserialize)]
struct IntervalQuery {
    interval: Option<String>,
}

#[utoipa::path(get, path = "/research/{source}/{symbol}", tag = "research",
    params(("source" = String, Path), ("symbol" = String, Path), ("interval" = Option<String>, Query)),
    responses((status = 200, body = serde_json::Value), (status = 400, body = ErrorBody)))]
async fn research(
    State(st): State<S>,
    u: AuthUser,
    ApiPath((source, symbol)): ApiPath<(String, String)>,
    ApiQuery(q): ApiQuery<IntervalQuery>,
) -> ApiResult<Json<Value>> {
    let cfg = data_cfg(&st, &source, &symbol, q.interval.as_deref())?;
    let bars = st
        .svc
        .load_bars(u.id, &cfg, &symbol)
        .await
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    Ok(Json(analyze(&bars, cfg.periods_per_year())))
}

#[derive(Deserialize, ToSchema)]
pub struct BacktestIn {
    /// Strategy DSL documents.
    #[schema(value_type = Vec<Object>)]
    pub strategies: Vec<Value>,
    /// Defaults to the server's first configured symbol.
    pub symbol: Option<String>,
    pub source: String,
    pub interval: Option<String>,
}

const MAX_BACKTEST: usize = 200;

#[utoipa::path(post, path = "/backtest", tag = "research", request_body = BacktestIn,
    responses((status = 200, body = Vec<serde_json::Value>), (status = 400, body = ErrorBody)))]
async fn backtest(
    State(st): State<S>,
    u: AuthUser,
    ApiJson(b): ApiJson<BacktestIn>,
) -> ApiResult<Json<Vec<Value>>> {
    if b.strategies.is_empty() || b.strategies.len() > MAX_BACKTEST {
        return Err(ApiError::bad_request(format!(
            "send between 1 and {MAX_BACKTEST} strategies"
        )));
    }
    let symbol = b
        .symbol
        .or_else(|| st.svc.settings.data.symbols.first().cloned())
        .ok_or_else(|| ApiError::bad_request("symbol is required"))?;
    let strategies: Vec<Strategy> = b
        .strategies
        .iter()
        .enumerate()
        .map(|(i, v)| {
            Strategy::from_value(v).map_err(|e| ApiError::bad_request(format!("strategy {i}: {e}")))
        })
        .collect::<ApiResult<_>>()?;
    let cfg = data_cfg(&st, &b.source, &symbol, b.interval.as_deref())?;
    let bars = st
        .svc
        .load_bars(u.id, &cfg, &symbol)
        .await
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    let svc = st.services();
    let ppy = cfg.periods_per_year();
    let out = tokio::task::spawn_blocking(move || {
        let mut evals = evaluate_many(
            &bars,
            &strategies,
            &svc.settings.backtest,
            ppy,
            svc.settings.runtime.workers,
            None,
        );
        apply_gate(&mut evals, &svc.settings.gate, None);
        evals.iter().map(|e| e.to_dict()).collect::<Vec<Value>>()
    })
    .await
    .map_err(anyhow::Error::from)?;
    Ok(Json(out))
}

pub fn router() -> OpenApiRouter<S> {
    OpenApiRouter::new()
        .routes(routes!(list_runs))
        .routes(routes!(get_run))
        .routes(routes!(list_strategies))
        .routes(routes!(get_strategy))
        .routes(routes!(list_portfolios))
        .routes(routes!(latest_portfolio))
        .routes(routes!(get_portfolio))
        .routes(routes!(portfolio_signals))
        .routes(routes!(research))
        .routes(routes!(backtest))
}
