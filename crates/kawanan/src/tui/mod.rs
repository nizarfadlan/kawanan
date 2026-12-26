//! `kwn live`: full-screen terminal command center (ratatui), driven by the pipeline's [`HuntEvent`] stream.
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Result, anyhow};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use kawanan_app::config::{DataSource, Settings};
use kawanan_app::llm::LlmProvider;
use kawanan_app::pipeline::{BarLoader, CycleResult, Pipeline};
use kawanan_app::repo::Repo;
use parking_lot::Mutex;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

pub mod state;
use state::{FUNNEL, Hunt, LiveState};

const SPARK: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
const SPIN: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const ACCENT: Color = Color::Rgb(0xb4, 0x8c, 0xff);
const UP: Color = Color::Rgb(0x3f, 0xd6, 0x8f);
const DOWN: Color = Color::Rgb(0xff, 0x5f, 0x6d);
const WARN: Color = Color::Rgb(0xff, 0xcc, 0x4d);
const DIM: Color = Color::Rgb(0x7d, 0x85, 0x90);
const CYAN: Color = Color::Rgb(0x58, 0xc4, 0xff);
const EDGE: Color = Color::Rgb(0x30, 0x36, 0x3d);
const WHITE: Color = Color::White;

/// Everything `run_live` needs to run the hunt behind the screen.
pub struct LiveArgs {
    pub settings: Settings,
    pub provider: Arc<dyn LlmProvider>,
    pub repo: Arc<dyn Repo>,
    pub user_id: Uuid,
    pub loader: Arc<dyn BarLoader>,
    pub fps: f64,
    pub forever: bool,
}

/// Price tape: polls Binance tickers every 2s, otherwise replays historical bars at speed.
#[derive(Default)]
pub struct Tape {
    pub prices: HashMap<String, VecDeque<f64>>,
    pub last_move: HashMap<String, i8>,
    pub mode: String,
}

impl Tape {
    pub fn push(&mut self, sym: &str, price: f64) {
        let q = self.prices.entry(sym.to_string()).or_default();
        if let Some(prev) = q.back() {
            self.last_move.insert(
                sym.to_string(),
                if price > *prev {
                    1
                } else if price < *prev {
                    -1
                } else {
                    0
                },
            );
        }
        if q.len() == 60 {
            q.pop_front();
        }
        q.push_back(price);
    }
}

type SharedTape = Arc<Mutex<Tape>>;

