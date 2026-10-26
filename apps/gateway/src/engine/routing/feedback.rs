//! Learning from outcomes: per-organisation corrections to the registry's priors.
//!
//! The legacy bandit recorded `success = true` for every HTTP 200 and was global across
//! tenants, per replica, and lost on restart (audit A-025, A-027). Routing v2 learns only
//! from signals that genuinely say something about answer quality, and only where the
//! gateway can observe them:
//!
//! * an output check rejected an answer (the cascade's own signal);
//! * the end user re-asked within the regret window (`engine::regret`);
//! * explicit feedback through the API.
//!
//! None of these sees every failure — a plausible but wrong answer that nobody re-asks
//! about is invisible — so each kind of signal has a *sensitivity* (the share of real
//! failures it would reveal), and the model of what was observed is
//! `P(negative signal) = (1 − p) · sensitivity`, where `p` is the planner's own predicted
//! acceptance with the model's ability shifted by a learned offset Δ.
//!
//! Δ is estimated per (scope, model, task) by online maximum likelihood: every observation
//! takes a small gradient step on the log-likelihood of what was seen, with a Gaussian prior
//! pulling Δ back toward zero. The correction lives in *ability* space on purpose. A model
//! that silently loses 0.2 of ability fails hard requests it used to pass, but its predicted
//! failure probability on the requests the router currently sends it is tiny; scaling that
//! probability (an earlier version of this module) barely moves a decision, while shifting
//! ability moves the model out of exactly the requests it can no longer do.
//!
//! Evidence is pooled two ways. A model's offset is the sum of a **model-wide** term,
//! learned from every task, and a smaller **per-task** term: a provider shipping a worse
//! model under the same name degrades it everywhere, and pooling finds that within tens of
//! requests instead of tens per task. And an organisation's offset is shrunk toward the
//! deployment-wide one in proportion to how little evidence the organisation has, so a
//! handful of requests cannot swing routing and a small tenant still benefits from
//! everyone's evidence.

use super::profile::TaskType;
use std::collections::HashMap;
use std::sync::RwLock;

/// Applies learned corrections when the planner predicts acceptance.
pub trait AbilityAdjuster {
    /// Learned shift of `model`'s ability on `task` (negative: worse than its profile).
    fn ability_offset(&self, model: &str, task: TaskType) -> f64;
}

/// Step size of each observation's gradient update, for the model-wide and the per-task
/// term. The per-task term learns slower: it only has its own task's evidence.
const MODEL_RATE: f64 = 0.002;
const TASK_RATE: f64 = 0.001;
/// Strength of the prior pulling each term toward zero, per observation.
const PRIOR_PULL: f64 = 0.0005;
/// Offsets are bounded: the loop may demote a model a long way, but never promote one far
/// beyond what its profile claims.
const MIN_OFFSET: f64 = -0.35;
const MAX_OFFSET: f64 = 0.10;
/// Pseudo-observations of the deployment-wide offset behind each organisation's estimate.
const SHRINK_OBSERVATIONS: f64 = 50.0;
/// Pseudo-observations of "no correction" behind the deployment-wide estimate itself, so a
/// few unlucky early signals cannot demote a model before there is evidence.
const EVIDENCE_OBSERVATIONS: f64 = 30.0;

/// Share of undetectable failures the regret signal catches (users re-ask about roughly
/// one in three bad answers). A prior; it sets how much a served-without-complaint answer
/// counts as evidence of quality.
pub const REGRET_CAPTURE: f64 = 0.3;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Estimate {
    offset: f64,
    observations: u64,
}

const GLOBAL: &str = "*";

/// (scope, model, task); `task: None` is the model-wide term.
type EstimateKey = (String, String, Option<TaskType>);

/// Ability-offset estimates by [`EstimateKey`]. Scope is usually the organisation id.
#[derive(Debug)]
pub struct FeedbackBook {
    /// The logistic scale the planner predicts with (its effective sharpness).
    tau: f64,
    estimates: RwLock<HashMap<EstimateKey, Estimate>>,
}

impl FeedbackBook {
    pub fn new(tau: f64) -> FeedbackBook {
        FeedbackBook {
            tau: tau.max(1e-3),
            estimates: RwLock::new(HashMap::new()),
        }
    }

