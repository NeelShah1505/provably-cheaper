//! Model selection — pipeline stage [6b].
//!
//! Given a request, the org's policies, the pricing table, and provider health, decide
//! which model actually serves it.
//!
//! # The rule that governs everything here
//!
//! > *Conservative default: if unsure, use the requested model. NEVER degrade quality on
//! > complex requests. Savings come from the simple-request long tail.*
//! > — `MASTER_BUILD.md` Part 5 [6b]
//!
//! Every branch below resolves ambiguity toward the requested model. An unknown model, an
//! unparseable policy, a candidate list emptied by capability filtering, a circuit-open
//! provider — all of them fall back to passthrough rather than guessing. We would rather
//! forgo a saving than serve a worse answer than the customer asked for, because the
//! first costs cents and the second costs the account.
//!
//! # Precedence
//!
//! 1. Caller's `X-Aegis-Routing-Hint: passthrough` — the escape hatch of Part 13 item 5.
//!    Nothing overrides it.
//! 2. Organisation policy (`deny`, `pin_model`, `passthrough`, tier target/ceiling).
//! 3. Classifier complexity band, as traded by the caller's routing mode.
//! 4. Passthrough.
//!
//! # Routing modes
//!
//! `X-Aegis-Routing-Hint` selects how hard to trade cost against quality. The band the
//! classifier assigns decides what is eligible; the mode decides how far to go:
//!
//! | Mode | Simple | Medium | Complex |
//! |---|---|---|---|
//! | `passthrough` | requested | requested | requested |
//! | `quality` | mid | requested | requested |
//! | `balanced` / `auto` | cheap | mid | requested |
//! | `economy` (or legacy `cheap`) | cheap | cheap | requested |
//!
//! The complex column is the product's central promise and no mode can change it. It is
//! enforced twice on purpose: [`RoutingHint::target_tier`] returns `None` for that band in
//! every mode, and [`Router::route`] returns before any tier logic runs.

use crate::engine::bandit::RoutingBandit;
use crate::engine::classifier::{Classification, Classifier, TaskDomain};
use crate::engine::fallback::{HealthScore, ProviderHealth};
use crate::engine::policy::{PolicyContext, RoutingPolicy};
use crate::error::{AegisError, Result};
use crate::metering::pricing::{PricingTable, Requirements};
use crate::types::Complexity;
use crate::types::{ModelTier, NormalizedRequest, RoutingHint, RoutingReason};

/// The outcome of routing one request.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutingDecision {
    /// Canonical id of the model that will serve the request.
    pub served_model: String,
    /// Provider that owns the served model.
    pub provider: String,
    /// Why this model was chosen. Stored on the usage record.
    pub reason: RoutingReason,
    /// Classification, when one was computed.
    pub complexity_score: Option<f32>,
    /// Number of cheaper candidates considered.
    pub candidates_considered: usize,
    /// True when the caller or an organisation policy named this exact model, so the
    /// request must not be answered by a different one: no cross-model alternates go into
    /// the fallback chain (LQ-002). Set for the passthrough hint, policy passthrough and a
    /// policy pin; never for a model the router chose itself.
    pub exact: bool,
    /// True when the router moved the request off the model it names only because that
    /// model cannot be served as asked — its provider's circuit is open, or the
    /// organisation's credentials cannot reach it — while the plan and the key's
    /// allow-list both permit it (`passthrough_capped`'s like-for-like rule).
    ///
    /// Such a substitution is not a cost optimisation the caller chose, so it is billed
    /// with no savings claimed and no savings fee
    /// (`routes::openai_compat::savings_for_decision`). Since a credential gap or an open
    /// circuit is served by the cheapest reachable model at the requested tier or above,
    /// the substitute usually costs less than the model named, and the difference was
    /// booked as savings with the savings share charged on it — a fee for a swap forced by
    /// a missing key or an outage (integration review, release 2). ASSUMPTION, for the
    /// founder: no fee on these. A plan-ceiling or allow-list substitution is the
    /// organisation's own configuration and keeps the usual attribution.
    pub forced_substitution: bool,
    /// A human-readable account of *why*, in the customer's terms.
    ///
    /// Returned on `X-Aegis-Routing-Explanation` and stored on the usage record. A
    /// six-value enum and a bare score cannot answer "why was my request downgraded" — the
    /// question a customer actually asks — and the generator that could
    /// ([`crate::engine::classifier::Features::explain`]) existed with no caller outside
    /// its own test. Found in the enterprise readiness audit.
    pub explanation: Vec<String>,
}

impl RoutingDecision {
    /// True when the request is going to the model the caller asked for.
    pub fn is_passthrough(&self) -> bool {
        matches!(
            self.reason,
            RoutingReason::Passthrough | RoutingReason::UserOverride
        )
    }
}

/// Inputs to a routing decision beyond the request itself.
#[derive(Debug, Clone, Default)]
pub struct RoutingInputs<'a> {
    /// The caller's routing hint.
    pub hint: RoutingHint,
    /// The org's active policy.
    pub policy: Option<&'a RoutingPolicy>,
    /// Team name, for team-scoped policy rules.
    pub team: Option<String>,
    /// The calling key's assignee, by email, for person-scoped policy rules.
    pub user: Option<String>,
    /// Models this org may use at all. `None` means no restriction.
    pub allowed_models: Option<Vec<String>>,
    /// Hard tier ceiling from the org's plan (the free tier is capped at cheap models).
    pub plan_tier_ceiling: Option<ModelTier>,
    /// Budget headroom left this period, in micro-cents, when a hard limit applies.
    ///
    /// Routing has always been blind to actual spend — it knew a plan's static tier
    /// ceiling and nothing about whether the organisation was two dollars from its cap.
    /// With this, an organisation running low is steered toward cheaper capable models
    /// *before* the budget check starts returning 402s, which is a far better outcome than
    /// a wall of rejections at 4pm on the last day of the month.
    pub budget_headroom_mc: Option<i64>,
    /// The bandit's learned preferences, when routing should consult them.
    ///
    /// `None` disables outcome-informed selection entirely — used by tests that need a
    /// purely deterministic decision, and available as a kill switch.
    pub bandit: Option<&'a RoutingBandit>,
    /// Pinned model from conversation affinity, preserving upstream KV prompt caching across turns.
    pub affinity_model: Option<String>,
    /// Providers for which credentials exist for this organisation.
    /// When Some, candidate models will be restricted to these providers.
    pub configured_providers: Option<std::collections::HashSet<String>>,
    /// What providers are known to serve this organisation's credentials: their own model
    /// listings and the models they recently answered "no such model" for
    /// ([`crate::engine::reachability`]). `None` restricts nothing.
    pub evidence: Option<&'a crate::engine::reachability::Evidence>,
    /// True when this request will be dispatched on the platform's pooled keys: the
    /// organisation has no provider key of its own and the deployment pools some
    /// (`openai_compat::OrgReach::on_pooled_keys`). A model the table cannot price is then
    /// refused instead of passed through, because the platform pays the provider for it
    /// and it would be metered at $0 (track Q review round 3).
    pub pooled_keys: bool,
}

/// The routing engine.
#[derive(Debug, Clone, Default)]
pub struct Router {
    classifier: Classifier,
}

impl Router {
    /// A router using the default classifier.
    pub fn new() -> Router {
        Router::default()
    }

    /// A router with a specific classifier.
    pub fn with_classifier(classifier: Classifier) -> Router {
        Router { classifier }
    }

    /// Decide which model serves this request.
    pub fn route(
        &self,
        request: &NormalizedRequest,
        pricing: &PricingTable,
        health: &ProviderHealth,
        inputs: &RoutingInputs<'_>,
    ) -> Result<RoutingDecision> {
        let decision = self.decide(request, pricing, health, inputs)?;
        refuse_unpriced_on_the_pool(&decision, pricing, inputs)?;
        Ok(decision)
    }

    /// [`Router::route`] before the pooled-key price check.
    fn decide(
        &self,
        request: &NormalizedRequest,
        pricing: &PricingTable,
        health: &ProviderHealth,
        inputs: &RoutingInputs<'_>,
    ) -> Result<RoutingDecision> {
        // The context a candidate must actually fit: the prompt *plus* whatever the caller
        // asked the model to generate. Checking the prompt alone — which is what this did
        // before — lets a 100k-token prompt with `max_tokens: 32000` route to a
        // 128k-context model that will refuse it partway through generation, turning a
        // routable request into a mid-stream failure. Found in the enterprise readiness
        // audit.
        let required_context = request
            .estimated_input_tokens()
            .saturating_add(request.max_tokens.map(u64::from).unwrap_or(0))
            .min(u32::MAX as u64) as u32;

        let requirements = Requirements {
            tools: request.requires_tools(),
            vision: request.requires_vision(),
            min_context: required_context,
            // A chat request needs a model that can hold a conversation. Without this,
            // an embedding model wins the price sort for every simple request and answers
            // none of them.
            chat: true,
        };

        // An unknown model cannot be priced, so it cannot be compared, so it cannot be
        // safely substituted. Pass it straight through and let the provider decide
        // whether it exists.
        // Exception: virtual modes like "auto", "balanced", etc. resolve to an anchor model
        // and infer the effective hint.
        let is_virtual = RoutingHint::from_model_str(&request.model).is_some() || {
            let norm = request.model.trim().to_ascii_lowercase();
            norm == "auto"
                || norm == "balanced"
                || norm == "quality"
                || norm == "economy"
                || norm == "speed"
                || norm == "cheap"
        };

        let requested = match pricing.get(&request.model) {
            Some(m) => m,
            None => {
                if is_virtual {
                    // When routing a virtual model, resolve the anchor dynamically within
                    // this API key's permitted, configured, and available models.
                    let scoped_anchor = pricing
                        .all()
                        .filter(|m| m.supports_chat)
                        .filter(|m| inputs.plan_tier_ceiling.is_none_or(|c| m.tier <= c))
                        .filter(|m| is_allowed_model(&m.model_id, inputs, Some(pricing)))
                        .filter(|m| is_reachable(m, pricing, inputs))
                        .filter(|m| health.is_available(&m.provider))
                        .filter(|m| PricingTable::satisfies(m, requirements))
                        .max_by(|a, b| {
                            a.tier
                                .cmp(&b.tier)
                                .then_with(|| a.blended_per_mtok().cmp(&b.blended_per_mtok()))
                                .then_with(|| b.model_id.cmp(&a.model_id))
                        });

                    if let Some(anchor) = scoped_anchor {
                        anchor
                    } else if inputs.allowed_models.is_none() {
                        if let Some(fallback_anchor) =
                            pricing.anchor_model_for(&request.model, inputs.plan_tier_ceiling)
                        {
                            fallback_anchor
                        } else {
                            return Err(AegisError::ModelNotAllowed(
                                "no available models match provider configuration".to_string(),
                            ));
                        }
                    } else {
                        return Err(AegisError::ModelNotAllowed(
                            "no active models permitted by this API key's allowed scope are currently available"
                                .to_string(),
                        ));
                    }
                } else {
                    if !is_allowed_model(&request.model, inputs, Some(pricing)) {
                        return Err(AegisError::ModelNotAllowed(format!(
                            "model {} is not permitted by this API key's allowed scope",
                            request.model
                        )));
                    }
                    // A dated snapshot with no row of its own is billed as its model
                    // (`billing_row`), so the plan's tier ceiling applies to it as it does
                    // to that model: above the ceiling, it is served as its model would be
                    // — by the best model the plan allows. Passed through as unknown, a
                    // free-plan org on the pooled keys reached a frontier snapshot
                    // (`anthropic/claude-fable-5-1-<date>`) and was billed at Fable's price
                    // (integration review, release 2).
                    if let Some(base) = pricing.billing_row(&request.model) {
                        if inputs
                            .plan_tier_ceiling
                            .is_some_and(|ceiling| base.tier > ceiling)
                        {
                            return self.passthrough_capped(
                                base,
                                pricing,
                                health,
                                requirements,
                                inputs,
                                None,
                                false,
                            );
                        }
                    }
                    // On the platform's pooled keys a model nobody priced is refused
                    // (`refuse_unpriced_on_the_pool`, applied to every decision).
                    return Ok(RoutingDecision {
                        exact: false,
                        forced_substitution: false,
                        served_model: request.model.clone(),
                        provider: infer_provider(&request.model),
                        reason: RoutingReason::Passthrough,
                        complexity_score: None,
                        candidates_considered: 0,
                        explanation: vec![format!(
                            "{} is not in the pricing table, so it cannot be compared or \
                             substituted; passed through unchanged",
                            request.model
                        )],
                    });
                }
            }
        };

        // [1] The caller's escape hatch outranks everything we might prefer.
        // A passthrough hint cannot bypass the API key's explicit allowed model scope.
        if inputs.hint == RoutingHint::Passthrough {
            if !is_allowed_model(&requested.model_id, inputs, Some(pricing))
                && !is_allowed_model(&request.model, inputs, Some(pricing))
            {
                return Err(AegisError::ModelNotAllowed(format!(
                    "model {} is not permitted by this API key's allowed scope",
                    requested.model_id
                )));
            }
            return Ok(self.passthrough(requested, RoutingReason::UserOverride, true));
        }

        let classification = self.classifier.classify(request);

        // The mode this decision uses from here on. Starts as the caller's own hint
        // (already resolved from the header, or the key/project/org default chain, before
        // this function was ever called) or inferred from virtual model identifiers
        // ("auto", "economy", etc.), and may be overridden by a policy's `routing_mode`
        // action below.
        let mut effective_hint = if let Some(mode) = RoutingHint::from_model_str(&request.model) {
            mode
        } else {
            inputs.hint
        };

        // [2] Organisation policy.
        if let Some(policy) = inputs.policy {
            let context = PolicyContext {
                complexity: Some(classification.complexity),
                model_requested: request.model.clone(),
                team: inputs.team.clone(),
                user: inputs.user.clone(),
                routing_mode: Some(
                    RoutingHint::effective_mode_str(&request.model, inputs.hint).to_string(),
                ),
                requires_tools: request.requires_tools(),
                estimated_input_tokens: request.estimated_input_tokens(),
            };

            if let Some(action) = policy.evaluate_routing(&context) {
                if action.is_deny() {
                    return Err(AegisError::ModelNotAllowed(format!(
                        "an organisation policy forbids routing {} for this request",
                        request.model
                    )));
                }
                if action.is_passthrough() {
                    return Ok(self.passthrough(requested, RoutingReason::Policy, true));
                }
                if let Some(pinned) = &action.pin_model {
                    // An inactive pin target (retired at its provider, or deactivated)
                    // counts as unknown, exactly as it did before inactive rows were kept
                    // in the table to stay priced: pinning to a model Google answers with a
                    // 404 would dispatch every matching request there first. A price alias
                    // (`gemini-flash-latest`) is inactive only so that Aegis never chooses
                    // it on its own; Google serves it, so a pin to it is enforced
                    // (`PricingTable::get_pinnable`, track Q review round 3).
                    if let Some(model) = pricing.get_pinnable(pinned) {
                        return Ok(RoutingDecision {
                            exact: true,
                            forced_substitution: false,
                            served_model: model.model_id.clone(),
                            provider: model.provider.clone(),
                            reason: RoutingReason::Policy,
                            complexity_score: Some(classification.score),
                            candidates_considered: 0,
                            explanation: vec![format!(
                                "an organisation policy pins this request to {}",
                                model.model_id
                            )],
                        });
                    }
                    // A policy pinning a model we cannot price, or one that is no longer
                    // served, is a configuration error. Passing through is the safe
                    // reading: the operator wanted control, not a downgrade.
                    tracing::warn!(
                        model = %pinned,
                        "policy pins an unknown or retired model; passing through"
                    );
                    return Ok(self.passthrough(requested, RoutingReason::Policy, true));
                }

                let ceiling = combine_ceilings(action.tier_ceiling(), inputs.plan_tier_ceiling);
                if let Some(target) = action.target_tier().or(ceiling) {
                    if let Some(decision) = self.select_at_tier(
                        pricing,
                        health,
                        requested,
                        target,
                        requirements,
                        inputs,
                        RoutingReason::Policy,
                        Some(&classification),
                        false,
                    ) {
                        return Ok(decision);
                    }
                    return Ok(self.passthrough(requested, RoutingReason::Policy, false));
                }

                if let Some(mode) = action.routing_mode_hint() {
                    // A mode-only action does not pick a tier itself — it hands the rest of
                    // this decision to the mode ladder below, exactly as an ordinary header
                    // would, so the complex-band guarantee is enforced by the same control
                    // flow either way rather than a second copy of it living here.
                    effective_hint = mode;
                } else {
                    // Matched, but named no actionable field at all: the safest reading is
                    // passthrough, unchanged from this function's behaviour before
                    // `routing_mode` existed.
                    return Ok(self.passthrough(requested, RoutingReason::Policy, false));
                }
            }
        }

        // [2b] Conversation affinity: if this multi-turn session has a pinned model
        // (to retain prompt KV-cache across turns), check if it can serve this turn.
        //
        // Two guards keep the pin from turning into a billing bug. The affinity key
        // hashes org + system prompt + first user message — it does NOT include the
        // requested model — so a caller who switches models mid-conversation still
        // hits the old pin. Without the price guard, a turn that requested a cheap
        // model would be served the pinned (possibly several times pricier) one:
        // actual cost above baseline, negative savings, and the overspend class of
        // dashboard rows this product exists to prevent. The plan ceiling guard keeps
        // affinity from being the one routing path that bypasses tier gating.
        if let Some(pinned_id) = &inputs.affinity_model {
            // A model retired since the conversation began is no longer a pin: its prompt
            // cache is gone with it. A price alias the conversation was served on is still
            // one: the provider serves it, and dropping the pin costs the upstream prompt
            // cache (track Q review round 3).
            if let Some(pinned) = pricing.get_pinnable(pinned_id) {
                if classification.complexity != Complexity::Complex
                    && health.is_available(&pinned.provider)
                    && is_allowed(&pinned.model_id, inputs)
                    && is_reachable_when_named(pinned, pricing, inputs)
                    && (!requirements.tools || (pinned.supports_tools && pinned.tier >= ModelTier::Mid))
                    && (!requirements.vision || pinned.supports_vision)
                    && pinned.context_window >= requirements.min_context
                    // Never pin to a model pricier than this turn's request. The pin
                    // exists to keep a *discount* (upstream KV cache); it must never
                    // cost more than the model the caller asked for.
                    && pinned.blended_per_mtok() <= requested.blended_per_mtok()
                    // Affinity is not an exemption from the plan's tier ceiling.
                    && inputs
                        .plan_tier_ceiling
                        .is_none_or(|ceiling| pinned.tier <= ceiling)
                {
                    return Ok(RoutingDecision {
                        exact: false,
                        forced_substitution: false,
                        served_model: pinned.model_id.clone(),
                        provider: pinned.provider.clone(),
                        reason: RoutingReason::Complexity,
                        complexity_score: Some(classification.score),
                        candidates_considered: 1,
                        explanation: vec![format!(
                            "pinned to {} via conversation affinity to preserve upstream prompt KV cache",
                            pinned.model_id
                        )],
                    });
                }
            }
        }

        // [3] Complexity-driven selection, as tightened or loosened by the caller's mode.
        //
        // The mode decides how hard to trade; the complexity band decides what is on the
        // table. `target_tier` returns `None` when this combination must not be
        // substituted at all — always for a complex request, and additionally for a
        // medium one under `quality`.
        //
        // Complex returning `None` is belt and braces: the mode table says so, and this
        // branch returns before any tier logic runs. Serving a worse answer to save money
        // is the one trade this product must never make silently, so it is expressed
        // twice on purpose.
        let Some(target_tier) = effective_hint.target_tier(classification.complexity) else {
            if is_virtual {
                let mut explanation = classification.explain();
                explanation.push(format!(
                    "smart-routed to {} ({} tier, score {:.2}) across permitted key models to preserve reasoning quality for complex prompt",
                    requested.model_id,
                    requested.tier.as_str(),
                    classification.score
                ));
                return Ok(RoutingDecision {
                    exact: false,
                    forced_substitution: false,
                    served_model: requested.model_id.clone(),
                    provider: requested.provider.clone(),
                    reason: RoutingReason::Complexity,
                    complexity_score: Some(classification.score),
                    candidates_considered: 1,
                    explanation,
                });
            }
            return self.passthrough_capped(
                requested,
                pricing,
                health,
                requirements,
                inputs,
                Some(classification.score),
                is_virtual,
            );
        };

        // Budget pressure tightens the ceiling for requests that were already going to be
        // downgraded. An organisation two dollars from a hard cap gets steered toward
        // cheaper capable models *before* the budget check starts refusing requests, which
        // is a far better outcome than a wall of 402s at 4pm on the last day of the month.
        //
        // Deliberately only reachable for Medium and Simple: Complex returned above.
        let target_tier = match budget_pressure(inputs, requested, request) {
            BudgetPressure::Critical => ModelTier::Cheap,
            BudgetPressure::Tight => target_tier.min(ModelTier::Mid),
            BudgetPressure::Comfortable => target_tier,
        };

        let ceiling =
            combine_ceilings(Some(target_tier), inputs.plan_tier_ceiling).unwrap_or(target_tier);

        // Never route *up*: if the caller asked for something cheap, a "cheap tier"
        // target must not promote them to a pricier model.
        let effective = ceiling.min(requested.tier);

        if let Some(decision) = self.select_at_tier(
            pricing,
            health,
            requested,
            effective,
            requirements,
            inputs,
            RoutingReason::Complexity,
            Some(&classification),
            is_virtual,
        ) {
            return Ok(decision);
        }

        // [4] Nothing cheaper was both capable and available.
        self.passthrough_capped(
            requested,
            pricing,
            health,
            requirements,
            inputs,
            Some(classification.score),
            is_virtual,
        )
    }