async fn binance_ticks(tape: &SharedTape, settings: &Settings, symbols: &[String]) -> bool {
    let Ok(client) = kawanan_app::net::http_client(settings.net.proxy_for("binance")) else {
        return false;
    };
    let pairs: Vec<String> = symbols
        .iter()
        .map(|s| s.replace(['/', '-'], "").to_uppercase())
        .collect();
    let wanted = format!(
        "[{}]",
        pairs
            .iter()
            .map(|p| format!("\"{p}\""))
            .collect::<Vec<_>>()
            .join(",")
    );
    let (mut failures, mut live) = (0, false);
    loop {
        let res = async {
            let rows: Vec<Value> = client
                .get("https://data-api.binance.vision/api/v3/ticker/price")
                .query(&[("symbols", wanted.as_str())])
                .timeout(Duration::from_secs(5))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            anyhow::Ok(rows)
        }
        .await;
        match res {
            Ok(rows) => {
                let mut t = tape.lock();
                for (sym, pair) in symbols.iter().zip(&pairs) {
                    let px = rows
                        .iter()
                        .find(|r| r["symbol"] == pair.as_str())
                        .and_then(|r| r["price"].as_str()?.parse::<f64>().ok());
                    if let Some(p) = px {
                        t.push(sym, p);
                    }
                }
                t.mode = "LIVE binance".into();
                (failures, live) = (0, true);
            }
            Err(_) => {
                failures += 1;
                if failures >= 3 && !live {
                    return false; // unreachable: fall back to replay
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn run_tape(tape: SharedTape, settings: Settings, loader: Arc<dyn BarLoader>, tick_hz: f64) {
    let symbols = settings.data.symbols.clone();
    if settings.data.source == DataSource::Binance
        && binance_ticks(&tape, &settings, &symbols).await
    {
        return;
    }
    let mut series: Vec<(String, Vec<f64>)> = vec![];
    for s in &symbols {
        if let Ok(b) = loader.load(s).await {
            let from = b.close.len().saturating_sub(1500);
            series.push((s.clone(), b.close[from..].to_vec())); // the tape is cosmetic: a failed load just hides the symbol
        }
    }
    tape.lock().mode = format!("replay {} bars", settings.data.interval);
    let mut i = 0usize;
    while !series.is_empty() {
        {
            let mut t = tape.lock();
            for (s, closes) in &series {
                t.push(s, closes[i % closes.len()]);
            }
        }
        i += 1;
        tokio::time::sleep(Duration::from_secs_f64(1.0 / tick_hz)).await;
    }
}

/// Blocking key reader on a plain thread (a blocked read must not hold the runtime shutdown).
fn spawn_keys(stop: Arc<AtomicBool>) -> mpsc::UnboundedReceiver<()> {
    let (tx, rx) = mpsc::unbounded_channel();
    std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            match event::poll(Duration::from_millis(100)) {
                Ok(true) => {
                    if let Ok(Event::Key(k)) = event::read() {
                        let quit = k.kind == KeyEventKind::Press
                            && (matches!(k.code, KeyCode::Char('q') | KeyCode::Esc)
                                || (k.code == KeyCode::Char('c')
                                    && k.modifiers.contains(KeyModifiers::CONTROL)));
                        if quit && tx.send(()).is_err() {
                            return;
                        }
                    }
                }
                Ok(false) => {}
                Err(_) => return,
            }
        }
    });
    rx
}

/// Run hunt cycle(s) behind the dashboard; returns the cycles finished before it closed.
pub async fn run_live(a: LiveArgs) -> Result<Vec<CycleResult>> {
    let s = &a.settings;
    let (tx, mut rx) = broadcast::channel(8192);
    let stop = Arc::new(AtomicBool::new(false));
    let tape: SharedTape = Arc::new(Mutex::new(Tape::default()));
    let mut state = LiveState::new(
        a.provider.describe(),
        &s.swarm.agents,
        &s.data.symbols,
        s.swarm.generations,
    );

    let pipe = Pipeline::new(
        s.clone(),
        a.provider.clone(),
        a.repo.clone(),
        a.user_id,
        a.loader.clone(),
    )
    .with_events(tx, None);
    let (forever, interval) = (
        a.forever,
        Duration::from_secs_f64(s.runtime.interval_minutes * 60.0),
    );
    let hunt_stop = stop.clone();
    let hunt = tokio::spawn(async move {
        let mut cycles = vec![];
        loop {
            cycles.push(pipe.run_cycle().await?);
            if !forever || hunt_stop.load(Ordering::Relaxed) {
                break;
            }
            let end = tokio::time::Instant::now() + interval;
            while tokio::time::Instant::now() < end && !hunt_stop.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            if hunt_stop.load(Ordering::Relaxed) {
                break;
            }
        }
        anyhow::Ok(cycles)
    });
    let tape_task = tokio::spawn(run_tape(tape.clone(), s.clone(), a.loader.clone(), 25.0));
    // SIGTERM finishes the current cycle instead of killing it
    #[cfg(unix)]
    let term = {
        let stop = stop.clone();
        tokio::spawn(async move {
            if let Ok(mut sig) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            {
                sig.recv().await;
                stop.store(true, Ordering::Relaxed);
            }
        })
    };

    let mut terminal = ratatui::init();
    let keys_stop = Arc::new(AtomicBool::new(false));
    let mut keys = spawn_keys(keys_stop.clone());
    let mut frame_tick =
        tokio::time::interval(Duration::from_secs_f64(1.0 / a.fps.clamp(1.0, 60.0)));
    let mut finished_at: Option<tokio::time::Instant> = None;
    let ui: Result<()> = async {
        loop {
            loop {
                match rx.try_recv() {
                    Ok(e) => {
                        if let kawanan_app::events::HuntEvent::MarketTick {
                            symbol, price, ..
                        } = &e.event
                        {
                            tape.lock().push(symbol, *price);
                        }
                        state.on_event(e.event);
                    }
                    Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
            state.drain(&chrono::Local::now().format("%H:%M:%S%.3f").to_string());
            terminal.draw(|f| draw(f, &state, &tape.lock()))?;
            if hunt.is_finished() && finished_at.is_none() {
                finished_at = Some(tokio::time::Instant::now());
            }
            if finished_at.is_some_and(|t| t.elapsed() > Duration::from_millis(1500)) {
                return Ok(());
            }
            tokio::select! {
                _ = frame_tick.tick() => {}
                q = keys.recv() => { if q.is_some() { return Ok(()); } }
            }
        }
    }
    .await;
    ratatui::restore();
    keys_stop.store(true, Ordering::Relaxed);
    tape_task.abort();
    #[cfg(unix)]
    term.abort();
    stop.store(true, Ordering::Relaxed);
    ui?;
    if hunt.is_finished() {
        hunt.await.map_err(|e| anyhow!("hunt task: {e}"))?
    } else {
        hunt.abort();
        Ok(vec![])
    }
}

fn title(name: &str, note: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!(" {name} "),
            Style::new().fg(CYAN).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if note.is_empty() {
                String::new()
            } else {
                format!(" {note} ")
            },
            Style::new().fg(DIM),
        ),
    ])
}

fn panel(name: &str, note: &str) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(EDGE))
        .title(title(name, note))
}

