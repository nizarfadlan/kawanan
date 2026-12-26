//! Broker accounts; credentials are sealed JSON and never leave through `BrokerAccount`.
use anyhow::{Result, bail};
use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::exec::crypto::SecretBox;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct BrokerAccount {
    pub id: Uuid,
    pub user_id: Uuid,
    pub venue: String,
    pub environment: String,
    pub label: String,
    pub base_currency: String,
    pub live_enabled: bool,
    pub created_at: DateTime<Utc>,
}

const COLS: &str =
    "id, user_id, venue, environment, label, base_currency, live_enabled, created_at";

/// With `initial_cash`, the simulator ledger is seeded with a `base_currency` cash row
/// (paper accounts and the Ajaib/Stockbit `testnet` simulators).
#[allow(clippy::too_many_arguments)]
pub async fn create(
    pool: &PgPool,
    sb: &SecretBox,
    user: Uuid,
    venue: &str,
    environment: &str,
    label: &str,
    base_currency: &str,
    credentials: &Value,
    initial_cash: Option<Decimal>,
) -> Result<BrokerAccount> {
    if (venue == "paper") != (environment == "paper") {
        bail!("venue 'paper' and environment 'paper' go together");
    }
    let (nonce, ct) = sb.seal(&serde_json::to_vec(credentials)?);
    let mut tx = pool.begin().await?;
    let acct: BrokerAccount = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "INSERT INTO broker_accounts (user_id, venue, environment, label, base_currency, nonce, ciphertext) VALUES ($1,$2,$3,$4,$5,$6,$7) RETURNING {COLS}"
    )))
    .bind(user)
    .bind(venue)
    .bind(environment)
    .bind(label)
    .bind(base_currency)
    .bind(nonce)
    .bind(ct)
    .fetch_one(&mut *tx)
    .await?;
    if let Some(cash) = initial_cash {
        sqlx::query("INSERT INTO paper_ledger (account_id, asset, qty) VALUES ($1,$2,$3)")
            .bind(acct.id)
            .bind(base_currency)
            .bind(cash)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(acct)
}

pub async fn list(pool: &PgPool, user: Uuid) -> Result<Vec<BrokerAccount>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM broker_accounts WHERE user_id = $1 ORDER BY created_at"
    )))
    .bind(user)
    .fetch_all(pool)
    .await?)
}

pub async fn get(pool: &PgPool, user: Uuid, id: Uuid) -> Result<Option<BrokerAccount>> {
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {COLS} FROM broker_accounts WHERE user_id = $1 AND id = $2"
    )))
    .bind(user)
    .bind(id)
    .fetch_optional(pool)
    .await?)
}

pub async fn credentials(
    pool: &PgPool,
    sb: &SecretBox,
    user: Uuid,
    id: Uuid,
) -> Result<Option<Value>> {
    let row: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT nonce, ciphertext FROM broker_accounts WHERE user_id = $1 AND id = $2",
    )
    .bind(user)
    .bind(id)
    .fetch_optional(pool)
    .await?;
    row.map(|(n, c)| Ok(serde_json::from_slice(&sb.open(&n, &c)?)?))
        .transpose()
}

pub async fn delete(pool: &PgPool, user: Uuid, id: Uuid) -> Result<bool> {
    Ok(
        sqlx::query("DELETE FROM broker_accounts WHERE user_id = $1 AND id = $2")
            .bind(user)
            .bind(id)
            .execute(pool)
            .await?
            .rows_affected()
            > 0,
    )
}

pub async fn set_live_enabled(pool: &PgPool, user: Uuid, id: Uuid, enabled: bool) -> Result<bool> {
    Ok(
        sqlx::query("UPDATE broker_accounts SET live_enabled = $3 WHERE user_id = $1 AND id = $2")
            .bind(user)
            .bind(id)
            .bind(enabled)
            .execute(pool)
            .await?
            .rows_affected()
            > 0,
    )
}
