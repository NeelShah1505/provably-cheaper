//! `aegis-eval` — offline evaluation harness for the three pillars.
//!
//! ```text
//! aegis-eval catalog                     # dump the seed model catalogue the router sees
//! aegis-eval fit [--write]               # fit routing v2's difficulty model (train split)
//! aegis-eval routing     [--out DIR]     # routing eval, every strategy
//! aegis-eval routing-ablations [--out DIR] [--drift-model ID]  # v2 ablations + drift
//! aegis-eval cache       [--out DIR]     # caching eval, every strategy
//! aegis-eval compression [--out DIR]     # compression eval, every strategy
//! aegis-eval all         [--out DIR]     # all three
//! ```
//!
//! Every eval runs the *real* gateway code paths, old and new, against committed datasets
//! in `docs/evals/datasets/`. Nothing here calls a provider or needs a key: provider
//! behaviour is simulated from a committed world model (see `docs/evals/README.md` for
//! exactly what that does and does not prove).

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

mod cache;
mod catalog;
mod compression;
mod embedder;
mod routing;
mod util;

use routing::sim::Strategy;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        bail!(
            "usage: aegis-eval <catalog|fit|routing|routing-ablations|cache|compression|all> [--out DIR]"
        );
    };
    let out = flag_value(&args, "--out")
        .map(PathBuf::from)
        .unwrap_or_else(|| util::repo_root().join("docs/evals/results/latest"));

    match command {
        "catalog" => catalog::run(),
        "fit" => routing::fit::run(args.iter().any(|a| a == "--write")),
        "routing" => run_routing(&out),
        "routing-tune" => run_routing_tune(),
        "routing-ablations" => run_routing_ablations(
            &out,
            flag_value(&args, "--drift-model")
                .as_deref()
                .unwrap_or(DEFAULT_DRIFT_MODEL),
        ),
        "cache" => run_cache(&out),
        "compression" => run_compression(&out),
        "all" => run_routing(&out)
            .and_then(|_| run_cache(&out))
            .and_then(|_| run_compression(&out)),
        other => bail!("unknown command `{other}`"),
    }
    .with_context(|| format!("aegis-eval {command} failed"))
}

type Factory = routing::StrategyFactory;

fn routing_strategies() -> Vec<(&'static str, Factory)> {
    vec![
        (
            "always-best",
            Box::new(|| {
                Box::new(routing::strategies::AlwaysBest::new(
                    routing::BEST_FIRST.iter().map(|s| s.to_string()).collect(),
                )) as Box<dyn Strategy>
            }),
        ),
        (
            "passthrough",
            Box::new(|| {
                Box::new(routing::strategies::Passthrough {
                    anchor: "openai/gpt-5".into(),
                }) as Box<dyn Strategy>
            }),
        ),
        (
            "legacy",
            Box::new(|| Box::new(routing::strategies::Legacy::new()) as Box<dyn Strategy>),
        ),
        (
            "v2",
            Box::new(|| {
                Box::new(routing::v2::V2::new(routing::v2::V2Config::standard()))
                    as Box<dyn Strategy>
            }),
        ),
    ]
}

/// The model the drift ablation silently degrades: the one routing v2 serves most in
/// balanced mode on the normal scenario (see the ablation report).
const DEFAULT_DRIFT_MODEL: &str = "google/gemini-2.5-flash-lite";
/// How much skill the drifted model silently loses on every task.
const DRIFT: f64 = -0.15;
/// The volume drift scenario: the model routing v2 serves most medium-difficulty work on
/// regresses, and the train split is replayed this many times first — enough traffic for a
/// feedback loop to have evidence, as it would in production within hours.
const VOLUME_DRIFT: (&str, f64, u64) = ("openai/gpt-5-mini", -0.20, 5);
/// Standard deviation of the noise added to every registry prior in the noisy-priors
/// ablation — larger than the simulator's hidden per-(model, task) deviation (0.03).
const PRIOR_NOISE: f64 = 0.05;

