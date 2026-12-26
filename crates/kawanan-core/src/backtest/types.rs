//! Shared types: errors, configs (`config.py` backtest/gate/portfolio sections) and `strategy_types.py`.
use crate::dsl::strategy::Strategy;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};
use std::fmt;

use super::num::py_dumps_sorted;

/// Python-style exception: `kind` is the exception class name that `Evaluation.error` prefixes.
#[derive(Debug, Clone, PartialEq)]
pub struct BtError {
    pub kind: &'static str,
    pub msg: String,
}

impl BtError {
    pub fn value(msg: impl Into<String>) -> Self {
        BtError {
            kind: "ValueError",
            msg: msg.into(),
        }
    }
    pub fn key(msg: impl Into<String>) -> Self {
        BtError {
            kind: "KeyError",
            msg: msg.into(),
        }
    }
    pub fn expr(e: impl fmt::Display) -> Self {
        BtError {
            kind: "ExprError",
            msg: e.to_string(),
        }
    }
    /// `f"{type(e).__name__}: {e}"`
    pub fn typed(&self) -> String {
        format!("{}: {}", self.kind, self.msg)
    }
}

impl fmt::Display for BtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for BtError {}
pub type Result<T, E = BtError> = std::result::Result<T, E>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SizingMode {
    Unit,
    VolatilityTarget,
    FractionalKelly,
}

impl SizingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            SizingMode::Unit => "unit",
            SizingMode::VolatilityTarget => "volatility_target",
            SizingMode::FractionalKelly => "fractional_kelly",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortfolioSizingMode {
    VolatilityTarget,
    FractionalKelly,
}

fn comb(n: usize, k: usize) -> usize {
    let k = k.min(n - k.min(n));
    (0..k).fold(1usize, |acc, i| acc * (n - i) / (i + 1))
}

