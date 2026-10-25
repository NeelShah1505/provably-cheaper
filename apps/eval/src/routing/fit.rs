//! `aegis-eval fit` — fit routing v2's difficulty and answer-length models.
//!
//! Fitted on the routing dataset's **train split only** (101 items), by ridge regression
//! over the gateway's own request features (`engine::routing::profile::Features`) with a
//! per-task intercept for the *predicted* task (so classifier mistakes are part of what the
//! weights learn to live with). The ridge strength is chosen by leave-one-out
//! cross-validation inside the train split; the held-out test split is scored once, after
//! fitting, and only reported. The result is written to
//! `apps/gateway/src/engine/routing/difficulty_model.json`, which the gateway compiles in.
//!
//! In production the same procedure runs on a larger labelled set (sampled traffic graded
//! offline); nothing here needs or sees a provider.

use super::dataset::{self, Item, Split};
use crate::util::{mean, repo_root};
use aegis_gateway::engine::routing::profile::{
    analyze, DifficultyModel, Features, LinearModel, ProfileHints, TaskType,
};
use anyhow::{Context, Result};
use std::collections::BTreeMap;

const LAMBDAS: [f64; 8] = [0.003, 0.01, 0.03, 0.1, 0.3, 1.0, 3.0, 10.0];
/// Shrinkage of each task intercept toward the overall mean, in pseudo-observations.
const TASK_PRIOR: f64 = 2.0;
const N_FEATURES: usize = Features::NAMES.len();
const N_COLS: usize = 12 + N_FEATURES;

struct Row {
    id: String,
    split: Split,
    true_task: String,
    task: TaskType,
    x: [f64; N_COLS],
    difficulty: f64,
    log_output: f64,
}

fn rows<'a>(items: impl IntoIterator<Item = &'a Item>) -> Vec<Row> {
    items
        .into_iter()
        .map(|item| {
            let profile = analyze(
                &item.request,
                DifficultyModel::embedded(),
                ProfileHints::default(),
            );
            let mut x = [0.0; N_COLS];
            let task_index = TaskType::ALL
                .iter()
                .position(|t| *t == profile.task)
                .expect("task in ALL");
            x[task_index] = 1.0;
            for (i, v) in profile.features.as_vector().iter().enumerate() {
                x[12 + i] = *v;
            }
            Row {
                id: item.id.clone(),
                split: item.split,
                true_task: item.task.clone(),
                task: profile.task,
                x,
                difficulty: item.difficulty,
                log_output: (1.0 + f64::from(item.expected_output_tokens)).ln(),
            }
        })
        .collect()
}

/// Solve `a · x = b` by Gauss-Jordan elimination with partial pivoting; also returns the
/// inverse of `a` (needed for leave-one-out residuals).
fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<(Vec<f64>, Vec<Vec<f64>>)> {
    let n = b.len();
    let mut inv: Vec<Vec<f64>> = (0..n)
        .map(|i| (0..n).map(|j| if i == j { 1.0 } else { 0.0 }).collect())
        .collect();
    for col in 0..n {
        let pivot = (col..n).max_by(|&i, &j| a[i][col].abs().total_cmp(&a[j][col].abs()))?;
        if a[pivot][col].abs() < 1e-12 {
            return None;
        }
        a.swap(col, pivot);
        b.swap(col, pivot);
        inv.swap(col, pivot);
        let p = a[col][col];
        for j in 0..n {
            a[col][j] /= p;
            inv[col][j] /= p;
        }
        b[col] /= p;
        for row in 0..n {
            if row != col {
                let f = a[row][col];
                if f != 0.0 {
                    for j in 0..n {
                        a[row][j] -= f * a[col][j];
                        inv[row][j] -= f * inv[col][j];
                    }
                    b[row] -= f * b[col];
                }
            }
        }
    }
    Some((b, inv))
}

struct Fit {
    weights: Vec<f64>,
    mean: f64,
    lambda: f64,
    loo_mae: f64,
    loo_rmse: f64,
    /// Leave-one-out residuals (labelled − predicted) at the chosen lambda.
    loo_residuals: Vec<f64>,
}

