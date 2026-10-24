-- Re-enable the ten demo accounts from migration 0019 on a LOCAL development database.
--
-- NEVER run this against a deployed instance: every account shares one well-known
-- password (see migration 0019's header), and one of them owns an Enterprise org.
--
-- It refuses to run unless you explicitly confirm the target is local:
--
--   psql "$DATABASE_URL" -v i_am_local_dev=yes -f scripts/dev-demo-accounts.sql
--
-- Migration 0024 disabled these accounts everywhere; this undoes that for one database.

\set ON_ERROR_STOP on
\if :{?i_am_local_dev}
\else
  \echo 'Refusing to run: pass -v i_am_local_dev=yes to confirm this is a local development database.'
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
