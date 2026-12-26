mod bt_common;

use bt_common::*;
use kawanan_core::backtest::BacktestConfig;
use kawanan_core::backtest::cv::{
    CVSplit, combinations, cpcv_splits, evaluate_cpcv, reconstruct_paths,
};
use kawanan_core::backtest::metrics::sharpe;
use std::collections::BTreeMap;

fn ts(n: usize) -> Vec<i64> {
    (0..n as i64).collect()
}

/// Mirrors `BacktestConfig(**config)` (validated) followed by `cpcv_splits`.
fn splits(
    n: usize,
    starts: &[i64],
    ends: &[i64],
    cfg: BacktestConfig,
) -> Result<Vec<CVSplit>, String> {
    cfg.validate()?;
    cpcv_splits(&ts(n), starts, ends, &cfg).map_err(|e| e.msg)
}

fn default_splits() -> Vec<CVSplit> {
    splits(360, &[], &[], BacktestConfig::default()).unwrap()
}

fn range(a: usize, b: usize) -> Vec<usize> {
    (a..b).collect()
}

fn disjoint(train: &[usize], rows: impl Iterator<Item = usize>) -> bool {
    let set: std::collections::HashSet<usize> = train.iter().copied().collect();
    rows.into_iter().all(|r| !set.contains(&r))
}

#[test]
fn default_splits_cover_every_combination_with_disjoint_training() {
    let s = default_splits();
    let groups: Vec<_> = s.iter().map(|x| x.test_groups.clone()).collect();
    assert_eq!(groups, combinations(6, 2));
    assert_eq!(groups.len(), 15);
    for split in &s {
        let expected: Vec<usize> = split
            .test_groups
            .iter()
            .flat_map(|g| range(g * 60, (g + 1) * 60))
            .collect();
        assert_eq!(split.test_indices, expected);
        assert!(disjoint(
            &split.train_indices,
            split.test_indices.iter().copied()
        ));
        assert!(split.train_indices.len() >= 60);
    }
}

#[test]
fn purging_uses_inclusive_actual_event_spans_and_embargo() {
    let s = splits(
        360,
        &[50, 170, 350],
        &[80, 185, -1],
        BacktestConfig::default(),
    )
    .unwrap();
    let split = s.iter().find(|x| x.test_groups == [1, 3]).unwrap();
    let train = &split.train_indices;
    assert!(disjoint(train, 50..81));
    assert!(disjoint(train, 170..186));
    // ceil(0.01 * 360) = 4 rows after each test group.
    assert!(disjoint(train, 120..124));
    assert!(disjoint(train, 240..244));
    for kept in [49, 124, 169, 244, 350] {
        assert!(train.contains(&kept), "{kept}");
    }
    let terminal = s.iter().find(|x| x.test_groups == [0, 5]).unwrap();
    assert!(disjoint(&terminal.train_indices, 350..360));
}

#[test]
fn trade_touching_last_test_bar_purges_future_training_rows() {
    let s = splits(360, &[59], &[70], BacktestConfig::default()).unwrap();
    assert_eq!(s[0].test_groups, [0, 1]);
    assert!(disjoint(&s[0].train_indices, 59..71));
    let boundary = s.iter().find(|x| x.test_groups == [0, 2]).unwrap();
    assert!(!boundary.train_indices.contains(&70));
    assert!(boundary.train_indices.contains(&71));
}

fn scored_for(
    splits: &[CVSplit],
    value: impl Fn(usize, usize) -> f64,
) -> Vec<BTreeMap<usize, Vec<f64>>> {
    splits
        .iter()
        .enumerate()
        .map(|(i, s)| {
            s.test_groups
                .iter()
                .map(|g| (*g, vec![value(i, *g); 60]))
                .collect()
        })
        .collect()
}

#[test]
fn reconstruction_has_five_chronological_paths_each_group_once() {
    let s = default_splits();
    // Deliberately reverse folds: reconstruction is keyed by lexicographic group tuples.
    let scored: Vec<_> = scored_for(&s, |i, g| (i * 10 + g) as f64)
        .into_iter()
        .rev()
        .collect();
    let reversed: Vec<CVSplit> = s.iter().rev().cloned().collect();
    let paths = reconstruct_paths(&reversed, &scored).unwrap();
    assert_eq!(paths.len(), 5);
    for (pi, path) in paths.iter().enumerate() {
        let mut expected = vec![];
        for g in 0..6usize {
            let occ: Vec<usize> = (0..s.len())
                .filter(|i| s[*i].test_groups.contains(&g))
                .collect();
            expected.extend(std::iter::repeat_n((occ[pi] * 10 + g) as f64, 60));
        }
        assert_eq!(*path, expected);
    }
}

