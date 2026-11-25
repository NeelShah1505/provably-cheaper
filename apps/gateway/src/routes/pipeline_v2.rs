//! Routing v2 and compression v2 on the request path (`AEGIS_ROUTING_STRATEGY`).
//!
//! The engines (`engine::routing`, `engine::compression`) were built and measured offline
//! against the legacy pillars (`docs/ai-architecture.md`, `docs/evals/`). Live QA against
//! production on 2026-10-25 then showed what the legacy pillars still did on real traffic:
//! a multi-step timetable problem scored "simple" and answered wrong by `gpt-4o-mini`,
//! requests naming `openai/gpt-5` downgraded to cheap models for the same prompt, a Python
//! one-liner sent to a $10/$50 frontier model in quality mode, and a 30-turn session that
//! fit every window truncated until all four planted facts were gone. This module puts the
//! v2 engines in front of real traffic, behind a strategy switch whose `legacy` value is
//! the production kill switch.
//!
//! # Order
//!
//! token clamp → free-tier allowance → regret (also a negative served-answer observation in
//! the v2 feedback book) → PII redaction (before every cache tier, LQ-023/LQ-024/A-031) →
//! routing context (policy, allowed models, effective-plan ceiling with the BYOK lift,
//! configured providers, per-credential health) → **plan** → cache lookup (the legacy tiers
//! for now; cache v2 slots in here, because its admission rule needs the routed model) →
//! **compression v2** for the routed model's window → second redaction pass → the call:
//! primary with retries, provider-side errors to the plan's fallbacks, a failed output
//! check to its escalation ladder → health and feedback → metering.
//!
//! # Exact decisions (LQ-002)
//!
//! A passthrough hint, a policy passthrough, a policy pin and an unknown pin name one model
//! and no other. They are planned with no fallbacks and no escalation: the named model is
//! retried, and if it still fails the caller gets its error, never another model's answer.

use crate::cache::v2::engine as cache_v2;
use crate::config::{Config, RoutingStrategy};
use crate::engine::classifier::Classifier;
use crate::engine::compression::{self, Report as CompressionReport};
use crate::engine::fallback;
use crate::engine::policy::{PolicyContext, RoutingPolicy};
use crate::engine::reachability;
use crate::engine::regret::{RegretSubject, RegretV2};
use crate::engine::router::{
    budget_pressure_mc, infer_provider, is_allowed_model, refuse_unpriced_model_on_the_pool,
    BudgetPressure, RoutingInputs,
};
use crate::engine::routing::{
    self, checks, health::retry_delay, Admission, Affinity, CallOutcome, CheckFailure, Mode,
    Objective, PlanError, PlanInput, PlannedModel, ProfileHints, ResponseView, RoutePlan,
};
use crate::error::{AegisError, Result};
use crate::metering::pricing::{ModelPricing, PricingTable, Requirements, RETIRED_MODEL_IDS};
use crate::metering::savings::SavingsComponents;
use crate::middleware::auth::AuthContext;
use crate::middleware::budget;
use crate::money::MicroCents;
use crate::providers::{Credential, Provider};
use crate::routes::openai_compat::{
    apply_pii_policy, apply_pii_policy_counted, build_inspect_json, clamp_max_tokens,
    conversation_affinity_key, is_reasoning_model, learn_availability, load_org_reach,
    policy_inspect_json, resolve_credential, resolve_usage, AbandonedAttempts, OrgReach,
    OverheadClock, PipelineOutcome, RoutingAnnotations,
};
use crate::types::{
    Complexity, ModelTier, NormalizedRequest, NormalizedResponse, RoutingHint, RoutingReason,
    TokenUsage,
};
use crate::AppState;
use serde::Serialize;
use serde_json::json;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Strategy
// ---------------------------------------------------------------------------

/// Which router serves one request, and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StrategyChoice {
    /// `AEGIS_ROUTING_STRATEGY`.
    pub configured: RoutingStrategy,
    /// True when routing v2 serves this request.
    pub serve_v2: bool,
    /// The A/B bucket (0..100), under `ab:N`.
    pub bucket: Option<u8>,
}

impl StrategyChoice {
    /// Legacy serves and v2 plans alongside it.
    pub fn shadow(&self) -> bool {
        self.configured == RoutingStrategy::Shadow
    }

    /// The `x-aegis-routing-strategy` value: `v2`, `legacy`, `shadow`, or
    /// `ab:<share>;bucket=<n>;arm=<v2|legacy>`.
    pub fn header_value(&self) -> String {
        match (self.configured, self.bucket) {
            (RoutingStrategy::Ab(share), Some(bucket)) => format!(
                "ab:{share};bucket={bucket};arm={}",
                if self.serve_v2 { "v2" } else { "legacy" }
            ),
            (configured, _) => configured.as_label(),
        }
    }
}

/// Decide which router serves `request`.
pub fn choose_strategy(
    config: &Config,
    org_id: Uuid,
    request: &NormalizedRequest,
) -> StrategyChoice {
    let configured = config.routing_strategy;
    match configured {
        RoutingStrategy::V2 => StrategyChoice {
            configured,
            serve_v2: true,
            bucket: None,
        },
        RoutingStrategy::Legacy | RoutingStrategy::Shadow => StrategyChoice {
            configured,
            serve_v2: false,
            bucket: None,
        },
        RoutingStrategy::Ab(share) => {
            let bucket = ab_bucket(org_id, request);
            StrategyChoice {
                configured,
                serve_v2: bucket < share,
                bucket: Some(bucket),
            }
        }
    }
}

/// The A/B bucket (0..100) of a request: a hash of the organisation and the conversation's
/// affinity key (system prompt and first user message), so every turn of one conversation
/// lands in the same bucket and a conversation never switches routers mid-session. A
/// request with neither has no conversation to keep together and buckets by organisation.
pub fn ab_bucket(org_id: Uuid, request: &NormalizedRequest) -> u8 {
    use sha2::{Digest, Sha256};
    let conversation = conversation_affinity_key(org_id, request).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(b"aegis-routing-ab-v1\x1f");
    hasher.update(org_id.as_bytes());
    hasher.update(b"\x1f");
    hasher.update(conversation.as_bytes());
    let digest = hasher.finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    (u64::from_be_bytes(first) % 100) as u8
}

// ---------------------------------------------------------------------------
// Routing context
// ---------------------------------------------------------------------------

/// Everything about the caller that constrains which models may serve it.
pub struct RouteContext {
    pub policy: Option<RoutingPolicy>,
    /// What the organisation's credentials can reach (`engine::reachability`): the
    /// providers it may use (its own keys when it has any, otherwise the deployment's
    /// pooled ones), the plan ceiling with the BYOK lift, provider listings and models
    /// learned unavailable. One load, shared with the legacy router, so `/v1/models`,
    /// `/api/models`, legacy routing and v2 planning agree on what is reachable.
    pub(crate) reach: OrgReach,
    /// The effective plan's model-tier ceiling; lifted when the org brings its own keys.
    pub plan_ceiling: Option<ModelTier>,
}

impl RouteContext {
    pub async fn load(
        state: &AppState,
        auth: &AuthContext,
        policy: Option<RoutingPolicy>,
    ) -> RouteContext {
        let reach = load_org_reach(state, auth.org_id, &auth.plan).await;
        let plan_ceiling = reach.plan_ceiling;
        RouteContext {
            policy,
            reach,
            plan_ceiling,
        }
    }

    /// The health scope of a call for this organisation: `byok:<org_id>` on the
    /// organisation's own credentials (dispatch uses only those once it has any,
    /// `resolve_credential`), `pool` on the deployment's. One tenant's revoked key or
    /// exhausted quota never opens a breaker another tenant routes through (A-018). The
    /// same scope learned unavailability is kept under (`reachability::credential_scope`).
    pub fn health_scope(&self) -> &str {
        &self.reach.scope
    }

    /// Whether `model` is reachable for this organisation on the chat surface
    /// (`reachability::reasons`, the one decision every surface uses). The plan ceiling is
    /// applied by the planner itself, with the policy's own ceiling folded in.
    fn reachable(&self, model: &ModelPricing, pricing: &PricingTable) -> bool {
        reachability::reasons(
            model,
            pricing,
            self.reach.configured_providers.as_ref(),
            Some(&self.reach.evidence),
            None,
            reachability::Surface::Chat,
        )
        .is_empty()
    }
}

// ---------------------------------------------------------------------------
// Directives: what the caller and the organisation's policy allow routing to do
// ---------------------------------------------------------------------------

enum Directive {
    /// Exactly this model and no other may answer (LQ-002).
    Exact {
        model: String,
        provider: String,
        reason: RoutingReason,
        why: String,
    },
    /// Plan with this objective, below this ceiling.
    Plan {
        mode: Mode,
        tier_ceiling: Option<ModelTier>,
        reason: RoutingReason,
        why: Option<String>,
    },
}

/// Virtual model names the router resolves itself.
///
/// Delegates to the one list in `types`, which is what this used to work around: there is
/// no `RoutingHint::Speed`, so `from_model_str` returned `None` for `speed` and the `||`
/// here patched it back in (audit A-047).
pub fn is_virtual_model(model: &str) -> bool {
    crate::types::is_virtual_model(model)
}

fn hint_mode(hint: RoutingHint) -> Mode {
    match hint {
        RoutingHint::Quality => Mode::Quality,
        RoutingHint::Economy => Mode::Economy,
        RoutingHint::Auto | RoutingHint::Balanced | RoutingHint::Passthrough => Mode::Balanced,
    }
}

/// The objective a request asks for: the virtual model's own mode (`speed`, `quality`,
/// `economy`, ...) over the hint, exactly the legacy precedence; `auto` is balanced.
fn mode_for(model: &str, hint: RoutingHint) -> Mode {
    if model.trim().eq_ignore_ascii_case("speed") {
        return Mode::Speed;
    }
    hint_mode(RoutingHint::from_model_str(model).unwrap_or(hint))
}

fn not_permitted(model: &str) -> AegisError {
    AegisError::ModelNotAllowed(format!(
        "model {model} is not permitted by this API key's allowed scope"
    ))
}

/// Resolve the hint and the organisation's policy into a directive, with the legacy
/// router's precedence: the passthrough hint outranks everything, then policy (deny, pin,
/// passthrough, tier, mode), then the request's own mode.
fn directive(
    request: &NormalizedRequest,
    pricing: &PricingTable,
    hint: RoutingHint,
    ctx: &RouteContext,
    auth: &AuthContext,
) -> Result<Directive> {
    let inputs = RoutingInputs {
        allowed_models: auth.allowed_models.clone(),
        ..Default::default()
    };
    let virtual_model = is_virtual_model(&request.model);
    let requested = pricing.get(&request.model);

    // An unpriced model cannot be compared, so it cannot be substituted: it is served as
    // named, and only as named.
    if requested.is_none() && !virtual_model {
        if !is_allowed_model(&request.model, &inputs, Some(pricing)) {
            return Err(not_permitted(&request.model));
        }
        return Ok(Directive::Exact {
            model: request.model.clone(),
            provider: infer_provider(&request.model),
            reason: RoutingReason::Passthrough,
            why: format!(
                "{} is not in the pricing table, so it cannot be compared or substituted; \
                 served only by it",
                request.model
            ),
        });
    }

    if hint == RoutingHint::Passthrough {
        if let Some(requested) = requested {
            if !is_allowed_model(&requested.model_id, &inputs, Some(pricing))
                && !is_allowed_model(&request.model, &inputs, Some(pricing))
            {
                return Err(not_permitted(&requested.model_id));
            }
            return Ok(Directive::Exact {
                model: requested.model_id.clone(),
                provider: requested.provider.clone(),
                reason: RoutingReason::UserOverride,
                why: format!(
                    "caller sent X-Aegis-Routing-Hint: passthrough; served only by {}",
                    requested.model_id
                ),
            });
        }
        // A virtual name has nothing to pass through to. Quality is the mode that trades
        // nothing away for cost.
        return Ok(Directive::Plan {
            mode: Mode::Quality,
            tier_ceiling: ctx.plan_ceiling,
            reason: RoutingReason::Complexity,
            why: Some(format!(
                "passthrough on the virtual model {} has no model to pass through to; planned at quality",
                request.model
            )),
        });
    }

    let mut mode = mode_for(&request.model, hint);
    let mut tier_ceiling = ctx.plan_ceiling;
    let mut reason = RoutingReason::Complexity;
    let mut why = None;

    if let Some(policy) = ctx.policy.as_ref() {
        // Policies are written against the legacy classifier's complexity bands, so they
        // are matched with it on both strategies: a rule means the same thing whichever
        // router serves the request.
        let context = PolicyContext {
            complexity: Some(Classifier::new().classify(request).complexity),
            model_requested: request.model.clone(),
            team: auth.team_name.clone(),
            user: auth.user_email.clone(),
            routing_mode: Some(hint.as_str().to_string()),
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
            let keep_requested = |why: String| -> Directive {
                match requested {
                    Some(model) => Directive::Exact {
                        model: model.model_id.clone(),
                        provider: model.provider.clone(),
                        reason: RoutingReason::Policy,
                        why,
                    },
                    None => Directive::Plan {
                        mode: Mode::Quality,
                        tier_ceiling,
                        reason: RoutingReason::Policy,
                        why: Some(why),
                    },
                }
            };
            if action.is_passthrough()
                || action.routing_mode_hint() == Some(RoutingHint::Passthrough)
            {
                return Ok(keep_requested(format!(
                    "an organisation policy requires {} to pass through unchanged",
                    request.model
                )));
            }
            if let Some(pinned) = &action.pin_model {
                // An inactive pin target counts as unknown, except a price alias, which is
                // inactive only so that Aegis never picks it on its own: its provider
                // serves it, so the pin is enforced (`PricingTable::get_pinnable`, as the
                // legacy router does).
                if let Some(model) = pricing.get_pinnable(pinned) {
                    return Ok(Directive::Exact {
                        model: model.model_id.clone(),
                        provider: model.provider.clone(),
                        reason: RoutingReason::Policy,
                        why: format!(
                            "an organisation policy pins this request to {}",
                            model.model_id
                        ),
                    });
                }
                // A pin to a model nobody can price is a configuration error. The operator
                // wanted control, not a downgrade: serve the request as named.
                tracing::warn!(model = %pinned, "policy pins an unknown model; passing through");
                return Ok(keep_requested(format!(
                    "an organisation policy pins an unknown model ({pinned}); served on {} unchanged",
                    request.model
                )));
            }
            if let Some(tier) = action.target_tier().or(action.tier_ceiling()) {
                tier_ceiling = Some(tier_ceiling.map_or(tier, |ceiling| ceiling.min(tier)));
                reason = RoutingReason::Policy;
                why = Some(format!(
                    "an organisation policy limits this request to {} tier models or below",
                    tier.as_str()
                ));
            } else if let Some(policy_hint) = action.routing_mode_hint() {
                mode = hint_mode(policy_hint);
                why = Some(format!(
                    "an organisation policy sets the {} routing mode",
                    mode.as_str()
                ));
            } else {
                // Matched, but named nothing actionable: keep the requested model, the
                // reading that can never be a downgrade.
                return Ok(keep_requested(format!(
                    "an organisation policy matched with no routing action; served on {} unchanged",
                    request.model
                )));
            }
        }
    }

    Ok(Directive::Plan {
        mode,
        tier_ceiling,
        reason,
        why,
    })
}

// ---------------------------------------------------------------------------
// Planning
// ---------------------------------------------------------------------------

/// A routed request: the plan to execute and how it came about.
pub struct Route {
    pub plan: RoutePlan,
    /// Only `plan.primary` may answer (LQ-002).
    pub exact: bool,
    /// `p_accept` values are the planner's. False for an exact model it could not score
    /// (unpriced, or no longer active): feedback then learns nothing from the answer.
    pub scored: bool,
    pub reason: RoutingReason,
    pub mode: Mode,
    pub tier_ceiling: Option<ModelTier>,
    /// Policy, re-plan and compression notes for the explanation.
    pub notes: Vec<String>,
    /// A substitution nobody chose: the caller named a model their credentials cannot
    /// reach, or its provider's circuit is open, so a like-for-like model served it
    /// instead (LQ-004). Billed at the served model's own price with no savings claimed
    /// and no savings fee, exactly as the legacy router's
    /// `RoutingDecision::forced_substitution` is (`openai_compat::savings_for`).
    pub forced_substitution: bool,
}

impl Route {
    /// Only `plan.primary`'s own stored answers may replay for this request.
    ///
    /// `exact` is the failover/escalation switch: it says the chain holds one model
    /// (LQ-002). Cache replay identity is a different question that used to ride the same
    /// flag, and round 3 made the named-model passthrough branch `exact: false` so it
    /// could fail over — which also let `admission::serves` replay *another* model's
    /// answer for a request that named a model by its own id, the LQ-019 shape from the
    /// live QA, while the route's own note says "<model> is the model you named; it is
    /// served by it unchanged" (track R review round 5, LQ-019). A request that named its
    /// model is served from that model's answers only, whether or not the chain may fail
    /// over. `RoutingReason::Passthrough` marks exactly those two cases: a passthrough
    /// hint, a policy passthrough or a pin (`Directive::Exact`, also `exact`), and the
    /// named-model branch of [`Planner::named_model_route`].
    pub fn serve_only_primary(&self) -> bool {
        self.exact || self.reason == RoutingReason::Passthrough
    }

