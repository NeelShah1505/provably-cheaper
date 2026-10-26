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
//!
//! The OpenAI, Anthropic and Google rows were last re-read against the providers' own
//! pages on 2026-10-25. Those official figures live, machine-readable, in
//! `docs/pricing/official-prices-2026-10-25.json`; the `official_prices` tests below load
//! that file and fail when this seed drifts from it, and migration 0028 carries the same
//! numbers into existing databases (see `docs/pricing/2026-10-25-audit.md`).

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
    /// audit. OpenAI's GPT-5.4-and-later models (past 272,000) and Claude Haiku 5.5
    /// (past 100,000) bill the same way.
    pub long_context: Option<LongContextTier>,
}

/// Prompt-cache rates, as a proportion of the model's own input rate.
///
/// Stored as basis points rather than a float, for the same reason every other money
/// figure here is an integer: a rate that drifts by a rounding error produces invoices
/// that do not reconcile. Every published cache price for OpenAI, Anthropic and Google is
/// an exact number of basis points of its model's input price (2.5%, 5%, 10%, 25%, 50%,
/// 125%), so nothing is lost; the per-Mtok cache price is derived from the input rate
/// that applies to the request, which is also how the providers state their long-context
/// cache prices ("2x input and cache rates").
///
/// Anthropic's 1-hour cache writes (200% of input) and OpenAI's 12-hour writes (250%)
/// are not modelled: the gateway only ever creates the default-lifetime entry (the
/// Anthropic adapter emits `cache_control: {"type": "ephemeral"}`, which is 5 minutes, and
/// the 12-hour lifetime exists only on OpenAI's Responses API), so every cache-write
/// token it can be billed for is a default-lifetime one (audit PQ-008).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CachePricing {
    /// Rate for a cache *read*, in basis points of the input rate. 1,000 bp = 10%.
    pub read_bp: u32,
    /// Rate for a cache *write*, in basis points of the input rate. 12,500 bp = 125%.
    /// 10,000 when the provider makes no separate write charge: a written token is then
    /// an ordinary input token.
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

    /// Apply a basis-point rate to a per-million-token price, rounding half up.
    ///
    /// Integer division used to truncate here. Every rate this table carries today
    /// divides exactly, but a truncated derived rate would under-bill by a fraction of a
    /// micro-cent per million tokens the first time one did not — the one direction this
    /// module never rounds in.
    fn scale(rate: MicroCents, bp: u32) -> MicroCents {
        rate.mul_basis_points(bp)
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
    /// The higher rates apply to a request whose total input (uncached, cache reads and
    /// cache writes) is **strictly more than** this many tokens.
    ///
    /// Strictly more, because that is how the providers word it: Google bills "prompts
    /// <= 200k tokens" at the base rate, OpenAI "≤272K" as short context, Anthropic
    /// "prompts over 100,000 tokens" at the higher Haiku 5.5 price. This used to be
    /// "at or above", which billed a prompt of exactly 200,000 tokens at Gemini's
    /// long-context rate. A provider that switches at "reaches N" is entered as N − 1.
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
            Some(tier) if input_tokens > tier.threshold_tokens => {
                (tier.input_per_mtok, tier.output_per_mtok)
            }
            _ => (self.input_per_mtok, self.output_per_mtok),
        }
    }

    /// The cache-read price per million tokens at the base (short-prompt) rate.
    ///
    /// Derived from the input rate and [`CachePricing::read_bp`], exactly as
    /// [`ModelPricing::input_cost_of`] bills it — the catalogue shows the number the
    /// invoice uses, never a separately typed copy that could disagree with it.
    pub fn cached_input_per_mtok(&self) -> MicroCents {
        CachePricing::scale(self.input_per_mtok, self.cache.read_bp)
    }

    /// The cache-write price per million tokens at the base (short-prompt) rate. Equal to
    /// the input price for providers that make no separate write charge.
    pub fn cache_write_per_mtok(&self) -> MicroCents {
        CachePricing::scale(self.input_per_mtok, self.cache.write_bp)
    }

    /// Every per-token price this model bills, in the shape the `/v1/models` catalogue
    /// and the dashboard's models API publish (micro-cents per million tokens).
    ///
    /// One function for both so the two surfaces can never show different numbers, and
    /// both show exactly what [`ModelPricing::cost_of`] charges: cached input, cache
    /// writes and the long-context band were all billed before this existed but none was
    /// visible to a customer checking a price (audit PQ-007).
    pub fn price_fields(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut fields = serde_json::Map::new();
        fields.insert(
            "input_cost_per_mtok_micro_cents".into(),
            self.input_per_mtok.as_i64().into(),
        );
        fields.insert(
            "output_cost_per_mtok_micro_cents".into(),
            self.output_per_mtok.as_i64().into(),
        );
        fields.insert(
            "cached_input_cost_per_mtok_micro_cents".into(),
            self.cached_input_per_mtok().as_i64().into(),
        );
        fields.insert(
            "cache_write_cost_per_mtok_micro_cents".into(),
            self.cache_write_per_mtok().as_i64().into(),
        );
        fields.insert(
            "long_context".into(),
            match self.long_context {
                Some(tier) => serde_json::json!({
                    "applies_above_input_tokens": tier.threshold_tokens,
                    "input_cost_per_mtok_micro_cents": tier.input_per_mtok.as_i64(),
                    "output_cost_per_mtok_micro_cents": tier.output_per_mtok.as_i64(),
                    "cached_input_cost_per_mtok_micro_cents":
                        CachePricing::scale(tier.input_per_mtok, self.cache.read_bp).as_i64(),
                    "cache_write_cost_per_mtok_micro_cents":
                        CachePricing::scale(tier.input_per_mtok, self.cache.write_bp).as_i64(),
                }),
                None => serde_json::Value::Null,
            },
        );
        fields.insert("price_source".into(), self.source.clone().into());
        fields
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

    /// Register default aliases for legacy identifiers, dated snapshots, and common shorthands,
    /// and the price-only rows of [`PRICE_ALIASES`].
    ///
    /// An alias here changes the model id that is *dispatched*: a request for the alias is
    /// served as its target. That is right only for a name no provider serves under its own
    /// id (an Aegis shorthand such as `gemini-flash`, a retired spelling such as
    /// `claude-3-5-sonnet`) or for a snapshot id of the same model. A name the provider does
    /// serve — a floating `-latest` alias, a deprecated id it reroutes itself — must reach
    /// it exactly as requested (CLAUDE.md rule 4: keep the requested model when unsure), so
    /// those are price aliases instead: they only choose which row prices the request.
    pub fn register_default_aliases(&mut self) {
        self.add_alias("gpt-4o-latest", "openai/gpt-4o");
        self.add_alias("chatgpt-4o-latest", "openai/gpt-4o");
        // Claude 3.5 Sonnet was retired 2025-10-28. Sonnet 4.5, the target here, is itself
        // deprecated and retires 2026-11-30; Anthropic names Sonnet 5.5 as the replacement
        // for both. Repoint before that date (audit PQ-013) — the routing tests pin this
        // alias today, so it moves with them, not silently here.
        self.add_alias("claude-3-5-sonnet", "anthropic/claude-sonnet-4-5");
        self.add_alias("claude-sonnet-4-5-20250929", "anthropic/claude-sonnet-4-5");
        self.add_alias("claude-opus-4-5-20251101", "anthropic/claude-opus-4-5");
        self.add_alias("claude-haiku-4-5-20251001", "anthropic/claude-haiku-4-5");
        // Was google/gemini-2.5-flash, which Google no longer serves to new users
        // (live QA LQ-004). 3.8 Flash is the Flash Google recommends for new work.
        self.add_alias("gemini-flash", "google/gemini-3.8-flash");
        // The floating and deprecated Gemini names (`gemini-flash-latest`,
        // `gemini-pro-latest`, ...) used to be aliases here too, so a request for one was
        // dispatched to Google as its pinned successor: gemini-pro-latest went out as
        // gemini-3.1-pro-preview on an inferred chain Google does not document (2026-10-25
        // review). They are price aliases now, sent as requested.
        for &(name, priced_as, display_name) in PRICE_ALIASES {
            self.add_price_alias(name, priced_as, display_name);
        }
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

    /// Insert or replace a model, registering its own id and its bare name.
    ///
    /// Which row a name resolves to is decided by rank, never by the order rows arrive in:
    /// the database loader feeds them sorted by id, the seed in declaration order, and a
    /// name must resolve the same way on every replica.
    ///
    /// * A **provider-qualified** name (`openai/gpt-4-turbo`) belongs to the row with
    ///   exactly that id. An aggregator row such as `openrouter/openai/gpt-4-turbo`, whose
    ///   part after the first `/` is that id, borrows the name only while no such row
    ///   exists. It used to take the name over whenever the direct row was inactive, so an
    ///   explicit request for a model OpenAI had retired was priced at a discovery
    ///   placeholder, dispatched through OpenRouter, and listed in `/v1/models` again.
    /// * A **bare** name (`gemini-2.5-flash`) goes to an active row before an inactive one
    ///   (retired rows stay in the table so they remain priced, and must not keep the name
    ///   away from a provider still serving the model), then to a row whose own id it is
    ///   (a bare-named database row) before a provider-qualified one, then to the row that
    ///   registered first: `gpt-4o` stays on OpenAI after an aggregator that also serves it
    ///   is added.
    ///
    /// Replacing a row re-registers its names but never revisits a name another row took
    /// in the meantime; the loaders insert each id once.
    pub fn insert(&mut self, model: ModelPricing) {
        let canonical = model.model_id.clone();
        let bare = model.bare_name().to_string();
        self.by_canonical.insert(canonical.clone(), model);
        self.claim(&canonical, &canonical);
        if bare != canonical {
            self.claim(&bare, &canonical);
        }
    }

    /// Point `name` at the row `candidate` unless the row holding it outranks it (the
    /// rules are on [`PricingTable::insert`]).
    fn claim(&mut self, name: &str, candidate: &str) {
        let takes_it = match self.aliases.get(name) {
            None => true,
            Some(owner) if owner == candidate => false,
            Some(owner) => self.outranks(name, candidate, owner),
        };
        if takes_it {
            self.aliases.insert(name.to_string(), candidate.to_string());
        }
    }

    /// Whether the row `candidate` should take `name` from the row `owner`.
    fn outranks(&self, name: &str, candidate: &str, owner: &str) -> bool {
        if name.contains('/') {
            // Only the row whose own id this is can take it from another row.
            return candidate == name;
        }
        let rank = |id: &str| {
            let active = self.by_canonical.get(id).is_some_and(|m| m.is_active);
            (active, id == name)
        };
        rank(candidate) > rank(owner)
    }

    /// Price `name` exactly as `priced_as` without ever dispatching `priced_as` in its place.
    ///
    /// Inserts a row whose id is `name` and whose every price, cache rate, long-context
    /// band, window and capability is `priced_as`'s, so the router serves (and the adapter
    /// sends) `name` itself while the bill follows the target, including any later change
    /// to the target's price. The row is inactive: callable by name, never offered, listed
    /// or chosen by Aegis. It replaces a database row of the same id in memory — a stored
    /// row for a floating name is a discovery placeholder or a copy of the target's price,
    /// never better information — and takes the bare spelling from any other row.
    fn add_price_alias(&mut self, name: &str, priced_as: &str, display_name: &str) {
        let Some(target) = self.by_canonical.get(priced_as).cloned() else {
            return;
        };
        let source = format!("{} (priced as {priced_as})", target.source);
        let row = ModelPricing {
            model_id: name.to_string(),
            display_name: display_name.to_string(),
            is_active: false,
            source,
            ..target
        };
        let bare = row.bare_name().to_string();
        self.by_canonical.insert(name.to_string(), row);
        self.aliases.insert(name.to_string(), name.to_string());
        if bare != name {
            self.aliases.insert(bare, name.to_string());
        }
    }

    /// Register an extra alias, e.g. a dated snapshot name.
    pub fn add_alias(&mut self, alias: &str, canonical: &str) {
        if self.by_canonical.contains_key(canonical) {
            self.aliases
                .insert(alias.to_string(), canonical.to_string());
        }
    }

    /// Every alias name the table registered, in no particular order.
    ///
    /// For tests and diagnostics that must hold for the whole alias set rather than a
    /// hand-picked few — such as "no alias that still resolves to a live model is refused as
    /// retired" (`routes::request_checks`).
    pub fn alias_names(&self) -> Vec<String> {
        self.aliases.keys().cloned().collect()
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

    /// Look up pricing for any caller-supplied model name, inactive models included.
    ///
    /// What billing and the savings baseline use: a retired model a caller names
    /// explicitly is still billed at its price. Anything the router picks *by itself*
    /// goes through [`PricingTable::get_active`] instead.
    pub fn get(&self, requested: &str) -> Option<&ModelPricing> {
        let canonical = self.resolve(requested)?;
        self.by_canonical.get(canonical)
    }

    /// Like [`PricingTable::get`], but `None` for an inactive model: one retired at its
    /// provider, or a floating name that is priced but never offered.
    ///
    /// For every model the router chooses on its own behalf rather than because the caller
    /// named it: a policy pin, a conversation-affinity pin, the savings anchor of a virtual
    /// model. Inactive rows used to be absent from the table altogether, so those lookups
    /// treated them as unknown. Since inactive rows are kept so that they stay priced
    /// (audit PQ-003), a pin to a model Google answers with a 404 would otherwise be
    /// dispatched there first and served by a third model through fallback.
    pub fn get_active(&self, requested: &str) -> Option<&ModelPricing> {
        self.get(requested).filter(|m| m.is_active)
    }

    /// Like [`PricingTable::get_active`], but a price alias counts: for a model that
    /// somebody named for the router to keep, a policy pin or a conversation's affinity.
    ///
    /// A price alias (`google/gemini-flash-latest`, [`PRICE_ALIASES`]) is inactive only so
    /// that Aegis never offers or chooses it on its own; the provider serves the name and
    /// the gateway bills it at its target's price. `get_active` read it as retired, so a
    /// policy pinning `gemini-flash-latest` was treated as an unknown pin and the request
    /// passed through on the model the caller named instead, under an explanation saying
    /// the policy required that (track Q review round 3; production's `-latest` rows were
    /// active and enforced). A retired or deactivated row is still `None`.
    pub fn get_pinnable(&self, requested: &str) -> Option<&ModelPricing> {
        self.get(requested)
            .filter(|m| m.is_active || is_price_alias(&m.model_id))
    }

    /// The row a request served on `model` is billed by: [`PricingTable::get`], or the
    /// model a dated snapshot with no row of its own is a snapshot of
    /// ([`PricingTable::cost_of`]). `None` exactly when [`PricingTable::metered_cost`]
    /// would meter the request at $0.
    pub fn billing_row(&self, model: &str) -> Option<&ModelPricing> {
        self.get(model).or_else(|| self.snapshot_price_row(model))
    }

    /// Cost of serving a request on `model`. Returns `None` for unknown models rather
    /// than guessing — an invented price is worse than an absent one.
    ///
    /// Priced by [`PricingTable::billing_row`], as [`PricingTable::cost_of`] is: a dated
    /// snapshot with no row of its own is billed as its model, so its budget projection
    /// (`budget::project_cost`) must be too. It read `get` and projected such a request at
    /// $0, so a hard budget never held it (integration review, release 2).
    pub fn cost(&self, model: &str, input_tokens: u64, output_tokens: u64) -> Option<MicroCents> {
        self.billing_row(model)
            .map(|m| m.cost(input_tokens, output_tokens))
    }

    /// Cost of serving a request, honouring cached tokens and long-context tiers.
    ///
    /// The form the request path uses. [`PricingTable::cost`] remains for callers that
    /// genuinely only have two token counts — a pre-flight projection, a test — but every
    /// figure that reaches an invoice goes through this one.
    ///
    /// A dated snapshot the table has no row for is billed as the model it is a snapshot
    /// of ([`snapshot_base`]: `anthropic/claude-haiku-4-5-20251001`, the Vertex spelling
    /// `claude-opus-4-5@20251101`). [`PricingTable::resolve`] only strips OpenAI's
    /// `-YYYY-MM-DD`, so those used to be passed through unpriced and metered at $0 while
    /// the provider billed them. This is for the bill only: the router still sees the id
    /// as unknown and sends it upstream exactly as requested, as it does a price alias.
    pub fn cost_of(&self, model: &str, usage: &crate::types::TokenUsage) -> Option<MicroCents> {
        self.billing_row(model).map(|m| m.cost_of(usage))
    }

    /// The row a dated snapshot with no row of its own is billed as (see
    /// [`PricingTable::cost_of`]).
    fn snapshot_price_row(&self, model: &str) -> Option<&ModelPricing> {
        let normalized = model.trim().to_ascii_lowercase();
        let base = snapshot_base(&normalized)?;
        let canonical = self.resolve(base)?;
        self.by_canonical.get(canonical)
    }

    /// What a request actually served by `served_model` is metered at.
    ///
    /// [`PricingTable::cost_of`] for a model the table can price. A model it cannot price —
    /// an unknown id the router passed straight through, a self-hosted custom model — is
    /// still metered at zero, because there is no honest number to put there, but never
    /// *silently*: the first request each process serves on such a model logs a warning
    /// naming it, so an unpriced production model is visible the first time it is served
    /// rather than in a reconciliation a month later. Every call site used to write
    /// `.unwrap_or(MicroCents::ZERO)` with nothing said at all (audit PQ-006).
    ///
    /// Once per model per process, and a warning rather than an error: a self-hosted
    /// install serving its own custom model has no price for it by design, and an error on
    /// every request (as the first version of this logged) would drown its alerting
    /// (2026-10-25 pricing review).
    pub fn metered_cost(&self, served_model: &str, usage: &crate::types::TokenUsage) -> MicroCents {
        match self.cost_of(served_model, usage) {
            Some(cost) => cost,
            None => {
                if first_report_of_unpriced(served_model) {
                    tracing::warn!(
                        model = %reported_model_name(served_model),
                        tokens = usage.total(),
                        "served model has no price in the pricing table; its requests are \
                         metered at $0 — add the model to model_pricing \
                         (docs/runbooks/pricing-update.md). Logged once per model per process."
                    );
                }
                MicroCents::ZERO
            }
        }
    }

    /// The row stored under exactly this canonical id, ignoring aliases.
    ///
    /// [`PricingTable::get`] follows aliases, and some canonical ids are deliberately
    /// aliased to the model the provider serves in their place (a deprecated Gemini id
    /// to its successor); audits and tests that need the row itself use this.
    pub fn get_exact(&self, canonical: &str) -> Option<&ModelPricing> {
        self.by_canonical.get(canonical)
    }

    /// Every model in the table, retired ones included.
    ///
    /// [`PricingTable::all`] is what the router and the catalogue draw from and holds
    /// active models only; this is for the loaders, which must carry retired rows forward
    /// so that a historical record or an explicit request for one still prices.
    pub fn all_including_inactive(&self) -> impl Iterator<Item = &ModelPricing> {
        self.by_canonical.values()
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
    /// The named anchors are [`VIRTUAL_BASELINE_ANCHORS`], in order.
    ///
    /// If `requested` is a concrete model (e.g. `openai/gpt-4o`), it returns its pricing,
    /// inactive or not: the baseline of a request for a named model is that model's price.
    /// If `requested` is a routing mode or virtual identifier (e.g. `auto`, `balanced`, `quality`, `economy`),
    /// it resolves to the configured anchor model (`AEGIS_AUTO_ANCHOR_MODEL`, defaulting to `openai/gpt-4o`
    /// or the highest available frontier model within `plan_ceiling`). Those defaults must
    /// be *active*: once OpenAI shuts GPT-4o down (2027-01-14) and it is retired here, the
    /// savings of every `auto` request would otherwise stay anchored on a model nobody can
    /// be served any more.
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
                if let Some(m) = self.get_active(&env_anchor) {
                    return Some(m);
                }
            }
            for named in VIRTUAL_BASELINE_ANCHORS {
                if let Some(m) = self.get_active(named) {
                    if plan_ceiling.is_none_or(|c| m.tier <= c) {
                        return Some(m);
                    }
                }
            }
            // No named anchor is served any more (or the plan is below all of them): the
            // dearest model at the premium tier or below. Not the dearest model at all —
            // that is a $10 / $50 frontier model (GPT-6 Astra, Fable), four times GPT-4o's
            // price, and every `auto` request's gross savings, and the savings-share fee
            // charged on them, would have quadrupled the day GPT-4o was retired
            // (integration review, release 2).
            let ceiling = plan_ceiling
                .unwrap_or(crate::types::ModelTier::Premium)
                .min(crate::types::ModelTier::Premium);
            return self
                .all()
                .filter(|m| m.supports_chat && m.tier <= ceiling)
                .max_by(|a, b| {
                    a.tier
                        .cmp(&b.tier)
                        .then_with(|| a.blended_per_mtok().cmp(&b.blended_per_mtok()))
                        .then_with(|| b.model_id.cmp(&a.model_id))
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

    /// Development seed data, as a table.
    ///
    /// **Verify before billing.** See the module documentation and
    /// `docs/runbooks/pricing-update.md`. Prices are USD per million tokens as published
    /// on the stated date; providers change them without notice.
    pub fn with_seed_data() -> PricingTable {
        PricingTable::from_models(PricingTable::seed_models())
    }

    /// The seed rows in declaration order, cache and long-context rates attached and the
    /// seed's own retirements applied.
    ///
    /// The order matters to anything built from them: when two active rows share a bare
    /// name (`claude-sonnet-4-6` on Anthropic and on Bedrock), the one declared first — the
    /// model's own provider — owns it. [`merge_with_seed`] used to append seed models in
    /// `HashMap` order, so which provider a bare name reached changed from one process to
    /// the next, and a dev request could route to an unconfigured Bedrock or Vertex.
    pub fn seed_models() -> Vec<ModelPricing> {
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
        // The OpenAI, Anthropic and Google blocks were re-read on 2026-10-25 against the
        // providers' pricing, model and deprecation pages
        // (docs/pricing/official-prices-2026-10-25.md). That pass added the models each
        // provider now leads with (GPT-6, Claude Opus/Sonnet/Haiku 5.5, Gemini 4 Argon and
        // the 3.5/3.1 Flash-Lite pair), retired what was shut down, and moved every
        // display name to the provider's own.
        //
        // Two conservative choices, applied consistently, because every one of these
        // numbers becomes a savings claim on a customer invoice:
        //
        //   * UNCACHED input rates. Assuming a cache discount we do not always receive
        //     would understate cost and therefore overstate savings. Cache rates are set
        //     per model in the pass below, from each provider's published cache prices.
        //   * PEAK rates for DeepSeek, which halves prices off-peak. Billing the off-peak
        //     rate for a peak-hour request would under-state what the request really cost.
        //
        // Long-context bands are not a conservative choice but a real price: they are
        // attached in the pass below (`long_context_tier_for`).
        let models = vec![
            // ---------------- OpenAI ----------------
            // developers.openai.com/api/docs/pricing (Standard tier), the model pages and
            // the deprecations page, read 2026-10-25. The GPT-6 family and GPT-5.6 are the
            // current lineup; GPT-4o/4.1 shut down 2027-01-14, GPT-5/5-mini/5-nano and o3
            // on 2026-12-11, GPT-5.1 and GPT-5.4 nano on 2027-04-01 — still served until
            // then, so still priced and routable, and named "(deprecated)".
            m(
                "openai/gpt-6-astra",
                "openai",
                "GPT-6 Astra",
                ModelTier::Frontier,
                10.00,
                50.00,
                1_050_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-6.1-sol",
                "openai",
                "GPT-6.1 Sol",
                ModelTier::Frontier,
                2.00,
                10.00,
                1_050_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-6-sol",
                "openai",
                "GPT-6 Sol",
                ModelTier::Premium,
                2.00,
                10.00,
                1_050_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-6-luna",
                "openai",
                "GPT-6 Luna",
                ModelTier::Cheap,
                0.10,
                0.50,
                1_050_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-5.6-sol",
                "openai",
                "GPT-5.6 Sol",
                ModelTier::Frontier,
                // Promotional; OpenAI commits to it "at least through November 21, 2026".
                4.00,
                20.00,
                1_050_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-5.6-terra",
                "openai",
                "GPT-5.6 Terra",
                ModelTier::Premium,
                2.00,
                12.00,
                1_050_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-5.6-luna",
                "openai",
                "GPT-5.6 Luna",
                ModelTier::Cheap,
                0.20,
                1.20,
                1_050_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-5.5",
                "openai",
                "GPT-5.5",
                ModelTier::Frontier,
                5.00,
                30.00,
                1_050_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-5.4",
                "openai",
                "GPT-5.4",
                ModelTier::Premium,
                2.50,
                15.00,
                1_050_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-5.4-mini",
                "openai",
                "GPT-5.4 mini",
                ModelTier::Mid,
                0.75,
                4.50,
                400_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-5.4-nano",
                "openai",
                "GPT-5.4 nano (deprecated)",
                ModelTier::Cheap,
                0.20,
                1.25,
                400_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-5.2",
                "openai",
                "GPT-5.2",
                ModelTier::Premium,
                1.75,
                14.00,
                400_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-5.1",
                "openai",
                "GPT-5.1 (deprecated)",
                ModelTier::Frontier,
                1.25,
                10.00,
                400_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-5",
                "openai",
                "GPT-5 (deprecated)",
                ModelTier::Frontier,
                1.25,
                10.00,
                400_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-5-mini",
                "openai",
                "GPT-5 mini (deprecated)",
                ModelTier::Mid,
                0.25,
                2.00,
                400_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-5-nano",
                "openai",
                "GPT-5 nano (deprecated)",
                ModelTier::Cheap,
                0.05,
                0.40,
                400_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-4o",
                "openai",
                "GPT-4o (deprecated)",
                ModelTier::Premium,
                2.50,
                10.00,
                128_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-4o-mini",
                "openai",
                "GPT-4o mini (deprecated)",
                ModelTier::Cheap,
                0.15,
                0.60,
                128_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-4.1",
                "openai",
                "GPT-4.1 (deprecated)",
                ModelTier::Premium,
                2.00,
                8.00,
                1_047_576,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/gpt-4.1-mini",
                "openai",
                "GPT-4.1 mini (deprecated)",
                ModelTier::Mid,
                0.40,
                1.60,
                1_047_576,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/o3",
                "openai",
                "o3 (deprecated)",
                ModelTier::Frontier,
                2.00,
                8.00,
                200_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            // Shut down by OpenAI on 2026-10-23. Their prices are still printed on the
            // pricing page, and kept here so a historical record still prices; both are
            // retired in the pass below.
            m(
                "openai/gpt-4.1-nano",
                "openai",
                "GPT-4.1 nano (retired)",
                ModelTier::Cheap,
                0.10,
                0.40,
                1_047_576,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
            m(
                "openai/o4-mini",
                "openai",
                "o4-mini (retired)",
                ModelTier::Premium,
                1.10,
                4.40,
                200_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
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
                s("OpenAI", "2026-10-25"),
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
                s("OpenAI", "2026-10-25"),
            ),
            // ---------------- Anthropic ----------------
            // platform.claude.com/docs/en/about-claude/pricing, the models overview, each
            // model's page and the deprecations page, read 2026-10-25. Fable 5.1 and the
            // 5.5 Opus/Sonnet/Haiku trio are current; the rest are "legacy" (still served,
            // no retirement date), except Sonnet 4.5, which retires 2026-11-30.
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
                s("Anthropic", "2026-10-25"),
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
                s("Anthropic", "2026-10-25"),
            ),
            m(
                "anthropic/claude-opus-5-5",
                "anthropic",
                "Claude Opus 5.5",
                ModelTier::Frontier,
                4.00,
                20.00,
                1_000_000,
                true,
                true,
                s("Anthropic", "2026-10-25"),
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
                s("Anthropic", "2026-10-25"),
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
                s("Anthropic", "2026-10-25"),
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
                s("Anthropic", "2026-10-25"),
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
                s("Anthropic", "2026-10-25"),
            ),
            m(
                "anthropic/claude-opus-4-5",
                "anthropic",
                "Claude Opus 4.5",
                ModelTier::Frontier,
                5.00,
                25.00,
                // 200K, not the 1M of the later Opus models; migration 0023 had widened
                // the live row to 1M with an `ILIKE '%opus%'` rewrite.
                200_000,
                true,
                true,
                s("Anthropic", "2026-10-25"),
            ),
            m(
                "anthropic/claude-sonnet-5-5",
                "anthropic",
                "Claude Sonnet 5.5",
                ModelTier::Premium,
                2.00,
                10.00,
                1_000_000,
                true,
                true,
                s("Anthropic", "2026-10-25"),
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
                s("Anthropic", "2026-10-25"),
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
                s("Anthropic", "2026-10-25"),
            ),
            m(
                "anthropic/claude-sonnet-4-5",
                "anthropic",
                "Claude Sonnet 4.5 (deprecated)",
                ModelTier::Premium,
                3.00,
                15.00,
                200_000,
                true,
                true,
                s("Anthropic", "2026-10-25"),
            ),
            m(
                "anthropic/claude-haiku-5-5",
                "anthropic",
                "Claude Haiku 5.5",
                ModelTier::Cheap,
                // The price for prompts up to 100,000 tokens; the higher band is attached
                // as a long-context tier in the pass below.
                0.10,
                0.50,
                1_000_000,
                true,
                true,
                s("Anthropic", "2026-10-25"),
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
                s("Anthropic", "2026-10-25"),
            ),
            // ---------------- Google ----------------
            // ai.google.dev/gemini-api/docs/pricing (paid tier, Standard), the models,
            // deprecations and changelog pages, read 2026-10-25. Base-tier rates here;
            // the >200k bands of the Pro models are attached in the pass below.
            //
            // Scheduled increases nothing here tracks automatically (see
            // SCHEDULED_PRICE_CHANGES, which logs an error once one is overdue): Gemini 4
            // Argon doubles to $4.00/$20.00 on 2026-12-01, 3.6 and 3.8 Flash double to
            // $1.50/$7.50 on 2027-01-01. Audio-input tokens bill at higher rates than the
            // text rates modelled here; the gateway meters text tokens.
            m(
                "google/gemini-4-argon",
                "google",
                "Gemini 4 Argon",
                ModelTier::Frontier,
                2.00,
                10.00,
                1_048_576,
                true,
                true,
                s("Google", "2026-10-25"),
            ),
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
                s("Google", "2026-10-25"),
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
                s("Google", "2026-10-25"),
            ),
            m(
                "google/gemini-3.5-flash-lite",
                "google",
                "Gemini 3.5 Flash-Lite",
                ModelTier::Cheap,
                0.30,
                2.50,
                1_048_576,
                true,
                true,
                s("Google", "2026-10-25"),
            ),
            m(
                "google/gemini-3.1-flash-lite",
                "google",
                "Gemini 3.1 Flash-Lite",
                ModelTier::Cheap,
                0.25,
                1.50,
                1_048_576,
                true,
                true,
                s("Google", "2026-10-25"),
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
                s("Google", "2026-10-25"),
            ),
            // Deprecated 2026-10-08: Google routes its requests to gemini-3.8-flash and
            // bills them at that model's rates, which this row also carries. A request for
            // it is still sent to Google as gemini-3.7-flash, for Google to reroute.
            // Retired in the pass below.
            m(
                "google/gemini-3.7-flash",
                "google",
                "Gemini 3.7 Flash (deprecated)",
                ModelTier::Mid,
                0.75,
                3.75,
                1_048_576,
                true,
                true,
                s("Google", "2026-10-25"),
            ),
            // Google's "legacy Flash model", still priced and served; Google recommends
            // gemini-3.6-flash instead, so it is retired here (priced, never routed).
            m(
                "google/gemini-3-flash-preview",
                "google",
                "Gemini 3 Flash Preview (legacy)",
                ModelTier::Mid,
                0.50,
                3.00,
                1_048_576,
                true,
                true,
                s("Google", "2026-10-25"),
            ),
            // Since 2026-09-18 Google serves the 2.5 models only to users who used them
            // before; a new user's request is a 404 (live QA LQ-004). Still on the price
            // sheet, so still priced here. They are kept active in this raw seed only
            // because the offline routing eval and the routing tests replay it with
            // recorded baselines; every runtime loader retires them through
            // RETIRED_MODEL_IDS.
            m(
                "google/gemini-2.5-pro",
                "google",
                "Gemini 2.5 Pro (existing users only)",
                ModelTier::Premium,
                1.25,
                10.00,
                1_048_576,
                true,
                true,
                s("Google", "2026-10-25"),
            ),
            m(
                "google/gemini-2.5-flash",
                "google",
                "Gemini 2.5 Flash (existing users only)",
                ModelTier::Mid,
                0.30,
                2.50,
                1_048_576,
                true,
                true,
                s("Google", "2026-10-25"),
            ),
            m(
                "google/gemini-2.5-flash-lite",
                "google",
                "Gemini 2.5 Flash-Lite (existing users only)",
                ModelTier::Cheap,
                0.10,
                0.40,
                1_048_576,
                true,
                true,
                s("Google", "2026-10-25"),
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
            // NOT re-verified by the 2026-10-25 audit, which covered the Gemini API only:
            // Google's own pricing page now says Vertex (Gemini Enterprise Agent Platform)
            // prices "may differ" from the Gemini API's, so the parity assumption above
            // needs its own check (audit PQ-014). The >200K bands of the two Pro rows are
            // attached in the long-context pass below.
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
            // ---------------- Retired at the provider ----------------
            // Retained so a historical usage record — or an explicit request a provider
            // still answers on another platform — can still be priced; every one is in
            // RETIRED_SEED_IDS below, so the router never selects it.
            m(
                "openai/gpt-4-turbo",
                "openai",
                "GPT-4 Turbo (retired)",
                ModelTier::Mid,
                // gpt-4-turbo-2024-04-09, shut down 2026-10-23; still printed on the
                // pricing page. The live catalogue was offering it (audit PQ-002).
                10.00,
                30.00,
                128_000,
                true,
                true,
                s("OpenAI", "2026-10-25"),
            ),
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
                s("Anthropic", "2026-10-25"),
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
                s("Anthropic", "2026-10-25"),
            ),
            m(
                "google/gemini-2.0-flash",
                "google",
                "Gemini 2.0 Flash (retired)",
                ModelTier::Cheap,
                // Shut down 2026-06-01 and gone from the price sheet; last public price.
                0.10,
                0.40,
                1_048_576,
                true,
                true,
                s("Google", "2026-08-21"),
            ),
            // A later commit added these to the provider adapter's accepted-model list
            // (providers/google.rs) without a matching pricing entry. Every cost lookup
            // in the pipeline did `.unwrap_or(MicroCents::ZERO)` on a miss, so leaving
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
        ];

        // ---- Prompt-cache and long-context rates ------------------------------------
        //
        // Applied here rather than as ten more positional arguments on `m()`, which is
        // already at the limit of what a reader can follow.
        //
        // Cache rates are *proportions* of each model's own input rate, not absolute
        // prices, which is why one arm covers a whole provider family and why a base-rate
        // change cannot leave the cache rate stale behind it.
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
        // enterprise-only, delisted, discontinued or shut down. For the OpenAI, Anthropic
        // and Google rows, migration 0028 deactivates the same models in the database;
        // every runtime loader also applies RETIRED_MODEL_IDS. (scripts/seed.sql no longer
        // writes prices at all: run after the migrations, it used to put the
        // 2026-09-21 rows back.)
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
            // Shut down by OpenAI on 2026-10-23.
            "openai/gpt-4.1-nano",
            "openai/o4-mini",
            "openai/gpt-4-turbo",
            // Retired by Anthropic (2026-08-05 and 2026-02-19).
            "anthropic/claude-opus-4-1",
            "anthropic/claude-3-5-haiku",
            // Shut down by Google, or deprecated with requests routed to a successor
            // (3.7 Flash to 3.8 Flash), or a legacy preview Google tells users to leave.
            "google/gemini-2.0-flash",
            "google/gemini-1.5-flash",
            "google/gemini-1.5-pro",
            "google/gemini-3.7-flash",
            "google/gemini-3-flash-preview",
        ];
        for model in &mut models {
            if RETIRED_SEED_IDS.contains(&model.model_id.as_str()) {
                model.is_active = false;
            }
        }
        models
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

/// Names the provider serves under a target it does not name, priced as that target
/// but always sent upstream exactly as requested: `(name, priced_as, display_name)`.
///
/// [`PricingTable::register_default_aliases`] turns each into an inactive row carrying
/// every price of `priced_as` ([`PricingTable::add_price_alias`]). An ordinary alias would
/// change the model *dispatched*: a request for `gemini-pro-latest` went to Google as
/// gemini-3.1-pro-preview, although Google documents no current target for that name and
/// may serve another model under it (2026-10-25 pricing review; CLAUDE.md rule 4). Read
/// on Google's changelog and models page, 2026-10-25 (`docs/pricing/official-prices-
/// 2026-10-25.json`, `price_aliases`):
///
/// * `gemini-flash-latest` points at gemini-3.5-flash (2026-05-19), whose requests
///   Google routes to gemini-3.6-flash (2026-10-08). Priced as 3.6 Flash.
/// * `gemini-pro-latest` last pointed at gemini-3-pro-preview (2026-01-21), which "now
///   points to gemini-3.1-pro-preview" (2026-03-09). Priced as 3.1 Pro Preview, its
///   long-context band (over 200k) included: at or above every current Gemini Pro-class
///   price until Gemini 4 Argon's 2026-12-01 increase (ASSUMPTION, PQ-004).
/// * `gemini-flash-lite-latest` is documented nowhere. Priced as 3.5 Flash-Lite, the
///   dearer of the two current Flash-Lite models, so it is never under-billed; model
///   discovery had priced it at $0.10/$0.40, the cheapest Google row.
/// * `gemini-3.5-flash` is deprecated and rerouted by Google to gemini-3.6-flash; it is
///   not on the price sheet any more. Priced as 3.6 Flash.
///
/// Each is also in [`RETIRED_MODEL_IDS`], so a database row for one is never offered.
pub const PRICE_ALIASES: &[(&str, &str, &str)] = &[
    (
        "google/gemini-flash-latest",
        "google/gemini-3.6-flash",
        "Gemini Flash latest (floating alias)",
    ),
    (
        "google/gemini-pro-latest",
        "google/gemini-3.1-pro-preview",
        "Gemini Pro latest (floating alias)",
    ),
    (
        "google/gemini-flash-lite-latest",
        "google/gemini-3.5-flash-lite",
        "Gemini Flash-Lite latest (floating alias)",
    ),
    (
        "google/gemini-3.5-flash",
        "google/gemini-3.6-flash",
        "Gemini 3.5 Flash (deprecated)",
    ),
];

/// Whether `model_id` (canonical or bare) is one of [`PRICE_ALIASES`].
pub fn is_price_alias(model_id: &str) -> bool {
    PRICE_ALIASES.iter().any(|(name, _, _)| {
        *name == model_id
            || name
                .split_once('/')
                .is_some_and(|(_, bare)| bare == model_id)
    })
}

/// Models the provider no longer serves (or no longer serves to new users), in every
/// spelling a row for one may carry — canonical and bare.
///
/// * Vertex AI lists `gemini-2.5-pro`, `-flash` and `-flash-lite` as retired on 2026-10-20.
/// * Google AI Studio still serves them, but only to projects that used them before: a new
///   project gets `404 This model … is no longer available to new users` (live QA on the
///   deployment, 2026-10-25, LQ-004). The router picked them for cheap traffic and failed
///   every time and, before LQ-003 was fixed, tripped Google's circuit for every customer.
///   Migration 0026 deactivates their database rows; this list keeps the seed from adding
///   them straight back as active.
///
/// The 2026-10-25 pricing audit extended it to everything OpenAI, Anthropic and Google
/// have shut down that a database could still hold an active row for — seeded, inserted
/// by an old migration, or written by the credential test's model discovery, which until
/// that audit re-activated any row it found on conflict
/// (`repo::batch_upsert_discovered_models`, PQ-015), so a deactivation in the database
/// alone did not stick. It also holds the deprecated and floating Gemini names, so none of
/// them is offered under its own name. Migration 0028 deactivates the same ids in the
/// database. A dated snapshot of a listed model is retired with it ([`is_retired`]).
///
/// Every runtime loader applies it — [`merge_with_seed`] and [`PricingSnapshot::seed`] —
/// by marking a row inactive, never by dropping it: a retired model stays priced, so an
/// explicit request a provider still answers (Gemini 2.5 for a user who used it before,
/// Opus 4.1 on Bedrock) or a historical record is never metered at $0.
pub const RETIRED_MODEL_IDS: &[&str] = &[
    // Google: restricted to existing users since 2026-09-18 (LQ-004).
    "google/gemini-2.5-flash",
    "gemini-2.5-flash",
    "google/gemini-2.5-flash-lite",
    "gemini-2.5-flash-lite",
    "google/gemini-2.5-pro",
    "gemini-2.5-pro",
    // Vertex AI: retired 2026-10-20 (LQ-004).
    "vertex/gemini-2.5-flash",
    "vertex/gemini-2.5-flash-lite",
    "vertex/gemini-2.5-pro",
    // Google: shut down.
    "google/gemini-2.0-flash",
    "gemini-2.0-flash",
    "google/gemini-2.0-flash-001",
    "gemini-2.0-flash-001",
    "google/gemini-2.0-flash-lite",
    "gemini-2.0-flash-lite",
    "google/gemini-2.0-flash-lite-001",
    "gemini-2.0-flash-lite-001",
    "google/gemini-1.5-flash",
    "gemini-1.5-flash",
    "google/gemini-1.5-pro",
    "gemini-1.5-pro",
    "google/gemini-3-pro-preview",
    "gemini-3-pro-preview",
    "google/gemini-3.1-flash-lite-preview",
    "gemini-3.1-flash-lite-preview",
    // Google: deprecated with requests routed to a successor, a legacy preview, and the
    // floating `-latest` names. All stay callable by name and are sent to Google as
    // requested; the floating ones and 3.5 Flash are priced through PRICE_ALIASES. None is
    // ever offered or chosen by Aegis.
    "google/gemini-3.7-flash",
    "gemini-3.7-flash",
    "google/gemini-3.5-flash",
    "gemini-3.5-flash",
    "google/gemini-3-flash-preview",
    "gemini-3-flash-preview",
    "google/gemini-flash-latest",
    "gemini-flash-latest",
    "google/gemini-pro-latest",
    "gemini-pro-latest",
    "google/gemini-flash-lite-latest",
    "gemini-flash-lite-latest",
    // OpenAI: shut down 2026-10-23 (deprecations page, "Legacy GPT model snapshots").
    "openai/gpt-4.1-nano",
    "gpt-4.1-nano",
    "openai/o4-mini",
    "o4-mini",
    "openai/o3-mini",
    "o3-mini",
    "openai/o1",
    "o1",
    "openai/o1-pro",
    "o1-pro",
    "openai/gpt-4-turbo",
    "gpt-4-turbo",
    "openai/gpt-4-turbo-2024-04-09",
    "gpt-4-turbo-2024-04-09",
    "openai/gpt-4-1106-preview",
    "gpt-4-1106-preview",
    "openai/gpt-4",
    "gpt-4",
    "openai/gpt-4-0613",
    "gpt-4-0613",
    "openai/gpt-3.5-turbo",
    "gpt-3.5-turbo",
    "openai/gpt-3.5-turbo-0125",
    "gpt-3.5-turbo-0125",
    "openai/gpt-4o-2024-05-13",
    "gpt-4o-2024-05-13",
    // OpenAI: shut down earlier in 2025-2026.
    "openai/o1-mini",
    "o1-mini",
    "openai/chatgpt-4o-latest",
    "chatgpt-4o-latest",
    "openai/codex-mini-latest",
    "codex-mini-latest",
    "openai/gpt-5-chat-latest",
    "gpt-5-chat-latest",
    "openai/gpt-5.1-chat-latest",
    "gpt-5.1-chat-latest",
    "openai/gpt-5.2-chat-latest",
    "gpt-5.2-chat-latest",
    "openai/gpt-5.3-chat-latest",
    "gpt-5.3-chat-latest",
    "openai/gpt-5-codex",
    "gpt-5-codex",
    "openai/gpt-5.1-codex",
    "gpt-5.1-codex",
    "openai/gpt-5.1-codex-max",
    "gpt-5.1-codex-max",
    "openai/gpt-5.1-codex-mini",
    "gpt-5.1-codex-mini",
    "openai/gpt-5.2-codex",
    "gpt-5.2-codex",
    "openai/o3-deep-research",
    "o3-deep-research",
    "openai/o4-mini-deep-research",
    "o4-mini-deep-research",
    "openai/computer-use-preview",
    "computer-use-preview",
    "openai/gpt-5.4-cyber",
    "gpt-5.4-cyber",
    // Anthropic: retired on the Claude API (model deprecations page).
    "anthropic/claude-opus-4-1",
    "claude-opus-4-1",
    "anthropic/claude-opus-4-1-20250805",
    "claude-opus-4-1-20250805",
    "anthropic/claude-opus-4",
    "claude-opus-4",
    "anthropic/claude-opus-4-20250514",
    "claude-opus-4-20250514",
    "anthropic/claude-sonnet-4",
    "claude-sonnet-4",
    "anthropic/claude-sonnet-4-20250514",
    "claude-sonnet-4-20250514",
    "anthropic/claude-3-7-sonnet",
    "claude-3-7-sonnet",
    "anthropic/claude-3-7-sonnet-20250219",
    "claude-3-7-sonnet-20250219",
    "anthropic/claude-3-5-haiku",
    "claude-3-5-haiku",
    "anthropic/claude-3-5-haiku-20241022",
    "claude-3-5-haiku-20241022",
    "anthropic/claude-3-haiku",
    "claude-3-haiku",
    "anthropic/claude-3-haiku-20240307",
    "claude-3-haiku-20240307",
    "anthropic/claude-3-5-sonnet",
    "claude-3-5-sonnet",
    "anthropic/claude-3-5-sonnet-20240620",
    "claude-3-5-sonnet-20240620",
    "anthropic/claude-3-5-sonnet-20241022",
    "claude-3-5-sonnet-20241022",
    "anthropic/claude-3-opus",
    "claude-3-opus",
    "anthropic/claude-3-opus-20240229",
    "claude-3-opus-20240229",
];

/// Whether `model_id` is retired at its provider (see [`RETIRED_MODEL_IDS`]), including a
/// dated snapshot of a retired model.
///
/// Model discovery writes a row for every id a provider's `/models` lists, dated snapshots
/// included (`openai/o4-mini-2025-04-16`); listing each snapshot here as well would be a
/// list nobody could keep complete.
pub fn is_retired(model_id: &str) -> bool {
    RETIRED_MODEL_IDS.contains(&model_id)
        || snapshot_base(model_id).is_some_and(|base| RETIRED_MODEL_IDS.contains(&base))
}

/// The live table's models: the database's, plus seed models the database has never
/// heard of, with every retired model marked inactive.
///
/// `models` must include the database's **inactive** rows ([`crate::db::repo::load_pricing`]
/// returns them). The loaders used to pass only active rows, so a model deactivated in the
/// database looked unknown and came straight back from the seed as active, and
/// deactivation never worked (audit A-029).
///
/// Inactive rows are carried, not dropped. `repo::load_pricing` used to skip them and this
/// function used to remove retired ones, which left a deactivated model with no price at
/// all: the router passes an unpriced model straight through, so an explicit request for
/// one the provider still answers was served and metered at $0 (audit PQ-003). Inactive
/// models never reach the router's candidate set or the catalogue — both read
/// [`PricingTable::all`] — but they still price.
///
/// Seed models are appended in declaration order ([`PricingTable::seed_models`]), after
/// the database's rows, so the table built from the result is the same on every replica.
///
/// A database row whose price is a placeholder — model discovery's guess, `UNVERIFIED` or
/// "discovered, unpriced" ([`crate::engine::reachability::is_placeholder_source`]) — gives
/// way to a seed row that carries a verified price for the same id. The database row used
/// to win whatever it held, and since reachability excludes placeholder-priced models, an
/// organisation whose only key was a provider the first discovery had guessed prices for
/// (Z.ai, Qwen, ...) had no routable model at all while its requests were still billed at
/// the guess (fix round 2 review). The database row's deactivation still holds (A-029):
/// the seed row replaces the price, never an operator's decision to stop offering it.
pub fn merge_with_seed(mut models: Vec<ModelPricing>) -> Vec<ModelPricing> {
    use crate::engine::reachability::is_placeholder_source;
    let seed_models = PricingTable::seed_models();
    let verified_seed: std::collections::HashMap<&str, &ModelPricing> = seed_models
        .iter()
        .filter(|seed| !is_placeholder_source(&seed.source))
        .map(|seed| (seed.model_id.as_str(), seed))
        .collect();
    for model in &mut models {
        if !is_placeholder_source(&model.source) {
            continue;
        }
        if let Some(seed) = verified_seed.get(model.model_id.as_str()) {
            let still_active = model.is_active && seed.is_active;
            *model = (*seed).clone();
            model.is_active = still_active;
        }
    }
    let known: std::collections::HashSet<String> =
        models.iter().map(|m| m.model_id.clone()).collect();
    for seed_model in &seed_models {
        if !known.contains(&seed_model.model_id) {
            models.push(seed_model.clone());
        }
    }
    for model in &mut models {
        if is_retired(&model.model_id) {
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
    ///
    /// Built through [`merge_with_seed`] with no database rows, so the seed fallback — no
    /// `DATABASE_URL`, or an empty `model_pricing` — retires exactly what a database-backed
    /// replica retires, instead of offering models the provider has shut down.
    pub fn seed() -> PricingSnapshot {
        PricingSnapshot {
            table: Arc::new(PricingTable::from_models(merge_with_seed(Vec::new()))),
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
/// When a provider changes its cache policy, change the arm here and, in a new migration,
/// the `cache_read_bp` / `cache_write_bp` columns of the affected rows
/// (`docs/runbooks/pricing-update.md`).
fn cache_rates_for(model: &ModelPricing) -> CachePricing {
    let bare = model
        .model_id
        .split_once('/')
        .map(|(_, bare)| bare)
        .unwrap_or(&model.model_id);
    match model.provider.as_str() {
        // Anthropic: reads at 10% of input, writes at 125% (the cost of populating a
        // five-minute cache entry, the only lifetime the adapter creates). Two cheaper
        // read classes: 2.5% on Fable 5.1, 5% on Opus 5.5 and Sonnet 5.5. Verified
        // 2026-10-25 against the pricing page's cache table and footnotes.
        "anthropic" => CachePricing {
            read_bp: match bare {
                "claude-fable-5-1" => 250,
                "claude-opus-5-5" | "claude-sonnet-5-5" => 500,
                _ => 1_000,
            },
            write_bp: 12_500,
        },
        // OpenAI, verified 2026-10-25 against the pricing table and the prompt-caching
        // guide. GPT-5.6 and later (the GPT-6 family included) charge for cache writes —
        // 1.25x input for the default 30-minute lifetime, the only one Chat Completions
        // can create — and read at 10% (5% on GPT-6.1 Sol). Earlier models make no
        // separate write charge and read at 10% (GPT-5 to 5.5), 25% (GPT-4.1, o3,
        // o4-mini) or 50% (GPT-4o). GPT-4 Turbo and older have no cached price at all.
        // The family is matched by name prefix, so the more specific prefixes come first.
        "openai" => {
            let (read_bp, write_bp) = if bare.starts_with("gpt-6.1-sol") {
                (500, 12_500)
            } else if bare.starts_with("gpt-6") || bare.starts_with("gpt-5.6") {
                (1_000, 12_500)
            } else if bare.starts_with("gpt-5") {
                (1_000, 10_000)
            } else if bare.starts_with("gpt-4o") {
                (5_000, 10_000)
            } else if bare.starts_with("gpt-4.1") || bare == "o3" || bare == "o4-mini" {
                (2_500, 10_000)
            } else {
                (10_000, 10_000)
            };
            CachePricing { read_bp, write_bp }
        }
        // Google AI Studio and Vertex bill identically: implicit cache reads at 10% of
        // input, no separate write charge. (Previously seeded at 25% — a stale figure
        // that over-billed every cached token two and a half times.) Gemini 4 Argon reads
        // at 5% ($0.10 against $2.00). Verified 2026-10-25 for the Gemini API; Vertex's
        // parity is not re-verified (PQ-014). Explicit-cache *storage* is billed per
        // token-hour, not per request, and is not something the gateway creates.
        "google" | "vertex" => CachePricing {
            read_bp: if bare == "gemini-4-argon" { 500 } else { 1_000 },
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
/// threshold, and a higher rate for the *whole* request once it crosses it — Google,
/// OpenAI, Anthropic (Haiku 5.5) and xAI bill this way, against context windows several
/// times the threshold. A flat price under-bills every long-context request on a model
/// sold specifically for long context, so each row here carries its real second band.
/// Thresholds are "strictly more than" ([`LongContextTier::threshold_tokens`]).
fn long_context_tier_for(model: ModelPricing) -> ModelPricing {
    let bare = model
        .model_id
        .split_once('/')
        .map(|(_, bare)| bare)
        .unwrap_or(&model.model_id);
    match (model.provider.as_str(), bare) {
        // Gemini Pro tiers rise past 200k ("prompts > 200k tokens"): 2.5 Pro to
        // $2.50/$15.00, 3.1 Pro Preview to $4.00/$18.00. Verified 2026-10-25.
        ("google" | "vertex", "gemini-2.5-pro") => with_long_context(model, 200_000, 2.50, 15.00),
        ("google" | "vertex", "gemini-3.1-pro-preview") => {
            with_long_context(model, 200_000, 4.00, 18.00)
        }
        // OpenAI: ">272K input tokens" bills the full request at 2x input (and cache) and
        // 1.5x output, on the GPT-6 family, GPT-5.6, GPT-5.5 and GPT-5.4. Verified
        // 2026-10-25 against the pricing table's long-context columns.
        ("openai", "gpt-6-astra") => with_long_context(model, 272_000, 20.00, 75.00),
        ("openai", "gpt-6.1-sol" | "gpt-6-sol") => with_long_context(model, 272_000, 4.00, 15.00),
        ("openai", "gpt-6-luna") => with_long_context(model, 272_000, 0.20, 0.75),
        ("openai", "gpt-5.6-sol") => with_long_context(model, 272_000, 8.00, 30.00),
        ("openai", "gpt-5.6-terra") => with_long_context(model, 272_000, 4.00, 18.00),
        ("openai", "gpt-5.6-luna") => with_long_context(model, 272_000, 0.40, 1.80),
        ("openai", "gpt-5.5") => with_long_context(model, 272_000, 10.00, 45.00),
        ("openai", "gpt-5.4") => with_long_context(model, 272_000, 5.00, 22.50),
        // Claude Haiku 5.5 is priced by prompt length: over 100,000 tokens (cache reads
        // and writes included) the whole request bills at $0.50/$2.50. Every other
        // current Claude model bills its full 1M window at the standard rate. Verified
        // 2026-10-25.
        ("anthropic", "claude-haiku-5-5") => with_long_context(model, 100_000, 0.50, 2.50),
        // xAI bills ALL tokens at the higher band once the prompt *reaches* 200k, hence
        // 199,999 under the strictly-more-than rule. 4.6/4.5: $4.00/$12.00; 4.3:
        // $2.50/$5.00. Verified 2026-09-21 (outside the 2026-10-25 audit).
        ("grok", "grok-4.6" | "grok-4.5") => with_long_context(model, 199_999, 4.00, 12.00),
        ("grok", "grok-4.3") => with_long_context(model, 199_999, 2.50, 5.00),
        // MiniMax M3 doubles past 512k of prompt: $0.60/$2.40 is the *list* rate, kept
        // rather than the promo'd effective rate so a promo withdrawal cannot silently
        // under-bill. Verified 2026-09-21.
        ("minimax", "MiniMax-M3") => with_long_context(model, 524_288, 0.60, 2.40),
        _ => model,
    }
}

/// A provider price change announced for a future date.
///
/// The pricing table holds one price per model and nothing applies a dated change on its
/// own: a human has to commit the new price (the runbook's SQL) on the day. These are
/// the announced changes on the 2026-10-25 price sheets, so the gateway can say loudly
/// when one is overdue — [`overdue_price_changes`] — instead of quietly billing the old
/// rate after the provider has moved (audit PQ-010).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScheduledPriceChange {
    pub model_id: &'static str,
    /// First UTC day the provider bills the new price.
    pub effective_from: chrono::NaiveDate,
    pub input_per_mtok_mc: i64,
    pub output_per_mtok_mc: i64,
}

/// Announced provider price changes still ahead on 2026-10-25.
pub fn scheduled_price_changes() -> Vec<ScheduledPriceChange> {
    let day = |y, m, d| chrono::NaiveDate::from_ymd_opt(y, m, d).expect("valid date");
    vec![
        // Gemini 4 Argon: "$2.00 through November 30, 2026. $4.00 starting December 1".
        ScheduledPriceChange {
            model_id: "google/gemini-4-argon",
            effective_from: day(2026, 12, 1),
            input_per_mtok_mc: 4_000_000,
            output_per_mtok_mc: 20_000_000,
        },
        // Gemini 3.8 and 3.6 Flash: "$0.75 through December 31, 2026. $1.50 starting
        // January 1, 2027" (output $3.75 -> $7.50).
        ScheduledPriceChange {
            model_id: "google/gemini-3.8-flash",
            effective_from: day(2027, 1, 1),
            input_per_mtok_mc: 1_500_000,
            output_per_mtok_mc: 7_500_000,
        },
        ScheduledPriceChange {
            model_id: "google/gemini-3.6-flash",
            effective_from: day(2027, 1, 1),
            input_per_mtok_mc: 1_500_000,
            output_per_mtok_mc: 7_500_000,
        },
    ]
}

/// One line per announced price change whose date has passed while `table` still bills
/// something other than the announced price. Empty when nothing is overdue.
pub fn overdue_price_changes(table: &PricingTable, today: chrono::NaiveDate) -> Vec<String> {
    scheduled_price_changes()
        .into_iter()
        .filter(|change| today >= change.effective_from)
        .filter_map(|change| {
            let model = table.get_exact(change.model_id)?;
            let current = (
                model.input_per_mtok.as_i64(),
                model.output_per_mtok.as_i64(),
            );
            let announced = (change.input_per_mtok_mc, change.output_per_mtok_mc);
            (current != announced).then(|| {
                format!(
                    "{}: the provider bills {}/{} µ¢ per Mtok from {}, the table still bills \
                     {}/{} — apply the scheduled change in docs/runbooks/pricing-update.md",
                    change.model_id,
                    announced.0,
                    announced.1,
                    change.effective_from,
                    current.0,
                    current.1,
                )
            })
        })
        .collect()
}

/// The models a virtual request (`auto`, `balanced`, ...) is baselined on, first active
/// one within the plan wins (after `AEGIS_AUTO_ANCHOR_MODEL`): the mainstream default a
/// caller would otherwise have named. OpenAI shuts GPT-5 down on 2026-12-11 and GPT-4o on
/// 2027-01-14 (docs/pricing/official-prices-2026-10-25.md); GPT-6 Sol is the current
/// premium model nearest GPT-4o's price ($2 / $10 against $2.50 / $10) with no announced
/// shutdown, so the baseline carries on at about the same level instead of falling through
/// to the most expensive model in the table (integration review, release 2).
pub const VIRTUAL_BASELINE_ANCHORS: [&str; 3] =
    ["openai/gpt-4o", "openai/gpt-5", "openai/gpt-6-sol"];

/// Unpriced models this process has already reported (see [`PricingTable::metered_cost`]).
static UNPRICED_REPORTED: once_cell::sync::Lazy<dashmap::DashSet<String>> =
    once_cell::sync::Lazy::new(dashmap::DashSet::new);

/// Whether the "too many unpriced models to report each one" line has been logged.
static UNPRICED_REPORT_FULL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// How many distinct unpriced models one process reports individually. The served model
/// of a passthrough is the tenant's own `model` string (an unknown model on a BYOK key or
/// a custom endpoint that answers to anything), so without a cap any organisation could
/// grow this process-wide set — shared by every tenant — without bound, one request per
/// entry (integration review, release 2).
pub(crate) const MAX_UNPRICED_REPORTED: usize = 1024;

/// How much of an unpriced model's name is kept and logged: enough for any real model id
/// (the longest Bedrock inference-profile ARNs are about 100 characters).
pub(crate) const MAX_REPORTED_MODEL_CHARS: usize = 128;

/// `model`, cut to [`MAX_REPORTED_MODEL_CHARS`] characters for a log line or a report key.
pub(crate) fn reported_model_name(model: &str) -> &str {
    match model.char_indices().nth(MAX_REPORTED_MODEL_CHARS) {
        Some((cut, _)) => &model[..cut],
        None => model,
    }
}

/// True the first time this process meters a request on `model` without a price, for the
/// first [`MAX_UNPRICED_REPORTED`] distinct models; past that, nothing more is stored and
/// one line says so.
fn first_report_of_unpriced(model: &str) -> bool {
    first_report_in(&UNPRICED_REPORTED, &UNPRICED_REPORT_FULL, model)
}

/// [`first_report_of_unpriced`] over a given set, so the cap is testable without filling
/// the process-wide one other tests share.
fn first_report_in(
    reported: &dashmap::DashSet<String>,
    full: &std::sync::atomic::AtomicBool,
    model: &str,
) -> bool {
    let key = reported_model_name(model);
    if reported.contains(key) {
        return false;
    }
    if reported.len() >= MAX_UNPRICED_REPORTED {
        if !full.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::warn!(
                limit = MAX_UNPRICED_REPORTED,
                "more distinct unpriced models served than this process reports one by one; \
                 further unpriced models are metered at $0 without a warning each"
            );
        }
        return false;
    }
    reported.insert(key.to_string())
}

/// The model a dated snapshot id belongs to: `openai/o4-mini-2025-04-16` →
/// `openai/o4-mini`, `claude-opus-4-1-20250805` → `claude-opus-4-1`,
/// `claude-opus-4-5@20251101` → `claude-opus-4-5`. `None` when `name` carries no
/// `-YYYY-MM-DD` (OpenAI), `-YYYYMMDD` (Anthropic) or `@YYYYMMDD` / `@YYYY-MM-DD` (the
/// Vertex spelling) suffix. Migration 0028 strips the same three shapes.
///
/// Used to decide retirement — a snapshot of a retired model is retired with it — and to
/// price a discovered snapshot as its model, deliberately *not* by
/// [`PricingTable::resolve`], whose compact-date rule is stricter (see
/// `date_suffix_stripping_is_precise`).
pub fn snapshot_base(name: &str) -> Option<&str> {
    // A calendar date, `YYYYMMDD` or `YYYY-MM-DD`, starting `20`.
    let is_date = |date: &str| {
        let digits: String = match date.as_bytes() {
            [_, _, _, _, b'-', _, _, b'-', _, _] => date.replace('-', ""),
            bytes if bytes.len() == 8 => date.to_string(),
            _ => return false,
        };
        digits.len() == 8
            && digits.bytes().all(|b| b.is_ascii_digit())
            && digits.starts_with("20")
            && (1..=12).contains(&digits[4..6].parse::<u32>().unwrap_or(0))
            && (1..=31).contains(&digits[6..8].parse::<u32>().unwrap_or(0))
    };
    [11, 9].into_iter().find_map(|suffix_len| {
        let at = name.len().checked_sub(suffix_len)?;
        if at == 0 || !name.is_char_boundary(at) {
            return None;
        }
        let (base, suffix) = name.split_at(at);
        let date = suffix.strip_prefix(['-', '@'])?;
        is_date(date).then_some(base)
    })
}

/// Strip a trailing `-YYYY-MM-DD` snapshot suffix, if present.
fn strip_date_suffix(name: &str) -> Option<&str> {
    let bytes = name.as_bytes();
    // A caller-supplied model name can hold any UTF-8; splitting inside a character would
    // panic the request.
    if bytes.len() < 11 || !name.is_char_boundary(bytes.len() - 11) {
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
    fn a_verified_seed_price_supersedes_a_placeholder_database_row_but_not_its_deactivation() {
        // Fix round 2 review: a database row discovery wrote at a guessed price kept
        // winning over the seed's verified one — billed at the guess, and (as a
        // placeholder) never routable, so an org whose only key was that provider's had
        // no model to route to.
        let seeded = table().get("openai/gpt-4o-mini").expect("seeded").clone();
        for source in [
            "Discovered via live openai /models endpoint 2026-09-02".to_string(),
            format!("Discovered via live openai /models endpoint 2026-10-01 — {UNVERIFIED}"),
        ] {
            let mut guessed = seeded.clone();
            guessed.input_per_mtok = MicroCents(2_500_000);
            guessed.output_per_mtok = MicroCents(10_000_000);
            guessed.source = source;
            let merged = PricingTable::from_models(merge_with_seed(vec![guessed.clone()]));
            let row = merged.get_exact("openai/gpt-4o-mini").unwrap();
            assert_eq!(row.input_per_mtok, seeded.input_per_mtok);
            assert_eq!(row.source, seeded.source);
            assert!(row.is_active);

            // An operator's deactivation of the placeholder row still holds.
            guessed.is_active = false;
            let merged = PricingTable::from_models(merge_with_seed(vec![guessed]));
            let row = merged.get_exact("openai/gpt-4o-mini").unwrap();
            assert_eq!(row.input_per_mtok, seeded.input_per_mtok);
            assert!(!row.is_active);
        }

        // A verified database row is the database's business, whatever the seed says.
        let mut operator = seeded.clone();
        operator.input_per_mtok = MicroCents(123_456);
        operator.source = "operator — verified 2026-10-26".to_string();
        let merged = PricingTable::from_models(merge_with_seed(vec![operator]));
        assert_eq!(
            merged
                .get_exact("openai/gpt-4o-mini")
                .unwrap()
                .input_per_mtok,
            MicroCents(123_456)
        );
    }

    #[test]
    fn lq004_retired_models_stay_priced_but_are_never_routed() {
        // Changed by the 2026-10-25 pricing audit (PQ-003) and the hotfix review (A-029): a
        // retired model used to be dropped from the merged table, which left it unpriced,
        // and the router passes an unpriced model straight through and meters it at $0. It
        // is now carried as inactive: still never routable (the router and the catalogue
        // read `all()`, which holds active models only), but priced.
        let seed_only = merge_with_seed(Vec::new());
        let mut retired_row = table()
            .get_exact("google/gemini-2.5-flash")
            .expect("seeded")
            .clone();
        // A database row discovery re-activated: still retired.
        retired_row.is_active = true;
        let with_db_row = merge_with_seed(vec![retired_row]);
        for merged in [seed_only, with_db_row] {
            for retired in RETIRED_MODEL_IDS {
                assert!(
                    !merged.iter().any(|m| m.model_id == *retired && m.is_active),
                    "{retired} is retired at the provider and must not be routable"
                );
            }
            assert!(merged.iter().any(|m| m.model_id == "openai/gpt-4o-mini"));

            let live = PricingTable::from_models(merged);
            assert!(!live.all().any(|m| is_retired(&m.model_id)));
            for retired in [
                "google/gemini-2.5-flash",
                "google/gemini-2.5-flash-lite",
                "google/gemini-2.5-pro",
                "vertex/gemini-2.5-flash",
                "vertex/gemini-2.5-flash-lite",
                "vertex/gemini-2.5-pro",
            ] {
                let model = live
                    .get_exact(retired)
                    .unwrap_or_else(|| panic!("{retired} must stay priced"));
                assert!(!model.is_active, "{retired} must not be routable");
                assert!(
                    model.input_per_mtok.as_i64() > 0,
                    "{retired} keeps its price"
                );
            }
            let flash = live
                .get_exact("google/gemini-2.5-flash")
                .expect("a retired model stays in the table");
            assert_eq!(
                flash.cost(1_000_000, 0),
                MicroCents(300_000),
                "and stays priced at its last official rate"
            );
            // With both retired, the bare name keeps pointing at Google's row, not
            // Vertex's: the seed is declared Google first and appended in that order.
            assert_eq!(
                live.get("gemini-2.5-flash").map(|m| m.model_id.as_str()),
                Some("google/gemini-2.5-flash")
            );
        }
    }

    #[test]
    fn pq003_merge_keeps_a_deactivated_database_row_priced() {
        // Repro: a database row deactivated by an operator (or migration 0026/0028) used to
        // be skipped by `load_pricing`, so the model vanished from the table, the router
        // passed an explicit request for it straight through as "not in the pricing
        // table", and the request was metered at $0 while the provider billed it.
        let mut deactivated = table().get_exact("openai/gpt-4o").expect("seeded").clone();
        deactivated.is_active = false;
        let live = PricingTable::from_models(merge_with_seed(vec![deactivated]));

        assert!(
            !live.all().any(|m| m.model_id == "openai/gpt-4o"),
            "a deactivated model is never routed to or listed"
        );
        let usage = crate::types::TokenUsage {
            input_tokens: 1_000,
            output_tokens: 500,
            ..Default::default()
        };
        assert_eq!(
            live.cost_of("openai/gpt-4o", &usage),
            Some(MicroCents(7_500)),
            "but an explicit request for it is still billed at its price"
        );
    }

    #[test]
    fn pq003_an_active_model_takes_a_bare_name_from_a_retired_one() {
        // Retired rows now stay in the table. The bare `gemini-2.5-flash` must still reach
        // an *active* model serving that name (Vertex) rather than the retired Gemini API
        // row that happened to be inserted first.
        let mut table = PricingTable::new();
        let mut retired = table_row("google/gemini-2.5-flash");
        retired.is_active = false;
        table.insert(retired);
        table.insert(table_row("vertex/gemini-2.5-flash"));
        assert_eq!(
            table.resolve("gemini-2.5-flash"),
            Some("vertex/gemini-2.5-flash")
        );

        // And the reverse order keeps the active owner.
        let mut table = PricingTable::new();
        table.insert(table_row("vertex/gemini-2.5-flash"));
        let mut retired = table_row("google/gemini-2.5-flash");
        retired.is_active = false;
        table.insert(retired);
        assert_eq!(
            table.resolve("gemini-2.5-flash"),
            Some("vertex/gemini-2.5-flash")
        );
    }

    #[test]
    fn pq002_an_aggregator_row_never_takes_over_a_retired_models_canonical_id() {
        // `openrouter/openai/gpt-4-turbo` (written by model discovery) has OpenAI's
        // canonical id as its part after the first `/`. With the direct row retired it used
        // to take that id over, in whichever order the rows arrived: an explicit request for
        // the retired model was priced at the aggregator's placeholder and dispatched
        // through OpenRouter.
        let mut direct = table_row("openai/gpt-4-turbo");
        direct.is_active = false;
        direct.input_per_mtok = MicroCents::from_usd_per_mtok(10.0);
        let mut aggregator = table_row("openrouter/openai/gpt-4-turbo");
        aggregator.input_per_mtok = MicroCents::from_usd_per_mtok(2.5);
        for rows in [
            vec![direct.clone(), aggregator.clone()],
            vec![aggregator.clone(), direct.clone()],
        ] {
            let table = PricingTable::from_models(rows);
            assert_eq!(
                table.resolve("openai/gpt-4-turbo"),
                Some("openai/gpt-4-turbo")
            );
            assert_eq!(
                table.cost("openai/gpt-4-turbo", 1_000_000, 0),
                Some(MicroCents(10_000_000))
            );
            assert_eq!(
                table.resolve("openrouter/openai/gpt-4-turbo"),
                Some("openrouter/openai/gpt-4-turbo")
            );
        }

        // With no direct row at all, the aggregator may still serve the name, as before.
        let table = PricingTable::from_models(vec![aggregator]);
        assert_eq!(
            table.resolve("openai/gpt-4-turbo"),
            Some("openrouter/openai/gpt-4-turbo")
        );
    }

    #[test]
    fn pq003_an_inactive_bare_named_row_never_takes_a_bare_name_from_an_active_model() {
        // A database can hold a bare-named row (`claude-sonnet-4-6`). Inserting an
        // inactive one used to point the bare name at it unconditionally, away from the
        // active `anthropic/claude-sonnet-4-6`.
        let mut bare = table_row("claude-sonnet-4-6");
        bare.is_active = false;
        let canonical = table_row("anthropic/claude-sonnet-4-6");
        for rows in [
            vec![bare.clone(), canonical.clone()],
            vec![canonical.clone(), bare.clone()],
        ] {
            let table = PricingTable::from_models(rows);
            assert_eq!(
                table.resolve("claude-sonnet-4-6"),
                Some("anthropic/claude-sonnet-4-6")
            );
            assert!(
                table.get_exact("claude-sonnet-4-6").is_some(),
                "still priced"
            );
        }

        // An *active* bare-named row keeps its own name, in either order, as it always did.
        let mut active_bare = bare.clone();
        active_bare.is_active = true;
        for rows in [
            vec![active_bare.clone(), canonical.clone()],
            vec![canonical.clone(), active_bare.clone()],
        ] {
            let table = PricingTable::from_models(rows);
            assert_eq!(
                table.resolve("claude-sonnet-4-6"),
                Some("claude-sonnet-4-6")
            );
        }
    }

    #[test]
    fn bare_names_shared_by_two_providers_reach_the_models_own_provider_in_every_process() {
        // The seed fallback (no DATABASE_URL, and `AppState::for_tests`) used to append
        // seed models in `HashMap` order, so which of two active rows owned a shared bare
        // name changed from one process — and one table — to the next.
        for _ in 0..16 {
            let table = PricingSnapshot::seed().table;
            assert_eq!(
                table.resolve("claude-sonnet-4-6"),
                Some("anthropic/claude-sonnet-4-6")
            );
            assert_eq!(
                table.resolve("claude-haiku-4-5"),
                Some("anthropic/claude-haiku-4-5")
            );
            assert_eq!(
                table.resolve("gemini-3.6-flash"),
                Some("google/gemini-3.6-flash")
            );
            assert_eq!(
                table.resolve("gemini-3.1-pro-preview"),
                Some("google/gemini-3.1-pro-preview")
            );
        }
        let merged = merge_with_seed(Vec::new());
        let position = |id: &str| merged.iter().position(|m| m.model_id == id).unwrap();
        assert!(position("anthropic/claude-sonnet-4-6") < position("bedrock/claude-sonnet-4-6"));
        assert!(position("google/gemini-3.6-flash") < position("vertex/gemini-3.6-flash"));
    }

    #[test]
    fn pq004_a_price_alias_is_dispatched_as_requested_and_billed_as_its_target() {
        // `gemini-pro-latest` and `gemini-flash-latest` used to be ordinary aliases, so a
        // request for one was *dispatched* to Google as gemini-3.1-pro-preview or
        // gemini-3.6-flash: a model the caller did not name, on a chain Google does not
        // document for the first (CLAUDE.md rule 4). Every spelling now resolves to a row
        // of its own id, which the router serves and the adapter sends as is, carrying
        // every price of its target, the >200k band included.
        let table = PricingTable::from_models(merge_with_seed(Vec::new()));
        let short = crate::types::TokenUsage {
            input_tokens: 10_001,
            cached_input_tokens: 3_003,
            output_tokens: 777,
            ..Default::default()
        };
        let long = crate::types::TokenUsage {
            input_tokens: 250_001,
            ..short
        };
        assert_eq!(
            PRICE_ALIASES.len(),
            4,
            "the four names the price sheet lists"
        );
        for &(name, target, display_name) in PRICE_ALIASES {
            let bare = name.split_once('/').unwrap().1;
            for spelling in [name, bare] {
                assert_eq!(table.resolve(spelling), Some(name), "{spelling}");
                assert!(is_price_alias(spelling));
                for usage in [short, long] {
                    assert_eq!(
                        table.cost_of(spelling, &usage),
                        table.cost_of(target, &usage),
                        "{spelling} bills as {target}"
                    );
                }
            }
            let row = table.get_exact(name).unwrap();
            assert_eq!(row.display_name, display_name);
            assert!(!row.is_active, "{name} is never offered or routed");
            assert!(table.get_active(name).is_none());
            assert!(!table.all().any(|m| m.model_id == name));
            assert!(row.source.contains(target), "{}", row.source);
        }
        assert!(!is_price_alias("google/gemini-3.6-flash"));
    }

    #[test]
    fn pq004_a_price_alias_replaces_a_stale_database_row_and_follows_its_targets_price() {
        // The live database holds `google/gemini-flash-latest` at discovery's $0.10/$0.40
        // and a bare `gemini-pro-latest` row; neither may bill. And when Google raises 3.6
        // Flash on 2027-01-01, the floating name must follow without its own migration.
        let mut stale = table_row("google/gemini-flash-latest");
        stale.input_per_mtok = MicroCents::from_usd_per_mtok(0.10);
        stale.is_active = true;
        let mut bare = table_row("gemini-pro-latest");
        bare.provider = "google".into();
        bare.is_active = true;
        let mut models = merge_with_seed(vec![stale, bare]);
        for model in &mut models {
            if model.model_id == "google/gemini-3.6-flash" {
                model.input_per_mtok = MicroCents::from_usd_per_mtok(1.50);
            }
        }
        let table = PricingTable::from_models(models);
        let flash = table.get("gemini-flash-latest").unwrap();
        assert_eq!(flash.model_id, "google/gemini-flash-latest");
        assert_eq!(flash.input_per_mtok, MicroCents::from_usd_per_mtok(1.50));
        assert!(!flash.is_active);
        assert_eq!(
            table.resolve("gemini-pro-latest"),
            Some("google/gemini-pro-latest")
        );
        assert!(!table.all().any(|m| m.model_id.contains("-latest")));
    }

    #[test]
    fn pq002_a_dated_snapshot_of_a_retired_model_is_retired_with_it() {
        assert_eq!(
            snapshot_base("openai/o4-mini-2025-04-16"),
            Some("openai/o4-mini")
        );
        assert_eq!(
            snapshot_base("anthropic/claude-opus-4-1-20250805"),
            Some("anthropic/claude-opus-4-1")
        );
        assert_eq!(snapshot_base("gpt-4o"), None);
        assert_eq!(snapshot_base("mistral/mistral-large-2512"), None);
        assert_eq!(snapshot_base("model-12345678"), None, "not a date");
        assert_eq!(snapshot_base("model-20251399"), None, "no 13th month");
        assert_eq!(
            snapshot_base("anthropic/claude-opus-4-5@20251101"),
            Some("anthropic/claude-opus-4-5")
        );
        assert_eq!(
            snapshot_base("openai/gpt-5.4-mini@2026-03-17"),
            Some("openai/gpt-5.4-mini")
        );
        assert_eq!(snapshot_base("gemini-2.0-flash-001"), None);
        assert_eq!(snapshot_base("gpt-4o-mini-tts"), None);
        assert_eq!(snapshot_base("o4-mini-2025-04"), None, "no day");
        assert_eq!(snapshot_base("-20251101"), None, "no model");
        // Multi-byte names never panic, here or in `resolve`.
        assert_eq!(snapshot_base("modèle-ééééé"), None);
        assert_eq!(
            PricingTable::with_seed_data().resolve("ééééééééééééé"),
            None
        );

        assert!(is_retired("openai/o4-mini-2025-04-16"));
        assert!(is_retired("openai/gpt-4.1-nano-2025-04-14"));
        assert!(is_retired("anthropic/claude-3-5-haiku-20241022"));
        assert!(
            !is_retired("openai/gpt-4o-2024-08-06"),
            "gpt-4o is still served"
        );
        assert!(!is_retired("anthropic/claude-haiku-4-5-20251001"));

        let mut snapshot = table_row("openai/o4-mini-2025-04-16");
        snapshot.is_active = true;
        let merged = merge_with_seed(vec![snapshot]);
        assert!(
            !merged
                .iter()
                .any(|m| m.model_id == "openai/o4-mini-2025-04-16" && m.is_active),
            "a discovered snapshot of a shut-down model is never routable"
        );
    }

    #[test]
    fn pq003_a_virtual_model_never_anchors_its_savings_on_a_retired_model() {
        // OpenAI shuts GPT-4o down on 2027-01-14. Once it is retired, `auto` must anchor on
        // a model that can still be served, not on the inactive row now kept for pricing.
        let mut models = merge_with_seed(Vec::new());
        for model in &mut models {
            if model.model_id == "openai/gpt-4o" {
                model.is_active = false;
            }
        }
        let table = PricingTable::from_models(models.clone());
        let anchor = table.anchor_model_for("auto", None).unwrap();
        assert_eq!(anchor.model_id, "openai/gpt-5");

        for model in &mut models {
            if model.model_id == "openai/gpt-5" {
                model.is_active = false;
            }
        }
        let table = PricingTable::from_models(models.clone());
        let anchor = table.anchor_model_for("auto", None).unwrap();
        assert!(anchor.is_active, "{}", anchor.model_id);
        assert_eq!(anchor.model_id, "openai/gpt-6-sol");
        // A request that names the retired model is still its own baseline.
        assert_eq!(
            table
                .anchor_model_for("openai/gpt-4o", None)
                .unwrap()
                .model_id,
            "openai/gpt-4o"
        );
    }

    #[test]
    fn a_virtual_models_last_resort_baseline_is_never_the_most_expensive_model() {
        // Integration review (release 2): with every named anchor retired, `auto` fell
        // through to the dearest active model — GPT-6 Astra or Fable at $10 / $50, four
        // times GPT-4o — and every `auto` request's savings, and the fee on them, with it.
        let mut models = merge_with_seed(Vec::new());
        for model in &mut models {
            if VIRTUAL_BASELINE_ANCHORS.contains(&model.model_id.as_str()) {
                model.is_active = false;
            }
        }
        let table = PricingTable::from_models(models);
        let dearest = table
            .all()
            .filter(|m| m.supports_chat)
            .map(|m| m.blended_per_mtok())
            .max()
            .unwrap();
        let gpt_4o = table.get("openai/gpt-4o").unwrap().blended_per_mtok();
        for mode in ["auto", "balanced", "quality", "economy"] {
            let anchor = table.anchor_model_for(mode, None).unwrap();
            assert!(anchor.is_active);
            assert!(
                anchor.tier <= ModelTier::Premium,
                "{mode}: {}",
                anchor.model_id
            );
            assert!(
                anchor.blended_per_mtok() < dearest,
                "{mode}: {}",
                anchor.model_id
            );
            assert!(
                anchor.blended_per_mtok().as_i64() <= gpt_4o.as_i64() * 2,
                "{mode}: {} is more than twice GPT-4o's price",
                anchor.model_id
            );
        }
        // A plan ceiling still caps it.
        let anchor = table
            .anchor_model_for("auto", Some(ModelTier::Mid))
            .unwrap();
        assert!(anchor.tier <= ModelTier::Mid);
    }

    #[test]
    fn pq006_a_dated_snapshot_with_no_row_is_billed_as_its_model_and_sent_as_requested() {
        // Anthropic's `-YYYYMMDD` and Vertex's `@date` snapshot ids are not stripped by
        // `resolve()`, so a provider-qualified one with no row of its own was passed
        // through unpriced and metered at $0 while Anthropic billed it.
        let table = PricingTable::from_models(merge_with_seed(Vec::new()));
        let usage = crate::types::TokenUsage {
            input_tokens: 10_000,
            cached_input_tokens: 2_000,
            output_tokens: 1_000,
            ..Default::default()
        };
        for (snapshot, model) in [
            (
                "anthropic/claude-haiku-4-5-20251001",
                "anthropic/claude-haiku-4-5",
            ),
            (
                "anthropic/claude-opus-4-5@20251101",
                "anthropic/claude-opus-4-5",
            ),
            (
                "anthropic/claude-opus-4-1-20250805",
                "anthropic/claude-opus-4-1",
            ),
        ] {
            assert_eq!(
                table.resolve(snapshot),
                None,
                "{snapshot}: the router sees it as unknown, so it is sent upstream unchanged"
            );
            assert_eq!(
                table.cost_of(snapshot, &usage),
                table.cost_of(model, &usage),
                "{snapshot} bills as {model}"
            );
            assert!(table.metered_cost(snapshot, &usage) > MicroCents::ZERO);
            assert_eq!(
                table.baseline_of(snapshot, &usage, MicroCents::ZERO),
                table.metered_cost(snapshot, &usage),
                "a request for the snapshot is its own baseline"
            );
            // The two-count form the budget projection uses prices it the same way
            // (integration review, release 2: it read `get` and projected $0).
            assert_eq!(
                table.cost(snapshot, 10_000, 1_000),
                table.cost(model, 10_000, 1_000),
                "{snapshot} projects as {model}"
            );
            assert_eq!(
                table.billing_row(snapshot).unwrap().input_cost_of(&usage),
                table.get(model).unwrap().input_cost_of(&usage),
                "{snapshot}'s input/output split is its model's"
            );
        }
        // Not a snapshot: still no invented price.
        assert_eq!(table.cost_of("anthropic/claude-haiku-9-9", &usage), None);
        assert_eq!(
            table.cost("anthropic/claude-haiku-9-9", 10_000, 1_000),
            None
        );
    }

    #[test]
    fn pq006_an_unpriced_model_is_reported_once_per_process_not_per_request() {
        let model = format!("custom/pq006-{}", std::process::id());
        assert!(first_report_of_unpriced(&model));
        assert!(!first_report_of_unpriced(&model));
        assert!(!first_report_of_unpriced(&model));
    }

    #[test]
    fn the_unpriced_report_set_is_bounded_however_many_models_a_tenant_names() {
        // Integration review (release 2): every distinct unpriced served model — a
        // tenant-chosen string on a BYOK passthrough — was kept for the life of the
        // process, at full length, in a set every tenant shares.
        let reported = dashmap::DashSet::new();
        let full = std::sync::atomic::AtomicBool::new(false);
        let long = "x".repeat(10_000);
        for i in 0..MAX_UNPRICED_REPORTED * 3 {
            first_report_in(&reported, &full, &format!("custom/{i}-{long}"));
        }
        assert_eq!(reported.len(), MAX_UNPRICED_REPORTED);
        assert!(full.load(std::sync::atomic::Ordering::Relaxed));
        assert!(reported
            .iter()
            .all(|m| m.chars().count() <= MAX_REPORTED_MODEL_CHARS));
        // A model already reported stays reported; a new one past the cap is not stored.
        assert!(!first_report_in(
            &reported,
            &full,
            &format!("custom/0-{long}")
        ));
        assert!(!first_report_in(&reported, &full, "custom/new"));
        assert_eq!(reported.len(), MAX_UNPRICED_REPORTED);
    }

    #[test]
    fn a_reported_model_name_is_cut_on_a_character_boundary() {
        assert_eq!(reported_model_name("openai/gpt-4o"), "openai/gpt-4o");
        let long = "é".repeat(MAX_REPORTED_MODEL_CHARS + 10);
        let cut = reported_model_name(&long);
        assert_eq!(cut.chars().count(), MAX_REPORTED_MODEL_CHARS);
    }

    fn table_row(id: &str) -> ModelPricing {
        let provider = id.split_once('/').map(|(p, _)| p).unwrap_or("test");
        m(
            id,
            provider,
            id,
            ModelTier::Mid,
            1.0,
            2.0,
            128_000,
            true,
            true,
            "test".into(),
        )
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
        //
        // Changed by the 2026-10-25 pricing audit: Google bills "prompts <= 200k tokens"
        // at the base rate, so exactly 200,000 is the last base-rate prompt and 200,001 the
        // first long one. The tier used to switch at 200,000 itself.
        let t = table();
        let model = t.get_exact("google/gemini-2.5-pro").expect("seeded");

        let per_token_below = model
            .cost_of(&crate::types::TokenUsage {
                input_tokens: 200_000,
                ..Default::default()
            })
            .as_i64() as f64
            / 200_000.0;
        let per_token_above = model
            .cost_of(&crate::types::TokenUsage {
                input_tokens: 200_001,
                ..Default::default()
            })
            .as_i64() as f64
            / 200_001.0;

        assert!(
            per_token_above > per_token_below * 1.9,
            "past the threshold the input rate roughly doubles: {per_token_below} -> \
             {per_token_above}"
        );
        // $1.25 x 0.2M exactly, and $2.50 x 200,001 tokens.
        assert_eq!(model.cost(200_000, 0), MicroCents(250_000));
        assert_eq!(model.cost(200_001, 0), MicroCents(500_003));
    }

    #[test]
    fn pq009_a_prompt_exactly_at_a_long_context_threshold_bills_at_the_base_rate() {
        // Every provider here words its threshold as "over N" / "<= N is short":
        // Google 200k, OpenAI 272K, Anthropic 100,000 (Haiku 5.5). The table switched
        // tiers at N itself, over-billing a prompt of exactly N by the whole difference.
        let t = table();
        for (id, threshold) in [
            ("google/gemini-3.1-pro-preview", 200_000u64),
            ("openai/gpt-6-astra", 272_000),
            ("anthropic/claude-haiku-5-5", 100_000),
        ] {
            let model = t.get_exact(id).expect("seeded");
            assert_eq!(
                model.rates_for(threshold),
                (model.input_per_mtok, model.output_per_mtok),
                "{id}: a prompt of exactly {threshold} tokens is a base-rate prompt"
            );
            let tier = model.long_context.expect("has a long-context band");
            assert_eq!(
                model.rates_for(threshold + 1),
                (tier.input_per_mtok, tier.output_per_mtok),
                "{id}: one token more is a long-context prompt"
            );
        }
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

/// The seed checked against the providers' own price sheets.
///
/// `docs/pricing/official-prices-2026-10-25.json` is the machine-readable record of what
/// OpenAI, Anthropic and Google publish (read 2026-10-25, every figure traced to a URL in
/// `docs/pricing/official-prices-2026-10-25.md`). These tests fail the moment the seed
/// disagrees with it in any number the gateway bills from, and price a request on every
/// model twice — once through this table, once by hand from the sheet's own absolute
/// cache and long-context prices — so a wrong basis-point derivation cannot hide.
#[cfg(test)]
mod official_prices {
    use super::*;
    use crate::types::TokenUsage;
    use serde_json::Value;

    const OFFICIAL: &str = include_str!("../../../../docs/pricing/official-prices-2026-10-25.json");
    const MIGRATION: &str =
        include_str!("../../migrations/0028_correct_provider_prices_2026_10_25.sql");

    /// The quoted tuples of the migration's `INSERT INTO <table> VALUES ... ;` statement.
    fn migration_rows(table: &str) -> Vec<Vec<String>> {
        let start = MIGRATION
            .find(&format!("INSERT INTO {table} VALUES"))
            .unwrap_or_else(|| panic!("the migration fills {table}"));
        // The quoted strings of each parenthesised tuple; parentheses inside a quoted
        // display name ("(floating alias)") are text, not tuple boundaries, and so is a
        // semicolon inside a quoted source ("verified 2026-10-25; migration 0028"): the
        // statement ends at the first one outside a string.
        let (mut rows, mut tuple, mut text) = (Vec::new(), Vec::new(), None::<String>);
        for c in MIGRATION[start..].chars() {
            match (&mut text, c) {
                (Some(_), '\'') => tuple.push(text.take().unwrap()),
                (Some(t), c) => t.push(c),
                (None, '\'') => text = Some(String::new()),
                (None, ')') => rows.push(std::mem::take(&mut tuple)),
                (None, ';') => break,
                _ => {}
            }
        }
        rows
    }

    fn official_models() -> Vec<Value> {
        let sheet: Value = serde_json::from_str(OFFICIAL).expect("the official sheet parses");
        sheet["models"].as_array().expect("a models array").clone()
    }

    /// The table a deployment actually serves from when no database row overrides the
    /// seed: retirements applied.
    fn runtime_table() -> PricingTable {
        PricingTable::from_models(merge_with_seed(Vec::new()))
    }

    fn int(value: &Value, field: &str, id: &str) -> i64 {
        value[field]
            .as_i64()
            .unwrap_or_else(|| panic!("{id}: `{field}` is not an integer"))
    }

    /// A cache price as basis points of its input price; `null` means none is published,
    /// which bills at the full input rate.
    fn bp(price: &Value, input: i64, id: &str) -> u32 {
        match price.as_i64() {
            None => 10_000,
            Some(price) => {
                assert_eq!(
                    (price * 10_000) % input,
                    0,
                    "{id}: {price} is not a whole number of basis points of {input}"
                );
                (price * 10_000 / input) as u32
            }
        }
    }

    /// One line item, independently of `MicroCents`: price x tokens / 1M, rounded half up.
    fn line(price_per_mtok: i64, tokens: u64) -> i64 {
        ((price_per_mtok as i128 * tokens as i128 + 500_000) / 1_000_000) as i64
    }

    /// What the official sheet says this usage costs.
    fn official_cost(model: &Value, usage: &TokenUsage) -> i64 {
        let id = model["id"].as_str().unwrap();
        let long = &model["long_context"];
        let in_long = long.is_object() && usage.total_input() > int(long, "over_tokens", id) as u64;
        let band = if in_long { long } else { model };
        let input = int(band, "input", id);
        let cached = band["cached_input"].as_i64().unwrap_or(input);
        let write = band["cache_write"].as_i64().unwrap_or(input);
        line(input, usage.input_tokens)
            + line(cached, usage.cached_input_tokens)
            + line(write, usage.cache_write_tokens)
            + line(int(band, "output", id), usage.output_tokens)
    }

    fn usage(input_tokens: u64, output_tokens: u64) -> TokenUsage {
        TokenUsage {
            input_tokens,
            output_tokens,
            ..Default::default()
        }
    }

    #[test]
    fn pq001_every_official_model_is_seeded_with_its_official_price() {
        let table = runtime_table();
        let models = official_models();
        assert!(models.len() >= 40, "the sheet lists every priced model");
        for model in &models {
            let id = model["id"].as_str().unwrap();
            let row = table
                .get_exact(id)
                .unwrap_or_else(|| panic!("{id} is on the official sheet but not seeded"));
            let input = int(model, "input", id);

            assert_eq!(row.input_per_mtok.as_i64(), input, "{id}: input price");
            assert_eq!(
                row.output_per_mtok.as_i64(),
                int(model, "output", id),
                "{id}: output price"
            );
            assert_eq!(
                row.cache.read_bp,
                bp(&model["cached_input"], input, id),
                "{id}: cache-read price"
            );
            assert_eq!(
                row.cache.write_bp,
                bp(&model["cache_write"], input, id),
                "{id}: cache-write price"
            );
            assert_eq!(
                row.context_window as i64,
                int(model, "context_window", id),
                "{id}: context window"
            );
            assert_eq!(
                row.tier.as_str(),
                model["tier"].as_str().unwrap(),
                "{id}: tier"
            );
            assert_eq!(
                row.display_name,
                model["display_name"].as_str().unwrap(),
                "{id}: display name"
            );
            assert_eq!(
                row.is_active,
                model["in_catalogue"].as_bool().unwrap(),
                "{id}: offered and routed exactly when the provider still serves it"
            );
            assert_eq!(
                row.supports_vision,
                model["vision"].as_bool().unwrap(),
                "{id}"
            );
            assert_eq!(
                row.supports_tools,
                model["tools"].as_bool().unwrap(),
                "{id}"
            );
            assert_eq!(
                row.supports_chat,
                model["chat"].as_bool().unwrap_or(true),
                "{id}: chat capability"
            );
            assert!(
                row.source.contains("2026-10-25") || !row.is_active,
                "{id}: an active row carries the date it was verified: {}",
                row.source
            );

            match (&row.long_context, model["long_context"].as_object()) {
                (None, None) => {}
                (Some(tier), Some(_)) => {
                    let long = &model["long_context"];
                    assert_eq!(
                        tier.threshold_tokens as i64,
                        int(long, "over_tokens", id),
                        "{id}: long-context threshold"
                    );
                    assert_eq!(tier.input_per_mtok.as_i64(), int(long, "input", id), "{id}");
                    assert_eq!(
                        tier.output_per_mtok.as_i64(),
                        int(long, "output", id),
                        "{id}"
                    );
                    // The long band's cache prices are the same proportions of its input
                    // price, which is what lets one pair of basis points serve both.
                    let long_input = int(long, "input", id);
                    assert_eq!(row.cache.read_bp, bp(&long["cached_input"], long_input, id));
                    assert_eq!(row.cache.write_bp, bp(&long["cache_write"], long_input, id));
                }
                (ours, theirs) => {
                    panic!("{id}: long-context band {ours:?} disagrees with the sheet {theirs:?}")
                }
            }
        }
    }

    #[test]
    fn pq001_every_official_model_bills_the_official_price_times_tokens() {
        // Two requests per model, both mixing every token class: one under the smallest
        // long-context threshold on the sheet (Haiku 5.5's 100,000), one over the
        // largest (OpenAI's 272,000). Odd counts so a rounding difference would show.
        let table = runtime_table();
        let short = TokenUsage {
            input_tokens: 61_237,
            cached_input_tokens: 23_457,
            cache_write_tokens: 4_321,
            output_tokens: 9_877,
            estimated: false,
        };
        let long = TokenUsage {
            input_tokens: 251_237,
            ..short
        };
        for model in official_models() {
            let id = model["id"].as_str().unwrap();
            let row = table.get_exact(id).unwrap();
            for usage in [short, long] {
                assert_eq!(
                    row.cost_of(&usage).as_i64(),
                    official_cost(&model, &usage),
                    "{id}: {usage:?}"
                );
            }
        }
    }

    #[test]
    fn pq001_the_demo_models_cost_what_the_providers_bill_to_the_micro_cent() {
        // Hand-worked, so the founder can check them on paper (micro-dollars; $1 =
        // 1,000,000).
        let table = runtime_table();
        let cost = |id: &str, usage: TokenUsage| table.cost_of(id, &usage).unwrap().as_i64();

        // GPT-6 Astra, 2,000 prompt tokens of which 1,000 cache reads, 1,500 completion
        // tokens (1,000 of them reasoning, which OpenAI counts inside completion_tokens):
        // 1,000 x $10 + 1,000 x $1 + 1,500 x $50 per Mtok = $0.010 + $0.001 + $0.075.
        assert_eq!(
            cost(
                "openai/gpt-6-astra",
                TokenUsage {
                    input_tokens: 1_000,
                    cached_input_tokens: 1_000,
                    output_tokens: 1_500,
                    ..Default::default()
                }
            ),
            86_000
        );
        // GPT-6 Luna, 1,000 in / 1,000 out: $0.0001 + $0.0005.
        assert_eq!(cost("openai/gpt-6-luna", usage(1_000, 1_000)), 600);
        // GPT-4o mini, 1,000 in / 1,000 out: $0.00015 + $0.0006.
        assert_eq!(cost("openai/gpt-4o-mini", usage(1_000, 1_000)), 750);

        // Claude Sonnet 5.5: 50 uncached + 8,000 cache reads + 1,200 cache writes (5 min),
        // 500 output: 50 x $2 + 8,000 x $0.10 + 1,200 x $2.50 + 500 x $10 per Mtok.
        assert_eq!(
            cost(
                "anthropic/claude-sonnet-5-5",
                TokenUsage {
                    input_tokens: 50,
                    cached_input_tokens: 8_000,
                    cache_write_tokens: 1_200,
                    output_tokens: 500,
                    estimated: false,
                }
            ),
            100 + 800 + 3_000 + 5_000
        );
        // Claude Haiku 5.5 over 100,000 prompt tokens: the whole request at $0.50/$2.50.
        assert_eq!(
            cost("anthropic/claude-haiku-5-5", usage(150_000, 1_000)),
            77_500
        );
        // ...and at 100,000 exactly, the $0.10/$0.50 price.
        assert_eq!(
            cost("anthropic/claude-haiku-5-5", usage(100_000, 1_000)),
            10_500
        );
        // Claude Fable 5.1 cache reads at 2.5%: 40,000 x $0.25.
        assert_eq!(
            cost(
                "anthropic/claude-fable-5-1",
                TokenUsage {
                    cached_input_tokens: 40_000,
                    ..Default::default()
                }
            ),
            10_000
        );

        // Gemini 3.8 Flash, 10,000-token prompt of which 4,000 cached, 300 answer + 700
        // thinking tokens (both billed as output): 6,000 x $0.75 + 4,000 x $0.075 +
        // 1,000 x $3.75 per Mtok.
        assert_eq!(
            cost(
                "google/gemini-3.8-flash",
                TokenUsage {
                    input_tokens: 6_000,
                    cached_input_tokens: 4_000,
                    output_tokens: 1_000,
                    ..Default::default()
                }
            ),
            4_500 + 300 + 3_750
        );
        // Gemini 3.1 Pro Preview past 200k: $4.00/$18.00.
        assert_eq!(
            cost("google/gemini-3.1-pro-preview", usage(250_000, 2_000)),
            1_036_000
        );
    }

    #[test]
    fn pq005_provider_usage_blocks_bill_every_token_class_they_report() {
        // End to end through each adapter's own response parser, with usage blocks in the
        // shape each provider documents. Reasoning is billed as output by all three:
        // OpenAI counts it inside `completion_tokens`, Anthropic inside `output_tokens`,
        // Gemini separately as `thoughtsTokenCount` (LQ-005).
        let table = runtime_table();

        let openai = crate::providers::openai::parse_response(&serde_json::json!({
            "id": "chatcmpl-1", "model": "gpt-6-astra",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 2_000, "completion_tokens": 1_500,
                      "total_tokens": 3_500,
                      "prompt_tokens_details": {"cached_tokens": 1_000},
                      "completion_tokens_details": {"reasoning_tokens": 1_000}}
        }))
        .unwrap()
        .usage;
        assert_eq!(
            table.cost_of("openai/gpt-6-astra", &openai),
            Some(MicroCents(86_000))
        );

        let anthropic = crate::providers::anthropic::parse_response(&serde_json::json!({
            "id": "msg_1", "model": "claude-sonnet-5-5", "type": "message", "role": "assistant",
            "content": [{"type": "thinking", "thinking": ""}, {"type": "text", "text": "ok"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 50, "cache_read_input_tokens": 8_000,
                      "cache_creation_input_tokens": 1_200, "output_tokens": 500}
        }))
        .unwrap()
        .usage;
        assert_eq!(
            table.cost_of("anthropic/claude-sonnet-5-5", &anthropic),
            Some(MicroCents(8_900))
        );

        let google = crate::providers::google::parse_response(&serde_json::json!({
            "candidates": [{"content": {"parts": [{"text": "ok"}]}, "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 10_000, "cachedContentTokenCount": 4_000,
                              "candidatesTokenCount": 300, "thoughtsTokenCount": 700,
                              "totalTokenCount": 11_000}
        }))
        .unwrap()
        .usage;
        assert_eq!(
            table.cost_of("google/gemini-3.8-flash", &google),
            Some(MicroCents(8_550))
        );
    }

    #[test]
    fn pq007_gpt_6_cache_writes_bill_at_one_and_a_quarter_times_input() {
        // GPT-5.6 and later charge for writing the prompt cache. Once the OpenAI adapter
        // reports `prompt_tokens_details.cache_write_tokens` (lead follow-up, PQ-011), each
        // written token bills $12.50 per Mtok on GPT-6 Astra, not the $10 input rate.
        let table = runtime_table();
        let written = TokenUsage {
            cache_write_tokens: 10_000,
            ..Default::default()
        };
        assert_eq!(
            table.cost_of("openai/gpt-6-astra", &written),
            Some(MicroCents(125_000))
        );
        // Before GPT-5.6 there is no separate write charge.
        assert_eq!(
            table.cost_of("openai/gpt-5.5", &written),
            Some(MicroCents(50_000))
        );
    }

    #[test]
    fn pq007_the_catalogue_publishes_the_prices_the_invoice_uses() {
        let table = runtime_table();
        let astra = table
            .get_exact("openai/gpt-6-astra")
            .unwrap()
            .price_fields();
        assert_eq!(astra["input_cost_per_mtok_micro_cents"], 10_000_000);
        assert_eq!(astra["output_cost_per_mtok_micro_cents"], 50_000_000);
        assert_eq!(astra["cached_input_cost_per_mtok_micro_cents"], 1_000_000);
        assert_eq!(astra["cache_write_cost_per_mtok_micro_cents"], 12_500_000);
        let long = &astra["long_context"];
        assert_eq!(long["applies_above_input_tokens"], 272_000);
        assert_eq!(long["input_cost_per_mtok_micro_cents"], 20_000_000);
        assert_eq!(long["output_cost_per_mtok_micro_cents"], 75_000_000);
        assert_eq!(long["cached_input_cost_per_mtok_micro_cents"], 2_000_000);
        assert_eq!(long["cache_write_cost_per_mtok_micro_cents"], 25_000_000);

        let sonnet = table
            .get_exact("anthropic/claude-sonnet-5-5")
            .unwrap()
            .price_fields();
        assert_eq!(sonnet["cached_input_cost_per_mtok_micro_cents"], 100_000);
        assert_eq!(sonnet["cache_write_cost_per_mtok_micro_cents"], 2_500_000);
        assert!(sonnet["long_context"].is_null());

        // Every model on the official sheet publishes exactly its sheet's cache prices.
        for model in official_models() {
            let id = model["id"].as_str().unwrap();
            let fields = table.get_exact(id).unwrap().price_fields();
            let input = int(&model, "input", id);
            assert_eq!(
                fields["cached_input_cost_per_mtok_micro_cents"].as_i64(),
                Some(model["cached_input"].as_i64().unwrap_or(input)),
                "{id}"
            );
            assert_eq!(
                fields["cache_write_cost_per_mtok_micro_cents"].as_i64(),
                Some(model["cache_write"].as_i64().unwrap_or(input)),
                "{id}"
            );
        }
    }

    #[test]
    fn pq004_every_official_alias_resolves_to_the_model_the_provider_serves() {
        let sheet: Value = serde_json::from_str(OFFICIAL).unwrap();
        let table = runtime_table();
        for alias in sheet["aliases"].as_array().unwrap() {
            let name = alias["alias"].as_str().unwrap();
            let target = alias["target"].as_str().unwrap();
            assert_eq!(table.resolve(name), Some(target), "{name}");
            assert!(
                table.get(name).is_some_and(|m| m.is_active),
                "{name} must land on a model the router can serve"
            );
        }
        // The seed alias that pointed at a model Google no longer serves to new users.
        assert_eq!(
            table.resolve("gemini-flash"),
            Some("google/gemini-3.8-flash")
        );
    }

    #[test]
    fn pq001_migration_0028_retires_and_price_aliases_exactly_what_the_code_does() {
        // The migration deactivates in the database what the loaders retire in memory, and
        // re-prices the rows of the names the code prices through PRICE_ALIASES. A name
        // added to one list and not the other would be offered by one and not the other.
        let mut retired: Vec<String> = migration_rows("retired_0028")
            .into_iter()
            .map(|tuple| tuple[0].clone())
            .collect();
        let mut code: Vec<String> = RETIRED_MODEL_IDS.iter().map(|id| id.to_string()).collect();
        retired.sort();
        code.sort();
        assert_eq!(retired, code);

        let aliases: Vec<(String, String, String)> = migration_rows("price_aliases_0028")
            .into_iter()
            .map(|t| (t[0].clone(), t[1].clone(), t[2].clone()))
            .collect();
        let code: Vec<(String, String, String)> = PRICE_ALIASES
            .iter()
            .map(|&(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
            .collect();
        assert_eq!(aliases, code);

        // Every sheet model is in the migration, at the sheet's prices.
        let official = migration_rows("official_prices_0028");
        for model in official_models() {
            let id = model["id"].as_str().unwrap();
            assert!(
                official.iter().any(|tuple| tuple[0] == id),
                "{id} is on the sheet but not in the migration"
            );
        }
        assert_eq!(official.len(), official_models().len());
    }

    #[test]
    fn pq004_every_price_alias_on_the_sheet_is_seeded_and_priced_as_its_target() {
        let sheet: Value = serde_json::from_str(OFFICIAL).unwrap();
        let table = runtime_table();
        let listed = sheet["price_aliases"]
            .as_array()
            .expect("a price_aliases section");
        assert_eq!(
            listed.len(),
            PRICE_ALIASES.len(),
            "the sheet and the code agree"
        );
        for entry in listed {
            let id = entry["id"].as_str().unwrap();
            let target = entry["priced_as"].as_str().unwrap();
            assert!(
                PRICE_ALIASES
                    .iter()
                    .any(|&(name, priced_as, display_name)| name == id
                        && priced_as == target
                        && display_name == entry["display_name"].as_str().unwrap()),
                "{id} is not in PRICE_ALIASES as the sheet records it"
            );
            let row = table.get_exact(id).unwrap();
            let priced_as = table.get_exact(target).unwrap();
            assert!(priced_as.is_active, "{target} must be a current model");
            assert_eq!(
                table.resolve(id),
                Some(id),
                "{id} is dispatched as requested"
            );
            assert_eq!(
                (
                    row.input_per_mtok,
                    row.output_per_mtok,
                    row.cache,
                    row.long_context,
                    row.context_window,
                    row.tier,
                    row.supports_tools,
                    row.supports_vision,
                    row.supports_chat,
                ),
                (
                    priced_as.input_per_mtok,
                    priced_as.output_per_mtok,
                    priced_as.cache,
                    priced_as.long_context,
                    priced_as.context_window,
                    priced_as.tier,
                    priced_as.supports_tools,
                    priced_as.supports_vision,
                    priced_as.supports_chat,
                ),
                "{id} bills every price of {target}"
            );
        }
    }

    #[test]
    fn pq002_the_live_catalogue_offers_no_model_its_provider_has_retired() {
        // The 2026-10-25 live catalogue offered gpt-4-turbo (shut down 2026-10-23), the
        // three Gemini 2.5 models (404 for new users) and two floating Gemini aliases.
        let table = runtime_table();
        for retired in [
            "openai/gpt-4-turbo",
            "openai/gpt-4.1-nano",
            "openai/o4-mini",
            "google/gemini-2.5-flash",
            "google/gemini-2.5-flash-lite",
            "google/gemini-2.5-pro",
            "google/gemini-3.7-flash",
            "anthropic/claude-opus-4-1",
        ] {
            assert!(
                !table.all().any(|m| m.model_id == retired),
                "{retired} is offered"
            );
            assert!(
                table.get_exact(retired).is_some(),
                "{retired} must stay priced"
            );
        }
        for current in [
            "openai/gpt-6-astra",
            "openai/gpt-6.1-sol",
            "openai/gpt-6-luna",
            "anthropic/claude-opus-5-5",
            "anthropic/claude-sonnet-5-5",
            "anthropic/claude-haiku-5-5",
            "google/gemini-4-argon",
            "google/gemini-3.5-flash-lite",
        ] {
            assert!(
                table.all().any(|m| m.model_id == current),
                "{current} is missing"
            );
        }
    }

    #[test]
    fn pq010_an_overdue_scheduled_price_change_is_reported() {
        let table = runtime_table();
        let before = chrono::NaiveDate::from_ymd_opt(2026, 11, 30).unwrap();
        assert!(overdue_price_changes(&table, before).is_empty());

        let after = chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let overdue = overdue_price_changes(&table, after);
        assert_eq!(overdue.len(), 1, "{overdue:?}");
        assert!(
            overdue[0].starts_with("google/gemini-4-argon:"),
            "{overdue:?}"
        );

        // Once the new price is in the table, nothing is reported.
        let mut models: Vec<ModelPricing> = table.all_including_inactive().cloned().collect();
        for model in &mut models {
            if model.model_id == "google/gemini-4-argon" {
                model.input_per_mtok = MicroCents(4_000_000);
                model.output_per_mtok = MicroCents(20_000_000);
            }
        }
        assert!(overdue_price_changes(&PricingTable::from_models(models), after).is_empty());

        let new_year = chrono::NaiveDate::from_ymd_opt(2027, 1, 1).unwrap();
        assert_eq!(overdue_price_changes(&table, new_year).len(), 3);
    }

    #[test]
    fn pq006_an_unpriced_served_model_is_metered_at_zero_and_logged() {
        // There is no honest price for a model the table does not know: `metered_cost`
        // returns zero and warns once naming the model, instead of the bare
        // `unwrap_or(ZERO)` every call site used to write.
        let table = runtime_table();
        let usage = usage(1_000, 1_000);
        assert_eq!(
            table.metered_cost("nosuch/model-x", &usage),
            MicroCents::ZERO
        );
        assert_eq!(
            table.metered_cost("openai/gpt-6-luna", &usage),
            MicroCents(600)
        );
    }
}
