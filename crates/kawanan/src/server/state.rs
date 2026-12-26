use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use super::services::Services;
use kawanan_app::config::Settings;
use kawanan_app::events::EventSender;
use kawanan_app::exec::crypto::SecretBox;
use kawanan_app::pg::PgRepo;
use parking_lot::Mutex;
use sqlx::PgPool;
use tokio::task::AbortHandle;
use uuid::Uuid;

/// Process-level knobs read from the environment by [`ServerConfig::from_env`].
#[derive(Clone, Debug)]
pub struct ServerConfig {
    /// `KWN_ALLOW_SIGNUP`: open registration after the first (admin) user.
    pub allow_signup: bool,
    /// `KWN_COOKIE_SECURE` (default true).
    pub cookie_secure: bool,
    /// `KWN_ALLOW_ENV_KEYS`: let hunts fall back to the process env for LLM keys.
    pub allow_env_keys: bool,
    /// `KWN_DATA_DIR` (default `.kawanan`).
    pub data_dir: PathBuf,
    /// `KWN_WEB_DIR` (default `web/dist`).
    pub web_dir: PathBuf,
}

fn flag(name: &str, default: bool) -> bool {
    match std::env::var(name) {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => default,
    }
}

impl ServerConfig {
    pub fn from_env() -> Self {
        let path = |k: &str, d: &str| {
            PathBuf::from(
                std::env::var(k)
                    .ok()
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| d.into()),
            )
        };
        Self {
            allow_signup: flag("KWN_ALLOW_SIGNUP", false),
            cookie_secure: flag("KWN_COOKIE_SECURE", true),
            allow_env_keys: flag("KWN_ALLOW_ENV_KEYS", false),
            data_dir: path("KWN_DATA_DIR", ".kawanan"),
            web_dir: path("KWN_WEB_DIR", "web/dist"),
        }
    }
}

pub struct AppState {
    pub pool: PgPool,
    pub repo: Arc<PgRepo>,
    pub secrets: Arc<SecretBox>,
    /// Shared with `kwn trade`: keys, proxy, data sources, brokers.
    pub svc: Services,
    pub cfg: ServerConfig,
    pub events: EventSender,
    /// Scheduler task per enabled hunt.
    pub schedules: Mutex<HashMap<Uuid, AbortHandle>>,
}

pub type S = Arc<AppState>;

impl AppState {
    pub fn new(pool: PgPool, secrets: SecretBox, settings: Settings, cfg: ServerConfig) -> S {
        let (events, _) = tokio::sync::broadcast::channel(1024);
        let repo = Arc::new(PgRepo::new(pool.clone()));
        let secrets = Arc::new(secrets);
        let svc = Services {
            repo: repo.clone(),
            secrets: secrets.clone(),
            settings: Arc::new(settings),
            data_dir: cfg.data_dir.clone(),
        };
        Arc::new(AppState {
            pool,
            repo,
            secrets,
            svc,
            cfg,
            events,
            schedules: Mutex::new(HashMap::new()),
        })
    }

    pub fn services(&self) -> Services {
        self.svc.clone()
    }
}