fn ablation_strategies() -> Vec<(&'static str, Factory)> {
    use routing::v2::{V2Config, V2};
    vec![
        (
            "legacy",
            Box::new(|| Box::new(routing::strategies::Legacy::new()) as Box<dyn Strategy>),
        ),
        (
            "v2",
            Box::new(|| Box::new(V2::new(V2Config::standard())) as Box<dyn Strategy>),
        ),
        (
            "v2-no-cascade",
            Box::new(|| {
                Box::new(V2::new(V2Config {
                    label: "v2-no-cascade".into(),
                    cascade: false,
                    ..V2Config::standard()
                })) as Box<dyn Strategy>
            }),
        ),
        (
            "v2-no-feedback",
            Box::new(|| {
                Box::new(V2::new(V2Config {
                    label: "v2-no-feedback".into(),
                    feedback: false,
                    ..V2Config::standard()
                })) as Box<dyn Strategy>
            }),
        ),
        (
            "v2-explicit-critical",
            Box::new(|| {
                Box::new(V2::new(V2Config {
                    label: "v2-explicit-critical".into(),
                    explicit_critical: true,
                    ..V2Config::standard()
                })) as Box<dyn Strategy>
            }),
        ),
        (
            "v2-oracle-difficulty",
            Box::new(|| {
                Box::new(V2::new(V2Config {
                    label: "v2-oracle-difficulty (upper bound)".into(),
                    oracle_difficulty: true,
                    ..V2Config::standard()
                })) as Box<dyn Strategy>
            }),
        ),
        (
            "v2-noisy-priors",
            Box::new(|| {
                Box::new(V2::new(V2Config {
                    label: "v2-noisy-priors".into(),
                    registry: routing::v2::noisy_registry(PRIOR_NOISE, 20261024),
                    ..V2Config::standard()
                })) as Box<dyn Strategy>
            }),
        ),
    ]
}

/// Tolerances tried per mode by `routing-tune`.
const EPSILON_GRID: [f64; 9] = [0.002, 0.005, 0.01, 0.015, 0.02, 0.03, 0.05, 0.08, 0.12];

/// Choose routing v2's per-mode tolerance on the train split (5-fold cross-fitted
/// difficulty, test split untouched). Prints, per mode, the quality/cost frontier against
/// passthrough and legacy on the same items.
fn run_routing_tune() -> Result<()> {
    use routing::v2::{V2Config, V2};
    let items = routing::dataset::load(&util::repo_root().join("docs/evals/datasets/routing"))?;
    let folds = std::sync::Arc::new(routing::fit::cross_fitted_models(&items, 5));
    for mode in [
        routing::sim::Mode::Quality,
        routing::sim::Mode::Balanced,
        routing::sim::Mode::Economy,
    ] {
        let mut strategies: Vec<(String, Factory)> = vec![
            (
                "passthrough".into(),
                Box::new(|| {
                    Box::new(routing::strategies::Passthrough {
                        anchor: "openai/gpt-5".into(),
                    }) as Box<dyn Strategy>
                }),
            ),
            (
                "legacy".into(),
                Box::new(|| Box::new(routing::strategies::Legacy::new()) as Box<dyn Strategy>),
            ),
        ];
        for cascade in [true, false] {
            for epsilon in EPSILON_GRID {
                let folds = folds.clone();
                let label = format!(
                    "v2 eps={epsilon}{}",
                    if cascade { "" } else { " no-cascade" }
                );
                strategies.push((
                    label.clone(),
                    Box::new(move || {
                        Box::new(V2::new(V2Config {
                            label: label.clone(),
                            epsilon: Some(epsilon),
                            cascade,
                            fold_models: Some(folds.clone()),
                            ..V2Config::standard()
                        })) as Box<dyn Strategy>
                    }),
                ));
            }
        }
        let metrics = routing::run_tuning(&strategies, mode)?;
        println!(
            "\n## {} (train split, cross-fitted difficulty)\n",
            mode.as_str()
        );
        println!("| strategy | pass | cost vs passthrough | routing acc. | under | over | crit. downgrades |");
        println!("|---|---|---|---|---|---|---|");
        for m in &metrics {
            println!(
                "| {} | {:.1}% | {} | {:.1}% | {:.1}% | {:.1}% | {:.1} |",
                m.strategy,
                m.pass_rate * 100.0,
                m.cost_vs_passthrough
                    .map(|c| format!("{:.1}%", c * 100.0))
                    .unwrap_or_else(|| "-".into()),
                m.routing_accuracy * 100.0,
                m.under_routed * 100.0,
                m.over_routed * 100.0,
                m.critical_downgrades
            );
        }
    }
    Ok(())
}

fn run_routing_ablations(out: &Path, drift_model: &str) -> Result<()> {
    let metrics = routing::run_ablations(&ablation_strategies(), drift_model, DRIFT, VOLUME_DRIFT)?;
    ensure_dir(out)?;
    std::fs::write(
        out.join("routing-ablations.json"),
        serde_json::to_string_pretty(&metrics)?,
    )?;
    let table = format!(
        "Balanced mode. Drift: `{drift_model}` silently loses {DRIFT} skill on every task. \
         drift-{}x: `{}` loses {} skill and the train split is replayed {} times before \
         measuring.\n\n{}",
        VOLUME_DRIFT.2,
        VOLUME_DRIFT.0,
        VOLUME_DRIFT.1,
        VOLUME_DRIFT.2,
        routing::markdown(&metrics)
    );
    std::fs::write(out.join("routing-ablations.md"), &table)?;
    println!("{table}");
    Ok(())
}

