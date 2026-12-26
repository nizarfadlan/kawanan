use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Datelike, FixedOffset, NaiveDate, TimeZone, Utc};
use idx::http::Fetcher;
use idx::model::{CorporateEvent, CorporateEventKind, Symbol};
use idx::providers::idx::CalendarRange;
use idx::providers::stockbit::Stockbit;
use parking_lot::Mutex;
use serde::Deserialize;

use super::{CalendarEvent, CalendarSource, KIND_CORPORATE, KIND_ECONOMIC, KIND_HOLIDAY};

/// IDX dates are Jakarta dates; Jakarta is UTC+7 all year.
pub fn jakarta_midnight(d: NaiveDate) -> DateTime<Utc> {
    FixedOffset::east_opt(7 * 3600)
        .and_then(|tz| tz.from_local_datetime(&d.and_hms_opt(0, 0, 0)?).single())
        .map_or_else(
            || d.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc(),
            |t| t.with_timezone(&Utc),
        )
}

fn base(kind: &str, source: &str, region: &str, title: String, at: DateTime<Utc>) -> CalendarEvent {
    CalendarEvent {
        id: None,
        kind: kind.into(),
        source: source.into(),
        region: region.into(),
        symbol: None,
        title,
        impact: None,
        forecast: None,
        previous: None,
        actual: None,
        event_at: at,
        raw: None,
    }
}

// ---- Forex Factory ----

/// The feed rate-limits, so a successful answer is reused for an hour.
pub struct ForexCache {
    ttl: Duration,
    slot: Mutex<Option<(Instant, Vec<CalendarEvent>)>>,
}

impl ForexCache {
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            ttl,
            slot: Mutex::new(None),
        }
    }
}

impl Default for ForexCache {
    fn default() -> Self {
        Self::with_ttl(Duration::from_secs(3600))
    }
}

pub struct ForexFactorySource {
    /// `ff_calendar_nextweek.json` answers 404, so only this week is read.
    pub url: String,
    cache: Arc<ForexCache>,
}

impl ForexFactorySource {
    pub fn new(cache: Arc<ForexCache>) -> Self {
        Self {
            url: "https://nfs.faireconomy.media/ff_calendar_thisweek.json".into(),
            cache,
        }
    }
}

#[derive(Deserialize)]
struct FfRow {
    title: String,
    country: String,
    date: DateTime<FixedOffset>,
    #[serde(default)]
    impact: String,
    #[serde(default)]
    forecast: String,
    #[serde(default)]
    previous: String,
    #[serde(default)]
    actual: String,
}

pub fn parse_forex_factory(body: &str) -> anyhow::Result<Vec<CalendarEvent>> {
    let raws: Vec<serde_json::Value> = serde_json::from_str(body)?;
    let blank = |s: String| Some(s).filter(|s| !s.is_empty());
    raws.into_iter()
        .map(|raw| {
            let r = FfRow::deserialize(&raw)?;
            let mut e = base(
                KIND_ECONOMIC,
                "forexfactory",
                &r.country,
                r.title,
                r.date.with_timezone(&Utc),
            );
            e.impact = blank(r.impact.to_ascii_lowercase());
            e.forecast = blank(r.forecast);
            e.previous = blank(r.previous);
            e.actual = blank(r.actual);
            e.raw = Some(raw);
            Ok(e)
        })
        .collect()
}

#[async_trait]
impl CalendarSource for ForexFactorySource {
    fn name(&self) -> &'static str {
        "forexfactory"
    }
    async fn fetch(&self, http: &reqwest::Client) -> anyhow::Result<Vec<CalendarEvent>> {
        if let Some((at, ev)) = &*self.cache.slot.lock()
            && at.elapsed() < self.cache.ttl
        {
            return Ok(ev.clone());
        }
        let body = http
            .get(&self.url)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let ev = parse_forex_factory(&body)?;
        *self.cache.slot.lock() = Some((Instant::now(), ev.clone()));
        Ok(ev)
    }
}

// ---- IDX holidays ----

pub struct HolidaySource;

#[async_trait]
impl CalendarSource for HolidaySource {
    fn name(&self) -> &'static str {
        "idx-holidays"
    }
    async fn fetch(&self, _: &reqwest::Client) -> anyhow::Result<Vec<CalendarEvent>> {
        Ok(idx::holidays::all()
            .into_iter()
            .map(|h| {
                let mut e = base(
                    KIND_HOLIDAY,
                    "idx",
                    "IDX",
                    h.name.clone(),
                    jakarta_midnight(h.date),
                );
                e.raw = serde_json::to_value(&h).ok();
                e
            })
            .collect())
    }
}

// ---- IDX corporate actions ----

pub struct IdxCorporateSource {
    fetcher: Arc<Fetcher>,
    watchlist: Vec<String>,
    stockbit: Option<Arc<Stockbit>>,
}

impl IdxCorporateSource {
    pub fn new(
        fetcher: Arc<Fetcher>,
        watchlist: Vec<String>,
        stockbit: Option<Arc<Stockbit>>,
    ) -> Self {
        Self {
            fetcher,
            watchlist,
            stockbit,
        }
    }
}

