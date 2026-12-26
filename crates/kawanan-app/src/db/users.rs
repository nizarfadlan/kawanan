use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct User {
    pub id: Uuid,
    pub email: String,
    #[serde(skip)]
    pub password_hash: String,
    pub display_name: Option<String>,
    pub role: String,
    pub disabled: bool,
    pub created_at: DateTime<Utc>,
}

pub(crate) const COLS: &str = "id, email, password_hash, display_name, role, disabled, created_at";

fn norm(email: &str) -> String {
    email.trim().to_lowercase()
}

pub async fn create(
    pool: &PgPool,
    email: &str,
    password_hash: &str,
    display_name: Option<&str>,
    role: &str,
) -> Result<User> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!("INSERT INTO users (email, password_hash, display_name, role) VALUES ($1,$2,$3,$4) RETURNING {COLS}")))
        .bind(norm(email))
        .bind(password_hash)
        .bind(display_name)
        .bind(role)
        .fetch_one(pool)
        .await?)
}

/// Signup rule in one transaction: the first user becomes admin; later ones need `allow_signup`.
/// `Ok(None)` means signup is closed.
pub async fn register(
    pool: &PgPool,
    email: &str,
    password_hash: &str,
    display_name: Option<&str>,
    allow_signup: bool,
) -> Result<Option<User>> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('users:register', 0))")
        .execute(&mut *tx)
        .await?;
    let (n,): (i64,) = sqlx::query_as("SELECT count(*) FROM users")
        .fetch_one(&mut *tx)
        .await?;
    if n > 0 && !allow_signup {
        return Ok(None);
    }
    let user = sqlx::query_as(sqlx::AssertSqlSafe(format!("INSERT INTO users (email, password_hash, display_name, role) VALUES ($1,$2,$3,$4) RETURNING {COLS}")))
        .bind(norm(email))
        .bind(password_hash)
        .bind(display_name)
        .bind(if n == 0 { "admin" } else { "user" })
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(user))
}

pub async fn count(pool: &PgPool) -> Result<i64> {
    Ok(sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(pool)
        .await?)
}

pub async fn find_by_email(pool: &PgPool, email: &str) -> Result<Option<User>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM users WHERE email = $1"
    )))
    .bind(norm(email))
    .fetch_optional(pool)
    .await?)
}

pub async fn find_by_id(pool: &PgPool, id: Uuid) -> Result<Option<User>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM users WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await?)
}

pub async fn list(pool: &PgPool) -> Result<Vec<User>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM users ORDER BY created_at, email"
    )))
    .fetch_all(pool)
    .await?)
}

pub async fn update(
    pool: &PgPool,
    id: Uuid,
    role: Option<&str>,
    disabled: Option<bool>,
) -> Result<Option<User>> {
    if role.is_some_and(|r| r != "admin" && r != "user") {
        bail!("role must be 'admin' or 'user'");
    }
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!("UPDATE users SET role = coalesce($2, role), disabled = coalesce($3, disabled) WHERE id = $1 RETURNING {COLS}")))
        .bind(id)
        .bind(role)
        .bind(disabled)
        .fetch_optional(pool)
        .await?)
}

pub async fn set_password_hash(pool: &PgPool, id: Uuid, password_hash: &str) -> Result<()> {
    sqlx::query("UPDATE users SET password_hash = $2 WHERE id = $1")
        .bind(id)
        .bind(password_hash)
        .execute(pool)
        .await?;
    Ok(())
}
