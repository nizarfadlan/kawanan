//! `kwn` command line (usage-rs): research, hunt, portfolio, execution and admin tools.
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use kawanan_app::config::{DataSource, Settings};
use kawanan_app::data::{BarCache, DataEnv, MemBarCache, load_bars};
use kawanan_app::exec::crypto::SecretBox;
use kawanan_app::llm::KeyLookup;
use kawanan_app::pg::PgRepo;
use kawanan_core::bars::Bars;
use serde_json::json;
use sqlx::PgPool;
use usage_rs::{Cli as CliDerive, RunAsyncWith, Subcommands};
use uuid::Uuid;

mod admin;
mod hunt;
pub mod local;
pub mod out;
mod print;
mod stored;
pub mod trade;

use crate::server::services::Services;

pub use hunt::demo_settings;

/// Kawanan: a swarm of AI quants that finds, backtests and filters trading strategies 24/7 (crypto and IDX). Works with any LLM.
#[derive(CliDerive)]
#[usage(bin = "kwn", version)]
pub struct Cli {
    /// YAML config (default ./kwn.yaml)
    #[usage(short = 'c', long, global)]
    pub config: Option<PathBuf>,
    /// Email of the database user to act as (default: the only user)
    #[usage(long, global, env = "KWN_USER")]
    pub user: Option<String>,
    #[usage(subcommand)]
    pub command: Commands,
}

#[derive(Subcommands)]
#[usage(run_async_with)]
pub enum Commands {
    /// 60-second zero-setup demo: offline agents on a synthetic market with planted edges. No API key, no database.
    Demo(local::Demo),
    /// Run the strategy hunt (one cycle, or 24/7 with --forever).
    Run(hunt::Run),
    /// Full-screen live command center: market tape, agent swarm, backtest feed, gate funnel, winners.
    Live(hunt::Live),
    /// Live market research brief: regime, fair value, mispricing, seasonality (what the agents see).
    Research(local::Research),
    /// Backtest single or pair JSON specs through the development robustness gate.
    Backtest(local::Backtest),
    /// Best strategies found so far (persisted across runs).
    Leaderboard(stored::Leaderboard),
    /// What should each winning strategy hold right now? (re-computed on the latest data).
    Signals(stored::Signals),
    /// Read the immutable portfolio from the latest successful run or one run ID.
    Portfolio(stored::Portfolio),
    /// Preview one execution cycle of a frozen portfolio; --submit places orders.
    Trade(trade::Trade),
    /// Export winning strategies as JSON for your trading bot.
    Export(stored::Export),
    /// Measure raw backtest throughput on this machine.
    Bench(local::Bench),
    /// List supported LLM providers and whether their API key is set.
    Providers(local::Providers),
    /// Create kwn.yaml and .env in the current folder.
    Init(local::Init),
    /// Start the HTTP API and web UI.
    Serve(admin::Serve),
    /// Apply database migrations.
    Migrate(admin::Migrate),
    /// Print the OpenAPI spec as JSON (no database needed).
    Openapi(admin::Openapi),
    /// Manage users.
    User(admin::UserCmd),
    /// Manage broker accounts.
    Broker(admin::BrokerCmd),
    /// Fetch and list news.
    News(admin::NewsCmd),
    /// Fetch and list the economic and IDX calendars.
    Calendar(admin::CalendarCmd),
    /// Manage your Stockbit session (IDX data and unofficial trading).
    Stockbit(admin::StockbitCmd),
}

/// Global flags every command can read.
pub struct Ctx {
    pub config: Option<PathBuf>,
    pub user: Option<String>,
}

pub const DB_MISSING: &str = "DATABASE_URL is not set (see .env.example)";

