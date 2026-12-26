//! Shared result rendering: winners tables, the cycle summary and the banner.
use kawanan_app::pipeline::CycleResult;
use serde_json::Value;

use super::out::{self, Table, bold, dim, magenta, truncate, yellow};

pub fn banner() -> String {
    magenta(
        r"
 _  __                                       
| |/ /__ ___      ____ _ _ __   __ _ _ __    
| ' // _` \ \ /\ / / _` | '_ \ / _` | '_ \   
| . \ (_| |\ V  V / (_| | | | | (_| | | | |  
|_|\_\__,_| \_/\_/ \__,_|_| |_|\__,_|_| |_|  
       an AI quant swarm for crypto and IDX
",
    )
}

pub const LEGEND: &str = "SR = Sharpe ratio | in/out = inner development validation | DSR = Deflated Sharpe | Var = correlated variants | final holdout is a separate portfolio replay";

fn f(v: &Value, path: &[&str]) -> f64 {
    path.iter().fold(v, |v, k| &v[*k]).as_f64().unwrap_or(0.0)
}

/// `rows` are `Evaluation::to_dict()` values (a leaderboard row's `result` has the same shape).
pub fn winners_table(rows: &[Value], title: &str) -> Table {
    let mut t = Table::new(&[
        "#", "Symbol", "Strategy", "Agent", "SR in", "SR out", "DSR", "CAGR", "MaxDD", "Trades",
        "Var", "Signal",
    ])
    .title(title)
    .right(&[0, 4, 5, 6, 7, 8, 9, 10]);
    for (i, r) in rows.iter().enumerate() {
        t.row(vec![
            (i + 1).to_string(),
            r["symbol"].as_str().unwrap_or("").to_string(),
            truncate(r["name"].as_str().unwrap_or(""), 32),
            truncate(r["agent"].as_str().unwrap_or(""), 14),
            format!("{:.2}", f(r, &["in_sample", "sharpe"])),
            bold(&format!("{:.2}", f(r, &["out_of_sample", "sharpe"]))),
            format!("{:.2}", f(r, &["dsr"])),
            format!("{:+.1}%", f(r, &["full", "cagr"]) * 100.0),
            format!("{:.0}%", f(r, &["full", "max_drawdown"]) * 100.0),
            format!("{}", f(r, &["full", "trades"]) as i64),
            r["variants"].as_i64().unwrap_or(1).to_string(),
            out::pos(r["next_position"].as_i64().unwrap_or(0)),
        ]);
    }
    t
}

pub fn print_cycle(cyc: &CycleResult) {
    let distinct = cyc.distinct_winners();
    let singles: Vec<Value> = distinct
        .iter()
        .filter(|w| w.strategy.kind() == "single")
        .map(|w| w.to_dict())
        .collect();
    let pairs: Vec<_> = distinct
        .iter()
        .filter(|w| w.strategy.kind() == "pair")
        .collect();
    println!();
    if !singles.is_empty() {
        let title = format!(
            "WINNERS: {} of {} strategies survived every development check ({} distinct single ideas)",
            cyc.winners().len(),
            cyc.tested(),
            singles.len()
        );
        winners_table(&singles[..singles.len().min(15)], &title).print();
        println!("{}", dim(LEGEND));
    } else if pairs.is_empty() {
        println!(
            "{}",
            yellow(&format!(
                "0 of {} strategies survived the development gate this cycle.\nNo strategy or pair passed every check.",
                cyc.tested()
            ))
        );
    }
    if !pairs.is_empty() {
        let mut t = Table::new(&[
            "Pair",
            "Strategy",
            "Sharpe dev OOS",
            "CPCV median",
            "Positive paths",
            "Next-open leg targets",
        ])
        .title(format!("PAIR WINNERS: {} distinct ideas", pairs.len()));
        for ev in &pairs {
            let targets = ev
                .target_weights
                .iter()
                .map(|(s, w)| format!("{s} {:+.1}%", w * 100.0))
                .collect::<Vec<_>>()
                .join(", ");
            t.row(vec![
                ev.symbol.clone(),
                ev.strategy.name().to_string(),
                format!("{:.2}", ev.out_of_sample.as_ref().map_or(0.0, |s| s.sharpe)),
                format!("{:.2}", ev.cpcv_median_sharpe.unwrap_or(0.0)),
                format!("{:.0}%", ev.cpcv_positive_paths.unwrap_or(0.0) * 100.0),
                if targets.is_empty() {
                    "none".into()
                } else {
                    targets
                },
            ]);
        }
        t.print();
        println!(
            "{}",
            dim(
                "Pair legs are shown as weights; the single-instrument signal table does not represent them."
            )
        );
    }
    if let Some(plan) = &cyc.portfolio_plan {
        let holdout = plan.validation["final_holdout"]["status"]
            .as_str()
            .unwrap_or("unavailable");
        println!(
            "{}",
            dim(&format!(
                "portfolio {} | eligible={} | holdout={holdout}",
                plan.id().unwrap_or_default(),
                plan.eligible
            ))
        );
    }
    let path =
        |p: &Option<std::path::PathBuf>| p.as_ref().map_or("-".into(), |p| p.display().to_string());
    println!(
        "{}",
        dim(&format!(
            "report: {} | bot hand-off: {} | {:.1}s",
            path(&cyc.report_md),
            path(&cyc.report_json),
            cyc.seconds
        ))
    );
}
