# Decisions and Assumptions

Every significant decision or assumption made during the `claude-overhaul` mission, with
reasoning. Older architecture decisions live in `docs/adr/` (ADR-0001..0013) and remain
valid unless superseded here. Entries marked **ASSUMPTION** are business calls the founder
should confirm or overrule; they are also listed in the final report.

Format: `D-NNN · date · status` — status is `decided`, `ASSUMPTION`, or `superseded by D-x`.

---

## D-001 · 2026-10-24 · decided — All work happens on branch `claude-overhaul`

Founder instruction. Nothing is pushed to any remote and `main` is never touched; the
founder decides what to merge. Commits are conventional and land after every completed task.

## D-002 · 2026-10-24 · decided — Track `docs/` and `*.md` in git again

Commit `0909d6f` added `docs/` and `*.md` to `.gitignore`. Existing docs stayed tracked
(git ignores rules for already-tracked files) but every *new* doc — this file, the audit,
the eval results — would have been silently dropped. The mission makes docs a deliverable,
so the rule is removed. **If the intent was to keep docs out of the company GitLab remote,
re-add the rule on the branch you push, not on this one** (see `founder-actions.md` FA-004).

## D-003 · 2026-10-24 · ASSUMPTION — Business context comes from `MASTER_BUILD.md` Part 0

`docs/FOUNDER_BRIEF.md` does not exist. The business model, tiers, prices, and target users
are taken from `MASTER_BUILD.md` Part 0 (Free / Pro $29 + 20% savings share / Team $299 +
15% / Enterprise $2k+ + 10% / API usage-based), which the code already implements. Where
the code and the blueprint disagree, the blueprint wins unless an ADR says otherwise.

## D-004 · 2026-10-24 · decided — Integration tests use an isolated database, never the dev DB

The local `aegis` Postgres database holds real local data (7 orgs). Integration tests run
against a separate `aegis_test` database and Redis logical DB 15:

```
AEGIS_TEST_DATABASE_URL=postgres://aegis:aegis_dev_password@localhost:5432/aegis_test
AEGIS_TEST_REDIS_URL=redis://localhost:6379/15
```

Running them this way surfaced 11 real failures that a plain `cargo test` hides (the
DB-gated tests skip silently without these variables). See `audit.md` A-001..A-003.

## D-005 · 2026-10-24 · decided — Keep and revise the existing `CLAUDE.md` rather than `/init`

The existing `CLAUDE.md` is a useful behavioural contract (money as integers, org scoping,
no secrets in logs). It is revised in place to point at the new `docs/progress.md` /
`docs/roadmap.md` resume protocol rather than regenerated. Done in session 2: the
`MEMORY.md` / `.aegis/state.json` / `update-memory.sh` ritual is retired on this branch
(`MEMORY.md` is 300 KB and partly contradicts the code, A-048); `docs/progress.md` is the
handoff. The founder's hard stops are copied into `CLAUDE.md` so every future session sees
them.

## D-006 · 2026-10-24 · decided — Evals run offline against deterministic simulated providers

No provider API key exists anywhere in this project (and the mission forbids using real
secrets). Every pillar eval therefore runs fully offline: a labelled dataset plus a
*simulated provider* whose per-model quality, latency, and failure behaviour are drawn
from a committed, documented model-capability profile. This proves routing *decisions*,
cache *correctness*, and compression *fact retention* deterministically and repeatably.
It does **not** prove live answer quality from real models; that requires provider keys
(`founder-actions.md` FA-001) and the same harness has a `--live` mode stub for it.

## D-007 · 2026-10-24 · decided — Eval harness is its own crate driving the real engine

`apps/eval` (`aegis-eval`) links the gateway as a library and calls the real router,
fingerprint, semantic cache and compressor — never a re-implementation (the existing
Python scripts re-implemented the classifier with different weights, audit A-042). Two
private gateway functions it needs (`alternates_for`, `conversation_affinity_key`) are
copied verbatim and labelled as such. It is a workspace member so `cargo test --workspace`
covers it, but it is never built into the gateway image (the Dockerfile builds a stub).
Datasets, the simulator's world model, and every result set are committed under
`docs/evals/` so any number can be re-derived.

