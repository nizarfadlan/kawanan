//! Ajaib Coin Exchange spot (https://ajaib.gitbook.io/ajaib-exchange-open-api), Ed25519-signed REST.
//!
//! Ajaib documents no testnet: `testnet` accounts are simulated by `PaperBroker` over this
//! module's market data (see `AjaibBroker` implementing `MarketData`).

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, TimeZone, Utc};
use ed25519_dalek::pkcs8::DecodePrivateKey;
use ed25519_dalek::{Signer, SigningKey};
use rust_decimal::Decimal;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::broker::{Broker, MarketData};
use super::types::*;

pub const BASE_URL: &str = "https://api.crypto.ajaib.co.id";

/// Quote currencies Ajaib lists pairs in (`BTC_IDR`, `BTC_USDT`).
const QUOTE_ASSETS: [&str; 2] = ["IDR", "USDT"];

/// Ajaib only accepts UUIDv4-shaped client ids: derive one deterministically from ours.
pub fn wire_client_id(client_order_id: &str) -> String {
    let h = Sha256::digest(format!("kwn-ajaib|{client_order_id}"));
    let mut b = [0u8; 16];
    b.copy_from_slice(&h[..16]);
    uuid::Builder::from_random_bytes(b).into_uuid().to_string()
}

/// Sorted, URL-encoded query with the base64 Ed25519 signature appended (URL-encoded).
pub fn signed_query(key: &SigningKey, params: &[(&str, String)]) -> String {
    let mut sorted: Vec<&(&str, String)> = params.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in sorted {
        ser.append_pair(k, v);
    }
    let payload = ser.finish();
    let sig = STANDARD.encode(key.sign(payload.as_bytes()).to_bytes());
    let enc: String = url::form_urlencoded::byte_serialize(sig.as_bytes()).collect();
    format!("{payload}&signature={enc}")
}

pub fn parse_key(pem: &str) -> Result<SigningKey> {
    SigningKey::from_pkcs8_pem(pem.trim())
        .map_err(|_| anyhow!("ajaib private key is not a valid Ed25519 PKCS#8 PEM"))
}

pub struct AjaibBroker {
    http: reqwest::Client,
    base: String,
    api_key: String,
    key: SigningKey,
    quote_asset: String,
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
        "NEW" | "OPEN" => OrderStatus::New,
        "PARTIALLY_FILLED" => OrderStatus::PartiallyFilled,
        "FILLED" => OrderStatus::Filled,
        "CANCELLED" | "CANCELED" | "PARTIALLY_CANCELLED" => OrderStatus::Canceled,
        "EXPIRED" | "PARTIALLY_EXPIRED" | "EXPIRED_IN_MATCH" | "PARTIALLY_EXPIRED_IN_MATCH" => {
            OrderStatus::Expired
        }
        "REJECTED" => OrderStatus::Rejected,
        _ => OrderStatus::Unknown,
    }
}

