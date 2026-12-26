use chrono::{TimeZone, Utc};
use kawanan_app::news::*;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn fx(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/news/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

#[test]
fn rss_fixtures_parse() {
    for (f, src, market, lang) in [
        ("kontan.xml", "kontan", MARKET_IDX, "id"),
        ("cnbc.xml", "cnbc-indonesia", MARKET_IDX, "id"),
        ("coindesk.xml", "coindesk", MARKET_CRYPTO, "en"),
        ("cointelegraph.xml", "cointelegraph", MARKET_CRYPTO, "en"),
    ] {
        let items = parse_rss(src, market, lang, fx(f).as_bytes()).unwrap();
        assert_eq!(items.len(), 5, "{f}");
        for i in &items {
            assert!(
                i.url.starts_with("http") && !i.title.is_empty(),
                "{f}: {i:?}"
            );
            assert!(
                !i.summary.as_deref().unwrap_or("").contains('<'),
                "{f}: tags left in summary"
            );
        }
    }
    // Real RSS dates are honoured (Kontan: "Thu, 24 Dec 2026 22:40:36 +0700").
    let k = parse_rss("kontan", MARKET_IDX, "id", fx("kontan.xml").as_bytes()).unwrap();
    assert_eq!(
        k[0].published_at,
        Utc.with_ymd_and_hms(2026, 12, 24, 15, 40, 36).unwrap()
    );
}

#[test]
fn gdelt_cryptopanic_finnhub_parse() {
    let g = parse_gdelt(MARKET_IDX, &fx("gdelt.json")).unwrap();
    assert_eq!(g.len(), 2);
    assert_eq!(
        g[0].published_at,
        Utc.with_ymd_and_hms(2026, 12, 25, 3, 15, 0).unwrap()
    );
    assert_eq!(g[0].lang.as_deref(), Some("id"));
    // GDELT's real answer for an empty result.
    assert!(parse_gdelt(MARKET_IDX, "{}").unwrap().is_empty());

    let c = parse_cryptopanic(&fx("cryptopanic.json")).unwrap();
    assert_eq!(c[0].url, "https://example-crypto.com/btc-etf-inflows");
    assert_eq!(c[0].symbols, ["BTC"]);
    assert_eq!(c[1].url, "https://cryptopanic.com/news/2/sol-eth-rally/");
    assert_eq!(c[1].symbols, ["SOL", "ETH"]);

    let f = parse_finnhub("crypto", &fx("finnhub.json")).unwrap();
    assert_eq!(
        (f[0].market.as_str(), f[0].symbols.clone()),
        (MARKET_CRYPTO, vec!["ETH".to_string(), "BTC".into()])
    );
    assert_eq!(f[1].published_at.timestamp(), 1766621400);
    assert_eq!(
        parse_finnhub("general", &fx("finnhub.json")).unwrap()[0].market,
        MARKET_GLOBAL
    );
}

#[test]
fn symbol_normalisation() {
    for (i, o) in [
        ("BBCA.JK", "BBCA"),
        ("btcusdt", "BTC"),
        ("BTC_USDT", "BTC"),
        ("ETH/USDT", "ETH"),
        ("SOLFDUSD", "SOL"),
    ] {
        assert_eq!(normalize_symbol(i), o);
    }
}

#[test]
fn default_sources_respect_opt_in_and_keys() {
    let names = |i: &NewsInputs| {
        default_sources(i)
            .iter()
            .map(|s| s.name())
            .collect::<Vec<_>>()
    };
    let base = names(&NewsInputs::default());
    assert_eq!(
        base,
        [
            "kontan",
            "cnbc-indonesia",
            "coindesk",
            "cointelegraph",
            "gdelt"
        ]
    );
    let all = names(&NewsInputs {
        sources: vec!["bisnis".into(), "finnhub".into()],
        finnhub_key: Some("k".into()),
        ..Default::default()
    });
    assert_eq!(all, ["bisnis", "finnhub", "finnhub"]);
    assert!(
        names(&NewsInputs {
            cryptopanic_token: Some("t".into()),
            ..Default::default()
        })
        .contains(&"cryptopanic")
    );
}

#[tokio::test]
async fn failing_source_is_skipped_and_items_are_tagged() {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/good"))
        .respond_with(ResponseTemplate::new(200).set_body_string(fx("cointelegraph.xml")))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/bad"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/mixed"))
        .respond_with(ResponseTemplate::new(200).set_body_string(fx("kontan.xml")))
        .mount(&srv)
        .await;
    Mock::given(method("GET"))
        .and(path("/mixed-bad"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&srv)
        .await;
    let u = |p: &str| format!("{}{p}", srv.uri());
    let sources: Vec<Box<dyn NewsSource>> = vec![
        Box::new(RssSource::new("bad", MARKET_CRYPTO, "en", vec![u("/bad")])),
        Box::new(RssSource::new(
            "good",
            MARKET_CRYPTO,
            "en",
            vec![u("/good")],
        )),
        // one dead feed of a publisher must not hide the working one
        Box::new(RssSource::new(
            "mixed",
            MARKET_IDX,
            "id",
            vec![u("/mixed-bad"), u("/mixed")],
        )),
    ];
    let http = kawanan_app::net::http_client(None).unwrap();
    let (items, failed) = fetch_all(&sources, &http, &["BTCUSDT".into()]).await;
    assert_eq!(failed.len(), 1);
    assert!(failed[0].starts_with("bad:"));
    assert_eq!(items.iter().filter(|i| i.source == "good").count(), 5);
    assert_eq!(items.iter().filter(|i| i.source == "mixed").count(), 5);
}

