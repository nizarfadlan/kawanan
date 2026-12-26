//! News ingestion: pluggable sources, symbol tagging, failure isolation, Postgres persistence.
mod sources;
mod store;

use std::collections::HashSet;
use std::sync::OnceLock;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub use sources::{
    CryptoPanicSource, FinnhubSource, GdeltSource, RssSource, parse_cryptopanic, parse_finnhub,
    parse_gdelt, parse_rss,
};
pub use store::{NewsFilter, list_news, search_news, upsert_news};

/// `market` values stored in `news_items.market`.
pub const MARKET_IDX: &str = "idx";
pub const MARKET_CRYPTO: &str = "crypto";
pub const MARKET_GLOBAL: &str = "global";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, sqlx::FromRow)]
pub struct NewsItem {
    /// Set on rows read back from the database.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub source: String,
    pub url: String,
    pub title: String,
    pub summary: Option<String>,
    pub lang: Option<String>,
    /// `idx`, `crypto` or `global`.
    pub market: String,
    /// Tickers (`BBCA`) and crypto base assets (`BTC`).
    pub symbols: Vec<String>,
    pub published_at: DateTime<Utc>,
}

#[async_trait]
pub trait NewsSource: Send + Sync {
    fn name(&self) -> &'static str;
    async fn fetch(&self, http: &reqwest::Client) -> anyhow::Result<Vec<NewsItem>>;
}

/// What the ingest needs from config and secrets.
#[derive(Debug, Clone, Default)]
pub struct NewsInputs {
    /// `news.sources`: when non-empty, exactly these source names run (this is how `bisnis` is enabled).
    pub sources: Vec<String>,
    /// Configured trading symbols (`BTCUSDT`, `BTC_USDT`); their base assets are used to tag crypto news.
    pub symbols: Vec<String>,
    pub cryptopanic_token: Option<String>,
    pub finnhub_key: Option<String>,
}

pub fn default_sources(inp: &NewsInputs) -> Vec<Box<dyn NewsSource>> {
    let rss = |name, market, lang, urls: &[&str]| -> Box<dyn NewsSource> {
        Box::new(RssSource::new(
            name,
            market,
            lang,
            urls.iter().map(|u| u.to_string()).collect(),
        ))
    };
    let mut all: Vec<(Box<dyn NewsSource>, bool)> = vec![
        (
            rss(
                "kontan",
                MARKET_IDX,
                "id",
                &[
                    "https://investasi.kontan.co.id/rss",
                    "https://keuangan.kontan.co.id/rss",
                    "https://industri.kontan.co.id/rss",
                    "https://insight.kontan.co.id/rss",
                ],
            ),
            true,
        ),
        (
            rss(
                "cnbc-indonesia",
                MARKET_IDX,
                "id",
                &[
                    "https://www.cnbcindonesia.com/market/rss",
                    "https://www.cnbcindonesia.com/research/rss",
                    "https://www.cnbcindonesia.com/news/rss",
                ],
            ),
            true,
        ),
        // Refuses non-browser clients; only runs when listed in `news.sources`.
        (
            rss(
                "bisnis",
                MARKET_IDX,
                "id",
                &["https://market.bisnis.com/rss"],
            ),
            false,
        ),
        (
            rss(
                "coindesk",
                MARKET_CRYPTO,
                "en",
                &["https://www.coindesk.com/arc/outboundfeeds/rss/"],
            ),
            true,
        ),
        (
            rss(
                "cointelegraph",
                MARKET_CRYPTO,
                "en",
                &["https://cointelegraph.com/rss"],
            ),
            true,
        ),
        (Box::new(GdeltSource::new()), true),
    ];
    if let Some(t) = inp.cryptopanic_token.as_deref().filter(|t| !t.is_empty()) {
        all.push((Box::new(CryptoPanicSource::new(t)), true));
    }
    if let Some(k) = inp.finnhub_key.as_deref().filter(|k| !k.is_empty()) {
        all.push((Box::new(FinnhubSource::new(k, "general")), true));
        all.push((Box::new(FinnhubSource::new(k, "crypto")), true));
    }
    let wanted: HashSet<String> = inp
        .sources
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    all.into_iter()
        .filter(|(s, on_by_default)| {
            if wanted.is_empty() {
                *on_by_default
            } else {
                wanted.contains(s.name())
            }
        })
        .map(|(s, _)| s)
        .collect()
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, ToSchema)]
pub struct IngestReport {
    pub fetched: usize,
    pub stored: usize,
    /// `source: error` for every source that failed.
    pub failed: Vec<String>,
}

