//! Which answers enter the cache, and which cached answers may serve which callers.
//!
//! **Poisoning protection (audit A-011).** The legacy cache stored any successful
//! response — truncated (`finish_reason: length`), refused, empty, served by a degraded
//! fallback — and the streaming path defaulted a missing finish reason to `stop`, so a
//! cut-off stream was cached as complete. An answer is stored here only if it finished
//! normally, says something, is not a refusal, passed routing v2's output checks, and came
//! from the routing decision rather than an emergency fallback.
//!
//! **Quality admission (A-009).** The key holds the requested model, not the quality of the
//! model that actually answered, so an answer that economy routing produced on a nano model
//! was served to a later `passthrough` caller who asked for no downgrade. A cached answer may
//! serve a request only if the model that produced it is at least as able, on this task, as
//! the model the request would have been served by.

use crate::engine::routing::checks::{assess, ResponseView};
use crate::engine::routing::profile::{TaskProfile, TaskType};
use crate::engine::routing::registry::Registry;
use crate::metering::pricing::PricingTable;
use crate::types::NormalizedRequest;

/// Why an answer is not stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    Unfinished,
    Failed,
    Fallback,
}

/// Decide whether an answer may be stored.
pub fn admit(
    request: &NormalizedRequest,
    profile: &TaskProfile,
    response: &ResponseView,
    via_fallback: bool,
) -> Result<(), Reject> {
    if via_fallback {
        return Err(Reject::Fallback);
    }
    // A missing finish reason is unknown, not "stop": a stream that never reported one may
    // have been cut off.
    if !matches!(
        response.finish_reason,
        Some("stop") | Some("end_turn") | Some("tool_calls") | Some("tool_use")
    ) {
        return Err(Reject::Unfinished);
    }
    if assess(request, profile, response, false).is_some() {
        return Err(Reject::Failed);
    }
    Ok(())
}

/// Tolerance when comparing abilities: profiles are coarse, and equal-tier models should be
/// interchangeable.
const ABILITY_TOLERANCE: f64 = 0.01;

/// May an answer produced by `cached_model` serve a request that would be served by
/// `serving_model`? Unknown models only serve requests for themselves.
pub fn serves(
    registry: &Registry,
    pricing: &PricingTable,
    task: TaskType,
    cached_model: &str,
    serving_model: &str,
) -> bool {
    if cached_model == serving_model {
        return true;
    }
    // `billing_row`, not `get`: a dated snapshot id has no row of its own under its own
    // name, so `get` returned None and the entry was rejected as an ability mismatch —
    // an answer from `claude-haiku-4-5-20251001` could never serve a request planned onto
    // `claude-haiku-4-5`, or the reverse. Pure hit-rate loss, and it was counted as
    // `admission_rejections_total{reason="ability"}`, which reads as a correctness
    // rejection. Same reason the billing path moved to `billing_row` (pipeline_v2.rs's
    // `served_pricing`; track R review round 3).
    let (Some(cached), Some(serving)) = (
        pricing.billing_row(cached_model),
        pricing.billing_row(serving_model),
    ) else {
        return false;
    };
    let a = registry.ability(cached, task, 0);
    let b = registry.ability(serving, task, 0);
    a.profiled && b.profiled && a.quality + ABILITY_TOLERANCE >= b.quality
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::routing::profile::{analyze, DifficultyModel, ProfileHints};

    fn view<'a>(content: &'a str, finish: Option<&'a str>) -> ResponseView<'a> {
        ResponseView {
            content,
            finish_reason: finish,
            tool_calls: None,
        }
    }

    #[test]
    fn only_complete_successful_answers_are_stored() {
        let request = NormalizedRequest::simple("auto", "What is the capital of Australia?");
        let profile = analyze(
            &request,
            DifficultyModel::embedded(),
            ProfileHints::default(),
        );
        assert_eq!(
            admit(&request, &profile, &view("Canberra.", Some("stop")), false),
            Ok(())
        );
        assert_eq!(
            admit(&request, &profile, &view("Canberra.", None), false),
            Err(Reject::Unfinished),
            "a stream with no finish reason may have been cut off (A-011)"
        );
        assert_eq!(
            admit(&request, &profile, &view("Canb", Some("length")), false),
            Err(Reject::Unfinished)
        );
        assert_eq!(
            admit(
                &request,
                &profile,
                &view("I'm sorry, but I can't help with that.", Some("stop")),
                false
            ),
            Err(Reject::Failed)
        );
        assert_eq!(
            admit(&request, &profile, &view("Canberra.", Some("stop")), true),
            Err(Reject::Fallback)
        );
    }

    #[test]
    fn a_stronger_answer_serves_a_cheaper_request_but_not_the_reverse() {
        let registry = Registry::embedded();
        let pricing = PricingTable::with_seed_data();
        let t = TaskType::Coding;
        assert!(serves(
            &registry,
            &pricing,
            t,
            "openai/gpt-5",
            "openai/gpt-5-nano"
        ));
        assert!(!serves(
            &registry,
            &pricing,
            t,
            "openai/gpt-5-nano",
            "anthropic/claude-opus-4-7"
        ));
        assert!(serves(
            &registry,
            &pricing,
            t,
            "mock/unknown",
            "mock/unknown"
        ));
        assert!(!serves(
            &registry,
            &pricing,
            t,
            "mock/unknown",
            "openai/gpt-5-nano"
        ));
    }

    #[test]
    fn a_dated_snapshots_answer_serves_its_base_model_and_the_reverse() {
        // Track R review round 3: `serves` resolved both models with `pricing.get`, which
        // has no row for a dated snapshot id under its own name. So an answer served by
        // `claude-haiku-4-5-20251001` was rejected for a request planned onto
        // `claude-haiku-4-5` — the same model — as an *ability* mismatch, and the
        // provider was called again. `billing_row` resolves the snapshot to its base row,
        // exactly as the billing path does.
        let registry = Registry::embedded();
        let pricing = PricingTable::with_seed_data();
        let base = "anthropic/claude-haiku-4-5";
        let dated = "anthropic/claude-haiku-4-5-20251001";
        assert!(
            pricing.get(dated).is_none() && pricing.billing_row(dated).is_some(),
            "the fixture only means something while the snapshot has no row of its own"
        );
        for task in [TaskType::Coding, TaskType::FactualQa] {
            assert!(serves(&registry, &pricing, task, dated, base), "{task:?}");
            assert!(serves(&registry, &pricing, task, base, dated), "{task:?}");
        }
    }
}
