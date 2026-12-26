//! Stockbit (IDX) orders through the UNOFFICIAL carina API. Compiled only with `stockbit-trading`.
//!
//! Every endpoint and response shape comes from community research
//! (https://stockbit.research.hanifu.id), not from Stockbit documentation. Verify read-only calls
//! (`account`, `positions`, `open_orders`) against a real account before the first submit.
//! Stockbit echoes no client order id: the broker remembers what it sent in memory and, after an
//! uncertain submit, matches the order list by (symbol, side, shares, price, within 2 minutes);
//! anything but a single match stays unresolved, which halts new risk in the executor.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use parking_lot::Mutex;
use rand::Rng;
use rust_decimal::Decimal;
use serde_json::{Value, json};

use super::broker::{Broker, MarketData};
use super::types::*;

const EXODUS: &str = "https://exodus.stockbit.com";
const CARINA: &str = "https://carina.stockbit.com";
const LOT: i64 = 100;
const TRADING_TOKEN_TTL: Duration = Duration::from_secs(20 * 3600);

/// Supplies the user's main Stockbit bearer (the `ihsg-cli` session store refreshes it itself).
#[async_trait]
pub trait StockbitAuth: Send + Sync {
    async fn main_token(&self) -> Result<String>;
}

/// Backed by `idx`'s rotating `SessionStore`.
pub struct IdxSessionAuth {
    pub store: Arc<idx::providers::stockbit::SessionStore>,
    pub fetcher: Arc<idx::http::Fetcher>,
}

#[async_trait]
impl StockbitAuth for IdxSessionAuth {
    async fn main_token(&self) -> Result<String> {
        self.store
            .valid_access(&self.fetcher, Utc::now().timestamp())
            .await
            .map_err(|e| anyhow!("stockbit session: {e}"))
    }
}

#[derive(Clone)]
struct Sent {
    symbol: String,
    side: Side,
    shares: Decimal,
    price: Decimal,
    at: DateTime<Utc>,
    order_id: Option<String>,
}

pub struct StockbitBroker {
    http: reqwest::Client,
    auth: Arc<dyn StockbitAuth>,
    pin: String,
    market: Arc<dyn MarketData>,
    carina: String,
    exodus: String,
    token: tokio::sync::Mutex<Option<(String, Instant)>>,
    sent: Mutex<HashMap<String, Sent>>,
}

/// `BBCA.JK` -> `BBCA`.
fn code(symbol: &str) -> &str {
    symbol.strip_suffix(".JK").unwrap_or(symbol)
}

