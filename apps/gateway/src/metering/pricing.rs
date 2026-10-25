//! Model pricing.
//!
//! Every cost, baseline, and savings figure in Aegis resolves through this table, which
//! makes it the single most correctness-critical data structure in the product: a wrong
//! number here produces a wrong invoice, and Part 13 item 1 says a penny-wrong invoice
//! destroys trust.
//!
//! # Provenance
//!
//! Part 13 item 8 requires every price to be traceable to a dated source. Each seed entry
//! carries [`ModelPricing::source`], a `provider — as-of date` string. The seed data is a
//! **development bootstrap**: before billing a real customer, run the verification
//! procedure in `docs/runbooks/pricing-update.md`, which re-checks every row against the
//! provider's published price sheet and writes the confirmed values into the
//! `model_pricing` table. The database, not this file, is authoritative in production.

use crate::money::MicroCents;
use crate::types::ModelTier;
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::sync::Arc;

/// Marker written into `source` for any price that has not been re-verified.
///
/// The admin console and `docs/runbooks/pricing-update.md` both search for this string,
/// so a row carrying it is impossible to lose track of.
pub const UNVERIFIED: &str =
    "UNVERIFIED — re-check before billing, see docs/runbooks/pricing-update.md";

/// Pricing and capabilities for one model.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelPricing {
    /// Canonical identifier, always `provider/model`, e.g. `openai/gpt-4o`.
    pub model_id: String,
    pub provider: String,
    pub display_name: String,
    pub tier: ModelTier,
    /// Cost of one million input tokens.
    pub input_per_mtok: MicroCents,
    /// Cost of one million output tokens.
    pub output_per_mtok: MicroCents,
    pub context_window: u32,
    pub supports_tools: bool,
    pub supports_vision: bool,
    /// Whether this model can serve a chat completion at all.
    ///
    /// **False for embedding models**, and that distinction is load-bearing rather than
    /// cosmetic. An embedding model is the cheapest thing in the table by a wide margin
    /// ($0.02/Mtok input, $0.00 output), reports `supports_tools: false` and
    /// `supports_vision: false`, and therefore satisfied every capability filter a plain
    /// chat request imposed — so it won the price sort and *every simple chat request was
    /// being routed to it*. It cannot answer a chat request at all; the provider would
    /// have returned an error or an embedding vector.
    ///
    /// The router's own test did not catch this because it asserted only that the served
    /// model was not the requested one. Capability filtering has to include "can it do the
    /// kind of work being asked", not just "does it have the features being used".
    pub supports_chat: bool,
    pub is_active: bool,
    /// Where this price came from and when it was checked.
    pub source: String,
    /// How this model prices prompt-cache reads and writes.
    ///
    /// Defaults to [`CachePricing::none`], which bills cached tokens at the full input
    /// rate — the correct behaviour for a model with no prompt cache, and a deliberately
    /// conservative default for one whose cache rates have not been verified.
    pub cache: CachePricing,
    /// A higher rate that applies once a prompt passes a token threshold.
    ///
    /// `None` for the flat-priced majority. Gemini 2.5 Pro doubles its input rate and
    /// raises its output rate by half past 200,000 tokens, against a context window of
    /// 1,048,576 — so a flat price under-bills any long-context request by a wide margin
    /// on a model explicitly sold for long context. Found in the enterprise readiness
    /// audit.
    pub long_context: Option<LongContextTier>,
}

/// Prompt-cache rates, as a proportion of the model's own input rate.
///
/// Stored as basis points rather than a float, for the same reason every other money
/// figure here is an integer: a rate that drifts by a rounding error produces invoices
/// that do not reconcile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachePricing {
    /// Rate for a cache *read*, in basis points of the input rate. 1,000 bp = 10%.
    pub read_bp: u32,
    /// Rate for a cache *write*, in basis points of the input rate. 12,500 bp = 125%.
    pub write_bp: u32,
}

impl CachePricing {
    /// No prompt cache: reads and writes both bill at the ordinary input rate.
    pub const fn none() -> CachePricing {
        CachePricing {
            read_bp: 10_000,
            write_bp: 10_000,
        }
    }

    /// OpenAI and Google: cache reads at 25% of input, no separate write charge.
    pub const fn quarter_read() -> CachePricing {
        CachePricing {
            read_bp: 2_500,
            write_bp: 10_000,
        }
    }

    /// Anthropic: reads at 10% of input, writes at 125% (a five-minute cache entry).
    pub const fn anthropic() -> CachePricing {
        CachePricing {
            read_bp: 1_000,
            write_bp: 12_500,
        }
    }

    /// Apply a basis-point rate to a per-million-token price.
    fn scale(rate: MicroCents, bp: u32) -> MicroCents {
        MicroCents(rate.0.saturating_mul(bp as i64) / 10_000)
    }
}

impl Default for CachePricing {
    fn default() -> CachePricing {
        CachePricing::none()
    }
}

/// A second, higher price that applies to prompts past a threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LongContextTier {
    /// Total input tokens at or above which the higher rates apply.
    pub threshold_tokens: u64,
    pub input_per_mtok: MicroCents,
    pub output_per_mtok: MicroCents,
}

impl ModelPricing {
    /// Cost of serving a request with these token counts.
    ///
    /// Kept for the many callers that only have two figures — a projection, a baseline
    /// comparison, a test. Requests actually served go through [`ModelPricing::cost_of`],
    /// which prices cached tokens at their real rate.
    pub fn cost(&self, input_tokens: u64, output_tokens: u64) -> MicroCents {
        self.cost_of(&crate::types::TokenUsage {
            input_tokens,
            output_tokens,
            ..Default::default()
        })
    }

    /// Cost of serving a request, across every token class this model prices separately.
    ///
    /// The rates used depend on total prompt size when the model has a long-context tier,
    /// which is why this takes the whole usage rather than one figure at a time.
    pub fn cost_of(&self, usage: &crate::types::TokenUsage) -> MicroCents {
        self.input_cost_of(usage) + self.output_cost_of(usage)
    }

    /// Input cost of serving a request, including cached and cache-write token classes.
    pub fn input_cost_of(&self, usage: &crate::types::TokenUsage) -> MicroCents {
        let (input_rate, _) = self.rates_for(usage.total_input());
        MicroCents::cost_for_tokens(input_rate, usage.input_tokens)
            + MicroCents::cost_for_tokens(
                CachePricing::scale(input_rate, self.cache.read_bp),
                usage.cached_input_tokens,
            )
            + MicroCents::cost_for_tokens(
                CachePricing::scale(input_rate, self.cache.write_bp),
                usage.cache_write_tokens,
            )
    }

    /// Output cost of serving a request.
    pub fn output_cost_of(&self, usage: &crate::types::TokenUsage) -> MicroCents {
        let (_, output_rate) = self.rates_for(usage.total_input());
        MicroCents::cost_for_tokens(output_rate, usage.output_tokens)
    }

    /// How much cheaper this request was because some input was served from the
    /// provider's own prompt cache, rather than priced at the full input rate.
    ///
    /// Distinct from [`ModelPricing::input_cost_of`], which is what cached tokens were
    /// actually billed at — this is the delta between that and what the same tokens would
    /// have cost with no cache at all. Used to attribute the caching share of a request's
    /// savings in [`crate::metering::savings::SavingsComponents`].
    pub fn cache_discount_of(&self, usage: &crate::types::TokenUsage) -> MicroCents {
        let (input_rate, _) = self.rates_for(usage.total_input());
        let full_rate_cost = MicroCents::cost_for_tokens(input_rate, usage.cached_input_tokens);
        let actual_cost = MicroCents::cost_for_tokens(
            CachePricing::scale(input_rate, self.cache.read_bp),
            usage.cached_input_tokens,
        );
        (full_rate_cost - actual_cost).floor_at_zero()
    }

    /// The input and output rates that apply to a prompt of this size.
    pub fn rates_for(&self, input_tokens: u64) -> (MicroCents, MicroCents) {
        match self.long_context {
            Some(tier) if input_tokens >= tier.threshold_tokens => {
                (tier.input_per_mtok, tier.output_per_mtok)
            }
            _ => (self.input_per_mtok, self.output_per_mtok),
        }
    }

    /// A single comparable price per million tokens, blending input and output 3:1.
    ///
    /// Ranking candidates needs one number, but models differ in the *ratio* between
    /// input and output prices — some cheap-input models have punishing output prices, and
    /// ranking on input alone would route to them wrongly. Chat traffic runs roughly three
    /// input tokens per output token, so that is the weighting used here.
    pub fn blended_per_mtok(&self) -> MicroCents {
        MicroCents((self.input_per_mtok.0.saturating_mul(3) + self.output_per_mtok.0) / 4)
    }

    /// The bare model name without the provider prefix (`openai/gpt-4o` -> `gpt-4o`).
    pub fn bare_name(&self) -> &str {
        self.model_id
            .split_once('/')
            .map(|(_, n)| n)
            .unwrap_or(&self.model_id)
    }
}

/// What a request needs a model to be able to do. Used to filter routing candidates so
/// we never downgrade into a model that cannot serve the request at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Requirements {
    pub tools: bool,
    pub vision: bool,
    /// Minimum usable context window in tokens.
    pub min_context: u32,
    /// Whether the candidate must be able to serve a chat completion.
    ///
    /// Defaults to **true**, because that is what the overwhelming majority of traffic
    /// needs and because the failure mode of getting this wrong — routing a chat request
    /// to an embedding model — is far worse than the failure mode of being too strict.
    pub chat: bool,
}

impl Default for Requirements {
    fn default() -> Requirements {
        Requirements {
            tools: false,
            vision: false,
            min_context: 0,
            chat: true,
        }
    }
}

/// An indexed, immutable pricing table.
#[derive(Debug, Clone, Default)]
pub struct PricingTable {
    by_canonical: HashMap<String, ModelPricing>,
    /// Alias -> canonical id. Callers say `gpt-4o`; we resolve to `openai/gpt-4o`.
    aliases: HashMap<String, String>,
}

impl PricingTable {
    /// An empty table.
    pub fn new() -> PricingTable {
        PricingTable::default()
    }

    /// Build from rows (from the database in production, from seed data in development).
    pub fn from_models(models: Vec<ModelPricing>) -> PricingTable {
        let mut table = PricingTable::default();
        for model in models {
            table.insert(model);
        }
        table.register_default_aliases();
        table
    }

    /// Register default aliases for legacy identifiers, dated snapshots, and common shorthands.
    pub fn register_default_aliases(&mut self) {
        self.add_alias("gpt-4o-latest", "openai/gpt-4o");
        self.add_alias("chatgpt-4o-latest", "openai/gpt-4o");
        self.add_alias("claude-3-5-sonnet", "anthropic/claude-sonnet-4-5");
        self.add_alias("claude-sonnet-4-5-20250929", "anthropic/claude-sonnet-4-5");
        self.add_alias("claude-opus-4-5-20251101", "anthropic/claude-opus-4-5");
        self.add_alias("gemini-flash", "google/gemini-2.5-flash");
        // Mistral retired the floating `-latest` ids; the aliases keep historical
        // request bodies pricing correctly while the active rows are version-pinned.
        // Both spellings are registered: bare, as Mistral's API accepts, and
        // provider-qualified, as this table's own canonical ids are written.
        self.add_alias("mistral/mistral-large-latest", "mistral/mistral-large-2512");
        self.add_alias("mistral-large-latest", "mistral/mistral-large-2512");
        self.add_alias("mistral/mistral-small-latest", "mistral/mistral-small-2603");
        self.add_alias("mistral-small-latest", "mistral/mistral-small-2603");
        self.add_alias("mistral/codestral-latest", "mistral/codestral-2508");
        self.add_alias("codestral-latest", "mistral/codestral-2508");
        self.add_alias("mistral-7b-instruct-v0.1", "mistral/mistral-small-2603");
        self.add_alias("mistral-7b-instruct-v0.2", "mistral/mistral-small-2603");
        self.add_alias("mistral-7b-instruct-v0.3", "mistral/mistral-small-2603");
        self.add_alias("mistral-7b", "mistral/mistral-small-2603");
        self.add_alias("mistral-small", "mistral/mistral-small-2603");
        self.add_alias("deepseek-chat", "deepseek/deepseek-v4.1-flash");
        self.add_alias("deepseek-v4-flash", "deepseek/deepseek-v4.1-flash");
        self.add_alias("deepseek-reasoner", "deepseek/deepseek-v4-pro");
    }