fn snake(v: &impl serde::Serialize) -> String {
    serde_json::to_value(v)
        .ok()
        .and_then(|v| v.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// idx.co.id calendar rows → events (`source = idx`).
pub fn idx_events(rows: Vec<idx::model::CalendarEvent>) -> Vec<CalendarEvent> {
    rows.into_iter()
        .map(|r| {
            let cat = snake(&r.category);
            let head = match &r.milestone {
                Some(m) => format!("{cat}/{m}"),
                None => cat,
            };
            let mut e = base(
                KIND_CORPORATE,
                "idx",
                "IDX",
                format!("{head}: {}", r.description),
                jakarta_midnight(r.date),
            );
            e.symbol = Some(r.code.to_ascii_uppercase());
            e.raw = serde_json::to_value(&r).ok();
            e
        })
        .collect()
}

/// IPOT corporate actions of one symbol → events (`source = ipot`); undated actions are dropped.
pub fn ipot_events(symbol: &str, actions: Vec<idx::model::CorporateAction>) -> Vec<CalendarEvent> {
    actions
        .into_iter()
        .filter_map(|a| {
            let d = a
                .ex_date
                .or(a.cum_date)
                .or(a.recording_date)
                .or(a.distribution_date)?;
            let title = match a.amount {
                Some(x) => format!("{} {x}", a.label),
                None => a.label.clone(),
            };
            let mut e = base(KIND_CORPORATE, "ipot", "IDX", title, jakarta_midnight(d));
            e.symbol = Some(symbol.into());
            e.raw = serde_json::to_value(&a).ok();
            Some(e)
        })
        .collect()
}

/// Stockbit corporate events → events (`source = stockbit`).
pub fn stockbit_events(rows: Vec<CorporateEvent>) -> Vec<CalendarEvent> {
    rows.into_iter()
        .map(|r| {
            let title = match (r.dividend_per_share, &r.currency) {
                (Some(x), Some(c)) => format!("{} {x} {c}", r.kind),
                (Some(x), None) => format!("{} {x}", r.kind),
                _ => r.kind.to_string(),
            };
            let mut e = base(
                KIND_CORPORATE,
                "stockbit",
                "IDX",
                title,
                jakarta_midnight(r.date),
            );
            e.symbol = Some(r.symbol.to_string());
            e.raw = serde_json::to_value(&r).ok();
            e
        })
        .collect()
}

#[async_trait]
impl CalendarSource for IdxCorporateSource {
    fn name(&self) -> &'static str {
        "idx-corporate"
    }

    /// idx.co.id first; IPOT per watchlisted symbol when idx.co.id fails (it sits behind Cloudflare).
    /// The Stockbit calendar, when a session exists, is merged either way.
    async fn fetch(&self, _: &reqwest::Client) -> anyhow::Result<Vec<CalendarEvent>> {
        let today = Utc::now().date_naive();
        let next = today
            .with_day(1)
            .and_then(|d| d.checked_add_months(chrono::Months::new(1)))
            .unwrap_or(today);
        let (mut out, mut idx_err) = (Vec::new(), None);
        let mut ok = false;
        for month in [today, next] {
            match idx::providers::idx::calendar(&self.fetcher, CalendarRange::Month(month), None)
                .await
            {
                Ok(s) => {
                    ok = true;
                    out.extend(idx_events(s.data));
                }
                Err(e) => idx_err = Some(e),
            }
        }
        let mut result = Ok(());
        if !ok {
            let e = idx_err.map_or_else(|| "no response".to_string(), |e| e.to_string());
            tracing::warn!(error = %e, "idx.co.id calendar failed, falling back to IPOT");
            let since = today - chrono::Days::new(30);
            let mut fallback_ok = false;
            for s in &self.watchlist {
                let Ok(sym) = Symbol::parse(s) else { continue };
                match idx::providers::ipot::corporate_actions(&self.fetcher, &sym, since).await {
                    Ok(r) => {
                        fallback_ok = true;
                        out.extend(ipot_events(sym.as_str(), r.data.actions));
                    }
                    Err(e) => {
                        tracing::warn!(symbol = %sym, error = %e, "ipot corporate actions failed")
                    }
                }
            }
            if !fallback_ok {
                result = Err(anyhow::anyhow!(
                    "idx.co.id calendar failed ({e}); no IPOT fallback data"
                ));
            }
        }
        if let Some(sb) = &self.stockbit {
            for kind in CorporateEventKind::ALL {
                match sb.corporate_actions(kind, None).await {
                    Ok(s) => out.extend(stockbit_events(s.data)),
                    Err(e) => {
                        tracing::warn!(%kind, error = %e, "stockbit corporate actions failed");
                        if idx::providers::stockbit::is_fatal(&e) {
                            break;
                        }
                    }
                }
            }
        }
        // Stockbit rows still count as a success when idx.co.id and IPOT both failed.
        match result {
            Err(e) if out.is_empty() => Err(e),
            _ => Ok(out),
        }
    }
}
