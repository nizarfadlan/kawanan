import * as v from "valibot"
import type { Schemas } from "~/api/client"
import { num, optNum, optStr, strList } from "./common"

type Settings = Schemas["Settings"]

export const PROVIDERS = [
  "offline", "gemini", "openai", "anthropic", "openrouter", "vercel", "groq", "deepseek", "xai", "together", "mistral", "ollama", "lmstudio", "custom"
] as const
/** Env var the server reads from the user's secrets (`llm.<ENV>`) per provider. */
export const PROVIDER_KEY_ENV: Record<string, string | null> = {
  offline: null, gemini: "GEMINI_API_KEY", openai: "OPENAI_API_KEY", anthropic: "ANTHROPIC_API_KEY", openrouter: "OPENROUTER_API_KEY",
  vercel: "AI_GATEWAY_API_KEY", groq: "GROQ_API_KEY", deepseek: "DEEPSEEK_API_KEY", xai: "XAI_API_KEY", together: "TOGETHER_API_KEY",
  mistral: "MISTRAL_API_KEY", ollama: null, lmstudio: null, custom: null
}
export const SOURCES = ["synthetic", "csv", "binance", "ajaib", "yahoo", "stockbit"] as const
export const MARKETS = ["crypto", "idx", "generic"] as const
export const SIZING = ["unit", "volatility_target", "fractional_kelly"] as const
export const PORTFOLIO_SIZING = ["volatility_target", "fractional_kelly"] as const
export const THINKING = ["", "low", "medium", "high", "xhigh"] as const

const AGENTS = ["momentum_hunter", "mean_reversion_sniper", "volatility_breakout", "fair_value_arbitrageur", "regime_switcher", "seasonality_miner"]

export const CRYPTO_SETTINGS: Settings = {
  llm: { provider: "offline", model: "offline", temperature: 0.8, max_output_tokens: 8192, base_url: null, api_key_env: null, thinking_level: null, timeout_s: 180, max_retries: 4, json_mode: null },
  data: { source: "binance", market: "crypto", symbols: ["BTCUSDT", "ETHUSDT", "SOLUSDT"], interval: "1d", start: "2019-01-01", end: null, path: null, bars: 2520, periods_per_year: null },
  swarm: { agents: AGENTS, strategies_per_agent: 6, generations: 3, evolve_top_k: 8, concurrency: 6, seed: null },
  backtest: {
    fee_bps: 10, slippage_bps: 5, allow_short: false, oos_fraction: 0.3, wf_folds: 5, sizing_mode: "unit", target_annual_vol: 0.1,
    volatility_lookback: 20, kelly_fraction: 0.25, max_exposure: 1, final_holdout_fraction: 0.2, cpcv_groups: 6, cpcv_test_groups: 2, cpcv_embargo_fraction: 0.01
  },
  gate: {
    min_trades: 20, min_sharpe_is: 0.5, min_sharpe_oos: 0.5, max_drawdown: 0.35, min_wf_positive: 0.6, min_dsr: 0.9,
    min_stress_sharpe: 0.25, min_cpcv_median_sharpe: 0, min_cpcv_positive_paths: 0.6
  },
  portfolio: {
    max_strategies: 10, max_abs_correlation: 0.7, min_overlap_bars: 60, sizing_mode: "fractional_kelly", target_annual_vol: 0.1,
    kelly_fraction: 0.25, max_gross_exposure: 0.5, max_symbol_exposure: 0.1,
    pairs: [{ kind: "pair", symbol_a: "BTCUSDT", symbol_b: "ETHUSDT", hedge_lookback: 60, entry_z: 2, exit_z: 0.5, max_hold_bars: null }]
  },
  execution: { session_loss_limit: 0.05, opening_window_minutes: 5, poll_seconds: 5, order_timeout_seconds: 60 },
  news: { enabled: false, lookback_hours: 72, max_articles: 20, max_tool_rounds: 2, max_tool_calls: 4 },
  net: { proxy: null, proxy_for: {} },
  runtime: { database_url: null, reports_dir: "reports", workers: 0, parallel_symbols: 3, interval_minutes: 60 }
}

export const IDX_SETTINGS: Settings = {
  ...CRYPTO_SETTINGS,
  data: { ...CRYPTO_SETTINGS.data, source: "yahoo", market: "idx", symbols: ["BBCA.JK", "BBRI.JK", "TLKM.JK", "ASII.JK", "BMRI.JK"] },
  backtest: { ...CRYPTO_SETTINGS.backtest, fee_bps: 20, slippage_bps: 10 },
  portfolio: { ...CRYPTO_SETTINGS.portfolio, pairs: [] }
}

