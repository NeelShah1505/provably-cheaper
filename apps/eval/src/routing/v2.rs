//! Routing v2 under test, driven through the gateway's real planner, output checks, health
//! book and feedback book (`aegis_gateway::engine::routing`).
//!
//! What it may use is exactly what the gateway would have in production: the request, the
//! price table, the registry, its own health and feedback state. It never sees an item's
//! latent difficulty, its true task label, whether an answer was really acceptable, or the
//! simulator's world model. Feedback comes only from signals production can observe: an
//! output check rejecting an answer, and the user re-asking (regret).

use super::dataset::Item;
use super::sim::{Candidate, Decision, Env, Mode, Outcome, SimResponse, Strategy, Verdict};
use aegis_gateway::engine::routing::{
    self, checks, AbilityAdjuster, CallOutcome, DifficultyModel, FeedbackBook, HealthBook,
    Objective, PlanInput, PlannedModel, Registry, ResponseView, RoutePlan,
};
use aegis_gateway::metering::pricing::ModelPricing;
use std::time::{Duration, Instant};

/// The credential scope of the evaluated organisation (one org, BYOK keys).
const SCOPE: &str = "org";

/// Knobs for ablations.
#[derive(Debug, Clone)]
pub struct V2Config {
    pub label: String,
    pub cascade: bool,
    pub feedback: bool,
    pub registry: Registry,
    pub difficulty_model: DifficultyModel,
    /// Diagnostic only: give the planner each item's labelled difficulty, to bound what a
    /// perfect difficulty estimate would be worth. Never a deployable strategy.
    pub oracle_difficulty: bool,
    /// Pass each item's critical label as an explicit hint — what the gateway sees when the
    /// caller sets the `x-aegis-critical` header or a policy marks the traffic critical.
    pub explicit_critical: bool,
    /// Override the mode preset's tolerance (tuning only).
    pub epsilon: Option<f64>,
    /// Per-item cross-fitted difficulty models (tuning on the train split only).
    pub fold_models: Option<std::sync::Arc<std::collections::HashMap<String, DifficultyModel>>>,
}

/// The embedded registry with seeded Gaussian noise of `sigma` added to every model's
/// prior on every task: what routing does when the registry is wrong in ways nobody told it.
pub fn noisy_registry(sigma: f64, seed: u64) -> Registry {
    let mut registry = Registry::embedded();
    let seed = seed.to_string();
    for (model, profile) in registry.profiles_mut() {
        for task in routing::TaskType::ALL {
            let noise = crate::util::Rng::keyed(&["prior-noise", &seed, model, task.as_str()])
                .normal()
                * sigma;
            *profile
                .tasks
                .entry(task.as_str().to_string())
                .or_insert(0.0) += noise;
        }
    }
    registry
}

impl V2Config {
    pub fn standard() -> V2Config {
        V2Config {
            label: "v2".into(),
            cascade: true,
            feedback: true,
            registry: Registry::embedded(),
            difficulty_model: DifficultyModel::embedded().clone(),
            oracle_difficulty: false,
            explicit_critical: false,
            epsilon: None,
            fold_models: None,
        }
    }
}

pub struct V2 {
    config: V2Config,
    health: HealthBook,
    feedback: FeedbackBook,
    /// Virtual clock: one second per request, so breaker timings are deterministic.
    epoch: Instant,
    tick: u64,
    last_plan: Option<RoutePlan>,
}

impl V2 {
    pub fn new(config: V2Config) -> V2 {
        let tau = routing::planner::effective_sharpness(
            config.registry.sharpness,
            config.difficulty_model.residual_sd,
        );
        V2 {
            config,
            health: HealthBook::new(),
            feedback: FeedbackBook::new(tau),
            epoch: Instant::now(),
            tick: 0,
            last_plan: None,
        }
    }

    fn now(&self) -> Instant {
        self.epoch + Duration::from_secs(self.tick)
    }

