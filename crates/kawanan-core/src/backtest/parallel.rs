//! Parallel evaluation: one shared indicator cache, rayon fan-out across strategies.
use rayon::prelude::*;

use super::evaluate::{Evaluation, evaluate_strategy};
use super::types::BacktestConfig;
use crate::bars::Bars;
use crate::dsl::Evaluator;
use crate::dsl::strategy::Strategy;

/// `workers == 0` uses rayon's default pool, `1` runs serially, otherwise a pool of that size.
/// Results keep the input order.
pub fn evaluate_many(
    bars: &Bars,
    strategies: &[Strategy],
    cfg: &BacktestConfig,
    ppy: f64,
    workers: usize,
    evaluator: Option<&Evaluator>,
) -> Vec<Evaluation> {
    let local;
    let ev = match evaluator {
        Some(e) => e,
        None => {
            local = Evaluator::new(bars);
            &local
        }
    };
    let run = |s: &Strategy| evaluate_strategy(bars, s, cfg, ppy, Some(ev));
    match workers {
        1 => strategies.iter().map(run).collect(),
        0 => strategies.par_iter().map(run).collect(),
        n => match rayon::ThreadPoolBuilder::new().num_threads(n).build() {
            Ok(pool) => pool.install(|| strategies.par_iter().map(run).collect()),
            Err(_) => strategies.iter().map(run).collect(),
        },
    }
}