## D-008 · 2026-10-24 · decided — Use ONNX Runtime (via the existing `ort` crate) for eval embeddings

The cache eval uses the real bge-small-en-v1.5 model through the gateway's own
`local-embeddings` feature. That feature's `ort` dependency (pyke.io's `ort` 2.0.0-rc.10,
the de-facto Rust ONNX Runtime binding, already in `Cargo.lock`) fetches the official
Microsoft ONNX Runtime binary at build time via its `download-binaries` feature — note
this contradicts the comment above it in `apps/gateway/Cargo.toml`, which says that
feature is excluded. No new dependency was added; the eval only enables an existing
feature. The model files under `models/` were already present locally (gitignored).

## D-009 · 2026-10-24 · decided — Routing quality is judged against an oracle with explicit tolerances

"Routing accuracy" = the final model's acceptance probability is within 0.05 of the best
capable model's *and* its cost is at most 1.5× the cheapest model meeting that bar.
Under-routing gives quality away; over-routing wastes money. Reported alongside cost vs.
**passthrough** (what the customer pays today, and the savings-share billing baseline),
not only vs. "always the most expensive model", which flatters every router.

## D-010 · 2026-10-24 · decided — Stabilize fixes run in parallel git worktrees

ST4–ST11 are independent fixes in different modules. Each runs in its own git worktree
(`.claude/worktrees/`, gitignored) with its own test database (`aegis_test_st<N>`) and
Redis logical DB, so parallel test runs cannot interfere and no migration applied by one
branch can break another's test database. Each fix is reviewed adversarially by a separate
agent that tries to refute it before merge; must-fix findings go back for repair (up to two
rounds). Branches are merged one at a time, with the full real-DB suite after each merge.
Migration numbers were pre-assigned per task (0025–0031) to avoid collisions.

## D-011 · 2026-10-24 · decided — Client IP: socket peer, forwarded headers only from configured proxies

`middleware::client_ip::ClientIp` is the only reader of forwarding headers. It takes the
TCP peer, and believes `X-Forwarded-For` (walked from the right, the first hop that is not
our own proxy) and `CF-Connecting-IP` only when the peer is inside `AEGIS_TRUSTED_PROXIES`.
That setting is strict (invalid CIDR or `/0` fails startup; empty or `none` trusts nobody).
The gateway default trusts nobody. The self-hosted compose default trusts loopback and the
private ranges, because the published port binds to 127.0.0.1 and the proxy reaches it over
a private Docker network. Throttles key global-unicast IPv6 clients by /64 (one subscriber
usually holds a whole /64) and ULA/link-local addresses per address, so LAN devices keep
their own buckets. `ipnet` became a direct dependency (it was already in `Cargo.lock`
through hyper-util/reqwest). Deployment values are FA-008.

## D-012 · 2026-10-24 · decided — Plan gating uses one effective plan; self-hosted unlocks by explicit floor

`Config::effective_plan` is the only place a plan is computed for gating: the stored plan
raised to the optional `AEGIS_PLAN_FLOOR`. It drives every gate and plan-derived limit
(features, BYOK limit, model-tier ceilings, cache gates, org rate limit, free allowance);
billing always uses the stored plan. A floor above `free` is a startup error in staging and
prod. The self-hosted compose sets `AEGIS_PLAN_FLOOR=enterprise`. `AEGIS_ENV` fails closed:
unset or unknown values refuse to start (`.env.example` sets `dev`). Supersedes the
environment-based bypasses removed under A-006.

## D-013 · 2026-10-24 · ASSUMPTION — Members see only the API keys issued to them

Code and an old test disagreed (A-043). The founder's latest explicit change (`7e56b24`,
"member key isolation") is kept: a member lists only keys assigned to them, not shared
project keys. Owners and admins see all. Confirm or reverse.

