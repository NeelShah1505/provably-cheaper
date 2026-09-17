-- Migration 0018: key encryption and member key requests
--
-- 1. Adds encrypted_key column to api_keys so assigned members and admins can safely reveal and copy their assigned key.
-- 2. Creates key_requests table to support key request and approval workflow.

ALTER TABLE api_keys ADD COLUMN IF NOT EXISTS encrypted_key BYTEA;

CREATE TABLE IF NOT EXISTS key_requests (
    id                   UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    org_id               UUID NOT NULL REFERENCES organizations (id) ON DELETE CASCADE,
    user_id              UUID NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    team_id              UUID REFERENCES teams (id) ON DELETE SET NULL,
    name                 VARCHAR(255) NOT NULL,
    reason               TEXT,
    monthly_budget_mc    BIGINT CHECK (monthly_budget_mc IS NULL OR monthly_budget_mc >= 0),
    status               VARCHAR(50) NOT NULL DEFAULT 'pending'
                         CHECK (status IN ('pending', 'approved', 'rejected')),
    api_key_id           UUID REFERENCES api_keys (id) ON DELETE SET NULL,
    reviewed_by          UUID REFERENCES users (id) ON DELETE SET NULL,
    reviewed_at          TIMESTAMPTZ,
    rejection_reason     TEXT,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_key_requests_org ON key_requests (org_id);
CREATE INDEX IF NOT EXISTS idx_key_requests_user ON key_requests (user_id);
CREATE INDEX IF NOT EXISTS idx_key_requests_status ON key_requests (org_id, status);
