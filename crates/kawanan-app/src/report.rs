//! Human report (Markdown) + machine hand-off files (JSON) for trading bots (port of `report.py`).
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use chrono::Utc;
use kawanan_core::research::analyst::brief_markdown;
use serde_json::{Value, json};

pub const DISCLAIMER: &str = "_Research output, not financial advice. Backtests are hypothetical and past performance does not guarantee future results. Paper-trade before risking capital._";

/// Everything a report needs; all rows are `Evaluation::to_dict()` values.
pub struct ReportInput<'a> {
    pub run_id: i64,
    /// `provider, model, source, interval, fee_bps, slippage_bps, oos_fraction`
    pub header: &'a Value,
    pub briefs: &'a [Value],
    pub winners: &'a [Value],
    pub near_misses: &'a [Value],
    /// `tested, seconds, passed, status`
    pub stats: &'a Value,
    pub pair_winners: &'a [Value],
    /// `{plan, evaluation}`
    pub portfolio: Option<&'a Value>,
    pub news_reports: &'a [Value],
}

fn f(v: &Value, path: &[&str]) -> f64 {
    path.iter().fold(v, |v, k| &v[*k]).as_f64().unwrap_or(0.0)
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn pct(x: f64) -> String {
    format!("{:+.1}%", x * 100.0)
}

fn pos(p: i64) -> &'static str {
    match p {
        1 => "LONG",
        -1 => "SHORT",
        _ => "FLAT",
    }
}

fn r(x: f64, digits: i32) -> f64 {
    let m = 10f64.powi(digits);
    (x * m).round() / m
}

pub fn winners_payload(
    winners: &[Value],
    settings_summary: &Value,
    pair_winners: &[Value],
    portfolio: Option<&Value>,
    news_reports: &[Value],
) -> Value {
    let strategies: Vec<Value> = winners
        .iter()
        .map(|w| {
            let rules: serde_json::Map<String, Value> = [
                "entry_long",
                "exit_long",
                "entry_short",
                "exit_short",
                "stop_loss",
                "take_profit",
                "max_hold_bars",
            ]
            .iter()
            .map(|k| (k.to_string(), w["spec"][*k].clone()))
            .collect();
            json!({
                "id": w["id"], "symbol": w["symbol"], "name": w["name"], "agent": w["agent"],
                "rules": rules,
                "thesis": w["spec"]["thesis"].as_str().unwrap_or(""),
                "signal_now": pos(w["next_position"].as_i64().unwrap_or(0)),
                "metrics": {
                    "sharpe_in_sample": r(f(w, &["in_sample", "sharpe"]), 3),
                    "sharpe_out_of_sample": r(f(w, &["out_of_sample", "sharpe"]), 3),
                    "deflated_sharpe": r(f(w, &["dsr"]), 3),
                    "cagr": r(f(w, &["full", "cagr"]), 4),
                    "max_drawdown": r(f(w, &["full", "max_drawdown"]), 4),
                    "trades": w["full"]["trades"],
                    "win_rate": r(f(w, &["full", "win_rate"]), 3),
                    "walk_forward_positive": r(f(w, &["wf_positive"]), 3),
                },
                "score": r(f(w, &["score"]), 4),
                "variants": w.get("variants").cloned().unwrap_or(json!(1)),
            })
        })
        .collect();
    let pairs: Vec<Value> = pair_winners
        .iter()
        .map(|row| {
            json!({
                "id": row["id"],
                "symbols": s(row, "symbol").split('/').collect::<Vec<_>>(),
                "name": row["name"], "agent": row["agent"], "spec": row["spec"],
                "metrics": {
                    "sharpe_in_sample": row["in_sample"]["sharpe"],
                    "sharpe_out_of_sample": row["out_of_sample"]["sharpe"],
                    "cpcv_median_sharpe": row["cpcv_median_sharpe"],
                    "cpcv_positive_paths": row["cpcv_positive_paths"],
                },
                "score": row["score"],
            })
        })
        .collect();
    json!({
        "generated_at": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "engine": "kawanan",
        "settings": settings_summary,
        "strategies": strategies,
        "pair_strategies": pairs,
        "portfolio": portfolio,
        "news": news_reports,
    })
}

