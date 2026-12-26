//! Commands over the stored research: leaderboard, signals, portfolio, export.
use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Result, anyhow};
use chrono::DateTime;
use kawanan_app::repo::Repo;
use kawanan_app::report::winners_payload;
use kawanan_core::backtest::evaluate::signal_only;
use kawanan_core::backtest::portfolio::PortfolioPlan;
use kawanan_core::dsl::Strategy;
use serde_json::{Value, json};
use usage_rs::{Args, RunAsyncWith};

use super::out::{self, Table, bold, dim, green};
use super::print::{LEGEND, winners_table};
use super::{Ctx, Market};

#[derive(Args)]
pub struct Leaderboard {
    /// rows
    #[usage(long, default = "20")]
    top: i64,
    #[usage(long)]
    symbol: Option<String>,
    /// include rejected strategies
    #[usage(long)]
    all: bool,
}

impl RunAsyncWith<&Ctx> for Leaderboard {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let s = ctx.settings()?;
        let db = ctx.db(&s).await?;
        let rows = db
            .repo
            .leaderboard(db.user_id, self.top, self.symbol.as_deref(), !self.all)
            .await?;
        let (tested, winners) = db.repo.counts(db.user_id).await?;
        let results: Vec<Value> = rows.into_iter().map(|r| r.result).collect();
        winners_table(
            &results,
            &format!("Leaderboard - {winners} winners / {tested} strategies tested"),
        )
        .print();
        println!("{}", dim(LEGEND));
        Ok(0)
    }
}

#[derive(Args)]
pub struct Signals {
    #[usage(long, default = "10")]
    top: i64,
    #[usage(long)]
    json: bool,
}

impl RunAsyncWith<&Ctx> for Signals {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let s = ctx.settings()?;
        let db = ctx.db(&s).await?;
        let rows = db
            .repo
            .leaderboard(db.user_id, self.top, None, true)
            .await?;
        let market = Market {
            cache: db.repo.clone(),
            env: ctx.data_env(&s, Some(&db)).await?,
        };
        let ppy = s.data.periods_per_year();
        let mut bars_by_symbol = HashMap::new();
        let mut out_rows = vec![];
        for r in &rows {
            if !bars_by_symbol.contains_key(&r.symbol) {
                match market.load(&s, &r.symbol).await {
                    Ok(b) => bars_by_symbol.insert(r.symbol.clone(), b),
                    Err(code) => return Ok(code),
                };
            }
            let bars = &bars_by_symbol[&r.symbol];
            let strategy = Strategy::from_value(&r.spec).map_err(|e| anyhow!("{}: {e}", r.id))?;
            let sig = signal_only(bars, &strategy, &s.backtest, ppy)
                .map_err(|e| anyhow!("{}: {}", r.id, e.typed()))?;
            let word = |p: i8| match p {
                1 => "LONG",
                -1 => "SHORT",
                _ => "FLAT",
            };
            out_rows.push(json!({
                "id": r.id,
                "symbol": r.symbol,
                "name": r.name,
                "as_of": bars.ts.last().and_then(|t| DateTime::from_timestamp_millis(*t)).map(|d| d.format("%Y-%m-%d").to_string()),
                "holding": word(sig.current_position),
                "next_open": word(sig.next_position),
                "target_weight": sig.target_weights.get(&r.symbol).copied().unwrap_or(0.0),
                "last_price": bars.close.last().copied().unwrap_or(f64::NAN),
            }));
        }
        if self.json {
            println!("{}", serde_json::to_string_pretty(&out_rows)?);
            return Ok(0);
        }
        let mut t = Table::new(&[
            "Symbol",
            "Strategy",
            "As of",
            "Holding",
            "Target next open",
            "Last price",
        ])
        .title("Live signals from winning strategies")
        .right(&[5]);
        for o in &out_rows {
            let g = |k: &str| o[k].as_str().unwrap_or("").to_string();
            t.row(vec![
                g("symbol"),
                out::truncate(&g("name"), 50),
                g("as_of"),
                g("holding"),
                bold(&g("next_open")),
                format!("{:.4}", o["last_price"].as_f64().unwrap_or(f64::NAN)),
            ]);
        }
        t.print();
        Ok(0)
    }
}

#[derive(Args)]
pub struct Portfolio {
    #[usage(long)]
    run_id: Option<i64>,
    #[usage(long)]
    json: bool,
}

impl RunAsyncWith<&Ctx> for Portfolio {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        if self.run_id.is_some_and(|r| r < 1) {
            out::err_line("--run-id must be at least 1");
            return Ok(2);
        }
        let s = ctx.settings()?;
        let db = ctx.db(&s).await?;
        let Some(payload) = db.repo.latest_portfolio(db.user_id, self.run_id).await? else {
            out::err_line("No successful frozen portfolio found for that run.");
            return Ok(1);
        };
        let Ok(plan) = PortfolioPlan::from_value(&payload) else {
            out::err_line("Stored portfolio artifact is invalid.");
            return Ok(1);
        };
        if self.json {
            println!("{}", serde_json::to_string_pretty(&plan.to_dict()?)?);
            return Ok(0);
        }
        let mut t = Table::new(&["Symbol / pair", "Strategy", "Capital weight"])
            .title(format!("Frozen portfolio {}", plan.id()?))
            .right(&[2]);
        for m in &plan.strategies {
            t.row(vec![
                m.symbol.clone(),
                m.spec["name"].as_str().unwrap_or("").to_string(),
                format!(
                    "{:.2}%",
                    plan.capital_weights.get(&m.key).copied().unwrap_or(0.0) * 100.0
                ),
            ]);
        }
        if plan.strategies.is_empty() {
            t.row(vec!["—".into(), "cash".into(), "0.00%".into()]);
        }
        t.print();
        let holdout = plan.validation["final_holdout"]["status"]
            .as_str()
            .unwrap_or("unavailable");
        println!(
            "run={} | eligible={} | holdout={holdout}",
            plan.run_id.map_or("-".into(), |r| r.to_string()),
            plan.eligible
        );
        Ok(0)
    }
}

#[derive(Args)]
pub struct Export {
    /// output file
    #[usage(arg, default = "winners.json")]
    path: PathBuf,
    #[usage(long, default = "50")]
    top: i64,
}

impl RunAsyncWith<&Ctx> for Export {
    type Output = Result<u8>;
    async fn run_async_with(self, ctx: &Ctx) -> Self::Output {
        let s = ctx.settings()?;
        let db = ctx.db(&s).await?;
        let rows: Vec<Value> = db
            .repo
            .leaderboard(db.user_id, self.top, None, true)
            .await?
            .into_iter()
            .map(|r| r.result)
            .collect();
        let payload = winners_payload(
            &rows,
            &json!({"source": s.data.source.as_str(), "interval": s.data.interval}),
            &[],
            None,
            &[],
        );
        std::fs::write(&self.path, serde_json::to_string_pretty(&payload)?)?;
        println!(
            "{}",
            green(&format!(
                "Exported {} strategies -> {}",
                rows.len(),
                self.path.display()
            ))
        );
        Ok(0)
    }
}
