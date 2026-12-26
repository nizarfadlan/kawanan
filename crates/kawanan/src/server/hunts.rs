//! Hunts: CRUD, manual runs, the in-process scheduler and the pipeline wiring.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use kawanan_app::agents::news::{NewsHit, NewsSearch};
use kawanan_app::config::Settings;
use kawanan_app::db::{self, hunts::Hunt};
use kawanan_app::llm::{KeyLookup, get_provider};
use kawanan_app::pipeline::{DataLoader, Pipeline};
use kawanan_app::repo::Repo;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::auth::AuthUser;
use super::error::{ApiError, ApiJson, ApiPath, ApiResult, ErrorBody};
use super::state::S;

#[derive(Deserialize, ToSchema)]
pub struct HuntIn {
    pub name: String,
    /// Full `Settings` document (missing sections use defaults).
    #[schema(value_type = Object)]
    pub config: Value,
    pub schedule_minutes: Option<i32>,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Serialize, ToSchema)]
pub struct HuntOut {
    pub id: Uuid,
    pub name: String,
    #[schema(value_type = Object)]
    pub config: Value,
    pub schedule_minutes: Option<i32>,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl From<Hunt> for HuntOut {
    fn from(h: Hunt) -> Self {
        Self {
            id: h.id,
            name: h.name,
            config: h.config,
            schedule_minutes: h.schedule_minutes,
            enabled: h.enabled,
            created_at: h.created_at,
            updated_at: h.updated_at,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct RunStartedOut {
    pub status: String,
}

/// Validates the body and returns `(name, normalized config)`.
fn check(b: &HuntIn) -> ApiResult<(String, Value)> {
    let name = b.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    if b.schedule_minutes.is_some_and(|m| m < 1) {
        return Err(ApiError::bad_request("schedule_minutes must be at least 1"));
    }
    if b.enabled && b.schedule_minutes.is_none() {
        return Err(ApiError::bad_request(
            "an enabled hunt needs schedule_minutes",
        ));
    }
    let settings = Settings::from_value(b.config.clone())
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    Ok((
        name.to_string(),
        serde_json::to_value(&settings).map_err(anyhow::Error::from)?,
    ))
}

#[utoipa::path(get, path = "/hunts", tag = "hunts", responses((status = 200, body = Vec<HuntOut>)))]
async fn list_hunts(State(st): State<S>, u: AuthUser) -> ApiResult<Json<Vec<HuntOut>>> {
    Ok(Json(
        db::hunts::list(&st.pool, u.id)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

#[utoipa::path(post, path = "/hunts", tag = "hunts", request_body = HuntIn, responses((status = 201, body = HuntOut), (status = 400, body = ErrorBody)))]
async fn create_hunt(
    State(st): State<S>,
    u: AuthUser,
    ApiJson(b): ApiJson<HuntIn>,
) -> ApiResult<(StatusCode, Json<HuntOut>)> {
    let (name, config) = check(&b)?;
    let h = db::hunts::create(
        &st.pool,
        u.id,
        &name,
        &config,
        b.schedule_minutes,
        b.enabled,
    )
    .await?;
    restart(&st, &h);
    Ok((StatusCode::CREATED, Json(h.into())))
}

#[utoipa::path(get, path = "/hunts/{id}", tag = "hunts", params(("id" = Uuid, Path)), responses((status = 200, body = HuntOut), (status = 404, body = ErrorBody)))]
async fn get_hunt(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Json<HuntOut>> {
    Ok(Json(
        db::hunts::get(&st.pool, u.id, id)
            .await?
            .ok_or_else(|| ApiError::not_found("hunt"))?
            .into(),
    ))
}

#[utoipa::path(put, path = "/hunts/{id}", tag = "hunts", params(("id" = Uuid, Path)), request_body = HuntIn,
    responses((status = 200, body = HuntOut), (status = 400, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn update_hunt(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(b): ApiJson<HuntIn>,
) -> ApiResult<Json<HuntOut>> {
    let (name, config) = check(&b)?;
    let h = db::hunts::update(
        &st.pool,
        u.id,
        id,
        &name,
        &config,
        b.schedule_minutes,
        b.enabled,
    )
    .await?
    .ok_or_else(|| ApiError::not_found("hunt"))?;
    restart(&st, &h);
    Ok(Json(h.into()))
}

#[utoipa::path(delete, path = "/hunts/{id}", tag = "hunts", params(("id" = Uuid, Path)), responses((status = 204), (status = 404, body = ErrorBody)))]
async fn delete_hunt(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    if !db::hunts::delete(&st.pool, u.id, id).await? {
        return Err(ApiError::not_found("hunt"));
    }
    stop(&st, id);
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post, path = "/hunts/{id}/run", tag = "hunts", params(("id" = Uuid, Path)),
    responses((status = 202, body = RunStartedOut), (status = 400, body = ErrorBody), (status = 404, body = ErrorBody), (status = 409, body = ErrorBody)))]
async fn run_hunt_now(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<(StatusCode, Json<RunStartedOut>)> {
    let hunt = db::hunts::get(&st.pool, u.id, id)
        .await?
        .ok_or_else(|| ApiError::not_found("hunt"))?;
    let guard = kawanan_app::pg::try_hunt_lock(&st.pool, id)
        .await?
        .ok_or_else(|| ApiError::conflict("this hunt is already running"))?;
    let pipeline = prepare(&st, &hunt)
        .await
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    tokio::spawn(async move {
        if let Err(e) = pipeline.run_cycle().await {
            tracing::warn!(hunt = %id, "hunt run failed: {e:#}");
        }
        drop(guard);
    });
    Ok((
        StatusCode::ACCEPTED,
        Json(RunStartedOut {
            status: "started".into(),
        }),
    ))
}

pub fn router() -> OpenApiRouter<S> {
    OpenApiRouter::new()
        .routes(routes!(list_hunts, create_hunt))
        .routes(routes!(get_hunt, update_hunt, delete_hunt))
        .routes(routes!(run_hunt_now))
}

struct PgNewsSearch(sqlx::PgPool);

#[async_trait::async_trait]
impl NewsSearch for PgNewsSearch {
    async fn search(
        &self,
        query: &str,
        symbols: &[String],
        since: Option<DateTime<Utc>>,
        until: Option<DateTime<Utc>>,
        limit: i64,
    ) -> anyhow::Result<Vec<NewsHit>> {
        let items =
            kawanan_app::news::search_news(&self.0, query, symbols, since, until, limit).await?;
        Ok(items
            .into_iter()
            .map(|i| NewsHit {
                id: i.id.unwrap_or_default(),
                source: i.source,
                title: i.title,
                summary: i.summary.unwrap_or_default(),
                symbols: i.symbols,
                published_at: i.published_at,
            })
            .collect())
    }
}

/// Builds the pipeline for one run of `hunt`: the user's keys, proxy, data sources and the event channel.
pub async fn prepare(st: &S, hunt: &Hunt) -> anyhow::Result<Pipeline> {
    let svc = st.services();
    let user = hunt.user_id;
    let mut settings = Settings::from_value(hunt.config.clone())?;
    settings.net.proxy = svc.proxy(user, settings.net.proxy.as_deref()).await?;
    let mut keys: HashMap<String, String> = HashMap::new();
    for s in db::secrets::list(&st.pool, user).await? {
        if let Some(env) = s.name.strip_prefix("llm.")
            && let Some(v) = db::secrets::get(&st.pool, &st.secrets, user, &s.name).await?
        {
            keys.insert(env.to_string(), v);
        }
    }
    let allow_env = st.cfg.allow_env_keys;
    let lookup: KeyLookup = Arc::new(move |name| {
        keys.get(name).cloned().or_else(|| {
            if allow_env {
                std::env::var(name).ok().filter(|v| !v.is_empty())
            } else {
                None
            }
        })
    });
    let provider = get_provider(
        &settings.llm,
        settings.swarm.seed,
        lookup,
        settings.net.proxy.as_deref(),
    )
    .map_err(|e| anyhow::anyhow!("{e}"))?;
    let env = Arc::new(svc.data_env(user, &settings.net).await?);
    let loader = Arc::new(DataLoader {
        env,
        settings: settings.clone(),
        cache: st.repo.clone(),
    });
    let reports = PathBuf::from(&settings.runtime.reports_dir).join(user.to_string());
    let news_on = settings.news.enabled;
    let mut p = Pipeline::new(
        settings,
        provider,
        st.repo.clone() as Arc<dyn Repo>,
        user,
        loader,
    )
    .with_events(st.events.clone(), Some(hunt.id));
    p.reports_dir = Some(reports);
    if news_on {
        p = p.with_news(Arc::new(PgNewsSearch(st.pool.clone())));
    }
    Ok(p)
}

pub fn stop(st: &S, id: Uuid) {
    if let Some(h) = st.schedules.lock().remove(&id) {
        h.abort();
    }
}

/// (Re)starts the scheduler task of `hunt`; a disabled or unscheduled hunt just stops.
pub fn restart(st: &S, hunt: &Hunt) {
    stop(st, hunt.id);
    let (true, Some(minutes)) = (hunt.enabled, hunt.schedule_minutes) else {
        return;
    };
    let (st2, hunt_id) = (st.clone(), hunt.id);
    let hunt = hunt.clone();
    let handle = tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(minutes.max(1) as u64 * 60));
        tick.tick().await; // the first tick is immediate; the first run is one interval after (re)start
        loop {
            tick.tick().await;
            let guard = match kawanan_app::pg::try_hunt_lock(&st2.pool, hunt.id).await {
                Ok(Some(g)) => g,
                Ok(None) => continue,
                Err(e) => {
                    tracing::warn!(hunt = %hunt.id, "scheduler lock failed: {e:#}");
                    continue;
                }
            };
            match prepare(&st2, &hunt).await {
                // detached so editing the hunt (which aborts this loop) never kills a run mid-flight
                Ok(p) => {
                    let _ = tokio::spawn(async move {
                        if let Err(e) = p.run_cycle().await {
                            tracing::warn!("scheduled hunt failed: {e:#}");
                        }
                        drop(guard);
                    })
                    .await;
                }
                Err(e) => tracing::warn!(hunt = %hunt.id, "scheduled hunt not started: {e:#}"),
            }
        }
    });
    st.schedules.lock().insert(hunt_id, handle.abort_handle());
}

/// Starts every enabled, scheduled hunt (server startup).
pub async fn start_all(st: &S) -> anyhow::Result<()> {
    for h in db::hunts::list_scheduled(&st.pool).await? {
        restart(st, &h);
    }
    Ok(())
}
