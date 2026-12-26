//! Everything needed to act for a user outside the HTTP layer: per-user keys/proxy, data sources, brokers and the
//! executor's plan source. The server and `kwn trade` share it.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use kawanan_app::config::{DataConfig, DataSource, NetConfig, Settings};
use kawanan_app::data::{AjaibCreds, DataEnv, load_bars};
use kawanan_app::db::{self, brokers::BrokerAccount};
use kawanan_app::exec::ajaib::AjaibBroker;
use kawanan_app::exec::binance::BinanceBroker;
use kawanan_app::exec::crypto::SecretBox;
use kawanan_app::exec::market::{DemoMarket, YahooMarket};
use kawanan_app::exec::paper::PaperBroker;
use kawanan_app::exec::{
    Broker, Clock, CryptoCalendar, Env, ExecCtx, ExecParams, ExecPlan, IdxCalendar, MarketCalendar,
    MarketData, PlanSource, SystemClock, Targets, Venue,
};
use kawanan_app::pg::PgRepo;
use kawanan_app::repo::Repo;
use kawanan_core::annualization::Market;
use kawanan_core::backtest::portfolio::{PortfolioPlan, evaluate_portfolio};
use kawanan_core::bars::Bars;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

/// A caller-visible problem (HTTP 400) as opposed to an internal failure.
#[derive(Debug, thiserror::Error)]
pub enum TradeError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl TradeError {
    pub fn invalid(m: impl Into<String>) -> Self {
        Self::Invalid(m.into())
    }
}

#[derive(Clone)]
pub struct Services {
    pub repo: Arc<PgRepo>,
    pub secrets: Arc<SecretBox>,
    /// Defaults: backtest costs, execution limits, net.
    pub settings: Arc<Settings>,
    pub data_dir: PathBuf,
}

pub fn market_of(m: Market) -> &'static str {
    match m {
        Market::Crypto => "crypto",
        Market::Idx => "idx",
        Market::Generic => "generic",
    }
}

fn calendar_for(m: Market) -> Arc<dyn MarketCalendar> {
    if m == Market::Idx {
        Arc::new(IdxCalendar)
    } else {
        Arc::new(CryptoCalendar)
    }
}

/// Market an account trades: IDX for IDR/Stockbit accounts, otherwise crypto.
pub fn account_market(a: &BrokerAccount) -> Market {
    if a.venue == "stockbit" || a.base_currency.eq_ignore_ascii_case("IDR") {
        Market::Idx
    } else {
        Market::Crypto
    }
}

pub fn account_calendar(a: &BrokerAccount) -> Arc<dyn MarketCalendar> {
    calendar_for(account_market(a))
}

impl Services {
    pub fn pool(&self) -> &PgPool {
        self.repo.pool()
    }

    /// Proxy for `user`: explicit config value, else the user's `net.proxy` secret, else the server default.
    pub async fn proxy(&self, user: Uuid, cfg: Option<&str>) -> Result<Option<String>> {
        if let Some(p) = cfg.filter(|p| !p.trim().is_empty()) {
            return Ok(Some(p.to_string()));
        }
        if let Some(p) = db::secrets::get(self.pool(), &self.secrets, user, "net.proxy")
            .await?
            .filter(|p| !p.trim().is_empty())
        {
            return Ok(Some(p));
        }
        Ok(self.settings.net.proxy.clone())
    }

    pub async fn http(&self, user: Uuid, cfg_proxy: Option<&str>) -> Result<reqwest::Client> {
        kawanan_app::net::http_client(self.proxy(user, cfg_proxy).await?.as_deref())
    }

    fn stockbit_path(&self, user: Uuid) -> PathBuf {
        self.data_dir
            .join("stockbit")
            .join(user.to_string())
            .join("session.json")
    }

    /// The user's Stockbit provider; `None` until a session was pasted.
    pub async fn stockbit(
        &self,
        user: Uuid,
    ) -> Result<Option<Arc<idx::providers::stockbit::Stockbit>>> {
        let path = self.stockbit_path(user);
        if !path.exists() {
            return Ok(None);
        }
        Ok(Some(self.stockbit_any(user).await?))
    }

