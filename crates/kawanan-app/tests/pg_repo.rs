//! Cases of `tests/test_paper_store.py` run against both the in-memory stores and Postgres, plus `db::*`.
//! Postgres tests are `#[ignore]` and need `DATABASE_URL` (`cargo test -- --include-ignored`).
use std::collections::BTreeMap;

use chrono::{NaiveDate, Utc};
use kawanan_app::data::{BarCache, MemBarCache};
use kawanan_app::db::{self, auth, brokers, hunts, secrets, users, watchlist};
use kawanan_app::exec::crypto::SecretBox;
use kawanan_app::exec::paper::{LedgerBalance, MemPaperLedger, PaperLedgerStore, PaperOrder};
use kawanan_app::exec::store::*;
use kawanan_app::exec::types::{OrderStatus, Side};
use kawanan_app::pg::{self, PgRepo};
use kawanan_app::repo::{MemRepo, Repo, RunSummary};
use kawanan_core::bars::Row;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use uuid::Uuid;

fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}

fn batch(acct: Uuid, id: &str, session: &str) -> Batch {
    Batch {
        id: id.into(),
        account_id: acct,
        portfolio_id: "frozen".into(),
        signal_session: session.parse().unwrap(),
        state: BatchState::Prepared,
        pre_positions: BTreeMap::from([("SPY".to_string(), d("1.5"))]),
        error: None,
    }
}

fn ni(id: &str, side: Side, qty: &str) -> NewIntent {
    NewIntent {
        client_order_id: id.into(),
        symbol: "SPY".into(),
        side,
        qty: d(qty),
    }
}

fn buy(id: &str) -> NewIntent {
    ni(id, Side::Buy, "10")
}

fn is_forbidden<T: std::fmt::Debug>(r: StoreResult<T>, needle: &str) {
    match r {
        Err(StoreError::Forbidden(m)) => assert!(m.contains(needle), "{m:?} lacks {needle:?}"),
        other => panic!("expected Forbidden({needle}), got {other:?}"),
    }
}

// ---- shared scenarios ------------------------------------------------------------------------