    /// This answer is a substitution nobody chose, so it claims no savings and carries no
    /// savings-share fee (LQ-004, A-020).
    ///
    /// Either the route itself was forced ([`Route::forced_substitution`]), or a request
    /// that named its own model was answered by one of the cross-provider alternates the
    /// passthrough branch carries for exactly that case: the named model's provider
    /// failed. Round 3 added those alternates sorted cheapest-first
    /// (`same_tier_or_better`), so the alternate can be *cheaper* than the model the
    /// caller named — and the savings share was then invoiced on a downgrade an upstream
    /// outage forced, on a response the gateway itself marks `x-aegis-degraded` (track R
    /// review round 5).
    pub fn claims_no_savings(&self, role: &str) -> bool {
        self.forced_substitution
            || (role == "fallback" && self.reason == RoutingReason::Passthrough)
    }
}

/// What [`Planner::named_model_route`] decided about a model the caller named by its own
/// id, so the caller does not have to infer it from the plan (track R review round 3).
///
/// The billing difference between the two `None` cases is the whole point: deriving it
/// from `plan.degraded` billed a downgrade an outage forced as a routing win whenever the
/// prompt was easy, because `degraded` is `best_p < target - 0.005` and predicted
/// acceptance saturates near 1.0 on a simple prompt (LQ-004, A-020).
enum NamedRoute {
    /// Serve the named model as named, or serve the like-for-like substitute an outage or
    /// a credential gap forced. `Box` because [`Route`] is much larger than the other two
    /// variants.
    Routed(Box<Route>),
    /// The named model could have served this request, so v2 plans around it — never
    /// below its own predicted quality (`Planner::objective_for`). That plan is a real
    /// routing decision and may claim savings.
    PlanFreely,
    /// The named model could not be served *and* nothing at its tier or above was
    /// reachable, so the generic plan below is a downgrade nobody chose: it claims no
    /// savings, carries no savings-share fee and reports `x-aegis-degraded`, whatever the
    /// planner's own `degraded` says about the prompt's difficulty.
    NoSubstitute,
}

/// Planning for one request: the eligibility rule and the planner's inputs.
pub struct Planner<'a> {
    pub state: &'a AppState,
    pub auth: &'a AuthContext,
    pub ctx: &'a RouteContext,
    pub pricing: &'a PricingTable,
    pub headroom_mc: Option<i64>,
    pub affinity: Option<Affinity>,
}

impl Planner<'_> {
    /// Whether `model` may be planned for this caller: reachable (`engine::reachability`:
    /// active and not retired — A-029, LQ-004 —, verifiably priced, on a configured
    /// provider, listed by the org's own key, not learned unavailable), served by an
    /// adapter, on the key's allow-list, within the tier ceiling, and on a credential whose
    /// circuit is not open.
    fn eligible(
        &self,
        model: &ModelPricing,
        tier_ceiling: Option<ModelTier>,
        inputs: &RoutingInputs<'_>,
        now: Instant,
    ) -> bool {
        self.eligible_with(model, tier_ceiling, inputs, now, true)
    }

    /// [`Planner::eligible`], optionally without the circuit breaker: a request nothing
    /// else can serve is planned on a provider whose circuit is open rather than refused
    /// before it is ever tried (CLAUDE.md rule 4; `Planner::plan_or_last_resort`).
    fn eligible_with(
        &self,
        model: &ModelPricing,
        tier_ceiling: Option<ModelTier>,
        inputs: &RoutingInputs<'_>,
        now: Instant,
        honour_health: bool,
    ) -> bool {
        !RETIRED_MODEL_IDS.contains(&model.model_id.as_str())
            && self.ctx.reachable(model, self.pricing)
            && self.state.providers.for_model(&model.model_id).is_some()
            && is_allowed_model(&model.model_id, inputs, Some(self.pricing))
            && tier_ceiling.is_none_or(|ceiling| model.tier <= ceiling)
            && (!honour_health
                || self.state.routing_v2.health.is_available(
                    &model.provider,
                    self.ctx.health_scope(),
                    now,
                ))
    }

    /// The objective for `request`, with the mode's preset tightened when the caller named
    /// a model the deployment can price.
    ///
    /// The planner treats a named model as the reference it may undercut by `epsilon`
    /// (`engine::routing::planner`), which is right for a virtual name — `auto` asks Aegis
    /// to choose — and wrong for an id the caller typed: live QA found requests naming
    /// `openai/gpt-5` served by cheap models, and a named model served by something
    /// measurably worse is the silent downgrade CLAUDE.md rule 4 forbids. With `epsilon`
    /// and `max_ability_drop` at zero, a substitute must be at least as good on this task
    /// as the model named — so a cheaper equal still wins a trivial prompt (what the
    /// routing eval measures), and nothing weaker ever does.
    fn objective_for(&self, request: &NormalizedRequest, mode: Mode) -> Objective {
        let mut objective = Objective::preset(mode);
        if !is_virtual_model(&request.model) && self.pricing.get(&request.model).is_some() {
            objective.epsilon = 0.0;
            objective.max_ability_drop = 0.0;
        }
        // The headroom deliberately does *not* become `max_cost_mc` on any path. In this
        // planner a cost cap nothing acceptable fits is not steering but re-selection
        // among the best-quality candidates, which measured *dearer* on the live catalogue
        // (gpt-4o-mini -> gpt-4.1-mini, 92 -> 247 micro-cents on S4; gpt-5 ->
        // claude-fable-5-1, 3449 -> 4555 on C2) — the opposite of what a near-cap request
        // needs. Budget pressure is applied the way legacy applies it instead, as a tier
        // ceiling that filters eligibility ([`Planner::budget_tier_ceiling`]); keeping the
        // cap out of the objective also means `shadow_plan` and `execute` plan under the
        // same rules, so the agreement counter compares like with like (track R review
        // rounds 2 and 3).
        objective.max_cost_mc = None;
        objective
    }

    /// Legacy's budget-pressure steering, as a tier ceiling.
    ///
    /// An organisation two dollars from a hard cap is steered toward cheaper capable
    /// models *before* the budget check starts refusing requests, "a far better outcome
    /// than a wall of 402s at 4pm on the last day of the month"
    /// (`engine::router::budget_pressure`, applied in `select_at_tier`'s caller). v2 took
    /// the headroom only to bound escalation, so a switch that defaults to v2 silently
    /// dropped the steering from the only paths that have the headroom (track R review
    /// round 3).
    ///
    /// A ceiling rather than `Objective::max_cost_mc`: a ceiling filters eligibility,
    /// where a cost cap nothing acceptable fits re-selects among the best-quality
    /// candidates and measured dearer (see [`Planner::objective_for`]).
    ///
    /// Legacy returns before the tightening for a complex prompt, and for a medium one
    /// under `quality` (`RoutingHint::target_tier` answers `None`), so neither is steered
    /// here either: saving money by downgrading a hard request is the one trade this
    /// product never makes (CLAUDE.md rule 4).
    fn budget_tier_ceiling(
        &self,
        request: &NormalizedRequest,
        mode: Mode,
        ceiling: Option<ModelTier>,
    ) -> Option<ModelTier> {
        let Some(headroom) = self.headroom_mc else {
            return ceiling;
        };
        // What one request costs is judged on the model the caller asked for, as legacy
        // does; a virtual name is judged on the same anchor legacy resolves it to.
        let Some(reference) = self
            .pricing
            .get(&request.model)
            .or_else(|| self.pricing.anchor_model_for(&request.model, ceiling))
        else {
            return ceiling;
        };
        let profile = routing::analyze(
            request,
            self.state.routing_v2.difficulty_model,
            // The same hints the plan itself is analysed under, so the band this gate
            // reads is the band the plan will report (`Planner::exact_plan`,
            // `routing::plan`).
            ProfileHints {
                critical: false,
                requested_top_tier: self
                    .pricing
                    .get(&request.model)
                    .is_some_and(|m| m.tier >= ModelTier::Premium),
            },
        );
        let complexity = Complexity::from_score(profile.difficulty as f32);
        if profile.critical.is_some()
            || complexity == Complexity::Complex
            || (complexity == Complexity::Medium && mode == Mode::Quality)
        {
            return ceiling;
        }
        let tightened = match budget_pressure_mc(Some(headroom), reference, request) {
            BudgetPressure::Critical => ModelTier::Cheap,
            BudgetPressure::Tight => ModelTier::Mid,
            BudgetPressure::Comfortable => return ceiling,
        };
        // Only ever downward: never above the caller's own model's tier, and never above
        // a ceiling a policy or the plan already set.
        Some(
            ceiling
                .map_or(tightened, |ceiling| ceiling.min(tightened))
                .min(reference.tier),
        )
    }

    /// Plan `request` with `mode`, over every eligible model that also passes `extra`.
    pub fn plan(
        &self,
        request: &NormalizedRequest,
        mode: Mode,
        tier_ceiling: Option<ModelTier>,
        extra: &dyn Fn(&ModelPricing) -> bool,
    ) -> std::result::Result<RoutePlan, PlanError> {
        self.plan_with_health(request, mode, tier_ceiling, extra, true)
    }

    /// [`Planner::plan`], and when every candidate's circuit is open, once more without
    /// the breakers.
    ///
    /// A breaker exists to stop a dying provider being hammered, and it does that by
    /// steering traffic to another model. When it has excluded *everything* the caller may
    /// use, there is nothing to steer to, and refusing before trying turns one provider's
    /// incident into an outright outage for the customer — and, for a named model whose
    /// substitutes are all on the same downed provider, into an error the client cannot
    /// act on (LQ-004, `lq004_the_fallback_chain_never_ends_on_a_named_model_...`). The
    /// call is then attempted, rationed to one call per probe interval (20s) on that
    /// credential by [`HealthBook::claim_last_resort_probe`] — whatever that call's own
    /// outcome — and with no retries, so a provider that is
    /// already down is probed rather than hammered (track R review round 1).
    fn plan_or_last_resort(
        &self,
        request: &NormalizedRequest,
        mode: Mode,
        tier_ceiling: Option<ModelTier>,
        extra: &dyn Fn(&ModelPricing) -> bool,
    ) -> std::result::Result<(RoutePlan, bool), PlanError> {
        match self.plan_with_health(request, mode, tier_ceiling, extra, true) {
            Ok(plan) => Ok((plan, false)),
            Err(PlanError::NoCapableModel) => self
                .plan_with_health(request, mode, tier_ceiling, extra, false)
                .map(|plan| (plan, true)),
        }
    }

    fn plan_with_health(
        &self,
        request: &NormalizedRequest,
        mode: Mode,
        tier_ceiling: Option<ModelTier>,
        extra: &dyn Fn(&ModelPricing) -> bool,
        honour_health: bool,
    ) -> std::result::Result<RoutePlan, PlanError> {
        let engine = &self.state.routing_v2;
        let inputs = RoutingInputs {
            allowed_models: self.auth.allowed_models.clone(),
            ..Default::default()
        };
        let now = Instant::now();
        let eligible = |m: &ModelPricing| {
            self.eligible_with(m, tier_ceiling, &inputs, now, honour_health) && extra(m)
        };
        let scope = self.auth.org_id.to_string();
        let feedback = engine.feedback.for_scope(&scope);
        let objective = self.objective_for(request, mode);
        routing::plan(&PlanInput {
            request,
            objective,
            pricing: self.pricing,
            registry: &engine.registry,
            difficulty_model: engine.difficulty_model,
            eligible: &eligible,
            feedback: Some(&feedback),
            critical_hint: false,
            affinity: self.affinity.as_ref(),
            difficulty_hint: None,
        })
    }

    /// The largest context window among eligible models with the request's capabilities.
    fn largest_window(
        &self,
        request: &NormalizedRequest,
        tier_ceiling: Option<ModelTier>,
    ) -> Option<u64> {
        let inputs = RoutingInputs {
            allowed_models: self.auth.allowed_models.clone(),
            ..Default::default()
        };
        let now = Instant::now();
        let tools = request.requires_tools();
        let vision = request.requires_vision();
        self.pricing
            .all()
            .filter(|m| m.supports_chat)
            .filter(|m| (!tools || m.supports_tools) && (!vision || m.supports_vision))
            .filter(|m| self.eligible(m, tier_ceiling, &inputs, now))
            .map(|m| u64::from(m.context_window))
            .max()
    }

    /// A plan holding only `model_id`, for an exact decision: the planner scores it (task,
    /// difficulty, predicted acceptance), and there is nothing else to fall back to.
    fn exact_plan(
        &self,
        request: &NormalizedRequest,
        model_id: &str,
        provider: &str,
        mode: Mode,
    ) -> (RoutePlan, bool) {
        let engine = &self.state.routing_v2;
        let only = |m: &ModelPricing| m.model_id == model_id;
        let scored = routing::plan(&PlanInput {
            request,
            objective: Objective::preset(mode),
            pricing: self.pricing,
            registry: &engine.registry,
            difficulty_model: engine.difficulty_model,
            eligible: &only,
            feedback: None,
            critical_hint: false,
            affinity: None,
            difficulty_hint: None,
        });
        match scored {
            Ok(mut plan) if plan.primary.model_id == model_id => {
                plan.fallbacks.clear();
                plan.escalation.clear();
                plan.cascade = false;
                // A named or pinned model is the caller's or the organisation's own choice;
                // it is not "below the bar" in the sense x-aegis-degraded reports.
                plan.degraded = false;
                (plan, true)
            }
            _ => {
                let requested_top_tier = self
                    .pricing
                    .get(&request.model)
                    .is_some_and(|m| m.tier >= ModelTier::Premium);
                let profile = routing::analyze(
                    request,
                    engine.difficulty_model,
                    ProfileHints {
                        critical: false,
                        requested_top_tier,
                    },
                );
                (
                    RoutePlan {
                        profile,
                        objective: Objective::preset(mode),
                        bar: 0.0,
                        reference: "requested",
                        reference_p: 0.0,
                        primary: PlannedModel {
                            model_id: model_id.to_string(),
                            provider: provider.to_string(),
                            p_accept: 0.0,
                            expected_cost_mc: 0,
                            expected_latency_ms: 0.0,
                        },
                        escalation: Vec::new(),
                        fallbacks: Vec::new(),
                        cascade: false,
                        degraded: false,
                        candidates_considered: 1,
                        explanation: Vec::new(),
                    },
                    false,
                )
            }
        }
    }

    /// What a request that names `named` by its own id may be served by (LQ-004).
    ///
    /// [`NamedRoute::PlanFreely`] when the named model can be served and v2 may plan
    /// around it, [`NamedRoute::NoSubstitute`] when it cannot be served and nothing at its
    /// tier or above is reachable (a downgrade nobody chose, so the caller bills it as
    /// one), and an error only when the name may not be served at all on the pooled keys
    /// (an unpriced row: `router::refuse_unpriced_model_on_the_pool`). Otherwise the
    /// legacy router's rule for a named model it cannot serve as asked
    /// (`router::passthrough_capped`), reproduced so both routers answer the same way:
    ///
    /// * Only weaker evidence stands in the way — a provider listing that lacks it (which
    ///   can be hours old), a retired or unpriced row (still priced, A-029) — so the model
    ///   is tried, and its provider's own 404 is what substitutes it next time (track Q
    ///   review round 3).
    /// * The organisation's credentials cannot reach its provider at all, or the provider
    ///   answered "no such model" for it under this credential scope, or its circuit is
    ///   open: the cheapest reachable model at its tier or above serves it — never weaker,
    ///   and never the dearest model the organisation can reach, which is what a single
    ///   404 used to cost ($0.30/$2.50 Flash traffic billed at $10/$50).
    fn named_model_route(
        &self,
        request: &NormalizedRequest,
        named: &ModelPricing,
        mode: Mode,
        tier_ceiling: Option<ModelTier>,
        notes: &[String],
    ) -> Result<NamedRoute> {
        let inputs = RoutingInputs {
            allowed_models: self.auth.allowed_models.clone(),
            ..Default::default()
        };
        let now = Instant::now();
        let reasons = reachability::reasons(
            named,
            self.pricing,
            self.ctx.reach.configured_providers.as_ref(),
            Some(&self.ctx.reach.evidence),
            None,
            reachability::Surface::Chat,
        );
        let gap = reachability::credential_gap(reasons);
        // Whether to honour the model the caller named is decided on this credential
        // scope's health alone (audit A-018, `RouteContext::health_scope`). The legacy
        // router asks the process-wide `ProviderHealth` here, which is not org-scoped: one
        // tenant's incident force-substituted every other tenant's named model, on keys
        // this scope's own breaker says are healthy (track R review round 1). The
        // process-wide book still filters the *substitute* set below, which is what it is
        // for: a substitute is chosen because something is already wrong.
        let provider_up = self.state.routing_v2.health.is_available(
            &named.provider,
            self.ctx.health_scope(),
            now,
        );
        let allowed_by_plan = tier_ceiling.is_none_or(|ceiling| named.tier <= ceiling);
        let allowed_by_list = is_allowed_model(&named.model_id, &inputs, Some(self.pricing));
        let servable = allowed_by_plan && allowed_by_list && provider_up && gap.is_none();
        let has_adapter = self.state.providers.for_model(&named.model_id).is_some();

        // The permitted set, used both for a passthrough's redundancy and for a
        // substitution: what this key and plan allow, with the capabilities the request
        // needs, reachable and not circuit-broken. The legacy router's set
        // (`router::alternates_for`, `router::passthrough_capped`).
        let required_context = request
            .estimated_input_tokens()
            .saturating_add(request.max_tokens.map(u64::from).unwrap_or(0))
            .min(u32::MAX as u64) as u32;
        let requirements = Requirements {
            tools: request.requires_tools(),
            vision: request.requires_vision(),
            min_context: required_context,
            chat: true,
        };
        let permitted = || {
            self.pricing
                .all()
                .filter(|m| m.model_id != named.model_id)
                .filter(move |m| PricingTable::satisfies(m, requirements))
                .filter(|m| self.eligible(m, tier_ceiling, &inputs, now))
                // The process-wide breaker the legacy pipeline, embeddings and the
                // provider sweeps all feed. A substitute is chosen because something is
                // already wrong, so an outage either health book has seen takes its
                // provider out of the substitute set: the open circuit of a whole
                // provider used to be served by the dearest model the org could reach,
                // and serving it from the same downed provider is no better.
                .filter(|m| self.state.health.is_available(&m.provider))
        };
        // The cheapest permitted models at the named model's tier or above, in price
        // order: a substitution's chain, and a passthrough's same-tier redundancy.
        let same_tier_or_better = |exclude: Option<&str>| {
            let mut models: Vec<ModelPricing> = permitted()
                .filter(|m| m.tier >= named.tier)
                .filter(|m| exclude.is_none_or(|id| m.model_id != id))
                .cloned()
                .collect();
            models.sort_by(|a, b| {
                a.blended_per_mtok()
                    .cmp(&b.blended_per_mtok())
                    .then_with(|| a.model_id.cmp(&b.model_id))
            });
            models
        };
        let planned_of = |models: &[ModelPricing]| -> Vec<PlannedModel> {
            models
                .iter()
                .take(MAX_SUBSTITUTE_ALTERNATES)
                .map(|m| PlannedModel {
                    model_id: m.model_id.clone(),
                    provider: m.provider.clone(),
                    p_accept: 0.0,
                    expected_cost_mc: 0,
                    expected_latency_ms: 0.0,
                })
                .collect()
        };

        if servable {
            if reasons.is_empty() && has_adapter {
                // v2 plans, holding the named model as the quality it may not fall below.
                return Ok(NamedRoute::PlanFreely);
            }
            if !has_adapter {
                // No adapter can call it: the planner would have excluded it anyway, and
                // there is nothing to pass through to.
                return Ok(NamedRoute::PlanFreely);
            }
            // Which reasons a passthrough may override, listed rather than left residual:
            // the branch is reached precisely when `reasons` is non-empty, so anything
            // not named here (a future `Unreachable` variant, `NotChat`) must substitute
            // instead of being dispatched (track R review round 1).
            use reachability::Unreachable;
            //
            // `Unreachable::Retired` covers two different situations, because
            // `reachability` produces it from `!is_active` alone: a provider retirement
            // (RETIRED_MODEL_IDS, which every loader forces inactive) and a catalogue row
            // an operator deliberately deactivated. A caller may still name a model its
            // provider retired — legacy `router::passthrough_capped` serves it, so the
            // client sees the provider's own 404 rather than a silent substitute (A-029).
            // A row an operator switched off (a wrong price, a vendor withdrawing it) is
            // different: brief behaviour (d) says an inactive row is priced but never
            // dispatched, and serving it would pay the real price and meter the stale one,
            // so v2 substitutes like for like instead (track R review round 2).
            let passthroughable = |reason: Unreachable| match reason {
                Unreachable::NotListedByProvider | Unreachable::Unpriced => true,
                Unreachable::Retired => RETIRED_MODEL_IDS.contains(&named.model_id.as_str()),
                _ => false,
            };
            if !Unreachable::ORDER
                .into_iter()
                .filter(|reason| reasons.contains(*reason))
                .all(passthroughable)
            {
                return Ok(NamedRoute::PlanFreely);
            }
            // On the platform's pooled keys a model with no verified price is refused, not
            // passed through: Aegis would pay the provider and meter the request at $0
            // (release 2a, `router::refuse_unpriced_on_the_pool`). The `Directive::Exact`
            // branch applies the same guard; this branch used to skip it, which is the
            // same revenue hole on a named `DISCOVERED_UNPRICED` model (track R review
            // round 1).
            refuse_unpriced_model_on_the_pool(
                &named.model_id,
                self.pricing,
                self.ctx.reach.on_pooled_keys(),
            )?;
            let (mut plan, scored) =
                self.exact_plan(request, &named.model_id, &named.provider, mode);
            // Not an exact decision. `exact` clears the fallbacks and reserves the plan
            // for one model, which LQ-002 requires of a passthrough *hint*, a policy
            // passthrough and a pin — a request that merely named a model is not one of
            // those. This branch is reached precisely when the named model carries weaker
            // evidence against it (a provider listing that can be hours old, an unpriced
            // row, a provider retirement), so it is the likeliest of all named requests to
            // be answered with a 404 or a 503: planning it alone meant no failover at all,
            // while legacy gives it two same-tier-or-better alternates on another provider
            // (`router::passthrough_capped`: "requests the router merely keeps on their
            // requested model still get same-tier redundancy"). Track R review round 3.
            // Cross-provider, like the legacy set whose contract the note above cites
            // (`openai_compat::alternates_for` filters `m.provider != selected.provider`):
            // the case this redundancy exists for is the named model's own provider
            // failing, and at plan time it has not failed yet, so the process-wide health
            // filter in `permitted` cannot do this job (track R review round 4). The
            // substitution branch below keeps its own set unfiltered, because there the
            // chain is about price order on a provider already chosen.
            let redundancy: Vec<ModelPricing> = same_tier_or_better(None)
                .into_iter()
                .filter(|m| m.provider != named.provider)
                .collect();
            plan.fallbacks = planned_of(&redundancy);
            let mut notes = notes.to_vec();
            notes.push(format!(
                "{} is the model you named; it is served by it unchanged",
                named.model_id
            ));
            return Ok(NamedRoute::Routed(Box::new(Route {
                plan,
                exact: false,
                scored,
                reason: RoutingReason::Passthrough,
                mode,
                tier_ceiling,
                notes,
                forced_substitution: false,
            })));
        }

        let candidates = same_tier_or_better(None);
        // Nothing at the named model's tier or above is reachable: v2 plans over what is
        // left, and the caller bills that plan as the downgrade nobody chose
        // ([`NamedRoute::NoSubstitute`]), rather than inventing a substitute.
        let Some(substitute) = candidates.first().cloned() else {
            return Ok(NamedRoute::NoSubstitute);
        };
        let (mut plan, scored) =
            self.exact_plan(request, &substitute.model_id, &substitute.provider, mode);
        // The chain may still try other models at or above the named model's tier, in
        // price order, but never the named model itself: ending the chain on it made one
        // more call that 404s, refreshed the 24 h mark and hid the real error from the
        // client (track Q review round 3).
        plan.fallbacks = planned_of(&same_tier_or_better(Some(&substitute.model_id)));
        let mut notes = notes.to_vec();
        notes.push(crate::engine::router::substitution_explanation(
            named,
            &substitute,
            provider_up,
            allowed_by_plan,
            allowed_by_list,
            gap,
            self.ctx.reach.on_pooled_keys(),
        ));
        Ok(NamedRoute::Routed(Box::new(Route {
            plan,
            exact: false,
            scored,
            reason: crate::engine::router::substitution_reason(provider_up),
            mode,
            tier_ceiling,
            notes,
            // Within the plan and the allow-list nobody chose this substitution: an
            // outage or a credential gap forced it, so it claims no savings and carries
            // no savings fee (audit A-020 keeps compression out of the fee the same way).
            forced_substitution: allowed_by_plan
                && allowed_by_list
                && (!provider_up || gap.is_some()),
        })))
    }
}

