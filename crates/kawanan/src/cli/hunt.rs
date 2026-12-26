//! `run` (headless hunt loop) and `live` (full-screen dashboard).
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use kawanan_app::config::{DataSource, Settings};
use kawanan_app::data::{BarCache, DataEnv, MemBarCache};
use kawanan_app::llm::{LlmProvider, OfflineProvider, get_provider};
use kawanan_app::pipeline::{DataLoader, Pipeline};
use kawanan_app::repo::{MemRepo, Repo};
use usage_rs::{Args, RunAsyncWith};
use uuid::Uuid;

use super::out::{dim, yellow};
use super::print::{banner, print_cycle};
use super::{Ctx, Overrides, env_keys};
use crate::tui::{LiveArgs, run_live};

/// Settings for the offline demo: offline agents on the synthetic market, reports under `workdir`.
pub fn demo_settings(
    workdir: &Path,
    generations: usize,
    seed: u64,
    symbols: Vec<String>,
) -> Settings {
    let mut s = Settings::default();
    s.llm.provider = "offline".into();
    s.swarm.seed = Some(seed);
    s.swarm.generations = generations;
    s.data.source = DataSource::Synthetic;
    s.data.symbols = symbols;
    s.runtime.reports_dir = workdir.join("reports").to_string_lossy().into_owned();
    s
}

#[derive(Args)]
pub struct Run {
    /// gemini | openai | anthropic | openrouter | ollama | offline ...
    #[usage(long)]
    provider: Option<String>,
    /// model id, e.g. gemini-4-neon
    #[usage(long)]
    model: Option<String>,
    /// comma separated, e.g. BTCUSDT,ETHUSDT or BBCA.JK,BBRI.JK
    #[usage(long)]
    symbols: Option<String>,
    /// synthetic | csv | yahoo | binance | ajaib | stockbit
    #[usage(long)]
    source: Option<String>,
    /// 1d, 4h, 1h ...
    #[usage(long)]
    interval: Option<String>,
    /// history start date YYYY-MM-DD
    #[usage(long)]
    start: Option<String>,
    /// evolution rounds per cycle
    #[usage(long)]
    generations: Option<usize>,
    /// run 24/7: hunt, sleep, refresh data, repeat
    #[usage(long)]
    forever: bool,
    /// minutes between cycles in --forever mode
    #[usage(long)]
    every: Option<f64>,
    /// symbols hunted at the same time
    #[usage(long)]
    parallel: Option<usize>,
}

impl RunAsyncWith<&Ctx> for Run {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let mut s = ctx.settings_with(&Overrides {
            provider: self.provider.as_deref(),
            model: self.model.as_deref(),
            symbols: self.symbols.as_deref(),
            source: self.source.as_deref(),
            interval: self.interval.as_deref(),
            generations: self.generations,
            start: self.start.as_deref(),
        })?;
        if let Some(e) = self.every.filter(|e| *e > 0.0) {
            s.runtime.interval_minutes = e;
        }
        if let Some(p) = self.parallel.filter(|p| *p > 0) {
            s.runtime.parallel_symbols = p;
        }
        let db = ctx.db(&s).await?;
        let provider = get_provider(&s.llm, s.swarm.seed, env_keys(), s.net.proxy.as_deref())?;
        let env = ctx.data_env(&s, Some(&db)).await?;
        let loader = DataLoader {
            env: Arc::new(env),
            settings: s.clone(),
            cache: db.repo.clone(),
        };
        println!("{}", banner());
        let pipe = Pipeline::new(
            s.clone(),
            provider.clone(),
            db.repo.clone(),
            db.user_id,
            Arc::new(loader),
        );

