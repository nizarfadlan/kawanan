//! Binance spot over signed REST (HMAC-SHA256), used for live, demo and testnet accounts.
//!
//! The typed `nautilus-binance` client was not used: it is LGPL-3.0, pulls the whole Nautilus
//! runtime and needs an instrument cache, while the handful of endpoints below are enough.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use hmac::{Hmac, Mac};
use rust_decimal::Decimal;
use serde_json::Value;
use sha2::Sha256;

use super::broker::{Broker, MarketData};
use super::types::*;

pub fn base_url(env: Env) -> Result<&'static str> {
    Ok(match env {
        Env::Live => "https://api.binance.com",
        Env::Testnet => "https://testnet.binance.vision",
        Env::Demo => "https://demo-api.binance.com",
        Env::Paper => bail!("binance has no paper environment"),
    })
}

pub fn sign(secret: &str, query: &str) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key length");
    mac.update(query.as_bytes());
    mac.finalize()
        .into_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub struct BinanceBroker {
    http: reqwest::Client,
    base: String,
    env: Env,
    api_key: String,
    api_secret: String,
    quote_asset: String,
    /// Assets that are never treated as positions (fee-discount BNB).
    ignore: HashSet<String>,
}

fn dec(v: &Value, key: &str) -> Result<Decimal> {
    v.get(key)
        .and_then(|x| x.as_str())
        .with_context(|| format!("missing {key}"))?
        .parse()
        .with_context(|| format!("invalid {key}"))
}

fn status(s: &str) -> OrderStatus {
    match s {
        "NEW" => OrderStatus::New,
        "PARTIALLY_FILLED" => OrderStatus::PartiallyFilled,
        "FILLED" => OrderStatus::Filled,
        "PENDING_CANCEL" => OrderStatus::PendingCancel,
        "CANCELED" => OrderStatus::Canceled,
        "EXPIRED" | "EXPIRED_IN_MATCH" => OrderStatus::Expired,
        "REJECTED" => OrderStatus::Rejected,
        _ => OrderStatus::Unknown,
    }
}

pub fn parse_order(v: &Value) -> Result<BrokerOrder> {
    let executed = dec(v, "executedQty")?;
    let quote_qty = dec(v, "cummulativeQuoteQty")?;
    Ok(BrokerOrder {
        id: v["orderId"]
            .as_i64()
            .map(|i| i.to_string())
            .or_else(|| v["orderId"].as_str().map(String::from))
            .context("missing orderId")?,
        client_order_id: v["clientOrderId"].as_str().map(String::from),
        symbol: v["symbol"].as_str().context("missing symbol")?.into(),
        side: match v["side"].as_str() {
            Some("BUY") => Side::Buy,
            Some("SELL") => Side::Sell,
            _ => bail!("invalid order side"),
        },
        qty: dec(v, "origQty")?,
        filled_qty: executed,
        filled_avg_price: (!executed.is_zero()).then(|| quote_qty / executed),
        status: status(v["status"].as_str().unwrap_or("")),
    })
}

impl BinanceBroker {
    pub fn new(
        http: reqwest::Client,
        env: Env,
        api_key: String,
        api_secret: String,
        quote_asset: &str,
    ) -> Result<Self> {
        Ok(Self {
            http,
            base: base_url(env)?.into(),
            env,
            api_key,
            api_secret,
            quote_asset: quote_asset.into(),
            ignore: HashSet::from(["BNB".to_string()]),
        })
    }

    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    fn query(&self, params: &[(&str, String)]) -> String {
        let mut ser = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in params {
            ser.append_pair(k, v);
        }
        ser.append_pair("recvWindow", "5000")
            .append_pair("timestamp", &Utc::now().timestamp_millis().to_string());
        let q = ser.finish();
        let sig = sign(&self.api_secret, &q);
        format!("{q}&signature={sig}")
    }

    async fn signed(
        &self,
        method: reqwest::Method,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<(reqwest::StatusCode, Value)> {
        let url = format!("{}{}?{}", self.base, path, self.query(params));
        let resp = self
            .http
            .request(method, url)
            .header("X-MBX-APIKEY", &self.api_key)
            .send()
            .await?;
        let code = resp.status();
        let body = resp.json::<Value>().await.unwrap_or(Value::Null);
        Ok((code, body))
    }

    async fn signed_ok(
        &self,
        method: reqwest::Method,
        path: &str,
        params: &[(&str, String)],
    ) -> Result<Value> {
        let (code, body) = self.signed(method, path, params).await?;
        if !code.is_success() {
            // Never echo the body verbatim: keep only Binance's numeric code.
            bail!("binance HTTP {} code {}", code.as_u16(), body["code"]);
        }
        Ok(body)
    }

    async fn public(&self, path: &str, params: &[(&str, &str)]) -> Result<Value> {
        let q = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(params)
            .finish();
        let resp = self
            .http
            .get(format!("{}{}?{}", self.base, path, q))
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("binance HTTP {}", resp.status().as_u16());
        }
        Ok(resp.json().await?)
    }

