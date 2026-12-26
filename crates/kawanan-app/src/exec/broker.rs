//! The venue boundary. Every method is a read except `submit` and `cancel`.

use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};

use super::types::*;

#[async_trait]
pub trait Broker: Send + Sync {
    fn venue(&self) -> Venue;
    fn environment(&self) -> Env;
    async fn account(&self) -> Result<AccountSnapshot>;
    async fn positions(&self) -> Result<Vec<Position>>;
    /// Open orders for `symbols` (some venues can only list per symbol).
    async fn open_orders(&self, symbols: &[String]) -> Result<Vec<BrokerOrder>>;
    /// The id this venue actually stores for `client_order_id` (Ajaib requires UUIDs).
    fn wire_client_id(&self, client_order_id: &str) -> String {
        client_order_id.to_string()
    }
    /// `broker_order_id` is the id persisted on the intent, for venues without client ids.
    async fn order_by_client_id(
        &self,
        symbol: &str,
        client_order_id: &str,
        broker_order_id: Option<&str>,
    ) -> Result<Option<BrokerOrder>>;
    async fn submit(&self, order: &OrderRequest) -> Result<BrokerOrder, SubmitError>;
    async fn cancel(
        &self,
        symbol: &str,
        client_order_id: &str,
        broker_order_id: &str,
    ) -> Result<(), CancelError>;
    /// Fills for `symbols` (venues query trades per symbol), optionally only after `since`.
    async fn fills(&self, symbols: &[String], since: Option<DateTime<Utc>>) -> Result<Vec<Fill>>;
    async fn rules(&self, symbol: &str) -> Result<InstrumentRules>;
    async fn quote(&self, symbol: &str) -> Result<Quote>;
}

/// Public market data used by simulated accounts and by brokers for rules/quotes.
#[async_trait]
pub trait MarketData: Send + Sync {
    async fn rules(&self, symbol: &str) -> Result<InstrumentRules>;
    async fn quote(&self, symbol: &str) -> Result<Quote>;
}

pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}