const fraction = (label: string) => num(label, { min: 0, max: 1 })
const openFraction = (label: string) => num(label, { gt: 0, lt: 1 })

const backtest = v.pipe(
  v.object({
    fee_bps: num("Fee", { min: 0 }),
    slippage_bps: num("Slippage", { min: 0 }),
    allow_short: v.boolean(),
    oos_fraction: openFraction("Validation fraction"),
    wf_folds: num("Walk-forward folds", { min: 2, int: true }),
    sizing_mode: v.picklist(SIZING),
    target_annual_vol: num("Target annual vol", { gt: 0 }),
    volatility_lookback: num("Volatility lookback", { min: 2, int: true }),
    kelly_fraction: fraction("Kelly fraction"),
    max_exposure: num("Max exposure", { gt: 0, max: 1 }),
    final_holdout_fraction: openFraction("Final holdout fraction"),
    cpcv_groups: num("CPCV groups", { min: 3, int: true }),
    cpcv_test_groups: num("CPCV test groups", { min: 1, int: true }),
    cpcv_embargo_fraction: num("CPCV embargo fraction", { min: 0, lt: 1 })
  }),
  v.forward(
    v.check(b => b.cpcv_test_groups < b.cpcv_groups, "CPCV test groups must be between 1 and groups - 1"),
    ["cpcv_test_groups"]
  ),
  v.forward(
    v.check(b => b.cpcv_test_groups >= b.cpcv_groups || comb(b.cpcv_groups, b.cpcv_test_groups) <= 45, "CPCV supports at most 45 test-group combinations"),
    ["cpcv_groups"]
  )
)

function comb(n: number, k: number): number {
  let r = 1
  for (let i = 1; i <= Math.min(k, n - k); i++) r = (r * (n - i + 1)) / i
  return Math.round(r)
}

export const HuntFormSchema = v.pipe(
  v.object({
    name: v.pipe(v.string(), v.trim(), v.nonEmpty("Name is required"), v.maxLength(120, "At most 120 characters")),
    schedule_minutes: optNum("Schedule", { min: 1, int: true }),
    enabled: v.boolean(),
    llm: v.object({
      provider: v.picklist(PROVIDERS),
      model: optStr,
      temperature: optNum("Temperature", { min: 0, max: 2 }),
      thinking_level: v.picklist(THINKING),
      base_url: optStr
    }),
    data: v.object({
      source: v.picklist(SOURCES),
      market: v.picklist(MARKETS),
      symbols: strList("Symbols"),
      interval: v.pipe(v.string(), v.trim(), v.nonEmpty("Interval is required")),
      start: optStr,
      end: optStr,
      path: optStr,
      bars: num("Bars", { min: 100, int: true })
    }),
    swarm: v.object({
      agents: strList("Agents"),
      strategies_per_agent: num("Strategies per agent", { min: 1, int: true }),
      generations: num("Generations", { min: 1, int: true }),
      evolve_top_k: num("Evolve top-k", { min: 1, int: true }),
      concurrency: num("Concurrency", { min: 1, int: true }),
      seed: optNum("Seed", { int: true, min: 0 })
    }),
    backtest,
    gate: v.object({
      min_trades: num("Min trades", { min: 0, int: true }),
      min_sharpe_is: num("Min Sharpe in-sample"),
      min_sharpe_oos: num("Min Sharpe validation"),
      max_drawdown: num("Max drawdown", { min: 0 }),
      min_wf_positive: fraction("Min walk-forward positive"),
      min_dsr: fraction("Min DSR"),
      min_stress_sharpe: num("Min stress Sharpe"),
      min_cpcv_median_sharpe: num("Min CPCV median Sharpe"),
      min_cpcv_positive_paths: fraction("Min CPCV positive paths")
    }),
    portfolio: v.object({
      max_strategies: num("Max strategies", { min: 1, int: true }),
      max_abs_correlation: fraction("Max correlation"),
      min_overlap_bars: num("Min overlap bars", { min: 2, int: true }),
      sizing_mode: v.picklist(PORTFOLIO_SIZING),
      target_annual_vol: num("Target annual vol", { gt: 0 }),
      kelly_fraction: fraction("Kelly fraction"),
      max_gross_exposure: num("Max gross exposure", { gt: 0, max: 1 }),
      max_symbol_exposure: num("Max symbol exposure", { gt: 0, max: 1 })
    }),
    execution: v.object({
      session_loss_limit: num("Session loss limit", { gt: 0, lt: 1 }),
      opening_window_minutes: num("Opening window", { min: 1, int: true }),
      poll_seconds: num("Poll seconds", { gt: 0 }),
      order_timeout_seconds: num("Order timeout", { gt: 0 })
    }),
    news: v.object({
      enabled: v.boolean(),
      lookback_hours: num("Lookback hours", { min: 1, int: true }),
      max_articles: num("Max articles", { min: 1, int: true }),
      max_tool_rounds: num("Max tool rounds", { min: 1, int: true }),
      max_tool_calls: num("Max tool calls", { min: 1, int: true })
    }),
    net: v.object({ proxy: optStr }),
    runtime: v.object({
      parallel_symbols: num("Parallel symbols", { min: 1, int: true }),
      workers: num("Workers", { min: 0, int: true }),
      interval_minutes: num("Cycle interval", { gt: 0 })
    })
  }),
  // Cross-field rules of the Rust config (surface only once the individual fields are valid).
  v.forward(
    v.check(i => !(i.backtest.allow_short && i.data.market !== "generic"), "allow_short is not supported for spot crypto or IDX"),
    ["backtest", "allow_short"]
  ),
  v.forward(
    v.check(i => i.data.source !== "csv" || i.data.path !== null, "csv source needs a file or folder path"),
    ["data", "path"]
  )
)

