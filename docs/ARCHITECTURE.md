# Architecture

```
crates/
├── kawanan-core/            # pure computation: no I/O, no async
│   └── src/
│       ├── bars.rs          # Bars: columnar f64 OHLCV, unix-ms UTC timestamps
│       ├── synthetic.rs     # deterministic demo market with planted edges (ChaCha8)
│       ├── annualization.rs # periods per year by Market: crypto 365d/24h, idx 242d/5h20m, generic 252d/6.5h
│       ├── dsl/             # parse.rs (validator, error strings), eval.rs (function table, memoised
│       │                    #   evaluator), indicators.rs (causal indicators), strategy.rs (JSON contract)
│       ├── backtest/        # engine, evaluate (full/IS/OOS/walk-forward/2x cost), metrics (Sharpe, PSR, DSR,
│       │                    #   trial clustering), cv (purged CPCV), gate, pairs, sizing, portfolio, parallel (rayon)
│       └── research/        # analyst.rs: the research brief (no LLM)
├── kawanan-app/             # everything with I/O
│   ├── migrations/0001_init.sql
│   └── src/
│       ├── config.rs        # Settings: kwn.yaml + KWN_* env + .env
│       ├── net.rs           # http_client(proxy): every outbound client is built here
│       ├── llm/             # LlmProvider trait, provider registry, offline provider
│       ├── agents/          # personas, prompts, swarm, news-sentiment tool agent
│       ├── data/            # binance, yahoo, stockbit, csv/parquet loaders + bar cache
│       ├── news/            # NewsSource implementations, symbol tagging, news_items store
│       ├── calendar/        # CalendarSource implementations, calendar_events store
│       ├── exec/            # Broker trait, executor, calendars, paper/binance/ajaib/stockbit brokers
│       ├── repo.rs          # Repo trait + in-memory impl (demo, tests)
│       ├── db/, pg/         # PostgreSQL via sqlx: users, secrets, brokers, hunts, and the Repo impl
│       ├── pipeline.rs      # one hunt cycle, champion re-validation, events
│       ├── events.rs        # HuntEvent / UserEvent
│       └── report.rs        # Markdown report + machine JSON
└── kawanan/                 # bin `kwn`
    └── src/
        ├── cli/             # subcommands (usage-rs); docs/CLI.md is generated from them
        ├── server/          # axum + utoipa REST API, auth, SSE, scheduler, static web UI
        └── tui/             # ratatui command center (`kwn live`)
web/                         # SolidJS UI (Vite, Tailwind, TanStack Query), generated API client
```

`kawanan-core` knows nothing about the network, database or async runtime, which is what makes backtests
deterministic and easy to test. `kawanan-app` owns I/O and the research pipeline. `kawanan` is a thin shell:
CLI, HTTP server, TUI. Run `cargo doc --workspace --no-deps --open` for the per-module API docs.

## One hunt cycle

```
for each symbol (bounded by runtime.parallel_symbols; a failing symbol only marks the run `partial`):
    bars   = load_bars()                    # PostgreSQL bar cache; only the missing tail is fetched
    brief  = analyze(bars)                  # trend, vol regime, Hurst, VR, half-life, fair value,
                                            # mispricing z, event study, seasonality
    champs = stored winners                 # re-tested on fresh data (decay -> demotion)
    for generation in 1..G:
        ideas  = swarm.research(brief, leaders, rejects)    # N agents in parallel (Semaphore)
        valid  = Strategy::validate(...)                    # parser whitelist, no code execution
        evals  = evaluate_many(valid)                       # rayon, shared indicator cache per Bars
        apply_gate(all evals so far)                        # DSR over independent idea clusters
        leaders, rejects = top-k, best near-misses          # fed to the next generation
    store strategies
pairs -> portfolio construction -> frozen artifact -> final-holdout replay -> report
```

The final holdout (`backtest.final_holdout_fraction`) is cut before research. Portfolio membership and weights freeze
before it is replayed, and the consumed holdout end is recorded so later runs do not reuse it as unseen data.

## Execution model (no look-ahead)

* Indicators are causal: `output[t]` uses only `input[:t+1]`.
* Signals are evaluated at the **close of bar t** and filled at the **open of bar t+1**.
* Stops and take-profits are checked intrabar against high/low. A gap through the stop fills at the open,
  and if both could trigger in the same bar, the stop is assumed to hit first.
* Costs: `(fee_bps + slippage_bps)` per side, per unit of turnover. A flip pays twice.
* If an exit rule is null and `max_hold_bars` is set, the trade is held for that many bars (event trades).
  If both are null, the trade exits when its entry condition turns false (state trades).
