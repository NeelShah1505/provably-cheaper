//! Routing v2's decision: which model first, what to escalate to, what to fail over to.
//!
//! # The rule
//!
//! For every capable, permitted, healthy model the planner predicts the probability that
//! its answer is acceptable, `p = σ((ability − difficulty) / τ)`, from the registry's
//! ability and the profile's difficulty (with τ widened by the difficulty estimate's own
//! uncertainty, so a shaky estimate buys a safety margin rather than a bad bet). It then
//! picks the **cheapest model whose predicted acceptance is within ε of the reference**:
//! the model the caller named, or — for `auto` — the best capable model. ε is the
//! objective: 0.005 for `quality`, 0.02 for `balanced`, 0.08 for `economy`, and never more
//! than 0.005 for anything critical.
//!
//! That replaces the legacy tier ladder, whose "Mid" target behaved as a ceiling (audit
//! A-017) and whose only quality signal was a four-value label. "Within ε of the best"
//! cannot route a proof to a nano model because the proof is short, and cannot send
//! "thanks!" to a frontier model because the caller typed `auto`.
//!
//! # Cascades
//!
//! When a failure is likely to be *detectable* — a malformed tool call, broken JSON, a
//! refusal — trying a cheaper model first and escalating on a failed check can meet the
//! same bar for less money. The planner computes the cascade's acceptance
//! `p₀ + (1 − p₀)·δ·p₁` (δ = the task's detectable-failure share) and uses it only when it
//! clears the bar *and* saves at least 10% in expectation. Never for critical requests: a
//! critical request's first answer is already the one the caller asked for. Streaming
//! requests can only catch failures visible before the first byte is forwarded, so their
//! δ is smaller.
//!
//! # Never silently worse
//!
//! Error fallbacks are drawn from the same acceptable set, other providers first. Only when
//! nothing acceptable is reachable does the plan include a weaker model, and then the plan
//! says `degraded`, which the gateway surfaces in a response header — never silently.

use super::feedback::AbilityAdjuster;
use super::profile::{analyze, DifficultyModel, ProfileHints, TaskProfile, TaskType};
use super::registry::Registry;
use crate::metering::pricing::{ModelPricing, PricingTable};
use crate::types::{ModelTier, NormalizedRequest};
use serde::Serialize;

/// What the caller is optimising for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Quality,
    Balanced,
    Economy,
    /// Lowest latency among acceptable models.
    Speed,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Quality => "quality",
            Mode::Balanced => "balanced",
            Mode::Economy => "economy",
            Mode::Speed => "speed",
        }
    }
}

/// A routing objective: a mode preset plus any organisation overrides.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Objective {
    pub mode: Mode,
    /// Tolerated drop in predicted acceptance versus the reference model.
    pub epsilon: f64,
    /// Allow a cheaper first attempt that escalates when a check fails.
    pub cascade: bool,
    /// Never plan below this predicted acceptance, whatever the reference.
    pub min_acceptance: f64,
    /// Exclude candidates whose expected cost exceeds this (micro-cents), unless nothing
    /// else is capable.
    pub max_cost_mc: Option<i64>,
    /// When the caller named a model, the most a substitute's ability may fall below that
    /// model's on this task — whatever the difficulty estimate says. The estimate's worst
    /// misses are large (a proof estimated as routine); this bounds what such a miss can
    /// cost a caller who chose their model deliberately.
    pub max_ability_drop: f64,
}

impl Objective {
    pub fn preset(mode: Mode) -> Objective {
        let (epsilon, max_ability_drop) = match mode {
            Mode::Quality => (0.005, 0.03),
            Mode::Balanced => (0.02, 0.10),
            Mode::Economy => (0.08, 0.20),
            Mode::Speed => (0.03, 0.10),
        };
        Objective {
            mode,
            epsilon,
            cascade: true,
            min_acceptance: 0.0,
            max_cost_mc: None,
            max_ability_drop,
        }
    }
}

/// Prompt-cache affinity: the model that served this conversation's previous turn holds a
/// cached prefix that any other model would have to pay for again in full.
#[derive(Debug, Clone, PartialEq)]
pub struct Affinity {
    pub model_id: String,
    pub cached_prefix_tokens: u64,
}