## D-014 · 2026-10-24 · decided — Semantic-cache vector spaces are per org, model and dimension

Collections are `aegis_cache_{org}_{model-slug}_{dims}_{sha8}` and every entry records the
model that embedded it (A-036). Refines ADR-0010's "one collection per organisation".
Remote embeddings use exactly `AEGIS_EMBEDDING_MODEL` (default
`openai/text-embedding-3-small`) with the deployment's pooled key or the requesting org's
own BYOK key — never another org's (A-004). **ASSUMPTION:** pooled key first, then the org's
own key (the existing documented order; the chat path does the opposite). Revisit in P2.

## D-015 · 2026-10-24 · decided — API-key reveal is opt-in, tenant-keyed and assignee-only; master key is rotatable

`organizations.allow_key_reveal` defaults to false (migration 0025). When off, no
reversible copy is stored and reveal answers 403; turning it off purges stored copies. When
on, copies are encrypted with the HKDF tenant key, only the assignee may reveal an assigned
key (owners/admins only unassigned keys), and every reveal is audited before the plaintext
is returned. `AEGIS_MASTER_KEY_PREVIOUS` (decrypt-only) plus `aegis-gateway
rotate-master-key [--apply]` re-encrypt every master-key-derived column; durable-cache rows
are deleted instead (regenerable). Runbook: `docs/runbooks/master-key-rotation.md`.

## D-016 · 2026-10-24 · decided — Dashboard CSP is nonce-based; every page renders per request

Next 15 middleware issues a per-request nonce with `'strict-dynamic'`; no `'unsafe-inline'`
for scripts. Pages are dynamically rendered so scripts carry the nonce (3.5–6 ms median
TTFB measured). HSTS (2 years, includeSubDomains, no preload) only when
`NEXT_PUBLIC_SITE_URL` is https. **ASSUMPTION:** undeclared `--color-negative*` tokens mean
danger and map to the accent family; `--color-positive*` map to the positive tokens.

## D-017 · 2026-10-24 · decided — Migration numbers stay sequential

A repository test requires sequential migration versions, so tasks do not pre-reserve gaps.
ST7's migration landed as 0025; the next merge takes 0026.

## D-018 · 2026-10-25 · decided — Project tooling: Playwright, Playwright MCP, two project skills

Installed project-scoped only, from official publishers:
- `@playwright/test` **1.64.0** (Microsoft), exact-pinned dev dependency of `apps/web`; the
  newest release older than two weeks. Chromium headless shell downloaded to the user's
  Playwright cache by `npx playwright install chromium`. Config `apps/web/playwright.config.ts`,
  tests in `apps/web/e2e/` (`npm run test:e2e`).
- `@playwright/mcp` **0.0.83** (Microsoft) in the repository's `.mcp.json`, headless and
  isolated, for driving the dashboard from future agent sessions. No credentials configured.
- Project skills `.claude/skills/run-evals` and `.claude/skills/release-checklist`.

## D-019 · 2026-10-25 · decided — Next.js upgraded to 15.5.28 for a critical advisory; postcss overridden

`npm audit` reported a critical Next.js RCE in the Image Optimization API (GHSA-2xp9-vwfh-vxw4,
SVG variant GHSA-2464-fhr4-w9xw ≤ 15.5.27), cache-poisoning and DoS advisories, and five high
transitive issues. Upgraded `next` to **15.5.28** (exact pin; 11 days old — an exception to
the two-week rule because it is the security patch) and ran `npm audit fix` within semver.
Next 15 pins `postcss` 8.4.31, whose remaining advisories are build-time only; an npm
`overrides` entry moves Next's copy to 8.5.26 (no major Next upgrade). Lint, typecheck, unit
tests, build, header check and the Playwright smoke suite pass; `npm audit`: 0
vulnerabilities. Recorded as audit A-059.