/// How many models at or above a named model's tier the chain may try after a forced
/// substitution. The legacy chain's bound, so an outage cannot turn one request into a
/// walk of the whole catalogue.
const MAX_SUBSTITUTE_ALTERNATES: usize = 2;

/// Whether the circuit breakers must be set aside for this request: no candidate in
/// `plan` is on a provider the health book would admit.
///
/// A breaker protects a provider by sending traffic elsewhere. When every model the
/// caller may use is behind an open circuit there is no elsewhere, and skipping them all
/// returns an error with nothing attempted — the client cannot tell a dead provider from
/// a gateway that refused to try, and a named model whose like-for-like substitutes are
/// all on the same provider gets no answer at all (LQ-004). One attempt is made instead,
/// rationed by [`HealthBook::claim_last_resort_probe`] to one call per probe interval
/// (20s) on that credential, whatever that call's own outcome, and given no
/// retries, and a `Retry-After` cooldown is still obeyed (track R review round 1).
fn breaker_bypassed(state: &AppState, ctx: &RouteContext, plan: &RoutePlan) -> bool {
    let now = Instant::now();
    let scope = ctx.health_scope();
    !std::iter::once(&plan.primary)
        .chain(plan.fallbacks.iter())
        .chain(plan.escalation.iter())
        .any(|planned| {
            state
                .routing_v2
                .health
                .is_available(&planned.provider, scope, now)
        })
}

/// The error for a request no permitted model can serve at all.
fn nothing_available(auth: &AuthContext) -> AegisError {
    if auth.allowed_models.is_some() {
        AegisError::ModelNotAllowed(
            "no active models permitted by this API key's allowed scope are currently available"
                .to_string(),
        )
    } else {
        AegisError::ModelNotAllowed("no available models match provider configuration".to_string())
    }
}

/// The error for a request too large for every available context window, even compacted.
fn context_too_large(tokens: u64, max_tokens: Option<u32>, window: u64) -> AegisError {
    AegisError::BadRequest(format!(
        "this request does not fit any model available to it: about {tokens} input tokens \
         plus max_tokens {} exceed the largest context window ({window} tokens), and the \
         conversation could not be compacted to fit without dropping what it depends on",
        max_tokens.unwrap_or(0)
    ))
}