    /// Insert or replace a model, registering its aliases.
    pub fn insert(&mut self, model: ModelPricing) {
        let canonical = model.model_id.clone();
        let bare = model.bare_name().to_string();

        // The bare name resolves to this model unless another provider already claimed
        // it. First registration wins, which keeps `gpt-4o` pointing at OpenAI even after
        // an aggregator that also serves it is added.
        self.aliases
            .entry(bare)
            .or_insert_with(|| canonical.clone());
        self.aliases.insert(canonical.clone(), canonical.clone());
        self.by_canonical.insert(canonical, model);
    }

    /// Register an extra alias, e.g. a dated snapshot name.
    pub fn add_alias(&mut self, alias: &str, canonical: &str) {
        if self.by_canonical.contains_key(canonical) {
            self.aliases
                .insert(alias.to_string(), canonical.to_string());
        }
    }

    /// Resolve any name a caller might use to a canonical model id.
    ///
    /// Handles exact matches, bare names, and dated snapshots such as
    /// `gpt-4o-2024-11-20`, which providers issue continuously and which would otherwise
    /// each need a table entry.
    pub fn resolve(&self, requested: &str) -> Option<&str> {
        let normalized = requested.trim().to_ascii_lowercase();
        if let Some(canonical) = self.aliases.get(&normalized) {
            return Some(canonical.as_str());
        }
        // OpenRouter gateway prefix: strip "openrouter/" and resolve underlying model.
        if let Some(stripped) = normalized.strip_prefix("openrouter/") {
            if let Some(canonical) = self.aliases.get(stripped) {
                return Some(canonical.as_str());
            }
        }
        // Dated snapshot: strip a trailing -YYYY-MM-DD and retry.
        if let Some(base) = strip_date_suffix(&normalized) {
            if let Some(canonical) = self.aliases.get(base) {
                return Some(canonical.as_str());
            }
        }
        None
    }

    /// Look up pricing for any caller-supplied model name.
    pub fn get(&self, requested: &str) -> Option<&ModelPricing> {
        let canonical = self.resolve(requested)?;
        self.by_canonical.get(canonical)
    }

    /// Cost of serving a request on `model`. Returns `None` for unknown models rather
    /// than guessing — an invented price is worse than an absent one.
    pub fn cost(&self, model: &str, input_tokens: u64, output_tokens: u64) -> Option<MicroCents> {
        self.get(model).map(|m| m.cost(input_tokens, output_tokens))
    }

    /// Cost of serving a request, honouring cached tokens and long-context tiers.
    ///
    /// The form the request path uses. [`PricingTable::cost`] remains for callers that
    /// genuinely only have two token counts — a pre-flight projection, a test — but every
    /// figure that reaches an invoice goes through this one.
    pub fn cost_of(&self, model: &str, usage: &crate::types::TokenUsage) -> Option<MicroCents> {
        self.get(model).map(|m| m.cost_of(usage))
    }

    /// What this request *would* have cost on the model the caller asked for.
    ///
    /// The savings baseline. Uses the same token counts, which is the honest comparison:
    /// the question is "what would the same work have cost there", not "what would a
    /// differently-cached version of it have cost".
    pub fn baseline_of(
        &self,
        requested_model: &str,
        usage: &crate::types::TokenUsage,
        fallback: MicroCents,
    ) -> MicroCents {
        self.cost_of(requested_model, usage).unwrap_or(fallback)
    }

    /// Returns the anchor model pricing for a given requested model identifier.
    ///
    /// If `requested` is a concrete model (e.g. `openai/gpt-4o`), it returns its pricing.
    /// If `requested` is a routing mode or virtual identifier (e.g. `auto`, `balanced`, `quality`, `economy`),
    /// it resolves to the configured anchor model (`AEGIS_AUTO_ANCHOR_MODEL`, defaulting to `openai/gpt-4o`
    /// or the highest available frontier model within `plan_ceiling`).
    pub fn anchor_model_for(
        &self,
        requested: &str,
        plan_ceiling: Option<crate::types::ModelTier>,
    ) -> Option<&ModelPricing> {
        if let Some(concrete) = self.get(requested) {
            return Some(concrete);
        }
        let norm = requested.trim().to_ascii_lowercase();
        if norm == "auto"
            || norm == "balanced"
            || norm == "quality"
            || norm == "economy"
            || norm == "speed"
            || norm == "cheap"
        {
            if let Ok(env_anchor) = std::env::var("AEGIS_AUTO_ANCHOR_MODEL") {
                if let Some(m) = self.get(&env_anchor) {
                    return Some(m);
                }
            }
            if let Some(m) = self.get("openai/gpt-4o") {
                if plan_ceiling.is_none_or(|c| m.tier <= c) {
                    return Some(m);
                }
            }
            if let Some(m) = self.get("openai/gpt-5") {
                if plan_ceiling.is_none_or(|c| m.tier <= c) {
                    return Some(m);
                }
            }
            return self
                .all()
                .filter(|m| m.supports_chat && plan_ceiling.is_none_or(|c| m.tier <= c))
                .max_by(|a, b| {
                    a.tier
                        .cmp(&b.tier)
                        .then_with(|| a.blended_per_mtok().cmp(&b.blended_per_mtok()))
                });
        }
        None
    }

    /// Returns the anchor model pricing for a given requested model identifier, taking into account
    /// an optional key-level `allowed_models` list.
    ///
    /// If `allowed_models` is provided and the requested model is virtual, it resolves to the highest
    /// capable model *within* the permitted scope so dynamic smart routing operates over the member's
    /// allowed models.
    pub fn anchor_model_for_scoped(
        &self,
        requested: &str,
        plan_ceiling: Option<crate::types::ModelTier>,
        allowed_models: Option<&[String]>,
    ) -> Option<&ModelPricing> {
        if let Some(concrete) = self.get(requested) {
            return Some(concrete);
        }
        let norm = requested.trim().to_ascii_lowercase();
        if norm == "auto"
            || norm == "balanced"
            || norm == "quality"
            || norm == "economy"
            || norm == "speed"
            || norm == "cheap"
        {
            if let Some(allowed) = allowed_models {
                if !allowed.is_empty() {
                    let scoped = self
                        .all()
                        .filter(|m| m.supports_chat && plan_ceiling.is_none_or(|c| m.tier <= c))
                        .filter(|m| is_model_in_allowed_list(&m.model_id, allowed))
                        .max_by(|a, b| {
                            a.tier
                                .cmp(&b.tier)
                                .then_with(|| a.blended_per_mtok().cmp(&b.blended_per_mtok()))
                                .then_with(|| b.model_id.cmp(&a.model_id))
                        });
                    if let Some(m) = scoped {
                        return Some(m);
                    }
                }
            }
            return self.anchor_model_for(requested, plan_ceiling);
        }
        None
    }

    /// Every active model.
    pub fn all(&self) -> impl Iterator<Item = &ModelPricing> {
        self.by_canonical.values().filter(|m| m.is_active)
    }

    /// Number of models in the table, including inactive ones.
    pub fn len(&self) -> usize {
        self.by_canonical.len()
    }

    /// True when the table holds no models.
    pub fn is_empty(&self) -> bool {
        self.by_canonical.is_empty()
    }

    /// True when a model can satisfy the given requirements.
    pub fn satisfies(model: &ModelPricing, requirements: Requirements) -> bool {
        (!requirements.chat || model.supports_chat)
            && (!requirements.tools || model.supports_tools)
            && (!requirements.vision || model.supports_vision)
            && model.context_window >= requirements.min_context
    }

    /// Candidate models strictly cheaper than `requested`, capable of the same request,
    /// ordered cheapest first.
    ///
    /// Only strictly-cheaper models are returned: routing to something equally priced adds
    /// risk with no upside.
    pub fn cheaper_alternatives(
        &self,
        requested: &str,
        requirements: Requirements,
    ) -> Vec<&ModelPricing> {
        let Some(target) = self.get(requested) else {
            return Vec::new();
        };
        let target_price = target.blended_per_mtok();

        let mut candidates: Vec<&ModelPricing> = self
            .all()
            .filter(|m| m.model_id != target.model_id)
            .filter(|m| m.blended_per_mtok() < target_price)
            .filter(|m| PricingTable::satisfies(m, requirements))
            .collect();

        candidates.sort_by(|a, b| {
            a.blended_per_mtok()
                .cmp(&b.blended_per_mtok())
                // Stable tie-break so routing is deterministic and reproducible from a
                // usage record.
                .then_with(|| a.model_id.cmp(&b.model_id))
        });
        candidates
    }

    /// The cheapest capable model at or below `max_tier`.
    pub fn cheapest_at_or_below(
        &self,
        max_tier: ModelTier,
        requirements: Requirements,
    ) -> Option<&ModelPricing> {
        self.all()
            .filter(|m| m.tier <= max_tier)
            .filter(|m| PricingTable::satisfies(m, requirements))
            .min_by(|a, b| {
                a.blended_per_mtok()
                    .cmp(&b.blended_per_mtok())
                    .then_with(|| a.model_id.cmp(&b.model_id))
            })
    }

    /// The cheapest embedding model, used by the semantic cache.
    pub fn cheapest_embedding_model(&self) -> Option<&ModelPricing> {
        self.all()
            .filter(|m| !m.supports_chat)
            .min_by_key(|m| m.input_per_mtok)
    }

