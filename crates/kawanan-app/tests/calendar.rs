use std::sync::Arc;

use chrono::{NaiveDate, TimeZone, Utc};
use idx::http::{CacheMode, Fetcher, FixtureBackend};
use kawanan_app::calendar::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fx(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/calendar/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

#[test]
fn forex_factory_fixture_parses() {
    let ev = parse_forex_factory(&fx("ff_calendar_thisweek.json")).unwrap();
    assert!(!ev.is_empty());
    assert!(
        ev.iter()
            .all(|e| e.kind == KIND_ECONOMIC && e.source == "forexfactory" && e.raw.is_some())
    );
    assert!(ev.iter().any(|e| e.impact.as_deref() == Some("high")));
    // "2026-12-20T19:30:00-05:00" is 2026-12-21 00:30 UTC; empty strings become None.
    let first = ev
        .iter()
        .find(|e| e.title.starts_with("Private Sector Credit"))
        .unwrap();
    assert_eq!(
        first.event_at,
        Utc.with_ymd_and_hms(2026, 12, 21, 0, 30, 0).unwrap()
    );
    assert_eq!(
        (
            first.region.as_str(),
            first.forecast.as_deref(),
            first.actual.as_deref()
        ),
        ("AUD", Some("0.4%"), None)
    );
}

#[test]
fn jakarta_dates_are_utc_plus_seven() {
    let d = NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
    assert_eq!(
        jakarta_midnight(d),
        Utc.with_ymd_and_hms(2026, 12, 24, 17, 0, 0).unwrap()
    );
}

#[tokio::test]
async fn holidays_come_from_the_bundled_list() {
    let http = kawanan_app::net::http_client(None).unwrap();
    let ev = HolidaySource.fetch(&http).await.unwrap();
    assert!(ev.len() > 10);
    assert!(
        ev.iter()
            .all(|e| e.kind == KIND_HOLIDAY && e.region == "IDX" && e.symbol.is_none())
    );
}

#[tokio::test]
async fn forex_factory_is_cached_and_failures_are_isolated() {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/ff"))
        .respond_with(ResponseTemplate::new(200).set_body_string(fx("ff_calendar_thisweek.json")))
        .expect(1)
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/down"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&srv)
        .await;
    let http = kawanan_app::net::http_client(None).unwrap();
    let cache = Arc::new(ForexCache::default());
    let mut ff = ForexFactorySource::new(cache.clone());
    ff.url = format!("{}/ff", srv.uri());
    let first = ff.fetch(&http).await.unwrap().len();
    assert_eq!(ff.fetch(&http).await.unwrap().len(), first); // served from cache; mock expects one hit

    let mut dead = ForexFactorySource::new(Arc::default());
    dead.url = format!("{}/down", srv.uri());
    let sources: Vec<Box<dyn CalendarSource>> =
        vec![Box::new(dead), Box::new(ff), Box::new(HolidaySource)];
    let (events, failed) = fetch_all(&sources, &http).await;
    assert_eq!(failed.len(), 1);
    assert!(failed[0].starts_with("forexfactory:"));
    assert!(
        events.iter().any(|e| e.kind == KIND_HOLIDAY)
            && events.iter().any(|e| e.kind == KIND_ECONOMIC)
    );
}

const IDX_BODY: &str = r#"{"draw":0,"recordsTotal":1,"recordsFiltered":1,"data":[]}"#;

fn tmp_fetcher(b: FixtureBackend) -> Arc<Fetcher> {
    let dir = std::env::temp_dir().join(format!("kwn-cal-{}", uuid::Uuid::new_v4()));
    Arc::new(Fetcher::new(
        Arc::new(b),
        idx::cache::Cache::new(dir),
        CacheMode::Bypass,
    ))
}

#[tokio::test]
async fn idx_source_reports_failure_when_idx_and_ipot_are_down() {
    let http = kawanan_app::net::http_client(None).unwrap();
    let f = tmp_fetcher(
        FixtureBackend::new()
            .route("GetCalendar", 500, "boom")
            .route("ipot", 500, "boom"),
    );
    let err = IdxCorporateSource::new(f, vec!["BBCA".into()], None)
        .fetch(&http)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("idx.co.id calendar failed"),
        "{err}"
    );
}

#[tokio::test]
async fn idx_source_ok_on_empty_calendar() {
    let http = kawanan_app::net::http_client(None).unwrap();
    let f = tmp_fetcher(FixtureBackend::new().route("GetCalendar", 200, IDX_BODY));
    assert!(
        IdxCorporateSource::new(f, vec![], None)
            .fetch(&http)
            .await
            .unwrap()
            .is_empty()
    );
}

// ---- database (ignored unless DATABASE_URL is set) ----

#[tokio::test]
#[ignore = "needs DATABASE_URL"]
async fn calendar_upsert_updates_actuals_without_duplicating() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    for stmt in include_str!("schema_news.sql")
        .split(';')
        .filter(|s| !s.trim().is_empty())
    {
        sqlx::query(stmt).execute(&pool).await.unwrap();
    }
    let region = format!("T{}", &uuid::Uuid::new_v4().simple().to_string()[..6]);
    let at = Utc.with_ymd_and_hms(2026, 12, 21, 13, 30, 0).unwrap();
    let ev = |actual: Option<&str>, symbol: Option<&str>| CalendarEvent {
        id: None,
        kind: KIND_ECONOMIC.into(),
        source: "t".into(),
        region: region.clone(),
        symbol: symbol.map(Into::into),
        title: "CPI".into(),
        impact: Some("high".into()),
        forecast: Some("0.3%".into()),
        previous: None,
        actual: actual.map(Into::into),
        event_at: at,
        raw: None,
    };
    upsert_events(&pool, &[ev(None, None), ev(None, Some("BBCA"))])
        .await
        .unwrap();
    upsert_events(&pool, &[ev(Some("0.4%"), None)])
        .await
        .unwrap();
    let f = CalendarFilter {
        region: Some(region.to_lowercase()),
        impact: Some("HIGH".into()),
        ..Default::default()
    };
    let got = list_events(&pool, &f).await.unwrap();
    assert_eq!(got.len(), 2); // NULL symbol and 'BBCA' are distinct keys
    assert_eq!(
        got.iter()
            .filter(|e| e.actual.as_deref() == Some("0.4%"))
            .count(),
        1
    );
    let f = CalendarFilter {
        region: Some(region),
        symbol: Some("bbca.jk".into()),
        ..Default::default()
    };
    assert_eq!(list_events(&pool, &f).await.unwrap().len(), 1);
}
