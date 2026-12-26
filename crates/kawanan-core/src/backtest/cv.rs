//! Purged fixed-candidate CPCV splits and chronological held-out path reconstruction.
use std::collections::BTreeMap;

use super::metrics::sharpe;
use super::num::{array_split, median};
use super::types::{BacktestConfig, BtError, Result, math_comb};

/// `score_group(train_indices, test_indices)` callback of `evaluate_cpcv`.
pub type GroupScorer<'a> = dyn Fn(&[usize], &[usize]) -> Result<Vec<f64>> + 'a;

/// Scored returns per test group of one fold.
pub type GroupReturns = BTreeMap<usize, Vec<f64>>;

#[derive(Debug, Clone)]
pub struct CVSplit {
    pub train_indices: Vec<usize>,
    pub test_indices: Vec<usize>,
    pub test_groups: Vec<usize>,
}

#[derive(Debug, Clone)]
pub struct CVFoldResult {
    pub test_groups: Vec<usize>,
    pub valid: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CPCVResult {
    pub path_sharpes: Vec<f64>,
    pub median_sharpe: Option<f64>,
    pub positive_paths: Option<f64>,
    pub folds: Vec<CVFoldResult>,
}

/// Python tuple repr of a group combination, e.g. `(0, 1)` / `(3,)`.
fn tuple_repr(g: &[usize]) -> String {
    match g {
        [one] => format!("({one},)"),
        _ => format!(
            "({})",
            g.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// Lexicographic k-combinations of `0..n` (`itertools.combinations`).
pub fn combinations(n: usize, k: usize) -> Vec<Vec<usize>> {
    let mut out = vec![];
    if k > n || k == 0 {
        return out;
    }
    let mut cur: Vec<usize> = (0..k).collect();
    loop {
        out.push(cur.clone());
        let mut i = k;
        let pivot = loop {
            if i == 0 {
                break None;
            }
            i -= 1;
            if cur[i] != i + n - k {
                break Some(i);
            }
        };
        let Some(i) = pivot else { return out };
        cur[i] += 1;
        for j in i + 1..k {
            cur[j] = cur[j - 1] + 1;
        }
    }
}

/// Partition untrimmed bars; purge whole inclusive trade intervals touching test bars.
///
/// Event endpoints use the timestamps' bar coordinates, including warmup rows. An open
/// terminal event may use end=-1, which means the last observation, not an absent event.
/// Embargo excludes rows immediately after each test group, never pre-test prices.
pub fn cpcv_splits(
    timestamps: &[i64],
    event_start: &[i64],
    event_end: &[i64],
    cfg: &BacktestConfig,
) -> Result<Vec<CVSplit>> {
    let n = timestamps.len();
    if n < 1 {
        return Err(BtError::value(
            "CPCV requires a nonempty one-dimensional timestamp array",
        ));
    }
    if timestamps.windows(2).any(|w| w[1] <= w[0]) {
        return Err(BtError::value(
            "CPCV timestamps must be finite, unique and increasing",
        ));
    }
    let groups = cfg.cpcv_groups;
    let test_count = cfg.cpcv_test_groups;
    if !(1 <= test_count && test_count < groups) || math_comb(groups, test_count) > 45 {
        return Err(BtError::value(
            "CPCV requires 1 <= test_groups < groups and at most 45 folds",
        ));
    }
    if !(0.0..1.0).contains(&cfg.cpcv_embargo_fraction) {
        return Err(BtError::value("CPCV embargo fraction must be in [0, 1)"));
    }
    let chunks = array_split(n, groups);
    if chunks.iter().any(|(a, b)| b - a < 20) {
        return Err(BtError::value(
            "CPCV requires at least 20 scored bars per group",
        ));
    }
    if event_start.len() != event_end.len() {
        return Err(BtError::value(
            "CPCV event starts and ends must be matching one-dimensional arrays",
        ));
    }
    let mut ends: Vec<i64> = event_end.to_vec();
    if !event_start.is_empty() {
        let ni = n as i64;
        if event_start.iter().any(|s| *s < 0 || *s >= ni)
            || event_end.iter().any(|e| *e < -1 || *e >= ni)
        {
            return Err(BtError::value(
                "CPCV event coordinates are outside the timestamp array",
            ));
        }
        for e in ends.iter_mut() {
            if *e == -1 {
                *e = ni - 1;
            }
        }
        if ends.iter().zip(event_start).any(|(e, s)| e < s) {
            return Err(BtError::value(
                "CPCV events must end at or after their start",
            ));
        }
    }
    let embargo = (cfg.cpcv_embargo_fraction * n as f64).ceil() as usize;
    let mut splits = vec![];
    for chosen in combinations(groups, test_count) {
        let mut train = vec![true; n];
        for &g in &chosen {
            let (first, stop) = chunks[g];
            let last = stop - 1;
            for x in train.iter_mut().take(n.min(last + embargo + 1)).skip(first) {
                *x = false;
            }
            for (s, e) in event_start.iter().zip(&ends) {
                if *s as usize <= last && *e as usize >= first {
                    for x in train.iter_mut().take(*e as usize + 1).skip(*s as usize) {
                        *x = false;
                    }
                }
            }
        }
        let train_indices: Vec<usize> = (0..n).filter(|i| train[*i]).collect();
        if train_indices.len() < 60 {
            return Err(BtError::value(format!(
                "CPCV fold {} has fewer than 60 retained training observations",
                tuple_repr(&chosen)
            )));
        }
        let test_indices: Vec<usize> = chosen
            .iter()
            .flat_map(|g| chunks[*g].0..chunks[*g].1)
            .collect();
        splits.push(CVSplit {
            train_indices,
            test_indices,
            test_groups: chosen,
        });
    }
    Ok(splits)
}

/// Use each group's j-th lexicographic held-out occurrence in chronological path j.
///
/// Each mapping contains the scored, flat-start and terminal-liquidated returns for every
/// test group of that fold. No training position or fitted state is carried between groups.
pub fn reconstruct_paths(
    splits: &[CVSplit],
    group_returns: &[GroupReturns],
) -> Result<Vec<Vec<f64>>> {
    if splits.is_empty() || splits.len() != group_returns.len() {
        return Err(BtError::value(
            "CPCV needs one group-return mapping per fold",
        ));
    }
    let mut all_groups: Vec<usize> = splits
        .iter()
        .flat_map(|s| s.test_groups.iter().copied())
        .collect();
    all_groups.sort_unstable();
    all_groups.dedup();
    if all_groups.iter().enumerate().any(|(i, g)| *g != i) {
        return Err(BtError::value(
            "CPCV group IDs must be contiguous from zero",
        ));
    }
    let test_count = splits[0].test_groups.len();
    let expected = combinations(all_groups.len(), test_count);
    let mut actual: Vec<Vec<usize>> = splits.iter().map(|s| s.test_groups.clone()).collect();
    actual.sort();
    if actual != expected {
        return Err(BtError::value(
            "CPCV reconstruction requires each test-group combination exactly once",
        ));
    }
    let mut occurrences: Vec<Vec<&[f64]>> = vec![vec![]; all_groups.len()];
    let mut order: Vec<usize> = (0..splits.len()).collect();
    order.sort_by(|a, b| splits[*a].test_groups.cmp(&splits[*b].test_groups));
    for index in order {
        let split = &splits[index];
        let scored = &group_returns[index];
        let mut keys: Vec<usize> = scored.keys().copied().collect();
        keys.sort_unstable();
        let mut want = split.test_groups.clone();
        want.sort_unstable();
        if keys != want {
            return Err(BtError::value(
                "CPCV fold is missing a test group or contains an unexpected group",
            ));
        }
        for &group in &split.test_groups {
            let returns = &scored[&group];
            if returns.len() < 20 || returns.iter().any(|x| !x.is_finite()) {
                return Err(BtError::value(
                    "CPCV test groups need at least 20 finite scored returns",
                ));
            }
            if occurrences[group]
                .first()
                .is_some_and(|first| first.len() != returns.len())
            {
                return Err(BtError::value(
                    "CPCV occurrences of a group must cover the same observations",
                ));
            }
            occurrences[group].push(returns);
        }
    }
    let n_paths = math_comb(all_groups.len() - 1, test_count - 1);
    Ok((0..n_paths)
        .map(|j| {
            all_groups
                .iter()
                .flat_map(|g| occurrences[*g][j].iter().copied())
                .collect()
        })
        .collect())
}

/// Score a fixed candidate using a training-fit/flat-test callback, never evolution CV.
///
/// `score_group(train_indices, test_indices)` must fit only retained training rows, freeze
/// fitted sizes, start this contiguous test group flat, and charge its entry and exit costs.
/// Prior observed prices may warm indicators. It must return one net return per test bar.
/// Data/fitting failures invalidate the candidate and remain visible in fold metadata.
pub fn evaluate_cpcv(
    timestamps: &[i64],
    event_start: &[i64],
    event_end: &[i64],
    cfg: &BacktestConfig,
    periods_per_year: f64,
    score_group: &GroupScorer,
) -> Result<CPCVResult> {
    if !periods_per_year.is_finite() || periods_per_year <= 0.0 {
        return Err(BtError::value(
            "periods_per_year must be positive and finite",
        ));
    }
    let splits = cpcv_splits(timestamps, event_start, event_end, cfg)?;
    let chunks = array_split(timestamps.len(), cfg.cpcv_groups);
    let mut result = CPCVResult::default();
    let mut fold_returns: Vec<GroupReturns> = vec![];
    for split in &splits {
        let mut scored = BTreeMap::new();
        let mut failure: Option<String> = None;
        for &group in &split.test_groups {
            let indices: Vec<usize> = (chunks[group].0..chunks[group].1).collect();
            let attempt = score_group(&split.train_indices, &indices).and_then(|r| {
                if r.len() != indices.len() || r.iter().any(|x| !x.is_finite()) {
                    Err(BtError::value(
                        "scorer must return one finite net return per test observation",
                    ))
                } else {
                    Ok(r)
                }
            });
            match attempt {
                Ok(r) => {
                    scored.insert(group, r);
                }
                Err(e) => {
                    failure = Some(e.msg);
                    break;
                }
            }
        }
        result.folds.push(CVFoldResult {
            test_groups: split.test_groups.clone(),
            valid: failure.is_none(),
            error: failure,
        });
        fold_returns.push(scored);
    }
    if !result.folds.iter().all(|f| f.valid) {
        return Ok(result);
    }
    let paths = reconstruct_paths(&splits, &fold_returns)?;
    result.path_sharpes = paths.iter().map(|p| sharpe(p, periods_per_year)).collect();
    result.median_sharpe = Some(median(&result.path_sharpes));
    result.positive_paths = Some(
        result.path_sharpes.iter().filter(|s| **s > 0.0).count() as f64
            / result.path_sharpes.len() as f64,
    );
    Ok(result)
}

/// `"{test_groups}: {error}"` for every invalid fold, joined as Python does.
pub fn invalid_fold_message(cpcv: &CPCVResult) -> String {
    cpcv.folds
        .iter()
        .filter(|f| !f.valid)
        .map(|f| {
            format!(
                "{}: {}",
                tuple_repr(&f.test_groups),
                f.error.as_deref().unwrap_or("None")
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}
