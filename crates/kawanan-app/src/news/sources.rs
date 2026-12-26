use async_trait::async_trait;
use chrono::{DateTime, NaiveDateTime, Utc};
use serde::Deserialize;

use super::{MARKET_CRYPTO, MARKET_GLOBAL, MARKET_IDX, NewsItem, NewsSource, normalize_symbol};

async fn get_text(
    http: &reqwest::Client,
    base: &str,
    params: &[(&str, &str)],
) -> anyhow::Result<String> {
    let mut url = reqwest::Url::parse(base)?;
    url.query_pairs_mut().extend_pairs(params);
    Ok(http
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?)
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
    out.chars().take(500).collect()
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.map(|s| strip_tags(&s)).filter(|s| !s.is_empty())
}

// ---- RSS / Atom ----

pub struct RssSource {
    name: &'static str,
    market: &'static str,
    lang: &'static str,
    /// Feeds of one publisher; one failing feed does not drop the others.
    pub urls: Vec<String>,
}

impl RssSource {
    pub fn new(
        name: &'static str,
        market: &'static str,
        lang: &'static str,
        urls: Vec<String>,
    ) -> Self {
        Self {
            name,
            market,
            lang,
            urls,
        }
    }
}

pub fn parse_rss(
    name: &str,
    market: &str,
    lang: &str,
    body: &[u8],
) -> anyhow::Result<Vec<NewsItem>> {
    let feed = feed_rs::parser::parse(body)?;
    Ok(feed
        .entries
        .into_iter()
        .filter_map(|e| {
            let url = e.links.first()?.href.clone();
            let title = strip_tags(&e.title?.content);
            if title.is_empty() {
                return None;
            }
            Some(NewsItem {
                id: None,
                source: name.into(),
                url,
                title,
                summary: non_empty(e.summary.map(|s| s.content)),
                lang: Some(lang.into()),
                market: market.into(),
                symbols: vec![],
                // An undated entry is treated as just published rather than dropped.
                published_at: e
                    .published
                    .or(e.updated)
                    .and_then(|t| DateTime::from_timestamp(t.timestamp().as_second(), 0))
                    .unwrap_or_else(Utc::now),
            })
        })
        .collect())
}

#[async_trait]
impl NewsSource for RssSource {
    fn name(&self) -> &'static str {
        self.name
    }
    async fn fetch(&self, http: &reqwest::Client) -> anyhow::Result<Vec<NewsItem>> {
        let (mut items, mut last_err) = (Vec::new(), None);
        let mut ok = 0;
        for url in &self.urls {
            let r = async {
                let body = http
                    .get(url)
                    .send()
                    .await?
                    .error_for_status()?
                    .bytes()
                    .await?;
                parse_rss(self.name, self.market, self.lang, &body)
            }
            .await;
            match r {
                Ok(v) => {
                    ok += 1;
                    items.extend(v)
                }
                Err(e) => {
                    tracing::warn!(source = self.name, url, error = %e, "feed failed");
                    last_err = Some(anyhow::anyhow!("{url}: {e}"));
                }
            }
        }
        match last_err {
            Some(e) if ok == 0 => Err(e),
            _ => Ok(items),
        }
    }
}

// ---- GDELT DOC 2.0 ----

pub struct GdeltSource {
    pub base_url: String,
    pub queries: Vec<(&'static str, &'static str)>,
    /// GDELT allows one request per 5 s.
    pub pause: std::time::Duration,
}

impl GdeltSource {
    pub fn new() -> Self {
        Self {
            base_url: "https://api.gdeltproject.org/api/v2/doc/doc".into(),
            queries: vec![
                (MARKET_IDX, "(IHSG OR \"Bursa Efek Indonesia\")"),
                (MARKET_CRYPTO, "(bitcoin OR crypto)"),
            ],
            pause: std::time::Duration::from_secs(5),
        }
    }
}

impl Default for GdeltSource {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Deserialize)]
struct GdeltResp {
    #[serde(default)]
    articles: Vec<GdeltArticle>,
}
#[derive(Deserialize)]
struct GdeltArticle {
    url: String,
    title: String,
    seendate: String,
    language: Option<String>,
}

fn lang_code(l: &str) -> String {
    match l.to_ascii_lowercase().as_str() {
        "indonesian" => "id".into(),
        "english" => "en".into(),
        other => other.into(),
    }
}

/// GDELT answers `{}` when a query has no hits (or is throttled); that is an empty list.
pub fn parse_gdelt(market: &str, body: &str) -> anyhow::Result<Vec<NewsItem>> {
    let r: GdeltResp = serde_json::from_str(body)?;
    Ok(r.articles
        .into_iter()
        .filter_map(|a| {
            let t = NaiveDateTime::parse_from_str(&a.seendate, "%Y%m%dT%H%M%SZ").ok()?;
            Some(NewsItem {
                id: None,
                source: "gdelt".into(),
                url: a.url,
                title: strip_tags(&a.title),
                summary: None,
                lang: a.language.as_deref().map(lang_code),
                market: market.into(),
                symbols: vec![],
                published_at: t.and_utc(),
            })
        })
        .collect())
}

