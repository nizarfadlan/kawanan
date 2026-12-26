//! Auth extractor, `/auth/*`, `/tokens`, `/secrets` and the admin user routes.
use axum::Json;
use axum::extract::{FromRequestParts, State};
use axum::http::header::{AUTHORIZATION, COOKIE, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use kawanan_app::db::{self, users::User};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;
use uuid::Uuid;

use super::error::{ApiError, ApiJson, ApiPath, ApiResult, ErrorBody};
use super::state::S;

pub const COOKIE_NAME: &str = "kwn_session";
const SESSION_SECONDS: i64 = 30 * 24 * 3600;

#[derive(Clone, Debug)]
pub struct AuthUser {
    pub id: Uuid,
    pub role: String,
}

/// Admin-only routes.
pub struct AdminUser(pub AuthUser);

fn session_cookie(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(COOKIE)?.to_str().ok()?;
    raw.split(';')
        .find_map(|p| p.trim().strip_prefix("kwn_session=").map(str::to_string))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::trim)
}

impl FromRequestParts<S> for AuthUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let user = if let Some(tok) = bearer(&parts.headers) {
            db::auth::lookup_api_token(&state.pool, tok).await?
        } else if let Some(tok) = session_cookie(&parts.headers) {
            db::auth::lookup_session(&state.pool, &tok).await?
        } else {
            None
        };
        match user {
            Some(u) if !u.disabled => Ok(AuthUser {
                id: u.id,
                role: u.role,
            }),
            _ => Err(ApiError::unauthorized()),
        }
    }
}

impl FromRequestParts<S> for AdminUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let u = AuthUser::from_request_parts(parts, state).await?;
        if u.role == "admin" {
            Ok(AdminUser(u))
        } else {
            Err(ApiError::forbidden("admin only"))
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct UserOut {
    pub id: Uuid,
    pub email: String,
    pub display_name: Option<String>,
    pub role: String,
    pub disabled: bool,
    pub created_at: DateTime<Utc>,
}

impl From<User> for UserOut {
    fn from(u: User) -> Self {
        Self {
            id: u.id,
            email: u.email,
            display_name: u.display_name,
            role: u.role,
            disabled: u.disabled,
            created_at: u.created_at,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct RegisterIn {
    pub email: String,
    pub password: String,
    pub display_name: Option<String>,
}

#[derive(Deserialize, ToSchema)]
pub struct LoginIn {
    pub email: String,
    pub password: String,
}

#[derive(Deserialize, ToSchema)]
pub struct PasswordIn {
    pub current_password: String,
    pub new_password: String,
}

fn set_cookie(state: &S, token: &str, max_age: i64) -> String {
    let secure = if state.cfg.cookie_secure {
        "; Secure"
    } else {
        ""
    };
    format!("{COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={max_age}{secure}")
}

fn check_password(p: &str) -> ApiResult<()> {
    if p.chars().count() < 10 {
        return Err(ApiError::bad_request(
            "password must be at least 10 characters",
        ));
    }
    Ok(())
}

#[utoipa::path(post, path = "/auth/register", tag = "auth", request_body = RegisterIn,
    responses((status = 201, body = UserOut), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody), (status = 409, body = ErrorBody)))]
async fn register(State(st): State<S>, ApiJson(b): ApiJson<RegisterIn>) -> ApiResult<Response> {
    let email = b.email.trim().to_lowercase();
    if !email.contains('@') || email.len() < 3 {
        return Err(ApiError::bad_request("invalid email"));
    }
    check_password(&b.password)?;
    let hash = db::auth::hash_password(&b.password);
    let user = match db::users::register(
        &st.pool,
        &email,
        &hash,
        b.display_name.as_deref(),
        st.cfg.allow_signup,
    )
    .await
    {
        Ok(Some(u)) => u,
        Ok(None) => return Err(ApiError::forbidden("signup is disabled")),
        Err(e) if db::is_unique_violation(&e) => {
            return Err(ApiError::conflict("email already registered"));
        }
        Err(e) => return Err(e.into()),
    };
    let token = db::auth::create_session(&st.pool, user.id).await?;
    Ok((
        StatusCode::CREATED,
        [(SET_COOKIE, set_cookie(&st, &token, SESSION_SECONDS))],
        Json(UserOut::from(user)),
    )
        .into_response())
}

#[utoipa::path(post, path = "/auth/login", tag = "auth", request_body = LoginIn,
    responses((status = 200, body = UserOut), (status = 401, body = ErrorBody)))]
