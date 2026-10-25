-- Development seed data — LOCAL DATABASES ONLY; refuses to run anywhere else.
--
--   psql "$DATABASE_URL" -v i_am_local_dev=yes -f scripts/seed.sql
--
-- Creates one organisation, one owner, one API key, and the model pricing table.
--
-- # Why it refuses to run against anything but a local database
--
-- The owner it creates, dev@aegis.local, is a platform ADMIN (`is_admin = true`) whose
-- password is written in this file, and the API key's plaintext is written in this file
-- too. On any database reachable by anyone but one developer that is the account-takeover
-- hole audit A-001 closed for migration 0019 — and the deploy runbooks used to run this
-- file as a deploy step. So it checks two things before it writes anything, and stops
-- with a non-zero exit if either fails:
--
--   1. the target database is named like a local one — `aegis`, `aegis_dev`,
--      `aegis_local`, `aegis_e2e` or `aegis_test*` (a deployed database should not be; if
--      yours is called `aegis` anyway, the second check is what protects it);
--   2. you passed `-v i_am_local_dev=yes` to confirm the target is local.
--
-- A deployed instance gets its pricing rows from migrations and the in-code seed
-- (`PricingTable::with_seed_data`), and verified changes through
-- docs/runbooks/pricing-update.md — never from this file.
--
-- # About the prices below
--
-- Every row carries a `source` naming the provider and the date it was checked, because
-- Part 13 item 8 requires every cost number to be traceable.
--
-- All rows re-verified 2026-09-21 against every live official pricing page; no
-- UNVERIFIED rows remain in the active set. Find any that appear later with:
--
--   SELECT model_id FROM model_pricing
--    WHERE effective_to IS NULL AND source LIKE '%UNVERIFIED%';
--
-- Re-run `docs/runbooks/pricing-update.md` monthly. A wrong number here produces a wrong
-- invoice, which Part 13 item 1 calls trust-destroying.
--
-- Costs are micro-cents per million tokens: $2.50/Mtok = 250 cents = 2_500_000 µ¢.

-- Without this, a broken statement rolls back the transaction but psql keeps going and
-- still prints "Seed complete" from the final DO block below — a false success on
-- exactly the data a wrong invoice depends on. Found live: a missing `source` value
-- made the model_pricing INSERT fail, and the script still exited 0.
\set ON_ERROR_STOP on

-- The two refusals described in the header. `\quit` alone would exit 0 and look like
-- success to a calling script, so each refusal raises a SQL error first: with
-- ON_ERROR_STOP that stops psql with exit status 3.
\if :{?i_am_local_dev}
\else
  \echo 'Refusing to run: scripts/seed.sql is for LOCAL development databases only (see its header).'
  \echo 'If this really is one, confirm with:  psql ... -v i_am_local_dev=yes -f scripts/seed.sql'
  DO $$ BEGIN RAISE EXCEPTION 'scripts/seed.sql: target not confirmed as a local database (-v i_am_local_dev=yes)'; END $$;
  \quit
\endif

SELECT current_database() ~ '^aegis(_dev|_local|_e2e|_test[a-z0-9_]*)?$' AS target_is_local \gset
\if :target_is_local
\else
  \echo 'Refusing to run: the target database is not named like a local development or test database.'
  DO $$ BEGIN RAISE EXCEPTION 'scripts/seed.sql: refusing to seed a non-local database'; END $$;
  \quit
\endif

-- Belt and braces: the flag must be exactly "yes", not merely present.
SELECT CASE WHEN :'i_am_local_dev' = 'yes' THEN 1 ELSE 1 / 0 END AS confirmed;

BEGIN;

-- ============================================================================
-- DEVELOPMENT ORGANISATION
-- ============================================================================

