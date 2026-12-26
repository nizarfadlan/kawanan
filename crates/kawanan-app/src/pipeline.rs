//! The orchestrator: research -> swarm ideas -> validate -> backtest -> gate -> evolve -> store -> report
//! (port of `pipeline.py`). Progress is published as [`HuntEvent`]s on a broadcast channel.
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use chrono::Utc;
use futures::StreamExt;
use kawanan_core::backtest::gate::{intersect_sorted, raw_score};
use kawanan_core::backtest::pairs::evaluate_pair_strategy;
use kawanan_core::backtest::portfolio::{
    ConstructArgs, PortfolioEvaluation, PortfolioPlan, construct_portfolio, evaluate_portfolio,
    validate_portfolio_development,
};
use kawanan_core::backtest::{Evaluation, apply_gate, distinct, evaluate_many};
use kawanan_core::bars::Bars;
use kawanan_core::dsl::{Evaluator, Strategy};
use kawanan_core::research::analyst::analyze;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::agents::news::{NewsSearch, NewsSentimentAgent};
use crate::agents::swarm::{Swarm, SwarmEvent};
use crate::config::Settings;
use crate::data::{BarCache, DataEnv, load_bars};
use crate::events::{EventSender, GATE_STAGES, HuntEvent, UserEvent};
use crate::llm::base::LlmProvider;
use crate::repo::{Repo, RunSummary};
use crate::report::{ReportInput, write_reports};

/// Where a symbol's bars come from. The default is [`DataLoader`]; tests inject fixed bars.
#[async_trait]
pub trait BarLoader: Send + Sync {
    async fn load(&self, symbol: &str) -> Result<Bars>;
}

/// `data::load_bars` over the configured source, with a shared bar cache.
pub struct DataLoader {
    pub env: Arc<DataEnv>,
    pub settings: Settings,
    pub cache: Arc<dyn BarCache>,
}

#[async_trait]
impl BarLoader for DataLoader {
    async fn load(&self, symbol: &str) -> Result<Bars> {
        load_bars(
            &self.env,
            &self.settings.data,
            symbol,
            self.cache.as_ref(),
            None,
        )
        .await
    }
}

pub struct SymbolResult {
    pub symbol: String,
    pub brief: Value,
    pub evaluations: Vec<Evaluation>,
    pub agent_errors: Vec<String>,
    pub invalid: usize,
}

impl SymbolResult {
    /// Passing evaluations, best score first.
    pub fn winners(&self) -> Vec<&Evaluation> {
        let mut w: Vec<&Evaluation> = self.evaluations.iter().filter(|e| e.passed).collect();
        w.sort_by(|a, b| b.score.total_cmp(&a.score));
        w
    }
}

pub struct CycleResult {
    pub run_id: i64,
    pub status: String,
    pub symbols: Vec<SymbolResult>,
    pub seconds: f64,
    pub pair_evaluations: Vec<Evaluation>,
    pub portfolio_plan: Option<PortfolioPlan>,
    pub portfolio_evaluation: Option<PortfolioEvaluation>,
    pub report_md: Option<PathBuf>,
    pub report_json: Option<PathBuf>,
}

impl CycleResult {
    pub fn tested(&self) -> usize {
        self.symbols
            .iter()
            .map(|s| s.evaluations.len())
            .sum::<usize>()
            + self.pair_evaluations.len()
    }

    /// Every passing single and pair evaluation, best score first.
    pub fn winners(&self) -> Vec<&Evaluation> {
        let mut w: Vec<&Evaluation> = self
            .symbols
            .iter()
            .flat_map(|s| s.evaluations.iter())
            .chain(self.pair_evaluations.iter())
            .filter(|e| e.passed)
            .collect();
        w.sort_by(|a, b| b.score.total_cmp(&a.score));
        w
    }

