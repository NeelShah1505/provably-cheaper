# Roadmap — `claude-overhaul` mission

Every task in the mission, in execution order, with status. `docs/progress.md` is the
running log; this file is the checklist. Status: `todo` · `doing` · `done` · `blocked`.

## 1. Understand

| ID | Task | Status |
|----|------|--------|
| U1 | Explore repo, stack, schema, pillars; get build + tests running locally | done |
| U2 | Revise CLAUDE.md for the new resume protocol | todo |
| U3 | Project tooling: Playwright (E2E), project skills, `.mcp.json` | todo |

## 2. Audit

| ID | Task | Status |
|----|------|--------|
| A1 | `docs/audit.md` — full audit incl. deep pillar audit | todo |

## 3. Safety net

| ID | Task | Status |
|----|------|--------|
| S1 | Integration tests running against an isolated real DB (documented, scripted) | todo |
| S2 | Baseline eval harness for all three pillars; record OLD scores | todo |

## 4. Stabilize (all Critical + High)

| ID | Task | Status |
|----|------|--------|
| ST1 | Neutralise seeded demo accounts (A-001) | todo |
| ST2 | Signup can no longer self-grant paid plans; default plan `free` (A-002) | todo |
| ST3 | Fix the remaining failing DB-backed tests (A-003) | todo |
| ST4 | Remaining Critical/High findings from `audit.md` | todo |

## 5. Rebuild the three pillars

| ID | Task | Status |
|----|------|--------|
| P1 | Routing: registry, classifier, policy objectives, cascade/escalation, health, budgets, observability, shadow/A-B, feedback | todo |
| P2 | Caching: layered exact→semantic, full namespace keys, per-task thresholds, verification, invalidation, never-cache rules, poisoning protection, metrics | todo |
| P3 | Compression: structured state, layered summarisation, retrieval, importance scoring, budget-aware to routed model, safe fallback | todo |
| P4 | Joint tuning: router accounts for cache + compressed size; iterate to plateau | todo |
| P5 | `docs/ai-architecture.md` with old/new diagrams + before/after results; investor explainer | todo |

## 6. Dependability

| ID | Task | Status |
|----|------|--------|
| D1 | Validation, error handling, timeouts, structured logging review | todo |
| D2 | CI: lint, typecheck, test (with DB), build, evals | todo |
| D3 | `.env.example` complete; deploy + rollback docs | todo |

## 7. Product polish

| ID | Task | Status |
|----|------|--------|
| PP1 | Loading/empty/error/success/permission states on core flows | todo |
| PP2 | Design-token lint failures (12 undeclared tokens) | todo |
| PP3 | Browser E2E of every journey incl. edge cases | todo |

## 8. Enterprise readiness

| ID | Task | Status |
|----|------|--------|
| E1 | Org/role/tenant isolation re-verification incl. cache + memory | todo |
| E2 | Admin controls for routing policies and per-org budgets/objectives | todo |
| E3 | Billing hooks, SSO-ready design review | todo |

## 9. Launch and fundraising package

| ID | Task | Status |
|----|------|--------|
| L1 | README, architecture overview, security overview, demo script, QA checklist | todo |

## 10. Final verification

| ID | Task | Status |
|----|------|--------|
| F1 | Full test suite, build, lint, typecheck, eval harness, journey walkthrough | todo |