    /// One observation: the planner predicted acceptance `p` for this answer (with the
    /// current offset already applied — the prediction it actually routed on), a signal that
    /// reveals a failure with probability `sensitivity` was watched, and it either fired
    /// (`negative`) or did not.
    ///
    /// `scopes` are the keys it moves: the caller's own scope, and the deployment-wide
    /// prior every scope is shrunk toward ([`FeedbackBook::term`]) when the observation is
    /// one no tenant can manufacture — an output check that ran
    /// ([`FeedbackBook::record_check`]). A rating supplied by a tenant over
    /// `POST /v1/feedback`, and a re-ask or its absence, move only that tenant: a few
    /// thousand thumbs-down on one tenant's own cheap requests would otherwise re-route
    /// every other organisation (track R review rounds 1, 4 and 5).
    fn observe(
        &self,
        scopes: &[&str],
        model: &str,
        task: TaskType,
        p: f64,
        sensitivity: f64,
        negative: bool,
    ) {
        let p = p.clamp(1e-6, 1.0 - 1e-6);
        let slope = p * (1.0 - p) / self.tau; // dp/dΔ on the logistic scale
                                              // d/dΔ of log P(observation | Δ).
        let gradient = if negative {
            -slope / (1.0 - p)
        } else {
            sensitivity * slope / (1.0 - (1.0 - p) * sensitivity).max(1e-9)
        };
        let mut estimates = self.estimates.write().unwrap_or_else(|e| e.into_inner());
        for (i, key) in scopes.iter().enumerate() {
            // One observation moves a key once, whatever the caller passed (a request on
            // the deployment-wide scope names it as its own scope too).
            if scopes[..i].contains(key) {
                continue;
            }
            for (term, rate) in [(None, MODEL_RATE), (Some(task), TASK_RATE)] {
                let estimate = estimates
                    .entry((key.to_string(), model.to_string(), term))
                    .or_default();
                estimate.offset = (estimate.offset + rate * gradient
                    - PRIOR_PULL * estimate.offset)
                    .clamp(MIN_OFFSET, MAX_OFFSET);
                estimate.observations += 1;
            }
        }
    }

    /// An output check ran on `model`'s answer; it reveals the detectable share of failures.
    pub fn record_check(
        &self,
        scope: &str,
        model: &str,
        task: TaskType,
        p: f64,
        detectable: f64,
        rejected: bool,
    ) {
        self.observe(&[scope, GLOBAL], model, task, p, detectable, rejected);
    }

    /// An answer that passed its checks was served; `regret` says whether the user re-asked.
    /// Only undetectable failures can remain, and the regret signal catches a share of them.
    ///
    /// Written to the asking organisation's own scope only, both polarities, exactly as
    /// [`FeedbackBook::record_explicit`] is. A re-ask is the one observation here a caller
    /// can produce at will — send a prompt, re-ask the answer, repeat — so on the
    /// deployment-wide scope a single API key could script the candidate ordering of every
    /// other tenant for a (model, task) pair, which is what CLAUDE.md's org-scoping rule
    /// exists to stop (track R review round 4).
    ///
    /// Round 4 scoped only the re-ask and left the accepted case on the shared prior,
    /// which made the channel one-sided: [`FeedbackBook::observe`]'s positive gradient is
    /// scaled by `sensitivity`, while its negative is `-slope / (1 - p)` with no such
    /// factor (about ten times larger at `p = 0.9`), so the deployment-wide offset of every
    /// model carrying traffic drifted up against `PRIOR_PULL` alone — inflating predicted
    /// acceptance for the cheap models that carry the most traffic, for every tenant
    /// including those with no evidence of their own (track R review round 5, LQ-043). The
    /// shared prior is still fed two-sidedly by [`FeedbackBook::record_check`], and
    /// [`FeedbackBook::term`]'s shrinkage toward it still serves small tenants.
    pub fn record_served(
        &self,
        scope: &str,
        model: &str,
        task: TaskType,
        p: f64,
        detectable: f64,
        regret: bool,
    ) {
        self.observe(
            &[scope],
            model,
            task,
            p,
            (1.0 - detectable) * REGRET_CAPTURE,
            regret,
        );
    }

