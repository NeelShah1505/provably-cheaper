//! Routing v2: task-aware, quality-floored, cascade routing.
//!
//! The legacy router (`engine::router`) maps a complexity band to a price tier and picks
//! the cheapest model at or below it. The audit found that this cannot express "preserve
//! quality": the tier label is the only quality signal, the modes collapse into each other,
//! nothing checks an answer, and nothing measures whether routing was right (audit §7.1,
//! A-017, A-018, A-024, A-025, A-027, A-028). Routing v2 is rebuilt around one comparison —
//! predicted acceptance of each model on *this* request — and is measured end to end by the
//! offline eval in `apps/eval` against the legacy router, passthrough and always-best.
//!
//! The pieces, in pipeline order:
//!
//! 1. [`profile`] — what is being asked: task type, estimated difficulty with its
//!    uncertainty, capabilities, criticality, expected answer length.
//! 2. [`registry`] — what each model is good at, per task, joined with live prices.
//! 3. [`planner`] — the cheapest model within the objective's tolerance of the reference,
//!    an optional cheaper first attempt (cascade) when failures are detectable, an
//!    escalation ladder, and error fallbacks that never silently drop below the bar.
//! 4. [`checks`] — deterministic output checks that trigger escalation.
//! 5. [`health`] — per-credential circuit breakers fed by provider-side errors only, with
//!    expiring probe leases and jittered backoff.
//! 6. [`feedback`] — per-organisation ability corrections learned online from observable
//!    outcome signals (checks, regret, explicit feedback).
//!
//! Everything here is synchronous and allocation-light: planning a request is a scan over
//! the price table with no I/O, so it adds microseconds, not milliseconds, to the hot path.

pub mod checks;
pub mod feedback;
pub mod health;
pub mod planner;
pub mod profile;
pub mod registry;
#[cfg(test)]
mod live_probe;

pub use checks::{assess, CheckFailure, ResponseView};
pub use feedback::{AbilityAdjuster, FeedbackBook};
pub use health::{Admission, CallOutcome, HealthBook};
pub use planner::{plan, Affinity, Mode, Objective, PlanError, PlanInput, PlannedModel, RoutePlan};
pub use profile::{analyze, DifficultyModel, Features, ProfileHints, TaskProfile, TaskType};
pub use registry::Registry;

/// Routing v2's process-wide state on the request path: the registry and difficulty model
/// it plans with, and the health and feedback it learns.
///
/// One per process, shared through `AppState`. Health and feedback are in memory, per
/// replica, exactly as the offline eval runs them: a replica that restarts relearns its
/// breakers within one open interval, and feedback offsets are shrunk toward zero until
/// evidence accumulates (see [`feedback`]), so losing them costs a little routing
/// precision, never correctness.
pub struct RoutingEngine {
    pub registry: Registry,
    pub difficulty_model: &'static DifficultyModel,
    /// Per `(provider, credential scope)` circuit breakers. The scope is `byok:<org_id>`
    /// when the organisation's own key is used and `pool` for the deployment's keys, so one
    /// tenant's revoked key or exhausted quota never takes a provider away from another
    /// (audit A-018).
    pub health: HealthBook,
    pub feedback: FeedbackBook,
}

impl RoutingEngine {
    /// An engine around `registry`, with fresh health and feedback.
    pub fn new(registry: Registry) -> RoutingEngine {
        let difficulty_model = DifficultyModel::embedded();
        // The feedback book learns on the same logistic scale the planner predicts with,
        // as the offline eval does (`apps/eval/src/routing/v2.rs`).
        let tau = planner::effective_sharpness(registry.sharpness, difficulty_model.residual_sd);
        RoutingEngine {
            registry,
            difficulty_model,
            health: HealthBook::new(),
            feedback: FeedbackBook::new(tau),
        }
    }

    /// The engine for a running gateway: the registry from `AEGIS_MODEL_PROFILES_PATH`, or
    /// the compiled-in one. An unreadable or invalid profiles file is an error, so the
    /// process refuses to start rather than routing on nonsense.
    pub fn load() -> anyhow::Result<RoutingEngine> {
        Ok(RoutingEngine::new(Registry::load()?))
    }

    /// The engine with the compiled-in registry. Tests and tools.
    pub fn embedded() -> RoutingEngine {
        RoutingEngine::new(Registry::embedded())
    }
}

impl Default for RoutingEngine {
    fn default() -> Self {
        RoutingEngine::embedded()
    }
}
