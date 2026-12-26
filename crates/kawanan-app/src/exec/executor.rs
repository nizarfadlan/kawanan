//! Daily-target executor (port of `paper.py`), generic over `Broker`.
//!
//! No mutation happens without `submit = true`. Fail-closed throughout: any surprise in the
//! account, positions, orders or fills aborts the cycle with `status = "error"`.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, Utc};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use uuid::Uuid;

use super::broker::{Broker, Clock};
use super::calendar::{MarketCalendar, SessionState};
use super::store::*;
use super::types::*;

const WARNING: &str = "Daily target execution: research intrabar stops/TP are not broker-hosted protection; \
                       opening-window fills are not guaranteed auction prices.";
const MAX_QUOTE_AGE_SECONDS: i64 = 60;

#[derive(Clone, Debug)]
pub struct ExecParams {
    pub session_loss_limit: f64,
    pub opening_window_minutes: i64,
    pub poll_seconds: f64,
    pub order_timeout_seconds: f64,
    /// Process-level caps (`portfolio.max_*_exposure`); the hard caps are 50% gross, 10% per symbol.
    pub max_gross_exposure: f64,
    pub max_symbol_exposure: f64,
}

impl Default for ExecParams {
    fn default() -> Self {
        Self {
            session_loss_limit: 0.05,
            opening_window_minutes: 5,
            poll_seconds: 5.0,
            order_timeout_seconds: 60.0,
            max_gross_exposure: 0.5,
            max_symbol_exposure: 0.1,
        }
    }
}

