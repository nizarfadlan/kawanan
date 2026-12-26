//! Quote/rules source for IDX stocks (used by simulated IDX accounts and by the Stockbit broker).

use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use chrono::Utc;
use rust_decimal::Decimal;
use serde_json::Value;

use super::broker::MarketData;
use super::types::*;

/// IDX regular board: 1 lot = 100 shares, price fractions by price band, limit orders.
pub fn idx_rules() -> InstrumentRules {
    InstrumentRules {
        qty_step: Decimal::from(100),
        price_tick: PriceTick::Idx,
        min_notional: Decimal::ZERO,
        tradable: true,
        limit_orders: true,
    }
}

/// Yahoo Finance chart quotes (`BBCA.JK`). Yahoo has no order book and its IDX last price is
/// delayed, so the quote is the last price with a synthetic one-tick spread (marketable limits)
/// stamped at fetch time.
pub struct YahooMarket {
    http: reqwest::Client,
    base: String,
}

impl YahooMarket {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            http,
            base: "https://query1.finance.yahoo.com".into(),
        }
    }

    pub fn with_base_url(mut self, base: impl Into<String>) -> Self {
        self.base = base.into();
        self
    }
}

#[async_trait]
impl MarketData for YahooMarket {
    async fn rules(&self, _symbol: &str) -> Result<InstrumentRules> {
        Ok(idx_rules())
    }

    async fn quote(&self, symbol: &str) -> Result<Quote> {
        let resp = self
            .http
            .get(format!(
                "{}/v8/finance/chart/{symbol}?range=1d&interval=1d",
                self.base
            ))
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("yahoo HTTP {}", resp.status().as_u16());
        }
        let v: Value = resp.json().await?;
        let price = v["chart"]["result"][0]["meta"]["regularMarketPrice"]
            .as_f64()
            .with_context(|| format!("no yahoo price for {symbol}"))?;
        let last = Decimal::try_from(price).context("invalid yahoo price")?;
        if last <= Decimal::ZERO {
            bail!("invalid yahoo price for {symbol}");
        }
        let tick = idx_tick(last);
        Ok(Quote {
            bid: last - tick,
            ask: last + tick,
            last,
            ts: Utc::now(),
        })
    }
}

/// Simulated accounts replaying synthetic research (`DEMO-*` symbols): the quote is the last close of
/// the same deterministic bars the research used; any other symbol goes to `inner`.
pub struct DemoMarket {
    pub inner: std::sync::Arc<dyn MarketData>,
    pub bars: usize,
}

fn is_demo(symbol: &str) -> bool {
    symbol.starts_with("DEMO-")
}

#[async_trait]
impl MarketData for DemoMarket {
    async fn rules(&self, symbol: &str) -> Result<InstrumentRules> {
        if !is_demo(symbol) {
            return self.inner.rules(symbol).await;
        }
        Ok(InstrumentRules {
            qty_step: "0.0001".parse()?,
            price_tick: PriceTick::None,
            min_notional: Decimal::ONE,
            tradable: true,
            limit_orders: false,
        })
    }

    async fn quote(&self, symbol: &str) -> Result<Quote> {
        if !is_demo(symbol) {
            return self.inner.quote(symbol).await;
        }
        let bars = kawanan_core::synthetic::generate_bars(symbol, self.bars, "1d", None);
        let last = Decimal::try_from(*bars.close.last().context("no synthetic bars")?)?.round_dp(4);
        Ok(Quote {
            bid: last,
            ask: last,
            last,
            ts: Utc::now(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn demo_market_quotes_last_synthetic_close() {
        let inner = std::sync::Arc::new(super::super::paper::StaticMarket {
            quotes: Default::default(),
            rules: idx_rules(),
        });
        let m = DemoMarket { inner, bars: 300 };
        let q = m.quote("DEMO-A").await.unwrap();
        let bars = kawanan_core::synthetic::generate_bars("DEMO-A", 300, "1d", None);
        assert_eq!(
            q.last,
            Decimal::try_from(*bars.close.last().unwrap())
                .unwrap()
                .round_dp(4)
        );
        assert!(m.rules("DEMO-A").await.unwrap().qty_step < Decimal::ONE);
        assert!(m.quote("BTCUSDT").await.is_err()); // non-demo symbols fall through to inner
    }

    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn quote_wraps_last_price_in_one_tick_spread() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v8/finance/chart/BBCA.JK"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "chart": {"result": [{"meta": {"regularMarketPrice": 9250.0}}]}
            })))
            .mount(&server)
            .await;
        let m = YahooMarket::new(reqwest::Client::new()).with_base_url(server.uri());
        let q = m.quote("BBCA.JK").await.unwrap();
        assert_eq!(
            (q.bid, q.last, q.ask),
            (
                Decimal::from(9225),
                Decimal::from(9250),
                Decimal::from(9275)
            )
        );
        assert!(m.quote("NOPE.JK").await.is_err());
    }
}
