//! Data-layer cases from `tests/test_data_and_research.py` (CSV/Parquet, Binance pagination) plus the
//! bar cache's tail-only fetch and completed-bars-only guarantees.
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use arrow_array::{ArrayRef, Float64Array, RecordBatch, TimestampMillisecondArray};
use arrow_schema::{DataType, Field, Schema, TimeUnit};
use chrono::{TimeZone, Utc};
use kawanan_app::config::{DataConfig, DataSource};
use kawanan_app::data::{
    BarCache, DataEnv, MemBarCache, binance, completed_only, interval_ms, load_bars_at, load_csv,
    yahoo,
};
use kawanan_core::annualization::Market;
use kawanan_core::bars::Bars;
use kawanan_core::synthetic::generate_bars;
use parquet::arrow::ArrowWriter;
use serde_json::{Value, json};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const DAY: i64 = 86_400_000;
const START: i64 = 1_600_000_000_000;

fn tmp() -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("kwn-data-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn q<'a>(
    symbol: &'a str,
    start: Option<&'a str>,
    end: Option<&'a str>,
    max_bars: usize,
    now_ms: i64,
) -> binance::KlineQuery<'a> {
    binance::KlineQuery {
        symbol,
        interval: "1d",
        start,
        end,
        max_bars,
        now_ms,
    }
}

fn kline(i: i64) -> Value {
    let t = START + i * DAY;
    json!([
        t,
        "1",
        "2",
        "0.5",
        (1 + i).to_string(),
        "10",
        t + DAY - 1,
        "0",
        0,
        "0",
        "0",
        "0"
    ])
}

/// Binance-like server: 1000-row pages over 1500 daily klines; records every `startTime`.
async fn klines_server(starts: Arc<parking_lot::Mutex<Vec<i64>>>) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/klines"))
        .respond_with(move |req: &Request| {
            let st: i64 = req
                .url
                .query_pairs()
                .find(|(k, _)| k == "startTime")
                .unwrap()
                .1
                .parse()
                .unwrap();
            starts.lock().push(st);
            let i0 = if st >= START { (st - START) / DAY } else { 0 };
            ResponseTemplate::new(200)
                .set_body_json((i0..(i0 + 1000).min(1500)).map(kline).collect::<Vec<_>>())
        })
        .mount(&server)
        .await;
    server
}

#[test]
fn synthetic_is_deterministic_and_valid() {
    let (a, b) = (
        generate_bars("X", 500, "1d", None),
        generate_bars("X", 500, "1d", None),
    );
    assert_eq!(a.close, b.close);
    for i in 0..a.len() {
        assert!(
            a.high[i] >= a.open[i].max(a.close[i]) - 1e-9
                && a.low[i] <= a.open[i].min(a.close[i]) + 1e-9
        );
    }
}

#[test]
fn csv_loader_handles_dates_and_missing_columns() {
    let dir = tmp();
    std::fs::write(
        dir.join("SPY.csv"),
        "Date,Close\n2024-01-03,101.0\n2024-01-02,100.0\n2024-01-04,102.0\n",
    )
    .unwrap();
    let bars = kawanan_app::data::read_ohlcv_file(&dir.join("SPY.csv"), "SPY", "1d").unwrap();
    assert_eq!(bars.close, [100.0, 101.0, 102.0]); // sorted
    assert_eq!(bars.open, bars.close); // missing OHLV columns fall back to close / 0 volume
    assert_eq!(bars.volume, [0.0; 3]);
    assert_eq!(load_csv("SPY", "1d", dir.to_str()).unwrap().len(), 3);
    assert!(
        load_csv("QQQ", "1d", dir.to_str())
            .unwrap_err()
            .to_string()
            .contains("No QQQ.csv")
    );
    assert!(
        load_csv("SPY", "1d", None)
            .unwrap_err()
            .to_string()
            .contains("data.path is required")
    );
}

#[test]
fn csv_numeric_epoch_seconds_and_adj_close() {
    let dir = tmp();
    let f = dir.join("x.csv");
    std::fs::write(
        &f,
        "Timestamp,Adj Close,Volume\n1700000000,10,5\n1700086400,11,6\n",
    )
    .unwrap();
    let bars = kawanan_app::data::read_ohlcv_file(&f, "X", "1d").unwrap();
    assert_eq!(bars.ts, [1_700_000_000_000, 1_700_086_400_000]);
    assert_eq!(bars.close, [10.0, 11.0]);
}

