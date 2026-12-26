//! Live dashboard state: a pure fold over [`HuntEvent`]s, so it can be tested without a terminal.
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Instant;

use kawanan_app::events::HuntEvent;
use serde_json::Value;

pub const FUNNEL: [(&str, &str); 8] = [
    ("trades", "20+ trades"),
    ("sharpe_is", "Sharpe in-sample"),
    ("sharpe_oos", "Sharpe dev validation"),
    ("drawdown", "Drawdown cap"),
    ("walk_forward", "Walk-forward stable"),
    ("cost_stress", "Survives 2x costs"),
    ("cpcv", "CPCV paths"),
    ("deflated_sharpe", "Deflated Sharpe"),
];

#[derive(Debug, Clone, Default)]
pub struct AgentRow {
    pub active: Vec<String>,
    pub ideas: u32,
    pub last: String,
    pub errors: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hunt {
    Queued,
    Researching,
    Hunting,
    Done,
    Error,
}

#[derive(Debug, Clone)]
pub struct SymRow {
    pub status: Hunt,
    /// Generation currently hunted (1-based), from the number of gate funnels seen.
    pub generation: usize,
    /// Gate funnels seen: one per generation plus the final one.
    pub funnels: usize,
    pub winners: usize,
}

#[derive(Debug, Clone)]
pub struct EvalRow {
    pub symbol: String,
    pub strategy_id: String,
    pub name: String,
    pub passed: bool,
    pub sharpe_is: f64,
    pub sharpe_oos: f64,
    pub dsr: f64,
    pub reason: Option<String>,
}

/// Winner keys and their scores.
pub type FinalWinners = (HashSet<(String, String)>, HashMap<(String, String), f64>);

pub struct LiveState {
    pub model: String,
    pub generations: usize,
    pub t0: Instant,
    pub run_id: i64,
    pub cycle_done: bool,
    pub agents: Vec<(String, AgentRow)>,
    pub symbols: Vec<(String, SymRow)>,
    pub funnels: HashMap<String, [u32; 9]>,
    pub tested: usize,
    pub pending: VecDeque<EvalRow>,
    pub feed: VecDeque<(String, EvalRow)>,
    /// Latest evaluation per `(symbol, strategy id)`.
    pub evals: HashMap<(String, String), EvalRow>,
    /// Set by the final `Winner` events: only these survive the final gate.
    pub final_winners: Option<FinalWinners>,
    pub briefs: Vec<(String, Value)>,
    pub status: Option<String>,
}

impl LiveState {
    pub fn new(model: String, agents: &[String], symbols: &[String], generations: usize) -> Self {
        LiveState {
            model,
            generations,
            t0: Instant::now(),
            run_id: 0,
            cycle_done: false,
            agents: agents
                .iter()
                .cloned()
                .chain(["evolver".to_string()])
                .map(|a| (a, AgentRow::default()))
                .collect(),
            symbols: symbols
                .iter()
                .map(|s| {
                    (
                        s.clone(),
                        SymRow {
                            status: Hunt::Queued,
                            generation: 0,
                            funnels: 0,
                            winners: 0,
                        },
                    )
                })
                .collect(),
            funnels: HashMap::new(),
            tested: 0,
            pending: VecDeque::new(),
            feed: VecDeque::with_capacity(64),
            evals: HashMap::new(),
            final_winners: None,
            briefs: vec![],
            status: None,
        }
    }

    fn sym(&mut self, symbol: &str) -> &mut SymRow {
        if let Some(i) = self.symbols.iter().position(|(s, _)| s == symbol) {
            return &mut self.symbols[i].1;
        }
        self.symbols.push((
            symbol.to_string(),
            SymRow {
                status: Hunt::Queued,
                generation: 0,
                funnels: 0,
                winners: 0,
            },
        ));
        &mut self.symbols.last_mut().unwrap().1
    }

