//! Commands that need no database: demo, research, backtest, bench, providers, init.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Result, anyhow, bail};
use kawanan_app::config::Settings;
use kawanan_app::data::{DataEnv, MemBarCache};
use kawanan_app::llm::providers::SPECS;
use kawanan_app::llm::{LlmProvider, Meta, OfflineProvider};
use kawanan_app::pipeline::{DataLoader, Pipeline};
use kawanan_app::repo::MemRepo;
use kawanan_core::backtest::engine::{signals, sim_input, simulate};
use kawanan_core::backtest::evaluate::Evaluation;
use kawanan_core::backtest::metrics::Summary;
use kawanan_core::backtest::pairs::evaluate_pair_strategy;
use kawanan_core::backtest::{AnyStrategy, apply_gate, evaluate_many, parse_strategy};
use kawanan_core::dsl::{Evaluator, Strategy};
use kawanan_core::research::analyst::{analyze, brief_markdown};
use kawanan_core::synthetic::{DEFAULT_START_MS, generate, generate_bars};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde_json::{Value, json};
use usage_rs::{Args, RunAsyncWith};
use uuid::Uuid;

use super::hunt::demo_settings;
use super::out::{self, Table, bold, cyan, dim, green, red, yellow};
use super::print::{banner, print_cycle};
use super::{Ctx, Overrides};

#[derive(Args)]
pub struct Demo {
    /// evolution rounds
    #[usage(long, default = "4")]
    pub generations: usize,
    /// random seed (deterministic demo)
    #[usage(long, default = "7")]
    pub seed: u64,
    /// where the demo reports go
    #[usage(long, default = ".kwn-demo")]
    workdir: PathBuf,
}

impl RunAsyncWith<&Ctx> for Demo {
    type Output = Result<u8>;
    async fn run_async_with(self, _ctx: &Ctx) -> Self::Output {
        println!("{}", banner());
        let symbols = ["DEMO-A", "DEMO-B", "DEMO-C", "DEMO-D"]
            .map(String::from)
            .to_vec();
        let s = demo_settings(&self.workdir, self.generations, self.seed, symbols);
        let loader = DataLoader {
            env: Arc::new(DataEnv::new(kawanan_app::net::http_client(None)?)),
            settings: s.clone(),
            cache: Arc::new(MemBarCache::default()),
        };
        let provider: Arc<dyn LlmProvider> = Arc::new(OfflineProvider::new(s.swarm.seed));
        let pipe = Pipeline::new(
            s.clone(),
            provider,
            Arc::new(MemRepo::new()),
            Uuid::nil(),
            Arc::new(loader),
        );
        let cyc = pipe.run_cycle().await?;
        print_cycle(&cyc);
        println!(
            "\n{} (did the swarm find them?):",
            bold("Hidden edges planted in the synthetic market")
        );
        for sym in &s.data.symbols {
            let p = generate(sym, s.data.bars, &s.data.interval, None, DEFAULT_START_MS).planted;
            println!(
                "  {sym}: {} drift {}bps, {}",
                p.calendar_effect, p.calendar_drift_bps, p.overreaction_rebound
            );
        }
        println!(
            "\nGo live: {}",
            bold("kwn run --provider gemini --source binance --symbols BTCUSDT,ETHUSDT --forever")
        );
        Ok(0)
    }
}

#[derive(Args)]
pub struct Research {
    /// symbol to analyse
    symbol: String,
    /// synthetic | csv | yahoo | binance | ajaib | stockbit
    #[usage(long)]
    source: Option<String>,
    #[usage(long)]
    interval: Option<String>,
    /// print the raw brief JSON
    #[usage(long)]
    json: bool,
}

impl RunAsyncWith<&Ctx> for Research {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let s = ctx.settings_with(&Overrides {
            source: self.source.as_deref(),
            interval: self.interval.as_deref(),
            ..Default::default()
        })?;
        let market = ctx.market(&s).await?;
        let Ok(bars) = market.load(&s, &self.symbol).await else {
            return Ok(1);
        };
        let brief = analyze(&bars, s.data.periods_per_year());
        if self.json {
            println!("{}", serde_json::to_string_pretty(&brief)?);
        } else {
            println!(
                "{}\n{}",
                cyan(&bold(&format!("Research brief: {}", self.symbol))),
                brief_markdown(&brief)
            );
            println!("{}", serde_json::to_string_pretty(&brief)?);
        }
        Ok(0)
    }
}