        let stop = Arc::new(AtomicBool::new(false));
        #[cfg(unix)]
        if self.forever {
            let stop = stop.clone();
            tokio::spawn(async move {
                if let Ok(mut sig) =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                {
                    sig.recv().await;
                    stop.store(true, Ordering::Relaxed);
                    println!("\n{}", yellow("Stopping after this cycle..."));
                }
            });
        }
        let forever = self.forever;
        let cycles = async {
            let mut cycle = 0;
            loop {
                cycle += 1;
                let cyc = pipe.run_cycle().await?;
                print_cycle(&cyc);
                if !forever || stop.load(Ordering::Relaxed) {
                    return anyhow::Ok(());
                }
                let mins = s.runtime.interval_minutes;
                println!(
                    "{}",
                    dim(&format!(
                        "cycle {cycle} done. Next hunt in {mins} min (Ctrl+C to stop)..."
                    ))
                );
                let end = tokio::time::Instant::now() + Duration::from_secs_f64(mins * 60.0);
                while tokio::time::Instant::now() < end && !stop.load(Ordering::Relaxed) {
                    tokio::time::sleep(
                        Duration::from_secs(5).min(end - tokio::time::Instant::now()),
                    )
                    .await;
                }
                if stop.load(Ordering::Relaxed) {
                    return Ok(());
                }
            }
        };
        tokio::select! {
            r = cycles => { r?; }
            _ = tokio::signal::ctrl_c() => println!("\n{}", yellow("Stopped.")),
        }
        Ok(0)
    }
}

type LiveParts = (
    Settings,
    Arc<dyn LlmProvider>,
    Arc<dyn Repo>,
    Uuid,
    Arc<dyn BarCache>,
    DataEnv,
);

#[derive(Args)]
pub struct Live {
    /// gemini | openai | anthropic | openrouter | ollama | offline ...
    #[usage(long)]
    provider: Option<String>,
    /// model id, e.g. gemini-4-neon
    #[usage(long)]
    model: Option<String>,
    /// comma separated, e.g. BTCUSDT,ETHUSDT,SOLUSDT
    #[usage(long)]
    symbols: Option<String>,
    /// synthetic | csv | yahoo | binance | ajaib | stockbit
    #[usage(long)]
    source: Option<String>,
    /// 1d, 4h, 1h ...
    #[usage(long)]
    interval: Option<String>,
    /// evolution rounds per cycle
    #[usage(long)]
    generations: Option<usize>,
    /// symbols hunted at the same time
    #[usage(long, default = "3")]
    parallel: usize,
    /// keep hunting 24/7
    #[usage(long)]
    forever: bool,
    /// no API key, no database: offline agents on the synthetic market
    #[usage(long)]
    demo: bool,
    /// screen refresh rate
    #[usage(long, default = "12")]
    fps: f64,
}

impl RunAsyncWith<&Ctx> for Live {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let (mut s, provider, repo, user_id, cache, env): LiveParts = if self.demo {
            let symbols = ["DEMO-A", "DEMO-B", "DEMO-C", "DEMO-D", "DEMO-E", "DEMO-F"]
                .map(String::from)
                .to_vec();
            let s = demo_settings(
                Path::new(".kwn-demo"),
                self.generations.unwrap_or(3),
                7,
                symbols,
            );
            // show the agents "thinking" like a real LLM would
            let provider = Arc::new(OfflineProvider::new(s.swarm.seed).with_latency(0.25, 0.9));
            (
                s,
                provider,
                Arc::new(MemRepo::new()),
                Uuid::nil(),
                Arc::new(MemBarCache::default()),
                DataEnv::new(kawanan_app::net::http_client(None)?),
            )
        } else {
            let s = ctx.settings_with(&Overrides {
                provider: self.provider.as_deref(),
                model: self.model.as_deref(),
                symbols: self.symbols.as_deref(),
                source: self.source.as_deref(),
                interval: self.interval.as_deref(),
                generations: self.generations,
                start: None,
            })?;
            let db = ctx.db(&s).await?;
            let provider = get_provider(&s.llm, s.swarm.seed, env_keys(), s.net.proxy.as_deref())?;
            let env = ctx.data_env(&s, Some(&db)).await?;
            (s, provider, db.repo.clone(), db.user_id, db.repo, env)
        };
        s.runtime.parallel_symbols = self.parallel.max(1);
        let loader = DataLoader {
            env: Arc::new(env),
            settings: s.clone(),
            cache,
        };
        let cycles = run_live(LiveArgs {
            settings: s,
            provider,
            repo,
            user_id,
            loader: Arc::new(loader),
            fps: self.fps,
            forever: self.forever,
        })
        .await?;
        if let Some(last) = cycles.last() {
            print_cycle(last);
        }
        Ok(0)
    }
}
