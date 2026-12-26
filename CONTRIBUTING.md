# Contributing

Pull requests are welcome. The codebase is built to be extended one file at a time.

| Want to add | Where |
|---|---|
| A research agent | `crates/kawanan-app/src/agents/personas.rs` (or just add a name in `kwn.yaml`) |
| An indicator | `crates/kawanan-core/src/dsl/indicators.rs` + register it in `crates/kawanan-core/src/dsl/eval.rs` |
| An LLM provider | `crates/kawanan-app/src/llm/providers.rs` (see `docs/PROVIDERS.md`) |
| A market data source | `crates/kawanan-app/src/data/` |
| A news or calendar source | `crates/kawanan-app/src/news/sources.rs`, `crates/kawanan-app/src/calendar/sources.rs` |
| A trading venue | `crates/kawanan-app/src/exec/` (implement `Broker`) |
| A robustness test | `crates/kawanan-core/src/backtest/gate.rs` + a field in the gate config |
| An API route | `crates/kawanan/src/server/` (annotate with `#[utoipa::path]`, then `bun run gen:api` in `web/`) |

Before you open a PR:

```bash
make lint test
cargo run --release -p kawanan -- demo
```

Tests marked `#[ignore]` need PostgreSQL: `make dev-db`, set `DATABASE_URL`, then
`cargo test --workspace -- --include-ignored`. Web changes: `cd web && bun run typecheck && bun run build`.

Rules of the road: indicators must be causal (no look-ahead), and LLM output must never be executed as code.
