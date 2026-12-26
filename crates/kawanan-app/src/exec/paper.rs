//! Internal simulator: fills immediately at the live quote with slippage and fees, over a ledger store.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use rust_decimal::Decimal;
use uuid::Uuid;

use super::broker::{Broker, MarketData};
use super::types::*;

/// One `paper_ledger` row: the cash currency or a symbol held.
#[derive(Clone, Debug, PartialEq)]
pub struct LedgerBalance {
    pub asset: String,
    pub qty: Decimal,
    pub avg_price: Option<Decimal>,
}

/// One `paper_orders` row. The simulator only produces filled or rejected orders.
#[derive(Clone, Debug, PartialEq)]
pub struct PaperOrder {
    pub id: String,
    pub client_order_id: String,
    pub symbol: String,
    pub side: Side,
    pub qty: Decimal,
    pub price: Decimal,
    pub fee: Decimal,
    pub status: OrderStatus,
    pub ts: DateTime<Utc>,
}

#[async_trait]
pub trait PaperLedgerStore: Send + Sync {
    async fn balances(&self, account_id: Uuid) -> Result<Vec<LedgerBalance>>;
    async fn orders(&self, account_id: Uuid) -> Result<Vec<PaperOrder>>;
    /// Atomically insert the order and upsert `balances`; errors if the client order id already exists.
    async fn settle(
        &self,
        account_id: Uuid,
        order: &PaperOrder,
        balances: &[LedgerBalance],
    ) -> Result<()>;
}

type AccountBook = (Vec<LedgerBalance>, Vec<PaperOrder>);

#[derive(Default)]
pub struct MemPaperLedger {
    state: Mutex<HashMap<Uuid, AccountBook>>,
}

impl MemPaperLedger {
    /// Seed the starting cash of an account.
    pub fn with_cash(account_id: Uuid, currency: &str, cash: Decimal) -> Self {
        let s = Self::default();
        s.state.lock().insert(
            account_id,
            (
                vec![LedgerBalance {
                    asset: currency.into(),
                    qty: cash,
                    avg_price: None,
                }],
                vec![],
            ),
        );
        s
    }
}

#[async_trait]
impl PaperLedgerStore for MemPaperLedger {
    async fn balances(&self, account_id: Uuid) -> Result<Vec<LedgerBalance>> {
        Ok(self
            .state
            .lock()
            .get(&account_id)
            .map(|s| s.0.clone())
            .unwrap_or_default())
    }

    async fn orders(&self, account_id: Uuid) -> Result<Vec<PaperOrder>> {
        Ok(self
            .state
            .lock()
            .get(&account_id)
            .map(|s| s.1.clone())
            .unwrap_or_default())
    }

    async fn settle(
        &self,
        account_id: Uuid,
        order: &PaperOrder,
        balances: &[LedgerBalance],
    ) -> Result<()> {
        let mut st = self.state.lock();
        let (rows, orders) = st.entry(account_id).or_default();
        if orders
            .iter()
            .any(|o| o.client_order_id == order.client_order_id)
        {
            return Err(anyhow!("duplicate client order id"));
        }
        orders.push(order.clone());
        for b in balances {
            match rows.iter_mut().find(|r| r.asset == b.asset) {
                Some(r) => *r = b.clone(),
                None => rows.push(b.clone()),
            }
        }
        Ok(())
    }
}

pub struct PaperBroker {
    account_id: Uuid,
    venue: Venue,
    env: Env,
    currency: String,
    fee_bps: Decimal,
    slippage_bps: Decimal,
    ledger: Arc<dyn PaperLedgerStore>,
    market: Arc<dyn MarketData>,
    submit_lock: tokio::sync::Mutex<()>,
}