#[derive(Args)]
pub struct Backtest {
    /// JSON file with one strategy (or a list)
    strategy_file: PathBuf,
    /// symbol (default: first configured)
    #[usage(long)]
    symbol: Option<String>,
    /// synthetic | csv | yahoo | binance | ajaib | stockbit
    #[usage(long)]
    source: Option<String>,
    #[usage(long)]
    interval: Option<String>,
}

impl RunAsyncWith<&Ctx> for Backtest {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let s = ctx.settings_with(&Overrides {
            source: self.source.as_deref(),
            interval: self.interval.as_deref(),
            ..Default::default()
        })?;
        let raw: Value = serde_json::from_str(&std::fs::read_to_string(&self.strategy_file)?)
            .map_err(|e| anyhow!("{}: {e}", self.strategy_file.display()))?;
        let items: Vec<Value> = match raw {
            Value::Object(mut o) if o.contains_key("strategies") => match o.remove("strategies") {
                Some(Value::Array(a)) => a,
                Some(v) => vec![v],
                None => vec![],
            },
            Value::Array(a) => a,
            v => vec![v],
        };
        let strategies = items
            .iter()
            .map(|i| parse_strategy(i).map_err(|e| anyhow!("{e}")))
            .collect::<Result<Vec<_>>>()?;
        let singles: Vec<Strategy> = strategies
            .iter()
            .filter_map(|x| x.as_single().cloned())
            .collect();
        let pairs: Vec<_> = strategies
            .iter()
            .filter_map(|x| {
                if let AnyStrategy::Pair(p) = x {
                    Some(p.clone())
                } else {
                    None
                }
            })
            .collect();
        if !pairs.is_empty() && self.symbol.is_some() {
            out::err_line("--symbol cannot override the two symbols in a pair strategy.");
            return Ok(2);
        }
        let market = ctx.market(&s).await?;
        let ppy = s.data.periods_per_year();
        let mut evaluations: Vec<Evaluation> = vec![];
        if !singles.is_empty() {
            let sym = self
                .symbol
                .clone()
                .or_else(|| s.data.symbols.first().cloned())
                .ok_or_else(|| anyhow!("no symbol configured (data.symbols is empty)"))?;
            let Ok(bars) = market.load(&s, &sym).await else {
                return Ok(1);
            };
            let mut evs = evaluate_many(&bars, &singles, &s.backtest, ppy, 1, None);
            apply_gate(&mut evs, &s.gate, None);
            evaluations.extend(evs);
        }
        if !pairs.is_empty() {
            let mut bars_by_symbol = HashMap::new();
            for pair in &pairs {
                for leg in [&pair.symbol_a, &pair.symbol_b] {
                    if !bars_by_symbol.contains_key(leg) {
                        let Ok(b) = market.load(&s, leg).await else {
                            return Ok(1);
                        };
                        bars_by_symbol.insert(leg.clone(), b);
                    }
                }
            }
            let mut groups: BTreeMap<String, Vec<Evaluation>> = BTreeMap::new();
            for pair in &pairs {
                let ev = evaluate_pair_strategy(&bars_by_symbol, pair, &s.backtest, ppy);
                groups.entry(ev.symbol.clone()).or_default().push(ev);
            }
            for mut group in groups.into_values() {
                apply_gate(&mut group, &s.gate, None);
                evaluations.extend(group);
            }
        }
        for ev in &evaluations {
            print_evaluation(ev);
        }
        Ok(0)
    }
}

