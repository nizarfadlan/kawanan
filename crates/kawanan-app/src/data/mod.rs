//! Market data loading: synthetic, CSV/Parquet, Binance, Ajaib, Yahoo, Stockbit, with a bar cache
//! that only ever stores completed bars (port of `data/__init__.py`).
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use kawanan_core::annualization::Market;
use kawanan_core::bars::{Bars, Row};
use kawanan_core::synthetic::generate_bars;
use parking_lot::Mutex;

use crate::config::{DataConfig, DataSource, NetConfig};

pub mod binance;
pub mod files;
pub mod stockbit;
pub mod yahoo;

pub use files::{load_csv, read_ohlcv_file};

const DAY_MS: i64 = 86_400_000;
const WIB_OFFSET_MS: i64 = 7 * 3_600_000;
const MAX_REMOTE_BARS: usize = 200_000;

#[derive(Clone)]
pub struct AjaibCreds {
    pub api_key: String,
    pub private_key_pem: String,
}

/// Everything remote sources need: HTTP clients (per-source proxy overrides) and user credentials.
pub struct DataEnv {
    http: reqwest::Client,
    per_source: HashMap<String, reqwest::Client>,
    pub binance_bases: Vec<String>,
    pub ajaib_base: String,
    pub yahoo_base: String,
    pub ajaib: Option<AjaibCreds>,
    pub stockbit: Option<Arc<idx::providers::stockbit::Stockbit>>,
}

impl DataEnv {
    pub fn new(http: reqwest::Client) -> Self {
        DataEnv {
            http,
            per_source: HashMap::new(),
            binance_bases: binance::BINANCE_ENDPOINTS
                .iter()
                .map(|s| s.to_string())
                .collect(),
            ajaib_base: crate::exec::ajaib::BASE_URL.to_string(),
            yahoo_base: yahoo::BASE_URL.to_string(),
            ajaib: None,
            stockbit: None,
        }
    }

    /// Default client from `net.proxy`; sources listed in `net.proxy_for` get their own client.
    pub fn from_net(net: &NetConfig) -> Result<Self> {
        let mut env = DataEnv::new(crate::net::http_client(net.proxy.as_deref())?);
        for (source, url) in &net.proxy_for {
            env.per_source
                .insert(source.clone(), crate::net::http_client(Some(url))?);
        }
        Ok(env)
    }

    fn client(&self, source: &str) -> &reqwest::Client {
        self.per_source.get(source).unwrap_or(&self.http)
    }
}

pub(crate) fn query_string(params: &[(&str, String)]) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(params.iter().map(|(k, v)| (*k, v.as_str())))
        .finish()
}

/// Milliseconds covered by one bar of `interval` (`1m`, `4h`, `1d`, `1w`/`1wk`, `1mo` = 30 days).
pub fn interval_ms(interval: &str) -> Result<i64> {
    let iv = interval.trim();
    let split = iv.find(|c: char| !c.is_ascii_digit()).unwrap_or(iv.len());
    let n: i64 = if split == 0 {
        1
    } else {
        iv[..split]
            .parse()
            .map_err(|_| anyhow!("invalid interval {interval:?}"))?
    };
    let unit = match &iv[split..] {
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => DAY_MS,
        "w" | "wk" => 7 * DAY_MS,
        "mo" => 30 * DAY_MS,
        _ => bail!("invalid interval {interval:?}"),
    };
    Ok(n * unit)
}

/// Drop the bars still forming at `now`. Crypto/generic: UTC bar close + 1 minute. IDX daily and
/// longer: only sessions up to `idx::holidays::latest_session`. shortcut: generic non-crypto markets
/// use the UTC bar close too, so a US daily bar appears up to a day late; add a market calendar if needed.
pub fn completed_only(mut bars: Bars, market: Market, now: DateTime<Utc>) -> Result<Bars> {
    let step = interval_ms(&bars.interval)?;
    let now_ms = now.timestamp_millis();
    let keep = |ts: i64| match market {
        Market::Idx if step >= DAY_MS => {
            let wib_day = (ts + WIB_OFFSET_MS).div_euclid(DAY_MS);
            let latest = idx::holidays::latest_session(now)
                .signed_duration_since(chrono::DateTime::UNIX_EPOCH.date_naive())
                .num_days();
            // weekly/monthly bars start on their first session: complete once their span has elapsed
            wib_day <= latest && (step == DAY_MS || ts + step <= now_ms)
        }
        Market::Idx => ts + step <= now_ms,
        _ => ts + step + 60_000 <= now_ms,
    };
    let n = bars.len();
    let cut = (0..n).rposition(|i| keep(bars.ts[i])).map_or(0, |i| i + 1);
    if cut < n {
        bars = bars.slice(0, Some(cut));
    }
    Ok(bars)
}

#[async_trait]
pub trait BarCache: Send + Sync {
    /// Rows for `(source, symbol, interval)` with `start <= ts <= end`, ascending.
    async fn load(
        &self,
        source: &str,
        symbol: &str,
        interval: &str,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
    ) -> Result<Vec<Row>>;
    /// Insert or overwrite by `ts`. Callers pass completed bars only.
    async fn upsert(&self, source: &str, symbol: &str, interval: &str, rows: &[Row]) -> Result<()>;
}

type SeriesKey = (String, String, String);

#[derive(Default)]
pub struct MemBarCache {
    data: Mutex<HashMap<SeriesKey, BTreeMap<i64, Row>>>,
}