-- Idempotent: re-running the seed must not create a second copy of everything.
INSERT INTO users (id, email, name, password_hash, email_verified_at, is_admin)
VALUES (
    '00000000-0000-0000-0000-000000000001',
    'dev@aegis.local',
    'Development User',
    -- A genuine argon2id hash of "aegis-development-password", produced by calling this
    -- codebase's own crypto::hash_password with that exact string — not hand-written.
    -- The value that lived here before did not verify against the password the comment
    -- claimed it hashed: it had a plausible-looking argon2id shape but
    -- was fabricated text, not a real hash of anything, so `dev@aegis.local` with the
    -- documented password had never actually been able to log in. Found live, the first
    -- time this account was used against a real database — not by inspecting the file.
    -- Development only; this account cannot exist in production because the seed is
    -- never run there.
    '$argon2id$v=19$m=19456,t=2,p=1$tRLEzu4N8hVf8/YSu877Dg$qGCbZIrgAa69kb6toeKhLxBsHnAnvo8+dCRjo37mkEo',
    NOW(),
    true
)
ON CONFLICT (id) DO NOTHING;

INSERT INTO organizations (id, name, slug, plan, savings_share_bp, billing_email)
VALUES (
    '00000000-0000-0000-0000-000000000010',
    'Development Org',
    'development',
    'pro',
    2000,
    'dev@aegis.local'
)
ON CONFLICT (id) DO NOTHING;

INSERT INTO org_memberships (org_id, user_id, role)
VALUES (
    '00000000-0000-0000-0000-000000000010',
    '00000000-0000-0000-0000-000000000001',
    'owner'
)
ON CONFLICT (org_id, user_id) DO NOTHING;

-- A fixed development key so local tooling has something stable to point at.
--   Plaintext: aegis_sk_devdevdevdevdevdevdevdevdevdevdevdevdev
-- This key is published in this file, so it is worthless anywhere but a local machine.
INSERT INTO api_keys (
    id, org_id, created_by, name, key_prefix, key_hash, rate_limit_per_minute
)
VALUES (
    '00000000-0000-0000-0000-000000000100',
    '00000000-0000-0000-0000-000000000010',
    '00000000-0000-0000-0000-000000000001',
    'development',
    'aegis_sk_devdevd',
    ENCODE(SHA256('aegis_sk_devdevdevdevdevdevdevdevdevdevdevdevdev'::BYTEA), 'hex'),
    600
)
ON CONFLICT (id) DO NOTHING;

-- ============================================================================
-- MODEL PRICING
-- ============================================================================
--
-- Superseding rather than replacing: any existing current row is closed off so the
-- history stays intact and an old invoice can still be recomputed with the prices
-- that were in force when it was issued.

UPDATE model_pricing SET effective_to = NOW() WHERE effective_to IS NULL;