    pub fn on_event(&mut self, e: HuntEvent) {
        match e {
            HuntEvent::RunStarted { run_id, symbols } => {
                let agents: Vec<String> = self
                    .agents
                    .iter()
                    .filter(|(n, _)| n != "evolver")
                    .map(|(n, _)| n.clone())
                    .collect();
                let mut fresh = LiveState::new(
                    std::mem::take(&mut self.model),
                    &agents,
                    &symbols,
                    self.generations,
                );
                fresh.t0 = self.t0;
                fresh.run_id = run_id;
                *self = fresh;
            }
            HuntEvent::MarketTick { .. } => {}
            HuntEvent::Brief { symbol, brief } => {
                let s = self.sym(&symbol);
                s.status = Hunt::Researching;
                self.briefs.push((symbol, brief));
            }
            HuntEvent::AgentState {
                symbol,
                agent,
                state,
                ideas,
                latest,
            } => {
                if let Some(i) = self.agents.iter().position(|(n, _)| *n == agent) {
                    self.touch_agent(i, &symbol, &state, ideas, latest);
                } else {
                    self.agents.push((agent.clone(), AgentRow::default()));
                    let i = self.agents.len() - 1;
                    self.touch_agent(i, &symbol, &state, ideas, latest);
                }
                let s = self.sym(&symbol);
                if state == "running" && s.status != Hunt::Done {
                    s.status = Hunt::Hunting;
                    s.generation = s.generation.max(1);
                }
            }
            HuntEvent::Evaluated {
                symbol,
                strategy_id,
                name,
                passed,
                sharpe_is,
                sharpe_oos,
                dsr,
                reason,
            } => {
                let row = EvalRow {
                    symbol: symbol.clone(),
                    strategy_id: strategy_id.clone(),
                    name,
                    passed,
                    sharpe_is,
                    sharpe_oos,
                    dsr,
                    reason,
                };
                self.tested += 1;
                self.evals.insert((symbol, strategy_id), row.clone());
                self.pending.push_back(row);
            }
            HuntEvent::GateFunnel { symbol, counts } => {
                self.funnels.insert(symbol.clone(), counts);
                let generations = self.generations;
                let s = self.sym(&symbol);
                s.funnels += 1;
                if s.funnels > generations {
                    s.status = Hunt::Done;
                } else {
                    s.generation = (s.funnels + 1).min(generations);
                }
            }
            HuntEvent::Winner {
                symbol,
                strategy_id,
                score,
                ..
            } => {
                let (ids, scores) = self.final_winners.get_or_insert_with(Default::default);
                ids.insert((symbol.clone(), strategy_id.clone()));
                scores.insert((symbol.clone(), strategy_id), score);
                self.sym(&symbol).winners += 1;
            }
            HuntEvent::RunFinished { status, .. } => {
                self.cycle_done = true;
                self.final_winners.get_or_insert_with(Default::default);
                for (_, s) in &mut self.symbols {
                    if s.status != Hunt::Done {
                        s.status = if status == "ok" {
                            Hunt::Done
                        } else {
                            Hunt::Error
                        };
                    }
                }
                self.status = Some(status);
            }
        }
    }

    fn touch_agent(
        &mut self,
        i: usize,
        symbol: &str,
        state: &str,
        ideas: u32,
        latest: Option<String>,
    ) {
        let a = &mut self.agents[i].1;
        match state {
            "running" => a.active.push(symbol.to_string()),
            _ => {
                if let Some(p) = a.active.iter().position(|s| s == symbol) {
                    a.active.remove(p);
                }
                a.ideas += ideas;
                if state == "error" {
                    a.errors += 1;
                }
                if let Some(l) = latest {
                    a.last = l;
                }
            }
        }
    }

    /// Move pending evaluations into the visible feed a few at a time so a burst scrolls instead of jumping.
    pub fn drain(&mut self, now: &str) {
        let k = (self.pending.len() / 5).max(2).min(self.pending.len());
        for _ in 0..k {
            if let Some(e) = self.pending.pop_front() {
                if self.feed.len() == 60 {
                    self.feed.pop_front();
                }
                self.feed.push_back((now.to_string(), e));
            }
        }
    }

    pub fn winners_count(&self) -> usize {
        match &self.final_winners {
            Some((ids, _)) => ids.len(),
            None => self.evals.values().filter(|e| e.passed).count(),
        }
    }

    pub fn in_flight(&self) -> usize {
        self.agents.iter().map(|(_, a)| a.active.len()).sum()
    }

