//! Venue-neutral execution types shared by brokers, the store and the executor.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Venue {
    Paper,
    Binance,
    Ajaib,
    Stockbit,
}

impl Venue {
    pub fn as_str(self) -> &'static str {
        match self {
            Venue::Paper => "paper",
            Venue::Binance => "binance",
            Venue::Ajaib => "ajaib",
            Venue::Stockbit => "stockbit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Env {
    Paper,
    Testnet,
    Demo,
    Live,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Buy => "buy",
            Side::Sell => "sell",
        }
    }
    /// +1 for buys, -1 for sells.
    pub fn sign(self) -> Decimal {
        match self {
            Side::Buy => Decimal::ONE,
            Side::Sell => Decimal::NEGATIVE_ONE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderType {
    Market,
    Limit,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccountSnapshot {
    pub equity: Decimal,
    pub cash: Decimal,
    /// Equity the session loss limit is measured against when no stored session row exists.
    pub baseline_equity: Option<Decimal>,
    pub currency: String,
    pub can_trade: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Position {
    pub symbol: String,
    pub qty: Decimal,
    pub unrealized_pnl: Option<Decimal>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderStatus {
    New,
    Accepted,
    PartiallyFilled,
    Filled,
    PendingCancel,
    Canceled,
    Expired,
    Rejected,
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BrokerOrder {
    pub id: String,
    /// `None` for venues that echo no client id (Stockbit); matched by `id` instead.
    pub client_order_id: Option<String>,
    pub symbol: String,
    pub side: Side,
    pub qty: Decimal,
    pub filled_qty: Decimal,
    pub filled_avg_price: Option<Decimal>,
    pub status: OrderStatus,
}

#[derive(Clone, Debug, PartialEq)]
pub struct OrderRequest {
    pub client_order_id: String,
    pub symbol: String,
    pub side: Side,
    pub qty: Decimal,
    pub order_type: OrderType,
    pub limit_price: Option<Decimal>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fill {
    pub activity_id: String,
    pub order_id: String,
    pub client_order_id: Option<String>,
    pub symbol: String,
    pub side: Side,
    pub qty: Decimal,
    pub price: Decimal,
    /// Commission charged in the base asset (crypto spot): it reduces the position received.
    pub fee_base: Decimal,
    pub ts: DateTime<Utc>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PriceTick {
    None,
    Fixed(Decimal),
    /// IDX fraction table.
    Idx,
}

impl PriceTick {
    /// Round to a valid price, upward for buys and downward for sells so a limit stays marketable.
    pub fn round(self, price: Decimal, side: Side) -> Decimal {
        let tick = match self {
            PriceTick::None => return price,
            PriceTick::Fixed(t) => t,
            PriceTick::Idx => idx_tick(price),
        };
        if tick <= Decimal::ZERO {
            return price;
        }
        let q = price / tick;
        let n = match side {
            Side::Buy => q.ceil(),
            Side::Sell => q.floor(),
        };
        (n * tick).normalize()
    }
}

/// IDX price fraction: <200:1, <500:2, <2000:5, <5000:10, else 25.
pub fn idx_tick(price: Decimal) -> Decimal {
    let t = |p: i64| Decimal::from(p);
    if price < t(200) {
        t(1)
    } else if price < t(500) {
        t(2)
    } else if price < t(2000) {
        t(5)
    } else if price < t(5000) {
        t(10)
    } else {
        t(25)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstrumentRules {
    /// Smallest tradable quantity increment: 100 shares on IDX, `stepSize` on crypto.
    pub qty_step: Decimal,
    pub price_tick: PriceTick,
    pub min_notional: Decimal,
    pub tradable: bool,
    /// IDX orders are limit orders at the touch; crypto orders are market orders.
    pub limit_orders: bool,
}

impl InstrumentRules {
    /// Truncate toward zero to a multiple of `qty_step`.
    pub fn round_qty(&self, qty: Decimal) -> Decimal {
        if self.qty_step <= Decimal::ZERO {
            return qty;
        }
        (qty / self.qty_step).trunc() * self.qty_step
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Quote {
    pub bid: Decimal,
    pub ask: Decimal,
    pub last: Decimal,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, thiserror::Error)]
pub enum SubmitError {
    /// Transport failure, timeout or 5xx: the order may or may not exist.
    #[error("order submission outcome uncertain: {0}")]
    Uncertain(String),
    /// Definitive refusal; the order does not exist.
    #[error("broker rejected order: {0}")]
    Rejected(String),
}

#[derive(Debug, thiserror::Error)]
pub enum CancelError {
    #[error("cancel outcome uncertain: {0}")]
    Uncertain(String),
    #[error("cancel failed: {0}")]
    Other(String),
}