/// One model in a plan, with what the planner expects of it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlannedModel {
    pub model_id: String,
    pub provider: String,
    pub p_accept: f64,
    pub expected_cost_mc: i64,
    pub expected_latency_ms: f64,
}

/// The routing decision.
#[derive(Debug, Clone, Serialize)]
pub struct RoutePlan {
    pub profile: TaskProfile,
    pub objective: Objective,
    /// The predicted acceptance every planned model is held to.
    pub bar: f64,
    /// What `bar` is relative to: `"requested"` or `"best capable"`.
    pub reference: &'static str,
    pub reference_p: f64,
    pub primary: PlannedModel,
    /// Tried in order when a check rejects an answer.
    pub escalation: Vec<PlannedModel>,
    /// Tried in order when a call errors.
    pub fallbacks: Vec<PlannedModel>,
    /// The primary is a deliberate cheaper first attempt.
    pub cascade: bool,
    /// No reachable model meets the bar; the best available was planned instead.
    pub degraded: bool,
    pub candidates_considered: usize,
    pub explanation: Vec<String>,
}

/// Why no plan could be made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    /// No permitted, healthy model can serve the request's capabilities and context.
    NoCapableModel,
}

/// Everything the planner needs besides the request.
pub struct PlanInput<'a> {
    pub request: &'a NormalizedRequest,
    pub objective: Objective,
    pub pricing: &'a PricingTable,
    pub registry: &'a Registry,
    pub difficulty_model: &'a DifficultyModel,
    /// Configured provider, allow-list, plan ceiling and health, as one predicate.
    pub eligible: &'a dyn Fn(&ModelPricing) -> bool,
    /// Learned corrections from observed outcomes, if any.
    pub feedback: Option<&'a dyn AbilityAdjuster>,
    pub critical_hint: bool,
    pub affinity: Option<&'a Affinity>,
    /// A difficulty supplied by the caller or an upstream classifier, which replaces the
    /// estimate (0..1). The offline eval also uses it to bound what a perfect estimate
    /// would be worth.
    pub difficulty_hint: Option<f64>,
}

/// Share of detectable failures still catchable on a streamed response: only those visible
/// before the first byte is forwarded (empty, refusal, a malformed tool call).
const STREAMING_DETECTABLE_SCALE: f64 = 0.4;

/// Tolerance for critical requests: a hair, so near-equivalent top models remain
/// interchangeable (and available as outage fallbacks) without permitting a real downgrade.
const CRITICAL_EPSILON: f64 = 0.005;

/// A cascade must save at least this share of the single-model cost to be worth the extra
/// latency on the escalation path.
const CASCADE_MIN_SAVING: f64 = 0.10;

struct Scored<'a> {
    model: &'a ModelPricing,
    profiled: bool,
    ability: f64,
    p: f64,
    cost_mc: i64,
    latency_ms: f64,
}

impl Scored<'_> {
    fn planned(&self) -> PlannedModel {
        PlannedModel {
            model_id: self.model.model_id.clone(),
            provider: self.model.provider.clone(),
            p_accept: self.p,
            expected_cost_mc: self.cost_mc,
            expected_latency_ms: self.latency_ms,
        }
    }
}

fn sigmoid(x: f64) -> f64 {
    1.0 / (1.0 + (-x).exp())
}

/// Learned demotions smaller than this are ignored for critical requests.
const CRITICAL_FEEDBACK_THRESHOLD: f64 = 0.05;

/// A critical request is planned as at least this hard, whatever the estimate says: the
/// estimator's worst misses are hard requests that look easy, and a critical request is
/// the one place where that miss is not affordable.
const CRITICAL_DIFFICULTY_FLOOR: f64 = 0.7;