/// Ridge regression of `y` (centred on its mean) on the train rows, with LOO-CV over λ.
#[allow(clippy::needless_range_loop)]
fn ridge(train: &[&Row], y: impl Fn(&Row) -> f64) -> Fit {
    let ys: Vec<f64> = train.iter().map(|r| y(r)).collect();
    let y_mean = mean(&ys);
    let mut best: Option<Fit> = None;
    for lambda in LAMBDAS {
        let mut a = vec![vec![0.0; N_COLS]; N_COLS];
        let mut b = vec![0.0; N_COLS];
        for (row, yv) in train.iter().zip(&ys) {
            for i in 0..N_COLS {
                b[i] += row.x[i] * (yv - y_mean);
                for j in 0..N_COLS {
                    a[i][j] += row.x[i] * row.x[j];
                }
            }
        }
        for (i, a_row) in a.iter_mut().enumerate() {
            a_row[i] += if i < 12 { TASK_PRIOR } else { lambda };
        }
        let Some((w, inv)) = solve(a, b) else {
            continue;
        };
        let mut abs = Vec::new();
        let mut sq = Vec::new();
        let mut residuals = Vec::new();
        for (row, yv) in train.iter().zip(&ys) {
            let pred: f64 = (0..N_COLS).map(|i| w[i] * row.x[i]).sum::<f64>();
            let h: f64 = (0..N_COLS)
                .map(|i| {
                    (0..N_COLS)
                        .map(|j| row.x[i] * inv[i][j] * row.x[j])
                        .sum::<f64>()
                })
                .sum();
            let loo = (yv - y_mean - pred) / (1.0 - h).max(1e-6);
            abs.push(loo.abs());
            sq.push(loo * loo);
            residuals.push(loo);
        }
        let fit = Fit {
            weights: w,
            mean: y_mean,
            lambda,
            loo_mae: mean(&abs),
            loo_rmse: mean(&sq).sqrt(),
            loo_residuals: residuals,
        };
        if best.as_ref().is_none_or(|b| fit.loo_rmse < b.loo_rmse) {
            best = Some(fit);
        }
    }
    best.expect("at least one lambda gives a solvable system")
}

fn predict(fit: &Fit, row: &Row) -> f64 {
    fit.mean + (0..N_COLS).map(|i| fit.weights[i] * row.x[i]).sum::<f64>()
}

fn linear_model(fit: &Fit) -> LinearModel {
    LinearModel {
        task_base: TaskType::ALL
            .iter()
            .enumerate()
            .map(|(i, t)| (t.as_str().to_string(), round(fit.mean + fit.weights[i])))
            .collect(),
        weights: Features::NAMES
            .iter()
            .enumerate()
            .map(|(i, n)| (n.to_string(), round(fit.weights[12 + i])))
            .collect(),
    }
}