/// Env-backed LLM key lookup: the CLI always reads the process environment.
pub fn env_keys() -> KeyLookup {
    Arc::new(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
}

/// A database connection plus the user the command acts as.
pub struct Db {
    pub pool: PgPool,
    pub repo: Arc<PgRepo>,
    pub user_id: Uuid,
    pub email: String,
}

impl Ctx {
    pub fn settings(&self) -> Result<Settings> {
        Settings::load(self.config.as_deref())
    }

    /// Settings with the common per-command overrides applied and re-validated.
    pub fn settings_with(&self, o: &Overrides<'_>) -> Result<Settings> {
        let mut s = self.settings()?;
        if let Some(v) = o.provider {
            s.llm.provider = v.into();
        }
        if let Some(v) = o.model {
            s.llm.model = Some(v.into());
        }
        if let Some(v) = o.symbols {
            s.data.symbols = v
                .split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(String::from)
                .collect();
        }
        if let Some(v) = o.source {
            s.data.source = serde_json::from_value::<DataSource>(json!(v)).map_err(|_| {
                anyhow!(
                    "unknown source '{v}' (synthetic | csv | yahoo | binance | ajaib | stockbit)"
                )
            })?;
        }
        if let Some(v) = o.interval {
            s.data.interval = v.into();
        }
        if let Some(g) = o.generations.filter(|g| *g > 0) {
            s.swarm.generations = g;
        }
        if let Some(v) = o.start {
            s.data.start = Some(v.into());
        }
        s.validate().map_err(anyhow::Error::msg)?;
        Ok(s)
    }

    /// Connect (`DATABASE_URL` first), migrate nothing, and resolve the acting user.
    pub async fn db(&self, s: &Settings) -> Result<Db> {
        let pool = self.pool(s).await?;
        let (user_id, email) = self.resolve_user(&pool).await?;
        Ok(Db {
            repo: Arc::new(PgRepo::new(pool.clone())),
            pool,
            user_id,
            email,
        })
    }

    pub async fn pool(&self, s: &Settings) -> Result<PgPool> {
        let url = s
            .database_url(&|k| std::env::var(k).ok())
            .ok_or_else(|| anyhow!(DB_MISSING))?;
        kawanan_app::db::connect(&url)
            .await
            .context("connecting to the database")
    }

    /// The server's per-user services (secrets, brokers, data sources) over this CLI's connection.
    pub fn services(&self, s: &Settings, db: &Db) -> Result<Services> {
        let data_dir = std::env::var("KWN_DATA_DIR")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| ".kawanan".into());
        Ok(Services {
            repo: db.repo.clone(),
            secrets: Arc::new(SecretBox::from_env()?),
            settings: Arc::new(s.clone()),
            data_dir: PathBuf::from(data_dir),
        })
    }

    /// Data sources for the acting user. Ajaib and Stockbit need the user's stored credentials/session.
    pub async fn data_env(&self, s: &Settings, db: Option<&Db>) -> Result<DataEnv> {
        match db {
            Some(db) if matches!(s.data.source, DataSource::Ajaib | DataSource::Stockbit) => {
                self.services(s, db)?.data_env(db.user_id, &s.net).await
            }
            _ => DataEnv::from_net(&s.net),
        }
    }

    async fn resolve_user(&self, pool: &PgPool) -> Result<(Uuid, String)> {
        use kawanan_app::db::users;
        if let Some(email) = &self.user {
            let u = users::find_by_email(pool, &email.trim().to_lowercase())
                .await?
                .ok_or_else(|| anyhow!("no user with email {email}"))?;
            return Ok((u.id, u.email));
        }
        let mut all = users::list(pool).await?;
        match all.len() {
            1 => {
                let u = all.remove(0);
                Ok((u.id, u.email))
            }
            0 => bail!("no users yet: create one with `kwn user add EMAIL --admin`"),
            _ => bail!("pass --user"),
        }
    }

    /// Bars for a command: synthetic and CSV need no database; every other source caches its bars in
    /// Postgres (and Ajaib/Stockbit use the acting user's stored credentials).
    pub async fn market(&self, s: &Settings) -> Result<Market> {
        if s.database_url(&|k| std::env::var(k).ok()).is_some() {
            let db = self.db(s).await?;
            let env = self.data_env(s, Some(&db)).await?;
            return Ok(Market {
                cache: db.repo,
                env,
            });
        }
        if matches!(s.data.source, DataSource::Synthetic | DataSource::Csv) {
            return Ok(Market {
                cache: Arc::new(MemBarCache::default()),
                env: DataEnv::from_net(&s.net)?,
            });
        }
        bail!(DB_MISSING)
    }
}

/// A bar cache plus the data sources behind it.
pub struct Market {
    pub cache: Arc<dyn BarCache>,
    pub env: DataEnv,
}

impl Market {
    /// Load one symbol, mapping failure to the friendly CLI error (`Err(exit code)`).
    pub async fn load(&self, s: &Settings, symbol: &str) -> std::result::Result<Bars, u8> {
        load_bars(&self.env, &s.data, symbol, self.cache.as_ref(), None)
            .await
            .map_err(|e| {
                out::err_line(&format!(
                    "Could not load {symbol} from {}: {e}",
                    s.data.source.as_str()
                ));
                1
            })
    }
}

/// The per-command flags that override the config file.
#[derive(Default)]
pub struct Overrides<'a> {
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
    pub symbols: Option<&'a str>,
    pub source: Option<&'a str>,
    pub interval: Option<&'a str>,
    pub generations: Option<usize>,
    pub start: Option<&'a str>,
}

pub async fn main() -> ExitCode {
    let cli = Cli::parse();
    let ctx = Ctx {
        config: cli.config,
        user: cli.user,
    };
    match cli.command.run_async_with(&ctx).await {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("{} {e:#}", out::red("error:"));
            ExitCode::FAILURE
        }
    }
}