## D-020 · 2026-10-25 · ASSUMPTION — A named model is a quality anchor, not a contract; passthrough is the contract

Live QA (LQ-038) showed that a request naming a model without a routing hint can be served by a
cheaper model (e.g. `claude-haiku-5-5` on `/v1/messages` served by gpt-4o-mini, named gpt-5 served
by gpt-4o-mini for a simple prompt). This is the product's documented behaviour and the source of
its savings, so it stays the default: the named model is the quality bar and the savings
baseline; the router may serve a cheaper model only when it judges the task safely within that
model's reach, never below it for a complex or critical task without `x-aegis-degraded`
(routing v2, track R). `x-aegis-routing-hint: passthrough` (or a policy pin) gives exactly the
named model, never another one (LQ-002). Every response says what happened
(`x-aegis-requested-model`, `x-aegis-model`, `x-aegis-routing`, `x-aegis-routing-explanation`).
**Founder to confirm**, or to choose the alternative: named models exact by default, smart
routing only for `auto`/virtual names or orgs that opt in. The demo script shows both.

## D-021 · 2026-10-25 · decided — Routing v2 ships behind a strategy switch with legacy as the kill switch

Routing v2, compression v2 and cache v2 go into the request path (track R) behind
`AEGIS_ROUTING_STRATEGY` = `v2` (default) | `legacy` | `shadow` | `ab:<0-100>`. They beat legacy
on every offline eval (docs/evals/HISTORY.md) and live QA found the legacy failures they fix
(LQ-032, LQ-033, LQ-039, LQ-043, complex prompts downgraded). If anything misbehaves in
production, setting `AEGIS_ROUTING_STRATEGY=legacy` and restarting the gateway restores today's
behaviour without a deploy.

## D-022 · 2026-10-25 · decided — Any API key whose plaintext was ever committed is revoked by migration

A key is compromised the moment its plaintext is readable by anyone who can read the
repository, whatever it was used for. Migration 0030 revokes, by stored SHA-256 hash, every
`aegis_sk_` token found in the full git history (nine; computed locally, never committed), and
disables the seed.sql platform admin while its password is still the published one — the same
non-destructive pattern as 0024 (no deletes; `revoked_at` can be cleared by an operator). The
alternative, asking the founder to find and revoke them by hand, leaves them live until someone
remembers. FA-021 covers the follow-up (new keys for anything that used them, usage check).

## D-023 · 2026-10-26 · ASSUMPTION — A substitution nobody chose carries no savings fee

When a named model cannot be served as asked — its provider's circuit is open, or the
organisation's keys cannot reach it — and the plan and the key's allow-list both permit it, the
router serves the cheapest reachable model at the requested tier or above (integration review,
release 2). That substitute usually costs less than the named model, and the difference used to
be booked as savings with the plan's savings share (20% on Pro) charged on it: a fee for a swap
forced by a missing key or an outage. Such a request (`RoutingDecision::forced_substitution`) is
now billed at the served model's own price with no savings claimed and no fee
(`SavingsBreakdown::passthrough`, the rule `/v1/embeddings` already follows), and the routing
explanation says so. Plan-ceiling and allow-list substitutions are the organisation's own
configuration and keep the usual attribution, as do runtime fallbacks after a provider error.
**Founder to confirm**, or to choose the alternative: keep the requested model's baseline and
charge the share as before.

## D-024 — Compression savings are shown in full, invoiced in part (ASSUMPTION)

**Context.** Audit A-020 keeps compression out of `gross_savings_mc`, on the grounds that the
tokens it removes are counted by Aegis rather than reported by a provider, and the
savings-share fee must rest on measured figures. The consequence on screen: a request that
compacted 161,705 prompt tokens to 74,317 showed `-87.4k` under Compressed and `-` under
Saved, which reads as a bug.

**The rationale is weaker than it looks.** Routing's baseline is counterfactual too: v2's
`baseline()` prices the *served* model's provider-reported tokens at the *requested* model's
rate (`pipeline_v2::baseline`). The requested model never ran, has a different tokeniser and
would have produced a different answer length. So "routing is measured, compression is
estimated" is a difference of degree, not of kind — and routing's figure is both displayed
and invoiced.

