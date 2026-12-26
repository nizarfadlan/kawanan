use std::collections::BTreeMap;
use std::fmt::Display;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde_json::json;
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

use super::PgRepo;
use super::lock::try_lock;
use crate::exec::paper::{LedgerBalance, PaperLedgerStore, PaperOrder};
use crate::exec::store::*;
use crate::exec::types::{OrderStatus, Side};

fn be(e: impl Display) -> StoreError {
    StoreError::Backend(e.to_string())
}

fn forbidden<T>(msg: &str) -> StoreResult<T> {
    Err(StoreError::Forbidden(msg.into()))
}

fn side_of(s: &str) -> StoreResult<Side> {
    match s {
        "buy" => Ok(Side::Buy),
        "sell" => Ok(Side::Sell),
        _ => Err(be(format!("unknown side {s:?} in storage"))),
    }
}

#[derive(sqlx::FromRow)]
struct IntentDb {
    client_order_id: String,
    batch_id: String,
    account_id: Uuid,
    symbol: String,
    side: String,
    qty: Decimal,
    state: String,
    broker_order_id: Option<String>,
    filled_qty: Decimal,
    filled_avg_price: Option<Decimal>,
    updated_at: DateTime<Utc>,
    error: Option<String>,
}

const INTENT_COLS: &str = "client_order_id, batch_id, account_id, symbol, side, qty, state, broker_order_id, filled_qty, filled_avg_price, updated_at, error";

impl IntentDb {
    fn into_intent(self) -> StoreResult<Intent> {
        Ok(Intent {
            state: IntentState::parse(&self.state)
                .ok_or_else(|| be(format!("unknown intent state {:?}", self.state)))?,
            side: side_of(&self.side)?,
            client_order_id: self.client_order_id,
            batch_id: self.batch_id,
            account_id: self.account_id,
            symbol: self.symbol,
            qty: self.qty,
            broker_order_id: self.broker_order_id,
            filled_qty: self.filled_qty,
            filled_avg_price: self.filled_avg_price,
            updated_at: self.updated_at,
            error: self.error,
        })
    }
}

#[derive(sqlx::FromRow)]
struct BatchDb {
    id: String,
    account_id: Uuid,
    portfolio_id: String,
    signal_session: NaiveDate,
    state: String,
    pre_positions: serde_json::Value,
    error: Option<String>,
}

const BATCH_COLS: &str =
    "id, account_id, portfolio_id, signal_session, state, pre_positions, error";

impl BatchDb {
    fn into_batch(self) -> StoreResult<Batch> {
        Ok(Batch {
            state: BatchState::parse(&self.state)
                .ok_or_else(|| be(format!("unknown batch state {:?}", self.state)))?,
            pre_positions: serde_json::from_value::<BTreeMap<String, Decimal>>(self.pre_positions)
                .map_err(be)?,
            id: self.id,
            account_id: self.account_id,
            portfolio_id: self.portfolio_id,
            signal_session: self.signal_session,
            error: self.error,
        })
    }
}

/// Validate every intent first (like the in-memory store), then insert the new ones.
async fn insert_intents(
    tx: &mut PgConnection,
    user: Uuid,
    account: Uuid,
    batch_id: &str,
    items: &[NewIntent],
) -> StoreResult<()> {
    let mut fresh: Vec<&NewIntent> = Vec::new();
    for i in items {
        let existing: Option<IntentDb> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {INTENT_COLS} FROM exec_intents WHERE user_id = $1 AND client_order_id = $2"
        )))
        .bind(user)
        .bind(&i.client_order_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(be)?;
        let existing = existing.map(IntentDb::into_intent).transpose()?;
        if check_new_intent(batch_id, i, existing.as_ref())?
            && !fresh.iter().any(|f| f.client_order_id == i.client_order_id)
        {
            fresh.push(i);
        }
    }
    for i in fresh {
        sqlx::query("INSERT INTO exec_intents (client_order_id, user_id, batch_id, account_id, symbol, side, qty, state) VALUES ($1,$2,$3,$4,$5,$6,$7,'prepared')")
            .bind(&i.client_order_id)
            .bind(user)
            .bind(batch_id)
            .bind(account)
            .bind(&i.symbol)
            .bind(i.side.as_str())
            .bind(i.qty)
            .execute(&mut *tx)
            .await
            .map_err(be)?;
    }
    Ok(())
}

#[async_trait]
impl ExecStore for PgRepo {
    async fn try_lock(&self, _user_id: Uuid, account_id: Uuid) -> StoreResult<Option<LockGuard>> {
        try_lock(&self.pool, &format!("exec:{account_id}"))
            .await
            .map_err(be)
    }