fn run_routing(out: &Path) -> Result<()> {
    let metrics = routing::run(&routing_strategies())?;
    ensure_dir(out)?;
    std::fs::write(
        out.join("routing.json"),
        serde_json::to_string_pretty(&metrics)?,
    )?;
    let table = routing::markdown(&metrics);
    std::fs::write(out.join("routing.md"), &table)?;
    println!("{table}");
    eprintln!("wrote {}", out.join("routing.json").display());
    Ok(())
}

fn run_cache(out: &Path) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        ensure_dir(out)?;
        let cases = cache::load()?;
        let (embedder, embedder_name) = embedder::load();
        eprintln!(
            "cache eval: {} cases, embedder = {embedder_name}",
            cases.len()
        );
        let mut results = Vec::new();
        let mut legacy = cache::legacy::LegacyCache::new(embedder.clone());
        results.push(cache::evaluate(&mut legacy, &embedder_name, &cases).await);
        let mut v2 = cache::v2::CacheV2::new(embedder.clone());
        results.push(cache::evaluate(&mut v2, &embedder_name, &cases).await);
        if std::env::var("AEGIS_EVAL_EXPLAIN").is_ok() {
            let v2_metrics = results.last().expect("just pushed");
            for case in &cases {
                let missed = v2_metrics.missed_ids.contains(&case.id);
                let false_hit = v2_metrics
                    .false_hit_ids
                    .iter()
                    .any(|f| f.starts_with(&format!("{}<-", case.id)));
                if missed || false_hit {
                    eprintln!(
                        "{} {} [{}] {:?}: {}",
                        if missed { "MISS" } else { "FALSE" },
                        case.id,
                        case.category,
                        case.probe.request.last_user_message().unwrap_or_default(),
                        v2.explain(&case.probe).await
                    );
                }
            }
        }
        // Threshold sweep, reported rather than tuned: the dataset has no held-out split.
        let mut sweep = Vec::new();
        for threshold in [0.70f32, 0.75, 0.80, 0.85, 0.90, 0.95] {
            let mut s = cache::v2::CacheV2::with_threshold(
                embedder.clone(),
                threshold,
                format!("v2 @ {threshold:.2}"),
            );
            sweep.push(cache::evaluate(&mut s, &embedder_name, &cases).await);
        }
        std::fs::write(
            out.join("cache-threshold-sweep.md"),
            cache::markdown(&sweep),
        )
        .ok();
        // The held-out set: written after the v2 rules were frozen, never used to tune them.
        let holdout = cache::load_from("docs/evals/datasets/cache_holdout.jsonl")?;
        let mut held = Vec::new();
        let mut legacy_h = cache::legacy::LegacyCache::new(embedder.clone());
        held.push(cache::evaluate(&mut legacy_h, &embedder_name, &holdout).await);
        let mut v2_h = cache::v2::CacheV2::new(embedder.clone());
        held.push(cache::evaluate(&mut v2_h, &embedder_name, &holdout).await);
        let held_table = cache::markdown(&held);
        std::fs::write(out.join("cache-holdout.md"), &held_table)?;
        std::fs::write(
            out.join("cache-holdout.json"),
            serde_json::to_string_pretty(&held)?,
        )?;
        println!("\nHeld-out set ({} cases):\n{held_table}", holdout.len());
        for m in &held {
            println!(
                "{} (held-out): false hits = {:?}",
                m.strategy, m.false_hit_ids
            );
            println!("{} (held-out): missed     = {:?}", m.strategy, m.missed_ids);
        }
        ensure_dir(out)?;
        std::fs::write(
            out.join("cache.json"),
            serde_json::to_string_pretty(&results)?,
        )?;
        let table = cache::markdown(&results);
        std::fs::write(out.join("cache.md"), &table)?;
        println!("{table}");
        for m in &results {
            println!("{}: false hits = {:?}", m.strategy, m.false_hit_ids);
            println!("{}: missed     = {:?}", m.strategy, m.missed_ids);
        }
        Ok(())
    })
}

fn run_compression(out: &Path) -> Result<()> {
    use compression::strategies::{CompressionV2, LegacyCompressor, NoCompression};
    let conversations = compression::gen::generate();
    eprintln!("compression eval: {} conversations", conversations.len());
    let strategies: Vec<Box<dyn compression::CompressionStrategy>> = vec![
        Box::new(NoCompression),
        Box::new(LegacyCompressor),
        Box::new(CompressionV2),
    ];
    let results: Vec<_> = strategies
        .iter()
        .map(|s| compression::evaluate(s.as_ref(), &conversations))
        .collect();
    ensure_dir(out)?;
    std::fs::write(
        out.join("compression.json"),
        serde_json::to_string_pretty(&results)?,
    )?;
    let table = compression::markdown(&results);
    std::fs::write(out.join("compression.md"), &table)?;
    println!("{table}");
    Ok(())
}

/// Value following `name` in the argument list, if present.
fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn ensure_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))
}
