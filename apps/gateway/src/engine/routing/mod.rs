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
