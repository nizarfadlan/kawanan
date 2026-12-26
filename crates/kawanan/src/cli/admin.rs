//! Server, migrations, users, broker accounts, news/calendar feeds and the Stockbit session.
use std::io::Read;
use std::path::PathBuf;

use anyhow::{Result, anyhow, bail};
use chrono::{DateTime, NaiveDate, Utc};
use kawanan_app::calendar::{CalendarFilter, CalendarInputs, ingest_calendar, list_events};
use kawanan_app::db::{self, auth, brokers, users};
use kawanan_app::exec::crypto::SecretBox;
use kawanan_app::news::{NewsFilter, NewsInputs, ingest_news, list_news};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use usage_rs::{Args, RunAsyncWith, Subcommands};

use super::Ctx;
use super::out::{self, Table, dim, green, red, truncate, yellow};

// ---- serve / migrate / openapi ----

#[derive(Args)]
pub struct Serve {
    #[usage(long, default = "127.0.0.1")]
    host: String,
    #[usage(long, default = "8000")]
    port: u16,
}

impl RunAsyncWith<&Ctx> for Serve {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        crate::server::serve(self.host, self.port, ctx.settings()?).await?;
        Ok(0)
    }
}

#[derive(Args)]
pub struct Migrate;

impl RunAsyncWith<&Ctx> for Migrate {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let pool = ctx.pool(&ctx.settings()?).await?;
        db::migrate(&pool).await?;
        println!("{}", green("migrations applied"));
        Ok(0)
    }
}

#[derive(Args)]
pub struct Openapi;

impl RunAsyncWith<&Ctx> for Openapi {
    type Output = Result<u8>;
    async fn run_async_with(self, _ctx: &Ctx) -> Self::Output {
        println!(
            "{}",
            serde_json::to_string_pretty(&crate::server::openapi())?
        );
        Ok(0)
    }
}

// ---- user ----

#[derive(Args)]
pub struct UserCmd {
    #[usage(subcommand)]
    command: UserSub,
}

impl RunAsyncWith<&Ctx> for UserCmd {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        self.command.run_async_with(ctx).await
    }
}

#[derive(Subcommands)]
#[usage(run_async_with)]
enum UserSub {
    /// Create a user (prompts for the password).
    Add(UserAdd),
    /// List users.
    List(UserList),
    /// Change a user's password (prompts for it).
    Passwd(UserPasswd),
}

const MIN_PASSWORD: usize = 10;

fn read_stdin_line() -> Result<String> {
    let mut buf = String::new();
    std::io::stdin().read_line(&mut buf)?;
    Ok(buf.trim_end_matches(['\r', '\n']).to_string())
}

/// A new password, twice from the terminal (or one line from stdin with `--password-stdin`).
fn new_password(from_stdin: bool) -> Result<String> {
    let pw = if from_stdin {
        read_stdin_line()?
    } else {
        let a = rpassword::prompt_password("Password: ")?;
        if a != rpassword::prompt_password("Repeat password: ")? {
            bail!("passwords do not match");
        }
        a
    };
    if pw.chars().count() < MIN_PASSWORD {
        bail!("password must be at least {MIN_PASSWORD} characters");
    }
    Ok(pw)
}

#[derive(Args)]
struct UserAdd {
    email: String,
    /// make the user an admin
    #[usage(long)]
    admin: bool,
    /// read the password from one line of stdin instead of prompting
    #[usage(long)]
    password_stdin: bool,
}

impl RunAsyncWith<&Ctx> for UserAdd {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let pool = ctx.pool(&ctx.settings()?).await?;
        let email = self.email.trim().to_lowercase();
        if !email.contains('@') {
            bail!("'{}' is not an email address", self.email);
        }
        let hash = auth::hash_password(&new_password(self.password_stdin)?);
        let role = if self.admin { "admin" } else { "user" };
        match users::create(&pool, &email, &hash, None, role).await {
            Ok(u) => println!(
                "{}",
                green(&format!("created {role} {} ({})", u.email, u.id))
            ),
            Err(e) if db::is_unique_violation(&e) => {
                out::err_line(&format!("user {email} already exists"));
                return Ok(1);
            }
            Err(e) => return Err(e),
        }
        Ok(0)
    }
}