impl PaperBroker {
    /// `venue`/`env` describe the account the simulator stands in for (e.g. Ajaib/Testnet).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        account_id: Uuid,
        venue: Venue,
        env: Env,
        currency: impl Into<String>,
        fee_bps: f64,
        slippage_bps: f64,
        ledger: Arc<dyn PaperLedgerStore>,
        market: Arc<dyn MarketData>,
    ) -> Self {
        let bps = |v: f64| Decimal::try_from(v).unwrap_or_default();
        Self {
            account_id,
            venue,
            env,
            currency: currency.into(),
            fee_bps: bps(fee_bps),
            slippage_bps: bps(slippage_bps),
            ledger,
            market,
            submit_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn to_broker_order(o: &PaperOrder) -> BrokerOrder {
        let filled = o.status == OrderStatus::Filled;
        BrokerOrder {
            id: o.id.clone(),
            client_order_id: Some(o.client_order_id.clone()),
            symbol: o.symbol.clone(),
            side: o.side,
            qty: o.qty,
            filled_qty: if filled { o.qty } else { Decimal::ZERO },
            filled_avg_price: filled.then_some(o.price),
            status: o.status,
        }
    }
}

const BPS: i64 = 10_000;

#[async_trait]
impl Broker for PaperBroker {
    fn venue(&self) -> Venue {
        self.venue
    }

    fn environment(&self) -> Env {
        self.env
    }

    async fn account(&self) -> Result<AccountSnapshot> {
        let balances = self.ledger.balances(self.account_id).await?;
        let mut cash = Decimal::ZERO;
        let mut equity = Decimal::ZERO;
        for b in &balances {
            if b.asset == self.currency {
                cash += b.qty;
                equity += b.qty;
            } else if !b.qty.is_zero() {
                equity += b.qty * self.market.quote(&b.asset).await?.last;
            }
        }
        Ok(AccountSnapshot {
            equity,
            cash,
            baseline_equity: Some(equity),
            currency: self.currency.clone(),
            can_trade: true,
        })
    }

    async fn positions(&self) -> Result<Vec<Position>> {
        Ok(self
            .ledger
            .balances(self.account_id)
            .await?
            .into_iter()
            .filter(|b| b.asset != self.currency && !b.qty.is_zero())
            .map(|b| Position {
                symbol: b.asset,
                qty: b.qty,
                unrealized_pnl: None,
            })
            .collect())
    }

    async fn open_orders(&self, _symbols: &[String]) -> Result<Vec<BrokerOrder>> {
        Ok(vec![]) // every simulated order settles immediately
    }

    async fn order_by_client_id(
        &self,
        _symbol: &str,
        client_order_id: &str,
        _: Option<&str>,
    ) -> Result<Option<BrokerOrder>> {
        Ok(self
            .ledger
            .orders(self.account_id)
            .await?
            .iter()
            .find(|o| o.client_order_id == client_order_id)
            .map(Self::to_broker_order))
    }

    async fn submit(&self, req: &OrderRequest) -> Result<BrokerOrder, SubmitError> {
        let _guard = self.submit_lock.lock().await;
        let uncertain = |e: anyhow::Error| SubmitError::Uncertain(e.to_string());
        let quote = self
            .market
            .quote(&req.symbol)
            .await
            .map_err(|e| SubmitError::Rejected(format!("no quote: {e}")))?;
        let slip = self.slippage_bps / Decimal::from(BPS);
        let px = match req.side {
            Side::Buy => quote.last * (Decimal::ONE + slip),
            Side::Sell => quote.last * (Decimal::ONE - slip),
        };
        let reject = |m: &str| SubmitError::Rejected(m.into());
        if let Some(limit) = req.limit_price {
            let marketable = match req.side {
                Side::Buy => limit >= px,
                Side::Sell => limit <= px,
            };
            if !marketable {
                return Err(reject("limit price not marketable"));
            }
        }
        let balances = self
            .ledger
            .balances(self.account_id)
            .await
            .map_err(uncertain)?;
        let get = |asset: &str| balances.iter().find(|b| b.asset == asset).cloned();
        let cash = get(&self.currency).unwrap_or(LedgerBalance {
            asset: self.currency.clone(),
            qty: Decimal::ZERO,
            avg_price: None,
        });
        let held = get(&req.symbol).unwrap_or(LedgerBalance {
            asset: req.symbol.clone(),
            qty: Decimal::ZERO,
            avg_price: None,
        });
        let notional = req.qty * px;
        let fee = notional * self.fee_bps / Decimal::from(BPS);
        let (cash_qty, held_qty, avg) = match req.side {
            Side::Buy => {
                if notional + fee > cash.qty {
                    return Err(reject("insufficient cash"));
                }
                let new_qty = held.qty + req.qty;
                let avg = (held.avg_price.unwrap_or(px) * held.qty + notional) / new_qty;
                (cash.qty - notional - fee, new_qty, Some(avg))
            }
            Side::Sell => {
                if req.qty > held.qty {
                    return Err(reject("insufficient position"));
                }
                (
                    cash.qty + notional - fee,
                    held.qty - req.qty,
                    held.avg_price,
                )
            }
        };
        let order = PaperOrder {
            id: format!("paper-{}", &Uuid::new_v4().simple().to_string()[..12]),
            client_order_id: req.client_order_id.clone(),
            symbol: req.symbol.clone(),
            side: req.side,
            qty: req.qty,
            price: px,
            fee,
            status: OrderStatus::Filled,
            ts: Utc::now(),
        };
        let rows = [
            LedgerBalance {
                asset: self.currency.clone(),
                qty: cash_qty,
                avg_price: None,
            },
            LedgerBalance {
                asset: req.symbol.clone(),
                qty: held_qty,
                avg_price: avg,
            },
        ];
        self.ledger
            .settle(self.account_id, &order, &rows)
            .await
            .map_err(uncertain)?;
        Ok(Self::to_broker_order(&order))
    }

    async fn cancel(&self, _symbol: &str, _client: &str, _id: &str) -> Result<(), CancelError> {
        Err(CancelError::Other(
            "simulated orders settle immediately".into(),
        ))
    }

    async fn fills(&self, symbols: &[String], since: Option<DateTime<Utc>>) -> Result<Vec<Fill>> {
        Ok(self
            .ledger
            .orders(self.account_id)
            .await?
            .into_iter()
            .filter(|o| {
                o.status == OrderStatus::Filled
                    && symbols.contains(&o.symbol)
                    && since.is_none_or(|s| o.ts > s)
            })
            .map(|o| Fill {
                activity_id: format!("fill-{}", o.id),
                order_id: o.id,
                client_order_id: Some(o.client_order_id),
                symbol: o.symbol,
                side: o.side,
                qty: o.qty,
                price: o.price,
                fee_base: Decimal::ZERO,
                ts: o.ts,
            })
            .collect())
    }

    async fn rules(&self, symbol: &str) -> Result<InstrumentRules> {
        self.market.rules(symbol).await
    }

    async fn quote(&self, symbol: &str) -> Result<Quote> {
        self.market.quote(symbol).await
    }
}

/// Fixed quotes/rules: stand-in market for tests and offline demos.
pub struct StaticMarket {
    pub quotes: Mutex<HashMap<String, Quote>>,
    pub rules: InstrumentRules,
}

#[async_trait]
impl MarketData for StaticMarket {
    async fn rules(&self, _symbol: &str) -> Result<InstrumentRules> {
        Ok(self.rules.clone())
    }

    async fn quote(&self, symbol: &str) -> Result<Quote> {
        self.quotes
            .lock()
            .get(symbol)
            .cloned()
            .ok_or_else(|| anyhow!("no quote for {symbol}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    fn setup() -> (PaperBroker, Uuid) {
        let acct = Uuid::new_v4();
        let ledger = Arc::new(MemPaperLedger::with_cash(acct, "USDT", d("1000")));
        let quotes = HashMap::from([(
            "BTCUSDT".to_string(),
            Quote {
                bid: d("99"),
                ask: d("101"),
                last: d("100"),
                ts: Utc::now(),
            },
        )]);
        let market = Arc::new(StaticMarket {
            quotes: Mutex::new(quotes),
            rules: InstrumentRules {
                qty_step: d("0.001"),
                price_tick: PriceTick::None,
                min_notional: d("5"),
                tradable: true,
                limit_orders: false,
            },
        });
        (
            PaperBroker::new(
                acct,
                Venue::Paper,
                Env::Paper,
                "USDT",
                10.0,
                5.0,
                ledger,
                market,
            ),
            acct,
        )
    }

    fn req(id: &str, side: Side, qty: &str) -> OrderRequest {
        OrderRequest {
            client_order_id: id.into(),
            symbol: "BTCUSDT".into(),
            side,
            qty: d(qty),
            order_type: OrderType::Market,
            limit_price: None,
        }
    }

    #[tokio::test]
    async fn buy_charges_slippage_and_fee_then_sell_closes() {
        let (b, _) = setup();
        let o = b.submit(&req("c1", Side::Buy, "2")).await.unwrap();
        assert_eq!(o.filled_avg_price, Some(d("100.05")));
        let a = b.account().await.unwrap();
        // 1000 - 200.10 - 0.2001 fee = 799.6999 cash; equity marks the position at last.
        assert_eq!(a.cash, d("799.6999"));
        assert_eq!(a.equity, d("999.6999"));
        assert_eq!(b.positions().await.unwrap()[0].qty, d("2"));
        b.submit(&req("c2", Side::Sell, "2")).await.unwrap();
        assert!(b.positions().await.unwrap().is_empty());
        assert_eq!(b.fills(&["BTCUSDT".into()], None).await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn rejects_overspend_oversell_and_duplicate_client_id() {
        let (b, _) = setup();
        assert!(matches!(
            b.submit(&req("c1", Side::Buy, "100")).await,
            Err(SubmitError::Rejected(_))
        ));
        assert!(matches!(
            b.submit(&req("c2", Side::Sell, "1")).await,
            Err(SubmitError::Rejected(_))
        ));
        b.submit(&req("c3", Side::Buy, "1")).await.unwrap();
        assert!(b.submit(&req("c3", Side::Buy, "1")).await.is_err());
        assert!(
            b.order_by_client_id("BTCUSDT", "c3", None)
                .await
                .unwrap()
                .is_some()
        );
    }
}
