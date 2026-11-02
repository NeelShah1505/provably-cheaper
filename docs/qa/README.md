# What has been tested

One page, for someone deciding whether to integrate against Aegis or hand it to another
team. Each section says what was measured, how, and what the measurement does **not**
cover. Figures are dated; nothing here is a projection.

Last updated 2026-11-02, against `claude-overhaul` = `main` = production.

---

## 1. Automated suite — 1,699 tests, gated before every deploy

`cargo test --workspace`, run by both pipelines. The `check` stage must pass before
`PROD_deploy` runs at all (`.gitlab-ci.yml`), so a red test cannot reach production.

| suite | tests | what it covers |
|---|---|---|
| `aegis_gateway` (unit) | 1,495 | engines, pricing, config, providers, cache keys, compression |
| `security_regressions` | 82 | one test per audit finding, named after it (`a007_…`) |
| `auth_and_billing` | 41 | auth, plans, free tier, invoicing, the request log |
| `tenant_isolation` | 15 | cross-org reads, writes, analytics, SSO domains, feedback |
| `tool_calls_across_providers` | 14 | tool-call fidelity against each adapter |
| `smart_routing_and_compression` | 11 | routing and compression on the request path |
| `membership_budgets` | 9 | budget scopes: org, team, key, user, region |
| `durable_cache` | 6 | durable tier, including that one org never serves another |
| `characterization_routing` | 6 | pinned routing behaviour |
| `pricing_migrations`, `redis_concurrency`, `route_surface`, `self_hosted_config` | 15 | price migrations, concurrent counters, the routing table, config coverage |
| `overhead_under_load`, `credential_migrations` | 5 | gateway overhead, credential re-encryption |

The DB-backed suites run against an isolated `aegis_test` database, never the development
one, which holds real data (decision D-004).

**Does not cover:** browser end-to-end journeys (section 5) and the evals (section 2) are
not in this gate. There is no fuzzing and no property-based testing.

## 2. Offline evals — the three pillars, measured

`bash scripts/eval.sh all`. The harness links the gateway **as a library** and drives the
real engines, so it measures the shipping code rather than a re-implementation (decision
D-007). Full method and every recorded run: [`docs/evals/`](../evals/).

Latest (2026-10-27 merged tree, re-confirmed unchanged 2026-11-02):

| pillar | legacy | v2 (shipping) |
|---|---|---|
| routing — suite passed, economy mode | 89.5% ±1.7, **4.0** critical downgrades | **94.6% ±0.5, 0.0** critical downgrades |
| caching — false hits | 57 | **0** |
| compression — facts kept / critical facts | 34.7% / 33.3% | **93.8% / 100%** |

Routing holds that quality at the same share of passthrough cost (36.6% vs 35.6%). On a
pre-committed held-out split v2 records 0.8 critical downgrades — the honest out-of-sample
figure, against legacy's 4.0.

**Does not cover, and this is the most important limit on this page:** grading is against
the simulated world model in `apps/eval`, not real provider responses and not an LLM judge.
It proves the *decisions* the engines make, not the quality of answers customers receive.
Live-provider evals need provider keys and are still outstanding (founder action FA-001).
The datasets were written by the same team that wrote the engines.

## 3. Live QA — 454 real requests against production

[`2026-10-25-live/`](2026-10-25-live/) — US$0.28 of real provider spend through the live
site. Every request logged with its routing decision, cost and verdict
([`02-request-log.jsonl`](2026-10-25-live/02-request-log.jsonl), telemetry only: no prompt
or response bodies). Produced 55 defects, LQ-001 to LQ-055, tracked in
[`03-defect-register.md`](2026-10-25-live/03-defect-register.md); verdict and before/after
in [`10-final-report.md`](2026-10-25-live/10-final-report.md).

This is where the real bugs came from — provider-native model ids, a half-open circuit
breaker, Gemini prices that were a pattern rewrite rather than Google's, a compression
preview running the retired engine.

## 4. Load, concurrency and correctness — the server could not be broken

[`2026-10-29-load/report.md`](2026-10-29-load/report.md). Many keys in one organisation
hitting production concurrently.

- **1,500 concurrent** cache hits and **300 concurrent** cache misses: 0 errors, 0 dropped
  connections, gateway self-overhead flat at **~8 ms**.
- **Accounting exact under load:** 100 requests sent, usage delta exactly 100. No lost or
  double writes.
- **Tenant boundary correct under concurrency:** the cache is shared within an organisation
  and misses across organisations.
- Rate limits, routing determinism across tiers × modes, and the named-model guarantee all
  held.

**Does not cover:** the test ran from a single client machine, which is what capped it —
not Aegis. Sustained multi-hour load, multi-region, and provider-outage behaviour under
load were not measured.

## 5. Browser journeys

`bash scripts/e2e.sh` — isolated `aegis_e2e` database, its own Redis DB, a fake provider,
and a gateway started from a scratch directory. Four journeys green: signup → create key →
send request → see it in the log; sign-out and sign-in including a wrong password; key
reveal off by default; a free org shown the upgrade path. Plus render, a11y and CSP checks
across three roles and two viewports.

**Does not cover:** add-a-provider through the UI, budget creation and enforcement, invite
and accept a member, routing policies, billing checkout, audit-log export, SSO/SCIM setup.
These were exercised by hand during live QA but have no automated journey. **E2E is not in
CI**, so a regression in those screens would not be caught automatically (roadmap PP3).

## 6. Security and correctness review

- [`docs/audit.md`](../audit.md) — 59 findings with evidence and current status. **2 open**
  (A-034, a budget reservation leaked when an outer timeout fires; A-046, Qdrant runs with
  no API key on an internal network), **2 partial** (A-027, A-028). Everything else fixed,
  each with a regression test named after the finding.
- [`tenant-isolation.md`](../compliance/tenant-isolation.md) — the isolation boundary, where
  it is enforced and which tests prove it.
- [`enterprise-readiness-review.md`](../compliance/enterprise-readiness-review.md) — SSO,
  SCIM, TOTP, residency and billing hooks.
- [`security-whitepaper.md`](../compliance/security-whitepaper.md) — states its own known
  gaps rather than claiming none.

**Does not cover:** there has been no external penetration test, no third-party security
audit, and no SOC 2 attestation. The reviews above are internal engineering work.

## 7. What to fix before a third party integrates

1. **The WAF body limit** (FA-023). A POST over roughly 512 KB is refused by the reverse
   proxy with its own HTML page under **HTTP 200**, so a client cannot distinguish a blocked
   request from a malformed answer. An integrating team sending long conversations will hit
   this.
2. **Credential rotations** (FA-005, FA-022) — secrets printed into CI job logs were never
   rotated, and this machine's git remotes carry embedded tokens.
3. **The uptime claim** (FA-012). The pricing page promises a 99.99% SLA on a single office
   host with no redundancy.

Full list, in priority order: [`docs/founder-actions.md`](../founder-actions.md).
