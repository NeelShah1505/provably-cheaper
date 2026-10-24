# Founder Actions

Things only you can do: keys, accounts, deploys, and business choices. Each item says
exactly what to do and what it unblocks. Ordered by urgency.

| ID | Urgency | Action | Unblocks |
|----|---------|--------|----------|
| FA-002 | **URGENT, today** | Disable the 10 demo accounts on every deployed instance (see below) | Closes a live account-takeover hole |
| FA-001 | High | Provide provider API keys for live evals | Live quality evals (offline evals already run) |
| FA-003 | High | Confirm the self-hosted default plan | Correct plan gating on the office server |
| FA-004 | Medium | Decide whether `docs/` goes to the company GitLab | Pushing this branch |

---

## FA-002 — URGENT: demo accounts with a published password exist on every deployment

Migration `0019_seed_demo_rbac_users.sql` creates 10 email-verified users across four orgs
(including an **Enterprise owner**) with the password `password123456`, which is written in
the migration file itself. Migrations run on every deployment, so the office server at
`129.121.135.39` almost certainly has them right now.

The `claude-overhaul` branch adds a migration that disables these logins automatically, but
it only takes effect when you deploy. **Until then, on each deployed instance:**

```sql
-- Run as the database owner on each deployed instance. Not destructive: it keeps the rows,
-- only makes the password unusable and kills any live sessions.
UPDATE users SET password_hash = NULL
 WHERE email LIKE '%@aegis.local';
DELETE FROM sessions WHERE user_id IN (SELECT id FROM users WHERE email LIKE '%@aegis.local');
```

Then check the audit log for any `user.login` by those users that you did not perform.

## FA-001 — Provider API keys for live evaluation

The eval harness (`npm run eval` / `scripts/eval.sh`) runs offline today, against simulated
providers (decision D-006). To also measure *real* answer quality and real latency:

1. Put keys in your local, gitignored `.env` only (never commit, never paste into chat):
   `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GOOGLE_API_KEY` (minimum), optionally
   `DEEPSEEK_API_KEY`, `GROQ_API_KEY`, `MISTRAL_API_KEY`.
2. Set a hard monthly spend cap on each provider dashboard (about $20 is enough).
3. Run `scripts/eval.sh --live`.

## FA-003 — Confirm the self-hosted default plan

Today every new signup gets `enterprise` by default, and the signup form lets anyone pick
any plan for free (`audit.md` A-002). On this branch, cloud signups now always start on
`free`; a paid plan comes only from billing (Stripe) or a platform admin. A self-hosted
deployment that should give everyone every feature sets `AEGIS_DEFAULT_PLAN=enterprise`
explicitly in its env file. **Confirm this matches how the office server should behave.**

## FA-004 — Should `docs/` and `*.md` go to the company remote?

Commit `0909d6f` gitignored them; this branch tracks them again (decision D-002). If the
company GitLab must not receive docs, re-add the ignore rule on the branch you push.
