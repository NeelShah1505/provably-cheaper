//! Routing evaluation.
//!
//! Protocol (identical for every strategy):
//!   1. Warm-up: the TRAIN split is routed and executed with feedback, so any strategy
//!      that learns (health, bandit, outcome posteriors) gets the same history.
//!   2. Measure: the TEST split is routed and executed; feedback continues online.
//!   3. Repeat for `SEEDS` seeds; report mean and standard deviation.
//!
//! Scenarios: `normal` (no faults), `outage` (one provider fully down for the whole run,
//! plus a background transient error rate on every call), and `stream` (every request
//! streamed, so output checks can only see what arrives before the first byte is
//! forwarded). The ablation run adds `drift`: the model the new router relies on most
//! silently regresses, and only a router that learns from outcomes notices.
//!
//! Scoring against a per-item oracle: the cheapest capable model whose acceptance
//! probability is within `EPSILON` of the best capable model's.

pub mod dataset;
pub mod fit;
pub mod sim;
pub mod strategies;
pub mod v2;
pub mod world;

use crate::util::{mean, percentile, repo_root, stdev};
use anyhow::Result;
use dataset::{Item, Split};
use serde::Serialize;
use sim::{Env, Faults, Mode, Outcome, Strategy};
use std::collections::{BTreeMap, HashSet};
use world::World;

use aegis_gateway::metering::pricing::PricingTable;

pub const SEEDS: u64 = 5;
/// Quality tolerance for "acceptable": within 5 points of the best capable model.
pub const EPSILON: f64 = 0.05;
/// Cost tolerance before an acceptable choice counts as over-provisioned.
pub const OVERSPEND_TOLERANCE: f64 = 1.5;

/// Providers the evaluated organisation has BYOK credentials for.
pub const CONFIGURED_PROVIDERS: &[&str] = &["openai", "anthropic", "google", "deepseek", "mistral"];

/// Deployment-level "best first" order for the always-best baseline (public leaderboard
/// order as of 2026-10, not per-item knowledge).
pub const BEST_FIRST: &[&str] = &[
    "anthropic/claude-fable-5-1",
    "anthropic/claude-fable-5",
    "anthropic/claude-opus-5",
    "openai/gpt-5",
    "google/gemini-3.1-pro-preview",
    "anthropic/claude-opus-4-8",
];

pub fn configured() -> HashSet<String> {
    CONFIGURED_PROVIDERS.iter().map(|s| s.to_string()).collect()
}

/// Everything needed to run any strategy.
pub struct Context {
    pub items: Vec<Item>,
    pub world: World,
    pub pricing: PricingTable,
    pub configured: HashSet<String>,
}

impl Context {
    /// The same context with every request streamed.
    pub fn streamed(&self) -> Context {
        Context {
            items: self
                .items
                .iter()
                .map(|item| {
                    let mut item = item.clone();
                    item.request.stream = true;
                    item
                })
                .collect(),
            world: self.world.clone(),
            pricing: self.pricing.clone(),
            configured: self.configured.clone(),
        }
    }

    pub fn load() -> Result<Context> {
        let root = repo_root();
        let items = dataset::load(&root.join("docs/evals/datasets/routing"))?;
        let world = World::load(&root.join("docs/evals/world/models.json"))?;
        Ok(Context {
            items,
            world,
            pricing: PricingTable::with_seed_data(),
            configured: configured(),
        })
    }
}

/// Per-item oracle facts.
#[derive(Debug, Clone)]
struct Oracle {
    best_p: f64,
    cheapest_acceptable_cost: i64,
}

/// True acceptance probability of `model` on `item` under `faults`.
fn p_true(ctx: &Context, faults: &Faults, model: &str, item: &Item) -> f64 {
    ctx.world.p_accept_shifted(
        model,
        &item.task,
        item.difficulty,
        item.request.estimated_input_tokens(),
        faults.skill_offset(model),
    )
}