    /// Like [`Services::stockbit`] but creates the (empty) store, for accepting a first session.
    pub async fn stockbit_any(
        &self,
        user: Uuid,
    ) -> Result<Arc<idx::providers::stockbit::Stockbit>> {
        use idx::providers::stockbit::{SessionStore, Stockbit};
        let path = self.stockbit_path(user);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).context("creating the stockbit session directory")?;
        }
        let fetcher = kawanan_app::ihsg::fetcher(
            self.http(user, None).await?,
            &self.data_dir,
            idx::http::CacheMode::Normal,
        );
        Ok(Arc::new(Stockbit::new(
            fetcher,
            idx::providers::Ttls::default(),
            Arc::new(SessionStore::new(path, None, None)),
        )))
    }

    async fn ajaib_creds(&self, user: Uuid) -> Result<Option<AjaibCreds>> {
        for a in db::brokers::list(self.pool(), user)
            .await?
            .into_iter()
            .filter(|a| a.venue == "ajaib")
        {
            if let Some(c) =
                db::brokers::credentials(self.pool(), &self.secrets, user, a.id).await?
                && let (Some(k), Some(p)) = (c["api_key"].as_str(), c["private_key_pem"].as_str())
            {
                return Ok(Some(AjaibCreds {
                    api_key: k.into(),
                    private_key_pem: p.into(),
                }));
            }
        }
        Ok(None)
    }

    /// Data sources for `user`: proxy, the user's Ajaib credentials and Stockbit session when they exist.
    pub async fn data_env(&self, user: Uuid, net: &NetConfig) -> Result<DataEnv> {
        let mut net = net.clone();
        net.proxy = self.proxy(user, net.proxy.as_deref()).await?;
        let mut env = DataEnv::from_net(&net)?;
        env.ajaib = self.ajaib_creds(user).await?;
        env.stockbit = self.stockbit(user).await?;
        Ok(env)
    }

    pub async fn load_bars(&self, user: Uuid, cfg: &DataConfig, symbol: &str) -> Result<Bars> {
        let env = self.data_env(user, &self.settings.net).await?;
        load_bars(&env, cfg, symbol, self.repo.as_ref(), None).await
    }

    async fn market_data(
        &self,
        user: Uuid,
        venue: &str,
        currency: &str,
    ) -> Result<Arc<dyn MarketData>, TradeError> {
        let real = self.real_market(user, venue, currency).await?;
        if venue == "paper" {
            return Ok(Arc::new(DemoMarket {
                inner: real,
                bars: self.settings.data.bars,
            }));
        }
        Ok(real)
    }

    async fn real_market(
        &self,
        user: Uuid,
        venue: &str,
        currency: &str,
    ) -> Result<Arc<dyn MarketData>, TradeError> {
        let http = self.http(user, None).await?;
        if currency.eq_ignore_ascii_case("IDR") {
            return Ok(Arc::new(YahooMarket::new(http)));
        }
        if venue == "ajaib" {
            let c = self.ajaib_creds(user).await?.ok_or_else(|| {
                TradeError::invalid(
                    "an ajaib account with credentials is needed for ajaib market data",
                )
            })?;
            return Ok(Arc::new(AjaibBroker::new(
                http,
                c.api_key,
                &c.private_key_pem,
                currency,
            )?));
        }
        // public endpoints only: no credentials involved
        Ok(Arc::new(BinanceBroker::new(
            http,
            Env::Live,
            String::new(),
            String::new(),
            currency,
        )?))
    }

    /// Public quote for `source` (`binance|ajaib|yahoo|stockbit`).
    pub async fn quote(
        &self,
        user: Uuid,
        source: &str,
        symbol: &str,
    ) -> Result<kawanan_app::exec::Quote, TradeError> {
        let (venue, cur) = match source {
            "binance" => ("binance", "USDT"),
            "ajaib" => ("ajaib", "USDT"),
            "yahoo" | "stockbit" => ("yahoo", "IDR"),
            _ => {
                return Err(TradeError::invalid(
                    "quotes are available for binance, ajaib, yahoo and stockbit",
                ));
            }
        };
        Ok(self
            .market_data(user, venue, cur)
            .await?
            .quote(symbol)
            .await?)
    }

    pub async fn build_broker(
        &self,
        user: Uuid,
        a: &BrokerAccount,
    ) -> Result<Arc<dyn Broker>, TradeError> {
        let cfg_err = |m: &str| TradeError::invalid(m.to_string());
        let env = match a.environment.as_str() {
            "paper" => Env::Paper,
            "testnet" => Env::Testnet,
            "demo" => Env::Demo,
            "live" => Env::Live,
            other => return Err(TradeError::invalid(format!("unknown environment {other}"))),
        };
        let venue = match a.venue.as_str() {
            "paper" => Venue::Paper,
            "binance" => Venue::Binance,
            "ajaib" => Venue::Ajaib,
            "stockbit" => Venue::Stockbit,
            other => return Err(TradeError::invalid(format!("unknown venue {other}"))),
        };
        let creds = db::brokers::credentials(self.pool(), &self.secrets, user, a.id)
            .await?
            .unwrap_or(Value::Null);
        let field = |k: &str| creds[k].as_str().map(str::to_string);
        let http = self.http(user, None).await?;
        let bt = &self.settings.backtest;
        let simulated = venue == Venue::Paper
            || (matches!(venue, Venue::Ajaib | Venue::Stockbit) && env == Env::Testnet);
        if simulated {
            let market = self
                .market_data(user, a.venue.as_str(), &a.base_currency)
                .await?;
            return Ok(Arc::new(PaperBroker::new(
                a.id,
                venue,
                env,
                a.base_currency.clone(),
                bt.fee_bps,
                bt.slippage_bps,
                self.repo.clone(),
                market,
            )));
        }
        match venue {
            Venue::Binance => {
                let (k, s) = (
                    field("api_key").ok_or_else(|| cfg_err("binance credentials need api_key"))?,
                    field("api_secret")
                        .ok_or_else(|| cfg_err("binance credentials need api_secret"))?,
                );
                Ok(Arc::new(BinanceBroker::new(
                    http,
                    env,
                    k,
                    s,
                    &a.base_currency,
                )?))
            }
            Venue::Ajaib => {
                let (k, p) = (
                    field("api_key").ok_or_else(|| cfg_err("ajaib credentials need api_key"))?,
                    field("private_key_pem")
                        .ok_or_else(|| cfg_err("ajaib credentials need private_key_pem"))?,
                );
                Ok(Arc::new(AjaibBroker::new(http, k, &p, &a.base_currency)?))
            }
            Venue::Stockbit => self.stockbit_broker(user, http, field("pin")).await,
            Venue::Paper => unreachable!("handled as simulated"),
        }
    }

    #[cfg(feature = "stockbit-trading")]
    async fn stockbit_broker(
        &self,
        user: Uuid,
        http: reqwest::Client,
        pin: Option<String>,
    ) -> Result<Arc<dyn Broker>, TradeError> {
        use kawanan_app::exec::stockbit::{IdxSessionAuth, StockbitBroker};
        let pin = pin.ok_or_else(|| TradeError::invalid("stockbit credentials need pin"))?;
        let sb = self
            .stockbit(user)
            .await?
            .ok_or_else(|| TradeError::invalid("paste a Stockbit session first"))?;
        let auth = IdxSessionAuth {
            store: sb.store().clone(),
            fetcher: sb.fetcher().clone(),
        };
        Ok(Arc::new(StockbitBroker::new(
            http.clone(),
            Arc::new(auth),
            pin,
            Arc::new(YahooMarket::new(http)),
        )))
    }

    #[cfg(not(feature = "stockbit-trading"))]
    async fn stockbit_broker(
        &self,
        _user: Uuid,
        _http: reqwest::Client,
        _pin: Option<String>,
    ) -> Result<Arc<dyn Broker>, TradeError> {
        Err(not_compiled())
    }

    /// Executor context for one broker account (`kwn trade` and `POST /brokers/{id}/execute`).
    pub async fn exec_ctx(&self, user: Uuid, a: &BrokerAccount) -> Result<ExecCtx, TradeError> {
        let ex = &self.settings.execution;
        let params = ExecParams {
            session_loss_limit: ex.session_loss_limit,
            opening_window_minutes: i64::from(ex.opening_window_minutes),
            poll_seconds: ex.poll_seconds,
            order_timeout_seconds: ex.order_timeout_seconds,
            max_gross_exposure: self.settings.portfolio.max_gross_exposure,
            max_symbol_exposure: self.settings.portfolio.max_symbol_exposure,
        };
        Ok(ExecCtx {
            user_id: user,
            account_id: a.id,
            broker: self.build_broker(user, a).await?,
            store: self.repo.clone(),
            plans: Arc::new(PlanReplay {
                svc: self.clone(),
                user,
                offline: a.venue == "paper",
            }),
            calendar: account_calendar(a),
            clock: Arc::new(SystemClock) as Arc<dyn Clock>,
            params,
            live_enabled: a.live_enabled,
        })
    }

    /// `ExecPlan` of a stored portfolio, or `None` when the id is unknown.
    pub async fn exec_plan(&self, user: Uuid, portfolio_id: &str) -> Result<Option<ExecPlan>> {
        PlanReplay {
            svc: self.clone(),
            user,
            offline: true,
        }
        .stored(portfolio_id)
        .await
    }
}

