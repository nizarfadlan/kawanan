//! Live hunt events: the panels `tui.py` shows, consumed by the TUI and the SSE endpoint alike.
use serde::Serialize;
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

/// Gate funnel stages, in `counts` order after the leading "tested" total.
pub const GATE_STAGES: [&str; 8] = [
    "trades",
    "sharpe_is",
    "sharpe_oos",
    "drawdown",
    "walk_forward",
    "cost_stress",
    "cpcv",
    "deflated_sharpe",
];

#[derive(Debug, Clone, Serialize, ToSchema)]
#[serde(tag = "type")]
pub enum HuntEvent {
    RunStarted {
        run_id: i64,
        symbols: Vec<String>,
    },
    MarketTick {
        symbol: String,
        price: f64,
        ts: i64,
    },
    /// `state`: `running | done | error`.
    AgentState {
        symbol: String,
        agent: String,
        state: String,
        ideas: u32,
        latest: Option<String>,
    },
    Evaluated {
        symbol: String,
        strategy_id: String,
        name: String,
        passed: bool,
        sharpe_is: f64,
        sharpe_oos: f64,
        dsr: f64,
        reason: Option<String>,
    },
    /// `[tested, then the survivors after each of GATE_STAGES]`.
    GateFunnel {
        symbol: String,
        counts: [u32; 9],
    },
    Winner {
        symbol: String,
        strategy_id: String,
        name: String,
        score: f64,
    },
    Brief {
        symbol: String,
        #[schema(value_type = Object)]
        brief: Value,
    },
    RunFinished {
        run_id: i64,
        status: String,
        tested: u32,
        winners: u32,
    },
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UserEvent {
    pub user_id: Uuid,
    pub hunt_id: Option<Uuid>,
    pub event: HuntEvent,
}

pub type EventSender = tokio::sync::broadcast::Sender<UserEvent>;
