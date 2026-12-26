//! Per-user secrets (LLM keys, news tokens, proxy) encrypted with the master key.
use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::exec::crypto::SecretBox;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct SecretInfo {
    pub name: String,
    pub updated_at: DateTime<Utc>,
}

pub async fn get(pool: &PgPool, sb: &SecretBox, user: Uuid, name: &str) -> Result<Option<String>> {
    let row: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT nonce, ciphertext FROM user_secrets WHERE user_id = $1 AND name = $2",
    )
    .bind(user)
    .bind(name)
    .fetch_optional(pool)
    .await?;
    row.map(|(n, c)| Ok(String::from_utf8(sb.open(&n, &c)?)?))
        .transpose()
}

pub async fn put(pool: &PgPool, sb: &SecretBox, user: Uuid, name: &str, value: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 100
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    {
        bail!("invalid secret name {name:?}");
    }
    let (nonce, ct) = sb.seal(value.as_bytes());
    sqlx::query(
        "INSERT INTO user_secrets (user_id, name, nonce, ciphertext) VALUES ($1,$2,$3,$4)
         ON CONFLICT (user_id, name) DO UPDATE SET nonce = EXCLUDED.nonce, ciphertext = EXCLUDED.ciphertext, updated_at = now()",
    )
    .bind(user)
    .bind(name)
    .bind(nonce)
    .bind(ct)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn delete(pool: &PgPool, user: Uuid, name: &str) -> Result<bool> {
    Ok(
        sqlx::query("DELETE FROM user_secrets WHERE user_id = $1 AND name = $2")
            .bind(user)
            .bind(name)
            .execute(pool)
            .await?
            .rows_affected()
            > 0,
    )
}

pub async fn list(pool: &PgPool, user: Uuid) -> Result<Vec<SecretInfo>> {
    Ok(
        sqlx::query_as(
            "SELECT name, updated_at FROM user_secrets WHERE user_id = $1 ORDER BY name",
        )
        .bind(user)
        .fetch_all(pool)
        .await?,
    )
}