    /// Explicit feedback on a served answer (thumbs down = negative); it sees every failure.
    ///
    /// Written to the rating organisation's own scope only. This is the one observation
    /// that comes from outside the deployment (`POST /v1/feedback`, at full sensitivity),
    /// so it moves the routing of the tenant that gave it and nothing else: feeding it to
    /// the deployment-wide prior would let one signed-up tenant push a model down for
    /// every other organisation (track R review round 1).
    pub fn record_explicit(
        &self,
        scope: &str,
        model: &str,
        task: TaskType,
        p: f64,
        negative: bool,
    ) {
        self.observe(&[scope], model, task, p, 1.0, negative);
    }

    fn estimate(&self, scope: &str, model: &str, task: Option<TaskType>) -> Estimate {
        self.estimates
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(scope.to_string(), model.to_string(), task))
            .copied()
            .unwrap_or_default()
    }

    /// One term for `scope`, shrunk toward the deployment-wide estimate of the same term.
    fn term(&self, scope: &str, model: &str, task: Option<TaskType>) -> f64 {
        let raw = self.estimate(GLOBAL, model, task);
        let seen = raw.observations as f64;
        let global = seen / (seen + EVIDENCE_OBSERVATIONS) * raw.offset;
        if scope == GLOBAL {
            return global;
        }
        let own = self.estimate(scope, model, task);
        let n = own.observations as f64;
        (n * own.offset + SHRINK_OBSERVATIONS * global) / (n + SHRINK_OBSERVATIONS)
    }

    /// The ability offset for `model` on `task` as seen by `scope`: model-wide plus per-task.
    pub fn offset(&self, scope: &str, model: &str, task: TaskType) -> f64 {
        (self.term(scope, model, None) + self.term(scope, model, Some(task)))
            .clamp(MIN_OFFSET, MAX_OFFSET)
    }

    /// A view for one organisation, for the planner.
    pub fn for_scope<'a>(&'a self, scope: &'a str) -> ScopedFeedback<'a> {
        ScopedFeedback { book: self, scope }
    }
}

/// The book seen from one organisation.
pub struct ScopedFeedback<'a> {
    book: &'a FeedbackBook,
    scope: &'a str,
}