* Shorting is off by default and rejected for `crypto` and `idx` markets (spot only).

## The robustness gate

| Statistic | How |
|---|---|
| In-sample / out-of-sample | Fixed chronological split (`oos_fraction`, default last 30%). Indicators warm up before the split. |
| Walk-forward stability | Sharpe ratio in `wf_folds` consecutive time slices; the share that are positive. |
| Cost stress | Full re-simulation at 2x fees and slippage. |
| CPCV | Purged, embargoed combinatorial splits over development data. |
| Deflated Sharpe Ratio | PSR against the expected maximum Sharpe of N unskilled trials. N and the trial-Sharpe variance come from **correlation-clustered** trials, so 30 re-tunes of one idea count as one idea. |
| Score | `DSR × (0.5·SR_oos + 0.3·min(SR_is,3) + 0.2·clip(Calmar)) × (0.5 + 0.5·WF_positive)` |

Winners are grouped by idea cluster when reported, so a bot gets distinct edges instead of 20 copies of one.

## Why a DSL instead of letting the LLM write code?

1. **Safety:** LLM output is never executed. The parser rejects attribute access, imports, subscripts and lambdas.
2. **Speed:** indicator calls are memoised per dataset, so 1,000 strategies sharing `sma(close,200)` compute it once.
3. **Portability:** rules are readable strings that any bot, language or exchange integration can implement.
4. **No look-ahead by construction:** every function is causal, and negative lags are impossible.

## Execution (trading)

`exec/executor.rs` is generic over a `Broker` trait (`submit`, `cancel`, `positions`, `fills`, `quote`, `rules`, …) and
a `MarketCalendar` (`CryptoCalendar` 24/7 with the UTC date as session; `IdxCalendar` Asia/Jakarta, Mon–Fri, holidays
from the IDX holiday list). Brokers: `PaperBroker` (internal simulator over `paper_ledger`), `BinanceBroker`,
`AjaibBroker`, and `StockbitBroker` (cargo feature `stockbit-trading`, off by default).

The executor fails closed:

* the portfolio must equal the immutable artifact stored for a successful run;
* preview is the default, orders are sent only with `submit=true`;
* a PostgreSQL advisory lock per account; a busy lock returns `busy`;
* reconcile before new work; persist intents before submitting; never retry a submit blindly (after an uncertain
  result, look the order up by client order id);
* a monotonic halt latch when session equity falls by `execution.session_loss_limit`;
* new risk only inside `opening_window_minutes` after the session opens, reductions any time;
* quantities round down to the lot (IDX: 100 shares) or step size; IDX orders are limit orders on the tick grid;
* live accounts need `live_enabled` (password re-check) in addition to `submit`.

## Server

`kwn serve` runs an axum router with a utoipa-generated spec (`/api/openapi.json`, Scalar UI at `/api/docs`), serves
`web/dist` with an SPA fallback, and runs background tasks: news ingest (10 min), calendar ingest (60 min), and the
hunt scheduler (one task per enabled hunt with `schedule_minutes`, under a per-hunt advisory lock).

Every row is scoped by user. Auth is an argon2id password plus a `kwn_session` cookie, or an `Authorization: Bearer kwn_…`
API token; only SHA-256 hashes are stored. Broker credentials and per-user secrets (LLM keys, news keys, proxy) are
AES-256-GCM encrypted with `KWN_MASTER_KEY`. Mutating routes require a JSON body, which doubles as CSRF protection.

The pipeline publishes `HuntEvent`s (`RunStarted`, `MarketTick`, `AgentState`, `Evaluated`, `GateFunnel`, `Winner`,
`Brief`, `RunFinished`) on a broadcast channel. The TUI consumes them in process; `GET /api/v1/events` streams the
caller's events as server-sent events.

## Storage

PostgreSQL, migrations in `crates/kawanan-app/migrations`, applied by `kwn migrate` and at `kwn serve` startup.
Queries are runtime `sqlx` queries, so building needs no database. `kwn demo` and `kwn live --demo` use the in-memory
`Repo` and need none. Reports go to `runtime.reports_dir` (`<user_id>/` subfolders for server runs); the Markdown
report is also stored on the run.

## Networking

Every outbound request uses `net::http_client(proxy)`: UA `kawanan/<version>`, 30 s timeout, at most 5 redirects.
`net.proxy` (http, https or socks5) applies everywhere; `net.proxy_for` overrides it per news or calendar source.

## 24/7 mode

`kwn run --forever` loops: hunt, sleep `interval_minutes`, hunt again, re-validating champions each cycle.
In the server, a scheduled hunt does the same on its own `schedule_minutes`. `SIGTERM` finishes the current cycle
and exits cleanly.
