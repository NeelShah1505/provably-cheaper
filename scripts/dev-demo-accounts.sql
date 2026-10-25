-- Re-enable the ten demo accounts from migration 0019 on a LOCAL development database.
--
-- LOCAL DEV/TEST DATABASES ONLY. NEVER run this against a deployed instance: every
-- account shares one well-known password (see migration 0019's header), and one of them
-- owns an Enterprise org — the hole audit A-001 closed with migration 0024.
--
-- It refuses to run — with a non-zero exit, before it writes anything — unless BOTH hold:
--   1. you confirm on the command line that the target is local (`-v i_am_local_dev=yes`);
--   2. the target database is named like a local dev or test one: `aegis_dev`,
--      `aegis_local`, `aegis_e2e*` or `aegis_test*`.
--
--   createdb aegis_dev     # once; point the gateway's DATABASE_URL at it and start it
--   psql "postgres://aegis:aegis_dev_password@localhost:5432/aegis_dev" \
--     -v i_am_local_dev=yes -f scripts/dev-demo-accounts.sql
--
-- Plain `aegis` is refused on purpose. It is the name the deploy runbooks give the
-- PRODUCTION database (docs/runbooks/deploy.md, office-server-deploy.md), so a name check
-- that admitted it would admit production; and locally it is the development database
-- that holds real data, which scripts never write to (docs/decisions.md D-004).
--
-- Migration 0024 disabled these accounts everywhere; this undoes that for one database.

\set ON_ERROR_STOP on

-- Each refusal raises a SQL error before `\quit`: `\quit` alone exits 0 and looks like
-- success to a calling script, while an error under ON_ERROR_STOP exits with status 3.
\if :{?i_am_local_dev}
\else
  \echo 'Refusing to run: pass -v i_am_local_dev=yes to confirm this is a local development database.'
  DO $$ BEGIN RAISE EXCEPTION 'scripts/dev-demo-accounts.sql: target not confirmed as a local database'; END $$;
  \quit
\endif

SELECT :'i_am_local_dev' = 'yes' AS local_confirmed \gset
\if :local_confirmed
\else
  \echo 'Refusing to run: -v i_am_local_dev must be exactly "yes".'
  DO $$ BEGIN RAISE EXCEPTION 'scripts/dev-demo-accounts.sql: target not confirmed as a local database'; END $$;
  \quit
\endif

-- The flag says the operator believes the target is local; the name catches the case
-- where they are wrong (audit A-001 class).
SELECT current_database() ~ '^aegis_(dev|local|e2e[a-z0-9_]*|test[a-z0-9_]*)$' AS target_is_local \gset
\if :target_is_local
\else
  \echo 'Refusing to run: the target database is not named like a local dev or test database (aegis_dev, aegis_local, aegis_e2e*, aegis_test*).'
  DO $$ BEGIN RAISE EXCEPTION 'scripts/dev-demo-accounts.sql: refusing to touch a non-local database'; END $$;
  \quit
\endif

UPDATE users
SET password_hash = '$argon2id$v=19$m=19456,t=2,p=1$wOr5Z7+FZKkctsBbQl8zpw$6hBSkrjmCvvWu3RSJ8zZz4YhWi8c2RyNj0B+eBZLr8A',
    disabled_at = NULL
WHERE id IN (
    '10000000-0000-0000-0000-000000000001',
    '20000000-0000-0000-0000-000000000001',
    '30000000-0000-0000-0000-000000000001',
    '30000000-0000-0000-0000-000000000002',
    '30000000-0000-0000-0000-000000000003',
    '30000000-0000-0000-0000-000000000004',
    '40000000-0000-0000-0000-000000000001',
    '40000000-0000-0000-0000-000000000002',
    '40000000-0000-0000-0000-000000000003',
    '40000000-0000-0000-0000-000000000004'
);