fn sparkline(values: &[f64], width: usize) -> Vec<Span<'static>> {
    let vals = &values[values.len().saturating_sub(width)..];
    if vals.len() < 2 {
        return vec![Span::raw(" ".repeat(width))];
    }
    let (lo, hi) = vals
        .iter()
        .fold((f64::MAX, f64::MIN), |(l, h), v| (l.min(*v), h.max(*v)));
    let span = if hi - lo > 0.0 { hi - lo } else { 1.0 };
    let mut out = vec![Span::raw(" ".repeat(width - vals.len()))];
    for (i, v) in vals.iter().enumerate() {
        let ch = SPARK[(((v - lo) / span * 7.999) as usize).min(7)];
        let up = i == 0 || *v >= vals[i - 1];
        out.push(Span::styled(
            ch.to_string(),
            Style::new().fg(if up { UP } else { DOWN }),
        ));
    }
    out
}

fn st(c: Color) -> Style {
    Style::new().fg(c)
}

fn bold(c: Color) -> Style {
    Style::new().fg(c).add_modifier(Modifier::BOLD)
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n.saturating_sub(1)).collect::<String>() + "…"
    }
}

pub fn draw(f: &mut Frame, state: &LiveState, tape: &Tape) {
    let area = f.area();
    let [head, body, foot] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(8),
        Constraint::Length(3),
    ])
    .areas(area);
    header(f, head, state);
    let [left, right] =
        Layout::horizontal([Constraint::Ratio(5, 12), Constraint::Ratio(7, 12)]).areas(body);
    let tape_h = (state.symbols.len() as u16 + 3).min(left.height / 3);
    let agents_h = (state.agents.len() as u16 + 3).min(left.height / 2);
    let [t, ag, fu] = Layout::vertical([
        Constraint::Length(tape_h),
        Constraint::Length(agents_h),
        Constraint::Min(4),
    ])
    .areas(left);
    tape_panel(f, t, state, tape);
    agents_panel(f, ag, state);
    funnel_panel(f, fu, state);
    let winners_h = 10.min(right.height / 2);
    let [fe, wi] =
        Layout::vertical([Constraint::Min(4), Constraint::Length(winners_h)]).areas(right);
    feed_panel(f, fe, state);
    leaders_panel(f, wi, state);
    footer(f, foot, state);
}