    async fn balances(&self) -> Result<(bool, Vec<(String, Decimal, Decimal)>)> {
        let acct = self
            .signed_ok(reqwest::Method::GET, "/api/v3/account", &[])
            .await?;
        let mut rows = Vec::new();
        for b in acct["balances"].as_array().context("missing balances")? {
            let (free, locked) = (dec(b, "free")?, dec(b, "locked")?);
            if !(free + locked).is_zero() {
                rows.push((
                    b["asset"].as_str().context("asset")?.to_string(),
                    free,
                    locked,
                ));
            }
        }
        Ok((acct["canTrade"].as_bool().unwrap_or(false), rows))
    }
}

#[async_trait]
impl MarketData for BinanceBroker {
    async fn rules(&self, symbol: &str) -> Result<InstrumentRules> {
        let info = self
            .public("/api/v3/exchangeInfo", &[("symbol", symbol)])
            .await?;
        let s = info["symbols"]
            .get(0)
            .with_context(|| format!("unknown symbol {symbol}"))?;
        let mut rules = InstrumentRules {
            qty_step: Decimal::ZERO,
            price_tick: PriceTick::None,
            min_notional: Decimal::ZERO,
            tradable: s["status"] == "TRADING"
                && s["isSpotTradingAllowed"].as_bool().unwrap_or(true),
            limit_orders: false,
        };
        for f in s["filters"].as_array().into_iter().flatten() {
            match f["filterType"].as_str() {
                Some("LOT_SIZE") => rules.qty_step = dec(f, "stepSize")?,
                Some("PRICE_FILTER") => rules.price_tick = PriceTick::Fixed(dec(f, "tickSize")?),
                Some("NOTIONAL" | "MIN_NOTIONAL") => rules.min_notional = dec(f, "minNotional")?,
                _ => {}
            }
        }
        if rules.qty_step.is_zero() {
            bail!("exchangeInfo has no LOT_SIZE for {symbol}");
        }
        Ok(rules)
    }

    async fn quote(&self, symbol: &str) -> Result<Quote> {
        let book = self
            .public("/api/v3/ticker/bookTicker", &[("symbol", symbol)])
            .await?;
        let last = self
            .public("/api/v3/ticker/price", &[("symbol", symbol)])
            .await?;
        Ok(Quote {
            bid: dec(&book, "bidPrice")?,
            ask: dec(&book, "askPrice")?,
            last: dec(&last, "price")?,
            ts: Utc::now(),
        })
    }
}

#[async_trait]
impl Broker for BinanceBroker {
    fn venue(&self) -> Venue {
        Venue::Binance
    }

    fn environment(&self) -> Env {
        self.env
    }

    async fn account(&self) -> Result<AccountSnapshot> {
        let (can_trade, rows) = self.balances().await?;
        let mut cash = Decimal::ZERO;
        let mut equity = Decimal::ZERO;
        let mut priced: Option<HashMap<String, Decimal>> = None;
        for (asset, free, locked) in rows {
            let total = free + locked;
            if asset == self.quote_asset {
                cash = free;
                equity += total;
            } else if !self.ignore.contains(&asset) {
                if priced.is_none() {
                    let all = self.public("/api/v3/ticker/price", &[]).await?;
                    priced = Some(
                        all.as_array()
                            .context("ticker list")?
                            .iter()
                            .filter_map(|t| {
                                Some((
                                    t["symbol"].as_str()?.to_string(),
                                    t["price"].as_str()?.parse().ok()?,
                                ))
                            })
                            .collect(),
                    );
                }
                let sym = format!("{asset}{}", self.quote_asset);
                let px = priced
                    .as_ref()
                    .and_then(|m| m.get(&sym))
                    .ok_or_else(|| anyhow!("no price for {sym}"))?;
                equity += total * px;
            }
        }
        Ok(AccountSnapshot {
            equity,
            cash,
            baseline_equity: Some(equity),
            currency: self.quote_asset.clone(),
            can_trade,
        })
    }

    async fn positions(&self) -> Result<Vec<Position>> {
        let (_, rows) = self.balances().await?;
        Ok(rows
            .into_iter()
            .filter(|(a, ..)| *a != self.quote_asset && !self.ignore.contains(a))
            .map(|(a, free, locked)| Position {
                symbol: format!("{a}{}", self.quote_asset),
                qty: free + locked,
                unrealized_pnl: None,
            })
            .collect())
    }