pub fn math_comb(n: usize, k: usize) -> usize {
    if k > n { 0 } else { comb(n, k) }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BacktestConfig {
    pub fee_bps: f64,
    pub slippage_bps: f64,
    pub allow_short: bool,
    pub oos_fraction: f64,
    pub wf_folds: usize,
    pub sizing_mode: SizingMode,
    pub target_annual_vol: f64,
    pub volatility_lookback: usize,
    pub kelly_fraction: f64,
    pub max_exposure: f64,
    pub final_holdout_fraction: f64,
    pub cpcv_groups: usize,
    pub cpcv_test_groups: usize,
    pub cpcv_embargo_fraction: f64,
}

impl Default for BacktestConfig {
    fn default() -> Self {
        BacktestConfig {
            fee_bps: 5.0,
            slippage_bps: 5.0,
            allow_short: true,
            oos_fraction: 0.30,
            wf_folds: 5,
            sizing_mode: SizingMode::Unit,
            target_annual_vol: 0.10,
            volatility_lookback: 20,
            kelly_fraction: 0.25,
            max_exposure: 1.0,
            final_holdout_fraction: 0.20,
            cpcv_groups: 6,
            cpcv_test_groups: 2,
            cpcv_embargo_fraction: 0.01,
        }
    }
}

impl BacktestConfig {
    pub fn cost(&self) -> f64 {
        (self.fee_bps + self.slippage_bps) / 1e4
    }

    pub fn validate(&self) -> std::result::Result<(), String> {
        let finite = [
            self.fee_bps,
            self.slippage_bps,
            self.oos_fraction,
            self.target_annual_vol,
            self.kelly_fraction,
            self.max_exposure,
            self.final_holdout_fraction,
            self.cpcv_embargo_fraction,
        ];
        if !finite.iter().all(|v| v.is_finite()) {
            return Err("backtest numeric settings must be finite".into());
        }
        if self.fee_bps < 0.0 || self.slippage_bps < 0.0 {
            return Err("fees and slippage must be nonnegative".into());
        }
        if !(0.0 < self.oos_fraction && self.oos_fraction < 1.0)
            || !(0.0 < self.final_holdout_fraction && self.final_holdout_fraction < 1.0)
        {
            return Err("validation and holdout fractions must be between 0 and 1".into());
        }
        if self.target_annual_vol <= 0.0 || self.volatility_lookback < 2 {
            return Err(
                "target_annual_vol must be positive and volatility_lookback at least 2".into(),
            );
        }
        if !(0.0..=1.0).contains(&self.kelly_fraction)
            || !(0.0 < self.max_exposure && self.max_exposure <= 1.0)
        {
            return Err("kelly_fraction must be in [0, 1] and max_exposure in (0, 1]".into());
        }
        if self.wf_folds < 2 || self.cpcv_groups < 3 {
            return Err("walk-forward needs at least 2 folds and CPCV at least 3 groups".into());
        }
        if !(1 <= self.cpcv_test_groups && self.cpcv_test_groups < self.cpcv_groups) {
            return Err("cpcv_test_groups must be between 1 and cpcv_groups - 1".into());
        }
        if math_comb(self.cpcv_groups, self.cpcv_test_groups) > 45 {
            return Err("CPCV supports at most 45 test-group combinations".into());
        }
        if !(0.0..1.0).contains(&self.cpcv_embargo_fraction) {
            return Err("cpcv_embargo_fraction must be in [0, 1)".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GateConfig {
    pub min_trades: i64,
    pub min_sharpe_is: f64,
    pub min_sharpe_oos: f64,
    pub max_drawdown: f64,
    pub min_wf_positive: f64,
    pub min_dsr: f64,
    pub min_stress_sharpe: f64,
    pub min_cpcv_median_sharpe: f64,
    pub min_cpcv_positive_paths: f64,
}

impl Default for GateConfig {
    fn default() -> Self {
        GateConfig {
            min_trades: 20,
            min_sharpe_is: 0.5,
            min_sharpe_oos: 0.5,
            max_drawdown: 0.35,
            min_wf_positive: 0.6,
            min_dsr: 0.90,
            min_stress_sharpe: 0.25,
            min_cpcv_median_sharpe: 0.0,
            min_cpcv_positive_paths: 0.60,
        }
    }
}

impl GateConfig {
    pub fn validate(&self) -> std::result::Result<(), String> {
        let values = [
            self.min_sharpe_is,
            self.min_sharpe_oos,
            self.max_drawdown,
            self.min_wf_positive,
            self.min_dsr,
            self.min_stress_sharpe,
            self.min_cpcv_median_sharpe,
            self.min_cpcv_positive_paths,
        ];
        if !values.iter().all(|v| v.is_finite()) {
            return Err("gate thresholds must be finite".into());
        }
        if self.min_trades < 0 || self.max_drawdown < 0.0 {
            return Err("min_trades and max_drawdown must be nonnegative".into());
        }
        if [
            self.min_wf_positive,
            self.min_dsr,
            self.min_cpcv_positive_paths,
        ]
        .iter()
        .any(|v| !(0.0..=1.0).contains(v))
        {
            return Err("gate fractions must be in [0, 1]".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PortfolioConfig {
    pub max_strategies: usize,
    pub max_abs_correlation: f64,
    pub min_overlap_bars: usize,
    pub sizing_mode: PortfolioSizingMode,
    pub target_annual_vol: f64,
    pub kelly_fraction: f64,
    pub max_gross_exposure: f64,
    pub max_symbol_exposure: f64,
    pub pairs: Vec<PairStrategy>,
}

impl Default for PortfolioConfig {
    fn default() -> Self {
        PortfolioConfig {
            max_strategies: 10,
            max_abs_correlation: 0.70,
            min_overlap_bars: 60,
            sizing_mode: PortfolioSizingMode::FractionalKelly,
            target_annual_vol: 0.10,
            kelly_fraction: 0.25,
            max_gross_exposure: 0.50,
            max_symbol_exposure: 0.10,
            pairs: Vec::new(),
        }
    }
}

impl PortfolioConfig {
    pub fn validate(&self) -> std::result::Result<(), String> {
        let values = [
            self.max_abs_correlation,
            self.target_annual_vol,
            self.kelly_fraction,
            self.max_gross_exposure,
            self.max_symbol_exposure,
        ];
        if !values.iter().all(|v| v.is_finite()) {
            return Err("portfolio settings must be finite".into());
        }
        if self.max_strategies < 1 || self.min_overlap_bars < 2 {
            return Err("max_strategies must be positive and min_overlap_bars at least 2".into());
        }
        if !(0.0..=1.0).contains(&self.max_abs_correlation) || self.target_annual_vol <= 0.0 {
            return Err("correlation must be in [0, 1] and target_annual_vol positive".into());
        }
        if !(0.0..=1.0).contains(&self.kelly_fraction) {
            return Err("kelly_fraction must be in [0, 1]".into());
        }
        if !(0.0 < self.max_gross_exposure && self.max_gross_exposure <= 1.0)
            || !(0.0 < self.max_symbol_exposure && self.max_symbol_exposure <= 1.0)
        {
            return Err("portfolio exposures must be in (0, 1]".into());
        }
        for p in &self.pairs {
            p.validate()?;
        }
        Ok(())
    }
}

fn pair_kind() -> String {
    "pair".into()
}
fn unnamed() -> String {
    "unnamed".into()
}
fn manual() -> String {
    "manual".into()
}
fn one() -> i64 {
    1
}
fn hedge_default() -> usize {
    60
}
fn entry_default() -> f64 {
    2.0
}
fn exit_default() -> f64 {
    0.5
}

/// Pair of symbols traded as a hedged spread (`strategy_types.PairStrategy`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairStrategy {
    #[serde(default = "pair_kind")]
    pub kind: String,
    #[serde(default = "unnamed")]
    pub name: String,
    #[serde(default)]
    pub thesis: String,
    #[serde(default = "manual")]
    pub agent: String,
    #[serde(default = "one")]
    pub generation: i64,
    #[serde(default)]
    pub parent_id: Option<String>,
    pub symbol_a: String,
    pub symbol_b: String,
    #[serde(default = "hedge_default")]
    pub hedge_lookback: usize,
    #[serde(default = "entry_default")]
    pub entry_z: f64,
    #[serde(default = "exit_default")]
    pub exit_z: f64,
    #[serde(default)]
    pub max_hold_bars: Option<usize>,
}

impl PairStrategy {
    pub fn new(symbol_a: &str, symbol_b: &str) -> Self {
        PairStrategy {
            kind: pair_kind(),
            name: unnamed(),
            thesis: String::new(),
            agent: manual(),
            generation: 1,
            parent_id: None,
            symbol_a: symbol_a.trim().to_uppercase(),
            symbol_b: symbol_b.trim().to_uppercase(),
            hedge_lookback: 60,
            entry_z: 2.0,
            exit_z: 0.5,
            max_hold_bars: None,
        }
    }

    /// Normalizes symbols, then applies the pydantic field and model validators.
    pub fn validate(&self) -> std::result::Result<(), String> {
        if self.kind != "pair" {
            return Err("kind must be 'pair'".into());
        }
        if self.name.chars().count() > 120 || self.thesis.chars().count() > 1200 {
            return Err("name/thesis too long".into());
        }
        if !(20..=1000).contains(&self.hedge_lookback) {
            return Err("hedge_lookback must be between 20 and 1000".into());
        }
        if self.max_hold_bars == Some(0) {
            return Err("max_hold_bars must be greater than 0".into());
        }
        if self.symbol_a.is_empty() || self.symbol_b.is_empty() {
            return Err("pair symbols must not be empty".into());
        }
        if !self.entry_z.is_finite() || !self.exit_z.is_finite() {
            return Err("pair thresholds must be finite".into());
        }
        if self.symbol_a == self.symbol_b {
            return Err("pair symbols must be different".into());
        }
        if self.exit_z < 0.0 || self.entry_z <= self.exit_z {
            return Err("entry_z must be greater than exit_z >= 0".into());
        }
        Ok(())
    }

    pub fn from_value(v: &Value) -> std::result::Result<PairStrategy, String> {
        let mut p: PairStrategy = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
        p.symbol_a = p.symbol_a.trim().to_uppercase();
        p.symbol_b = p.symbol_b.trim().to_uppercase();
        p.validate()?;
        Ok(p)
    }

    pub fn id(&self) -> String {
        let core = json!({
            "kind": self.kind, "symbol_a": self.symbol_a, "symbol_b": self.symbol_b,
            "hedge_lookback": self.hedge_lookback, "entry_z": self.entry_z, "exit_z": self.exit_z,
            "max_hold_bars": self.max_hold_bars,
        });
        let s = py_dumps_sorted(&core, false).expect("finite thresholds");
        format!("{:x}", Sha1::digest(s.as_bytes()))[..12].to_string()
    }

    /// `model_dump(exclude_none=True)`
    pub fn spec(&self) -> Value {
        let mut v = serde_json::to_value(self).expect("serializable");
        v.as_object_mut().unwrap().retain(|_, x| !x.is_null());
        v
    }
}

/// Persisted strategy: a single-symbol DSL strategy or a pair.
#[derive(Debug, Clone)]
pub enum AnyStrategy {
    Single(Strategy),
    Pair(PairStrategy),
}

impl AnyStrategy {
    pub fn id(&self) -> String {
        match self {
            AnyStrategy::Single(s) => s.id(),
            AnyStrategy::Pair(p) => p.id(),
        }
    }
    pub fn kind(&self) -> &'static str {
        match self {
            AnyStrategy::Single(_) => "single",
            AnyStrategy::Pair(_) => "pair",
        }
    }
    pub fn name(&self) -> &str {
        match self {
            AnyStrategy::Single(s) => &s.name,
            AnyStrategy::Pair(p) => &p.name,
        }
    }
    pub fn agent(&self) -> &str {
        match self {
            AnyStrategy::Single(s) => &s.agent,
            AnyStrategy::Pair(p) => &p.agent,
        }
    }
    pub fn generation(&self) -> i64 {
        match self {
            AnyStrategy::Single(s) => s.generation,
            AnyStrategy::Pair(p) => p.generation,
        }
    }
    pub fn spec(&self) -> Value {
        match self {
            AnyStrategy::Single(s) => s.spec(),
            AnyStrategy::Pair(p) => p.spec(),
        }
    }
    pub fn as_single(&self) -> Option<&Strategy> {
        match self {
            AnyStrategy::Single(s) => Some(s),
            _ => None,
        }
    }
}

impl From<Strategy> for AnyStrategy {
    fn from(s: Strategy) -> Self {
        AnyStrategy::Single(s)
    }
}
impl From<PairStrategy> for AnyStrategy {
    fn from(s: PairStrategy) -> Self {
        AnyStrategy::Pair(s)
    }
}

/// `dsl.parse_strategy`: the persisted single-strategy or pair-strategy representation.
pub fn parse_strategy(spec: &Value) -> std::result::Result<AnyStrategy, String> {
    let kind = spec.get("kind").and_then(Value::as_str).unwrap_or("single");
    match kind {
        "pair" => PairStrategy::from_value(spec).map(AnyStrategy::Pair),
        "single" => Strategy::from_value(spec).map(AnyStrategy::Single),
        other => Err(format!("unsupported strategy kind: '{other}'")),
    }
}
