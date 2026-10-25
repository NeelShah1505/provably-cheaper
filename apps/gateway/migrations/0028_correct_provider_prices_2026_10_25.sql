-- Correct every OpenAI, Anthropic and Google price to the providers' published price
-- sheets, read 2026-10-25 (docs/pricing/official-prices-2026-10-25.md and its .json twin;
-- findings in docs/pricing/2026-10-25-audit.md).
--
-- Why: the live catalogue billed with prices no provider charges. Migration 0023 rewrote
-- rows by `ILIKE` pattern (audit A-029): every `%opus%`/`%fable%` row to $5/$25 with a 1M
-- window (Fable 5.1 is $10/$50; Opus 4.5 has 200K), every Gemini Flash to $0.10/$0.40
-- (3.8 Flash is $0.75/$3.75), every `%embed%` row to $0.02 (text-embedding-3-large is
-- $0.13), GPT-4.1 to $2.50/$10 (it is $2/$8), every GPT-5.4 mini snapshot to $0.40/$1.60
-- (it is $0.75/$4.50). Rows created by the credential test's model discovery carry
-- placeholder prices and names such as "OPENAI (gpt-5.1)", and GPT-6 Astra was billed at
-- $1.25/$10 against an official $10/$50. Retired models (gpt-4-turbo, the Gemini 2.5
-- trio) were still offered, and current ones (Claude Opus/Sonnet 5.5, Gemini 4 Argon,
-- Gemini 3.5 Flash-Lite) were missing.
--
-- Runs after 0027_correct_gemini_prices.sql, which production has already applied (the
-- hotfix, LQ-031): 0027 re-priced the 3.x Gemini rows 0023 had broken and left everything
-- else alone. This file was written as track Q's 0027 and renumbered when that collided;
-- the two agree on every Gemini input, output and long-context price, so on 0027's rows
-- this changes only fields 0027 did not set (cache rates, context window, display name,
-- capability flags, the source: "migration 0027" becomes "migration 0028") and lowers
-- `is_active` on the ones it left offered that are retired or price aliases (3.7 Flash,
-- 3 Flash Preview, the `-latest` names). Such a row is superseded once more, so the
-- history of what was billed when stays complete. Vertex rows are not re-priced here; the
-- retired Vertex 2.5 ids are in the retired list only so it equals RETIRED_MODEL_IDS.
--
-- The lists below come from the official JSON, metering::pricing::RETIRED_MODEL_IDS and
-- metering::pricing::PRICE_ALIASES. Unit tests (metering::pricing::official_prices) fail
-- when the retired and price-alias lists here drift from the code; the DB-backed pq001
-- tests fail when a migrated row disagrees with the JSON. Edit the sources and this file
-- together.
--
-- What it does, and why it is safe to re-run:
--   1. `official_prices_0028` holds one row per model on the official sheet.
--   2. Every current row a price applies to is collected, with the values it must carry:
--      a. the canonical `provider/model` row;
--      b. its bare-name twin (`gpt-4o-mini`);
--      c. every dated snapshot of it from the same provider, canonical or bare
--         (`-YYYY-MM-DD` at OpenAI, `-YYYYMMDD` at Anthropic, `@YYYYMMDD` or `@YYYY-MM-DD`
--         as Vertex spells them), which model discovery writes for every id a provider
--         lists: `resolve()` matches such an exact row before it tries the dateless model,
--         so `openai/gpt-5.4-mini-2026-03-17` billed 0023's $0.40/$1.60 and
--         `anthropic/claude-haiku-4-5-20251001` 0022's $0.80/$4;
--      d. the price aliases (metering::pricing::PRICE_ALIASES: `gemini-flash-latest`,
--         `gemini-pro-latest`, `gemini-flash-lite-latest`, `gemini-3.5-flash`), in both
--         spellings, priced as their target and never offered. The gateway sends each
--         to Google exactly as requested; the row only prices it;
--      e. a stored row of a name the gateway serves AS another model (`gemini-flash`,
--         `claude-3-5-sonnet`), priced as that model and never offered.
--   3. A row whose billed or displayed fields differ is SUPERSEDED, not edited: its
--      `effective_to` is closed and a corrected row inserted, so what production billed
--      before stays on record. A row that already matches is left alone, which is what
--      makes a second run a no-op.
--   4. A sheet model or price alias with no current row is inserted.
--   5. Everything retired at the provider (RETIRED_MODEL_IDS, and dated snapshots of those
--      models) is deactivated in place, as migration 0026 did.
--   6. Every remaining current OpenAI, Anthropic or Google row no price above applies to
--      is deactivated in place, whatever its source: a discovered placeholder
--      (`gemini-3.1-pro-preview-customtools` at $1.25/$10), a model 0023 re-priced by
--      pattern (`openai/chat-latest`, the Gemma, Omni, Nano Banana and preview rows), or a
--      non-chat model (TTS, Lyria, image, embedding, moderation). Nobody has verified
--      what it costs, so it must not be offered or routed. It stays callable by name and
--      priced; `docs/runbooks/pricing-update.md` lists these rows for a human to price.
--   7. xAI rows move to the gateway's strictly-greater-than long-context rule (200000
--      becomes 199999, billing exactly as before), superseded like any other price change.
-- Nothing is deleted. `is_active` is only ever lowered: a sheet-current model keeps the
-- flag an operator gave it. The table holds a few hundred rows at most; every statement is
-- a short row-level change inside the migration's own transaction.