pub fn render_markdown(i: &ReportInput<'_>) -> String {
    let (winners, stats) = (i.winners, i.stats);
    let mut md: Vec<String> = vec![
        format!("# Strategy Hunt #{}", i.run_id),
        String::new(),
        format!(
            "**Model:** `{}` | **Data:** {} {} | **Tested:** {} strategies | **Passed the gate:** {} ({} distinct ideas) | **Time:** {:.1}s",
            s(i.header, "model"),
            s(i.header, "source"),
            s(i.header, "interval"),
            stats["tested"].as_i64().unwrap_or(0),
            stats["passed"].as_i64().unwrap_or(winners.len() as i64),
            winners.len(),
            f(stats, &["seconds"]),
        ),
        String::new(),
        "## Live market research".into(),
    ];
    for b in i.briefs {
        md.push(format!("{}\n", brief_markdown(b)));
    }
    md.push("## Winners (passed every robustness test)".into());
    if !winners.is_empty() {
        md.extend([
            String::new(),
            "One row per independent idea (best variant shown; *variants* = how many correlated versions also passed).".into(),
            String::new(),
            "| # | Symbol | Strategy | Agent | Sharpe IS | Sharpe OOS | DSR | CAGR | Max DD | Trades | Variants | Signal now |".into(),
            "|---|---|---|---|---|---|---|---|---|---|---|---|".into(),
        ]);
        for (n, w) in winners.iter().enumerate() {
            md.push(format!(
                "| {} | {} | {} | {} | {:.2} | {:.2} | {:.2} | {} | {:.1}% | {} | {} | {} |",
                n + 1,
                s(w, "symbol"),
                s(w, "name"),
                s(w, "agent"),
                f(w, &["in_sample", "sharpe"]),
                f(w, &["out_of_sample", "sharpe"]),
                f(w, &["dsr"]),
                pct(f(w, &["full", "cagr"])),
                f(w, &["full", "max_drawdown"]) * 100.0,
                w["full"]["trades"],
                w.get("variants").and_then(Value::as_i64).unwrap_or(1),
                pos(w["next_position"].as_i64().unwrap_or(0)),
            ));
        }
        md.push(String::new());
        for w in winners.iter().take(10) {
            let spec = &w["spec"];
            md.extend([
                format!("### {} ({})", s(w, "name"), s(w, "symbol")),
                format!("> {}", s(spec, "thesis")),
                String::new(),
                "```".into(),
            ]);
            for k in ["entry_long", "exit_long", "entry_short", "exit_short"] {
                if let Some(rule) = spec[k].as_str().filter(|r| !r.is_empty()) {
                    md.push(format!("{k:12}: {rule}"));
                }
            }
            for k in ["stop_loss", "take_profit", "max_hold_bars"] {
                if spec[k].as_f64().is_some_and(|x| x != 0.0) {
                    md.push(format!("{k:12}: {}", spec[k]));
                }
            }
            md.extend(["```".into(), String::new()]);
        }
    } else if i.pair_winners.is_empty() {
        md.extend([
            String::new(),
            "No strategy survived the gate this cycle. That is the gate doing its job - the swarm keeps hunting. Try more generations, more symbols or a stronger model.".into(),
            String::new(),
        ]);
    }
    if !i.pair_winners.is_empty() {
        md.extend([
            "## Pair strategies (passed every robustness test)".into(),
            String::new(),
            "| Pair | Strategy | Agent | Sharpe IS | Sharpe OOS | CPCV median | Positive paths |"
                .into(),
            "|---|---|---|---:|---:|---:|---:|".into(),
        ]);
        for row in i.pair_winners {
            md.push(format!(
                "| {} | {} | {} | {:.2} | {:.2} | {:.2} | {:.0}% |",
                s(row, "symbol"),
                s(row, "name"),
                s(row, "agent"),
                f(row, &["in_sample", "sharpe"]),
                f(row, &["out_of_sample", "sharpe"]),
                f(row, &["cpcv_median_sharpe"]),
                f(row, &["cpcv_positive_paths"]) * 100.0,
            ));
        }
        md.push(String::new());
    }
    if let Some(p) = i.portfolio {
        let plan = &p["plan"];
        let holdout = &plan["validation"]["final_holdout"];
        md.extend([
            "## Frozen portfolio".into(),
            String::new(),
            format!(
                "- Plan: `{}`; eligible: **{}**; final holdout: **{}**.",
                s(plan, "id"),
                if plan["eligible"].as_bool().unwrap_or(false) {
                    "True"
                } else {
                    "False"
                },
                holdout["status"].as_str().unwrap_or("unavailable"),
            ),
            format!("- Targets: `{}`", plan["target_weights"]),
            String::new(),
        ]);
    }
    if !i.news_reports.is_empty() {
        md.extend([
            "## Current news commentary (not used for selection or eligibility)".into(),
            String::new(),
            "| Symbol | Status | Score | Confidence | Articles | Summary |".into(),
            "|---|---|---:|---:|---|---|".into(),
        ]);
        for row in i.news_reports {
            let ids: Vec<&str> = row["article_ids"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            md.push(format!(
                "| {} | {} | {} | {:.0}% | {} | {} |",
                s(row, "symbol"),
                s(row, "status"),
                row["score"]
                    .as_f64()
                    .map_or("—".to_string(), |x| x.to_string()),
                f(row, &["confidence"]) * 100.0,
                if ids.is_empty() {
                    "—".to_string()
                } else {
                    ids.join(", ")
                },
                s(row, "summary"),
            ));
        }
        md.push(String::new());
    }
    if !i.near_misses.is_empty() {
        md.extend([
            "## Near misses (why they were rejected)".into(),
            String::new(),
        ]);
        for w in i.near_misses.iter().take(8) {
            let reasons: Vec<&str> = w["reasons"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).take(3).collect())
                .unwrap_or_default();
            md.push(format!(
                "- **{}** ({}, OOS Sharpe {:.2}): {}",
                s(w, "name"),
                s(w, "symbol"),
                f(w, &["out_of_sample", "sharpe"]),
                reasons.join("; ")
            ));
        }
        md.push(String::new());
    }
    md.extend([String::new(), DISCLAIMER.into(), String::new()]);
    md.join("\n")
}

