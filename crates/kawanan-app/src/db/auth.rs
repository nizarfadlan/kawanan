//! Password hashing (argon2id), browser sessions and API tokens. Only sha256(token) is stored.
use anyhow::Result;
use argon2::Argon2;
use argon2::password_hash::rand_core::{OsRng, RngCore};
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use super::users::User;

pub const SESSION_DAYS: i64 = 30;

pub fn hash_password(password: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    // Default Argon2 params with a fresh salt cannot be rejected.
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .expect("argon2 default params are valid")
        .to_string()
}

/// A malformed stored hash verifies as false.
pub fn verify_password(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

fn random_token() -> String {
    let mut b = [0u8; 32];
    OsRng.fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

fn digest(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// Returns the plaintext cookie value; valid for `SESSION_DAYS`.
pub async fn create_session(pool: &PgPool, user_id: Uuid) -> Result<String> {
    let token = random_token();
    sqlx::query("INSERT INTO sessions (token_hash, user_id, expires_at) VALUES ($1, $2, now() + make_interval(days => $3))")
        .bind(digest(&token))
        .bind(user_id)
        .bind(SESSION_DAYS as i32)
        .execute(pool)
        .await?;
    Ok(token)
}

/// Expired sessions and disabled users resolve to `None`.
pub async fn lookup_session(pool: &PgPool, token: &str) -> Result<Option<User>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM users u JOIN sessions s ON s.user_id = u.id WHERE s.token_hash = $1 AND s.expires_at > now() AND NOT u.disabled",
        super::users::COLS.split(", ").map(|c| format!("u.{c}")).collect::<Vec<_>>().join(", ")
    )))
    .bind(digest(token))
    .fetch_optional(pool)
    .await?)
}

pub async fn delete_session(pool: &PgPool, token: &str) -> Result<()> {
    sqlx::query("DELETE FROM sessions WHERE token_hash = $1")
        .bind(digest(token))
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn delete_user_sessions(pool: &PgPool, user_id: Uuid) -> Result<()> {
    sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn purge_expired_sessions(pool: &PgPool) -> Result<u64> {
    Ok(
        sqlx::query("DELETE FROM sessions WHERE expires_at <= now()")
            .execute(pool)
            .await?
            .rows_affected(),
    )
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct ApiToken {
    pub id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
}

const TOKEN_COLS: &str = "id, name, created_at, last_used_at, revoked_at";

/// The plaintext (`kwn_...`) is returned only here.
pub async fn create_api_token(
    pool: &PgPool,
    user_id: Uuid,
    name: &str,
) -> Result<(ApiToken, String)> {
    let plain = format!("kwn_{}", random_token());
    let row = sqlx::query_as(sqlx::AssertSqlSafe(format!("INSERT INTO api_tokens (user_id, name, token_hash) VALUES ($1,$2,$3) RETURNING {TOKEN_COLS}")))
        .bind(user_id)
        .bind(name)
        .bind(digest(&plain))
        .fetch_one(pool)
        .await?;
    Ok((row, plain))
}

pub async fn list_api_tokens(pool: &PgPool, user_id: Uuid) -> Result<Vec<ApiToken>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {TOKEN_COLS} FROM api_tokens WHERE user_id = $1 ORDER BY created_at DESC"
    )))
    .bind(user_id)
    .fetch_all(pool)
    .await?)
}

pub async fn revoke_api_token(pool: &PgPool, user_id: Uuid, id: Uuid) -> Result<bool> {
    Ok(sqlx::query("UPDATE api_tokens SET revoked_at = now() WHERE id = $1 AND user_id = $2 AND revoked_at IS NULL")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await?
        .rows_affected()
        > 0)
}

/// Revoked tokens and disabled users resolve to `None`; a hit stamps `last_used_at`.
pub async fn lookup_api_token(pool: &PgPool, token: &str) -> Result<Option<User>> {
    let cols = super::users::COLS
        .split(", ")
        .map(|c| format!("u.{c}"))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "WITH t AS (UPDATE api_tokens SET last_used_at = now() WHERE token_hash = $1 AND revoked_at IS NULL RETURNING user_id)
         SELECT {cols} FROM users u JOIN t ON t.user_id = u.id WHERE NOT u.disabled"
    )))
    .bind(digest(token))
    .fetch_optional(pool)
    .await?)
}
