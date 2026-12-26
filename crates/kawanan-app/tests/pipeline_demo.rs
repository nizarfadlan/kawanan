//! End-to-end offline pipeline: `MemRepo` + offline provider + synthetic DEMO-A..D, plus the forward-holdout
//! consumption rules from `tests/test_llm_and_pipeline.py`.
use std::sync::Arc;

use async_trait::async_trait;
use kawanan_app::config::Settings;
use kawanan_app::data::{DataEnv, MemBarCache};
use kawanan_app::events::{HuntEvent, UserEvent};
use kawanan_app::llm::OfflineProvider;
use kawanan_app::pipeline::{BarLoader, CycleResult, DataLoader, Pipeline};
use kawanan_app::repo::{MemRepo, Repo};
use kawanan_core::bars::Bars;
use parking_lot::Mutex;
use serde_json::Value;
use uuid::Uuid;

fn tmp() -> std::path::PathBuf {
    std::env::temp_dir().join(format!("kwn-pipeline-{}", Uuid::new_v4()))
}

fn demo_settings(symbols: &[&str]) -> Settings {
    let mut s = Settings::default();
    s.llm.provider = "offline".into();
    s.swarm.seed = Some(7);
    s.swarm.generations = 2;
    s.data.symbols = symbols.iter().map(|s| s.to_string()).collect();
    s.runtime.reports_dir = tmp().to_string_lossy().into_owned();
    s
}

