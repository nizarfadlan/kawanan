//! Broker accounts, live-trading switch, account state and the execute endpoint.
use std::collections::BTreeSet;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use kawanan_app::db::{self, brokers::BrokerAccount};
use kawanan_app::exec::{ExecStore, run_cycle};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::auth::AuthUser;
use super::error::{ApiError, ApiJson, ApiPath, ApiQuery, ApiResult, ErrorBody};
use super::services::{account_calendar, not_compiled};
use super::state::S;

const VENUES: [&str; 4] = ["paper", "binance", "ajaib", "stockbit"];
const ENVS: [&str; 4] = ["paper", "testnet", "demo", "live"];

#[derive(Serialize, ToSchema)]
pub struct BrokerOut {
    pub id: Uuid,
    pub venue: String,
    pub environment: String,
    pub label: String,
    pub base_currency: String,
    pub live_enabled: bool,
    /// Orders are simulated internally on real market data (paper, and Ajaib/Stockbit `testnet`).
    pub simulated: bool,
    pub created_at: DateTime<Utc>,
}

impl From<BrokerAccount> for BrokerOut {
    fn from(a: BrokerAccount) -> Self {
        let simulated = a.venue == "paper"
            || (matches!(a.venue.as_str(), "ajaib" | "stockbit") && a.environment == "testnet");
        Self {
            id: a.id,
            venue: a.venue,
            environment: a.environment,
            label: a.label,
            base_currency: a.base_currency,
            live_enabled: a.live_enabled,
            simulated,
            created_at: a.created_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct BrokerIn {
    /// `paper | binance | ajaib | stockbit`
    pub venue: String,
    /// `paper | testnet | demo | live`
    pub environment: String,
    pub label: String,
    /// Defaults to `USDT` (crypto) or `IDR` (Stockbit).
    pub base_currency: Option<String>,
    /// binance `{api_key, api_secret}`; ajaib `{api_key, private_key_pem}`; stockbit live `{pin}`.
    #[serde(default)]
    #[schema(value_type = Object)]
    pub credentials: Value,
    /// Starting cash of simulated accounts.
    #[schema(value_type = Option<String>)]
    pub initial_cash: Option<Decimal>,
}

fn require(creds: &Value, keys: &[&str], what: &str) -> ApiResult<()> {
    match keys
        .iter()
        .find(|k| creds[**k].as_str().is_none_or(str::is_empty))
    {
        Some(k) => Err(ApiError::bad_request(format!(
            "{what} credentials need {k}"
        ))),
        None => Ok(()),
    }
}

#[utoipa::path(get, path = "/brokers", tag = "brokers", responses((status = 200, body = Vec<BrokerOut>)))]
async fn list_brokers(State(st): State<S>, u: AuthUser) -> ApiResult<Json<Vec<BrokerOut>>> {
    Ok(Json(
        db::brokers::list(&st.pool, u.id)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

#[utoipa::path(post, path = "/brokers", tag = "brokers", request_body = BrokerIn, responses((status = 201, body = BrokerOut), (status = 400, body = ErrorBody)))]
async fn create_broker(
    State(st): State<S>,
    u: AuthUser,
    ApiJson(b): ApiJson<BrokerIn>,
) -> ApiResult<(StatusCode, Json<BrokerOut>)> {
    if !VENUES.contains(&b.venue.as_str()) || !ENVS.contains(&b.environment.as_str()) {
        return Err(ApiError::bad_request("unknown venue or environment"));
    }
    if (b.venue == "paper") != (b.environment == "paper") {
        return Err(ApiError::bad_request(
            "venue paper and environment paper go together",
        ));
    }
    if b.label.trim().is_empty() {
        return Err(ApiError::bad_request("label is required"));
    }
    if b.venue == "stockbit" && b.environment == "live" && !cfg!(feature = "stockbit-trading") {
        return Err(not_compiled().into());
    }
    let creds = if b.credentials.is_null() {
        json!({})
    } else {
        b.credentials.clone()
    };
    let simulated = b.venue == "paper"
        || (matches!(b.venue.as_str(), "ajaib" | "stockbit") && b.environment == "testnet");
    match (b.venue.as_str(), b.environment.as_str()) {
        ("binance", "paper" | "testnet" | "demo" | "live") => {
            require(&creds, &["api_key", "api_secret"], "binance")?
        }
        ("ajaib", _) => require(&creds, &["api_key", "private_key_pem"], "ajaib")?,
        ("stockbit", "live") => require(&creds, &["pin"], "stockbit")?,
        _ => {}
    }
    if b.venue == "binance" && b.environment == "paper" {
        return Err(ApiError::bad_request("binance has no paper environment"));
    }
    let currency = b
        .base_currency
        .clone()
        .filter(|c| !c.trim().is_empty())
        .map(|c| c.trim().to_uppercase())
        .unwrap_or_else(|| {
            if b.venue == "stockbit" {
                "IDR".into()
            } else {
                "USDT".into()
            }
        });
    let cash = match (simulated, b.initial_cash) {
        (true, Some(c)) if c > Decimal::ZERO => Some(c),
        (true, _) => {
            return Err(ApiError::bad_request(
                "initial_cash must be a positive number for simulated accounts",
            ));
        }
        (false, _) => None,
    };
    let a = db::brokers::create(
        &st.pool,
        &st.secrets,
        u.id,
        &b.venue,
        &b.environment,
        b.label.trim(),
        &currency,
        &creds,
        cash,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(a.into())))
}

async fn account_of(st: &S, user: Uuid, id: Uuid) -> ApiResult<BrokerAccount> {
    db::brokers::get(&st.pool, user, id)
        .await?
        .ok_or_else(|| ApiError::not_found("broker account"))
}

#[utoipa::path(delete, path = "/brokers/{id}", tag = "brokers", params(("id" = Uuid, Path)), responses((status = 204), (status = 404, body = ErrorBody)))]
async fn delete_broker(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    if db::brokers::delete(&st.pool, u.id, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("broker account"))
    }
}

#[derive(Deserialize, ToSchema)]
pub struct EnableLiveIn {
    pub password: String,
}

#[utoipa::path(post, path = "/brokers/{id}/enable-live", tag = "brokers", params(("id" = Uuid, Path)), request_body = EnableLiveIn,
    responses((status = 200, body = BrokerOut), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn enable_live(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(b): ApiJson<EnableLiveIn>,
) -> ApiResult<Json<BrokerOut>> {
    let a = account_of(&st, u.id, id).await?;
    if a.environment != "live" {
        return Err(ApiError::bad_request(
            "only live accounts have a live switch",
        ));
    }
    let user = db::users::find_by_id(&st.pool, u.id)
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    if !db::auth::verify_password(&user.password_hash, &b.password) {
        return Err(ApiError::forbidden("password is wrong"));
    }
    db::brokers::set_live_enabled(&st.pool, u.id, id, true).await?;
    Ok(Json(account_of(&st, u.id, id).await?.into()))
}

#[utoipa::path(post, path = "/brokers/{id}/disable-live", tag = "brokers", params(("id" = Uuid, Path)), responses((status = 200, body = BrokerOut), (status = 404, body = ErrorBody)))]
async fn disable_live(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Json<BrokerOut>> {
    account_of(&st, u.id, id).await?;
    db::brokers::set_live_enabled(&st.pool, u.id, id, false).await?;
    Ok(Json(account_of(&st, u.id, id).await?.into()))
}

fn upstream(e: anyhow::Error) -> ApiError {
    tracing::warn!("broker call failed: {e:#}");
    ApiError::new(StatusCode::BAD_GATEWAY, "broker unavailable")
}

#[utoipa::path(get, path = "/brokers/{id}/state", tag = "brokers", params(("id" = Uuid, Path)),
    responses((status = 200, body = serde_json::Value), (status = 404, body = ErrorBody), (status = 502, body = ErrorBody)))]
async fn broker_state(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Json<Value>> {
    let a = account_of(&st, u.id, id).await?;
    let ctx = st.services().exec_ctx(u.id, &a).await?;
    let acct = ctx.broker.account().await.map_err(upstream)?;
    let positions = ctx.broker.positions().await.map_err(upstream)?;
    let mut syms: BTreeSet<String> = positions.iter().map(|p| p.symbol.clone()).collect();
    syms.extend(
        st.repo
            .intents(u.id, id, None, true)
            .await?
            .into_iter()
            .map(|i| i.symbol),
    );
    let syms: Vec<String> = syms.into_iter().collect();
    let orders = ctx.broker.open_orders(&syms).await.map_err(upstream)?;
    let session = st
        .repo
        .get_session(u.id, id, account_calendar(&a).session_date(Utc::now()))
        .await?;
    Ok(Json(json!({
        "account": {"equity": acct.equity, "cash": acct.cash, "baseline_equity": acct.baseline_equity, "currency": acct.currency, "can_trade": acct.can_trade},
        "positions": positions.iter().map(|p| json!({"symbol": p.symbol, "qty": p.qty, "unrealized_pnl": p.unrealized_pnl})).collect::<Vec<_>>(),
        "open_orders": orders.iter().map(|o| json!({"id": o.id, "client_order_id": o.client_order_id, "symbol": o.symbol, "side": o.side, "qty": o.qty, "filled_qty": o.filled_qty, "status": format!("{:?}", o.status)})).collect::<Vec<_>>(),
        "halt": session.map(|s| json!({"halted": s.halted, "reason": s.reason, "session_date": s.session_date, "baseline_equity": s.baseline_equity})),
        "simulated": BrokerOut::from(a).simulated,
    })))
}

#[derive(Deserialize, ToSchema)]
pub struct ExecuteIn {
    pub portfolio_id: String,
    /// `false` previews; `true` sends orders (live accounts also need the live switch).
    #[serde(default)]
    pub submit: bool,
}

#[utoipa::path(post, path = "/brokers/{id}/execute", tag = "brokers", params(("id" = Uuid, Path)), request_body = ExecuteIn,
    responses((status = 200, body = serde_json::Value), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn execute(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(b): ApiJson<ExecuteIn>,
) -> ApiResult<Json<Value>> {
    let a = account_of(&st, u.id, id).await?;
    if b.submit && a.environment == "live" && !a.live_enabled {
        return Err(ApiError::forbidden(
            "live trading is not enabled for this account",
        ));
    }
    let svc = st.services();
    let plan = svc
        .exec_plan(u.id, &b.portfolio_id)
        .await?
        .ok_or_else(|| ApiError::not_found("portfolio"))?;
    let ctx = svc.exec_ctx(u.id, &a).await?;
    let result = run_cycle(&ctx, &plan, b.submit).await?;
    Ok(Json(
        serde_json::to_value(result).map_err(anyhow::Error::from)?,
    ))
}

#[utoipa::path(get, path = "/brokers/{id}/batches", tag = "brokers", params(("id" = Uuid, Path)), responses((status = 200, body = Vec<serde_json::Value>), (status = 404, body = ErrorBody)))]
async fn batches(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Json<Vec<Value>>> {
    account_of(&st, u.id, id).await?;
    let rows = st.repo.list_batches(u.id, id).await?;
    Ok(Json(
        rows.iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()
            .map_err(anyhow::Error::from)?,
    ))
}

#[derive(Deserialize)]
struct IntentsQuery {
    batch_id: Option<String>,
}

#[utoipa::path(get, path = "/brokers/{id}/intents", tag = "brokers", params(("id" = Uuid, Path), ("batch_id" = Option<String>, Query)),
    responses((status = 200, body = Vec<serde_json::Value>), (status = 404, body = ErrorBody)))]
async fn intents(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiQuery(q): ApiQuery<IntentsQuery>,
) -> ApiResult<Json<Vec<Value>>> {
    account_of(&st, u.id, id).await?;
    let rows = st
        .repo
        .intents(u.id, id, q.batch_id.as_deref(), false)
        .await?;
    Ok(Json(
        rows.iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()
            .map_err(anyhow::Error::from)?,
    ))
}

#[utoipa::path(get, path = "/brokers/{id}/fills", tag = "brokers", params(("id" = Uuid, Path)), responses((status = 200, body = Vec<serde_json::Value>), (status = 404, body = ErrorBody)))]
async fn fills(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<Json<Vec<Value>>> {
    account_of(&st, u.id, id).await?;
    let rows = st.repo.fills(u.id, id).await?;
    Ok(Json(
        rows.iter()
            .map(serde_json::to_value)
            .collect::<Result<_, _>>()
            .map_err(anyhow::Error::from)?,
    ))
}

pub fn router() -> OpenApiRouter<S> {
    OpenApiRouter::new()
        .routes(routes!(list_brokers, create_broker))
        .routes(routes!(delete_broker))
        .routes(routes!(enable_live))
        .routes(routes!(disable_live))
        .routes(routes!(broker_state))
        .routes(routes!(execute))
        .routes(routes!(batches))
        .routes(routes!(intents))
        .routes(routes!(fills))
}
