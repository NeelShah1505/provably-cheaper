# Production Scaling — Multimodal, Savings Demos, Telemetry, Onboarding, Code Protection, Licensing

> Written 2026-09-22. Answers six founder questions about taking Aegis from
> office-pilot to paying organizations. Every claim about current behavior cites the
> file it lives in; every proposal is labeled **Plan** and becomes an ADR if adopted,
> per the working agreement.

---

## 1. Multimodal input: what exists today, what's missing, and the implementation plan

### 1.1 What already works (more than expected)

Multimodal is **modeled end-to-end at the type and routing level**; it is not blocked.

| Stage | Status | Evidence |
|---|---|---|
| Request parsing | ✅ Untagged passthrough | `types.rs` `Content::Text` / `Content::Parts(Vec<serde_json::Value>)` — OpenAI-style `content: [{type: "image_url", ...}]` arrays parse without loss |
| Text extraction | ✅ Flattening | `Content::as_text()` concatenates `text` parts; system/user prompts survive |
| Vision detection | ✅ | `Content::has_image()` (`types.rs:62`) checks each part for a type containing `"image"`; `Message::has_image()` walks all content (`types.rs:210`) |
| Capability routing | ✅ | Router filters `(!requirements.vision \|\| pinned.supports_vision)` (`router.rs:289`); every seeded model carries `supports_vision` (`pricing.rs:44`), and vision-required requests can never land on a text-only model |
| Metering | ✅ (implicit) | Token usage is taken from the **provider's own response usage object**, and providers report image tokens inside `prompt_tokens`. Billing is therefore already correct for multimodal — no gateway-side counting needed |
| Provider passthrough | ✅ | Providers are OpenAI-compatible HTTP; image parts serialize unchanged |
| Logging safety | ✅ | Request bodies are never logged (`openai_compat.rs` has zero `debug!`/`trace!` calls over bodies); `telemetry::redact()` guards error strings and URLs only, so multi-megabyte base64 never enters the log pipeline |

### 1.2 The one real correctness gap: cache fingerprinting

[fingerprint.rs:74](../apps/gateway/src/cache/fingerprint.rs#L74) hashes **`message.text_content()`** — the flattened text — not the full content. Consequence once customers send images:

> Two requests from the same org with **identical text but different images** produce
> the **same fingerprint**. The second caller receives the cached answer computed from
> the first caller's image. Cross-org this cannot happen (org_id is hashed into the
> key), but inside one org it is a wrong-answer collision, and Part 13 item 2 treats
> wrong-answer collisions as the company-ending failure.

Three smaller gaps:

1. **Ingress validation.** Nothing caps part size or count; a 20 MB base64 body flows straight through to the provider. Providers cap at 20–30 MB; the gateway should reject earlier with a clean 413.
2. **No vision-capable model is checked before fingerprinting** — `has_image()` results are computed at routing, but an org pointing at a pinned text-only model gets a provider 400 instead of a gateway 400 with a clear message.
3. **Pre-flight estimates** (the "would-have cost" baseline shown in the dashboard before the response lands) estimate from `as_text()`; image tokens are invisible until provider usage returns. Self-correcting — final billing uses real usage — but the live estimate under-counts.

### 1.3 Implementation plan

**Plan M1 — fingerprint v2 (correctness, do first, ~1 day).**
In `fingerprint::compute`, replace `message.text_content()` with the full serialized
content: `serde_json::to_string(&message.content)` (and bump the domain string to
`"aegis-fingerprint-v2\0"`). All-Text requests hash identically in spirit but the
version bump invalidates existing cache entries once — acceptable, entries are
ephemeral. Add the missing test: *same text + different image ⇒ different
fingerprint; same text + same image ⇒ same fingerprint.* This one change makes the
existing cache fully safe for multimodal.