fn header(f: &mut Frame, area: Rect, state: &LiveState) {
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Thick)
        .border_style(st(ACCENT));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let el = state.t0.elapsed().as_secs_f64();
    let tested = state.tested;
    let speed = if el > 0.0 { tested as f64 / el } else { 0.0 };
    let dot = Span::styled(
        "●",
        if ((el * 2.0) as u64).is_multiple_of(2) || state.cycle_done {
            bold(UP)
        } else {
            st(DIM)
        },
    );
    let cells: [Line; 7] = [
        Line::from(vec![
            dot,
            Span::raw(" "),
            Span::styled("KAWANAN", bold(ACCENT)),
        ]),
        Line::from(vec![
            Span::styled("model ", st(DIM)),
            Span::styled(clip(&state.model, 26), bold(WHITE)),
        ]),
        Line::from(vec![
            Span::styled("cycle ", st(DIM)),
            Span::styled(format!("#{}", state.run_id), bold(WHITE)),
            Span::styled("  t+", st(DIM)),
            Span::styled(format!("{el:5.1}s"), st(WHITE)),
        ]),
        Line::from(vec![
            Span::styled("agents in flight ", st(DIM)),
            Span::styled(format!("{:2}", state.in_flight()), bold(WARN)),
        ]),
        Line::from(vec![
            Span::styled("tested ", st(DIM)),
            Span::styled(tested.to_string(), bold(WHITE)),
        ]),
        Line::from(vec![
            Span::styled("engine ", st(DIM)),
            Span::styled(format!("{speed:.0}"), bold(CYAN)),
            Span::styled(" strat/s", st(DIM)),
        ]),
        Line::from(vec![
            Span::styled("winners ", st(DIM)),
            Span::styled(state.winners_count().to_string(), bold(UP)),
        ]),
    ];
    let cols = Layout::horizontal([Constraint::Ratio(1, 7); 7]).split(inner);
    for (cell, col) in cells.into_iter().zip(cols.iter()) {
        f.render_widget(Paragraph::new(cell).alignment(Alignment::Center), *col);
    }
}

fn tape_panel(f: &mut Frame, area: Rect, state: &LiveState, tape: &Tape) {
    let mut lines = vec![Line::from(Span::styled(
        format!(
            "{:<9}{:>10} {:>8} {:<19}{}",
            "SYMBOL", "LAST", "CHG", "TREND", "HUNT"
        ),
        st(DIM),
    ))];
    for (sym, row) in &state.symbols {
        let q: Vec<f64> = tape
            .prices
            .get(sym)
            .map(|q| q.iter().copied().collect())
            .unwrap_or_default();
        let last = q.last().copied();
        let chg = match (q.first(), q.last()) {
            (Some(a), Some(b)) if q.len() > 1 && *a != 0.0 => b / a - 1.0,
            _ => 0.0,
        };
        let col = match tape.last_move.get(sym) {
            Some(1) => UP,
            Some(-1) => DOWN,
            _ => WHITE,
        };
        let hunt = match row.status {
            Hunt::Hunting => Span::styled(
                format!("gen {}/{}", row.generation, state.generations),
                st(WARN),
            ),
            Hunt::Done => Span::styled(
                format!("done {:>2} win", row.winners),
                st(if row.winners > 0 { UP } else { DIM }),
            ),
            Hunt::Researching => Span::styled("research", st(CYAN)),
            Hunt::Error => Span::styled("error", st(DOWN)),
            Hunt::Queued => Span::styled("queued", st(DIM)),
        };
        let mut spans = vec![
            Span::styled(format!("{:<9}", clip(sym, 8)), bold(WHITE)),
            Span::styled(
                format!("{:>10}", last.map_or("-".into(), |p| format!("{p:.2}"))),
                st(col),
            ),
            Span::styled(
                format!(" {:>+8.2}% ", chg * 100.0),
                st(if chg >= 0.0 { UP } else { DOWN }),
            ),
        ];
        spans.extend(sparkline(&q, 18));
        spans.push(Span::raw(" "));
        spans.push(hunt);
        lines.push(Line::from(spans));
    }
    f.render_widget(
        Paragraph::new(lines).block(panel("MARKET", &tape.mode)),
        area,
    );
}

fn agents_panel(f: &mut Frame, area: Rect, state: &LiveState) {
    let frame = (state.t0.elapsed().as_secs_f64() * 12.0) as usize;
    let mut lines = vec![Line::from(Span::styled(
        format!(
            "{:<24}{:<16}{:>6}  {}",
            "AGENT", "STATUS", "IDEAS", "LATEST IDEA"
        ),
        st(DIM),
    ))];
    for (name, a) in &state.agents {
        let status = if !a.active.is_empty() {
            Span::styled(
                format!("{} thinking x{}", SPIN[frame % SPIN.len()], a.active.len()),
                bold(WARN),
            )
        } else if a.errors > 0 && a.ideas == 0 {
            Span::styled("● error", st(DOWN))
        } else if a.ideas > 0 {
            Span::styled("● ready", st(UP))
        } else {
            Span::styled("○ idle", st(DIM))
        };
        let pad = 16usize.saturating_sub(status.content.chars().count());
        lines.push(Line::from(vec![
            Span::styled(format!("{:<24}", name.replace('_', " ")), st(WHITE)),
            status,
            Span::raw(" ".repeat(pad)),
            Span::raw(format!("{:>5}  ", a.ideas)),
            Span::styled(
                if a.last.is_empty() {
                    "-".to_string()
                } else {
                    a.last.clone()
                },
                st(DIM),
            ),
        ]));
    }
    f.render_widget(
        Paragraph::new(lines).block(panel("AGENT SWARM", "parallel LLM research")),
        area,
    );
}

