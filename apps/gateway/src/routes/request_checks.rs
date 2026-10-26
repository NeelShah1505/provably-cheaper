//! Checks every inference request passes before it is priced, routed or sent anywhere.
//!
//! Shared by `/v1/chat/completions` and `/v1/messages`, streaming and not, so neither
//! surface can be the one that lets a request through. Both checks are the caller's
//! problem, decided from the request alone: no budget is reserved, no provider is called
//! and no circuit breaker hears about them.

use crate::error::{AegisError, Result};
use crate::metering::pricing::{is_price_alias, is_retired, PricingTable};
use crate::middleware::auth::AuthContext;
use crate::types::NormalizedRequest;
use crate::AppState;

/// The replacement a provider names for a model it stopped serving, for the refusal's
/// message.
///
/// Live QA (requests 240, 242, 243, 250) sent these upstream and got 404 `provider_error`:
/// Google answers "no longer available … use models/gemini-3.1-pro-preview" (and
/// 3.8 Flash, 3.5 Flash-Lite for the other two); OpenAI answers "`gpt-4-turbo` has been
/// deprecated" without naming one, so neither does this table.
const REPLACEMENTS: &[(&str, &str)] = &[
    ("gemini-2.5-pro", "google/gemini-3.1-pro-preview"),
    ("gemini-2.5-flash", "google/gemini-3.8-flash"),
    ("gemini-2.5-flash-lite", "google/gemini-3.5-flash-lite"),
];

/// Names in [`crate::metering::pricing::RETIRED_MODEL_IDS`] that the provider still
/// answers: Google routes the deprecated ones to a successor and serves the floating
/// `-latest` names. They are listed there so Aegis never offers or chooses them, not
/// because a request for one fails; refusing them would turn a working request into an
/// error (fail safe: when unsure, send it).
const STILL_SERVED: &[&str] = &[
    "gemini-3.7-flash",
    "gemini-3.5-flash",
    "gemini-3-flash-preview",
    "gemini-flash-latest",
    "gemini-pro-latest",
    "gemini-flash-lite-latest",
];

/// Gemini 2.5 on Google AI Studio: restricted to projects that used it before 2026-09-18
/// (LQ-004). The platform's pooled key is a new project and gets a 404; an organisation's
/// own Google key may belong to an existing user, whom Google still serves.
const EXISTING_USERS_ONLY: &[&str] = &[
    "gemini-2.5-pro",
    "gemini-2.5-flash",
    "gemini-2.5-flash-lite",
];

/// Validate a parsed request and refuse a retired model. Run right after parsing, before
/// the token clamp, the budget reservation and routing.
pub(crate) async fn check_request(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    path: &str,
) -> Result<()> {
    request.validate().map_err(AegisError::BadRequest)?;
    let pricing = state.pricing();
    let Some(retirement) = retirement_with_exemptions(
        &pricing,
        &request.model,
        &state.config.retirement_exempt_models,
    ) else {
        return Ok(());
    };
    let refuse = match retirement {
        Retirement::ShutDown => true,
        // Only for the existing-users-only names: one database read and one store read,
        // the same evidence routing uses (`engine::reachability`).
        Retirement::ExistingUsersOnly => {
            let reach =
                crate::routes::openai_compat::load_org_reach(state, auth.org_id, &auth.plan).await;
            !own_google_key_may_serve(&reach, &pricing, &request.model)
        }
    };
    if !refuse {
        return Ok(());
    }
    let error = retired_error(&request.model);
    crate::routes::openai_compat::record_rejection_for_model(
        state,
        auth,
        &request.model,
        path,
        410,
        error.error_type(),
    )
    .await;
    Err(error)
}

/// How a model is retired, when it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Retirement {
    /// Its provider serves it to nobody: refused for everyone.
    ShutDown,
    /// Its provider serves it only to existing users (Gemini 2.5 on AI Studio): refused
    /// unless the organisation calls the provider with a key of its own that has not
    /// been answered "no such model" for it.
    ExistingUsersOnly,
}

