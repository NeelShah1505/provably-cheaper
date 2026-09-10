-- Migration 0015: membership allocations — a member's token/money share of one project.
--
-- A membership allocation is a `budgets` row with BOTH team_id and user_id set:
-- "how many tokens may this person spend inside this project." It reuses the budget
-- enforcement machinery (reserve-then-true-up, hard_limit, threshold alerts) rather
-- than adding allocation columns to team_memberships. See ADR-013.

-- 1. Relax one-scope-per-row to permit exactly (team_id, user_id) co-non-null.
--    Allowed scope sets: {}, {team}, {key}, {user}, {region}, {team, user}. Nothing
--    else. Postgres has no ALTER CONSTRAINT, so this is the same DROP+ADD swap
--    migration 0011 used. The new constraint is a strict superset of the old one —
--    no existing row can violate it — so the ADD validates without drama.
ALTER TABLE budgets DROP CONSTRAINT IF EXISTS budgets_have_one_scope;
ALTER TABLE budgets
    ADD CONSTRAINT budgets_have_one_scope
    CHECK (
        ((CASE WHEN team_id    IS NOT NULL THEN 1 ELSE 0 END) +
         (CASE WHEN api_key_id IS NOT NULL THEN 1 ELSE 0 END) +
         (CASE WHEN region     IS NOT NULL THEN 1 ELSE 0 END)) <= 1
        AND (user_id IS NULL OR (api_key_id IS NULL AND region IS NULL))
    );

COMMENT ON COLUMN budgets.user_id IS
    'The person this budget caps. With team_id NULL: org-wide per person. With team_id '
    'set (since 0015): a membership allocation — this person''s share of that project.';

-- 2. One allocation row per (project, person). The allocation endpoint upserts
--    against this partial unique index.
CREATE UNIQUE INDEX IF NOT EXISTS idx_budgets_team_user
    ON budgets (team_id, user_id)
    WHERE team_id IS NOT NULL AND user_id IS NOT NULL;

-- 3. Backfill: teams.monthly_budget_mc was a dead column in the live path — written
--    by the dashboard's create-project form, never read by enforcement (which reads
--    the budgets table only). Give every team that set one an enforced team-scoped
--    budget row so the number finally caps something.
--
--    DEPLOY NOTE: orgs that set a figure they never saw enforced start being held to
--    it the moment this migration lands — requests past it will 402. That is the
--    correct default (the number was entered as a cap), but it belongs in the deploy
--    notes, not discovered by a customer's pager.
INSERT INTO budgets (org_id, team_id, period, limit_mc, hard_limit)
SELECT t.org_id, t.id, 'monthly', t.monthly_budget_mc, true
FROM teams t
WHERE t.monthly_budget_mc IS NOT NULL
  AND NOT EXISTS (
      SELECT 1 FROM budgets b
      WHERE b.org_id = t.org_id AND b.team_id = t.id AND b.period = 'monthly'
        AND b.api_key_id IS NULL AND b.user_id IS NULL AND b.region IS NULL
  );

-- Deliberately NO new index on usage_records. The roster's consumption aggregate is
-- one query GROUP BY user_id filtered on (org_id, team_id, created_at >= month
-- start), which idx_usage_team_time (team_id, created_at DESC) serves. Revisit a
-- partial (team_id, user_id) index only if a large project's monthly row count makes
-- roster rendering measurably slow — see ADR-013.
