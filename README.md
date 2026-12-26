<div align="center">

# Kawanan

**An open-source, LLM-agnostic quant research desk for crypto and Indonesian stocks. It discovers, stress-tests and ranks trading strategies around the clock.**

*Kawanan* is Indonesian for "swarm". A team of AI agents researches the market in parallel, proposes strategies,
backtests them on years of data and hands you only the ones that survive a strict robustness gate.

[![CI](https://github.com/nizarfadlan/kawanan/actions/workflows/ci.yml/badge.svg)](https://github.com/nizarfadlan/kawanan/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-1.100%2B-dea584.svg)](https://www.rust-lang.org/)
[![License: MIT](https://img.shields.io/badge/license-MIT-2ea44f.svg)](LICENSE)
[![Models](https://img.shields.io/badge/models-Gemini%20%7C%20GPT%20%7C%20Claude%20%7C%20Llama%20%7C%20any-8957e5.svg)](#supported-models)

</div>

---

## Overview

| | |
|---|---|
| **Research agents** | 6 specialists plus an evolver, all running concurrently, across multiple symbols at once |
| **Markets** | Crypto (Binance, Ajaib Coin Exchange) and Indonesian stocks (IDX, via Yahoo `.JK` or Stockbit) |
| **Backtest core** | Native Rust, rayon-parallel; throughput is measured below |
| **Robustness gate** | 8 development checks, including inner validation Sharpe, walk-forward stability, CPCV, 2x cost stress and the Deflated Sharpe Ratio |
| **Models** | Gemini 4 Neon by default; OpenAI, Anthropic, OpenRouter, Groq, DeepSeek, xAI, local models, or no model at all |
| **Context** | News ingestion (RSS and APIs), a world economic calendar, and an IDX corporate-action and holiday calendar |
| **Interfaces** | Web UI (multi-user), REST API with OpenAPI docs, CLI `kwn`, terminal command center |
| **Output** | Ranked leaderboard, signals, and frozen portfolio JSON with separate final-holdout results |
| **Operation** | Runs once or 24/7, re-validates yesterday's winners on fresh data and demotes them when they decay |

---

## Quick start

With Docker (PostgreSQL, API and web UI):

```bash
git clone https://github.com/nizarfadlan/kawanan.git
cd kawanan
cp .env.example .env              # set KWN_MASTER_KEY: openssl rand -base64 32
docker compose up -d              # http://localhost:8000, the first account you register becomes admin
```

Or just try the engine, with no database and no API key:

```bash
cargo run --release -p kawanan -- demo           # plain terminal report
cargo run --release -p kawanan -- live --demo    # full-screen command center
```

The demo market is synthetic and contains hidden, known inefficiencies. The swarm is not told what they are. Out of
hundreds of strategies tested per run, only a handful survive, and they are the ones exploiting the hidden edge.
That is the point of the demo: it shows the machinery finds real structure and rejects noise.

To research a real market, create a config and run a hunt:

```bash
cargo run -p kawanan -- init                     # writes kwn.yaml and .env
export DATABASE_URL=postgres://kawanan:kawanan@localhost:5432/kawanan   # `make dev-db` starts one
cargo run -p kawanan -- migrate
cargo run -p kawanan -- user add you@example.com --admin
cargo run -p kawanan -- run
```

The starter config hunts `BTCUSDT, ETHUSDT, SOLUSDT` on Binance daily bars with one explicit `BTCUSDT/ETHUSDT` pair
(60-bar hedge lookback, entry z-score 2.0, exit z-score 0.5). An IDX alternative (`source: yahoo`, `market: idx`,
`BBCA.JK`, …) is in the comments of [kwn.example.yaml](kwn.example.yaml). Its `offline` model provider needs no LLM
credentials; choose a hosted or local model for LLM-generated research. Research loops only with `--forever`, and
research commands never place orders.

---

## Live command center

`kwn live` is a full-screen terminal dashboard for the hunt:

| Panel | What it shows |
|---|---|
| **Market** | Live Binance prices (or a high-speed replay for other sources) with per-symbol hunt progress |
| **Agent swarm** | Every agent's state in real time: thinking, ready, ideas produced, latest idea |
| **Backtest engine** | Each strategy as it is scored: pass or fail, Sharpe in and out of sample, Deflated Sharpe, and the reason it was rejected |
| **Robustness gate** | A funnel showing how many strategies survive each of the eight development checks |
| **Winners** | The best distinct strategies so far, updated live |
| **Research** | The analyst's current read of each market: regime, fair value, mispricing, shock behaviour |

The web UI shows the same events live on a hunt's page (server-sent events from `/api/v1/events`).

---

## How it works

```mermaid
flowchart LR
    D[(Market data<br/>Binance, Ajaib, Yahoo/IDX,<br/>Stockbit, CSV)] --> A[Quant Analyst<br/>regime, volatility, Hurst<br/>fair value, mispricing<br/>event study, seasonality]
    A --> S{{Agent swarm<br/>parallel LLM calls}}
    S --> M1[Momentum Hunter]
    S --> M2[Mean-Reversion Sniper]
    S --> M3[Volatility Breakout]
    S --> M4[Fair-Value Arbitrageur]
    S --> M5[Regime Strategist]
    S --> M6[Seasonality Miner]
    M1 & M2 & M3 & M4 & M5 & M6 --> V[Validator<br/>LLM output is never executed]
    V --> B[Rust backtester<br/>next-open fills, costs]
    B --> G[Robustness gate<br/>8 development checks]
    G -->|leaders and rejects| E[Strategy Evolver]
    E --> S
    G -->|winners| W[Leaderboard, signals,<br/>portfolio, API, bot JSON]
```

1. **Research.** A quant analyst (pure statistics, no LLM) builds a brief for each market: trend and volatility regime,
   Hurst exponent, variance ratio, mean-reversion half-life, three fair-value models with mispricing z-scores, an event
   study of what follows shock bars, and calendar seasonality.
2. **Ideation.** Six specialist agents read the brief concurrently and propose strategies in a strict rule language.
3. **Validation.** Every rule is parsed against a whitelist. Nothing the model writes is executed as code.
4. **Backtesting.** Strategies are simulated with signals at the close, fills at the next open, intrabar stops,
   fees and slippage.
5. **Gating.** Eight development checks test trading activity, risk and robustness; passing is not proof of a profitable edge.
6. **Evolution.** Leaders and the reasons others failed are fed back; agents produce improved variants for several generations.
7. **Persistence.** Winners are stored, re-tested every cycle on fresh data, and demoted if they stop working.

---

## The robustness gate

Run 500 random strategies and a few will always look excellent by chance. The gate is designed to reject them.
A strategy is reported as a winner only if it passes every test:

| # | Test | What it rejects |
|---|---|---|
| 1 | At least 20 trades | Results driven by a handful of lucky trades |
| 2 | Sharpe ≥ 0.5 in-sample | Ideas with no edge |
| 3 | Sharpe ≥ 0.5 on inner development validation (30% of development history) | Weak validation performance; this split participates in search feedback |
| 4 | Maximum drawdown ≤ 35% | Strategies no one could hold through |
| 5 | Positive Sharpe in at least 60% of walk-forward periods | One good year carrying the whole backtest |
| 6 | Still profitable at 2x fees and slippage | Edges that exist only on paper |
| 7 | Deflated Sharpe Ratio ≥ 0.90 (Bailey and López de Prado, 2014) | Selection luck from testing many ideas. Trials are correlation-clustered, so 30 re-tunes of one idea count as one idea. |
| 8 | CPCV median path Sharpe ≥ 0 and positive paths ≥ 60% | Fragility across purged combinatorial development splits |

All thresholds live in `kwn.yaml` (`gate:`). Every rejection carries its reason, and those reasons are fed back to the agents.
Winners are grouped by idea cluster, so you receive distinct edges rather than twenty copies of one.

The final 20% holdout is reserved before research. Portfolio membership and fitted weights freeze before
its replay; final-holdout results are separate from development ranking. A failed holdout does not trigger
reselection. Once inspected, those dates are not newly unseen evidence for a changed portfolio; forward
validation needs at least 60 later completed sessions. CPCV diagnoses fixed candidates, not the entire LLM search.

---

## Supported models

Each provider is a plain HTTP integration, with no vendor SDK dependencies.

| Provider | Usage | Key |
|---|---|---|
| Google Gemini 4 Neon (default) | `--provider gemini --model gemini-4-neon` | `GEMINI_API_KEY` |
| OpenAI | `--provider openai --model <model-id>` | `OPENAI_API_KEY` |
| Anthropic | `--provider anthropic --model claude-opus-5-5` | `ANTHROPIC_API_KEY` |
| OpenRouter | `--provider openrouter --model <vendor/model>` | `OPENROUTER_API_KEY` |
| Vercel AI Gateway | `--provider vercel --model google/gemini-4-neon` | `AI_GATEWAY_API_KEY` |
| Groq, DeepSeek, xAI, Together, Mistral | `--provider <name> --model <model-id>` | `<NAME>_API_KEY` |
| Ollama, LM Studio (local) | `--provider ollama --model <model>` | not required |
| Any OpenAI-compatible endpoint | `--provider custom` with `llm.base_url` | optional |
| Offline quant templates | `--provider offline` | not required |

`kwn providers` lists which keys are configured. For Gemini 4, reasoning depth is set with
`llm.thinking_level: low | medium | high | xhigh`. The CLI reads keys from the environment; the server reads each user's
own keys, stored encrypted (Settings > secrets). Adding a provider is one line in
[crates/kawanan-app/src/llm/providers.rs](crates/kawanan-app/src/llm/providers.rs); see [docs/PROVIDERS.md](docs/PROVIDERS.md).

---

## Data sources

| `data.source` | Coverage | Setup |
|---|---|---|
| `binance` | Spot crypto pairs (`BTCUSDT`), 1-minute to monthly bars | None (public market data) |
| `ajaib` | Ajaib Coin Exchange pairs (`BTC_USDT`), intervals `1m,15m,1h,4h,1d,1w` | Your Ajaib API credentials |
| `yahoo` | IDX stocks as `BBCA.JK`, plus other Yahoo symbols | None |
| `stockbit` | IDX stocks, history through your Stockbit session | Stockbit session (Settings, or `kwn stockbit login`) |
| `csv` | Your own OHLCV files, CSV or Parquet | `data.path` |
| `synthetic` | Demo market with planted inefficiencies | None |

`data.market` (`crypto`, `idx`, `generic`) sets annualization: crypto 365 days of 24 h, IDX
242 sessions of 5 h 20 m, generic 252 days of 6.5 h. It defaults from the source. Bars are cached in PostgreSQL and only
completed bars are used: IDX bars count once the session has closed, crypto bars one minute after the UTC close.
Spot markets cannot short, so `backtest.allow_short` defaults to `false` and is rejected for `crypto` and `idx`.

## News and calendars

News is ingested into the database (the server refreshes it every 10 minutes, `kwn news fetch` does it on demand) and is
available to the optional news-sentiment agent and the UI. A failing source logs a warning and is skipped; the others
still run.

| Kind | Sources |
|---|---|
| IDX news | Kontan RSS, CNBC Indonesia RSS; Bisnis RSS is opt-in (`news.sources`) because it refuses non-browser clients |
| Crypto news | CoinDesk and Cointelegraph RSS; CryptoPanic with a `news.CRYPTOPANIC_TOKEN` secret |
| Global news | GDELT DOC 2.0 (IHSG and crypto queries); Finnhub with a `news.FINNHUB_API_KEY` secret |
| World economic calendar | Forex Factory weekly JSON feed (refreshed at most hourly) |
| IDX calendar | Corporate actions from idx.co.id (falls back to IPOT, and merges Stockbit rows when a session exists); exchange holidays |

Some sites (idx.co.id, Bisnis) block datacenter and non-browser clients. Set `net.proxy` (or `KWN_PROXY`) to route every
outbound request through an http, https or socks5 proxy, or `net.proxy_for: {source: url}` for one source.
Optional `news.enabled: true` adds post-selection commentary using a native-tool-capable model; it never changes
historical selection, frozen weights or order eligibility.

---

## Trading

Research never trades. Execution is a separate, explicit step on a stored, frozen portfolio:

```bash
kwn portfolio --json                                   # the frozen artifact of the latest successful run
kwn trade <portfolio_id> --account <account-uuid>       # preview: reads state, sends nothing
kwn trade <portfolio_id> --account <account-uuid> --submit
```

| Venue | `paper` | `testnet` | `demo` | `live` |
|---|---|---|---|---|
| Paper (internal simulator) | yes | n/a | n/a | n/a |
| Binance spot | n/a | yes | yes | yes |
| Ajaib Coin Exchange | n/a | simulator | n/a | yes |
| Stockbit (IDX) | n/a | simulator | n/a | yes, unofficial API, feature-gated |

Ajaib documents no testnet and Stockbit has no sandbox, so their `testnet` environment is the internal simulator fed
with real market data, labelled `simulated` in the API and UI. The paper simulator fills at the last quote with your
`fee_bps` and `slippage_bps`.

**Stockbit trading uses an unofficial API.** It is compiled out unless you build with `--features stockbit-trading`,
needs `enable-live` on the account, your PIN stored encrypted, and your own Stockbit session. It can break without
notice and may violate Stockbit's terms of service, with consequences for your account. You accept that risk by
turning it on.

Safety rules, all venues:

* A live account sends orders only when it has `live_enabled` (set with your password via the UI or
  `kwn broker enable-live <id>`) **and** the call is an explicit submit; otherwise the API answers 403.
* Preview is the default. Continuous polling needs `--forever`; `run`, `live`, `signals` and `export` never place orders.
* The portfolio must equal the immutable artifact of a successful run. Intents are persisted before submitting, a submit
  is never retried blindly, and unknown orders block new risk until reconciled.
* New daily-signal trades are allowed only in the first `opening_window_minutes` (default 5) after the session opens
  (crypto: 00:00 UTC; IDX: 09:00 WIB). A missed window means no late trade (`missed_window`). Risk-reducing orders can run any time.
* Spot only: negative targets are rejected. Crypto orders are market orders; IDX orders are limit orders at the best
  ask/bid on the exchange tick grid, in lots of 100 shares. Pair legs are non-atomic and can leave residual exposure.
* Defaults: quarter Kelly, a downward-only 10% annual-volatility target, 50% gross exposure and 10% per symbol,
  no leverage. A 5% session loss latches a halt on new risk; it is not a guaranteed maximum loss.
* Broker credentials are AES-256-GCM encrypted with `KWN_MASTER_KEY`.

No account-level readiness is claimed for any venue until you have run a read-only preview and, for Binance, a testnet
smoke test yourself. No strategy, model or risk limit promises profits.

---

## Bot integration

Each cycle stores winners and a frozen portfolio. Fetch them over the API with a token (Settings > API tokens):

```bash
curl -H "Authorization: Bearer $KWN_TOKEN" http://localhost:8000/api/v1/portfolios/latest
```

[examples/bot_integration.sh](examples/bot_integration.sh) fetches the latest portfolio and requests an execution
**preview** (`submit: false`). The OpenAPI spec is at `/api/openapi.json` and the interactive docs at `/api/docs`.
Single strategies can be exported with `kwn export bot.json` and `kwn signals --json`. Rules are readable expressions
such as `rsi(close,14) < 30 and close > sma(close,200)`; single-strategy exports are not executable portfolio orders.

---

## Performance

| Measurement | Result |
|---|---|
| Core simulation, 10 years of daily bars with stops and costs | ~16 µs |
| Full scorecard per strategy (signals, in/out-of-sample, walk-forward, 2x-cost re-run), 1 core | ~900 per second |
| Full scorecard per strategy, 16 threads | ~6,400 per second |
| Strategies scored per minute (best) | ~385,000 |

Measured with `kwn bench` (1000 strategies x 2520 bars) on a 12th Gen Intel Core i7-1270P, 16 threads. The LLM is the slow
step, so agents and symbols run concurrently and the backtester never holds them up.

---

## Architecture and tech stack

| Layer | Choice |
|---|---|
| Core | Rust workspace: `kawanan-core` (pure computation), `kawanan-app` (I/O, pipeline), `kawanan` (bin `kwn`) |
| Backtest | Hand-ported causal indicators, rayon for parallel scoring |
| Strategy language | Whitelisted expression DSL with memoised indicators |
| Agents | tokio fan-out with semaphores, parallel symbols |
| LLM layer | reqwest, retries with exponential backoff, no vendor SDKs |
| Storage | PostgreSQL (sqlx), per-user data; bars cached in the database |
| API | axum, utoipa (OpenAPI), argon2id auth, server-sent events |
| Web | SolidJS, Tailwind CSS, TanStack Query, generated OpenAPI client |
| Terminal UI | ratatui |
| Operations | Docker, docker-compose, GitHub Actions |

Details: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)

---

## CLI reference

Every command, flag and default is in [docs/CLI.md](docs/CLI.md) (generated from the CLI definition). Main commands:

| Command | Description |
|---|---|
| `kwn demo` | Zero-setup demo report on the synthetic market (no database) |
| `kwn live [--demo]` | Full-screen live command center |
| `kwn run [--forever]` | Run the hunt once or continuously |
| `kwn research SYMBOL` | Print the research brief the agents receive |
| `kwn backtest FILE.json` | Run your own strategies through the same gate |
| `kwn leaderboard`, `kwn signals`, `kwn export` | Inspect and export winners |
| `kwn portfolio` | Read a stored frozen portfolio |
| `kwn trade ID --account UUID [--submit]` | Preview or submit a frozen portfolio to a broker account |
| `kwn serve` | HTTP API and web UI |
| `kwn migrate`, `kwn user`, `kwn broker` | Database, users and broker accounts |
| `kwn news`, `kwn calendar`, `kwn stockbit` | Ingest and list news and calendars; manage a Stockbit session |
| `kwn bench`, `kwn providers`, `kwn init`, `kwn openapi` | Utilities |

Commands other than `demo`, `live --demo`, `bench`, `openapi`, `providers` and `init` need `DATABASE_URL`.

---

## Extending

Add a research agent by name. Any snake_case name becomes a new researcher with its own mandate:

```yaml
swarm:
  agents: [momentum_hunter, fair_value_arbitrageur, funding_squeeze_hunter, my_house_style]
```

Run hand-written strategies through the gate:

```bash
kwn backtest examples/strategies/rsi_dip.json --symbol BTCUSDT
```

The rule language has 30+ functions: moving averages, RSI, MACD, ADX, ATR, Bollinger bands, stochastics, VWAP,
regression fair value, mispricing gap, z-scores, percentile ranks, crossovers and calendar variables.
See [docs/STRATEGY_DSL.md](docs/STRATEGY_DSL.md).

---

## Deployment

```bash
cp .env.example .env              # DATABASE_URL, KWN_MASTER_KEY, optional LLM keys
cp kwn.example.yaml kwn.yaml      # default hunt settings (hunts created in the UI carry their own config)
docker compose up -d              # PostgreSQL + API + web UI + scheduler on http://localhost:8000
```

Sign-up is closed after the first (admin) account unless `KWN_ALLOW_SIGNUP=true`. Put the server behind HTTPS; the
session cookie is `Secure` unless `KWN_COOKIE_SECURE=false`. Enable a hunt's schedule in the UI and the server runs it.

Contributions are welcome. Agents, indicators, providers, data sources and brokers are each a single file; see [CONTRIBUTING.md](CONTRIBUTING.md).

---

## Disclaimer

This project is a research tool. It is not financial advice and does not guarantee profits. Backtests are hypothetical,
past performance does not predict future results, and markets change. The robustness gate removes many false positives
but cannot remove risk. Test any strategy on a simulator or testnet before committing capital, never trade money you cannot
afford to lose, and make sure your use complies with the regulations that apply to you.

## Acknowledgements

Kawanan is a fork of [roan-maverick/ai-trading-strategy-agents](https://github.com/roan-maverick/ai-trading-strategy-agents).
Thank you to [roan-maverick](https://github.com/roan-maverick) for the original research desk, robustness gate and strategy DSL that this project is built on.
IDX data access uses [fzn0x/idx (ihsg-cli)](https://github.com/fzn0x/idx) (MIT).

## License

[MIT](LICENSE)
