//! Session-level advisory locks held on a dedicated connection.
use anyhow::Result;
use sqlx::{Connection, PgConnection, PgPool};
use uuid::Uuid;

use crate::exec::store::LockGuard;

/// Dropping the guard closes the connection, which makes Postgres release the lock.
struct PgLock(#[allow(dead_code)] PgConnection);

pub(super) async fn try_lock(pool: &PgPool, key: &str) -> Result<Option<LockGuard>> {
    // detach: the connection must never go back to the pool while it still owns the lock.
    let mut conn = pool.acquire().await?.detach();
    let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
        .bind(key)
        .fetch_one(&mut conn)
        .await?;
    if got {
        return Ok(Some(Box::new(PgLock(conn))));
    }
    conn.close().await?;
    Ok(None)
}

pub async fn try_hunt_lock(pool: &PgPool, hunt_id: Uuid) -> Result<Option<LockGuard>> {
    try_lock(pool, &format!("hunt:{hunt_id}")).await
}