/// Whether `model`, as the caller named it, is one its provider retired (LQ-036).
///
/// Sending one upstream bought a 404 `provider_error` after a full round trip; the gateway
/// already knew. Retired means in [`crate::metering::pricing::RETIRED_MODEL_IDS`] (or a
/// dated snapshot of one, [`is_retired`]), except the names Google still answers. An
/// inactive catalogue row alone is not enough: an operator deactivates rows Aegis should
/// not offer (unpriced, Enterprise-only), which their provider may still serve. A name
/// behind an aggregator prefix (`openrouter/openai/gpt-4-turbo`) is the aggregator's
/// catalogue, not ours to retire.
pub fn retirement(pricing: &PricingTable, model: &str) -> Option<Retirement> {
    retirement_with_exemptions(pricing, model, &[])
}

/// [`retirement`], with the operator's `AEGIS_RETIREMENT_EXEMPT` list honoured.
///
/// For most of the ~60 names in [`crate::metering::pricing::RETIRED_MODEL_IDS`] the
/// refusal rests on an offline claim, not on a 404 anyone has seen: live QA proved one
/// only for the Gemini 2.5 names and `gpt-4-turbo`. A single wrong entry therefore turns a
/// model a customer was being served yesterday into a `410 model_retired` today, and
/// without an exemption list the only way back is a code release. With it, it is a config
/// change (CLAUDE.md: fail safe — when unsure, send it).
pub fn retirement_with_exemptions(
    pricing: &PricingTable,
    model: &str,
    exempt: &[String],
) -> Option<Retirement> {
    let bare = model.split_once('/').map_or(model, |(_, bare)| bare);
    if !is_retired(model) || STILL_SERVED.contains(&bare) {
        return None;
    }
    if exempt
        .iter()
        .any(|name| name.eq_ignore_ascii_case(model) || name.eq_ignore_ascii_case(bare))
    {
        return None;
    }
    if pricing
        .get(model)
        .is_some_and(|m| is_price_alias(&m.model_id))
    {
        return None;
    }
    // A dispatch alias exists so that a name no provider serves under its own id is served
    // by one that does (`PricingTable::register_default_aliases`: `claude-3-5-sonnet` ->
    // `anthropic/claude-sonnet-4-5`, `chatgpt-4o-latest` -> `openai/gpt-4o`). Those retired
    // spellings are in RETIRED_MODEL_IDS precisely because the provider dropped them, so
    // refusing here would 410 a request the gateway is built to answer, before routing ever
    // applies the alias. Refuse only when the alias leads nowhere live.
    if pricing
        .resolve(model)
        .filter(|canonical| !canonical.eq_ignore_ascii_case(model))
        .and_then(|canonical| pricing.get_active(canonical))
        .is_some_and(|target| !is_retired(&target.model_id))
    {
        return None;
    }
    let ai_studio = !model.starts_with("vertex/");
    if ai_studio && EXISTING_USERS_ONLY.contains(&bare) {
        return Some(Retirement::ExistingUsersOnly);
    }
    Some(Retirement::ShutDown)
}

/// Whether the organisation calls Google with its own key and that key has not been
/// answered "no such model" for `model` in the last day (`reachability::Unavailable`).
fn own_google_key_may_serve(
    reach: &crate::routes::openai_compat::OrgReach,
    pricing: &PricingTable,
    model: &str,
) -> bool {
    // An unknown reach is not a known-pooled reach: the credentials lookup did not answer
    // (no database, or a failed query), so whether the org has its own Google key is not
    // known and the request goes upstream, where a 404 decides. Refusing here would turn a
    // Postgres hiccup into a 410 naming a replacement the caller never asked for.
    if !reach.credentials_known {
        return true;
    }
    let byok_google = reach.scope.starts_with("byok:")
        && reach
            .configured_providers
            .as_ref()
            .is_some_and(|providers| providers.contains("google"));
    if !byok_google {
        return false;
    }
    let learned_unavailable = pricing.get(model).is_some_and(|row| {
        reach.evidence.unavailable.contains(&row.model_id)
            || reach
                .evidence
                .unavailable
                .contains(&crate::engine::reachability::availability_id(row, pricing))
    });
    !learned_unavailable
}