    /// Classify without routing. Used by the request log and by the bandit's replay.
    pub fn classify(&self, request: &NormalizedRequest) -> Classification {
        self.classifier.classify(request)
    }

    /// Serve the requested model unchanged. `exact` is true only when the caller or a
    /// policy named this model (the hint, a policy passthrough, an unknown pin): then no
    /// other model may answer. A tier policy that found nothing cheaper is not exact and
    /// keeps its failover (hotfix re-review).
    fn passthrough(
        &self,
        requested: &crate::metering::pricing::ModelPricing,
        reason: RoutingReason,
        exact: bool,
    ) -> RoutingDecision {
        RoutingDecision {
            exact,
            forced_substitution: false,
            served_model: requested.model_id.clone(),
            provider: requested.provider.clone(),
            reason,
            complexity_score: None,
            candidates_considered: 0,
            explanation: vec![match reason {
                RoutingReason::UserOverride => {
                    format!(
                        "caller sent X-Aegis-Routing-Hint: passthrough; served on requested model {} unchanged",
                        requested.model_id
                    )
                }
                RoutingReason::Policy => {
                    format!(
                        "an organisation policy requires request for {} to pass through unchanged",
                        requested.model_id
                    )
                }
                _ => format!("served on requested model {} unchanged", requested.model_id),
            }],
        }
    }

    /// Passthrough, unless the requested model cannot be served as asked. When only the
    /// organisation's credentials cannot reach it (`credential_gap`) or its provider's
    /// circuit is open, the cheapest reachable model at its tier or above serves it; when
    /// the plan forbids it outright or the key's allow-list excludes it, the best model
    /// that is allowed — rather than returning an error.
    #[allow(clippy::too_many_arguments)]
    fn passthrough_capped(
        &self,
        requested: &crate::metering::pricing::ModelPricing,
        pricing: &PricingTable,
        health: &ProviderHealth,
        requirements: Requirements,
        inputs: &RoutingInputs<'_>,
        score: Option<f32>,
        is_virtual: bool,
    ) -> Result<RoutingDecision> {
        let allowed_by_plan = inputs
            .plan_tier_ceiling
            .is_none_or(|ceiling| requested.tier <= ceiling);
        let allowed_by_list = is_allowed_model(&requested.model_id, inputs, Some(pricing));
        let provider_up = health.is_available(&requested.provider);
        // Only what the credentials can reach counts here. The caller named this model, so
        // it is served even if it is retired or unpriced (it stays priced, A-029); what
        // substitutes it is a provider that cannot serve it to this organisation at all.
        // A provider listing that lacks it is not enough: a listing can be hours old, and
        // the caller named the model, so it is tried (CLAUDE.md rule 4) — a 404 then marks
        // it unavailable, and the fallback chain's alternates serve this request (track Q
        // review round 3).
        let credential_gap = credential_gap(requested, pricing, inputs);
        let provider_configured = credential_gap.is_none();

        if allowed_by_plan && allowed_by_list && provider_up && provider_configured {
            let reason = if is_virtual {
                RoutingReason::Complexity
            } else {
                RoutingReason::Passthrough
            };
            let explanation = if is_virtual {
                vec![format!(
                    "smart-routed to {} ({} tier) as the optimal capable model permitted by this API key",
                    requested.model_id,
                    requested.tier.as_str()
                )]
            } else {
                vec![
                    "no cheaper model could serve this request without a quality downgrade; served on the model you asked for"
                        .to_string(),
                ]
            };
            return Ok(RoutingDecision {
                exact: false,
                forced_substitution: false,
                served_model: requested.model_id.clone(),
                provider: requested.provider.clone(),
                reason,
                complexity_score: score,
                candidates_considered: 0,
                explanation,
            });
        }

        let ceiling = inputs.plan_tier_ceiling.unwrap_or(ModelTier::Frontier);
        let permitted = || {
            pricing
                .all()
                .filter(move |m| m.tier <= ceiling)
                .filter(move |m| PricingTable::satisfies(m, requirements))
                .filter(move |m| is_allowed_model(&m.model_id, inputs, Some(pricing)))
                .filter(move |m| is_reachable(m, pricing, inputs))
                .filter(move |m| health.is_available(&m.provider))
        };
        // The plan and the key's allow-list both permit the model; only something the
        // caller did not choose stops it being served — the organisation's credentials
        // cannot reach it (no key for its provider, or the provider answered "no such
        // model" for it), or its provider's circuit is open. Serve the cheapest reachable
        // model at its tier or above — the rule the fallback chain's alternates follow
        // (`openai_compat::alternates_for`): never weaker than what was asked for, and
        // never dearer than it needs to be. The "best available" rule below served such a
        // request on the most expensive model the org could reach — a $0.30 / $2.50 Flash
        // request billed at $10 / $50 for a day after one 404, for every pooled org at once
        // under the `pool` scope, past a budget reservation projected on the requested
        // model (fix round 2 review; "never route up", above). An open circuit is the same
        // hazard and wider: the circuit is global, so every organisation's complex request
        // for the downed provider's models was served on GPT-6 Astra or Fable at $10 / $50
        // — a Haiku 5.5 request at 100x its price (integration review, release 2).
        let like_for_like = if allowed_by_plan && allowed_by_list {
            permitted()
                .filter(|m| m.tier >= requested.tier)
                .min_by(|a, b| {
                    a.blended_per_mtok()
                        .cmp(&b.blended_per_mtok())
                        .then_with(|| a.model_id.cmp(&b.model_id))
                })
        } else {
            None
        };
        // Otherwise — above the plan's tier, outside the allow-list, or nothing reachable
        // at the requested tier — the best available model, not the cheapest: the caller
        // asked for something they cannot have, so give them the closest thing rather than
        // the weakest. With nothing reachable at the requested tier or above, the best
        // available is below the requested tier, so it never costs more per token than a
        // like-for-like substitute would have.
        let fallback = like_for_like.or_else(|| {
            permitted().max_by(|a, b| {
                a.tier
                    .cmp(&b.tier)
                    .then_with(|| a.blended_per_mtok().cmp(&b.blended_per_mtok()))
                    .then_with(|| b.model_id.cmp(&a.model_id))
            })
        });

        match fallback {
            Some(model) => Ok(RoutingDecision {
                exact: false,
                // Within the plan and the allow-list, only an outage or a credential gap
                // reaches here: a substitution nobody chose, billed without a savings fee.
                forced_substitution: allowed_by_plan
                    && allowed_by_list
                    && (!provider_up || !provider_configured),
                served_model: model.model_id.clone(),
                provider: model.provider.clone(),
                // Substitution, not policy. Recording an outage-driven substitution as
                // `policy` sent a support engineer looking for a policy that did not
                // exist, and hid the real cause — which is the one thing an incident
                // timeline most needs. Found in the enterprise readiness audit.
                reason: substitution_reason(provider_up),
                complexity_score: score,
                candidates_considered: 1,
                explanation: vec![substitution_explanation(
                    requested,
                    model,
                    provider_up,
                    allowed_by_plan,
                    allowed_by_list,
                    credential_gap,
                    inputs.pooled_keys,
                )],
            }),
            // Nothing at all is available. If the model was disallowed by the key's allowed scope,
            // refuse rather than leaking access to a forbidden model.
            None => {
                if !allowed_by_list {
                    return Err(AegisError::ModelNotAllowed(format!(
                        "model {} is not permitted by this API key's allowed scope",
                        requested.model_id
                    )));
                }
                Ok(RoutingDecision {
                    exact: false,
                    forced_substitution: false,
                    served_model: requested.model_id.clone(),
                    provider: requested.provider.clone(),
                    reason: RoutingReason::Passthrough,
                    complexity_score: score,
                    candidates_considered: 0,
                    explanation: vec![
                        "no permitted model is currently available; sent to the requested model so the provider's own error reaches you rather than one we invented"
                            .to_string(),
                    ],
                })
            }
        }
    }