    /// Development seed data.
    ///
    /// **Verify before billing.** See the module documentation and
    /// `docs/runbooks/pricing-update.md`. Prices are USD per million tokens as published
    /// on the stated date; providers change them without notice.
    pub fn with_seed_data() -> PricingTable {
        let s =
            |provider: &str, date: &str| format!("{provider} published pricing — verified {date}");

        // Verified 2026-08-21 against each published pricing page, then re-verified
        // 2026-09-21 provider by provider against every live official pricing page. The
        // re-verification found and fixed real errors — most seriously the entire Z.AI
        // block, whose seeded rates were fractions of the published ones (glm-5.3-flash
        // seeded at $0.02/$0.02 against a published $0.15/$0.50, ~7x on input), meaning
        // every request the router served on those models was metered at a fraction of
        // its true cost. Individual rows carry the date they were last actually checked.
        //
        // Three conservative choices, applied consistently, because every one of these
        // numbers becomes a savings claim on a customer invoice:
        //
        //   * UNCACHED input rates. Assuming a cache discount we do not always receive
        //     would understate cost and therefore overstate savings.
        //   * BASE context tier. Gemini 2.5 Pro charges more above 200k tokens; quoting
        //     the base rate means long-context requests cost us margin, not the customer.
        //   * PEAK rates for DeepSeek, which halves prices off-peak. Billing the off-peak
        //     rate for a peak-hour request would under-state what the request really cost.
        let models = vec![
            // ---------------- OpenAI ----------------
            // developers.openai.com/api/docs/pricing
            m(
                "openai/gpt-5",
                "openai",
                "GPT-5",
                ModelTier::Frontier,
                1.25,
                10.00,
                400_000,
                true,
                true,
                s("OpenAI", "2026-09-21"),
            ),
            m(
                "openai/gpt-5-mini",
                "openai",
                "GPT-5 mini",
                ModelTier::Mid,
                0.25,
                2.00,
                400_000,
                true,
                true,
                s("OpenAI", "2026-09-21"),
            ),
            m(
                "openai/gpt-5-nano",
                "openai",
                "GPT-5 nano",
                ModelTier::Cheap,
                0.05,
                0.40,
                400_000,
                true,
                true,
                s("OpenAI", "2026-09-21"),
            ),
            m(
                "openai/gpt-4o",
                "openai",
                "GPT-4o",
                ModelTier::Premium,
                2.50,
                10.00,
                128_000,
                true,
                true,
                s("OpenAI", "2026-09-21"),
            ),
            m(
                "openai/gpt-4o-mini",
                "openai",
                "GPT-4o mini",
                ModelTier::Cheap,
                0.15,
                0.60,
                128_000,
                true,
                true,
                s("OpenAI", "2026-09-21"),
            ),
            m(
                "openai/gpt-4.1",
                "openai",
                "GPT-4.1",
                ModelTier::Premium,
                2.00,
                8.00,
                1_047_576,
                true,
                true,
                s("OpenAI", "2026-09-21"),
            ),
            m(
                "openai/gpt-4.1-mini",
                "openai",
                "GPT-4.1 mini",
                ModelTier::Mid,
                0.40,
                1.60,
                1_047_576,
                true,
                true,
                s("OpenAI", "2026-09-21"),
            ),
            m(
                "openai/gpt-4.1-nano",
                "openai",
                "GPT-4.1 nano",
                ModelTier::Cheap,
                0.10,
                0.40,
                1_047_576,
                true,
                true,
                s("OpenAI", "2026-09-21"),
            ),
            m(
                "openai/o3",
                "openai",
                "o3",
                ModelTier::Frontier,
                2.00,
                8.00,
                200_000,
                true,
                true,
                s("OpenAI", "2026-09-21"),
            ),
            m(
                "openai/o4-mini",
                "openai",
                "o4-mini",
                ModelTier::Premium,
                1.10,
                4.40,
                200_000,
                true,
                true,
                s("OpenAI", "2026-09-21"),
            ),
            m(
                "openai/text-embedding-3-small",
                "openai",
                "Embedding 3 small",
                ModelTier::Cheap,
                0.02,
                0.0,
                8_191,
                false,
                false,
                s("OpenAI", "2026-09-21"),
            ),
            m(
                "openai/text-embedding-3-large",
                "openai",
                "Embedding 3 large",
                ModelTier::Cheap,
                0.13,
                0.0,
                8_191,
                false,
                false,
                s("OpenAI", "2026-09-21"),
            ),
            // ---------------- Anthropic ----------------
            // platform.claude.com/docs/en/about-claude/pricing
            //
            // Sonnet 5 at $2/$10 is cheaper than Sonnet 4.5 at $3/$15, so the router now
            // prefers it — a real saving that exists only because this table is current.
            // That is the case for the monthly pricing runbook in one line.
            m(
                "anthropic/claude-fable-5-1",
                "anthropic",
                "Claude Fable 5.1",
                ModelTier::Frontier,
                10.00,
                50.00,
                1_000_000,
                true,
                true,
                s("Anthropic", "2026-09-21"),
            ),
            m(
                "anthropic/claude-fable-5",
                "anthropic",
                "Claude Fable 5",
                ModelTier::Frontier,
                10.00,
                50.00,
                1_000_000,
                true,
                true,
                s("Anthropic", "2026-09-21"),
            ),
            m(
                "anthropic/claude-opus-5",
                "anthropic",
                "Claude Opus 5",
                ModelTier::Frontier,
                5.00,
                25.00,
                1_000_000,
                true,
                true,
                s("Anthropic", "2026-09-21"),
            ),
            m(
                "anthropic/claude-opus-4-8",
                "anthropic",
                "Claude Opus 4.8",
                ModelTier::Frontier,
                5.00,
                25.00,
                1_000_000,
                true,
                true,
                s("Anthropic", "2026-09-21"),
            ),
            m(
                "anthropic/claude-opus-4-7",
                "anthropic",
                "Claude Opus 4.7",
                ModelTier::Frontier,
                5.00,
                25.00,
                1_000_000,
                true,
                true,
                s("Anthropic", "2026-08-21"),
            ),
            m(
                "anthropic/claude-opus-4-6",
                "anthropic",
                "Claude Opus 4.6",
                ModelTier::Frontier,
                5.00,
                25.00,
                1_000_000,
                true,
                true,
                s("Anthropic", "2026-08-21"),
            ),
            m(
                "anthropic/claude-opus-4-5",
                "anthropic",
                "Claude Opus 4.5",
                ModelTier::Frontier,
                5.00,
                25.00,
                200_000,
                true,
                true,
                s("Anthropic", "2026-08-21"),
            ),
            m(
                "anthropic/claude-sonnet-5",
                "anthropic",
                "Claude Sonnet 5",
                ModelTier::Premium,
                2.00,
                10.00,
                1_000_000,
                true,
                true,
                s("Anthropic", "2026-09-21"),
            ),
            m(
                "anthropic/claude-sonnet-4-6",
                "anthropic",
                "Claude Sonnet 4.6",
                ModelTier::Premium,
                3.00,
                15.00,
                1_000_000,
                true,
                true,
                s("Anthropic", "2026-09-21"),
            ),
            m(
                "anthropic/claude-sonnet-4-5",
                "anthropic",
                "Claude Sonnet 4.5",
                ModelTier::Premium,
                3.00,
                15.00,
                200_000,
                true,
                true,
                s("Anthropic", "2026-08-21"),
            ),
            m(
                "anthropic/claude-haiku-4-5",
                "anthropic",
                "Claude Haiku 4.5",
                ModelTier::Mid,
                1.00,
                5.00,
                200_000,
                true,
                true,
                s("Anthropic", "2026-09-21"),
            ),
            // ---------------- Google ----------------
            // ai.google.dev/gemini-api/docs/pricing — base context tier. Re-verified
            // 2026-09-21: 3.6 Flash is $0.75/$3.75 (the seed previously carried
            // $0.30/$2.50, which under-billed every request it served by ~60%), and
            // 3.1 Pro Preview is $2.00/$12.00 with a >200k tier at $4.00/$18.00.
            // Google has scheduled a 3.6-Flash increase to $1.50/$7.50 for 2027-01-01;
            // nothing in this table tracks future-dated changes yet — see the pricing
            // runbook. Audio-input tokens on the 2.5 Flash pair bill at a higher rate
            // than the text rates modelled here; the gateway meters text tokens.
            m(
                "google/gemini-3.8-flash",
                "google",
                "Gemini 3.8 Flash",
                ModelTier::Mid,
                0.75,
                3.75,
                1_048_576,
                true,
                true,
                s("Google", "2026-09-21"),
            ),
            m(
                "google/gemini-3.7-flash",
                "google",
                "Gemini 3.7 Flash",
                ModelTier::Mid,
                0.75,
                3.75,
                1_048_576,
                true,
                true,
                s("Google", "2026-09-21"),
            ),
            m(
                "google/gemini-3.6-flash",
                "google",
                "Gemini 3.6 Flash",
                ModelTier::Mid,
                0.75,
                3.75,
                1_048_576,
                true,
                true,
                s("Google", "2026-09-21"),
            ),
            m(
                "google/gemini-3.1-pro-preview",
                "google",
                "Gemini 3.1 Pro Preview",
                ModelTier::Premium,
                2.00,
                12.00,
                1_048_576,
                true,
                true,
                s("Google", "2026-09-21"),
            ),
            m(
                "google/gemini-2.5-pro",
                "google",
                "Gemini 2.5 Pro",
                ModelTier::Premium,
                1.25,
                10.00,
                1_048_576,
                true,
                true,
                s("Google", "2026-09-21"),
            ),
            m(
                "google/gemini-2.5-flash",
                "google",
                "Gemini 2.5 Flash",
                ModelTier::Mid,
                0.30,
                2.50,
                1_048_576,
                true,
                true,
                s("Google", "2026-09-21"),
            ),
            m(
                "google/gemini-2.5-flash-lite",
                "google",
                "Gemini 2.5 Flash Lite",
                ModelTier::Cheap,
                0.10,
                0.40,
                1_048_576,
                true,
                true,
                // Retirement announced for 2026-10-16. Nothing in this pricing table
                // tracks upcoming provider deprecations; see the audit's pricing section.
                s("Google", "2026-09-21"),
            ),
            // ---------------- Vertex AI ----------------
            // Google's stated policy is that Vertex charges the identical per-token rate
            // as AI Studio for the same Gemini model — Vertex's price is not for the
            // tokens, it is for the enterprise surface around them (VPC-SC, IAM, no
            // training on your data by default, regional processing guarantees).
            // Confirmed 2026-08-24 via live search against third-party pricing trackers,
            // cross-checked against Google's own numbers already in this file for the
            // `google/` rows above, since the primary pricing page did not render through
            // the fetch tool used.
            //
            // NOT MODELLED, and a real gap: Gemini 2.5 Pro bills prompts over 200K tokens
            // at $2.50 / $15.00 per Mtok instead of the base $1.25 / $10.00 used below.
            // `ModelPricing::cost()` has no concept of a context-length-dependent tier —
            // every request is priced at the flat per-model rate regardless of prompt
            // size. A request to gemini-2.5-pro (context window 1,048,576 tokens) with a
            // prompt anywhere past 200K is under-billed by this gateway relative to what
            // Google actually charges the organisation's own provider account under BYOK.
            // See the pricing/metering section of the enterprise audit for the fix this
            // needs; not attempted here because it changes `ModelPricing`'s shape for
            // every provider, not just Google's.
            m(
                "vertex/gemini-2.5-pro",
                "vertex",
                "Gemini 2.5 Pro (Vertex AI)",
                ModelTier::Premium,
                1.25,
                10.00,
                1_048_576,
                true,
                true,
                s("Google", "2026-08-24"),
            ),
            m(
                "vertex/gemini-2.5-flash",
                "vertex",
                "Gemini 2.5 Flash (Vertex AI)",
                ModelTier::Mid,
                0.30,
                2.50,
                1_048_576,
                true,
                true,
                s("Google", "2026-08-24"),
            ),
            m(
                "vertex/gemini-2.5-flash-lite",
                "vertex",
                "Gemini 2.5 Flash Lite (Vertex AI)",
                ModelTier::Cheap,
                0.10,
                0.40,
                1_048_576,
                true,
                true,
                s("Google", "2026-08-24"),
            ),
            m(
                "vertex/gemini-3.6-flash",
                "vertex",
                "Gemini 3.6 Flash (Vertex AI)",
                ModelTier::Mid,
                0.75,
                3.75,
                1_048_576,
                true,
                true,
                s("Google (Vertex parity)", "2026-09-21"),
            ),
            m(
                "vertex/gemini-3.1-pro-preview",
                "vertex",
                "Gemini 3.1 Pro Preview (Vertex AI)",
                ModelTier::Premium,
                2.00,
                12.00,
                1_048_576,
                true,
                true,
                s("Google (Vertex parity)", "2026-09-21"),
            ),
            // ---------------- DeepSeek ----------------
            // api-docs.deepseek.com — PEAK rates (Mon–Fri 01:00–04:00 UTC and 06:00–10:00
            // UTC). Off-peak is exactly half. We bill peak because it is the conservative
            // choice: using off-peak rates for a peak-hour request under-states cost.
            // Re-verified 2026-09-21: V4.1-Flash replaced V4-Flash as of 2026-09-10;
            // V4-Flash alias kept for backwards compatibility with existing API keys.
            m(
                "deepseek/deepseek-v4.1-flash",
                "deepseek",
                "DeepSeek V4.1 Flash",
                ModelTier::Cheap,
                0.30,
                1.20,
                1_000_000,
                true,
                false,
                s("DeepSeek", "2026-09-21"),
            ),
            m(
                "deepseek/deepseek-v4-flash",
                "deepseek",
                "DeepSeek V4 Flash",
                ModelTier::Cheap,
                // Corrected 2026-09-21: was $0.44/$1.32 (wrong — those were V3 rates).
                // Published peak rates for V4-Flash are $0.30/$1.20 per Mtok.
                0.30,
                1.20,
                1_000_000,
                true,
                false,
                s("DeepSeek", "2026-09-21"),
            ),
            m(
                "deepseek/deepseek-v4-pro",
                "deepseek",
                "DeepSeek V4 Pro",
                ModelTier::Mid,
                // Re-verified 2026-09-21: $1.32/$3.96 confirmed.
                1.32,
                3.96,
                1_000_000,
                true,
                false,
                s("DeepSeek", "2026-09-21"),
            ),
            // ---------------- Mistral ----------------
            // mistral.ai/pricing/api + docs.mistral.ai — re-verified 2026-09-21.
            // Mistral's official pages now use versioned ids; the `-latest` spellings
            // are kept as aliases further down. Prices unchanged from the 2026-09-01
            // check; context windows corrected to the current published values.
            m(
                "mistral/mistral-large-2512",
                "mistral",
                "Mistral Large 3",
                ModelTier::Premium,
                0.50,
                1.50,
                262_144,
                true,
                true,
                s("Mistral", "2026-09-21"),
            ),
            m(
                "mistral/mistral-medium-3-5",
                "mistral",
                "Mistral Medium 3.5",
                ModelTier::Premium,
                1.50,
                7.50,
                262_144,
                true,
                true,
                s("Mistral", "2026-09-21"),
            ),
            m(
                "mistral/mistral-small-2603",
                "mistral",
                "Mistral Small 4",
                ModelTier::Cheap,
                0.15,
                0.60,
                262_144,
                true,
                false,
                s("Mistral", "2026-09-21"),
            ),
            m(
                "mistral/mistral-embed-2312",
                "mistral",
                "Mistral Embed",
                ModelTier::Cheap,
                0.10,
                0.0,
                8_192,
                false,
                false,
                s("Mistral", "2026-09-21"),
            ),
            // ---------------- Groq ----------------
            // console.groq.com/docs/models, 2026-09-21: both Llama chat models moved to
            // the Enterprise tier ("contact sales") — Groq publishes no per-token price
            // for them any more, and the widely-cited $0.59/$0.79 figures are 2024
            // launch pricing that no official page confirms. The last public prices are
            // kept for historical usage records; the rows are marked inactive below so
            // the router stops selecting a model we cannot price honestly.
            m(
                "groq/llama-3.3-70b-versatile",
                "groq",
                "Llama 3.3 70B (Groq)",
                ModelTier::Mid,
                0.59,
                0.79,
                131_072,
                true,
                false,
                "Groq moved llama-3.3-70b-versatile to Enterprise (no public per-token \
                 price) — legacy launch price retained, checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "groq/llama-3.1-8b-instant",
                "groq",
                "Llama 3.1 8B (Groq)",
                ModelTier::Cheap,
                0.05,
                0.08,
                131_072,
                true,
                false,
                "Groq moved llama-3.1-8b-instant to Enterprise (no public per-token \
                 price) — legacy launch price retained, checked 2026-09-21"
                    .to_string(),
            ),
            // ---------------- Moonshot ----------------
            // platform.kimi.ai/docs/pricing — re-verified 2026-09-21. The kimi-k2
            // generation was discontinued 2026-05-25; the current lineup is kimi-k3 and
            // the kimi-k2.7 coding pair. K3 cache reads bill at 10% of input with a
            // 100%-of-input write (5-minute TTL); k2.7-code reads at 20%.
            m(
                "moonshot/kimi-k3",
                "moonshot",
                "Kimi K3",
                ModelTier::Frontier,
                3.00,
                15.00,
                1_048_576,
                true,
                true,
                s("Moonshot", "2026-09-21"),
            ),
            m(
                "moonshot/kimi-k2.7-code",
                "moonshot",
                "Kimi K2.7 Code",
                ModelTier::Premium,
                0.95,
                4.00,
                262_144,
                true,
                false,
                s("Moonshot", "2026-09-21"),
            ),
            m(
                "moonshot/kimi-k2",
                "moonshot",
                "Kimi K2",
                ModelTier::Mid,
                0.60,
                2.50,
                128_000,
                true,
                false,
                "Moonshot discontinued the kimi-k2 generation on 2026-05-25 — last \
                 public price retained, checked 2026-09-21"
                    .to_string(),
            ),
            // ---------------- ZAI (Zhipu AI) ----------------
            // docs.z.ai/guides/overview/pricing — international USD list, re-verified
            // 2026-09-21. The previous seed prices here were fractions of the published
            // ones (glm-5.3-flash seeded at $0.02/$0.02 against a published
            // $0.15/$0.50): every request routed onto those rows was under-billed, the
            // exact class of error this table exists to prevent. Mainland-only GLM-4
            // era models are retired below — bigmodel.cn prices them in CNY with no
            // published USD equivalent. Cache reads are ~20% of input rounded UP per
            // row (set in the cache pass below).
            m(
                "zai/glm-5.3",
                "zai",
                "GLM-5.3",
                ModelTier::Frontier,
                1.40,
                4.40,
                1_000_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-5.3-flash",
                "zai",
                "GLM-5.3 Flash",
                ModelTier::Cheap,
                0.15,
                0.50,
                1_000_000,
                true,
                true,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-5.3-flashx",
                "zai",
                "GLM-5.3 FlashX",
                ModelTier::Mid,
                0.37,
                1.25,
                1_000_000,
                true,
                true,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-5.2",
                "zai",
                "GLM-5.2",
                ModelTier::Frontier,
                1.40,
                4.40,
                1_000_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-5.1",
                "zai",
                "GLM-5.1",
                ModelTier::Frontier,
                1.40,
                4.40,
                // Context not stated on the pricing page; the family ships 1M on the
                // models that publish it, but an unverified window must not let the
                // router route a 500k prompt into a model that may refuse it.
                128_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-5",
                "zai",
                "GLM-5",
                ModelTier::Frontier,
                1.00,
                3.20,
                128_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-4.7",
                "zai",
                "GLM-4.7",
                ModelTier::Premium,
                0.60,
                2.20,
                128_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-4.7-flashx",
                "zai",
                "GLM-4.7 FlashX",
                ModelTier::Cheap,
                0.07,
                0.40,
                128_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-4.6",
                "zai",
                "GLM-4.6",
                ModelTier::Premium,
                0.60,
                2.20,
                128_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-4.5",
                "zai",
                "GLM-4.5",
                ModelTier::Premium,
                0.60,
                2.20,
                128_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-4.5-x",
                "zai",
                "GLM-4.5 X",
                ModelTier::Frontier,
                2.20,
                8.90,
                128_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-4.5-air",
                "zai",
                "GLM-4.5 Air",
                ModelTier::Cheap,
                0.20,
                1.10,
                128_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-4.5-airx",
                "zai",
                "GLM-4.5 AirX",
                ModelTier::Premium,
                1.10,
                4.50,
                128_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-4-32b-0414-128k",
                "zai",
                "GLM-4 32B",
                ModelTier::Cheap,
                0.10,
                0.10,
                131_072,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-4.6v",
                "zai",
                "GLM-4.6V",
                ModelTier::Mid,
                0.30,
                0.90,
                128_000,
                true,
                true,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-4.5v",
                "zai",
                "GLM-4.5V",
                ModelTier::Premium,
                0.60,
                1.80,
                128_000,
                true,
                true,
                s("ZAI", "2026-09-21"),
            ),
            // Free-tier models: real $0 list prices, kept INACTIVE (see the
            // `seed_inactive_models` pass below) — a $0 row in the active table would
            // win every price sort and route all simple traffic onto heavily
            // rate-limited free endpoints.
            m(
                "zai/glm-4.7-flash",
                "zai",
                "GLM-4.7 Flash (free tier)",
                ModelTier::Cheap,
                0.0,
                0.0,
                128_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            m(
                "zai/glm-4.5-flash",
                "zai",
                "GLM-4.5 Flash (free tier)",
                ModelTier::Cheap,
                0.0,
                0.0,
                128_000,
                true,
                false,
                s("ZAI", "2026-09-21"),
            ),
            // ---------------- NVIDIA NIM ----------------
            // build.nvidia.com / docs.api.nvidia.com, 2026-09-21: NVIDIA publishes no
            // per-token prices anywhere official — production access runs on NVIDIA AI
            // Enterprise credits. Every row below keeps its last-known estimate purely
            // so historical records price, and is marked inactive in the pass below;
            // the router must never select a model whose real cost is unknowable.
            m(
                "nvidia/llama-3.1-nemotron-70b-instruct",
                "nvidia",
                "Llama 3.1 Nemotron 70B Instruct",
                ModelTier::Mid,
                0.70,
                0.80,
                131_072,
                true,
                false,
                "NVIDIA publishes no per-token NIM pricing (enterprise/credits model); \
                 estimate retained for history, checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "nvidia/llama-3.1-70b-instruct",
                "nvidia",
                "Llama 3.1 70B Instruct (NVIDIA)",
                ModelTier::Mid,
                0.70,
                0.80,
                131_072,
                true,
                false,
                "NVIDIA publishes no per-token NIM pricing (enterprise/credits model); \
                 estimate retained for history, checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "nvidia/llama-3.1-8b-instruct",
                "nvidia",
                "Llama 3.1 8B Instruct (NVIDIA)",
                ModelTier::Cheap,
                0.05,
                0.08,
                131_072,
                true,
                false,
                "NVIDIA publishes no per-token NIM pricing (enterprise/credits model); \
                 estimate retained for history, checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "nvidia/llama-3.1-405b-instruct",
                "nvidia",
                "Llama 3.1 405B Instruct (NVIDIA)",
                ModelTier::Frontier,
                2.50,
                2.50,
                131_072,
                true,
                false,
                "NVIDIA publishes no per-token NIM pricing (enterprise/credits model); \
                 estimate retained for history, checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "nvidia/llama-3.3-70b-instruct",
                "nvidia",
                "Llama 3.3 70B Instruct (NVIDIA)",
                ModelTier::Mid,
                0.70,
                0.80,
                131_072,
                true,
                false,
                "NVIDIA publishes no per-token NIM pricing (enterprise/credits model); \
                 estimate retained for history, checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "nvidia/deepseek-r1",
                "nvidia",
                "DeepSeek R1 (NVIDIA NIM)",
                ModelTier::Premium,
                1.50,
                4.00,
                131_072,
                true,
                false,
                "NVIDIA publishes no per-token NIM pricing (enterprise/credits model); \
                 estimate retained for history, checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "nvidia/deepseek-v3",
                "nvidia",
                "DeepSeek V3 (NVIDIA NIM)",
                ModelTier::Mid,
                0.70,
                0.90,
                131_072,
                true,
                false,
                "NVIDIA publishes no per-token NIM pricing (enterprise/credits model); \
                 estimate retained for history, checked 2026-09-21"
                    .to_string(),
            ),
            // ---------------- AWS Bedrock ----------------
            // aws.amazon.com/bedrock/pricing + the AWS bulk pricing feed (us-west-2,
            // standard on-demand) — re-verified 2026-09-21. Claude-on-Bedrock prices
            // match Anthropic direct (cross-checked against claude.com/pricing); the
            // cache pass below gives those rows Anthropic's cache rates. Nova cache
            // reads bill at 25% of input.
            m(
                "bedrock/claude-sonnet-4-6",
                "bedrock",
                "Claude Sonnet 4.6 (Bedrock)",
                ModelTier::Premium,
                3.00,
                15.00,
                1_000_000,
                true,
                true,
                s("Bedrock", "2026-09-21"),
            ),
            m(
                "bedrock/claude-haiku-4-5",
                "bedrock",
                "Claude Haiku 4.5 (Bedrock)",
                ModelTier::Mid,
                1.00,
                5.00,
                200_000,
                true,
                true,
                s("Bedrock", "2026-09-21"),
            ),
            m(
                "bedrock/claude-3-5-sonnet",
                "bedrock",
                "Claude 3.5 Sonnet (Bedrock)",
                ModelTier::Premium,
                3.00,
                15.00,
                200_000,
                true,
                true,
                "Superseded by Sonnet 4.5/4.6/5 on Bedrock — last public price \
                 retained, checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "bedrock/claude-3-5-haiku",
                "bedrock",
                "Claude 3.5 Haiku (Bedrock)",
                ModelTier::Cheap,
                0.80,
                4.00,
                200_000,
                true,
                true,
                "Superseded by Haiku 4.5 on Bedrock — last public price retained, \
                 checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "bedrock/amazon.nova-pro-v1:0",
                "bedrock",
                "Amazon Nova Pro",
                ModelTier::Mid,
                0.80,
                3.20,
                300_000,
                true,
                true,
                s("Bedrock", "2026-09-21"),
            ),
            m(
                "bedrock/amazon.nova-lite-v1:0",
                "bedrock",
                "Amazon Nova Lite",
                ModelTier::Cheap,
                0.06,
                0.24,
                300_000,
                true,
                true,
                s("Bedrock", "2026-09-21"),
            ),
            m(
                "bedrock/meta.llama3-3-70b-instruct-v1:0",
                "bedrock",
                "Llama 3.3 70B (Bedrock)",
                ModelTier::Mid,
                0.72,
                0.72,
                131_072,
                true,
                false,
                s("Bedrock", "2026-09-21"),
            ),
            // ---------------- MiniMax ----------------
            // platform.minimax.io/docs/guides/pricing-paygo — re-verified 2026-09-21.
            // The Text-01/abab generation is delisted; the current line is the M-series.
            // M3 bills $0.30/$1.20 up to 512k of prompt, then doubles to the $0.60/$2.40
            // list above that — modelled as a long-context tier in the pass below
            // (billing list, not the promo'd rate, past the threshold; a promo
            // withdrawal cannot silently under-bill). M3 cache reads bill at 20% of
            // input, writes at 125% (set in the cache pass).
            m(
                "minimax/MiniMax-M3",
                "minimax",
                "MiniMax M3",
                ModelTier::Mid,
                0.30,
                1.20,
                1_000_000,
                true,
                false,
                s("MiniMax", "2026-09-21"),
            ),
            m(
                "minimax/MiniMax-Text-01",
                "minimax",
                "MiniMax Text 01",
                ModelTier::Mid,
                0.20,
                1.10,
                1_000_000,
                true,
                false,
                "Delisted from MiniMax's current price sheet — last public price \
                 retained, checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "minimax/abab6.5s-chat",
                "minimax",
                "abab6.5s Chat",
                ModelTier::Mid,
                0.30,
                1.20,
                245_760,
                true,
                false,
                "Delisted from MiniMax's current price sheet — last public price \
                 retained, checked 2026-09-21"
                    .to_string(),
            ),
            // ---------------- xAI Grok ----------------
            // docs.x.ai/docs/models — re-verified 2026-09-21. The grok-2 generation is
            // gone from the lineup; the current family is grok-4.3/4.5/4.6. xAI bills
            // ALL tokens at a higher rate once the prompt reaches 200k — modelled as a
            // long-context tier in the pass below. Cache reads: 25% (4.6), 15% (4.5),
            // 16% (4.3) of input.
            m(
                "grok/grok-4.6",
                "grok",
                "Grok 4.6",
                ModelTier::Frontier,
                2.00,
                6.00,
                500_000,
                true,
                true,
                s("xAI", "2026-09-21"),
            ),
            m(
                "grok/grok-4.5",
                "grok",
                "Grok 4.5",
                ModelTier::Frontier,
                2.00,
                6.00,
                500_000,
                true,
                true,
                s("xAI", "2026-09-21"),
            ),
            m(
                "grok/grok-4.3",
                "grok",
                "Grok 4.3",
                ModelTier::Premium,
                1.25,
                2.50,
                1_000_000,
                true,
                true,
                s("xAI", "2026-09-21"),
            ),
            m(
                "grok/grok-2-latest",
                "grok",
                "Grok 2",
                ModelTier::Premium,
                2.00,
                10.00,
                131_072,
                true,
                true,
                "Absent from xAI's current model lineup — last public price retained, \
                 checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "grok/grok-2-vision-1212",
                "grok",
                "Grok 2 Vision",
                ModelTier::Premium,
                2.00,
                10.00,
                131_072,
                true,
                true,
                "Absent from xAI's current model lineup — last public price retained, \
                 checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "grok/grok-beta",
                "grok",
                "Grok Beta",
                ModelTier::Mid,
                5.00,
                15.00,
                131_072,
                true,
                false,
                "Absent from xAI's current model lineup — last public price retained, \
                 checked 2026-09-21"
                    .to_string(),
            ),
            // ---------------- Alibaba Qwen ----------------
            // alibabacloud.com/help/en/model-studio/billing-for-model-studio —
            // re-verified 2026-09-21 (Singapore region, USD). qwen3-max and the tiered
            // 3.x models are NOT seeded: their three-band context pricing does not fit
            // this table's single long-context tier, and seeding only the cheapest band
            // would under-bill every longer prompt. qwen2.5 open models are no longer
            // on the billing page. Cache reads bill at 10% of input, explicit cache
            // creation at 125% (set in the cache pass).
            m(
                "qwen/qwen-max",
                "qwen",
                "Qwen Max (legacy)",
                ModelTier::Frontier,
                1.60,
                6.40,
                32_768,
                true,
                false,
                "Legacy listing; corrected from a stale $2.40/$9.60 seed — current \
                 Singapore list $1.60/$6.40, checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "qwen/qwen-plus",
                "qwen",
                "Qwen Plus",
                ModelTier::Mid,
                0.40,
                1.20,
                131_072,
                true,
                false,
                s("DashScope", "2026-09-21"),
            ),
            m(
                "qwen/qwen-turbo",
                "qwen",
                "Qwen Turbo (deprecated)",
                ModelTier::Cheap,
                0.05,
                0.20,
                131_072,
                true,
                false,
                "Marked deprecated by Alibaba (qwen-flash recommended); corrected from \
                 a stale $0.10/$0.30 seed, checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "qwen/qwen-long",
                "qwen",
                "Qwen Long",
                ModelTier::Cheap,
                0.072,
                0.287,
                10_000_000,
                true,
                false,
                "Billed only in the Beijing region — Singapore list unavailable, \
                 checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "qwen/qwen2.5-72b-instruct",
                "qwen",
                "Qwen 2.5 72B Instruct",
                ModelTier::Mid,
                0.40,
                1.20,
                131_072,
                true,
                false,
                "No longer on the Model Studio billing page — last public price \
                 retained, checked 2026-09-21"
                    .to_string(),
            ),
            m(
                "qwen/qwen2.5-coder-32b-instruct",
                "qwen",
                "Qwen 2.5 Coder 32B Instruct",
                ModelTier::Cheap,
                0.20,
                0.60,
                131_072,
                true,
                false,
                "No longer on the Model Studio billing page — last public price \
                 retained, checked 2026-09-21"
                    .to_string(),
            ),
            // ---------------- Mistral ----------------
            // docs.mistral.ai/getting-started/models — re-verified 2026-09-21. The
            // floating `-latest` aliases are gone from the seed: they silently repoint
            // a price to whatever Mistral ships next, so every active row is pinned to
            // a dated version id (the old ids live on as aliases below).
            m(
                "mistral/codestral-2508",
                "mistral",
                "Codestral 2508",
                ModelTier::Mid,
                0.30,
                0.90,
                256_000,
                true,
                false,
                s("Mistral", "2026-09-21"),
            ),
        ];

        // ---- Prompt-cache and long-context rates ------------------------------------
        //
        // Applied here rather than as ten more positional arguments on `m()`, which is
        // already at the limit of what a reader can follow.
        //
        // Cache rates are *proportions* of each model's own input rate, not absolute
        // prices, which is why one arm covers a whole provider and why a base-rate change
        // cannot leave the cache rate stale behind it.
        let mut models: Vec<ModelPricing> = models
            .into_iter()
            .map(|mut model| {
                // An embedding model has no prompt cache regardless of provider.
                if model.model_id.contains("embed") {
                    model.cache = CachePricing::none();
                } else {
                    model.cache = cache_rates_for(&model);
                }
                long_context_tier_for(model)
            })
            .collect();

        // ---- Retire the dead rows still seeded above --------------------------------
        //
        // Each of these keeps its last-public price with a dated source so a
        // historical usage record can still be priced, but the router must never
        // select one: the model is free-tier (a $0 row would win every price sort),
        // enterprise-only, delisted, or discontinued. Mirrored in the database by
        // the same-flavoured UPDATE in scripts/seed.sql.
        const RETIRED_SEED_IDS: &[&str] = &[
            // Z.ai free-tier models: $0 list prices. Active they would win every
            // cheapness sort and route real traffic onto rate-limited free endpoints,
            // and $0 makes the savings math degenerate.
            "zai/glm-4.7-flash",
            "zai/glm-4.5-flash",
            // Groq moved the public llama-3.x models behind Enterprise plans.
            "groq/llama-3.3-70b-versatile",
            "groq/llama-3.1-8b-instant",
            // Moonshot discontinued the kimi-k2 generation on 2026-05-25.
            "moonshot/kimi-k2",
            // NVIDIA publishes no per-token NIM pricing at all.
            "nvidia/llama-3.1-nemotron-70b-instruct",
            "nvidia/llama-3.1-70b-instruct",
            "nvidia/llama-3.1-8b-instruct",
            "nvidia/llama-3.1-405b-instruct",
            "nvidia/llama-3.3-70b-instruct",
            "nvidia/deepseek-r1",
            "nvidia/deepseek-v3",
            // Superseded on Bedrock by Claude Sonnet 4.6 / Haiku 4.5.
            "bedrock/claude-3-5-sonnet",
            "bedrock/claude-3-5-haiku",
            // Delisted from MiniMax's price sheet.
            "minimax/MiniMax-Text-01",
            "minimax/abab6.5s-chat",
            // Absent from xAI's current lineup.
            "grok/grok-2-latest",
            "grok/grok-2-vision-1212",
            "grok/grok-beta",
            // Off Alibaba's Model Studio billing page.
            "qwen/qwen2.5-72b-instruct",
            "qwen/qwen2.5-coder-32b-instruct",
        ];
        for model in &mut models {
            if RETIRED_SEED_IDS.contains(&model.model_id.as_str()) {
                model.is_active = false;
            }
        }

        let mut table = PricingTable::from_models(models);

        // Retired and deprecated models. Retained but INACTIVE, so a historical usage
        // record can still be priced while the router will never select one.
        for retired in [
            m(
                "anthropic/claude-opus-4-1",
                "anthropic",
                "Claude Opus 4.1 (retired)",
                ModelTier::Frontier,
                15.00,
                75.00,
                200_000,
                true,
                true,
                s("Anthropic", "2026-08-21"),
            ),
            m(
                "anthropic/claude-3-5-haiku",
                "anthropic",
                "Claude 3.5 Haiku (retired)",
                ModelTier::Cheap,
                0.80,
                4.00,
                200_000,
                true,
                true,
                s("Anthropic", "2026-08-21"),
            ),
            m(
                "google/gemini-2.0-flash",
                "google",
                "Gemini 2.0 Flash (deprecated)",
                ModelTier::Cheap,
                0.10,
                0.40,
                1_048_576,
                true,
                true,
                s("Google", "2026-08-21"),
            ),
            // A later commit added these to the provider adapter's accepted-model list
            // (providers/google.rs) without a matching pricing entry. Every cost lookup
            // in the pipeline does `.unwrap_or(MicroCents::ZERO)` on a miss, so leaving
            // these unpriced meant a real request served by either one would be metered
            // at exactly $0 — understating a customer's baseline cost if requested, and
            // silently under-counting spend against their budget if ever served. Retired
            // rather than active: Google has moved traffic to the 2.x/3.x lineup, and
            // these exist so a historical or backward-compatible request can still be
            // priced, not so the router selects them. UNVERIFIED rather than a
            // remembered number, per this table's own rule that a price is only marked
            // sourced once checked against the provider's current page.
            m(
                "google/gemini-1.5-flash",
                "google",
                "Gemini 1.5 Flash (retired)",
                ModelTier::Cheap,
                0.075,
                0.30,
                1_048_576,
                true,
                true,
                UNVERIFIED.to_string(),
            ),
            m(
                "google/gemini-1.5-pro",
                "google",
                "Gemini 1.5 Pro (retired)",
                ModelTier::Mid,
                1.25,
                5.00,
                2_097_152,
                true,
                true,
                UNVERIFIED.to_string(),
            ),
        ] {
            table.insert(ModelPricing {
                is_active: false,
                ..retired
            });
        }

        // Aliases callers actually send.
        table.register_default_aliases();
        table
    }
}

/// Where the currently-loaded [`PricingTable`] came from.
///
/// Purely informational — nothing branches on it — but it is the difference between an
/// admin console that can say "this is the seed data, nobody has verified a real price
/// yet" and one that can only say a model id and a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PricingSource {
    /// Loaded from the `model_pricing` table.
    Database,
    /// No database configured, or the table was empty: serving the hardcoded
    /// development bootstrap in this file instead.
    SeedFallback,
}