fn num(v: &Value) -> Option<Decimal> {
    match v {
        Value::Number(n) => n.to_string().parse().ok(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn ui_ref() -> String {
    let rnd: String = rand::rng()
        .sample_iter(rand::distr::Alphanumeric)
        .take(13)
        .map(char::from)
        .collect();
    format!("W{}{rnd}", Utc::now().timestamp_millis())
}

fn status(s: &str) -> OrderStatus {
    match s {
        "READY" | "PENDING" => OrderStatus::New,
        "OPEN" | "AMENDED" => OrderStatus::Accepted,
        "PARTIAL" => OrderStatus::PartiallyFilled,
        "MATCH" => OrderStatus::Filled,
        "WITHDRAWN" => OrderStatus::Canceled,
        "EXPIRED" => OrderStatus::Expired,
        "REJECTED" => OrderStatus::Rejected,
        _ => OrderStatus::Unknown,
    }
}

/// One element of `GET /order/v2/list` -> order. Quantities are lots on the wire.
fn parse_order(o: &Value) -> Result<BrokerOrder> {
    let lot = Decimal::from(LOT);
    let done = num(&o["qty"]["lot_done"]).context("lot_done")? * lot;
    let open = num(&o["qty"]["lot_open"]).context("lot_open")? * lot;
    let avg = num(&o["price"]["average"]).filter(|p| !p.is_zero());
    Ok(BrokerOrder {
        id: o["order_id"].as_str().context("order_id")?.into(),
        client_order_id: None,
        symbol: o["symbol"].as_str().context("symbol")?.into(),
        side: match o["side"].as_str() {
            Some("SIDE_BUY") => Side::Buy,
            Some("SIDE_SELL") => Side::Sell,
            _ => bail!("invalid order side"),
        },
        qty: done + open,
        filled_qty: done,
        filled_avg_price: if done.is_zero() { None } else { avg },
        status: status(o["status_text"].as_str().unwrap_or("")),
    })
}

impl StockbitBroker {
    pub fn new(
        http: reqwest::Client,
        auth: Arc<dyn StockbitAuth>,
        pin: String,
        market: Arc<dyn MarketData>,
    ) -> Self {
        Self {
            http,
            auth,
            pin,
            market,
            carina: CARINA.into(),
            exodus: EXODUS.into(),
            token: tokio::sync::Mutex::new(None),
            sent: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_base_urls(mut self, exodus: impl Into<String>, carina: impl Into<String>) -> Self {
        self.exodus = exodus.into();
        self.carina = carina.into();
        self
    }

    async fn trading_token(&self, force: bool) -> Result<String> {
        let mut guard = self.token.lock().await;
        if !force
            && let Some((t, at)) = guard.as_ref()
            && at.elapsed() < TRADING_TOKEN_TTL
        {
            return Ok(t.clone());
        }
        let main = self.auth.main_token().await?;
        let sek: Value = self
            .http
            .get(format!("{}/sekuritas/auth/token", self.exodus))
            .bearer_auth(main)
            .send()
            .await?
            .error_for_status()
            .map_err(|e| {
                anyhow!(
                    "stockbit sekuritas token HTTP {}",
                    e.status().map_or(0, |s| s.as_u16())
                )
            })?
            .json()
            .await?;
        let login_token = sek["data"]["token"]
            .as_str()
            .context("stockbit sekuritas token missing")?;
        let resp = self
            .http
            .post(format!("{}/auth/v2/login", self.carina))
            .json(&json!({"login_token": login_token, "pin": self.pin}))
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("stockbit trading login HTTP {}", resp.status().as_u16());
        }
        let v: Value = resp.json().await?;
        let t = v["data"]["access_token"]
            .as_str()
            .context("stockbit trading token missing")?
            .to_string();
        *guard = Some((t.clone(), Instant::now()));
        Ok(t)
    }

    /// Authorized request; a 401 re-logs in once. POST bodies get the mandatory `ui_ref`.
    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(reqwest::StatusCode, Value)> {
        for attempt in 0..2 {
            let token = self.trading_token(attempt == 1).await?;
            let mut req = self
                .http
                .request(method.clone(), format!("{}{path}", self.carina))
                .bearer_auth(token);
            if let Some(mut b) = body.clone() {
                b["ui_ref"] = ui_ref().into();
                req = req.json(&b);
            }
            let resp = req.send().await?;
            if resp.status().as_u16() == 401 && attempt == 0 {
                continue;
            }
            let code = resp.status();
            return Ok((code, resp.json().await.unwrap_or(Value::Null)));
        }
        unreachable!("loop returns on the second attempt")
    }

    async fn call_ok(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value> {
        let (code, v) = self.call(method, path, body).await?;
        if !code.is_success() {
            bail!("stockbit HTTP {}", code.as_u16());
        }
        Ok(v)
    }

    async fn raw_list(&self) -> Result<Vec<Value>> {
        let v = self
            .call_ok(reqwest::Method::GET, "/order/v2/list", None)
            .await?;
        Ok(v["data"].as_array().context("order list")?.clone())
    }

    async fn order_list(&self) -> Result<Vec<BrokerOrder>> {
        self.raw_list().await?.iter().map(parse_order).collect()
    }

    /// Match a sent-but-unconfirmed order: same symbol, side, shares, limit price, placed within 2 minutes.
    fn matches(raw: &Value, s: &Sent) -> bool {
        let Ok(o) = parse_order(raw) else {
            return false;
        };
        let placed = raw["time"]["ordered_at"]
            .as_str()
            .and_then(|t| t.parse::<DateTime<Utc>>().ok());
        o.symbol == code(&s.symbol)
            && o.side == s.side
            && o.qty == s.shares
            && num(&raw["price"]["order"]) == Some(s.price)
            && placed.is_some_and(|t| (t - s.at).num_seconds().abs() <= 120)
    }

    fn broker_symbol(order_symbol: &str) -> String {
        format!("{order_symbol}.JK")
    }
}

#[async_trait]
impl Broker for StockbitBroker {
    fn venue(&self) -> Venue {
        Venue::Stockbit
    }

    fn environment(&self) -> Env {
        Env::Live
    }

    async fn account(&self) -> Result<AccountSnapshot> {
        let v = self
            .call_ok(reqwest::Method::GET, "/balance/cash", None)
            .await?;
        let cash = num(&v["data"]["available_cash_on_hand"]).context("available_cash_on_hand")?;
        let mut equity = cash;
        for p in self.positions().await? {
            equity += p.qty * self.market.quote(&p.symbol).await?.last;
        }
        Ok(AccountSnapshot {
            equity,
            cash,
            baseline_equity: Some(equity),
            currency: "IDR".into(),
            can_trade: true,
        })
    }

    /// Unverified shape: tolerate the common spellings, fail closed on anything else.
    async fn positions(&self) -> Result<Vec<Position>> {
        let v = self
            .call_ok(reqwest::Method::GET, "/portfolio/v2/list", None)
            .await?;
        let data = &v["data"];
        let rows: Vec<&Value> = match data {
            Value::Array(a) => a.iter().collect(),
            Value::Object(m) => m.values().filter_map(Value::as_array).flatten().collect(),
            _ => bail!("unrecognized portfolio shape"),
        };
        let mut out = Vec::new();
        for r in rows {
            let sym = r["symbol"]
                .as_str()
                .or_else(|| r["stock_code"].as_str())
                .context("unrecognized portfolio row")?;
            let lot = Decimal::from(LOT);
            let shares = num(&r["shares"])
                .or_else(|| num(&r["qty"]["shares"]))
                .or_else(|| num(&r["lot"]).map(|l| l * lot))
                .or_else(|| num(&r["qty"]["lot"]).map(|l| l * lot))
                .context("unrecognized portfolio quantity")?;
            if !shares.is_zero() {
                out.push(Position {
                    symbol: Self::broker_symbol(sym),
                    qty: shares,
                    unrealized_pnl: None,
                });
            }
        }
        Ok(out)
    }

    async fn open_orders(&self, _symbols: &[String]) -> Result<Vec<BrokerOrder>> {
        let mut orders: Vec<BrokerOrder> = self
            .order_list()
            .await?
            .into_iter()
            .filter(|o| {
                matches!(
                    o.status,
                    OrderStatus::New | OrderStatus::Accepted | OrderStatus::PartiallyFilled
                )
            })
            .collect();
        let sent = self.sent.lock();
        for o in &mut orders {
            o.symbol = Self::broker_symbol(&o.symbol);
            o.client_order_id = sent
                .iter()
                .find(|(_, s)| s.order_id.as_deref() == Some(&o.id))
                .map(|(k, _)| k.clone());
        }
        Ok(orders)
    }

    async fn order_by_client_id(
        &self,
        _symbol: &str,
        client_order_id: &str,
        broker_order_id: Option<&str>,
    ) -> Result<Option<BrokerOrder>> {
        let sent = self.sent.lock().get(client_order_id).cloned();
        let known_id = broker_order_id
            .map(String::from)
            .or_else(|| sent.as_ref().and_then(|s| s.order_id.clone()));
        let raw = self.raw_list().await?;
        let found = match (known_id, &sent) {
            (Some(id), _) => raw
                .iter()
                .filter_map(|r| parse_order(r).ok())
                .find(|o| o.id == id),
            (None, Some(s)) => {
                let mut m: Vec<BrokerOrder> = raw
                    .iter()
                    .filter(|r| Self::matches(r, s))
                    .filter_map(|r| parse_order(r).ok())
                    .collect();
                if m.len() == 1 { m.pop() } else { None } // ambiguous or absent: stay unresolved
            }
            (None, None) => None,
        };
        Ok(found.map(|mut o| {
            o.symbol = Self::broker_symbol(&o.symbol);
            o.client_order_id = Some(client_order_id.into());
            if let Some(s) = self.sent.lock().get_mut(client_order_id) {
                s.order_id = Some(o.id.clone());
            }
            o
        }))
    }

    async fn submit(&self, o: &OrderRequest) -> Result<BrokerOrder, SubmitError> {
        let price = o
            .limit_price
            .ok_or_else(|| SubmitError::Rejected("stockbit orders need a limit price".into()))?;
        if o.qty.fract() != Decimal::ZERO || o.qty % Decimal::from(LOT) != Decimal::ZERO {
            return Err(SubmitError::Rejected(
                "stockbit orders must be whole lots".into(),
            ));
        }
        self.sent.lock().insert(
            o.client_order_id.clone(),
            Sent {
                symbol: o.symbol.clone(),
                side: o.side,
                shares: o.qty,
                price,
                at: Utc::now(),
                order_id: None,
            },
        );
        let path = if o.side == Side::Buy {
            "/order/v2/buy"
        } else {
            "/order/v2/sell"
        };
        let body = json!({"symbol": code(&o.symbol), "price": price.trunc().to_string().parse::<i64>().unwrap_or_default(), "shares": o.qty.trunc().to_string().parse::<i64>().unwrap_or_default(), "board_type": "RG"});
        let (status_code, v) = self
            .call(reqwest::Method::POST, path, Some(body))
            .await
            .map_err(|e| SubmitError::Uncertain(e.to_string()))?;
        if !status_code.is_success() {
            let msg = format!("HTTP {}", status_code.as_u16());
            return if status_code.is_client_error()
                && status_code.as_u16() != 408
                && status_code.as_u16() != 401
            {
                self.sent.lock().remove(&o.client_order_id);
                Err(SubmitError::Rejected(msg))
            } else {
                Err(SubmitError::Uncertain(msg))
            };
        }
        let id = v["data"]["order_id"]
            .as_str()
            .ok_or_else(|| SubmitError::Uncertain("order accepted without order_id".into()))?
            .to_string();
        if let Some(s) = self.sent.lock().get_mut(&o.client_order_id) {
            s.order_id = Some(id.clone());
        }
        Ok(BrokerOrder {
            id,
            client_order_id: Some(o.client_order_id.clone()),
            symbol: o.symbol.clone(),
            side: o.side,
            qty: o.qty,
            filled_qty: Decimal::ZERO,
            filled_avg_price: None,
            status: OrderStatus::New,
        })
    }

    async fn cancel(
        &self,
        _symbol: &str,
        _client_order_id: &str,
        broker_order_id: &str,
    ) -> Result<(), CancelError> {
        let (code, _) = self
            .call(
                reqwest::Method::POST,
                "/order/v2/cancel",
                Some(json!({"order_id": broker_order_id})),
            )
            .await
            .map_err(|e| CancelError::Uncertain(e.to_string()))?;
        if code.is_success() {
            Ok(())
        } else if code.is_server_error() {
            Err(CancelError::Uncertain(format!("HTTP {}", code.as_u16())))
        } else {
            Err(CancelError::Other(format!("HTTP {}", code.as_u16())))
        }
    }

    /// One fill per order that reached a terminal state with executions: the order list reports
    /// only cumulative quantities, so a still-working order yields no fill yet.
    async fn fills(&self, symbols: &[String], _since: Option<DateTime<Utc>>) -> Result<Vec<Fill>> {
        let sent = self.sent.lock().clone();
        Ok(self
            .order_list()
            .await?
            .into_iter()
            .filter(|o| {
                !o.filled_qty.is_zero()
                    && matches!(
                        o.status,
                        OrderStatus::Filled | OrderStatus::Canceled | OrderStatus::Expired
                    )
            })
            .filter_map(|o| {
                let symbol = Self::broker_symbol(&o.symbol);
                let client = sent
                    .iter()
                    .find(|(_, s)| s.order_id.as_deref() == Some(&o.id))
                    .map(|(k, _)| k.clone());
                symbols.contains(&symbol).then(|| Fill {
                    activity_id: o.id.clone(),
                    order_id: o.id,
                    client_order_id: client,
                    symbol,
                    side: o.side,
                    qty: o.filled_qty,
                    price: o.filled_avg_price.unwrap_or_default(),
                    fee_base: Decimal::ZERO,
                    ts: Utc::now(),
                })
            })
            .filter(|f| f.price > Decimal::ZERO)
            .collect())
    }

    async fn rules(&self, symbol: &str) -> Result<InstrumentRules> {
        self.market.rules(symbol).await
    }

    async fn quote(&self, symbol: &str) -> Result<Quote> {
        self.market.quote(symbol).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::market::idx_rules;
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    struct FixedAuth;
    #[async_trait]
    impl StockbitAuth for FixedAuth {
        async fn main_token(&self) -> Result<String> {
            Ok("MAIN".into())
        }
    }

    struct NoMarket;
    #[async_trait]
    impl MarketData for NoMarket {
        async fn rules(&self, _: &str) -> Result<InstrumentRules> {
            Ok(idx_rules())
        }
        async fn quote(&self, _: &str) -> Result<Quote> {
            bail!("no quote")
        }
    }

    async fn setup() -> (MockServer, StockbitBroker) {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/sekuritas/auth/token"))
            .and(header("Authorization", "Bearer MAIN"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data": {"token": "SEK"}})),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/auth/v2/login"))
            .and(body_partial_json(
                json!({"login_token": "SEK", "pin": "123456"}),
            ))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"data": {"access_token": "TRADE"}})),
            )
            .mount(&server)
            .await;
        let b = StockbitBroker::new(
            reqwest::Client::new(),
            Arc::new(FixedAuth),
            "123456".into(),
            Arc::new(NoMarket),
        )
        .with_base_urls(server.uri(), server.uri());
        (server, b)
    }

    fn order(id: &str, status: &str, done: i64, open: i64, avg: i64) -> Value {
        json!({"order_id": id, "symbol": "BBCA", "status_text": status, "side": "SIDE_BUY",
               "price": {"order": 9000, "average": avg}, "qty": {"lot_done": done, "lot_open": open},
               "time": {"ordered_at": Utc::now().to_rfc3339()}})
    }

    fn req() -> OrderRequest {
        OrderRequest {
            client_order_id: "kwn-1".into(),
            symbol: "BBCA.JK".into(),
            side: Side::Buy,
            qty: Decimal::from(200),
            order_type: OrderType::Limit,
            limit_price: Some(Decimal::from(9000)),
        }
    }

    #[tokio::test]
    async fn submit_logs_in_with_pin_and_sends_whole_shares_with_ui_ref() {
        let (server, b) = setup().await;
        Mock::given(method("POST"))
            .and(path("/order/v2/buy"))
            .and(header("Authorization", "Bearer TRADE"))
            .and(body_partial_json(
                json!({"symbol": "BBCA", "price": 9000, "shares": 200, "board_type": "RG"}),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data": {"order_id": "XL1"}})),
            )
            .mount(&server)
            .await;
        let o = b.submit(&req()).await.unwrap();
        assert_eq!(o.id, "XL1");
        let body: Value = serde_json::from_slice(
            &server
                .received_requests()
                .await
                .unwrap()
                .last()
                .unwrap()
                .body,
        )
        .unwrap();
        assert!(body["ui_ref"].as_str().unwrap().starts_with('W'));
        let odd = OrderRequest {
            qty: Decimal::from(150),
            ..req()
        };
        assert!(matches!(
            b.submit(&odd).await,
            Err(SubmitError::Rejected(_))
        ));
    }

    #[tokio::test]
    async fn uncertain_submit_is_matched_only_when_unique() {
        let (server, b) = setup().await;
        Mock::given(method("POST"))
            .and(path("/order/v2/buy"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        assert!(matches!(
            b.submit(&req()).await,
            Err(SubmitError::Uncertain(_))
        ));
        let list =
            |orders: Vec<Value>| ResponseTemplate::new(200).set_body_json(json!({"data": orders}));
        Mock::given(method("GET"))
            .and(path("/order/v2/list"))
            .respond_with(list(vec![order("XL1", "OPEN", 0, 2, 0)]))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let found = b
            .order_by_client_id("BBCA.JK", "kwn-1", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (found.id.as_str(), found.symbol.as_str(), found.qty),
            ("XL1", "BBCA.JK", Decimal::from(200))
        );
        // Two candidates with identical shape: ambiguous, so unresolved.
        let (server2, b2) = setup().await;
        Mock::given(method("POST"))
            .and(path("/order/v2/buy"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server2)
            .await;
        let _ = b2.submit(&req()).await;
        Mock::given(method("GET"))
            .and(path("/order/v2/list"))
            .respond_with(list(vec![
                order("A", "OPEN", 0, 2, 0),
                order("B", "OPEN", 0, 2, 0),
            ]))
            .mount(&server2)
            .await;
        assert!(
            b2.order_by_client_id("BBCA.JK", "kwn-1", None)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn order_list_maps_lots_to_shares_and_emits_fill_only_when_terminal() {
        let (server, b) = setup().await;
        Mock::given(method("GET"))
            .and(path("/order/v2/list"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [
                order("W1", "PARTIAL", 1, 1, 9000), order("F1", "MATCH", 2, 0, 9010)
            ]})))
            .mount(&server)
            .await;
        let fills = b.fills(&["BBCA.JK".into()], None).await.unwrap();
        assert_eq!(fills.len(), 1);
        assert_eq!(
            (fills[0].qty, fills[0].price),
            (Decimal::from(200), Decimal::from(9010))
        );
        let open = b.open_orders(&[]).await.unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(
            (open[0].filled_qty, open[0].qty),
            (Decimal::from(100), Decimal::from(200))
        );
    }
}
