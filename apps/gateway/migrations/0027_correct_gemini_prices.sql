-- Correct the Gemini prices migrations 0022 and 0023 overwrote by pattern (audit A-029).
--
-- 0023 set every '%gemini%flash%' row to $0.10/$0.40 (tier cheap) and every
-- '%gemini%pro%' row to $1.25/$10.00. Live QA on 2026-10-25 (docs/qa/2026-10-25-live,
-- LQ-031) found the deployment billing gemini-3.8-flash and gemini-flash-latest at
-- $0.10/$0.40 while Google lists 3.x Flash at $0.75/$3.75 — every Gemini request was
-- under-billed about 8x, and savings computed against those prices were wrong too.
--
-- Prices: https://ai.google.dev/gemini-api/docs/pricing (page dated 2026-10-22, read
-- 2026-10-25), USD per 1M tokens, standard paid tier, text. They match the code seed in
-- metering/pricing.rs, which 0023 had overridden in the database. The `-latest` aliases have
-- no documented target; Google's changelog last pointed gemini-flash-latest at a 3.x Flash
-- and gemini-pro-latest at 3 Pro Preview (now served by 3.1 Pro Preview), so they are priced
-- as those families. Confirm against a Google billing export (docs/founder-actions.md FA-016).
-- Scheduled list-price changes (3.x Flash to $1.50/$7.50 on 2026-12-31) need a new migration
-- on that date (FA-018).
--
-- Versioned, never in place: the current row is closed (effective_to = NOW()) and a new row
-- with the corrected price opens, exactly like repo::upsert_pricing, so requests already
-- billed keep the price they were billed at. Only rows that exist and differ change, so
-- re-running is a no-op.

CREATE TEMP TABLE gemini_price_fix (
    model_id      TEXT PRIMARY KEY,
    tier          TEXT NOT NULL,
    input_mc      BIGINT NOT NULL,
    output_mc     BIGINT NOT NULL,
    lc_threshold  BIGINT,
    lc_input_mc   BIGINT,
    lc_output_mc  BIGINT
) ON COMMIT DROP;

INSERT INTO gemini_price_fix VALUES
    -- 3.x Flash: $0.75 / $3.75 (3.7 and 3.5 Flash are auto-routed to 3.8 and 3.6).
    ('google/gemini-3.8-flash',        'mid',     750000,   3750000, NULL, NULL, NULL),
    ('gemini-3.8-flash',               'mid',     750000,   3750000, NULL, NULL, NULL),
    ('vertex/gemini-3.8-flash',        'mid',     750000,   3750000, NULL, NULL, NULL),
    ('google/gemini-3.7-flash',        'mid',     750000,   3750000, NULL, NULL, NULL),
    ('gemini-3.7-flash',               'mid',     750000,   3750000, NULL, NULL, NULL),
    ('google/gemini-3.6-flash',        'mid',     750000,   3750000, NULL, NULL, NULL),
    ('gemini-3.6-flash',               'mid',     750000,   3750000, NULL, NULL, NULL),
    ('vertex/gemini-3.6-flash',        'mid',     750000,   3750000, NULL, NULL, NULL),
    ('google/gemini-3.5-flash',        'mid',     750000,   3750000, NULL, NULL, NULL),
    ('gemini-3.5-flash',               'mid',     750000,   3750000, NULL, NULL, NULL),
    ('google/gemini-flash-latest',     'mid',     750000,   3750000, NULL, NULL, NULL),
    ('gemini-flash-latest',            'mid',     750000,   3750000, NULL, NULL, NULL),
    -- 3 Flash Preview: $0.50 / $3.00.
    ('google/gemini-3-flash-preview',  'mid',     500000,   3000000, NULL, NULL, NULL),
    ('gemini-3-flash-preview',         'mid',     500000,   3000000, NULL, NULL, NULL),
    -- Flash-Lite: 3.5 at $0.30 / $2.50, 3.1 at $0.25 / $1.50.
    ('google/gemini-3.5-flash-lite',   'cheap',   300000,   2500000, NULL, NULL, NULL),
    ('gemini-3.5-flash-lite',          'cheap',   300000,   2500000, NULL, NULL, NULL),
    ('google/gemini-3.1-flash-lite',   'cheap',   250000,   1500000, NULL, NULL, NULL),
    ('gemini-3.1-flash-lite',          'cheap',   250000,   1500000, NULL, NULL, NULL),
    -- 3.1 Pro Preview: $2 / $12, and $4 / $18 for prompts above 200k tokens.
    ('google/gemini-3.1-pro-preview',  'premium', 2000000, 12000000, 200000, 4000000, 18000000),
    ('gemini-3.1-pro-preview',         'premium', 2000000, 12000000, 200000, 4000000, 18000000),
    ('vertex/gemini-3.1-pro-preview',  'premium', 2000000, 12000000, 200000, 4000000, 18000000),
    ('google/gemini-pro-latest',       'premium', 2000000, 12000000, 200000, 4000000, 18000000),
    ('gemini-pro-latest',              'premium', 2000000, 12000000, 200000, 4000000, 18000000),
    -- 2.5 Flash: $0.30 / $2.50 (inactive since 0026, still priced for accounts that use it).
    ('google/gemini-2.5-flash',        'mid',     300000,   2500000, NULL, NULL, NULL),
    ('gemini-2.5-flash',               'mid',     300000,   2500000, NULL, NULL, NULL),
    ('vertex/gemini-2.5-flash',        'mid',     300000,   2500000, NULL, NULL, NULL);

CREATE TEMP TABLE gemini_price_old ON COMMIT DROP AS
SELECT mp.*
FROM model_pricing mp
JOIN gemini_price_fix f USING (model_id)
WHERE mp.effective_to IS NULL
  AND (mp.input_cost_per_mtok_mc, mp.output_cost_per_mtok_mc, mp.tier,
       mp.long_context_threshold_tokens, mp.long_context_input_per_mtok_mc,
       mp.long_context_output_per_mtok_mc)
      IS DISTINCT FROM
      (f.input_mc, f.output_mc, f.tier, f.lc_threshold, f.lc_input_mc, f.lc_output_mc);

UPDATE model_pricing mp
SET effective_to = NOW()
FROM gemini_price_old o
WHERE mp.id = o.id;

INSERT INTO model_pricing (
    model_id, provider, display_name, tier, input_cost_per_mtok_mc, output_cost_per_mtok_mc,
    context_window, supports_tools, supports_vision, supports_chat, is_active, source,
    cache_read_bp, cache_write_bp, long_context_threshold_tokens,
    long_context_input_per_mtok_mc, long_context_output_per_mtok_mc, effective_from
)
SELECT o.model_id, o.provider, o.display_name, f.tier, f.input_mc, f.output_mc,
       o.context_window, o.supports_tools, o.supports_vision, o.supports_chat, o.is_active,
       'https://ai.google.dev/gemini-api/docs/pricing (2026-10-22), verified 2026-10-25; migration 0027',
       o.cache_read_bp, o.cache_write_bp, f.lc_threshold, f.lc_input_mc, f.lc_output_mc, NOW()
FROM gemini_price_old o
JOIN gemini_price_fix f USING (model_id);