async fn login(State(st): State<S>, ApiJson(b): ApiJson<LoginIn>) -> ApiResult<Response> {
    let user = db::users::find_by_email(&st.pool, &b.email.trim().to_lowercase()).await?;
    let bad = || ApiError::new(StatusCode::UNAUTHORIZED, "invalid email or password");
    let user = user.ok_or_else(bad)?;
    if user.disabled || !db::auth::verify_password(&user.password_hash, &b.password) {
        return Err(bad());
    }
    let token = db::auth::create_session(&st.pool, user.id).await?;
    Ok((
        [(SET_COOKIE, set_cookie(&st, &token, SESSION_SECONDS))],
        Json(UserOut::from(user)),
    )
        .into_response())
}

#[utoipa::path(post, path = "/auth/logout", tag = "auth", responses((status = 204)))]
async fn logout(State(st): State<S>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(tok) = session_cookie(&headers) {
        db::auth::delete_session(&st.pool, &tok).await?;
    }
    Ok((
        StatusCode::NO_CONTENT,
        [(SET_COOKIE, set_cookie(&st, "", 0))],
    )
        .into_response())
}

#[utoipa::path(get, path = "/auth/me", tag = "auth", responses((status = 200, body = UserOut), (status = 401, body = ErrorBody)))]
async fn me(State(st): State<S>, u: AuthUser) -> ApiResult<Json<UserOut>> {
    let user = db::users::find_by_id(&st.pool, u.id)
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    Ok(Json(user.into()))
}

#[utoipa::path(post, path = "/auth/password", tag = "auth", request_body = PasswordIn,
    responses((status = 204), (status = 400, body = ErrorBody), (status = 403, body = ErrorBody)))]
async fn change_password(
    State(st): State<S>,
    u: AuthUser,
    ApiJson(b): ApiJson<PasswordIn>,
) -> ApiResult<StatusCode> {
    let user = db::users::find_by_id(&st.pool, u.id)
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    if !db::auth::verify_password(&user.password_hash, &b.current_password) {
        return Err(ApiError::forbidden("current password is wrong"));
    }
    check_password(&b.new_password)?;
    db::users::set_password_hash(&st.pool, u.id, &db::auth::hash_password(&b.new_password)).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- API tokens ----

#[derive(Serialize, ToSchema)]
pub struct TokenOut {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    /// Only present in the create response.
    pub token: Option<String>,
}

impl TokenOut {
    fn of(t: db::auth::ApiToken, token: Option<String>) -> Self {
        Self {
            id: t.id,
            name: t.name,
            created_at: t.created_at,
            last_used_at: t.last_used_at,
            revoked_at: t.revoked_at,
            token,
        }
    }
}

#[derive(Deserialize, ToSchema)]
pub struct TokenIn {
    pub name: String,
}

#[utoipa::path(get, path = "/tokens", tag = "tokens", responses((status = 200, body = Vec<TokenOut>)))]
async fn list_tokens(State(st): State<S>, u: AuthUser) -> ApiResult<Json<Vec<TokenOut>>> {
    Ok(Json(
        db::auth::list_api_tokens(&st.pool, u.id)
            .await?
            .into_iter()
            .map(|t| TokenOut::of(t, None))
            .collect(),
    ))
}

#[utoipa::path(post, path = "/tokens", tag = "tokens", request_body = TokenIn, responses((status = 201, body = TokenOut)))]
async fn create_token(
    State(st): State<S>,
    u: AuthUser,
    ApiJson(b): ApiJson<TokenIn>,
) -> ApiResult<(StatusCode, Json<TokenOut>)> {
    let name = b.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    let (t, plain) = db::auth::create_api_token(&st.pool, u.id, name).await?;
    Ok((StatusCode::CREATED, Json(TokenOut::of(t, Some(plain)))))
}

#[utoipa::path(delete, path = "/tokens/{id}", tag = "tokens", params(("id" = Uuid, Path)), responses((status = 204), (status = 404, body = ErrorBody)))]
async fn revoke_token(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(id): ApiPath<Uuid>,
) -> ApiResult<StatusCode> {
    if db::auth::revoke_api_token(&st.pool, u.id, id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("token"))
    }
}