/// Predicted acceptance of `model` on `profile`: the logistic acceptance curve averaged
/// over the difficulty estimator's held-out errors (or, without them, the Gaussian
/// approximation `tau`).
fn acceptance(
    input: &PlanInput,
    profile: &TaskProfile,
    model: &ModelPricing,
    tau: f64,
) -> (f64, bool) {
    let mut ability = input
        .registry
        .ability(model, profile.task, profile.input_tokens);
    if let Some(feedback) = input.feedback {
        let offset = feedback.ability_offset(&model.model_id, profile.task);
        // A critical request trusts the registry's ordering of the top models unless the
        // evidence shows a clear regression: small learned offsets are mostly noise, and
        // reshuffling near-equal frontier models on noise is how a critical answer gets
        // quietly worse. Never promote on feedback here.
        let applied = if profile.critical.is_some() {
            if offset < -CRITICAL_FEEDBACK_THRESHOLD {
                offset
            } else {
                0.0
            }
        } else {
            offset
        };
        ability.quality += applied;
    }
    let residuals = input.difficulty_model.residuals_for(profile.task);
    let p = if residuals.is_empty() || input.difficulty_hint.is_some() {
        sigmoid((ability.quality - profile.difficulty) / tau)
    } else {
        let s = input.registry.sharpness;
        residuals
            .iter()
            .map(|r| sigmoid((ability.quality - (profile.difficulty + r)) / s))
            .sum::<f64>()
            / residuals.len() as f64
    };
    (p, ability.profiled)
}

/// Expected cost in micro-cents: input at the model's rate (cached prefix at the cache-read
/// rate for the affinity model, at the cache-write rate for any other), and the expected
/// answer plus hidden reasoning tokens at the output rate.
fn expected_cost(input: &PlanInput, profile: &TaskProfile, model: &ModelPricing) -> i64 {
    let output = input
        .registry
        .billed_output_tokens(&model.model_id, u64::from(profile.expected_output_tokens));
    let (input_rate, output_rate) = model.rates_for(profile.input_tokens);
    let mut input_cost =
        crate::money::MicroCents::cost_for_tokens(input_rate, profile.input_tokens);
    if let Some(affinity) = input.affinity {
        let prefix = affinity.cached_prefix_tokens.min(profile.input_tokens);
        let full = crate::money::MicroCents::cost_for_tokens(input_rate, prefix);
        let bp = if affinity.model_id == model.model_id {
            model.cache.read_bp
        } else {
            model.cache.write_bp
        };
        input_cost = crate::money::MicroCents::new(
            input_cost.as_i64() - full.as_i64() + full.mul_basis_points(bp).as_i64(),
        );
    }
    input_cost.as_i64() + crate::money::MicroCents::cost_for_tokens(output_rate, output).as_i64()
}

/// The widened logistic scale: integrating σ((q − d)/s) over d ~ N(d̂, σ²) is close to
/// σ((q − d̂)/τ) with τ = s·√(1 + πσ²/(8s²)) (the probit approximation).
pub fn effective_sharpness(sharpness: f64, difficulty_sd: f64) -> f64 {
    sharpness
        * (1.0 + std::f64::consts::PI * difficulty_sd.powi(2) / (8.0 * sharpness.powi(2))).sqrt()
}