#[test]
fn parquet_with_timestamp_column_loads() {
    let dir = tmp();
    let schema = Arc::new(Schema::new(vec![
        Field::new(
            "date",
            DataType::Timestamp(TimeUnit::Millisecond, None),
            false,
        ),
        Field::new("close", DataType::Float64, false),
        Field::new("volume", DataType::Float64, false),
    ]));
    let cols: Vec<ArrayRef> = vec![
        Arc::new(TimestampMillisecondArray::from(vec![
            1_704_153_600_000_i64,
            1_704_067_200_000,
        ])),
        Arc::new(Float64Array::from(vec![101.0, 100.0])),
        Arc::new(Float64Array::from(vec![7.0, 8.0])),
    ];
    let f = dir.join("SPY.parquet");
    let mut w =
        ArrowWriter::try_new(std::fs::File::create(&f).unwrap(), schema.clone(), None).unwrap();
    w.write(&RecordBatch::try_new(schema, cols).unwrap())
        .unwrap();
    w.close().unwrap();
    let bars = load_csv("SPY", "1d", dir.to_str()).unwrap(); // folder: .parquet wins
    assert_eq!(
        (bars.ts.clone(), bars.close.clone(), bars.volume.clone()),
        (
            vec![1_704_067_200_000, 1_704_153_600_000],
            vec![100.0, 101.0],
            vec![8.0, 7.0]
        )
    );
}

#[tokio::test]
async fn binance_pagination_and_parsing() {
    let starts = Arc::new(parking_lot::Mutex::new(vec![]));
    let server = klines_server(starts.clone()).await;
    let http = reqwest::Client::new();
    let bars = binance::load_binance(
        &http,
        &[&server.uri()],
        &q("BTC/USDT", Some("2020-09-13"), None, 200_000, i64::MAX),
    )
    .await
    .unwrap();
    assert_eq!((bars.len(), *bars.close.last().unwrap()), (1500, 1500.0));
    assert_eq!(starts.lock().len(), 2);
}

#[tokio::test]
async fn binance_falls_back_to_the_next_endpoint_and_drops_the_forming_candle() {
    let starts = Arc::new(parking_lot::Mutex::new(vec![]));
    let good = klines_server(starts).await;
    let bad = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(451))
        .mount(&bad)
        .await;
    let now = START + 10 * DAY + DAY / 2; // bar 10 is still forming
    let bars = binance::load_binance(
        &reqwest::Client::new(),
        &[&bad.uri(), &good.uri()],
        &q("BTCUSDT", Some("2020-09-13"), None, 200_000, now),
    )
    .await
    .unwrap();
    assert_eq!(bars.len(), 10);
    let down = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&down)
        .await;
    let err = binance::load_binance(
        &reqwest::Client::new(),
        &[&down.uri()],
        &q("BTCUSDT", None, None, 10, now),
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("Binance request failed for BTCUSDT")
    );
}

#[tokio::test]
async fn cache_fetches_only_the_missing_tail_and_stores_completed_bars() {
    let starts = Arc::new(parking_lot::Mutex::new(vec![]));
    let server = klines_server(starts.clone()).await;
    let mut env = DataEnv::new(reqwest::Client::new());
    env.binance_bases = vec![server.uri()];
    let cfg = DataConfig {
        source: DataSource::Binance,
        symbols: vec!["BTCUSDT".into()],
        start: Some("2020-09-13".into()),
        ..Default::default()
    };
    let cache = MemBarCache::default();
    let at = |days: f64| {
        Utc.timestamp_millis_opt(START + (days * DAY as f64) as i64)
            .unwrap()
    };

    let first = load_bars_at(&env, &cfg, "BTCUSDT", &cache, None, at(1000.5))
        .await
        .unwrap();
    assert_eq!(first.len(), 1000);
    starts.lock().clear();
    let second = load_bars_at(&env, &cfg, "BTCUSDT", &cache, None, at(1100.5))
        .await
        .unwrap();
    assert_eq!(second.len(), 1100);
    assert_eq!(starts.lock().as_slice(), [START + 999 * DAY]); // only the tail (last cached bar onward)
    let stored = cache
        .load("binance", "BTCUSDT", "1d", None, None)
        .await
        .unwrap();
    assert_eq!(stored.len(), 1100);
    assert!(
        stored
            .iter()
            .all(|r| r.ts + DAY + 60_000 <= START + (1100.5 * DAY as f64) as i64)
    );
}