// ---- secrets ----

#[derive(Serialize, ToSchema)]
pub struct SecretOut {
    pub name: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Deserialize, ToSchema)]
pub struct SecretIn {
    pub value: String,
}

fn valid_secret_name(n: &str) -> bool {
    let known = n.starts_with("llm.") || n.starts_with("news.") || n == "net.proxy";
    known
        && n.len() <= 100
        && n.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
}

#[utoipa::path(get, path = "/secrets", tag = "secrets", responses((status = 200, body = Vec<SecretOut>)))]
async fn list_secrets(State(st): State<S>, u: AuthUser) -> ApiResult<Json<Vec<SecretOut>>> {
    Ok(Json(
        db::secrets::list(&st.pool, u.id)
            .await?
            .into_iter()
            .map(|s| SecretOut {
                name: s.name,
                updated_at: s.updated_at,
            })
            .collect(),
    ))
}

#[utoipa::path(put, path = "/secrets/{name}", tag = "secrets", params(("name" = String, Path)), request_body = SecretIn,
    responses((status = 204), (status = 400, body = ErrorBody)))]
async fn put_secret(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(name): ApiPath<String>,
    ApiJson(b): ApiJson<SecretIn>,
) -> ApiResult<StatusCode> {
    if !valid_secret_name(&name) {
        return Err(ApiError::bad_request(
            "secret name must be llm.<ENV>, news.<NAME> or net.proxy",
        ));
    }
    if b.value.is_empty() {
        return Err(ApiError::bad_request("value is required"));
    }
    db::secrets::put(&st.pool, &st.secrets, u.id, &name, &b.value).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(delete, path = "/secrets/{name}", tag = "secrets", params(("name" = String, Path)), responses((status = 204), (status = 404, body = ErrorBody)))]
async fn delete_secret(
    State(st): State<S>,
    u: AuthUser,
    ApiPath(name): ApiPath<String>,
) -> ApiResult<StatusCode> {
    if db::secrets::delete(&st.pool, u.id, &name).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found("secret"))
    }
}

// ---- admin ----

#[derive(Deserialize, ToSchema)]
pub struct AdminUserPatch {
    pub role: Option<String>,
    pub disabled: Option<bool>,
}

#[utoipa::path(get, path = "/admin/users", tag = "admin", responses((status = 200, body = Vec<UserOut>), (status = 403, body = ErrorBody)))]
async fn admin_users(State(st): State<S>, _a: AdminUser) -> ApiResult<Json<Vec<UserOut>>> {
    Ok(Json(
        db::users::list(&st.pool)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}

#[utoipa::path(patch, path = "/admin/users/{id}", tag = "admin", params(("id" = Uuid, Path)), request_body = AdminUserPatch,
    responses((status = 200, body = UserOut), (status = 400, body = ErrorBody), (status = 404, body = ErrorBody)))]
async fn admin_patch_user(
    State(st): State<S>,
    a: AdminUser,
    ApiPath(id): ApiPath<Uuid>,
    ApiJson(b): ApiJson<AdminUserPatch>,
) -> ApiResult<Json<UserOut>> {
    if b.role
        .as_deref()
        .is_some_and(|r| !["admin", "user"].contains(&r))
    {
        return Err(ApiError::bad_request("role must be admin or user"));
    }
    if id == a.0.id && (b.disabled == Some(true) || b.role.as_deref() == Some("user")) {
        return Err(ApiError::bad_request(
            "admins cannot demote or disable themselves",
        ));
    }
    let u = db::users::update(&st.pool, id, b.role.as_deref(), b.disabled)
        .await?
        .ok_or_else(|| ApiError::not_found("user"))?;
    Ok(Json(u.into()))
}

pub fn router() -> OpenApiRouter<S> {
    OpenApiRouter::new()
        .routes(routes!(register))
        .routes(routes!(login))
        .routes(routes!(logout))
        .routes(routes!(me))
        .routes(routes!(change_password))
        .routes(routes!(list_tokens, create_token))
        .routes(routes!(revoke_token))
        .routes(routes!(list_secrets))
        .routes(routes!(put_secret, delete_secret))
        .routes(routes!(admin_users))
        .routes(routes!(admin_patch_user))
}
