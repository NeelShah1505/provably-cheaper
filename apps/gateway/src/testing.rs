//! Test fixtures shared by the unit tests and the integration suites in `tests/`.
//!
//! Compiled into the library for the same reason as [`crate::providers::mock`]: the
//! integration tests are separate crates and cannot see `#[cfg(test)]` items. Nothing on a
//! request path calls into this module.
//!
//! # The live catalogue
//!
//! Live QA on 2026-10-25 (`docs/qa/2026-10-25-live`) ran against a key that may call
//! exactly [`LIVE_KEY_MODELS`]. Several of those models are not in the code seed
//! ([`PricingTable::with_seed_data`]) because production learned them from provider model
//! discovery and prices them from the database catalogue. Routing tests that must reproduce
//! what that key sees build their table with [`live_catalogue`]: the seed, plus the
//! discovered rows at a stated price sheet. Two sheets are kept because the pricing track is
//! correcting the database rows (track Q): a routing guarantee has to hold under the prices
//! production bills today *and* under the official list prices it is being moved to.

use crate::metering::pricing::{ModelPricing, PricingTable};
use crate::money::MicroCents;
use crate::types::ModelTier;

/// Every model the live-QA key could call (docs/qa/2026-10-25-live, request log phase P2).
/// The retired `gemini-2.5-*` rows and `gpt-4-turbo` were on the key too; they are priced
/// but must never be routed to, so they are not listed here.
pub const LIVE_KEY_MODELS: &[&str] = &[
    "anthropic/claude-sonnet-4-6",
    "anthropic/claude-haiku-5-5",
    "anthropic/claude-opus-4-5",
    "anthropic/claude-fable-5-1",
    "google/gemini-pro-latest",
    "google/gemini-3.8-flash",
    "google/gemini-flash-latest",
    "openai/gpt-4.1",
    "openai/gpt-4o-mini",
    "openai/gpt-4.1-mini",
    "openai/gpt-6-astra",
    "openai/gpt-5",
    "openai/gpt-5.1",
];

/// Retired models that were also on the live key: priced, never routed (A-029, LQ-004).
pub const LIVE_KEY_RETIRED_MODELS: &[&str] = &[
    "google/gemini-2.5-pro",
    "google/gemini-2.5-flash",
    "google/gemini-2.5-flash-lite",
    "openai/gpt-4-turbo",
];

/// Which price sheet the database-only rows carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriceSheet {
    /// What production billed on 2026-10-25, read off the live-QA response headers
    /// (`x-aegis-cost-input` / `-output` per token) and migrations 0023 and 0027.
    Production20261025,
    /// The providers' official list prices the pricing track is moving the catalogue to
    /// (docs/pricing/official-prices-2026-10-25 on track Q; Anthropic's page verified by
    /// the lead on 2026-10-25). Where the sheet gives no figure the production price is
    /// kept.
    Official20261025,
}

#[allow(clippy::too_many_arguments)]
fn row(
    id: &str,
    tier: ModelTier,
    input_usd: f64,
    output_usd: f64,
    context_window: u32,
    active: bool,
) -> ModelPricing {
    ModelPricing {
        model_id: id.to_string(),
        provider: id.split('/').next().unwrap_or_default().to_string(),
        display_name: id.to_string(),
        tier,
        input_per_mtok: MicroCents::from_usd_per_mtok(input_usd),
        output_per_mtok: MicroCents::from_usd_per_mtok(output_usd),
        context_window,
        supports_tools: true,
        supports_vision: true,
        supports_chat: true,
        is_active: active,
        source: "test fixture: live catalogue 2026-10-25".to_string(),
        cache: Default::default(),
        long_context: None,
    }
}

/// The seed table plus the live catalogue's database-only rows at `sheet`, with the
/// retired models present but inactive, exactly as `merge_with_seed` leaves them.
pub fn live_catalogue(sheet: PriceSheet) -> PricingTable {
    let mut table = PricingTable::with_seed_data();
    let official = sheet == PriceSheet::Official20261025;
    let rows = [
        // Haiku 5.5: production bills $0.80/$4; Anthropic lists $0.10/$0.50.
        if official {
            row(
                "anthropic/claude-haiku-5-5",
                ModelTier::Cheap,
                0.10,
                0.50,
                200_000,
                true,
            )
        } else {
            row(
                "anthropic/claude-haiku-5-5",
                ModelTier::Cheap,
                0.80,
                4.00,
                200_000,
                true,
            )
        },
        // Fable 5.1: production billed $5/$25 (the seed says $10/$50, the official price).
        if official {
            row(
                "anthropic/claude-fable-5-1",
                ModelTier::Frontier,
                10.0,
                50.0,
                1_000_000,
                true,
            )
        } else {
            row(
                "anthropic/claude-fable-5-1",
                ModelTier::Frontier,
                5.0,
                25.0,
                1_000_000,
                true,
            )
        },
        // GPT-5.x and GPT-6: migration 0023 prices the family at $1.25/$10, frontier.
        row(
            "openai/gpt-6-astra",
            ModelTier::Frontier,
            1.25,
            10.0,
            400_000,
            true,
        ),
        row(
            "openai/gpt-5.1",
            ModelTier::Frontier,
            1.25,
            10.0,
            400_000,
            true,
        ),
        // The Gemini aliases at the families migration 0027 prices them as.
        row(
            "google/gemini-pro-latest",
            ModelTier::Premium,
            2.0,
            12.0,
            1_048_576,
            true,
        ),
        row(
            "google/gemini-flash-latest",
            ModelTier::Mid,
            0.75,
            3.75,
            1_048_576,
            true,
        ),
        // GPT-4.1: production bills $2.50/$10 (0023); OpenAI lists $2/$8 (the seed's).
        if official {
            row(
                "openai/gpt-4.1",
                ModelTier::Premium,
                2.0,
                8.0,
                1_047_576,
                true,
            )
        } else {
            row(
                "openai/gpt-4.1",
                ModelTier::Premium,
                2.5,
                10.0,
                1_047_576,
                true,
            )
        },
        // Retired: priced so a request that names one is metered, never active.
        row(
            "google/gemini-2.5-pro",
            ModelTier::Premium,
            1.25,
            10.0,
            1_048_576,
            false,
        ),
        row(
            "google/gemini-2.5-flash",
            ModelTier::Mid,
            0.30,
            2.50,
            1_048_576,
            false,
        ),
        row(
            "google/gemini-2.5-flash-lite",
            ModelTier::Cheap,
            0.10,
            0.40,
            1_048_576,
            false,
        ),
        row(
            "openai/gpt-4-turbo",
            ModelTier::Premium,
            10.0,
            30.0,
            128_000,
            false,
        ),
    ];
    for model in rows {
        table.insert(model);
    }
    table
}