#[test]
fn scorer_receives_retained_training_and_separate_flat_test_groups() {
    let series: Vec<f64> = (0..120).flat_map(|_| [-0.01, 0.015, 0.005]).collect();
    let score = |train: &[usize], test: &[usize]| {
        assert!(disjoint(train, test.iter().copied()));
        assert!(test.windows(2).all(|w| w[1] - w[0] == 1));
        Ok(test.iter().map(|i| series[*i]).collect())
    };
    let r = evaluate_cpcv(
        &ts(360),
        &[],
        &[],
        &BacktestConfig::default(),
        252.0,
        &score,
    )
    .unwrap();
    assert!(r.folds.iter().all(|f| f.valid && f.error.is_none()));
    let expected = sharpe(&series, 252.0);
    assert_all_close(&r.path_sharpes, &[expected; 5], 1e-9);
    assert_close(r.median_sharpe.unwrap(), expected, 1e-9);
    assert_eq!(r.positive_paths, Some(1.0));
}

#[test]
fn failed_fold_invalidates_metrics_instead_of_manufacturing_success() {
    let score = |_: &[usize], test: &[usize]| {
        if test[0] == 120 {
            return Err(kawanan_core::backtest::BtError::value(
                "training fit has no variance",
            ));
        }
        Ok((0..test.len())
            .map(|i| if i % 2 == 0 { -0.01 } else { 0.02 })
            .collect())
    };
    let r = evaluate_cpcv(
        &ts(360),
        &[],
        &[],
        &BacktestConfig::default(),
        252.0,
        &score,
    )
    .unwrap();
    let failed: Vec<_> = r.folds.iter().filter(|f| !f.valid).collect();
    assert_eq!(failed.len(), 5);
    assert!(
        failed
            .iter()
            .all(|f| f.error.as_deref().unwrap().contains("no variance"))
    );
    assert!(r.path_sharpes.is_empty() && r.median_sharpe.is_none() && r.positive_paths.is_none());
}

#[test]
fn invalid_or_insufficient_partitions_raise() {
    let c = |g, t| BacktestConfig {
        cpcv_groups: g,
        cpcv_test_groups: t,
        ..Default::default()
    };
    for (n, cfg, needle) in [
        (119, BacktestConfig::default(), "20 scored"),
        (60, c(3, 2), "60 retained"),
        (360, c(10, 5), "45"),
        (
            360,
            BacktestConfig {
                cpcv_test_groups: 6,
                ..Default::default()
            },
            "cpcv_test_groups",
        ),
    ] {
        let e = splits(n, &[], &[], cfg).unwrap_err();
        assert!(e.contains(needle), "{e} !~ {needle}");
    }
}

#[test]
fn invalid_timestamps_raise() {
    for t in [
        vec![0, 1, 1, 3],
        (0..360).rev().collect::<Vec<i64>>(),
        vec![],
    ] {
        let e = cpcv_splits(&t, &[], &[], &BacktestConfig::default()).unwrap_err();
        assert!(e.msg.contains("timestamp"), "{e}");
    }
}

#[test]
fn invalid_event_coordinates_raise() {
    for (s, e) in [
        (vec![1], vec![]),
        (vec![-1], vec![10]),
        (vec![10], vec![9]),
        (vec![0], vec![360]),
        (vec![0], vec![-2]),
    ] {
        let err = cpcv_splits(&ts(360), &s, &e, &BacktestConfig::default()).unwrap_err();
        assert!(err.msg.contains("event"), "{err}");
    }
}

#[test]
fn long_trade_leaving_no_purged_training_is_an_error() {
    let e = splits(360, &[0], &[-1], BacktestConfig::default()).unwrap_err();
    assert!(e.contains("60 retained"), "{e}");
}

#[test]
fn missing_fold_or_nonfinite_test_returns_cannot_form_paths() {
    let s = default_splits();
    let mut scored = scored_for(&s, |_, _| 0.0);
    let e = reconstruct_paths(&s[..s.len() - 1], &scored[..scored.len() - 1]).unwrap_err();
    assert!(e.msg.contains("combination"), "{e}");
    scored[0].get_mut(&0).unwrap()[0] = f64::NAN;
    let e = reconstruct_paths(&s, &scored).unwrap_err();
    assert!(e.msg.contains("finite"), "{e}");
}
