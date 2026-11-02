# Aegis — Technical Audit

**Date:** 2026-10-24 · **Branch audited:** `claude-overhaul` at `613935d` ("Snapshot before
Claude handoff") · **Auditor:** Claude (Opus 5.5), acting as staff engineer / security
reviewer / due-diligence lead.

**Method.** Read the code paths end to end (not the docs), ran every test suite — including
the database-backed suites against a real, isolated Postgres + Redis, which the project's
own instructions never do — built the dashboard, and traced each of the three core pillars
(routing, caching, compression) through both API surfaces and both streaming modes. Every
finding cites file and line on the audited commit. Line numbers drift as fixes land; the
finding text names the function so it stays findable.

**Status column** is updated as work lands on this branch: `open` → `fixed (commit)` /
`mitigated` / `accepted (reason)`.

---

## 1. Verdict

Aegis is an unusually broad product for its age: a Rust gateway speaking both the OpenAI
and Anthropic wire formats across 16 provider adapters, with metering in integer
micro-cents, budgets with atomic reservations, SSO/SCIM/audit logs, and a 30-page dashboard.
The foundation — Rust/Axum, SQLx with bound parameters everywhere, HttpOnly session cookies,
argon2id, AES-256-GCM for provider keys, org-scoped SQL — is sound.

It is **not production-ready today**, for three reasons:

1. **Five Critical issues** that an enterprise security review would stop on: published
   demo credentials shipped as a migration, self-service signup that grants any paid plan
   for free, production secrets printed into CI logs, and two tenant/user data-leak paths
   in the caching layer.
2. **The three pillars that the product's value claims rest on are unmeasured and, in
   places, harmful.** Routing has no quality measurement of any kind ("success" is HTTP
   200); its modes do not do what they claim. The semantic cache's effective production
   threshold makes false hits likely and serves downgraded answers to callers who asked for
   no downgrade. The compressor silently deletes images and tool blocks, corrupts code
   indentation, and orphans tool results so providers reject the request.
3. **The safety net has holes.** 1,081 tests pass, but 11 database-backed tests fail the
   moment a database is attached; nothing gates the production deploy; there are no
   frontend tests and no evals.

### Scorecard (0–10, audited commit)

| Area | Score | One-line reason |
|------|:-----:|-----------------|
| Product breadth | 8 | Wide, coherent feature set; much of it never verified live |
| Security | 3 | Five Criticals; strong primitives undermined by deployment/config defaults |
| Tenant isolation | 5 | SQL layer is rigorous; cache and embedding paths leak |
| Routing pillar | 3 | Mechanism mis-implements its own modes; zero quality measurement |
| Caching pillar | 3 | Unsafe threshold, no poisoning protection, quality-blind hits |
| Compression pillar | 2 | Destroys multimodal/tool content; breaks code; no budget awareness |
| Reliability | 5 | Retries/breakers exist; several runaway and cross-tenant failure modes |
| Testing | 4 | Large unit suite; DB suites red; no FE tests; no evals |
| CI/CD | 3 | GitHub CI exists but repo deploys from GitLab with no gate; secrets in logs |
| Code quality | 6 | Well-commented; 4–6k-line handler files with heavy duplication |
| B2B readiness | 6 | Orgs/roles/budgets/SSO/SCIM/audit exist; plan enforcement broken |

---

## 2. Findings index

Severity: **Critical** = exploitable now (leak, takeover, revenue bypass, secret exposure) ·
**High** = wrong behaviour with real security, money, or quality impact · **Medium** =
correctness/hardening gap with limited blast radius · **Low** = hygiene.

| ID | Sev | Area | Finding | Status |
|----|-----|------|---------|--------|
| A-001 | Critical | Security | Demo accounts with a published password ship in migration 0019 | fixed (`3901eb4`) |
| A-002 | Critical | Billing | Signup self-grants any plan; default plan `enterprise`; savings share forced to 0 | fixed (`3901eb4`) |
| A-003 | Critical | CI/CD | Production secrets printed into GitLab CI job logs | fixed (ST3; rotation is FA-005) |
| A-004 | Critical | Tenancy | Semantic-cache embedder can use **another org's** BYOK key | fixed (ST4, `f0041d5`) |
| A-005 | Critical | Tenancy | Cache key omits images and Anthropic tool blocks → cross-user answer leakage | fixed (fingerprint v2: length-prefixed over every part, images, tool blocks, tools, tool_choice, response_format; `a005_*`) |
| A-006 | High | Billing | Plan gates disabled in `Dev`/`SelfHosted`; `Dev` is the default for unset `AEGIS_ENV` | fixed (ST5, `f916268`) |
| A-007 | High | Security | Client IP taken from spoofable headers → login/signup throttles bypassable | fixed (ST6; deploy config FA-008) |
| A-008 | High | Security | API keys stored reversibly under the global master key and revealable | fixed (ST7, `7741acd`; FA-009) |
| A-009 | High | Caching | Cache hits ignore routing mode, policy and key allow-lists | fixed (cache v2 admission: an entry serves only the model and scope that produced it; `0 false hits`) |
| A-010 | High | Caching | Effective semantic threshold 0.82; no number/entity guard; ignores tools/schema | fixed (P2, cache v2: salient-token guard gates every hit, key covers tools/schema/params; 0 false hits on the merged path. `legacy` still carries it, D-021) |
| A-011 | High | Caching | No poisoning protection: truncated/refused/fallback answers cached, sliding forever | fixed (cache v2: a hit keeps the stored answer's own TTL, no sliding refresh) |
| A-012 | High | Compression | Multi-part content (images, tool_use/tool_result) flattened to text and lost | fixed (the compressor keeps multi-part content; truncation keeps a user turn carrying an image) |
| A-013 | High | Compression | Indentation destroyed outside ``` fences, including tool output | fixed (whitespace collapsing applies inside text only) |
| A-014 | High | Compression | History truncation orphans tool results → provider 400, no fallback | fixed (a truncated window begins on a user turn, so tool pairs stay valid: 100% in the eval) |
| A-015 | High | Reliability | Streaming refusal/empty gate re-calls the same model until the deadline | fixed (ST8) |
| A-016 | High | Reliability | 30 s per-request timeout applies to the whole stream body | fixed (ST8) |
| A-017 | High | Routing | "Mid" target behaves as a ceiling: balanced ≈ economy; `max_model_tier` acts as a target | fixed (routing v2: a named model is the quality floor; 0 critical downgrades) |
| A-018 | High | Routing | Circuit breaker is per-provider, cross-tenant, and fed by client errors | fixed (P1, routing v2 `HealthBook` keyed by provider + credential scope; client errors never open a circuit. `legacy` still carries it, D-021) |
| A-019 | High | Routing/Billing | Hard budgets not reserved for `auto`; unscoped complex `auto` picks the priciest model | fixed (the budget half: `project_cost` resolves a virtual name through `anchor_model_for`, so a hard money budget holds an `auto` request; `a019_a_virtual_model_projects_at_its_anchor_not_zero`). The legacy router's unscoped virtual anchor is unchanged and reachable only under `AEGIS_ROUTING_STRATEGY=legacy`, logged in `docs/evals/HISTORY.md` |
| A-020 | High | Billing | Savings-share fee charged on *estimated* compression savings | fixed (compression savings are estimates and never enter the savings-share fee; a forced substitution claims none) |
| A-021 | High | Testing | 11 DB-backed integration tests fail against a real database | fixed (ST5, `f916268`) |
| A-022 | High | CI/CD | Production deploy runs with no lint/test/build gate | fixed (ST3; runner validation is FA-006) |
| A-023 | High | Performance | Synchronous Postgres read/write on the hot path (durable cache) | fixed (durable writes and promotions are spawned, not awaited, on the v2 path) |
| A-024 | High | Reliability | Half-open probe slot leaks when a call fails over to the OpenRouter credential | fixed (`ed4a28d`, `4c26b0a`: drop-safe `ProbeClaim`; live LQ-003) |
| A-025 | High | Routing | No routing quality measurement anywhere; the product's core claim is unproven | fixed (P1 + the `apps/eval` harness: train/held-out split, 94.6% ±0.5 with 0 critical downgrades vs legacy 89.5% ±1.7/4.0; graded against the simulated world model, not production traffic) |
| A-026 | Medium | Routing | Plan-tier ceiling bypassable via passthrough, policy pin, and fallback alternates | fixed (the plan-tier ceiling holds for passthrough, pins and every fallback on both strategies) |
| A-027 | Medium | Routing | Bandit is global across tenants, per-replica, volatile, and trained on biased signals | partial (v2 `FeedbackBook` is per-org and learns only from quality signals; still in-memory per-replica and lost on restart) |
| A-028 | Medium | Routing | Classifier is substring keyword matching on the last message; accuracy self-graded | partial (routing decisions use `TaskProfile`, whole-word, weights fitted on a train split and measured on a held-out one; org *policy* complexity bands still use the legacy substring classifier) |
| A-029 | Medium | Registry | Deactivated seed models re-activated; migrations 0022/0023 rewrite prices by `ILIKE` | fixed (`3d24923`, `ed4a28d`, `4c26b0a`: retired rows priced but never routed, discovery no longer re-activates, migrations 0026/0027); remaining catalogue rows: track Q (0028) |
| A-030 | Medium | Compression | "Lossless" JSON minification reorders keys and changes numbers | fixed (v2 `compression::lossless::minify_json` is byte-stable: order, numbers and strings copied verbatim. The legacy pass still re-serialises and keeps the defect under `legacy`, D-021) |
| A-031 | Medium | Privacy | PII redaction runs after cache lookup/embedding, ignores rule conditions, skips multipart | fixed (redaction before every cache tier and embedding, matching rules only, multi-part content, tool-call arguments; verified live LQ-041) |
| A-032 | Medium | Caching | Fingerprint separators are forgeable from user content | fixed (length-prefixed encoding in both key builders: `cache::fingerprint` and `cache::v2::key`, injective by construction) |
| A-033 | Medium | Privacy | Enabling zero-retention purges Redis only; L1, Qdrant, Postgres entries survive | fixed (per-org purge across every tier, cache epoch, zero-retention purge, reported partial failures) |
| A-034 | Medium | Billing | Budget reservation leaks and no usage event when the outer timeout fires | open — the leak and the missing usage event both stand. `Drop` cannot do async work and `Reservation` carries no store handle, so the hold is logged and kept. Scope corrected 2026-11-02: reconciliation does **not** clean up after it — it repairs the organisation money counter only, not the team/key/user money keys nor `token_keys`, and only after the same drift is seen on two runs 24 h apart. The comments that claimed otherwise are fixed. Smallest real fix: give `Reservation` a store handle and spawn the release from `Drop` |
| A-035 | Medium | Security | Dashboard has no Content-Security-Policy and no HSTS | fixed (ST11, `e20ecf4`; FA-010) |
| A-036 | Medium | Caching | Remote embedding model chosen by HashMap order (differs per process) | fixed (ST4, `f0041d5`) |
| A-037 | Medium | Billing | Streaming metering drops cached/cache-write tokens; Anthropic stream reports estimated input | fixed (streamed metering uses provider-reported usage including cached and cache-write tokens) |
| A-038 | Medium | Billing | Cache hits on `auto` requests report $0 saved | fixed (cache-hit savings on a virtual model use the plan's reference model as the baseline) |
| A-039 | Medium | Security | No master-key rotation tooling | fixed (ST7, `7741acd`; runbook) |
| A-040 | Medium | Frontend | `npm run lint` fails: 12 undeclared design tokens render with no colour | fixed (ST11, `e20ecf4`) |
| A-041 | Medium | Testing | No frontend tests at all (unit or E2E) | fixed (10 `node:test` unit suites + 3 Playwright suites driven by `scripts/e2e.sh` against a real gateway; unit suites are CI-gated, Playwright is not yet) |
| A-042 | Medium | Testing | Python "test" scripts always pass / re-implement the engine with different weights | fixed (both scripts removed in `ecaf6f3`; replaced by `apps/eval`, which links the gateway as a library rather than re-implementing it — D-007) |
| A-043 | Medium | Product | Member key visibility: code and test disagree (own-only vs own+shared) | fixed (ST5: own keys only, D-013) |
| A-044 | Medium | Testing | Test fixture creates every org on `enterprise`, so plan gating is never exercised | fixed (ST5, `f916268`) |
| A-045 | Low | Security | Revocation reaches other replicas' in-process key cache only after 60 s | accepted (bounded, documented) |
| A-046 | Low | Infra | Qdrant runs without an API key (internal network only) | open (no `QDRANT__SERVICE__API_KEY` anywhere, and the client cannot send one; bounded only by the port being unpublished. Needs either the key or a decision record) |
| A-047 | Low | Code quality | Virtual model names duplicated in 5 places; `model_aliases` table unused | fixed (one `VIRTUAL_MODEL_NAMES` + `types::is_virtual_model`; the four other sites call it. `a047_every_virtual_name_is_recognised_including_the_one_from_model_str_omits` pins the `speed` divergence that had already appeared) |
| A-048 | Low | Docs | `MEMORY.md` is 300 KB; several ADRs contradict the code | fixed (ADRs carry `Status: superseded in part` lines per `docs/adr/README.md`; `MEMORY.md` retired as the handoff in favour of `docs/progress.md`, D-005) |
| A-050 | High | Billing | SCIM token endpoints are not plan-gated (SCIM is Enterprise) | fixed (`72259be`, merged `ea232d7`) |
| A-051 | High | Billing | Free-tier monthly allowance is checked on non-streaming chat only; streaming and `/v1/messages` bypass it | fixed (enforced on all four inference entry points; pinned by `a051_the_free_tier_allowance_holds_on_every_inference_path`, which asserts 402 and no provider call across both strategies × stream/non-stream) |
| A-052 | Medium | Caching | `/v1/embeddings` ignores the requested model and takes the cheapest non-chat model from a HashMap (can pick a moderation model) | fixed (the requested model is resolved, required to be an embedding model and dispatched as asked; nothing requested falls back to `config.embedding_model`, not the cheapest row. `a052_embeddings_serve_the_requested_model_and_refuse_a_non_embedding_one`, and the existing embeddings test now asserts the forwarded model) |
| A-053 | Medium | Privacy | `AEGIS_SEMANTIC_CACHE_ALLOW_REMOTE_EMBEDDING` defaults to true in code but false in every doc | fixed (default `false`, matching every doc; a new strict `flag()` parser fails the boot on an unrecognised value instead of reading it as enabled. Documented and forwarded in the self-hosted stack; production pins it to `true` explicitly in `.gitlab-ci.yml` so correcting the default did not silently switch the vector tier off. `a053_a_boolean_setting_never_guesses`) |
| A-054 | Medium | Infra | Self-hosted compose does not forward several documented settings (semantic threshold, gRPC URL, durable TTL, max tokens) | fixed (all six settings forwarded, and `QDRANT_URL` was hardcoded too — found by the new drift guard `a054_every_documented_setting_reaches_the_container`, which fails if the env example ever documents a setting the compose file does not pass through) |
| A-055 | Medium | Privacy | The Qdrant gRPC store never purges expired entries | fixed (purge_expired on the Qdrant store; the nightly sweep lists collections once) |
| A-056 | High | Security | Org email settings store `smtp_password` and `resend_api_key` in plaintext JSONB | fixed (ST12/track C) — sealed under the per-tenant HKDF key, and the `Serialize` impl *errors* on an unsealed value so a write cannot regress to plaintext; pre-fix rows are read and sealed in place under a compare-and-swap, and `rotate-master-key --apply` seals any remainder. `OrgEmailSettings` implements neither `Serialize` nor `Deserialize`, its `Debug` prints only `*_set` booleans, and the dashboard API returns `has_password` / `has_api_key`. Pinned by `mod a056_email_secrets` (4 DB-backed tests, verified passing 2026-11-02). Operationally: an org that saved email settings before the fix keeps plaintext on disk until its next read or a `rotate-master-key --apply` run |
| A-057 | Medium | Billing | `AEGIS_DEFAULT_PLAN` above `free` is accepted in staging/prod (every signup would get a paid plan) | fixed (`00bcd53`, merged `ea232d7`) |
| A-058 | Low | Frontend | `/compress` demo calls `http://localhost:8080` in production (now also refused by CSP) | fixed (the page uses the shared `getApiUrl()`, and `NEXT_PUBLIC_AEGIS_API_URL` is a required build arg in the self-hosted compose; pinned by `lib/api.test.mjs` and `lib/security-headers.test.mjs`) |
| A-059 | Critical | Frontend | Dashboard on Next 15.5.23: unauthenticated RCE in image optimisation (AVIF/SVG), cache poisoning, DoS advisories | fixed (Next 15.5.28, D-019) |
| A-049 | High | Metering/Routing | Token estimator counts Anthropic `tool_use`/`tool_result` blocks and images as zero | fixed (token estimation counts tool calls, tool blocks and images, and charges binary like an image rather than as text) |

---

## 3. Critical findings

### A-001 — Demo accounts with a published password ship in a migration

- **Evidence:** `apps/gateway/migrations/0019_seed_demo_rbac_users.sql` inserts 10
  email-verified users across four orgs (Free, Pro, Team, **Enterprise**) with one argon2id
  hash; the file's header comment states the plaintext password. Migrations run on every
  deployment (`sqlx::migrate!` at startup), so every instance, including the office server,
  carries them. The login page's demo buttons were removed in `eb60f73`; the accounts were
  not.
- **Impact:** Anyone who has seen this repo (or guesses) can sign in as the owner of an
  Enterprise org on any deployment and use its keys, budgets and audit trail.
- **Fix:** New migration that disables those logins (null the hash, kill sessions) without
  deleting any data; move demo seeding to an explicit, dev-only script. Founder must apply
  the SQL in `founder-actions.md` FA-002 to live instances before the next deploy.

### A-002 — Signup self-grants any plan

- **Evidence:** `routes/management.rs` `signup` (~L331-336) accepts `plan` from the request
  body and only checks it is one of `free|pro|team|enterprise`; `config.rs` (~L237-239)
  defaults `default_org_plan` to `"enterprise"`; `db/repo.rs` `create_org_with_owner`
  (~L665) hardcodes `savings_share_bp = 0`.
- **Impact:** Every self-serve signup is an Enterprise org for free, and no org created this
  way ever pays the savings share the business model is built on. Plan-gated features
  (SSO, SCIM, audit export, durable/semantic cache) are open to everyone.
- **Fix:** Cloud signups always start on `free`; paid plans only via billing (Stripe
  webhook) or platform admin; `savings_share_bp` always from
  `money::savings_share_basis_points(plan)`. Self-hosted deployments get their plan from
  `AEGIS_DEFAULT_PLAN` / the license, explicitly (FA-003).

### A-003 — Production secrets printed into CI logs

- **Evidence:** `.gitlab-ci.yml`, step `cat infra/self-hosted.env` (added in `c5068ae` /
  `a4772d0`), after writing `DATABASE_URL`, `AEGIS_MASTER_KEY`, `REDIS_PASSWORD`,
  `SMTP_PASSWORD`, `RESEND_API_KEY`, `AEGIS_LICENSE_KEY` into that file.
- **Impact:** Anyone with pipeline-log access can read the database password and the master
  key that decrypts every stored provider credential.
- **Fix:** Remove the step (print variable *names* with values redacted if a check is
  wanted). Founder rotates every value and erases the logs (FA-005).

### A-004 — The semantic cache may embed one org's prompts with another org's key

- **Evidence:** `cache/embed.rs` (~L92-102): the `ProviderEmbedder` BYOK fallback selects
  `encrypted_key FROM provider_credentials WHERE provider = $1 … LIMIT 1` with no `org_id`
  predicate. The remote embedder is on by default
  (`config.rs` ~L306, `semantic_cache_allow_remote_embedding`).
- **Impact:** Org A's system prompt and latest user message are sent to an embedding API
  under org B's account: org B is billed for it, and org A's content lands in org B's
  provider logs. A direct breach of the tenant-isolation rule (CLAUDE.md rule 6).
- **Fix:** Embedding credentials come only from the deployment's own pool or the
  requesting org's own BYOK key — never another org's; local ONNX embeddings preferred.

### A-005 — Cache key omits images and tool blocks → users served each other's answers

- **Evidence:** `cache/fingerprint.rs` (~L74) hashes `text_content()`, which
  (`types.rs` `Content::as_text`, ~L50-59) keeps only parts with a `text` field. Images,
  Anthropic `tool_use` / `tool_result` blocks (stored raw by
  `routes/anthropic_compat.rs` `normalize`, ~L83-100) never reach the hash. The semantic
  layer embeds only the system prompt plus the **last** user message
  (`cache/semantic.rs` ~L201-209).
- **Impact:** Within an org, user B asking "what does this show?" about B's screenshot can
  receive the cached answer about user A's screenshot; B's "summarize the key risks" after
  pasting B's document can be served A's summary of A's document. For agent traffic
  (Claude Code, which is tool_result-heavy) this is the common case, not the edge case.
- **Fix:** Cache key v2 over the canonical serialisation of *every* content part
  (images by content hash), tools, schema, sampling params and routing mode; the semantic
  layer only matches when the preceding conversation context is byte-identical.

---

## 4. High findings

**A-006 — Plan gates off in `Dev` and `SelfHosted`.** `routes/management.rs`
`require_plan_feature` (~L83-87) returns `Ok(())` for both environments, and
`Environment::parse` (`config.rs` ~L64-71) maps an unset or unknown `AEGIS_ENV` to `Dev`.
A cloud deployment that forgets the variable has no plan enforcement (and a development
master key). It is also why the plan-gating integration tests fail: the test config is
`Dev`. *Fix:* plan enforcement independent of environment; self-hosted feature unlock comes
from the plan/licence explicitly.

**A-007 — Spoofable client IP.** `routes/management.rs` `client_ip` (~L721-729) trusts
`cf-connecting-ip` / the first `x-forwarded-for` hop from any client. The login (20/min) and
signup (10/min) throttles are therefore per-*header*, not per-client; with no proxy, every
client shares the `"unknown"` bucket. *Fix:* use the socket peer address; honour forwarded
headers only from configured trusted proxy CIDRs.

**A-008 — Reversible API keys.** Migration `0018` adds `api_keys.encrypted_key`;
`create_key` (~L869) encrypts every new key with the **global** master key and
`reveal_key` (~L947-976) decrypts it for admins or the assignee. This contradicts
MASTER_BUILD Part 9 #1 ("SHA-256 stored, shown once"), lets an admin act as a member, and
turns a database + master-key compromise into full API-key exposure. *Fix:* off by default
behind an org setting; when on, per-tenant HKDF key; always audit-logged.

**A-009 — Quality-blind cache hits.** The cache is consulted before policy and routing
(`openai_compat.rs` `execute_with_headroom`, fingerprint ~L662, policy ~L859). The key
holds the *requested* model but not the routing mode, so an answer that `economy` mode
downgraded to a cheap model is served to a later `passthrough` caller who asked for no
downgrade; policy `deny`/`pin` rules and per-key `allowed_models` are never evaluated on a
hit.

**A-010 — Semantic false hits.** Effective production threshold for General/Language is
0.82 (`config.rs` ~L301 default 0.80, clamped up by `semantic.rs` `adaptive_threshold`
~L508-515), with no check that numbers, entities or direction agree. "convert 5 USD to
EUR" / "convert 5 EUR to USD" and "15% of 200" / "15% of 300" are the canonical failures.
`SemanticContext::admits` (~L96-118) checks temperature/top_p/max_tokens but not tools,
`response_format`, stop or seed. Measured in the cache eval (§7.2).

**A-011 — No poisoning protection.** Any successful provider response is stored
(`openai_compat.rs` ~L1007, ~L1049) whatever its `finish_reason` (length, content_filter)
or emptiness, including fallback-served answers; `cache/streaming.rs` (~L131) defaults a
missing finish reason to `"stop"`, caching a cut-off stream as complete. Semantic TTL
slides on every hit with no absolute maximum, and the refresh re-upserts the *query's*
vector, so an entry drifts toward each new paraphrase (`semantic.rs` ~L564-572).

**A-012 / A-013 / A-014 — The compressor damages requests.** `engine/compressor.rs`:
`collapse_whitespace` (~L362-425), `minify_json_blocks` (~L494-514) and
`reference_duplicate_blocks` (~L531-553) flatten `Content::Parts` to text, deleting images,
`tool_use`/`tool_result` blocks and `cache_control` (every Anthropic array is multi-part).
Whitespace collapsing squashes leading indentation outside ``` fences, including tool
outputs carrying Python/YAML/Makefiles. `truncate_history` (~L430-471) keeps the last 20
messages by count, which can start the window on a tool result whose call was dropped; the
provider returns 400 and a 400 aborts the fallback chain (`openai_compat.rs` ~L1258).

**A-015 — Runaway streaming retry.** In `open_stream_with_fallback`
(`openai_compat.rs` ~L1428-1483) the refusal and empty-stream `continue` statements sit in
the inner loop, re-opening the *same* model without counting an attempt; each re-open is a
billable call, bounded only by the 180 s deadline.

**A-016 — Streams cut at 30 s.** The per-request reqwest `.timeout()`
(`providers/openai.rs` ~L267, `providers/mod.rs` ~L153) covers the whole body, so any
non-reasoning stream longer than `AEGIS_PROVIDER_TIMEOUT_SECS` (30) is truncated.

**A-017 — Routing modes do not do what they say.** `select_at_tier`
(`engine/router.rs` ~L654-707) filters `tier <= target` and takes the cheapest, so a
"Mid" target serves Cheap models: balanced ≈ economy for medium requests, and
quality-simple ≈ balanced-simple. Policy `max_model_tier` is used as a *target*
(~L313-314), so `max_model_tier: mid` sends even complex requests to the cheapest model.
Tests assert only `<=` (~L2112, ~L2227).

**A-018 — Cross-tenant circuit breaker.** `engine/fallback.rs` `ProviderHealth` is keyed by
provider only and counts caller 400s (`openai_compat.rs` ~L1245, ~L1519) and one org's bad
BYOK key (401) or own 429s; five such errors open the circuit for every tenant on that
replica.

**A-019 — Budget and baseline holes around `auto`.** `middleware/budget.rs` `project_cost`
(~L831-833) returns zero for virtual models, so hard budgets reserve nothing for `auto`
traffic under concurrency. Unscoped complex `auto` anchors on the highest-tier,
highest-price model (`router.rs` ~L195-200, e.g. a $10/$50 per Mtok model) while the
savings baseline uses `gpt-4o` (`pricing.rs` ~L409-423): overspend reported as zero savings.

**A-020 — Fee on estimates.** Non-streaming savings add the chars/4-estimated
`tokens_saved` to the provider-reported input tokens (`openai_compat.rs` ~L954-972) and the
savings-share fee is charged on the result (`metering/savings.rs` ~L46-68). This
contradicts `types.rs` ("billing always uses the token counts the provider reports") and
the "financial-grade" principle.

**A-021 — DB tests red.** With `AEGIS_TEST_DATABASE_URL` set, `auth_and_billing` fails 7/39
and `membership_budgets` 4/9. Root causes: A-002/A-006 (plan gating), a test passing a
price (29_900) as basis points (`tests/membership_budgets.rs` ~L417), and A-043.

**A-022 — Ungated deploy.** `.gitlab-ci.yml` builds and deploys `main` to production with no
lint, test or build check; `.github/workflows/ci.yml` only runs on a GitHub remote the
team does not deploy from.

**A-023 — Postgres on the hot path.** Durable-cache read on every exact miss and an
awaited upsert on every L1/Redis hit (`openai_compat.rs` ~L500-536, ~L671-687), against
MASTER_BUILD Principle 1 ("nothing in the hot path may do synchronous I/O to PostgreSQL").

**A-024 — Probe-slot leak.** `ProviderHealth::try_probe` (`fallback.rs` ~L260-268) marks
a half-open provider as probing; when the call then switches to the OpenRouter credential
(`openai_compat.rs` ~L1187-1204), success/failure is recorded against `openrouter`, so the
original provider stays half-open-and-probing forever and is skipped while the router still
treats it as available.

**A-025 — Nothing measures routing quality.** There is no eval set, no holdout, no judge;
the bandit records `success = true` for every HTTP 200 (`openai_compat.rs` ~L1068-1075).
"Routes to the cheapest model that preserves quality" is asserted, never measured.

---

## 5. Medium and Low findings

- **A-026** Plan ceiling bypass: passthrough hint/policy passthrough skip it
  (`router.rs` ~L245-255, ~L289-291); `pin_model` skips allow-list/capability/health
  (~L292-305); fallback alternates ignore it (`openai_compat.rs` ~L1572).
- **A-027** Bandit: global across orgs, in-memory per replica, lost on restart
  (`lib.rs` ~L81); unobserved arms score ∞ and override price/health ordering
  (`bandit.rs` ~L150-153); regret marks a "downgrade" whenever raw strings differ
  (`gpt-4o` vs `openai/gpt-4o`).
- **A-028** Classifier: substring keywords on the last user message only
  (`classifier.rs` ~L269-289) — `"rust"` matches "trust", `" and "` counts as multi-step;
  V2 weights are dead code; trained and evaluated on the same 100 fixtures.
- **A-029** `load_pricing` filters `is_active` and is then unioned with the seed, so a model
  deactivated in the DB is re-added as active (`main.rs` ~L135-139); migration 0023
  rewrites prices of every `%opus%` / `%embed%` row in place.
- **A-030** `minify_json_blocks` re-serialises through `serde_json` without
  `preserve_order`/`arbitrary_precision`: key order and number precision change.
- **A-031** PII redaction (`openai_compat.rs` ~L862-869) runs after the cache lookup and
  embedding (unredacted text is hashed and embedded), picks the first rule with
  `redact_pii` regardless of its `when` clause, and skips multi-part content
  (`engine/pii.rs` ~L161).
- **A-032** Fingerprint separators `\x1f`/`\x1e` (`fingerprint.rs` ~L73-85) can appear in
  user content, so two different conversations can hash identically.
- **A-033** Turning zero-retention on purges Redis only (`management.rs` ~L1269-1274);
  L1, Qdrant and Postgres cache rows survive and are served again if it is turned off.
- **A-034** When the 180 s `TimeoutLayer` fires the handler is dropped: the budget
  reservation is not released (`budget.rs` ~L438-451 only logs) and no usage record is
  written (a request that cost money goes unmetered).
- **A-035** `apps/web/next.config.ts` sets nosniff/frame/referrer headers but no CSP and no
  HSTS.
- **A-036** `ProviderEmbedder` picks the first non-chat model from a `HashMap`
  (`embed.rs` ~L125): the embedding model — and therefore the vector space — can differ
  between replicas and restarts, and TTS/whisper/moderation models qualify.
- **A-037** Streaming metering keeps only input/output tokens (`openai_compat.rs`
  ~L2385-2393); the Anthropic stream's `message_start` reports the chars/4 estimate as
  `input_tokens` (`anthropic_compat.rs` ~L824).
- **A-038** Cache-hit savings use `baseline_of(requested_model)`, which is zero for
  `auto` (`pricing.rs` ~L378-385), while misses use `anchor_model_for_scoped`.
- **A-039** No key versioning or rotation path in `crypto.rs`: a leaked master key (see
  A-003) cannot be rotated without re-entering every credential.
- **A-040** `npm run lint` fails: 12 references to undeclared tokens
  (`--color-negative`, `--color-positive-surface`, …) in `settings/page.tsx`,
  `team/page.tsx`, `team/[id]/page.tsx` render with no colour; one hook-deps warning
  (`policies/page.tsx` ~L152).
- **A-041** `apps/web` has no unit, component or browser tests.
- **A-042** `scripts/test_smart_routing.py` never compares `expected_tier` and always logs
  PASS (~L158-219); `scripts/test_smart_routing_and_compression.py` re-implements the
  classifier with different weights.
- **A-043** `repo::list_api_keys_for_member` (~L1223-1243) returns only keys assigned to
  the member (commit `7e56b24`, "member key isolation") while
  `tests/auth_and_billing.rs` (~L2180-2215) and the handler comment (~L781) say members also
  see shared project keys.
- **A-044** `tests/common/mod.rs` `create_org` (~L118-124) creates every test org on
  `enterprise` (commit `2f66682`), so no test exercises Free/Pro/Team gating by default.
- **A-045** (Low, accepted) Revocation clears the local LRU and Redis; other replicas' LRU
  may honour a revoked key for up to `KEY_CACHE_TTL` = 60 s (`auth.rs` ~L37).
- **A-046** (Low) Qdrant has no API key in `infra/docker-compose.self-hosted.yml`; it is
  reachable only on the internal Docker network.
- **A-047** (Low) Virtual model names (`auto|balanced|quality|economy|speed|cheap`) are
  listed separately in `router.rs`, `fallback.rs`, `pricing.rs` (twice) and `types.rs`;
  the `model_aliases` table is never read.
- **A-049** (High) `NormalizedRequest::estimated_input_tokens` (`types.rs` ~L220-229)
  counts only `text` fields via `Content::as_text`, so Anthropic `tool_use` input,
  `tool_result` content and images contribute **zero** tokens. Measured in the compression
  eval: identical conversations estimate ~3× smaller in Anthropic shape than OpenAI shape.
  The estimate feeds context-window checks, budget reservations and the classifier, so
  Claude Code traffic (tool_result-heavy) is under-reserved and can be routed to a model
  whose window it does not fit.
- **A-048** (Low) `MEMORY.md` (300 KB) is too large to serve as a handoff; ADR-0011 and the
  code disagree on cache temperature cut-off (0.7 vs 0.85) and threshold (0.95 vs 0.80).

---

## 6. Areas without blocking findings

- **SQL injection:** none found. Every query uses SQLx bind parameters; no `format!`-built
  SQL exists in `apps/gateway/src`.
- **Tenant scoping in SQL:** a sweep of every `repo.rs` query on tenant tables found org
  scoping either in the predicate or enforced by the caller before the call
  (`team_belongs_to_org` precedes every team-membership mutation).
- **Session handling:** HttpOnly, `SameSite=Lax`, `Secure` outside development
  (`auth.rs` ~L392-416); combined with strict-origin CORS and JSON-only bodies, CSRF risk is
  low.
- **Dashboard secrets:** no tokens in `localStorage`, no `dangerouslySetInnerHTML`, only
  URLs in `NEXT_PUBLIC_*`.
- **Login/signup throttling exists** (per IP) — undermined only by A-007.
- **Self-hosted compose:** internal services are `expose`d, not published; published ports
  default to `127.0.0.1`; Redis requires a password.

---

## 7. Deep audit of the three pillars

Full maps (call order, every constant, every line) were produced during the audit and are
summarised here; the before/after designs live in `docs/ai-architecture.md`, the
measurements in `docs/evals/`.

### 7.1 Routing (top priority)

**How it works today.** `Classifier::classify` (V1 heuristic, 12 lexical/structural
features of the *last user message*) → band simple/medium/complex → `RoutingHint` maps band
to a target tier (Complex → never substitute) → `select_at_tier` picks the cheapest
candidate at or below the target among configured, allow-listed, capable, non-open-circuit
models, re-ranked by a health/latency price penalty, a 25% domain-preference band, and a
UCB1 bandit → `FallbackChain` = selected + up to two cheaper-first alternates on other
providers + requested model → `call_with_retries` (2 retries, 100/400 ms).

**What is good and worth keeping:** the passthrough escape hatch; "complex is never
downgraded" enforced by control flow; capability filtering (tools, vision, context
window); routing explanations on every response; deterministic, sub-millisecond execution.

**Weaknesses:** quality is proxied entirely by a four-value tier label (several labels are
wrong: `zai/glm-4.5-x` "frontier", `qwen-max` "frontier" with a 32k context); the mode
ladder is broken (A-017); no task-type model; no cascade or escalation on a weak answer; no
per-org objectives beyond the mode; health is cross-tenant and crude (A-018, A-024);
learning is global, volatile and trained on biased signals (A-027); no shadow/A-B; no
quality measurement (A-025); plan-ceiling bypasses (A-026); budget/baseline holes (A-019).

### 7.2 Semantic caching

**How it works today.** Exact tiers L1 (in-process, 5 min) → Redis (24 h) → Postgres
durable (30 d sliding, non-free plans) keyed by SHA-256 over org + requested model + message
*text* + sampling params; then a semantic tier (Qdrant collection per org, bge-small or a
remote embedding API) over system + last user message, top-1 match at a domain-adjusted
threshold, admitted if the requested model and temperature/top_p/max_tokens match.

**Good and worth keeping:** tenant namespace per org at every tier; per-tenant encryption
of durable entries; the DB constraint that cache hits cost $0; streaming replay of cached
answers.

**Weaknesses:** two leak paths (A-004, A-005); unsafe threshold and no salient-token guard
(A-010); quality-blind hits (A-009); no poisoning protection (A-011); keys differ between
streaming and non-streaming paths because streaming hashes the *compressed* request;
mostly missing invalidation (A-033); Postgres on the hot path (A-023); hit-rate metrics
skipped on streaming misses; no false-hit measurement.

### 7.3 Context compression

**How it works today.** Nine passes in `compress()`: dedupe identical system messages,
strip ANSI and progress-bar noise from tool output, drop blank tool descriptions, minify
whole-message JSON, replace a later verbatim copy of a ≥400-char block with a pointer, trim
the middle of tool results older than six messages, collapse whitespace, and above 40
messages or ~32k estimated tokens keep only the last 20 non-system messages.

**Good and worth keeping:** the idea of lossless-first techniques; fence awareness (though
incomplete); the explicit "history truncated" marker; the zero-retention bypass.

**Weaknesses:** destructive on multi-part content, code indentation and tool pairing
(A-012/13/14); no structured state — the original task and constraints are the first thing
truncation drops; no importance scoring or retrieval; not aware of the routed model's
context window or price; the sliding window and stale-trimming rewrite the prompt prefix
every turn, destroying provider prompt-cache discounts (75–90%) — often costing more than
the compression saves; chars/4 token counting; savings billed on estimates (A-020);
several passes never fire on Anthropic-shaped traffic because tool results arrive as user
messages with multi-part content.

---

## 8. Cross-cutting observations for due diligence

- **Docs are ahead of the code.** Several documents describe behaviour that is not what
  the code does (thresholds, defaults, cache gating). The rebuild treats the code and the
  eval results as the source of truth and corrects the docs.
- **Two product identities collide.** A multi-tenant SaaS with plan gating, and a
  single-company self-hosted install where everyone gets everything. Recent changes made
  the second work by switching the first off. The fix is explicit: plan from billing in
  cloud mode; plan from licence/config in self-hosted mode; never inferred from the
  environment name.
- **Verification culture is strong in intent, weak in mechanics.** The project's own
  verification commands skip every database test silently; this audit's first run against a
  real database found 11 failures. The `scripts/test-integration.sh` added on this branch
  makes the real run the default.

---

## 9. Findings added during stabilisation (2026-10-24)

Found by the fix agents and their reviewers while working on ST4–ST11; each was out of
the fixing task's scope and is tracked here so it is not lost.

- **A-050** (High) `create_scim_token`, `list_scim_tokens`, `revoke_scim_token` in
  `routes/management.rs` have no plan gate although `billing/features.rs` puts SCIM under
  Enterprise.
- **A-051** (High) `budget::check_free_tier_allowance` is called only from
  `openai_compat::execute_with_headroom`; streaming chat and Anthropic `/v1/messages` never
  call it, so a Free org can exceed its monthly allowance by streaming.
- **A-052** (Medium) The customer-facing `/v1/embeddings` handler uses
  `PricingTable::cheapest_embedding_model()` (non-chat, minimum input price, HashMap order);
  migration 0023 prices moderation models at 0, so requests can go to a moderation model.
- **A-053** (Medium) `Config::from_env` reads `AEGIS_SEMANTIC_CACHE_ALLOW_REMOTE_EMBEDDING`
  with `unwrap_or(true)`; the field doc, `.env.example` and `semantic_lookup_worth_it` say the
  default is false. This is why A-004 was live by default.
- **A-054** (Medium) `infra/docker-compose.self-hosted.yml` forwards only the variables its
  `environment:` block names; `AEGIS_SEMANTIC_THRESHOLD`, `QDRANT_GRPC_URL`,
  `AEGIS_DURABLE_CACHE_TTL_DAYS` and `AEGIS_MAX_TOKENS_PER_REQUEST` are documented in
  `self-hosted.env.example` but never reach the container.
- **A-055** (Medium) `QdrantGrpcVectorStore` has no `purge_expired`, so with `QDRANT_GRPC_URL`
  set semantic entries are never physically removed (related to A-033).
- **A-056** (High) `repo::OrgEmailSettings` stores `smtp_password` and `resend_api_key` in
  `organizations.settings->'email'` as plaintext; they are not encrypted under the master
  or tenant key and therefore also escape the rotation tool.
- **A-057** (Medium) `AEGIS_DEFAULT_PLAN` above `free` is accepted when `AEGIS_ENV` is
  staging or prod; a misconfigured cloud deploy would give every signup a paid plan.
- **A-058** (Low) `app/(marketing)/compress/page.tsx` calls `NEXT_PUBLIC_AEGIS_GATEWAY_URL ??
  "http://localhost:8080"`; that variable is set nowhere.
