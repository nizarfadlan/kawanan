//! Real-network checks against the Binance Spot testnet. Skipped unless `KWN_LIVE_NET=1`
//! (not `#[ignore]`: CI runs with `--include-ignored` and must stay offline).

use std::time::Duration;

use chrono::Utc;
use kawanan_app::exec::binance::BinanceBroker;
use kawanan_app::exec::*;
use rust_decimal::Decimal;

fn live() -> bool {
    let on = std::env::var("KWN_LIVE_NET").as_deref() == Ok("1");
    if !on {
        eprintln!("skipped: set KWN_LIVE_NET=1");
    }
    on
}

fn broker(key: &str, secret: &str) -> Box<dyn Broker> {
    let http = kawanan_app::net::http_client(std::env::var("KWN_PROXY").ok().as_deref()).unwrap();
    Box::new(BinanceBroker::new(http, Env::Testnet, key.into(), secret.into(), "USDT").unwrap())
}

#[tokio::test]
async fn binance_testnet_public_rules_and_quote() {
    if !live() {
        return;
    }
    let b = broker("x", "y");
    let r = b.rules("BTCUSDT").await.unwrap();
    assert!(r.qty_step > Decimal::ZERO && r.tradable && r.min_notional > Decimal::ZERO);
    let q = b.quote("BTCUSDT").await.unwrap();
    assert!(Decimal::ZERO < q.bid && q.bid <= q.ask && q.last > Decimal::ZERO);
}

#[tokio::test]
async fn binance_testnet_bad_key_is_rejected_not_uncertain() {
    if !live() {
        return;
    }
    let b = broker("x", "y");
    let req = OrderRequest {
        client_order_id: "kwn-livetest-0-00000000".into(),
        symbol: "BTCUSDT".into(),
        side: Side::Buy,
        qty: "0.001".parse().unwrap(),
        order_type: OrderType::Market,
        limit_price: None,
    };
    match b.submit(&req).await {
        Err(SubmitError::Rejected(msg)) => eprintln!("rejected: {msg}"),
        other => panic!("expected Rejected, got {other:?}"),
    }
    assert!(b.account().await.is_err());
}

async fn wait_filled(b: &dyn Broker, id: &str) -> BrokerOrder {
    for _ in 0..20 {
        if let Some(o) = b.order_by_client_id("BTCUSDT", id, None).await.unwrap()
            && o.status == OrderStatus::Filled
        {
            return o;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("order {id} not filled in 10s");
}

#[tokio::test]
async fn binance_testnet_roundtrip() {
    if !live() {
        return;
    }
    let (Ok(key), Ok(secret)) = (
        std::env::var("KWN_BINANCE_TESTNET_KEY"),
        std::env::var("KWN_BINANCE_TESTNET_SECRET"),
    ) else {
        eprintln!("skipped: no testnet keys");
        return;
    };
    let b = broker(&key, &secret);
    let rules = b.rules("BTCUSDT").await.unwrap();
    let quote = b.quote("BTCUSDT").await.unwrap();
    let raw = rules.min_notional * "1.5".parse::<Decimal>().unwrap() / quote.ask;
    let qty = (rules.round_qty(raw) + rules.qty_step).max(rules.qty_step);
    let id = format!("kwn-lt-{}", Utc::now().timestamp_millis());
    let req = |cid: String, side| OrderRequest {
        client_order_id: cid,
        symbol: "BTCUSDT".into(),
        side,
        qty,
        order_type: OrderType::Market,
        limit_price: None,
    };
    let sent = b.submit(&req(id.clone(), Side::Buy)).await.unwrap();
    let filled = wait_filled(b.as_ref(), &id).await;
    let fills = b.fills(&["BTCUSDT".into()], None).await.unwrap();
    assert!(fills.iter().any(|f| f.order_id == filled.id), "{fills:?}");
    eprintln!("buy {sent:?} -> {filled:?}");
    let sid = format!("{id}-s");
    // Commission is taken in the base asset, so sell what was actually received.
    let recv: Decimal = fills
        .iter()
        .filter(|f| f.order_id == filled.id)
        .map(|f| f.qty - f.fee_base)
        .sum();
    let mut sell = req(sid.clone(), Side::Sell);
    sell.qty = rules.round_qty(recv);
    b.submit(&sell).await.unwrap();
    let out = wait_filled(b.as_ref(), &sid).await;
    eprintln!("sell -> {out:?}");
}