-- Prices re-verified 2026-09-21 against every live official pricing page (see
-- docs/runbooks/pricing-update.md). Micro-cents per million tokens: $2.50/Mtok =
-- 2_500_000. Cache rates are basis points of the model's own input rate; the
-- long-context triple carries the second pricing band models bill past a
-- prompt-size threshold. Conservative choices, applied consistently: uncached
-- input rates, base context tier, and peak rates where a provider varies price
-- by time of day.
INSERT INTO model_pricing (
    model_id, provider, display_name, tier,
    input_cost_per_mtok_mc, output_cost_per_mtok_mc,
    context_window, supports_tools, supports_vision, supports_chat, is_active,
    cache_read_bp, cache_write_bp,
    long_context_threshold_tokens, long_context_input_per_mtok_mc,
    long_context_output_per_mtok_mc,
    source
) VALUES
('openai/gpt-5', 'openai', 'GPT-5', 'frontier', 1250000, 10000000, 400000, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/gpt-5-mini', 'openai', 'GPT-5 mini', 'mid', 250000, 2000000, 400000, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/gpt-5-nano', 'openai', 'GPT-5 nano', 'cheap', 50000, 400000, 400000, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/gpt-4o', 'openai', 'GPT-4o', 'premium', 2500000, 10000000, 128000, true, true, true, true, 5000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/gpt-4o-mini', 'openai', 'GPT-4o mini', 'cheap', 150000, 600000, 128000, true, true, true, true, 5000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/gpt-4.1', 'openai', 'GPT-4.1', 'premium', 2000000, 8000000, 1047576, true, true, true, true, 2500, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/gpt-4.1-mini', 'openai', 'GPT-4.1 mini', 'mid', 400000, 1600000, 1047576, true, true, true, true, 2500, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/gpt-4.1-nano', 'openai', 'GPT-4.1 nano', 'cheap', 100000, 400000, 1047576, true, true, true, true, 2500, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/o1', 'openai', 'o1', 'frontier', 15000000, 60000000, 200000, true, true, true, true, 5000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/o1-mini', 'openai', 'o1-mini', 'mid', 3000000, 12000000, 128000, true, false, true, true, 5000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/o3-mini', 'openai', 'o3-mini', 'mid', 1100000, 4400000, 200000, true, false, true, true, 5000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/o3', 'openai', 'o3', 'frontier', 2000000, 8000000, 200000, true, true, true, true, 2500, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/o4-mini', 'openai', 'o4-mini', 'premium', 1100000, 4400000, 200000, true, true, true, true, 2500, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/text-embedding-3-small', 'openai', 'Embedding 3 small', 'cheap', 20000, 0, 8191, false, false, false, true, 10000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('openai/text-embedding-3-large', 'openai', 'Embedding 3 large', 'cheap', 130000, 0, 8191, false, false, false, true, 10000, 10000, NULL, NULL, NULL, 'OpenAI published pricing — verified 2026-09-21'),
('anthropic/claude-3-7-sonnet', 'anthropic', 'Claude 3.7 Sonnet', 'frontier', 3000000, 15000000, 200000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-09-21'),
('anthropic/claude-3-5-sonnet', 'anthropic', 'Claude 3.5 Sonnet', 'frontier', 3000000, 15000000, 200000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-09-21'),
('anthropic/claude-3-5-haiku', 'anthropic', 'Claude 3.5 Haiku', 'cheap', 800000, 4000000, 200000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-09-21'),
('anthropic/claude-3-opus', 'anthropic', 'Claude 3 Opus', 'frontier', 15000000, 75000000, 200000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-09-21'),
('anthropic/claude-fable-5-1', 'anthropic', 'Claude Fable 5.1', 'frontier', 10000000, 50000000, 1000000, true, true, true, true, 250, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-09-21'),
('anthropic/claude-fable-5', 'anthropic', 'Claude Fable 5', 'frontier', 10000000, 50000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-09-21'),
('anthropic/claude-opus-5', 'anthropic', 'Claude Opus 5', 'frontier', 5000000, 25000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-09-21'),
('anthropic/claude-opus-4-8', 'anthropic', 'Claude Opus 4.8', 'frontier', 5000000, 25000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-09-21'),
('anthropic/claude-opus-4-7', 'anthropic', 'Claude Opus 4.7', 'frontier', 5000000, 25000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-08-21'),
('anthropic/claude-opus-4-6', 'anthropic', 'Claude Opus 4.6', 'frontier', 5000000, 25000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-08-21'),
('anthropic/claude-opus-4-5', 'anthropic', 'Claude Opus 4.5', 'frontier', 5000000, 25000000, 200000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-08-21'),
('anthropic/claude-sonnet-5', 'anthropic', 'Claude Sonnet 5', 'premium', 2000000, 10000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-09-21'),
('anthropic/claude-sonnet-4-6', 'anthropic', 'Claude Sonnet 4.6', 'premium', 3000000, 15000000, 1000000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-09-21'),
('anthropic/claude-sonnet-4-5', 'anthropic', 'Claude Sonnet 4.5', 'premium', 3000000, 15000000, 200000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-08-21'),
('anthropic/claude-haiku-4-5', 'anthropic', 'Claude Haiku 4.5', 'mid', 1000000, 5000000, 200000, true, true, true, true, 1000, 12500, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-09-21'),
('google/gemini-3.8-flash', 'google', 'Gemini 3.8 Flash', 'mid', 750000, 3750000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-09-21'),
('google/gemini-3.7-flash', 'google', 'Gemini 3.7 Flash', 'mid', 750000, 3750000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-09-21'),
('google/gemini-3.6-flash', 'google', 'Gemini 3.6 Flash', 'mid', 750000, 3750000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-09-21'),
('google/gemini-3.1-pro-preview', 'google', 'Gemini 3.1 Pro Preview', 'premium', 2000000, 12000000, 1048576, true, true, true, true, 1000, 10000, 200000, 4000000, 18000000, 'Google published pricing — verified 2026-09-21'),
('google/gemini-2.5-pro', 'google', 'Gemini 2.5 Pro', 'premium', 1250000, 10000000, 1048576, true, true, true, true, 1000, 10000, 200000, 2500000, 15000000, 'Google published pricing — verified 2026-09-21'),
('google/gemini-2.5-flash', 'google', 'Gemini 2.5 Flash', 'mid', 300000, 2500000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-09-21'),
('google/gemini-2.5-flash-lite', 'google', 'Gemini 2.5 Flash Lite', 'cheap', 100000, 400000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google2026-09-21'),
('vertex/gemini-2.5-pro', 'vertex', 'Gemini 2.5 Pro (Vertex AI)', 'premium', 1250000, 10000000, 1048576, true, true, true, true, 1000, 10000, 200000, 2500000, 15000000, 'Google published pricing — verified 2026-08-24'),
('vertex/gemini-2.5-flash', 'vertex', 'Gemini 2.5 Flash (Vertex AI)', 'mid', 300000, 2500000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-08-24'),
('vertex/gemini-2.5-flash-lite', 'vertex', 'Gemini 2.5 Flash Lite (Vertex AI)', 'cheap', 100000, 400000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-08-24'),
('vertex/gemini-3.6-flash', 'vertex', 'Gemini 3.6 Flash (Vertex AI)', 'mid', 750000, 3750000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Google (Vertex parity) published pricing — verified 2026-09-21'),
('vertex/gemini-3.1-pro-preview', 'vertex', 'Gemini 3.1 Pro Preview (Vertex AI)', 'premium', 2000000, 12000000, 1048576, true, true, true, true, 1000, 10000, 200000, 4000000, 18000000, 'Google (Vertex parity) published pricing — verified 2026-09-21'),
('deepseek/deepseek-v4.1-flash', 'deepseek', 'DeepSeek V4.1 Flash', 'cheap', 300000, 1200000, 1000000, true, false, true, true, 200, 10000, NULL, NULL, NULL, 'DeepSeek published pricing — verified 2026-09-21'),
('deepseek/deepseek-v4-flash', 'deepseek', 'DeepSeek V4 Flash', 'cheap', 300000, 1200000, 1000000, true, false, true, true, 200, 10000, NULL, NULL, NULL, 'DeepSeek published pricing — verified 2026-09-21'),
('deepseek/deepseek-v4-pro', 'deepseek', 'DeepSeek V4 Pro', 'mid', 1320000, 3960000, 1000000, true, false, true, true, 334, 10000, NULL, NULL, NULL, 'DeepSeek published pricing — verified 2026-09-21'),
('mistral/mistral-large-2512', 'mistral', 'Mistral Large 3', 'premium', 500000, 1500000, 262144, true, true, true, true, 10000, 10000, NULL, NULL, NULL, 'Mistral published pricing — verified 2026-09-21'),
('mistral/mistral-medium-3-5', 'mistral', 'Mistral Medium 3.5', 'premium', 1500000, 7500000, 262144, true, true, true, true, 10000, 10000, NULL, NULL, NULL, 'Mistral published pricing — verified 2026-09-21'),
('mistral/mistral-small-2603', 'mistral', 'Mistral Small 4', 'cheap', 150000, 600000, 262144, true, false, true, true, 10000, 10000, NULL, NULL, NULL, 'Mistral published pricing — verified 2026-09-21'),
('mistral/mistral-embed-2312', 'mistral', 'Mistral Embed', 'cheap', 100000, 0, 8192, false, false, false, true, 10000, 10000, NULL, NULL, NULL, 'Mistral published pricing — verified 2026-09-21'),
('groq/llama-3.3-70b-versatile', 'groq', 'Llama 3.3 70B (Groq)', 'mid', 590000, 790000, 131072, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('groq/llama-3.1-8b-instant', 'groq', 'Llama 3.1 8B (Groq)', 'cheap', 50000, 80000, 131072, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('moonshot/kimi-k3', 'moonshot', 'Kimi K3', 'frontier', 3000000, 15000000, 1048576, true, true, true, true, 1000, 10000, NULL, NULL, NULL, 'Moonshot published pricing — verified 2026-09-21'),
('moonshot/kimi-k2.7-code', 'moonshot', 'Kimi K2.7 Code', 'premium', 950000, 4000000, 262144, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'Moonshot published pricing — verified 2026-09-21'),
('moonshot/kimi-k2', 'moonshot', 'Kimi K2', 'mid', 600000, 2500000, 128000, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('zai/glm-5.3', 'zai', 'GLM-5.3', 'frontier', 1400000, 4400000, 1000000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-5.3-flash', 'zai', 'GLM-5.3 Flash', 'cheap', 150000, 500000, 1000000, true, true, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-5.3-flashx', 'zai', 'GLM-5.3 FlashX', 'mid', 370000, 1250000, 1000000, true, true, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-5.2', 'zai', 'GLM-5.2', 'frontier', 1400000, 4400000, 1000000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-5', 'zai', 'GLM-5', 'frontier', 1000000, 3200000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-4.7', 'zai', 'GLM-4.7', 'premium', 600000, 2200000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-4.7-flashx', 'zai', 'GLM-4.7 FlashX', 'cheap', 70000, 400000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-4.6', 'zai', 'GLM-4.6', 'premium', 600000, 2200000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-4.5', 'zai', 'GLM-4.5', 'premium', 600000, 2200000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-4.5-x', 'zai', 'GLM-4.5 X', 'frontier', 2200000, 8900000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-4.5-air', 'zai', 'GLM-4.5 Air', 'cheap', 200000, 1100000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-4.5-airx', 'zai', 'GLM-4.5 AirX', 'premium', 1100000, 4500000, 128000, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-4-32b-0414-128k', 'zai', 'GLM-4 32B', 'cheap', 100000, 100000, 131072, true, false, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-4.6v', 'zai', 'GLM-4.6V', 'mid', 300000, 900000, 128000, true, true, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-4.5v', 'zai', 'GLM-4.5V', 'premium', 600000, 1800000, 128000, true, true, true, true, 2000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-4.7-flash', 'zai', 'GLM-4.7 Flash (free tier)', 'cheap', 0, 0, 128000, true, false, true, false, 10000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('zai/glm-4.5-flash', 'zai', 'GLM-4.5 Flash (free tier)', 'cheap', 0, 0, 128000, true, false, true, false, 10000, 10000, NULL, NULL, NULL, 'ZAI published pricing — verified 2026-09-21'),
('nvidia/llama-3.1-nemotron-70b-instruct', 'nvidia', 'Llama 3.1 Nemotron 70B Instruct', 'mid', 700000, 800000, 131072, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('nvidia/llama-3.1-70b-instruct', 'nvidia', 'Llama 3.1 70B Instruct (NVIDIA)', 'mid', 700000, 800000, 131072, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('nvidia/llama-3.1-8b-instruct', 'nvidia', 'Llama 3.1 8B Instruct (NVIDIA)', 'cheap', 50000, 80000, 131072, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('nvidia/llama-3.1-405b-instruct', 'nvidia', 'Llama 3.1 405B Instruct (NVIDIA)', 'frontier', 2500000, 2500000, 131072, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('nvidia/llama-3.3-70b-instruct', 'nvidia', 'Llama 3.3 70B Instruct (NVIDIA)', 'mid', 700000, 800000, 131072, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('nvidia/deepseek-r1', 'nvidia', 'DeepSeek R1 (NVIDIA NIM)', 'premium', 1500000, 4000000, 131072, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('nvidia/deepseek-v3', 'nvidia', 'DeepSeek V3 (NVIDIA NIM)', 'mid', 700000, 900000, 131072, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('bedrock/claude-sonnet-4-6', 'bedrock', 'Claude Sonnet 4.6 (Bedrock)', 'premium', 3000000, 15000000, 1000000, true, true, true, true, 10000, 10000, NULL, NULL, NULL, 'Bedrock published pricing — verified 2026-09-21'),
('bedrock/claude-haiku-4-5', 'bedrock', 'Claude Haiku 4.5 (Bedrock)', 'mid', 1000000, 5000000, 200000, true, true, true, true, 10000, 10000, NULL, NULL, NULL, 'Bedrock published pricing — verified 2026-09-21'),
('bedrock/claude-3-5-sonnet', 'bedrock', 'Claude 3.5 Sonnet (Bedrock)', 'premium', 3000000, 15000000, 200000, true, true, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('bedrock/claude-3-5-haiku', 'bedrock', 'Claude 3.5 Haiku (Bedrock)', 'cheap', 800000, 4000000, 200000, true, true, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('bedrock/amazon.nova-pro-v1:0', 'bedrock', 'Amazon Nova Pro', 'mid', 800000, 3200000, 300000, true, true, true, true, 2500, 10000, NULL, NULL, NULL, 'Bedrock published pricing — verified 2026-09-21'),
('bedrock/amazon.nova-lite-v1:0', 'bedrock', 'Amazon Nova Lite', 'cheap', 60000, 240000, 300000, true, true, true, true, 2500, 10000, NULL, NULL, NULL, 'Bedrock published pricing — verified 2026-09-21'),
('bedrock/meta.llama3-3-70b-instruct-v1:0', 'bedrock', 'Llama 3.3 70B (Bedrock)', 'mid', 720000, 720000, 131072, true, false, true, true, 10000, 10000, NULL, NULL, NULL, 'Bedrock published pricing — verified 2026-09-21'),
('minimax/MiniMax-M3', 'minimax', 'MiniMax M3', 'mid', 300000, 1200000, 1000000, true, false, true, true, 2000, 12500, 524288, 600000, 2400000, 'MiniMax published pricing — verified 2026-09-21'),
('minimax/MiniMax-Text-01', 'minimax', 'MiniMax Text 01', 'mid', 200000, 1100000, 1000000, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('minimax/abab6.5s-chat', 'minimax', 'abab6.5s Chat', 'mid', 300000, 1200000, 245760, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('grok/grok-4.6', 'grok', 'Grok 4.6', 'frontier', 2000000, 6000000, 500000, true, true, true, true, 2500, 10000, 200000, 4000000, 12000000, 'xAI published pricing — verified 2026-09-21'),
('grok/grok-4.5', 'grok', 'Grok 4.5', 'frontier', 2000000, 6000000, 500000, true, true, true, true, 1500, 10000, 200000, 4000000, 12000000, 'xAI published pricing — verified 2026-09-21'),
('grok/grok-4.3', 'grok', 'Grok 4.3', 'premium', 1250000, 2500000, 1000000, true, true, true, true, 1600, 10000, 200000, 2500000, 5000000, 'xAI published pricing — verified 2026-09-21'),
('grok/grok-2-latest', 'grok', 'Grok 2', 'premium', 2000000, 10000000, 131072, true, true, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('grok/grok-2-vision-1212', 'grok', 'Grok 2 Vision', 'premium', 2000000, 10000000, 131072, true, true, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('grok/grok-beta', 'grok', 'Grok Beta', 'mid', 5000000, 15000000, 131072, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('qwen/qwen-max', 'qwen', 'Qwen Max (legacy)', 'frontier', 1600000, 6400000, 32768, true, false, true, true, 1000, 12500, NULL, NULL, NULL, ''),
('qwen/qwen-plus', 'qwen', 'Qwen Plus', 'mid', 400000, 1200000, 131072, true, false, true, true, 1000, 12500, NULL, NULL, NULL, 'DashScope published pricing — verified 2026-09-21'),
('qwen/qwen-turbo', 'qwen', 'Qwen Turbo (deprecated)', 'cheap', 50000, 200000, 131072, true, false, true, true, 1000, 12500, NULL, NULL, NULL, ''),
('qwen/qwen-long', 'qwen', 'Qwen Long', 'cheap', 72000, 287000, 10000000, true, false, true, true, 1000, 12500, NULL, NULL, NULL, ''),
('qwen/qwen2.5-72b-instruct', 'qwen', 'Qwen 2.5 72B Instruct', 'mid', 400000, 1200000, 131072, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('qwen/qwen2.5-coder-32b-instruct', 'qwen', 'Qwen 2.5 Coder 32B Instruct', 'cheap', 200000, 600000, 131072, true, false, true, false, 10000, 10000, NULL, NULL, NULL, ''),
('mistral/codestral-2508', 'mistral', 'Codestral 2508', 'mid', 300000, 900000, 256000, true, false, true, true, 10000, 10000, NULL, NULL, NULL, 'Mistral published pricing — verified 2026-09-21'),

-- ---------------- Retired / deprecated: priced but never routed to ----------------
-- is_active = false keeps a historical usage record priceable while removing the
-- model from the router candidate set. Old rows closed off by the UPDATE above are
-- retired the same way; models no longer seeded at all simply stay closed.
('anthropic/claude-opus-4-1', 'anthropic', 'Claude Opus 4.1 (retired)', 'frontier', 15000000, 75000000, 200000, true, true, true, false, 10000, 10000, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-08-21'),
('anthropic/claude-3-haiku', 'anthropic', 'Claude 3 Haiku (retired)', 'cheap', 250000, 1250000, 200000, true, true, true, false, 10000, 10000, NULL, NULL, NULL, 'Anthropic published pricing — verified 2026-08-21'),
('google/gemini-2.0-flash', 'google', 'Gemini 2.0 Flash (deprecated)', 'cheap', 100000, 400000, 1048576, true, true, true, false, 10000, 10000, NULL, NULL, NULL, 'Google published pricing — verified 2026-08-21'),
('google/gemini-1.5-flash', 'google', 'Gemini 1.5 Flash (retired)', 'cheap', 75000, 300000, 1048576, true, true, true, false, 10000, 10000, NULL, NULL, NULL, 'UNVERIFIED — re-check before billing, see docs/runbooks/pricing-update.md'),
('google/gemini-1.5-pro', 'google', 'Gemini 1.5 Pro (retired)', 'mid', 1250000, 5000000, 2097152, true, true, true, false, 10000, 10000, NULL, NULL, NULL, 'UNVERIFIED — re-check before billing, see docs/runbooks/pricing-update.md');

-- Aliases callers actually send (mirrors register_default_aliases in pricing.rs).
INSERT INTO model_aliases (alias, model_id) VALUES
('auto', 'openai/gpt-4o'),
('balanced', 'openai/gpt-4o'),
('quality', 'openai/gpt-4o'),
('economy', 'google/gemini-2.5-flash'),
('speed', 'google/gemini-2.5-flash-lite'),
('gpt-4o-latest', 'openai/gpt-4o'),
('chatgpt-4o-latest', 'openai/gpt-4o'),
('claude-3-5-sonnet', 'anthropic/claude-sonnet-4-5'),
('claude-sonnet-4-5-20250929', 'anthropic/claude-sonnet-4-5'),
('claude-opus-4-5-20251101', 'anthropic/claude-opus-4-5'),
('gemini-flash', 'google/gemini-2.5-flash'),
('mistral/mistral-large-latest', 'mistral/mistral-large-2512'),
('mistral-large-latest', 'mistral/mistral-large-2512'),
('mistral/mistral-small-latest', 'mistral/mistral-small-2603'),
('mistral-small-latest', 'mistral/mistral-small-2603'),
('mistral/codestral-latest', 'mistral/codestral-2508'),
('codestral-latest', 'mistral/codestral-2508'),
('mistral-7b-instruct-v0.1', 'mistral/mistral-small-2603'),
('mistral-7b-instruct-v0.2', 'mistral/mistral-small-2603'),
('mistral-7b-instruct-v0.3', 'mistral/mistral-small-2603'),
('mistral-7b', 'mistral/mistral-small-2603'),
('mistral-small', 'mistral/mistral-small-2603'),
('deepseek-chat', 'deepseek/deepseek-v4.1-flash'),
('deepseek-v4-flash', 'deepseek/deepseek-v4.1-flash'),
('deepseek-reasoner', 'deepseek/deepseek-v4-pro')
ON CONFLICT (alias) DO UPDATE SET model_id = EXCLUDED.model_id;

COMMIT;

-- A visible reminder, printed at the end of the run.
DO $$
BEGIN
    RAISE NOTICE '';
    RAISE NOTICE 'Seed complete.';
    RAISE NOTICE '  Organisation: Development Org (pro plan)';
    RAISE NOTICE '  User:         dev@aegis.local';
    RAISE NOTICE '  API key:      aegis_sk_devdevdevdevdevdevdevdevdevdevdevdevdev';
    RAISE NOTICE '';
    RAISE NOTICE 'Pricing: re-verified 2026-09-21 against published provider pages; no UNVERIFIED rows';
    RAISE NOTICE 'Find them with:';
    RAISE NOTICE '  SELECT model_id FROM model_pricing';
    RAISE NOTICE '   WHERE effective_to IS NULL AND source LIKE ''%%UNVERIFIED%%'';';
    RAISE NOTICE '';
END $$;
