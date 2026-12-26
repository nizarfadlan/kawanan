//! Economic, IDX corporate-action and IDX holiday calendars.
mod sources;
mod store;

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

pub use sources::{
    ForexCache, ForexFactorySource, HolidaySource, IdxCorporateSource, idx_events, ipot_events,
    jakarta_midnight, parse_forex_factory, stockbit_events,
};
pub use store::{CalendarFilter, list_events, upsert_events};

pub const KIND_ECONOMIC: &str = "economic";
pub const KIND_CORPORATE: &str = "corporate_action";
pub const KIND_HOLIDAY: &str = "holiday";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema, sqlx::FromRow)]
pub struct CalendarEvent {
    /// Set on rows read back from the database.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// `economic`, `corporate_action` or `holiday`.
    pub kind: String,
    pub source: String,
    /// Currency code for economic events, `IDX` for IDX ones.
    pub region: String,
    pub symbol: Option<String>,
    pub title: String,
    pub impact: Option<String>,
    pub forecast: Option<String>,
    pub previous: Option<String>,
    pub actual: Option<String>,
    pub event_at: DateTime<Utc>,
    #[schema(value_type = Option<Object>)]
    pub raw: Option<serde_json::Value>,
}

#[async_trait]
pub trait CalendarSource: Send + Sync {
    fn name(&self) -> &'static str;
    async fn fetch(&self, http: &reqwest::Client) -> anyhow::Result<Vec<CalendarEvent>>;
}

#[derive(Clone)]
pub struct CalendarInputs {
    /// `$KWN_DATA_DIR`; the ihsg cache goes in `<data_dir>/ihsg-cache`.
    pub data_dir: PathBuf,
    /// IDX symbols for the IPOT fallback.
    pub idx_watchlist: Vec<String>,
    /// A user's Stockbit session, to merge its corporate-action calendar.
    pub stockbit: Option<Arc<idx::providers::stockbit::Stockbit>>,
    /// Shared so the hourly Forex Factory cache survives across ingest runs.
    pub forex: Arc<ForexCache>,
}

impl CalendarInputs {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            idx_watchlist: vec![],
            stockbit: None,
            forex: Arc::default(),
        }
    }
}

pub fn default_sources(
    inp: &CalendarInputs,
    http: &reqwest::Client,
) -> Vec<Box<dyn CalendarSource>> {
    let fetcher = crate::ihsg::fetcher(http.clone(), &inp.data_dir, idx::http::CacheMode::Normal);
    vec![
        Box::new(ForexFactorySource::new(inp.forex.clone())),
        Box::new(IdxCorporateSource::new(
            fetcher,
            inp.idx_watchlist.clone(),
            inp.stockbit.clone(),
        )),
        Box::new(HolidaySource),
    ]
}

pub use crate::news::IngestReport;

/// Runs every source concurrently; a failing one is logged and skipped.
pub async fn fetch_all(
    sources: &[Box<dyn CalendarSource>],
    http: &reqwest::Client,
) -> (Vec<CalendarEvent>, Vec<String>) {
    let results = futures::future::join_all(
        sources
            .iter()
            .map(|s| async move { (s.name(), s.fetch(http).await) }),
    )
    .await;
    let (mut events, mut failed) = (Vec::new(), Vec::new());
    for (name, r) in results {
        match r {
            Ok(v) => events.extend(v),
            Err(e) => {
                tracing::warn!(source = name, error = %e, "calendar source failed, skipping");
                failed.push(format!("{name}: {e}"));
            }
        }
    }
    (events, failed)
}

pub async fn ingest_calendar(
    pool: &sqlx::PgPool,
    http: &reqwest::Client,
    inp: &CalendarInputs,
) -> anyhow::Result<IngestReport> {
    let (events, failed) = fetch_all(&default_sources(inp, http), http).await;
    let stored = upsert_events(pool, &events).await?;
    Ok(IngestReport {
        fetched: events.len(),
        stored,
        failed,
    })
}

/// News every 10 minutes, calendars every 60, starting immediately. Errors are logged, never fatal.
pub fn spawn_ingest_tasks(
    pool: sqlx::PgPool,
    http: reqwest::Client,
    news: crate::news::NewsInputs,
    cal: CalendarInputs,
) -> Vec<tokio::task::JoinHandle<()>> {
    let (p1, h1) = (pool.clone(), http.clone());
    let news_task = tokio::spawn(async move {
        let mut t = tokio::time::interval(std::time::Duration::from_secs(600));
        loop {
            t.tick().await;
            match crate::news::ingest_news(&p1, &h1, &news).await {
                Ok(r) => tracing::info!(
                    fetched = r.fetched,
                    stored = r.stored,
                    failed = r.failed.len(),
                    "news ingest"
                ),
                Err(e) => tracing::warn!(error = %e, "news ingest failed"),
            }
        }
    });
    let cal_task = tokio::spawn(async move {
        let mut t = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            t.tick().await;
            let mut inp = cal.clone();
            let rows: Result<Vec<(String,)>, _> = sqlx::query_as(
                "SELECT DISTINCT symbol FROM watchlist WHERE source IN ('yahoo','stockbit')",
            )
            .fetch_all(&pool)
            .await;
            match rows {
                Ok(r) => inp.idx_watchlist.extend(r.into_iter().map(|(s,)| s)),
                Err(e) => tracing::warn!(error = %e, "watchlist read failed"),
            }
            match ingest_calendar(&pool, &http, &inp).await {
                Ok(r) => tracing::info!(
                    fetched = r.fetched,
                    stored = r.stored,
                    failed = r.failed.len(),
                    "calendar ingest"
                ),
                Err(e) => tracing::warn!(error = %e, "calendar ingest failed"),
            }
        }
    });
    vec![news_task, cal_task]
}
