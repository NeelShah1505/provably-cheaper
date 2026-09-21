-- Migration 0020: Add organizational default key rate limit and budget to organizations

ALTER TABLE organizations
    ADD COLUMN IF NOT EXISTS default_rate_limit_per_minute INTEGER NOT NULL DEFAULT 60 CHECK (default_rate_limit_per_minute > 0),
    ADD COLUMN IF NOT EXISTS default_key_budget_mc BIGINT CHECK (default_key_budget_mc IS NULL OR default_key_budget_mc >= 0);

COMMENT ON COLUMN organizations.default_rate_limit_per_minute IS
    'The baseline per-minute request rate limit applied to new API keys minted in this organization when unspecified.';
COMMENT ON COLUMN organizations.default_key_budget_mc IS
    'The baseline monthly spend budget (in micro-cents) applied to new API keys in this organization when unspecified.';