pub fn not_compiled() -> TradeError {
    TradeError::invalid(
        "stockbit trading is not compiled in (build with --features stockbit-trading)",
    )
}

/// [`PlanSource`] over the immutable stored portfolio artifact, replayed on fresh completed bars.
pub struct PlanReplay {
    pub svc: Services,
    pub user: Uuid,
    /// Allow synthetic/CSV portfolios (simulated accounts and read-only signals only).
    pub offline: bool,
}

fn legs(plan: &PortfolioPlan) -> Vec<String> {
    let mut v: Vec<String> = plan
        .strategies
        .iter()
        .flat_map(|m| {
            if m.kind == "pair" {
                ["symbol_a", "symbol_b"]
                    .iter()
                    .filter_map(|k| m.spec[k].as_str().map(str::to_string))
                    .collect()
            } else {
                vec![m.symbol.clone()]
            }
        })
        .collect();
    v.sort();
    v.dedup();
    v
}

impl PlanReplay {
    pub async fn load(&self, id: &str) -> Result<Option<(PortfolioPlan, ExecPlan)>> {
        let repo = &self.svc.repo;
        let Some(payload) = repo.get_portfolio(self.user, id).await? else {
            return Ok(None);
        };
        let plan = PortfolioPlan::from_value(&payload)
            .map_err(|e| anyhow!("stored portfolio is invalid: {e}"))?;
        let run_ok = repo.portfolio_run_status(self.user, id).await?.as_deref() == Some("ok")
            && plan.validation["research_run_status"] == "ok";
        let cfg = |k: &str, d: f64| plan.config[k].as_f64().unwrap_or(d);
        let exec = ExecPlan {
            id: plan.id().map_err(|e| anyhow!("{e}"))?,
            eligible: plan.eligible,
            research_ok: run_ok,
            is_cash: plan.is_cash(),
            pairs: plan
                .strategies
                .iter()
                .filter(|m| m.kind == "pair")
                .filter_map(|m| {
                    Some((
                        m.spec["symbol_a"].as_str()?.to_string(),
                        m.spec["symbol_b"].as_str()?.to_string(),
                    ))
                })
                .collect(),
            max_gross_exposure: cfg("max_gross_exposure", 0.5),
            max_symbol_exposure: cfg("max_symbol_exposure", 0.1),
        };
        Ok(Some((plan, exec)))
    }