impl AbilityAdjuster for ScopedFeedback<'_> {
    fn ability_offset(&self, model: &str, task: TaskType) -> f64 {
        self.book.offset(self.scope, model, task)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAU: f64 = 0.08;

    /// Simulate a model whose true acceptance is `truth` while the planner's prior
    /// prediction is `prior`; each observation uses the prediction with the learned offset
    /// applied, as the planner would.
    fn run(book: &FeedbackBook, scope: &str, prior: f64, truth: f64, n: usize, sensitivity: f64) {
        // Deterministic stream: failures spread evenly at rate (1 - truth) * sensitivity.
        let rate = (1.0 - truth) * sensitivity;
        let logit = (prior / (1.0 - prior)).ln();
        let mut debt = 0.0;
        for _ in 0..n {
            debt += rate;
            let negative = debt >= 1.0;
            if negative {
                debt -= 1.0;
            }
            let offset = book.offset(scope, "m", TaskType::Coding);
            let p = 1.0 / (1.0 + (-(logit + offset / TAU)).exp());
            book.record_check(scope, "m", TaskType::Coding, p, sensitivity, negative);
        }
    }

    #[test]
    fn one_tenants_re_asks_do_not_move_another_tenants_prior() {
        // Track R review round 4: `record_served` wrote the regret observation to the
        // deployment-wide scope, so one organisation re-asking the same prompt moved every
        // other tenant's ordering for that (model, task) — scriptable from a single API
        // key. The re-ask now lands on the asking org alone; the served-and-accepted case
        // still feeds the shared prior.
        let book = FeedbackBook::new(TAU);
        for _ in 0..200 {
            book.record_served("noisy-org", "m", TaskType::Coding, 0.9, 0.5, true);
        }
        assert!(
            book.offset("noisy-org", "m", TaskType::Coding) < 0.0,
            "the org's own prior still learns from its re-asks"
        );
        assert_eq!(
            book.offset("another-org", "m", TaskType::Coding),
            0.0,
            "no other tenant's routing moved"
        );

        let accepted = FeedbackBook::new(TAU);
        for _ in 0..200 {
            accepted.record_served("org", "m", TaskType::Coding, 0.9, 0.5, false);
        }
        assert_ne!(
            accepted.offset("org", "m", TaskType::Coding),
            0.0,
            "the serving org's own prior learns from an answer that passed its checks"
        );
        assert_eq!(
            accepted.offset("another-org", "m", TaskType::Coding),
            0.0,
            "and no other tenant's routing moved on the accepted half either"
        );
    }

    #[test]
    fn a_run_of_accepted_answers_does_not_inflate_the_deployment_wide_prior() {
        // Track R review round 5: round 4 scoped only the re-ask to the asking org and
        // left the accepted half on GLOBAL. `observe`'s positive gradient is scaled by
        // `sensitivity` and its negative is not, so the shared prior saw only the small
        // positive half of the regret channel and drifted up without bound — inflating
        // `p_accept` for the models that carry the most traffic, for every tenant.
        let book = FeedbackBook::new(TAU);
        for _ in 0..10_000 {
            book.record_served("busy-org", "m", TaskType::Coding, 0.9, 0.5, false);
        }
        assert_eq!(
            book.offset(GLOBAL, "m", TaskType::Coding),
            0.0,
            "the regret channel no longer writes to the deployment-wide prior at all"
        );
        assert_eq!(
            book.offset("quiet-org", "m", TaskType::Coding),
            0.0,
            "so a tenant with no traffic of its own borrows no manufactured optimism"
        );
    }

    #[test]
    fn no_evidence_means_no_correction() {
        let book = FeedbackBook::new(TAU);
        assert_eq!(book.offset("org", "m", TaskType::Coding), 0.0);
    }

    #[test]
    fn a_model_failing_as_predicted_keeps_its_ability() {
        let book = FeedbackBook::new(TAU);
        run(&book, "org", 0.9, 0.9, 2_000, 0.5);
        let offset = book.offset("org", "m", TaskType::Coding);
        assert!(offset.abs() < 0.03, "{offset}");
    }

    #[test]
    fn a_silent_regression_is_learned_as_lost_ability() {
        let book = FeedbackBook::new(TAU);
        // Predicted 99% acceptable; really 85%.
        run(&book, "org", 0.99, 0.85, 400, 0.4);
        let offset = book.offset("org", "m", TaskType::Coding);
        assert!(offset < -0.1, "{offset}");
    }

    #[test]
    fn a_small_tenant_borrows_the_deployment_wide_evidence() {
        let book = FeedbackBook::new(TAU);
        run(&book, "big", 0.99, 0.85, 600, 0.4);
        let small = book.offset("small", "m", TaskType::Coding);
        assert!(small < -0.1, "{small}");
    }

    #[test]
    fn explicit_ratings_move_only_the_organisation_that_gave_them() {
        // Track R review: `POST /v1/feedback` is the one observation an outside tenant
        // controls. A few thousand thumbs-down on its own requests must not re-route
        // every other organisation.
        let book = FeedbackBook::new(TAU);
        for _ in 0..2_000 {
            book.record_explicit("attacker", "m", TaskType::Coding, 0.9, true);
        }
        let attacker = book.offset("attacker", "m", TaskType::Coding);
        assert!(
            attacker < -0.1,
            "the rater's own estimate moves: {attacker}"
        );
        let bystander = book.offset("other-org", "m", TaskType::Coding);
        assert_eq!(bystander, 0.0, "another organisation is untouched");
    }

    #[test]
    fn a_model_wide_regression_seen_on_one_task_is_applied_to_the_others() {
        let book = FeedbackBook::new(TAU);
        run(&book, "org", 0.99, 0.85, 400, 0.4);
        let elsewhere = book.offset("org", "m", TaskType::Summarization);
        assert!(elsewhere < -0.05, "{elsewhere}");
        assert!(elsewhere > book.offset("org", "m", TaskType::Coding));
    }

    #[test]
    fn offsets_are_bounded() {
        let book = FeedbackBook::new(TAU);
        for _ in 0..5_000 {
            book.record_check("org", "m", TaskType::Chat, 0.999, 1.0, true);
        }
        assert_eq!(book.offset("org", "m", TaskType::Chat), MIN_OFFSET);
        let book = FeedbackBook::new(TAU);
        for _ in 0..50_000 {
            book.record_check("org", "m", TaskType::Chat, 0.5, 1.0, false);
        }
        assert!(book.offset("org", "m", TaskType::Chat) <= MAX_OFFSET);
    }
}
