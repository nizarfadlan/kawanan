//! Market data routes and the watchlist.
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use kawanan_app::config::{DataConfig, DataSource};
use kawanan_app::db;
use rust_decimal::prelude::ToPrimitive;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::auth::AuthUser;
use super::error::{ApiError, ApiJson, ApiQuery, ApiResult, ErrorBody};
use super::state::S;

const MAX_BARS: usize = 20_000;

#[derive(Deserialize)]
struct BarsQuery {
    source: String,
    symbol: String,
    interval: Option<String>,
    start: Option<String>,
    end: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct Candle {
    /// Unix milliseconds (UTC).
    pub ts: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

#[derive(Serialize, ToSchema)]
pub struct BarsOut {
    pub source: String,
    pub symbol: String,
    pub interval: String,
    pub bars: Vec<Candle>,
}

#[utoipa::path(get, path = "/markets/bars", tag = "markets",
    params(("source" = String, Query), ("symbol" = String, Query), ("interval" = Option<String>, Query), ("start" = Option<String>, Query), ("end" = Option<String>, Query)),
    responses((status = 200, body = BarsOut), (status = 400, body = ErrorBody)))]
async fn bars(
    State(st): State<S>,
    u: AuthUser,
    ApiQuery(q): ApiQuery<BarsQuery>,
) -> ApiResult<Json<BarsOut>> {
    let source: DataSource = serde_json::from_value(Value::String(q.source.to_ascii_lowercase()))
        .map_err(|_| {
        ApiError::bad_request("source must be one of synthetic, binance, ajaib, yahoo, stockbit")
    })?;
    if source == DataSource::Csv {
        return Err(ApiError::bad_request(
            "csv sources are not available over the API",
        ));
    }
    let interval = q.interval.unwrap_or_else(|| "1d".into());
    let cfg = DataConfig {
        source,
        symbols: vec![q.symbol.clone()],
        interval: interval.clone(),
        start: q.start.or_else(|| st.svc.settings.data.start.clone()),
        end: q.end,
        ..DataConfig::default()
    };
    let b = st
        .svc
        .load_bars(u.id, &cfg, &q.symbol)
        .await
        .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    let from = b.len().saturating_sub(MAX_BARS);
    let bars = (from..b.len())
        .map(|i| Candle {
            ts: b.ts[i],
            open: b.open[i],
            high: b.high[i],
            low: b.low[i],
            close: b.close[i],
            volume: b.volume[i],
        })
        .collect();
    Ok(Json(BarsOut {
        source: q.source,
        symbol: q.symbol,
        interval,
        bars,
    }))
}

#[derive(Deserialize)]
struct QuoteQuery {
    source: String,
    symbol: String,
}

#[derive(Serialize, ToSchema)]
pub struct QuoteOut {
    pub bid: f64,
    pub ask: f64,
    pub last: f64,
    pub ts: chrono::DateTime<chrono::Utc>,
}

#[utoipa::path(get, path = "/markets/quote", tag = "markets", params(("source" = String, Query), ("symbol" = String, Query)),
    responses((status = 200, body = QuoteOut), (status = 400, body = ErrorBody), (status = 502, body = ErrorBody)))]
async fn quote(
    State(st): State<S>,
    u: AuthUser,
    ApiQuery(q): ApiQuery<QuoteQuery>,
) -> ApiResult<Json<QuoteOut>> {
    let f = |d: rust_decimal::Decimal| d.to_f64().unwrap_or(f64::NAN);
    match st
        .svc
        .quote(u.id, &q.source.to_ascii_lowercase(), &q.symbol)
        .await
    {
        Ok(x) => Ok(Json(QuoteOut {
            bid: f(x.bid),
            ask: f(x.ask),
            last: f(x.last),
            ts: x.ts,
        })),
        Err(super::services::TradeError::Invalid(m)) => Err(ApiError::bad_request(m)),
        Err(super::services::TradeError::Other(e)) => {
            tracing::warn!("quote failed: {e:#}");
            Err(ApiError::new(StatusCode::BAD_GATEWAY, "quote unavailable"))
        }
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
pub struct WatchItemIO {
    pub source: String,
    pub symbol: String,
}

#[utoipa::path(get, path = "/watchlist", tag = "markets", responses((status = 200, body = Vec<WatchItemIO>)))]
async fn watchlist(State(st): State<S>, u: AuthUser) -> ApiResult<Json<Vec<WatchItemIO>>> {
    Ok(Json(
        db::watchlist::list(&st.pool, u.id)
            .await?
            .into_iter()
            .map(|w| WatchItemIO {
                source: w.source,
                symbol: w.symbol,
            })
            .collect(),
    ))
}

#[utoipa::path(put, path = "/watchlist", tag = "markets", request_body = WatchItemIO, responses((status = 204), (status = 400, body = ErrorBody)))]
async fn watch_add(
    State(st): State<S>,
    u: AuthUser,
    ApiJson(b): ApiJson<WatchItemIO>,
) -> ApiResult<StatusCode> {
    if b.source.trim().is_empty() || b.symbol.trim().is_empty() {
        return Err(ApiError::bad_request("source and symbol are required"));
    }
    db::watchlist::add(&st.pool, u.id, b.source.trim(), b.symbol.trim()).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct WatchKey {
    source: String,
    symbol: String,
}

#[utoipa::path(delete, path = "/watchlist", tag = "markets", params(("source" = String, Query), ("symbol" = String, Query)), responses((status = 204), (status = 404, body = ErrorBody)))]
async fn watch_remove(
    State(st): State<S>,
    u: AuthUser,
    ApiQuery(q): ApiQuery<WatchKey>,
) -> ApiResult<StatusCode> {
    if db::watchlist::remove(&st.pool, u.id, &q.source, &q.symbol).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("watchlist entry"))
    }
}

pub fn router() -> OpenApiRouter<S> {
    OpenApiRouter::new()
        .routes(routes!(bars))
        .routes(routes!(quote))
        .routes(routes!(watchlist, watch_add, watch_remove))
}
