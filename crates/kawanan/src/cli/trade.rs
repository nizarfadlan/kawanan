//! `kwn trade`: preview (default) or submit one execution cycle of a frozen portfolio on a broker account.
use std::path::Path;
use std::time::Duration;

use anyhow::{Result, anyhow};
use kawanan_app::db::brokers;
use kawanan_app::exec::{ExecError, run_cycle};
use kawanan_app::repo::Repo;
use kawanan_core::backtest::portfolio::PortfolioPlan;
use serde_json::Value;
use usage_rs::{Args, RunAsyncWith};
use uuid::Uuid;

use super::Ctx;
use super::out::{self, bold, red, yellow};
use crate::server::services::TradeError;

#[derive(Args)]
pub struct Trade {
    /// portfolio id, or an immutable portfolio JSON artifact file
    pub portfolio: String,
    /// broker account id (see `kwn broker list`)
    #[usage(long)]
    pub account: Uuid,
    /// allow orders; omitted means read-only preview
    #[usage(long)]
    pub submit: bool,
    /// poll and reconcile every configured interval
    #[usage(long)]
    forever: bool,
    #[usage(long)]
    json: bool,
}

const FAILED: [&str; 5] = ["error", "unresolved", "unhedged", "failed", "runner_busy"];

/// A portfolio argument is either a stored id or an artifact file that must equal the stored artifact.
async fn portfolio_id(
    arg: &str,
    repo: &dyn Repo,
    user: Uuid,
) -> Result<std::result::Result<String, &'static str>> {
    if !Path::new(arg).is_file() {
        return Ok(Ok(arg.to_string()));
    }
    let Ok(payload) = std::fs::read_to_string(arg)
        .map_err(anyhow::Error::from)
        .and_then(|t| Ok(serde_json::from_str::<Value>(&t)?))
    else {
        return Ok(Err("Portfolio artifact is missing or invalid."));
    };
    let Ok(plan) = PortfolioPlan::from_value(&payload) else {
        return Ok(Err("Portfolio artifact is missing or invalid."));
    };
    let id = plan.id()?;
    match repo.get_portfolio(user, &id).await? {
        Some(stored) if stored == payload => Ok(Ok(id)),
        Some(_) => Ok(Err(
            "Portfolio artifact does not match the stored immutable artifact.",
        )),
        None => Ok(Err("Portfolio artifact was not produced by a stored run.")),
    }
}

impl RunAsyncWith<&Ctx> for Trade {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let s = ctx.settings()?;
        let db = ctx.db(&s).await?;
        let id = match portfolio_id(&self.portfolio, db.repo.as_ref(), db.user_id).await? {
            Ok(id) => id,
            Err(msg) => {
                out::err_line(msg);
                return Ok(1);
            }
        };
        let account = brokers::get(&db.pool, db.user_id, self.account)
            .await?
            .ok_or_else(|| anyhow!("no broker account {}", self.account))?;
        let svc = ctx.services(&s, &db)?;
        let Some(plan) = svc.exec_plan(db.user_id, &id).await? else {
            out::err_line("No stored portfolio with that id.");
            return Ok(1);
        };
        let exec = match svc.exec_ctx(db.user_id, &account).await {
            Ok(c) => c,
            Err(TradeError::Invalid(m)) => {
                out::err_line(&m);
                return Ok(1);
            }
            Err(TradeError::Other(e)) => return Err(e),
        };
        let mut last_status = String::new();
        let run = async {
            loop {
                let result = match run_cycle(&exec, &plan, self.submit).await {
                    Ok(r) => serde_json::to_value(r)?,
                    Err(ExecError::LiveNotEnabled) => {
                        out::err_line(
                            "live trading is not enabled for this account (run `kwn broker enable-live`)",
                        );
                        return Ok::<bool, anyhow::Error>(true);
                    }
                };
                last_status = result["status"].as_str().unwrap_or("").to_string();
                if self.json {
                    println!("{}", serde_json::to_string_pretty(&result)?);
                } else {
                    print_result(&result);
                }
                if !self.forever {
                    return Ok(false);
                }
                tokio::time::sleep(Duration::from_secs_f64(s.execution.poll_seconds)).await;
            }
        };
        let failed = tokio::select! {
            r = run => r?,
            _ = tokio::signal::ctrl_c() => {
                println!("\n{}", yellow("Trade polling stopped."));
                false
            }
        };
        Ok(u8::from(failed || FAILED.contains(&last_status.as_str())))
    }
}

fn print_result(r: &Value) {
    let g = |k: &str| r[k].as_str().unwrap_or("unavailable").to_string();
    println!(
        "{} {} | portfolio={} | account={} | session={}",
        bold(&g("mode")),
        g("status"),
        g("portfolio_id"),
        g("account_id"),
        g("session_date")
    );
    for o in r["orders"].as_array().into_iter().flatten() {
        println!(
            "  {} {} {} [{}]",
            o["side"].as_str().unwrap_or(""),
            o["qty"].as_str().unwrap_or(&o["qty"].to_string()),
            o["symbol"].as_str().unwrap_or(""),
            o["state"].as_str().unwrap_or("proposed")
        );
    }
    for reason in r["reasons"].as_array().into_iter().flatten() {
        println!("  {}", yellow(reason.as_str().unwrap_or("")));
    }
    if r["unresolved_risk"]
        .as_array()
        .is_some_and(|a| !a.is_empty())
    {
        println!(
            "  {}",
            red(&format!("unresolved risk: {}", r["unresolved_risk"]))
        );
    }
}
