//! Checks every inference request passes before it is priced, routed or sent anywhere.
//!
//! Shared by `/v1/chat/completions` and `/v1/messages`, streaming and not, so neither
//! surface can be the one that lets a request through. Both checks are the caller's
//! problem, decided from the request alone: no budget is reserved, no provider is called
//! and no circuit breaker hears about them.

use crate::error::{AegisError, Result};
use crate::metering::pricing::{PricingTable, RETIRED_MODEL_IDS};
use crate::middleware::auth::AuthContext;
use crate::types::NormalizedRequest;
use crate::AppState;

/// Models their provider has stopped serving, with the replacement the provider names.
///
/// Live QA (requests 240, 242, 243, 250) sent these upstream and got 404 `provider_error`:
/// Google answers "no longer available … use models/gemini-3.1-pro-preview" (and
/// 3.8 Flash, 3.5 Flash-Lite for the other two); OpenAI answers "`gpt-4-turbo` has been
/// deprecated" without naming one, so neither does this table. The catalogue marks the
/// Gemini ones inactive too (migration 0026, [`RETIRED_MODEL_IDS`]); this table also covers
/// a catalogue that has not caught up.
const RETIRED_MODELS: &[(&str, &[&str], Option<&str>)] = &[
    (
        "gemini-2.5-pro",
        &["google", "vertex"],
        Some("google/gemini-3.1-pro-preview"),
    ),
    (
        "gemini-2.5-flash",
        &["google", "vertex"],
        Some("google/gemini-3.8-flash"),
    ),
    (
        "gemini-2.5-flash-lite",
        &["google", "vertex"],
        Some("google/gemini-3.5-flash-lite"),
    ),
    ("gpt-4-turbo", &["openai"], None),
];

/// Validate a parsed request and refuse a retired model. Run right after parsing, before
/// the token clamp and the budget reservation.
pub(crate) async fn check_request(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    path: &str,
) -> Result<()> {
    request.validate().map_err(AegisError::BadRequest)?;
    if let Some(error) = retired_model_error(&state.pricing(), &request.model) {
        crate::routes::openai_compat::record_rejection_for_model(
            state,
            auth,
            &request.model,
            path,
            410,
            error.error_type(),
        )
        .await;
        return Err(error);
    }
    Ok(())
}

/// The `410 model_retired` refusal for a model nobody serves any more, if it is one
/// (LQ-036).
///
/// Sending it upstream bought a 404 `provider_error` after a full round trip; the gateway
/// already knew. Retired means: listed above for the model's own provider (or with no
/// provider prefix), in [`RETIRED_MODEL_IDS`], or an inactive catalogue row — the
/// catalogue only ever deactivates retired models, which stay priced for old records.
pub fn retired_model_error(pricing: &PricingTable, model: &str) -> Option<AegisError> {
    let (prefix, bare) = match model.split_once('/') {
        Some((prefix, bare)) => (Some(prefix), bare),
        None => (None, model),
    };
    let listed = RETIRED_MODELS
        .iter()
        .find(|(id, providers, _)| *id == bare && prefix.is_none_or(|p| providers.contains(&p)));
    let catalogued_inactive = pricing.get(model).is_some_and(|m| !m.is_active);
    if listed.is_none() && !catalogued_inactive && !RETIRED_MODEL_IDS.contains(&model) {
        return None;
    }
    Some(AegisError::ModelRetired {
        model: model.to_string(),
        replacement: listed
            .and_then(|(_, _, replacement)| *replacement)
            .map(str::to_string),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lq036_provider_retired_models_are_refused_with_their_replacement() {
        let pricing = PricingTable::with_seed_data();
        for (model, replacement) in [
            (
                "google/gemini-2.5-pro",
                Some("google/gemini-3.1-pro-preview"),
            ),
            ("gemini-2.5-flash", Some("google/gemini-3.8-flash")),
            (
                "google/gemini-2.5-flash-lite",
                Some("google/gemini-3.5-flash-lite"),
            ),
            (
                "vertex/gemini-2.5-pro",
                Some("google/gemini-3.1-pro-preview"),
            ),
            ("openai/gpt-4-turbo", None),
            ("gpt-4-turbo", None),
        ] {
            let error = retired_model_error(&pricing, model).expect(model);
            assert_eq!(error.status(), axum::http::StatusCode::GONE, "{model}");
            assert_eq!(error.error_type(), "model_retired");
            match (&error, replacement) {
                (AegisError::ModelRetired { replacement: r, .. }, expected) => {
                    assert_eq!(r.as_deref(), expected, "{model}")
                }
                other => panic!("{other:?}"),
            }
            let message = error.to_string();
            assert!(message.contains(model), "{message}");
            if let Some(replacement) = replacement {
                assert!(message.contains(replacement), "{message}");
            }
        }
    }

    #[test]
    fn current_models_virtual_models_and_other_vendors_are_not_refused() {
        let pricing = PricingTable::with_seed_data();
        for model in [
            "google/gemini-3.8-flash",
            "openai/gpt-4o-mini",
            "anthropic/claude-haiku-5-5",
            "auto",
            "nosuch/model-x",
            // OpenRouter serves its own catalogue; another vendor's retirement is not ours
            // to decide for it.
            "openrouter/openai/gpt-4-turbo",
        ] {
            assert!(retired_model_error(&pricing, model).is_none(), "{model}");
        }
    }

    #[test]
    fn an_inactive_catalogue_row_is_refused_even_when_no_table_lists_it() {
        let mut pricing = PricingTable::with_seed_data();
        let mut row = pricing.get("openai/gpt-4o-mini").unwrap().clone();
        row.model_id = "openai/gpt-0-legacy".into();
        row.is_active = false;
        pricing.insert(row);
        let error = retired_model_error(&pricing, "openai/gpt-0-legacy").unwrap();
        assert_eq!(error.error_type(), "model_retired");
        assert!(error.to_string().contains("GET /v1/models"), "{error}");
    }
}