/// Route a request: resolve the directive, then plan. A request too large for every
/// eligible window is planned on its compacted form (compression v2 is stateless, so the
/// compaction is recomputed for the routed model in [`fit`]).
pub fn route_request(
    planner: &Planner<'_>,
    request: &NormalizedRequest,
    hint: RoutingHint,
) -> Result<Route> {
    match directive(request, planner.pricing, hint, planner.ctx, planner.auth)? {
        Directive::Exact {
            model,
            provider,
            reason,
            why,
        } => {
            // On the platform's pooled keys a model without a verified price is refused,
            // not passed through: the platform would pay for it and meter it at $0
            // (release 2a, `router::refuse_unpriced_on_the_pool`).
            refuse_unpriced_model_on_the_pool(
                &model,
                planner.pricing,
                planner.ctx.reach.on_pooled_keys(),
            )?;
            let mode = mode_for(&request.model, hint);
            let (plan, scored) = planner.exact_plan(request, &model, &provider, mode);
            Ok(Route {
                plan,
                exact: true,
                scored,
                reason,
                mode,
                tier_ceiling: None,
                notes: vec![why],
                forced_substitution: false,
            })
        }
        Directive::Plan {
            mode,
            tier_ceiling,
            reason,
            why,
        } => {
            let mut notes: Vec<String> = why.into_iter().collect();
            // A model the caller named by its own id is not a preference the planner may
            // trade away: it is served by it, or — when the organisation's credentials
            // cannot reach it at all, or its provider's circuit is open — substituted like
            // for like, which is the legacy router's rule and the one the fallback chain
            // follows (LQ-004, CLAUDE.md rule 4; `router::passthrough_capped`). v2 plans
            // freely around a named model only when that model could have served the
            // request, and then never below its own predicted quality
            // (`Planner::objective_for`).
            //
            // Which of the two "v2 may plan" answers it gave is what decides whether the
            // plan below may claim savings, and `named_model_route` says so itself: the
            // flag used to be inferred from `plan.degraded`, which is
            // `best_p < target - 0.005` and therefore false on an easy prompt however bad
            // the downgrade, so an outage substitution with no like-for-like replacement
            // was billed as a routing win and charged the savings share (track R review
            // round 3, LQ-004, A-020).
            let mut named_unservable = false;
            if let Some(named) = planner.pricing.get(&request.model) {
                if !is_virtual_model(&request.model) {
                    match planner.named_model_route(request, named, mode, tier_ceiling, &notes)? {
                        NamedRoute::Routed(route) => return Ok(*route),
                        NamedRoute::NoSubstitute => named_unservable = true,
                        NamedRoute::PlanFreely => {}
                    }
                }
            }
            // The caller named a model this deployment prices, and `named_model_route`
            // could neither serve it nor find a reachable like-for-like substitute
            // (`NoSubstitute`), so the generic plan below is a downgrade nobody chose: an
            // outage or a credential gap forced it, and it claims no savings and carries
            // no savings fee, exactly as the substitution branch does. Without this the
            // savings share was invoiced on an outage downgrade the response itself
            // reported as `x-aegis-degraded` (LQ-004, A-020; track R review rounds 2
            // and 3). `plan.degraded` and `last_resort` stay in the test for the cases
            // `named_model_route` never saw — a virtual name is excluded by
            // `named_floor`, but a plan that ends up below its own bar, or one planned
            // with the breakers set aside, is a downgrade nobody chose either.
            //
            // A named model that *was* servable and was planned around by a cheaper equal
            // is not this case: `objective_for` pins `epsilon` and `max_ability_drop` to
            // zero, so such a plan meets the bar and carries `degraded == false`, and the
            // measured savings story for named-model traffic is unchanged.
            // Budget-pressure steering, after the named-model decision exactly as legacy
            // applies it after `passthrough_capped` (track R review round 3).
            let tier_ceiling = {
                let steered = planner.budget_tier_ceiling(request, mode, tier_ceiling);
                // A budget ceiling is a *preference*, never a refusal. Legacy's
                // `select_at_tier` falls back to `passthrough_capped` and serves the
                // request when nothing sits at the tightened tier (engine/router.rs), and
                // v2 must do the same: tightening it unconditionally meant an org whose
                // key or configured providers leave no Cheap-tier row got
                // `ModelNotAllowed` ("no active models ... are currently available" — they
                // were available; a budget ceiling had excluded them) on the strategy that
                // is the default, from the mechanism whose whole point is "a far better
                // outcome than a wall of 402s" (track R review round 4).
                //
                // The probe is the same planning call the match below makes, so what is
                // tested is exactly what would fail; it is pure and reached only in the
                // rare steered case, and any planning error — not only `NoCapableModel` —
                // relaxes the ceiling, so the error the caller finally sees is always the
                // one the widest permitted set produces.
                //
                // The plan must also hold *without* the breakers set aside. A
                // `last_resort` plan is one every candidate's circuit is open for, and it
                // is rationed to one probe per 20 seconds per credential
                // (`claim_last_resort_probe`), so accepting the tightened ceiling on it
                // turned the wall of 402s this mechanism exists to prevent into a wall of
                // 503s ("... is cooling down after provider errors") for the near-cap org,
                // while the untightened ceiling had a healthy higher-tier candidate
                // (track R review round 5).
                let held = (steered != tier_ceiling)
                    .then(|| {
                        planner
                            .plan_or_last_resort(request, mode, steered, &|_| true)
                            .ok()
                            .filter(|(_, last_resort)| !last_resort)
                    })
                    .flatten();
                match held {
                    None => tier_ceiling,
                    Some((steered_plan, _)) => {
                        // Only say the request was limited when the ceiling actually
                        // changed the model chosen. Under `Tight` pressure the ceiling is
                        // `min(Mid)`, which a Simple prompt was going to be served at
                        // anyway, and the stored explanation then told the customer their
                        // budget had limited a request it had not (track R review
                        // round 5). The second plan is one extra call in the already-rare
                        // steered case, and it is pure.
                        let load_bearing = planner
                            .plan_or_last_resort(request, mode, tier_ceiling, &|_| true)
                            .is_ok_and(|(open, _)| {
                                open.primary.model_id != steered_plan.primary.model_id
                            });
                        if load_bearing {
                            if let Some(ceiling) = steered {
                                notes.push(format!(
                                    "this organisation is close to its budget, so this \
                                     request is limited to {} tier models or below rather \
                                     than being refused later in the month",
                                    ceiling.as_str()
                                ));
                            }
                        }
                        steered
                    }
                }
            };
            let named_floor =
                !is_virtual_model(&request.model) && planner.pricing.get(&request.model).is_some();
            let forced_downgrade = |plan: &RoutePlan, last_resort: bool| {
                named_floor
                    && (named_unservable || plan.degraded || last_resort)
                    && plan.primary.model_id != request.model
            };
            match planner.plan_or_last_resort(request, mode, tier_ceiling, &|_| true) {
                Ok((plan, last_resort)) => {
                    if last_resort {
                        // One sentence, written with continuations so no source
                        // indentation is captured: this note is stored on the usage
                        // record and shown in the dashboard's request log, where a run of
                        // spaces is visible (track R review round 1, LQ-039).
                        notes.push(format!(
                            "every model this request may use is on a provider whose \
                             circuit is open; {} was tried rather than refusing the \
                             request",
                            plan.primary.model_id
                        ));
                    }
                    if named_unservable && plan.primary.model_id != request.model {
                        // Written with continuations so no source indentation is captured:
                        // the note is stored on the usage record and shown in the
                        // dashboard's request log (LQ-039).
                        notes.push(format!(
                            "{} is unavailable to this request and no model at its tier \
                             or above could be reached; {} served it instead, so no \
                             savings are claimed",
                            request.model, plan.primary.model_id
                        ));
                    }
                    Ok(Route {
                        forced_substitution: forced_downgrade(&plan, last_resort),
                        plan,
                        exact: false,
                        scored: true,
                        reason,
                        mode,
                        tier_ceiling,
                        notes,
                    })
                }
                Err(PlanError::NoCapableModel) => {
                    let Some(window) = planner.largest_window(request, tier_ceiling) else {
                        return Err(nothing_available(planner.auth));
                    };
                    let tokens = request.estimated_input_tokens();
                    if compression::fits(tokens, request.max_tokens, window)
                        || planner.auth.zero_retention
                    {
                        // It would fit the largest window, so size is not what excluded
                        // every model (tools, vision, health...); or this organisation's
                        // prompts are never rewritten.
                        if planner.auth.zero_retention
                            && !compression::fits(tokens, request.max_tokens, window)
                        {
                            return Err(context_too_large(tokens, request.max_tokens, window));
                        }
                        return Err(nothing_available(planner.auth));
                    }
                    let (compacted, report) =
                        compression::compress(request, window, &compression::Config::default());
                    if report.does_not_fit
                        || !compression::fits(report.tokens_after, request.max_tokens, window)
                    {
                        return Err(context_too_large(tokens, request.max_tokens, window));
                    }
                    let after = report.tokens_after;
                    let max_tokens = request.max_tokens;
                    let fits_compacted = |m: &ModelPricing| {
                        compression::fits(after, max_tokens, u64::from(m.context_window))
                    };
                    let plan = planner
                        .plan(&compacted, mode, tier_ceiling, &fits_compacted)
                        .map_err(|_| context_too_large(tokens, request.max_tokens, window))?;
                    if named_unservable && plan.primary.model_id != request.model {
                        // Written with continuations so no source indentation is captured:
                        // the note is stored on the usage record and shown in the
                        // dashboard's request log (LQ-039).
                        notes.push(format!(
                            "{} is unavailable to this request and no model at its tier \
                             or above could be reached; {} served it instead, so no \
                             savings are claimed",
                            request.model, plan.primary.model_id
                        ));
                    }
                    Ok(Route {
                        // The compacted re-plan is still a plan over what is left, so a
                        // named model it could not serve is the same forced downgrade.
                        forced_substitution: forced_downgrade(&plan, false),
                        plan,
                        exact: false,
                        scored: true,
                        reason,
                        mode,
                        tier_ceiling,
                        notes,
                    })
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Compression v2: fit the request to the routed model
// ---------------------------------------------------------------------------

/// What compression v2 did for one request.
#[derive(Debug, Clone)]
pub struct Fitted {
    pub request: NormalizedRequest,
    pub report: CompressionReport,
    /// `none`, `lossless`, `compacted`, `replanned` (routed to a larger window instead of
    /// compacting), or `off` (zero-retention: delivered exactly as written).
    pub action: &'static str,
    pub window: Option<u64>,
}

impl Fitted {
    /// Tokens compression removed, estimated (chars/4). Zero when nothing changed.
    pub fn tokens_saved(&self) -> u64 {
        match self.action {
            "lossless" | "compacted" => self
                .report
                .tokens_before
                .saturating_sub(self.report.tokens_after),
            _ => 0,
        }
    }

    fn explanation(&self, model: &str) -> String {
        let window = self
            .window
            .map(|w| format!("{w}-token"))
            .unwrap_or_else(|| "unknown".into());
        match self.action {
            "compacted" => format!(
                "compacted {} earlier turns into {} quoted lines to fit {model}'s {window} window \
                 (~{} -> ~{} tokens, estimated)",
                self.report.turns_compacted,
                self.report.state_lines,
                self.report.tokens_before,
                self.report.tokens_after
            ),
            "lossless" => format!(
                "fits {model}'s {window} window; cleaned {} tool outputs losslessly (terminal codes, JSON whitespace)",
                self.report.lossless_rewrites
            ),
            "off" => "zero-retention organisation: the prompt is delivered exactly as written".to_string(),
            _ => format!("fits {model}'s {window} window; sent unchanged"),
        }
    }
}

/// Compress `request` for the routed model's window (`Mode::Fit`). A conversation that does
/// not fit is re-planned onto a model whose window holds all of it before anything is
/// compacted — "when unsure, keep more context". Only when no eligible model holds it is it
/// compacted, and only when compaction cannot make it fit is the request refused.
pub fn fit(planner: &Planner<'_>, request: NormalizedRequest, route: &mut Route) -> Result<Fitted> {
    let zero_retention = planner.auth.zero_retention;
    let max_tokens = request.max_tokens;
    let window = planner
        .pricing
        .get(&route.plan.primary.model_id)
        .map(|m| u64::from(m.context_window));
    let lossless = compression::Config {
        mode: if zero_retention {
            compression::Mode::Off
        } else {
            compression::Mode::Lossless
        },
        ..compression::Config::default()
    };
    let unchanged_action = |report: &CompressionReport| {
        if zero_retention {
            "off"
        } else if report.lossless_rewrites > 0 {
            "lossless"
        } else {
            "none"
        }
    };

    let Some(window) = window else {
        // An unpriced exact model: its window is unknown, so only lossless clean-up.
        let (cleaned, report) = compression::compress(&request, u64::MAX, &lossless);
        let action = unchanged_action(&report);
        return Ok(Fitted {
            request: cleaned,
            report,
            action,
            window: None,
        });
    };

    let (cleaned, report) = compression::compress(&request, window, &lossless);
    if compression::fits(report.tokens_after, max_tokens, window) {
        let action = unchanged_action(&report);
        return Ok(Fitted {
            request: cleaned,
            report,
            action,
            window: Some(window),
        });
    }

    let tokens = report.tokens_after;
    if !route.exact {
        let whole =
            |m: &ModelPricing| compression::fits(tokens, max_tokens, u64::from(m.context_window));
        if let Ok(plan) = planner.plan(&cleaned, route.mode, route.tier_ceiling, &whole) {
            let new_window = planner
                .pricing
                .get(&plan.primary.model_id)
                .map(|m| u64::from(m.context_window));
            route.notes.push(format!(
                "the conversation (~{tokens} tokens) does not fit {}'s {window}-token window; \
                 re-planned to {} rather than compacting it",
                route.plan.primary.model_id, plan.primary.model_id
            ));
            route.plan = plan;
            return Ok(Fitted {
                request: cleaned,
                report,
                action: "replanned",
                window: new_window,
            });
        }
    }
    if zero_retention {
        return Err(context_too_large(tokens, max_tokens, window));
    }

    let (compacted, compact_report) =
        compression::compress(&request, window, &compression::Config::default());
    if compact_report.does_not_fit
        || !compression::fits(compact_report.tokens_after, max_tokens, window)
    {
        return Err(context_too_large(tokens, max_tokens, window));
    }
    // Every other model the plan may call must hold the compacted request too.
    let after = compact_report.tokens_after;
    let holds = |planned: &PlannedModel| {
        planner
            .pricing
            .get(&planned.model_id)
            .is_some_and(|m| compression::fits(after, max_tokens, u64::from(m.context_window)))
    };
    route.plan.fallbacks.retain(holds);
    route.plan.escalation.retain(holds);
    Ok(Fitted {
        request: compacted,
        report: compact_report,
        action: "compacted",
        window: Some(window),
    })
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

/// Retries per candidate on a plan with fallbacks: one, the configuration the offline eval
/// measured (`apps/eval/src/routing/v2.rs`, `retries_per_candidate: 1`) — another provider
/// at the same bar is a better second try than the same one. A plan with nothing to fall
/// back to (an exact decision, or a single reachable model) gets the legacy pipeline's full
/// retry budget instead ([`retries_for`]).
const RETRIES_WITH_FALLBACKS: u32 = 1;

/// Retries per candidate for `route`.
fn retries_for(route: &Route) -> u32 {
    if route.exact || route.plan.fallbacks.is_empty() {
        fallback::MAX_RETRIES
    } else {
        RETRIES_WITH_FALLBACKS
    }
}

/// Slack kept between the last attempt and the request deadline, so the gateway answers
/// before the outer `TimeoutLayer` cancels the handler mid-call (which would lose the
/// health and feedback observations of that call).
const DEADLINE_SLACK: Duration = Duration::from_secs(2);

/// No attempt starts with less time than this left.
const MIN_ATTEMPT: Duration = Duration::from_secs(1);

/// The request deadline, as the budget every attempt is cut to.
#[derive(Debug, Clone, Copy)]
pub struct Deadline {
    until: Instant,
}

impl Deadline {
    pub fn new(config: &Config) -> Deadline {
        Deadline {
            until: Instant::now() + config.request_deadline.saturating_sub(DEADLINE_SLACK),
        }
    }

    pub fn remaining(&self) -> Duration {
        self.until.saturating_duration_since(Instant::now())
    }

    /// The timeout for one call: the model's own, cut to what the deadline leaves. `None`
    /// when too little is left to start one.
    pub fn budget_for(&self, timeout: Duration) -> Option<Duration> {
        let remaining = self.remaining();
        (remaining >= MIN_ATTEMPT).then(|| timeout.min(remaining))
    }
}

/// One upstream call (or a candidate skipped before one), as the decision record shows it.
#[derive(Debug, Clone, Serialize)]
pub struct AttemptRecord {
    pub model: String,
    /// The provider actually called (OpenRouter when the model's own had no credential).
    pub provider: String,
    /// `primary`, `fallback` or `escalation`.
    pub role: &'static str,
    /// `ok`, `provider_error`, `timeout`, `rate_limited`, `client_error`, `circuit_open`,
    /// `no_credential`, `no_adapter`, `deadline`, `empty_stream`, `refusal`.
    pub result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// The output check that rejected this answer, when one did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<&'static str>,
    pub retries: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_mc: i64,
}

impl AttemptRecord {
    fn skipped(
        planned: &PlannedModel,
        provider: &str,
        role: &'static str,
        result: &'static str,
    ) -> AttemptRecord {
        AttemptRecord {
            model: planned.model_id.clone(),
            provider: provider.to_string(),
            role,
            result,
            status: None,
            check: None,
            retries: 0,
            input_tokens: 0,
            output_tokens: 0,
            cost_mc: 0,
        }
    }
}

/// A short, customer-readable class for a failed call: what an explanation and the decision
/// record say about it. Never the provider's message, which can echo request content.
pub fn failure_class(error: &AegisError) -> String {
    match error {
        AegisError::ProviderTimeout(_) | AegisError::StreamTimeout { .. } => "timeout".to_string(),
        AegisError::Provider { status: 429, .. } => "rate limited (429)".to_string(),
        AegisError::Provider { status, .. } if *status >= 500 => format!("provider error {status}"),
        AegisError::Provider { status, .. } => format!("rejected by the provider ({status})"),
        AegisError::BadRequest(_) => "no credential for its provider".to_string(),
        AegisError::AllProvidersFailed(_) => "unavailable".to_string(),
        other => other.error_type().to_string(),
    }
}

fn result_class(error: &AegisError) -> &'static str {
    match error {
        AegisError::ProviderTimeout(_) | AegisError::StreamTimeout { .. } => "timeout",
        AegisError::Provider { status: 429, .. } => "rate_limited",
        AegisError::Provider { status: 408, .. } => "timeout",
        AegisError::Provider { status, .. } if *status >= 500 => "provider_error",
        AegisError::Provider { .. } => "client_error",
        _ => "provider_error",
    }
}

/// What a failed call tells the health book: provider-side failures only (LQ-003, A-018).
pub fn call_outcome(error: &AegisError) -> CallOutcome {
    match error {
        AegisError::Provider { status: 429, .. } => CallOutcome::RateLimited {
            retry_after: crate::providers::retry_after_of(error),
        },
        e if fallback::counts_toward_circuit(e) => CallOutcome::ProviderError,
        _ => CallOutcome::ClientError,
    }
}

/// A uniform draw in [0, 1) for full-jitter backoff.
fn jitter() -> f64 {
    rand::random::<f64>()
}

/// The adapter and credential a call to `model_id` uses: its provider's, or OpenRouter's
/// when the org has no key for that provider but has one for OpenRouter (as legacy).
pub(crate) async fn credential_for(
    state: &AppState,
    auth: &AuthContext,
    model_id: &str,
) -> std::result::Result<(Arc<dyn Provider>, Credential), (&'static str, AegisError)> {
    let Some(adapter) = state.providers.for_model(model_id) else {
        return Err((
            "no_adapter",
            AegisError::AllProvidersFailed(format!("no provider adapter serves {model_id}")),
        ));
    };
    match resolve_credential(state, auth, adapter.id()).await {
        Ok(credential) => Ok((adapter, credential)),
        Err(e) => match (
            resolve_credential(state, auth, "openrouter").await,
            state.providers.get("openrouter"),
        ) {
            (Ok(credential), Some(openrouter)) => Ok((openrouter, credential)),
            _ => Err(("no_credential", e)),
        },
    }
}

/// One successful answer.
struct Answer {
    response: NormalizedResponse,
    planned: PlannedModel,
    provider: String,
    role: &'static str,
    tokens: TokenUsage,
    cost: MicroCents,
    input_cost: MicroCents,
    output_cost: MicroCents,
    /// Index of this answer's record in the attempt list.
    record: usize,
}

struct Executor<'a> {
    state: &'a AppState,
    auth: &'a AuthContext,
    ctx: &'a RouteContext,
    pricing: &'a PricingTable,
    request: &'a NormalizedRequest,
    deadline: Deadline,
    attempts: Vec<AttemptRecord>,
    /// Nothing this request may use is admitted by the health book
    /// ([`breaker_bypassed`]), so an open circuit is softened to one last-resort probe
    /// ([`HealthBook::claim_last_resort_probe`]) instead of skipping the attempt.
    bypass_breaker: bool,
}

impl Executor<'_> {
    /// Call one planned model, retrying it within the deadline. Every call's outcome goes to
    /// the health book under the credential's scope.
    async fn call(
        &mut self,
        planned: &PlannedModel,
        role: &'static str,
        retries_allowed: u32,
        clock: &mut OverheadClock,
    ) -> Result<Answer> {
        let (provider, credential) =
            match credential_for(self.state, self.auth, &planned.model_id).await {
                Ok(found) => found,
                Err((result, error)) => {
                    self.attempts.push(AttemptRecord::skipped(
                        planned,
                        &planned.provider,
                        role,
                        result,
                    ));
                    return Err(error);
                }
            };
        let engine = &self.state.routing_v2;
        let scope = self.ctx.health_scope().to_string();
        // The breaker is consulted on every attempt, bypass or not: when nothing else can
        // serve the request the open circuit is softened to one probe, it is not skipped.
        // `&&` short-circuiting used to mean `admit` was never called on the bypass path,
        // so no lease was claimed and every concurrent request was dispatched to a dead
        // provider (track R review round 1).
        if engine.health.admit(provider.id(), &scope, Instant::now()) == Admission::Rejected
            && !(self.bypass_breaker
                && engine
                    .health
                    .claim_last_resort_probe(provider.id(), &scope, Instant::now()))
        {
            self.attempts.push(AttemptRecord::skipped(
                planned,
                provider.id(),
                role,
                "circuit_open",
            ));
            return Err(AegisError::AllProvidersFailed(format!(
                "{} is cooling down after provider errors",
                provider.id()
            )));
        }
        // A last-resort attempt gets no retries: the provider is already failing, and one
        // request must not become a retry storm against it (track R review round 1).
        let retries_allowed = if self.bypass_breaker {
            0
        } else {
            retries_allowed
        };
        let base_timeout = if is_reasoning_model(&planned.model_id) {
            self.state.config.provider_timeout_reasoning
        } else {
            self.state.config.provider_timeout
        };
        // One key for every retry of this candidate, so a retry after our own timeout is
        // recognisable upstream as the same logical request (see `call_with_retries`).
        let idempotency_key = format!("aegis-{}", Uuid::new_v4());
        let mut retries = 0u32;
        loop {
            let Some(timeout) = self.deadline.budget_for(base_timeout) else {
                self.attempts.push(AttemptRecord::skipped(
                    planned,
                    provider.id(),
                    role,
                    "deadline",
                ));
                return Err(AegisError::ProviderTimeout(base_timeout.as_secs()));
            };
            let started = Instant::now();
            clock.enter_provider();
            let result = provider
                .chat(
                    &self.state.http,
                    self.request,
                    &planned.model_id,
                    &credential,
                    timeout,
                    Some(&idempotency_key),
                )
                .await;
            clock.exit_provider();
            let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
            match result {
                Ok(response) => {
                    engine.health.record(
                        provider.id(),
                        &scope,
                        CallOutcome::Success,
                        Instant::now(),
                    );
                    // A success clears an earlier "no such model" mark (release 2a,
                    // `engine::reachability`), as on the legacy path.
                    learn_availability(
                        self.state,
                        &self.ctx.reach,
                        &planned.model_id,
                        provider.id(),
                        &credential,
                        Ok(()),
                    )
                    .await;
                    self.state.metrics.record_provider_latency_ms(
                        provider.id(),
                        &planned.model_id,
                        elapsed_ms,
                    );
                    let tokens = resolve_usage(&response, self.request);
                    // The row the bill uses (`billing_row`: a dated snapshot is billed as
                    // its model), and zero logged rather than silent for an unpriced model
                    // (PQ-006), as on the legacy path.
                    let model = self.pricing.billing_row(&planned.model_id);
                    let cost = self.pricing.metered_cost(&planned.model_id, &tokens);
                    let input_cost = model
                        .map(|m| m.input_cost_of(&tokens))
                        .unwrap_or(MicroCents::ZERO);
                    let output_cost = model
                        .map(|m| m.output_cost_of(&tokens))
                        .unwrap_or(MicroCents::ZERO);
                    self.attempts.push(AttemptRecord {
                        model: planned.model_id.clone(),
                        provider: provider.id().to_string(),
                        role,
                        result: "ok",
                        status: None,
                        check: None,
                        retries,
                        input_tokens: tokens.total_input(),
                        output_tokens: tokens.output_tokens,
                        cost_mc: cost.as_i64(),
                    });
                    return Ok(Answer {
                        response,
                        planned: planned.clone(),
                        provider: provider.id().to_string(),
                        role,
                        tokens,
                        cost,
                        input_cost,
                        output_cost,
                        record: self.attempts.len() - 1,
                    });
                }
                Err(error) => {
                    engine.health.record(
                        provider.id(),
                        &scope,
                        call_outcome(&error),
                        Instant::now(),
                    );
                    self.state
                        .metrics
                        .record_provider_error(provider.id(), error.error_type());
                    if retries < retries_allowed && fallback::is_retryable(&error) {
                        let delay = retry_delay(
                            retries,
                            crate::providers::retry_after_of(&error),
                            jitter(),
                        );
                        // A retry must still be able to finish: after a timeout it needs the
                        // whole timeout again (the same rule as `retry_fits_deadline`).
                        let needs = match error {
                            AegisError::ProviderTimeout(_) => base_timeout,
                            _ => MIN_ATTEMPT,
                        };
                        if self.deadline.remaining() >= delay + needs {
                            tokio::time::sleep(delay).await;
                            retries += 1;
                            continue;
                        }
                    }
                    // The provider's own "no such model" answer keeps the model out of
                    // routing under this credential scope (`learn_availability`).
                    learn_availability(
                        self.state,
                        &self.ctx.reach,
                        &planned.model_id,
                        provider.id(),
                        &credential,
                        Err(&error),
                    )
                    .await;
                    let status = match &error {
                        AegisError::Provider { status, .. } => Some(*status),
                        _ => None,
                    };
                    self.attempts.push(AttemptRecord {
                        model: planned.model_id.clone(),
                        provider: provider.id().to_string(),
                        role,
                        result: result_class(&error),
                        status,
                        check: None,
                        retries,
                        input_tokens: 0,
                        output_tokens: 0,
                        cost_mc: 0,
                    });
                    return Err(error);
                }
            }
        }
    }
}

/// The request itself is malformed: every model and provider would reject it the same way,
/// so the error goes back to the caller rather than down the plan.
fn fails_everywhere(error: &AegisError) -> bool {
    matches!(error, AegisError::Provider { status: 400, .. })
}

/// Whether `error` on this candidate ends the chain rather than advancing it.
///
/// A 400 fails on every model: it is the caller's own request. The one other terminal case
/// is a **404 on the named model of a passthrough**: a request naming a model whose
/// provider answers "no such model" gets that answer, and the 404 is recorded as
/// reachability evidence so the next request naming it is substituted like for like
/// instead (A-029, track Q review round 3,
/// `lq004_a_named_model_the_listing_lacks_is_tried_and_its_404_substitutes_it`).
///
/// Everything else — a 5xx, a timeout, a rate limit, a 408, a credential rejection —
/// advances to the fallbacks that branch now carries, which is what it carries them for.
///
/// Round 4 narrowed this from "every 4xx on a passthrough primary", which made 429 and
/// 408 terminal and so left the fallbacks the round-3 fix added reachable only for a 5xx:
/// a rate limit on a pooled key, the likeliest upstream failure of all, was returned to
/// the caller on the default strategy while legacy served it from an alternate. One
/// reviewer proposed `!engine::fallback::counts_toward_circuit(error)` as the terminal
/// test, which would keep 401/403 terminal; the narrower rule is used instead, because
/// legacy's `execute_with_fallback` advances on *every* error and a credential rejected by
/// one provider says nothing about another provider's credential — serving the request
/// from an alternate is the fail-safe outcome (CLAUDE.md rule 4). The chain is two
/// fallbacks long, so the cost of trying them on a hopeless 401 is bounded.
fn ends_the_chain(route: &Route, role: &str, error: &AegisError) -> bool {
    if fails_everywhere(error) {
        return true;
    }
    role == "primary"
        && route.reason == RoutingReason::Passthrough
        && matches!(error, AegisError::Provider { status: 404, .. })
}

fn view(response: &NormalizedResponse) -> ResponseView<'_> {
    ResponseView {
        content: &response.content,
        finish_reason: response.finish_reason.as_deref(),
        tool_calls: response.tool_calls.as_ref(),
    }
}

// ---------------------------------------------------------------------------
// The non-streaming pipeline
// ---------------------------------------------------------------------------

/// Regret detection on the v2 path: a re-ask within the window is a negative served-answer
/// observation for the previous answer's model and task in the v2 feedback book (and, for
/// continuity, the legacy bandit arm it always penalised).
pub async fn observe_regret(state: &AppState, auth: &AuthContext, request: &NormalizedRequest) {
    let Some(user_msg) = request.last_user_message() else {
        return;
    };
    let subject = RegretSubject::of(auth.org_id, auth.user_id, auth.api_key_id);
    let Some(record) = state
        .regret_detector
        .check_and_consume_record_distributed(Some(state.store.as_ref()), &subject, &user_msg)
        .await
    else {
        return;
    };
    state.bandit.record(
        record.band,
        &record.served_model,
        false,
        MicroCents::ZERO,
        record.cost,
    );
    if let Some(v2) = &record.v2 {
        if let Some(task) = routing::TaskType::parse(&v2.task) {
            let engine = &state.routing_v2;
            let detectable = engine.registry.task_prior(task).detectable_failure_share;
            engine.feedback.record_served(
                &auth.org_id.to_string(),
                &record.served_model,
                task,
                v2.p_accept,
                detectable,
                true,
            );
        }
    }
    tracing::info!(
        org_id = %auth.org_id,
        penalized_model = %record.served_model,
        "regret detected: the caller re-asked after a routed answer; recorded as negative feedback"
    );
}

/// The conversation's prompt-cache affinity for the planner: the model that served the
/// previous turn holds the prefix in its provider cache.
async fn affinity_for(
    state: &AppState,
    affinity_key: Option<&str>,
    request: &NormalizedRequest,
) -> Option<Affinity> {
    let key = affinity_key?;
    let model_id = state.store.get(key).await.ok().flatten()?;
    if request.messages.len() < 2 {
        return None;
    }
    // Everything but the newest message is the prefix the provider cached last turn.
    let mut prefix = request.clone();
    prefix.messages.pop();
    let cached_prefix_tokens = prefix.estimated_input_tokens();
    // Providers do not cache prompts shorter than about a thousand tokens.
    (cached_prefix_tokens >= 1_024).then_some(Affinity {
        model_id,
        cached_prefix_tokens,
    })
}

/// Run one non-streaming request through routing v2 and compression v2.
#[allow(clippy::too_many_arguments)]
pub async fn execute(
    state: &AppState,
    auth: &AuthContext,
    request: NormalizedRequest,
    hint: RoutingHint,
    budget_headroom_mc: Option<i64>,
    choice: StrategyChoice,
    cache_control: crate::cache::v2::CacheControl,
) -> Result<PipelineOutcome> {
    execute_with_inspect(
        state,
        auth,
        request,
        hint,
        budget_headroom_mc,
        choice,
        cache_control,
        false,
    )
    .await
}

/// Dry-run inspection for routing v2: runs PII redaction, policy evaluation, routing,
/// compression, and post-compression PII redaction without calling any provider.
pub async fn inspect(
    state: &AppState,
    auth: &AuthContext,
    mut request: NormalizedRequest,
    hint: RoutingHint,
    choice: StrategyChoice,
) -> Result<serde_json::Value> {
    let requested_model = request.model.clone();
    clamp_max_tokens(&mut request, state.config.max_tokens_per_request);

    let (policy, redact_pii, mut redactions_count) =
        apply_pii_policy_counted(state, auth, &mut request, hint).await;

    let ctx = RouteContext::load(state, auth, policy).await;
    let pricing = state.pricing();
    let affinity_key = conversation_affinity_key(auth.org_id, &request);
    let affinity = affinity_for(state, affinity_key.as_deref(), &request).await;
    let planner = Planner {
        state,
        auth,
        ctx: &ctx,
        pricing: &pricing,
        headroom_mc: None,
        affinity,
    };
    let mut route = route_request(&planner, &request, hint)?;
    let fitted = fit(&planner, request, &mut route)?;
    let mut outbound = fitted.request.clone();
    if redact_pii {
        redactions_count += crate::engine::pii::redact_request_pii(&mut outbound);
    }
    let explanation = steps(
        &choice,
        &route,
        &fitted,
        &[],
        &route.plan.primary.model_id,
        None,
        &[],
    );
    let policy_ctx = PolicyContext {
        complexity: Some(Classifier::new().classify(&outbound).complexity),
        model_requested: requested_model.clone(),
        team: auth.team_name.clone(),
        user: auth.user_email.clone(),
        routing_mode: Some(hint.as_str().to_string()),
        requires_tools: outbound.requires_tools(),
        estimated_input_tokens: outbound.estimated_input_tokens(),
    };
    Ok(build_inspect_json(
        "dry_run",
        false,
        None,
        &requested_model,
        &route.plan.primary.model_id,
        &route.plan.primary.provider,
        &choice.header_value(),
        route.mode.as_str(),
        route.reason.as_str(),
        &explanation,
        policy_inspect_json(
            ctx.policy.as_ref(),
            redact_pii,
            redactions_count,
            &policy_ctx,
        ),
        json!({
            "action": fitted.action,
            "tokens_before": fitted.report.tokens_before,
            "tokens_after": fitted.report.tokens_after,
            "tokens_saved": fitted.report.tokens_before.saturating_sub(fitted.report.tokens_after),
        }),
        &outbound,
    ))
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_with_inspect(
    state: &AppState,
    auth: &AuthContext,
    mut request: NormalizedRequest,
    hint: RoutingHint,
    budget_headroom_mc: Option<i64>,
    choice: StrategyChoice,
    cache_control: crate::cache::v2::CacheControl,
    include_inspect: bool,
) -> Result<PipelineOutcome> {
    let mut clock = OverheadClock::start();
    let deadline = Deadline::new(&state.config);
    let request_id = Uuid::new_v4();
    let requested_model = request.model.clone();

    // ---- [4b] Token circuit breaker ------------------------------------------------
    let token_limit_enforced = clamp_max_tokens(&mut request, state.config.max_tokens_per_request);

    // ---- [3] Free-tier allowance -------------------------------------------------
    enforce_free_tier(state, auth).await?;

    // ---- Regret: feeds the v2 feedback book ---------------------------------------
    observe_regret(state, auth, &request).await;

    // ---- [5] PII redaction, before any cache tier sees the request (LQ-023) ----------
    let (policy, redact_pii, mut redactions_count) =
        apply_pii_policy_counted(state, auth, &mut request, hint).await;

    // ---- [6] Plan ------------------------------------------------------------------
    let ctx = RouteContext::load(state, auth, policy).await;
    let pricing = state.pricing();
    let affinity_key = conversation_affinity_key(auth.org_id, &request);
    let affinity = affinity_for(state, affinity_key.as_deref(), &request).await;
    let planner = Planner {
        state,
        auth,
        ctx: &ctx,
        pricing: &pricing,
        // The non-streaming paths are the ones that have the headroom, and this is where
        // legacy's budget-pressure steering lives: a near-cap organisation is steered to
        // cheaper capable models instead of hitting a wall of 402s
        // (`Planner::budget_tier_ceiling`). It is a tier ceiling, never
        // `Objective::max_cost_mc` — see `Planner::objective_for` for why. Streaming stays
        // at parity with legacy streaming, which has no headroom either (`plan_stream`).
        headroom_mc: budget_headroom_mc,
        affinity,
    };
    let mut route = route_request(&planner, &request, hint)?;

    // ---- [5a]/[5b] Cache v2: after planning, before compression ----------------------
    // After the plan, because admission compares a stored answer's model with the model
    // this request would be served by — the question the legacy cache could not ask
    // (A-009) — and before compression, so the key is over what the caller actually sent.
    let serving = cache_v2::Serving {
        task: route.plan.profile.task,
        model: &route.plan.primary.model_id,
        // An exact decision is served only by its own model (LQ-002), and so is any
        // request that named its model, so only that model's own answers may replay for
        // it ([`Route::serve_only_primary`], LQ-019).
        exact: route.serve_only_primary(),
    };
    let mut cache = cache_v2::decide(
        state,
        auth,
        &request,
        route.plan.profile.task,
        cache_control,
    )
    .await;
    if let Some(hit) = cache_v2::lookup(state, auth, &mut cache, serving).await {
        let mut outcome = crate::routes::openai_compat::cache_hit_outcome(
            state,
            request_id,
            requested_model.clone(),
            hit.response,
            hit.served_model,
            auth,
            ctx.plan_ceiling,
            hit.outcome,
            hit.explanation,
            &clock,
        );
        outcome.annotations.strategy = Some(choice.header_value());
        // A replay must report the plan's degradation too (track R review round 3). The
        // substitution is a property of the *request* — the caller named a model their
        // credentials cannot reach — not of where the answer came from, so a client that
        // gates on `x-aegis-degraded` must not see the same request as undegraded purely
        // because the answer was cached.
        outcome.annotations.degraded = route.plan.degraded || route.forced_substitution;
        outcome.annotations.decision = Some(json!({
            "strategy": choice.configured.as_label(),
            "arm": "v2",
            "bucket": choice.bucket,
            "cache": outcome.cache.as_str(),
            "planned": route.plan.primary.model_id,
        }));
        if include_inspect && state.config.debug_inspect_prompt {
            let policy_ctx = PolicyContext {
                complexity: Some(Classifier::new().classify(&request).complexity),
                model_requested: requested_model.clone(),
                team: auth.team_name.clone(),
                user: auth.user_email.clone(),
                routing_mode: Some(hint.as_str().to_string()),
                requires_tools: request.requires_tools(),
                estimated_input_tokens: request.estimated_input_tokens(),
            };
            outcome.annotations.inspect = Some(build_inspect_json(
                "live_cache_hit",
                false,
                Some(outcome.cache.as_str()),
                &requested_model,
                &outcome.served_model,
                &outcome.provider,
                &choice.header_value(),
                route.mode.as_str(),
                outcome.routing_reason.as_str(),
                &outcome.explanation,
                policy_inspect_json(
                    ctx.policy.as_ref(),
                    redact_pii,
                    redactions_count,
                    &policy_ctx,
                ),
                json!({
                    "action": "none",
                    "tokens_before": request.estimated_input_tokens(),
                    "tokens_after": request.estimated_input_tokens(),
                    "tokens_saved": 0,
                }),
                &request,
            ));
        }
        return Ok(outcome);
    }

    // ---- [6c] Compression v2 for the routed model's window --------------------------
    let cache_bust_report = crate::engine::cache_bust::scan(&request.system_text());
    for hit in &cache_bust_report.hits {
        state.metrics.record_cache_bust(hit.kind);
    }
    let fitted = fit(&planner, request, &mut route)?;
    state.metrics.record_compression_v2(fitted.action);
    let mut request = fitted.request.clone();
    // Compression rewrites tool output (terminal codes, JSON whitespace) and quotes old
    // turns into a state block; either can turn text the first redaction pass could not
    // match into text it can (hotfix final review).
    if redact_pii {
        redactions_count += crate::engine::pii::redact_request_pii(&mut request);
    }

    // ---- [7] Execute -----------------------------------------------------------------
    let mut executor = Executor {
        state,
        auth,
        ctx: &ctx,
        pricing: &pricing,
        request: &request,
        deadline,
        attempts: Vec::new(),
        bypass_breaker: breaker_bypassed(state, &ctx, &route.plan),
    };
    let retries = retries_for(&route);
    let candidates: Vec<(PlannedModel, &'static str)> =
        std::iter::once((route.plan.primary.clone(), "primary"))
            .chain(
                route
                    .plan
                    .fallbacks
                    .iter()
                    .cloned()
                    .map(|f| (f, "fallback")),
            )
            .collect();
    let mut answer: Option<Answer> = None;
    let mut last_error: Option<AegisError> = None;
    for (planned, role) in &candidates {
        match executor.call(planned, role, retries, &mut clock).await {
            Ok(found) => {
                answer = Some(found);
                break;
            }
            Err(error) => {
                if ends_the_chain(&route, role, &error) {
                    return Err(error);
                }
                last_error = Some(error);
            }
        }
    }
    let Some(mut answer) = answer else {
        return Err(last_error.unwrap_or_else(|| {
            AegisError::AllProvidersFailed(
                "no configured provider could serve this request".to_string(),
            )
        }));
    };

    // ---- [7b] Output checks and escalation ------------------------------------------
    let engine = &state.routing_v2;
    let task = route.plan.profile.task;
    let detectable = engine.registry.task_prior(task).detectable_failure_share;
    let org_scope = auth.org_id.to_string();
    let mut earlier: Vec<Answer> = Vec::new();
    let mut ladder: VecDeque<PlannedModel> = route.plan.escalation.iter().cloned().collect();
    let mut unresolved: Option<CheckFailure> = None;
    let mut escalation_notes: Vec<String> = Vec::new();
    loop {
        let failure = checks::assess(
            &request,
            &route.plan.profile,
            &view(&answer.response),
            false,
        );
        if let Some(failure) = failure {
            executor.attempts[answer.record].check = Some(failure.as_str());
        }
        if route.scored {
            engine.feedback.record_check(
                &org_scope,
                &answer.planned.model_id,
                task,
                answer.planned.p_accept,
                detectable,
                failure.is_some(),
            );
        }
        let Some(failure) = failure else {
            break;
        };
        // The next rung must be strictly better than the answer that failed.
        let next = loop {
            match ladder.pop_front() {
                Some(next)
                    if next.model_id != answer.planned.model_id
                        && next.p_accept > answer.planned.p_accept =>
                {
                    break Some(next)
                }
                Some(_) => continue,
                None => break None,
            }
        };
        let Some(next) = next else {
            unresolved = Some(failure);
            break;
        };
        let spent: i64 =
            earlier.iter().map(|a| a.cost.as_i64()).sum::<i64>() + answer.cost.as_i64();
        if budget_headroom_mc.is_some_and(|headroom| spent + next.expected_cost_mc > headroom) {
            escalation_notes.push(format!(
                "{}'s answer failed the {} check; escalating to {} would exceed the budget headroom",
                answer.planned.model_id,
                failure.as_str(),
                next.model_id
            ));
            unresolved = Some(failure);
            break;
        }
        state
            .metrics
            .record_routing_escalation(task.as_str(), failure.as_str());
        match executor
            .call(&next, "escalation", RETRIES_WITH_FALLBACKS, &mut clock)
            .await
        {
            Ok(better) => {
                escalation_notes.push(format!(
                    "{}'s answer failed the {} check; escalated to {}",
                    answer.planned.model_id,
                    failure.as_str(),
                    better.planned.model_id
                ));
                earlier.push(std::mem::replace(&mut answer, better));
            }
            Err(error) => {
                escalation_notes.push(format!(
                    "{}'s answer failed the {} check; escalation to {} failed ({}), so that answer is served",
                    answer.planned.model_id,
                    failure.as_str(),
                    next.model_id,
                    failure_class(&error)
                ));
                unresolved = Some(failure);
                break;
            }
        }
    }
    if route.scored && unresolved.is_none() {
        engine.feedback.record_served(
            &org_scope,
            &answer.planned.model_id,
            task,
            answer.planned.p_accept,
            detectable,
            false,
        );
    }
    let attempts = executor.attempts;

    // ---- [8]/[9] Metering: every attempt is billed ------------------------------------
    let served_model = answer.planned.model_id.clone();
    let tokens = earlier
        .iter()
        .fold(answer.tokens, |sum, a| add_usage(sum, a.tokens));
    let actual_cost = earlier.iter().fold(answer.cost, |sum, a| sum + a.cost);
    let input_cost = earlier
        .iter()
        .fold(answer.input_cost, |sum, a| sum + a.input_cost);
    let output_cost = earlier
        .iter()
        .fold(answer.output_cost, |sum, a| sum + a.output_cost);
    // The baseline is what one call to the requested model would have cost for the answer
    // served — including the prompt tokens compression removed, which the requested model
    // would have been sent (`baseline_tokens`, D-024). Audit A-020 used to leave them out,
    // so a request compacted from 161,705 tokens to 74,317 recorded a saving of zero; the
    // reasoning was that compression is estimated while routing is measured, but this
    // baseline is counterfactual either way — it prices the served model's tokens at the
    // requested model's rate, and that model never ran.
    let baseline_cost = baseline(
        &pricing,
        &requested_model,
        ctx.plan_ceiling,
        auth,
        &crate::routes::openai_compat::baseline_tokens(&answer.tokens, fitted.tokens_saved()),
    );
    // A substitution nobody chose claims no savings and carries no fee (LQ-004); the
    // same rule the legacy pipeline applies, through the same helper. A fallback that
    // answered for a model the caller named is one of those: see
    // [`Route::claims_no_savings`].
    let savings = crate::routes::openai_compat::savings_for(
        route.claims_no_savings(answer.role),
        baseline_cost,
        actual_cost,
        auth.savings_share_bp,
    );
    state.metrics.record_savings(savings.gross_savings.as_i64());
    if savings.is_overspend() {
        tracing::warn!(
            requested = %requested_model,
            served = %served_model,
            overspend = %savings.overspend_amount(),
            "routing decision cost more than the requested model"
        );
    }
    // The row the bill uses, as the executor and the legacy path do (`billing_row`: a
    // dated snapshot is priced as its base model). `get` returned None for
    // `anthropic/claude-haiku-4-5-20251001` and reported no cache or compression saving
    // at all for it (track R review round 1).
    let served_pricing = pricing.billing_row(&served_model);
    // Priced on `tokens`, the same total the bill uses, not on the served answer alone:
    // an escalated request's earlier attempts are billed (and their cached reads
    // discounted), so pricing the cache component on `answer.tokens` reported $0 of cache
    // discount for a discount the customer was charged for, and the residual moved
    // silently into `routing_savings_mc`. The legacy path prices on the full `tokens`
    // (`openai_compat`); this was a v2 divergence (track R review round 2).
    let cache_savings_raw = served_pricing
        .map(|m| m.cache_discount_of(&tokens))
        .unwrap_or(MicroCents::ZERO);
    let compression_estimate = served_pricing
        .map(|m| {
            let (input_rate, _) = m.rates_for(tokens.total_input());
            MicroCents::cost_for_tokens(input_rate, fitted.tokens_saved())
        })
        .unwrap_or(MicroCents::ZERO);
    // The compression component of the split, as the legacy path prices it
    // (`openai_compat::savings_for` callers). `compute` clamps it to `gross_savings`, so
    // it cannot inflate the savings-share fee, which comes from `SavingsBreakdown` and
    // never from compression (A-020). Passing ZERO here read $0 compression savings on
    // every v2 request (track R review round 1).
    let savings_components = SavingsComponents::compute(
        savings.gross_savings,
        compression_estimate,
        cache_savings_raw,
    );

    // ---- Cache store, affinity, regret ------------------------------------------------
    if let Some(ref key) = affinity_key {
        let should_pin = answer.tokens.cached_input_tokens > 0
            || answer.tokens.cache_write_tokens > 0
            || answer.tokens.total() >= 1024;
        if should_pin {
            let _ = state
                .store
                .set_ex(key, &served_model, Duration::from_secs(1800))
                .await;
        }
    }
    record_dispatch(
        state,
        auth,
        &request,
        &requested_model,
        &route,
        &answer.planned,
        actual_cost,
    )
    .await;

    // ---- Decision, explanation, metrics ----------------------------------------------
    let fallback_served = answer.role == "fallback";
    // A forced substitution is degraded on the wire too. `exact_plan` sets
    // `plan.degraded = false` unconditionally (a named or pinned model is the caller's own
    // choice), and the substitution branch builds its route from it, so a caller who named
    // model A and was served model B by an outage used to get an HTTP 200 that said
    // nothing — and `aegis_routing_degraded_total` under-counted every outage
    // substitution (track R review round 3, LQ-004).
    // `claims_no_savings`, not `forced_substitution`: a cross-provider alternate that
    // answered for a model the caller named is a substitution nobody chose, and the wire
    // says exactly what the bill says. The planner scores a redundancy fallback at
    // `p_accept = 0.0` and an exact plan's `bar` is 0.0 too, so the predicted-acceptance
    // test below did not catch it and such a request was a silent downgrade with an HTTP
    // 200 (CLAUDE.md rule 4, LQ-004; track R review round 5).
    let degraded = route.claims_no_savings(answer.role)
        || (!route.exact
            && (route.plan.degraded
                || (fallback_served && answer.planned.p_accept < route.plan.bar - 1e-9)));
    let escalated = !earlier.is_empty();
    // Stored only now, because admission refuses a fallback or degraded answer and both
    // are only known here. `request` is the fitted, re-redacted request, so the answer is
    // judged against what the provider was actually asked (A-011).
    cache_v2::store(
        state,
        auth,
        &cache,
        &request,
        &route.plan.profile,
        &answer.response,
        &served_model,
        fallback_served || degraded,
    )
    .await;
    let routing_reason = if fallback_served {
        RoutingReason::Fallback
    } else if route.reason == RoutingReason::Complexity
        && pricing
            .get(&requested_model)
            .is_some_and(|m| m.model_id == served_model)
    {
        RoutingReason::Passthrough
    } else {
        route.reason
    };
    state
        .metrics
        .record_routing(routing_reason.as_str(), &served_model);
    state
        .metrics
        .record_routing_v2_decision(task.as_str(), route.mode.as_str(), &served_model);
    if degraded {
        state.metrics.record_routing_degraded();
    }
    if fallback_served {
        state
            .metrics
            .record_fallback(&route.plan.primary.provider, &answer.provider);
    }

    let mut explanation = steps(
        &choice,
        &route,
        &fitted,
        &attempts,
        &answer.planned.model_id,
        unresolved,
        &escalation_notes,
    );
    if token_limit_enforced {
        explanation.push(format!(
            "max_tokens was capped at {} by Aegis's platform-wide token circuit breaker",
            state.config.max_tokens_per_request
        ));
    }
    let decision = decision_record(
        &choice,
        &route,
        &fitted,
        &attempts,
        &answer.planned,
        degraded,
        escalated,
        unresolved,
        compression_estimate.as_i64(),
    );
    tracing::info!(
        org_id = %auth.org_id,
        request_id = %request_id,
        strategy = %choice.header_value(),
        task = task.as_str(),
        mode = route.mode.as_str(),
        served = %served_model,
        degraded,
        escalated,
        compression = fitted.action,
        "routing v2 served a request"
    );

    let inspect_payload = if include_inspect && state.config.debug_inspect_prompt {
        let policy_ctx = PolicyContext {
            complexity: Some(Classifier::new().classify(&request).complexity),
            model_requested: requested_model.clone(),
            team: auth.team_name.clone(),
            user: auth.user_email.clone(),
            routing_mode: Some(hint.as_str().to_string()),
            requires_tools: request.requires_tools(),
            estimated_input_tokens: request.estimated_input_tokens(),
        };
        Some(build_inspect_json(
            "live",
            true,
            Some(cache.miss_outcome().as_str()),
            &requested_model,
            &served_model,
            &answer.provider,
            &choice.header_value(),
            route.mode.as_str(),
            routing_reason.as_str(),
            &explanation,
            policy_inspect_json(
                ctx.policy.as_ref(),
                redact_pii,
                redactions_count,
                &policy_ctx,
            ),
            json!({
                "action": fitted.action,
                "tokens_before": fitted.report.tokens_before,
                "tokens_after": fitted.report.tokens_after,
                "tokens_saved": fitted.tokens_saved(),
            }),
            &request,
        ))
    } else {
        None
    };

    Ok(PipelineOutcome {
        request_id,
        cache_bust_hits: cache_bust_report.count(),
        savings_components,
        response: answer.response,
        served_model,
        requested_model,
        provider: answer.provider,
        savings,
        input_cost_mc: input_cost.as_i64(),
        output_cost_mc: output_cost.as_i64(),
        cache: cache.miss_outcome(),
        routing_reason,
        complexity_score: Some(route.plan.profile.difficulty as f32),
        tokens,
        gateway_overhead_ms: clock.overhead_ms(),
        total_latency_ms: clock.total_ms(),
        tokens_saved_by_compression: fitted.tokens_saved(),
        techniques_fired: techniques_fired(&fitted),
        explanation,
        annotations: RoutingAnnotations {
            strategy: Some(choice.header_value()),
            decision: Some(decision),
            escalated,
            degraded,
            compression_estimate_mc: compression_estimate.as_i64(),
            inspect: inspect_payload,
        },
    })
}

/// The free-tier monthly allowance (A-051: on every inference path, streaming included).
pub async fn enforce_free_tier(state: &AppState, auth: &AuthContext) -> Result<()> {
    if budget::check_free_tier_allowance(state.store.as_ref(), auth, &state.config).await? {
        return Ok(());
    }
    Err(AegisError::BudgetExceeded {
        spend_micro_cents: crate::metering::usage::current_spend(state.store.as_ref(), auth.org_id)
            .await
            .as_i64(),
        limit_micro_cents: 0,
        also_exceeded: Vec::new(),
    })
}

fn add_usage(a: TokenUsage, b: TokenUsage) -> TokenUsage {
    TokenUsage {
        input_tokens: a.input_tokens + b.input_tokens,
        output_tokens: a.output_tokens + b.output_tokens,
        cached_input_tokens: a.cached_input_tokens + b.cached_input_tokens,
        cache_write_tokens: a.cache_write_tokens + b.cache_write_tokens,
        estimated: a.estimated || b.estimated,
    }
}

/// What the requested model would have cost for `tokens`: the savings baseline, as legacy
/// computes it (the anchor model for a virtual name, within the plan ceiling and the key's
/// allow-list).
pub fn baseline(
    pricing: &PricingTable,
    requested_model: &str,
    plan_ceiling: Option<ModelTier>,
    auth: &AuthContext,
    tokens: &TokenUsage,
) -> MicroCents {
    pricing
        .anchor_model_for_scoped(
            requested_model,
            plan_ceiling,
            auth.allowed_models.as_deref(),
        )
        .and_then(|m| pricing.cost_of(&m.model_id, tokens))
        .or_else(|| pricing.cost_of(requested_model, tokens))
        .unwrap_or_else(|| {
            tracing::warn!(
                requested = %requested_model,
                "requested model not found in pricing table; baseline set to zero"
            );
            MicroCents::ZERO
        })
}

/// Remember a routed answer for regret detection, with what v2 planned for it.
pub async fn record_dispatch(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    requested_model: &str,
    route: &Route,
    served: &PlannedModel,
    cost: MicroCents,
) {
    let Some(user_msg) = request.last_user_message() else {
        return;
    };
    let v2 = route.scored.then(|| RegretV2 {
        task: route.plan.profile.task.as_str().to_string(),
        p_accept: served.p_accept,
    });
    state
        .regret_detector
        .record_downgrade_distributed_with(
            Some(state.store.as_ref()),
            &RegretSubject::of(auth.org_id, auth.user_id, auth.api_key_id),
            auth.zero_retention,
            &user_msg,
            requested_model,
            &served.model_id,
            Complexity::from_score(route.plan.profile.difficulty as f32),
            cost,
            v2,
        )
        .await;
}

/// `usage_records.techniques_fired` for compression v2: what it did, or `None` when it
/// changed nothing (the column's own convention).
pub fn techniques_fired(fitted: &Fitted) -> Option<serde_json::Value> {
    match fitted.action {
        "lossless" | "compacted" => Some(json!({
            "compression_v2": fitted.action,
            "lossless_rewrites": fitted.report.lossless_rewrites,
            "turns_compacted": fitted.report.turns_compacted,
            "state_lines": fitted.report.state_lines,
        })),
        _ => None,
    }
}

/// The human-readable decision steps: `x-aegis-routing-explanation` (compact) and the
/// usage record's trace. They name only models that were actually candidates, and a
/// fallback names the model that failed and why.
pub fn steps(
    choice: &StrategyChoice,
    route: &Route,
    fitted: &Fitted,
    attempts: &[AttemptRecord],
    served: &str,
    unresolved: Option<CheckFailure>,
    escalation_notes: &[String],
) -> Vec<String> {
    let plan = &route.plan;
    let profile = &plan.profile;
    let mut out = vec![format!(
        "routing v2 ({}), {} objective: task {}, difficulty {:.2} ± {:.2}{}",
        choice.header_value(),
        route.mode.as_str(),
        profile.task.as_str(),
        profile.difficulty,
        profile.difficulty_sd,
        profile
            .critical
            .as_ref()
            .map(|c| format!(", {}", c.describe()))
            .unwrap_or_default()
    )];
    out.extend(route.notes.iter().cloned());
    if route.exact {
        out.push(format!(
            "exact: only {} may answer; no fallback, no escalation",
            plan.primary.model_id
        ));
    } else {
        out.push(format!(
            "{} {} (predicted acceptance {:.3} ≥ bar {:.3} vs {} {:.3}; est. {} micro-cents) from {} capable candidates",
            if plan.cascade { "first try" } else { "chose" },
            plan.primary.model_id,
            plan.primary.p_accept,
            plan.bar,
            plan.reference,
            plan.reference_p,
            plan.primary.expected_cost_mc,
            plan.candidates_considered
        ));
        if plan.cascade {
            if let Some(next) = plan.escalation.first() {
                out.push(format!(
                    "cascade: escalates to {} when an output check fails",
                    next.model_id
                ));
            }
        }
        if plan.degraded {
            out.push(format!(
                "degraded: no reachable model meets the bar for {}; best available planned",
                plan.reference
            ));
        }
    }
    out.push(fitted.explanation(&plan.primary.model_id));
    // A fallback names the model that failed and why.
    for pair in attempts.windows(2) {
        let (failed, next) = (&pair[0], &pair[1]);
        if failed.result != "ok" && next.role != "escalation" {
            out.push(format!(
                "{} {}; fell back to {}",
                failed.model,
                attempt_failure_text(failed),
                next.model
            ));
        }
    }
    if let Some(last) = attempts.last() {
        if last.result != "ok" && attempts.iter().all(|a| a.result != "ok") {
            out.push(format!("{} {}", last.model, attempt_failure_text(last)));
        }
    }
    out.extend(escalation_notes.iter().cloned());
    if let Some(failure) = unresolved {
        if escalation_notes.is_empty() {
            out.push(format!(
                "{served}'s answer failed the {} check and no stronger model was planned",
                failure.as_str()
            ));
        }
    }
    out
}

fn attempt_failure_text(attempt: &AttemptRecord) -> String {
    match (attempt.result, attempt.status) {
        ("circuit_open", _) => {
            "was skipped (its circuit is open after provider errors)".to_string()
        }
        ("no_credential", _) => "has no credential configured for its provider".to_string(),
        ("no_adapter", _) => "has no provider adapter".to_string(),
        ("deadline", _) => "was not tried (request deadline)".to_string(),
        ("timeout", _) => "timed out".to_string(),
        ("rate_limited", _) => "was rate limited (429)".to_string(),
        ("empty_stream", _) => "opened a stream that closed without data".to_string(),
        ("refusal", _) => "refused before its first token".to_string(),
        (class, Some(status)) => format!("failed ({} {status})", class.replace('_', " ")),
        (class, None) => format!("failed ({})", class.replace('_', " ")),
    }
}

/// The structured decision record persisted with the usage record.
#[allow(clippy::too_many_arguments)]
pub fn decision_record(
    choice: &StrategyChoice,
    route: &Route,
    fitted: &Fitted,
    attempts: &[AttemptRecord],
    served: &PlannedModel,
    degraded: bool,
    escalated: bool,
    unresolved: Option<CheckFailure>,
    compression_estimate_mc: i64,
) -> serde_json::Value {
    let plan = &route.plan;
    let profile = &plan.profile;
    json!({
        "strategy": choice.configured.as_label(),
        "arm": "v2",
        "bucket": choice.bucket,
        "mode": route.mode.as_str(),
        "task": profile.task.as_str(),
        "difficulty": profile.difficulty,
        "difficulty_sd": profile.difficulty_sd,
        "critical": profile.critical.as_ref().map(|c| c.describe()),
        "hard_shape": profile.hard_shape.map(|s| s.as_str()),
        "exact": route.exact,
        "reason": route.reason.as_str(),
        "bar": plan.bar,
        "reference": plan.reference,
        "reference_p": plan.reference_p,
        "primary": plan.primary,
        "fallbacks": plan.fallbacks,
        "escalation": plan.escalation,
        "cascade": plan.cascade,
        "candidates": plan.candidates_considered,
        "plan_explanation": plan.explanation,
        "served": {"model": served.model_id, "provider": served.provider, "p_accept": served.p_accept},
        "scored": route.scored,
        "attempts": attempts,
        "escalated": escalated,
        "unresolved_check": unresolved.map(|c| c.as_str()),
        "degraded": degraded,
        "compression": {
            "action": fitted.action,
            "window": fitted.window,
            "tokens_before": fitted.report.tokens_before,
            "tokens_after": fitted.report.tokens_after,
            "lossless_rewrites": fitted.report.lossless_rewrites,
            "turns_compacted": fitted.report.turns_compacted,
            "state_lines": fitted.report.state_lines,
            "estimated_savings_mc": compression_estimate_mc,
        },
    })
}

// ---------------------------------------------------------------------------
// Shadow mode
// ---------------------------------------------------------------------------

/// What v2 would have done for a request legacy served.
pub struct ShadowPlan {
    pub primary: String,
    pub p_accept: f64,
    pub expected_cost_mc: i64,
    pub task: &'static str,
    pub mode: &'static str,
    pub exact: bool,
    pub agreed: bool,
}

impl ShadowPlan {
    pub fn explanation(&self) -> String {
        format!(
            "shadow_v2: would serve {} (predicted acceptance {:.3}, est. {} micro-cents; task {}, {} objective){}",
            self.primary,
            self.p_accept,
            self.expected_cost_mc,
            self.task,
            self.mode,
            if self.agreed { "; agrees with legacy" } else { "; differs from legacy" }
        )
    }

    pub fn record(&self, choice: &StrategyChoice) -> serde_json::Value {
        json!({
            "strategy": choice.configured.as_label(),
            "arm": "legacy",
            "shadow_v2": {
                "primary": self.primary,
                "p_accept": self.p_accept,
                "expected_cost_mc": self.expected_cost_mc,
                "task": self.task,
                "mode": self.mode,
                "exact": self.exact,
                "agreed": self.agreed,
            }
        })
    }
}

/// Plan `request` with v2 without calling anything, and record whether it agrees with the
/// model legacy chose. Never fails the request: a shadow plan that cannot be made is logged
/// and skipped.
pub async fn shadow_plan(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    hint: RoutingHint,
    budget_headroom_mc: Option<i64>,
    policy: Option<RoutingPolicy>,
    legacy_served: &str,
) -> Option<ShadowPlan> {
    let ctx = RouteContext::load(state, auth, policy).await;
    let pricing = state.pricing();
    let planner = Planner {
        state,
        auth,
        ctx: &ctx,
        pricing: &pricing,
        headroom_mc: budget_headroom_mc,
        affinity: None,
    };
    let route = match route_request(&planner, request, hint) {
        Ok(route) => route,
        Err(error) => {
            tracing::info!(org_id = %auth.org_id, error = %error, "shadow_v2: no plan");
            return None;
        }
    };
    let agreed = route.plan.primary.model_id == legacy_served;
    state.metrics.record_routing_shadow_agreement(agreed);
    let shadow = ShadowPlan {
        primary: route.plan.primary.model_id.clone(),
        p_accept: route.plan.primary.p_accept,
        expected_cost_mc: route.plan.primary.expected_cost_mc,
        task: route.plan.profile.task.as_str(),
        mode: route.mode.as_str(),
        exact: route.exact,
        agreed,
    };
    tracing::info!(
        org_id = %auth.org_id,
        legacy = %legacy_served,
        shadow_v2 = %shadow.primary,
        p_accept = shadow.p_accept,
        expected_cost_mc = shadow.expected_cost_mc,
        agreed,
        "shadow_v2 plan"
    );
    Some(shadow)
}

// ---------------------------------------------------------------------------
// Streaming
// ---------------------------------------------------------------------------

/// Share of detectable failures a stream can still catch: only what is visible before the
/// first byte is forwarded (the planner's `STREAMING_DETECTABLE_SCALE`).
const STREAMING_DETECTABLE_SCALE: f64 = 0.4;

/// What a stream's end tells routing v2: the call's outcome for the health book, and the
/// answer's checks for the feedback book.
pub struct StreamObservation {
    pub org_id: Uuid,
    /// The provider and credential scope actually called.
    pub provider: String,
    pub scope: String,
    pub model: String,
    pub profile: routing::TaskProfile,
    pub p_accept: f64,
    /// The task's detectable-failure share, scaled to what a stream can catch.
    pub detectable: f64,
    pub scored: bool,
}

impl StreamObservation {
    /// Record the stream's end. A mid-stream failure is a provider-side error on that
    /// credential; a completed answer is checked (pre-first-byte checks, the ones a stream
    /// can act on) and observed as served.
    pub fn finish(
        &self,
        state: &AppState,
        request: &NormalizedRequest,
        assembled: &NormalizedResponse,
        failed: bool,
    ) {
        let engine = &state.routing_v2;
        let outcome = if failed {
            CallOutcome::ProviderError
        } else {
            CallOutcome::Success
        };
        engine
            .health
            .record(&self.provider, &self.scope, outcome, Instant::now());
        if failed || !self.scored {
            return;
        }
        let failure = checks::assess(request, &self.profile, &view(assembled), true);
        let org = self.org_id.to_string();
        let task = self.profile.task;
        engine.feedback.record_check(
            &org,
            &self.model,
            task,
            self.p_accept,
            self.detectable,
            failure.is_some(),
        );
        if failure.is_none() {
            engine.feedback.record_served(
                &org,
                &self.model,
                task,
                self.p_accept,
                self.detectable,
                false,
            );
        }
    }
}

/// A streaming request routed by v2, before its cache lookup and before it is fitted and
/// opened.
pub struct PlannedStream {
    pub request_id: Uuid,
    pub started: Instant,
    pub requested_model: String,
    /// Redacted (LQ-023), not yet compressed: what the cache lookup sees.
    pub request: NormalizedRequest,
    pub route: Route,
    pub ctx: RouteContext,
    pub pricing: Arc<PricingTable>,
    pub redact_pii: bool,
    pub affinity_key: Option<String>,
    pub affinity: Option<Affinity>,
    pub deadline: Deadline,
}

/// Regret, PII redaction, routing context and the plan for a streaming request — the same
/// steps, in the same order, as the non-streaming path up to its cache lookup.
pub async fn plan_stream(
    state: &AppState,
    auth: &AuthContext,
    mut request: NormalizedRequest,
    hint: RoutingHint,
) -> Result<PlannedStream> {
    let started = Instant::now();
    let deadline = Deadline::new(&state.config);
    let request_id = Uuid::new_v4();
    let requested_model = request.model.clone();
    observe_regret(state, auth, &request).await;
    let (policy, redact_pii) = apply_pii_policy(state, auth, &mut request, hint).await;
    let ctx = RouteContext::load(state, auth, policy).await;
    let pricing = state.pricing();
    let affinity_key = conversation_affinity_key(auth.org_id, &request);
    let affinity = affinity_for(state, affinity_key.as_deref(), &request).await;
    let route = {
        let planner = Planner {
            state,
            auth,
            ctx: &ctx,
            pricing: &pricing,
            // Deliberately unset on both streaming paths, which keeps them at parity
            // with legacy streaming: `legacy_stream_messages` has no headroom to steer
            // with either, so the two strategies answer a streaming request the same way.
            // The non-streaming paths do steer, as a tier ceiling (`execute`,
            // `Planner::budget_tier_ceiling`).
            headroom_mc: None,
            affinity: affinity.clone(),
        };
        route_request(&planner, &request, hint)?
    };
    Ok(PlannedStream {
        request_id,
        started,
        requested_model,
        request,
        route,
        ctx,
        pricing,
        redact_pii,
        affinity_key,
        affinity,
        deadline,
    })
}

/// An upstream stream v2 opened, and everything its metering and headers need.
pub struct OpenedStream {
    pub(crate) attempt: crate::routes::openai_compat::StreamAttempt,
    /// The request as sent upstream (fitted, redacted again).
    pub request: NormalizedRequest,
    pub route: Route,
    pub fitted: Fitted,
    pub served: PlannedModel,
    pub observation: StreamObservation,
    pub explanation: Vec<String>,
    pub annotations: RoutingAnnotations,
    pub routing_reason: RoutingReason,
    pub regret_v2: Option<RegretV2>,
    /// Which candidate answered: `"primary"`, `"fallback"` or `"escalation"`. Carried so
    /// the metering setup can tell a fallback-served answer from a planned one
    /// ([`Route::claims_no_savings`]).
    pub(crate) served_role: &'static str,
}

impl OpenedStream {
    /// The shared streaming body's setup.
    pub(crate) fn into_setup(
        self,
        request_id: Uuid,
        started: Instant,
        requested_model: String,
        store: crate::routes::openai_compat::StreamStoreTarget,
        reservation: budget::Reservation,
        plan_ceiling: Option<ModelTier>,
    ) -> (
        crate::routes::openai_compat::StreamSetup,
        crate::providers::ChunkStream,
    ) {
        use crate::routes::openai_compat::{CompressionHeaders, StreamFinish, StreamSetup};
        let OpenedStream {
            attempt,
            request,
            route,
            fitted,
            served: _,
            observation,
            explanation,
            annotations,
            routing_reason,
            regret_v2,
            served_role,
        } = self;
        let saved = fitted.tokens_saved();
        let setup = StreamSetup {
            request_id,
            started,
            overhead_ms: (started.elapsed().as_secs_f64() * 1_000.0 - attempt.ttft_ms).max(0.0),
            requested_model,
            served_model: attempt.model_id.clone(),
            provider_id: attempt.provider_id.clone(),
            ttft_ms: attempt.ttft_ms,
            store,
            complexity: Some(route.plan.profile.difficulty as f32),
            complexity_band: Complexity::from_score(route.plan.profile.difficulty as f32),
            routing_reason,
            routing_header: routing_reason.as_str(),
            explanation,
            tokens_saved_by_compression: saved,
            techniques_fired: techniques_fired(&fitted),
            compression_headers: (saved > 0).then(|| CompressionHeaders {
                before: fitted.report.tokens_before,
                after: fitted.report.tokens_after,
                saved,
                ratio_percent: if fitted.report.tokens_before > 0 {
                    saved as f64 / fitted.report.tokens_before as f64 * 100.0
                } else {
                    0.0
                },
            }),
            baseline_ceiling: plan_ceiling,
            reservation,
            finish: StreamFinish::V2(Box::new(observation)),
            annotations,
            regret_v2,
            // An exact decision is served only by its model and a planned one is a
            // routing decision, billed as one; only a substitution the caller did not
            // choose (an outage, a credential gap: LQ-004) is billed without a fee — and
            // a fallback that answered for a named model is one of those
            // ([`Route::claims_no_savings`], track R review round 5).
            forced_substitution: route.claims_no_savings(served_role),
            abandoned: attempt.abandoned,
            request,
        };
        (setup, attempt.upstream)
    }
}

/// Fit the planned request to its routed model (compression v2), redact again, and open the
/// stream: the plan's candidates in order — primary, then fallbacks on provider-side errors
/// — with escalation only for failures visible before the first byte (a stream that closes
/// empty, a refusal opening). Every open counts against one request-wide bound (A-015,
/// ST8).
pub async fn open_planned(
    state: &AppState,
    auth: &AuthContext,
    planned: PlannedStream,
    choice: StrategyChoice,
) -> Result<OpenedStream> {
    let PlannedStream {
        request,
        mut route,
        ctx,
        pricing,
        redact_pii,
        affinity,
        deadline,
        ..
    } = planned;
    let planner = Planner {
        state,
        auth,
        ctx: &ctx,
        pricing: &pricing,
        // As in `plan_stream`: see the note there.
        headroom_mc: None,
        affinity,
    };
    let fitted = fit(&planner, request, &mut route)?;
    state.metrics.record_compression_v2(fitted.action);
    let mut request = fitted.request.clone();
    if redact_pii {
        crate::engine::pii::redact_request_pii(&mut request);
    }

    let opened = open_stream(state, auth, &ctx, &request, &route, deadline).await?;
    let StreamOpen {
        attempt,
        served,
        role,
        scope,
        attempts,
    } = opened;
    let engine = &state.routing_v2;
    let task = route.plan.profile.task;
    let detectable =
        engine.registry.task_prior(task).detectable_failure_share * STREAMING_DETECTABLE_SCALE;
    let escalated = role == "escalation";
    let fallback_served = role == "fallback";
    // As on the non-streaming path: a substitution nobody chose — including an alternate
    // that answered for a named model — is degraded on the wire ([`Route::claims_no_savings`]).
    let degraded = route.claims_no_savings(role)
        || (!route.exact
            && (route.plan.degraded
                || (fallback_served && served.p_accept < route.plan.bar - 1e-9)));
    let routing_reason = if fallback_served {
        RoutingReason::Fallback
    } else if route.reason == RoutingReason::Complexity
        && pricing
            .get(&request.model)
            .is_some_and(|m| m.model_id == attempt.model_id)
    {
        RoutingReason::Passthrough
    } else {
        route.reason
    };
    state
        .metrics
        .record_routing(routing_reason.as_str(), &attempt.model_id);
    state
        .metrics
        .record_routing_v2_decision(task.as_str(), route.mode.as_str(), &attempt.model_id);
    if degraded {
        state.metrics.record_routing_degraded();
    }
    if fallback_served {
        state
            .metrics
            .record_fallback(&route.plan.primary.provider, &attempt.provider_id);
    }
    state
        .metrics
        .record_ttft_ms(&attempt.provider_id, &attempt.model_id, attempt.ttft_ms);

    let explanation = steps(
        &choice,
        &route,
        &fitted,
        &attempts,
        &served.model_id,
        None,
        &[],
    );
    // What the compaction saved at the served model's input rate, priced exactly as the
    // non-streaming path does (`execute`). It was hardcoded to 0, so a compacted stream
    // reported no estimate at all and streamed traffic was invisible in the compression
    // evidence (track R review round 1). Since D-024 this also reaches the fee, because the
    // baseline is priced on the tokens the requested model would have been sent.
    let compression_estimate = pricing
        .billing_row(&served.model_id)
        .map(|m| {
            let (input_rate, _) = m.rates_for(request.estimated_input_tokens());
            MicroCents::cost_for_tokens(input_rate, fitted.tokens_saved())
        })
        .unwrap_or(MicroCents::ZERO);
    let decision = decision_record(
        &choice,
        &route,
        &fitted,
        &attempts,
        &served,
        degraded,
        escalated,
        None,
        compression_estimate.as_i64(),
    );
    let observation = StreamObservation {
        org_id: auth.org_id,
        provider: attempt.provider_id.clone(),
        scope,
        model: served.model_id.clone(),
        profile: route.plan.profile.clone(),
        p_accept: served.p_accept,
        detectable,
        scored: route.scored,
    };
    let regret_v2 = route.scored.then(|| RegretV2 {
        task: task.as_str().to_string(),
        p_accept: served.p_accept,
    });
    Ok(OpenedStream {
        attempt,
        request,
        route,
        fitted,
        served,
        observation,
        explanation,
        annotations: RoutingAnnotations {
            strategy: Some(choice.header_value()),
            decision: Some(decision),
            escalated,
            degraded,
            compression_estimate_mc: compression_estimate.as_i64(),
            inspect: None,
        },
        routing_reason,
        regret_v2,
        served_role: role,
    })
}

struct StreamOpen {
    attempt: crate::routes::openai_compat::StreamAttempt,
    served: PlannedModel,
    role: &'static str,
    scope: String,
    attempts: Vec<AttemptRecord>,
}

/// Move the next strictly better escalation rung to the front of the candidate queue.
fn escalate(
    queue: &mut VecDeque<(PlannedModel, &'static str)>,
    ladder: &mut VecDeque<PlannedModel>,
    failed: &PlannedModel,
) -> bool {
    while let Some(next) = ladder.pop_front() {
        if next.model_id != failed.model_id && next.p_accept > failed.p_accept {
            queue.push_front((next, "escalation"));
            return true;
        }
    }
    false
}

async fn open_stream(
    state: &AppState,
    auth: &AuthContext,
    ctx: &RouteContext,
    request: &NormalizedRequest,
    route: &Route,
    deadline: Deadline,
) -> Result<StreamOpen> {
    use crate::routes::openai_compat::{looks_like_refusal, stream_timeouts_for, StreamAttempt};
    use futures::StreamExt;

    let engine = &state.routing_v2;
    let bypass_breaker = breaker_bypassed(state, ctx, &route.plan);
    // A last-resort open gets no retries: the provider is already failing (track R review
    // round 1, the same rule as `Executor::call`).
    let retries_allowed = if bypass_breaker {
        0
    } else {
        retries_for(route)
    };
    let mut queue: VecDeque<(PlannedModel, &'static str)> =
        std::iter::once((route.plan.primary.clone(), "primary"))
            .chain(
                route
                    .plan
                    .fallbacks
                    .iter()
                    .cloned()
                    .map(|f| (f, "fallback")),
            )
            .collect();
    let mut ladder: VecDeque<PlannedModel> = route.plan.escalation.iter().cloned().collect();
    // Every open is a billable upstream call, so one request-wide bound covers them all,
    // retries and escalations included (A-015).
    let max_opens = (queue.len() + ladder.len()) * (1 + retries_allowed as usize);
    let mut opens = 0usize;
    let mut attempts: Vec<AttemptRecord> = Vec::new();
    let mut last_error: Option<AegisError> = None;
    let task = route.plan.profile.task;
    let detectable =
        engine.registry.task_prior(task).detectable_failure_share * STREAMING_DETECTABLE_SCALE;
    let org_scope = auth.org_id.to_string();
    // A candidate that opened and declined was billed by its provider; it is priced and
    // folded into the served request's usage event (release 2a, `AbandonedAttempts`).
    let mut abandoned = AbandonedAttempts::default();
    let estimated_input = request.estimated_input_tokens();

    while let Some((planned, role)) = queue.pop_front() {
        let (provider, credential) = match credential_for(state, auth, &planned.model_id).await {
            Ok(found) => found,
            Err((result, error)) => {
                attempts.push(AttemptRecord::skipped(
                    &planned,
                    &planned.provider,
                    role,
                    result,
                ));
                last_error = Some(error);
                continue;
            }
        };
        let scope = ctx.health_scope().to_string();
        // As in `Executor::call`: a bypass softens an open circuit to one probe, held by
        // the same lease, rather than skipping the health book (track R review round 1).
        if engine.health.admit(provider.id(), &scope, Instant::now()) == Admission::Rejected
            && !(bypass_breaker
                && engine
                    .health
                    .claim_last_resort_probe(provider.id(), &scope, Instant::now()))
        {
            attempts.push(AttemptRecord::skipped(
                &planned,
                provider.id(),
                role,
                "circuit_open",
            ));
            last_error = Some(AegisError::AllProvidersFailed(format!(
                "{} is cooling down after provider errors",
                provider.id()
            )));
            continue;
        }
        let base = stream_timeouts_for(&state.config, &planned.model_id);
        let idempotency_key = format!("aegis-{}", Uuid::new_v4());
        let opened_at = Instant::now();
        let mut retries = 0u32;
        loop {
            if opens >= max_opens {
                tracing::warn!(opens, "upstream open budget for this request exhausted");
                return Err(last_error.unwrap_or_else(|| {
                    AegisError::AllProvidersFailed(
                        "no configured provider could serve this request".to_string(),
                    )
                }));
            }
            let Some(response_timeout) = deadline.budget_for(base.response) else {
                attempts.push(AttemptRecord::skipped(
                    &planned,
                    provider.id(),
                    role,
                    "deadline",
                ));
                break;
            };
            opens += 1;
            let timeouts = crate::providers::StreamTimeouts {
                response: response_timeout,
                ..base
            };
            let dispatched = tokio::time::Instant::now();
            match provider
                .chat_stream(
                    &state.http,
                    request,
                    &planned.model_id,
                    &credential,
                    timeouts,
                    Some(&idempotency_key),
                )
                .await
            {
                Ok(mut upstream) => {
                    let ttft_ms = opened_at.elapsed().as_secs_f64() * 1_000.0;
                    let record =
                        |result: &'static str, check: Option<&'static str>| AttemptRecord {
                            model: planned.model_id.clone(),
                            provider: provider.id().to_string(),
                            role,
                            result,
                            status: None,
                            check,
                            retries,
                            input_tokens: 0,
                            output_tokens: 0,
                            cost_mc: 0,
                        };
                    // The last candidate's reply, whatever it is, is the answer; while a
                    // later one exists, the first chunk is screened before anything reaches
                    // the client.
                    let later = !queue.is_empty()
                        || ladder.iter().any(|m| {
                            m.model_id != planned.model_id && m.p_accept > planned.p_accept
                        });
                    let stream: crate::providers::ChunkStream = if later {
                        let first = tokio::time::timeout(
                            timeouts.response.saturating_sub(dispatched.elapsed()),
                            upstream.next(),
                        )
                        .await
                        .unwrap_or_else(|_| {
                            Some(Err(AegisError::ProviderTimeout(
                                timeouts.response.as_secs(),
                            )))
                        });
                        match first {
                            Some(Ok(chunk)) => {
                                let text = chunk.delta.trim();
                                let refused = !text.is_empty()
                                    && (looks_like_refusal(text)
                                        || checks::assess(
                                            request,
                                            &route.plan.profile,
                                            &ResponseView {
                                                content: text,
                                                finish_reason: None,
                                                tool_calls: None,
                                            },
                                            true,
                                        ) == Some(CheckFailure::Refusal));
                                if refused {
                                    abandoned.record(
                                        &state.pricing(),
                                        &planned.model_id,
                                        estimated_input,
                                        &chunk,
                                    );
                                    // The provider answered; the answer was not wanted.
                                    engine.health.record(
                                        provider.id(),
                                        &scope,
                                        CallOutcome::Success,
                                        Instant::now(),
                                    );
                                    attempts.push(record("refusal", Some("refusal")));
                                    if route.scored {
                                        engine.feedback.record_check(
                                            &org_scope,
                                            &planned.model_id,
                                            task,
                                            planned.p_accept,
                                            detectable,
                                            true,
                                        );
                                    }
                                    if escalate(&mut queue, &mut ladder, &planned) {
                                        state
                                            .metrics
                                            .record_routing_escalation(task.as_str(), "refusal");
                                    }
                                    last_error = Some(AegisError::AllProvidersFailed(format!(
                                        "{} declined the request and no later candidate could serve it",
                                        planned.model_id
                                    )));
                                    break;
                                }
                                Box::pin(
                                    futures::stream::once(async move { Ok(chunk) }).chain(upstream),
                                )
                            }
                            Some(Err(error)) => {
                                engine.health.record(
                                    provider.id(),
                                    &scope,
                                    call_outcome(&error),
                                    Instant::now(),
                                );
                                state
                                    .metrics
                                    .record_provider_error(provider.id(), error.error_type());
                                attempts.push(record(result_class(&error), None));
                                last_error = Some(error);
                                break;
                            }
                            None => {
                                // A 200 that carries nothing is a broken response: the
                                // breaker hears about it, and it is the "empty" check
                                // failing before the first byte, so it escalates.
                                engine.health.record(
                                    provider.id(),
                                    &scope,
                                    CallOutcome::ProviderError,
                                    Instant::now(),
                                );
                                attempts.push(record("empty_stream", Some("empty")));
                                if route.scored {
                                    engine.feedback.record_check(
                                        &org_scope,
                                        &planned.model_id,
                                        task,
                                        planned.p_accept,
                                        detectable,
                                        true,
                                    );
                                }
                                if escalate(&mut queue, &mut ladder, &planned) {
                                    state
                                        .metrics
                                        .record_routing_escalation(task.as_str(), "empty");
                                }
                                last_error = Some(AegisError::Provider {
                                    provider: provider.id().to_string(),
                                    status: 502,
                                    message: "upstream closed the stream without sending any data"
                                        .to_string(),
                                });
                                break;
                            }
                        }
                    } else {
                        upstream
                    };
                    attempts.push(record("ok", None));
                    learn_availability(
                        state,
                        &ctx.reach,
                        &planned.model_id,
                        provider.id(),
                        &credential,
                        Ok(()),
                    )
                    .await;
                    let first_failure = attempts
                        .iter()
                        .find(|a| a.result != "ok")
                        .map(|a| (a.model.clone(), attempt_failure_text(a)));
                    return Ok(StreamOpen {
                        attempt: StreamAttempt {
                            upstream: stream,
                            model_id: planned.model_id.clone(),
                            provider_id: provider.id().to_string(),
                            used_fallback: role == "fallback",
                            ttft_ms,
                            first_failure,
                            abandoned,
                        },
                        served: planned.clone(),
                        role,
                        scope,
                        attempts,
                    });
                }
                Err(error) => {
                    engine.health.record(
                        provider.id(),
                        &scope,
                        call_outcome(&error),
                        Instant::now(),
                    );
                    state
                        .metrics
                        .record_provider_error(provider.id(), error.error_type());
                    if retries < retries_allowed && fallback::is_retryable(&error) {
                        let delay = retry_delay(
                            retries,
                            crate::providers::retry_after_of(&error),
                            jitter(),
                        );
                        let needs = match error {
                            AegisError::ProviderTimeout(_) => base.response,
                            _ => MIN_ATTEMPT,
                        };
                        if deadline.remaining() >= delay + needs {
                            tokio::time::sleep(delay).await;
                            retries += 1;
                            continue;
                        }
                    }
                    learn_availability(
                        state,
                        &ctx.reach,
                        &planned.model_id,
                        provider.id(),
                        &credential,
                        Err(&error),
                    )
                    .await;
                    let status = match &error {
                        AegisError::Provider { status, .. } => Some(*status),
                        _ => None,
                    };
                    attempts.push(AttemptRecord {
                        model: planned.model_id.clone(),
                        provider: provider.id().to_string(),
                        role,
                        result: result_class(&error),
                        status,
                        check: None,
                        retries,
                        input_tokens: 0,
                        output_tokens: 0,
                        cost_mc: 0,
                    });
                    if ends_the_chain(route, role, &error) {
                        return Err(error);
                    }
                    last_error = Some(error);
                    break;
                }
            }
        }
    }
    if !abandoned.is_empty() {
        // Nothing served, so there is no usage event to fold these into; said, not lost
        // silently (as on the legacy path). The caller gives the reservation back.
        tracing::warn!(
            models = %abandoned.models.join(","),
            estimated_cost_mc = abandoned.cost().as_i64(),
            "a stream's every candidate failed after one declined; the declined attempts \
             were billed by their providers and are not metered"
        );
    }
    Err(last_error.unwrap_or_else(|| {
        AegisError::AllProvidersFailed(
            "no configured provider could serve this request".to_string(),
        )
    }))
}

/// Cache v2's lookup for a streaming request, in the slot the non-streaming path uses.
///
/// On a hit the answer is metered and replayed as SSE and the whole response comes back as
/// the `Err` arm — there is nothing left to open upstream. On a miss the reservation comes
/// back with the decision the eventual store needs.
#[allow(clippy::too_many_arguments, clippy::result_large_err)]
pub(crate) async fn stream_cache_v2(
    state: &AppState,
    auth: &AuthContext,
    planned: &PlannedStream,
    cache_control: crate::cache::v2::CacheControl,
    reservation: budget::Reservation,
    choice: &StrategyChoice,
    anthropic_shape: bool,
) -> std::result::Result<(budget::Reservation, cache_v2::Decided), Box<axum::response::Response>> {
    let mut decided = cache_v2::decide(
        state,
        auth,
        &planned.request,
        planned.route.plan.profile.task,
        cache_control,
    )
    .await;
    let serving = cache_v2::Serving {
        task: planned.route.plan.profile.task,
        model: &planned.route.plan.primary.model_id,
        // As on the non-streaming path: a named model's request replays only its own
        // model's answers ([`Route::serve_only_primary`], LQ-019).
        exact: planned.route.serve_only_primary(),
    };
    let Some(hit) = cache_v2::lookup(state, auth, &mut decided, serving).await else {
        return Ok((reservation, decided));
    };
    let decision = json!({
        "strategy": choice.configured.as_label(),
        "arm": "v2",
        "bucket": choice.bucket,
        "cache": hit.outcome.as_str(),
        "planned": planned.route.plan.primary.model_id,
    });
    Err(Box::new(
        crate::routes::openai_compat::replay_cache_v2_hit(
            state,
            auth,
            planned.request_id,
            &planned.requested_model,
            planned.ctx.plan_ceiling,
            hit,
            reservation,
            Some(choice.header_value()),
            Some(decision),
            // As on the non-streaming path: a replay still reports the plan's
            // degradation (track R review round 3).
            planned.route.plan.degraded || planned.route.forced_substitution,
            anthropic_shape,
            planned.request.wants_stream_usage(),
        )
        .await,
    ))
}

/// Where a v2-planned stream's answer goes: cache v2, told whether this answer came from a
/// fallback or below the quality bar, both of which admission refuses (A-011).
pub(crate) fn stream_store_target(
    opened: &OpenedStream,
    decided: cache_v2::Decided,
    profile: crate::engine::routing::profile::TaskProfile,
) -> crate::routes::openai_compat::StreamStoreTarget {
    crate::routes::openai_compat::StreamStoreTarget::V2(Box::new(cache_v2::StreamStore {
        decided,
        profile,
        via_fallback: opened.routing_reason == RoutingReason::Fallback
            || opened.annotations.degraded,
    }))
}

/// `/v1/chat/completions` with `stream: true`, on routing v2.
#[allow(clippy::too_many_arguments)]
pub async fn stream_chat(
    state: &AppState,
    auth: &AuthContext,
    request: NormalizedRequest,
    hint: RoutingHint,
    reservation: budget::Reservation,
    choice: StrategyChoice,
    cache_control: crate::cache::v2::CacheControl,
) -> Result<axum::response::Response> {
    use crate::routes::openai_compat::serve_openai_stream;

    // Kept before the move so a failure can still name the model asked for (LQ-020).
    let planning_model = request.model.clone();
    let planned = match plan_stream(state, auth, request, hint).await {
        Ok(planned) => planned,
        Err(e) => {
            reservation.release(state.store.as_ref()).await;
            // A stream that could not be planned — no reachable model, the named one
            // retired — used to return here having written nothing, so the request was
            // absent from the request log entirely (LQ-020). Cost-free, never billed.
            crate::routes::openai_compat::record_rejection_for_model(
                state,
                auth,
                &planning_model,
                "/v1/chat/completions",
                e.status().as_u16(),
                e.error_type(),
            )
            .await;
            return Err(e);
        }
    };
    // Cache v2, in the same slot as the non-streaming path: after the plan, on the
    // redacted request, before anything is opened upstream.
    let (reservation, decided) = match stream_cache_v2(
        state,
        auth,
        &planned,
        cache_control,
        reservation,
        &choice,
        false,
    )
    .await
    {
        Ok(pair) => pair,
        Err(response) => return Ok(*response),
    };
    let profile = planned.route.plan.profile.clone();
    let request_id = planned.request_id;
    let started = planned.started;
    let requested_model = planned.requested_model.clone();
    let affinity_key = planned.affinity_key.clone();
    let plan_ceiling = planned.ctx.plan_ceiling;
    let opened = match open_planned(state, auth, planned, choice).await {
        Ok(opened) => opened,
        Err(e) => {
            // Nothing was streamed, so nothing is billable. Give the projection back.
            reservation.release(state.store.as_ref()).await;
            // Recorded all the same: a stream that never opened, because every candidate
            // provider failed, is exactly the failure a customer most needs to find in
            // their own request log (LQ-020).
            crate::routes::openai_compat::record_rejection_for_model(
                state,
                auth,
                &requested_model,
                "/v1/chat/completions",
                e.status().as_u16(),
                e.error_type(),
            )
            .await;
            return Err(e);
        }
    };
    if let Some(ref key) = affinity_key {
        let _ = state
            .store
            .set_ex(key, &opened.attempt.model_id, Duration::from_secs(1800))
            .await;
    }
    let store = stream_store_target(&opened, decided, profile);
    let (setup, upstream) = opened.into_setup(
        request_id,
        started,
        requested_model,
        store,
        reservation,
        plan_ceiling,
    );
    Ok(serve_openai_stream(state, auth, setup, upstream))
}

#[cfg(test)]
mod tests;