fn round(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn pearson(a: &[f64], b: &[f64]) -> f64 {
    let (ma, mb) = (mean(a), mean(b));
    let cov: f64 = a.iter().zip(b).map(|(x, y)| (x - ma) * (y - mb)).sum();
    let va: f64 = a.iter().map(|x| (x - ma).powi(2)).sum();
    let vb: f64 = b.iter().map(|y| (y - mb).powi(2)).sum();
    cov / (va.sqrt() * vb.sqrt()).max(1e-12)
}

/// Number of residual quantiles stored with a model. Fine enough that the upper tail —
/// the hard requests that look easy, which decide under-routing — is represented.
const RESIDUAL_QUANTILES: usize = 40;

/// Fit difficulty and output-length models on `rows` (all treated as training data).
fn fit_on(rows: &[&Row], version: String, provenance: String) -> (DifficultyModel, Fit, Fit) {
    let difficulty = ridge(rows, |r| r.difficulty);
    let output = ridge(rows, |r| r.log_output);
    let model = DifficultyModel {
        version,
        provenance,
        difficulty: linear_model(&difficulty),
        residual_sd: round(difficulty.loo_rmse),
        residual_quantiles: quantiles(&difficulty.loo_residuals, RESIDUAL_QUANTILES),
        residual_quantiles_by_family: family_quantiles(rows, &difficulty.loo_residuals),
        output_tokens: linear_model(&output),
    };
    (model, difficulty, output)
}

/// Fold of a train item for cross-fitting (stable across runs).
pub fn fold_of(id: &str, folds: u64) -> u64 {
    crate::util::fnv1a(&["fold", id]) % folds
}

/// Cross-fitted difficulty models for the TRAIN split: each train item maps to a model
/// fitted on the other folds only, so its difficulty estimate is as out-of-sample as a test
/// item's. This is what lets routing hyperparameters be tuned on the train split without
/// touching the test split.
pub fn cross_fitted_models(
    items: &[Item],
    folds: u64,
) -> std::collections::HashMap<String, DifficultyModel> {
    let train_items: Vec<&Item> = items.iter().filter(|i| i.split == Split::Train).collect();
    let all = rows(train_items.iter().copied());
    let mut out = std::collections::HashMap::new();
    for fold in 0..folds {
        let fit_rows: Vec<&Row> = all
            .iter()
            .filter(|r| fold_of(&r.id, folds) != fold)
            .collect();
        let (model, _, _) = fit_on(&fit_rows, format!("fold-{fold}"), String::new());
        for r in all.iter().filter(|r| fold_of(&r.id, folds) == fold) {
            out.insert(r.id.clone(), model.clone());
        }
    }
    out
}

/// Fit, report, and (with `write`) save the model the gateway compiles in.
pub fn run(write: bool) -> Result<()> {
    let root = repo_root();
    let items = dataset::load(&root.join("docs/evals/datasets/routing"))?;
    let all = rows(&items);
    let train: Vec<&Row> = all.iter().filter(|r| r.split == Split::Train).collect();
    let test: Vec<&Row> = all.iter().filter(|r| r.split == Split::Test).collect();

    // Task classification is rules, not fitted: report it on both splits.
    let accuracy = |rows: &[&Row]| {
        rows.iter()
            .filter(|r| r.task.as_str() == r.true_task)
            .count() as f64
            / rows.len().max(1) as f64
    };
    let mut confusions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for r in &all {
        if r.task.as_str() != r.true_task {
            confusions
                .entry(format!("{} -> {}", r.true_task, r.task.as_str()))
                .or_default()
                .push(r.id.clone());
        }
    }

    let (fitted, difficulty, output) = fit_on(&train, String::new(), String::new());
    let test_errors: Vec<f64> = test
        .iter()
        .map(|r| predict(&difficulty, r).clamp(0.0, 1.0) - r.difficulty)
        .collect();
    let test_mae = mean(&test_errors.iter().map(|e| e.abs()).collect::<Vec<_>>());
    let test_rmse = mean(&test_errors.iter().map(|e| e * e).collect::<Vec<_>>()).sqrt();
    let test_r = pearson(
        &test
            .iter()
            .map(|r| predict(&difficulty, r).clamp(0.0, 1.0))
            .collect::<Vec<_>>(),
        &test.iter().map(|r| r.difficulty).collect::<Vec<_>>(),
    );
    let out_test_mae = mean(
        &test
            .iter()
            .map(|r| (predict(&output, r) - r.log_output).abs())
            .collect::<Vec<_>>(),
    );

    println!(
        "task classification accuracy: train {:.1}%, test {:.1}%",
        accuracy(&train) * 100.0,
        accuracy(&test) * 100.0
    );
    for (pair, ids) in &confusions {
        println!("  {pair}: {}", ids.join(", "));
    }
    println!(
        "difficulty: lambda {}, train LOO MAE {:.3} / RMSE {:.3}; test MAE {:.3} / RMSE {:.3}, r = {:.3}",
        difficulty.lambda, difficulty.loo_mae, difficulty.loo_rmse, test_mae, test_rmse, test_r
    );
    println!(
        "output length (ln tokens): lambda {}, train LOO MAE {:.3}; test MAE {:.3}",
        output.lambda, output.loo_mae, out_test_mae
    );
    let mut worst: Vec<(&Row, f64)> = test
        .iter()
        .map(|r| (*r, predict(&difficulty, r).clamp(0.0, 1.0) - r.difficulty))
        .collect();
    worst.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
    println!("largest held-out difficulty errors (predicted - labelled):");
    for (r, e) in worst.iter().take(10) {
        println!("  {:8} {:+.2}  (labelled {:.2})", r.id, e, r.difficulty);
    }

    // Is the error larger for some kinds of work? (Heteroscedasticity check.)
    for (family, tasks) in [
        (
            "light",
            &[
                "chat",
                "factual_qa",
                "classification",
                "rewrite",
                "translation",
                "creative",
            ][..],
        ),
        (
            "structured",
            &["extraction", "summarization", "agentic"][..],
        ),
        ("deep", &["coding", "math", "reasoning"][..]),
    ] {
        let mut residuals: Vec<f64> = train
            .iter()
            .zip(&difficulty.loo_residuals)
            .filter(|(r, _)| tasks.contains(&r.task.as_str()))
            .map(|(_, e)| *e)
            .collect();
        residuals.sort_by(f64::total_cmp);
        if residuals.is_empty() {
            continue;
        }
        let q = |p: f64| residuals[((residuals.len() - 1) as f64 * p).round() as usize];
        println!(
            "  LOO residuals [{family}] n={}: p10 {:+.2} p50 {:+.2} p90 {:+.2} max {:+.2}",
            residuals.len(),
            q(0.1),
            q(0.5),
            q(0.9),
            residuals[residuals.len() - 1]
        );
    }

    if write {
        let model = DifficultyModel {
            version: format!("fit-{}", chrono::Utc::now().format("%Y-%m-%d")),
            provenance: format!(
                "Ridge regression on the routing eval TRAIN split ({} items), `aegis-eval fit`. \
                 Ridge lambda {} chosen by leave-one-out CV on train (LOO RMSE {:.3}). \
                 Held-out test split, scored after fitting: MAE {:.3}, RMSE {:.3}, r {:.3}. \
                 Task classification (rules, not fitted): train {:.1}%, test {:.1}%.",
                train.len(),
                difficulty.lambda,
                difficulty.loo_rmse,
                test_mae,
                test_rmse,
                test_r,
                accuracy(&train) * 100.0,
                accuracy(&test) * 100.0
            ),
            ..fitted
        };
        let path = root.join("apps/gateway/src/engine/routing/difficulty_model.json");
        let mut value = serde_json::to_value(&model)?;
        sort_keys(&mut value);
        std::fs::write(&path, serde_json::to_string_pretty(&value)? + "\n")
            .with_context(|| format!("writing {}", path.display()))?;
        println!("wrote {}", path.display());
    }
    Ok(())
}

/// Fewest fitted examples a family needs before it gets its own error model.
const MIN_FAMILY_ROWS: usize = 15;

/// Residual quantiles per task family, for families with enough examples.
fn family_quantiles(
    rows: &[&Row],
    residuals: &[f64],
) -> std::collections::HashMap<String, Vec<f64>> {
    let mut by_family: std::collections::HashMap<String, Vec<f64>> = Default::default();
    for (row, residual) in rows.iter().zip(residuals) {
        by_family
            .entry(row.task.family().to_string())
            .or_default()
            .push(*residual);
    }
    by_family
        .into_iter()
        .filter(|(_, r)| r.len() >= MIN_FAMILY_ROWS)
        .map(|(family, r)| (family, quantiles(&r, RESIDUAL_QUANTILES)))
        .collect()
}

/// `n` evenly spaced quantiles (at (i + 0.5) / n) of `values`.
fn quantiles(values: &[f64], n: usize) -> Vec<f64> {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    (0..n)
        .map(|i| {
            let q = (i as f64 + 0.5) / n as f64;
            let pos = q * (sorted.len() - 1) as f64;
            let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
            round(sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo as f64))
        })
        .collect()
}

/// Stable key order so a re-fit diff shows only what changed.
fn sort_keys(value: &mut serde_json::Value) {
    if let serde_json::Value::Object(map) = value {
        let mut entries: Vec<(String, serde_json::Value)> =
            std::mem::take(map).into_iter().collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (k, mut v) in entries {
            sort_keys(&mut v);
            map.insert(k, v);
        }
    }
}