impl PricingSource {
    pub fn as_str(self) -> &'static str {
        match self {
            PricingSource::Database => "database",
            PricingSource::SeedFallback => "seed_fallback",
        }
    }
}

/// Models the router must not choose, which the code seed still lists as active.
///
/// * Vertex AI lists `gemini-2.5-pro`, `-flash` and `-flash-lite` as retired on 2026-10-20.
/// * Google AI Studio still serves them, but only to projects that used them before: a new
///   project gets `404 This model … is no longer available to new users` (live QA on the
///   deployment, 2026-10-25, LQ-004). The router picked them for cheap traffic and failed
///   every time.
///
/// They stay in the live table **inactive**: still priced, so a historical record or an
/// explicit request from an account that can reach them is billed correctly, but never
/// selected by routing. Migration 0026 deactivates their database rows.
pub const RETIRED_MODEL_IDS: &[&str] = &[
    "google/gemini-2.5-flash",
    "gemini-2.5-flash",
    "google/gemini-2.5-flash-lite",
    "gemini-2.5-flash-lite",
    "google/gemini-2.5-pro",
    "gemini-2.5-pro",
    "vertex/gemini-2.5-flash",
    "vertex/gemini-2.5-flash-lite",
    "vertex/gemini-2.5-pro",
];

/// The live table's models: every current database row (active or not), plus the seed
/// models the database has never heard of.
///
/// `models` must include the database's **inactive** rows ([`crate::db::repo::load_pricing`]
/// returns them). The loaders used to pass only active rows, so a model deactivated in the
/// database looked unknown and came straight back from the seed as active (audit A-029).
/// Retired models are kept but forced inactive, never dropped: dropping one made it an
/// unpriced passthrough metered at $0.
pub fn merge_with_seed(mut models: Vec<ModelPricing>) -> Vec<ModelPricing> {
    let known: std::collections::HashSet<String> =
        models.iter().map(|m| m.model_id.clone()).collect();
    let seed = PricingTable::with_seed_data();
    let mut seed_models: Vec<&ModelPricing> = seed.by_canonical.values().collect();
    // Deterministic order, so the first-claim rule for bare aliases always gives
    // `gemini-2.5-flash` to google/ rather than vertex/.
    seed_models.sort_by(|a, b| a.model_id.cmp(&b.model_id));
    for seed_model in seed_models {
        if !known.contains(&seed_model.model_id) {
            models.push(seed_model.clone());
        }
    }
    for model in models.iter_mut() {
        if RETIRED_MODEL_IDS.contains(&model.model_id.as_str()) {
            model.is_active = false;
        }
    }
    models
}

