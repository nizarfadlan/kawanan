use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Hunt {
    pub id: Uuid,
    pub user_id: Uuid,
    pub name: String,
    pub config: Value,
    pub schedule_minutes: Option<i32>,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

const COLS: &str = "id, user_id, name, config, schedule_minutes, enabled, created_at, updated_at";

pub async fn create(
    pool: &PgPool,
    user: Uuid,
    name: &str,
    config: &Value,
    schedule_minutes: Option<i32>,
    enabled: bool,
) -> Result<Hunt> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!("INSERT INTO hunts (user_id, name, config, schedule_minutes, enabled) VALUES ($1,$2,$3,$4,$5) RETURNING {COLS}")))
        .bind(user)
        .bind(name)
        .bind(config)
        .bind(schedule_minutes)
        .bind(enabled)
        .fetch_one(pool)
        .await?)
}

pub async fn get(pool: &PgPool, user: Uuid, id: Uuid) -> Result<Option<Hunt>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM hunts WHERE user_id = $1 AND id = $2"
    )))
    .bind(user)
    .bind(id)
    .fetch_optional(pool)
    .await?)
}

pub async fn list(pool: &PgPool, user: Uuid) -> Result<Vec<Hunt>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM hunts WHERE user_id = $1 ORDER BY created_at DESC"
    )))
    .bind(user)
    .fetch_all(pool)
    .await?)
}

/// Full replace of the editable fields.
pub async fn update(
    pool: &PgPool,
    user: Uuid,
    id: Uuid,
    name: &str,
    config: &Value,
    schedule_minutes: Option<i32>,
    enabled: bool,
) -> Result<Option<Hunt>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "UPDATE hunts SET name = $3, config = $4, schedule_minutes = $5, enabled = $6, updated_at = now() WHERE user_id = $1 AND id = $2 RETURNING {COLS}"
    )))
    .bind(user)
    .bind(id)
    .bind(name)
    .bind(config)
    .bind(schedule_minutes)
    .bind(enabled)
    .fetch_optional(pool)
    .await?)
}

pub async fn delete(pool: &PgPool, user: Uuid, id: Uuid) -> Result<bool> {
    Ok(
        sqlx::query("DELETE FROM hunts WHERE user_id = $1 AND id = $2")
            .bind(user)
            .bind(id)
            .execute(pool)
            .await?
            .rows_affected()
            > 0,
    )
}

/// Every user's enabled, scheduled hunts whose owner is not disabled (scheduler startup).
pub async fn list_scheduled(pool: &PgPool) -> Result<Vec<Hunt>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM hunts h JOIN users u ON u.id = h.user_id WHERE h.enabled AND h.schedule_minutes IS NOT NULL AND NOT u.disabled",
        COLS.split(", ").map(|c| format!("h.{c}")).collect::<Vec<_>>().join(", ")
    )))
    .fetch_all(pool)
    .await?)
}