    /// Best capable, available, permitted model at or below `tier`, strictly cheaper than
    /// the requested model (or evaluated dynamically across all permitted models for virtual modes).
    ///
    /// "Best" is not simply "cheapest" any more. Three signals shape the order, each one
    /// closing a gap the enterprise readiness audit found:
    ///
    /// * **Provider health**, graded rather than binary. A provider failing a third of its
    ///   requests never trips its circuit — it never fails five times *in a row* — so
    ///   before this it kept winning the price sort while quietly costing every caller a
    ///   retry. Its effective price is now multiplied by a penalty derived from its recent
    ///   success rate.
    /// * **Latency**, which routing had no field for at all. A provider that is currently
    ///   much slower than its peers is penalised, because on a gateway sold on overhead,
    ///   silently routing to the slow option is a worse outcome than paying slightly more.
    /// * **Outcomes**, via the bandit. It has always recorded every result and was never
    ///   read back, which made "outcome-trained routing" a description of intent rather
    ///   than behaviour. It now breaks ties among candidates the router has already
    ///   decided are acceptable — it can reorder, never widen, the permitted set.
    #[allow(clippy::too_many_arguments)]
    fn select_at_tier(
        &self,
        pricing: &PricingTable,
        health: &ProviderHealth,
        requested: &crate::metering::pricing::ModelPricing,
        tier: ModelTier,
        requirements: Requirements,
        inputs: &RoutingInputs<'_>,
        reason: RoutingReason,
        classification: Option<&Classification>,
        is_virtual: bool,
    ) -> Option<RoutingDecision> {
        let score = classification.map(|c| c.score);
        let mut candidates: Vec<_> = if is_virtual {
            pricing
                .all()
                .filter(|m| PricingTable::satisfies(m, requirements))
                .filter(|m| m.tier <= tier)
                .filter(|m| !requirements.tools || m.tier >= ModelTier::Mid)
                .filter(|m| is_allowed_model(&m.model_id, inputs, Some(pricing)))
                .filter(|m| is_reachable(m, pricing, inputs))
                .filter(|m| health.is_available(&m.provider))
                .map(|model| {
                    let health_score = health.score(&model.provider);
                    (model, health_score)
                })
                .collect()
        } else {
            pricing
                .cheaper_alternatives(&requested.model_id, requirements)
                .into_iter()
                .filter(|m| m.tier <= tier)
                .filter(|m| !requirements.tools || m.tier >= ModelTier::Mid)
                .filter(|m| is_allowed_model(&m.model_id, inputs, Some(pricing)))
                .filter(|m| is_reachable(m, pricing, inputs))
                .filter(|m| health.is_available(&m.provider))
                .map(|model| {
                    let health_score = health.score(&model.provider);
                    (model, health_score)
                })
                .collect()
        };

        // Fallback for virtual models if no candidate exists in the exact requested tier (e.g. Cheap tier
        // requested, but this key only has Mid or Premium models permitted): pick the most economical
        // permitted candidate so we still pick the best/cheapest model available rather than failing.
        if candidates.is_empty() && is_virtual {
            candidates = pricing
                .all()
                .filter(|m| PricingTable::satisfies(m, requirements))
                .filter(|m| !requirements.tools || m.tier >= ModelTier::Mid)
                .filter(|m| is_allowed_model(&m.model_id, inputs, Some(pricing)))
                .filter(|m| is_reachable(m, pricing, inputs))
                .filter(|m| health.is_available(&m.provider))
                .map(|model| {
                    let health_score = health.score(&model.provider);
                    (model, health_score)
                })
                .collect();
        }

        let considered = candidates.len();
        if candidates.is_empty() {
            return None;
        }

        // Health-adjusted price. A degraded provider's price is multiplied by roughly the
        // number of attempts a request there is expected to take, so "cheap but flaky"
        // competes on its true cost rather than its advertised one.
        let median_latency = median_latency_ms(&candidates);
        candidates.sort_by(|(a, ah), (b, bh)| {
            effective_price(a, ah, median_latency)
                .partial_cmp(&effective_price(b, bh, median_latency))
                .unwrap_or(std::cmp::Ordering::Equal)
                // Stable tie-break so routing stays deterministic and an incident is
                // reproducible from a usage record.
                .then_with(|| a.model_id.cmp(&b.model_id))
        });

        // Task-domain preference: if the classification named a domain, promote candidates
        // from a preferred provider when they are within 25% of the best effective price.
        // This is a soft re-rank, not a filter — a preferred provider that is expensive
        // or degraded loses on price and stays behind; this only moves them up when the
        // cost difference is negligible. The 25% band is deliberately narrow: the customer
        // is paying for cost optimisation first.
        if let Some(c) = classification {
            let preferred = c.domain.preferred_providers();
            if !preferred.is_empty() && candidates.len() > 1 {
                let best_price = {
                    let (m, h) = &candidates[0];
                    effective_price(m, h, median_latency)
                };
                let threshold = best_price * 1.25;
                // Stable partition: preferred providers within the band go first,
                // preserving the price order within each group.
                candidates.sort_by(|(a, ah), (b, bh)| {
                    let pa = effective_price(a, ah, median_latency);
                    let pb = effective_price(b, bh, median_latency);
                    let a_pref = pa <= threshold && preferred.contains(&a.provider.as_str());
                    let b_pref = pb <= threshold && preferred.contains(&b.provider.as_str());
                    b_pref
                        .cmp(&a_pref)
                        .then_with(|| pa.partial_cmp(&pb).unwrap_or(std::cmp::Ordering::Equal))
                        .then_with(|| a.model_id.cmp(&b.model_id))
                });
            }
        }

        // The bandit reorders within what the router already permits. Deliberately not
        // allowed to add a candidate: everything here has already passed capability,
        // allowlist, tier, and availability filtering, and outcome data is not a reason to
        // relax any of those.
        let chosen = match (inputs.bandit, classification) {
            (Some(bandit), Some(classification)) => {
                let ids: Vec<&str> = candidates
                    .iter()
                    .map(|(m, _)| m.model_id.as_str())
                    .collect();
                bandit
                    .select(classification.complexity, &ids)
                    .and_then(|id| candidates.iter().find(|(m, _)| m.model_id == id))
                    .unwrap_or(&candidates[0])
            }
            _ => &candidates[0],
        };

        let (model, model_health) = chosen;
        let mut explanation = classification.map(|c| c.explain()).unwrap_or_default();
        if let Some(c) = classification {
            if c.domain != TaskDomain::General {
                // Only providers this organisation can reach: live QA (2026-10-25) saw
                // "routing prefers mistral, groq, google providers" for an org with OpenAI,
                // Anthropic and Google keys only. With none of them configured the line
                // says nothing true, so it is left out.
                let preferred: Vec<&str> = c
                    .domain
                    .preferred_providers()
                    .iter()
                    .copied()
                    .filter(|p| {
                        inputs
                            .configured_providers
                            .as_ref()
                            .is_none_or(|configured| {
                                configured.contains(*p) || configured.contains("openrouter")
                            })
                    })
                    .collect();
                if !preferred.is_empty() {
                    explanation.push(format!(
                        "task domain: {} - routing prefers {} providers for this class of work",
                        c.domain.as_str(),
                        preferred.join(", ")
                    ));
                }
            }
        }
        if is_virtual {
            explanation.push(format!(
                "smart-routed to {} ({} tier, score {:.2}) across permitted key models ({} candidate{} evaluated)",
                model.model_id,
                model.tier.as_str(),
                score.unwrap_or(0.0),
                considered,
                if considered == 1 { "" } else { "s" }
            ));
        } else {
            explanation.push(format!(
                "smart-routed to {} instead of {} ({} cheaper capable alternative{} considered)",
                model.model_id,
                requested.model_id,
                considered,
                if considered == 1 { "" } else { "s" }
            ));
        }
        if model_health.is_degraded() {
            explanation.push(format!(
                "note: {} is currently degraded ({:.0}% recent success) but was still the \
                 best value",
                model.provider,
                model_health.success_rate * 100.0
            ));
        }

        Some(RoutingDecision {
            exact: false,
            forced_substitution: false,
            served_model: model.model_id.clone(),
            provider: model.provider.clone(),
            reason,
            complexity_score: score,
            candidates_considered: considered,
            explanation,
        })
    }
}

/// How close an organisation is to running out of budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BudgetPressure {
    /// Plenty of headroom, or no hard limit at all.
    Comfortable,
    /// Fewer than ten of this request left before the cap.
    Tight,
    /// Fewer than three left. Every remaining request should be as cheap as possible.
    Critical,
}

/// Judge budget pressure in units of *this request*, not in dollars.
///
/// A fixed dollar threshold would be meaningless across customers — $5 of headroom is
/// nothing to one organisation and a week to another. Measuring in "how many more requests
/// like this one fit" is the same judgement a person would make.
fn budget_pressure(
    inputs: &RoutingInputs<'_>,
    requested: &crate::metering::pricing::ModelPricing,
    request: &NormalizedRequest,
) -> BudgetPressure {
    budget_pressure_mc(inputs.budget_headroom_mc, requested, request)
}

/// [`budget_pressure`] over a headroom figure on its own, so routing v2 steers a near-cap
/// request by the same judgement rather than losing it to a switch that defaults to v2
/// (track R review round 3; `routes::pipeline_v2::Planner::budget_tier_ceiling`).
pub(crate) fn budget_pressure_mc(
    headroom_mc: Option<i64>,
    requested: &crate::metering::pricing::ModelPricing,
    request: &NormalizedRequest,
) -> BudgetPressure {
    let Some(headroom) = headroom_mc else {
        return BudgetPressure::Comfortable;
    };
    if headroom <= 0 {
        // Already at the cap. The budget check will refuse this request; routing has no
        // useful opinion left, and pretending otherwise would just add noise.
        return BudgetPressure::Critical;
    }

    let projected = requested
        .cost(
            request.estimated_input_tokens(),
            request.max_tokens.map(u64::from).unwrap_or(512),
        )
        .as_i64();
    if projected <= 0 {
        return BudgetPressure::Comfortable;
    }

    match headroom / projected {
        0..=2 => BudgetPressure::Critical,
        3..=9 => BudgetPressure::Tight,
        _ => BudgetPressure::Comfortable,
    }
}

/// Why a substitution happened, in a form an operator can act on.
///
/// Previously every one of these was recorded as `Policy`, including outages — so an
/// engineer investigating "why did this customer get a different model" went looking for a
/// policy that did not exist, and the actual cause (a provider being down) never reached
/// the usage record at all.
pub(crate) fn substitution_reason(provider_up: bool) -> RoutingReason {
    // Only two causes reach here: the provider being down, or the plan/allowlist
    // forbidding the requested model. Both of the latter are policy-shaped — a
    // configuration decision, not an incident — so only availability gets its own reason.
    if provider_up {
        RoutingReason::Policy
    } else {
        RoutingReason::ProviderUnavailable
    }
}

/// How a substitution nobody chose is billed, in the customer's terms
/// (`RoutingDecision::forced_substitution`).
const FORCED_SUBSTITUTION_BILLING: &str = "It is billed at the served model's own price, \
     with no savings claimed and no savings fee.";

/// The customer-facing sentence explaining a substitution.
pub(crate) fn substitution_explanation(
    requested: &crate::metering::pricing::ModelPricing,
    served: &crate::metering::pricing::ModelPricing,
    provider_up: bool,
    allowed_by_plan: bool,
    allowed_by_list: bool,
    credential_gap: Option<crate::engine::reachability::Unreachable>,
    pooled_keys: bool,
) -> String {
    use crate::engine::reachability::Unreachable;
    // Within the plan and the allow-list, a credential gap or an open circuit is served by
    // the cheapest reachable model at the requested tier or above (`passthrough_capped`);
    // the wording says which rule chose it.
    let like_for_like = allowed_by_plan && allowed_by_list && served.tier >= requested.tier;
    if !provider_up {
        let chosen = if like_for_like {
            format!(
                "the cheapest available model at its tier or above, {}",
                served.model_id
            )
        } else if !allowed_by_plan || !allowed_by_list {
            format!(
                "the best available model your plan and allowed-model list permit, {}",
                served.model_id
            )
        } else {
            format!(
                "the best available model, {} (nothing at {}'s tier was available)",
                served.model_id, requested.model_id
            )
        };
        // Within the plan and the allow-list nobody chose this substitution, so it is
        // billed at the served model's price with no savings and no fee
        // (`RoutingDecision::forced_substitution`); outside them the plan or the list
        // chose it, and the usual attribution against the requested model applies.
        let billing = if allowed_by_plan && allowed_by_list {
            FORCED_SUBSTITUTION_BILLING
        } else {
            "Its price can differ from the model you asked for — compare x-aegis-cost \
             against x-aegis-baseline-cost."
        };
        return format!(
            "{} was unavailable ({} circuit is open), so this request was served by \
             {chosen}. This substitution was not a cost optimisation. {billing}",
            requested.model_id, requested.provider
        );
    }
    let billing = if allowed_by_plan && allowed_by_list {
        format!(" {FORCED_SUBSTITUTION_BILLING}")
    } else {
        String::new()
    };
    let chosen = if like_for_like {
        format!(
            "the cheapest model your keys can reach at its tier or above, {}",
            served.model_id
        )
    } else {
        format!("the best model your keys can reach, {}", served.model_id)
    };
    match credential_gap {
        Some(Unreachable::Unavailable) => {
            // Whose key it was: on the pooled keys the provider told the platform's shared
            // key (confirmed by the gateway's own probe), not a key of this organisation's,
            // which has none (track Q review round 3).
            let whose = if pooled_keys {
                "the platform's shared key"
            } else {
                "your organisation's key"
            };
            return format!(
                "{} answered in the last 24 hours that {} does not exist for {whose}, so \
                 this request was served by {chosen}. Send X-Aegis-Routing-Hint: \
                 passthrough to ask {} anyway.{billing}",
                requested.provider, requested.model_id, requested.provider
            );
        }
        Some(_) => {
            return format!(
                "{} provider ({}) has no credentials configured for your organisation, so \
                 this request was served by {chosen}.{billing}",
                requested.model_id, requested.provider
            );
        }
        None => {}
    }
    if !allowed_by_plan {
        return format!(
            "{} is above your plan's model tier, so this request was served by the best \
             model your plan allows, {}.",
            requested.model_id, served.model_id
        );
    }
    if !allowed_by_list {
        return format!(
            "{} is not on your organisation's allowed-model list, so this request was \
             served by {} instead.",
            requested.model_id, served.model_id
        );
    }
    format!(
        "served by {} instead of {}",
        served.model_id, requested.model_id
    )
}

/// On the platform's pooled keys, a decision that would serve a model without a verified
/// price is refused.
///
/// Passed through, such a model is dispatched on a key Aegis pays for and metered at $0
/// (`PricingTable::metered_cost`) or at a guess, past the plan ceiling and the budget
/// projection, which both read the price. Model discovery used to give every id a
/// provider listed a placeholder price; since it records such ids as "discovered,
/// unpriced" (track Q), every newly listed id would be free on the pool (review round 3).
/// Rows the first discovery priced by guess (`reachability::LEGACY_DISCOVERED`) or marked
/// `UNVERIFIED` still load, and a caller naming one — by the passthrough hint, a policy,
/// or a request the router keeps on its model — was served on the pool and billed at the
/// guess: `openai/gpt-5.5-pro` at a discovered $2.50 / $10 (integration review, release
/// 2). The router never chooses such a model itself (`is_reachable`); this covers every
/// path that serves the named one. A dated snapshot billed as its model (`billing_row`)
/// is priced as that model is.
///
/// ASSUMPTION, for the founder: an organisation on its own keys keeps the passthrough — it
/// pays its provider — as does a self-hosted model behind a custom endpoint, which is
/// always the organisation's own credential.
fn refuse_unpriced_on_the_pool(
    decision: &RoutingDecision,
    pricing: &PricingTable,
    inputs: &RoutingInputs<'_>,
) -> Result<()> {
    refuse_unpriced_model_on_the_pool(&decision.served_model, pricing, inputs.pooled_keys)
}

/// [`refuse_unpriced_on_the_pool`] for one model id: routing v2 serves an exact decision
/// (a passthrough, a pin, an unpriced name) through the same rule (track R).
pub(crate) fn refuse_unpriced_model_on_the_pool(
    served_model: &str,
    pricing: &PricingTable,
    pooled_keys: bool,
) -> Result<()> {
    if !pooled_keys {
        return Ok(());
    }
    match pricing.billing_row(served_model) {
        None => Err(AegisError::ModelNotAllowed(format!(
            "model {served_model} has no price on this platform yet, so it cannot be served on Aegis's \
             shared provider keys; add your own key for its provider under Providers to use it"
        ))),
        Some(row) if crate::engine::reachability::is_unpriced(row) => {
            Err(AegisError::ModelNotAllowed(format!(
                "model {served_model} has no verified price on this platform yet, so it cannot be served \
                 on Aegis's shared provider keys; add your own key for its provider under \
                 Providers to use it"
            )))
        }
        Some(_) => Ok(()),
    }
}

/// Median smoothed latency across candidates, used as the yardstick for "slow".
///
/// A relative measure rather than an absolute threshold: what counts as slow for a small
/// fast model is very different from a frontier reasoning model, and a fixed millisecond
/// cutoff would either never fire or always fire depending on the tier.
fn median_latency_ms(candidates: &[(&crate::metering::pricing::ModelPricing, HealthScore)]) -> f64 {
    let mut observed: Vec<f64> = candidates
        .iter()
        .map(|(_, h)| h.latency_ms)
        .filter(|ms| *ms > 0.0)
        .collect();
    if observed.is_empty() {
        return 0.0;
    }
    observed.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    observed[observed.len() / 2]
}

