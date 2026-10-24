//! `aegis-eval` — offline evaluation harness for the three pillars.
//!
//! ```text
//! aegis-eval catalog                     # dump the seed model catalogue the router sees
//! aegis-eval routing     [--out DIR]     # routing eval, every strategy
//! aegis-eval cache       [--out DIR]     # caching eval, every strategy
//! aegis-eval compression [--out DIR]     # compression eval, every strategy
//! aegis-eval all         [--out DIR]     # all three, plus a combined summary
//! ```
//!
//! Every eval runs the *real* gateway code paths, old and new, against committed datasets
//! in `docs/evals/datasets/`. Nothing here calls a provider or needs a key: provider
//! behaviour is simulated from a committed world model (see `docs/evals/README.md` for
//! exactly what that does and does not prove).

use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};

mod catalog;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(command) = args.first().map(String::as_str) else {
        bail!("usage: aegis-eval <catalog|routing|cache|compression|all> [--out DIR]");
    };
    let out = flag_value(&args, "--out").map(PathBuf::from);

    match command {
        "catalog" => catalog::run(),
        other => bail!("unknown command `{other}`"),
    }
    .with_context(|| format!("aegis-eval {command} failed"))?;

    if let Some(dir) = out {
        ensure_dir(&dir)?;
    }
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