/// A pricing table plus when and where it was loaded from.
///
/// [`AppState::pricing`](crate::AppState::pricing) hands out the `table` alone for the
/// hot path, where nothing needs the metadata. This full snapshot exists for the two
/// places that do: the admin console's staleness banner, and the periodic refresh worker
/// deciding whether a reload actually changed anything.
#[derive(Debug, Clone)]
pub struct PricingSnapshot {
    pub table: Arc<PricingTable>,
    pub loaded_at: DateTime<Utc>,
    pub source: PricingSource,
}

impl PricingSnapshot {
    /// The development bootstrap: seed data, timestamped now.
    pub fn seed() -> PricingSnapshot {
        PricingSnapshot {
            table: Arc::new(PricingTable::with_seed_data()),
            loaded_at: Utc::now(),
            source: PricingSource::SeedFallback,
        }
    }

    /// Wrap an already-built table, timestamped now, tagged as database-sourced.
    ///
    /// For call sites building a specific, hand-assembled table rather than loading
    /// either real source — `PricingSource::Database` is the more honest tag for those
    /// than `SeedFallback`, since a hand-built table (a test fixture, a mock-provider-only
    /// table) is standing in for "known, deliberately chosen data", not "nobody has
    /// checked this yet".
    pub fn from_table(table: PricingTable) -> PricingSnapshot {
        PricingSnapshot {
            table: Arc::new(table),
            loaded_at: Utc::now(),
            source: PricingSource::Database,
        }
    }
}