/// How much a candidate really costs, once reliability and speed are priced in.
fn effective_price(
    model: &crate::metering::pricing::ModelPricing,
    health: &HealthScore,
    median_latency_ms: f64,
) -> f64 {
    let base = model.blended_per_mtok().as_i64() as f64;
    let mut price = base * health.price_penalty();

    // Latency penalty, capped. A provider at twice the median pays a 20% premium in the
    // comparison — enough to lose a close race, not enough to override a genuinely large
    // price difference, because the customer is paying for cost optimization first.
    if median_latency_ms > 0.0 && health.latency_ms > median_latency_ms {
        let ratio = (health.latency_ms / median_latency_ms).min(4.0);
        price *= 1.0 + (ratio - 1.0) * 0.2;
    }
    price
}

/// The stricter (lower) of two optional tier ceilings.
fn combine_ceilings(a: Option<ModelTier>, b: Option<ModelTier>) -> Option<ModelTier> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) => Some(a),
        (None, b) => b,
    }
}

/// Whether this organisation's requests can be served by `model`: the one decision the
/// catalogues make too ([`crate::engine::reachability::reasons`]). It used to ask only
/// whether the model's provider had a credential, so the router chose models the org's
/// key cannot call — a provider listing without them, or a 404 a minute ago. The plan
/// ceiling is left to the callers, which each apply it with their own explanation.
fn is_reachable(
    model: &crate::metering::pricing::ModelPricing,
    pricing: &PricingTable,
    inputs: &RoutingInputs<'_>,
) -> bool {
    crate::engine::reachability::reasons(
        model,
        pricing,
        inputs.configured_providers.as_ref(),
        inputs.evidence,
        None,
        crate::engine::reachability::Surface::Chat,
    )
    .is_empty()
}

/// [`is_reachable`] for the model a conversation's affinity names rather than one the
/// router would choose by itself: a price alias is inactive only so that Aegis never
/// offers or picks it on its own (`PricingTable::get_pinnable`), so its inactivity is not
/// a reason here. Everything else — credentials, listings, learned unavailability — is.
fn is_reachable_when_named(
    model: &crate::metering::pricing::ModelPricing,
    pricing: &PricingTable,
    inputs: &RoutingInputs<'_>,
) -> bool {
    use crate::engine::reachability::Unreachable;
    let reasons = crate::engine::reachability::reasons(
        model,
        pricing,
        inputs.configured_providers.as_ref(),
        inputs.evidence,
        None,
        crate::engine::reachability::Surface::Chat,
    );
    let reasons = if crate::metering::pricing::is_price_alias(&model.model_id) {
        reasons.without(Unreachable::Retired)
    } else {
        reasons
    };
    reasons.is_empty()
}

/// Why this organisation's credentials cannot serve a model it named, if they cannot
/// ([`crate::engine::reachability::credential_gap`]): no credential for its provider, or
/// the provider answered "no such model" for it recently. `None` when they can.
fn credential_gap(
    model: &crate::metering::pricing::ModelPricing,
    pricing: &PricingTable,
    inputs: &RoutingInputs<'_>,
) -> Option<crate::engine::reachability::Unreachable> {
    crate::engine::reachability::credential_gap(crate::engine::reachability::reasons(
        model,
        pricing,
        inputs.configured_providers.as_ref(),
        inputs.evidence,
        None,
        crate::engine::reachability::Surface::Chat,
    ))
}

/// Whether a model is on the key / org's allowlist, optionally checking pricing table aliases.
pub(crate) fn is_allowed_model(
    model_id: &str,
    inputs: &RoutingInputs<'_>,
    pricing: Option<&PricingTable>,
) -> bool {
    match &inputs.allowed_models {
        None => true,
        Some(allowed) => {
            if crate::metering::pricing::is_model_in_allowed_list(model_id, allowed)
                || allowed.iter().any(|a| a.trim() == infer_provider(model_id))
            {
                return true;
            }
            if let Some(table) = pricing {
                let canonical_target = table.resolve(model_id).unwrap_or(model_id);
                for a in allowed {
                    let trimmed = a.trim();
                    if let Some(resolved) = table.resolve(trimmed) {
                        if resolved == model_id || resolved == canonical_target {
                            return true;
                        }
                    }
                    if let Some((_prov, bare)) = trimmed.split_once('/') {
                        if let Some(resolved) = table.resolve(bare) {
                            if resolved == model_id || resolved == canonical_target {
                                return true;
                            }
                        }
                    }
                }
            }
            false
        }
    }
}

pub(crate) fn is_allowed(model_id: &str, inputs: &RoutingInputs<'_>) -> bool {
    is_allowed_model(model_id, inputs, None)
}

