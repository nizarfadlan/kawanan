mod bt_common;

use bt_common::*;
use kawanan_core::research::analyst::{half_life, hurst_exponent, variance_ratio};
use kawanan_core::research::{analyze, brief_markdown};
use kawanan_core::synthetic::generate_bars;

#[test]
fn research_brief_has_the_essentials() {
    let brief = analyze(&generate_bars("DEMO-B", 2520, "1d", None), 252.0);
    for key in [
        "trend",
        "volatility",
        "market_character",
        "fair_value",
        "seasonality",
        "event_study",
    ] {
        assert!(brief.get(key).is_some(), "{key}");
    }
    // the planted overreaction edge is visible
    assert!(
        brief["event_study"]["after_big_down_bar"]["t_stat"]
            .as_f64()
            .unwrap()
            > 2.0,
        "{}",
        brief["event_study"]
    );
    assert!(brief_markdown(&brief).contains("DEMO-B"));
}

#[test]
fn character_statistics_separate_trending_from_mean_reverting() {
    let noise = normals(5, 3000, 0.0, 0.01);
    let walk: Vec<f64> = noise
        .iter()
        .scan(0.0, |s, x| {
            *s += x;
            Some(*s)
        })
        .collect();
    let mut ou = vec![0.0f64];
    for e in &noise[1..] {
        let last = *ou.last().unwrap();
        ou.push(last * 0.8 + e);
    }
    assert!((hurst_exponent(&walk, 50) - 0.5).abs() < 0.12);
    assert!(hurst_exponent(&ou, 50) < 0.35);
    assert!(half_life(&ou).is_finite() && half_life(&ou) < 5.0);
    assert!(half_life(&walk) > 20.0);
    assert!((variance_ratio(&noise, 5) - 1.0).abs() < 0.2);
}