/// Plan a request.
pub fn plan(input: &PlanInput) -> Result<RoutePlan, PlanError> {
    let request = input.request;
    let requested = input.pricing.get(&request.model);
    let hints = ProfileHints {
        critical: input.critical_hint,
        requested_top_tier: requested.is_some_and(|m| m.tier >= ModelTier::Premium),
    };
    let mut profile = analyze(request, input.difficulty_model, hints);
    if let Some(hint) = input.difficulty_hint {
        profile.difficulty = hint.clamp(0.0, 1.0);
        profile.difficulty_sd = 0.0;
    }
    let critical = profile.critical.is_some();
    if critical {
        profile.difficulty = profile.difficulty.max(CRITICAL_DIFFICULTY_FLOOR);
    }
    let tau = effective_sharpness(input.registry.sharpness, profile.difficulty_sd);

    let mut excluded = 0usize;
    let mut scored: Vec<Scored> = Vec::new();
    for model in input.pricing.all() {
        if !model.is_active || !model.supports_chat {
            continue;
        }
        let capable = (!profile.needs.tools || model.supports_tools)
            && (!profile.needs.vision || model.supports_vision)
            && u64::from(model.context_window) >= profile.needs.min_context;
        if !capable {
            continue;
        }
        if !(input.eligible)(model) {
            excluded += 1;
            continue;
        }
        let (p, profiled) = acceptance(input, &profile, model, tau);
        scored.push(Scored {
            model,
            profiled,
            ability: input
                .registry
                .ability(model, profile.task, profile.input_tokens)
                .quality,
            p,
            cost_mc: expected_cost(input, &profile, model),
            latency_ms: input.registry.latency_ms(
                &model.model_id,
                profile.input_tokens,
                u64::from(profile.expected_output_tokens),
            ),
        });
    }
    // Deterministic order, so equal-cost ties never depend on hash iteration.
    scored.sort_by(|a, b| a.model.model_id.cmp(&b.model.model_id));

    // An unprofiled model is a guess; a critical request is no place for guesses unless the
    // caller asked for that model by name.
    if critical {
        scored.retain(|s| s.profiled || s.model.model_id == request.model);
    }
    if scored.is_empty() {
        return Err(PlanError::NoCapableModel);
    }

    let best_p = scored.iter().map(|s| s.p).fold(0.0, f64::max);
    // The reference is the named model's predicted quality when the caller named one the
    // deployment can price; `auto` and unknown names are held to the best capable model.
    let (reference, reference_p) = match requested {
        Some(model) => {
            let in_set = scored.iter().find(|s| s.model.model_id == model.model_id);
            let p = in_set
                .map(|s| s.p)
                .unwrap_or_else(|| acceptance(input, &profile, model, tau).0);
            ("requested", p)
        }
        None => ("best capable", best_p),
    };

    let epsilon = if critical {
        input.objective.epsilon.min(CRITICAL_EPSILON)
    } else {
        input.objective.epsilon
    };
    let target = (reference_p - epsilon).max(input.objective.min_acceptance);
    let within_cap = |s: &Scored| {
        input
            .objective
            .max_cost_mc
            .is_none_or(|cap| s.cost_mc <= cap)
    };
    let ability_floor = requested.map(|model| {
        input
            .registry
            .ability(model, profile.task, profile.input_tokens)
            .quality
            - input.objective.max_ability_drop
    });
    let within_drop = |s: &Scored| ability_floor.is_none_or(|floor| s.ability >= floor - 1e-9);
    let mut acceptable: Vec<&Scored> = scored
        .iter()
        .filter(|s| s.p >= target - 1e-9 && within_cap(s) && within_drop(s))
        .collect();
    let mut degraded = false;
    let bar = if acceptable.is_empty() {
        // Nothing reachable meets the bar (the named model's provider is down, the cost cap
        // excludes it, or nothing is that good): plan the best available, and say so.
        degraded = best_p < target - 0.005;
        acceptable = scored.iter().filter(|s| s.p >= best_p - 0.002).collect();
        best_p - 0.002
    } else {
        target
    };

    // An unprofiled model's ability is its pricing tier's default — a guess, not evidence.
    // It stays routable (a catalogue model nobody has profiled yet still serves when it is
    // the cheapest acceptable option), but it never wins against a profiled acceptable
    // model that costs the same or less: on a tie, or when the latency rule would pick it,
    // the guess loses to the measurement.
    let preferred: Vec<&Scored> = acceptable
        .iter()
        .copied()
        .filter(|s| {
            s.profiled
                || !acceptable
                    .iter()
                    .any(|other| other.profiled && other.cost_mc <= s.cost_mc)
        })
        .collect();
    let single = choose(&preferred, input.objective.mode);

    // Cascade: a cheaper first attempt whose detectable failures escalate to `single`.
    let prior = input.registry.task_prior(profile.task);
    let detectable = prior.detectable_failure_share
        * if request.stream {
            STREAMING_DETECTABLE_SCALE
        } else {
            1.0
        };
    let mut cascade_from: Option<&Scored> = None;
    if input.objective.cascade && !critical && !degraded && detectable > 0.0 {
        let mut best_expected = single.cost_mc as f64 * (1.0 - CASCADE_MIN_SAVING);
        for s in &scored {
            if s.cost_mc >= single.cost_mc || s.p >= bar || !within_cap(s) || !within_drop(s) {
                continue;
            }
            let escalate = (1.0 - s.p) * detectable;
            let p_cascade = s.p + escalate * single.p;
            let expected = s.cost_mc as f64 + escalate * single.cost_mc as f64;
            if p_cascade >= bar && expected < best_expected {
                best_expected = expected;
                cascade_from = Some(s);
            }
        }
    }

    let primary = cascade_from.unwrap_or(single);
    // The named model's ability floor, reported as a fact. `objective_for` pins
    // `max_ability_drop` to zero for a model the caller named, but when `acceptable` comes
    // out empty the branch above re-selects on `p >= best_p - 0.002` with no ability test
    // at all, and `degraded`'s 0.005 slack hides it on an easy prompt: the registry scored
    // the served model 0.07 below the model named and nothing said so. The selection is
    // deliberately unchanged — a request nothing can serve at the floor still gets the
    // best there is, rather than an error — but it is reported as degraded, which is also
    // what stops it being billed as a routing win (track R review round 3, CLAUDE.md
    // rule 4).
    if !within_drop(primary) {
        degraded = true;
    }

    // Escalation ladder: strictly better predicted acceptance at each step.
    let mut escalation: Vec<&Scored> = Vec::new();
    if cascade_from.is_some() {
        escalation.push(single);
    }
    let strongest = scored
        .iter()
        .filter(|s| s.p >= best_p - 0.002)
        .min_by_key(|s| s.cost_mc)
        .expect("scored is non-empty");
    let last_p = escalation.last().map(|s| s.p).unwrap_or(primary.p);
    if strongest.p > last_p + 0.005 && strongest.model.model_id != primary.model.model_id {
        escalation.push(strongest);
    }

    // Error fallbacks: acceptable models, other providers first, cheapest first.
    let mut fallback_pool: Vec<&Scored> = acceptable
        .iter()
        .copied()
        .filter(|s| s.model.model_id != primary.model.model_id)
        .collect();
    fallback_pool.sort_by(|a, b| {
        (a.model.provider == primary.model.provider)
            .cmp(&(b.model.provider == primary.model.provider))
            .then(a.cost_mc.cmp(&b.cost_mc))
            .then(a.model.model_id.cmp(&b.model.model_id))
    });
    let mut fallbacks: Vec<&Scored> = fallback_pool.into_iter().take(3).collect();
    let mut degraded_fallback = false;
    if !fallbacks
        .iter()
        .any(|s| s.model.provider != primary.model.provider)
    {
        // Nothing acceptable on another provider: keep the best other-provider model as a
        // last resort for an outage, flagged as degraded when it is used.
        if let Some(other) = scored
            .iter()
            .filter(|s| s.model.provider != primary.model.provider)
            .max_by(|a, b| {
                a.p.total_cmp(&b.p)
                    .then(b.cost_mc.cmp(&a.cost_mc))
                    .then(b.model.model_id.cmp(&a.model.model_id))
            })
        {
            degraded_fallback = other.p < bar - 1e-9;
            fallbacks.push(other);
        }
    }

    let mut explanation = vec![
        format!(
            "task {} (margin {:.1}), difficulty {:.2} ± {:.2}{}",
            profile.task.as_str(),
            profile.task_margin,
            profile.difficulty,
            profile.difficulty_sd,
            profile
                .critical
                .as_ref()
                .map(|c| format!(", {}", c.describe()))
                .unwrap_or_default()
        ),
        format!(
            "objective {}: predicted acceptance ≥ {:.3} ({} {:.3} − ε {:.3})",
            input.objective.mode.as_str(),
            bar,
            reference,
            reference_p,
            epsilon
        ),
        format!(
            "{} capable candidates, {} excluded by policy, plan or health",
            scored.len(),
            excluded
        ),
        format!(
            "{} {}: p {:.3}, est. {} micro-cents, ~{:.0} ms",
            if cascade_from.is_some() {
                "first try"
            } else {
                "chose"
            },
            primary.model.model_id,
            primary.p,
            primary.cost_mc,
            primary.latency_ms
        ),
    ];
    if let Some(first) = cascade_from {
        explanation.push(format!(
            "cascade: {} escalates to {} when a check fails (detectable share {:.2})",
            first.model.model_id, single.model.model_id, detectable
        ));
    }
    if degraded {
        explanation.push(format!(
            "degraded: no reachable model meets {target:.3}; best available {best_p:.3}"
        ));
    }
    if degraded_fallback {
        explanation.push("outage fallback below the bar is flagged degraded if used".into());
    }
    if profile.task == TaskType::Agentic && request.stream {
        explanation.push("streaming: only pre-first-byte checks apply".into());
    }

    Ok(RoutePlan {
        objective: input.objective,
        bar,
        reference,
        reference_p,
        primary: primary.planned(),
        escalation: escalation.iter().map(|s| s.planned()).collect(),
        fallbacks: fallbacks.iter().map(|s| s.planned()).collect(),
        cascade: cascade_from.is_some(),
        degraded,
        candidates_considered: scored.len(),
        explanation,
        profile,
    })
}