#[async_trait]
impl BarCache for MemBarCache {
    async fn load(
        &self,
        source: &str,
        symbol: &str,
        interval: &str,
        start_ms: Option<i64>,
        end_ms: Option<i64>,
    ) -> Result<Vec<Row>> {
        let data = self.data.lock();
        let Some(rows) = data.get(&(source.into(), symbol.into(), interval.into())) else {
            return Ok(vec![]);
        };
        Ok(rows
            .range(start_ms.unwrap_or(i64::MIN)..=end_ms.unwrap_or(i64::MAX))
            .map(|(_, r)| *r)
            .collect())
    }

    async fn upsert(&self, source: &str, symbol: &str, interval: &str, rows: &[Row]) -> Result<()> {
        let mut data = self.data.lock();
        let entry = data
            .entry((source.into(), symbol.into(), interval.into()))
            .or_default();
        entry.extend(rows.iter().map(|r| (r.ts, *r)));
        Ok(())
    }
}

fn rows_of(b: &Bars) -> Vec<Row> {
    (0..b.len())
        .map(|i| Row {
            ts: b.ts[i],
            open: b.open[i],
            high: b.high[i],
            low: b.low[i],
            close: b.close[i],
            volume: b.volume[i],
        })
        .collect()
}

async fn fetch_remote(
    env: &DataEnv,
    cfg: &DataConfig,
    symbol: &str,
    start: Option<&str>,
    now: DateTime<Utc>,
) -> Result<Bars> {
    let now_ms = now.timestamp_millis();
    let interval = cfg.interval.as_str();
    let name = cfg.source.as_str();
    let http = env.client(name);
    let query = binance::KlineQuery {
        symbol,
        interval,
        start,
        end: cfg.end.as_deref(),
        max_bars: MAX_REMOTE_BARS,
        now_ms,
    };
    match cfg.source {
        DataSource::Binance => {
            let bases: Vec<&str> = env.binance_bases.iter().map(String::as_str).collect();
            binance::load_binance(http, &bases, &query).await
        }
        DataSource::Ajaib => {
            binance::load_ajaib(http, &env.ajaib_base, env.ajaib.as_ref(), &query).await
        }
        DataSource::Yahoo => {
            yahoo::load_yahoo(
                http,
                &env.yahoo_base,
                symbol,
                interval,
                start,
                cfg.end.as_deref(),
                now_ms,
            )
            .await
        }
        DataSource::Stockbit => {
            let provider = env.stockbit.as_ref().ok_or_else(|| anyhow!("stockbit data needs a Stockbit session (paste one in Settings, or `kwn stockbit login`)"))?;
            let bars = stockbit::load_stockbit(provider, symbol, interval, start).await?;
            let from = binance::date_ms(start)?.unwrap_or(i64::MIN);
            let first = bars.ts.partition_point(|t| *t < from);
            Ok(bars.slice(first, None))
        }
        DataSource::Synthetic | DataSource::Csv => unreachable!("handled by load_bars"),
    }
}

/// Load bars for one symbol. Synthetic and CSV sources are read directly; remote sources go through
/// `cache`: only the missing tail is fetched and only completed bars are stored or returned.
pub async fn load_bars(
    env: &DataEnv,
    cfg: &DataConfig,
    symbol: &str,
    cache: &dyn BarCache,
    seed: Option<i64>,
) -> Result<Bars> {
    load_bars_at(env, cfg, symbol, cache, seed, Utc::now()).await
}

pub async fn load_bars_at(
    env: &DataEnv,
    cfg: &DataConfig,
    symbol: &str,
    cache: &dyn BarCache,
    seed: Option<i64>,
    now: DateTime<Utc>,
) -> Result<Bars> {
    match cfg.source {
        DataSource::Synthetic => return Ok(generate_bars(symbol, cfg.bars, &cfg.interval, seed)),
        DataSource::Csv => return load_csv(symbol, &cfg.interval, cfg.path.as_deref()),
        _ => {}
    }
    let (source, interval) = (cfg.source.as_str(), cfg.interval.as_str());
    let step = interval_ms(interval)?;
    let start_ms = binance::date_ms(cfg.start.as_deref())?;
    let end_ms = binance::date_ms(cfg.end.as_deref())?;
    let cached = cache
        .load(source, symbol, interval, start_ms, end_ms)
        .await?;
    // shortcut: a cache whose first bar is within 14 days (or 5 bars) of `start` counts as covering it
    // (weekends, holidays, late listings); anything earlier triggers a full refetch.
    let slack = (14 * DAY_MS).max(5 * step);
    let covers_head = match (cached.first(), start_ms) {
        (Some(first), Some(start)) => first.ts <= start + slack,
        (Some(_), None) => true,
        (None, _) => false,
    };
    let fetch_from = if covers_head {
        cached.last().map(|r| r.ts + 1)
    } else {
        None
    };
    let covered = fetch_from
        .zip(end_ms)
        .is_some_and(|(next, end)| next - 1 + step > end);
    if !covered {
        let from_date = fetch_from
            .and_then(DateTime::from_timestamp_millis)
            .map(|d| d.format("%Y-%m-%dT%H:%M:%S").to_string());
        let fresh = fetch_remote(
            env,
            cfg,
            symbol,
            from_date.as_deref().or(cfg.start.as_deref()),
            now,
        )
        .await?;
        let fresh = completed_only(fresh, cfg.market(), now)?;
        cache
            .upsert(source, symbol, interval, &rows_of(&fresh))
            .await?;
    }
    let rows = cache
        .load(source, symbol, interval, start_ms, end_ms)
        .await?;
    if rows.is_empty() {
        bail!("{source} returned no completed bars for {symbol} {interval}");
    }
    Ok(Bars::from_rows(symbol, interval, source, rows))
}
