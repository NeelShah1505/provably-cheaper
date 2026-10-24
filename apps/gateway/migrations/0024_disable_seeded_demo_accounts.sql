-- Migration 0024: disable the demo accounts seeded by 0019 (security fix, audit A-001).
--
-- 0019 created ten email-verified users — including the owner of an Enterprise org — that
-- all share one password, written in plain text in that migration's header comment.
-- Migrations run on every deployment, so every instance carried a working login that
-- anyone who has seen this repository could use.
--
-- 0019 itself cannot be edited: sqlx records each applied migration's checksum, and a
-- changed checksum makes startup fail on every database where it already ran.
--
-- Deliberately NOT destructive:
--   * no rows are deleted (orgs, memberships, keys, usage and audit history stay intact);
--   * only accounts whose password hash is still the published one are touched, so a
--     deployment that already changed a demo password on purpose keeps it;
--   * live sessions are expired, not deleted, so the audit trail of who used them remains.
--
-- To get demo accounts on a LOCAL development database, run
-- `scripts/dev-demo-accounts.sql` (it refuses to run unless explicitly told it is local).

WITH demo AS (
    SELECT id FROM users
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
    )
    AND password_hash = '$argon2id$v=19$m=19456,t=2,p=1$wOr5Z7+FZKkctsBbQl8zpw$6hBSkrjmCvvWu3RSJ8zZz4YhWi8c2RyNj0B+eBZLr8A'
),
expired_sessions AS (
    UPDATE sessions SET expires_at = NOW()
    WHERE user_id IN (SELECT id FROM demo) AND expires_at > NOW()
    RETURNING 1
)
UPDATE users
SET password_hash = NULL,
    disabled_at = COALESCE(disabled_at, NOW())
WHERE id IN (SELECT id FROM demo);
