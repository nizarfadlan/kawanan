use kawanan_core::annualization::{Market, infer_periods_per_year};
use kawanan_core::dsl::{Evaluator, Strategy, indicators as ind, parse};
use kawanan_core::synthetic::{generate, generate_bars};
use serde_json::json;

#[test]
fn unsafe_or_invalid_expressions_rejected() {
    for bad in [
        r#"__import__("os")"#,
        "close.real",
        "close.real()",
        "open[0]",
        "lambda: 1",
        "sma(close, x)",
        "sma(close, 0)",
        "lag(close, -1)",
        "foo(close)",
        "sma(close=1)",
        r#""text""#,
        "[1, 2]",
        "close if 1 else 2",
        "sma(close, 5000)",
    ] {
        assert!(parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn valid_expressions_evaluate() {
    let bars = generate_bars("TEST", 600, "1d", None);
    let ev = Evaluator::new(&bars);
    for good in [
        "rsi(close,14) < 30 and close > sma(close,200)",
        "cross_above(ema(close,12), ema(close,26)) or adx(14) > 25",
        "fv_gap(close,60) < -2",
        "dow == 0",
        "not (close > vwap(20))",
        "zscore(ret,20) < -1.8",
        "macd(close,12,26) > macd_signal(close,12,26,9)",
        "streak(close > sma(close,10), 3)",
        "close < bb_lower(close,20,2.0)",
        "stoch_k(14) < 20 && rising(close,3)",
    ] {
        let c = ev.condition(good).unwrap().unwrap();
        assert_eq!(c.len(), bars.len(), "{good}");
    }
    assert!(ev.condition("  ").unwrap().is_none());
}

#[test]
fn indicators_match_naive() {
    let bars = generate_bars("TEST", 600, "1d", None);
    let c = &bars.close;
    let s = ind::sma(c, 20);
    for i in 19..c.len() {
        let naive = c[i - 19..=i].iter().sum::<f64>() / 20.0;
        assert!((s[i] - naive).abs() <= 1e-9 * naive.abs());
    }
    assert!(s[..19].iter().all(|v| v.is_nan()));
    let w = &c[31..51];
    let mu = w.iter().sum::<f64>() / 20.0;
    let sd = (w.iter().map(|v| (v - mu).powi(2)).sum::<f64>() / 19.0).sqrt();
    assert!((ind::rolling_std(c, 20)[50] - sd).abs() < 1e-9);
    assert_eq!(
        ind::rolling_max(c, 10)[30],
        c[21..31].iter().cloned().fold(f64::MIN, f64::max)
    );
    let rsi = ind::wilder_rsi(c, 14);
    assert!(
        rsi.iter()
            .filter(|v| !v.is_nan())
            .all(|v| (0.0..=100.0).contains(v))
    );
}

#[test]
fn indicators_are_causal() {
    let bars = generate_bars("TEST", 600, "1d", None);
    let e = "fv_gap(close,60) + rsi(close,14) + adx(14) + zscore(close,20)";
    let full = Evaluator::new(&bars).eval_f64(e).unwrap();
    let cut = bars.slice(0, Some(400));
    let part = Evaluator::new(&cut).eval_f64(e).unwrap();
    for i in 0..400 {
        assert!(
            full[i] == part[i] || (full[i].is_nan() && part[i].is_nan()),
            "bar {i}"
        );
    }
}

#[test]
fn strategy_validation_and_id() {
    let s =
        Strategy::from_value(&json!({"name":"a","entry_long":"rsi(close,14) < 30","stop_loss":5}))
            .unwrap();
    assert!((s.stop_loss.unwrap() - 0.05).abs() < 1e-12);
    let same = Strategy::from_value(
        &json!({"name":"different name","entry_long":"rsi(close,14) < 30","stop_loss":0.05}),
    )
    .unwrap();
    assert_eq!(s.id(), same.id());
    assert!(Strategy::from_value(&json!({"name":"no entry"})).is_err());
    let e = Strategy::from_value(&json!({"name":"bad","entry_long":"import os"})).unwrap_err();
    assert_eq!(e, "entry_long: syntax error: invalid syntax");
    assert_eq!(s.spec()["stop_loss"], json!(0.05));
    assert!(s.spec().get("exit_long").is_none());
}

#[test]
fn strategy_id_matches_python_hash() {
    // sha1(json.dumps(core, sort_keys=True))[:12] for entry_long="rsi(close,14) < 30", stop_loss=0.05
    let core = r#"{"entry_long": "rsi(close,14) < 30", "entry_short": null, "exit_long": null, "exit_short": null, "max_hold_bars": null, "stop_loss": 0.05, "take_profit": null}"#;
    use sha1::Digest;
    let want: String = sha1::Sha1::digest(core.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let s =
        Strategy::from_value(&json!({"entry_long":"rsi(close,14) < 30","stop_loss":0.05})).unwrap();
    assert_eq!(s.id(), want[..12]);
}

#[test]
fn synthetic_is_deterministic_and_valid() {
    let a = generate_bars("X", 500, "1d", None);
    let b = generate_bars("X", 500, "1d", None);
    assert_eq!(a.close, b.close);
    for i in 0..a.len() {
        assert!(a.high[i] >= a.open[i].max(a.close[i]) - 1e-9);
        assert!(a.low[i] <= a.open[i].min(a.close[i]) + 1e-9);
    }
    assert!(
        generate("X", 500, "1d", None, 1_420_070_400_000)
            .planted
            .calendar_effect
            .starts_with("dow=")
    );
    assert_ne!(generate_bars("X", 500, "1d", Some(7)).close, a.close);
}

#[test]
fn periods_per_year() {
    assert_eq!(infer_periods_per_year("1d", Market::Generic), 252.0);
    assert_eq!(infer_periods_per_year("1d", Market::Crypto), 365.0);
    assert_eq!(infer_periods_per_year("1h", Market::Crypto), 365.0 * 24.0);
    assert_eq!(infer_periods_per_year("1mo", Market::Generic), 12.0);
    assert_eq!(infer_periods_per_year("1d", Market::Idx), 242.0);
}