#[derive(Args)]
struct UserList;

impl RunAsyncWith<&Ctx> for UserList {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let pool = ctx.pool(&ctx.settings()?).await?;
        let mut t = Table::new(&["id", "email", "role", "disabled", "created"]);
        for u in users::list(&pool).await? {
            t.row(vec![
                u.id.to_string(),
                u.email,
                u.role,
                if u.disabled { red("yes") } else { "no".into() },
                u.created_at.format("%Y-%m-%d").to_string(),
            ]);
        }
        t.print();
        Ok(0)
    }
}

#[derive(Args)]
struct UserPasswd {
    email: String,
    /// read the password from one line of stdin instead of prompting
    #[usage(long)]
    password_stdin: bool,
}

impl RunAsyncWith<&Ctx> for UserPasswd {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let pool = ctx.pool(&ctx.settings()?).await?;
        let u = users::find_by_email(&pool, &self.email.trim().to_lowercase())
            .await?
            .ok_or_else(|| anyhow!("no user with email {}", self.email))?;
        users::set_password_hash(
            &pool,
            u.id,
            &auth::hash_password(&new_password(self.password_stdin)?),
        )
        .await?;
        auth::delete_user_sessions(&pool, u.id).await?; // old sessions must not outlive the old password
        println!(
            "{}",
            green(&format!(
                "password changed for {} (existing sessions were signed out)",
                u.email
            ))
        );
        Ok(0)
    }
}

// ---- broker ----

#[derive(Args)]
pub struct BrokerCmd {
    #[usage(subcommand)]
    command: BrokerSub,
}

impl RunAsyncWith<&Ctx> for BrokerCmd {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        self.command.run_async_with(ctx).await
    }
}

#[derive(Subcommands)]
#[usage(run_async_with)]
enum BrokerSub {
    /// List broker accounts.
    List(BrokerList),
    /// Add a broker account (prompts for its credentials).
    Add(BrokerAdd),
    /// Allow real orders on a live account (re-verifies your password).
    EnableLive(BrokerEnableLive),
}

#[derive(Args)]
struct BrokerList;

impl RunAsyncWith<&Ctx> for BrokerList {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let s = ctx.settings()?;
        let db = ctx.db(&s).await?;
        let mut t = Table::new(&["id", "venue", "env", "label", "currency", "live enabled"]);
        for a in brokers::list(&db.pool, db.user_id).await? {
            let simulated = a.venue == "paper"
                || (matches!(a.venue.as_str(), "ajaib" | "stockbit") && a.environment == "testnet");
            let env = if simulated {
                format!("{} {}", a.environment, dim("(simulated)"))
            } else {
                a.environment.clone()
            };
            let live = if a.environment == "live" {
                if a.live_enabled {
                    yellow("ENABLED")
                } else {
                    "no".into()
                }
            } else {
                "-".into()
            };
            t.row(vec![
                a.id.to_string(),
                a.venue,
                env,
                a.label,
                a.base_currency,
                live,
            ]);
        }
        t.print();
        Ok(0)
    }
}

#[derive(Args)]
struct BrokerAdd {
    /// paper | binance | ajaib | stockbit
    #[usage(long, choices("paper", "binance", "ajaib", "stockbit"))]
    venue: String,
    /// paper | testnet | demo | live  (Ajaib/Stockbit testnet is a simulator on real market data)
    #[usage(long, choices("paper", "testnet", "demo", "live"))]
    env: String,
    #[usage(long)]
    label: String,
    /// starting cash of a simulated account (paper, or the Ajaib/Stockbit testnet simulator)
    #[usage(long)]
    initial_cash: Option<String>,
    /// base currency (default USDT; IDR for stockbit)
    #[usage(long)]
    currency: Option<String>,
}