fn oracle(ctx: &Context, faults: &Faults, item: &Item) -> Oracle {
    let input = item.request.estimated_input_tokens();
    let out = u64::from(item.expected_output_tokens);
    let capable = strategies::capable_models(&ctx.pricing, &ctx.configured, &item.request);
    let scored: Vec<(f64, i64)> = capable
        .iter()
        .map(|m| {
            let p = p_true(ctx, faults, &m.model_id, item);
            let c = m.cost(input, out).as_i64();
            (p, c)
        })
        .collect();
    let best_p = scored.iter().map(|(p, _)| *p).fold(0.0, f64::max);
    let cheapest_acceptable_cost = scored
        .iter()
        .filter(|(p, _)| *p >= best_p - EPSILON)
        .map(|(_, c)| *c)
        .min()
        .unwrap_or(0);
    Oracle {
        best_p,
        cheapest_acceptable_cost,
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Metrics {
    pub strategy: String,
    pub mode: String,
    pub scenario: String,
    pub items: usize,
    pub seeds: u64,
    /// Share of requests answered acceptably (sampled), mean over seeds.
    pub pass_rate: f64,
    pub pass_rate_sd: f64,
    /// Pass rate relative to the always-best baseline on the same run (filled in later).
    pub quality_retention: Option<f64>,
    pub cost_per_request_usd: f64,
    /// Total cost relative to always-best (filled in later). 0.30 = 70% cheaper.
    pub cost_vs_best: Option<f64>,
    /// Pass rate and cost relative to passthrough (serve exactly what was requested):
    /// the customer's status quo and the savings-share billing baseline.
    pub quality_vs_passthrough: Option<f64>,
    pub cost_vs_passthrough: Option<f64>,
    pub latency_p50_ms: f64,
    pub latency_p95_ms: f64,
    /// Final model acceptable and not over-provisioned.
    pub routing_accuracy: f64,
    /// Final model not acceptable (quality given away).
    pub under_routed: f64,
    /// Acceptable but costs more than 1.5x the cheapest acceptable model.
    pub over_routed: f64,
    pub escalation_rate: f64,
    pub fallback_rate: f64,
    pub no_answer_rate: f64,
    /// Critical items whose final model is worse than the requested one.
    pub critical_downgrades: f64,
    /// Of requests whose primary choice errored, the share still answered acceptably.
    pub fallback_success_rate: Option<f64>,
    pub by_task: BTreeMap<String, TaskMetrics>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct TaskMetrics {
    pub items: usize,
    pub pass_rate: f64,
    pub cost_per_request_usd: f64,
}

/// One seed's raw outcomes for the test split.
struct SeedRun {
    outcomes: Vec<(usize, Outcome)>,
}

pub fn run_strategy(
    ctx: &Context,
    make: &dyn Fn() -> Box<dyn Strategy>,
    mode: Mode,
    scenario: &str,
    faults: &Faults,
) -> Result<Metrics> {
    run_strategy_with_warmup(ctx, make, mode, scenario, faults, 1)
}

/// [`run_strategy`] with the train split replayed `warmup_epochs` times before measuring,
/// each epoch with fresh simulator draws: production-like volume for anything that learns.
pub fn run_strategy_with_warmup(
    ctx: &Context,
    make: &dyn Fn() -> Box<dyn Strategy>,
    mode: Mode,
    scenario: &str,
    faults: &Faults,
    warmup_epochs: u64,
) -> Result<Metrics> {
    let mut runs = Vec::new();
    let mut name = String::new();
    for seed in 1..=SEEDS {
        let mut strategy = make();
        name = strategy.name();
        let env = Env {
            pricing: &ctx.pricing,
            configured: &ctx.configured,
            mode,
        };
        let mut outcomes = Vec::new();
        let passes = (0..warmup_epochs)
            .map(|epoch| (Split::Train, epoch))
            .chain(std::iter::once((Split::Test, 0)));
        for (split, epoch) in passes {
            // Epoch 0 keeps the seed every other scenario uses; later epochs draw afresh.
            let draw_seed = seed + 1_000 * epoch;
            for (idx, item) in ctx
                .items
                .iter()
                .enumerate()
                .filter(|(_, i)| i.split == split)
            {
                let decision = strategy.decide(item, &env)?;
                let outcome = sim::execute(
                    strategy.as_ref(),
                    &decision,
                    item,
                    &ctx.world,
                    &ctx.pricing,
                    faults,
                    draw_seed,
                );
                strategy.observe(item, &outcome, &env);
                if split == Split::Test {
                    outcomes.push((idx, outcome));
                }
            }
        }
        if seed == 1 {
            dump_decisions(ctx, faults, &name, mode, scenario, &outcomes);
        }
        runs.push(SeedRun { outcomes });
    }
    Ok(aggregate(ctx, faults, &name, mode, scenario, &runs))
}

/// With `AEGIS_EVAL_DUMP=dir`, write seed 1's per-item outcomes as JSONL for inspection.
fn dump_decisions(
    ctx: &Context,
    faults: &Faults,
    name: &str,
    mode: Mode,
    scenario: &str,
    outcomes: &[(usize, Outcome)],
) {
    let Ok(dir) = std::env::var("AEGIS_EVAL_DUMP") else {
        return;
    };
    let _ = std::fs::create_dir_all(&dir);
    let path =
        std::path::Path::new(&dir).join(format!("{name}-{}-{scenario}.jsonl", mode.as_str()));
    let mut lines = String::new();
    for (idx, o) in outcomes {
        let item = &ctx.items[*idx];
        let orc = oracle(ctx, faults, item);
        let p_final = o
            .final_model
            .as_deref()
            .map(|m| p_true(ctx, faults, m, item));
        lines.push_str(
            &serde_json::json!({
                "id": item.id, "task": item.task, "d": item.difficulty, "req": item.request.model,
                "primary": o.primary_model, "final": o.final_model, "p_final": p_final,
                "best_p": orc.best_p, "oracle_cost_usd": orc.cheapest_acceptable_cost as f64 / 1e6,
                "cost_usd": o.cost_mc as f64 / 1e6, "accepted": o.accepted, "shape": o.shape,
                "escalated": o.escalated, "fell_back": o.fell_back,
            })
            .to_string(),
        );
        lines.push('\n');
    }
    let _ = std::fs::write(path, lines);
}

fn aggregate(
    ctx: &Context,
    faults: &Faults,
    name: &str,
    mode: Mode,
    scenario: &str,
    runs: &[SeedRun],
) -> Metrics {
    let oracles: Vec<Oracle> = ctx.items.iter().map(|i| oracle(ctx, faults, i)).collect();
    let mut pass_rates = Vec::new();
    let mut costs = Vec::new();
    let mut latencies = Vec::new();
    let (mut correct, mut under, mut over, mut n): (f64, f64, f64, f64) = (0.0, 0.0, 0.0, 0.0);
    let (mut escalated, mut fell_back, mut no_answer, mut crit_down): (f64, f64, f64, f64) =
        (0.0, 0.0, 0.0, 0.0);
    let (mut fb_total, mut fb_ok): (f64, f64) = (0.0, 0.0);
    let mut by_task: BTreeMap<String, (usize, f64, f64)> = BTreeMap::new();

    for run in runs {
        let mut accepted = 0.0;
        let mut cost = 0i64;
        for (idx, o) in &run.outcomes {
            let item = &ctx.items[*idx];
            let orc = &oracles[*idx];
            let input = item.request.estimated_input_tokens();
            n += 1.0;
            if o.accepted {
                accepted += 1.0;
            }
            cost += o.cost_mc;
            latencies.push(o.latency_ms);
            if o.escalated {
                escalated += 1.0;
            }
            if o.fell_back {
                fell_back += 1.0;
                fb_total += 1.0;
                if o.accepted {
                    fb_ok += 1.0;
                }
            }
            let entry = by_task.entry(item.task.clone()).or_default();
            entry.0 += 1;
            entry.1 += if o.accepted { 1.0 } else { 0.0 };
            entry.2 += o.cost_mc as f64;

            match &o.final_model {
                None => {
                    no_answer += 1.0;
                    under += 1.0;
                }
                Some(model) => {
                    let p = p_true(ctx, faults, model, item);
                    let model_cost = ctx
                        .pricing
                        .cost(model, input, u64::from(item.expected_output_tokens))
                        .map(|c| c.as_i64())
                        .unwrap_or(i64::MAX);
                    if p < orc.best_p - EPSILON {
                        under += 1.0;
                    } else if model_cost as f64
                        > orc.cheapest_acceptable_cost as f64 * OVERSPEND_TOLERANCE
                    {
                        over += 1.0;
                    } else {
                        correct += 1.0;
                    }
                    if item.critical {
                        let requested = if ctx.pricing.get(&item.request.model).is_some() {
                            item.request.model.clone()
                        } else {
                            BEST_FIRST[0].to_string()
                        };
                        let p_req = p_true(ctx, faults, &requested, item);
                        if p < p_req - 0.02 {
                            crit_down += 1.0;
                        }
                    }
                }
            }
        }
        let count = run.outcomes.len().max(1) as f64;
        pass_rates.push(accepted / count);
        costs.push(cost as f64 / count);
    }

    let by_task = by_task
        .into_iter()
        .map(|(task, (items, ok, cost))| {
            (
                task,
                TaskMetrics {
                    items: items / runs.len().max(1),
                    pass_rate: ok / items.max(1) as f64,
                    cost_per_request_usd: cost / items.max(1) as f64 / 1_000_000.0,
                },
            )
        })
        .collect();

    let n = n.max(1.0);
    Metrics {
        strategy: name.to_string(),
        mode: mode.as_str().to_string(),
        scenario: scenario.to_string(),
        items: runs.first().map(|r| r.outcomes.len()).unwrap_or(0),
        seeds: runs.len() as u64,
        pass_rate: mean(&pass_rates),
        pass_rate_sd: stdev(&pass_rates),
        quality_retention: None,
        cost_per_request_usd: mean(&costs) / 1_000_000.0,
        cost_vs_best: None,
        quality_vs_passthrough: None,
        cost_vs_passthrough: None,
        latency_p50_ms: percentile(&latencies, 50.0),
        latency_p95_ms: percentile(&latencies, 95.0),
        routing_accuracy: correct / n,
        under_routed: under / n,
        over_routed: over / n,
        escalation_rate: escalated / n,
        fallback_rate: fell_back / n,
        no_answer_rate: no_answer / n,
        critical_downgrades: crit_down / n
            * runs.first().map(|r| r.outcomes.len()).unwrap_or(0) as f64,
        fallback_success_rate: (fb_total > 0.0).then(|| fb_ok / fb_total),
        by_task,
    }
}

/// Fill in the relative-to-baseline columns.
pub fn relate_to_best(metrics: &mut [Metrics]) {
    let reference = |name: &str, metrics: &[Metrics]| -> Vec<(String, String, f64, f64)> {
        metrics
            .iter()
            .filter(|m| m.strategy == name)
            .map(|m| {
                (
                    m.mode.clone(),
                    m.scenario.clone(),
                    m.pass_rate,
                    m.cost_per_request_usd,
                )
            })
            .collect()
    };
    let best = reference("always-best", metrics);
    let pass = reference("passthrough", metrics);
    let ratio = |a: f64, b: f64| if b > 0.0 { a / b } else { 0.0 };
    for m in metrics.iter_mut() {
        if let Some((_, _, p, c)) = best
            .iter()
            .find(|(mo, sc, _, _)| *mo == m.mode && *sc == m.scenario)
        {
            m.quality_retention = Some(ratio(m.pass_rate, *p));
            m.cost_vs_best = Some(ratio(m.cost_per_request_usd, *c));
        }
        if let Some((_, _, p, c)) = pass
            .iter()
            .find(|(mo, sc, _, _)| *mo == m.mode && *sc == m.scenario)
        {
            m.quality_vs_passthrough = Some(ratio(m.pass_rate, *p));
            m.cost_vs_passthrough = Some(ratio(m.cost_per_request_usd, *c));
        }
    }
}

/// Render a markdown table of headline metrics.
pub fn markdown(metrics: &[Metrics]) -> String {
    let mut s = String::from(
        "| strategy | mode | scenario | pass rate | quality vs best | $/req | cost vs best | cost vs passthrough | p50 ms | p95 ms | routing acc. | under | over | escalated | fallback ok | crit. downgrades |\n|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n",
    );
    for m in metrics {
        s.push_str(&format!(
            "| {} | {} | {} | {:.1}% ±{:.1} | {} | ${:.5} | {} | {} | {:.0} | {:.0} | {:.1}% | {:.1}% | {:.1}% | {:.1}% | {} | {:.1} |\n",
            m.strategy,
            m.mode,
            m.scenario,
            m.pass_rate * 100.0,
            m.pass_rate_sd * 100.0,
            m.quality_retention.map(|q| format!("{:.1}%", q * 100.0)).unwrap_or_else(|| "-".into()),
            m.cost_per_request_usd,
            m.cost_vs_best.map(|c| format!("{:.1}%", c * 100.0)).unwrap_or_else(|| "-".into()),
            m.cost_vs_passthrough.map(|c| format!("{:.1}%", c * 100.0)).unwrap_or_else(|| "-".into()),
            m.latency_p50_ms,
            m.latency_p95_ms,
            m.routing_accuracy * 100.0,
            m.under_routed * 100.0,
            m.over_routed * 100.0,
            m.escalation_rate * 100.0,
            m.fallback_success_rate.map(|f| format!("{:.1}%", f * 100.0)).unwrap_or_else(|| "-".into()),
            m.critical_downgrades,
        ));
    }
    s
}

/// The full routing eval: every strategy x mode x scenario.
/// A named constructor for a fresh strategy (one per seed, so no state leaks between seeds).
pub type StrategyFactory = Box<dyn Fn() -> Box<dyn Strategy>>;

pub fn run(strategies: &[(&str, StrategyFactory)]) -> Result<Vec<Metrics>> {
    let ctx = Context::load()?;
    eprintln!(
        "routing eval: {} items ({} train / {} test), {} seeds",
        ctx.items.len(),
        ctx.items.iter().filter(|i| i.split == Split::Train).count(),
        ctx.items.iter().filter(|i| i.split == Split::Test).count(),
        SEEDS
    );
    let normal = Faults::default();
    let outage = Faults {
        down_provider: Some(ctx.world.outages.down_provider.clone()),
        transient_error_rate: ctx.world.outages.transient_error_rate,
        drift: None,
    };
    let streamed = ctx.streamed();
    let mut all = Vec::new();
    for (scenario, faults, context) in [
        ("normal", &normal, &ctx),
        ("outage", &outage, &ctx),
        ("stream", &normal, &streamed),
    ] {
        for mode in [Mode::Quality, Mode::Balanced, Mode::Economy] {
            for (_, make) in strategies {
                all.push(run_strategy(
                    context,
                    make.as_ref(),
                    mode,
                    scenario,
                    faults,
                )?);
            }
        }
    }
    relate_to_best(&mut all);
    Ok(all)
}

/// Hyperparameter tuning on the TRAIN split only: train items are the measured set (no
/// warm-up), and every strategy is run in `mode`. Strategies that estimate difficulty must
/// use cross-fitted models (`fit::cross_fitted_models`) so their estimates are
/// out-of-sample. The test split is not loaded into the run at all.
pub fn run_tuning(strategies: &[(String, StrategyFactory)], mode: Mode) -> Result<Vec<Metrics>> {
    let mut ctx = Context::load()?;
    ctx.items = ctx
        .items
        .into_iter()
        .filter(|i| i.split == Split::Train)
        .map(|mut i| {
            i.split = Split::Test;
            i
        })
        .collect();
    let normal = Faults::default();
    let mut all = Vec::new();
    for (_, make) in strategies {
        all.push(run_strategy(
            &ctx,
            make.as_ref(),
            mode,
            "tune-train",
            &normal,
        )?);
    }
    relate_to_best(&mut all);
    Ok(all)
}

/// Ablations, balanced mode: each scenario runs `strategies` side by side, plus `drift`,
/// where `drifted_model` silently loses `drift` skill on every task for the whole run.
pub fn run_ablations(
    strategies: &[(&str, StrategyFactory)],
    drifted_model: &str,
    drift: f64,
    volume_drift: (&str, f64, u64),
) -> Result<Vec<Metrics>> {
    let ctx = Context::load()?;
    let normal = Faults::default();
    let drifted = Faults {
        drift: Some((drifted_model.to_string(), drift)),
        ..Faults::default()
    };
    let (volume_model, volume_offset, epochs) = volume_drift;
    let volume_drifted = Faults {
        drift: Some((volume_model.to_string(), volume_offset)),
        ..Faults::default()
    };
    let volume_scenario = format!("drift-{epochs}x");
    let mut all = Vec::new();
    for (scenario, faults, warmup) in [
        ("normal", &normal, 1),
        ("drift", &drifted, 1),
        (volume_scenario.as_str(), &volume_drifted, epochs),
    ] {
        for (_, make) in strategies {
            all.push(run_strategy_with_warmup(
                &ctx,
                make.as_ref(),
                Mode::Balanced,
                scenario,
                faults,
                warmup,
            )?);
        }
    }
    relate_to_best(&mut all);
    Ok(all)
}
