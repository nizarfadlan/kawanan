//! Order execution: venue brokers, session calendars, the fail-closed executor and its state store.

pub mod ajaib;
pub mod binance;
pub mod broker;
pub mod calendar;
pub mod crypto;
pub mod executor;
pub mod market;
pub mod paper;
#[cfg(feature = "stockbit-trading")]
pub mod stockbit;
pub mod store;
pub mod types;

pub use broker::{Broker, Clock, MarketData, SystemClock};
pub use calendar::{CryptoCalendar, IdxCalendar, MarketCalendar, SessionState};
pub use executor::{
    ExecCtx, ExecError, ExecParams, ExecPlan, ExecResult, PlanSource, Targets, run_cycle,
};
pub use store::{ExecStore, MemExecStore};
pub use types::*;