fn parse_order(v: &Value, original_client_id: Option<&str>) -> Result<BrokerOrder> {
    let executed = dec(v, "executedQty")?;
    let quote_qty = dec(v, "cummulativeQuoteQty")?;
    Ok(BrokerOrder {
        id: v["orderId"].as_str().context("missing orderId")?.into(),
        client_order_id: original_client_id
            .map(String::from)
            .or_else(|| v["clientOrderId"].as_str().map(String::from)),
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

impl AjaibBroker {
    pub fn new(
        http: reqwest::Client,
        api_key: String,
        private_key_pem: &str,
        quote_asset: &str,
    ) -> Result<Self> {
        Ok(Self {
            http,
            base: BASE_URL.into(),
            api_key,
            key: parse_key(private_key_pem)?,
            quote_asset: quote_asset.into(),
        })
    }

    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }

    fn stamp(&self, mut params: Vec<(&'static str, String)>) -> String {
        params.push(("timestamp", Utc::now().timestamp_millis().to_string()));
        params.push(("recvWindow", "5000".into()));
        signed_query(&self.key, &params)
    }

    /// GET/DELETE carry the query in the URL; POST sends it as a form body.
    async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        params: Vec<(&'static str, String)>,
    ) -> Result<(reqwest::StatusCode, Value)> {
        let q = self.stamp(params);
        let post = method == reqwest::Method::POST;
        let url = if post {
            format!("{}{path}", self.base)
        } else {
            format!("{}{path}?{q}", self.base)
        };
        let mut req = self
            .http
            .request(method, url)
            .header("X-MBX-APIKEY", &self.api_key);
        if post {
            req = req
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(q);
        }
        let resp = req.send().await?;
        let code = resp.status();
        Ok((code, resp.json::<Value>().await.unwrap_or(Value::Null)))
    }

    async fn call_ok(
        &self,
        method: reqwest::Method,
        path: &str,
        params: Vec<(&'static str, String)>,
    ) -> Result<Value> {
        let (code, body) = self.call(method, path, params).await?;
        if !code.is_success() {
            bail!("ajaib HTTP {} code {}", code.as_u16(), body["code"]);
        }
        Ok(body)
    }

    async fn balances(&self) -> Result<Vec<(String, Decimal, Decimal)>> {
        let acct = self
            .call_ok(reqwest::Method::GET, "/v1/account", vec![])
            .await?;
        let mut rows = Vec::new();
        for b in acct["balances"].as_array().context("missing balances")? {
            let (free, locked) = (dec(b, "free")?, dec(b, "locked")?);
            let asset = b["asset"].as_str().context("asset")?.to_string();
            // The other quote currency (e.g. an IDR wallet on a USDT account) has no pair to price it.
            let foreign_quote = QUOTE_ASSETS.contains(&asset.as_str()) && asset != self.quote_asset;
            if !(free + locked).is_zero() && !foreign_quote {
                rows.push((asset, free, locked));
            }
        }
        Ok(rows)
    }

    fn pair(&self, asset: &str) -> String {
        format!("{asset}_{}", self.quote_asset)
    }

    async fn book(&self, symbols: &[String]) -> Result<Vec<Value>> {
        let list = serde_json::to_string(symbols)?;
        let v = self
            .call_ok(
                reqwest::Method::GET,
                "/v1/ticker/book-ticker",
                vec![("symbols", list)],
            )
            .await?;
        Ok(v.as_array().context("book ticker")?.clone())
    }
}

fn quote_from(t: &Value) -> Result<Quote> {
    let (bid, ask) = (dec(t, "bidPrice")?, dec(t, "askPrice")?);
    Ok(Quote {
        bid,
        ask,
        last: (bid + ask) / Decimal::TWO,
        ts: Utc::now(),
    })
}

#[async_trait]
impl MarketData for AjaibBroker {
    async fn rules(&self, symbol: &str) -> Result<InstrumentRules> {
        let info = self
            .call_ok(
                reqwest::Method::GET,
                "/v1/exchange-info",
                vec![("symbols", serde_json::to_string(&[symbol])?)],
            )
            .await?;
        let s = info["symbols"]
            .get(0)
            .with_context(|| format!("unknown symbol {symbol}"))?;
        let mut rules = InstrumentRules {
            qty_step: Decimal::ZERO,
            price_tick: PriceTick::None,
            min_notional: Decimal::ZERO,
            tradable: s["isSpotTradingAllowed"].as_bool().unwrap_or(false),
            limit_orders: true, // MARKET buys need quoteOrderQty; limit orders keep the base quantity exact
        };
        for f in s["filters"].as_array().into_iter().flatten() {
            match f["filterType"].as_str() {
                Some("LOT_SIZE") => rules.qty_step = dec(f, "stepSize")?,
                Some("PRICE_FILTER") => {
                    let t = dec(f, "tickSize")?;
                    if !t.is_zero() {
                        rules.price_tick = PriceTick::Fixed(t);
                    }
                }
                Some("MIN_NOTIONAL") => rules.min_notional = dec(f, "minNotional")?,
                _ => {}
            }
        }
        if rules.qty_step.is_zero() {
            bail!("exchange-info has no LOT_SIZE for {symbol}");
        }
        Ok(rules)
    }

    async fn quote(&self, symbol: &str) -> Result<Quote> {
        let rows = self.book(&[symbol.to_string()]).await?;
        quote_from(
            rows.first()
                .with_context(|| format!("no book ticker for {symbol}"))?,
        )
    }
}

#[async_trait]
impl Broker for AjaibBroker {
    fn venue(&self) -> Venue {
        Venue::Ajaib
    }

    fn environment(&self) -> Env {
        Env::Live
    }

    fn wire_client_id(&self, client_order_id: &str) -> String {
        wire_client_id(client_order_id)
    }

    async fn account(&self) -> Result<AccountSnapshot> {
        let rows = self.balances().await?;
        let held: Vec<String> = rows
            .iter()
            .filter(|(a, ..)| *a != self.quote_asset)
            .map(|(a, ..)| self.pair(a))
            .collect();
        let book = if held.is_empty() {
            vec![]
        } else {
            self.book(&held).await?
        };
        let (mut cash, mut equity) = (Decimal::ZERO, Decimal::ZERO);
        for (asset, free, locked) in rows {
            if asset == self.quote_asset {
                cash = free;
                equity += free + locked;
            } else {
                let sym = self.pair(&asset);
                let t = book
                    .iter()
                    .find(|t| t["symbol"] == sym.as_str())
                    .ok_or_else(|| anyhow!("no price for {sym}"))?;
                equity += (free + locked) * quote_from(t)?.last;
            }
        }
        Ok(AccountSnapshot {
            equity,
            cash,
            baseline_equity: Some(equity),
            currency: self.quote_asset.clone(),
            can_trade: true,
        })
    }

    async fn positions(&self) -> Result<Vec<Position>> {
        Ok(self
            .balances()
            .await?
            .into_iter()
            .filter(|(a, ..)| *a != self.quote_asset)
            .map(|(a, free, locked)| Position {
                symbol: self.pair(&a),
                qty: free + locked,
                unrealized_pnl: None,
            })
            .collect())
    }

    async fn open_orders(&self, symbols: &[String]) -> Result<Vec<BrokerOrder>> {
        let mut out = Vec::new();
        for s in symbols {
            let v = self
                .call_ok(
                    reqwest::Method::GET,
                    "/v1/order/open",
                    vec![("symbol", s.clone())],
                )
                .await?;
            for o in v.as_array().context("open orders")? {
                out.push(parse_order(o, None)?);
            }
        }
        Ok(out)
    }

    async fn order_by_client_id(
        &self,
        symbol: &str,
        client_order_id: &str,
        _: Option<&str>,
    ) -> Result<Option<BrokerOrder>> {
        let params = vec![
            ("symbol", symbol.to_string()),
            ("origClientOrderId", wire_client_id(client_order_id)),
        ];
        let (code, body) = self.call(reqwest::Method::GET, "/v1/order", params).await?;
        if body["code"] == -2013 {
            return Ok(None);
        }
        if !code.is_success() {
            bail!("ajaib HTTP {} code {}", code.as_u16(), body["code"]);
        }
        parse_order(&body, Some(client_order_id)).map(Some)
    }

    async fn submit(&self, o: &OrderRequest) -> Result<BrokerOrder, SubmitError> {
        let mut params = vec![
            ("symbol", o.symbol.clone()),
            (
                "side",
                if o.side == Side::Buy { "BUY" } else { "SELL" }.to_string(),
            ),
            ("quantity", o.qty.normalize().to_string()),
            ("newClientOrderId", wire_client_id(&o.client_order_id)),
        ];
        match (o.order_type, o.limit_price, o.side) {
            (OrderType::Limit, Some(p), _) => {
                params.push(("type", "LIMIT".into()));
                params.push(("timeInForce", "GTC".into()));
                params.push(("price", p.normalize().to_string()));
            }
            (OrderType::Market, _, Side::Sell) => params.push(("type", "MARKET".into())),
            _ => {
                return Err(SubmitError::Rejected(
                    "ajaib needs a limit price (market buys take a quote amount)".into(),
                ));
            }
        }
        let (code, body) = self
            .call(reqwest::Method::POST, "/v1/order", params)
            .await
            .map_err(|e| SubmitError::Uncertain(e.to_string()))?;
        if code.is_success() {
            return parse_order(&body, Some(&o.client_order_id))
                .map_err(|e| SubmitError::Uncertain(e.to_string()));
        }
        let msg = format!("HTTP {} code {}", code.as_u16(), body["code"]);
        // 5xx and -1006/-1007 leave the execution status unknown.
        if code.is_server_error()
            || code.as_u16() == 408
            || matches!(body["code"].as_i64(), Some(-1006 | -1007))
        {
            Err(SubmitError::Uncertain(msg))
        } else {
            Err(SubmitError::Rejected(msg))
        }
    }

    async fn cancel(
        &self,
        symbol: &str,
        client_order_id: &str,
        _broker_order_id: &str,
    ) -> Result<(), CancelError> {
        let params = vec![
            ("symbol", symbol.to_string()),
            ("origClientOrderId", wire_client_id(client_order_id)),
            ("newClientOrderId", uuid::Uuid::new_v4().to_string()),
        ];
        let (code, body) = self
            .call(reqwest::Method::DELETE, "/v1/order", params)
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
                .call_ok(reqwest::Method::GET, "/v1/trades", params)
                .await?;
            let base = symbol.split('_').next().unwrap_or(symbol);
            for t in trades.as_array().context("trades")? {
                let fee_base = if t["commissionAsset"] == base {
                    dec(t, "commission")?
                } else {
                    Decimal::ZERO
                };
                out.push(Fill {
                    activity_id: t["id"].as_str().context("trade id")?.into(),
                    order_id: t["orderId"].as_str().context("orderId")?.into(),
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
    use wiremock::matchers::{body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Key and signature generated independently with Python `cryptography` (seed = bytes 1..=32).
    const PEM: &str = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g\n-----END PRIVATE KEY-----\n";
    const SIG: &str =
        "FhDatUr4ZWMGdXdFNI4CScV6IJ/vPnxMwoaef36WPo/yvxWNvYNlr831aMFyiQihIyEwFDU7KATNg1r94D1ICA==";

    #[test]
    fn signature_known_answer_sorted_and_url_encoded() {
        let key = parse_key(PEM).unwrap();
        let params = [
            ("type", "LIMIT".to_string()),
            ("timestamp", "1499827319559".to_string()),
            ("symbol", "BTC_USDT".to_string()),
            ("side", "BUY".to_string()),
            ("quantity", "0.5".to_string()),
        ];
        let q = signed_query(&key, &params);
        let enc: String = url::form_urlencoded::byte_serialize(SIG.as_bytes()).collect();
        assert_eq!(
            q,
            format!(
                "quantity=0.5&side=BUY&symbol=BTC_USDT&timestamp=1499827319559&type=LIMIT&signature={enc}"
            )
        );
        assert!(enc.contains("%2F") && enc.contains("%3D%3D"));
    }

    #[test]
    fn invalid_pem_is_named_without_echoing_it() {
        let e = parse_key("garbage").err().unwrap().to_string();
        assert!(e.contains("Ed25519") && !e.contains("garbage"));
    }

    #[test]
    fn wire_client_id_is_a_stable_uuid_v4() {
        let a = wire_client_id("kwn-abcd1234-0-deadbeef");
        assert_eq!(a, wire_client_id("kwn-abcd1234-0-deadbeef"));
        assert_ne!(a, wire_client_id("kwn-abcd1234-1-deadbeef"));
        let u = uuid::Uuid::parse_str(&a).unwrap();
        assert_eq!(u.get_version_num(), 4);
    }

    #[tokio::test]
    async fn submit_posts_form_body_with_uuid_client_id_and_maps_errors() {
        let server = MockServer::start().await;
        let b = AjaibBroker::new(reqwest::Client::new(), "KEY".into(), PEM, "USDT")
            .unwrap()
            .with_base_url(server.uri());
        let wire = wire_client_id("kwn-x");
        Mock::given(method("POST"))
            .and(path("/v1/order"))
            .and(header("X-MBX-APIKEY", "KEY"))
            .and(header("Content-Type", "application/x-www-form-urlencoded"))
            .and(body_string_contains(format!("newClientOrderId={wire}")))
            .and(body_string_contains("&signature="))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "symbol": "BTC_USDT", "orderId": "o-1", "clientOrderId": wire, "origQty": "0.5", "executedQty": "0",
                "cummulativeQuoteQty": "0", "status": "NEW", "side": "BUY", "type": "LIMIT"
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let req = OrderRequest {
            client_order_id: "kwn-x".into(),
            symbol: "BTC_USDT".into(),
            side: Side::Buy,
            qty: "0.5".parse().unwrap(),
            order_type: OrderType::Limit,
            limit_price: Some("100".parse().unwrap()),
        };
        let o = b.submit(&req).await.unwrap();
        assert_eq!(
            (o.id.as_str(), o.client_order_id.as_deref(), o.status),
            ("o-1", Some("kwn-x"), OrderStatus::New)
        );
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(400).set_body_json(serde_json::json!({"code": -2010})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        assert!(matches!(
            b.submit(&req).await,
            Err(SubmitError::Rejected(_))
        ));
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        assert!(matches!(
            b.submit(&req).await,
            Err(SubmitError::Uncertain(_))
        ));
        let market_buy = OrderRequest {
            order_type: OrderType::Market,
            limit_price: None,
            ..req
        };
        assert!(matches!(
            b.submit(&market_buy).await,
            Err(SubmitError::Rejected(_))
        ));
    }
}

#[cfg(test)]
mod doc_fixtures {
    //! Samples copied from https://ajaib.gitbook.io/ajaib-exchange-open-api (checked 2026-12-25).
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const PEM: &str = "-----BEGIN PRIVATE KEY-----\nMC4CAQAwBQYDK2VwBCIEIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g\n-----END PRIVATE KEY-----\n";

    #[test]
    fn every_documented_order_status_is_mapped() {
        use OrderStatus::*;
        for (s, want) in [
            ("NEW", New),
            ("PARTIALLY_FILLED", PartiallyFilled),
            ("FILLED", Filled),
            ("PARTIALLY_CANCELLED", Canceled),
            ("CANCELLED", Canceled),
            ("REJECTED", Rejected),
            ("EXPIRED", Expired),
            ("PARTIALLY_EXPIRED", Expired),
            ("EXPIRED_IN_MATCH", Expired),
            ("PARTIALLY_EXPIRED_IN_MATCH", Expired),
            ("SOMETHING_NEW", Unknown),
        ] {
            assert_eq!(status(s), want, "{s}");
        }
    }

    #[tokio::test]
    async fn documented_responses_parse() {
        let server = MockServer::start().await;
        let b = AjaibBroker::new(reqwest::Client::new(), "KEY".into(), PEM, "USDT")
            .unwrap()
            .with_base_url(server.uri());
        Mock::given(method("GET"))
            .and(path("/v1/exchange-info"))
            .and(query_param("symbols", r#"["BTC_USDT"]"#))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "timezone": "UTC", "serverTime": 1565246363776u64,
                "symbols": [{
                    "symbol": "BTC_USDT", "baseAsset": "BTC", "baseAssetPrecision": 8,
                    "quoteAsset": "USDT", "quoteAssetPrecision": 8,
                    "orderTypes": ["LIMIT", "MARKET"], "isSpotTradingAllowed": true,
                    "defaultStpMode": "NONE",
                    "allowedStpModes": ["EXPIRE_TAKER", "EXPIRE_MAKER", "EXPIRE_BOTH", "NONE"],
                    "filters": [
                        {"filterType": "PRICE_FILTER", "minPrice": "0.00001000", "maxPrice": "922327.00000000", "tickSize": "0.00001000"},
                        {"filterType": "LOT_SIZE", "minQty": "0.00010000", "maxQty": "100000.00000000", "stepSize": "0.00010000"},
                        {"filterType": "MIN_NOTIONAL", "minNotional": "0.00100000", "applyToMarket": true, "avgPriceMins": 5}
                    ]
                }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/ticker/book-ticker"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"symbol": "BTC_USDT", "bidPrice": "99", "bidQty": "0.000055", "askPrice": "101", "askQty": "0.000051"}
            ])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/order"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "symbol": "BTC_USDT", "orderId": "de7fad3e-d13e-41fb-973e-967065b42a54",
                "clientOrderId": "de7fad3e-d13e-41fb-973e-967065b42a56", "price": "0.00000000",
                "origQty": "10.00000000", "executedQty": "10.00000000", "origQuoteOrderQty": "0.000000",
                "cummulativeQuoteQty": "10.00000000", "status": "FILLED", "timeInForce": "GTC",
                "type": "MARKET", "side": "SELL", "selfTradePreventionMode": "NONE",
                "time": 1499827319559u64, "updateTime": 1499827319559u64
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/trades"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([{
                "symbol": "BNB_BTC", "id": "e397b597-1102-453b-bcb9-82368c1f1a52",
                "orderId": "e397b597-1102-453b-bcb9-82368c1f1a51", "price": "4.00000100",
                "qty": "12.00000000", "quoteQty": "48.000012", "time": 1499865549590u64,
                "isMaker": false, "isSelfTrade": false, "isBuyer": true,
                "commission": "10", "commissionAsset": "IDR", "tax": "10", "taxAsset": "IDR"
            }])))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/account"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"balances": [
                    {"asset": "BTC", "free": "10", "locked": "0"},
                    {"asset": "IDR", "free": "3500000", "locked": "0"},
                    {"asset": "USDT", "free": "10000", "locked": "0"}
                ]})),
            )
            .mount(&server)
            .await;

        let d = |s: &str| -> Decimal { s.parse().unwrap() };
        let r = MarketData::rules(&b, "BTC_USDT").await.unwrap();
        assert_eq!((r.qty_step, r.min_notional), (d("0.0001"), d("0.001")));
        assert_eq!(r.price_tick, PriceTick::Fixed(d("0.00001")));
        assert!(r.tradable);

        let q = MarketData::quote(&b, "BTC_USDT").await.unwrap();
        assert_eq!((q.bid, q.ask, q.last), (d("99"), d("101"), d("100")));

        let o = b
            .order_by_client_id("BTC_USDT", "kwn-x", None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (o.status, o.side, o.filled_qty, o.filled_avg_price),
            (OrderStatus::Filled, Side::Sell, d("10"), Some(d("1")))
        );

        let f = b.fills(&["BNB_BTC".into()], None).await.unwrap();
        assert_eq!((f.len(), f[0].side, f[0].qty), (1, Side::Buy, d("12")));

        // The IDR wallet of a USDT account must not become an "IDR_USDT" position.
        let p = b.positions().await.unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!((p[0].symbol.as_str(), p[0].qty), ("BTC_USDT", d("10")));
        let acct = b.account().await.unwrap();
        assert_eq!((acct.cash, acct.equity), (d("10000"), d("11000")));
    }
}