    async fn get_session(
        &self,
        user_id: Uuid,
        account_id: Uuid,
        date: NaiveDate,
    ) -> StoreResult<Option<SessionRow>> {
        let row: Option<(Decimal, bool, Option<String>)> = sqlx::query_as("SELECT baseline_equity, halted, reason FROM exec_sessions WHERE user_id = $1 AND account_id = $2 AND session_date = $3")
            .bind(user_id)
            .bind(account_id)
            .bind(date)
            .fetch_optional(&self.pool)
            .await
            .map_err(be)?;
        Ok(row.map(|(baseline_equity, halted, reason)| SessionRow {
            account_id,
            session_date: date,
            baseline_equity,
            halted,
            reason,
        }))
    }

    async fn save_session(&self, user_id: Uuid, s: &SessionRow) -> StoreResult<()> {
        if s.baseline_equity <= Decimal::ZERO {
            return forbidden("Monetary quantities must be finite and nonnegative");
        }
        // The baseline is fixed at the first observation; once halted, the row never changes.
        sqlx::query(
            "INSERT INTO exec_sessions (user_id, account_id, session_date, baseline_equity, halted, reason) VALUES ($1,$2,$3,$4,$5,$6)
             ON CONFLICT (account_id, session_date) DO UPDATE SET halted = EXCLUDED.halted, reason = EXCLUDED.reason
             WHERE NOT exec_sessions.halted",
        )
        .bind(user_id)
        .bind(s.account_id)
        .bind(s.session_date)
        .bind(s.baseline_equity)
        .bind(s.halted)
        .bind(&s.reason)
        .execute(&self.pool)
        .await
        .map_err(be)?;
        Ok(())
    }

    async fn claim_batch(
        &self,
        user_id: Uuid,
        batch: &Batch,
        intents: &[NewIntent],
    ) -> StoreResult<bool> {
        if batch.state != BatchState::Prepared {
            return forbidden("New baskets must be prepared");
        }
        let mut tx: Transaction<'_, Postgres> = self.pool.begin().await.map_err(be)?;
        let claimed = sqlx::query(
            "INSERT INTO exec_batches (id, user_id, account_id, portfolio_id, signal_session, state, pre_positions, error) VALUES ($1,$2,$3,$4,$5,'prepared',$6,$7)
             ON CONFLICT (account_id, signal_session) DO NOTHING",
        )
        .bind(&batch.id)
        .bind(user_id)
        .bind(batch.account_id)
        .bind(&batch.portfolio_id)
        .bind(batch.signal_session)
        .bind(json!(batch.pre_positions))
        .bind(&batch.error)
        .execute(&mut *tx)
        .await
        .map_err(be)?
        .rows_affected();
        if claimed == 0 {
            return Ok(false);
        }
        insert_intents(&mut tx, user_id, batch.account_id, &batch.id, intents).await?;
        tx.commit().await.map_err(be)?;
        Ok(true)
    }

    async fn append_intents(
        &self,
        user_id: Uuid,
        batch_id: &str,
        intents: &[NewIntent],
    ) -> StoreResult<()> {
        let mut tx = self.pool.begin().await.map_err(be)?;
        let row: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT account_id, state FROM exec_batches WHERE user_id = $1 AND id = $2 FOR UPDATE",
        )
        .bind(user_id)
        .bind(batch_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(be)?;
        let (account, state) = row.ok_or_else(|| StoreError::NotFound(batch_id.into()))?;
        if !matches!(
            BatchState::parse(&state),
            Some(BatchState::Executing | BatchState::Compensating | BatchState::Unhedged)
        ) {
            return forbidden("Follow-up intents require an active basket");
        }
        insert_intents(&mut tx, user_id, account, batch_id, intents).await?;
        tx.commit().await.map_err(be)
    }

