# ADR 0013 — Membership-scoped budgets: a member's allocation inside a project

Status: Accepted
Date: 2026-09-10
Deviates from: **Yes** — `MASTER_BUILD.md` Part 7's budgets table rule is "one scope per
row"; this admits exactly one additional scope set, `{team, user}`.

## Context

The product's centre of gravity moved to **Organisation → Project → Member**: projects are
the primary container, and the thing an operator wants to say is *"Alice may spend 100k
tokens in Checkout this month"* — a cap that is neither Alice's (she also works in Infra)
nor Checkout's (her colleagues spend there too). The schema could not represent it:
`budgets_have_one_scope` allowed at most one of team/key/user/region per row, so a
membership cap had nowhere to live.

Two dead ends were considered and rejected: a `token_quota` column on `team_memberships`
(a second enforcement path, a second alert path, a second budget page) and repurposing
user-scoped budgets (capping Alice *everywhere* because she was capped *somewhere* —
exactly the misattribution the hierarchy exists to avoid).

Planning also surfaced two live bugs, fixed alongside: the dashboard read response
envelopes (`{team}`, `{members}`) the gateway never sent, and the create-project form
wrote `teams.monthly_budget_mc` — a column no enforcement path has ever read.

## Decision

**A membership allocation is a `budgets` row scoped to `(team_id, user_id)` together.**
One row per (project, person), enforced by the existing reserve-then-true-up machinery
with everything that already works — `limit_mc` + `limit_tokens`, `hard_limit`, budget
alerts, cache invalidation — kept.

- Migration 0015 relaxes the CHECK to admit exactly `{}` , `{team}`, `{key}`, `{user}`,
  `{region}`, `{team, user}` and no other set, and adds a partial unique index on
  `(team_id, user_id)` as the upsert target. It also backfills the dead
  `teams.monthly_budget_mc` figures into enforced rows.
- Enforcement order is innermost-first: key → **membership** → team → user → region →
  org, with its own Redis counters (`aegis:membership:{team}:{user}:…`). A breach names
  the membership scope ahead of the team scope, so a 402 tells the caller whose cap
  fired.
- `BudgetLimits::from_rows`'s match arms are load-bearing: the membership arm
  `(Some(t), None, Some(u), None)` must be matched as a pair, and the team arm must
  require `user_id IS NULL` (the old `(Some(t), _, _, _)` arm would have swallowed a
  membership row into the team limit). Three tests pin this.
- `PUT/DELETE /api/org/teams/{id}/members/{user_id}/allocation` set and clear it.
  `limit_mc` is NOT NULL, so a token-only allocation stores `UNCAPPED_MC` (`i64::MAX`);
  the frontend detects "no money cap" as any value above JS `MAX_SAFE_INTEGER`.
- The roster (`GET .../members`) returns each member's allocation and month-to-date
  attributed usage in one query; the request log gained `user_id`/`user_name` and a
  member filter.

## Consequences

- **Backfill enforcement risk**: organisations with vanity `monthly_budget_mc` numbers
  get 402s at deploy, held to figures they never saw enforced. Deliberate — the product
  stage makes enforcement the honest default. Deploy notes must say so.
- **Roster `used_*` is attribution, not the enforcement counter**: meters read
  `usage_records` sums, while denial reads Redis counters — a crash between reserve and
  settle shows up in one and not the other. Same lag every other figure on the dashboard
  already has.
- **Reconciliation repairs org counters only** (pre-existing for team/user scopes): an
  orphaned reservation holds that member's allocation budget until the month rolls over.
  A reconciliation worker that walks every scope is the natural follow-up.
- Membership allocations are monthly-period only; a daily member cap is expressible in
  the table but not surfaced anywhere yet.
- UNCAPPED_MC is a magic number that will outlive this ADR's readers. It is documented
  at the constant and in the API types on both sides; a nullable money column would have
  been cleaner but would have meant a migration on a NOT NULL column mid-enforcement.
- Project leads see the Budgets page read-only per the existing `canWrite` convention —
  allocation *writes* go through the roster endpoints, which do enforce lead-standing
  per project.