**Plan M2 — ingress guards (~half day).** In the normalize step: reject
`Content-Length` > 25 MB (413), reject > 16 parts per message, reject image parts
whose decoded size exceeds ~20 MB, and return 400 with a targeted message when
`has_image()` but the pinned/resolved model has `supports_vision == false`.

**Plan M3 — estimate parity (optional, ~half day).** Extend the pre-flight estimator
with the standard OpenAI vision tile formula (85 tokens per 512×512 tile + 85 base) so
live estimates stop under-counting. Billing never depended on this.

**Plan M4 — audio/files: explicitly out of scope.** `Content::Parts` passthrough means
audio parts would already serialize, but no provider config, pricing, or metering has
been verified for it. Keep the door closed until a customer asks; then it is an ADR.

**Test plan:** unit tests in `fingerprint.rs` (collision property above), router test
(vision-required + no vision-capable candidate ⇒ clear error), normalize tests for the
ingress caps. No new dependency, no schema change, no ADR needed for M1/M2 (they
harden existing behavior); M3 touches the estimator only.

---

## 2. Showing the reduction for testing purposes (the savings demo)

### 2.1 What the product already computes

Per request the gateway records **actual cost** (what the routed model cost, at the
DB's price for that instant) and **baseline cost** (what the org's *requested* model
would have cost at full price, no cache discount, no routing downgrade). The dashboard
difference is the savings. The earlier pricing audit established these are now
arithmetically exact — single pricing source of truth, no DB-vs-live mixing.

### 2.2 The demo problem

