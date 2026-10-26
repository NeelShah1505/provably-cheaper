-- Migration 0031: give every model the gateway bills from its code seed alone a row in
-- model_pricing, at the seed's verified price (integration review of release 2, 2026-10-26).
--
-- Why: the nightly drift check (workers::scheduler::check_pricing_drift) compares the
-- in-memory table with the stored rows, and reports a model the table serves but the
-- database lacks as drift — "a migration was missed and the price in production is
-- whatever the binary shipped with, which nobody reviewed". 29 active models have only
-- ever lived in the code seed (pricing.rs: Vertex, DeepSeek V4, Mistral, Moonshot Kimi,
-- Z.ai GLM, Bedrock Claude, MiniMax, Grok 4.x), so production would log 29 drift lines
-- every night and real drift would be buried in them. None is new in release 2; every
-- model track Q added already has a row.
--
-- Nothing a request is billed changes. These models are served and billed today from the
-- seed row the gateway unions with the database for any id it has no row for
-- (metering::pricing::merge_with_seed); the rows below carry exactly those values —
-- price, cache and long-context rates, window, capability flags, display name and source,
-- generated from the runtime table — and the DB-backed test
-- pricing_migrations::a_freshly_migrated_database_reports_no_pricing_drift pins them
-- against it. Bare-name ownership does not move either: where a bare name is shared
-- (`claude-sonnet-4-6`, `gemini-3.6-flash`), the provider's own row sorts first among
-- database rows (`anthropic/` before `bedrock/`, `google/` before `vertex/`), as it is
-- declared first in the seed.
--
-- What it does, and why it is safe to re-run:
--   1. A current row for one of these ids whose price is a placeholder — the first model
--      discovery's guess ('Discovered via ...'), UNVERIFIED, or 'discovered, unpriced' —
--      is SUPERSEDED by the verified row (effective_to closed, the row inserted), as the
--      runtime already prices it (merge_with_seed). `is_active` follows the runtime too:
--      a guessed or UNVERIFIED row an operator deactivated stays inactive; a
--      'discovered, unpriced' row was never loaded, so it takes the seed's flag.
--   2. An id with no current row gets the verified row.
--   3. A current row with any other source — a price an operator or a migration entered —
--      is left alone. Re-running finds every id already holding a verified row: a no-op.