#[async_trait]
impl NewsSource for GdeltSource {
    fn name(&self) -> &'static str {
        "gdelt"
    }
    async fn fetch(&self, http: &reqwest::Client) -> anyhow::Result<Vec<NewsItem>> {
        let mut items = Vec::new();
        for (i, (market, query)) in self.queries.iter().enumerate() {
            if i > 0 {
                tokio::time::sleep(self.pause).await;
            }
            let params = [
                ("query", *query),
                ("mode", "artlist"),
                ("format", "json"),
                ("maxrecords", "75"),
                ("timespan", "1d"),
            ];
            items.extend(parse_gdelt(
                market,
                &get_text(http, &self.base_url, &params).await?,
            )?);
        }
        Ok(items)
    }
}

// ---- CryptoPanic ----

pub struct CryptoPanicSource {
    pub base_url: String,
    token: String,
}

impl CryptoPanicSource {
    pub fn new(token: &str) -> Self {
        Self {
            base_url: "https://cryptopanic.com/api/developer/v2/posts/".into(),
            token: token.into(),
        }
    }
}

#[derive(Deserialize)]
struct CpResp {
    #[serde(default)]
    results: Vec<CpPost>,
}
#[derive(Deserialize)]
struct CpPost {
    title: String,
    description: Option<String>,
    published_at: DateTime<Utc>,
    url: Option<String>,
    original_url: Option<String>,
    #[serde(default)]
    instruments: Vec<CpCode>,
    // v1 name of `instruments`.
    #[serde(default)]
    currencies: Vec<CpCode>,
}
#[derive(Deserialize)]
struct CpCode {
    code: String,
}

pub fn parse_cryptopanic(body: &str) -> anyhow::Result<Vec<NewsItem>> {
    let r: CpResp = serde_json::from_str(body)?;
    Ok(r.results
        .into_iter()
        .filter_map(|p| {
            let url = p.original_url.or(p.url)?;
            Some(NewsItem {
                id: None,
                source: "cryptopanic".into(),
                url,
                title: strip_tags(&p.title),
                summary: non_empty(p.description),
                lang: Some("en".into()),
                market: MARKET_CRYPTO.into(),
                symbols: p
                    .instruments
                    .into_iter()
                    .chain(p.currencies)
                    .map(|c| c.code.to_ascii_uppercase())
                    .collect(),
                published_at: p.published_at,
            })
        })
        .collect())
}

#[async_trait]
impl NewsSource for CryptoPanicSource {
    fn name(&self) -> &'static str {
        "cryptopanic"
    }
    async fn fetch(&self, http: &reqwest::Client) -> anyhow::Result<Vec<NewsItem>> {
        parse_cryptopanic(
            &get_text(
                http,
                &self.base_url,
                &[("auth_token", self.token.as_str()), ("public", "true")],
            )
            .await?,
        )
    }
}

// ---- Finnhub ----

pub struct FinnhubSource {
    pub base_url: String,
    key: String,
    category: &'static str,
}

impl FinnhubSource {
    pub fn new(key: &str, category: &'static str) -> Self {
        Self {
            base_url: "https://finnhub.io/api/v1/news".into(),
            key: key.into(),
            category,
        }
    }
}

#[derive(Deserialize)]
struct FhItem {
    headline: String,
    summary: Option<String>,
    url: String,
    datetime: i64,
    #[serde(default)]
    related: String,
}

pub fn parse_finnhub(category: &str, body: &str) -> anyhow::Result<Vec<NewsItem>> {
    let market = if category == "crypto" {
        MARKET_CRYPTO
    } else {
        MARKET_GLOBAL
    };
    let rows: Vec<FhItem> = serde_json::from_str(body)?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            Some(NewsItem {
                id: None,
                source: "finnhub".into(),
                url: r.url,
                title: strip_tags(&r.headline),
                summary: non_empty(r.summary),
                lang: Some("en".into()),
                market: market.into(),
                symbols: r
                    .related
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(normalize_symbol)
                    .collect(),
                published_at: DateTime::from_timestamp(r.datetime, 0)?,
            })
        })
        .collect())
}

#[async_trait]
impl NewsSource for FinnhubSource {
    fn name(&self) -> &'static str {
        "finnhub"
    }
    async fn fetch(&self, http: &reqwest::Client) -> anyhow::Result<Vec<NewsItem>> {
        parse_finnhub(
            self.category,
            &get_text(
                http,
                &self.base_url,
                &[("category", self.category), ("token", self.key.as_str())],
            )
            .await?,
        )
    }
}
