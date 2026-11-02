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
| ST9 | Budget reservation for `auto`; timeout releases reservation (A-019, A-034) | doing — A-019 done (`project_cost` resolves a virtual name through its anchor, `a019_*`); A-034 remains: a timed-out request still leaks its reservation and is never metered |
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
| P4 | Joint tuning: router accounts for cache + compressed size; iterate to plateau | partial — prompt-cache affinity is in the routing objective and tested (`routing/planner.rs`); compressed size still only decides *fit*, never cost/quality, and no joint sweep has been run |
| P5 | `docs/ai-architecture.md` with old/new diagrams + before/after results; investor explainer | done — six before/after diagrams, per-pillar results, and `docs/investor/how-aegis-works.md` as the plain-language explainer. The integration results the row was waiting on are now in the doc's status block (merged-tree figures, 2026-10-27), and the stale banner that said the engines were *not* in production — in a data-room document — is gone, along with the same claim in `docs/architecture.md`, `docs/product.md` and `how-aegis-works.md` |

## 6. Dependability

| ID | Task | Status |
|----|------|--------|
| D1 | Validation, error handling, timeouts, structured logging review | partial — the mechanics are in place and shipped under ST8/ST11 (structured JSON logging with a boot-time redaction self-check, layered provider/stream/deadline timeouts, a shared pre-routing validation gate for both surfaces). LQ-020, the one defect deferred to this row, is fixed: all 13 failure paths now reach the request log. What remains is the review itself, as a recorded pass rather than piecemeal |
| D2 | CI: lint, typecheck, test (with DB), build, evals; retire the GitHub `memory` job | done — lint, typecheck, real-DB tests and build gate every deploy in both pipelines, plus `cargo audit` and a licence gate. Evals run as a scheduled/manual `evals` job in a stage after `PROD_deploy`, so they can never block a release: the runner is the production host and rule 6 already requires evals per pillar change. The GitHub `memory` job is retired and `MEMORY.md` itself is deleted |
| D3 | `.env.example` complete; deploy + rollback docs | done — all 21 undocumented settings now described in `.env.example` (plan gating, the savings anchor, residency, L1 cache sizes, the profile override, local-embedding paths, read replica, SMTP aliases), and two tests close the loop both ways: `a054_every_setting_the_gateway_reads_is_documented` and `a054_every_documented_setting_reaches_the_container`. Deploy and rollback runbooks were already complete. Also fixed: the file told readers to point the test suite at `aegis`, the dev database that holds real data (D-004) |

## 7. Product polish

| ID | Task | Status |
|----|------|--------|
| PP1 | Loading/empty/error/success/permission states on core flows; design-token migration + raw-colour lint | done (track P, `6287bdc`) — states on all 20 dashboard pages, raw-colour lint CI-gated. Residual: two allowlist exemptions in `check-design-tokens.mjs` whose own reason says they are temporary |
| PP2 | Design-token lint failures (12 undeclared tokens) | done (ST11) |
| PP3 | Browser E2E of every journey incl. edge cases | doing — harness + smoke + 4 core journeys green (`scripts/e2e.sh`); more journeys after integration |

## 8. Enterprise readiness

| ID | Task | Status |
|----|------|--------|
| E1 | Org/role/tenant isolation re-verification incl. cache + memory | done — [`docs/compliance/tenant-isolation.md`](compliance/tenant-isolation.md): where the boundary is enforced layer by layer, the tests that prove each, the historical cross-tenant findings and their fixes, and its own limits. "memory" in this row has no referent and the record says so — there is no memory subsystem; every "memory" in the source means RAM |
| E2 | Admin controls for routing policies and per-org budgets/objectives | done — policy CRUD + visual rule builder, budget CRUD across five scopes with money and token ceilings, org-wide `default_routing_mode` inherited by team and key, and a staff `/admin/orgs` surface |
| E3 | Billing hooks, SSO-ready design review | done — [`docs/compliance/enterprise-readiness-review.md`](compliance/enterprise-readiness-review.md) is the record the source comments referred to but no document held: what shipped (Stripe webhook failing closed without its secret; SSO/SCIM/TOTP/residency, plan-gated), the shipping blockers that review found and fixed, and what is implemented versus validated against a real identity provider |

## 9. Launch and fundraising package

| ID | Task | Status |
|----|------|--------|
| L1 | README, architecture overview, security overview, demo script, QA checklist | done — `README.md` rewritten 2026-11-02 (674 lines to 245: v2 engines, 16 providers, every number cited to `docs/evals/HISTORY.md`, unsupported latency and savings claims removed, no dead links), alongside `docs/architecture.md`, `docs/compliance/security-whitepaper.md`, the demo script and `docs/qa-checklist.md` |

## 10. Final verification

| ID | Task | Status |
|----|------|--------|
| F1 | Full test suite, build, lint, typecheck, eval harness, journey walkthrough | todo — the CI legs are green over 100% of the product code at HEAD (1691 tests, 2026-10-28; `git diff 3dc01a9..HEAD -- apps/` is empty). The two legs outside CI, evals and the journey walkthrough, are what F1 still has to run and record |
