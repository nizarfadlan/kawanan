//! Strategy DSL: expression language, indicators and the strategy spec.
pub mod eval;
pub mod indicators;
pub mod parse;
pub mod strategy;

/// Python-name alias (`dsl.expr`): parser + evaluator in one namespace.
pub mod expr {
    pub use super::eval::{Evaluator, FUNCTIONS, FnSpec, Val, isclose, lookup, reference};
    pub use super::parse::{
        ExprError, MAX_CALLS, MAX_EXPR_LEN, MAX_PERIOD, VARIABLES, max_lookback, parse,
    };
}

pub use expr::{Evaluator, ExprError, Val, max_lookback, parse, reference};
pub use strategy::{RULE_FIELDS, STRATEGY_JSON_SCHEMA_HINT, Strategy};
