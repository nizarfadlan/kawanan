//! Execution state (sessions, batches, intents, fills): trait, shared transition rules and the in-memory impl.
//!
//! Column semantics follow `store.py` `paper_*`; every row is scoped by `user_id`.

use std::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use parking_lot::Mutex;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::types::Side;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{0}")]
    Forbidden(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("storage backend: {0}")]
    Backend(String),
}

pub type StoreResult<T> = Result<T, StoreError>;

fn forbidden<T>(msg: &str) -> StoreResult<T> {
    Err(StoreError::Forbidden(msg.into()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentState {
    Prepared,
    Submitting,
    Accepted,
    PartiallyFilled,
    Filled,
    CancelPending,
    Canceled,
    Rejected,
    Unknown,
}

impl IntentState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Submitting => "submitting",
            Self::Accepted => "accepted",
            Self::PartiallyFilled => "partially_filled",
            Self::Filled => "filled",
            Self::CancelPending => "cancel_pending",
            Self::Canceled => "canceled",
            Self::Rejected => "rejected",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        use IntentState::*;
        [
            Prepared,
            Submitting,
            Accepted,
            PartiallyFilled,
            Filled,
            CancelPending,
            Canceled,
            Rejected,
            Unknown,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Filled | Self::Canceled | Self::Rejected)
    }

    /// `INTENT_TRANSITIONS` of `store.py`.
    fn allowed(self) -> &'static [IntentState] {
        use IntentState::*;
        match self {
            Prepared => &[Submitting, Canceled],
            Submitting => &[
                Accepted,
                PartiallyFilled,
                Filled,
                CancelPending,
                Canceled,
                Rejected,
                Unknown,
            ],
            Accepted => &[
                PartiallyFilled,
                Filled,
                CancelPending,
                Canceled,
                Rejected,
                Unknown,
            ],
            PartiallyFilled => &[Filled, CancelPending, Canceled, Unknown],
            CancelPending => &[PartiallyFilled, Filled, Canceled, Unknown],
            Unknown => &[
                Accepted,
                PartiallyFilled,
                Filled,
                CancelPending,
                Canceled,
                Rejected,
            ],
            Canceled => &[PartiallyFilled, Filled],
            Rejected => &[PartiallyFilled, Filled],
            Filled => &[],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchState {
    Prepared,
    Executing,
    Compensating,
    Unhedged,
    Complete,
    Failed,
}

impl BatchState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Executing => "executing",
            Self::Compensating => "compensating",
            Self::Unhedged => "unhedged",
            Self::Complete => "complete",
            Self::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        use BatchState::*;
        [
            Prepared,
            Executing,
            Compensating,
            Unhedged,
            Complete,
            Failed,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
    }

    /// `BATCH_TRANSITIONS` of `store.py`.
    fn allowed(self) -> &'static [BatchState] {
        use BatchState::*;
        match self {
            Prepared => &[Executing, Failed],
            Executing => &[Complete, Compensating, Failed, Unhedged],
            Compensating => &[Failed, Unhedged, Complete],
            Unhedged => &[Compensating, Failed, Complete],
            Complete => &[Executing],
            Failed => &[],
        }
    }
}

/// Shared by every `ExecStore` impl (Postgres applies it to the locked row).
pub fn check_intent_transition(from: IntentState, to: IntentState) -> StoreResult<()> {
    if from != to && !from.allowed().contains(&to) {
        return Err(StoreError::Forbidden(format!(
            "Forbidden paper transition: {} -> {}",
            from.as_str(),
            to.as_str()
        )));
    }
    Ok(())
}

pub fn check_batch_transition(from: BatchState, to: BatchState) -> StoreResult<()> {
    if from != to && !from.allowed().contains(&to) {
        return Err(StoreError::Forbidden(format!(
            "Forbidden paper transition: {} -> {}",
            from.as_str(),
            to.as_str()
        )));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SessionRow {
    pub account_id: Uuid,
    pub session_date: NaiveDate,
    pub baseline_equity: Decimal,
    pub halted: bool,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Batch {
    pub id: String,
    pub account_id: Uuid,
    pub portfolio_id: String,
    pub signal_session: NaiveDate,
    pub state: BatchState,
    pub pre_positions: BTreeMap<String, Decimal>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Intent {
    pub client_order_id: String,
    pub batch_id: String,
    pub account_id: Uuid,
    pub symbol: String,
    pub side: Side,
    pub qty: Decimal,
    pub state: IntentState,
    pub broker_order_id: Option<String>,
    pub filled_qty: Decimal,
    pub filled_avg_price: Option<Decimal>,
    pub updated_at: DateTime<Utc>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewIntent {
    pub client_order_id: String,
    pub symbol: String,
    pub side: Side,
    pub qty: Decimal,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IntentPatch {
    pub state: Option<IntentState>,
    pub broker_order_id: Option<String>,
    pub filled_qty: Option<Decimal>,
    pub filled_avg_price: Option<Decimal>,
    /// `Some(None)` clears the error.
    pub error: Option<Option<String>>,
}

impl IntentPatch {
    pub fn state(state: IntentState) -> Self {
        Self {
            state: Some(state),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BatchPatch {
    pub state: Option<BatchState>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct FillRow {
    pub activity_id: String,
    pub account_id: Uuid,
    pub client_order_id: Option<String>,
    pub broker_order_id: Option<String>,
    pub symbol: String,
    pub side: Side,
    pub qty: Decimal,
    pub price: Decimal,
    /// Base-asset commission (crypto spot); zero elsewhere.
    pub fee_base: Decimal,
    pub occurred_at: DateTime<Utc>,
}

/// Validate a patch against the stored row (`_update_paper` of `store.py`) and return the new row.
pub fn apply_intent_patch(
    row: &Intent,
    patch: &IntentPatch,
    now: DateTime<Utc>,
) -> StoreResult<Intent> {
    let state = patch.state.unwrap_or(row.state);
    check_intent_transition(row.state, state)?;
    let filled = patch.filled_qty.unwrap_or(row.filled_qty);
    if filled < Decimal::ZERO || filled < row.filled_qty || filled > row.qty {
        return forbidden("Cumulative fills cannot decrease or exceed ordered quantity");
    }
    if state == IntentState::Prepared && !filled.is_zero() {
        return forbidden("Prepared intents cannot already have fills");
    }
    if state == IntentState::Filled && filled != row.qty {
        return forbidden("Filled status requires the full quantity");
    }
    if state == IntentState::PartiallyFilled && !(filled > Decimal::ZERO && filled < row.qty) {
        return forbidden("Partial status requires a partial quantity");
    }
    if row.state.is_terminal() {
        let price_changed =
            patch.filled_avg_price.is_some() && patch.filled_avg_price != row.filled_avg_price;
        let broker_changed =
            patch.broker_order_id.is_some() && patch.broker_order_id != row.broker_order_id;
        let state_changed = state != row.state;
        let error_changed = patch.error.as_ref().is_some_and(|e| *e != row.error);
        let qty_changed = filled != row.filled_qty;
        let changed =
            price_changed || broker_changed || state_changed || error_changed || qty_changed;
        let late_price = !state_changed
            && !error_changed
            && filled > Decimal::ZERO
            && filled == row.filled_qty
            && (price_changed || broker_changed);
        if changed && filled <= row.filled_qty && !late_price {
            return forbidden("Terminal intents require authoritative fill reconciliation");
        }
    }
    if let (Some(old), Some(new)) = (&row.broker_order_id, &patch.broker_order_id)
        && old != new
    {
        return forbidden("Broker order identity cannot change");
    }
    if let Some(p) = patch.filled_avg_price
        && p <= Decimal::ZERO
    {
        return forbidden("Monetary quantities must be finite and nonnegative");
    }
    let mut next = row.clone();
    next.state = state;
    next.filled_qty = filled;
    if let Some(id) = &patch.broker_order_id {
        next.broker_order_id = Some(id.clone());
    }
    if patch.filled_avg_price.is_some() {
        next.filled_avg_price = patch.filled_avg_price;
    }
    if let Some(e) = &patch.error {
        next.error = e.clone();
    }
    next.updated_at = now;
    Ok(next)
}

/// Validate new intents (`_insert_intents`); `existing` is the stored row with the same client id, if any.
/// Returns `true` when a new row must be inserted, `false` for an idempotent repeat.
pub fn check_new_intent(
    batch_id: &str,
    i: &NewIntent,
    existing: Option<&Intent>,
) -> StoreResult<bool> {
    if i.qty <= Decimal::ZERO {
        return forbidden("Monetary quantities must be finite and nonnegative");
    }
    if i.client_order_id.is_empty() || i.symbol.is_empty() {
        return forbidden("Intent identity and symbol are required");
    }
    if let Some(e) = existing {
        if e.batch_id != batch_id || e.symbol != i.symbol || e.side != i.side || e.qty != i.qty {
            return forbidden("Client order identity already belongs to a different intent");
        }
        return Ok(false);
    }
    Ok(true)
}

/// Released when dropped (Postgres holds an advisory-lock connection in it).
pub type LockGuard = Box<dyn Any + Send>;

#[async_trait]
pub trait ExecStore: Send + Sync {
    /// Non-blocking per-account runner lock; `None` means another runner holds it.
    async fn try_lock(&self, user_id: Uuid, account_id: Uuid) -> StoreResult<Option<LockGuard>>;
    async fn get_session(
        &self,
        user_id: Uuid,
        account_id: Uuid,
        date: NaiveDate,
    ) -> StoreResult<Option<SessionRow>>;
    /// Upsert; `halted` and its first `reason` are monotonic.
    async fn save_session(&self, user_id: Uuid, session: &SessionRow) -> StoreResult<()>;
    /// Atomically create a prepared batch and its intents; `false` when the (account, signal_session) is already claimed.
    async fn claim_batch(
        &self,
        user_id: Uuid,
        batch: &Batch,
        intents: &[NewIntent],
    ) -> StoreResult<bool>;
    async fn append_intents(
        &self,
        user_id: Uuid,
        batch_id: &str,
        intents: &[NewIntent],
    ) -> StoreResult<()>;
    async fn get_batch(&self, user_id: Uuid, batch_id: &str) -> StoreResult<Option<Batch>>;
    async fn update_batch(
        &self,
        user_id: Uuid,
        batch_id: &str,
        patch: &BatchPatch,
    ) -> StoreResult<()>;
    async fn list_batches(&self, user_id: Uuid, account_id: Uuid) -> StoreResult<Vec<Batch>>;
    /// Insertion order; `unresolved_only` excludes filled/canceled/rejected.
    async fn intents(
        &self,
        user_id: Uuid,
        account_id: Uuid,
        batch_id: Option<&str>,
        unresolved_only: bool,
    ) -> StoreResult<Vec<Intent>>;
    async fn update_intent(
        &self,
        user_id: Uuid,
        client_order_id: &str,
        patch: &IntentPatch,
    ) -> StoreResult<()>;
    /// `true` when newly inserted (activity ids are unique).
    async fn record_fill(&self, user_id: Uuid, fill: &FillRow) -> StoreResult<bool>;
    async fn fills(&self, user_id: Uuid, account_id: Uuid) -> StoreResult<Vec<FillRow>>;
}

#[derive(Default)]
struct MemState {
    sessions: HashMap<(Uuid, Uuid, NaiveDate), SessionRow>,
    batches: Vec<(Uuid, Batch)>,
    intents: Vec<(Uuid, Intent)>,
    fills: Vec<(Uuid, FillRow)>,
    locks: HashSet<(Uuid, Uuid)>,
}

#[derive(Clone, Default)]
pub struct MemExecStore(Arc<Mutex<MemState>>);

impl MemExecStore {
    pub fn new() -> Self {
        Self::default()
    }
}

struct MemLock {
    state: Arc<Mutex<MemState>>,
    key: (Uuid, Uuid),
}

impl Drop for MemLock {
    fn drop(&mut self) {
        self.state.lock().locks.remove(&self.key);
    }
}

impl MemState {
    fn insert_intents(
        &mut self,
        user: Uuid,
        account: Uuid,
        batch_id: &str,
        items: &[NewIntent],
        now: DateTime<Utc>,
    ) -> StoreResult<()> {
        // Validate everything first so a bad row leaves nothing behind.
        let mut fresh = Vec::new();
        for i in items {
            let existing = self
                .intents
                .iter()
                .find(|(u, e)| *u == user && e.client_order_id == i.client_order_id)
                .map(|(_, e)| e);
            if check_new_intent(batch_id, i, existing)?
                && !fresh
                    .iter()
                    .any(|f: &&NewIntent| f.client_order_id == i.client_order_id)
            {
                fresh.push(i);
            }
        }
        for i in fresh {
            self.intents.push((
                user,
                Intent {
                    client_order_id: i.client_order_id.clone(),
                    batch_id: batch_id.into(),
                    account_id: account,
                    symbol: i.symbol.clone(),
                    side: i.side,
                    qty: i.qty,
                    state: IntentState::Prepared,
                    broker_order_id: None,
                    filled_qty: Decimal::ZERO,
                    filled_avg_price: None,
                    updated_at: now,
                    error: None,
                },
            ));
        }
        Ok(())
    }
}

#[async_trait]
impl ExecStore for MemExecStore {
    async fn try_lock(&self, user_id: Uuid, account_id: Uuid) -> StoreResult<Option<LockGuard>> {
        let key = (user_id, account_id);
        if !self.0.lock().locks.insert(key) {
            return Ok(None);
        }
        Ok(Some(Box::new(MemLock {
            state: self.0.clone(),
            key,
        })))
    }

    async fn get_session(
        &self,
        user_id: Uuid,
        account_id: Uuid,
        date: NaiveDate,
    ) -> StoreResult<Option<SessionRow>> {
        Ok(self
            .0
            .lock()
            .sessions
            .get(&(user_id, account_id, date))
            .cloned())
    }

    async fn save_session(&self, user_id: Uuid, s: &SessionRow) -> StoreResult<()> {
        if s.baseline_equity <= Decimal::ZERO {
            return forbidden("Monetary quantities must be finite and nonnegative");
        }
        let mut st = self.0.lock();
        match st
            .sessions
            .get_mut(&(user_id, s.account_id, s.session_date))
        {
            Some(old) => {
                // Baseline is fixed at the first observation; halted latches with its first reason.
                if !old.halted {
                    old.halted = s.halted;
                    old.reason = s.reason.clone();
                }
            }
            None => {
                st.sessions
                    .insert((user_id, s.account_id, s.session_date), s.clone());
            }
        }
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
        let mut st = self.0.lock();
        if st.batches.iter().any(|(u, b)| {
            *u == user_id
                && b.account_id == batch.account_id
                && b.signal_session == batch.signal_session
        }) {
            return Ok(false);
        }
        st.insert_intents(user_id, batch.account_id, &batch.id, intents, Utc::now())?;
        st.batches.push((user_id, batch.clone()));
        Ok(true)
    }

    async fn append_intents(
        &self,
        user_id: Uuid,
        batch_id: &str,
        intents: &[NewIntent],
    ) -> StoreResult<()> {
        let mut st = self.0.lock();
        let (account, state) = st
            .batches
            .iter()
            .find(|(u, b)| *u == user_id && b.id == batch_id)
            .map(|(_, b)| (b.account_id, b.state))
            .ok_or_else(|| StoreError::NotFound(batch_id.into()))?;
        if !matches!(
            state,
            BatchState::Executing | BatchState::Compensating | BatchState::Unhedged
        ) {
            return forbidden("Follow-up intents require an active basket");
        }
        st.insert_intents(user_id, account, batch_id, intents, Utc::now())
    }

    async fn get_batch(&self, user_id: Uuid, batch_id: &str) -> StoreResult<Option<Batch>> {
        Ok(self
            .0
            .lock()
            .batches
            .iter()
            .find(|(u, b)| *u == user_id && b.id == batch_id)
            .map(|(_, b)| b.clone()))
    }

    async fn update_batch(
        &self,
        user_id: Uuid,
        batch_id: &str,
        patch: &BatchPatch,
    ) -> StoreResult<()> {
        let mut st = self.0.lock();
        let b = st
            .batches
            .iter_mut()
            .find(|(u, b)| *u == user_id && b.id == batch_id)
            .map(|(_, b)| b)
            .ok_or_else(|| StoreError::NotFound(batch_id.into()))?;
        if let Some(s) = patch.state {
            check_batch_transition(b.state, s)?;
            b.state = s;
        }
        if patch.error.is_some() {
            b.error = patch.error.clone();
        }
        Ok(())
    }

    async fn list_batches(&self, user_id: Uuid, account_id: Uuid) -> StoreResult<Vec<Batch>> {
        Ok(self
            .0
            .lock()
            .batches
            .iter()
            .filter(|(u, b)| *u == user_id && b.account_id == account_id)
            .map(|(_, b)| b.clone())
            .collect())
    }

    async fn intents(
        &self,
        user_id: Uuid,
        account_id: Uuid,
        batch_id: Option<&str>,
        unresolved_only: bool,
    ) -> StoreResult<Vec<Intent>> {
        Ok(self
            .0
            .lock()
            .intents
            .iter()
            .filter(|(u, i)| {
                *u == user_id
                    && i.account_id == account_id
                    && batch_id.is_none_or(|b| i.batch_id == b)
                    && !(unresolved_only && i.state.is_terminal())
            })
            .map(|(_, i)| i.clone())
            .collect())
    }

    async fn update_intent(
        &self,
        user_id: Uuid,
        client_order_id: &str,
        patch: &IntentPatch,
    ) -> StoreResult<()> {
        let mut st = self.0.lock();
        let row = st
            .intents
            .iter_mut()
            .find(|(u, i)| *u == user_id && i.client_order_id == client_order_id)
            .map(|(_, i)| i)
            .ok_or_else(|| StoreError::NotFound(client_order_id.into()))?;
        *row = apply_intent_patch(row, patch, Utc::now())?;
        Ok(())
    }

    async fn record_fill(&self, user_id: Uuid, fill: &FillRow) -> StoreResult<bool> {
        if fill.qty <= Decimal::ZERO
            || fill.price <= Decimal::ZERO
            || fill.activity_id.is_empty()
            || fill.symbol.is_empty()
        {
            return forbidden("Fill identity, account, symbol and timestamp are required");
        }
        let mut st = self.0.lock();
        if st
            .fills
            .iter()
            .any(|(_, f)| f.activity_id == fill.activity_id)
        {
            return Ok(false);
        }
        st.fills.push((user_id, fill.clone()));
        Ok(true)
    }

    async fn fills(&self, user_id: Uuid, account_id: Uuid) -> StoreResult<Vec<FillRow>> {
        let mut rows: Vec<FillRow> = self
            .0
            .lock()
            .fills
            .iter()
            .filter(|(u, f)| *u == user_id && f.account_id == account_id)
            .map(|(_, f)| f.clone())
            .collect();
        rows.sort_by_key(|f| f.occurred_at); // stable: insertion order breaks ties
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn batch(acct: Uuid, id: &str, session: &str) -> Batch {
        Batch {
            id: id.into(),
            account_id: acct,
            portfolio_id: "p".into(),
            signal_session: session.parse().unwrap(),
            state: BatchState::Prepared,
            pre_positions: BTreeMap::new(),
            error: None,
        }
    }

    fn ni(id: &str, qty: &str) -> NewIntent {
        NewIntent {
            client_order_id: id.into(),
            symbol: "SPY".into(),
            side: Side::Buy,
            qty: d(qty),
        }
    }

    #[tokio::test]
    async fn claim_is_unique_per_session_and_idempotent_on_identity() {
        let (s, u, a) = (MemExecStore::new(), Uuid::new_v4(), Uuid::new_v4());
        assert!(
            s.claim_batch(u, &batch(a, "b1", "2026-12-03"), &[ni("c1", "5")])
                .await
                .unwrap()
        );
        assert!(
            !s.claim_batch(u, &batch(a, "b2", "2026-12-03"), &[ni("c2", "5")])
                .await
                .unwrap()
        );
        s.update_batch(
            u,
            "b1",
            &BatchPatch {
                state: Some(BatchState::Executing),
                error: None,
            },
        )
        .await
        .unwrap();
        s.append_intents(u, "b1", &[ni("c1", "5")]).await.unwrap();
        assert_eq!(s.intents(u, a, None, false).await.unwrap().len(), 1);
        assert!(s.append_intents(u, "b1", &[ni("c1", "6")]).await.is_err());
        // Another user sees nothing.
        assert!(s.get_batch(Uuid::new_v4(), "b1").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn transitions_and_fill_bounds_are_enforced() {
        let (s, u, a) = (MemExecStore::new(), Uuid::new_v4(), Uuid::new_v4());
        s.claim_batch(u, &batch(a, "b1", "2026-12-03"), &[ni("c1", "5")])
            .await
            .unwrap();
        assert!(
            s.update_intent(u, "c1", &IntentPatch::state(IntentState::Filled))
                .await
                .is_err()
        );
        s.update_intent(u, "c1", &IntentPatch::state(IntentState::Submitting))
            .await
            .unwrap();
        let over = IntentPatch {
            state: Some(IntentState::Filled),
            filled_qty: Some(d("6")),
            ..Default::default()
        };
        assert!(s.update_intent(u, "c1", &over).await.is_err());
        let partial = IntentPatch {
            state: Some(IntentState::PartiallyFilled),
            filled_qty: Some(d("2")),
            ..Default::default()
        };
        s.update_intent(u, "c1", &partial).await.unwrap();
        let regress = IntentPatch {
            filled_qty: Some(d("1")),
            ..Default::default()
        };
        assert!(s.update_intent(u, "c1", &regress).await.is_err());
        assert!(check_batch_transition(BatchState::Failed, BatchState::Executing).is_err());
    }

    #[tokio::test]
    async fn halt_latches_and_lock_is_exclusive() {
        let (s, u, a) = (MemExecStore::new(), Uuid::new_v4(), Uuid::new_v4());
        let date: NaiveDate = "2026-12-04".parse().unwrap();
        let row = |halted, reason: Option<&str>| SessionRow {
            account_id: a,
            session_date: date,
            baseline_equity: d("100"),
            halted,
            reason: reason.map(Into::into),
        };
        s.save_session(u, &row(true, Some("session_loss_limit")))
            .await
            .unwrap();
        s.save_session(u, &row(false, None)).await.unwrap();
        s.save_session(u, &row(true, Some("basket_failure")))
            .await
            .unwrap();
        let got = s.get_session(u, a, date).await.unwrap().unwrap();
        assert!(got.halted && got.reason.as_deref() == Some("session_loss_limit"));
        let g = s.try_lock(u, a).await.unwrap();
        assert!(g.is_some() && s.try_lock(u, a).await.unwrap().is_none());
        drop(g);
        assert!(s.try_lock(u, a).await.unwrap().is_some());
    }
}