    /// One best strategy per independent idea (near-duplicate variants folded together), best first.
    pub fn distinct_winners(&self) -> Vec<Evaluation> {
        distinct_of(self.winners().into_iter().cloned().collect())
    }
}

fn distinct_of(mut evals: Vec<Evaluation>) -> Vec<Evaluation> {
    let idx = distinct(&mut evals);
    let mut keep: Vec<Evaluation> = idx.into_iter().map(|i| evals[i].clone()).collect();
    keep.sort_by(|a, b| b.score.total_cmp(&a.score));
    keep
}

/// CPU-bound work: moves off the async worker when the runtime allows it (multi-thread), else runs inline.
fn blocking<R>(f: impl FnOnce() -> R) -> R {
    match tokio::runtime::Handle::try_current().map(|h| h.runtime_flavor()) {
        Ok(tokio::runtime::RuntimeFlavor::MultiThread) => tokio::task::block_in_place(f),
        _ => f(),
    }
}

fn eval_error(e: &Evaluation) -> bool {
    e.error.is_some()
}

/// Survivor counts: tested, then after each gate stage (`GATE_STAGES`).
fn funnel(evals: &[Evaluation]) -> [u32; 9] {
    let mut alive: Vec<&Evaluation> = evals
        .iter()
        .filter(|e| !eval_error(e) && !e.checks.is_empty())
        .collect();
    let mut counts = [alive.len() as u32; 9];
    for (i, key) in GATE_STAGES.iter().enumerate() {
        alive.retain(|e| e.checks.get(*key).copied().unwrap_or(false));
        counts[i + 1] = alive.len() as u32;
    }
    counts
}

pub struct Pipeline {
    pub settings: Settings,
    pub provider: Arc<dyn LlmProvider>,
    pub repo: Arc<dyn Repo>,
    pub user_id: Uuid,
    pub hunt_id: Option<Uuid>,
    pub loader: Arc<dyn BarLoader>,
    pub events: Option<EventSender>,
    /// Overrides `settings.runtime.reports_dir` (server runs write to `reports_dir/<user_id>`).
    pub reports_dir: Option<PathBuf>,
    /// `news.enabled` commentary needs a search backend (Postgres-backed on the server).
    pub news: Option<Arc<dyn NewsSearch>>,
}

impl Pipeline {
    pub fn new(
        settings: Settings,
        provider: Arc<dyn LlmProvider>,
        repo: Arc<dyn Repo>,
        user_id: Uuid,
        loader: Arc<dyn BarLoader>,
    ) -> Self {
        Pipeline {
            settings,
            provider,
            repo,
            user_id,
            hunt_id: None,
            loader,
            events: None,
            reports_dir: None,
            news: None,
        }
    }

    pub fn with_events(mut self, tx: EventSender, hunt_id: Option<Uuid>) -> Self {
        self.events = Some(tx);
        self.hunt_id = hunt_id;
        self
    }

    pub fn with_news(mut self, search: Arc<dyn NewsSearch>) -> Self {
        self.news = Some(search);
        self
    }

    pub fn emit(&self, event: HuntEvent) {
        if let Some(tx) = &self.events {
            // no subscribers is fine: a UI must never break the hunt
            let _ = tx.send(UserEvent {
                user_id: self.user_id,
                hunt_id: self.hunt_id,
                event,
            });
        }
    }

    fn emit_evals(&self, symbol: &str, evals: &[Evaluation]) {
        for e in evals {
            self.emit(HuntEvent::Evaluated {
                symbol: symbol.into(),
                strategy_id: e.strategy.id(),
                name: e.strategy.name().into(),
                passed: e.passed,
                sharpe_is: e.in_sample.as_ref().map_or(0.0, |s| s.sharpe),
                sharpe_oos: e.out_of_sample.as_ref().map_or(0.0, |s| s.sharpe),
                dsr: e.dsr,
                reason: e.reasons.first().cloned(),
            });
        }
    }

