//! `kwn serve`: axum REST API (utoipa-documented), SSE events, the hunt scheduler and the SPA.
mod auth;
mod brokers;
mod error;
mod feeds;
mod hunts;
mod markets;
mod research;
pub mod services;
pub mod state;

use std::net::SocketAddr;

use anyhow::{Context, Result, anyhow};
use axum::extract::Request;
use axum::http::{Method, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Json, Router};
use kawanan_app::calendar::CalendarInputs;
use kawanan_app::config::Settings;
use kawanan_app::db;
use kawanan_app::exec::crypto::SecretBox;
use kawanan_app::news::NewsInputs;
use tower_http::compression::CompressionLayer;
use tower_http::services::{ServeDir, ServeFile};
use tower_http::set_header::SetResponseHeader;
use tower_http::trace::TraceLayer;
use utoipa::OpenApi;
use utoipa_axum::router::OpenApiRouter;
use utoipa_scalar::{Scalar, Servable};

pub use error::{ApiError, ErrorBody};
pub use services::{PlanReplay, Services, TradeError};
pub use state::{AppState, S, ServerConfig};

#[derive(OpenApi)]
#[openapi(info(
    title = "Kawanan API",
    description = "LLM strategy swarm for crypto and IDX. Authenticate with the `kwn_session` cookie or `Authorization: Bearer kwn_...`."
))]
struct ApiDoc;

fn api_router() -> OpenApiRouter<S> {
    let v1 = OpenApiRouter::new()
        .merge(feeds::router())
        .merge(auth::router())
        .merge(hunts::router())
        .merge(research::router())
        .merge(markets::router())
        .merge(brokers::router());
    OpenApiRouter::with_openapi(ApiDoc::openapi()).nest("/api/v1", v1)
}

/// The OpenAPI document; needs no database.
pub fn openapi() -> utoipa::openapi::OpenApi {
    api_router().split_for_parts().1
}

/// Cookie-authenticated mutations must be JSON (a plain HTML form cannot send it); bearer tokens are CSRF-safe.
async fn require_json(req: Request, next: Next) -> Response {
    let mutating = matches!(*req.method(), Method::POST | Method::PUT | Method::PATCH);
    let bearer = req.headers().contains_key(header::AUTHORIZATION);
    let json = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"));
    if mutating && !bearer && !json {
        return ApiError::new(
            axum::http::StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Content-Type must be application/json",
        )
        .into_response();
    }
    next.run(req).await
}

async fn api_404() -> ApiError {
    ApiError::not_found("route")
}

pub fn router(state: S) -> Router {
    let (api, doc) = api_router().split_for_parts();
    let index = state.cfg.web_dir.join("index.html");
    let spa = ServeDir::new(&state.cfg.web_dir).fallback(ServeFile::new(index));
    let spec = doc.clone();
    api.route("/api/openapi.json", get(move || async move { Json(spec) }))
        .merge(Scalar::with_url("/api/docs", doc))
        .route("/api/{*rest}", any(api_404))
        .fallback_service(SetResponseHeader::if_not_present(
            spa,
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-cache"),
        ))
        .layer(middleware::from_fn(require_json))
        .layer(CompressionLayer::new())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Global ingest settings come from the first admin's secrets (news keys, proxy).
async fn ingest_inputs(
    st: &S,
    settings: &Settings,
) -> (reqwest::Client, NewsInputs, CalendarInputs) {
    let mut news = NewsInputs {
        symbols: settings.data.symbols.clone(),
        ..Default::default()
    };
    let mut proxy = settings.net.proxy.clone();
    if let Ok(users) = db::users::list(&st.pool).await
        && let Some(admin) = users.iter().find(|u| u.role == "admin" && !u.disabled)
    {
        let get = |name: &'static str| async move {
            db::secrets::get(&st.pool, &st.secrets, admin.id, name)
                .await
                .ok()
                .flatten()
        };
        news.cryptopanic_token = get("news.CRYPTOPANIC_TOKEN").await;
        news.finnhub_key = get("news.FINNHUB_API_KEY").await;
        proxy = get("net.proxy").await.or(proxy);
    }
    let http = kawanan_app::net::http_client(proxy.as_deref()).unwrap_or_else(|e| {
        tracing::warn!("invalid proxy for ingest, going direct: {e}");
        kawanan_app::net::http_client(None).expect("default client")
    });
    (http, news, CalendarInputs::new(st.cfg.data_dir.clone()))
}

pub async fn serve(host: String, port: u16, settings: Settings) -> Result<()> {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .try_init();
    let url = settings
        .database_url(&|k| std::env::var(k).ok())
        .ok_or_else(|| anyhow!("DATABASE_URL is not set (see .env.example)"))?;
    let secrets = SecretBox::from_env().map_err(|e| anyhow!("{e}"))?;
    let pool = db::connect(&url)
        .await
        .context("connecting to the database")?;
    db::migrate(&pool).await.context("running migrations")?;
    let st = AppState::new(
        pool.clone(),
        secrets,
        settings.clone(),
        ServerConfig::from_env(),
    );
    hunts::start_all(&st).await?;
    let (http, news, cal) = ingest_inputs(&st, &settings).await;
    let ingest = kawanan_app::calendar::spawn_ingest_tasks(pool, http, news, cal);
    let addr: SocketAddr = tokio::net::lookup_host((host.as_str(), port))
        .await?
        .next()
        .ok_or_else(|| anyhow!("cannot resolve {host}"))?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("binding {addr}"))?;
    tracing::info!("kwn serve listening on http://{addr} (API docs at /api/docs)");
    axum::serve(listener, router(st))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    ingest.iter().for_each(|h| h.abort());
    Ok(())
}