CREATE TEMP TABLE official_prices_0028 (
    model_id                        VARCHAR(100) NOT NULL,
    provider                        VARCHAR(50)  NOT NULL,
    display_name                    VARCHAR(255) NOT NULL,
    tier                            VARCHAR(20)  NOT NULL,
    input_cost_per_mtok_mc          BIGINT       NOT NULL,
    output_cost_per_mtok_mc         BIGINT       NOT NULL,
    context_window                  INTEGER      NOT NULL,
    supports_tools                  BOOLEAN      NOT NULL,
    supports_vision                 BOOLEAN      NOT NULL,
    supports_chat                   BOOLEAN      NOT NULL,
    is_active                       BOOLEAN      NOT NULL,
    cache_read_bp                   INTEGER      NOT NULL,
    cache_write_bp                  INTEGER      NOT NULL,
    long_context_threshold_tokens   BIGINT,
    long_context_input_per_mtok_mc  BIGINT,
    long_context_output_per_mtok_mc BIGINT,
    source                          TEXT         NOT NULL
) ON COMMIT DROP;

INSERT INTO official_prices_0028 VALUES
    -- The official sheet.
    ('openai/gpt-6-astra', 'openai', 'GPT-6 Astra', 'frontier', 10000000, 50000000, 1050000, true, true, true, true, 1000, 12500, 272000, 20000000, 75000000, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-6.1-sol', 'openai', 'GPT-6.1 Sol', 'frontier', 2000000, 10000000, 1050000, true, true, true, true, 500, 12500, 272000, 4000000, 15000000, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-6-sol', 'openai', 'GPT-6 Sol', 'premium', 2000000, 10000000, 1050000, true, true, true, true, 1000, 12500, 272000, 4000000, 15000000, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-6-luna', 'openai', 'GPT-6 Luna', 'cheap', 100000, 500000, 1050000, true, true, true, true, 1000, 12500, 272000, 200000, 750000, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-5.6-sol', 'openai', 'GPT-5.6 Sol', 'frontier', 4000000, 20000000, 1050000, true, true, true, true, 1000, 12500, 272000, 8000000, 30000000, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-5.6-terra', 'openai', 'GPT-5.6 Terra', 'premium', 2000000, 12000000, 1050000, true, true, true, true, 1000, 12500, 272000, 4000000, 18000000, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-5.6-luna', 'openai', 'GPT-5.6 Luna', 'cheap', 200000, 1200000, 1050000, true, true, true, true, 1000, 12500, 272000, 400000, 1800000, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-5.5', 'openai', 'GPT-5.5', 'frontier', 5000000, 30000000, 1050000, true, true, true, true, 1000, 10000, 272000, 10000000, 45000000, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-5.4', 'openai', 'GPT-5.4', 'premium', 2500000, 15000000, 1050000, true, true, true, true, 1000, 10000, 272000, 5000000, 22500000, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-5.4-mini', 'openai', 'GPT-5.4 mini', 'mid', 750000, 4500000, 400000, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-5.4-nano', 'openai', 'GPT-5.4 nano (deprecated)', 'cheap', 200000, 1250000, 400000, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-5.2', 'openai', 'GPT-5.2', 'premium', 1750000, 14000000, 400000, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-5.1', 'openai', 'GPT-5.1 (deprecated)', 'frontier', 1250000, 10000000, 400000, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-5', 'openai', 'GPT-5 (deprecated)', 'frontier', 1250000, 10000000, 400000, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-5-mini', 'openai', 'GPT-5 mini (deprecated)', 'mid', 250000, 2000000, 400000, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-5-nano', 'openai', 'GPT-5 nano (deprecated)', 'cheap', 50000, 400000, 400000, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-4.1', 'openai', 'GPT-4.1 (deprecated)', 'premium', 2000000, 8000000, 1047576, true, true, true, true, 2500, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-4.1-mini', 'openai', 'GPT-4.1 mini (deprecated)', 'mid', 400000, 1600000, 1047576, true, true, true, true, 2500, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-4o', 'openai', 'GPT-4o (deprecated)', 'premium', 2500000, 10000000, 128000, true, true, true, true, 5000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-4o-mini', 'openai', 'GPT-4o mini (deprecated)', 'cheap', 150000, 600000, 128000, true, true, true, true, 5000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/o3', 'openai', 'o3 (deprecated)', 'frontier', 2000000, 8000000, 200000, true, true, true, true, 2500, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-4.1-nano', 'openai', 'GPT-4.1 nano (retired)', 'cheap', 100000, 400000, 1047576, true, true, true, false, 2500, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/o4-mini', 'openai', 'o4-mini (retired)', 'premium', 1100000, 4400000, 200000, true, true, true, false, 2500, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/gpt-4-turbo', 'openai', 'GPT-4 Turbo (retired)', 'mid', 10000000, 30000000, 128000, true, true, true, false, 10000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/text-embedding-3-small', 'openai', 'Embedding 3 small', 'cheap', 20000, 0, 8191, false, false, false, true, 10000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('openai/text-embedding-3-large', 'openai', 'Embedding 3 large', 'cheap', 130000, 0, 8191, false, false, false, true, 10000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-fable-5-1', 'anthropic', 'Claude Fable 5.1', 'frontier', 10000000, 50000000, 1000000, true, true, true, true, 250, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-fable-5', 'anthropic', 'Claude Fable 5', 'frontier', 10000000, 50000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-opus-5-5', 'anthropic', 'Claude Opus 5.5', 'frontier', 4000000, 20000000, 1000000, true, true, true, true, 500, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-opus-5', 'anthropic', 'Claude Opus 5', 'frontier', 5000000, 25000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-opus-4-8', 'anthropic', 'Claude Opus 4.8', 'frontier', 5000000, 25000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-opus-4-7', 'anthropic', 'Claude Opus 4.7', 'frontier', 5000000, 25000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-opus-4-6', 'anthropic', 'Claude Opus 4.6', 'frontier', 5000000, 25000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-opus-4-5', 'anthropic', 'Claude Opus 4.5', 'frontier', 5000000, 25000000, 200000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-sonnet-5-5', 'anthropic', 'Claude Sonnet 5.5', 'premium', 2000000, 10000000, 1000000, true, true, true, true, 500, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-sonnet-5', 'anthropic', 'Claude Sonnet 5', 'premium', 2000000, 10000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-sonnet-4-6', 'anthropic', 'Claude Sonnet 4.6', 'premium', 3000000, 15000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-sonnet-4-5', 'anthropic', 'Claude Sonnet 4.5 (deprecated)', 'premium', 3000000, 15000000, 200000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-haiku-5-5', 'anthropic', 'Claude Haiku 5.5', 'cheap', 100000, 500000, 1000000, true, true, true, true, 1000, 12500, 100000, 500000, 2500000, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-haiku-4-5', 'anthropic', 'Claude Haiku 4.5', 'mid', 1000000, 5000000, 200000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-opus-4-1', 'anthropic', 'Claude Opus 4.1 (retired)', 'frontier', 15000000, 75000000, 200000, true, true, true, false, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('anthropic/claude-3-5-haiku', 'anthropic', 'Claude 3.5 Haiku (retired)', 'cheap', 800000, 4000000, 200000, true, true, true, false, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-10-25; migration 0028'),
    ('google/gemini-4-argon', 'google', 'Gemini 4 Argon', 'frontier', 2000000, 10000000, 1048576, true, true, true, true, 500, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-10-25; migration 0028'),
    ('google/gemini-3.8-flash', 'google', 'Gemini 3.8 Flash', 'mid', 750000, 3750000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-10-25; migration 0028'),
    ('google/gemini-3.6-flash', 'google', 'Gemini 3.6 Flash', 'mid', 750000, 3750000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-10-25; migration 0028'),
    ('google/gemini-3.5-flash-lite', 'google', 'Gemini 3.5 Flash-Lite', 'cheap', 300000, 2500000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-10-25; migration 0028'),
    ('google/gemini-3.1-flash-lite', 'google', 'Gemini 3.1 Flash-Lite', 'cheap', 250000, 1500000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-10-25; migration 0028'),
    ('google/gemini-3.1-pro-preview', 'google', 'Gemini 3.1 Pro Preview', 'premium', 2000000, 12000000, 1048576, true, true, true, true, 1000, 10000, 200000, 4000000, 18000000, 'Google published pricing — verified 2026-10-25; migration 0028'),
    ('google/gemini-3-flash-preview', 'google', 'Gemini 3 Flash Preview (legacy)', 'mid', 500000, 3000000, 1048576, true, true, true, false, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-10-25; migration 0028'),
    ('google/gemini-3.7-flash', 'google', 'Gemini 3.7 Flash (deprecated)', 'mid', 750000, 3750000, 1048576, true, true, true, false, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-10-25; migration 0028'),
    ('google/gemini-2.5-pro', 'google', 'Gemini 2.5 Pro (existing users only)', 'premium', 1250000, 10000000, 1048576, true, true, true, false, 1000, 10000, 200000, 2500000, 15000000, 'Google published pricing — verified 2026-10-25; migration 0028'),
    ('google/gemini-2.5-flash', 'google', 'Gemini 2.5 Flash (existing users only)', 'mid', 300000, 2500000, 1048576, true, true, true, false, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-10-25; migration 0028'),
    ('google/gemini-2.5-flash-lite', 'google', 'Gemini 2.5 Flash-Lite (existing users only)', 'cheap', 100000, 400000, 1048576, true, true, true, false, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-10-25; migration 0028');

-- Names Google serves under a target it does not name (metering::pricing::PRICE_ALIASES):
-- sent to Google as requested, priced as `target`, never offered or routed.
CREATE TEMP TABLE price_aliases_0028 (
    alias        VARCHAR(100) NOT NULL,
    target       VARCHAR(100) NOT NULL,
    display_name VARCHAR(255) NOT NULL
) ON COMMIT DROP;

INSERT INTO price_aliases_0028 VALUES
    ('google/gemini-flash-latest', 'google/gemini-3.6-flash', 'Gemini Flash latest (floating alias)'),
    ('google/gemini-pro-latest', 'google/gemini-3.1-pro-preview', 'Gemini Pro latest (floating alias)'),
    ('google/gemini-flash-lite-latest', 'google/gemini-3.5-flash-lite', 'Gemini Flash-Lite latest (floating alias)'),
    ('google/gemini-3.5-flash', 'google/gemini-3.6-flash', 'Gemini 3.5 Flash (deprecated)');

-- Names the gateway serves AS another model (no provider serves them under that id); a
-- stored row of one is re-priced as that model and never offered.
CREATE TEMP TABLE alias_targets_0028 (
    alias  VARCHAR(100) NOT NULL,
    target VARCHAR(100) NOT NULL
) ON COMMIT DROP;

INSERT INTO alias_targets_0028 VALUES
    ('gemini-flash', 'google/gemini-3.8-flash'),
    ('claude-3-5-sonnet', 'anthropic/claude-sonnet-4-5');

-- Retired at the provider (metering::pricing::RETIRED_MODEL_IDS).
CREATE TEMP TABLE retired_0028 (model_id VARCHAR(100) NOT NULL) ON COMMIT DROP;

INSERT INTO retired_0028 VALUES
    ('google/gemini-2.5-flash'), ('gemini-2.5-flash'), ('google/gemini-2.5-flash-lite'), ('gemini-2.5-flash-lite'),
    ('google/gemini-2.5-pro'), ('gemini-2.5-pro'), ('google/gemini-2.0-flash'), ('gemini-2.0-flash'),
    -- Vertex AI retired the 2.5 trio on 2026-10-20, and 0026 already deactivated these rows.
    ('vertex/gemini-2.5-flash'), ('vertex/gemini-2.5-flash-lite'), ('vertex/gemini-2.5-pro'),
    ('google/gemini-2.0-flash-001'), ('gemini-2.0-flash-001'), ('google/gemini-2.0-flash-lite'), ('gemini-2.0-flash-lite'),
    ('google/gemini-2.0-flash-lite-001'), ('gemini-2.0-flash-lite-001'), ('google/gemini-1.5-flash'), ('gemini-1.5-flash'),
    ('google/gemini-1.5-pro'), ('gemini-1.5-pro'), ('google/gemini-3-pro-preview'), ('gemini-3-pro-preview'),
    ('google/gemini-3.1-flash-lite-preview'), ('gemini-3.1-flash-lite-preview'), ('google/gemini-3.7-flash'), ('gemini-3.7-flash'),
    ('google/gemini-3.5-flash'), ('gemini-3.5-flash'), ('google/gemini-3-flash-preview'), ('gemini-3-flash-preview'),
    ('google/gemini-flash-latest'), ('gemini-flash-latest'), ('google/gemini-pro-latest'), ('gemini-pro-latest'),
    ('google/gemini-flash-lite-latest'), ('gemini-flash-lite-latest'), ('openai/gpt-4.1-nano'), ('gpt-4.1-nano'),
    ('openai/o4-mini'), ('o4-mini'), ('openai/o3-mini'), ('o3-mini'),
    ('openai/o1'), ('o1'), ('openai/o1-pro'), ('o1-pro'),
    ('openai/gpt-4-turbo'), ('gpt-4-turbo'), ('openai/gpt-4-turbo-2024-04-09'), ('gpt-4-turbo-2024-04-09'),
    ('openai/gpt-4-1106-preview'), ('gpt-4-1106-preview'), ('openai/gpt-4'), ('gpt-4'),
    ('openai/gpt-4-0613'), ('gpt-4-0613'), ('openai/gpt-3.5-turbo'), ('gpt-3.5-turbo'),
    ('openai/gpt-3.5-turbo-0125'), ('gpt-3.5-turbo-0125'), ('openai/gpt-4o-2024-05-13'), ('gpt-4o-2024-05-13'),
    ('openai/o1-mini'), ('o1-mini'), ('openai/chatgpt-4o-latest'), ('chatgpt-4o-latest'),
    ('openai/codex-mini-latest'), ('codex-mini-latest'), ('openai/gpt-5-chat-latest'), ('gpt-5-chat-latest'),
    ('openai/gpt-5.1-chat-latest'), ('gpt-5.1-chat-latest'), ('openai/gpt-5.2-chat-latest'), ('gpt-5.2-chat-latest'),
    ('openai/gpt-5.3-chat-latest'), ('gpt-5.3-chat-latest'), ('openai/gpt-5-codex'), ('gpt-5-codex'),
    ('openai/gpt-5.1-codex'), ('gpt-5.1-codex'), ('openai/gpt-5.1-codex-max'), ('gpt-5.1-codex-max'),
    ('openai/gpt-5.1-codex-mini'), ('gpt-5.1-codex-mini'), ('openai/gpt-5.2-codex'), ('gpt-5.2-codex'),
    ('openai/o3-deep-research'), ('o3-deep-research'), ('openai/o4-mini-deep-research'), ('o4-mini-deep-research'),
    ('openai/computer-use-preview'), ('computer-use-preview'), ('openai/gpt-5.4-cyber'), ('gpt-5.4-cyber'),
    ('anthropic/claude-opus-4-1'), ('claude-opus-4-1'), ('anthropic/claude-opus-4-1-20250805'), ('claude-opus-4-1-20250805'),
    ('anthropic/claude-opus-4'), ('claude-opus-4'), ('anthropic/claude-opus-4-20250514'), ('claude-opus-4-20250514'),
    ('anthropic/claude-sonnet-4'), ('claude-sonnet-4'), ('anthropic/claude-sonnet-4-20250514'), ('claude-sonnet-4-20250514'),
    ('anthropic/claude-3-7-sonnet'), ('claude-3-7-sonnet'), ('anthropic/claude-3-7-sonnet-20250219'), ('claude-3-7-sonnet-20250219'),
    ('anthropic/claude-3-5-haiku'), ('claude-3-5-haiku'), ('anthropic/claude-3-5-haiku-20241022'), ('claude-3-5-haiku-20241022'),
    ('anthropic/claude-3-haiku'), ('claude-3-haiku'), ('anthropic/claude-3-haiku-20240307'), ('claude-3-haiku-20240307'),
    ('anthropic/claude-3-5-sonnet'), ('claude-3-5-sonnet'), ('anthropic/claude-3-5-sonnet-20240620'), ('claude-3-5-sonnet-20240620'),
    ('anthropic/claude-3-5-sonnet-20241022'), ('claude-3-5-sonnet-20241022'), ('anthropic/claude-3-opus'), ('claude-3-opus'),
    ('anthropic/claude-3-opus-20240229'), ('claude-3-opus-20240229');

-- Every current row a price applies to, with the values it must carry.
CREATE TEMP TABLE price_targets_0028 ON COMMIT DROP AS
-- (a) The model's own `provider/model` row.
SELECT o.model_id AS target_id, o.provider, o.display_name, o.tier,
       o.input_cost_per_mtok_mc, o.output_cost_per_mtok_mc, o.context_window,
       o.supports_tools, o.supports_vision, o.supports_chat, o.is_active, o.cache_read_bp,
       o.cache_write_bp, o.long_context_threshold_tokens, o.long_context_input_per_mtok_mc,
       o.long_context_output_per_mtok_mc, o.source
FROM official_prices_0028 o
UNION ALL
-- (b) Its bare-name twin, when the database has one.
SELECT split_part(o.model_id, '/', 2), o.provider, o.display_name, o.tier,
       o.input_cost_per_mtok_mc, o.output_cost_per_mtok_mc, o.context_window,
       o.supports_tools, o.supports_vision, o.supports_chat, o.is_active, o.cache_read_bp,
       o.cache_write_bp, o.long_context_threshold_tokens, o.long_context_input_per_mtok_mc,
       o.long_context_output_per_mtok_mc, o.source
FROM official_prices_0028 o
WHERE EXISTS (
    SELECT 1 FROM model_pricing mp
    WHERE mp.model_id = split_part(o.model_id, '/', 2) AND mp.effective_to IS NULL
)
UNION ALL
-- (c) Its dated snapshots, canonical or bare, from the same provider. A snapshot listed as
-- retired in its own right keeps its stored price: OpenAI priced some old snapshots
-- differently from their alias (gpt-4o-2024-05-13 was $5/$15), and it is deactivated
-- below either way.
SELECT mp.model_id, o.provider,
       o.display_name || ' (snapshot ' ||
           substring(mp.model_id FROM '[-@](\d{4}-\d{2}-\d{2}|\d{8})$') || ')',
       o.tier, o.input_cost_per_mtok_mc, o.output_cost_per_mtok_mc, o.context_window,
       o.supports_tools, o.supports_vision, o.supports_chat, o.is_active, o.cache_read_bp,
       o.cache_write_bp, o.long_context_threshold_tokens, o.long_context_input_per_mtok_mc,
       o.long_context_output_per_mtok_mc, o.source
FROM model_pricing mp
JOIN official_prices_0028 o
  ON regexp_replace(mp.model_id, '[-@](\d{4}-\d{2}-\d{2}|\d{8})$', '')
     IN (o.model_id, split_part(o.model_id, '/', 2))
WHERE mp.effective_to IS NULL
  AND mp.provider = o.provider
  AND mp.model_id ~ '[-@](\d{4}-\d{2}-\d{2}|\d{8})$'
  AND mp.model_id NOT IN (SELECT model_id FROM retired_0028)
UNION ALL
-- (d) The price aliases, canonical always (inserted below when missing) and bare when the
-- database has that row. Inactive: never offered or chosen by the router.
SELECT n.name, o.provider, a.display_name, o.tier,
       o.input_cost_per_mtok_mc, o.output_cost_per_mtok_mc, o.context_window,
       o.supports_tools, o.supports_vision, o.supports_chat, false, o.cache_read_bp,
       o.cache_write_bp, o.long_context_threshold_tokens, o.long_context_input_per_mtok_mc,
       o.long_context_output_per_mtok_mc, o.source || ' (priced as ' || o.model_id || ')'
FROM price_aliases_0028 a
JOIN official_prices_0028 o ON o.model_id = a.target
CROSS JOIN LATERAL (VALUES (a.alias), (split_part(a.alias, '/', 2))) AS n(name)
WHERE n.name = a.alias
   OR EXISTS (SELECT 1 FROM model_pricing mp WHERE mp.model_id = n.name AND mp.effective_to IS NULL)
UNION ALL
-- (e) A row of a name served as another model, priced as that model; never offered.
SELECT a.alias, o.provider, a.alias || ' (served as ' || o.display_name || ')', o.tier,
       o.input_cost_per_mtok_mc, o.output_cost_per_mtok_mc, o.context_window,
       o.supports_tools, o.supports_vision, o.supports_chat, false, o.cache_read_bp,
       o.cache_write_bp, o.long_context_threshold_tokens, o.long_context_input_per_mtok_mc,
       o.long_context_output_per_mtok_mc, o.source
FROM alias_targets_0028 a
JOIN official_prices_0028 o ON o.model_id = a.target
WHERE EXISTS (
    SELECT 1 FROM model_pricing mp WHERE mp.model_id = a.alias AND mp.effective_to IS NULL
);

-- The current rows that disagree with their target in any billed or displayed field.
CREATE TEMP TABLE superseded_0028 ON COMMIT DROP AS
SELECT mp.id AS row_id,
       t.target_id,
       t.provider,
       t.display_name,
       t.tier,
       t.input_cost_per_mtok_mc,
       t.output_cost_per_mtok_mc,
       t.context_window,
       t.supports_tools,
       t.supports_vision,
       t.supports_chat,
       -- Only ever lowered: a sheet-current model keeps the flag an operator gave it.
       (t.is_active AND mp.is_active) AS is_active,
       t.cache_read_bp,
       t.cache_write_bp,
       t.long_context_threshold_tokens,
       t.long_context_input_per_mtok_mc,
       t.long_context_output_per_mtok_mc,
       t.source
FROM model_pricing mp
JOIN price_targets_0028 t ON mp.model_id = t.target_id
WHERE mp.effective_to IS NULL
  AND (mp.provider, mp.display_name, mp.tier, mp.input_cost_per_mtok_mc,
       mp.output_cost_per_mtok_mc, mp.context_window, mp.supports_tools, mp.supports_vision,
       mp.supports_chat, mp.is_active, mp.cache_read_bp, mp.cache_write_bp,
       mp.long_context_threshold_tokens, mp.long_context_input_per_mtok_mc,
       mp.long_context_output_per_mtok_mc, mp.source)
      IS DISTINCT FROM
      (t.provider, t.display_name, t.tier, t.input_cost_per_mtok_mc,
       t.output_cost_per_mtok_mc, t.context_window, t.supports_tools, t.supports_vision,
       t.supports_chat, (t.is_active AND mp.is_active), t.cache_read_bp, t.cache_write_bp,
       t.long_context_threshold_tokens, t.long_context_input_per_mtok_mc,
       t.long_context_output_per_mtok_mc, t.source);

-- Close the stale rows, then insert their corrections.
UPDATE model_pricing mp
SET effective_to = NOW()
FROM superseded_0028 s
WHERE mp.id = s.row_id;

INSERT INTO model_pricing
    (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
     output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
     supports_chat, is_active, cache_read_bp, cache_write_bp,
     long_context_threshold_tokens, long_context_input_per_mtok_mc,
     long_context_output_per_mtok_mc, source)
SELECT target_id, provider, display_name, tier, input_cost_per_mtok_mc,
       output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
       supports_chat, is_active, cache_read_bp, cache_write_bp,
       long_context_threshold_tokens, long_context_input_per_mtok_mc,
       long_context_output_per_mtok_mc, source
FROM superseded_0028;

-- Sheet models and price aliases the database has never had a current row for. (Bare
-- twins, snapshots and served-as aliases are corrected only where a row exists.)
INSERT INTO model_pricing
    (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
     output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
     supports_chat, is_active, cache_read_bp, cache_write_bp,
     long_context_threshold_tokens, long_context_input_per_mtok_mc,
     long_context_output_per_mtok_mc, source)
SELECT t.target_id, t.provider, t.display_name, t.tier, t.input_cost_per_mtok_mc,
       t.output_cost_per_mtok_mc, t.context_window, t.supports_tools, t.supports_vision,
       t.supports_chat, t.is_active, t.cache_read_bp, t.cache_write_bp,
       t.long_context_threshold_tokens, t.long_context_input_per_mtok_mc,
       t.long_context_output_per_mtok_mc, t.source
FROM price_targets_0028 t
WHERE (t.target_id IN (SELECT model_id FROM official_prices_0028)
       OR t.target_id IN (SELECT alias FROM price_aliases_0028))
  AND NOT EXISTS (
      SELECT 1 FROM model_pricing mp
      WHERE mp.model_id = t.target_id AND mp.effective_to IS NULL
  );

-- Retired at the provider, and every dated snapshot of a retired model: never offered or
-- routed again. Undo one with the same UPDATE setting is_active = true (the gateway's
-- RETIRED_MODEL_IDS still keeps it out until the code changes too).
UPDATE model_pricing
SET is_active = false
WHERE effective_to IS NULL
  AND is_active
  AND (model_id IN (SELECT model_id FROM retired_0028)
       OR regexp_replace(model_id, '[-@](\d{4}-\d{2}-\d{2}|\d{8})$', '')
          IN (SELECT model_id FROM retired_0028));

-- Every other current OpenAI, Anthropic and Google row: no verified price applies to it,
-- so it is never offered or routed (step 6 above). Re-activate one only after pricing it
-- (docs/runbooks/pricing-update.md, "Verify the database").
UPDATE model_pricing mp
SET is_active = false
WHERE mp.effective_to IS NULL
  AND mp.is_active
  AND mp.provider IN ('openai', 'anthropic', 'google')
  AND NOT EXISTS (SELECT 1 FROM price_targets_0028 t WHERE t.target_id = mp.model_id);

-- The long-context threshold is now "strictly more than N" (Google, OpenAI and
-- Anthropic's wording). xAI's rate switches when a prompt *reaches* 200k, so its rows move
-- to 199999 to bill exactly as before — superseded, like any change to a billed field.
CREATE TEMP TABLE grok_thresholds_0028 ON COMMIT DROP AS
SELECT id FROM model_pricing
WHERE effective_to IS NULL
  AND provider = 'grok'
  AND long_context_threshold_tokens = 200000;

UPDATE model_pricing
SET effective_to = NOW()
WHERE id IN (SELECT id FROM grok_thresholds_0028);

INSERT INTO model_pricing
    (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
     output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
     supports_chat, is_active, cache_read_bp, cache_write_bp,
     long_context_threshold_tokens, long_context_input_per_mtok_mc,
     long_context_output_per_mtok_mc, source)
SELECT model_id, provider, display_name, tier, input_cost_per_mtok_mc,
       output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
       supports_chat, is_active, cache_read_bp, cache_write_bp,
       199999, long_context_input_per_mtok_mc, long_context_output_per_mtok_mc, source
FROM model_pricing
WHERE id IN (SELECT id FROM grok_thresholds_0028);
