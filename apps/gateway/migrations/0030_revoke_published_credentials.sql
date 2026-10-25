-- Migration 0030: revoke every Aegis API key whose plaintext was ever committed to this
-- repository, and disable the platform admin that scripts/seed.sql created with a published
-- password (security fix, release-2 review of track G, 2026-10-25; decision D-022, founder
-- action FA-021).
--
-- Numbered 0030, as D-022 and FA-021 announce, so it can never share a version with the
-- price corrections reserved for 0028/0029. sqlx applies any version missing from
-- _sqlx_migrations whatever its position, so 0028 or 0029 shipping after this one is safe.
--
-- Deleting scripts/test_live_pii.py and scripts/generate_rich_traffic.py removes nothing from
-- git history: both files, and scripts/seed.sql, are on origin/main and github/main, and
-- GitHub keeps deleted content reachable through pull-request refs and forks, so every key
-- whose plaintext appears there is readable by anyone who can read either remote. A key that
-- has been published is compromised whatever it was used for; revoking it is the fix, not
-- deleting the file. The values below are the SHA-256 key hashes the gateway stores
-- (crypto::hash_token) of every `aegis_sk_` token found in the full local history
-- (`git log --all -p`, every fetched remote ref) on 2026-10-25, computed locally, never the
-- keys. A hash that matches no row (a test fixture, a key that never existed on this
-- database) changes nothing.
--
-- Not destructive, like 0024: no row is deleted; a revoked key keeps its usage and audit
-- history; an operator who really needs one back can clear revoked_at. Re-running changes
-- nothing (the revoked_at IS NULL guard also keeps the time an owner revoked a key
-- themselves). The deploy restarts the gateway, which empties the in-process key cache, but
-- the Redis tier keeps an authenticated key for up to KEY_CACHE_TTL (60 s), so a revoked key
-- can still pass authentication for at most a minute after this runs.

UPDATE api_keys
SET revoked_at = NOW()
WHERE revoked_at IS NULL
  AND key_hash IN (
    SELECT key_hash FROM (VALUES
    ('0904cf31a436885d1e632ba23467064fa31476059a223645b30f1588a0528f9e'),
    ('09e3a23d0ed1e251257320822af255abed7ae2947551d0234cc7afd3972e98f6'),
    ('13f79700724605d57d66989e72218da5f09ad977960b198533e3851988b83919'),
    ('1beb38f0678db2ca7bfb343aad6c8c85cb826dbcc97d19f7ac4e2818609fcdae'),
    ('456af261d318fdd64ae845d0a1d01d1b5466860e028f8f876f85203baaff3730'),
    ('4b973ebbc04666cacf3bdc3829170b96863fc1b1fa6b8cc8a808a3b7494b84e0'),
    ('685f4df797a00be6549a8c6f831c191c15ddadc8286f55f09cd95f44e9714e34'),
    ('92f1e7a7019c4690816d92f224b39ec37c576f5f2989d6e313f0b214307bbefa'),
    ('dffb43c2d35bae8d883577f77999c96def2338b04ec4e37d5c67734ec097c2b0')
    ) AS published(key_hash)
  );

-- scripts/seed.sql created dev@aegis.local as a PLATFORM ADMIN (is_admin = true: every
-- organisation's data) with a password printed in that file, and the deploy runbooks told
-- operators to run it. The fixed seed id plus the published argon2 hash identify that
-- account exactly; the email is deliberately not matched, so an operator who renamed the
-- account but kept the published password is still covered. An operator who set a real
-- password keeps the account. Its live sessions are expired (not deleted, so the audit trail
-- of who used them remains), its password cleared, the account disabled and its
-- platform-admin flag dropped.
WITH dev_admin AS (
    SELECT id FROM users
    WHERE id = '00000000-0000-0000-0000-000000000001'
      AND password_hash = '$argon2id$v=19$m=19456,t=2,p=1$tRLEzu4N8hVf8/YSu877Dg$qGCbZIrgAa69kb6toeKhLxBsHnAnvo8+dCRjo37mkEo'
),
expired_sessions AS (
    UPDATE sessions SET expires_at = NOW()
    WHERE user_id IN (SELECT id FROM dev_admin) AND expires_at > NOW()
    RETURNING 1
)
UPDATE users
SET password_hash = NULL,
    is_admin = false,
    disabled_at = COALESCE(disabled_at, NOW())
WHERE id IN (SELECT id FROM dev_admin);
