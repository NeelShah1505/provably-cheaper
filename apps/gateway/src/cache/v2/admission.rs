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
    let (Some(cached), Some(serving)) = (pricing.get(cached_model), pricing.get(serving_model))
    else {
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
}