/// Runs every source concurrently. A failing source is logged and skipped; the rest still return items.
pub async fn fetch_all(
    sources: &[Box<dyn NewsSource>],
    http: &reqwest::Client,
    symbols: &[String],
) -> (Vec<NewsItem>, Vec<String>) {
    let results = futures::future::join_all(
        sources
            .iter()
            .map(|s| async move { (s.name(), s.fetch(http).await) }),
    )
    .await;
    let assets = crypto_assets(symbols);
    let (mut items, mut failed) = (Vec::new(), Vec::new());
    for (name, r) in results {
        match r {
            Ok(v) => items.extend(v),
            Err(e) => {
                tracing::warn!(source = name, error = %e, "news source failed, skipping");
                failed.push(format!("{name}: {e}"));
            }
        }
    }
    for it in &mut items {
        tag(it, &assets);
    }
    (items, failed)
}

pub async fn ingest_news(
    pool: &sqlx::PgPool,
    http: &reqwest::Client,
    inp: &NewsInputs,
) -> anyhow::Result<IngestReport> {
    let (items, failed) = fetch_all(&default_sources(inp), http, &inp.symbols).await;
    let stored = upsert_news(pool, &items).await?;
    Ok(IngestReport {
        fetched: items.len(),
        stored,
        failed,
    })
}

// ---- symbol tagging ----

const QUOTES: [&str; 6] = ["FDUSD", "USDT", "USDC", "BUSD", "IDR", "USD"];

/// `BBCA.JK` → `BBCA`, `BTCUSDT`/`BTC_USDT`/`BTC/USDT` → `BTC`. Anything else is only uppercased.
pub fn normalize_symbol(s: &str) -> String {
    let s = s.trim().to_ascii_uppercase();
    let s = s.strip_suffix(".JK").unwrap_or(&s);
    if let Some((base, _)) = s.split_once(['_', '/', '-']) {
        return base.to_string();
    }
    for q in QUOTES {
        if let Some(base) = s.strip_suffix(q).filter(|b| !b.is_empty()) {
            return base.to_string();
        }
    }
    s.to_string()
}

fn crypto_assets(symbols: &[String]) -> Vec<String> {
    let mut v: Vec<String> = symbols.iter().map(|s| normalize_symbol(s)).collect();
    v.sort();
    v.dedup();
    v
}

fn idx_universe() -> &'static HashSet<String> {
    static U: OnceLock<HashSet<String>> = OnceLock::new();
    U.get_or_init(|| {
        idx::universe::load(None)
            .map(|l| l.into_iter().map(|i| i.symbol.to_string()).collect())
            .unwrap_or_default()
    })
}

fn coin_name(word: &str) -> Option<&'static str> {
    Some(match word {
        "bitcoin" => "BTC",
        "ethereum" | "ether" => "ETH",
        "solana" => "SOL",
        "ripple" => "XRP",
        "dogecoin" => "DOGE",
        "cardano" => "ADA",
        "litecoin" => "LTC",
        _ => return None,
    })
}

/// Adds IDX tickers (idx/global items) and configured crypto assets (crypto/global items) found in the title.
fn tag(it: &mut NewsItem, assets: &[String]) {
    let mut found: Vec<String> = Vec::new();
    for w in it
        .title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if it.market != MARKET_CRYPTO
            && w.len() == 4
            && w.bytes().all(|b| b.is_ascii_uppercase())
            && idx_universe().contains(w)
        {
            found.push(w.to_string());
        }
        if it.market != MARKET_IDX {
            // A bare ticker must be written in capitals ("ADA", not the Indonesian "ada").
            let asset = coin_name(&w.to_ascii_lowercase())
                .map(str::to_string)
                .or_else(|| {
                    w.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
                        .then(|| w.to_string())
                });
            if let Some(a) = asset.filter(|a| assets.contains(a)) {
                found.push(a);
            }
        }
    }
    it.symbols.extend(found);
    it.symbols.sort();
    it.symbols.dedup();
}
