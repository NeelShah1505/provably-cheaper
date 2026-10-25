//! Strategies under test: the legacy router (driven through its real code), and the two
//! reference baselines every routing claim is measured against.

use super::dataset::Item;
use super::sim::{Candidate, Decision, Env, Mode, Outcome, Strategy};
use aegis_gateway::engine::bandit::RoutingBandit;
use aegis_gateway::engine::classifier::Classifier;
use aegis_gateway::engine::fallback::{FallbackChain, ProviderHealth};
use aegis_gateway::engine::router::{Router, RoutingDecision, RoutingInputs};
use aegis_gateway::metering::pricing::{ModelPricing, PricingTable, Requirements};
use aegis_gateway::money::MicroCents;
use aegis_gateway::types::{NormalizedRequest, RoutingHint};
use std::collections::HashSet;

/// Capability requirements of a request, exactly as the legacy router computes them.
pub fn requirements(request: &NormalizedRequest) -> Requirements {
    Requirements {
        tools: request.requires_tools(),
        vision: request.requires_vision(),
        min_context: (request.estimated_input_tokens() + u64::from(request.max_tokens.unwrap_or(0)))
            .min(u64::from(u32::MAX)) as u32,
        chat: true,
    }
}

/// Every model this deployment could serve this request on.
pub fn capable_models<'a>(
    pricing: &'a PricingTable,
    configured: &HashSet<String>,
    request: &NormalizedRequest,
) -> Vec<&'a ModelPricing> {
    let req = requirements(request);
    let mut models: Vec<&ModelPricing> = pricing
        .all()
        .filter(|m| m.is_active && configured.contains(&m.provider))
        .filter(|m| PricingTable::satisfies(m, req))
        .collect();
    models.sort_by(|a, b| a.model_id.cmp(&b.model_id));
    models
}

// ---------------------------------------------------------------------------------------
// Legacy: the router as it exists on the audited commit.
// ---------------------------------------------------------------------------------------

pub struct Legacy {
    router: Router,
    health: ProviderHealth,
    bandit: RoutingBandit,
}

impl Legacy {
    pub fn new() -> Legacy {
        Legacy {
            router: Router::with_classifier(Classifier::new()),
            health: ProviderHealth::new(),
            bandit: RoutingBandit::new(),
        }
    }
}

impl Strategy for Legacy {
    fn name(&self) -> String {
        "legacy".into()
    }

    fn decide(&mut self, item: &Item, env: &Env) -> anyhow::Result<Decision> {
        let hint = match env.mode {
            Mode::Quality => RoutingHint::Quality,
            Mode::Balanced => RoutingHint::Balanced,
            Mode::Economy => RoutingHint::Economy,
        };
        // Exactly the inputs openai_compat::execute_with_headroom builds for a Team-plan
        // org with BYOK keys for the configured providers and no policy.
        let inputs = RoutingInputs {
            hint,
            policy: None,
            team: None,
            user: None,
            allowed_models: None,
            plan_tier_ceiling: None,
            budget_headroom_mc: None,
            bandit: Some(&self.bandit),
            affinity_model: None,
            configured_providers: Some(env.configured.clone()),
            // The simulated providers serve every model they price; no listing narrows it.
            evidence: None,
            // BYOK keys, as above: the pooled-key refusal of unpriced models never applies.
            pooled_keys: false,
        };
        let decision = self
            .router
            .route(&item.request, env.pricing, &self.health, &inputs)?;

        let requested_provider = env
            .pricing
            .get(&item.request.model)
            .or_else(|| env.pricing.anchor_model_for(&item.request.model, None))
            .map(|m| m.provider.clone())
            .unwrap_or_else(|| decision.provider.clone());
        let alternates =
            legacy_alternates_for(env.pricing, &item.request, &decision, env.configured);
        let chain = FallbackChain::build_scoped(
            &decision.served_model,
            &decision.provider,
            &item.request.model,
            &requested_provider,
            &alternates,
            None,
        );
        let mut attempts = chain.attempts.into_iter().map(|a| Candidate {
            model: a.model_id,
            provider: a.provider,
        });
        let primary = attempts
            .next()
            .expect("chain always has the selected model");
        Ok(Decision {
            primary,
            on_error: attempts.collect(),
            escalation: Vec::new(),
            retries_per_candidate: 2,
            check_quality: false,
        })
    }

