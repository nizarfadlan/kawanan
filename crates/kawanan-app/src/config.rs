//! Configuration (port of `config.py`): one YAML file + `KWN_*` environment overrides (+ `.env`).
//! `Settings` is also what a hunt stores as `hunts.config` JSONB, so it is (de)serializable and a schema.
use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use kawanan_core::annualization::{Market, infer_periods_per_year};
use kawanan_core::backtest::types::{BacktestConfig, GateConfig, PortfolioConfig};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct LlmConfig {
    pub provider: String,
    /// `None` -> provider default.
    pub model: Option<String>,
    pub temperature: Option<f64>,
    pub max_output_tokens: u32,
    pub base_url: Option<String>,
    /// Override which env var / secret holds the key.
    pub api_key_env: Option<String>,
    /// Gemini: low | medium | high | xhigh
    pub thinking_level: Option<String>,
    pub timeout_s: f64,
    pub max_retries: u32,
    /// `None` -> provider decides.
    pub json_mode: Option<bool>,
}

impl Default for LlmConfig {
    fn default() -> Self {
        LlmConfig {
            provider: "gemini".into(),
            model: None,
            temperature: Some(0.8),
            max_output_tokens: 8192,
            base_url: None,
            api_key_env: None,
            thinking_level: None,
            timeout_s: 180.0,
            max_retries: 4,
            json_mode: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum DataSource {
    Synthetic,
    Csv,
    Binance,
    Ajaib,
    Yahoo,
    Stockbit,
}

impl DataSource {
    pub fn as_str(self) -> &'static str {
        match self {
            DataSource::Synthetic => "synthetic",
            DataSource::Csv => "csv",
            DataSource::Binance => "binance",
            DataSource::Ajaib => "ajaib",
            DataSource::Yahoo => "yahoo",
            DataSource::Stockbit => "stockbit",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct DataConfig {
    pub source: DataSource,
    /// `crypto | idx | generic`; `None` -> derived from the source (see [`DataConfig::market`]).
    #[schema(value_type = Option<String>)]
    pub market: Option<Market>,
    pub symbols: Vec<String>,
    pub interval: String,
    pub start: Option<String>,
    pub end: Option<String>,
    /// csv/parquet file or folder (csv source)
    pub path: Option<String>,
    /// synthetic only (~10 years of daily bars)
    pub bars: usize,
    /// `None` -> inferred from interval + market
    pub periods_per_year: Option<f64>,
}

impl Default for DataConfig {
    fn default() -> Self {
        DataConfig {
            source: DataSource::Synthetic,
            market: None,
            symbols: vec!["DEMO-A".into(), "DEMO-B".into()],
            interval: "1d".into(),
            start: Some("2016-01-01".into()),
            end: None,
            path: None,
            bars: 2520,
            periods_per_year: None,
        }
    }
}

impl DataConfig {
    pub fn market(&self) -> Market {
        if let Some(m) = self.market {
            return m;
        }
        match self.source {
            DataSource::Binance | DataSource::Ajaib => Market::Crypto,
            DataSource::Stockbit => Market::Idx,
            DataSource::Yahoo
                if !self.symbols.is_empty()
                    && self
                        .symbols
                        .iter()
                        .all(|s| s.to_uppercase().ends_with(".JK")) =>
            {
                Market::Idx
            }
            _ => Market::Generic,
        }
    }

    pub fn periods_per_year(&self) -> f64 {
        self.periods_per_year
            .unwrap_or_else(|| infer_periods_per_year(&self.interval, self.market()))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct SwarmConfig {
    pub agents: Vec<String>,
    pub strategies_per_agent: usize,
    pub generations: usize,
    pub evolve_top_k: usize,
    pub concurrency: usize,
    pub seed: Option<u64>,
}

impl Default for SwarmConfig {
    fn default() -> Self {
        SwarmConfig {
            agents: [
                "momentum_hunter",
                "mean_reversion_sniper",
                "volatility_breakout",
                "fair_value_arbitrageur",
                "regime_switcher",
                "seasonality_miner",
            ]
            .map(String::from)
            .to_vec(),
            strategies_per_agent: 6,
            generations: 3,
            evolve_top_k: 8,
            concurrency: 6,
            seed: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct ExecutionConfig {
    pub session_loss_limit: f64,
    pub opening_window_minutes: u32,
    pub poll_seconds: f64,
    pub order_timeout_seconds: f64,
}

impl Default for ExecutionConfig {
    fn default() -> Self {
        ExecutionConfig {
            session_loss_limit: 0.05,
            opening_window_minutes: 5,
            poll_seconds: 5.0,
            order_timeout_seconds: 60.0,
        }
    }
}

impl ExecutionConfig {
    pub fn validate(&self) -> Result<(), String> {
        if ![
            self.session_loss_limit,
            self.poll_seconds,
            self.order_timeout_seconds,
        ]
        .iter()
        .all(|v| v.is_finite())
        {
            return Err("execution settings must be finite".into());
        }
        if !(0.0 < self.session_loss_limit && self.session_loss_limit < 1.0)
            || self.poll_seconds <= 0.0
            || self.order_timeout_seconds <= 0.0
        {
            return Err("execution loss limit must be in (0, 1) and timeouts positive".into());
        }
        if self.opening_window_minutes < 1 {
            return Err("opening window must be at least 1 minute".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct NewsConfig {
    pub enabled: bool,
    pub lookback_hours: i64,
    pub max_articles: i64,
    pub max_tool_rounds: usize,
    pub max_tool_calls: usize,
}

impl Default for NewsConfig {
    fn default() -> Self {
        NewsConfig {
            enabled: false,
            lookback_hours: 72,
            max_articles: 20,
            max_tool_rounds: 2,
            max_tool_calls: 4,
        }
    }
}

impl NewsConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.lookback_hours < 1 || self.max_articles < 1 {
            return Err("news lookback and article limit must be positive".into());
        }
        if self.max_tool_rounds < 1 || self.max_tool_calls < 1 {
            return Err("news tool limits must be positive".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct NetConfig {
    /// http/https/socks5 URL applied to every outbound client.
    pub proxy: Option<String>,
    /// Per-source override: `{source_name: url}`.
    pub proxy_for: BTreeMap<String, String>,
}

impl NetConfig {
    pub fn proxy_for(&self, source: &str) -> Option<&str> {
        self.proxy_for
            .get(source)
            .or(self.proxy.as_ref())
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct RuntimeConfig {
    /// Env `DATABASE_URL` wins over this.
    pub database_url: Option<String>,
    pub reports_dir: String,
    /// 0 -> rayon default pool
    pub workers: usize,
    /// hunt several symbols at once (LLM latency bound)
    pub parallel_symbols: usize,
    /// pause between cycles in `--forever` mode
    pub interval_minutes: f64,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        RuntimeConfig {
            database_url: None,
            reports_dir: "reports".into(),
            workers: 0,
            parallel_symbols: 1,
            interval_minutes: 60.0,
        }
    }
}

/// `allow_short` defaults to false here (spot crypto / IDX), unlike core's default.
fn de_backtest<'de, D: Deserializer<'de>>(d: D) -> Result<BacktestConfig, D::Error> {
    let mut v = Value::deserialize(d)?;
    if let Some(o) = v.as_object_mut() {
        o.entry("allow_short").or_insert(json!(false));
    }
    BacktestConfig::deserialize(v).map_err(serde::de::Error::custom)
}

fn default_backtest() -> BacktestConfig {
    BacktestConfig {
        allow_short: false,
        ..Default::default()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Settings {
    pub llm: LlmConfig,
    pub data: DataConfig,
    pub swarm: SwarmConfig,
    #[serde(deserialize_with = "de_backtest")]
    #[schema(value_type = Object)]
    pub backtest: BacktestConfig,
    #[schema(value_type = Object)]
    pub gate: GateConfig,
    #[schema(value_type = Object)]
    pub portfolio: PortfolioConfig,
    pub execution: ExecutionConfig,
    pub news: NewsConfig,
    pub net: NetConfig,
    pub runtime: RuntimeConfig,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            llm: Default::default(),
            data: Default::default(),
            swarm: Default::default(),
            backtest: default_backtest(),
            gate: Default::default(),
            portfolio: Default::default(),
            execution: Default::default(),
            news: Default::default(),
            net: Default::default(),
            runtime: Default::default(),
        }
    }
}

impl Settings {
    pub fn validate(&self) -> Result<(), String> {
        self.backtest.validate()?;
        self.gate.validate()?;
        self.portfolio.validate()?;
        self.execution.validate()?;
        self.news.validate()?;
        if self.backtest.allow_short && matches!(self.data.market(), Market::Crypto | Market::Idx) {
            return Err("allow_short is not supported for spot crypto or IDX".into());
        }
        Ok(())
    }

    /// Parse a JSON value (API / DB) and validate.
    pub fn from_value(v: Value) -> Result<Settings> {
        let s: Settings = serde_json::from_value(v).context("invalid settings")?;
        s.validate().map_err(anyhow::Error::msg)?;
        Ok(s)
    }

    /// Load `.env`, YAML (`path`, else `kwn.yaml` / `kwn.yml` if present) and the process env overrides.
    pub fn load(path: Option<&Path>) -> Result<Settings> {
        let _ = dotenvy::dotenv(); // existing env vars win
        Self::load_with(path, &|k| std::env::var(k).ok())
    }

    /// Same as [`Settings::load`] with an explicit env lookup and no `.env` handling (testable).
    pub fn load_with(
        path: Option<&Path>,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Settings> {
        let mut data = Value::Object(Default::default());
        let default_paths = [Path::new("kwn.yaml"), Path::new("kwn.yml")];
        let candidates: &[&Path] = match &path {
            Some(p) => std::slice::from_ref(p),
            None => &default_paths,
        };
        match candidates.iter().find(|p| p.exists()) {
            Some(p) => {
                let text = std::fs::read_to_string(p)
                    .with_context(|| format!("reading {}", p.display()))?;
                let v: Value = serde_yaml_ng::from_str(&text)
                    .with_context(|| format!("parsing {}", p.display()))?;
                if !v.is_null() {
                    data = v;
                }
            }
            None => {
                if let Some(p) = path {
                    bail!("Config file not found: {}", p.display());
                }
            }
        }
        apply_env(&mut data, env)?;
        Self::from_value(data)
    }

    /// Database URL: `DATABASE_URL` env first, then `runtime.database_url`.
    pub fn database_url(&self, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        env("DATABASE_URL")
            .filter(|s| !s.is_empty())
            .or_else(|| self.runtime.database_url.clone())
    }
}

const ENV_MAP: [(&str, &str, &str); 7] = [
    ("KWN_PROVIDER", "llm", "provider"),
    ("KWN_MODEL", "llm", "model"),
    ("KWN_BASE_URL", "llm", "base_url"),
    ("KWN_THINKING_LEVEL", "llm", "thinking_level"),
    ("KWN_SOURCE", "data", "source"),
    ("KWN_INTERVAL", "data", "interval"),
    ("KWN_PROXY", "net", "proxy"),
];

fn apply_env(data: &mut Value, env: &dyn Fn(&str) -> Option<String>) -> Result<()> {
    let root = data
        .as_object_mut()
        .context("config root must be a mapping")?;
    let mut set = |section: &str, key: &str, v: Value| -> Result<()> {
        let sec = root.entry(section).or_insert_with(|| json!({}));
        sec.as_object_mut()
            .with_context(|| format!("`{section}` must be a mapping"))?
            .insert(key.into(), v);
        Ok(())
    };
    for (var, section, key) in ENV_MAP {
        if let Some(v) = env(var).filter(|v| !v.is_empty()) {
            set(section, key, Value::String(v))?;
        }
    }
    if let Some(v) = env("KWN_SYMBOLS").filter(|v| !v.is_empty()) {
        let syms: Vec<_> = v
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| json!(s))
            .collect();
        set("data", "symbols", Value::Array(syms))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_market() {
        let s = Settings::default();
        assert!(!s.backtest.allow_short);
        assert_eq!(s.data.market(), Market::Generic);
        let s = Settings::from_value(json!({"data": {"source": "yahoo", "symbols": ["BBCA.JK"]}}))
            .unwrap();
        assert_eq!(s.data.market(), Market::Idx);
        assert!(
            !s.backtest.allow_short,
            "partial backtest section keeps allow_short=false"
        );
        let s = Settings::from_value(json!({"data": {"source": "binance", "symbols": ["BTCUSDT"]}, "backtest": {"fee_bps": 10}})).unwrap();
        assert_eq!(s.data.market(), Market::Crypto);
        assert_eq!(s.data.periods_per_year(), 365.0);
    }

    #[test]
    fn short_rejected_on_spot_markets() {
        let e = Settings::from_value(
            json!({"data": {"source": "binance"}, "backtest": {"allow_short": true}}),
        )
        .unwrap_err();
        assert_eq!(
            e.to_string(),
            "allow_short is not supported for spot crypto or IDX"
        );
        Settings::from_value(json!({"backtest": {"allow_short": true}})).unwrap();
    }

    #[test]
    fn validation_errors() {
        let e =
            Settings::from_value(json!({"backtest": {"cpcv_groups": 10, "cpcv_test_groups": 5}}))
                .unwrap_err();
        assert!(e.to_string().contains("45"));
        assert!(Settings::from_value(json!({"execution": {"session_loss_limit": 1.5}})).is_err());
        assert!(Settings::from_value(json!({"news": {"max_tool_calls": 0}})).is_err());
        assert!(Settings::from_value(json!({"data": {"source": "nonexistent"}})).is_err());
    }

    #[test]
    fn env_overrides_yaml() {
        let dir = std::env::temp_dir().join(format!("kwn-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("kwn.yaml");
        std::fs::write(
            &p,
            "llm:\n  provider: openai\n  model: m\ndata:\n  symbols: [A]\n",
        )
        .unwrap();
        let env = |k: &str| match k {
            "KWN_PROVIDER" => Some("offline".to_string()),
            "KWN_SYMBOLS" => Some("X, Y".to_string()),
            "KWN_PROXY" => Some("socks5://h:1".to_string()),
            _ => None,
        };
        let s = Settings::load_with(Some(&p), &env).unwrap();
        assert_eq!(s.llm.provider, "offline");
        assert_eq!(s.llm.model.as_deref(), Some("m"));
        assert_eq!(s.data.symbols, ["X", "Y"]);
        assert_eq!(s.net.proxy_for("any"), Some("socks5://h:1"));
        assert!(Settings::load_with(Some(&dir.join("missing.yaml")), &env).is_err());
        assert_eq!(
            s.database_url(&|k| (k == "DATABASE_URL").then(|| "postgres://x".into()))
                .as_deref(),
            Some("postgres://x")
        );
    }

    #[test]
    fn roundtrips_json() {
        let s = Settings::default();
        let back = Settings::from_value(serde_json::to_value(&s).unwrap()).unwrap();
        assert_eq!(s, back);
    }
}