**Decision (founder, 2026-10-27): invoice on it.** The baseline is now priced on the tokens
the requested model would have been sent — what the provider received, plus what compression
removed — on every path: legacy, v2, and both streams, through one shared helper
(`openai_compat::baseline_tokens`) so the fee cannot depend on which pipeline served the
request. Compression therefore appears in `gross_savings_mc`, in the Saved column, and in the
savings share, exactly as routing and caching already did.

This also settles the divergence below: legacy already added the tokens back, v2 did not, and
a customer's bill depended on which pipeline served them. Both now do.

The dashboard adds nothing of its own — an earlier display-side version of this change was
removed in the same commit, because adding the estimate to a figure that now contains it
would count compression twice. The Saved column shows `gross_savings_mc` and names the
compression share beneath it.

Pinned by `d024_compression_tokens_are_priced_into_the_baseline`, built from the live request
`e3272383`: 74,317 delivered prompt tokens with 87,388 removed must baseline at 161,705, and
a compacted passthrough request — where routing explains nothing — must still record a
saving.

**What this means commercially.** Compression-heavy traffic now generates a savings share it
did not before, which is the intended effect. The honest caveat to keep in any contract: the
tokens compression removed are counted by Aegis, because the provider never saw them. That is
true of the routing baseline too, which was always invoiced, so the contract should describe
how both counterfactuals are computed rather than implying either is provider-reported.

**Open inconsistency to resolve either way.** The legacy pipeline *does* add compression
tokens back into the baseline (`openai_compat.rs`, "baseline ... includes the tokens that
were saved by compression") while v2 does not. v2 is live, so the conservative behaviour
ships, but the two paths disagree and should not.

## D-025 — A named model is served as named; routing savings come from `auto`

**Context.** During the live demo a request that named a pricey model
(`anthropic/claude-fable-5-1`) on a simple prompt (difficulty 0.34) was served by that model
rather than routed to a cheaper one, and the founder asked why. The cause is deliberate:
`Planner::objective_for` sets `epsilon = 0.0` and `max_ability_drop = 0.0` when the caller
names a model the deployment can price, so a substitute must be at least as good as the named
model on both predicted acceptance and raw ability — and nothing cheaper clears that, so a
named model passes through. This is the A-020 / CLAUDE.md-rule-4 guarantee: a model the caller
chose by name is never silently replaced by something measurably worse, even on an easy
prompt. The side effect is that Cline/Cursor/Continue traffic — which always names a model —
never routes unless the caller asks for `auto`.

**Options weighed.** (A) keep passthrough for named models; (B) let named models route only in
the cost-first modes (Economy/Speed), passthrough in Quality/Balanced; (C) treat a named model
exactly like `auto` in all modes. (B) and (C) reintroduce, in bounded or unbounded form, the
silent ~0.07-ability downgrade that A-020 fixed (the `opus-4-5` 0.91 vs `gemini-3.8-flash`
0.84 case pinned by `lq004_*`), and both change what customers are billed.

**Decision (founder, 2026-10-28): keep passthrough (option A).** No change to routing. The
guarantee stands: name a model and you get it. Routing — and its savings share — comes from
requesting `auto` (or a virtual alias). For agent tools, set the Model ID to `auto`.

**What shipped with this decision.** The behaviour was already correct; what was missing was
that the request log did not explain it. The passthrough row's tooltip and the expanded
decision trace now say, in words, that a named model is served as-is and that `auto` enables
routing — so the demo's most-asked question is answered where the trace is read.

**Evidence.** The offline routing eval confirms the value is in `auto`: v2 holds 97.9-99.6%
of best-model quality at 6-9% of always-best cost with zero critical downgrades
(`docs/evals/results/latest/routing.json`, 2026-10-28). Passthrough saves nothing by design.
