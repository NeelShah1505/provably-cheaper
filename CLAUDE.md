# CLAUDE.md — Aegis

Aegis is a B2B LLM gateway: one OpenAI- and Anthropic-compatible endpoint in front of 16
providers. It routes each request to the cheapest model that keeps the quality the task
needs, serves safe cache hits, and compresses long contexts. It also provides
org/team/budget governance, SSO/SCIM/audit and a dashboard. Customers pay a plan fee plus a
share of measured savings (`MASTER_BUILD.md` Part 0).

## Resume protocol: read this first

When the founder types **"continue"**:

1. Read this file, `docs/progress.md` and `docs/roadmap.md`.
2. Resume from **Next** in `docs/progress.md`.
3. Never restart from scratch and never redo a roadmap item marked `done`.

After **every** completed task:

1. Update `docs/progress.md` (current state and a log entry) and the task's row in
   `docs/roadmap.md`. If an audit finding changes status, update `docs/audit.md` too.
2. Commit on the current branch (`claude-overhaul`) with a conventional message ending in
   `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

Do not wait for approval between steps. Make the best decision, record it in
`docs/decisions.md` (mark business calls **ASSUMPTION**), and keep going.

## Hard stops: never do these, log them in `docs/founder-actions.md`

- Use, print, log, commit or move real secrets, API keys or production credentials.
  Never print values from any `.env` file; names are fine.
- Touch production infrastructure, deploy, push to any remote (never to `main`), change
  DNS/domains/billing, or create paid accounts.
- Run destructive operations on any real database. The local dev database `aegis` holds
  real local data, so tests and scripts never write to it. Use the isolated `aegis_test*`
  databases (decision D-004).
- Install tools or packages from unknown, unmaintained or unverified publishers.

If a task needs one of these, build everything up to that point and write exactly what
the founder must do in `docs/founder-actions.md`. Then move to the next task.

## Where things are

| Path | What |
|------|------|
| `apps/gateway/src/routes/` | HTTP handlers: `openai_compat.rs` and `anthropic_compat.rs` (inference), `management.rs` (dashboard API), `enterprise.rs`, `admin.rs` |
| `apps/gateway/src/engine/` | Router, classifier, fallback/health, compressor, policy, bandit, PII |
| `apps/gateway/src/cache/` | Exact tiers (L1, Redis, Postgres durable) and the semantic tier (Qdrant + embedders) |
| `apps/gateway/src/providers/` | One adapter per provider, plus the credential pool |
| `apps/gateway/src/metering/`, `middleware/` | Pricing, usage, savings; auth, budget reservations, rate limits, SSRF guard |
| `apps/gateway/src/db/repo.rs`, `migrations/` | All SQL lives in `repo.rs`; migrations run at startup |
| `apps/gateway/tests/` | Integration suites (DB-backed ones skip without a test DB); `security_regressions.rs` pins every audit fix |
| `apps/web/` | Next.js 15 / React 19 / Tailwind dashboard. Tokens are in `app/globals.css`, rules in `docs/design.md`, and only declared tokens may be used (lint checks it) |
| `apps/eval/` | Offline eval harness (`aegis-eval`) that drives the real engine against simulated providers |
| `infra/` | `docker-compose.yml` (local infra only) and `docker-compose.self-hosted.yml` (the whole product) |
| `scripts/` | `test-integration.sh`, `eval.sh`, `dev-demo-accounts.sql`; the rest are legacy helpers |

## Docs

Maintained on this branch:

- `docs/progress.md`: current state and running log (the resume point).
- `docs/roadmap.md`: every mission task with its status.
- `docs/audit.md`: findings A-001 onward, with evidence and status.
- `docs/decisions.md`: decisions and ASSUMPTIONs (D-001 onward).
- `docs/founder-actions.md`: things only the founder can do (FA-001 onward).
- `docs/ai-architecture.md`: routing, caching and compression, old vs new, with results.
- `docs/architecture.md`, `docs/product.md`: system and product overviews.
- `docs/evals/`: methodology (`README.md`), `HISTORY.md`, datasets, the world model, results.
- `docs/runbooks/`: deploy, restore, master-key rotation and other operations.

Historical, for context only and not maintained here:

- `MASTER_BUILD.md`: the original blueprint and the source of business context (D-003).
- `docs/adr/`: ADR-0001 to ADR-0013, which stand unless `docs/decisions.md` supersedes one.

**Removed from the working tree, still in git history.** `MEMORY.md` (the 300 KB pre-handoff
log), `AI_CONTEXT.md`, `docs/PHASES.md`, `docs/HANDOFF.md`, `.aegis/state.json` and
`docs/superpowers/` were deleted on 2026-11-02: all six were superseded, self-declared
stale, or working notes from earlier agent sessions rather than project artifacts, and
`MEMORY.md` was additionally known to contradict the code (A-048, retired by D-005).
Several older ADRs, runbooks and source comments still cite `MEMORY.md` for historical
rationale. Those citations are not broken links to fix — read them with
`git show <rev>:MEMORY.md`, or `git log --all -- MEMORY.md` to find a revision. Nothing
maintained depends on any of the six.

## Engineering rules

1. **Money is integers.** Use micro-cents (`i64`, where 1 USD = 1,000,000). A float never
   touches a stored monetary value.
2. **Tenant isolation is the company-ending boundary.**
   - Every DB query is scoped by `org_id`.
   - So is every cache key, embedding credential, vector collection, memory and log line.
   - Any cross-tenant or cross-user leak is a Critical finding.
3. **No secrets in logs.** The redaction layer in `telemetry.rs` is tested; keep it that way.
4. **Fail safe, never silent.**
   - Never silently downgrade quality on a critical task.
   - When unsure: keep the requested model, keep more context, and skip the cache.
5. **Every fix ships with a regression test** that fails without it. DB-backed regressions
   for audit findings go in `apps/gateway/tests/security_regressions.rs`, named after the
   finding (`a007_...`).
6. **Pillar changes are measured.** Any change to routing, caching or compression runs
   `scripts/eval.sh` before and after, and the result goes in `docs/evals/HISTORY.md`.
   Claim nothing without evidence.
7. **Plans come from billing, never from the environment name.** Self-hosted installs
   unlock features with explicit config (`AEGIS_DEFAULT_PLAN`, `AEGIS_PLAN_FLOOR`).
8. **Use current official docs** for third-party APIs, not memory.
9. **Match the surrounding code.** Comments explain *why* (citing the finding or ADR),
   handlers stay thin, and SQL goes in `repo.rs`.

## Commands

```bash
docker compose -f infra/docker-compose.yml up -d     # postgres, redis, qdrant (local)
cd apps/gateway && cargo run                         # gateway on :8080 (.env needs AEGIS_ENV=dev)
cd apps/web && npm run dev                           # dashboard on :3000

# Before declaring anything done
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                               # DB-backed tests SKIP here...
bash scripts/test-integration.sh                     # ...so run them on aegis_test (never `aegis`)
(cd apps/web && npm run lint && npm run typecheck && npm run build)
bash scripts/eval.sh all                             # routing, cache and compression evals
```

`scripts/test-integration.sh` accepts `TEST_DB=aegis_test_x` and
`AEGIS_TEST_REDIS_URL=redis://localhost:6379/N`, so parallel runs never share state.

## Parallel work

Parallel fixes run in git worktrees under `.claude/worktrees/` (gitignored), each with
its own test database and Redis DB. They are merged into `claude-overhaul` one at a
time, and the full real-DB suite runs after every merge. Then the worktree is removed.

## Tooling policy

- Skills, MCP servers and plugins are installed **project-scoped only** (`.claude/skills/`,
  `.mcp.json`), from official or highly trusted sources, and each install is logged in
  `docs/decisions.md`.
- No tool is ever given production credentials.

## Commits

Use conventional commits that reference the audit finding or roadmap task, for example
`fix(security): trust forwarded IPs only from configured proxies [A-007]` or
`feat(routing): task-aware cascade [P1]`. Every message ends with
`Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