#[tokio::test]
async fn all_feeds_dead_is_an_error_and_gdelt_throttle_is_empty() {
    let srv = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/g"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&srv)
        .await;
    let http = kawanan_app::net::http_client(None).unwrap();
    let rss = RssSource::new("x", MARKET_IDX, "id", vec![format!("{}/nope", srv.uri())]);
    assert!(rss.fetch(&http).await.is_err());
    let mut g = GdeltSource::new();
    g.base_url = format!("{}/g", srv.uri());
    g.pause = std::time::Duration::ZERO;
    assert!(g.fetch(&http).await.unwrap().is_empty());
}

#[tokio::test]
async fn tagging_finds_idx_tickers_and_crypto_assets() {
    let srv = MockServer::start().await;
    let body = r#"<?xml version="1.0"?><rss version="2.0"><channel><title>t</title>
      <item><title>BBCA dan BBRI menguat, ada kabar baik</title><link>http://x/1</link><pubDate>Thu, 24 Dec 2026 22:40:36 +0700</pubDate></item>
      <item><title>Bitcoin and ADA climb as ETH lags</title><link>http://x/2</link><pubDate>Thu, 24 Dec 2026 22:40:36 +0700</pubDate></item>
      </channel></rss>"#;
    Mock::given(method("GET"))
        .and(path("/f"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&srv)
        .await;
    let u = format!("{}/f", srv.uri());
    let sources: Vec<Box<dyn NewsSource>> = vec![
        Box::new(RssSource::new("idx", MARKET_IDX, "id", vec![u.clone()])),
        Box::new(RssSource::new("cr", MARKET_CRYPTO, "en", vec![u])),
    ];
    let http = kawanan_app::net::http_client(None).unwrap();
    let (items, _) = fetch_all(
        &sources,
        &http,
        &["BTCUSDT".into(), "ETH_USDT".into(), "ADAUSDT".into()],
    )
    .await;
    let sym = |src: &str, n: usize| {
        items
            .iter()
            .filter(|i| i.source == src)
            .nth(n)
            .unwrap()
            .symbols
            .clone()
    };
    assert_eq!(sym("idx", 0), ["BBCA", "BBRI"]);
    assert!(
        sym("idx", 1).is_empty(),
        "crypto assets are not tagged on IDX news"
    );
    assert_eq!(sym("cr", 1), ["ADA", "BTC", "ETH"]);
    assert!(
        sym("cr", 0).is_empty(),
        "BBCA is not a crypto asset; lowercase 'ada' is not ADA"
    );
}

// ---- database (ignored unless DATABASE_URL is set) ----

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    for stmt in include_str!("schema_news.sql")
        .split(';')
        .filter(|s| !s.trim().is_empty())
    {
        sqlx::query(stmt).execute(&pool).await.unwrap();
    }
    pool
}

fn item(url: &str, title: &str, syms: &[&str], at: chrono::DateTime<Utc>) -> NewsItem {
    NewsItem {
        id: None,
        source: "t".into(),
        url: url.into(),
        title: title.into(),
        summary: None,
        lang: None,
        market: MARKET_IDX.into(),
        symbols: syms.iter().map(|s| s.to_string()).collect(),
        published_at: at,
    }
}

#[tokio::test]
#[ignore = "needs DATABASE_URL"]
async fn store_upserts_filters_and_search_is_point_in_time() {
    let pool = pool().await;
    let tag = uuid::Uuid::new_v4().simple().to_string();
    let t0 = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let u = |n: &str| format!("http://{tag}/{n}");
    let items = vec![
        item(&u("a"), &format!("{tag} early BBCA"), &["BBCA"], t0),
        item(
            &u("b"),
            &format!("{tag} late BBCA"),
            &["BBCA"],
            t0 + chrono::Duration::days(2),
        ),
        item(
            &u("c"),
            &format!("{tag} other"),
            &["TLKM"],
            t0 + chrono::Duration::days(1),
        ),
    ];
    upsert_news(&pool, &items).await.unwrap();
    // second upsert refreshes in place, no duplicates
    let mut again = items.clone();
    again[0].title = format!("{tag} early BBCA edited");
    upsert_news(&pool, &again).await.unwrap();

    let f = NewsFilter {
        symbol: Some("BBCA.JK".into()),
        q: Some(tag.clone()),
        ..Default::default()
    };
    let got = list_news(&pool, &f).await.unwrap();
    assert_eq!(got.len(), 2);
    assert!(got[0].published_at > got[1].published_at);
    assert!(got[1].title.ends_with("edited"));
    assert!(got[0].id.is_some());

    let cutoff = t0 + chrono::Duration::days(1);
    let hits = search_news(&pool, &tag, &["BBCA".into()], None, Some(cutoff), 10)
        .await
        .unwrap();
    assert!(
        hits.iter().all(|h| h.published_at <= cutoff),
        "future news leaked"
    );
    assert_eq!(hits.len(), 2); // a (early) and c (text match); b is after the cutoff
}
