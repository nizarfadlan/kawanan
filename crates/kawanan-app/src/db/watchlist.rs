use anyhow::Result;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct WatchItem {
    pub source: String,
    pub symbol: String,
}

pub async fn list(pool: &PgPool, user: Uuid) -> Result<Vec<WatchItem>> {
    Ok(sqlx::query_as(
        "SELECT source, symbol FROM watchlist WHERE user_id = $1 ORDER BY source, symbol",
    )
    .bind(user)
    .fetch_all(pool)
    .await?)
}

pub async fn add(pool: &PgPool, user: Uuid, source: &str, symbol: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO watchlist (user_id, source, symbol) VALUES ($1,$2,$3) ON CONFLICT DO NOTHING",
    )
    .bind(user)
    .bind(source)
    .bind(symbol)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn remove(pool: &PgPool, user: Uuid, source: &str, symbol: &str) -> Result<bool> {
    Ok(
        sqlx::query("DELETE FROM watchlist WHERE user_id = $1 AND source = $2 AND symbol = $3")
            .bind(user)
            .bind(source)
            .bind(symbol)
            .execute(pool)
            .await?
            .rows_affected()
            > 0,
    )
}