fn synthetic_pipeline(settings: Settings, repo: Arc<MemRepo>, user: Uuid) -> Pipeline {
    let loader = DataLoader {
        env: Arc::new(DataEnv::new(reqwest::Client::new())),
        settings: settings.clone(),
        cache: Arc::new(MemBarCache::default()),
    };
    Pipeline::new(
        settings.clone(),
        Arc::new(OfflineProvider::new(settings.swarm.seed)),
        repo,
        user,
        Arc::new(loader),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_demo_finds_the_planted_edge_and_the_gate_rejects_most() {
    let (repo, user) = (Arc::new(MemRepo::new()), Uuid::new_v4());
    let settings = demo_settings(&["DEMO-A", "DEMO-B", "DEMO-C", "DEMO-D"]);
    let (tx, mut rx) = tokio::sync::broadcast::channel::<UserEvent>(4096);
    let pipe = synthetic_pipeline(settings.clone(), repo.clone(), user).with_events(tx, None);
    let cyc = pipe.run_cycle().await.unwrap();

    assert_eq!(cyc.status, "ok");
    assert!(cyc.tested() > 100, "tested {}", cyc.tested());
    let winners = cyc.winners();
    assert!(!winners.is_empty(), "no strategy passed the gate");
    assert!(
        (winners.len() as f64) / (cyc.tested() as f64) < 0.2,
        "{} of {} passed",
        winners.len(),
        cyc.tested()
    );
    let shock_reversal = winners.iter().any(|w| {
        w.symbol == "DEMO-C"
            && w.strategy
                .as_single()
                .and_then(|s| s.entry_long.as_deref())
                .is_some_and(|r| r.contains("zscore(ret,") && r.contains('<'))
    });
    assert!(
        shock_reversal,
        "no DEMO-C winner uses the planted shock reversal: {:?}",
        winners
            .iter()
            .map(|w| (&w.symbol, w.strategy.spec()))
            .collect::<Vec<_>>()
    );

    // persisted + reported
    let (stored, stored_winners) = repo.counts(user).await.unwrap();
    assert_eq!(
        (stored as usize, stored_winners as usize),
        (cyc.tested(), winners.len())
    );
    let run = repo.get_run(user, cyc.run_id).await.unwrap().unwrap();
    assert_eq!(
        (run.status.as_str(), run.tested as usize),
        ("ok", cyc.tested())
    );
    assert!(run.report_md.unwrap().contains("# Strategy Hunt"));
    let payload: Value =
        serde_json::from_str(&std::fs::read_to_string(cyc.report_json.as_ref().unwrap()).unwrap())
            .unwrap();
    assert_eq!(payload["engine"], "kawanan");
    assert!(!payload["strategies"].as_array().unwrap().is_empty());
    let plan = cyc
        .portfolio_plan
        .as_ref()
        .expect("daily bars build a frozen portfolio");
    assert_eq!(
        repo.get_portfolio(user, &plan.id().unwrap())
            .await
            .unwrap()
            .unwrap()["id"],
        plan.id().unwrap()
    );
    assert_eq!(
        repo.consumed_holdout_end(user).await.unwrap(),
        plan.validation["final_holdout"]["consumed_end"].as_i64()
    );

    // events: run bracket, per-symbol briefs, a funnel that never grows, winners
    let mut events = vec![];
    while let Ok(e) = rx.try_recv() {
        assert_eq!(e.user_id, user);
        events.push(e.event);
    }
    assert!(
        matches!(events.first(), Some(HuntEvent::RunStarted { symbols, .. }) if symbols.len() == 4)
    );
    assert!(matches!(events.last(), Some(HuntEvent::RunFinished { status, .. }) if status == "ok"));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, HuntEvent::Brief { .. }))
            .count(),
        4
    );
    assert!(events.iter().any(|e| matches!(e, HuntEvent::Winner { .. })));
    for e in &events {
        if let HuntEvent::GateFunnel { counts, .. } = e {
            assert!(counts.windows(2).all(|w| w[0] >= w[1]), "{counts:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn second_cycle_revalidates_champions_and_gets_the_next_run_id() {
    let (repo, user) = (Arc::new(MemRepo::new()), Uuid::new_v4());
    let mut settings = demo_settings(&["DEMO-A", "DEMO-C"]);
    settings.runtime.workers = 1;
    let first = synthetic_pipeline(settings.clone(), repo.clone(), user)
        .run_cycle()
        .await
        .unwrap();
    let before = repo.counts(user).await.unwrap().0;
    let second = synthetic_pipeline(settings, repo.clone(), user)
        .run_cycle()
        .await
        .unwrap();
    assert_eq!(second.run_id, first.run_id + 1);
    // champions come back as generation-0 evaluations of already stored strategies
    assert!(
        second
            .symbols
            .iter()
            .any(|s| s.evaluations.iter().any(|e| e.strategy.generation() == 0))
    );
    let rows = repo.leaderboard(user, 50, None, false).await.unwrap();
    assert!(rows.iter().any(|r| r.times_validated >= 2));
    assert!(repo.counts(user).await.unwrap().0 >= before);
}

#[tokio::test(flavor = "multi_thread")]
async fn other_users_never_see_each_others_strategies() {
    let repo = Arc::new(MemRepo::new());
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    let mut settings = demo_settings(&["DEMO-C"]);
    settings.swarm.generations = 1;
    synthetic_pipeline(settings, repo.clone(), a)
        .run_cycle()
        .await
        .unwrap();
    assert!(repo.counts(a).await.unwrap().0 > 0);
    assert_eq!(repo.counts(b).await.unwrap(), (0, 0));
    assert_eq!(repo.consumed_holdout_end(b).await.unwrap(), None);
}

/// Fixed daily bars that the test swaps between cycles.
struct Fixed(Mutex<Bars>);

#[async_trait]
impl BarLoader for Fixed {
    async fn load(&self, _symbol: &str) -> anyhow::Result<Bars> {
        Ok(self.0.lock().clone())
    }
}

fn make_bars(count: usize) -> Bars {
    let ts: Vec<i64> = (0..count as i64).map(|i| i * 86_400_000).collect();
    let mut close = Vec::with_capacity(count);
    let mut price = 100.0;
    for i in 0..count {
        price *= 1.0 + 0.002 + 0.01 * (i as f64 * 0.31).sin();
        close.push(price);
    }
    Bars {
        symbol: "SPY".into(),
        interval: "1d".into(),
        ts,
        open: close.clone(),
        high: close.iter().map(|c| c * 1.01).collect(),
        low: close.iter().map(|c| c * 0.99).collect(),
        close,
        volume: vec![1.0; count],
        source: "synthetic".into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn forward_holdouts_are_consumed_once_and_need_sixty_new_sessions() {
    let (repo, user) = (Arc::new(MemRepo::new()), Uuid::new_v4());
    let mut settings = demo_settings(&["SPY"]);
    settings.swarm.generations = 1;
    settings.swarm.agents = vec!["momentum_hunter".into()];
    settings.swarm.strategies_per_agent = 2;
    let loader = Arc::new(Fixed(Mutex::new(make_bars(200))));
    let run = |count: usize| {
        *loader.0.lock() = make_bars(count);
        let pipe = Pipeline::new(
            settings.clone(),
            Arc::new(OfflineProvider::new(Some(7))),
            repo.clone(),
            user,
            loader.clone(),
        );
        async move { pipe.run_cycle().await.unwrap() }
    };
    let last_ts = |count: usize| (count as i64 - 1) * 86_400_000;
    let holdout =
        |c: &CycleResult| c.portfolio_plan.as_ref().unwrap().validation["final_holdout"].clone();

    let first = run(200).await;
    assert_eq!(holdout(&first)["consumed_end"], last_ts(200));
    assert_eq!(
        repo.consumed_holdout_end(user).await.unwrap(),
        Some(last_ts(200))
    );

    let same_dates = run(200).await;
    assert_eq!(holdout(&same_dates)["status"], "insufficient_forward");
    assert_eq!(holdout(&same_dates)["later_sessions"], 0);
    assert_eq!(
        repo.consumed_holdout_end(user).await.unwrap(),
        Some(last_ts(200))
    );
    assert!(!same_dates.portfolio_plan.as_ref().unwrap().eligible);

    let second = run(260).await; // exactly 60 later sessions: the holdout is replayed and consumed
    assert_eq!(holdout(&second)["observations"], 60);
    assert_eq!(holdout(&second)["prior_end"], last_ts(200));
    assert_eq!(
        repo.consumed_holdout_end(user).await.unwrap(),
        Some(last_ts(260))
    );

    let short = run(319).await;
    assert_eq!(
        holdout(&short),
        serde_json::json!({"status": "insufficient_forward", "prior_end": last_ts(260), "later_sessions": 59, "consumed_end": null})
    );
    assert_eq!(
        repo.consumed_holdout_end(user).await.unwrap(),
        Some(last_ts(260))
    );

    let full = run(320).await;
    assert_eq!(
        full.portfolio_plan.as_ref().unwrap().holdout_start,
        Some(260 * 86_400_000)
    );
    assert_eq!(holdout(&full)["observations"], 60);
    assert_eq!(
        repo.consumed_holdout_end(user).await.unwrap(),
        Some(last_ts(320))
    );
}
