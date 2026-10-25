-- What each provider's /models listed for an organisation's own key, and when.
--
-- Model discovery (the credential test, POST /api/providers/:id/test) used to turn every id
-- a provider listed into an active, billable model_pricing row at a guessed price; that is
-- how TTS, image, music and legacy completion models, and Gemini 2.5 (listed by Google but
-- 404 for new projects, LQ-004), came to be offered and routed. Discovery now records
-- availability here and never a price: a listed id the catalogue has no official price for
-- gets at most an inactive "discovered, unpriced" model_pricing row that routing and
-- billing ignore (engine::reachability::DISCOVERED_UNPRICED).
--
-- engine::reachability reads this to decide reachability: when an organisation has a row
-- for a provider, a model of that provider is reachable for it only if its native id (or a
-- dated snapshot of it) is in model_ids. No row means no restriction, so organisations that
-- never ran a credential test, and pooled keys, behave exactly as before.
--
-- Org-scoped (CLAUDE.md rule 2): the primary key leads with org_id and every query in
-- db/repo.rs filters by it. Adding or deleting a credential for a provider deletes that
-- provider's row (repo::create_credential, repo::delete_credential): a listing speaks only
-- for the key it came from.
--
-- A new, empty table: nothing existing is read, changed or locked.

CREATE TABLE IF NOT EXISTS provider_model_discovery (
    org_id        UUID         NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    provider      VARCHAR(50)  NOT NULL,
    model_ids     TEXT[]       NOT NULL,
    discovered_at TIMESTAMPTZ  NOT NULL DEFAULT NOW(),
    PRIMARY KEY (org_id, provider)
);