    async fn get_batch(&self, user_id: Uuid, batch_id: &str) -> StoreResult<Option<Batch>> {
        let row: Option<BatchDb> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {BATCH_COLS} FROM exec_batches WHERE user_id = $1 AND id = $2"
        )))
        .bind(user_id)
        .bind(batch_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(be)?;
        row.map(BatchDb::into_batch).transpose()
    }

    async fn update_batch(
        &self,
        user_id: Uuid,
        batch_id: &str,
        patch: &BatchPatch,
    ) -> StoreResult<()> {
        let mut tx = self.pool.begin().await.map_err(be)?;
        let (state,): (String,) = sqlx::query_as(
            "SELECT state FROM exec_batches WHERE user_id = $1 AND id = $2 FOR UPDATE",
        )
        .bind(user_id)
        .bind(batch_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(be)?
        .ok_or_else(|| StoreError::NotFound(batch_id.into()))?;
        let current = BatchState::parse(&state)
            .ok_or_else(|| be(format!("unknown batch state {state:?}")))?;
        let next = patch.state.unwrap_or(current);
        check_batch_transition(current, next)?;
        sqlx::query("UPDATE exec_batches SET state = $3, error = coalesce($4, error) WHERE user_id = $1 AND id = $2")
            .bind(user_id)
            .bind(batch_id)
            .bind(next.as_str())
            .bind(&patch.error)
            .execute(&mut *tx)
            .await
            .map_err(be)?;
        tx.commit().await.map_err(be)
    }

    async fn list_batches(&self, user_id: Uuid, account_id: Uuid) -> StoreResult<Vec<Batch>> {
        let rows: Vec<BatchDb> = sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {BATCH_COLS} FROM exec_batches WHERE user_id = $1 AND account_id = $2 ORDER BY seq"))).bind(user_id).bind(account_id).fetch_all(&self.pool).await.map_err(be)?;
        rows.into_iter().map(BatchDb::into_batch).collect()
    }

    async fn intents(
        &self,
        user_id: Uuid,
        account_id: Uuid,
        batch_id: Option<&str>,
        unresolved_only: bool,
    ) -> StoreResult<Vec<Intent>> {
        let rows: Vec<IntentDb> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT {INTENT_COLS} FROM exec_intents WHERE user_id = $1 AND account_id = $2 AND ($3::text IS NULL OR batch_id = $3)
             AND (NOT $4 OR state NOT IN ('filled','canceled','rejected')) ORDER BY seq"
        )))
        .bind(user_id)
        .bind(account_id)
        .bind(batch_id)
        .bind(unresolved_only)
        .fetch_all(&self.pool)
        .await
        .map_err(be)?;
        rows.into_iter().map(IntentDb::into_intent).collect()
    }

    async fn update_intent(
        &self,
        user_id: Uuid,
        client_order_id: &str,
        patch: &IntentPatch,
    ) -> StoreResult<()> {
        let mut tx = self.pool.begin().await.map_err(be)?;
        let row: IntentDb = sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT {INTENT_COLS} FROM exec_intents WHERE user_id = $1 AND client_order_id = $2 FOR UPDATE")))
            .bind(user_id)
            .bind(client_order_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(be)?
            .ok_or_else(|| StoreError::NotFound(client_order_id.into()))?;
        let next = apply_intent_patch(&row.into_intent()?, patch, Utc::now())?;
        sqlx::query("UPDATE exec_intents SET state = $3, broker_order_id = $4, filled_qty = $5, filled_avg_price = $6, error = $7, updated_at = $8 WHERE user_id = $1 AND client_order_id = $2")
            .bind(user_id)
            .bind(client_order_id)
            .bind(next.state.as_str())
            .bind(&next.broker_order_id)
            .bind(next.filled_qty)
            .bind(next.filled_avg_price)
            .bind(&next.error)
            .bind(next.updated_at)
            .execute(&mut *tx)
            .await
            .map_err(be)?;
        tx.commit().await.map_err(be)
    }

    async fn record_fill(&self, user_id: Uuid, f: &FillRow) -> StoreResult<bool> {
        if f.qty <= Decimal::ZERO
            || f.price <= Decimal::ZERO
            || f.activity_id.is_empty()
            || f.symbol.is_empty()
        {
            return forbidden("Fill identity, account, symbol and timestamp are required");
        }
        let n = sqlx::query(
            "INSERT INTO exec_fills (activity_id, user_id, account_id, client_order_id, broker_order_id, symbol, side, qty, price, fee_base, occurred_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT (account_id, activity_id) DO NOTHING",
        )
        .bind(&f.activity_id)
        .bind(user_id)
        .bind(f.account_id)
        .bind(&f.client_order_id)
        .bind(&f.broker_order_id)
        .bind(&f.symbol)
        .bind(f.side.as_str())
        .bind(f.qty)
        .bind(f.price)
        .bind(f.fee_base)
        .bind(f.occurred_at)
        .execute(&self.pool)
        .await
        .map_err(be)?
        .rows_affected();
        Ok(n == 1)
    }

    async fn fills(&self, user_id: Uuid, account_id: Uuid) -> StoreResult<Vec<FillRow>> {
        type R = (
            String,
            Option<String>,
            Option<String>,
            String,
            String,
            Decimal,
            Decimal,
            Decimal,
            DateTime<Utc>,
        );
        let rows: Vec<R> = sqlx::query_as(
            "SELECT activity_id, client_order_id, broker_order_id, symbol, side, qty, price, fee_base, occurred_at FROM exec_fills
             WHERE user_id = $1 AND account_id = $2 ORDER BY occurred_at, seq",
        )
        .bind(user_id)
        .bind(account_id)
        .fetch_all(&self.pool)
        .await
        .map_err(be)?;
        rows.into_iter()
            .map(
                |(
                    activity_id,
                    client_order_id,
                    broker_order_id,
                    symbol,
                    side,
                    qty,
                    price,
                    fee_base,
                    occurred_at,
                )| {
                    Ok(FillRow {
                        activity_id,
                        account_id,
                        client_order_id,
                        broker_order_id,
                        symbol,
                        side: side_of(&side)?,
                        qty,
                        price,
                        fee_base,
                        occurred_at,
                    })
                },
            )
            .collect()
    }
}