    async fn open_orders(&self, _symbols: &[String]) -> Result<Vec<BrokerOrder>> {
        let v = self
            .signed_ok(reqwest::Method::GET, "/api/v3/openOrders", &[])
            .await?;
        v.as_array()
            .context("open orders")?
            .iter()
            .map(parse_order)
            .collect()
    }

    async fn order_by_client_id(
        &self,
        symbol: &str,
        client_order_id: &str,
        _: Option<&str>,
    ) -> Result<Option<BrokerOrder>> {
        let params = [
            ("symbol", symbol.to_string()),
            ("origClientOrderId", client_order_id.to_string()),
        ];
        let (code, body) = self
            .signed(reqwest::Method::GET, "/api/v3/order", &params)
            .await?;
        if body["code"] == -2013 {
            return Ok(None); // "Order does not exist"
        }
        if !code.is_success() {
            bail!("binance HTTP {} code {}", code.as_u16(), body["code"]);
        }
        parse_order(&body).map(Some)
    }

    async fn submit(&self, o: &OrderRequest) -> Result<BrokerOrder, SubmitError> {
        let mut params = vec![
            ("symbol", o.symbol.clone()),
            (
                "side",
                if o.side == Side::Buy { "BUY" } else { "SELL" }.to_string(),
            ),
            ("quantity", o.qty.normalize().to_string()),
            ("newClientOrderId", o.client_order_id.clone()),
            ("newOrderRespType", "ACK".to_string()),
        ];
        match (o.order_type, o.limit_price) {
            (OrderType::Market, _) => params.push(("type", "MARKET".into())),
            (OrderType::Limit, Some(p)) => {
                params.push(("type", "LIMIT".into()));
                params.push(("timeInForce", "GTC".into()));
                params.push(("price", p.normalize().to_string()));
            }
            (OrderType::Limit, None) => {
                return Err(SubmitError::Rejected("limit order without price".into()));
            }
        }
        let (code, body) = self
            .signed(reqwest::Method::POST, "/api/v3/order", &params)
            .await
            .map_err(|e| SubmitError::Uncertain(e.to_string()))?;
        if code.is_success() {
            // ACK carries no quantities; the follow-up lookup by client id fills the real state.
            return Ok(BrokerOrder {
                id: body["orderId"]
                    .as_i64()
                    .map(|i| i.to_string())
                    .unwrap_or_default(),
                client_order_id: Some(o.client_order_id.clone()),
                symbol: o.symbol.clone(),
                side: o.side,
                qty: o.qty,
                filled_qty: Decimal::ZERO,
                filled_avg_price: None,
                status: OrderStatus::New,
            });
        }
        let msg = format!("HTTP {} code {}", code.as_u16(), body["code"]);
        if code.as_u16() == 408 || code.is_server_error() {
            Err(SubmitError::Uncertain(msg))
        } else {
            Err(SubmitError::Rejected(msg))
        }
    }

    async fn cancel(
        &self,
        symbol: &str,
        _client_order_id: &str,
        broker_order_id: &str,
    ) -> Result<(), CancelError> {
        let params = [
            ("symbol", symbol.to_string()),
            ("orderId", broker_order_id.to_string()),
        ];
        let (code, body) = self
            .signed(reqwest::Method::DELETE, "/api/v3/order", &params)
            .await
            .map_err(|e| CancelError::Uncertain(e.to_string()))?;
        if code.is_success() {
            Ok(())
        } else if code.is_server_error() || code.as_u16() == 408 {
            Err(CancelError::Uncertain(format!("HTTP {}", code.as_u16())))
        } else {
            Err(CancelError::Other(format!(
                "HTTP {} code {}",
                code.as_u16(),
                body["code"]
            )))
        }
    }

    async fn fills(&self, symbols: &[String], since: Option<DateTime<Utc>>) -> Result<Vec<Fill>> {
        let mut out = Vec::new();
        for symbol in symbols {
            let mut params = vec![("symbol", symbol.clone()), ("limit", "1000".to_string())];
            if let Some(s) = since {
                params.push(("startTime", s.timestamp_millis().to_string()));
            }
            let trades = self
                .signed_ok(reqwest::Method::GET, "/api/v3/myTrades", &params)
                .await?;
            let base = symbol
                .strip_suffix(self.quote_asset.as_str())
                .unwrap_or(symbol);
            for t in trades.as_array().context("trades")? {
                let fee_base = if t["commissionAsset"] == base {
                    dec(t, "commission")?
                } else {
                    Decimal::ZERO
                };
                out.push(Fill {
                    activity_id: format!("{symbol}-{}", t["id"]),
                    order_id: t["orderId"].to_string(),
                    client_order_id: None,
                    symbol: symbol.clone(),
                    side: if t["isBuyer"].as_bool().context("isBuyer")? {
                        Side::Buy
                    } else {
                        Side::Sell
                    },
                    qty: dec(t, "qty")?,
                    price: dec(t, "price")?,
                    fee_base,
                    ts: Utc
                        .timestamp_millis_opt(t["time"].as_i64().context("time")?)
                        .single()
                        .context("time")?,
                });
            }
        }
        Ok(out)
    }