CREATE TEMP TABLE seed_prices_0031 (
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

INSERT INTO seed_prices_0031 VALUES
    ('vertex/gemini-3.6-flash', 'vertex', 'Gemini 3.6 Flash (Vertex AI)', 'mid', 750000, 3750000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google (Vertex parity) published pricing — verified 2026-09-21'),
    ('vertex/gemini-3.1-pro-preview', 'vertex', 'Gemini 3.1 Pro Preview (Vertex AI)', 'premium', 2000000, 12000000, 1048576, true, true, true, true, 1000, 10000, 200000, 4000000, 18000000, 'Google (Vertex parity) published pricing — verified 2026-09-21'),
    ('deepseek/deepseek-v4.1-flash', 'deepseek', 'DeepSeek V4.1 Flash', 'cheap', 300000, 1200000, 1000000, true, false, true, true, 200, 10000, NULL, NULL, NULL, 'DeepSeek published pricing — verified 2026-09-21'),
    ('deepseek/deepseek-v4-flash', 'deepseek', 'DeepSeek V4 Flash', 'cheap', 300000, 1200000, 1000000, true, false, true, true, 200, 10000, NULL, NULL, NULL, 'DeepSeek published pricing — verified 2026-09-21'),
    ('deepseek/deepseek-v4-pro', 'deepseek', 'DeepSeek V4 Pro', 'mid', 1320000, 3960000, 1000000, true, false, true, true, 334, 10000, NULL, NULL, NULL, 'DeepSeek published pricing — verified 2026-09-21'),
    ('mistral/mistral-large-2512', 'mistral', 'Mistral Large 3', 'premium', 500000, 1500000, 262144, true, true, true, true, 10000, 10000, NULL, NULL, NULL, 'Mistral published pricing — verified 2026-09-21'),
    ('mistral/mistral-medium-3-5', 'mistral', 'Mistral Medium 3.5', 'premium', 1500000, 7500000, 262144, true, true, true, true, 10000, 10000, NULL, NULL, NULL, 'Mistral published pricing — verified 2026-09-21'),
    ('mistral/mistral-small-2603', 'mistral', 'Mistral Small 4', 'cheap', 150000, 600000, 262144, true, false, true, true, 10000, 10000, NULL, NULL, NULL, 'Mistral published pricing — verified 2026-09-21'),
    ('mistral/mistral-embed-2312', 'mistral', 'Mistral Embed', 'cheap', 100000, 0, 8192, false, false, false, true, 10000, 10000, NULL, NULL, NULL, 'Mistral published pricing — verified 2026-09-21'),
    ('moonshot/kimi-k3', 'moonshot', 'Kimi K3', 'frontier', 3000000, 15000000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Moonshot published pricing — verified 2026-09-21'),
    ('moonshot/kimi-k2.7-code', 'moonshot', 'Kimi K2.7 Code', 'premium', 950000, 4000000, 262144, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'Moonshot published pricing — verified 2026-09-21'),
    ('zai/glm-5.3-flashx', 'zai', 'GLM-5.3 FlashX', 'mid', 370000, 1250000, 1000000, true, true, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
    ('zai/glm-5.2', 'zai', 'GLM-5.2', 'frontier', 1400000, 4400000, 1000000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
    ('zai/glm-5.1', 'zai', 'GLM-5.1', 'frontier', 1400000, 4400000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
    ('zai/glm-4.7', 'zai', 'GLM-4.7', 'premium', 600000, 2200000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
    ('zai/glm-4.7-flashx', 'zai', 'GLM-4.7 FlashX', 'cheap', 70000, 400000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
    ('zai/glm-4.6', 'zai', 'GLM-4.6', 'premium', 600000, 2200000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
    ('zai/glm-4.5-x', 'zai', 'GLM-4.5 X', 'frontier', 2200000, 8900000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
    ('zai/glm-4.5-airx', 'zai', 'GLM-4.5 AirX', 'premium', 1100000, 4500000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
    ('zai/glm-4-32b-0414-128k', 'zai', 'GLM-4 32B', 'cheap', 100000, 100000, 131072, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
    ('zai/glm-4.6v', 'zai', 'GLM-4.6V', 'mid', 300000, 900000, 128000, true, true, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
    ('zai/glm-4.5v', 'zai', 'GLM-4.5V', 'premium', 600000, 1800000, 128000, true, true, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
    ('bedrock/claude-sonnet-4-6', 'bedrock', 'Claude Sonnet 4.6 (Bedrock)', 'premium', 3000000, 15000000, 1000000, true, true, true, true, 10000, 10000, NULL, NULL, NULL, 'Bedrock published pricing — verified 2026-09-21'),
    ('bedrock/claude-haiku-4-5', 'bedrock', 'Claude Haiku 4.5 (Bedrock)', 'mid', 1000000, 5000000, 200000, true, true, true, true, 10000, 10000, NULL, NULL, NULL, 'Bedrock published pricing — verified 2026-09-21'),
    ('minimax/MiniMax-M3', 'minimax', 'MiniMax M3', 'mid', 300000, 1200000, 1000000, true, false, true, true, 2000, 12500, 524288, 600000, 2400000, 'MiniMax published pricing — verified 2026-09-21'),
    ('grok/grok-4.6', 'grok', 'Grok 4.6', 'frontier', 2000000, 6000000, 500000, true, true, true, true, 2500, 10000, 199999, 4000000, 12000000, 'xAI published pricing — verified 2026-09-21'),
    ('grok/grok-4.5', 'grok', 'Grok 4.5', 'frontier', 2000000, 6000000, 500000, true, true, true, true, 1500, 10000, 199999, 4000000, 12000000, 'xAI published pricing — verified 2026-09-21'),
    ('grok/grok-4.3', 'grok', 'Grok 4.3', 'premium', 1250000, 2500000, 1000000, true, true, true, true, 1600, 10000, 199999, 2500000, 5000000, 'xAI published pricing — verified 2026-09-21'),
    ('mistral/codestral-2508', 'mistral', 'Codestral 2508', 'mid', 300000, 900000, 256000, true, false, true, true, 10000, 10000, NULL, NULL, NULL, 'Mistral published pricing — verified 2026-09-21');

-- 1. Placeholder rows for these ids, superseded by the verified price.
CREATE TEMP TABLE superseded_0031 ON COMMIT DROP AS
SELECT mp.id AS row_id,
       s.model_id,
       s.provider,
       s.display_name,
       s.tier,
       s.input_cost_per_mtok_mc,
       s.output_cost_per_mtok_mc,
       s.context_window,
       s.supports_tools,
       s.supports_vision,
       s.supports_chat,
       CASE
           WHEN mp.source LIKE 'discovered, unpriced%' THEN s.is_active
           ELSE (s.is_active AND mp.is_active)
       END AS is_active,
       s.cache_read_bp,
       s.cache_write_bp,
       s.long_context_threshold_tokens,
       s.long_context_input_per_mtok_mc,
       s.long_context_output_per_mtok_mc,
       s.source
FROM model_pricing mp
JOIN seed_prices_0031 s ON s.model_id = mp.model_id
WHERE mp.effective_to IS NULL
  AND (mp.source LIKE 'Discovered via%'
       OR mp.source LIKE '%UNVERIFIED%'
       OR mp.source LIKE 'discovered, unpriced%');

UPDATE model_pricing mp
SET effective_to = NOW()
FROM superseded_0031 s
WHERE mp.id = s.row_id;

INSERT INTO model_pricing
    (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
     output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
     supports_chat, is_active, cache_read_bp, cache_write_bp,
     long_context_threshold_tokens, long_context_input_per_mtok_mc,
     long_context_output_per_mtok_mc, source)
SELECT model_id, provider, display_name, tier, input_cost_per_mtok_mc,
       output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
       supports_chat, is_active, cache_read_bp, cache_write_bp,
       long_context_threshold_tokens, long_context_input_per_mtok_mc,
       long_context_output_per_mtok_mc, source
FROM superseded_0031;

-- 2. Ids with no current row at all.
INSERT INTO model_pricing
    (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
     output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
     supports_chat, is_active, cache_read_bp, cache_write_bp,
     long_context_threshold_tokens, long_context_input_per_mtok_mc,
     long_context_output_per_mtok_mc, source)
SELECT s.model_id, s.provider, s.display_name, s.tier, s.input_cost_per_mtok_mc,
       s.output_cost_per_mtok_mc, s.context_window, s.supports_tools, s.supports_vision,
       s.supports_chat, s.is_active, s.cache_read_bp, s.cache_write_bp,
       s.long_context_threshold_tokens, s.long_context_input_per_mtok_mc,
       s.long_context_output_per_mtok_mc, s.source
FROM seed_prices_0031 s
WHERE NOT EXISTS (
    SELECT 1 FROM model_pricing mp
    WHERE mp.model_id = s.model_id AND mp.effective_to IS NULL
);