export type HuntFormInput = v.InferInput<typeof HuntFormSchema>
export type HuntFormOutput = v.InferOutput<typeof HuntFormSchema>

const s = (n: number | null | undefined) => (n === null || n === undefined ? "" : String(n))
const z = (x: string | null | undefined) => x ?? ""

export function toFormInput(h: { name: string; schedule_minutes?: number | null; enabled: boolean; config: Settings }): HuntFormInput {
  const c = h.config
  const b = c.backtest, g = c.gate, p = c.portfolio, e = c.execution, n = c.news
  return {
    name: h.name,
    schedule_minutes: s(h.schedule_minutes),
    enabled: h.enabled,
    llm: { provider: c.llm.provider as HuntFormInput["llm"]["provider"], model: z(c.llm.model), temperature: s(c.llm.temperature), thinking_level: (c.llm.thinking_level ?? "") as HuntFormInput["llm"]["thinking_level"], base_url: z(c.llm.base_url) },
    data: { source: c.data.source, market: c.data.market, symbols: c.data.symbols.join(", "), interval: c.data.interval, start: z(c.data.start), end: z(c.data.end), path: z(c.data.path), bars: s(c.data.bars) },
    swarm: { agents: c.swarm.agents.join(", "), strategies_per_agent: s(c.swarm.strategies_per_agent), generations: s(c.swarm.generations), evolve_top_k: s(c.swarm.evolve_top_k), concurrency: s(c.swarm.concurrency), seed: s(c.swarm.seed) },
    backtest: {
      fee_bps: s(b.fee_bps), slippage_bps: s(b.slippage_bps), allow_short: b.allow_short, oos_fraction: s(b.oos_fraction), wf_folds: s(b.wf_folds), sizing_mode: b.sizing_mode,
      target_annual_vol: s(b.target_annual_vol), volatility_lookback: s(b.volatility_lookback), kelly_fraction: s(b.kelly_fraction), max_exposure: s(b.max_exposure),
      final_holdout_fraction: s(b.final_holdout_fraction), cpcv_groups: s(b.cpcv_groups), cpcv_test_groups: s(b.cpcv_test_groups), cpcv_embargo_fraction: s(b.cpcv_embargo_fraction)
    },
    gate: {
      min_trades: s(g.min_trades), min_sharpe_is: s(g.min_sharpe_is), min_sharpe_oos: s(g.min_sharpe_oos), max_drawdown: s(g.max_drawdown), min_wf_positive: s(g.min_wf_positive),
      min_dsr: s(g.min_dsr), min_stress_sharpe: s(g.min_stress_sharpe), min_cpcv_median_sharpe: s(g.min_cpcv_median_sharpe), min_cpcv_positive_paths: s(g.min_cpcv_positive_paths)
    },
    portfolio: {
      max_strategies: s(p.max_strategies), max_abs_correlation: s(p.max_abs_correlation), min_overlap_bars: s(p.min_overlap_bars), sizing_mode: p.sizing_mode,
      target_annual_vol: s(p.target_annual_vol), kelly_fraction: s(p.kelly_fraction), max_gross_exposure: s(p.max_gross_exposure), max_symbol_exposure: s(p.max_symbol_exposure)
    },
    execution: { session_loss_limit: s(e.session_loss_limit), opening_window_minutes: s(e.opening_window_minutes), poll_seconds: s(e.poll_seconds), order_timeout_seconds: s(e.order_timeout_seconds) },
    news: { enabled: n.enabled, lookback_hours: s(n.lookback_hours), max_articles: s(n.max_articles), max_tool_rounds: s(n.max_tool_rounds), max_tool_calls: s(n.max_tool_calls) },
    net: { proxy: z(c.net?.proxy) },
    runtime: { parallel_symbols: s(c.runtime.parallel_symbols), workers: s(c.runtime.workers), interval_minutes: s(c.runtime.interval_minutes) }
  }
}

