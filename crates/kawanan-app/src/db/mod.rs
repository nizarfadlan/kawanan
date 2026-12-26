//! Plain async functions over `&PgPool` for everything the server and CLI need beyond the repo traits.
//! Every user-owned query is scoped by `user_id`.
use anyhow::Result;
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

pub mod auth;
pub mod brokers;
pub mod hunts;
pub mod secrets;
pub mod users;
pub mod watchlist;

pub async fn connect(url: &str) -> Result<PgPool> {
    Ok(PgPoolOptions::new()
        .max_connections(10)
        .connect(url)
        .await?)
}

/// Applies `migrations/`; sqlx records applied versions, so repeated calls are no-ops.
pub async fn migrate(pool: &PgPool) -> Result<()> {
    sqlx::migrate!("./migrations").run(pool).await?;
    Ok(())
}

/// True when `e` is (or wraps) a Postgres unique-constraint violation, e.g. a duplicate email.
pub fn is_unique_violation(e: &anyhow::Error) -> bool {
    e.downcast_ref::<sqlx::Error>()
        .and_then(|e| e.as_database_error())
        .is_some_and(|d| d.is_unique_violation())
}
