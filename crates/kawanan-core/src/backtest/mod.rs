//! Backtesting, robustness gate and portfolio construction.
pub mod cv;
pub mod engine;
pub mod evaluate;
pub mod gate;
pub mod metrics;
pub mod num;
pub mod pairs;
pub mod parallel;
pub mod portfolio;
pub mod sizing;
pub mod types;

pub use engine::{BacktestResult, run_backtest};
pub use evaluate::{Evaluation, evaluate_strategy};
pub use gate::{apply_gate, distinct};
pub use parallel::evaluate_many;
pub use types::{
    AnyStrategy, BacktestConfig, BtError, GateConfig, PairStrategy, PortfolioConfig, SizingMode,
    parse_strategy,
};