/// Writes `run_NNNN.md`, `winners_latest.json`, `winners_run_NNNN.json` and, with a portfolio, the
/// immutable `portfolio_<id>.json` (+ `portfolio_latest.json` when the run status is `ok`).
/// Returns `(markdown path, json path, markdown text)`.
pub fn write_reports(dir: &Path, i: &ReportInput<'_>) -> Result<(PathBuf, PathBuf, String)> {
    std::fs::create_dir_all(dir)?;
    let md = render_markdown(i);
    let md_path = dir.join(format!("run_{:04}.md", i.run_id));
    std::fs::write(&md_path, &md)?;
    let payload = winners_payload(
        i.winners,
        i.header,
        i.pair_winners,
        i.portfolio,
        i.news_reports,
    );
    let encoded = serde_json::to_string_pretty(&payload)?;
    let json_path = dir.join("winners_latest.json");
    std::fs::write(&json_path, &encoded)?;
    std::fs::write(
        dir.join(format!("winners_run_{:04}.json", i.run_id)),
        &encoded,
    )?;
    if let Some(p) = i.portfolio {
        let plan = &p["plan"];
        let encoded_plan = serde_json::to_string_pretty(plan)?;
        let immutable = dir.join(format!("portfolio_{}.json", s(plan, "id")));
        match std::fs::read_to_string(&immutable) {
            Ok(existing) if existing != encoded_plan => bail!(
                "Frozen portfolio artifact {} cannot be changed",
                immutable.file_name().unwrap_or_default().to_string_lossy()
            ),
            Ok(_) => {}
            Err(_) => std::fs::write(&immutable, &encoded_plan)?,
        }
        if i.stats["status"].as_str().unwrap_or("ok") == "ok" {
            std::fs::write(dir.join("portfolio_latest.json"), &encoded_plan)?;
        }
    }
    Ok((md_path, json_path, md))
}