#[tokio::test]
async fn cache_serves_a_fully_covered_end_date_without_network() {
    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(move |_: &Request| {
            h.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json((0..30).map(kline).collect::<Vec<_>>())
        })
        .mount(&server)
        .await;
    let mut env = DataEnv::new(reqwest::Client::new());
    env.binance_bases = vec![server.uri()];
    let cfg = DataConfig {
        source: DataSource::Binance,
        symbols: vec!["BTCUSDT".into()],
        start: Some("2020-09-13".into()),
        end: Some("2020-10-12".into()),
        ..Default::default()
    };
    let cache = MemBarCache::default();
    let now = Utc.timestamp_millis_opt(START + 400 * DAY).unwrap();
    let a = load_bars_at(&env, &cfg, "BTCUSDT", &cache, None, now)
        .await
        .unwrap();
    let b = load_bars_at(&env, &cfg, "BTCUSDT", &cache, None, now)
        .await
        .unwrap();
    assert_eq!(a.ts, b.ts);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

fn daily(interval: &str, ts: &[i64]) -> Bars {
    let c = vec![1.0; ts.len()];
    Bars {
        symbol: "X".into(),
        interval: interval.into(),
        ts: ts.to_vec(),
        open: c.clone(),
        high: c.clone(),
        low: c.clone(),
        close: c,
        volume: vec![0.0; ts.len()],
        source: "t".into(),
    }
}

#[test]
fn completed_only_filters_by_market() {
    // crypto: a bar counts once its UTC close + 1 minute has passed
    let now = Utc.with_ymd_and_hms(2026, 3, 10, 0, 0, 30).unwrap();
    let midnight = |d: u32| {
        Utc.with_ymd_and_hms(2026, 3, d, 0, 0, 0)
            .unwrap()
            .timestamp_millis()
    };
    let b = completed_only(
        daily("1d", &[midnight(8), midnight(9)]),
        Market::Crypto,
        now,
    )
    .unwrap();
    assert_eq!(b.ts, [midnight(8)]);
    let later = Utc.with_ymd_and_hms(2026, 3, 10, 0, 1, 0).unwrap();
    assert_eq!(
        completed_only(
            daily("1d", &[midnight(8), midnight(9)]),
            Market::Crypto,
            later
        )
        .unwrap()
        .len(),
        2
    );
    // IDX: a session is complete only after 16:15 WIB (09:15 UTC)
    let wib = |d: u32| {
        Utc.with_ymd_and_hms(2026, 3, d, 2, 0, 0)
            .unwrap()
            .timestamp_millis()
    }; // 09:00 WIB
    let during = Utc.with_ymd_and_hms(2026, 3, 10, 6, 0, 0).unwrap(); // Tue 13:00 WIB
    assert_eq!(
        completed_only(daily("1d", &[wib(9), wib(10)]), Market::Idx, during)
            .unwrap()
            .ts,
        [wib(9)]
    );
    let after = Utc.with_ymd_and_hms(2026, 3, 10, 9, 30, 0).unwrap();
    assert_eq!(
        completed_only(daily("1d", &[wib(9), wib(10)]), Market::Idx, after)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn interval_parsing() {
    assert_eq!(interval_ms("15m").unwrap(), 900_000);
    assert_eq!(interval_ms("1d").unwrap(), DAY);
    assert_eq!(interval_ms("1wk").unwrap(), 7 * DAY);
    assert!(interval_ms("fast").is_err());
}

#[test]
fn yahoo_chart_is_adjusted_and_null_rows_dropped() {
    let body = json!({"chart": {"error": null, "result": [{
    "timestamp": [1_700_000_000, 1_700_086_400, 1_700_172_800],
    "indicators": {
        "quote": [{"open": [10.0, 20.0, null], "high": [12.0, 22.0, null], "low": [9.0, 19.0, null], "close": [11.0, 21.0, null], "volume": [5, 6, null]}],
        "adjclose": [{"adjclose": [5.5, 21.0, null]}]
    }}]}});
    let bars = yahoo::parse_chart(&body, "BBCA.JK", "1d").unwrap();
    assert_eq!(bars.close, [5.5, 21.0]);
    assert_eq!(bars.open, [5.0, 20.0]); // x (5.5 / 11)
    let err = yahoo::parse_chart(
        &json!({"chart": {"result": null, "error": {"description": "No data found"}}}),
        "X.JK",
        "1d",
    )
    .unwrap_err();
    assert!(err.to_string().contains("No data found"));
}

#[tokio::test]
async fn ajaib_rejects_unsupported_intervals_before_any_request() {
    let err = binance::load_ajaib(
        &reqwest::Client::new(),
        "http://127.0.0.1:9",
        None,
        &binance::KlineQuery {
            interval: "5m",
            ..q("BTC_USDT", None, None, 10, 0)
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "ajaib supports intervals 1m,15m,1h,4h,1d,1w"
    );
}