fn status_str(s: OrderStatus) -> &'static str {
    match s {
        OrderStatus::New => "new",
        OrderStatus::Accepted => "accepted",
        OrderStatus::PartiallyFilled => "partially_filled",
        OrderStatus::Filled => "filled",
        OrderStatus::PendingCancel => "pending_cancel",
        OrderStatus::Canceled => "canceled",
        OrderStatus::Expired => "expired",
        OrderStatus::Rejected => "rejected",
        OrderStatus::Unknown => "unknown",
    }
}

fn status_of(s: &str) -> OrderStatus {
    use OrderStatus::*;
    [
        New,
        Accepted,
        PartiallyFilled,
        Filled,
        PendingCancel,
        Canceled,
        Expired,
        Rejected,
    ]
    .into_iter()
    .find(|v| status_str(*v) == s)
    .unwrap_or(Unknown)
}

#[async_trait]
impl PaperLedgerStore for PgRepo {
    async fn balances(&self, account_id: Uuid) -> Result<Vec<LedgerBalance>> {
        let rows: Vec<(String, Decimal, Option<Decimal>)> = sqlx::query_as(
            "SELECT asset, qty, avg_price FROM paper_ledger WHERE account_id = $1 ORDER BY asset",
        )
        .bind(account_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|(asset, qty, avg_price)| LedgerBalance {
                asset,
                qty,
                avg_price,
            })
            .collect())
    }

    async fn orders(&self, account_id: Uuid) -> Result<Vec<PaperOrder>> {
        type R = (
            String,
            String,
            String,
            String,
            Decimal,
            Decimal,
            Decimal,
            String,
            DateTime<Utc>,
        );
        let rows: Vec<R> = sqlx::query_as("SELECT id, client_order_id, symbol, side, qty, price, fee, status, created_at FROM paper_orders WHERE account_id = $1 ORDER BY seq").bind(account_id).fetch_all(&self.pool).await?;
        rows.into_iter()
            .map(
                |(id, client_order_id, symbol, side, qty, price, fee, status, ts)| {
                    Ok(PaperOrder {
                        id,
                        client_order_id,
                        symbol,
                        side: side_of(&side).map_err(|e| anyhow!("{e}"))?,
                        qty,
                        price,
                        fee,
                        status: status_of(&status),
                        ts,
                    })
                },
            )
            .collect()
    }

    async fn settle(
        &self,
        account_id: Uuid,
        o: &PaperOrder,
        balances: &[LedgerBalance],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let filled_at = (o.status == OrderStatus::Filled).then_some(o.ts);
        let n = sqlx::query(
            "INSERT INTO paper_orders (account_id, client_order_id, id, symbol, side, qty, price, fee, status, created_at, filled_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) ON CONFLICT (account_id, client_order_id) DO NOTHING",
        )
        .bind(account_id)
        .bind(&o.client_order_id)
        .bind(&o.id)
        .bind(&o.symbol)
        .bind(o.side.as_str())
        .bind(o.qty)
        .bind(o.price)
        .bind(o.fee)
        .bind(status_str(o.status))
        .bind(o.ts)
        .bind(filled_at)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n == 0 {
            return Err(anyhow!("duplicate client order id"));
        }
        for b in balances {
            sqlx::query("INSERT INTO paper_ledger (account_id, asset, qty, avg_price) VALUES ($1,$2,$3,$4) ON CONFLICT (account_id, asset) DO UPDATE SET qty = EXCLUDED.qty, avg_price = EXCLUDED.avg_price")
                .bind(account_id)
                .bind(&b.asset)
                .bind(b.qty)
                .bind(b.avg_price)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }
}
