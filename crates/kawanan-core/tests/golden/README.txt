Golden fixtures generated from the Python reference ( numpy 2.3 / numba 0.62, Python 3.12).
Generator was a throwaway script (deleted). All JSON: NaN/inf -> null. Timestamps: unix ms UTC.

bars_demo_{a,b,c,d}.csv
  Header ts,open,high,low,close,volume. ts is RFC3339 UTC ("2015-01-01T00:00:00Z"). 2520 rows, daily business days.
  Python: data.synthetic.generate_bars("DEMO-A".."DEMO-D", n=2520, interval="1d", seed=7).
  Floats are Python repr (round-trip exact). Rust synthetic.rs need NOT reproduce these; load them as inputs.

indicators.json
  { "<expr>": [f64|null x 2520] } evaluated on DEMO-A. Python: dsl.Evaluator(bars).eval(expr)
  (bool results as 0.0/1.0, scalars broadcast). Covers every FUNCTIONS entry plus hl2, hlc3, ret, dow, hour, month,
  and arithmetic / comparison / constant forms. Tolerance: |a-b| <= 1e-9*max(1,|b|), null <-> NaN.

expressions.json
  [ { "expr": str, "ok": bool, "error": str|null } ]  Python: dsl.parse(expr); error = str(ExprError).
  Includes tests/test_dsl.py cases, every validation message in expr.py, limits (600 chars, 40 calls, period 1..1000).
  Rust parse must give the same ok flag and identical error string.

evaluations.json
  { settings:{backtest,gate (full pydantic dumps),periods_per_year,interval,source}, bars_file, symbol:"DEMO-A",
    brief (analyst brief, research.analyst.analyze(bars, ppy)),
    cases:[{ strategy: Strategy.spec() (JSON fields incl. name/thesis/entry_*/exit_*/stop_loss/take_profit/max_hold_bars/agent/generation),
             evaluation: Evaluation.to_dict() }] }
  Cases: examples/strategies/rsi_dip.json (3) + OfflineProvider(seed=7) output for all 6 personas, generation 1, n=strategies_per_agent,
  de-duplicated by strategy id (35 total). Evaluated on ALL 2520 bars with Settings() defaults via
  backtest.evaluate.evaluate_strategy, then ONE call backtest.gate.apply_gate(all evals, settings.gate)
  (so dsr/trials_eff/cluster/variants/checks/passed/score/reasons depend on the whole set; replay the whole set in this order).
  Rust strategies are replayed from "strategy"; compare metrics at 1e-7 relative, gate passed+reasons exactly.

pairs.json
  { source_config, example_pair_params (the example config portfolio.pairs[0] as is), pair_strategy (PairStrategy.spec(),
    symbols remapped SPY/QQQ -> DEMO-A/DEMO-B), backtest, gate, periods_per_year, bars_files, bars_slice, evaluation }
  Python: evaluate_pair_strategy(dev_bars, pair, cfg.backtest, ppy) then apply_gate([ev], gate).
  Bars used: first N rows of A and B with ts < bars_slice.development_end_ts_ms (final_holdout_fraction cut, as pipeline.py).
  evaluation = Evaluation.to_dict().

portfolio.json
  inputs: portfolio_config (PortfolioConfig dump: the example config portfolio section with the pair remapped), backtest, gate,
    periods_per_year, bars_files {symbol: csv}, development_end_ts_ms, holdout_start, holdout_end, run_id=1, source, interval,
    candidates:[{evaluation: Evaluation.to_dict(), returns: [f64]|null, return_timestamps: [i64]|null}]
    (returns/timestamps only for passed candidates; 132 candidates = 6 personas x 4 symbols (OfflineProvider seed 7, evaluated on the
    development slice, gate applied per symbol) + the DEMO-A/DEMO-B pair evaluation).
  output: plan (PortfolioPlan.to_dict(), includes validation.development from validate_portfolio_development), plan_id, selected_keys,
    holdout_evaluation (evaluate_portfolio(plan, FULL bars).to_dict() + returns + timestamps) or null, holdout_error.
  Python: construct_portfolio(candidates, cfg, development_end=..., run_id=1, source="synthetic", interval="1d",
  holdout_start=..., holdout_end=...). Weights tolerance 1e-9.

report_shapes.json
  { note, winners_latest (report.winners_payload JSON as written to winners_latest.json), portfolio_plan (portfolio_<id>.json) }
  from the Python reference demo (2 generations, seed 7) (Pipeline.run_cycle on DEMO-A..D). SHAPE reference only: compare keys/types, not values.
  Field "generated_at" is a timestamp; "engine" is the old project name (Rust will emit its own).
