-- Development seed data — LOCAL DEV/TEST DATABASES ONLY; it refuses to run anywhere else.
--
--   createdb aegis_dev     # once; point the gateway's DATABASE_URL at it and start it
--   psql "postgres://<user>@localhost:5432/aegis_dev" -v i_am_local_dev=yes -f scripts/seed.sql
--
-- Creates one organisation, one owner and one API key, for local development. The owner,
-- dev@aegis.local, is a PLATFORM ADMIN whose password is printed in this file, and the key's
-- plaintext is printed too. Both are on every remote, so on any database other people can
-- reach they let anyone in, the account as a platform admin (D-022, FA-021). Migration 0030
-- revokes the key and disables the account where they already exist, but it runs once, at
-- the first gateway start, and the deploy runbooks used to run this script after that, so
-- the guard has to live here too.
--
-- It refuses to run — with a non-zero exit, before it writes anything — unless BOTH hold,
-- exactly like scripts/dev-demo-accounts.sql (audit A-001):
--   1. you confirm on the command line that the target is local (`-v i_am_local_dev=yes`);
--   2. the target database is named like a local dev or test one: `aegis_dev`,
--      `aegis_local`, `aegis_e2e*` or `aegis_test*`.
--
-- Plain `aegis` is refused on purpose. It is the name the deploy runbooks give the
-- PRODUCTION database (docs/runbooks/deploy.md, office-server-deploy.md), so a name check
-- that admitted it would admit production; and locally it is the development database
-- that holds real data, which scripts never write to (docs/decisions.md D-004).
--
-- # No prices here
--
-- This script used to write the whole model_pricing table as of 2026-09-21. It began by
-- closing every current pricing row, so running it after the gateway's startup
-- migrations, as the deploy runbook said to, undid migration 0028: shut-down models came
-- back as active rows, the xAI long-context thresholds went back to 200000, and the
-- corrected display names and provenance were lost (pricing audit, 2026-10-25 review).
--
-- Prices now come from two places only, both checked by tests against the providers'
-- published sheets (docs/pricing/official-prices-2026-10-25.json):
--   * the migrations in apps/gateway/migrations, which run at every gateway start, and
--   * the code seed in apps/gateway/src/metering/pricing.rs, which the gateway unions with
--     the database in memory for any model the database has no row for.
-- To change a price, follow docs/runbooks/pricing-update.md.

-- Without this, a broken statement rolls back the transaction but psql keeps going and
-- still prints "Seed complete" from the final DO block below — a false success on
-- exactly the data a wrong invoice depends on. Found live: a missing `source` value
-- made the model_pricing INSERT fail, and the script still exited 0.
\set ON_ERROR_STOP on

-- ============================================================================
-- DEVELOPMENT ORGANISATION (local development databases only)
-- ============================================================================
--
-- The two refusals described in the header. Each raises a SQL error: under ON_ERROR_STOP
-- that stops psql with exit status 3 before anything is written, where `\quit` alone
-- would exit 0 and look like success to a calling script.
\if :{?i_am_local_dev}
SELECT CASE WHEN :'i_am_local_dev' = 'yes' THEN 1 ELSE 1 / 0 END AS confirmed_local_dev;

-- The flag says the operator believes the target is local; the name catches the case
-- where they are wrong (audit A-001 class).
DO $$
BEGIN
    IF NOT current_database() ~ '^aegis_(dev|local|e2e[a-z0-9_]*|test[a-z0-9_]*)$' THEN
        RAISE EXCEPTION 'scripts/seed.sql: refusing to seed %, which is not named like a local development or test database (aegis_dev, aegis_local, aegis_e2e*, aegis_test*)', current_database();
    END IF;
END $$;

BEGIN;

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
    -- Development only: the runbooks once had operators run this seed on servers, so it
    -- is now created only behind the local-dev guard above.
    '$argon2id$v=19$m=19456,t=2,p=1$tRLEzu4N8hVf8/YSu877Dg$qGCbZIrgAa69kb6toeKhLxBsHnAnvo8+dCRjo37mkEo',
    NOW(),
    true
)
-- Migration 0030 disables this account wherever it still has the published password — on a
-- local database seeded before 0030 ran too — by clearing the password, dropping the admin
-- flag and setting disabled_at. Re-running this seed used to do nothing here (DO NOTHING)
-- while still printing that the owner existed, so the developer could not log in and was
-- told they could (integration review, release 2). On a local database (the guard above)
-- the account is restored when, and only when, it is disabled or has no password: a local
-- password the developer set themselves is kept.
ON CONFLICT (id) DO UPDATE
SET password_hash = EXCLUDED.password_hash,
    is_admin = true,
    disabled_at = NULL
WHERE users.disabled_at IS NOT NULL OR users.password_hash IS NULL;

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
-- Migration 0030 revokes this key everywhere, since its plaintext is published; on a local
-- database it is un-revoked here, for the same reason as the owner above.
ON CONFLICT (id) DO UPDATE
SET revoked_at = NULL
WHERE api_keys.revoked_at IS NOT NULL;
COMMIT;
\echo 'Local development data: Development Org, its owner (platform admin) and the development API key — re-enabled if migration 0030 had disabled them.'
\else
\echo 'Refusing to run: scripts/seed.sql is for LOCAL development databases only (see its header). If this really is one, pass -v i_am_local_dev=yes.'
DO $$ BEGIN RAISE EXCEPTION 'scripts/seed.sql: target not confirmed as a local database (-v i_am_local_dev=yes)'; END $$;
\endif

-- A visible reminder, printed at the end of the run.
DO $$
BEGIN
    RAISE NOTICE '';
    RAISE NOTICE 'Seed complete.';
    RAISE NOTICE '';
    RAISE NOTICE 'Pricing: written by the migrations, not by this script. Unverified rows:';
    RAISE NOTICE '  SELECT model_id FROM model_pricing';
    RAISE NOTICE '   WHERE effective_to IS NULL AND is_active AND source LIKE ''%%UNVERIFIED%%'';';
    RAISE NOTICE '';
END $$;