fn prompt(label: &str) -> Result<String> {
    let v = rpassword::prompt_password(format!("{label}: "))?;
    if v.trim().is_empty() {
        bail!("{label} is required");
    }
    Ok(v.trim().to_string())
}

impl RunAsyncWith<&Ctx> for BrokerAdd {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let (venue, env) = (self.venue.as_str(), self.env.as_str());
        let allowed: &[&str] = match venue {
            "paper" => &["paper"],
            "binance" => &["testnet", "demo", "live"],
            _ => &["testnet", "live"],
        };
        if !allowed.contains(&env) {
            bail!(
                "venue {venue} supports environments: {}",
                allowed.join(", ")
            );
        }
        if venue == "stockbit" && env == "live" && !cfg!(feature = "stockbit-trading") {
            bail!("stockbit trading is not compiled in (build with --features stockbit-trading)");
        }
        let currency = self
            .currency
            .clone()
            .unwrap_or_else(|| if venue == "stockbit" { "IDR" } else { "USDT" }.into())
            .to_uppercase();
        let simulated = venue == "paper" || (venue != "binance" && env == "testnet");
        let initial_cash = match (&self.initial_cash, simulated) {
            (Some(c), true) => Some(
                c.parse::<Decimal>()
                    .ok()
                    .filter(|d| *d > Decimal::ZERO)
                    .ok_or_else(|| anyhow!("--initial-cash must be a positive number"))?,
            ),
            (None, true) => {
                bail!("simulated accounts need --initial-cash (starting {currency} balance)")
            }
            (Some(_), false) => bail!("--initial-cash only applies to simulated accounts"),
            (None, false) => None,
        };
        let creds: Value = match venue {
            "binance" => {
                json!({"api_key": prompt("API key")?, "api_secret": prompt("API secret")?})
            }
            "ajaib" => {
                let path = prompt("Ed25519 private key PEM file")?;
                json!({"api_key": prompt("API key")?, "private_key_pem": std::fs::read_to_string(&path).map_err(|e| anyhow!("{path}: {e}"))?})
            }
            "stockbit" if env == "live" => json!({"pin": prompt("Stockbit trading PIN")?}),
            _ => json!({}),
        };
        let s = ctx.settings()?;
        let db = ctx.db(&s).await?;
        let sb = SecretBox::from_env()?;
        let a = brokers::create(
            &db.pool,
            &sb,
            db.user_id,
            venue,
            env,
            &self.label,
            &currency,
            &creds,
            initial_cash,
        )
        .await?;
        println!(
            "{}",
            green(&format!(
                "created {} {} account {} ({})",
                a.venue, a.environment, a.label, a.id
            ))
        );
        Ok(0)
    }
}

#[derive(Args)]
struct BrokerEnableLive {
    /// broker account id
    id: uuid::Uuid,
}

impl RunAsyncWith<&Ctx> for BrokerEnableLive {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let s = ctx.settings()?;
        let db = ctx.db(&s).await?;
        let a = brokers::get(&db.pool, db.user_id, self.id)
            .await?
            .ok_or_else(|| anyhow!("no broker account {}", self.id))?;
        if a.environment != "live" {
            bail!(
                "only live accounts need enable-live (this one is {})",
                a.environment
            );
        }
        let user = users::find_by_id(&db.pool, db.user_id)
            .await?
            .ok_or_else(|| anyhow!("user vanished"))?;
        let pw = rpassword::prompt_password(format!("Password for {}: ", user.email))?;
        if !auth::verify_password(&user.password_hash, &pw) {
            out::err_line("wrong password");
            return Ok(1);
        }
        brokers::set_live_enabled(&db.pool, db.user_id, a.id, true).await?;
        println!(
            "{}",
            yellow(&format!(
                "live trading ENABLED for {} ({}): `kwn trade --submit` now sends real orders",
                a.label, a.id
            ))
        );
        Ok(0)
    }
}

// ---- news ----