async fn claim_is_atomic_and_rolls_back(s: &(impl ExecStore + 'static), u: Uuid, a: Uuid) {
    let (b1, b2) = (
        batch(a, "basket-1", "2026-12-04"),
        batch(a, "basket-2", "2026-12-04"),
    );
    let (i1, i2) = ([buy("c-1")], [buy("c-2")]);
    let (r1, r2) = tokio::join!(s.claim_batch(u, &b1, &i1), s.claim_batch(u, &b2, &i2));
    let mut r = [r1.unwrap(), r2.unwrap()];
    r.sort();
    assert_eq!(r, [false, true]);
    assert_eq!(s.intents(u, a, None, false).await.unwrap().len(), 1);
    assert!(
        !s.claim_batch(u, &batch(a, "other", "2026-12-04"), &[buy("new")])
            .await
            .unwrap()
    );
    // A bad intent leaves nothing behind, and the session can still be claimed afterwards.
    is_forbidden(
        s.claim_batch(
            u,
            &batch(a, "b3", "2026-12-05"),
            &[buy("ok"), ni("bad", Side::Buy, "0")],
        )
        .await,
        "nonnegative",
    );
    assert!(s.get_batch(u, "b3").await.unwrap().is_none());
    assert!(
        s.claim_batch(u, &batch(a, "b3", "2026-12-05"), &[buy("ok")])
            .await
            .unwrap()
    );
    let b = s.get_batch(u, "b3").await.unwrap().unwrap();
    assert_eq!(
        (b.state, b.pre_positions["SPY"]),
        (BatchState::Prepared, d("1.5"))
    );
    assert_eq!(s.list_batches(u, a).await.unwrap().len(), 2);
    assert!(
        s.get_batch(Uuid::new_v4(), "b3").await.unwrap().is_none(),
        "other users see nothing"
    );
}

async fn intent_transitions_and_fills(s: &(impl ExecStore + 'static), u: Uuid, a: Uuid) {
    s.claim_batch(u, &batch(a, "basket", "2026-12-04"), &[buy("o")])
        .await
        .unwrap();
    is_forbidden(
        s.update_intent(
            u,
            "o",
            &IntentPatch {
                state: Some(IntentState::Filled),
                filled_qty: Some(d("10")),
                ..Default::default()
            },
        )
        .await,
        "transition",
    );
    s.update_intent(u, "o", &IntentPatch::state(IntentState::Submitting))
        .await
        .unwrap();
    s.update_intent(u, "o", &IntentPatch::state(IntentState::Unknown))
        .await
        .unwrap();
    let partial = IntentPatch {
        state: Some(IntentState::PartiallyFilled),
        filled_qty: Some(d("3")),
        filled_avg_price: Some(d("100.25")),
        broker_order_id: Some("broker-1".into()),
        ..Default::default()
    };
    s.update_intent(u, "o", &partial).await.unwrap();
    is_forbidden(
        s.update_intent(
            u,
            "o",
            &IntentPatch {
                filled_qty: Some(d("2")),
                ..Default::default()
            },
        )
        .await,
        "decrease",
    );
    is_forbidden(
        s.update_intent(
            u,
            "o",
            &IntentPatch {
                broker_order_id: Some("other".into()),
                ..Default::default()
            },
        )
        .await,
        "identity",
    );
    s.update_intent(u, "o", &IntentPatch::state(IntentState::CancelPending))
        .await
        .unwrap();
    s.update_intent(u, "o", &IntentPatch::state(IntentState::Canceled))
        .await
        .unwrap();
    let full = IntentPatch {
        state: Some(IntentState::Filled),
        filled_qty: Some(d("10")),
        filled_avg_price: Some(d("101")),
        ..Default::default()
    };
    s.update_intent(u, "o", &full).await.unwrap();
    assert!(s.intents(u, a, None, true).await.unwrap().is_empty());
    let row = s.intents(u, a, None, false).await.unwrap().remove(0);
    assert_eq!(
        (
            row.filled_qty,
            row.filled_avg_price,
            row.broker_order_id.as_deref()
        ),
        (d("10"), Some(d("101")), Some("broker-1"))
    );
    // A late price correction on a filled intent is allowed; anything else is not.
    s.update_intent(
        u,
        "o",
        &IntentPatch {
            filled_avg_price: Some(d("101.25")),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        s.intents(u, a, None, false).await.unwrap()[0].filled_avg_price,
        Some(d("101.25"))
    );
    is_forbidden(
        s.update_intent(u, "o", &IntentPatch::state(IntentState::Submitting))
            .await,
        "transition",
    );
    is_forbidden(
        s.update_intent(
            u,
            "o",
            &IntentPatch {
                error: Some(Some("rewrite".into())),
                ..Default::default()
            },
        )
        .await,
        "Terminal",
    );
    assert!(matches!(
        s.update_intent(u, "missing", &IntentPatch::default()).await,
        Err(StoreError::NotFound(_))
    ));
}

async fn followups_need_active_basket(s: &(impl ExecStore + 'static), u: Uuid, a: Uuid) {
    s.claim_batch(u, &batch(a, "basket", "2026-12-04"), &[buy("o")])
        .await
        .unwrap();
    let close = ni("close", Side::Sell, "4");
    is_forbidden(
        s.append_intents(u, "basket", std::slice::from_ref(&close))
            .await,
        "active",
    );
    s.update_batch(
        u,
        "basket",
        &BatchPatch {
            state: Some(BatchState::Executing),
            error: None,
        },
    )
    .await
    .unwrap();
    s.update_batch(
        u,
        "basket",
        &BatchPatch {
            state: Some(BatchState::Compensating),
            error: Some("boom".into()),
        },
    )
    .await
    .unwrap();
    s.append_intents(u, "basket", std::slice::from_ref(&close))
        .await
        .unwrap();
    s.update_intent(u, "close", &IntentPatch::state(IntentState::Submitting))
        .await
        .unwrap();
    s.append_intents(u, "basket", std::slice::from_ref(&close))
        .await
        .unwrap(); // idempotent repeat keeps state
    s.append_intents(u, "basket", &[]).await.unwrap();
    let rows = s.intents(u, a, Some("basket"), false).await.unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r.client_order_id.as_str())
            .collect::<Vec<_>>(),
        ["o", "close"]
    );
    assert_eq!(rows[1].state, IntentState::Submitting);
    // One bad row rolls back the whole append.
    is_forbidden(
        s.append_intents(u, "basket", &[buy("new"), ni("close", Side::Sell, "5")])
            .await,
        "different intent",
    );
    assert_eq!(s.intents(u, a, None, false).await.unwrap().len(), 2);
    assert_eq!(
        s.get_batch(u, "basket")
            .await
            .unwrap()
            .unwrap()
            .error
            .as_deref(),
        Some("boom")
    );
    s.update_batch(
        u,
        "basket",
        &BatchPatch {
            state: Some(BatchState::Failed),
            error: None,
        },
    )
    .await
    .unwrap();
    is_forbidden(
        s.update_batch(
            u,
            "basket",
            &BatchPatch {
                state: Some(BatchState::Executing),
                error: None,
            },
        )
        .await,
        "transition",
    );
}

async fn session_halt_and_fill_dedup(s: &(impl ExecStore + 'static), u: Uuid, a: Uuid) {
    let date: NaiveDate = "2026-12-04".parse().unwrap();
    let row = |baseline: &str, halted, reason: Option<&str>| SessionRow {
        account_id: a,
        session_date: date,
        baseline_equity: d(baseline),
        halted,
        reason: reason.map(Into::into),
    };
    s.save_session(u, &row("100000.00", false, None))
        .await
        .unwrap();
    s.save_session(u, &row("95000", true, Some("loss_limit")))
        .await
        .unwrap();
    s.save_session(u, &row("95000", false, None)).await.unwrap();
    s.save_session(u, &row("95000", true, Some("basket_failure")))
        .await
        .unwrap();
    let got = s.get_session(u, a, date).await.unwrap().unwrap();
    assert_eq!(
        (got.baseline_equity, got.halted, got.reason.as_deref()),
        (d("100000.00"), true, Some("loss_limit"))
    );
    is_forbidden(
        s.save_session(u, &row("0", false, None)).await,
        "nonnegative",
    );
    assert!(
        s.get_session(Uuid::new_v4(), a, date)
            .await
            .unwrap()
            .is_none()
    );

    let fill = FillRow {
        activity_id: "activity".into(),
        account_id: a,
        client_order_id: Some("o".into()),
        broker_order_id: Some("b".into()),
        symbol: "BTCUSDT".into(),
        side: Side::Buy,
        qty: d("3"),
        price: d("100.25"),
        fee_base: d("0.003"),
        occurred_at: "2026-12-04T14:30:01Z".parse().unwrap(),
    };
    assert!(s.record_fill(u, &fill).await.unwrap());
    assert!(!s.record_fill(u, &fill).await.unwrap());
    let early = FillRow {
        activity_id: "early".into(),
        occurred_at: "2026-12-04T14:00:00Z".parse().unwrap(),
        ..fill.clone()
    };
    assert!(s.record_fill(u, &early).await.unwrap());
    is_forbidden(
        s.record_fill(
            u,
            &FillRow {
                activity_id: "z".into(),
                qty: d("0"),
                ..fill.clone()
            },
        )
        .await,
        "required",
    );
    let fills = s.fills(u, a).await.unwrap();
    assert_eq!(
        fills
            .iter()
            .map(|f| f.activity_id.as_str())
            .collect::<Vec<_>>(),
        ["early", "activity"]
    );
    assert_eq!(
        (fills[1].price, fills[1].fee_base),
        (d("100.25"), d("0.003"))
    );
    assert!(s.fills(u, Uuid::new_v4()).await.unwrap().is_empty());
}

async fn exclusive_lock(s: &(impl ExecStore + 'static), u: Uuid, a: Uuid) {
    let g = s.try_lock(u, a).await.unwrap();
    assert!(g.is_some() && s.try_lock(u, a).await.unwrap().is_none());
    drop(g);
    // The Postgres lock is released when the server notices the closed connection.
    for _ in 0..50 {
        if s.try_lock(u, a).await.unwrap().is_some() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }
    panic!("lock was never released");
}

fn result(symbol: &str, id: &str, kind: &str, passed: bool, score: f64) -> Value {
    json!({"symbol": symbol, "id": id, "kind": kind, "name": id, "agent": "test", "generation": 1, "spec": {"kind": kind},
           "passed": passed, "score": score, "dsr": 0.9, "out_of_sample": {"sharpe": 1.5}})
}

async fn research_and_portfolios(repo: &impl Repo, user: Uuid) {
    let usage = json!({"tokens": 3});
    let ok = repo
        .start_run(user, None, "offline", "m", "synthetic", &["SPY".into()])
        .await
        .unwrap();
    repo.finish_run(
        user,
        ok,
        &RunSummary {
            tested: 5,
            winners: 1,
            status: "ok",
            usage: &usage,
            report_md: Some("# r"),
        },
    )
    .await
    .unwrap();
    let later = repo
        .start_run(user, None, "offline", "m", "synthetic", &["QQQ".into()])
        .await
        .unwrap();
    repo.finish_run(
        user,
        later,
        &RunSummary {
            tested: 0,
            winners: 0,
            status: "partial",
            usage: &usage,
            report_md: None,
        },
    )
    .await
    .unwrap();
    let rec = repo.get_run(user, ok).await.unwrap().unwrap();
    assert_eq!(
        (
            rec.status.as_str(),
            rec.tested,
            rec.report_md.as_deref(),
            rec.symbols.clone()
        ),
        ("ok", 5, Some("# r"), vec!["SPY".to_string()])
    );
    assert_eq!(
        repo.runs(user, None, 10)
            .await
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect::<Vec<_>>(),
        [later, ok]
    );
    assert!(repo.get_run(Uuid::new_v4(), ok).await.unwrap().is_none());
    assert!(
        repo.finish_run(
            Uuid::new_v4(),
            ok,
            &RunSummary {
                tested: 0,
                winners: 0,
                status: "x",
                usage: &usage,
                report_md: None
            }
        )
        .await
        .is_err()
    );

    repo.upsert_strategy(user, ok, &result("SPY", "old", "single", true, 2.0), &[1.0])
        .await
        .unwrap();
    repo.upsert_strategy(
        user,
        ok,
        &result("SPY/QQQ", "pair", "pair", true, 9.0),
        &[1.0],
    )
    .await
    .unwrap();
    repo.upsert_strategy(
        user,
        ok,
        &result("SPY", "dud", "single", false, 5.0),
        &[1.0],
    )
    .await
    .unwrap();
    let ids = |rows: Vec<kawanan_app::repo::StrategyRow>| {
        rows.into_iter().map(|r| r.id).collect::<Vec<_>>()
    };
    assert_eq!(
        ids(repo.leaderboard(user, 20, None, true).await.unwrap()),
        ["old"]
    );
    assert_eq!(
        ids(repo
            .leaderboard(user, 20, Some("SPY"), false)
            .await
            .unwrap()),
        ["dud", "old"]
    );
    assert_eq!(
        repo.get_strategy(user, "pair").await.unwrap().unwrap().kind,
        "pair"
    );
    assert_eq!(repo.counts(user).await.unwrap(), (3, 2));
    repo.upsert_strategy(
        user,
        ok,
        &result("SPY", "dud", "single", true, 0.7),
        &[1.0, 2.0],
    )
    .await
    .unwrap();
    let row = repo.get_strategy(user, "SPY|dud").await.unwrap().unwrap();
    assert_eq!(
        (row.times_validated, row.passed, row.equity.clone()),
        (2, true, json!([1.0, 2.0]))
    );
    let mut bad = result("A", "y", "single", true, 1.0);
    bad["spec"]["kind"] = json!("pair");
    assert!(repo.upsert_strategy(user, ok, &bad, &[]).await.is_err());
    assert_eq!(repo.counts(user).await.unwrap().0, 3);

    let first = json!({"id": "frozen", "schema_version": 2, "targets": {"SPY": 0.1}});
    repo.save_portfolio(user, ok, &first).await.unwrap();
    repo.save_portfolio(user, ok, &first).await.unwrap();
    let err = repo
        .save_portfolio(user, ok, &json!({"id": "frozen", "targets": {}}))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("frozen"), "{err}");
    repo.save_portfolio(user, later, &json!({"id": "new", "schema_version": 2}))
        .await
        .unwrap();
    assert_eq!(
        repo.get_portfolio(user, "frozen").await.unwrap(),
        Some(first.clone())
    );
    assert_eq!(
        repo.latest_portfolio(user, None).await.unwrap(),
        Some(first.clone())
    );
    assert_eq!(
        repo.latest_portfolio(user, Some(ok)).await.unwrap(),
        Some(first.clone())
    );
    assert_eq!(
        repo.latest_portfolio(user, Some(later)).await.unwrap(),
        None
    );
    assert_eq!(
        repo.latest_portfolio(user, Some(99_999_999)).await.unwrap(),
        None
    );
    assert_eq!(
        repo.portfolio_run_status(user, "frozen")
            .await
            .unwrap()
            .as_deref(),
        Some("ok")
    );
    assert_eq!(
        repo.portfolio_run_status(user, "new")
            .await
            .unwrap()
            .as_deref(),
        Some("partial")
    );
    assert_eq!(repo.list_portfolios(user, 10).await.unwrap().len(), 2);
    assert_eq!(
        repo.list_portfolios(user, 10).await.unwrap()[0]["id"],
        "new"
    );

    assert_eq!(repo.consumed_holdout_end(user).await.unwrap(), None);
    for (id, v) in [
        ("h-old", json!(10)),
        ("h-new", json!(25)),
        ("h-text", json!("40")),
        ("h-bool", json!(true)),
        ("h-float", json!(99.5)),
    ] {
        repo.save_portfolio(
            user,
            ok,
            &json!({"id": id, "validation": {"final_holdout": {"consumed_end": v}}}),
        )
        .await
        .unwrap();
    }
    assert_eq!(repo.consumed_holdout_end(user).await.unwrap(), Some(25));
}

async fn paper_ledger(l: &impl PaperLedgerStore, a: Uuid, cash: &str) {
    let cash_row = |q: &str| LedgerBalance {
        asset: "USDT".into(),
        qty: d(q),
        avg_price: None,
    };
    assert_eq!(l.balances(a).await.unwrap(), [cash_row(cash)]);
    let order = |coid: &str| PaperOrder {
        id: format!("p-{coid}"),
        client_order_id: coid.into(),
        symbol: "BTCUSDT".into(),
        side: Side::Buy,
        qty: d("0.5"),
        price: d("60000"),
        fee: d("30"),
        status: OrderStatus::Filled,
        ts: Utc::now(),
    };
    let after = [
        cash_row("69970"),
        LedgerBalance {
            asset: "BTCUSDT".into(),
            qty: d("0.5"),
            avg_price: Some(d("60000")),
        },
    ];
    l.settle(a, &order("c1"), &after).await.unwrap();
    assert!(
        l.settle(a, &order("c1"), &[cash_row("1")]).await.is_err(),
        "duplicate client order id"
    );
    let mut bal = l.balances(a).await.unwrap();
    bal.sort_by(|x, y| x.asset.cmp(&y.asset));
    assert_eq!(bal, [after[1].clone(), after[0].clone()]);
    let orders = l.orders(a).await.unwrap();
    assert_eq!(
        (orders.len(), orders[0].status, orders[0].price),
        (1, OrderStatus::Filled, d("60000"))
    );
}

async fn bar_cache(c: &impl BarCache) {
    let row = |ts: i64, close: f64| Row {
        ts,
        open: 1.0,
        high: 2.0,
        low: 0.5,
        close,
        volume: 10.0,
    };
    assert!(
        c.load("binance", "BTCUSDT", "1d", None, None)
            .await
            .unwrap()
            .is_empty()
    );
    c.upsert(
        "binance",
        "BTCUSDT",
        "1d",
        &[
            row(1_700_000_000_000, 1.5),
            row(1_700_086_400_000, 1.6),
            row(1_700_172_800_000, 1.7),
        ],
    )
    .await
    .unwrap();
    c.upsert(
        "binance",
        "BTCUSDT",
        "1d",
        &[
            row(1_700_172_800_000, 9.0),
            row(1_700_259_200_000, 1.8),
            row(1_700_259_200_000, 1.9),
        ],
    )
    .await
    .unwrap(); // overwrite + dup in input
    let all = c
        .load("binance", "BTCUSDT", "1d", None, None)
        .await
        .unwrap();
    assert_eq!(
        all.iter().map(|r| r.close).collect::<Vec<_>>(),
        [1.5, 1.6, 9.0, 1.9]
    );
    let mid = c
        .load(
            "binance",
            "BTCUSDT",
            "1d",
            Some(1_700_086_400_000),
            Some(1_700_172_800_000),
        )
        .await
        .unwrap();
    assert_eq!(
        mid.iter().map(|r| r.ts).collect::<Vec<_>>(),
        [1_700_086_400_000, 1_700_172_800_000]
    );
    assert!(
        c.load("yahoo", "BTCUSDT", "1d", None, None)
            .await
            .unwrap()
            .is_empty()
    );
}

// ---- in-memory ----------------------------------------------------------------------------------

#[tokio::test]
async fn mem_exec_store() {
    let mk = || (MemExecStore::new(), Uuid::new_v4(), Uuid::new_v4());
    let (s, u, a) = mk();
    claim_is_atomic_and_rolls_back(&s, u, a).await;
    let (s, u, a) = mk();
    intent_transitions_and_fills(&s, u, a).await;
    let (s, u, a) = mk();
    followups_need_active_basket(&s, u, a).await;
    let (s, u, a) = mk();
    session_halt_and_fill_dedup(&s, u, a).await;
    let (s, u, a) = mk();
    exclusive_lock(&s, u, a).await;
}

#[tokio::test]
async fn mem_repo_ledger_and_bars() {
    research_and_portfolios(&MemRepo::new(), Uuid::new_v4()).await;
    let a = Uuid::new_v4();
    paper_ledger(
        &MemPaperLedger::with_cash(a, "USDT", d("100000")),
        a,
        "100000",
    )
    .await;
    bar_cache(&MemBarCache::default()).await;
}

// ---- postgres -------------------------------------------------------------------------------------

fn sbox() -> SecretBox {
    SecretBox::from_base64("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=").unwrap()
}

async fn pool() -> sqlx::PgPool {
    let url = std::env::var("DATABASE_URL")
        .expect("DATABASE_URL is required for the ignored Postgres tests");
    let pool = db::connect(&url).await.unwrap();
    db::migrate(&pool).await.unwrap();
    db::migrate(&pool).await.unwrap(); // idempotent
    pool
}

async fn new_user(pool: &sqlx::PgPool) -> users::User {
    users::create(
        pool,
        &format!("{}@example.com", Uuid::new_v4()),
        &auth::hash_password("correct horse battery"),
        None,
        "user",
    )
    .await
    .unwrap()
}

/// A user, a simulator account holding `cash` USDT, and the repo.
async fn fixture(cash: &str) -> (PgRepo, Uuid, Uuid) {
    let pool = pool().await;
    let user = new_user(&pool).await;
    let acct = brokers::create(
        &pool,
        &sbox(),
        user.id,
        "paper",
        "paper",
        "t",
        "USDT",
        &json!({}),
        Some(d(cash)),
    )
    .await
    .unwrap();
    (PgRepo::new(pool), user.id, acct.id)
}

#[tokio::test]
#[ignore]
async fn pg_exec_store() {
    let (s, u, a) = fixture("1").await;
    claim_is_atomic_and_rolls_back(&s, u, a).await;
    let (s, u, a) = fixture("1").await;
    intent_transitions_and_fills(&s, u, a).await;
    let (s, u, a) = fixture("1").await;
    followups_need_active_basket(&s, u, a).await;
    let (s, u, a) = fixture("1").await;
    session_halt_and_fill_dedup(&s, u, a).await;
    let (s, u, a) = fixture("1").await;
    exclusive_lock(&s, u, a).await;
}

#[tokio::test]
#[ignore]
async fn pg_exec_rows_are_tenant_bound() {
    let (s, u, a) = fixture("1").await;
    let intruder = new_user(s.pool()).await.id;
    // Another tenant cannot write into this account (composite FK) nor see its rows.
    assert!(
        s.claim_batch(intruder, &batch(a, "x", "2026-12-04"), &[buy("c")])
            .await
            .is_err()
    );
    s.claim_batch(u, &batch(a, "b", "2026-12-04"), &[buy("c")])
        .await
        .unwrap();
    assert!(
        s.intents(intruder, a, None, false)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(s.list_batches(intruder, a).await.unwrap().is_empty());
}

#[tokio::test]
#[ignore]
async fn pg_repo_research_and_portfolios() {
    let pool = pool().await;
    let user = new_user(&pool).await.id;
    research_and_portfolios(&PgRepo::new(pool.clone()), user).await;
    // Another tenant cannot attach strategies to this user's run.
    let repo = PgRepo::new(pool.clone());
    let run = repo
        .start_run(user, None, "p", "m", "s", &[])
        .await
        .unwrap();
    let other = new_user(&pool).await.id;
    assert!(
        repo.upsert_strategy(other, run, &result("A", "x", "single", true, 1.0), &[])
            .await
            .is_err()
    );
    // Frozen portfolios cannot be edited behind the repo's back either.
    repo.save_portfolio(user, run, &json!({"id": "p1"}))
        .await
        .unwrap();
    assert!(
        sqlx::query("UPDATE portfolios SET payload = '{}' WHERE id = 'p1'")
            .execute(&pool)
            .await
            .is_err()
    );
}

#[tokio::test]
#[ignore]
async fn pg_ledger_and_bars() {
    let (s, _, a) = fixture("100000").await;
    paper_ledger(&s, a, "100000").await;
    // Bars are keyed by source, so use a unique one per run.
    let src = format!("it-{}", Uuid::new_v4());
    let row = |ts: i64, c: f64| Row {
        ts,
        open: 1.0,
        high: 2.0,
        low: 0.5,
        close: c,
        volume: 10.0,
    };
    s.upsert(&src, "X", "1d", &[row(1_700_000_000_000, 1.0)])
        .await
        .unwrap();
    assert_eq!(
        s.load(&src, "X", "1d", None, None).await.unwrap()[0].ts,
        1_700_000_000_000
    );
    // Run the shared case with the default source names, tolerating leftovers from earlier runs.
    sqlx::query("DELETE FROM bars WHERE source IN ('binance','yahoo') AND symbol = 'BTCUSDT'")
        .execute(s.pool())
        .await
        .unwrap();
    bar_cache(&s).await;
}

#[tokio::test]
#[ignore]
async fn pg_hunt_lock_is_exclusive() {
    let pool = pool().await;
    let id = Uuid::new_v4();
    let g = pg::try_hunt_lock(&pool, id).await.unwrap();
    assert!(g.is_some() && pg::try_hunt_lock(&pool, id).await.unwrap().is_none());
    assert!(
        pg::try_hunt_lock(&pool, Uuid::new_v4())
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
#[ignore]
async fn db_users_and_signup_rules() {
    let pool = pool().await;
    let hash = auth::hash_password("correct horse battery");
    assert!(
        auth::verify_password(&hash, "correct horse battery")
            && !auth::verify_password(&hash, "nope")
            && !auth::verify_password("garbage", "x")
    );
    let u = users::create(&pool, "  Mixed@Example.COM ", &hash, Some("Mixed"), "user")
        .await
        .unwrap();
    assert_eq!(u.email, "mixed@example.com");
    assert_eq!(
        users::find_by_email(&pool, "MIXED@example.com")
            .await
            .unwrap()
            .unwrap()
            .id,
        u.id
    );
    let dup = users::create(&pool, "mixed@example.com", &hash, None, "user")
        .await
        .unwrap_err();
    assert!(db::is_unique_violation(&dup));
    assert!(
        users::create(&pool, "x@example.com", &hash, None, "root")
            .await
            .is_err()
    );
    // register: users exist (created above), so a closed signup returns None and an open one makes a plain user.
    assert!(
        users::register(&pool, "closed@example.com", &hash, None, false)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        users::find_by_email(&pool, "closed@example.com")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        users::register(&pool, "open@example.com", &hash, None, true)
            .await
            .unwrap()
            .unwrap()
            .role,
        "user"
    );
    let upd = users::update(&pool, u.id, Some("admin"), Some(true))
        .await
        .unwrap()
        .unwrap();
    assert_eq!((upd.role.as_str(), upd.disabled), ("admin", true));
    assert!(
        users::update(&pool, u.id, Some("root"), None)
            .await
            .is_err()
    );
    users::set_password_hash(&pool, u.id, &auth::hash_password("another long one"))
        .await
        .unwrap();
    assert!(auth::verify_password(
        &users::find_by_id(&pool, u.id)
            .await
            .unwrap()
            .unwrap()
            .password_hash,
        "another long one"
    ));
}

#[tokio::test]
#[ignore]
async fn db_first_user_becomes_admin() {
    // Own database so the table is really empty.
    let url = std::env::var("DATABASE_URL").unwrap();
    let admin = db::connect(&url).await.unwrap();
    let name = format!("kwn_t_{}", Uuid::new_v4().simple());
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&admin)
        .await
        .unwrap();
    let url2 = format!("{}/{name}", url.rsplit_once('/').unwrap().0);
    let pool = db::connect(&url2).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (a, b) = tokio::join!(
        users::register(&pool, "a@example.com", "h", None, false),
        users::register(&pool, "b@example.com", "h", None, false)
    );
    let mut got: Vec<_> = [a.unwrap(), b.unwrap()]
        .into_iter()
        .map(|u| u.map(|u| u.role))
        .collect();
    got.sort();
    assert_eq!(
        got,
        [None, Some("admin".to_string())],
        "exactly one concurrent signup wins when signup is closed"
    );
    pool.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP DATABASE {name}")))
        .execute(&admin)
        .await
        .unwrap();
}

#[tokio::test]
#[ignore]
async fn db_sessions_and_api_tokens() {
    let pool = pool().await;
    let u = new_user(&pool).await;
    let tok = auth::create_session(&pool, u.id).await.unwrap();
    assert_eq!(
        auth::lookup_session(&pool, &tok).await.unwrap().unwrap().id,
        u.id
    );
    assert!(
        auth::lookup_session(&pool, "bogus")
            .await
            .unwrap()
            .is_none()
    );
    sqlx::query("UPDATE sessions SET expires_at = now() - interval '1 second' WHERE user_id = $1")
        .bind(u.id)
        .execute(&pool)
        .await
        .unwrap();
    assert!(
        auth::lookup_session(&pool, &tok).await.unwrap().is_none(),
        "expired"
    );
    let tok = auth::create_session(&pool, u.id).await.unwrap();
    auth::delete_session(&pool, &tok).await.unwrap();
    assert!(auth::lookup_session(&pool, &tok).await.unwrap().is_none());

    let (meta, plain) = auth::create_api_token(&pool, u.id, "ci").await.unwrap();
    assert!(plain.starts_with("kwn_"));
    assert!(
        auth::list_api_tokens(&pool, u.id).await.unwrap()[0]
            .last_used_at
            .is_none()
    );
    assert_eq!(
        auth::lookup_api_token(&pool, &plain)
            .await
            .unwrap()
            .unwrap()
            .id,
        u.id
    );
    assert!(
        auth::list_api_tokens(&pool, u.id).await.unwrap()[0]
            .last_used_at
            .is_some()
    );
    let other = new_user(&pool).await;
    assert!(
        !auth::revoke_api_token(&pool, other.id, meta.id)
            .await
            .unwrap(),
        "only the owner may revoke"
    );
    assert!(auth::revoke_api_token(&pool, u.id, meta.id).await.unwrap());
    assert!(
        auth::lookup_api_token(&pool, &plain)
            .await
            .unwrap()
            .is_none()
    );

    let (_, plain) = auth::create_api_token(&pool, u.id, "again").await.unwrap();
    let tok = auth::create_session(&pool, u.id).await.unwrap();
    users::update(&pool, u.id, None, Some(true)).await.unwrap();
    assert!(
        auth::lookup_api_token(&pool, &plain)
            .await
            .unwrap()
            .is_none(),
        "disabled users are locked out"
    );
    assert!(auth::lookup_session(&pool, &tok).await.unwrap().is_none());
}

#[tokio::test]
#[ignore]
async fn db_secrets_hunts_brokers_watchlist() {
    let pool = pool().await;
    let (u, v) = (new_user(&pool).await.id, new_user(&pool).await.id);
    let sb = sbox();

    secrets::put(&pool, &sb, u, "llm.GEMINI_API_KEY", "k1")
        .await
        .unwrap();
    secrets::put(&pool, &sb, u, "llm.GEMINI_API_KEY", "k2")
        .await
        .unwrap();
    assert_eq!(
        secrets::get(&pool, &sb, u, "llm.GEMINI_API_KEY")
            .await
            .unwrap()
            .as_deref(),
        Some("k2")
    );
    assert!(
        secrets::get(&pool, &sb, v, "llm.GEMINI_API_KEY")
            .await
            .unwrap()
            .is_none()
    );
    let raw: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM user_secrets WHERE user_id = $1")
        .bind(u)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!raw.windows(2).any(|w| w == b"k2"), "stored encrypted");
    let wrong = SecretBox::from_base64("AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=").unwrap();
    assert!(
        secrets::get(&pool, &wrong, u, "llm.GEMINI_API_KEY")
            .await
            .is_err()
    );
    assert!(secrets::put(&pool, &sb, u, "bad name!", "x").await.is_err());
    assert_eq!(secrets::list(&pool, u).await.unwrap().len(), 1);
    assert!(
        secrets::delete(&pool, u, "llm.GEMINI_API_KEY")
            .await
            .unwrap()
            && !secrets::delete(&pool, u, "llm.GEMINI_API_KEY")
                .await
                .unwrap()
    );

    let cfg = json!({"data": {"source": "binance"}});
    let h = hunts::create(&pool, u, "h", &cfg, Some(60), true)
        .await
        .unwrap();
    assert_eq!(h.config, cfg);
    assert!(
        hunts::get(&pool, v, h.id).await.unwrap().is_none()
            && hunts::list(&pool, v).await.unwrap().is_empty()
    );
    assert!(
        hunts::list_scheduled(&pool)
            .await
            .unwrap()
            .iter()
            .any(|x| x.id == h.id)
    );
    assert!(
        hunts::update(&pool, v, h.id, "x", &cfg, None, false)
            .await
            .unwrap()
            .is_none()
    );
    let h2 = hunts::update(&pool, u, h.id, "renamed", &cfg, None, false)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (h2.name.as_str(), h2.schedule_minutes, h2.enabled),
        ("renamed", None, false)
    );
    assert!(
        !hunts::list_scheduled(&pool)
            .await
            .unwrap()
            .iter()
            .any(|x| x.id == h.id)
    );
    assert!(
        hunts::create(&pool, u, "bad", &cfg, Some(0), false)
            .await
            .is_err()
    );
    assert!(
        !hunts::delete(&pool, v, h.id).await.unwrap()
            && hunts::delete(&pool, u, h.id).await.unwrap()
    );

    let creds = json!({"api_key": "k", "api_secret": "s"});
    let b = brokers::create(
        &pool,
        &sb,
        u,
        "binance",
        "testnet",
        "tn",
        "USDT",
        &creds,
        Some(d("500")),
    )
    .await
    .unwrap();
    assert!(!b.live_enabled);
    assert_eq!(
        brokers::credentials(&pool, &sb, u, b.id).await.unwrap(),
        Some(creds)
    );
    assert!(
        brokers::credentials(&pool, &sb, v, b.id)
            .await
            .unwrap()
            .is_none()
            && brokers::get(&pool, v, b.id).await.unwrap().is_none()
    );
    assert_eq!(
        PgRepo::new(pool.clone()).balances(b.id).await.unwrap()[0].qty,
        d("500")
    );
    assert!(
        brokers::create(
            &pool,
            &sb,
            u,
            "paper",
            "live",
            "x",
            "USDT",
            &json!({}),
            None
        )
        .await
        .is_err()
    );
    assert!(
        !brokers::set_live_enabled(&pool, v, b.id, true)
            .await
            .unwrap()
    );
    assert!(
        brokers::set_live_enabled(&pool, u, b.id, true)
            .await
            .unwrap()
    );
    assert!(
        brokers::get(&pool, u, b.id)
            .await
            .unwrap()
            .unwrap()
            .live_enabled
    );
    assert_eq!(brokers::list(&pool, u).await.unwrap().len(), 1);
    assert!(brokers::delete(&pool, u, b.id).await.unwrap());

    watchlist::add(&pool, u, "binance", "BTCUSDT")
        .await
        .unwrap();
    watchlist::add(&pool, u, "binance", "BTCUSDT")
        .await
        .unwrap();
    assert_eq!(watchlist::list(&pool, u).await.unwrap().len(), 1);
    assert!(watchlist::list(&pool, v).await.unwrap().is_empty());
    assert!(
        watchlist::remove(&pool, u, "binance", "BTCUSDT")
            .await
            .unwrap()
            && !watchlist::remove(&pool, u, "binance", "BTCUSDT")
                .await
                .unwrap()
    );
}