    async fn rules(&self, symbol: &str) -> Result<InstrumentRules> {
        MarketData::rules(self, symbol).await
    }

    async fn quote(&self, symbol: &str) -> Result<Quote> {
        MarketData::quote(self, symbol).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn hmac_known_answer_from_binance_docs() {
        let secret = "NhqPtmdSJYdKjVHjA7PZj4Mge3R5YNiP1e3UZjInClVN65XAbvqqM6A7H5fATj0j";
        let q = "symbol=LTCBTC&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=0.1&recvWindow=5000&timestamp=1499827319559";
        assert_eq!(
            sign(secret, q),
            "c8db56825ae71d6d79447849e617115f4a920fa2acdcab2b053c4b2838bd6b71"
        );
    }

    fn broker(server: &MockServer) -> BinanceBroker {
        BinanceBroker::new(
            reqwest::Client::new(),
            Env::Testnet,
            "KEY".into(),
            "SECRET".into(),
            "USDT",
        )
        .unwrap()
        .with_base_url(server.uri())
    }

    fn req() -> OrderRequest {
        OrderRequest {
            client_order_id: "kwn-abcd1234-0-deadbeef".into(),
            symbol: "BTCUSDT".into(),
            side: Side::Buy,
            qty: "0.010".parse().unwrap(),
            order_type: OrderType::Market,
            limit_price: None,
        }
    }

    #[tokio::test]
    async fn submit_sends_signed_market_order_and_classifies_failures() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v3/order"))
            .and(header("X-MBX-APIKEY", "KEY"))
            .and(query_param("type", "MARKET"))
            .and(query_param("quantity", "0.01"))
            .and(query_param("newClientOrderId", "kwn-abcd1234-0-deadbeef"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({"orderId": 42})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let b = broker(&server);
        let o = b.submit(&req()).await.unwrap();
        assert_eq!(o.id, "42");
        let sig_seen = server.received_requests().await.unwrap()[0]
            .url
            .query()
            .unwrap()
            .contains("&signature=");
        assert!(sig_seen);

        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(400).set_body_json(serde_json::json!({"code": -1013})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert!(
            matches!(b.submit(&req()).await, Err(SubmitError::Rejected(m)) if m.contains("-1013"))
        );
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        assert!(matches!(
            b.submit(&req()).await,
            Err(SubmitError::Uncertain(_))
        ));
    }

    #[tokio::test]
    async fn lookup_maps_unknown_order_to_none_and_parses_average_price() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v3/order"))
            .and(query_param("origClientOrderId", "known"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "orderId": 7, "clientOrderId": "known", "symbol": "BTCUSDT", "side": "BUY", "status": "FILLED",
                "origQty": "0.5", "executedQty": "0.5", "cummulativeQuoteQty": "25000"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/v3/order"))
            .respond_with(
                ResponseTemplate::new(400).set_body_json(serde_json::json!({"code": -2013})),
            )
            .mount(&server)
            .await;
        let b = broker(&server);
        let o = b
            .order_by_client_id("BTCUSDT", "known", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (o.status, o.filled_avg_price),
            (OrderStatus::Filled, Some(Decimal::from(50000)))
        );
        assert!(
            b.order_by_client_id("BTCUSDT", "missing", None)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn positions_exclude_quote_and_fee_asset_and_fills_net_base_fee() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v3/account"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "canTrade": true,
                "balances": [
                    {"asset": "USDT", "free": "900", "locked": "0"},
                    {"asset": "BTC", "free": "0.0019", "locked": "0"},
                    {"asset": "BNB", "free": "1", "locked": "0"}
                ]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET")).and(path("/api/v3/myTrades")).respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": 1, "orderId": 7, "price": "50000", "qty": "0.002", "commission": "0.0001", "commissionAsset": "BTC", "time": 1700000000000i64, "isBuyer": true}
        ]))).mount(&server).await;
        let b = broker(&server);
        let p = b.positions().await.unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].symbol, "BTCUSDT");
        let f = b.fills(&["BTCUSDT".into()], None).await.unwrap();
        assert_eq!(f[0].fee_base, "0.0001".parse::<Decimal>().unwrap());
        assert_eq!(f[0].order_id, "7");
    }
}