/// The `410 model_retired` refusal, naming the replacement where one is known.
pub fn retired_error(model: &str) -> AegisError {
    let bare = model.split_once('/').map_or(model, |(_, bare)| bare);
    AegisError::ModelRetired {
        model: model.to_string(),
        replacement: REPLACEMENTS
            .iter()
            .find(|(id, _)| *id == bare)
            .map(|(_, replacement)| replacement.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::openai_compat::OrgReach;

    /// For most retired names the refusal rests on an offline claim, so a wrong entry
    /// must be undoable by an operator without a code release (round-2 review).
    #[test]
    fn lq036_an_operator_can_exempt_a_name_from_the_retirement_refusal() {
        let pricing = PricingTable::with_seed_data();
        assert_eq!(
            retirement(&pricing, "openai/gpt-4-turbo"),
            Some(Retirement::ShutDown)
        );
        // Either spelling the operator wrote in AEGIS_RETIREMENT_EXEMPT, case-insensitive.
        for exempt in ["openai/gpt-4-turbo", "gpt-4-turbo", "GPT-4-Turbo"] {
            assert_eq!(
                retirement_with_exemptions(&pricing, "openai/gpt-4-turbo", &[exempt.to_string()]),
                None,
                "{exempt}"
            );
        }
        // An unrelated exemption changes nothing.
        assert_eq!(
            retirement_with_exemptions(
                &pricing,
                "openai/gpt-4-turbo",
                &["google/gemini-2.5-pro".to_string()]
            ),
            Some(Retirement::ShutDown)
        );
    }

    #[test]
    fn lq036_shut_down_models_are_refused_with_their_replacement() {
        let pricing = PricingTable::with_seed_data();
        for (model, replacement) in [
            (
                "vertex/gemini-2.5-pro",
                Some("google/gemini-3.1-pro-preview"),
            ),
            ("openai/gpt-4-turbo", None),
            ("gpt-4-turbo", None),
            // A dated snapshot of a retired model is retired with it.
            ("openai/gpt-4-turbo-2024-04-09", None),
            ("anthropic/claude-3-5-sonnet-20241022", None),
            ("google/gemini-2.0-flash", None),
        ] {
            assert_eq!(
                retirement(&pricing, model),
                Some(Retirement::ShutDown),
                "{model}"
            );
            let error = retired_error(model);
            assert_eq!(error.status(), axum::http::StatusCode::GONE, "{model}");
            assert_eq!(error.error_type(), "model_retired");
            match &error {
                AegisError::ModelRetired { replacement: r, .. } => {
                    assert_eq!(r.as_deref(), replacement, "{model}")
                }
                other => panic!("{other:?}"),
            }
            let message = error.to_string();
            assert!(message.contains(model), "{message}");
            match replacement {
                Some(replacement) => assert!(message.contains(replacement), "{message}"),
                None => assert!(message.contains("GET /v1/models"), "{message}"),
            }
        }
    }

    #[test]
    fn lq036_gemini_2_5_on_ai_studio_is_existing_users_only_and_names_its_successor() {
        let pricing = PricingTable::with_seed_data();
        for (model, replacement) in [
            ("google/gemini-2.5-pro", "google/gemini-3.1-pro-preview"),
            ("gemini-2.5-flash", "google/gemini-3.8-flash"),
            (
                "google/gemini-2.5-flash-lite",
                "google/gemini-3.5-flash-lite",
            ),
        ] {
            assert_eq!(
                retirement(&pricing, model),
                Some(Retirement::ExistingUsersOnly),
                "{model}"
            );
            assert!(retired_error(model).to_string().contains(replacement));
        }
    }

    #[test]
    fn current_models_virtual_models_and_still_served_names_are_not_refused() {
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
            // In RETIRED_MODEL_IDS so Aegis never offers them, but Google still answers
            // them (deprecated names routed to a successor, floating aliases).
            "google/gemini-3.7-flash",
            "gemini-flash-latest",
            "google/gemini-pro-latest",
            "google/gemini-3-flash-preview",
            // Retired spellings that exist as DISPATCH aliases: the gateway answers them on
            // a model the provider does serve, so refusing here would break a request it is
            // built to answer (review of this track, round 3).
            "claude-3-5-sonnet",
            "chatgpt-4o-latest",
        ] {
            assert_eq!(retirement(&pricing, model), None, "{model}");
        }
    }

    /// Every alias the seed registers must either be refused for a reason that still holds
    /// or lead to a live model — otherwise a name the catalogue resolves answers 410.
    #[test]
    fn no_seed_alias_is_refused_while_it_still_resolves_to_a_live_model() {
        let pricing = PricingTable::with_seed_data();
        for alias in pricing.alias_names() {
            let Some(target) = pricing.resolve(&alias).map(str::to_string) else {
                continue;
            };
            if target.eq_ignore_ascii_case(&alias) {
                continue;
            }
            let leads_somewhere_live = pricing
                .get_active(&target)
                .is_some_and(|row| !crate::metering::pricing::is_retired(&row.model_id));
            if leads_somewhere_live {
                assert_eq!(
                    retirement(&pricing, &alias),
                    None,
                    "{alias} resolves to the live model {target} but is refused"
                );
            }
        }
    }

    #[test]
    fn an_inactive_catalogue_row_that_is_not_retired_is_left_to_the_router() {
        // An operator deactivates rows Aegis should not offer; the provider may still
        // serve them, so the refusal must not guess.
        let mut pricing = PricingTable::with_seed_data();
        let mut row = pricing.get("openai/gpt-4o-mini").unwrap().clone();
        row.model_id = "openai/gpt-0-internal".into();
        row.is_active = false;
        pricing.insert(row);
        assert_eq!(retirement(&pricing, "openai/gpt-0-internal"), None);
    }

    fn reach(scope: &str, providers: &[&str], unavailable: &[&str]) -> OrgReach {
        let mut reach = OrgReach {
            scope: scope.to_string(),
            configured_providers: Some(providers.iter().map(|p| p.to_string()).collect()),
            credentials_known: true,
            ..OrgReach::default()
        };
        reach.evidence.unavailable = unavailable.iter().map(|m| m.to_string()).collect();
        reach
    }

    #[test]
    fn gemini_2_5_is_sent_only_on_an_organisations_own_google_key_not_learned_unavailable() {
        let pricing = PricingTable::with_seed_data();
        let model = "google/gemini-2.5-flash";
        // The pooled key is a new Google project: always a 404 (LQ-004).
        assert!(!own_google_key_may_serve(
            &reach("pool", &["google", "openai"], &[]),
            &pricing,
            model
        ));
        // Own keys, but none for Google.
        assert!(!own_google_key_may_serve(
            &reach("byok:org", &["openai"], &[]),
            &pricing,
            model
        ));
        // Own Google key: may be an existing user.
        assert!(own_google_key_may_serve(
            &reach("byok:org", &["google"], &[]),
            &pricing,
            model
        ));
        // ... until Google answered "no such model" for it on that key.
        assert!(!own_google_key_may_serve(
            &reach("byok:org", &["google"], &["google/gemini-2.5-flash"]),
            &pricing,
            model
        ));
        // The credentials lookup did not answer (no database, or a failed query): the
        // reach is unknown, so the request is not refused — the upstream 404 decides.
        let mut unknown = reach("pool", &[], &[]);
        unknown.credentials_known = false;
        assert!(
            own_google_key_may_serve(&unknown, &pricing, model),
            "an unknown reach must never be read as a known pooled one"
        );
    }
}
