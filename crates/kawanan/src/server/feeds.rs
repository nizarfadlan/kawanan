//! News, calendar, Stockbit session, SSE events and health.
use std::convert::Infallible;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::response::sse::{Event, KeepAlive, Sse};
use chrono::{DateTime, Utc};
use futures::Stream;
use kawanan_app::calendar::{CalendarEvent, CalendarFilter, list_events};
use kawanan_app::events::HuntEvent;
use kawanan_app::news::{NewsFilter, NewsItem, list_news};
use serde::{Deserialize, Serialize};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::auth::AuthUser;
use super::error::{ApiError, ApiJson, ApiQuery, ApiResult, ErrorBody};
use super::state::S;

#[derive(Serialize, ToSchema)]
pub struct Health {
    pub status: String,
}

#[utoipa::path(get, path = "/health", tag = "system", responses((status = 200, body = Health)))]
async fn health() -> Json<Health> {
    Json(Health {
        status: "ok".into(),
    })
}

#[derive(Deserialize)]
struct NewsQuery {
    market: Option<String>,
    symbol: Option<String>,
    q: Option<String>,
    since: Option<DateTime<Utc>>,
    limit: Option<i64>,
}

#[utoipa::path(get, path = "/news", tag = "news",
    params(("market" = Option<String>, Query), ("symbol" = Option<String>, Query), ("q" = Option<String>, Query), ("since" = Option<DateTime<Utc>>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = Vec<NewsItem>)))]
async fn news(
    State(st): State<S>,
    _u: AuthUser,
    ApiQuery(q): ApiQuery<NewsQuery>,
) -> ApiResult<Json<Vec<NewsItem>>> {
    let f = NewsFilter {
        market: q.market,
        symbol: q.symbol,
        q: q.q,
        since: q.since,
        limit: q.limit,
    };
    Ok(Json(list_news(&st.pool, &f).await?))
}

#[derive(Deserialize)]
struct CalendarQuery {
    kind: Option<String>,
    region: Option<String>,
    symbol: Option<String>,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    impact: Option<String>,
}

#[utoipa::path(get, path = "/calendar", tag = "calendar",
    params(("kind" = Option<String>, Query), ("region" = Option<String>, Query), ("symbol" = Option<String>, Query), ("from" = Option<DateTime<Utc>>, Query), ("to" = Option<DateTime<Utc>>, Query), ("impact" = Option<String>, Query)),
    responses((status = 200, body = Vec<CalendarEvent>)))]
async fn calendar(
    State(st): State<S>,
    _u: AuthUser,
    ApiQuery(q): ApiQuery<CalendarQuery>,
) -> ApiResult<Json<Vec<CalendarEvent>>> {
    let f = CalendarFilter {
        kind: q.kind,
        region: q.region,
        symbol: q.symbol,
        from: q.from,
        to: q.to,
        impact: q.impact,
        limit: None,
    };
    Ok(Json(list_events(&st.pool, &f).await?))
}

/// The caller's hunt events as `event: hunt` frames (data is the `HuntEvent` plus a `hunt_id` field).
#[utoipa::path(get, path = "/events", tag = "events", responses((status = 200, description = "text/event-stream of HuntEvent", content_type = "text/event-stream", body = HuntEvent)))]
async fn events(
    State(st): State<S>,
    u: AuthUser,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = BroadcastStream::new(st.events.subscribe()).filter_map(move |r| {
        let ev = r.ok().filter(|e| e.user_id == u.id)?;
        let mut data = serde_json::to_value(&ev.event).ok()?;
        data["hunt_id"] = serde_json::json!(ev.hunt_id);
        Some(Ok(Event::default().event("hunt").json_data(data).ok()?))
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

// ---- Stockbit session ----

#[derive(Deserialize, ToSchema)]
pub struct StockbitPaste {
    /// A cURL command, Cookie header, refresh token or `credentialStorage` value from a signed-in stockbit.com tab.
    pub paste: String,
}

#[derive(Serialize, ToSchema)]
pub struct StockbitStatus {
    pub logged_in: bool,
    pub renewable: bool,
    pub expired: bool,
    pub reason: Option<String>,
    pub access_expires_in_secs: Option<i64>,
    pub refresh_expires_in_secs: Option<i64>,
}

fn status_of(s: &idx::providers::stockbit::auth::Status) -> StockbitStatus {
    StockbitStatus {
        logged_in: s.logged_in,
        renewable: s.renewable,
        expired: s.expired,
        reason: s.reason.clone(),
        access_expires_in_secs: s.access.expires_in_secs,
        refresh_expires_in_secs: s.refresh.expires_in_secs,
    }
}

#[utoipa::path(post, path = "/stockbit/session", tag = "stockbit", request_body = StockbitPaste,
    responses((status = 200, body = StockbitStatus), (status = 400, body = ErrorBody)))]
async fn stockbit_set(
    State(st): State<S>,
    u: AuthUser,
    ApiJson(b): ApiJson<StockbitPaste>,
) -> ApiResult<Json<StockbitStatus>> {
    let sb = st.svc.stockbit_any(u.id).await?;
    match sb.accept_session(&b.paste).await {
        Ok(a) => Ok(Json(status_of(&a.status))),
        Err(e) => Err(ApiError::bad_request(idx::IdxError::from(e).to_string())),
    }
}

#[utoipa::path(get, path = "/stockbit/session", tag = "stockbit", responses((status = 200, body = StockbitStatus)))]
async fn stockbit_get(State(st): State<S>, u: AuthUser) -> ApiResult<Json<StockbitStatus>> {
    let status = match st.svc.stockbit(u.id).await? {
        Some(sb) => status_of(&sb.store().status(Utc::now().timestamp())),
        None => StockbitStatus {
            logged_in: false,
            renewable: false,
            expired: false,
            reason: Some("no session stored".into()),
            access_expires_in_secs: None,
            refresh_expires_in_secs: None,
        },
    };
    Ok(Json(status))
}

#[utoipa::path(delete, path = "/stockbit/session", tag = "stockbit", responses((status = 204)))]
async fn stockbit_del(State(st): State<S>, u: AuthUser) -> ApiResult<axum::http::StatusCode> {
    if let Some(sb) = st.svc.stockbit(u.id).await? {
        sb.store().clear().map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    Ok(axum::http::StatusCode::NO_CONTENT)
}

pub fn router() -> OpenApiRouter<S> {
    OpenApiRouter::new()
        .routes(routes!(health))
        .routes(routes!(news))
        .routes(routes!(calendar))
        .routes(routes!(events))
        .routes(routes!(stockbit_set, stockbit_get, stockbit_del))
}
