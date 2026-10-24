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
//! about is invisible — so raw failure counts would flatter every model. Instead each
//! observation is compared with what the planner *expected* to observe given its own
//! predicted acceptance, and the correction is the ratio of observed to expected negative
//! signals, the standardised-incidence-ratio idea: a model failing twice as often as
//! predicted gets its predicted failure probability doubled. Ratios are shrunk toward 1
//! with a prior of a few expected events, and each organisation's ratio is shrunk toward
//! the deployment-wide one, so a handful of requests cannot swing routing and a small
//! tenant still benefits from everyone's evidence. A sudden regression (a provider ships a
//! worse model under the same name) shows up as a ratio well above 1 within tens of
//! requests.

use super::profile::TaskType;
use std::collections::HashMap;
use std::sync::RwLock;

/// Applies learned corrections when the planner predicts acceptance.
pub trait FailureAdjuster {
    /// Multiplier on the predicted failure probability for `model` on `task`.
    fn failure_multiplier(&self, model: &str, task: TaskType) -> f64;
}

/// Pseudo-count of expected negative signals behind the prior ratio of 1.
const PRIOR_EVENTS: f64 = 3.0;
const MIN_MULTIPLIER: f64 = 0.25;
const MAX_MULTIPLIER: f64 = 8.0;

/// Share of undetectable failures the regret signal catches (users re-ask about roughly
/// one in three bad answers). A prior; it only scales how much each observation weighs.
pub const REGRET_CAPTURE: f64 = 0.3;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Tally {
    expected: f64,
    observed: f64,
    events: u64,
}

const GLOBAL: &str = "*";

/// Outcome tallies by (scope, model, task). Scope is usually the organisation id.
#[derive(Debug, Default)]
pub struct FeedbackBook {
    tallies: RwLock<HashMap<(String, String, TaskType), Tally>>,
}

impl FeedbackBook {
    pub fn new() -> FeedbackBook {
        FeedbackBook::default()
    }

    fn add(&self, scope: &str, model: &str, task: TaskType, expected: f64, negative: bool) {
        let mut tallies = self.tallies.write().unwrap_or_else(|e| e.into_inner());
        for key in [scope, GLOBAL] {
            let tally = tallies
                .entry((key.to_string(), model.to_string(), task))
                .or_default();
            tally.expected += expected;
            tally.observed += if negative { 1.0 } else { 0.0 };
            tally.events += 1;
            if scope == GLOBAL {
                break;
            }
        }
    }

    /// An output check ran on `model`'s answer. With predicted acceptance `p` and a
    /// detectable-failure share `detectable`, a rejection was expected with probability
    /// `(1 − p) · detectable`.
    pub fn record_check(
        &self,
        scope: &str,
        model: &str,
        task: TaskType,
        p: f64,
        detectable: f64,
        rejected: bool,
    ) {
        self.add(scope, model, task, (1.0 - p) * detectable, rejected);
    }

    /// An answer that passed its checks was served; `regret` says whether the user re-asked.
    /// Only undetectable failures can remain, and the regret signal catches a share of them.
    pub fn record_served(
        &self,
        scope: &str,
        model: &str,
        task: TaskType,
        p: f64,
        detectable: f64,
        regret: bool,
    ) {
        self.add(
            scope,
            model,
            task,
            (1.0 - p) * (1.0 - detectable) * REGRET_CAPTURE,
            regret,
        );
    }

    /// Explicit feedback on a served answer (thumbs down = negative). Always observed, so
    /// the expectation is the full predicted failure probability.
    pub fn record_explicit(
        &self,
        scope: &str,
        model: &str,
        task: TaskType,
        p: f64,
        negative: bool,
    ) {
        self.add(scope, model, task, 1.0 - p, negative);
    }

    fn tally(&self, scope: &str, model: &str, task: TaskType) -> Tally {
        self.tallies
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(scope.to_string(), model.to_string(), task))
            .copied()
            .unwrap_or_default()
    }

    /// The shrunk failure-rate ratio for `scope`.
    pub fn multiplier(&self, scope: &str, model: &str, task: TaskType) -> f64 {
        let global = self.tally(GLOBAL, model, task);
        let global_ratio = (global.observed + PRIOR_EVENTS) / (global.expected + PRIOR_EVENTS);
        let ratio = if scope == GLOBAL {
            global_ratio
        } else {
            let own = self.tally(scope, model, task);
            (own.observed + PRIOR_EVENTS * global_ratio) / (own.expected + PRIOR_EVENTS)
        };
        ratio.clamp(MIN_MULTIPLIER, MAX_MULTIPLIER)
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

impl FailureAdjuster for ScopedFeedback<'_> {
    fn failure_multiplier(&self, model: &str, task: TaskType) -> f64 {
        self.book.multiplier(self.scope, model, task)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_evidence_means_no_correction() {
        let book = FeedbackBook::new();
        assert_eq!(book.multiplier("org", "m", TaskType::Coding), 1.0);
    }

    #[test]
    fn failing_as_predicted_keeps_the_prior() {
        let book = FeedbackBook::new();
        // p = 0.8, detectable 0.5: one rejection expected per 10 answers.
        for i in 0..200 {
            book.record_check("org", "m", TaskType::Coding, 0.8, 0.5, i % 10 == 0);
        }
        let k = book.multiplier("org", "m", TaskType::Coding);
        assert!((k - 1.0).abs() < 0.1, "{k}");
    }

    #[test]
    fn a_regression_is_detected_within_tens_of_requests() {
        let book = FeedbackBook::new();
        // Predicted 95% acceptable; actually failing a third of the time, half detectably.
        for i in 0..40 {
            book.record_check("org", "m", TaskType::Extraction, 0.95, 0.5, i % 6 == 0);
        }
        let k = book.multiplier("org", "m", TaskType::Extraction);
        assert!(k > 3.0, "{k}");
    }

    #[test]
    fn a_small_tenant_borrows_the_deployment_wide_evidence() {
        let book = FeedbackBook::new();
        for i in 0..300 {
            book.record_check("big", "m", TaskType::Math, 0.9, 0.5, i % 5 == 0);
        }
        // "small" has seen nothing, yet inherits the regression the big tenant observed.
        let small = book.multiplier("small", "m", TaskType::Math);
        assert!(small > 2.0, "{small}");
        // And its own clean history pulls it back toward its own reality.
        for _ in 0..400 {
            book.record_check("small", "m", TaskType::Math, 0.9, 0.5, false);
        }
        assert!(book.multiplier("small", "m", TaskType::Math) < small);
    }

    #[test]
    fn corrections_are_bounded() {
        let book = FeedbackBook::new();
        for _ in 0..1000 {
            book.record_check("org", "m", TaskType::Chat, 0.999, 1.0, true);
        }
        assert_eq!(book.multiplier("org", "m", TaskType::Chat), MAX_MULTIPLIER);
    }
}