    fn planned_p(&self, model: &str) -> Option<f64> {
        let plan = self.last_plan.as_ref()?;
        std::iter::once(&plan.primary)
            .chain(&plan.escalation)
            .chain(&plan.fallbacks)
            .find(|m| m.model_id == model)
            .map(|m| m.p_accept)
    }
}

fn candidate(m: &PlannedModel) -> Candidate {
    Candidate {
        model: m.model_id.clone(),
        provider: m.provider.clone(),
    }
}

impl Strategy for V2 {
    fn name(&self) -> String {
        self.config.label.clone()
    }

    fn decide(&mut self, item: &Item, env: &Env) -> anyhow::Result<Decision> {
        self.tick += 1;
        let now = self.now();
        let mut objective = Objective::preset(match env.mode {
            Mode::Quality => routing::Mode::Quality,
            Mode::Balanced => routing::Mode::Balanced,
            Mode::Economy => routing::Mode::Economy,
        });
        objective.cascade = self.config.cascade;
        if let Some(epsilon) = self.config.epsilon {
            objective.epsilon = epsilon;
        }
        let difficulty_model = self
            .config
            .fold_models
            .as_ref()
            .and_then(|models| models.get(&item.id))
            .unwrap_or(&self.config.difficulty_model);

        let health = &self.health;
        let eligible = |m: &ModelPricing| {
            env.configured.contains(&m.provider) && health.is_available(&m.provider, SCOPE, now)
        };
        let scoped = self.feedback.for_scope(SCOPE);
        let plan = routing::plan(&PlanInput {
            request: &item.request,
            objective,
            pricing: env.pricing,
            registry: &self.config.registry,
            difficulty_model,
            eligible: &eligible,
            feedback: if self.config.feedback {
                Some(&scoped as &dyn AbilityAdjuster)
            } else {
                None
            },
            critical_hint: self.config.explicit_critical && item.critical,
            affinity: None,
            difficulty_hint: self.config.oracle_difficulty.then_some(item.difficulty),
        })
        .map_err(|e| anyhow::anyhow!("{}: no plan ({e:?})", item.id))?;

        let decision = Decision {
            primary: candidate(&plan.primary),
            on_error: plan.fallbacks.iter().map(candidate).collect(),
            escalation: plan.escalation.iter().map(candidate).collect(),
            retries_per_candidate: 1,
            check_quality: true,
        };
        self.last_plan = Some(plan);
        Ok(decision)
    }

    fn assess(&self, item: &Item, response: &SimResponse) -> Verdict {
        let Some(plan) = &self.last_plan else {
            return Verdict::Accept;
        };
        let view = ResponseView {
            content: &response.content,
            finish_reason: response.finish_reason.as_deref(),
            tool_calls: response.tool_calls.as_ref(),
        };
        match checks::assess(&item.request, &plan.profile, &view, item.request.stream) {
            Some(_) => Verdict::Escalate,
            None => Verdict::Accept,
        }
    }

    fn observe(&mut self, item: &Item, outcome: &Outcome, _env: &Env) {
        let now = self.now();
        for attempt in &outcome.attempts {
            let result = match attempt.result.as_str() {
                "down" | "transient" => CallOutcome::ProviderError,
                _ => CallOutcome::Success,
            };
            self.health.record(&attempt.provider, SCOPE, result, now);
        }
        if !self.config.feedback {
            return;
        }
        let Some(plan) = &self.last_plan else {
            return;
        };
        let task = plan.profile.task;
        let detectable = self
            .config
            .registry
            .task_prior(task)
            .detectable_failure_share;
        for attempt in &outcome.attempts {
            let Some(p) = self.planned_p(&attempt.model) else {
                continue;
            };
            match attempt.result.as_str() {
                "rejected" => {
                    self.feedback
                        .record_check(SCOPE, &attempt.model, task, p, detectable, true)
                }
                "ok" => {
                    self.feedback
                        .record_check(SCOPE, &attempt.model, task, p, detectable, false);
                    self.feedback.record_served(
                        SCOPE,
                        &attempt.model,
                        task,
                        p,
                        detectable,
                        outcome.regret,
                    );
                }
                _ => {}
            }
        }
        let _ = item;
    }
}
