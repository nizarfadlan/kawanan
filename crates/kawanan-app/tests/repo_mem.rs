//! `MemRepo` cases from `tests/test_paper_store.py` that concern runs, strategies and portfolios.
use kawanan_app::repo::{MemRepo, Repo, RunSummary};
use serde_json::{Value, json};
use uuid::Uuid;

fn result(symbol: &str, id: &str, kind: &str, passed: bool, score: f64) -> Value {
    json!({"symbol": symbol, "id": id, "kind": kind, "name": id, "agent": "test", "generation": 1, "spec": {"kind": kind},
           "passed": passed, "score": score, "dsr": 0.9, "out_of_sample": {"sharpe": 1.5}})
}

#[tokio::test]
async fn leaderboard_excludes_pairs_and_counts_everything() {
    let (repo, user) = (MemRepo::new(), Uuid::new_v4());
    let run = repo
        .start_run(user, None, "offline", "m", "synthetic", &["SPY".into()])
        .await
        .unwrap();
    repo.upsert_strategy(
        user,
        run,
        &result("SPY", "old", "single", true, 2.0),
        &[1.0],
    )
    .await
    .unwrap();
    repo.upsert_strategy(
        user,
        run,
        &result("SPY/QQQ", "pair", "pair", true, 9.0),
        &[1.0],
    )
    .await
    .unwrap();
    repo.upsert_strategy(
        user,
        run,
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
    assert_eq!(
        repo.get_strategy(user, "SPY|old")
            .await
            .unwrap()
            .unwrap()
            .sharpe_oos,
        1.5
    );
    assert_eq!(repo.counts(user).await.unwrap(), (3, 2));
}

#[tokio::test]
async fn upsert_refreshes_in_place_and_rejects_bad_kind() {
    let (repo, user) = (MemRepo::new(), Uuid::new_v4());
    let run = repo
        .start_run(user, None, "offline", "m", "synthetic", &[])
        .await
        .unwrap();
    repo.upsert_strategy(user, run, &result("A", "x", "single", false, 0.1), &[1.0])
        .await
        .unwrap();
    repo.upsert_strategy(
        user,
        run,
        &result("A", "x", "single", true, 0.7),
        &[1.0, 2.0],
    )
    .await
    .unwrap();
    let row = repo.get_strategy(user, "A|x").await.unwrap().unwrap();
    assert_eq!((row.times_validated, row.passed, row.score), (2, true, 0.7));
    assert_eq!(row.equity, json!([1.0, 2.0]));
    assert_eq!(repo.counts(user).await.unwrap(), (1, 1));
    let mut bad = result("A", "y", "single", true, 1.0);
    bad["spec"]["kind"] = json!("pair");
    assert!(repo.upsert_strategy(user, run, &bad, &[]).await.is_err());
    assert_eq!(repo.counts(user).await.unwrap().0, 1);
}

#[tokio::test]
async fn portfolio_is_immutable_and_latest_needs_an_ok_run() {
    let (repo, user) = (MemRepo::new(), Uuid::new_v4());
    let ok_run = repo
        .start_run(
            user,
            None,
            "offline",
            "offline",
            "synthetic",
            &["SPY".into()],
        )
        .await
        .unwrap();
    repo.finish_run(
        user,
        ok_run,
        &RunSummary {
            tested: 0,
            winners: 0,
            status: "ok",
            usage: &json!({}),
            report_md: None,
        },
    )
    .await
    .unwrap();
    let partial_run = repo
        .start_run(
            user,
            None,
            "offline",
            "offline",
            "synthetic",
            &["QQQ".into()],
        )
        .await
        .unwrap();
    repo.finish_run(
        user,
        partial_run,
        &RunSummary {
            tested: 0,
            winners: 0,
            status: "partial",
            usage: &json!({}),
            report_md: None,
        },
    )
    .await
    .unwrap();
    let first = json!({"id": "frozen", "schema_version": 2, "targets": {"SPY": 0.1}});
    repo.save_portfolio(user, ok_run, &first).await.unwrap();
    repo.save_portfolio(user, ok_run, &first).await.unwrap();
    let err = repo
        .save_portfolio(
            user,
            ok_run,
            &json!({"id": "frozen", "schema_version": 2, "targets": {}}),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("frozen"));
    repo.save_portfolio(
        user,
        partial_run,
        &json!({"id": "new", "schema_version": 2}),
    )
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
        repo.latest_portfolio(user, Some(ok_run)).await.unwrap(),
        Some(first)
    );
    assert_eq!(
        repo.latest_portfolio(user, Some(partial_run))
            .await
            .unwrap(),
        None
    );
    assert_eq!(repo.latest_portfolio(user, Some(99)).await.unwrap(), None);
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
}

#[tokio::test]
async fn consumed_holdout_end_returns_max_persisted_integer() {
    let (repo, user) = (MemRepo::new(), Uuid::new_v4());
    let run = repo
        .start_run(user, None, "offline", "offline", "synthetic", &[])
        .await
        .unwrap();
    assert_eq!(repo.consumed_holdout_end(user).await.unwrap(), None);
    for (id, value) in [
        ("old", json!(10)),
        ("new", json!(25)),
        ("text", json!("40")),
        ("bool", json!(true)),
    ] {
        repo.save_portfolio(
            user,
            run,
            &json!({"id": id, "validation": {"final_holdout": {"consumed_end": value}}}),
        )
        .await
        .unwrap();
    }
    assert_eq!(repo.consumed_holdout_end(user).await.unwrap(), Some(25));
}

#[tokio::test]
async fn data_is_scoped_per_user_and_runs_filter_by_hunt() {
    let (repo, a, b) = (MemRepo::new(), Uuid::new_v4(), Uuid::new_v4());
    let hunt = Uuid::new_v4();
    let run = repo
        .start_run(a, Some(hunt), "offline", "m", "synthetic", &[])
        .await
        .unwrap();
    repo.start_run(a, None, "offline", "m", "synthetic", &[])
        .await
        .unwrap();
    repo.upsert_strategy(a, run, &result("A", "x", "single", true, 1.0), &[])
        .await
        .unwrap();
    repo.save_portfolio(
        a,
        run,
        &json!({"id": "p", "validation": {"final_holdout": {"consumed_end": 5}}}),
    )
    .await
    .unwrap();
    assert!(repo.runs(b, None, 10).await.unwrap().is_empty());
    assert!(repo.get_run(b, run).await.unwrap().is_none());
    assert!(repo.get_strategy(b, "A|x").await.unwrap().is_none());
    assert!(repo.get_portfolio(b, "p").await.unwrap().is_none());
    assert_eq!(repo.consumed_holdout_end(b).await.unwrap(), None);
    assert_eq!(repo.counts(b).await.unwrap(), (0, 0));
    let for_hunt = repo.runs(a, Some(hunt), 10).await.unwrap();
    assert_eq!(for_hunt.len(), 1);
    assert_eq!(repo.runs(a, None, 10).await.unwrap().len(), 2);
    assert!(
        repo.finish_run(
            b,
            run,
            &RunSummary {
                tested: 1,
                winners: 1,
                status: "ok",
                usage: &json!({}),
                report_md: None
            }
        )
        .await
        .is_err()
    );
}