fn feed_panel(f: &mut Frame, area: Rect, state: &LiveState) {
    let rows = area.height.saturating_sub(2) as usize;
    let mut lines: Vec<Line> = vec![];
    for (ts, ev) in state
        .feed
        .iter()
        .skip(state.feed.len().saturating_sub(rows))
    {
        let mut spans = vec![
            Span::styled(format!("{} ", ts.get(3..).unwrap_or(ts)), st(DIM)),
            Span::styled(format!("{:<8}", clip(&ev.symbol, 7)), st(WHITE)),
        ];
        spans.push(if ev.passed {
            Span::styled(
                " PASS ",
                Style::new()
                    .fg(Color::Black)
                    .bg(UP)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(" FAIL ", bold(DOWN))
        });
        spans.push(Span::styled(
            format!(" dev IS/OOS {:5.2}/{:5.2}", ev.sharpe_is, ev.sharpe_oos),
            st(WHITE),
        ));
        spans.push(Span::styled(format!("  DSR {:4.2}  ", ev.dsr), st(CYAN)));
        spans.push(Span::styled(
            clip(&ev.name, 44),
            st(if ev.passed { WHITE } else { DIM }),
        ));
        if let (false, Some(r)) = (ev.passed, &ev.reason) {
            spans.push(Span::styled(
                format!("  x {}", clip(r.split('(').next().unwrap_or(r).trim(), 34)),
                st(DIM),
            ));
        }
        lines.push(Line::from(spans));
    }
    while lines.len() < rows {
        lines.insert(0, Line::raw(""));
    }
    f.render_widget(
        Paragraph::new(lines).block(panel(
            "BACKTEST ENGINE",
            "next-open fills | fees + slippage",
        )),
        area,
    );
}

fn funnel_panel(f: &mut Frame, area: Rect, state: &LiveState) {
    let total = state.funnel_total();
    let n = total[0] as f64;
    let bar = 26usize;
    let row = |label: &str, count: u32, filled: usize, fill: Color, count_style: Style| {
        Line::from(vec![
            Span::styled(format!("{label:<22}"), st(WHITE)),
            Span::styled("█".repeat(filled), st(fill)),
            Span::styled("░".repeat(bar - filled), st(EDGE)),
            Span::styled(format!(" {count:>6}"), count_style),
        ])
    };
    let mut lines = vec![row("Strategies tested", total[0], bar, CYAN, st(WHITE))];
    for (i, (key, label)) in FUNNEL.iter().enumerate() {
        let c = total[i + 1];
        let frac = if n > 0.0 { c as f64 / n } else { 0.0 };
        let filled = ((frac * bar as f64).round() as usize)
            .max(usize::from(c > 0))
            .min(bar);
        let last = *key == "deflated_sharpe";
        lines.push(row(
            label,
            c,
            filled,
            if last { UP } else { CYAN },
            if last { bold(UP) } else { st(WHITE) },
        ));
    }
    f.render_widget(
        Paragraph::new(lines).block(panel(
            "ROBUSTNESS GATE",
            &format!("all {} development checks must pass", FUNNEL.len()),
        )),
        area,
    );
}

fn leaders_panel(f: &mut Frame, area: Rect, state: &LiveState) {
    let mut lines = vec![Line::from(Span::styled(
        format!(
            "{:<3}{:<10}{:<40}{:>7}{:>11}{:>7}",
            "#", "SYMBOL", "STRATEGY", "SR IN", "SR DEV OOS", "DSR"
        ),
        st(DIM),
    ))];
    let top = state.leaders(6);
    for (i, (e, _)) in top.iter().enumerate() {
        lines.push(Line::from(vec![
            Span::styled(format!("{:<3}", i + 1), st(DIM)),
            Span::raw(format!("{:<10}", clip(&e.symbol, 9))),
            Span::raw(format!("{:<40}", clip(&e.name, 39))),
            Span::raw(format!("{:>7.2}", e.sharpe_is)),
            Span::styled(format!("{:>11.2}", e.sharpe_oos), bold(UP)),
            Span::raw(format!("{:>7.2}", e.dsr)),
        ]));
    }
    if top.is_empty() {
        lines.push(Line::from(Span::styled("   hunting...", st(DIM))));
    }
    f.render_widget(
        Paragraph::new(lines).block(panel("WINNERS", "best strategies, live")),
        area,
    );
}

fn jv(v: &Value) -> String {
    match v {
        Value::Null => "n/a".into(),
        Value::String(s) => s.clone(),
        Value::Number(n) => n.as_f64().map_or(n.to_string(), |f| {
            format!("{}", (f * 1000.0).round() / 1000.0)
        }),
        o => o.to_string(),
    }
}

fn footer(f: &mut Frame, area: Rect, state: &LiveState) {
    let line = if state.briefs.is_empty() {
        Line::from(Span::styled("RESEARCH  loading market data...", st(DIM)))
    } else {
        let idx = (state.t0.elapsed().as_secs_f64() / 2.5) as usize % state.briefs.len();
        let (sym, b) = &state.briefs[idx];
        let es = &b["event_study"]["after_big_down_bar"];
        let gap = b["fair_value"]["gap_vs_composite"].as_f64().unwrap_or(0.0);
        Line::from(vec![
            Span::styled("RESEARCH ", bold(ACCENT)),
            Span::styled(format!("{sym}  "), bold(WHITE)),
            Span::raw(jv(&b["trend"]["state"])),
            Span::styled("  |  vol ", st(DIM)),
            Span::raw(jv(&b["volatility"]["regime"])),
            Span::styled("  |  Hurst ", st(DIM)),
            Span::raw(jv(&b["market_character"]["hurst"])),
            Span::styled("  |  vs fair value ", st(DIM)),
            Span::raw(format!("{:+.1}%", gap * 100.0)),
            Span::styled("  |  mispricing z ", st(DIM)),
            Span::raw(jv(&b["fair_value"]["mispricing_z_60"])),
            Span::styled("  |  after crash bars ", st(DIM)),
            Span::raw(format!(
                "{} bps (t={})",
                jv(&es["mean_fwd_return_bps"]),
                jv(&es["t_stat"])
            )),
        ])
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(st(EDGE));
    f.render_widget(Paragraph::new(line).block(block), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use kawanan_app::events::HuntEvent;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn renders_every_panel() {
        let mut state = LiveState::new(
            "offline/quant".into(),
            &["momentum_hunter".to_string()],
            &["DEMO-A".to_string()],
            2,
        );
        state.on_event(HuntEvent::RunStarted {
            run_id: 1,
            symbols: vec!["DEMO-A".into()],
        });
        state.on_event(HuntEvent::Evaluated {
            symbol: "DEMO-A".into(),
            strategy_id: "a".into(),
            name: "rsi dip".into(),
            passed: true,
            sharpe_is: 1.2,
            sharpe_oos: 0.9,
            dsr: 0.97,
            reason: None,
        });
        state.on_event(HuntEvent::GateFunnel {
            symbol: "DEMO-A".into(),
            counts: [1, 1, 1, 1, 1, 1, 1, 1, 1],
        });
        state.drain("12:00:00.000");
        let mut tape = Tape {
            mode: "replay 1d bars".into(),
            ..Default::default()
        };
        for p in [100.0, 101.0, 99.0] {
            tape.push("DEMO-A", p);
        }
        let mut term = Terminal::new(TestBackend::new(150, 42)).unwrap();
        term.draw(|f| draw(f, &state, &tape)).unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        for panel in [
            "MARKET",
            "AGENT SWARM",
            "BACKTEST ENGINE",
            "ROBUSTNESS GATE",
            "WINNERS",
            "RESEARCH",
            "KAWANAN",
        ] {
            assert!(text.contains(panel), "missing panel {panel}");
        }
        assert!(text.contains("rsi dip"));
    }
}