fn print_evaluation(ev: &Evaluation) {
    if let Some(e) = &ev.error {
        println!("{}", red(&format!("{}: {e}", ev.strategy.name())));
        return;
    }
    let (full, ins, oos) = (
        ev.full.as_ref(),
        ev.in_sample.as_ref(),
        ev.out_of_sample.as_ref(),
    );
    let mut t = Table::new(&["metric", "full", "in-sample", "out-of-sample"])
        .title(format!("{} on {}", ev.strategy.name(), ev.symbol))
        .right(&[1, 2, 3]);
    type Getter = fn(&Summary) -> f64;
    let metrics: [(&str, Getter, u8); 9] = [
        ("sharpe", |m| m.sharpe, 0),
        ("sortino", |m| m.sortino, 0),
        ("cagr", |m| m.cagr, 1),
        ("max_drawdown", |m| m.max_drawdown, 1),
        ("calmar", |m| m.calmar, 0),
        ("trades", |m| m.trades as f64, 2),
        ("win_rate", |m| m.win_rate, 1),
        ("profit_factor", |m| m.profit_factor, 0),
        ("exposure", |m| m.exposure, 1),
    ];
    for (name, get, kind) in metrics {
        let fmt = |m: Option<&Summary>| {
            let v = m.map_or(0.0, get);
            match kind {
                1 => format!("{:.1}%", v * 100.0),
                2 => format!("{v:.0}"),
                _ => format!("{v:.2}"),
            }
        };
        t.row(vec![name.into(), fmt(full), fmt(ins), fmt(oos)]);
    }
    t.print();
    let verdict = if ev.passed {
        green(&bold("PASSED"))
    } else {
        red(&bold("REJECTED"))
    };
    let signal = if ev.strategy.kind() == "pair" {
        format!(
            "next-open leg targets {}",
            ev.target_weights
                .iter()
                .map(|(l, w)| format!("{l} {:+.1}%", w * 100.0))
                .collect::<Vec<_>>()
                .join(", ")
        )
    } else {
        format!("signal now {}", out::pos(ev.next_position as i64))
    };
    println!(
        "walk-forward Sharpes {:?} | 2x-cost Sharpe {:.2} | CPCV median {:.2} / positive paths {:.0}% | deflated Sharpe {:.2} | buy&hold Sharpe {:.2} | {signal} -> {verdict}",
        ev.wf_sharpes
            .iter()
            .map(|x| (x * 100.0).round() / 100.0)
            .collect::<Vec<_>>(),
        ev.stress_sharpe,
        ev.cpcv_median_sharpe.unwrap_or(0.0),
        ev.cpcv_positive_paths.unwrap_or(0.0) * 100.0,
        ev.dsr,
        ev.benchmark_sharpe,
    );
    for r in &ev.reasons {
        println!("  {}", red(&format!("- {r}")));
    }
}

#[derive(Args)]
pub struct Bench {
    /// how many strategies to backtest
    #[usage(long, default = "1000")]
    strategies: usize,
    /// bars per backtest (2520 = 10y daily)
    #[usage(long, default = "2520")]
    bars: usize,
    /// threads (0 = all cores)
    #[usage(long, default = "0")]
    workers: usize,
}

const BENCH_PERSONAS: [&str; 4] = [
    "momentum_hunter",
    "mean_reversion_sniper",
    "volatility_breakout",
    "regime_switcher",
];

impl RunAsyncWith<&Ctx> for Bench {
    type Output = Result<u8>;
    async fn run_async_with(self, _ctx: &Ctx) -> Self::Output {
        let (n, nbars) = (self.strategies, self.bars);
        let bars = generate_bars("BENCH", nbars, "1d", None);
        let cfg = Settings::default().backtest;
        let brief = analyze(&bars, 252.0);
        let offline = OfflineProvider::new(Some(1));
        let mut rng = ChaCha8Rng::seed_from_u64(1);
        let (mut specs, mut seen) = (Vec::with_capacity(n), HashSet::new());
        let mut round = 0i64;
        while specs.len() < n {
            round += 1;
            if round > 100_000 {
                bail!("could not generate {n} distinct strategies");
            }
            for persona in BENCH_PERSONAS {
                let meta = Meta {
                    persona: persona.into(),
                    n: 8,
                    brief: brief.clone(),
                    generation: round,
                    allow_short: false,
                    leaders: vec![],
                };
                for mut spec in offline.generate(&meta) {
                    spec["stop_loss"] =
                        json!((rng.random_range(0.02..0.15) * 1000.0_f64).round() / 1000.0);
                    let Ok(st) = Strategy::from_value(&spec) else {
                        continue;
                    };
                    if specs.len() < n && seen.insert(st.id()) {
                        specs.push(st);
                    }
                }
            }
        }
        println!(
            "{}: {n} strategies x {nbars} bars (each = full + 2x-cost re-run)",
            bold("Benchmark")
        );

        let probe = Strategy::from_value(&json!({"name": "bench", "entry_long": "rsi(close,14) < 30", "exit_long": "rsi(close,14) > 60", "stop_loss": 0.05}))
            .map_err(|e| anyhow!("{e}"))?;
        let ev = Evaluator::new(&bars);
        let sig = signals(&ev, &probe, false)?;
        let input = sim_input(&bars, &sig, &probe, 0.001);
        simulate(&input, None)?;
        let reps = 2000;
        let t0 = Instant::now();
        for _ in 0..reps {
            std::hint::black_box(simulate(&input, None)?);
        }
        let core_us = t0.elapsed().as_secs_f64() / reps as f64 * 1e6;

        evaluate_many(&bars, &specs[..specs.len().min(20)], &cfg, 252.0, 1, None); // warm caches
        let t0 = Instant::now();
        evaluate_many(&bars, &specs, &cfg, 252.0, 1, None);
        let single = t0.elapsed().as_secs_f64();
        let w = if self.workers == 0 {
            rayon::current_num_threads()
        } else {
            self.workers
        };
        let t0 = Instant::now();
        evaluate_many(&bars, &specs, &cfg, 252.0, self.workers, None);
        let multi = t0.elapsed().as_secs_f64();

        let rate = |secs: f64| format!("{:>10} strategies/s", group(n as f64 / secs));
        let mut t = Table::new(&["stage", "result"]).right(&[1]);
        t.row(vec![
            "core simulation kernel (1 backtest)".into(),
            format!("{core_us:.0} us"),
        ]);
        t.row(vec![
            "full scorecard, 1 core (signals+IS/OOS/WF/stress)".into(),
            rate(single),
        ]);
        t.row(vec![format!("full scorecard, {w} threads"), rate(multi)]);
        t.row(vec![
            "strategies per minute (best)".into(),
            group(60.0 * n as f64 / single.min(multi)),
        ]);
        t.print();
        Ok(0)
    }
}

