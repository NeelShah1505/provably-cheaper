-- Re-enable the ten demo accounts from migration 0019 on a LOCAL development database.
--
-- NEVER run this against a deployed instance: every account shares one well-known
-- password (see migration 0019's header), and one of them owns an Enterprise org.
--
-- It refuses to run — with a non-zero exit — unless BOTH hold:
--   1. the target database is named like a local one (`aegis`, `aegis_dev`, `aegis_local`,
--      `aegis_e2e` or `aegis_test*`);
--   2. you explicitly confirm on the command line that the target is local:
--
--   psql "$DATABASE_URL" -v i_am_local_dev=yes -f scripts/dev-demo-accounts.sql
--
-- Migration 0024 disabled these accounts everywhere; this undoes that for one database.

\set ON_ERROR_STOP on
\if :{?i_am_local_dev}
\else
  \echo 'Refusing to run: pass -v i_am_local_dev=yes to confirm this is a local development database.'
  DO $$ BEGIN RAISE EXCEPTION 'scripts/dev-demo-accounts.sql: target not confirmed as a local database'; END $$;
  \quit
\endif

-- The same name check scripts/seed.sql makes (audit A-001 class): the flag says the
-- operator believes the target is local; the name catches the case where they are wrong.
SELECT current_database() ~ '^aegis(_dev|_local|_e2e|_test[a-z0-9_]*)?$' AS target_is_local \gset
\if :target_is_local
\else
  \echo 'Refusing to run: the target database is not named like a local development or test database.'
  DO $$ BEGIN RAISE EXCEPTION 'scripts/dev-demo-accounts.sql: refusing to touch a non-local database'; END $$;
  \quit
\endif

SELECT CASE WHEN :'i_am_local_dev' = 'yes' THEN 1 ELSE 1 / 0 END AS confirmed;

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
