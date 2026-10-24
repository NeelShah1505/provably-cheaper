//! `aegis-eval` — offline evaluation harness for the three pillars.
//!
//! ```text
//! aegis-eval catalog                     # dump the seed model catalogue the router sees
//! aegis-eval routing     [--out DIR]     # routing eval, every strategy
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
        bail!("usage: aegis-eval <catalog|routing|cache|compression|all> [--out DIR]");
    };
    let out = flag_value(&args, "--out")
        .map(PathBuf::from)
        .unwrap_or_else(|| util::repo_root().join("docs/evals/results/latest"));

    match command {
        "catalog" => catalog::run(),
        "routing" => run_routing(&out),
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
    ]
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
        let cases = cache::load()?;
        let (embedder, embedder_name) = embedder::load();
        eprintln!(
            "cache eval: {} cases, embedder = {embedder_name}",
            cases.len()
        );
        let mut results = Vec::new();
        let mut legacy = cache::legacy::LegacyCache::new(embedder.clone());
        results.push(cache::evaluate(&mut legacy, &embedder_name, &cases).await);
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
    use compression::strategies::{LegacyCompressor, NoCompression};
    let conversations = compression::gen::generate();
    eprintln!("compression eval: {} conversations", conversations.len());
    let strategies: Vec<Box<dyn compression::CompressionStrategy>> =
        vec![Box::new(NoCompression), Box::new(LegacyCompressor)];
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
