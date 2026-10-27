# Roadmap — `claude-overhaul` mission

Every task in the mission, in execution order, with status. `docs/progress.md` is the
running log; this file is the checklist. Status: `todo` · `doing` · `done` · `blocked`.

## 1. Understand

| ID | Task | Status |
|----|------|--------|
| U1 | Explore repo, stack, schema, pillars; get build + tests running locally | done |
| U2 | Revise CLAUDE.md for the new resume protocol | done |
| U3 | Project tooling: Playwright (E2E), project skills, `.mcp.json` | done (D-018) |

## 2. Audit

| ID | Task | Status |
|----|------|--------|
| A1 | `docs/audit.md` — full audit incl. deep pillar audit (48 findings: 5 Critical, 20 High) | done |

## 3. Safety net

| ID | Task | Status |
|----|------|--------|
| S1 | `scripts/test-integration.sh`: integration tests against an isolated real DB by default | done |
| S2a | Eval crate `apps/eval` + routing dataset (198 items) + world model | done |
| S2b | Routing baseline (legacy router) recorded | done |
| S2c | Cache eval dataset + baseline (legacy fingerprint + semantic) recorded | done |
| S2d | Compression eval dataset + baseline (legacy compressor) recorded | done |

## 4. Stabilize (all Critical + High)

| ID | Task | Status |
|----|------|--------|
| ST1 | Neutralise seeded demo accounts (A-001) | done (`3901eb4`) |
| ST2 | Signup can no longer self-grant paid plans; default plan `free` (A-002) | done (`3901eb4`) |
| ST3 | Remove secret-printing CI step; add a test gate before deploy (A-003, A-022) | done |
| ST4 | Embedding credentials never cross orgs (A-004) | done (`f0041d5`) |
| ST5 | Plan gating independent of environment; fix DB tests (A-006, A-021, A-043, A-044) | done (`f916268`) |
| ST6 | Trusted-proxy client IP (A-007) | done (`02e7eb7`, `c05ffc5`) |
| ST7 | API key reveal off by default, per-tenant key (A-008) | done (`7741acd`) |
| ST8 | Streaming runaway retry + whole-body timeout (A-015, A-016) | done |
| ST9 | Budget reservation for `auto`; timeout releases reservation (A-019, A-034) | doing — second repair round |
| ST10 | Master-key rotation tool + `docs/runbooks/master-key-rotation.md` (A-039) | done (with ST7, `7741acd`) |
| ST11 | CSP + HSTS on the dashboard (A-035); design-token lint (A-040) | done (`e20ecf4`) |
| ST12 | Review should-fixes for ST4–ST11 + new findings A-050..A-058 (plan/billing, key/crypto, web) | doing — wave 3a tracks B, C, D, G (`wf_a57d58c9-733`); E after ST9 |
| — | Cache/compression/routing High findings are fixed by the pillar rebuilds (P1–P3) | — |

## 5. Rebuild the three pillars

| ID | Task | Status |
|----|------|--------|
| P1 | Routing: registry, classifier, policy objectives, cascade/escalation, health, budgets, observability, shadow/A-B, feedback | done — in the request path behind `AEGIS_ROUTING_STRATEGY` (D-021); 94.6% pass, 0 critical downgrades |
| P2 | Caching: layered exact→semantic, full namespace keys, per-task thresholds, verification, invalidation, never-cache rules, poisoning protection, metrics | done — in the request path; 0 false hits against legacy's 57 |
| P3 | Compression: structured state, layered summarisation, retrieval, importance scoring, budget-aware to routed model, safe fallback | done — in the request path; 93.8% facts kept against legacy's 34.7% |
| P4 | Joint tuning: router accounts for cache + compressed size; iterate to plateau | todo |
| P5 | `docs/ai-architecture.md` with old/new diagrams + before/after results; investor explainer | doing — first full draft (engines measured; integration results pending) |

## 6. Dependability

| ID | Task | Status |
|----|------|--------|
| D1 | Validation, error handling, timeouts, structured logging review | todo |
| D2 | CI: lint, typecheck, test (with DB), build, evals; retire the GitHub `memory` job (MEMORY.md is frozen on this branch) | todo |
| D3 | `.env.example` complete; deploy + rollback docs | todo |

## 7. Product polish

| ID | Task | Status |
|----|------|--------|
| PP1 | Loading/empty/error/success/permission states on core flows; design-token migration + raw-colour lint | doing — wave 3a track P |
| PP2 | Design-token lint failures (12 undeclared tokens) | done (ST11) |
| PP3 | Browser E2E of every journey incl. edge cases | doing — harness + smoke + 4 core journeys green (`scripts/e2e.sh`); more journeys after integration |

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