/// Cheapest acceptable model; within 10% of that cost, a model at least 30% faster wins.
/// `Speed` takes the fastest acceptable model outright.
fn choose<'a>(acceptable: &[&'a Scored<'a>], mode: Mode) -> &'a Scored<'a> {
    let fastest = |set: &[&'a Scored<'a>]| {
        *set.iter()
            .min_by(|a, b| {
                a.latency_ms
                    .total_cmp(&b.latency_ms)
                    .then(a.cost_mc.cmp(&b.cost_mc))
            })
            .expect("acceptable is non-empty")
    };
    if mode == Mode::Speed {
        return fastest(acceptable);
    }
    let cheapest = *acceptable
        .iter()
        .min_by(|a, b| {
            a.cost_mc
                .cmp(&b.cost_mc)
                .then(a.latency_ms.total_cmp(&b.latency_ms))
                .then(a.model.model_id.cmp(&b.model.model_id))
        })
        .expect("acceptable is non-empty");
    let near: Vec<&Scored> = acceptable
        .iter()
        .copied()
        .filter(|s| s.cost_mc as f64 <= cheapest.cost_mc as f64 * 1.10)
        .collect();
    let quick = fastest(&near);
    if quick.latency_ms <= cheapest.latency_ms * 0.7 {
        quick
    } else {
        cheapest
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::NormalizedRequest;
    use std::collections::HashSet;

    fn configured() -> HashSet<&'static str> {
        ["openai", "anthropic", "google", "deepseek", "mistral"]
            .into_iter()
            .collect()
    }

    fn plan_for(request: &NormalizedRequest, mode: Mode) -> RoutePlan {
        let pricing = PricingTable::with_seed_data();
        let registry = Registry::embedded();
        let providers = configured();
        let eligible = |m: &ModelPricing| providers.contains(m.provider.as_str());
        plan(&PlanInput {
            request,
            objective: Objective::preset(mode),
            pricing: &pricing,
            registry: &registry,
            difficulty_model: DifficultyModel::embedded(),
            eligible: &eligible,
            feedback: None,
            critical_hint: false,
            affinity: None,
            difficulty_hint: None,
        })
        .expect("plan")
    }

    fn tier_of(model: &str) -> ModelTier {
        PricingTable::with_seed_data()
            .get(model)
            .expect("priced")
            .tier
    }

    #[test]
    fn a_trivial_message_goes_to_a_cheap_model() {
        let plan = plan_for(
            &NormalizedRequest::simple("auto", "thanks!"),
            Mode::Balanced,
        );
        assert!(
            tier_of(&plan.primary.model_id) <= ModelTier::Mid,
            "{}",
            plan.primary.model_id
        );
    }

    #[test]
    fn a_short_hard_proof_is_not_sent_to_a_cheap_model() {
        let plan = plan_for(
            &NormalizedRequest::simple("auto", "Is 2^61 - 1 prime? Prove it rigorously."),
            Mode::Balanced,
        );
        let ability = Registry::embedded()
            .profile(&plan.primary.model_id)
            .map(|p| p.quality)
            .unwrap_or(0.0);
        assert!(ability >= 0.8, "{} ({ability})", plan.primary.model_id);
    }

    #[test]
    fn economy_is_never_more_expensive_than_balanced_or_quality() {
        // Audit A-017: the legacy "balanced" behaved like "economy".
        for prompt in [
            "Write a TypeScript debounce with generics that preserve parameter types.",
            "Summarize the incident: the deploy failed because a migration timed out.",
            "What's the difference between TCP and UDP in one paragraph?",
        ] {
            let request = NormalizedRequest::simple("auto", prompt);
            let economy = plan_for(&request, Mode::Economy).primary.expected_cost_mc;
            let balanced = plan_for(&request, Mode::Balanced).primary.expected_cost_mc;
            let quality = plan_for(&request, Mode::Quality).primary.expected_cost_mc;
            assert!(economy <= balanced && balanced <= quality, "{prompt}");
        }
    }

    #[test]
    fn a_named_model_is_the_reference_and_never_undercut_beyond_epsilon() {
        let request = NormalizedRequest::simple(
            "anthropic/claude-sonnet-4-6",
            "Explain step by step why the Monty Hall answer is to switch.",
        );
        let plan = plan_for(&request, Mode::Balanced);
        assert_eq!(plan.reference, "requested");
        assert!(plan.primary.p_accept >= plan.reference_p - 0.02 - 1e-9);
    }

    #[test]
    fn a_named_model_is_never_replaced_by_a_much_weaker_one() {
        // Whatever the difficulty estimate says, a balanced substitute for a named frontier
        // model stays within 0.10 ability of it on this task.
        let registry = Registry::embedded();
        let pricing = PricingTable::with_seed_data();
        let request = NormalizedRequest::simple("anthropic/claude-opus-4-7", "thanks!");
        let plan = plan_for(&request, Mode::Balanced);
        let named = registry
            .ability(
                pricing.get("anthropic/claude-opus-4-7").unwrap(),
                plan.profile.task,
                10,
            )
            .quality;
        let chosen = registry
            .ability(
                pricing.get(&plan.primary.model_id).unwrap(),
                plan.profile.task,
                10,
            )
            .quality;
        assert!(
            chosen >= named - 0.10 - 1e-9,
            "{} ({chosen})",
            plan.primary.model_id
        );
    }

    #[test]
    fn critical_requests_get_no_epsilon_and_no_cascade() {
        let request = NormalizedRequest::simple(
            "auto",
            "A patient on warfarin with INR 6.2 and no bleeding — management per guidelines?",
        );
        let plan = plan_for(&request, Mode::Economy);
        assert!(plan.profile.critical.is_some());
        assert!(!plan.cascade);
        assert!(plan.bar >= plan.reference_p - CRITICAL_EPSILON - 1e-9);
    }

    #[test]
    fn fallbacks_prefer_another_provider_and_stay_acceptable() {
        let request = NormalizedRequest::simple(
            "auto",
            "What's the difference between TCP and UDP in one paragraph?",
        );
        let plan = plan_for(&request, Mode::Balanced);
        let first = plan.fallbacks.first().expect("a fallback exists");
        assert_ne!(
            first.provider, plan.primary.provider,
            "{:#?}",
            plan.explanation
        );
        assert!(
            first.p_accept >= plan.bar - 1e-9,
            "{:#?}\nprimary {:?}\nfallbacks {:?}",
            plan.explanation,
            plan.primary,
            plan.fallbacks
        );
    }

    #[test]
    fn an_unavailable_reference_is_flagged_degraded_not_silently_downgraded() {
        let pricing = PricingTable::with_seed_data();
        let registry = Registry::embedded();
        // Only cheap models are reachable; the caller named a frontier model.
        let eligible = |m: &ModelPricing| m.tier == ModelTier::Cheap;
        let request = NormalizedRequest::simple(
            "openai/gpt-5",
            "Prove there are infinitely many primes of the form 4k+3, rigorously.",
        );
        let plan = plan(&PlanInput {
            request: &request,
            objective: Objective::preset(Mode::Balanced),
            pricing: &pricing,
            registry: &registry,
            difficulty_model: DifficultyModel::embedded(),
            eligible: &eligible,
            feedback: None,
            critical_hint: false,
            affinity: None,
            difficulty_hint: None,
        })
        .expect("plan");
        assert!(plan.degraded);
        assert!(plan.explanation.iter().any(|l| l.starts_with("degraded")));
    }

    #[test]
    fn no_capable_model_is_an_error_not_a_guess() {
        let pricing = PricingTable::with_seed_data();
        let registry = Registry::embedded();
        let eligible = |_: &ModelPricing| false;
        let request = NormalizedRequest::simple("auto", "hello");
        let result = plan(&PlanInput {
            request: &request,
            objective: Objective::preset(Mode::Balanced),
            pricing: &pricing,
            registry: &registry,
            difficulty_model: DifficultyModel::embedded(),
            eligible: &eligible,
            feedback: None,
            critical_hint: false,
            affinity: None,
            difficulty_hint: None,
        });
        assert_eq!(result.err(), Some(PlanError::NoCapableModel));
    }

    #[test]
    fn prompt_cache_affinity_makes_switching_models_cost_more() {
        let pricing = PricingTable::with_seed_data();
        let registry = Registry::embedded();
        let providers = configured();
        let eligible = |m: &ModelPricing| providers.contains(m.provider.as_str());
        let mut request = NormalizedRequest::simple(
            "auto",
            &format!("{}\n\nWhat changed?", "log line ".repeat(20_000)),
        );
        request.max_tokens = Some(1024);
        let without = plan(&PlanInput {
            request: &request,
            objective: Objective::preset(Mode::Balanced),
            pricing: &pricing,
            registry: &registry,
            difficulty_model: DifficultyModel::embedded(),
            eligible: &eligible,
            feedback: None,
            critical_hint: false,
            affinity: None,
            difficulty_hint: None,
        })
        .expect("plan");
        let affinity = Affinity {
            model_id: "anthropic/claude-sonnet-4-6".into(),
            cached_prefix_tokens: without.profile.input_tokens,
        };
        let with = plan(&PlanInput {
            request: &request,
            objective: Objective::preset(Mode::Balanced),
            pricing: &pricing,
            registry: &registry,
            difficulty_model: DifficultyModel::embedded(),
            eligible: &eligible,
            feedback: None,
            critical_hint: false,
            affinity: Some(&affinity),
            difficulty_hint: None,
        })
        .expect("plan");
        let sonnet_with = expected_cost(
            &PlanInput {
                request: &request,
                objective: Objective::preset(Mode::Balanced),
                pricing: &pricing,
                registry: &registry,
                difficulty_model: DifficultyModel::embedded(),
                eligible: &eligible,
                feedback: None,
                critical_hint: false,
                affinity: Some(&affinity),
                difficulty_hint: None,
            },
            &with.profile,
            pricing.get("anthropic/claude-sonnet-4-6").unwrap(),
        );
        let sonnet_without = expected_cost(
            &PlanInput {
                request: &request,
                objective: Objective::preset(Mode::Balanced),
                pricing: &pricing,
                registry: &registry,
                difficulty_model: DifficultyModel::embedded(),
                eligible: &eligible,
                feedback: None,
                critical_hint: false,
                affinity: None,
                difficulty_hint: None,
            },
            &without.profile,
            pricing.get("anthropic/claude-sonnet-4-6").unwrap(),
        );
        assert!(
            sonnet_with < sonnet_without / 2,
            "a cached prefix is far cheaper to reuse"
        );
    }

    #[test]
    fn an_unprofiled_model_never_beats_a_profiled_one_at_equal_or_lower_cost() {
        // Two models at the same price: one profiled, one only known by its tier. The tier
        // default must not win the tie (nor the latency rule) against a measured model.
        let mut pricing = PricingTable::new();
        let profiled = PricingTable::with_seed_data()
            .get("openai/gpt-4.1-mini")
            .expect("seeded")
            .clone();
        let mut unprofiled = profiled.clone();
        unprofiled.model_id = "openai/aaa-unprofiled".into();
        pricing.insert(profiled.clone());
        pricing.insert(unprofiled);
        let registry = Registry::embedded();
        assert!(registry.profile("openai/aaa-unprofiled").is_none());
        let eligible = |_: &ModelPricing| true;
        for mode in [Mode::Quality, Mode::Balanced, Mode::Economy, Mode::Speed] {
            let request = NormalizedRequest::simple("auto", "thanks!");
            let plan = plan(&PlanInput {
                request: &request,
                objective: Objective::preset(mode),
                pricing: &pricing,
                registry: &registry,
                difficulty_model: DifficultyModel::embedded(),
                eligible: &eligible,
                feedback: None,
                critical_hint: false,
                affinity: None,
                difficulty_hint: None,
            })
            .expect("plan");
            assert_eq!(plan.primary.model_id, profiled.model_id, "{mode:?}");
        }
    }

    #[test]
    fn effective_sharpness_widens_with_uncertainty() {
        assert!((effective_sharpness(0.05, 0.0) - 0.05).abs() < 1e-12);
        assert!(effective_sharpness(0.05, 0.1) > 0.07);
    }
}