    /// Survivor counts summed over symbols: `[tested, after each gate stage]`.
    pub fn funnel_total(&self) -> [u32; 9] {
        let mut t = [0u32; 9];
        for c in self.funnels.values() {
            for (a, b) in t.iter_mut().zip(c) {
                *a += b;
            }
        }
        t
    }

    /// Best passing strategies: the final winners once known, else the passing evaluations so far.
    pub fn leaders(&self, n: usize) -> Vec<(&EvalRow, Option<f64>)> {
        let mut rows: Vec<(&EvalRow, Option<f64>)> = match &self.final_winners {
            Some((ids, scores)) => ids
                .iter()
                .filter_map(|k| self.evals.get(k).map(|e| (e, scores.get(k).copied())))
                .collect(),
            None => self
                .evals
                .values()
                .filter(|e| e.passed)
                .map(|e| (e, None))
                .collect(),
        };
        rows.sort_by(|a, b| match (a.1, b.1) {
            (Some(x), Some(y)) => y.total_cmp(&x),
            _ => {
                b.0.dsr
                    .total_cmp(&a.0.dsr)
                    .then(b.0.sharpe_oos.total_cmp(&a.0.sharpe_oos))
            }
        });
        rows.truncate(n);
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(symbol: &str, id: &str, passed: bool, dsr: f64) -> HuntEvent {
        HuntEvent::Evaluated {
            symbol: symbol.into(),
            strategy_id: id.into(),
            name: id.into(),
            passed,
            sharpe_is: 1.0,
            sharpe_oos: 0.5,
            dsr,
            reason: None,
        }
    }

    #[test]
    fn folds_a_hunt() {
        let mut s = LiveState::new(
            "m".into(),
            &["momentum_hunter".to_string()],
            &["A".to_string()],
            2,
        );
        s.on_event(HuntEvent::RunStarted {
            run_id: 3,
            symbols: vec!["A".into(), "B".into()],
        });
        assert_eq!((s.run_id, s.symbols.len()), (3, 2));
        s.on_event(HuntEvent::AgentState {
            symbol: "A".into(),
            agent: "momentum_hunter".into(),
            state: "running".into(),
            ideas: 0,
            latest: None,
        });
        assert_eq!(s.in_flight(), 1);
        s.on_event(HuntEvent::AgentState {
            symbol: "A".into(),
            agent: "momentum_hunter".into(),
            state: "done".into(),
            ideas: 6,
            latest: Some("rsi dip".into()),
        });
        assert_eq!((s.in_flight(), s.agents[0].1.ideas), (0, 6));
        s.on_event(eval("A", "x", true, 0.9));
        s.on_event(eval("A", "y", false, 0.1));
        s.on_event(HuntEvent::GateFunnel {
            symbol: "A".into(),
            counts: [2, 2, 1, 1, 1, 1, 1, 1, 1],
        });
        assert_eq!(s.symbols[0].1.status, Hunt::Hunting);
        s.on_event(HuntEvent::GateFunnel {
            symbol: "A".into(),
            counts: [2, 2, 1, 1, 1, 1, 1, 1, 1],
        });
        assert_eq!(s.symbols[0].1.status, Hunt::Hunting); // generation 2 of 2 still running
        s.on_event(HuntEvent::GateFunnel {
            symbol: "A".into(),
            counts: [2, 2, 1, 1, 1, 1, 1, 1, 0],
        });
        assert_eq!(s.symbols[0].1.status, Hunt::Done);
        assert_eq!(s.funnel_total()[8], 0);
        assert_eq!(s.leaders(6)[0].0.strategy_id, "x");
        s.on_event(HuntEvent::RunFinished {
            run_id: 3,
            status: "ok".into(),
            tested: 2,
            winners: 0,
        });
        assert!(
            s.leaders(6).is_empty(),
            "the final gate revoked the earlier pass"
        );
    }

    #[test]
    fn feed_drains_in_chunks() {
        let mut s = LiveState::new("m".into(), &[], &["A".to_string()], 1);
        for i in 0..20 {
            s.on_event(eval("A", &i.to_string(), false, 0.0));
        }
        s.drain("t");
        assert_eq!((s.feed.len(), s.pending.len()), (4, 16));
    }
}