/** Merge validated form output over the base config; fields the form does not edit (pairs, timeouts, proxy_for…) are kept. */
export function toHuntInput(base: Settings, o: HuntFormOutput): Schemas["HuntInput"] {
  const config: Settings = {
    ...base,
    llm: { ...base.llm, ...o.llm, thinking_level: o.llm.thinking_level || null },
    data: { ...base.data, ...o.data },
    swarm: { ...base.swarm, ...o.swarm },
    backtest: { ...base.backtest, ...o.backtest },
    gate: { ...base.gate, ...o.gate },
    portfolio: { ...base.portfolio, ...o.portfolio },
    execution: { ...base.execution, ...o.execution },
    news: { ...base.news, ...o.news },
    net: { ...base.net, proxy: o.net.proxy },
    runtime: { ...base.runtime, ...o.runtime }
  }
  return { name: o.name, schedule_minutes: o.schedule_minutes, enabled: o.enabled, config }
}

// ---- UI field specs (data-driven rendering of the sections) ----

export type FieldSpec = {
  path: (string | number)[]
  label: string
  kind: "text" | "number" | "select" | "switch"
  options?: readonly string[]
  hint?: string
  placeholder?: string
  span?: 2
}

const f = (path: string[], label: string, kind: FieldSpec["kind"] = "number", extra: Partial<FieldSpec> = {}): FieldSpec => ({ path, label, kind, ...extra })

