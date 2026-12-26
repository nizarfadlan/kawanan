//! Postgres implementations of `Repo`, `ExecStore`, `PaperLedgerStore` and `BarCache`.
use sqlx::PgPool;

mod bars;
mod exec;
mod lock;
mod repo;

pub use lock::try_hunt_lock;

#[derive(Clone)]
pub struct PgRepo {
    pool: PgPool,
}

impl PgRepo {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}