/// Best guess at the provider for an unpriced model, from its prefix.
pub(crate) fn infer_provider(model: &str) -> String {
    if let Some((provider, _)) = model.split_once('/') {
        return provider.to_string();
    }
    let lowered = model.to_ascii_lowercase();
    if lowered.starts_with("gpt") || lowered.starts_with('o') {
        "openai".to_string()
    } else if lowered.starts_with("claude") {
        "anthropic".to_string()
    } else if lowered.starts_with("gemini") {
        "google".to_string()
    } else if lowered.starts_with("glm")
        || lowered.starts_with("codegeex")
        || lowered.starts_with("cogview")
    {
        "zai".to_string()
    } else if lowered.starts_with("qwen") {
        "qwen".to_string()
    } else if lowered.starts_with("deepseek") {
        "deepseek".to_string()
    } else if lowered.starts_with("mistral")
        || lowered.starts_with("codestral")
        || lowered.starts_with("ministral")
    {
        "mistral".to_string()
    } else if lowered.starts_with("grok") {
        "grok".to_string()
    } else if lowered.starts_with("minimax") || lowered.starts_with("abab") {
        "minimax".to_string()
    } else if lowered.starts_with("nemotron") {
        "nvidia".to_string()
    } else {
        "custom".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Complexity;
    use crate::types::{Message, Role};

    fn pricing() -> PricingTable {
        PricingTable::with_seed_data()
    }

    fn healthy() -> ProviderHealth {
        ProviderHealth::new()
    }

    fn simple_request() -> NormalizedRequest {
        NormalizedRequest::simple("gpt-4o", "What is the capital of France?")
    }

    fn complex_request() -> NormalizedRequest {
        NormalizedRequest::simple(
            "gpt-4o",
            "Analyze this stack trace, diagnose the root cause, and architect a fix that \
             prevents the same class of bug across the codebase.",
        )
    }

    /// Reasoning-domain vocabulary (confirmed directly against
    /// `classifier::tests::multi_step_analysis_is_detected_as_the_reasoning_domain`'s sibling
    /// prompt) at **medium**, not complex, severity. This matters here specifically: a
    /// `Complex`-classified request never reaches `select_at_tier` at all — `target_tier`
    /// returns `None` for it unconditionally, by design (see [3] in `route()`), so the
    /// domain re-rank and its explanation line can only ever be observed on a Medium or
    /// Simple request. Two reasoning verbs and no chaining connective keeps the score
    /// inside the Medium band (0.35-0.70) rather than tipping into Complex.
    fn reasoning_domain_medium_request() -> NormalizedRequest {
        NormalizedRequest::simple(
            "gpt-4o",
            "Investigate this pricing strategy. Evaluate its viability against the \
             competitor landscape.",
        )
    }

    // ---------------------------------------------------------------------------
    // Signals the router was blind to before the enterprise readiness audit.
    // ---------------------------------------------------------------------------

    #[test]
    fn a_degraded_provider_loses_to_a_healthy_one_when_the_penalty_outweighs_the_price_gap() {
        // The gap that mattered most: a provider failing most of its requests never
        // reaches five *consecutive* failures, so its circuit stays closed and it kept
        // winning the price sort indefinitely. Routing could only ask "is it open".
        //
        // qwen/qwen-turbo is the cheapest chat-capable seed model (blended
        // $0.0875/Mtok) over the next candidate, zai/glm-4-32b-0414-128k (blended
        // $0.10/Mtok) — about 1.14x. A price gap that size is deliberately not
        // overturned by a mild penalty; it takes real, sustained degradation, which is
        // exactly what is applied here.
        let pricing = pricing();
        let health = ProviderHealth::new();

        let baseline = Router::new()
            .route(
                &simple_request(),
                &pricing,
                &health,
                &RoutingInputs::default(),
            )
            .unwrap();
        assert_eq!(
            baseline.served_model, "qwen/qwen-turbo",
            "this test is calibrated against the seed table's actual cheapest model"
        );

        // 16 failures against 3 successes (19 total, ~15.8% success rate), never five losses in
        // a row (the success resets the consecutive counter), so the
        // circuit stays closed throughout — this is "degraded", not "dead".
        for _ in 0..3 {
            for _ in 0..4 {
                health.record_failure("qwen");
            }
            health.record_success("qwen");
        }
        for _ in 0..4 {
            health.record_failure("qwen");
        }
        assert!(
            health.is_available("qwen"),
            "the circuit must still be closed — that is the whole point"
        );
        let score = health.score("qwen");
        assert!(score.is_degraded(), "15.8% success must read as degraded");
        assert!(
            score.price_penalty() > 1.14,
            "the penalty must be large enough to overcome a ~1.14x price gap, got {}",
            score.price_penalty()
        );

        let degraded = Router::new()
            .route(
                &simple_request(),
                &pricing,
                &health,
                &RoutingInputs::default(),
            )
            .unwrap();
        assert_eq!(
            degraded.served_model, "zai/glm-4-32b-0414-128k",
            "a sufficiently degraded provider must lose to the next cheapest healthy one"
        );
    }

    #[test]
    fn a_mildly_degraded_provider_keeps_a_large_enough_price_lead() {
        // The complement: routing must not be so reactive that any blip reshuffles
        // selection. A provider that is still winning 90% of its requests sits at the
        // degraded boundary, where the price penalty is exactly 1.0 — it keeps its
        // price lead over the next candidate outright.
        let pricing = pricing();
        let health = ProviderHealth::new();
        for _ in 0..9 {
            health.record_success("qwen");
        }
        health.record_failure("qwen");

        let decision = Router::new()
            .route(
                &simple_request(),
                &pricing,
                &health,
                &RoutingInputs::default(),
            )
            .unwrap();
        assert_eq!(
            decision.served_model, "qwen/qwen-turbo",
            "a 90%-success provider must keep the cheapest slot, got {}",
            decision.served_model
        );
    }

    #[test]
    fn a_healthy_provider_is_not_penalised_on_a_tiny_sample() {
        // One failure out of one attempt is not a 0% success rate, it is no information.
        // Without a minimum sample, a single blip would exile a healthy provider.
        let health = ProviderHealth::new();
        health.record_failure("openai");
        assert!(!health.score("openai").is_degraded());
        assert_eq!(health.score("openai").price_penalty(), 1.0);
    }

    #[test]
    fn max_tokens_counts_toward_the_context_a_candidate_must_fit() {
        // A 100k prompt asking for 32k of output needs 132k of context. Checking the
        // prompt alone routes it to a 128k model that will fail partway through
        // generation — a routable request turned into a mid-stream failure.
        let long_prompt = "word ".repeat(30_000); // ~37k tokens
        let request = NormalizedRequest {
            max_tokens: Some(100_000),
            ..NormalizedRequest::simple("gpt-4o", &long_prompt)
        };

        let decision = Router::new()
            .route(&request, &pricing(), &healthy(), &RoutingInputs::default())
            .unwrap();

        let served = pricing().get(&decision.served_model).cloned();
        if let Some(model) = served {
            assert!(
                model.context_window as u64 >= request.estimated_input_tokens() + 100_000,
                "{} has a {}-token window, too small for prompt + max_tokens",
                model.model_id,
                model.context_window
            );
        }
    }

    #[test]
    fn budget_pressure_tightens_the_tier_for_downgradable_requests() {
        // An organisation two dollars from a hard cap should be steered cheaper *before*
        // the budget check starts refusing requests outright.
        let pricing = pricing();
        let request = NormalizedRequest::simple("openai/gpt-4o", "Summarise this in a line.");

        let comfortable = Router::new()
            .route(&request, &pricing, &healthy(), &RoutingInputs::default())
            .unwrap();
        let critical = Router::new()
            .route(
                &request,
                &pricing,
                &healthy(),
                &RoutingInputs {
                    // Barely enough for one more request.
                    budget_headroom_mc: Some(200),
                    ..RoutingInputs::default()
                },
            )
            .unwrap();

        let tier_of = |id: &str| pricing.get(id).map(|m| m.tier);
        assert!(
            tier_of(&critical.served_model) <= tier_of(&comfortable.served_model),
            "budget pressure must not route *up*"
        );
    }

    #[test]
    fn budget_pressure_never_downgrades_a_complex_request() {
        // The quality guarantee outranks budget pressure. Serving a worse answer to save
        // money is the one trade this product must never make silently.
        let decision = Router::new()
            .route(
                &complex_request(),
                &pricing(),
                &healthy(),
                &RoutingInputs {
                    budget_headroom_mc: Some(1),
                    ..RoutingInputs::default()
                },
            )
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-4o");
    }

    #[test]
    fn a_routing_decision_explains_itself_in_the_customers_terms() {
        let decision = Router::new()
            .route(
                &simple_request(),
                &pricing(),
                &healthy(),
                &RoutingInputs::default(),
            )
            .unwrap();

        assert!(
            !decision.explanation.is_empty(),
            "every decision must be explainable"
        );
        let joined = decision.explanation.join(" ");
        assert!(
            joined.contains("classified"),
            "the explanation should name the classification: {joined}"
        );
        assert!(
            joined.contains(&decision.served_model),
            "the explanation should name the model that served it: {joined}"
        );
    }

    #[test]
    fn a_detected_task_domain_reaches_the_customer_facing_explanation() {
        // TaskDomain::preferred_providers() exists specifically to promote a model strong
        // on this class of work within `select_at_tier`'s candidate re-rank — this proves
        // that wiring is actually reachable end to end (classification -> re-rank ->
        // explanation), not just present in the code. The re-rank itself is a soft,
        // price-bounded nudge (see its own doc comment), so this does not assert which
        // model wins — only that a real domain detection surfaces to the customer, which is
        // the property most likely to silently break (an unused `Classification::domain`
        // read by nothing, the way several other "computed but never consulted" fields in
        // this project's own history turned out to be).
        let decision = Router::new()
            .route(
                &reasoning_domain_medium_request(),
                &pricing(),
                &healthy(),
                &RoutingInputs::default(),
            )
            .unwrap();

        let joined = decision.explanation.join(" ");
        assert!(
            joined.contains("task domain: reasoning"),
            "a reasoning-domain request's provider preference never reached the \
             explanation: {joined}"
        );
    }

    #[test]
    fn a_provider_outage_substitution_is_not_labelled_policy() {
        // Recording an outage as `policy` sent support looking for a policy that did not
        // exist, and hid the real cause from the incident timeline.
        let pricing = pricing();
        let health = ProviderHealth::new();
        for _ in 0..crate::engine::fallback::FAILURE_THRESHOLD {
            health.record_failure("openai");
        }
        assert!(!health.is_available("openai"));

        let decision = Router::new()
            .route(
                &complex_request(),
                &pricing,
                &health,
                &RoutingInputs::default(),
            )
            .unwrap();

        assert_eq!(decision.reason, RoutingReason::ProviderUnavailable);
        let joined = decision.explanation.join(" ");
        assert!(
            joined.contains("unavailable"),
            "the explanation must say the provider was down: {joined}"
        );
        assert!(
            joined.contains("not a cost optimisation") && joined.contains("no savings fee"),
            "an outage substitution nobody chose must say it is billed without a savings \
             fee: {joined}"
        );
        assert!(decision.forced_substitution);
    }

    #[test]
    fn the_bandit_can_reorder_candidates_but_never_widen_them() {
        // The bandit's job is to break ties among models the router already accepts.
        // Letting it add one would let outcome data override capability, allowlist, tier,
        // and availability filtering — every guarantee the router exists to enforce.
        let pricing = pricing();
        let bandit = RoutingBandit::new();

        let without = Router::new()
            .route(
                &simple_request(),
                &pricing,
                &healthy(),
                &RoutingInputs::default(),
            )
            .unwrap();

        // Teach the bandit that a *different* cheap model performs well.
        let alternative = pricing
            .cheaper_alternatives(
                "openai/gpt-4o",
                Requirements {
                    min_context: 0,
                    ..Requirements::default()
                },
            )
            .into_iter()
            .find(|m| m.model_id != without.served_model)
            .map(|m| m.model_id.clone())
            .expect("the seed table has several cheaper models");

        for _ in 0..50 {
            bandit.record(
                Complexity::Simple,
                &alternative,
                true,
                crate::money::MicroCents(10_000),
                crate::money::MicroCents(100),
            );
            bandit.record(
                Complexity::Simple,
                &without.served_model,
                false,
                crate::money::MicroCents(0),
                crate::money::MicroCents(100),
            );
        }

        let with = Router::new()
            .route(
                &simple_request(),
                &pricing,
                &healthy(),
                &RoutingInputs {
                    bandit: Some(&bandit),
                    ..RoutingInputs::default()
                },
            )
            .unwrap();

        // Whatever it picks, it must be one the router itself would have permitted.
        let permitted: Vec<String> = pricing
            .cheaper_alternatives(
                "openai/gpt-4o",
                Requirements {
                    min_context: simple_request().estimated_input_tokens() as u32,
                    ..Requirements::default()
                },
            )
            .into_iter()
            .map(|m| m.model_id.clone())
            .collect();
        assert!(
            permitted.contains(&with.served_model),
            "{} was not in the router's own candidate set",
            with.served_model
        );
    }

    #[test]
    fn routing_is_deterministic_without_a_bandit() {
        // Reproducibility from a usage record depends on this. Two identical requests with
        // identical inputs must produce identical decisions.
        let pricing = pricing();
        let health = healthy();
        let first = Router::new()
            .route(
                &simple_request(),
                &pricing,
                &health,
                &RoutingInputs::default(),
            )
            .unwrap();
        for _ in 0..20 {
            let again = Router::new()
                .route(
                    &simple_request(),
                    &pricing,
                    &health,
                    &RoutingInputs::default(),
                )
                .unwrap();
            assert_eq!(first.served_model, again.served_model);
        }
    }

    #[test]
    fn simple_requests_route_to_a_cheaper_model() {
        let decision = Router::new()
            .route(
                &simple_request(),
                &pricing(),
                &healthy(),
                &RoutingInputs::default(),
            )
            .unwrap();
        assert_ne!(decision.served_model, "openai/gpt-4o");
        assert_eq!(decision.reason, RoutingReason::Complexity);
        assert!(decision.candidates_considered > 0);
    }

    #[test]
    fn a_chat_request_is_never_routed_to_an_embedding_model() {
        // The single most severe bug this file has had. `text-embedding-3-small` prices
        // at $0.02/Mtok input and $0.00 output — the cheapest row in the entire seed
        // table by a wide margin — and, before `Requirements::chat` existed, reported
        // `supports_tools: false` and `supports_vision: false`, which satisfied every
        // filter a plain chat request imposed. Every simple chat request was being routed
        // to a model that cannot answer one. A prior version of this exact test asserted
        // only `served_model != requested_model` and passed throughout, which is why this
        // needs its own explicit, unambiguous assertion rather than living inside a
        // broader one.
        let decision = Router::new()
            .route(
                &simple_request(),
                &pricing(),
                &healthy(),
                &RoutingInputs::default(),
            )
            .unwrap();
        assert!(
            !decision.served_model.contains("embedding"),
            "routed a chat request to {}",
            decision.served_model
        );

        let cheap_request = NormalizedRequest::simple("openai/gpt-4o-mini", "hi");
        let decision = Router::new()
            .route(
                &cheap_request,
                &pricing(),
                &healthy(),
                &RoutingInputs::default(),
            )
            .unwrap();
        assert!(!decision.served_model.contains("embedding"));
    }

    #[test]
    fn embedding_models_are_excluded_from_every_capability_filter() {
        // The property that actually closes the bug, checked directly against the
        // pricing table rather than through one routing decision: no embedding model may
        // ever satisfy a `chat: true` requirement, regardless of context window or price.
        for model in pricing().all() {
            if model.model_id.contains("embedding") {
                assert!(
                    !model.supports_chat,
                    "{} must not claim chat support",
                    model.model_id
                );
                assert!(
                    !PricingTable::satisfies(model, Requirements::default()),
                    "{} satisfied the default (chat-required) requirements",
                    model.model_id
                );
            }
        }
    }

    #[test]
    fn complex_requests_are_never_downgraded() {
        // The quality guarantee. This is the single most important test in the router.
        let decision = Router::new()
            .route(
                &complex_request(),
                &pricing(),
                &healthy(),
                &RoutingInputs::default(),
            )
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-4o");
        assert!(decision.is_passthrough());
    }

    #[test]
    fn tool_requests_never_route_cheap() {
        let mut request = simple_request();
        request.tools = vec![serde_json::json!({"type": "function", "function": {"name": "f"}})];
        let decision = Router::new()
            .route(&request, &pricing(), &healthy(), &RoutingInputs::default())
            .unwrap();
        let table = pricing();
        let served = table.get(&decision.served_model).unwrap();
        assert!(
            served.tier >= ModelTier::Mid,
            "Tool request routed to cheap tier: {}",
            served.model_id
        );
        assert!(served.supports_tools);
    }

    #[test]
    fn the_passthrough_hint_always_wins() {
        // Part 13 item 5: the escape hatch must always be available.
        let inputs = RoutingInputs {
            hint: RoutingHint::Passthrough,
            ..Default::default()
        };
        let decision = Router::new()
            .route(&simple_request(), &pricing(), &healthy(), &inputs)
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-4o");
        assert_eq!(decision.reason, RoutingReason::UserOverride);
    }

    #[test]
    fn passthrough_hint_outranks_policy() {
        let policy = RoutingPolicy::from_json(
            r#"[{"when": {}, "then": {"pin_model": "openai/gpt-4o-mini"}}]"#,
        );
        let inputs = RoutingInputs {
            hint: RoutingHint::Passthrough,
            policy: Some(&policy),
            ..Default::default()
        };
        let decision = Router::new()
            .route(&simple_request(), &pricing(), &healthy(), &inputs)
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-4o");
    }

    #[test]
    fn unknown_models_pass_through_untouched() {
        // Never substitute for something we cannot price — we have no basis to compare.
        let request = NormalizedRequest::simple("some-private-finetune-v3", "hi");
        let decision = Router::new()
            .route(&request, &pricing(), &healthy(), &RoutingInputs::default())
            .unwrap();
        assert_eq!(decision.served_model, "some-private-finetune-v3");
        assert_eq!(decision.reason, RoutingReason::Passthrough);
    }

    #[test]
    fn policies_can_pin_a_model() {
        let policy = RoutingPolicy::from_json(
            r#"[{"when": {"complexity": "simple"}, "then": {"pin_model": "google/gemini-2.5-flash"}}]"#,
        );
        let inputs = RoutingInputs {
            policy: Some(&policy),
            ..Default::default()
        };
        let decision = Router::new()
            .route(&simple_request(), &pricing(), &healthy(), &inputs)
            .unwrap();
        assert_eq!(decision.served_model, "google/gemini-2.5-flash");
        assert_eq!(decision.reason, RoutingReason::Policy);
    }

    #[test]
    fn policies_can_deny_a_request() {
        let policy = RoutingPolicy::from_json(
            r#"[{"when": {"model_requested": "gpt-4o"}, "then": {"deny": true}}]"#,
        );
        let inputs = RoutingInputs {
            policy: Some(&policy),
            ..Default::default()
        };
        let err = Router::new()
            .route(&simple_request(), &pricing(), &healthy(), &inputs)
            .unwrap_err();
        assert_eq!(err.error_type(), "model_not_allowed");
    }

    #[test]
    fn policies_can_force_passthrough_for_a_model_family() {
        let policy = RoutingPolicy::from_json(
            r#"[{"when": {"model_requested": "gpt-4*"}, "then": {"passthrough": true}}]"#,
        );
        let inputs = RoutingInputs {
            policy: Some(&policy),
            ..Default::default()
        };
        let decision = Router::new()
            .route(&simple_request(), &pricing(), &healthy(), &inputs)
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-4o");
        assert_eq!(decision.reason, RoutingReason::Policy);
    }

    #[test]
    fn a_policy_can_set_the_routing_mode_for_a_matched_request() {
        // A medium request the caller left on `auto` (balanced -> mid tier) gets pushed to
        // economy (medium -> cheap tier) by a policy naming this team, without the policy
        // author having to know or name a specific tier.
        let policy = RoutingPolicy::from_json(
            r#"[{"when": {"team": "interns"}, "then": {"routing_mode": "economy"}}]"#,
        );
        let inputs = RoutingInputs {
            policy: Some(&policy),
            team: Some("interns".to_string()),
            hint: RoutingHint::Auto,
            ..Default::default()
        };
        let decision = Router::new()
            .route(&medium_request(), &pricing(), &healthy(), &inputs)
            .unwrap();
        let served_tier = pricing().get(&decision.served_model).unwrap().tier;
        assert_eq!(
            served_tier,
            ModelTier::Cheap,
            "the policy's routing_mode should have pushed this to economy's medium tier"
        );
    }

    #[test]
    fn a_policy_set_routing_mode_still_cannot_touch_a_complex_request() {
        // Same policy, but a complex request: the mode ladder itself refuses to downgrade
        // complex under any mode, and that guarantee must survive a policy setting the mode
        // rather than only holding for a caller-sent header.
        let policy = RoutingPolicy::from_json(
            r#"[{"when": {"team": "interns"}, "then": {"routing_mode": "economy"}}]"#,
        );
        let inputs = RoutingInputs {
            policy: Some(&policy),
            team: Some("interns".to_string()),
            hint: RoutingHint::Auto,
            ..Default::default()
        };
        let decision = Router::new()
            .route(&complex_request(), &pricing(), &healthy(), &inputs)
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-4o");
    }

    #[test]
    fn user_scoped_policies_match_the_keys_assignee() {
        let policy = RoutingPolicy::from_json(
            r#"[{"when": {"user": "intern@example.com"}, "then": {"passthrough": true}}]"#,
        );
        let inputs = RoutingInputs {
            policy: Some(&policy),
            user: Some("intern@example.com".to_string()),
            ..Default::default()
        };
        let decision = Router::new()
            .route(&simple_request(), &pricing(), &healthy(), &inputs)
            .unwrap();
        assert_eq!(decision.reason, RoutingReason::Policy);

        // A different (or absent) assignee must not match someone else's rule.
        let inputs_other = RoutingInputs {
            policy: Some(&policy),
            user: Some("someone-else@example.com".to_string()),
            ..Default::default()
        };
        let decision_other = Router::new()
            .route(&simple_request(), &pricing(), &healthy(), &inputs_other)
            .unwrap();
        assert_ne!(decision_other.reason, RoutingReason::Policy);
    }

    #[test]
    fn policy_routing_mode_condition_matches_virtual_model_without_header() {
        let policy = RoutingPolicy::from_json(
            r#"[{"when": {"routing_mode": "economy"}, "then": {"pin_model": "openai/gpt-4o-mini"}}]"#,
        );
        let inputs = RoutingInputs {
            policy: Some(&policy),
            hint: RoutingHint::Auto,
            ..Default::default()
        };
        let mut req = simple_request();
        req.model = "economy".to_string();
        let decision = Router::new()
            .route(&req, &pricing(), &healthy(), &inputs)
            .unwrap();
        assert_eq!(decision.reason, RoutingReason::Policy);
        assert_eq!(decision.served_model, "openai/gpt-4o-mini");
    }

    /// The table a deployment serves from: the seed with every provider retirement
    /// applied (`with_seed_data` keeps the Gemini 2.5 models active for the replayed
    /// routing baselines).
    fn runtime_pricing() -> PricingTable {
        PricingTable::from_models(crate::metering::pricing::merge_with_seed(Vec::new()))
    }

    #[test]
    fn pq003_a_policy_pinning_a_retired_model_passes_through_instead_of_dispatching_it() {
        // Retired models now stay in the table so that they stay priced. A pin used to
        // find one with `get` and dispatch every matching request to a model Google answers
        // with a 404, to be served by a third model through fallback. Before inactive rows
        // were kept, the pin target was unknown and the request passed through.
        let pricing = runtime_pricing();
        assert!(!pricing.get("google/gemini-2.5-flash").unwrap().is_active);
        let policy = RoutingPolicy::from_json(
            r#"[{"when": {}, "then": {"pin_model": "google/gemini-2.5-flash"}}]"#,
        );
        let inputs = RoutingInputs {
            policy: Some(&policy),
            ..Default::default()
        };
        let decision = Router::new()
            .route(&simple_request(), &pricing, &healthy(), &inputs)
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-4o");
        assert_eq!(decision.reason, RoutingReason::Policy);
    }

    #[test]
    fn a_policy_pinning_a_price_alias_serves_that_alias_exactly() {
        // Track Q review round 3: price aliases are inactive so that Aegis never offers or
        // chooses them by itself, and a pin looked its target up with `get_active`, so a
        // pin to `gemini-flash-latest` read as an unknown pin and the request passed
        // through on the model the caller named — Fable 5.1 at $10 / $50 instead of Google
        // at $0.75 / $3.75 — under an explanation saying the policy required that.
        let pricing = runtime_pricing();
        for (alias, _, _) in crate::metering::pricing::PRICE_ALIASES {
            assert!(
                !pricing.get(alias).unwrap().is_active,
                "{alias} is inactive"
            );
            let policy = RoutingPolicy::from_json(&format!(
                r#"[{{"when": {{}}, "then": {{"pin_model": "{alias}"}}}}]"#
            ));
            let inputs = RoutingInputs {
                policy: Some(&policy),
                ..Default::default()
            };
            let decision = Router::new()
                .route(
                    &NormalizedRequest::simple("anthropic/claude-fable-5-1", "hi"),
                    &pricing,
                    &healthy(),
                    &inputs,
                )
                .unwrap();
            assert_eq!(decision.served_model, *alias);
            assert_eq!(decision.provider, "google");
            assert!(decision.exact, "a pin is served by its model only (LQ-002)");
            assert_eq!(decision.reason, RoutingReason::Policy);
            assert!(
                decision.explanation[0].contains("pins this request to"),
                "{:?}",
                decision.explanation
            );
        }
    }

    #[test]
    fn conversation_affinity_to_a_price_alias_holds() {
        // A conversation served on `gemini-flash-latest` (named by the caller) keeps its
        // upstream prompt cache: the alias is inactive only so that Aegis never picks it
        // by itself (track Q review round 3).
        let pricing = runtime_pricing();
        let inputs = RoutingInputs {
            affinity_model: Some("google/gemini-flash-latest".to_string()),
            ..RoutingInputs::default()
        };
        let decision = Router::new()
            .route(&simple_request(), &pricing, &healthy(), &inputs)
            .unwrap();
        assert_eq!(decision.served_model, "google/gemini-flash-latest");
        assert!(!decision.exact);
        assert!(decision.explanation[0].contains("conversation affinity"));

        // The rest of reachability still applies: Google said it has no such model.
        let alias = pricing.get("google/gemini-flash-latest").unwrap();
        let mut evidence = crate::engine::reachability::Evidence::default();
        evidence
            .unavailable
            .insert(crate::engine::reachability::availability_id(
                alias, &pricing,
            ));
        let inputs = RoutingInputs {
            evidence: Some(&evidence),
            ..inputs
        };
        let decision = Router::new()
            .route(&simple_request(), &pricing, &healthy(), &inputs)
            .unwrap();
        assert_ne!(decision.served_model, "google/gemini-flash-latest");
    }

    #[test]
    fn on_pooled_keys_a_model_the_table_cannot_price_is_refused() {
        // Track Q review round 3: discovery records a newly listed id as "discovered,
        // unpriced", so the table cannot price it; passed through on the platform's
        // pooled keys it was dispatched on a key Aegis pays for and metered at $0.
        let pricing = runtime_pricing();
        let request = NormalizedRequest::simple("openai/gpt-7-preview", "hi");
        assert!(pricing.billing_row(&request.model).is_none());
        for hint in [RoutingHint::Auto, RoutingHint::Passthrough] {
            let pooled = RoutingInputs {
                hint,
                pooled_keys: true,
                ..RoutingInputs::default()
            };
            match Router::new().route(&request, &pricing, &healthy(), &pooled) {
                Err(AegisError::ModelNotAllowed(message)) => {
                    assert!(message.contains("no price on this platform"), "{message}")
                }
                other => panic!("{hint:?}: {other:?}"),
            }
        }

        // On the organisation's own keys it passes through as before: it pays its provider.
        let decision = Router::new()
            .route(&request, &pricing, &healthy(), &RoutingInputs::default())
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-7-preview");

        // A dated snapshot with no row of its own is billed as its model, so it is priced.
        let snapshot = NormalizedRequest::simple("anthropic/claude-haiku-4-5-20251001", "hi");
        assert!(pricing.billing_row(&snapshot.model).is_some());
        let pooled = RoutingInputs {
            hint: RoutingHint::Passthrough,
            pooled_keys: true,
            ..RoutingInputs::default()
        };
        assert!(Router::new()
            .route(&snapshot, &pricing, &healthy(), &pooled)
            .is_ok());
    }

    #[test]
    fn on_pooled_keys_a_model_priced_only_by_a_discovery_guess_is_refused() {
        // Integration review (release 2): a row the first model discovery priced by guess
        // still loads and still bills. Named by a caller — the passthrough hint, or a
        // complex request the router keeps on its model — it was served on a pooled key
        // and billed at the guess, not the provider's price.
        let mut models = crate::metering::pricing::merge_with_seed(Vec::new());
        let mut guessed = models
            .iter()
            .find(|m| m.model_id == "openai/gpt-5.4")
            .unwrap()
            .clone();
        guessed.model_id = "openai/gpt-5.5-pro-guess".to_string();
        guessed.display_name = "GPT-5.5 Pro (discovered)".to_string();
        guessed.source = format!(
            "{} live /models endpoint",
            crate::engine::reachability::LEGACY_DISCOVERED
        );
        guessed.is_active = false;
        models.push(guessed.clone());
        let pricing = PricingTable::from_models(models);
        assert!(crate::engine::reachability::is_unpriced(
            pricing.get(&guessed.model_id).unwrap()
        ));

        for hint in [
            RoutingHint::Passthrough,
            RoutingHint::Auto,
            RoutingHint::Quality,
        ] {
            let pooled = RoutingInputs {
                hint,
                pooled_keys: true,
                ..RoutingInputs::default()
            };
            match Router::new().route(
                &complex_naming(&guessed.model_id),
                &pricing,
                &healthy(),
                &pooled,
            ) {
                Err(AegisError::ModelNotAllowed(message)) => {
                    assert!(message.contains("no verified price"), "{message}")
                }
                other => panic!("{hint:?}: {other:?}"),
            }
            // On the organisation's own keys it is served: the organisation pays its
            // provider, and the request is billed at the row it named.
            let own = RoutingInputs {
                hint,
                ..RoutingInputs::default()
            };
            let decision = Router::new()
                .route(
                    &complex_naming(&guessed.model_id),
                    &pricing,
                    &healthy(),
                    &own,
                )
                .unwrap();
            assert_eq!(decision.served_model, guessed.model_id, "{hint:?}");
        }

        // A verified model is still served on the pool by name.
        let pooled = RoutingInputs {
            hint: RoutingHint::Passthrough,
            pooled_keys: true,
            ..RoutingInputs::default()
        };
        let decision = Router::new()
            .route(
                &complex_naming("openai/gpt-5.4"),
                &pricing,
                &healthy(),
                &pooled,
            )
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-5.4");
    }

    #[test]
    fn a_dated_snapshot_is_held_to_its_models_plan_ceiling() {
        // Integration review (release 2): a snapshot billed as its model (`billing_row`)
        // took the unknown-model passthrough, which applies no plan ceiling, so a free plan
        // (ceiling Cheap) on the pooled keys was served a frontier snapshot at Fable's price.
        let table = runtime_pricing();
        let snapshot = "anthropic/claude-fable-5-1-20261001";
        assert!(table.get(snapshot).is_none());
        assert_eq!(
            table.billing_row(snapshot).unwrap().model_id,
            "anthropic/claude-fable-5-1"
        );
        for hint in [RoutingHint::Auto, RoutingHint::Passthrough] {
            let free = RoutingInputs {
                hint,
                plan_tier_ceiling: Some(ModelTier::Cheap),
                pooled_keys: true,
                ..RoutingInputs::default()
            };
            let decision = Router::new()
                .route(&complex_naming(snapshot), &table, &healthy(), &free)
                .unwrap();
            let served = table.get(&decision.served_model).unwrap();
            assert!(served.tier <= ModelTier::Cheap, "{hint:?}: {served:?}");
            assert!(
                decision.explanation.join(" ").contains("above your plan"),
                "{:?}",
                decision.explanation
            );
        }
        // Within the plan it is still sent exactly as requested.
        let decision = Router::new()
            .route(
                &complex_naming(snapshot),
                &table,
                &healthy(),
                &RoutingInputs::default(),
            )
            .unwrap();
        assert_eq!(decision.served_model, snapshot);
    }

    #[test]
    fn pq003_conversation_affinity_to_a_retired_model_is_dropped() {
        // GPT-4.1 nano is cheaper than the requested GPT-4o, so before it was retired the
        // affinity pin would have held; a shut-down model's prompt cache is gone with it.
        let pricing = runtime_pricing();
        assert!(!pricing.get("openai/gpt-4.1-nano").unwrap().is_active);
        let inputs = RoutingInputs {
            affinity_model: Some("openai/gpt-4.1-nano".to_string()),
            ..RoutingInputs::default()
        };
        let decision = Router::new()
            .route(&simple_request(), &pricing, &healthy(), &inputs)
            .unwrap();
        assert_ne!(decision.served_model, "openai/gpt-4.1-nano");
        assert!(decision
            .explanation
            .iter()
            .all(|line| !line.contains("conversation affinity")));
    }

    #[test]
    fn a_policy_pinning_an_unknown_model_passes_through_rather_than_failing() {
        let policy =
            RoutingPolicy::from_json(r#"[{"when": {}, "then": {"pin_model": "does/not-exist"}}]"#);
        let inputs = RoutingInputs {
            policy: Some(&policy),
            ..Default::default()
        };
        let decision = Router::new()
            .route(&simple_request(), &pricing(), &healthy(), &inputs)
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-4o");
    }

    #[test]
    fn allowlists_are_respected() {
        let inputs = RoutingInputs {
            allowed_models: Some(vec!["openai/gpt-4o".into(), "openai/gpt-4o-mini".into()]),
            ..Default::default()
        };
        let decision = Router::new()
            .route(&simple_request(), &pricing(), &healthy(), &inputs)
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-4o-mini");
    }

    #[test]
    fn allowlists_accept_bare_names() {
        let inputs = RoutingInputs {
            allowed_models: Some(vec!["gpt-4o".into(), "gpt-4o-mini".into()]),
            ..Default::default()
        };
        let decision = Router::new()
            .route(&simple_request(), &pricing(), &healthy(), &inputs)
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-4o-mini");
    }

    #[test]
    fn a_plan_ceiling_caps_even_a_passthrough_request() {
        // A free-tier org asking for a frontier model gets the best model its plan allows,
        // not an error and not the frontier model.
        let inputs = RoutingInputs {
            plan_tier_ceiling: Some(ModelTier::Cheap),
            ..Default::default()
        };
        let decision = Router::new()
            .route(&complex_request(), &pricing(), &healthy(), &inputs)
            .unwrap();
        let served = pricing().get(&decision.served_model).unwrap().tier;
        assert_eq!(served, ModelTier::Cheap);
    }

    #[test]
    fn circuit_open_providers_are_skipped() {
        let health = ProviderHealth::new();
        // Take OpenAI down; a simple gpt-4o request must route to another provider.
        for _ in 0..10 {
            health.record_failure("openai");
        }
        assert!(!health.is_available("openai"));

        let decision = Router::new()
            .route(
                &simple_request(),
                &pricing(),
                &health,
                &RoutingInputs::default(),
            )
            .unwrap();
        assert_ne!(
            decision.provider, "openai",
            "routed to a provider with an open circuit"
        );
    }

    #[test]
    fn routing_never_promotes_to_a_more_expensive_model() {
        // Asking for a cheap model must never cost more than asking for it directly.
        let table = pricing();
        let request = NormalizedRequest::simple("gpt-4o-mini", "What is 2+2?");
        let decision = Router::new()
            .route(&request, &table, &healthy(), &RoutingInputs::default())
            .unwrap();

        let requested_price = table.get("gpt-4o-mini").unwrap().blended_per_mtok();
        let served_price = table
            .get(&decision.served_model)
            .unwrap()
            .blended_per_mtok();
        assert!(
            served_price <= requested_price,
            "routed from {} to a pricier {}",
            request.model,
            decision.served_model
        );
    }

    #[test]
    fn vision_requests_only_route_to_vision_capable_models() {
        let mut request = simple_request();
        request.messages = vec![Message {
            role: Role::User,
            content: Some(crate::types::Content::Parts(vec![
                serde_json::json!({"type": "text", "text": "what is this"}),
                serde_json::json!({"type": "image_url", "image_url": {"url": "https://x/y.png"}}),
            ])),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        }];

        let table = pricing();
        let decision = Router::new()
            .route(&request, &table, &healthy(), &RoutingInputs::default())
            .unwrap();
        assert!(
            table.get(&decision.served_model).unwrap().supports_vision,
            "{} cannot handle images",
            decision.served_model
        );
    }

    #[test]
    fn routing_is_deterministic() {
        let table = pricing();
        let health = healthy();
        let first = Router::new()
            .route(
                &simple_request(),
                &table,
                &health,
                &RoutingInputs::default(),
            )
            .unwrap();
        for _ in 0..10 {
            let again = Router::new()
                .route(
                    &simple_request(),
                    &table,
                    &health,
                    &RoutingInputs::default(),
                )
                .unwrap();
            assert_eq!(first, again);
        }
    }

    #[test]
    fn provider_inference_covers_the_common_prefixes() {
        assert_eq!(infer_provider("openai/gpt-4o"), "openai");
        assert_eq!(infer_provider("gpt-4o"), "openai");
        assert_eq!(infer_provider("o3"), "openai");
        assert_eq!(infer_provider("claude-sonnet-4-5"), "anthropic");
        assert_eq!(infer_provider("gemini-2.5-pro"), "google");
        assert_eq!(infer_provider("my-local-llama"), "custom");
    }

    #[test]
    fn tier_ceilings_combine_to_the_stricter_one() {
        assert_eq!(
            combine_ceilings(Some(ModelTier::Premium), Some(ModelTier::Cheap)),
            Some(ModelTier::Cheap)
        );
        assert_eq!(
            combine_ceilings(Some(ModelTier::Mid), None),
            Some(ModelTier::Mid)
        );
        assert_eq!(
            combine_ceilings(None, Some(ModelTier::Mid)),
            Some(ModelTier::Mid)
        );
        assert_eq!(combine_ceilings(None, None), None);
    }

    #[test]
    fn a_savings_opportunity_actually_saves_money() {
        // The commercial premise, asserted directly: the routed model must cost less than
        // the requested one for a representative simple request.
        let table = pricing();
        let decision = Router::new()
            .route(
                &simple_request(),
                &table,
                &healthy(),
                &RoutingInputs::default(),
            )
            .unwrap();

        let baseline = table.cost("gpt-4o", 1_000, 500).unwrap();
        let actual = table.cost(&decision.served_model, 1_000, 500).unwrap();
        assert!(
            actual < baseline,
            "routing produced no saving: {actual} vs {baseline}"
        );
    }

    #[test]
    fn conversation_affinity_pins_model_across_turns() {
        let table = pricing();
        let health = healthy();
        let request = simple_request();

        let inputs = RoutingInputs {
            affinity_model: Some("gpt-4o-mini".to_string()),
            ..RoutingInputs::default()
        };

        let decision = Router::new()
            .route(&request, &table, &health, &inputs)
            .unwrap();

        assert_eq!(decision.served_model, "openai/gpt-4o-mini");
        assert!(decision.explanation[0].contains("conversation affinity"));
    }

    #[test]
    fn affinity_never_serves_a_pricier_model_than_this_turn_requested() {
        // The billing-integrity guard. The affinity key does not include the requested
        // model, so a mid-conversation switch to a cheaper model still finds a pin from
        // an earlier, pricier turn. Without the price guard the router served the pin:
        // actual above baseline, negative savings on the dashboard. Reproduced from a
        // real deployment's savings report (requested a $0.02/Mtok model, was served a
        // ~$0.14/Mtok pin, displayed -$0.000267 "saved").
        let table = pricing();
        let health = healthy();
        // Turn N requested gpt-4o (premium) and was pinned... but this turn explicitly
        // asks for the cheap glm-tier equivalent. The pin must not win.
        let mut request = simple_request();
        request.model = "google/gemini-2.5-flash-lite".to_string();

        let inputs = RoutingInputs {
            affinity_model: Some("openai/gpt-4o-mini".to_string()),
            ..RoutingInputs::default()
        };

        let decision = Router::new()
            .route(&request, &table, &health, &inputs)
            .unwrap();

        assert_ne!(
            decision.served_model, "openai/gpt-4o-mini",
            "a pin may not serve a model pricier than the one requested this turn"
        );
        let requested_price = table
            .get("google/gemini-2.5-flash-lite")
            .unwrap()
            .blended_per_mtok();
        let served_price = table
            .get(&decision.served_model)
            .unwrap()
            .blended_per_mtok();
        assert!(
            served_price <= requested_price,
            "served {} at {:?} mc/Mtok blended, above the requested model's {:?}",
            decision.served_model,
            served_price,
            requested_price
        );
        assert!(
            !decision.explanation[0].contains("conversation affinity"),
            "the rejected pin must not be reported as the reason"
        );
    }

    #[test]
    fn affinity_still_pins_when_the_pinned_model_is_not_pricier() {
        // The guard must not over-fire: pinning within (or below) the requested model's
        // price is the whole point of the feature — keeping the KV cache warm.
        let table = pricing();
        let health = healthy();
        let request = simple_request(); // requests openai/gpt-4o (premium)

        let inputs = RoutingInputs {
            affinity_model: Some("gpt-4o-mini".to_string()), // strictly cheaper
            ..RoutingInputs::default()
        };

        let decision = Router::new()
            .route(&request, &table, &health, &inputs)
            .unwrap();

        assert_eq!(decision.served_model, "openai/gpt-4o-mini");
        assert!(decision.explanation[0].contains("conversation affinity"));
    }

    #[test]
    fn affinity_cannot_bypass_the_plan_tier_ceiling() {
        // A Cheap-ceiling plan must not keep receiving a Premium pin that an earlier
        // turn (before the ceiling applied, or served by a different key) established.
        let table = pricing();
        let health = healthy();
        let mut request = simple_request();
        request.model = "google/gemini-2.5-flash".to_string(); // mid tier

        let inputs = RoutingInputs {
            affinity_model: Some("openai/gpt-4o-mini".to_string()), // cheap tier, fine — but use a premium pin to prove the ceiling bites
            plan_tier_ceiling: None,
            ..RoutingInputs::default()
        };
        // Sanity: without a ceiling the pin applies.
        let decision = Router::new()
            .route(&request, &table, &health, &inputs)
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-4o-mini");

        // Now the same pin above a Cheap ceiling: the pin must be rejected and normal
        // selection run under the ceiling instead.
        let inputs = RoutingInputs {
            affinity_model: Some("openai/gpt-4o".to_string()), // premium, pricier AND above ceiling
            plan_tier_ceiling: Some(ModelTier::Cheap),
            ..RoutingInputs::default()
        };
        let decision = Router::new()
            .route(&request, &table, &health, &inputs)
            .unwrap();
        assert_ne!(
            decision.served_model, "openai/gpt-4o",
            "affinity must not bypass the plan tier ceiling"
        );
    }

    // -----------------------------------------------------------------------
    // Routing modes.
    //
    // `RoutingHint::Cheap` was parsed from the header and then never branched on:
    // the router only ever tested for `Passthrough`, so a caller asking to save
    // money got default behaviour and no indication that their request had been
    // ignored. These prove each mode now changes what actually gets served.
    // -----------------------------------------------------------------------

    fn medium_request() -> NormalizedRequest {
        // Explanatory, no code, no tools — lands in the medium band.
        NormalizedRequest::simple(
            "openai/gpt-4o",
            "Explain the difference between TCP and UDP in a few paragraphs.",
        )
    }

    fn tier_of(table: &PricingTable, model: &str) -> ModelTier {
        table.get(model).expect("served model must be priced").tier
    }

    #[test]
    fn economy_mode_sends_a_medium_request_cheaper_than_balanced_does() {
        // The whole point of the mode: it trades harder than the default. Before this,
        // `cheap` and `auto` produced byte-identical decisions.
        let table = pricing();
        let request = medium_request();
        assert_eq!(
            Router::new().classify(&request).complexity,
            Complexity::Medium,
            "this test is calibrated on a medium-band prompt"
        );

        let balanced = Router::new()
            .route(
                &request,
                &table,
                &healthy(),
                &RoutingInputs {
                    hint: RoutingHint::Balanced,
                    ..RoutingInputs::default()
                },
            )
            .unwrap();
        let economy = Router::new()
            .route(
                &request,
                &table,
                &healthy(),
                &RoutingInputs {
                    hint: RoutingHint::Economy,
                    ..RoutingInputs::default()
                },
            )
            .unwrap();

        assert!(
            tier_of(&table, &economy.served_model) <= tier_of(&table, &balanced.served_model),
            "economy ({}) must not be more expensive than balanced ({})",
            economy.served_model,
            balanced.served_model
        );
    }

    #[test]
    fn quality_mode_refuses_to_downgrade_a_medium_request() {
        // The complement: a mode that trades *less* than the default, for traffic where a
        // marginal saving is not worth a marginal risk.
        let table = pricing();
        let request = medium_request();

        let decision = Router::new()
            .route(
                &request,
                &table,
                &healthy(),
                &RoutingInputs {
                    hint: RoutingHint::Quality,
                    ..RoutingInputs::default()
                },
            )
            .unwrap();

        assert_eq!(
            decision.served_model, "openai/gpt-4o",
            "quality mode must serve a medium request on the requested model"
        );
    }

    #[test]
    fn quality_mode_still_takes_the_free_saving_on_a_simple_request() {
        // Quality is not passthrough. A trivial question still moves off a frontier model.
        let table = pricing();
        let decision = Router::new()
            .route(
                &simple_request(),
                &table,
                &healthy(),
                &RoutingInputs {
                    hint: RoutingHint::Quality,
                    ..RoutingInputs::default()
                },
            )
            .unwrap();

        assert_ne!(
            decision.served_model, "openai/gpt-4o",
            "quality mode should still downgrade a trivial request"
        );
    }

    #[test]
    fn no_mode_downgrades_a_complex_request() {
        // The guarantee, exercised through the real router in every mode rather than only
        // against the mode table.
        let table = pricing();
        for mode in [
            RoutingHint::Auto,
            RoutingHint::Balanced,
            RoutingHint::Quality,
            RoutingHint::Economy,
            RoutingHint::Passthrough,
        ] {
            let decision = Router::new()
                .route(
                    &complex_request(),
                    &table,
                    &healthy(),
                    &RoutingInputs {
                        hint: mode,
                        ..RoutingInputs::default()
                    },
                )
                .unwrap();
            assert_eq!(
                decision.served_model, "openai/gpt-4o",
                "{mode:?} downgraded a complex request"
            );
        }
    }

    #[test]
    fn the_legacy_cheap_header_now_actually_routes_cheaply() {
        // The defect this closes, stated as the customer would experience it: sending the
        // documented `cheap` header used to change nothing at all.
        let table = pricing();
        let request = medium_request();

        let ignored_before = Router::new()
            .route(
                &request,
                &table,
                &healthy(),
                &RoutingInputs {
                    hint: RoutingHint::Auto,
                    ..RoutingInputs::default()
                },
            )
            .unwrap();
        let with_cheap_header = Router::new()
            .route(
                &request,
                &table,
                &healthy(),
                &RoutingInputs {
                    hint: RoutingHint::parse(Some("cheap")),
                    ..RoutingInputs::default()
                },
            )
            .unwrap();

        assert!(
            tier_of(&table, &with_cheap_header.served_model)
                <= tier_of(&table, &ignored_before.served_model),
            "the cheap header must now produce a cheaper-or-equal tier, not be ignored"
        );
    }

    #[test]
    fn unconfigured_requested_provider_substitutes_configured_provider_on_complex_request() {
        let table = pricing();
        let mut configured = std::collections::HashSet::new();
        configured.insert("google".to_string());

        let decision = Router::new()
            .route(
                &complex_request(),
                &table,
                &healthy(),
                &RoutingInputs {
                    hint: RoutingHint::Auto,
                    configured_providers: Some(configured),
                    ..RoutingInputs::default()
                },
            )
            .unwrap();

        assert_eq!(
            decision.provider, "google",
            "should route to configured google provider rather than unconfigured openai"
        );
    }

    #[test]
    fn is_allowed_supports_provider_scoping() {
        let inputs_google = RoutingInputs {
            allowed_models: Some(vec!["google".to_string()]),
            ..RoutingInputs::default()
        };
        assert!(is_allowed("google/gemini-1.5-flash", &inputs_google));
        assert!(is_allowed("gemini-1.5-pro", &inputs_google));
        assert!(!is_allowed("groq/llama-3.3-70b-versatile", &inputs_google));
        assert!(!is_allowed("openai/gpt-4o", &inputs_google));

        let inputs_groq_wildcard = RoutingInputs {
            allowed_models: Some(vec!["groq/*".to_string()]),
            ..RoutingInputs::default()
        };
        assert!(is_allowed(
            "groq/llama-3.3-70b-versatile",
            &inputs_groq_wildcard
        ));
        assert!(!is_allowed(
            "google/gemini-1.5-flash",
            &inputs_groq_wildcard
        ));
    }

    #[test]
    fn is_allowed_supports_granular_model_scoping() {
        let inputs_mixed = RoutingInputs {
            allowed_models: Some(vec![
                "anthropic/claude-3-5-sonnet".to_string(),
                "anthropic/claude-3-5-haiku".to_string(),
                "openai/*".to_string(),
            ]),
            ..RoutingInputs::default()
        };
        // Allowed exact models from anthropic (both canonical and bare)
        assert!(is_allowed("anthropic/claude-3-5-sonnet", &inputs_mixed));
        assert!(is_allowed("claude-3-5-sonnet", &inputs_mixed));
        assert!(is_allowed("anthropic/claude-3-5-haiku", &inputs_mixed));
        assert!(is_allowed("claude-3-5-haiku", &inputs_mixed));

        // Disallowed expensive models from anthropic
        assert!(!is_allowed("anthropic/claude-fable-5", &inputs_mixed));
        assert!(!is_allowed("claude-fable-5", &inputs_mixed));
        assert!(!is_allowed("anthropic/claude-opus-5", &inputs_mixed));
        assert!(!is_allowed("claude-3-opus", &inputs_mixed));

        // Allowed provider wildcard for openai
        assert!(is_allowed("openai/gpt-4o", &inputs_mixed));
        assert!(is_allowed("openai/gpt-4o-mini", &inputs_mixed));

        // Disallowed unlisted provider google
        assert!(!is_allowed("google/gemini-1.5-flash", &inputs_mixed));
    }

    #[test]
    fn disallowed_model_refuses_passthrough_and_unpriced() {
        let inputs_scoped = RoutingInputs {
            allowed_models: Some(vec!["anthropic/claude-3-5-sonnet".to_string()]),
            hint: RoutingHint::Passthrough,
            ..RoutingInputs::default()
        };

        // Allowed model with passthrough succeeds
        let req_allowed = NormalizedRequest::simple("anthropic/claude-3-5-sonnet", "hi");
        let res_allowed = Router::new().route(&req_allowed, &pricing(), &healthy(), &inputs_scoped);
        assert!(res_allowed.is_ok());

        // Disallowed model with passthrough is rejected with ModelNotAllowed
        let req_disallowed = NormalizedRequest::simple("openai/gpt-4o", "hi");
        let res_disallowed =
            Router::new().route(&req_disallowed, &pricing(), &healthy(), &inputs_scoped);
        assert!(matches!(
            res_disallowed,
            Err(AegisError::ModelNotAllowed(_))
        ));

        // Unpriced model outside allowed scope is rejected with ModelNotAllowed
        let req_unpriced = NormalizedRequest::simple("unlisted-provider/custom-model", "hi");
        let res_unpriced =
            Router::new().route(&req_unpriced, &pricing(), &healthy(), &inputs_scoped);
        assert!(matches!(res_unpriced, Err(AegisError::ModelNotAllowed(_))));
    }

    #[test]
    fn virtual_auto_dynamically_routes_across_scoped_key_models() {
        let inputs_scoped = RoutingInputs {
            allowed_models: Some(vec![
                "anthropic/claude-sonnet-4-5".to_string(),
                "google/gemini-2.5-flash".to_string(),
                "google/gemini-2.5-pro".to_string(),
            ]),
            hint: RoutingHint::Auto,
            ..RoutingInputs::default()
        };

        // 1. Simple request -> should pick google/gemini-2.5-flash (cheap tier)
        let simple_req = NormalizedRequest::simple("auto", "What is 2+2?");
        let decision_simple = Router::new()
            .route(&simple_req, &pricing(), &healthy(), &inputs_scoped)
            .unwrap();
        assert_eq!(decision_simple.served_model, "google/gemini-2.5-flash");
        assert_eq!(decision_simple.reason, RoutingReason::Complexity);
        assert!(decision_simple
            .explanation
            .iter()
            .any(|e| e.contains("google/gemini-2.5-flash")));

        // 2. Complex request -> should pick anthropic/claude-sonnet-4-5 (highest quality in allowed pool)
        let complex_req = NormalizedRequest::simple(
            "auto",
            "Analyze this distributed stack trace, diagnose the root cause, and architect a fix that prevents the same class of bug across the entire codebase.",
        );
        let decision_complex = Router::new()
            .route(&complex_req, &pricing(), &healthy(), &inputs_scoped)
            .unwrap();
        assert_eq!(decision_complex.served_model, "anthropic/claude-sonnet-4-5");
        assert_eq!(decision_complex.reason, RoutingReason::Complexity);
        assert!(decision_complex
            .explanation
            .iter()
            .any(|e| e.contains("anthropic/claude-sonnet-4-5")));
    }

    #[test]
    fn virtual_auto_with_single_provider_scoped_key_routes_within_scope() {
        let inputs_anthropic = RoutingInputs {
            allowed_models: Some(vec![
                "claude-3-5-sonnet".to_string(), // alias for anthropic/claude-sonnet-4-5
                "anthropic/claude-haiku-4-5".to_string(),
            ]),
            hint: RoutingHint::Auto,
            ..RoutingInputs::default()
        };

        // Simple prompt -> selects claude-haiku-4-5 as the most cost-effective permitted model
        let simple_req = NormalizedRequest::simple("auto", "hi");
        let decision_simple = Router::new()
            .route(&simple_req, &pricing(), &healthy(), &inputs_anthropic)
            .unwrap();
        assert_eq!(decision_simple.served_model, "anthropic/claude-haiku-4-5");
        assert_eq!(decision_simple.reason, RoutingReason::Complexity);

        // Complex prompt -> preserves quality on claude-sonnet-4-5
        let complex_req = NormalizedRequest::simple(
            "auto",
            "Analyze this distributed stack trace, diagnose the root cause, and architect a fix that prevents the same class of bug across the entire codebase.",
        );
        let decision_complex = Router::new()
            .route(&complex_req, &pricing(), &healthy(), &inputs_anthropic)
            .unwrap();
        assert_eq!(decision_complex.served_model, "anthropic/claude-sonnet-4-5");
        assert_eq!(decision_complex.reason, RoutingReason::Complexity);
    }

    // ---- Reachability (engine::reachability): candidates the org's keys can call ------

    fn openai_only() -> RoutingInputs<'static> {
        RoutingInputs {
            hint: RoutingHint::Economy,
            configured_providers: Some(["openai".to_string()].into()),
            ..RoutingInputs::default()
        }
    }

    #[test]
    fn a_model_learned_unavailable_is_never_a_candidate() {
        let request = NormalizedRequest::simple("openai/gpt-4o", "What is 2+2?");
        let first = Router::new()
            .route(&request, &pricing(), &healthy(), &openai_only())
            .unwrap()
            .served_model;
        assert_ne!(first, "openai/gpt-4o", "a cheaper candidate exists");

        let mut evidence = crate::engine::reachability::Evidence::default();
        evidence.unavailable.insert(first.clone());
        let inputs = RoutingInputs {
            evidence: Some(&evidence),
            ..openai_only()
        };
        let next = Router::new()
            .route(&request, &pricing(), &healthy(), &inputs)
            .unwrap()
            .served_model;
        assert_ne!(
            next, first,
            "{first} answered 'no such model'; it is not chosen again"
        );
    }

    #[test]
    fn a_model_the_providers_listing_lacks_is_never_a_candidate() {
        let table = pricing();
        let request = NormalizedRequest::simple("openai/gpt-4o", "What is 2+2?");
        let first = Router::new()
            .route(&request, &table, &healthy(), &openai_only())
            .unwrap()
            .served_model;

        // The key's listing has every OpenAI model but that one.
        let mut evidence = crate::engine::reachability::Evidence::default();
        evidence.add_listing(
            "openai",
            table
                .all()
                .filter(|m| m.provider == "openai" && m.model_id != first)
                .map(|m| crate::engine::reachability::native_id(m, &table).to_string()),
        );
        let inputs = RoutingInputs {
            evidence: Some(&evidence),
            ..openai_only()
        };
        let next = Router::new()
            .route(&request, &table, &healthy(), &inputs)
            .unwrap()
            .served_model;
        assert_ne!(next, first);
    }

    #[test]
    fn a_passthrough_still_reaches_a_model_learned_unavailable_and_nothing_else() {
        // The caller named it: the provider's own answer (or its 404) is what they get,
        // never another model's (LQ-002).
        let mut evidence = crate::engine::reachability::Evidence::default();
        evidence.unavailable.insert("openai/gpt-4o".to_string());
        let inputs = RoutingInputs {
            hint: RoutingHint::Passthrough,
            evidence: Some(&evidence),
            ..openai_only()
        };
        let decision = Router::new()
            .route(
                &NormalizedRequest::simple("openai/gpt-4o", "hi"),
                &pricing(),
                &healthy(),
                &inputs,
            )
            .unwrap();
        assert_eq!(decision.served_model, "openai/gpt-4o");
        assert!(decision.exact);
    }

    // ---- A named model the org's keys cannot reach: like for like, never routed up ----

    fn three_providers() -> std::collections::HashSet<String> {
        ["openai", "anthropic", "google"]
            .into_iter()
            .map(String::from)
            .collect()
    }

    /// A request naming `model` that the router will not downgrade (complex), so only the
    /// substitution rule can move it.
    fn complex_naming(model: &str) -> NormalizedRequest {
        NormalizedRequest {
            model: model.to_string(),
            ..complex_request()
        }
    }

    /// The model `passthrough_capped` must choose for a credential gap: the cheapest
    /// model these inputs can reach at `requested`'s tier or above (`alternates_for`'s rule).
    fn cheapest_reachable_at_or_above(
        table: &PricingTable,
        requested: &str,
        inputs: &RoutingInputs<'_>,
    ) -> String {
        let requested = table.get(requested).unwrap();
        table
            .all()
            .filter(|m| m.tier >= requested.tier)
            .filter(|m| m.supports_chat)
            .filter(|m| is_reachable(m, table, inputs))
            .min_by(|a, b| {
                a.blended_per_mtok()
                    .cmp(&b.blended_per_mtok())
                    .then_with(|| a.model_id.cmp(&b.model_id))
            })
            .unwrap()
            .model_id
            .clone()
    }

    #[test]
    fn a_named_model_learned_unavailable_is_served_like_for_like_never_by_a_frontier_model() {
        // Fix round 2 review: one 404 sent every non-exact request naming a Mid model to
        // the most expensive model the org could reach — Fable 5.1 or GPT-6 Astra at
        // $10 / $50 — for 24 h. It is served by the cheapest reachable model at its tier.
        let table = pricing();
        let requested = table.get("google/gemini-3.6-flash").unwrap().clone();
        let mut evidence = crate::engine::reachability::Evidence::default();
        evidence.unavailable.insert(requested.model_id.clone());
        let inputs = RoutingInputs {
            configured_providers: Some(three_providers()),
            evidence: Some(&evidence),
            ..RoutingInputs::default()
        };
        // The frontier models are reachable: the old rule would have chosen one.
        for frontier in ["anthropic/claude-fable-5-1", "openai/gpt-6-astra"] {
            assert!(is_reachable(table.get(frontier).unwrap(), &table, &inputs));
        }

        let decision = Router::new()
            .route(
                &complex_naming(&requested.model_id),
                &table,
                &healthy(),
                &inputs,
            )
            .unwrap();
        let served = table.get(&decision.served_model).unwrap();
        assert_ne!(served.model_id, requested.model_id);
        assert!(!decision.exact);
        assert!(served.tier >= requested.tier, "never weaker: {served:?}");
        assert!(served.tier < ModelTier::Frontier, "{}", served.model_id);
        assert_eq!(
            served.model_id,
            cheapest_reachable_at_or_above(&table, &requested.model_id, &inputs)
        );
        let explanation = decision.explanation.join(" ");
        assert!(
            explanation.contains("does not exist for your organisation's key")
                && explanation.contains("cheapest model your keys can reach at its tier"),
            "{explanation}"
        );
    }

    #[test]
    fn on_the_pooled_keys_the_explanation_names_the_platforms_shared_key_not_the_orgs() {
        // Track Q review round 3: under the `pool` scope the provider told the platform's
        // pooled key (confirmed by the gateway's own probe); a pooled organisation has no
        // key of its own, so "your organisation's key" was false.
        let table = pricing();
        let requested = table.get("google/gemini-3.6-flash").unwrap().clone();
        let mut evidence = crate::engine::reachability::Evidence::default();
        evidence.unavailable.insert(requested.model_id.clone());
        let explanation = |pooled_keys: bool| {
            let inputs = RoutingInputs {
                configured_providers: Some(three_providers()),
                evidence: Some(&evidence),
                pooled_keys,
                ..RoutingInputs::default()
            };
            Router::new()
                .route(
                    &complex_naming(&requested.model_id),
                    &table,
                    &healthy(),
                    &inputs,
                )
                .unwrap()
                .explanation
                .join(" ")
        };
        let pooled = explanation(true);
        assert!(
            pooled.contains("does not exist for the platform's shared key"),
            "{pooled}"
        );
        assert!(!pooled.contains("your organisation's key"), "{pooled}");
        let own = explanation(false);
        assert!(
            own.contains("does not exist for your organisation's key"),
            "{own}"
        );
    }

    #[test]
    fn a_named_model_the_keys_listing_lacks_is_tried_rather_than_substituted() {
        // Track Q review round 3: a listing can be hours old (a model priced or granted
        // since), so it keeps a model out of the router's own choices and the catalogues,
        // but a request naming the model is sent to it (CLAUDE.md rule 4). A 404 then marks
        // it unavailable, and the next request naming it is substituted like for like.
        let table = pricing();
        let requested = table.get("google/gemini-3.6-flash").unwrap().clone();
        let mut evidence = crate::engine::reachability::Evidence::default();
        evidence.add_listing(
            "google",
            [
                "gemini-3.8-flash".to_string(),
                "gemini-3.1-pro-preview".to_string(),
            ],
        );
        let inputs = RoutingInputs {
            configured_providers: Some(three_providers()),
            evidence: Some(&evidence),
            ..RoutingInputs::default()
        };
        assert!(!is_reachable(&requested, &table, &inputs));
        let decision = Router::new()
            .route(
                &complex_naming(&requested.model_id),
                &table,
                &healthy(),
                &inputs,
            )
            .unwrap();
        assert_eq!(decision.served_model, requested.model_id);
        assert!(!decision.exact, "a 404 still fails over to alternates");
        assert!(!decision
            .explanation
            .join(" ")
            .contains("not in the model list"));

        evidence
            .unavailable
            .insert(crate::engine::reachability::availability_id(
                &requested, &table,
            ));
        let inputs = RoutingInputs {
            configured_providers: Some(three_providers()),
            evidence: Some(&evidence),
            ..RoutingInputs::default()
        };
        let decision = Router::new()
            .route(
                &complex_naming(&requested.model_id),
                &table,
                &healthy(),
                &inputs,
            )
            .unwrap();
        assert_eq!(
            decision.served_model,
            cheapest_reachable_at_or_above(&table, &requested.model_id, &inputs)
        );
    }

    #[test]
    fn a_named_model_above_the_plan_still_gets_the_best_the_plan_allows() {
        // The plan-ceiling case keeps the "best available" rule: the caller asked for more
        // than the plan routes to, so they get the closest thing, not the weakest.
        let table = pricing();
        let inputs = RoutingInputs {
            plan_tier_ceiling: Some(ModelTier::Mid),
            ..RoutingInputs::default()
        };
        let decision = Router::new()
            .route(
                &complex_naming("anthropic/claude-fable-5-1"),
                &table,
                &healthy(),
                &inputs,
            )
            .unwrap();
        let served = table.get(&decision.served_model).unwrap();
        assert_eq!(served.tier, ModelTier::Mid);
        let best_mid = table
            .all()
            .filter(|m| m.tier == ModelTier::Mid && m.supports_chat)
            .map(|m| m.blended_per_mtok())
            .max()
            .unwrap();
        assert_eq!(served.blended_per_mtok(), best_mid);
    }

    // ---- A named model whose provider's circuit is open: like for like, never routed up ----

    fn circuit_open(provider: &str) -> ProviderHealth {
        let health = ProviderHealth::new();
        for _ in 0..crate::engine::fallback::FAILURE_THRESHOLD {
            health.record_failure(provider);
        }
        assert!(!health.is_available(provider));
        health
    }

    /// The model `passthrough_capped` must choose when the requested model's provider is
    /// down: the cheapest model these inputs can reach, on a provider that is up, at
    /// `requested`'s tier or above.
    fn cheapest_available_at_or_above(
        table: &PricingTable,
        requested: &str,
        inputs: &RoutingInputs<'_>,
        health: &ProviderHealth,
    ) -> String {
        let requested = table.get(requested).unwrap();
        table
            .all()
            .filter(|m| m.tier >= requested.tier)
            .filter(|m| m.supports_chat)
            .filter(|m| is_reachable(m, table, inputs))
            .filter(|m| health.is_available(&m.provider))
            .min_by(|a, b| {
                a.blended_per_mtok()
                    .cmp(&b.blended_per_mtok())
                    .then_with(|| a.model_id.cmp(&b.model_id))
            })
            .unwrap()
            .model_id
            .clone()
    }

    #[test]
    fn an_open_circuit_is_served_like_for_like_never_by_the_dearest_model() {
        // Integration review (release 2): an open circuit fell through to "best available"
        // — the highest tier, then the highest price — so with the corrected catalogue
        // every complex request for the downed provider's models was served on GPT-6 Astra
        // or Fable at $10 / $50: Sonnet 4.6 at 3.3x its price, Haiku 4.5 at 10x, Haiku 5.5
        // at 100x, for every organisation at once (the circuit is global), past a budget
        // reservation projected on the requested model.
        let table = runtime_pricing();
        let frontier_hazards = |id: &str| id.contains("gpt-6-astra") || id.contains("fable");
        let cases = [
            ("anthropic", "anthropic/claude-sonnet-4-6"),
            ("anthropic", "anthropic/claude-haiku-4-5"),
            ("anthropic", "anthropic/claude-haiku-5-5"),
            ("google", "google/gemini-3.5-flash-lite"),
            ("google", "google/gemini-3.8-flash"),
            ("google", "google/gemini-3.6-flash"),
            ("openai", "openai/gpt-5.4-mini"),
        ];
        for (down, model) in cases {
            let health = circuit_open(down);
            let requested = table.get(model).unwrap();
            for hint in [
                RoutingHint::Auto,
                RoutingHint::Balanced,
                RoutingHint::Quality,
            ] {
                let inputs = RoutingInputs {
                    hint,
                    ..RoutingInputs::default()
                };
                let decision = Router::new()
                    .route(&complex_naming(model), &table, &health, &inputs)
                    .unwrap();
                let served = table.get(&decision.served_model).unwrap();
                assert_eq!(
                    decision.reason,
                    RoutingReason::ProviderUnavailable,
                    "{model}"
                );
                assert_ne!(
                    served.provider, down,
                    "{model} served on the downed provider"
                );
                assert!(
                    served.tier >= requested.tier,
                    "{model}: never weaker: {served:?}"
                );
                assert!(
                    !frontier_hazards(&served.model_id),
                    "{model} ({hint:?}) routed up to {}",
                    served.model_id
                );
                let expected = cheapest_available_at_or_above(&table, model, &inputs, &health);
                assert_eq!(
                    served.model_id, expected,
                    "{model} ({hint:?}) must get the cheapest available model at its tier"
                );
                let explanation = decision.explanation.join(" ");
                assert!(
                    explanation.contains("circuit is open")
                        && explanation.contains("cheapest available model at its tier"),
                    "{explanation}"
                );
            }
        }
    }

    #[test]
    fn an_open_circuit_serves_a_quality_mode_medium_request_like_for_like() {
        // Quality mode keeps a medium request on the requested model, so it reaches the
        // same substitution as a complex one when that model's provider is down.
        let table = runtime_pricing();
        let health = circuit_open("anthropic");
        let inputs = RoutingInputs {
            hint: RoutingHint::Quality,
            ..RoutingInputs::default()
        };
        for model in ["anthropic/claude-sonnet-4-6", "anthropic/claude-haiku-5-5"] {
            let request = NormalizedRequest {
                model: model.to_string(),
                ..medium_request()
            };
            let decision = Router::new()
                .route(&request, &table, &health, &inputs)
                .unwrap();
            let served = table.get(&decision.served_model).unwrap();
            assert_ne!(served.provider, "anthropic");
            assert!(
                !served.model_id.contains("gpt-6-astra") && !served.model_id.contains("fable"),
                "{model} routed up to {}",
                served.model_id
            );
            let cheapest = table
                .get(&cheapest_available_at_or_above(
                    &table, model, &inputs, &health,
                ))
                .unwrap();
            assert!(
                served.blended_per_mtok() <= cheapest.blended_per_mtok(),
                "{model} served on {} above the cheapest same-tier model {}",
                served.model_id,
                cheapest.model_id
            );
        }
    }

    #[test]
    fn an_open_circuit_above_the_plan_still_gets_the_best_the_plan_allows() {
        // The plan-ceiling exclusion keeps "best available", whether or not the provider
        // is up: the caller asked for more than the plan routes to.
        let table = runtime_pricing();
        let health = circuit_open("anthropic");
        let inputs = RoutingInputs {
            plan_tier_ceiling: Some(ModelTier::Mid),
            ..RoutingInputs::default()
        };
        let decision = Router::new()
            .route(
                &complex_naming("anthropic/claude-sonnet-4-6"),
                &table,
                &health,
                &inputs,
            )
            .unwrap();
        let served = table.get(&decision.served_model).unwrap();
        assert_eq!(served.tier, ModelTier::Mid);
        assert_ne!(served.provider, "anthropic");
        let best_mid = table
            .all()
            .filter(|m| m.tier == ModelTier::Mid && m.supports_chat)
            .filter(|m| health.is_available(&m.provider))
            .filter(|m| is_reachable(m, &table, &inputs))
            .map(|m| m.blended_per_mtok())
            .max()
            .unwrap();
        assert_eq!(served.blended_per_mtok(), best_mid);
    }

    // ---- A substitution nobody chose is marked, so it is billed without a savings fee ----

    #[test]
    fn only_a_credential_gap_or_an_outage_marks_a_forced_substitution() {
        // Integration review (release 2): the like-for-like substitute is usually cheaper
        // than the named model, so the difference was booked as savings and the savings
        // share charged on a swap the caller never chose. The flag is what the metering
        // reads (`routes::openai_compat::savings_for_decision`).
        let table = runtime_pricing();
        let model = "anthropic/claude-sonnet-4-6";

        // A credential gap: the org has no Anthropic key.
        let openai_only = RoutingInputs {
            configured_providers: Some(["openai".to_string()].into()),
            ..RoutingInputs::default()
        };
        let gap = Router::new()
            .route(&complex_naming(model), &table, &healthy(), &openai_only)
            .unwrap();
        assert_ne!(gap.served_model, model);
        assert!(gap.forced_substitution, "{gap:?}");
        assert!(
            gap.explanation.join(" ").contains("no savings fee"),
            "{:?}",
            gap.explanation
        );

        // An open circuit.
        let outage = Router::new()
            .route(
                &complex_naming(model),
                &table,
                &circuit_open("anthropic"),
                &RoutingInputs::default(),
            )
            .unwrap();
        assert_eq!(outage.reason, RoutingReason::ProviderUnavailable);
        assert!(outage.forced_substitution, "{outage:?}");

        // A plan-ceiling substitution is the organisation's own configuration: not forced,
        // even when the provider is also down.
        for health in [healthy(), circuit_open("anthropic")] {
            let capped = Router::new()
                .route(
                    &complex_naming(model),
                    &table,
                    &health,
                    &RoutingInputs {
                        plan_tier_ceiling: Some(ModelTier::Cheap),
                        ..RoutingInputs::default()
                    },
                )
                .unwrap();
            assert_ne!(capped.served_model, model);
            assert!(!capped.forced_substitution, "{capped:?}");
        }

        // Served as asked, or downgraded by the router to save money: not forced.
        let served = Router::new()
            .route(
                &complex_naming(model),
                &table,
                &healthy(),
                &RoutingInputs::default(),
            )
            .unwrap();
        assert_eq!(served.served_model, model);
        assert!(!served.forced_substitution);
        let downgraded = Router::new()
            .route(
                &simple_request(),
                &table,
                &healthy(),
                &RoutingInputs::default(),
            )
            .unwrap();
        assert!(!downgraded.forced_substitution, "{downgraded:?}");
    }
}