    /// Replay causal signals on fresh completed daily bars; fails closed on provenance or staleness problems.
    pub async fn fresh_targets(
        &self,
        plan: &PortfolioPlan,
        signal_session: NaiveDate,
        extra: &[String],
    ) -> Result<Targets> {
        let source: DataSource = serde_json::from_value(json!(plan.source))
            .map_err(|_| anyhow!("unexpected daily data provenance"))?;
        let offline = matches!(source, DataSource::Synthetic | DataSource::Csv);
        // synthetic/CSV research can only be replayed against simulated (paper) accounts
        if plan.interval != "1d" || (offline && !self.offline) {
            return Err(anyhow!("unexpected daily data provenance"));
        }
        let mut symbols = legs(plan);
        symbols.extend(extra.iter().cloned());
        symbols.sort();
        symbols.dedup();
        let start = plan
            .development_start
            .and_then(DateTime::from_timestamp_millis)
            .map(|d| d.format("%Y-%m-%d").to_string());
        let cfg = DataConfig {
            source,
            symbols: symbols.clone(),
            interval: "1d".into(),
            start,
            ..DataConfig::default()
        };
        let market = cfg.market();
        let env = self.svc.data_env(self.user, &self.svc.settings.net).await?;
        let mut bars = HashMap::new();
        for s in &symbols {
            let b = load_bars(&env, &cfg, s, self.svc.repo.as_ref(), None).await?;
            if b.source != plan.source || b.interval != "1d" {
                return Err(anyhow!("unexpected daily data provenance"));
            }
            let last = *b
                .ts
                .last()
                .ok_or_else(|| anyhow!("stale or incomplete daily bars"))?;
            let shift = if market == Market::Idx {
                7 * 3_600_000
            } else {
                0
            };
            let day = DateTime::from_timestamp_millis(last + shift).map(|d| d.date_naive());
            if !offline && day != Some(signal_session) {
                return Err(anyhow!("stale or incomplete daily bars"));
            }
            bars.insert(s.clone(), b);
        }
        let ev = evaluate_portfolio(
            plan,
            &bars,
            &self.svc.settings.backtest,
            cfg.periods_per_year(),
            true,
        )
        .map_err(|e| anyhow!("portfolio replay failed: {e}"))?;
        let mut all: Vec<String> = symbols;
        all.extend(ev.target_weights.keys().cloned());
        all.sort();
        all.dedup();
        Ok(Targets {
            weights: ev.target_weights,
            symbols: all,
        })
    }