/// 12345.6 -> "12,346".
fn group(x: f64) -> String {
    let digits = format!("{:.0}", x);
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[derive(Args)]
pub struct Providers;

impl RunAsyncWith<&Ctx> for Providers {
    type Output = Result<u8>;
    async fn run_async_with(self, _ctx: &Ctx) -> Self::Output {
        let _ = dotenvy::dotenv();
        let mut rows: Vec<[String; 4]> = SPECS
            .iter()
            .map(|p| {
                let set = p
                    .key_envs
                    .iter()
                    .any(|e| std::env::var(e).is_ok_and(|v| !v.is_empty()));
                let key = if set {
                    green("yes")
                } else if !p.needs_key {
                    dim("not needed")
                } else {
                    red("no")
                };
                [
                    p.name.to_string(),
                    p.default_model
                        .map_or_else(|| dim("(set --model)"), String::from),
                    if p.key_envs.is_empty() {
                        "-".into()
                    } else {
                        p.key_envs.join(", ")
                    },
                    key,
                ]
            })
            .collect();
        rows.push([
            "offline".into(),
            "quant-templates-v1".into(),
            "-".into(),
            dim("not needed"),
        ]);
        rows.sort_by(|a, b| a[0].cmp(&b[0]));
        let mut t =
            Table::new(&["provider", "default model", "key env", "key set"]).title("LLM providers");
        for r in rows {
            t.row(r.to_vec());
        }
        t.print();
        Ok(0)
    }
}

#[derive(Args)]
pub struct Init {
    /// overwrite existing files
    #[usage(long)]
    force: bool,
}

const YAML_TEMPLATE: &str = include_str!("../../templates/kwn.example.yaml");
const ENV_TEMPLATE: &str = include_str!("../../templates/env.example");

impl RunAsyncWith<&Ctx> for Init {
    type Output = Result<u8>;
    async fn run_async_with(self, _ctx: &Ctx) -> Self::Output {
        write_templates(Path::new("."), self.force)?;
        println!("Add your API key to .env, then: {}", bold("kwn run"));
        Ok(0)
    }
}

/// Writes `kwn.yaml` and `.env` into `dir`, skipping existing files unless `force`.
pub fn write_templates(dir: &Path, force: bool) -> Result<()> {
    for (name, content) in [("kwn.yaml", YAML_TEMPLATE), (".env", ENV_TEMPLATE)] {
        let p = dir.join(name);
        if p.exists() && !force {
            println!(
                "{}",
                yellow(&format!("{name} exists (use --force to overwrite)"))
            );
            continue;
        }
        std::fs::write(&p, content)?;
        println!("{}", green(&format!("created {name}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thousands_grouping() {
        assert_eq!(group(0.0), "0");
        assert_eq!(group(999.4), "999");
        assert_eq!(group(12345.6), "12,346");
        assert_eq!(group(1_234_567.0), "1,234,567");
    }
}