export const SECTIONS: { id: string; title: string; description: string; fields: FieldSpec[] }[] = [
  {
    id: "llm", title: "Model", description: "Which LLM proposes strategies. API keys are stored per user under Settings → Secrets.",
    fields: [
      f(["llm", "provider"], "Provider", "select", { options: PROVIDERS }),
      f(["llm", "model"], "Model", "text", { placeholder: "provider default" }),
      f(["llm", "temperature"], "Temperature", "number", { hint: "0 – 2" }),
      f(["llm", "thinking_level"], "Thinking level", "select", { options: THINKING, hint: "Gemini 4 only" }),
      f(["llm", "base_url"], "Base URL", "text", { placeholder: "http://localhost:11434/v1", span: 2 })
    ]
  },
  {
    id: "data", title: "Data", description: "Symbols and bars to hunt on. The market sets annualisation (crypto 365d/24h, IDX 242d, generic 252d).",
    fields: [
      f(["data", "source"], "Source", "select", { options: SOURCES }),
      f(["data", "market"], "Market", "select", { options: MARKETS }),
      f(["data", "symbols"], "Symbols", "text", { hint: "comma separated, e.g. BTCUSDT, ETHUSDT or BBCA.JK", span: 2 }),
      f(["data", "interval"], "Interval", "text", { hint: "1d, 4h, 1h, 15m…" }),
      f(["data", "start"], "Start", "text", { placeholder: "2019-01-01" }),
      f(["data", "end"], "End", "text", { placeholder: "latest" }),
      f(["data", "bars"], "Synthetic bars", "number", { hint: "synthetic source only, ≥ 100" }),
      f(["data", "path"], "CSV path", "text", { hint: "csv source: file or folder", span: 2 })
    ]
  },
  {
    id: "swarm", title: "Swarm", description: "How many ideas the agents propose, and how long they evolve.",
    fields: [
      f(["swarm", "agents"], "Agents", "text", { hint: "snake_case names; any new name becomes a custom researcher", span: 2 }),
      f(["swarm", "strategies_per_agent"], "Strategies per agent"),
      f(["swarm", "generations"], "Generations"),
      f(["swarm", "evolve_top_k"], "Evolve top-k"),
      f(["swarm", "concurrency"], "LLM concurrency"),
      f(["swarm", "seed"], "Seed", "number", { hint: "empty = random" })
    ]
  },
  {
    id: "backtest", title: "Backtest", description: "Costs, validation splits and sizing. Spot crypto and IDX cannot short.",
    fields: [
      f(["backtest", "fee_bps"], "Fee (bps / side)"),
      f(["backtest", "slippage_bps"], "Slippage (bps / side)"),
      f(["backtest", "allow_short"], "Allow short", "switch"),
      f(["backtest", "sizing_mode"], "Sizing", "select", { options: SIZING }),
      f(["backtest", "oos_fraction"], "Validation fraction", "number", { hint: "0 – 1 exclusive" }),
      f(["backtest", "final_holdout_fraction"], "Final holdout", "number", { hint: "0 – 1 exclusive" }),
      f(["backtest", "wf_folds"], "Walk-forward folds", "number", { hint: "≥ 2" }),
      f(["backtest", "cpcv_groups"], "CPCV groups", "number", { hint: "≥ 3" }),
      f(["backtest", "cpcv_test_groups"], "CPCV test groups", "number", { hint: "C(groups, test) ≤ 45" }),
      f(["backtest", "cpcv_embargo_fraction"], "CPCV embargo", "number", { hint: "[0, 1)" }),
      f(["backtest", "target_annual_vol"], "Target annual vol"),
      f(["backtest", "volatility_lookback"], "Vol lookback", "number", { hint: "≥ 2" }),
      f(["backtest", "kelly_fraction"], "Kelly fraction", "number", { hint: "0 – 1" }),
      f(["backtest", "max_exposure"], "Max exposure", "number", { hint: "(0, 1]" })
    ]
  },
  {
    id: "gate", title: "Robustness gate", description: "A strategy must pass every check to be a winner.",
    fields: [
      f(["gate", "min_trades"], "Min trades"),
      f(["gate", "min_sharpe_is"], "Min Sharpe in-sample"),
      f(["gate", "min_sharpe_oos"], "Min Sharpe validation"),
      f(["gate", "max_drawdown"], "Max drawdown"),
      f(["gate", "min_wf_positive"], "Min walk-forward positive", "number", { hint: "0 – 1" }),
      f(["gate", "min_dsr"], "Min deflated Sharpe", "number", { hint: "0 – 1" }),
      f(["gate", "min_stress_sharpe"], "Min Sharpe at 2× costs"),
      f(["gate", "min_cpcv_median_sharpe"], "Min CPCV median Sharpe"),
      f(["gate", "min_cpcv_positive_paths"], "Min CPCV positive paths", "number", { hint: "0 – 1" })
    ]
  },
  {
    id: "portfolio", title: "Portfolio", description: "Selection and exposure caps. Hard caps are 50% gross and 10% per symbol.",
    fields: [
      f(["portfolio", "max_strategies"], "Max strategies"),
      f(["portfolio", "max_abs_correlation"], "Max |correlation|", "number", { hint: "0 – 1" }),
      f(["portfolio", "min_overlap_bars"], "Min overlap bars", "number", { hint: "≥ 2" }),
      f(["portfolio", "sizing_mode"], "Sizing", "select", { options: PORTFOLIO_SIZING }),
      f(["portfolio", "target_annual_vol"], "Target annual vol"),
      f(["portfolio", "kelly_fraction"], "Kelly fraction", "number", { hint: "0 – 1" }),
      f(["portfolio", "max_gross_exposure"], "Max gross exposure", "number", { hint: "(0, 1]" }),
      f(["portfolio", "max_symbol_exposure"], "Max symbol exposure", "number", { hint: "(0, 1]" })
    ]
  },
  {
    id: "execution", title: "Execution", description: "Limits used when portfolios are traded from this hunt's config.",
    fields: [
      f(["execution", "session_loss_limit"], "Session loss limit", "number", { hint: "(0, 1)" }),
      f(["execution", "opening_window_minutes"], "Opening window (min)", "number", { hint: "≥ 1" }),
      f(["execution", "poll_seconds"], "Poll seconds"),
      f(["execution", "order_timeout_seconds"], "Order timeout (s)")
    ]
  },
  {
    id: "news", title: "News commentary", description: "Optional post-selection commentary; it never affects selection.",
    fields: [
      f(["news", "enabled"], "Enabled", "switch"),
      f(["news", "lookback_hours"], "Lookback (h)"),
      f(["news", "max_articles"], "Max articles"),
      f(["news", "max_tool_rounds"], "Max tool rounds"),
      f(["news", "max_tool_calls"], "Max tool calls")
    ]
  },
  {
    id: "runtime", title: "Runtime & network", description: "Parallelism and the outbound proxy for this hunt.",
    fields: [
      f(["runtime", "parallel_symbols"], "Parallel symbols", "number", { hint: "≥ 1" }),
      f(["runtime", "workers"], "Backtest workers", "number", { hint: "0 = auto" }),
      f(["runtime", "interval_minutes"], "Cycle interval (min)"),
      f(["net", "proxy"], "Proxy", "text", { placeholder: "socks5://127.0.0.1:1080", span: 2 })
    ]
  }
]