/// The parts of the frozen portfolio artifact the executor needs. Build it from the stored artifact;
/// the executor refuses to run unless `PlanSource::stored` returns an equal value.
#[derive(Clone, Debug, PartialEq)]
pub struct ExecPlan {
    pub id: String,
    pub eligible: bool,
    /// The research run that produced the artifact finished with status `ok`.
    pub research_ok: bool,
    pub is_cash: bool,
    /// (symbol_a, symbol_b) of every pair member; hedge ratios must survive lot rounding.
    pub pairs: Vec<(String, String)>,
    pub max_gross_exposure: f64,
    pub max_symbol_exposure: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Targets {
    pub weights: BTreeMap<String, f64>,
    pub symbols: Vec<String>,
}

#[async_trait]
pub trait PlanSource: Send + Sync {
    async fn stored(&self, plan_id: &str) -> Result<Option<ExecPlan>>;
    /// Replay the frozen plan on fresh completed bars (verifying provenance) and return target weights.
    /// `extra_symbols` are currently held symbols whose bars must be loaded too.
    async fn targets(
        &self,
        plan: &ExecPlan,
        now: DateTime<Utc>,
        signal_session: NaiveDate,
        extra_symbols: &[String],
    ) -> Result<Targets>;
}

pub struct ExecCtx {
    pub user_id: Uuid,
    pub account_id: Uuid,
    pub broker: Arc<dyn Broker>,
    pub store: Arc<dyn ExecStore>,
    pub plans: Arc<dyn PlanSource>,
    pub calendar: Arc<dyn MarketCalendar>,
    pub clock: Arc<dyn Clock>,
    pub params: ExecParams,
    /// `broker_accounts.live_enabled`.
    pub live_enabled: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    /// Maps to HTTP 403.
    #[error("live trading is not enabled for this account")]
    LiveNotEnabled,
}

#[derive(Serialize)]
pub struct ExecResult {
    pub mode: &'static str,
    pub status: String,
    pub orders: Vec<Intent>,
    pub fills: Vec<FillRow>,
    pub reasons: Vec<String>,
    pub halted: bool,
    pub unresolved_risk: Vec<Value>,
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub portfolio_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_date: Option<NaiveDate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal_session: Option<NaiveDate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_positions: Option<BTreeMap<String, Decimal>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realized_pnl: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account_equity: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unrealized_pnl: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_pnl: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_return: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual_exposures: Option<BTreeMap<String, f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intended_exposures: Option<BTreeMap<String, f64>>,
}

impl ExecResult {
    fn new(submit: bool) -> Self {
        Self {
            mode: if submit { "submit" } else { "preview" },
            status: "error".into(),
            orders: vec![],
            fills: vec![],
            reasons: vec![],
            halted: false,
            unresolved_risk: vec![],
            warnings: vec![WARNING.into()],
            portfolio_id: None,
            account_id: None,
            session_date: None,
            signal_session: None,
            actual_positions: None,
            realized_pnl: None,
            account_equity: None,
            unrealized_pnl: None,
            session_pnl: None,
            session_return: None,
            actual_exposures: None,
            intended_exposures: None,
        }
    }
}

enum CycleError {
    /// Message is safe to show: it never contains broker payloads.
    Safety(String),
    Other(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for CycleError {
    fn from(e: E) -> Self {
        CycleError::Other(e.into())
    }
}

type CResult<T> = Result<T, CycleError>;

fn safety<T>(msg: impl Into<String>) -> CResult<T> {
    Err(CycleError::Safety(msg.into()))
}

fn f(d: Decimal) -> f64 {
    d.to_f64().unwrap_or(f64::NAN)
}

fn dec_of(x: f64) -> Decimal {
    Decimal::from_str(&x.to_string()).unwrap_or_default()
}

fn positive(d: Decimal) -> CResult<Decimal> {
    if d <= Decimal::ZERO {
        safety("invalid broker number")
    } else {
        Ok(d)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Reduce,
    Increase,
}

/// Entry point: reconcile and project one cycle. `Err` only for the live-trading gate.
pub async fn run_cycle(
    ctx: &ExecCtx,
    plan: &ExecPlan,
    submit: bool,
) -> Result<ExecResult, ExecError> {
    if submit && ctx.broker.environment() == Env::Live && !ctx.live_enabled {
        return Err(ExecError::LiveNotEnabled);
    }
    let mut result = ExecResult::new(submit);
    let _guard = if submit {
        match ctx.store.try_lock(ctx.user_id, ctx.account_id).await {
            Ok(Some(g)) => Some(g),
            Ok(None) => {
                result.status = "runner_busy".into();
                return Ok(result);
            }
            Err(e) => {
                tracing::warn!("exec lock unavailable: {e}");
                result.reasons.push("cycle unavailable".into());
                return Ok(result);
            }
        }
    } else {
        None
    };
    match cycle(ctx, plan, submit, &mut result).await {
        Ok(()) => {}
        Err(e) => {
            result.status = "error".into();
            match e {
                CycleError::Safety(m) => result.reasons.push(m),
                CycleError::Other(e) => {
                    tracing::warn!("exec cycle failed: {e:#}");
                    result.reasons.push("cycle unavailable".into());
                }
            }
            result.unresolved_risk = result
                .orders
                .iter()
                .filter(|i| submit && !i.state.is_terminal() && i.state != IntentState::Prepared)
                .map(|i| json!({"client_order_id": i.client_order_id, "symbol": i.symbol, "state": i.state}))
                .collect();
        }
    }
    Ok(result)
}

fn merge(intent: &mut Intent, p: &IntentPatch) {
    if let Some(s) = p.state {
        intent.state = s;
    }
    if let Some(id) = &p.broker_order_id {
        intent.broker_order_id = Some(id.clone());
    }
    if let Some(q) = p.filled_qty {
        intent.filled_qty = q;
    }
    if p.filled_avg_price.is_some() {
        intent.filled_avg_price = p.filled_avg_price;
    }
    if let Some(e) = &p.error {
        intent.error = e.clone();
    }
}

fn order_patch(intent: &Intent, order: Option<&BrokerOrder>) -> CResult<IntentPatch> {
    let Some(o) = order else {
        return Ok(IntentPatch {
            state: Some(IntentState::Unknown),
            error: Some(Some(
                "order lookup absent; submission outcome unresolved".into(),
            )),
            ..Default::default()
        });
    };
    if o.client_order_id
        .as_ref()
        .is_some_and(|c| *c != intent.client_order_id)
        || o.symbol != intent.symbol
        || o.side != intent.side
        || o.qty != intent.qty
    {
        return safety("broker order identity mismatch");
    }
    let filled = o.filled_qty;
    if filled < intent.filled_qty || filled > intent.qty || filled < Decimal::ZERO {
        return safety("broker cumulative fill regressed or exceeds order");
    }
    let mut state = match o.status {
        OrderStatus::New | OrderStatus::Accepted => IntentState::Accepted,
        OrderStatus::PartiallyFilled => IntentState::PartiallyFilled,
        OrderStatus::Filled => IntentState::Filled,
        OrderStatus::PendingCancel => IntentState::CancelPending,
        OrderStatus::Canceled | OrderStatus::Expired => IntentState::Canceled,
        OrderStatus::Rejected => IntentState::Rejected,
        OrderStatus::Unknown => IntentState::Unknown,
    };
    if state == IntentState::Accepted && intent.state == IntentState::CancelPending {
        state = IntentState::CancelPending;
    } else if state == IntentState::Accepted && !filled.is_zero() {
        state = IntentState::PartiallyFilled;
    }
    if intent.state.is_terminal() && filled == intent.filled_qty {
        state = intent.state;
    }
    if state == IntentState::Filled && filled != intent.qty {
        return safety("inconsistent terminal fill");
    }
    if let (false, Some(p)) = (filled.is_zero(), o.filled_avg_price)
        && p <= Decimal::ZERO
    {
        return safety("invalid broker number");
    }
    Ok(IntentPatch {
        state: Some(state),
        broker_order_id: Some(o.id.clone()),
        filled_qty: Some(filled),
        filled_avg_price: o.filled_avg_price,
        error: Some(
            (state == IntentState::Unknown).then(|| "unrecognized broker order state".to_string()),
        ),
    })
}

async fn positions_map(ctx: &ExecCtx, rows: &[Position]) -> CResult<BTreeMap<String, Decimal>> {
    let mut out = BTreeMap::new();
    for r in rows {
        if r.symbol.is_empty() || out.contains_key(&r.symbol) {
            return safety("unexpected position quantity");
        }
        // Whole-share markets (IDX lots) cannot hold fractions; crypto may hold dust below the step.
        if !r.qty.fract().is_zero() && ctx.broker.rules(&r.symbol).await?.qty_step >= Decimal::ONE {
            return safety("unexpected position quantity");
        }
        if r.qty < Decimal::ZERO {
            return safety("short positions are not supported");
        }
        out.insert(r.symbol.clone(), r.qty);
    }
    out.retain(|_, q| !q.is_zero());
    Ok(out)
}

/// FIFO ledger over app-owned fills: net positions and realized P&L. Base-asset commission
/// reduces the quantity a buy delivers.
fn ledger(fills: &[FillRow]) -> (BTreeMap<String, Decimal>, Decimal) {
    let mut quantities: BTreeMap<String, Decimal> = BTreeMap::new();
    let mut lots: BTreeMap<String, VecDeque<(Decimal, Decimal)>> = BTreeMap::new();
    let mut realized = Decimal::ZERO;
    for fill in fills {
        let net = if fill.side == Side::Buy {
            fill.qty - fill.fee_base
        } else {
            fill.qty
        };
        let mut qty = net * fill.side.sign();
        *quantities.entry(fill.symbol.clone()).or_default() += qty;
        let queue = lots.entry(fill.symbol.clone()).or_default();
        while !qty.is_zero()
            && queue
                .front()
                .is_some_and(|(p, _)| (*p > Decimal::ZERO) != (qty > Decimal::ZERO))
        {
            let (prior, entry) = queue.pop_front().expect("front checked");
            let closed = qty.abs().min(prior.abs());
            realized += closed
                * (fill.price - entry)
                * if prior > Decimal::ZERO {
                    Decimal::ONE
                } else {
                    Decimal::NEGATIVE_ONE
                };
            let remaining = prior + if qty > Decimal::ZERO { closed } else { -closed };
            qty += if qty < Decimal::ZERO { closed } else { -closed };
            if !remaining.is_zero() {
                queue.push_front((remaining, entry));
            }
        }
        if !qty.is_zero() {
            queue.push_back((qty, fill.price));
        }
    }
    quantities.retain(|_, q| !q.is_zero());
    (quantities, realized)
}

async fn reconcile(ctx: &ExecCtx, submit: bool) -> CResult<(Vec<Intent>, Vec<FillRow>)> {
    let mut intents = ctx
        .store
        .intents(ctx.user_id, ctx.account_id, None, false)
        .await?;
    for intent in intents.iter_mut() {
        if intent.state == IntentState::Prepared
            || (intent.state.is_terminal() && intent.broker_order_id.is_none())
        {
            continue;
        }
        let order = ctx
            .broker
            .order_by_client_id(
                &intent.symbol,
                &intent.client_order_id,
                intent.broker_order_id.as_deref(),
            )
            .await?;
        let patch = order_patch(intent, order.as_ref())?;
        if submit {
            ctx.store
                .update_intent(ctx.user_id, &intent.client_order_id, &patch)
                .await?;
        }
        merge(intent, &patch);
    }
    let fills = collect_fills(ctx, &intents, submit).await?;
    Ok((intents, fills))
}

async fn collect_fills(ctx: &ExecCtx, intents: &[Intent], submit: bool) -> CResult<Vec<FillRow>> {
    let by_order: BTreeMap<&str, &Intent> = intents
        .iter()
        .filter_map(|i| i.broker_order_id.as_deref().map(|b| (b, i)))
        .collect();
    let by_client: BTreeMap<&str, &Intent> = intents
        .iter()
        .map(|i| (i.client_order_id.as_str(), i))
        .collect();
    let mut known: BTreeMap<String, FillRow> = ctx
        .store
        .fills(ctx.user_id, ctx.account_id)
        .await?
        .into_iter()
        .map(|r| (r.activity_id.clone(), r))
        .collect();
    let symbols: Vec<String> = intents
        .iter()
        .map(|i| i.symbol.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let activities = if symbols.is_empty() {
        vec![]
    } else {
        ctx.broker.fills(&symbols, None).await?
    };
    for a in activities {
        let intent = by_order
            .get(a.order_id.as_str())
            .or_else(|| a.client_order_id.as_deref().and_then(|c| by_client.get(c)))
            .copied();
        let Some(intent) = intent else {
            return safety("external fill activity in dedicated account");
        };
        positive(a.qty)?;
        positive(a.price)?;
        if a.fee_base < Decimal::ZERO || a.fee_base >= a.qty {
            return safety("invalid broker number");
        }
        if a.symbol != intent.symbol || a.side != intent.side {
            return safety("fill identity mismatch");
        }
        let row = FillRow {
            activity_id: a.activity_id,
            account_id: ctx.account_id,
            client_order_id: Some(intent.client_order_id.clone()),
            broker_order_id: Some(a.order_id),
            symbol: a.symbol,
            side: a.side,
            qty: a.qty,
            price: a.price,
            fee_base: a.fee_base,
            occurred_at: a.ts,
        };
        if submit {
            ctx.store.record_fill(ctx.user_id, &row).await?;
        }
        known.entry(row.activity_id.clone()).or_insert(row);
    }
    let mut totals: BTreeMap<&str, Decimal> = BTreeMap::new();
    for fill in known.values() {
        *totals
            .entry(fill.client_order_id.as_deref().unwrap_or(""))
            .or_default() += fill.qty;
    }
    if totals
        .iter()
        .any(|(c, q)| by_client.get(c).is_none_or(|i| *q > i.qty))
    {
        return safety("fill activities exceed app order quantities");
    }
    let mut out: Vec<FillRow> = known.into_values().collect();
    out.sort_by(|a, b| (a.occurred_at, &a.activity_id).cmp(&(b.occurred_at, &b.activity_id)));
    Ok(out)
}

async fn quotes(
    ctx: &ExecCtx,
    symbols: &[String],
    now: DateTime<Utc>,
) -> CResult<BTreeMap<String, (Decimal, Decimal)>> {
    let mut out = BTreeMap::new();
    for s in symbols {
        let q = ctx.broker.quote(s).await?;
        positive(q.bid)?;
        positive(q.ask)?;
        let age = (now - q.ts).num_seconds();
        if q.ask < q.bid || !(0..=MAX_QUOTE_AGE_SECONDS).contains(&age) {
            return safety("stale, future or crossed quote");
        }
        out.insert(s.clone(), (q.bid, q.ask));
    }
    Ok(out)
}

fn hex8(bytes: &[u8]) -> String {
    bytes.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

/// `kwn-<8 hex batch>-<leg>-<8 hex sha256(symbol|side|qty)>`: <= 36 chars of `[A-Za-z0-9-]`.
pub fn client_order_id(
    batch_id: &str,
    leg: usize,
    symbol: &str,
    side: Side,
    qty: Decimal,
) -> String {
    let h = Sha256::digest(format!("{symbol}|{}|{}", side.as_str(), qty.normalize()));
    format!(
        "kwn-{}-{leg}-{}",
        &batch_id[..8.min(batch_id.len())],
        hex8(&h)
    )
}

fn batch_id_for(account: Uuid, plan_id: &str, signal: NaiveDate) -> String {
    let h = Sha256::digest(format!("{account}|{plan_id}|{signal}|basket"));
    h.iter().take(16).map(|b| format!("{b:02x}")).collect()
}

fn prepared(ctx: &ExecCtx, batch_id: &str, leg: usize, symbol: &str, delta: Decimal) -> Intent {
    let side = if delta > Decimal::ZERO {
        Side::Buy
    } else {
        Side::Sell
    };
    let qty = delta.abs();
    Intent {
        client_order_id: client_order_id(batch_id, leg, symbol, side, qty),
        batch_id: batch_id.into(),
        account_id: ctx.account_id,
        symbol: symbol.into(),
        side,
        qty,
        state: IntentState::Prepared,
        broker_order_id: None,
        filled_qty: Decimal::ZERO,
        filled_avg_price: None,
        updated_at: ctx.clock.now(),
        error: None,
    }
}

fn new_intent(i: &Intent) -> NewIntent {
    NewIntent {
        client_order_id: i.client_order_id.clone(),
        symbol: i.symbol.clone(),
        side: i.side,
        qty: i.qty,
    }
}

async fn lookup(ctx: &ExecCtx, i: &Intent) -> Option<BrokerOrder> {
    // A read failure and "not found" both leave a previous submit outcome uncertain.
    ctx.broker
        .order_by_client_id(&i.symbol, &i.client_order_id, i.broker_order_id.as_deref())
        .await
        .ok()
        .flatten()
}

async fn set_state(ctx: &ExecCtx, i: &mut Intent, patch: IntentPatch) -> CResult<()> {
    ctx.store
        .update_intent(ctx.user_id, &i.client_order_id, &patch)
        .await?;
    merge(i, &patch);
    Ok(())
}

/// Submit one prepared intent and follow it to a terminal/unknown state. `true` only if fully filled.
async fn execute(ctx: &ExecCtx, intent: &mut Intent) -> CResult<bool> {
    set_state(ctx, intent, IntentPatch::state(IntentState::Submitting)).await?;
    let request = match build_request(ctx, intent).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("pre-trade data unavailable: {e:#}");
            let patch = IntentPatch {
                state: Some(IntentState::Rejected),
                error: Some(Some("pre-trade data unavailable".into())),
                ..Default::default()
            };
            set_state(ctx, intent, patch).await?;
            return Ok(false);
        }
    };
    let order = match ctx.broker.submit(&request).await {
        Ok(o) => Some(o),
        Err(SubmitError::Rejected(code)) => {
            let patch = IntentPatch {
                state: Some(IntentState::Rejected),
                error: Some(Some(format!("broker rejected order ({code})"))),
                ..Default::default()
            };
            set_state(ctx, intent, patch).await?;
            return Ok(false);
        }
        Err(SubmitError::Uncertain(_)) => lookup(ctx, intent).await,
    };
    let patch = order_patch(intent, order.as_ref())?;
    set_state(ctx, intent, patch).await?;
    let settled = |s: IntentState| s.is_terminal() || s == IntentState::Unknown;
    let deadline =
        Instant::now() + Duration::from_secs_f64(ctx.params.order_timeout_seconds.max(0.0));
    while !settled(intent.state) && Instant::now() < deadline {
        let wait = Duration::from_secs_f64(ctx.params.poll_seconds.max(0.0))
            .min(deadline.saturating_duration_since(Instant::now()));
        tokio::time::sleep(wait).await;
        let patch = order_patch(intent, lookup(ctx, intent).await.as_ref())?;
        set_state(ctx, intent, patch).await?;
    }
    if !settled(intent.state) {
        set_state(ctx, intent, IntentPatch::state(IntentState::CancelPending)).await?;
        // A cancel acknowledgement never establishes the final order state.
        let _ = ctx
            .broker
            .cancel(
                &intent.symbol,
                &intent.client_order_id,
                intent.broker_order_id.as_deref().unwrap_or(""),
            )
            .await;
        let patch = order_patch(intent, lookup(ctx, intent).await.as_ref())?;
        set_state(ctx, intent, patch).await?;
    }
    Ok(intent.state == IntentState::Filled)
}

async fn build_request(ctx: &ExecCtx, i: &Intent) -> Result<OrderRequest> {
    let rules = ctx.broker.rules(&i.symbol).await?;
    let (order_type, limit_price) = if rules.limit_orders {
        let q = ctx.broker.quote(&i.symbol).await?;
        let touch = if i.side == Side::Buy { q.ask } else { q.bid };
        (
            OrderType::Limit,
            Some(rules.price_tick.round(touch, i.side)),
        )
    } else {
        (OrderType::Market, None)
    };
    Ok(OrderRequest {
        client_order_id: i.client_order_id.clone(),
        symbol: i.symbol.clone(),
        side: i.side,
        qty: i.qty,
        order_type,
        limit_price,
    })
}

struct Limits {
    gross: f64,
    symbol: f64,
}

async fn cycle(
    ctx: &ExecCtx,
    plan: &ExecPlan,
    submit: bool,
    result: &mut ExecResult,
) -> CResult<()> {
    result.portfolio_id = Some(plan.id.clone());
    if !(plan.eligible || (plan.is_cash && plan.research_ok)) {
        return safety("portfolio must be completed eligible research");
    }
    if ctx.plans.stored(&plan.id).await?.as_ref() != Some(plan) {
        return safety("portfolio is not the immutable stored research artifact");
    }
    if !plan.research_ok {
        return safety("portfolio research run is not complete");
    }
    let account = ctx.broker.account().await?;
    if !account.can_trade {
        return safety("account is not active and unblocked");
    }
    let equity = positive(account.equity)?;
    let mut baseline = positive(account.baseline_equity.unwrap_or_default())?;
    if account.cash < Decimal::ZERO {
        return safety("invalid account cash");
    }
    let now = ctx.clock.now();
    let session_date = ctx.calendar.session_date(now);
    let signal_session = ctx.calendar.signal_session(now);
    result.account_id = Some(ctx.account_id);
    result.session_date = Some(session_date);
    result.signal_session = Some(signal_session);

    let (mut intents, fills) = reconcile(ctx, submit).await?;
    result.fills = fills.clone();
    let (owned, realized) = ledger(&fills);
    let position_rows = ctx.broker.positions().await?;
    let positions = positions_map(ctx, &position_rows).await?;
    let unrealized = position_rows
        .iter()
        .map(|r| r.unrealized_pnl)
        .sum::<Option<Decimal>>();
    result.actual_positions = Some(positions.clone());
    result.realized_pnl = Some(realized);
    result.account_equity = Some(equity);
    result.unrealized_pnl = unrealized;
    if positions != owned {
        return safety("positions do not reconcile to app-owned fills; external interference");
    }
    let watch: Vec<String> = intents
        .iter()
        .map(|i| i.symbol.clone())
        .chain(positions.keys().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let open_orders = ctx.broker.open_orders(&watch).await?;
    let known: HashSet<String> = intents
        .iter()
        .flat_map(|i| {
            [
                Some(i.client_order_id.clone()),
                Some(ctx.broker.wire_client_id(&i.client_order_id)),
                i.broker_order_id.clone(),
            ]
        })
        .flatten()
        .collect();
    if open_orders.iter().any(|o| {
        !(o.client_order_id
            .as_ref()
            .is_some_and(|c| known.contains(c))
            || known.contains(&o.id))
    }) {
        return safety("external open orders in dedicated account");
    }

    let stored_session = ctx
        .store
        .get_session(ctx.user_id, ctx.account_id, session_date)
        .await?;
    if let Some(s) = &stored_session {
        baseline = s.baseline_equity;
    }
    let loss = equity / baseline - Decimal::ONE;
    let halted = stored_session.as_ref().is_some_and(|s| s.halted)
        || loss <= -dec_of(ctx.params.session_loss_limit);
    let mut session_row = SessionRow {
        account_id: ctx.account_id,
        session_date,
        baseline_equity: baseline,
        halted,
        reason: stored_session
            .and_then(|s| s.reason)
            .or_else(|| halted.then(|| "session_loss_limit".to_string())),
    };
    result.halted = halted;
    result.session_pnl = Some(equity - baseline);
    result.session_return = Some(f(loss));
    if submit {
        ctx.store.save_session(ctx.user_id, &session_row).await?;
    }
    let mut unresolved: Vec<Intent> = intents
        .iter()
        .filter(|i| !i.state.is_terminal())
        .cloned()
        .collect();
    if halted && submit {
        for i in &unresolved {
            let qty = i.qty - i.filled_qty;
            let signed = qty * i.side.sign();
            let held = positions.get(&i.symbol).copied().unwrap_or_default();
            let after = held + signed;
            if (after.abs() > held.abs() || held * after < Decimal::ZERO)
                && let Some(broker_id) = &i.broker_order_id
            {
                ctx.store
                    .update_intent(
                        ctx.user_id,
                        &i.client_order_id,
                        &IntentPatch::state(IntentState::CancelPending),
                    )
                    .await?;
                ctx.broker
                    .cancel(&i.symbol, &i.client_order_id, broker_id)
                    .await?;
            }
        }
        intents = reconcile(ctx, submit).await?.0;
        unresolved = intents
            .iter()
            .filter(|i| !i.state.is_terminal())
            .cloned()
            .collect();
    }

    let session = ctx.calendar.session(now);
    for batch_id in intents
        .iter()
        .map(|i| i.batch_id.clone())
        .collect::<BTreeSet<_>>()
    {
        let prior = ctx
            .store
            .get_batch(ctx.user_id, &batch_id)
            .await?
            .ok_or_else(|| CycleError::Other(anyhow::anyhow!("batch {batch_id} missing")))?;
        if matches!(
            prior.state,
            BatchState::Prepared
                | BatchState::Executing
                | BatchState::Compensating
                | BatchState::Unhedged
        ) {
            if submit && matches!(session, SessionState::Open { .. }) {
                return compensate(ctx, &prior, &mut session_row, result).await;
            }
            result.status = "unresolved".into();
            result.unresolved_risk = vec![json!({"batch_id": batch_id, "state": prior.state})];
            return Ok(());
        }
    }
    if !unresolved.is_empty() || !open_orders.is_empty() {
        result.status = "unresolved".into();
        result.unresolved_risk = unresolved
            .iter()
            .map(|i| json!({"client_order_id": i.client_order_id, "state": i.state}))
            .collect();
        return Ok(());
    }
    let SessionState::Open { open_at } = session else {
        result.status = "market_closed".into();
        return Ok(());
    };

    let targets = ctx
        .plans
        .targets(
            plan,
            now,
            signal_session,
            &positions.keys().cloned().collect::<Vec<_>>(),
        )
        .await?;
    let symbols: Vec<String> = targets
        .symbols
        .iter()
        .chain(positions.keys())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let q = quotes(ctx, &symbols, now).await?;
    let mut exposures = BTreeMap::new();
    for (s, qty) in &positions {
        exposures.insert(s.clone(), f(*qty * q[s].1 / equity));
    }
    result.actual_exposures = Some(exposures);
    let limits = Limits {
        gross: 0.5f64
            .min(plan.max_gross_exposure)
            .min(ctx.params.max_gross_exposure),
        symbol: 0.1f64
            .min(plan.max_symbol_exposure)
            .min(ctx.params.max_symbol_exposure),
    };
    if targets.weights.values().any(|w| !w.is_finite()) {
        return safety("invalid target weight");
    }
    if targets.weights.values().any(|w| *w < -1e-12) {
        return safety(format!(
            "short targets are not supported on {}",
            ctx.broker.venue().as_str()
        ));
    }
    let gross: f64 = targets.weights.values().sum();
    let scale = targets
        .weights
        .values()
        .filter(|w| **w > 0.0)
        .map(|w| limits.symbol / w)
        .chain([
            1.0,
            if gross > 0.0 {
                limits.gross / gross
            } else {
                1.0
            },
        ])
        .fold(f64::INFINITY, f64::min);
    let weights: BTreeMap<String, f64> = targets
        .weights
        .iter()
        .map(|(s, w)| (s.clone(), w.max(0.0) * scale))
        .collect();

    let mut rules = BTreeMap::new();
    for s in &symbols {
        rules.insert(s.clone(), ctx.broker.rules(s).await?);
    }
    let window = ChronoDuration::minutes(ctx.params.opening_window_minutes.clamp(0, 5));
    let in_window = now < open_at + window;
    let mut desired: BTreeMap<String, Decimal> = BTreeMap::new();
    for s in &symbols {
        let r = &rules[s];
        let held = positions.get(s).copied().unwrap_or_default();
        let ask = q[s].1;
        let target = r.round_qty(dec_of(weights.get(s).copied().unwrap_or(0.0)) * equity / ask);
        let mut want = if halted || !in_window {
            if held > Decimal::ZERO && target > Decimal::ZERO {
                held.min(target)
            } else {
                Decimal::ZERO
            }
        } else {
            target
        };
        // Skip changes too small to be a valid order instead of sending one the venue will reject.
        if (want - held).abs() * ask < r.min_notional {
            want = held;
        }
        if want > held && !r.tradable {
            return safety("untradable allocation");
        }
        desired.insert(s.clone(), want);
    }
    for (a, b) in &plan.pairs {
        let legs = [a, b];
        let opening = legs.iter().any(|s| {
            desired.get(*s).copied().unwrap_or_default()
                > positions.get(*s).copied().unwrap_or_default()
        });
        if !opening {
            continue;
        }
        let weights_ab: Vec<f64> = legs
            .iter()
            .map(|s| weights.get(*s).copied().unwrap_or(0.0))
            .collect();
        let total: f64 = weights_ab.iter().sum();
        let amounts: Vec<f64> = legs
            .iter()
            .map(|s| {
                f(desired.get(*s).copied().unwrap_or_default()
                    * q.get(*s).map_or(Decimal::ZERO, |x| x.1)
                    / equity)
            })
            .collect();
        let rounded: f64 = amounts.iter().sum();
        if total > 0.0
            && (rounded == 0.0
                || weights_ab
                    .iter()
                    .zip(&amounts)
                    .any(|(w, a)| *w > 0.0 && *a == 0.0)
                || weights_ab
                    .iter()
                    .zip(&amounts)
                    .map(|(w, a)| (w / total - a / rounded).abs())
                    .sum::<f64>()
                    > 0.05)
        {
            return safety("pair lot rounding distorts hedge");
        }
    }
    let buy_cost: Decimal = symbols
        .iter()
        .map(|s| {
            (desired[s] - positions.get(s).copied().unwrap_or_default()).max(Decimal::ZERO) * q[s].1
        })
        .sum();
    if buy_cost > account.cash.min(equity) {
        return safety("cash budget insufficient; no leveraged buying power");
    }
    result.intended_exposures = Some(
        symbols
            .iter()
            .map(|s| (s.clone(), f(desired[s] * q[s].1 / equity)))
            .collect(),
    );

    let batch_id = batch_id_for(ctx.account_id, &plan.id, signal_session);
    let batch = Batch {
        id: batch_id.clone(),
        account_id: ctx.account_id,
        portfolio_id: plan.id.clone(),
        signal_session,
        state: BatchState::Prepared,
        pre_positions: positions.clone(),
        error: None,
    };
    let mut orders: Vec<(Intent, Stage)> = vec![];
    for s in &symbols {
        let held = positions.get(s).copied().unwrap_or_default();
        if desired[s] < held {
            orders.push((
                prepared(ctx, &batch_id, orders.len(), s, desired[s] - held),
                Stage::Reduce,
            ));
        }
    }
    for s in &symbols {
        let held = positions.get(s).copied().unwrap_or_default();
        if desired[s] > held {
            orders.push((
                prepared(ctx, &batch_id, orders.len(), s, desired[s] - held),
                Stage::Increase,
            ));
        }
    }
    result.orders = orders.iter().map(|(i, _)| i.clone()).collect();
    if !submit {
        result.status = if in_window {
            "preview"
        } else {
            "missed_window"
        }
        .into();
        return Ok(());
    }
    if let Some(existing) = ctx.store.get_batch(ctx.user_id, &batch_id).await?
        && existing.state == BatchState::Complete
    {
        return correct_caps(
            ctx,
            &existing,
            &mut session_row,
            result,
            &positions,
            &q,
            equity,
            &limits,
        )
        .await;
    }
    if !in_window && orders.is_empty() {
        result.status = "missed_window".into();
        return Ok(());
    }
    let news: Vec<NewIntent> = orders.iter().map(|(i, _)| new_intent(i)).collect();
    if !ctx.store.claim_batch(ctx.user_id, &batch, &news).await? {
        result.status = "already_claimed".into();
        result.orders = vec![];
        return Ok(());
    }
    ctx.store
        .update_batch(
            ctx.user_id,
            &batch_id,
            &BatchPatch {
                state: Some(BatchState::Executing),
                error: None,
            },
        )
        .await?;
    let claimed = Batch {
        state: BatchState::Executing,
        ..batch
    };
    for idx in 0..orders.len() {
        let stage = orders[idx].1;
        if stage == Stage::Increase
            && !increase_allowed(ctx, &orders[idx].0, &symbols, open_at, baseline, &limits).await?
        {
            sync_orders(result, &orders);
            return compensate(ctx, &claimed, &mut session_row, result).await;
        }
        let filled = execute(ctx, &mut orders[idx].0).await?;
        sync_orders(result, &orders);
        if !filled {
            return compensate(ctx, &claimed, &mut session_row, result).await;
        }
    }
    let (_, fills) = reconcile(ctx, true).await?;
    let actual = positions_map(ctx, &ctx.broker.positions().await?).await?;
    let (owned, realized) = ledger(&fills);
    result.fills = fills;
    result.realized_pnl = Some(realized);
    result.actual_positions = Some(actual.clone());
    let wanted: BTreeMap<String, Decimal> = desired
        .iter()
        .filter(|(_, q)| !q.is_zero())
        .map(|(s, q)| (s.clone(), *q))
        .collect();
    if actual != owned || actual != wanted {
        return compensate(ctx, &claimed, &mut session_row, result).await;
    }
    let fresh_equity = positive(ctx.broker.account().await?.equity)?;
    let actual_symbols: Vec<String> = actual.keys().cloned().collect();
    let fresh = quotes(ctx, &actual_symbols, ctx.clock.now()).await?;
    let weights_now: BTreeMap<String, f64> = actual
        .iter()
        .map(|(s, qty)| (s.clone(), f(*qty * fresh[s].1 / fresh_equity)))
        .collect();
    let breach = weights_now.values().sum::<f64>() > limits.gross
        || weights_now.values().any(|w| *w > limits.symbol);
    result.actual_exposures = Some(weights_now);
    if breach {
        return compensate(ctx, &claimed, &mut session_row, result).await;
    }
    ctx.store
        .update_batch(
            ctx.user_id,
            &batch_id,
            &BatchPatch {
                state: Some(BatchState::Complete),
                error: None,
            },
        )
        .await?;
    result.status = "complete".into();
    Ok(())
}

fn sync_orders(result: &mut ExecResult, orders: &[(Intent, Stage)]) {
    result.orders = orders.iter().map(|(i, _)| i.clone()).collect();
}

/// Pre-trade checks for a position-increasing order against a fresh account/quote snapshot.
async fn increase_allowed(
    ctx: &ExecCtx,
    intent: &Intent,
    symbols: &[String],
    open_at: DateTime<Utc>,
    baseline: Decimal,
    limits: &Limits,
) -> CResult<bool> {
    let account = ctx.broker.account().await?;
    let instant = ctx.clock.now();
    let nav = positive(account.equity)?;
    let current = positions_map(ctx, &ctx.broker.positions().await?).await?;
    let fresh = quotes(ctx, symbols, instant).await?;
    let delta = intent.qty * intent.side.sign();
    let mut projected = current;
    *projected.entry(intent.symbol.clone()).or_default() += delta;
    let exposures: Vec<Decimal> = projected
        .iter()
        .map(|(s, qty)| (*qty * fresh[s].1 / nav).abs())
        .collect();
    let budget = account.cash.min(nav);
    let window = ChronoDuration::minutes(ctx.params.opening_window_minutes.clamp(0, 5));
    let open_ok = matches!(ctx.calendar.session(instant), SessionState::Open { .. })
        && instant >= open_at
        && instant < open_at + window;
    Ok(!(!open_ok
        || !account.can_trade
        || nav / baseline - Decimal::ONE <= -dec_of(ctx.params.session_loss_limit)
        || exposures.iter().copied().sum::<Decimal>() > dec_of(limits.gross)
        || exposures.iter().any(|w| *w > dec_of(limits.symbol))
        || (delta > Decimal::ZERO && delta * fresh[&intent.symbol].1 > budget)))
}

/// Same-session repeat of a completed basket: shrink positions that drifted over the caps.
#[allow(clippy::too_many_arguments)]
async fn correct_caps(
    ctx: &ExecCtx,
    batch: &Batch,
    session_row: &mut SessionRow,
    result: &mut ExecResult,
    positions: &BTreeMap<String, Decimal>,
    q: &BTreeMap<String, (Decimal, Decimal)>,
    equity: Decimal,
    limits: &Limits,
) -> CResult<()> {
    let mut corrected: BTreeMap<String, Decimal> = BTreeMap::new();
    for (s, qty) in positions {
        let rules = ctx.broker.rules(s).await?;
        let max_qty = rules.round_qty(dec_of(limits.symbol) * equity / q[s].1);
        let limited = (*qty).min(max_qty);
        if !limited.is_zero() {
            corrected.insert(s.clone(), limited);
        }
    }
    let gross_value: Decimal = corrected.iter().map(|(s, qty)| *qty * q[s].1).sum();
    let max_gross = dec_of(limits.gross) * equity;
    if gross_value > max_gross {
        let scale = max_gross / gross_value;
        let mut scaled = BTreeMap::new();
        for (s, qty) in &corrected {
            let v = ctx.broker.rules(s).await?.round_qty(*qty * scale);
            if !v.is_zero() {
                scaled.insert(s.clone(), v);
            }
        }
        corrected = scaled;
    }
    let existing = ctx
        .store
        .intents(ctx.user_id, ctx.account_id, Some(&batch.id), false)
        .await?
        .len();
    let mut orders: Vec<Intent> = vec![];
    for s in positions
        .keys()
        .chain(corrected.keys())
        .collect::<BTreeSet<_>>()
    {
        let delta = corrected.get(s).copied().unwrap_or_default()
            - positions.get(s).copied().unwrap_or_default();
        if !delta.is_zero() {
            orders.push(prepared(ctx, &batch.id, existing + orders.len(), s, delta));
        }
    }
    if orders.is_empty() {
        result.status = "complete".into();
        result.orders = vec![];
        return Ok(());
    }
    ctx.store
        .update_batch(
            ctx.user_id,
            &batch.id,
            &BatchPatch {
                state: Some(BatchState::Executing),
                error: None,
            },
        )
        .await?;
    let news: Vec<NewIntent> = orders.iter().map(new_intent).collect();
    ctx.store
        .append_intents(ctx.user_id, &batch.id, &news)
        .await?;
    let executing = Batch {
        state: BatchState::Executing,
        ..batch.clone()
    };
    result.orders = orders.clone();
    for i in 0..orders.len() {
        let ok = execute(ctx, &mut orders[i]).await?;
        result.orders = orders.clone();
        if !ok {
            return compensate(ctx, &executing, session_row, result).await;
        }
    }
    let (_, fills) = reconcile(ctx, true).await?;
    let actual = positions_map(ctx, &ctx.broker.positions().await?).await?;
    let (owned, realized) = ledger(&fills);
    result.fills = fills;
    result.realized_pnl = Some(realized);
    result.actual_positions = Some(actual.clone());
    if actual != owned {
        return compensate(ctx, &executing, session_row, result).await;
    }
    ctx.store
        .update_batch(
            ctx.user_id,
            &batch.id,
            &BatchPatch {
                state: Some(BatchState::Complete),
                error: None,
            },
        )
        .await?;
    result.actual_exposures = Some(
        actual
            .iter()
            .map(|(s, qty)| (s.clone(), f(*qty * q[s].1 / equity)))
            .collect(),
    );
    result.status = "complete".into();
    Ok(())
}

/// Halt, cancel what is working, flatten the app-owned book and record the outcome on the batch.
async fn compensate(
    ctx: &ExecCtx,
    batch: &Batch,
    session_row: &mut SessionRow,
    result: &mut ExecResult,
) -> CResult<()> {
    let user = ctx.user_id;
    session_row.halted = true;
    session_row.reason = Some("basket_failure".into());
    ctx.store.save_session(user, session_row).await?;
    let current = ctx
        .store
        .get_batch(user, &batch.id)
        .await?
        .map_or(batch.state, |b| b.state);
    if current == BatchState::Prepared {
        ctx.store
            .update_batch(
                user,
                &batch.id,
                &BatchPatch {
                    state: Some(BatchState::Executing),
                    error: None,
                },
            )
            .await?;
    }
    ctx.store
        .update_batch(
            user,
            &batch.id,
            &BatchPatch {
                state: Some(BatchState::Compensating),
                error: None,
            },
        )
        .await?;
    let (intents, _) = reconcile(ctx, true).await?;
    let mut uncertain = false;
    for i in intents
        .iter()
        .filter(|i| i.batch_id == batch.id && !i.state.is_terminal())
    {
        if i.state == IntentState::Prepared {
            ctx.store
                .update_intent(
                    user,
                    &i.client_order_id,
                    &IntentPatch::state(IntentState::Canceled),
                )
                .await?;
        } else if let Some(broker_id) = &i.broker_order_id {
            ctx.store
                .update_intent(
                    user,
                    &i.client_order_id,
                    &IntentPatch::state(IntentState::CancelPending),
                )
                .await?;
            if ctx
                .broker
                .cancel(&i.symbol, &i.client_order_id, broker_id)
                .await
                .is_err()
            {
                uncertain = true;
            }
        } else {
            uncertain = true;
        }
    }
    let (intents, fills) = reconcile(ctx, true).await?;
    uncertain |= intents
        .iter()
        .any(|i| i.batch_id == batch.id && !i.state.is_terminal());
    let mut actual = positions_map(ctx, &ctx.broker.positions().await?).await?;
    if ledger(&fills).0 != actual {
        uncertain = true;
    }
    if !matches!(
        ctx.calendar.session(ctx.clock.now()),
        SessionState::Open { .. }
    ) {
        uncertain = uncertain || !actual.is_empty();
    }
    if !uncertain {
        let first_leg = intents.iter().filter(|i| i.batch_id == batch.id).count();
        let mut corrections: Vec<Intent> = actual
            .iter()
            .enumerate()
            .map(|(k, (s, qty))| prepared(ctx, &batch.id, first_leg + k, s, -*qty))
            .collect();
        ctx.store
            .append_intents(
                user,
                &batch.id,
                &corrections.iter().map(new_intent).collect::<Vec<_>>(),
            )
            .await?;
        result.orders.extend(corrections.iter().cloned());
        let base = result.orders.len() - corrections.len();
        for (k, c) in corrections.iter_mut().enumerate() {
            let ok = execute(ctx, c).await?;
            result.orders[base + k] = c.clone();
            if !ok {
                uncertain = true;
                break;
            }
        }
    }
    actual = positions_map(ctx, &ctx.broker.positions().await?).await?;
    let (intents, fills) = reconcile(ctx, true).await?;
    let (owned, realized) = ledger(&fills);
    uncertain |= owned != actual;
    let pending: Vec<Value> = intents
        .iter()
        .filter(|i| i.batch_id == batch.id && !i.state.is_terminal())
        .map(|i| json!({"client_order_id": i.client_order_id, "state": i.state}))
        .collect();
    uncertain |= !pending.is_empty();
    let state = if uncertain || !actual.is_empty() {
        BatchState::Unhedged
    } else {
        BatchState::Failed
    };
    ctx.store
        .update_batch(
            user,
            &batch.id,
            &BatchPatch {
                state: Some(state),
                error: Some("basket failed; managed-book compensation".into()),
            },
        )
        .await?;
    result.status = state.as_str().into();
    result.halted = true;
    result.fills = fills;
    result.realized_pnl = Some(realized);
    result.actual_exposures = actual.is_empty().then(BTreeMap::new);
    result.unresolved_risk = pending
        .into_iter()
        .chain(
            actual
                .iter()
                .map(|(s, q)| json!({"symbol": s, "qty": q.to_string()})),
        )
        .collect();
    result.actual_positions = Some(actual);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn fill(id: &str, side: Side, qty: &str, price: &str, fee: &str, sec: i64) -> FillRow {
        FillRow {
            activity_id: id.into(),
            account_id: Uuid::nil(),
            client_order_id: None,
            broker_order_id: None,
            symbol: "X".into(),
            side,
            qty: d(qty),
            price: d(price),
            fee_base: d(fee),
            occurred_at: DateTime::from_timestamp(sec, 0).unwrap(),
        }
    }

    #[test]
    fn ledger_is_fifo_and_nets_base_fees() {
        let (q, pnl) = ledger(&[
            fill("1", Side::Buy, "5", "100", "0", 1),
            fill("2", Side::Buy, "5", "110", "0", 2),
            fill("3", Side::Sell, "7", "120", "0", 3),
        ]);
        assert_eq!(q["X"], d("3"));
        assert_eq!(pnl, d("5") * d("20") + d("2") * d("10"));
        let (q, _) = ledger(&[fill("1", Side::Buy, "0.002", "100", "0.0001", 1)]);
        assert_eq!(q["X"], d("0.0019"));
        assert!(
            ledger(&[
                fill("1", Side::Buy, "1", "1", "0", 1),
                fill("2", Side::Sell, "1", "2", "0", 2)
            ])
            .0
            .is_empty()
        );
    }

    #[test]
    fn client_order_id_fits_venue_limits_and_is_deterministic() {
        let a = client_order_id("0123456789abcdef", 12, "BTCUSDT", Side::Buy, d("0.010"));
        assert_eq!(
            a,
            client_order_id("0123456789abcdef", 12, "BTCUSDT", Side::Buy, d("0.01"))
        );
        assert!(
            a.len() <= 36 && a.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "{a}"
        );
        assert!(a.starts_with("kwn-01234567-12-"));
        assert_ne!(
            a,
            client_order_id("0123456789abcdef", 12, "BTCUSDT", Side::Sell, d("0.01"))
        );
    }

    #[test]
    fn order_patch_rejects_identity_mismatch_and_regressing_fills() {
        let now = Utc::now();
        let intent = Intent {
            client_order_id: "c".into(),
            batch_id: "b".into(),
            account_id: Uuid::nil(),
            symbol: "X".into(),
            side: Side::Buy,
            qty: d("5"),
            state: IntentState::PartiallyFilled,
            broker_order_id: Some("o".into()),
            filled_qty: d("2"),
            filled_avg_price: Some(d("1")),
            updated_at: now,
            error: None,
        };
        let order = BrokerOrder {
            id: "o".into(),
            client_order_id: Some("c".into()),
            symbol: "X".into(),
            side: Side::Buy,
            qty: d("5"),
            filled_qty: d("2"),
            filled_avg_price: Some(d("1")),
            status: OrderStatus::Accepted,
        };
        assert_eq!(
            order_patch(&intent, Some(&order)).ok().unwrap().state,
            Some(IntentState::PartiallyFilled)
        );
        assert!(
            order_patch(
                &intent,
                Some(&BrokerOrder {
                    qty: d("6"),
                    ..order.clone()
                })
            )
            .is_err()
        );
        assert!(
            order_patch(
                &intent,
                Some(&BrokerOrder {
                    filled_qty: d("1"),
                    ..order.clone()
                })
            )
            .is_err()
        );
        assert!(
            order_patch(
                &intent,
                Some(&BrokerOrder {
                    status: OrderStatus::Filled,
                    ..order
                })
            )
            .is_err()
        );
        assert_eq!(
            order_patch(&intent, None).ok().unwrap().state,
            Some(IntentState::Unknown)
        );
    }
}