    fn observe(&mut self, item: &Item, outcome: &Outcome, env: &Env) {
        // Health exactly as the legacy pipeline records it: one success or failure per
        // provider call.
        for attempt in &outcome.attempts {
            match attempt.result.as_str() {
                "ok" | "rejected" => self.health.record_success(&attempt.provider),
                _ => {
                    self.health.record_failure(&attempt.provider);
                }
            }
        }
        // The legacy bandit records `succeeded = true` for every served response, and a
        // failure only when regret detection fires on a re-ask.
        if let Some(model) = &outcome.final_model {
            let band = Classifier::new().classify(&item.request).complexity;
            let cost = MicroCents::new(outcome.cost_mc);
            self.bandit
                .record(band, model, true, MicroCents::ZERO, cost);
            if outcome.regret {
                self.bandit
                    .record(band, model, false, MicroCents::ZERO, MicroCents::ZERO);
            }
        }
        let _ = env;
    }
}

/// A faithful copy of the private `routes::openai_compat::alternates_for` on the audited
/// commit (it needs a full `AppState` there). Different provider, tier at or above the
/// selected one, configured, capable — context checked *without* max_tokens, as in the
/// original — cheapest first, at most two.
fn legacy_alternates_for(
    pricing: &PricingTable,
    request: &NormalizedRequest,
    decision: &RoutingDecision,
    configured: &HashSet<String>,
) -> Vec<(String, String)> {
    let Some(selected) = pricing.get(&decision.served_model) else {
        return Vec::new();
    };
    let requirements = Requirements {
        tools: request.requires_tools(),
        vision: request.requires_vision(),
        min_context: request.estimated_input_tokens().min(u64::from(u32::MAX)) as u32,
        chat: true,
    };
    let mut candidates: Vec<&ModelPricing> = pricing
        .all()
        .filter(|m| m.provider != selected.provider)
        .filter(|m| m.tier >= selected.tier)
        .filter(|m| configured.contains(&m.provider))
        .filter(|m| PricingTable::satisfies(m, requirements))
        .collect();
    candidates.sort_by(|a, b| {
        a.blended_per_mtok()
            .cmp(&b.blended_per_mtok())
            .then_with(|| a.model_id.cmp(&b.model_id))
    });
    candidates
        .into_iter()
        .take(2)
        .map(|m| (m.model_id.clone(), m.provider.clone()))
        .collect()
}

// ---------------------------------------------------------------------------------------
// Baselines
// ---------------------------------------------------------------------------------------

/// "Always use the best model": the strongest capable model, with the next strongest as
/// fallbacks. What a customer pays with no optimisation and premium defaults.
pub struct AlwaysBest {
    ranking: Vec<String>,
}

impl AlwaysBest {
    /// `ranking` is a deployment-level "best first" list (public leaderboard order), not
    /// per-item oracle knowledge.
    pub fn new(ranking: Vec<String>) -> AlwaysBest {
        AlwaysBest { ranking }
    }
}

impl Strategy for AlwaysBest {
    fn name(&self) -> String {
        "always-best".into()
    }

    fn decide(&mut self, item: &Item, env: &Env) -> anyhow::Result<Decision> {
        let capable: HashSet<String> = capable_models(env.pricing, env.configured, &item.request)
            .into_iter()
            .map(|m| m.model_id.clone())
            .collect();
        let mut ordered = self
            .ranking
            .iter()
            .filter(|m| capable.contains(*m))
            .filter_map(|m| env.pricing.get(m))
            .map(|m| Candidate {
                model: m.model_id.clone(),
                provider: m.provider.clone(),
            });
        let primary = ordered
            .next()
            .ok_or_else(|| anyhow::anyhow!("{}: no capable model in the ranking", item.id))?;
        Ok(Decision {
            primary,
            on_error: ordered.take(3).collect(),
            escalation: Vec::new(),
            retries_per_candidate: 2,
            check_quality: false,
        })
    }
}

/// "No routing": serve exactly what was asked for (`auto` → the anchor model).
pub struct Passthrough {
    pub anchor: String,
}

impl Strategy for Passthrough {
    fn name(&self) -> String {
        "passthrough".into()
    }

    fn decide(&mut self, item: &Item, env: &Env) -> anyhow::Result<Decision> {
        let requested = if env.pricing.get(&item.request.model).is_some() {
            item.request.model.clone()
        } else {
            self.anchor.clone()
        };
        let model = env
            .pricing
            .get(&requested)
            .ok_or_else(|| anyhow::anyhow!("unknown model {requested}"))?;
        Ok(Decision {
            primary: Candidate {
                model: model.model_id.clone(),
                provider: model.provider.clone(),
            },
            on_error: Vec::new(),
            escalation: Vec::new(),
            retries_per_candidate: 2,
            check_quality: false,
        })
    }
}