    /// Latest signals of a stored portfolio for `GET /portfolios/{id}/signals`.
    pub async fn signals(&self, id: &str, market: Market) -> Result<Option<Value>> {
        let Some((plan, _)) = self.load(id).await? else {
            return Ok(None);
        };
        let now = Utc::now();
        let session = calendar_for(market).signal_session(now);
        let t = self.fresh_targets(&plan, session, &[]).await?;
        Ok(Some(
            json!({"portfolio_id": id, "as_of": now, "signal_session": session.to_string(), "target_weights": t.weights}),
        ))
    }
}

#[async_trait]
impl PlanSource for PlanReplay {
    async fn stored(&self, plan_id: &str) -> Result<Option<ExecPlan>> {
        Ok(self.load(plan_id).await?.map(|(_, e)| e))
    }

    async fn targets(
        &self,
        plan: &ExecPlan,
        _now: DateTime<Utc>,
        signal_session: NaiveDate,
        extra_symbols: &[String],
    ) -> Result<Targets> {
        let (p, _) = self
            .load(&plan.id)
            .await?
            .ok_or_else(|| anyhow!("portfolio is not the immutable stored research artifact"))?;
        self.fresh_targets(&p, signal_session, extra_symbols).await
    }
}

/// Market of a stored portfolio's data source (for its signal session).
pub fn plan_market(plan: &Value) -> Market {
    let idx = matches!(plan["source"].as_str(), Some("stockbit"));
    let jk = plan["strategies"].as_array().is_some_and(|a| {
        !a.is_empty()
            && a.iter().all(|m| {
                m["symbol"]
                    .as_str()
                    .is_some_and(|s| s.to_uppercase().ends_with(".JK"))
            })
    });
    match plan["source"].as_str() {
        Some("binance" | "ajaib") => Market::Crypto,
        _ if idx || jk => Market::Idx,
        _ => Market::Generic,
    }
}