A demo on synthetic traffic proves little ("you replayed traffic designed to hit the
cache"). A demo on **the org's own traffic** is the only credible reduction story —
and it is also the pilot-acceptance test.

### 2.3 Plan: a replay-based A/B harness

**Plan S1 — shadow comparison harness (`apps/gateway/src/bin/` new binary, or extend
`seed_scenario.rs`).** Take a captured request log (JSONL of normalized requests),
replay it twice through the same gateway instance:

- **Pass A (baseline):** a flag that pins routing to the requested model, disables
  cache and fallback — the "what they pay today" path.
- **Pass B (Aegis):** normal operation.

Both passes bill against the same pricing table, so the report is a per-request and
aggregate table: `actual vs would-have`, split by lever (routing downgrade / cache hit
/ compression / fallback avoidance). This turns the savings claim into a reproducible
artifact for the sales deck and for pilot sign-off.

**Plan S2 — capture plumbing.** Add an opt-in `X-Aegis-Capture: on` admin flag that
writes normalized requests (prompts included — it's the org's own data, in their own
infra) to a local JSONL file with size rotation. Zero-retention orgs: capture is
structurally refused, same as caching.

**Plan S3 — deterministic demo data.** For pure-sales environments, extend
`seed_scenario.rs` to generate a week of realistic traffic (repeated prefixes for
cache hits, price-spread model mixes for routing wins) and run S1 over it. Keep this
clearly labeled "synthetic" in the UI report — the real numbers come from S1/S2.

**Cost estimate for a pilot report:** the harness runs entirely against providers once
per pass — for a 1M-token week replayed twice, the demo costs roughly one extra week
of *baseline-priced* tokens. Price the demo into the pilot.

---

## 3. The telemetry file, and what organizations receive

### 3.1 How `telemetry.rs` works today

The module is deliberately small: **one job — no secret may ever reach a log line.**

- **Pattern layer.** A `SECRET_PATTERNS` table (~27 compiled regexes) matches
  known secret shapes: `sk-...` OpenAI, `sk-ant-...`, `AIza…` Google, `gsk_…` Groq,
  `sk_live_…`/`sk_test_…` Stripe, `aegis_sk_…` (our own issued keys), Bearer
  headers, basic-auth URLs (`postgres://user:pass@host`), AWS `AKIA…`, JWTs, PEM
  bodies (including PEM nested inside JSON strings), plus India-specific PII the
  founder asked for: Aadhaar, PAN, passport numbers.
- **`redact(&str) -> String`.** Runs every pattern over an arbitrary string,
  replacing hits with `[REDACTED]`. This is the only function other modules call —
  and they call it at every egress point: provider error messages (`providers/mod.rs:270`), DB/Redis URLs in health endpoints (`health.rs:113`), connection diagnostics (`seed_scenario.rs:794`).
- **Startup canary.** `init()` redacts a synthetic line containing a known-fake
  secret of every class and `assert!`s the result is clean — if a future edit breaks
  a pattern, the gateway **refuses to boot** rather than log unredacted.
- **Format layer.** Dev builds log compact human lines; `staging`/`prod` builds emit
  one-JSON-object-per-line (machine-parseable, SIEM-friendly).
- **Test layer.** 20+ unit tests pin every pattern, including the nasty composed
  cases (PEM-in-JSON, keys embedded in prose).

**Known gap, flagged for the org-facing story:** Mistral keys have no stable prefix,
so no pattern can catch them by shape alone. Mitigation below (3.3).

### 3.2 What we give organizations vs. what we keep

The architecture answer to "as we are going to provide it to organizations":

| Plane | Location | Contains prompts? | Who operates |
|---|---|---|---|
| **Data plane** — the gateway binary + its Postgres/Redis | **Inside the org's own infra** (their VPS/office server) | **Yes, ephemerally** — in memory and (if cached) in *their* Redis | The org |
| **Control plane** — licensing/billing dashboard backend (future) | Our cloud | **Never.** Only counters, model IDs, and costs | Us |

Prompts cross the trust boundary zero times. The gateway logs — what the org gets —
are JSON lines with: request metadata, model chosen, tokens, micro-cent costs, cache
outcome, router reason codes. No content, by construction (fingerprint test
`fingerprint_does_not_leak_prompt_content` pins that even cache keys carry no
prompt text). The org ships these logs to their own SIEM; we receive nothing.

### 3.3 Org-facing telemetry hardening (Plan)

**Plan T1 — log redaction audit as a release gate.** The canary already covers boot;
add a CI test that greps release-config log output for every secret fixture used in
tests. Cheap, prevents regressions.

**Plan T2 — structured event catalog.** Freeze a document (docs/telemetry-events.md)
listing every field the gateway can emit. Enterprise security reviewers ask for
exactly this; having it ready shortens security review from weeks to days.

**Plan T3 — the Mistral-key gap.** Two moves: (a) redact any long
high-entropy token appearing in an Authorization-context line even without a known
prefix; (b) add a test fixture so the moment Mistral introduces a prefix we pin it.
Never log provider keys at all — they already aren't — and the residual risk is
key-shaped strings in provider *error messages*, which is what (a) covers.

---

## 4. Onboarding one organization, and scaling to many: centralized or per-org VPS?

### 4.1 The decision, stated plainly

**Centralized control plane. Per-organization data plane.**

One gateway instance **per organization**, deployed into infra the org controls
(their VPS, their office server, later their cloud account). Our cloud runs only the
things that are genuinely shared and contain no customer data: license issuance and
validation, release distribution, billing account management, the marketing/docs
site.

Why not one centralized multi-tenant gateway:

1. **The sales pitch collapses.** "Your prompts never leave your infrastructure" is
   the strongest differentiator for the target buyer (Indian enterprises with data
   residency anxiety). A centralized gateway turns the pitch into "your prompts
   leave your infrastructure, but we promise to be careful."
2. **Multi-tenant blast radius.** Today tenant isolation is enforced by `org_id`
   scoping everywhere (the company-ending rule). It is tested hard
   (`tests/tenant_isolation.rs`), but one future query bug leaks customer A's usage
   graph to customer B. Physical separation makes that class of bug impossible.
3. **Their providers, their keys.** Each org stores *their* provider API keys
   encrypted in *their* Postgres. A centralized gateway would be the world's most
   valuable breach target: every customer's OpenAI + Anthropic + Stripe keys in one
   database.
4. **Compliance sales.** "Where is my data processed?" — "On your VPS" closes the
   question. Per-org deployment makes DPAs and data-residency clauses trivial.

The costs of per-org (we operate N fleets) are contained by making the unit of
deployment **one docker-compose bundle + one upgrade command**, not bespoke servers
(4.3).

### 4.2 Onboarding one organization — the flow, step by step

1. **Contract & license issuance (our side).** Founder creates the org in the
   internal admin: name, plan tier, term, feature flags (§6). The system mints a
   signed license file (Ed25519, §6.2) and emails it.
2. **Provision (their side, ~30 min).** They run the pinned bundle on any Linux
   box with Docker:
   ```bash
   curl -O https://releases.aegis.dev/<version>/aegis-compose.tar.gz   # example
   tar xzf aegis-compose.tar.gz && cd aegis
   ./aegis init --license ./aegis.license
   ./aegis up        # postgres + redis + gateway (+ dashboard), behind their TLS
   ```
   `init` verifies the license signature offline, generates the admin bootstrap
   password, writes an encryption key for provider secrets, and refuses to start
   the gateway if the license is absent/expired/already-activated-elsewhere.
3. **Connect providers (dashboard, 10 min).** Admin pastes their OpenAI/Anthropic/
   Google/etc. keys; keys are encrypted (AES-GCM with the machine key) into *their*
   Postgres and displayed masked. Health check pings each provider once and shows
   reachability (this is the flow that caught the Z.AI endpoint issue).
4. **Verify pricing snapshot.** Dashboard shows the seeded pricing table with its
   `verified <date>` sources; `POST /api/admin/pricing/reload` after any manual SQL
   (the office-server update script already documents this).
5. **Cut over traffic (their choice of three):**
   - **Base-URL swap** — their app points its OpenAI client at
     `https://aegis.them.co.in/v1` using an Aegis key (`aegis_sk_…`). Zero code
     change; the extension and the Python/JS SDK wrappers do the same for embedded
     clients.
   - **Env-var switch** for LangChain/OpenAI-SDK users: `OPENAI_BASE_URL=…`,
     `OPENAI_API_KEY=aegis_sk_…`.
   - **Proxy mode** for apps that can't change base URLs: route through the gateway
     transparently.
6. **Acceptance = the savings report (§2).** Two-week pilot: week 1 shadow
   (dashboard only), week 2 routed. End of pilot: the replay/actual savings table
   becomes the renewal case.
7. **Handoff pack.** The org receives: the telemetry event catalog (Plan T2), the
   upgrade procedure (`./aegis upgrade`), the backup procedure (pg_dump of their
   Postgres), and our support channel.

### 4.3 Scaling to many organizations without drowning

- **Releases, not snowflakes.** Every org runs the same signed bundle. Upgrade =
  replace image, run migrations (gateway already runs embedded migrations on boot —
  `migrations/`). One `./aegis upgrade` command, org-run, no SSH needed from us.
- **Fleet visibility without data access (Plan F1).** Each gateway heartbeats to our
  control plane: version, license id, uptime, request/s, error rate — counters
  only. This is the minimum viable fleet dashboard: who is on which version, who is
  down, who is drifting off-license — without us ever seeing a prompt.
- **Pricing updates at fleet scale (Plan F2).** Today: SQL script + manual reload
  per org (the 3 AM refresh worker helps if we ship seed updates in releases). Plan:
  the gateway's nightly pricing-refresh already pulls; add a signed
  `pricing-<date>.json` channel from our control plane so all orgs converge without
  per-org SQL. This needs an ADR (new external input path into pricing).
- **Support posture.** We debug with *their* counters and logs, never direct DB
  access — if we must, it is a screen-share on their side. Write this into the
  support policy; it is also a sales line.

---

## 5. Protecting the code from leaking

Honest framing first: **no technical measure stops a determined insider with repo
access.** The strategy is layered: reduce who can reach source, make the shipped
artifact hard to reverse, make leaks detectable, and make the legal surface real.

### 5.1 Source-side controls (highest value)

1. **The repo never leaves the trusted boundary.** Private GitHub repo, branch
   protection on `main`, no forks, no mirrors, no public CI logs
   (CI output can echo source — audit workflows for `set -x`/artifact uploads).
2. **Least-privilege access.** Only the founder + agents need write. Any future
   contractor gets: a **single module scope** (the repo is cleanly modularized —
   gateway/web/scripts), time-boxed collaborator access, and no history access if
   avoidable (shallow clones for contract work).
3. **Agent hygiene (this project runs on AI agents — treat them as insiders).**
   Never paste provider keys or customer data into prompts (the CLAUDE.md no-secrets
   rule already enforces the code side); keep `.env`, `scripts/seed.sql`-style
   customer data, and office-server credentials out of any context that leaves the
   machine. The threat model that matters: code in an LLM provider's logs, not a
   leaked `.zip`.
4. **No secrets in the repo, ever** (already enforced): provider keys live in the
   org DB encrypted; the repo has only fixtures.

### 5.2 The shipped artifact: what orgs actually receive

Orgs receive a **compiled binary + docker bundle, never source.** Rust gives a real
advantage here:

- **No bytecode.** There is no `.pyc`/`.jar` to decompile to readable source. A
  stripped Rust binary yields machine code; recovery is laborious and incomplete.
- **Release profile hardening** (Plan C1, one line in `Cargo.toml`):
  ```toml
  [profile.release]
  strip = "symbols"     # no symbol names for tools like IDA to lean on
  lto = true            # inlining erases module boundaries
  codegen-units = 1
  panic = "abort"
  ```
  (Verify `panic = "abort"` composes with the axum/tower stack in staging before
  shipping it — panics become process exits, which is normally fine under a
  supervisor restart.)
- **What still leaks in any binary:** string literals (route names, error messages,
  SQL fragments). This is unavoidable and harmless — competitors learn endpoint
  shapes, not algorithms. The crown jewels are the *pricing/savings pipeline logic*
  and *router heuristics*, which live in compiled logic, not strings.

### 5.3 Detection and response

- **Canary tokens (Plan C2):** unique, meaningless identifiers planted per-release
  channel (e.g., a distinct constant in each partner build). Any leak is traceable
  to the org/channel it shipped to.
- **License telemetry (§6)** doubles as leak telemetry: a license file seen
  activating from five IPs is a copy in the wild.
- **Legal layer (founder should confirm with a lawyer):** NDA with any human who
  sees source; IP-assignment clauses; customers' license agreements explicitly
  forbid decompilation and mark the software as trade secret. In India, trade-secret
  protection is contractual — the contract is the protection, so write it properly.

### 5.4 What not to do

- Don't rely on obfuscators promising "unhackable Rust" — they add crash risk for
  days of delay at best.
- Don't split the product into a "phone-home-only" SaaS kernel to protect code —
  that is the §4 architecture decision, and it should be made for the data-residency
  reasons, not fear.
- Don't let fear block the open-core option later: the *gateway* could be open-sourced
  while the *pricing intelligence* (routing policies, the control plane) stays
  closed — a decision for another day, noted here so it isn't re-litigated silently.

---

## 6. Licensing organizations: issuance, enforcement, tracking

### 6.1 The model

**Signed offline-verifiable license + server-side activation + periodic heartbeat.**
This is the standard desktop-software pattern adapted to a server product, chosen
because the gateway must run on the org's infra where we control nothing:

- **Offline-verifiable:** the binary checks the license without network access at
  boot (air-gapped orgs must not break).
- **Server-anchored:** activation and heartbeats keep our side authoritative for
  revocation and fleet counts.

### 6.2 License file (Plan L1)

Ed25519-signed JSON (our private key never leaves the control plane; the gateway
embeds only the public key):

```json
{
  "license_id": "lic_01J9...",
  "org_name": "Acme Industries",
  "plan": "pilot",                       // pilot | standard | enterprise
  "features": ["routing", "cache", "compression", "dashboard"],
  "limits": { "max_keys": 50, "max_rpm": 600, "max_spend_month_mc": 5000000000 },
  "valid_from": "2026-10-01T00:00:00Z",
  "valid_to": "2027-10-01T00:00:00Z",
  "activation_policy": "one"             // one | cluster:<n>
}
```

Gateway enforcement points:

- **Boot:** signature + validity window; fail closed with a clear admin-facing error.
- **Periodic (hourly + on 3 AM worker pass):** re-verify window; grace period of
  72 h on heartbeat failure (an org's internet flapping must not stop their
  production traffic — that clause will otherwise be the first support call).
- **Limits:** `max_keys` enforced at key creation (`routes/management.rs` key
  issuance); `max_rpm` folded into the existing rate limiter; `max_spend_month_mc`
  checked in metering (integer comparison, micro-cents — money rule applies).

### 6.3 Control-plane tracking (Plan L2)

Two tables in our cloud DB (never in the org's):

- `licenses` — the issued set: org, plan, features, window, public state
  (`issued | activated | expired | revoked`).
- `license_events` — append-only: `activated` (first heartbeat, with machine
  fingerprint hash), `heartbeat` (hourly: version, rs, err/s — counters only),
  `limit_exceeded`, `revoked`.

Revocation: flip state; the org's next heartbeat receives a `revoked` verdict and
the gateway enters a 72 h wind-down (log warnings + dashboard banner) before
refusing to route — Firm-but-fair: you never want to hard-kill a production
gateway mid-incident, but you also don't want "revoked" to be theoretical.
Renewal: issue a new license file; `./aegis license apply` swaps it live.

### 6.4 Anti-tamper realism

The license check runs in the same binary as everything else; a sufficiently
skilled attacker can patch it out. The layered answer: (a) the check is
signature-based, so patching it is nontrivial patch-not-bypass; (b) heartbeats mean
our side knows the org's normal shape and billing reconciliation catches
under-reported fleets; (c) the real enforcement for the target market is
contractual + the relationship. Build L1/L2, don't chase DRM perfection.

### 6.5 What exists today vs. what this adds

Today there is no licensing code — the office deployment is trust-the-founder.
L1/L2 are new modules (`license/` in the gateway, a tiny control-plane service).
Both need an ADR (new external dependency: an Ed25519 crate; new external service),
plus the fleet heartbeat (F1) which touches the telemetry no-content rule — the ADR
must pin "counters only, never content" as a tested invariant, not a comment.

---

## 7. Sequencing summary

| # | Item | Type | Prereq |
|---|---|---|---|
| M1 | Fingerprint v2 (full-content hashing) | correctness, small | none — do first |
| M2 | Multimodal ingress guards | small | M1 |
| L1+L2 | Licensing: signed file, activation, tracking, enforcement | the gate to charging money | control-plane service (small) |
| F1 | Fleet heartbeat (counters only) | small | L2 |
| S1–S3 | Savings replay harness + capture | sales-critical | none |
| T1–T3 | Telemetry release gate, event catalog, entropy redaction | enterprise-readiness | none |
| F2 | Signed pricing channel to fleet | scale | ADR |
| C1–C2 | Release hardening (strip/LTO) + canaries | ship-with v1.0 | none |
| M3–M4 | Vision token estimates; audio | optional | — |

M1, L1/L2 and S1 are the three that unlock revenue; everything else hardens or
scales. Each adopted item gets an ADR where flagged and a phase entry in
`docs/PHASES.md` before implementation.