    /// Yesterday's winners are re-validated on fresh data every cycle (and demoted if they decay).
    async fn champions(&self, symbol: &str) -> Result<Vec<Strategy>> {
        let rows = self
            .repo
            .leaderboard(
                self.user_id,
                self.settings.swarm.evolve_top_k as i64,
                Some(symbol),
                true,
            )
            .await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                let mut spec = row.spec;
                spec["generation"] = json!(0);
                Strategy::from_value(&spec).ok() // old/invalid rows are skipped
            })
            .collect())
    }

    /// Research one symbol on development bars only (the final holdout is never visible here).
    pub async fn hunt_symbol(&self, symbol: &str, bars: Bars) -> Result<SymbolResult> {
        let cfg = &self.settings;
        let ppy = cfg.data.periods_per_year();
        let brief = analyze(&bars, ppy);
        let mut res = SymbolResult {
            symbol: symbol.into(),
            brief: brief.clone(),
            evaluations: vec![],
            agent_errors: vec![],
            invalid: 0,
        };
        self.emit(HuntEvent::Brief {
            symbol: symbol.into(),
            brief: brief.clone(),
        });
        if let (Some(price), Some(ts)) = (bars.close.last(), bars.ts.last()) {
            self.emit(HuntEvent::MarketTick {
                symbol: symbol.into(),
                price: *price,
                ts: *ts,
            });
        }

        let evaluator = Evaluator::new(&bars);
        let mut seen: HashSet<String> = HashSet::new();
        let swarm = Swarm::new(
            self.provider.clone(),
            cfg.swarm.clone(),
            cfg.backtest.clone(),
            symbol,
        )
        .on_event(self.swarm_hook());

        let champions: Vec<Strategy> = self.champions(symbol).await?;
        if !champions.is_empty() {
            seen.extend(champions.iter().map(Strategy::id));
            let evals = blocking(|| {
                evaluate_many(
                    &bars,
                    &champions,
                    &cfg.backtest,
                    ppy,
                    cfg.runtime.workers,
                    Some(&evaluator),
                )
            });
            res.evaluations.extend(evals);
            apply_gate(&mut res.evaluations, &cfg.gate, None);
            self.emit_evals(symbol, &res.evaluations);
            tracing::info!(
                symbol,
                champions = champions.len(),
                "re-validating champions from previous cycles on fresh data"
            );
        }

        let (mut leaders, mut failures): (Vec<Value>, Vec<Value>) = (vec![], vec![]);
        for generation in 1..=cfg.swarm.generations {
            let t0 = Instant::now();
            let reports = swarm
                .research(&brief, generation as i64, &leaders, &failures)
                .await;
            let mut fresh: Vec<Strategy> = vec![];
            for rep in &reports {
                if let Some(err) = &rep.error {
                    res.agent_errors.push(format!("{}: {err}", rep.agent));
                }
                res.invalid += rep.invalid.len();
                for s in &rep.valid {
                    if seen.insert(s.id()) {
                        fresh.push(s.clone());
                    }
                }
            }
            let t_llm = t0.elapsed();
            let t1 = Instant::now();
            let evals = blocking(|| {
                evaluate_many(
                    &bars,
                    &fresh,
                    &cfg.backtest,
                    ppy,
                    cfg.runtime.workers,
                    Some(&evaluator),
                )
            });
            let t_bt = t1.elapsed();
            let first_new = res.evaluations.len();
            res.evaluations.extend(evals);
            apply_gate(&mut res.evaluations, &cfg.gate, None);
            self.emit_evals(symbol, &res.evaluations[first_new..]);
            self.emit(HuntEvent::GateFunnel {
                symbol: symbol.into(),
                counts: funnel(&res.evaluations),
            });

            let mut ranked: Vec<&Evaluation> =
                res.evaluations.iter().filter(|e| !eval_error(e)).collect();
            ranked.sort_by(|a, b| raw_score(b).total_cmp(&raw_score(a)));
            leaders = ranked
                .iter()
                .take(cfg.swarm.evolve_top_k)
                .map(|e| e.selection_dict())
                .collect();
            let mut gen_fails: Vec<&Evaluation> = res.evaluations[first_new..]
                .iter()
                .filter(|e| !e.passed && !eval_error(e))
                .collect();
            gen_fails.sort_by(|a, b| raw_score(b).total_cmp(&raw_score(a)));
            failures = gen_fails
                .iter()
                .take(6)
                .map(|e| e.selection_dict())
                .collect();

            let errs = reports.iter().filter(|r| r.error.is_some()).count();
            tracing::info!(
                symbol,
                generation,
                ideas = reports.iter().map(|r| r.proposed).sum::<usize>(),
                agents = reports.len(),
                new = fresh.len(),
                invalid = reports.iter().map(|r| r.invalid.len()).sum::<usize>(),
                agent_errors = errs,
                research_s = t_llm.as_secs_f64(),
                backtest_ms = t_bt.as_millis() as u64,
                passing = res.evaluations.iter().filter(|e| e.passed).count(),
                "generation done"
            );
            if errs > 0 && fresh.is_empty() {
                for r in reports.iter().filter(|r| r.error.is_some()) {
                    tracing::warn!(symbol, agent = %r.agent, "{}", r.error.as_deref().unwrap_or_default().chars().take(200).collect::<String>());
                }
                if generation == 1 && errs == reports.len() {
                    break;
                }
            }
        }

        // final gate: Deflated Sharpe counts every independent idea tried on this symbol this cycle
        apply_gate(&mut res.evaluations, &cfg.gate, None);
        self.emit(HuntEvent::GateFunnel {
            symbol: symbol.into(),
            counts: funnel(&res.evaluations),
        });
        Ok(res)
    }

    /// Swarm progress as `AgentState` events.
    fn swarm_hook(&self) -> impl Fn(SwarmEvent) + Send + Sync + 'static {
        let (tx, user_id, hunt_id) = (self.events.clone(), self.user_id, self.hunt_id);
        move |event| {
            let Some(tx) = &tx else { return };
            let event = match event {
                SwarmEvent::AgentStart { symbol, agent, .. } => HuntEvent::AgentState {
                    symbol,
                    agent,
                    state: "running".into(),
                    ideas: 0,
                    latest: None,
                },
                SwarmEvent::AgentDone {
                    symbol,
                    agent,
                    report,
                    ..
                } => HuntEvent::AgentState {
                    symbol,
                    agent,
                    state: if report.error.is_some() {
                        "error"
                    } else {
                        "done"
                    }
                    .into(),
                    ideas: report.proposed as u32,
                    latest: report
                        .error
                        .clone()
                        .or_else(|| report.valid.first().map(|s| s.name.clone())),
                },
            };
            let _ = tx.send(UserEvent {
                user_id,
                hunt_id,
                event,
            });
        }
    }

    pub async fn run_cycle(&self) -> Result<CycleResult> {
        let run_id = self
            .repo
            .start_run(
                self.user_id,
                self.hunt_id,
                self.provider.name(),
                self.provider.model(),
                self.settings.data.source.as_str(),
                &self.settings.data.symbols,
            )
            .await?;
        self.emit(HuntEvent::RunStarted {
            run_id,
            symbols: self.settings.data.symbols.clone(),
        });
        let t0 = Instant::now();
        match self.cycle(run_id, t0).await {
            Ok(c) => Ok(c),
            Err(e) => {
                // a crashed cycle must not stay "running" forever
                let usage = serde_json::to_value(self.provider.usage()).unwrap_or(Value::Null);
                let _ = self
                    .repo
                    .finish_run(
                        self.user_id,
                        run_id,
                        &RunSummary {
                            tested: 0,
                            winners: 0,
                            status: "failed",
                            usage: &usage,
                            report_md: Some(&format!("run failed: {e:#}")),
                        },
                    )
                    .await;
                self.emit(HuntEvent::RunFinished {
                    run_id,
                    status: "failed".into(),
                    tested: 0,
                    winners: 0,
                });
                Err(e)
            }
        }
    }

    async fn cycle(&self, run_id: i64, t0: Instant) -> Result<CycleResult> {
        let cfg = &self.settings;
        let ppy = cfg.data.periods_per_year();
        let mut status = "ok".to_string();
        tracing::info!(run_id, model = %self.provider.describe(), agents = cfg.swarm.agents.len(), generations = cfg.swarm.generations, source = cfg.data.source.as_str(), interval = %cfg.data.interval, "run started");

        let mut required: Vec<String> = vec![];
        for s in cfg.data.symbols.iter().cloned().chain(
            cfg.portfolio
                .pairs
                .iter()
                .flat_map(|p| [p.symbol_a.clone(), p.symbol_b.clone()]),
        ) {
            if !required.contains(&s) {
                required.push(s);
            }
        }
        let loaded: Vec<(String, Result<Bars>)> = futures::stream::iter(required.iter().cloned())
            .map(|symbol| async move {
                let bars = self.loader.load(&symbol).await;
                (symbol, bars)
            })
            .buffer_unordered(cfg.runtime.parallel_symbols.max(1))
            .collect()
            .await;
        let mut bars_by_symbol: HashMap<String, Bars> = HashMap::new();
        for (symbol, bars) in loaded {
            match bars {
                Ok(b) => {
                    bars_by_symbol.insert(symbol, b);
                }
                Err(e) => {
                    status = "partial".into();
                    tracing::error!(%symbol, "data load failed: {e:#}");
                }
            }
        }

        let consumed = self.repo.consumed_holdout_end(self.user_id).await?;
        let mut common: Option<Vec<i64>> = None;
        for b in bars_by_symbol.values() {
            common = Some(match common {
                None => b.ts.clone(),
                Some(c) => intersect_sorted(&c, &b.ts),
            });
        }
        let common = common.unwrap_or_default();
        let mut forward: &[i64] = &[];
        let (mut development_end, mut holdout_start, mut holdout_end): (
            Option<i64>,
            Option<i64>,
            Option<i64>,
        ) = (None, None, None);
        if common.len() < 2 {
            status = "partial".into();
        } else if let Some(consumed) = consumed {
            let from = common.partition_point(|t| *t <= consumed);
            forward = &common[from..];
            if forward.len() >= 60 {
                development_end = Some(forward[0]);
                holdout_start = Some(forward[0]);
                holdout_end = Some(common[common.len() - 1] + 1);
            } else {
                development_end = Some(
                    forward
                        .first()
                        .copied()
                        .unwrap_or(common[common.len() - 1] + 1),
                );
            }
        } else {
            let cut = (common.len() as f64 * (1.0 - cfg.backtest.final_holdout_fraction)) as usize;
            if cut == 0 || cut >= common.len() {
                status = "partial".into();
            } else {
                development_end = Some(common[cut]);
                holdout_start = Some(common[cut]);
                holdout_end = Some(common[common.len() - 1] + 1);
                forward = &common[cut..];
            }
        }

        let development_bars: HashMap<String, Bars> = match development_end {
            Some(end) => bars_by_symbol
                .iter()
                .map(|(s, b)| {
                    (
                        s.clone(),
                        b.slice(0, Some(b.ts.partition_point(|t| *t < end))),
                    )
                })
                .collect(),
            None => HashMap::new(),
        };

        let mut results: Vec<SymbolResult> = vec![];
        let mut pair_evaluations: Vec<Evaluation> = vec![];
        let mut portfolio_plan: Option<PortfolioPlan> = None;
        let mut portfolio_evaluation: Option<PortfolioEvaluation> = None;
        let mut news_reports: Vec<Value> = vec![];

        if let Some(dev_end) = development_end {
            let dev = &development_bars;
            let done = futures::future::join_all(
                cfg.data
                    .symbols
                    .iter()
                    .filter(|s| dev.contains_key(*s))
                    .map(|symbol| async move {
                        (
                            symbol.clone(),
                            self.hunt_symbol(symbol, dev[symbol].clone()).await,
                        )
                    }),
            )
            .await;
            for (symbol, r) in done {
                match r {
                    Ok(r) => results.push(r),
                    Err(e) => {
                        status = "partial".into();
                        tracing::error!(%symbol, "symbol failed: {e:#}");
                    }
                }
            }

            let mut groups: Vec<(String, Vec<Evaluation>)> = vec![];
            for pair in &cfg.portfolio.pairs {
                if !development_bars.contains_key(&pair.symbol_a)
                    || !development_bars.contains_key(&pair.symbol_b)
                {
                    continue;
                }
                let e = blocking(|| {
                    evaluate_pair_strategy(&development_bars, pair, &cfg.backtest, ppy)
                });
                match groups.iter_mut().find(|(s, _)| *s == e.symbol) {
                    Some((_, g)) => g.push(e),
                    None => groups.push((e.symbol.clone(), vec![e])),
                }
            }
            for (_, g) in groups.iter_mut() {
                apply_gate(g, &cfg.gate, None);
            }
            pair_evaluations = groups.into_iter().flat_map(|(_, g)| g).collect();

            if cfg.data.interval == "1d" {
                let mut args = ConstructArgs::new(dev_end);
                args.run_id = Some(run_id);
                args.source = cfg.data.source.as_str().into();
                args.interval = cfg.data.interval.clone();
                args.holdout_start = holdout_start;
                args.holdout_end = holdout_end;
                // candidates are borrowed mutably as one slice, then handed back to their owners
                let mut flat: Vec<Evaluation> = vec![];
                let lens: Vec<usize> = results
                    .iter_mut()
                    .map(|r| {
                        let n = r.evaluations.len();
                        flat.append(&mut r.evaluations);
                        n
                    })
                    .collect();
                flat.append(&mut pair_evaluations);
                let plan = construct_portfolio(&mut flat, &cfg.portfolio, args);
                let mut it = flat.into_iter();
                for (r, n) in results.iter_mut().zip(lens) {
                    r.evaluations = it.by_ref().take(n).collect();
                }
                pair_evaluations = it.collect();
                let mut plan = plan.map_err(|e| anyhow!("{}", e.typed()))?;

                plan.validation["development"] = blocking(|| {
                    validate_portfolio_development(
                        &plan,
                        &development_bars,
                        &cfg.backtest,
                        &cfg.gate,
                        ppy,
                    )
                });
                let development_passed = plan.validation["development"]["passed"]
                    .as_bool()
                    .unwrap_or(false);
                if holdout_start.is_none() {
                    plan.validation["final_holdout"] = json!({"status": "insufficient_forward", "prior_end": consumed, "later_sessions": forward.len(), "consumed_end": null});
                    plan.eligible = false;
                    plan.reasons = vec![
                        "at least 60 completed sessions after the prior holdout are required"
                            .into(),
                    ];
                } else if !plan.is_cash() && !development_passed {
                    plan.validation["final_holdout"] = json!({"status": "not_evaluated", "reason": "portfolio development validation failed"});
                    plan.eligible = false;
                    plan.reasons = vec!["portfolio development validation failed".into()];
                } else {
                    let consumed_end = common[common.len() - 1];
                    match blocking(|| {
                        evaluate_portfolio(&plan, &bars_by_symbol, &cfg.backtest, ppy, false)
                    }) {
                        Ok(pe) => {
                            let m = &pe.metrics;
                            let total_return = match (pe.equity.first(), pe.equity.last()) {
                                (Some(a), Some(b)) if pe.equity.len() > 1 => b / a - 1.0,
                                _ => 0.0,
                            };
                            let observations = pe.returns.len();
                            let metrics_passed = observations >= 60
                                && m["sharpe"].as_f64().unwrap_or(0.0) >= cfg.gate.min_sharpe_oos
                                && m["max_drawdown"].as_f64().unwrap_or(1.0)
                                    <= cfg.gate.max_drawdown
                                && total_return > 0.0;
                            let later_sessions = if consumed.is_some() {
                                forward.len()
                            } else {
                                observations
                            };
                            plan.validation["final_holdout"] = json!({
                                "status": if metrics_passed { "passed" } else { "failed" },
                                "passed": metrics_passed,
                                "metrics_passed": metrics_passed,
                                "observations": observations,
                                "start": if observations > 0 { json!(pe.timestamps.first()) } else { Value::Null },
                                "end": if observations > 0 { json!(pe.timestamps.last()) } else { Value::Null },
                                "prior_end": consumed,
                                "later_sessions": later_sessions,
                                "consumed_end": consumed_end,
                                "sharpe": m.get("sharpe"),
                                "max_drawdown": m.get("max_drawdown"),
                                "total_return": total_return,
                            });
                            plan.eligible = metrics_passed && !plan.is_cash();
                            plan.reasons = if plan.eligible {
                                vec![]
                            } else if plan.is_cash() {
                                vec!["cash plan has no risk allocation".into()]
                            } else {
                                vec!["final portfolio holdout failed eligibility".into()]
                            };
                            plan.target_weights = pe.target_weights.clone();
                            portfolio_evaluation = Some(pe);
                        }
                        Err(e) => {
                            // the holdout is consumed even when the replay fails
                            plan.validation["final_holdout"] = json!({"status": "invalid", "error": e.msg, "prior_end": consumed, "consumed_end": consumed_end});
                            plan.eligible = false;
                            plan.reasons =
                                vec![format!("final portfolio replay failed: {}", e.typed())];
                            status = "partial".into();
                            tracing::error!("portfolio holdout replay failed: {}", e.typed());
                        }
                    }
                }
                portfolio_plan = Some(plan);
            }

            if cfg.news.enabled
                && let Some(plan) = &portfolio_plan
            {
                match &self.news {
                    Some(search) => news_reports = self.news_commentary(plan, search.clone()).await,
                    None => tracing::warn!(
                        "news.enabled but no news search backend is configured; skipping commentary"
                    ),
                }
            }

            if let Some(plan) = portfolio_plan.as_mut() {
                plan.validation["research_run_status"] = json!(status);
                if status != "ok" {
                    plan.eligible = false;
                    plan.reasons = vec![
                        "research run was partial; portfolio is not eligible for paper execution"
                            .into(),
                    ];
                }
            }
        }

        for e in results
            .iter()
            .flat_map(|r| r.evaluations.iter())
            .chain(pair_evaluations.iter())
        {
            if !eval_error(e) {
                self.repo
                    .upsert_strategy(self.user_id, run_id, &e.to_dict(), &e.equity_curve)
                    .await?;
            }
        }
        let plan_dict = match &portfolio_plan {
            Some(p) => {
                let d = p.to_dict().map_err(|e| anyhow!("{}", e.typed()))?;
                self.repo.save_portfolio(self.user_id, run_id, &d).await?;
                Some(d)
            }
            None => None,
        };

        let seconds = t0.elapsed().as_secs_f64();
        let mut cyc = CycleResult {
            run_id,
            status: status.clone(),
            symbols: results,
            seconds,
            pair_evaluations,
            portfolio_plan,
            portfolio_evaluation,
            report_md: None,
            report_json: None,
        };
        let winner_evals = cyc.distinct_winners();
        let winners: Vec<Value> = winner_evals
            .iter()
            .filter(|e| e.strategy.kind() == "single")
            .map(Evaluation::to_dict)
            .collect();
        let pair_winners: Vec<Value> = distinct_of(
            cyc.pair_evaluations
                .iter()
                .filter(|e| e.passed)
                .cloned()
                .collect(),
        )
        .iter()
        .map(Evaluation::to_dict)
        .collect();
        let portfolio = plan_dict.map(|plan| json!({"plan": plan, "evaluation": cyc.portfolio_evaluation.as_ref().map(PortfolioEvaluation::to_dict)}));
        let mut near: Vec<&Evaluation> = cyc
            .symbols
            .iter()
            .flat_map(|r| r.evaluations.iter())
            .chain(cyc.pair_evaluations.iter())
            .filter(|e| !e.passed && !eval_error(e))
            .collect();
        near.sort_by(|a, b| raw_score(b).total_cmp(&raw_score(a)));
        let near: Vec<Value> = near.iter().take(8).map(|e| e.to_dict()).collect();
        let header = json!({
            "provider": self.provider.name(), "model": self.provider.model(), "source": cfg.data.source.as_str(),
            "interval": cfg.data.interval, "fee_bps": cfg.backtest.fee_bps, "slippage_bps": cfg.backtest.slippage_bps,
            "oos_fraction": cfg.backtest.oos_fraction,
        });
        let briefs: Vec<Value> = cyc.symbols.iter().map(|r| r.brief.clone()).collect();
        let stats = json!({"tested": cyc.tested(), "seconds": seconds, "passed": cyc.winners().len(), "status": status});
        let dir = self
            .reports_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from(&cfg.runtime.reports_dir));
        let (md_path, json_path, md) = write_reports(
            &dir,
            &ReportInput {
                run_id,
                header: &header,
                briefs: &briefs,
                winners: &winners,
                near_misses: &near,
                stats: &stats,
                pair_winners: &pair_winners,
                portfolio: portfolio.as_ref(),
                news_reports: &news_reports,
            },
        )?;
        cyc.report_md = Some(md_path);
        cyc.report_json = Some(json_path);

        let (tested, n_winners) = (cyc.tested(), cyc.winners().len());
        for w in winner_evals
            .iter()
            .filter(|e| e.strategy.kind() == "single")
        {
            self.emit(HuntEvent::Winner {
                symbol: w.symbol.clone(),
                strategy_id: w.strategy.id(),
                name: w.strategy.name().into(),
                score: w.score,
            });
        }
        let usage = serde_json::to_value(self.provider.usage()).unwrap_or(Value::Null);
        self.repo
            .finish_run(
                self.user_id,
                run_id,
                &RunSummary {
                    tested: tested as i32,
                    winners: n_winners as i32,
                    status: &status,
                    usage: &usage,
                    report_md: Some(&md),
                },
            )
            .await?;
        self.emit(HuntEvent::RunFinished {
            run_id,
            status,
            tested: tested as u32,
            winners: n_winners as u32,
        });
        Ok(cyc)
    }

    /// News is commentary only: it never affects selection or eligibility.
    async fn news_commentary(
        &self,
        plan: &PortfolioPlan,
        search: Arc<dyn NewsSearch>,
    ) -> Vec<Value> {
        let cfg = &self.settings;
        let mut symbols: Vec<String> = plan
            .strategies
            .iter()
            .flat_map(|m| {
                if m.kind == "single" {
                    vec![m.symbol.clone()]
                } else {
                    m.symbol.split('/').map(str::to_string).collect()
                }
            })
            .collect();
        symbols.sort();
        symbols.dedup();
        if symbols.is_empty() {
            symbols = cfg.data.symbols.clone();
            symbols.sort();
        }
        let agent =
            NewsSentimentAgent::new(Some(self.provider.clone()), search).with_limits(&cfg.news);
        let as_of = Utc::now();
        let reports =
            futures::future::join_all(symbols.iter().map(|s| agent.analyze(s, as_of))).await;
        reports
            .into_iter()
            .filter_map(|r| serde_json::to_value(r).ok())
            .collect()
    }
}
