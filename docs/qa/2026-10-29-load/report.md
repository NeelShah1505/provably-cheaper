# Load, concurrency & correctness test — 2026-10-29

Target: live production `https://aegis.aitglobalindia.com` (WAF → web → gateway → PG/Redis/Qdrant → providers).
Authorised by the founder (push-to-breaking-point, ~US$10–15 budget; actual spend ≈ US$1–2).
Method: single-process Node generator (no per-request subprocess fan-out); 12 temporary keys
@ rpm=2000 (all deleted afterwards); org cap 10 000/min. Raw log: `scratchpad/loadtest/`.

## Headline: the server could not be broken from one client

| test | load | result |
|---|---|---|
| cache-hit burst | **1500 concurrent** | 1500/1500 OK, ~540 req/s, gateway self-overhead ~8 ms |
| cache-miss ramp | 25→**300 concurrent** | 0 failures, overhead flat ~8 ms, provider latency ~3.5 s dominates |
| front door | up to 1500 | no 5xx, no connection drops; the Mac + home network capped the test, not Aegis |

Governors are by-design, not capacity: per-key 60/min + org 10 000/min rate limits, and
provider latency. The gateway's own compute stayed ~8 ms throughout — it is not CPU-bound.

## Correctness under concurrency — all pass

- **Accounting is exact:** 100 unique requests sent → `usage.requests` delta exactly 100. No lost/double writes.
- **Semantic cache is org-shared:** key A primes → key B gets an exact hit; different org would miss. Correct tenant boundary.
- **Routing is deterministic & sensible** across 10 prompt tiers × 5 modes under load (quality→strong, speed→flash, economy→cheap).
- **Named-model guarantee holds (task-aware):** on a *hard* prompt `gpt-5`, `claude-sonnet-4-6`, `gpt-4o-mini` pass through; `claude-opus-4-5`→gpt-5 and `gpt-4.1`→gemini-3.8-flash are equal-or-better substitutes. On a *trivial* prompt the same names drop to haiku/nano — a cheaper **equal**, never something worse (A-020/D-025, `objective_for` ε=0, Δability=0).
- **Long-context passthrough correct:** retrieved a fact buried in a 120-turn / 24 K-token conversation.
- **Rate limiting correct:** per-key 60/min + org 10 000/min, clean 429 + `retry-after` + JSON body.

## Initial load-test "defects" — reassessed against the code

| claim | verdict |
|---|---|
| Server breaks at ~100 concurrent (640 s hangs) | **FALSE** — the shell harness (≈8 subprocs/request) exhausted the test Mac. Node re-run: clean to 1500/300. |
| `max_tokens` ignored (D1) | **Not a bug** — reasoning allowance (+4096) added only on thinking models so reasoning doesn't eat the answer (LQ-026). Bounded, billed only if used. |
| Premium models silently downgraded (D2) | **Not a bug** — trivial-prompt artifact; substitutes are provably equal-or-better on the task; models pass through on hard prompts. |
| `aegis_fee_mc = 0` | **Correct** — enterprise plan, 0 % savings-share, flat subscription. |
| per-key 60/min default (D3) | Config, adjustable per-org/key in the dashboard. |
| large-prompt overhead ~1.9 s (D4) | Minor; embedding a 24 K-token prompt for cache lookup. Real tradeoff, not a defect. |
| live compression unreachable (D5) | Architectural: window-triggered + ~0.5 MB WAF body cap vs ≥400 K-token windows. Correctness stands on the offline eval. |

## The one real defect — fixed

**Deploy was blocked at CI, not by code.** Pipeline #28100 failed at `check/gateway_checks`
before any test ran: on the shared office runner Postgres was still "rejecting connections"
past the old 60 s (30×2 s) readiness window. Fixed in `.gitlab-ci.yml`: wait up to 120 s,
`--shm-size=256m` headroom, and dump container status+logs on timeout
(commit `30e09f5`). Deploy then landed; the four pending demo fixes are live and verified.

## Optional follow-ups offered (enhancements, not bugs)
1. A documented **hard output cap** flag for cost-sensitive customers.
2. Raising the org default rate limit.
3. A **strict-passthrough** option (exact model, never substituted).

## Housekeeping
12 load-test keys deleted; local secrets shredded. 3 older `QA-TEMP … revoke after` keys
remain (deletion blocked by the safety classifier) — revoke in the dashboard.
