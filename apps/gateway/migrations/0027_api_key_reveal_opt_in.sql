-- Migration 0027: revealing an API key becomes an opt-in, per-organisation setting
-- (security fix, audit A-008).
--
-- 0018 started keeping a reversible copy of every new API key, encrypted under the GLOBAL
-- master key, and let owners, admins and the assignee decrypt it at any time. That broke
-- the "SHA-256 stored, shown once" rule (MASTER_BUILD Part 9 #1), let an admin act as any
-- member, and turned a database dump plus the master key into every API key in plain text.
--
-- From here on:
--   * `organizations.allow_key_reveal` decides whether new keys keep a copy at all. It
--     defaults to false, for existing organisations too: nothing becomes revealable
--     without an owner or admin choosing it.
--   * New copies are encrypted under the organisation's HKDF-derived key, and
--     `api_keys.encrypted_key_version` records which scheme a copy uses, so both can be
--     read:
--         1 = legacy: AES-256-GCM under the global master key (every copy 0018 wrote)
--         2 = AES-256-GCM under crypto::derive_tenant_key(master key, org_id)
--     NULL means there is no copy.
--
-- Deliberately NOT destructive: legacy copies are kept, labelled 1. They stay
-- unrevealable while the setting is off (the default), become revealable if an owner
-- turns it on, and are deleted when an owner turns it off. Deleting them here instead
-- would silently take away a recovery path some customer may be relying on today.

ALTER TABLE organizations
    ADD COLUMN IF NOT EXISTS allow_key_reveal BOOLEAN NOT NULL DEFAULT false;

ALTER TABLE api_keys
    ADD COLUMN IF NOT EXISTS encrypted_key_version SMALLINT
        CONSTRAINT api_keys_encrypted_key_version_known
        CHECK (encrypted_key_version IN (1, 2));

-- Every copy written so far is a legacy one.
UPDATE api_keys
SET encrypted_key_version = 1
WHERE encrypted_key IS NOT NULL AND encrypted_key_version IS NULL;

-- A gateway still running the pre-0027 code during a rolling deploy inserts a legacy copy
-- without naming this column; the default labels it correctly. New code always names it.
ALTER TABLE api_keys ALTER COLUMN encrypted_key_version SET DEFAULT 1;