/// Converts one `model_pricing` row into the in-memory pricing shape.
///
/// The one place this conversion happens, so the periodic refresh worker and the
/// once-at-startup load in `main.rs` cannot drift apart from each other.
impl From<crate::db::repo::PricingRow> for ModelPricing {
    fn from(row: crate::db::repo::PricingRow) -> ModelPricing {
        ModelPricing {
            model_id: row.model_id,
            provider: row.provider,
            display_name: row.display_name,
            tier: ModelTier::parse(&row.tier),
            input_per_mtok: MicroCents(row.input_cost_per_mtok_mc),
            output_per_mtok: MicroCents(row.output_cost_per_mtok_mc),
            context_window: row.context_window.max(0) as u32,
            supports_tools: row.supports_tools,
            supports_vision: row.supports_vision,
            supports_chat: row.supports_chat,
            is_active: row.is_active,
            source: row.source,
            cache: CachePricing {
                read_bp: row.cache_read_bp.max(0) as u32,
                write_bp: row.cache_write_bp.max(0) as u32,
            },
            // All three columns or none — the database CHECK enforces it, and this
            // mirrors that so a partially-populated row degrades to flat pricing rather
            // than to a tier priced at zero.
            long_context: match (
                row.long_context_threshold_tokens,
                row.long_context_input_per_mtok_mc,
                row.long_context_output_per_mtok_mc,
            ) {
                (Some(threshold), Some(input), Some(output)) if threshold > 0 => {
                    Some(LongContextTier {
                        threshold_tokens: threshold as u64,
                        input_per_mtok: MicroCents(input),
                        output_per_mtok: MicroCents(output),
                    })
                }
                _ => None,
            },
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn m(
    id: &str,
    provider: &str,
    display: &str,
    tier: ModelTier,
    input_usd_per_mtok: f64,
    output_usd_per_mtok: f64,
    context_window: u32,
    supports_tools: bool,
    supports_vision: bool,
    source: String,
) -> ModelPricing {
    ModelPricing {
        model_id: id.to_string(),
        provider: provider.to_string(),
        display_name: display.to_string(),
        tier,
        input_per_mtok: MicroCents::from_usd_per_mtok(input_usd_per_mtok),
        output_per_mtok: MicroCents::from_usd_per_mtok(output_usd_per_mtok),
        context_window,
        supports_tools,
        supports_vision,
        // Every seeded model serves chat except the embedding models, which are corrected
        // below. Detecting by name is what `cheapest_embedding_model` already does; the
        // field makes the property explicit rather than re-deriving it at every call site.
        supports_chat: !id.contains("embed"),
        is_active: true,
        source,
        // Conservative by default: no prompt-cache discount unless a row opts in below.
        // Getting this wrong in the generous direction under-bills silently, so the
        // default is the one that cannot.
        cache: CachePricing::none(),
        long_context: None,
    }
}

/// Attach a long-context tier to a seed row.
fn with_long_context(
    model: ModelPricing,
    threshold_tokens: u64,
    input_usd_per_mtok: f64,
    output_usd_per_mtok: f64,
) -> ModelPricing {
    ModelPricing {
        long_context: Some(LongContextTier {
            threshold_tokens,
            input_per_mtok: MicroCents::from_usd_per_mtok(input_usd_per_mtok),
            output_per_mtok: MicroCents::from_usd_per_mtok(output_usd_per_mtok),
        }),
        ..model
    }
}

/// The prompt-cache rates a seed row carries, in basis points of its own input rate.
///
/// Every published cache policy among the providers this platform serves, as of the
/// dates in the arms. Where a provider's published rate is not an exact number of
/// basis points it is rounded **up** — rounding a cache discount down over-states our
/// cost estimate, never under-bills a customer. The fallback is
/// [`CachePricing::none`]: bill cached tokens at the full input rate, which is the
/// correct behaviour for a model with no cache and the conservative default for one
/// whose rates we have not verified.
///
/// When a provider changes its cache policy, change the arm here and the mirroring
/// `cache_read_bp` / `cache_write_bp` columns in `scripts/seed.sql` together.
fn cache_rates_for(model: &ModelPricing) -> CachePricing {
    let bare = model
        .model_id
        .split_once('/')
        .map(|(_, bare)| bare)
        .unwrap_or(&model.model_id);
    match model.provider.as_str() {
        // Anthropic: reads at 10% of input, writes at 125% (the cost of populating a
        // five-minute cache entry). Fable 5.1 introduced a cheaper read class at 2.5%,
        // which no other model in the family has. Verified 2026-09-21.
        "anthropic" => {
            if bare == "claude-fable-5-1" {
                CachePricing {
                    read_bp: 250,
                    write_bp: 12_500,
                }
            } else {
                CachePricing::anthropic()
            }
        }
        // OpenAI charges nothing to write the cache anywhere. Reads: gpt-5 family at
        // 10% of input, gpt-4o family at 50%, everything else (gpt-4.1, o3, o4-mini)
        // at 25%. Verified 2026-09-21.
        "openai" => {
            let read_bp = if bare.starts_with("gpt-5") {
                1_000
            } else if bare.starts_with("gpt-4o") {
                5_000
            } else {
                2_500
            };
            CachePricing {
                read_bp,
                write_bp: 10_000,
            }
        }
        // Google AI Studio and Vertex bill identically: implicit cache reads at 10% of
        // input, no separate write charge. (Previously seeded at 25% — a stale figure
        // that over-billed every cached token two and a half times.) Verified
        // 2026-09-21.
        "google" | "vertex" => CachePricing {
            read_bp: 1_000,
            write_bp: 10_000,
        },
        // Z.ai GLM: implicit cache reads at 20% of input, no separate write charge.
        // glm-5.3's published 18.57% is rounded up to this single provider-wide rate —
        // exactness would buy a fraction of a percent while multiplying the arms to
        // keep in sync. Verified 2026-09-21.
        "zai" => CachePricing {
            read_bp: 2_000,
            write_bp: 10_000,
        },
        // DeepSeek's context disk-cache reads at 10% (V4.x flash) and a third of input
        // rounded up (V4-pro). Verified 2026-09-21.
        "deepseek" => CachePricing {
            read_bp: if bare.contains("pro") { 334 } else { 200 },
            write_bp: 10_000,
        },
        // Moonshot Kimi: reads at 10% of input (20% on the coding model), and an
        // explicit cache write costs the full input rate. Verified 2026-09-21.
        "moonshot" => CachePricing {
            read_bp: if bare.starts_with("kimi-k2.7") {
                2_000
            } else {
                1_000
            },
            write_bp: 10_000,
        },
        // Alibaba Qwen (Model Studio): implicit cache reads at 10% of input; an
        // *explicit* cache write bills at 125%, same shape as Anthropic's.
        // Verified 2026-09-21.
        "qwen" => CachePricing {
            read_bp: 1_000,
            write_bp: 12_500,
        },
        // xAI Grok: no write charge; reads at 25% (4.6), 15% (4.5) and 16% (4.3) of
        // input, each rounded up where the published figure is not a whole number of
        // basis points. Older grok rows bill cached tokens at full price — the
        // conservative default. Verified 2026-09-21.
        "grok" => {
            let read_bp = if bare.starts_with("grok-4.6") {
                2_500
            } else if bare.starts_with("grok-4.5") {
                1_500
            } else if bare.starts_with("grok-4.3") {
                1_600
            } else {
                10_000
            };
            CachePricing {
                read_bp,
                write_bp: 10_000,
            }
        }
        // MiniMax M3: reads at 20% of input, writes at 125%. Verified 2026-09-21.
        "minimax" => CachePricing {
            read_bp: 2_000,
            write_bp: 12_500,
        },
        // Bedrock bills cache through the underlying model family: Nova at a quarter
        // of input with no write charge, hosted Claude at Anthropic's rates. The
        // Bedrock-hosted Llama has no documented cache. Verified 2026-09-21.
        "bedrock" => {
            if bare.starts_with("amazon.nova") {
                CachePricing {
                    read_bp: 2_500,
                    write_bp: 10_000,
                }
            } else if bare.starts_with("anthropic.") {
                CachePricing::anthropic()
            } else {
                CachePricing::none()
            }
        }
        // Mistral and Groq publish no prompt-cache billing this platform can verify,
        // and NVIDIA's NIM models have no per-token pricing at all. Full rate.
        _ => CachePricing::none(),
    }
}

/// The long-context second pricing band a seed row carries, if its model has one.
///
/// The models here all publish two rates: a headline rate for prompts up to a
/// threshold, and a higher rate for the *whole* prompt once it crosses it — Google and
/// xAI bill this way, against context windows several times the threshold. A flat
/// price under-bills every long-context request on a model sold specifically for long
/// context, so each row here carries its real second band.
fn long_context_tier_for(model: ModelPricing) -> ModelPricing {
    let bare = model
        .model_id
        .split_once('/')
        .map(|(_, bare)| bare)
        .unwrap_or(&model.model_id);
    match (model.provider.as_str(), bare) {
        // Gemini Pro tiers double in price past 200k: 2.5 Pro to $2.50/$15.00, 3.1 Pro
        // Preview to $4.00/$18.00. Verified 2026-09-21.
        ("google" | "vertex", "gemini-2.5-pro") => with_long_context(model, 200_000, 2.50, 15.00),
        ("google" | "vertex", "gemini-3.1-pro-preview") => {
            with_long_context(model, 200_000, 4.00, 18.00)
        }
        // xAI bills ALL tokens at the higher band once the prompt reaches 200k.
        // 4.6/4.5: $4.00/$12.00; 4.3: $2.50/$5.00. Verified 2026-09-21.
        ("grok", "grok-4.6" | "grok-4.5") => with_long_context(model, 200_000, 4.00, 12.00),
        ("grok", "grok-4.3") => with_long_context(model, 200_000, 2.50, 5.00),
        // MiniMax M3 doubles past 512k of prompt: $0.60/$2.40 is the *list* rate, kept
        // rather than the promo'd effective rate so a promo withdrawal cannot silently
        // under-bill. Verified 2026-09-21.
        ("minimax", "MiniMax-M3") => with_long_context(model, 524_288, 0.60, 2.40),
        _ => model,
    }
}

/// Strip a trailing `-YYYY-MM-DD` snapshot suffix, if present.
fn strip_date_suffix(name: &str) -> Option<&str> {
    let bytes = name.as_bytes();
    if bytes.len() < 11 {
        return None;
    }
    let (base, suffix) = name.split_at(bytes.len() - 11);
    let mut chars = suffix.chars();
    if chars.next() != Some('-') {
        return None;
    }
    let digits: Vec<char> = chars.collect();
    // Expect DDDD-DD-DD.
    let shape_ok = digits.len() == 10
        && digits[0..4].iter().all(|c| c.is_ascii_digit())
        && digits[4] == '-'
        && digits[5..7].iter().all(|c| c.is_ascii_digit())
        && digits[7] == '-'
        && digits[8..10].iter().all(|c| c.is_ascii_digit());
    shape_ok.then_some(base)
}

/// Match a model ID against an allowlist pattern.
///
/// Supports exact canonical matches (`anthropic/claude-3-5-sonnet`), exact bare matches (`claude-3-5-sonnet`),
/// provider wildcards (`anthropic/*`), and provider shortcuts (`anthropic`).
pub fn is_model_in_allowed_list(model_id: &str, allowed: &[String]) -> bool {
    allowed.iter().any(|a| {
        let a = a.trim();
        if a == "*" || a == model_id {
            return true;
        }
        if let Some(prefix) = a.strip_suffix("/*") {
            if model_id.starts_with(&format!("{prefix}/")) {
                return true;
            }
        }
        if let Some((provider, bare)) = model_id.split_once('/') {
            if a == provider || a == bare {
                return true;
            }
        }
        if let Some((_req_prov, req_bare)) = a.split_once('/') {
            if req_bare == model_id {
                return true;
            }
        }
        false
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> PricingTable {
        PricingTable::with_seed_data()
    }

    #[test]
    fn a029_a_model_deactivated_in_the_database_stays_inactive_and_priced() {
        // The database holds gpt-4o-mini as an inactive row and gpt-4o as an active one.
        let mut mini = table().get("openai/gpt-4o-mini").expect("seeded").clone();
        mini.is_active = false;
        let gpt_4o = table().get("openai/gpt-4o").expect("seeded").clone();

        let merged = PricingTable::from_models(merge_with_seed(vec![mini, gpt_4o]));

        let mini = merged.get("openai/gpt-4o-mini").expect("still priced");
        assert!(
            !mini.is_active,
            "the seed must not revive a deactivated model"
        );
        assert!(
            !merged.all().any(|m| m.model_id == "openai/gpt-4o-mini"),
            "never routable"
        );
        assert!(merged.all().any(|m| m.model_id == "openai/gpt-4o"));
        // A seed model the database has never heard of is still added.
        assert!(merged
            .all()
            .any(|m| m.model_id == "anthropic/claude-sonnet-4-5"));
    }

    #[test]
    fn lq004_retired_models_stay_priced_but_are_never_routed() {
        let retired_db_row = table()
            .get("google/gemini-2.5-flash")
            .expect("seeded")
            .clone();
        for merged in [
            merge_with_seed(Vec::new()),
            merge_with_seed(vec![retired_db_row]),
        ] {
            let merged = PricingTable::from_models(merged);
            for retired in RETIRED_MODEL_IDS.iter().filter(|id| id.contains('/')) {
                let model = merged
                    .get(retired)
                    .unwrap_or_else(|| panic!("{retired} must stay priced"));
                assert!(!model.is_active, "{retired} must not be routable");
                assert!(
                    model.input_per_mtok.as_i64() > 0,
                    "{retired} keeps its price"
                );
                assert!(!merged.all().any(|m| m.model_id == *retired));
            }
            // The bare name keeps pointing at Google's row, not Vertex's.
            assert_eq!(
                merged.get("gemini-2.5-flash").map(|m| m.model_id.as_str()),
                Some("google/gemini-2.5-flash")
            );
            assert!(merged.all().any(|m| m.model_id == "openai/gpt-4o-mini"));
        }
    }

    // ---------------------------------------------------------------------------
    // Prompt-cache and long-context pricing.
    //
    // The gap these close was the largest metering-accuracy finding of the enterprise
    // readiness audit, and it was invisible in both directions at once: Anthropic reports
    // cache tokens additively (so reading only `input_tokens` under-counted) while OpenAI
    // folds them into `prompt_tokens` (so reading it whole over-counted). Every test below
    // pins one half of that.
    // ---------------------------------------------------------------------------

    #[test]
    fn an_anthropic_cache_read_costs_a_tenth_of_full_input() {
        let t = table();
        let model = t.get("anthropic/claude-sonnet-5").expect("seeded");

        let all_fresh = crate::types::TokenUsage {
            input_tokens: 10_000,
            output_tokens: 0,
            ..Default::default()
        };
        let all_cached = crate::types::TokenUsage {
            input_tokens: 0,
            cached_input_tokens: 10_000,
            output_tokens: 0,
            ..Default::default()
        };

        let fresh = model.cost_of(&all_fresh).as_i64();
        let cached = model.cost_of(&all_cached).as_i64();
        assert_eq!(
            cached * 10,
            fresh,
            "a cache read bills at 10% of the input rate"
        );
    }

    #[test]
    fn an_anthropic_cache_write_costs_a_premium() {
        // Writing to the cache is *more* expensive than a fresh token, not less. Treating
        // a cache write as ordinary input under-bills by 25% of the write.
        let t = table();
        let model = t.get("anthropic/claude-sonnet-5").expect("seeded");

        let fresh = model
            .cost_of(&crate::types::TokenUsage {
                input_tokens: 10_000,
                ..Default::default()
            })
            .as_i64();
        let written = model
            .cost_of(&crate::types::TokenUsage {
                cache_write_tokens: 10_000,
                ..Default::default()
            })
            .as_i64();

        assert!(written > fresh, "a cache write costs more than fresh input");
        assert_eq!(written * 100, fresh * 125);
    }

    #[test]
    fn openai_cache_reads_follow_each_family_published_rate() {
        // OpenAI publishes a different cache-read rate per family: gpt-5 at 10% of
        // input, gpt-4o at 50%, and the rest (gpt-4.1, o3, o4-mini) at 25% — with no
        // write charge anywhere. Pinned per family, because a silent change to one of
        // the three is a billing change, not "some OpenAI number moved". (The single
        // quarter-rate this test used to assert was correct only for the second
        // family.)
        let t = table();
        let ratio = |id: &str| {
            let model = t.get(id).expect("seeded");
            let fresh = model
                .cost_of(&crate::types::TokenUsage {
                    input_tokens: 10_000,
                    ..Default::default()
                })
                .as_i64();
            let cached = model
                .cost_of(&crate::types::TokenUsage {
                    cached_input_tokens: 10_000,
                    ..Default::default()
                })
                .as_i64();
            (cached, fresh)
        };

        let (cached, fresh) = ratio("openai/gpt-5");
        assert_eq!(cached * 10, fresh, "gpt-5 reads its cache at 10% of input");
        let (cached, fresh) = ratio("openai/gpt-4o");
        assert_eq!(cached * 2, fresh, "gpt-4o reads its cache at 50% of input");
        let (cached, fresh) = ratio("openai/gpt-4.1");
        assert_eq!(cached * 4, fresh, "gpt-4.1 reads its cache at 25% of input");
    }

    #[test]
    fn a_model_with_no_prompt_cache_bills_cached_tokens_at_full_rate() {
        // The conservative default. A provider whose cache rates nobody has verified must
        // not silently receive a discount — that direction under-bills, which is the one
        // that loses money without anyone noticing.
        let t = table();
        let model = t.get("mistral/mistral-large-latest").expect("seeded");

        let fresh = model
            .cost_of(&crate::types::TokenUsage {
                input_tokens: 10_000,
                ..Default::default()
            })
            .as_i64();
        let cached = model
            .cost_of(&crate::types::TokenUsage {
                cached_input_tokens: 10_000,
                ..Default::default()
            })
            .as_i64();

        assert_eq!(cached, fresh);
    }

    #[test]
    fn gemini_two_five_pro_charges_more_past_two_hundred_thousand_tokens() {
        // The tier that did not exist. Gemini 2.5 Pro doubles its input rate past 200k
        // against a 1,048,576-token window, so a flat price under-bills exactly the
        // long-context requests the model is sold for.
        let t = table();
        let model = t.get("google/gemini-2.5-pro").expect("seeded");

        let per_token_below = model
            .cost_of(&crate::types::TokenUsage {
                input_tokens: 199_999,
                ..Default::default()
            })
            .as_i64() as f64
            / 199_999.0;
        let per_token_above = model
            .cost_of(&crate::types::TokenUsage {
                input_tokens: 200_000,
                ..Default::default()
            })
            .as_i64() as f64
            / 200_000.0;

        assert!(
            per_token_above > per_token_below * 1.9,
            "past the threshold the input rate roughly doubles: {per_token_below} -> \
             {per_token_above}"
        );
    }

    #[test]
    fn the_long_context_threshold_counts_every_input_class() {
        // A prompt that is 190k cached plus 20k fresh is a 210k prompt. Counting only the
        // fresh tokens would let a heavily-cached long-context request slip under the
        // threshold and be billed at the base rate.
        let t = table();
        let model = t.get("google/gemini-2.5-pro").expect("seeded");

        let (base_in, _) = model.rates_for(100_000);
        let (tiered_in, _) = model.rates_for(210_000);
        assert!(tiered_in > base_in);

        let usage = crate::types::TokenUsage {
            input_tokens: 20_000,
            cached_input_tokens: 190_000,
            ..Default::default()
        };
        let (applied, _) = model.rates_for(usage.total_input());
        assert_eq!(applied, tiered_in, "210k total input is past the threshold");
    }

    #[test]
    fn a_flat_priced_model_has_no_second_tier() {
        let t = table();
        let model = t.get("openai/gpt-4o").expect("seeded");
        let (small_in, small_out) = model.rates_for(1_000);
        let (huge_in, huge_out) = model.rates_for(10_000_000);
        assert_eq!((small_in, small_out), (huge_in, huge_out));
    }

    #[test]
    fn cost_and_cost_of_agree_when_nothing_is_cached() {
        // `cost` is the two-argument form many callers still use. It must remain exactly
        // equivalent to `cost_of` for a request with no cached tokens, or the projection
        // used by the budget check would disagree with the figure that reaches the invoice.
        let t = table();
        for model in t.all() {
            let via_cost = model.cost(1_234, 567);
            let via_cost_of = model.cost_of(&crate::types::TokenUsage {
                input_tokens: 1_234,
                output_tokens: 567,
                ..Default::default()
            });
            assert_eq!(via_cost, via_cost_of, "{} disagrees", model.model_id);
        }
    }

    #[test]
    fn no_seeded_model_gives_a_cache_discount_it_cannot_justify() {
        // A guard against a future edit adding a discount to a provider that has no
        // verified, published cache rates. Only the provider families whose rates are
        // checked and dated in `cache_rates_for` may deviate from full price.
        for model in table().all() {
            let discounted = model.cache != CachePricing::none();
            if discounted {
                assert!(
                    matches!(
                        model.provider.as_str(),
                        "anthropic"
                            | "openai"
                            | "google"
                            | "vertex"
                            | "zai"
                            | "deepseek"
                            | "moonshot"
                            | "qwen"
                            | "grok"
                            | "minimax"
                            | "bedrock"
                    ),
                    "{} discounts cached tokens but its provider has no verified cache \
                     rates",
                    model.model_id
                );
            }
        }
    }

    #[test]
    fn seed_data_is_populated_and_active() {
        let t = table();
        assert!(
            t.len() >= 20,
            "Phase 0 requires at least 20 seeded models, got {}",
            t.len()
        );
        assert!(t.all().count() >= 20);
        assert!(!t.is_empty());
    }

    #[test]
    fn every_seeded_price_has_dated_provenance() {
        // Part 13 item 8: every cost number traceable to a dated source. Asserting an
        // actual YYYY-MM-DD rather than a keyword, so a source that merely *sounds*
        // authoritative without saying when it was checked still fails.
        for m in table().all() {
            assert!(!m.source.is_empty(), "{} has no source", m.model_id);

            let has_date = m.source.split_whitespace().any(|word| {
                let bytes = word.as_bytes();
                bytes.len() == 10
                    && bytes[4] == b'-'
                    && bytes[7] == b'-'
                    && word.chars().filter(|c| c.is_ascii_digit()).count() == 8
            });
            let flagged_unverified = m.source.contains("UNVERIFIED");

            assert!(
                has_date || flagged_unverified,
                "{} has neither a date nor an UNVERIFIED marker: {}",
                m.model_id,
                m.source
            );
        }
    }

    #[test]
    fn unverified_prices_are_findable() {
        // The runbook and the admin console both locate outstanding rows by this marker.
        // Once all prices are verified against published provider price sheets,
        // no active unverified rows should remain.
        let t = table();
        let unverified: Vec<&str> = t
            .all()
            .filter(|m| m.source.contains(UNVERIFIED))
            .map(|m| m.model_id.as_str())
            .collect();

        assert_eq!(
            unverified.len(),
            0,
            "expected 0 unverified rows after full verification, found: {unverified:?}"
        );
    }

    #[test]
    fn retired_models_are_priced_but_never_routed_to() {
        // A historical usage record must still price correctly, but the router must not
        // select a model the provider has withdrawn.
        let t = table();

        // Still resolvable and priceable.
        assert!(t.get("anthropic/claude-opus-4-1").is_some());
        assert!(t.cost("anthropic/claude-opus-4-1", 1_000, 500).is_some());

        // But absent from the active set the router draws candidates from.
        assert!(
            !t.all().any(|m| m.model_id == "anthropic/claude-opus-4-1"),
            "a retired model appeared in the active set"
        );
        for candidate in t.cheaper_alternatives("openai/gpt-5", Requirements::default()) {
            assert!(candidate.is_active, "{} is retired", candidate.model_id);
        }
    }

    #[test]
    fn a_newer_cheaper_model_wins_over_its_predecessor() {
        // Sonnet 5 ($2/$10) is cheaper than Sonnet 4.5 ($3/$15). Keeping the table current
        // is what turns that into a real saving, so it is worth asserting directly.
        let t = table();
        let sonnet_5 = t.get("anthropic/claude-sonnet-5").expect("sonnet 5");
        let sonnet_45 = t.get("anthropic/claude-sonnet-4-5").expect("sonnet 4.5");

        assert!(sonnet_5.blended_per_mtok() < sonnet_45.blended_per_mtok());

        let alternatives =
            t.cheaper_alternatives("anthropic/claude-sonnet-4-5", Requirements::default());
        assert!(
            alternatives
                .iter()
                .any(|m| m.model_id == "anthropic/claude-sonnet-5"),
            "Sonnet 5 should be offered as a cheaper alternative to Sonnet 4.5"
        );
    }

    #[test]
    fn renamed_provider_models_still_resolve_through_aliases() {
        // DeepSeek renamed its entire lineup. An existing integration sending the old
        // name must keep working rather than failing with an unknown model.
        //
        // 2026-09-10: V4.1-Flash replaced V4-Flash as the default DeepSeek chat model.
        // deepseek-chat now resolves to v4.1-flash; the old v4-flash bare name also
        // redirects there so integrations sending either name get the current model.
        let t = table();
        assert_eq!(
            t.resolve("deepseek-chat"),
            Some("deepseek/deepseek-v4.1-flash"),
            "deepseek-chat should resolve to the current v4.1-flash"
        );
        assert_eq!(
            t.resolve("deepseek-v4-flash"),
            Some("deepseek/deepseek-v4.1-flash"),
            "old v4-flash bare alias should redirect to v4.1-flash"
        );
        assert_eq!(
            t.resolve("deepseek-reasoner"),
            Some("deepseek/deepseek-v4-pro")
        );
    }

    #[test]
    fn every_model_id_is_provider_qualified() {
        for m in table().all() {
            assert!(
                m.model_id.contains('/'),
                "{} is not provider-qualified",
                m.model_id
            );
            assert!(
                m.model_id.starts_with(&format!("{}/", m.provider)),
                "{}",
                m.model_id
            );
        }
    }

    #[test]
    fn output_is_never_cheaper_than_input_for_chat_models() {
        // A sanity check on data entry: every chat provider charges more for output.
        // Embeddings have no output price, so they are excluded.
        for m in table().all().filter(|m| !m.model_id.contains("embed")) {
            assert!(
                m.output_per_mtok >= m.input_per_mtok,
                "{} has output ({}) cheaper than input ({}) — likely a transposed price",
                m.model_id,
                m.output_per_mtok,
                m.input_per_mtok
            );
        }
    }

    #[test]
    fn bare_names_resolve_to_canonical_ids() {
        let t = table();
        assert_eq!(t.resolve("gpt-4o"), Some("openai/gpt-4o"));
        assert_eq!(t.resolve("openai/gpt-4o"), Some("openai/gpt-4o"));
        assert_eq!(t.resolve("GPT-4O"), Some("openai/gpt-4o"));
        assert_eq!(t.resolve("  gpt-4o  "), Some("openai/gpt-4o"));
        assert_eq!(t.resolve("no-such-model"), None);
    }

    #[test]
    fn dated_snapshots_resolve_to_the_base_model() {
        // Providers ship new dated snapshots constantly; each must not need a table row.
        let t = table();
        assert_eq!(t.resolve("gpt-4o-2024-11-20"), Some("openai/gpt-4o"));
        assert_eq!(
            t.resolve("gpt-4o-mini-2024-07-18"),
            Some("openai/gpt-4o-mini")
        );
    }

    #[test]
    fn date_suffix_stripping_is_precise() {
        assert_eq!(strip_date_suffix("gpt-4o-2024-11-20"), Some("gpt-4o"));
        assert_eq!(strip_date_suffix("gpt-4o"), None);
        assert_eq!(strip_date_suffix("claude-3-5-haiku"), None);
        assert_eq!(strip_date_suffix("model-20241120"), None);
        assert_eq!(strip_date_suffix("short"), None);
    }

    #[test]
    fn explicit_aliases_resolve() {
        let t = table();
        assert_eq!(t.resolve("chatgpt-4o-latest"), Some("openai/gpt-4o"));
        assert_eq!(
            t.resolve("claude-sonnet-4-5-20250929"),
            Some("anthropic/claude-sonnet-4-5")
        );
    }

    #[test]
    fn cost_matches_hand_calculation() {
        let t = table();
        // GPT-4o at $2.50/$10.00 per Mtok: 1000 in + 500 out
        //   input  = 2.50 * 1000/1e6  = $0.0025  = 2_500 micro-cents
        //   output = 10.00 * 500/1e6  = $0.005   = 5_000 micro-cents
        let cost = t.cost("gpt-4o", 1_000, 500).unwrap();
        assert_eq!(cost, MicroCents(7_500));
        assert_eq!(cost.to_usd_string(), "$0.007500");
    }

    #[test]
    fn unknown_models_have_no_price_rather_than_a_guessed_one() {
        assert_eq!(table().cost("totally-made-up-model", 100, 100), None);
    }

    #[test]
    fn blended_price_weights_input_three_to_one() {
        let m = m(
            "test/m",
            "test",
            "M",
            ModelTier::Mid,
            4.0,
            8.0,
            1000,
            false,
            false,
            "test".into(),
        );
        // (3*4.00 + 8.00) / 4 = $5.00 per Mtok
        assert_eq!(m.blended_per_mtok(), MicroCents::from_usd_per_mtok(5.0));
    }

    #[test]
    fn cheaper_alternatives_are_strictly_cheaper_and_sorted() {
        let t = table();
        let alternatives = t.cheaper_alternatives("gpt-4o", Requirements::default());
        assert!(!alternatives.is_empty());

        let target = t.get("gpt-4o").unwrap().blended_per_mtok();
        let mut previous = MicroCents::ZERO;
        for candidate in &alternatives {
            assert!(
                candidate.blended_per_mtok() < target,
                "{} is not cheaper than gpt-4o",
                candidate.model_id
            );
            assert!(
                candidate.blended_per_mtok() >= previous,
                "not sorted ascending"
            );
            previous = candidate.blended_per_mtok();
        }
        // gpt-4o-mini is the canonical cheap substitute and must be present.
        assert!(alternatives
            .iter()
            .any(|m| m.model_id == "openai/gpt-4o-mini"));
    }

    #[test]
    fn cheaper_alternatives_respect_capability_requirements() {
        let t = table();
        let vision_needed = Requirements {
            vision: true,
            ..Default::default()
        };
        for candidate in t.cheaper_alternatives("openai/gpt-5", vision_needed) {
            assert!(
                candidate.supports_vision,
                "{} cannot do vision",
                candidate.model_id
            );
        }

        let huge_context = Requirements {
            min_context: 500_000,
            ..Default::default()
        };
        for candidate in t.cheaper_alternatives("openai/gpt-5", huge_context) {
            assert!(
                candidate.context_window >= 500_000,
                "{}",
                candidate.model_id
            );
        }
    }

    #[test]
    fn a_request_needing_tools_never_routes_to_a_toolless_model() {
        let t = table();
        let needs_tools = Requirements {
            tools: true,
            ..Default::default()
        };
        for candidate in t.cheaper_alternatives("gpt-4o", needs_tools) {
            assert!(
                candidate.supports_tools,
                "{} lacks tool support",
                candidate.model_id
            );
        }
    }

    #[test]
    fn unknown_model_yields_no_alternatives_rather_than_all_of_them() {
        // A bug here would silently reroute an unrecognised model to the cheapest thing
        // in the table — exactly the quality failure Part 5 warns against.
        assert!(table()
            .cheaper_alternatives("unknown-model", Requirements::default())
            .is_empty());
    }

    #[test]
    fn cheapest_at_or_below_respects_the_tier_ceiling() {
        let t = table();
        let cheap = t
            .cheapest_at_or_below(ModelTier::Cheap, Requirements::default())
            .unwrap();
        assert_eq!(cheap.tier, ModelTier::Cheap);

        let mid = t
            .cheapest_at_or_below(ModelTier::Mid, Requirements::default())
            .unwrap();
        assert!(mid.tier <= ModelTier::Mid);
        // Allowing a higher ceiling can only ever be at least as cheap.
        assert!(mid.blended_per_mtok() <= cheap.blended_per_mtok());
    }

    #[test]
    fn embedding_model_selection_picks_the_cheapest() {
        let t = table();
        let embedding = t.cheapest_embedding_model().unwrap();
        assert_eq!(embedding.model_id, "openai/text-embedding-3-small");
    }

    #[test]
    fn routing_is_deterministic_across_repeated_calls() {
        // Two identical requests must produce the same candidate order, or a usage record
        // cannot be used to explain a routing decision after the fact.
        let t = table();
        let first: Vec<String> = t
            .cheaper_alternatives("gpt-4o", Requirements::default())
            .iter()
            .map(|m| m.model_id.clone())
            .collect();
        for _ in 0..5 {
            let again: Vec<String> = t
                .cheaper_alternatives("gpt-4o", Requirements::default())
                .iter()
                .map(|m| m.model_id.clone())
                .collect();
            assert_eq!(first, again);
        }
    }

    #[test]
    fn zero_token_requests_cost_nothing() {
        assert_eq!(table().cost("gpt-4o", 0, 0), Some(MicroCents::ZERO));
    }

    #[test]
    fn large_requests_do_not_overflow() {
        // A million-token context against the priciest model must still produce a sane
        // number rather than wrapping into a negative charge.
        let cost = table()
            .cost("anthropic/claude-opus-4-1", 1_000_000, 1_000_000)
            .unwrap();
        assert!(cost > MicroCents::ZERO);
        // $15 + $75 = $90.00 = 90_000_000 micro-cents
        assert_eq!(cost, MicroCents(90_000_000));
    }
}