#[derive(Args)]
pub struct NewsCmd {
    #[usage(subcommand)]
    command: NewsSub,
}

impl RunAsyncWith<&Ctx> for NewsCmd {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        self.command.run_async_with(ctx).await
    }
}

#[derive(Subcommands)]
#[usage(run_async_with)]
enum NewsSub {
    /// Fetch every news source now and store the items.
    Fetch(NewsFetch),
    /// List stored news, newest first.
    List(NewsList),
}

fn env_nonempty(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.trim().is_empty())
}

#[derive(Args)]
struct NewsFetch;

impl RunAsyncWith<&Ctx> for NewsFetch {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let s = ctx.settings()?;
        let pool = ctx.pool(&s).await?;
        let http = kawanan_app::net::http_client(s.net.proxy.as_deref())?;
        let inputs = NewsInputs {
            sources: vec![],
            symbols: s.data.symbols.clone(),
            cryptopanic_token: env_nonempty("CRYPTOPANIC_TOKEN"),
            finnhub_key: env_nonempty("FINNHUB_API_KEY"),
        };
        let r = ingest_news(&pool, &http, &inputs).await?;
        println!("fetched {} items, stored {}", r.fetched, r.stored);
        for f in &r.failed {
            println!("  {}", yellow(&format!("source failed: {f}")));
        }
        Ok(0)
    }
}

#[derive(Args)]
struct NewsList {
    /// idx | crypto | global
    #[usage(long)]
    market: Option<String>,
    #[usage(long)]
    symbol: Option<String>,
    #[usage(long, default = "20")]
    limit: i64,
}

impl RunAsyncWith<&Ctx> for NewsList {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let pool = ctx.pool(&ctx.settings()?).await?;
        let items = list_news(
            &pool,
            &NewsFilter {
                market: self.market,
                symbol: self.symbol,
                q: None,
                since: None,
                limit: Some(self.limit),
            },
        )
        .await?;
        let mut t = Table::new(&["published", "source", "market", "symbols", "title"]);
        for i in items {
            t.row(vec![
                i.published_at.format("%Y-%m-%d %H:%M").to_string(),
                i.source,
                i.market,
                i.symbols.join(","),
                truncate(&i.title, 90),
            ]);
        }
        t.print();
        Ok(0)
    }
}

// ---- calendar ----

#[derive(Args)]
pub struct CalendarCmd {
    #[usage(subcommand)]
    command: CalendarSub,
}

impl RunAsyncWith<&Ctx> for CalendarCmd {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        self.command.run_async_with(ctx).await
    }
}

#[derive(Subcommands)]
#[usage(run_async_with)]
enum CalendarSub {
    /// Fetch the economic calendar, IDX corporate actions and holidays now.
    Fetch(CalendarFetch),
    /// List stored calendar events.
    List(CalendarList),
}

#[derive(Args)]
struct CalendarFetch;

impl RunAsyncWith<&Ctx> for CalendarFetch {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let s = ctx.settings()?;
        let pool = ctx.pool(&s).await?;
        let http = kawanan_app::net::http_client(s.net.proxy.as_deref())?;
        let data_dir = env_nonempty("KWN_DATA_DIR").unwrap_or_else(|| ".kawanan".into());
        let mut inputs = CalendarInputs::new(PathBuf::from(data_dir));
        inputs.idx_watchlist = s
            .data
            .symbols
            .iter()
            .filter(|x| x.to_uppercase().ends_with(".JK"))
            .cloned()
            .collect();
        let r = ingest_calendar(&pool, &http, &inputs).await?;
        println!("fetched {} events, stored {}", r.fetched, r.stored);
        for f in &r.failed {
            println!("  {}", yellow(&format!("source failed: {f}")));
        }
        Ok(0)
    }
}

#[derive(Args)]
struct CalendarList {
    /// economic | corporate_action | holiday
    #[usage(long, choices("economic", "corporate_action", "holiday"))]
    kind: Option<String>,
    /// from date YYYY-MM-DD
    #[usage(long)]
    from: Option<String>,
    /// to date YYYY-MM-DD (inclusive)
    #[usage(long)]
    to: Option<String>,
    #[usage(long, default = "50")]
    limit: i64,
}

fn day(s: &str, end_of_day: bool) -> Result<DateTime<Utc>> {
    let d = NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map_err(|_| anyhow!("'{s}' is not a date (YYYY-MM-DD)"))?;
    let t = if end_of_day {
        d.and_hms_opt(23, 59, 59)
    } else {
        d.and_hms_opt(0, 0, 0)
    };
    Ok(t.expect("valid time").and_utc())
}

impl RunAsyncWith<&Ctx> for CalendarList {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let pool = ctx.pool(&ctx.settings()?).await?;
        let filter = CalendarFilter {
            kind: self.kind,
            region: None,
            symbol: None,
            from: self.from.as_deref().map(|d| day(d, false)).transpose()?,
            to: self.to.as_deref().map(|d| day(d, true)).transpose()?,
            impact: None,
            limit: Some(self.limit),
        };
        let mut t = Table::new(&[
            "when (UTC)",
            "kind",
            "region",
            "impact",
            "title",
            "forecast",
            "previous",
            "actual",
        ]);
        for e in list_events(&pool, &filter).await? {
            let dash =
                |o: Option<String>| o.filter(|v| !v.is_empty()).unwrap_or_else(|| "-".into());
            t.row(vec![
                e.event_at.format("%Y-%m-%d %H:%M").to_string(),
                e.kind,
                e.region,
                dash(e.impact),
                truncate(&e.title, 60),
                dash(e.forecast),
                dash(e.previous),
                dash(e.actual),
            ]);
        }
        t.print();
        Ok(0)
    }
}

// ---- stockbit ----

#[derive(Args)]
pub struct StockbitCmd {
    #[usage(subcommand)]
    command: StockbitSub,
}

impl RunAsyncWith<&Ctx> for StockbitCmd {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        self.command.run_async_with(ctx).await
    }
}

#[derive(Subcommands)]
#[usage(run_async_with)]
enum StockbitSub {
    /// Store a Stockbit session pasted on stdin (cURL, Cookie header, refresh token or credentialStorage value).
    Login(StockbitLogin),
    /// Show whether a usable session is stored.
    Status(StockbitStatus),
}

#[derive(Args)]
struct StockbitLogin;

impl RunAsyncWith<&Ctx> for StockbitLogin {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let s = ctx.settings()?;
        let db = ctx.db(&s).await?;
        let mut paste = String::new();
        std::io::stdin().read_to_string(&mut paste)?;
        if paste.trim().is_empty() {
            bail!(
                "nothing on stdin: paste a cURL command, Cookie header, refresh token or credentialStorage value"
            );
        }
        let sb = ctx.services(&s, &db)?.stockbit_any(db.user_id).await?;
        match sb.accept_session(&paste).await {
            Ok(a) => {
                println!(
                    "{}",
                    green(&format!("Stockbit session stored for {}", db.email))
                );
                print_status(&a.status);
                Ok(0)
            }
            Err(e) => {
                out::err_line(&idx::IdxError::from(e).to_string());
                Ok(1)
            }
        }
    }
}

fn print_status(s: &idx::providers::stockbit::auth::Status) {
    println!(
        "logged in: {} | renewable: {} | expired: {}",
        s.logged_in, s.renewable, s.expired
    );
    if let Some(r) = &s.reason {
        println!("{}", dim(r));
    }
}

#[derive(Args)]
struct StockbitStatus;

impl RunAsyncWith<&Ctx> for StockbitStatus {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let s = ctx.settings()?;
        let db = ctx.db(&s).await?;
        match ctx.services(&s, &db)?.stockbit(db.user_id).await? {
            Some(sb) => print_status(&sb.store().status(Utc::now().timestamp())),
            None => println!("no Stockbit session stored for {}", db.email),
        }
        Ok(0)
    }
}
