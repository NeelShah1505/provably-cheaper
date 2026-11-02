# Tenant isolation: the boundary, and the evidence for it

**Status: implemented and tested in code. No external audit, no penetration test.**

This is the written record behind roadmap row E1 ([`../roadmap.md:78`](../roadmap.md)). A
diligence reader who asks "prove tenant isolation" should be able to read this page and
then check every claim in it against a cited file and line, without being handed a list of
test names. Where the verification does not reach, §6 says so.

Companion documents: [`security-whitepaper.md`](security-whitepaper.md) §4 for the summary
a security reviewer reads first, [`../rbac.md`](../rbac.md) for *who inside* an
organisation may do what, [`data-flow.md`](data-flow.md) for what data exists at all, and
[`../audit.md`](../audit.md) for every finding with its status.

## 1. What the boundary is

[`CLAUDE.md:90-93`](../../CLAUDE.md) states the rule the codebase is built to:

> **Tenant isolation is the company-ending boundary.** Every DB query is scoped by
> `org_id`. So is every cache key, embedding credential, vector collection, memory and log
> line. Any cross-tenant or cross-user leak is a Critical finding.

It is company-ending rather than merely serious because of what Aegis holds: it sits in the
data path for prompts and completions, and it stores each customer's own provider API keys.
One leak is simultaneously a disclosure of a customer's most sensitive content, a disclosure
of a credential that bills *their* provider account, and the end of any reason for a second
customer to trust the product.

Both axes count as Critical: **cross-tenant** (organisation A reaching organisation B) and
**cross-user** (one employee reaching another's personal request or spend). A-005 was the
second kind.

## 2. Where it is enforced

**Database.** Every tenant-scoped function in `apps/gateway/src/db/repo.rs` takes `org_id`
and names it in the predicate; a row id is never sufficient on its own. The pattern is
uniform — `WHERE id = $1 AND org_id = $2`
([`repo.rs:1798`](../../apps/gateway/src/db/repo.rs) API keys,
[`:2134`](../../apps/gateway/src/db/repo.rs) provider credentials,
[`:3415`](../../apps/gateway/src/db/repo.rs) audit log) — and user-facing org resolution
goes further, joining membership rather than trusting the org id (`find_org_for_user`,
[`:812`](../../apps/gateway/src/db/repo.rs)). Two deliberate exceptions are named as such
in their doc comments and unreachable from a customer route: `find_org` for the
authenticated hot path ([`:835`](../../apps/gateway/src/db/repo.rs)) and
`list_audit_logs_all_orgs` for staff tooling
([`:3441`](../../apps/gateway/src/db/repo.rs)), which exists as a separate function
precisely so the customer-facing one keeps a compile-time guarantee.

**Cache keys, all tiers.** The v2 key hashes `org_id` first, then an invalidation epoch,
then the scope — `Org` or `User(id)` — before any request content
([`cache/v2/key.rs:137-153`](../../apps/gateway/src/cache/v2/key.rs)). Every field is
length-prefixed, so the encoding is injective by construction and no byte sequence inside
user content can impersonate a field boundary (A-032). Two tenants sending byte-identical
prompts get different keys, and a request the admission rules judge *personal* is scoped to
its end user or not cached at all
([`cache/v2/rules.rs:166-172`](../../apps/gateway/src/cache/v2/rules.rs)). The durable
Postgres tier is keyed on `(org_id, fingerprint)`, its rows encrypted under the
organisation's own HKDF-derived key.

**Vector collections.** Each organisation gets its own Qdrant collection, named
`aegis_cache_<org id>_<model slug>_<dims>_<digest>`
([`cache/semantic.rs:328`](../../apps/gateway/src/cache/semantic.rs)). A search is a search
of one collection, so cross-tenant comparison is not a filter that could be forgotten — it
is absent from the query. Org ids are fixed-width hex, so one organisation's prefix can
never begin another's name
([`:394`](../../apps/gateway/src/cache/semantic.rs)). The gRPC store takes `org_id` on
every operation and resolves the collection the same way
([`cache/qdrant_grpc.rs:105`, `:122`, `:164`](../../apps/gateway/src/cache/qdrant_grpc.rs)).

**Provider and embedding credentials.** A request goes out on the deployment's pooled key
or the requesting organisation's own BYOK key, never another organisation's — the fix for
A-004, the one place this has actually gone wrong. Provider health and reachability marks
are keyed per credential scope, `byok:<org id>` or `pool`
([`engine/reachability.rs:423`](../../apps/gateway/src/engine/reachability.rs)), so one
tenant's failing key cannot take a model away from everyone.

**Counters.** Rate-limit windows (`aegis:rl:org:<org id>`,
[`middleware/rate_limit.rs:59`](../../apps/gateway/src/middleware/rate_limit.rs)), spend
counters and the per-region spend counter all carry the org id. The region counter's own
comment states why: `region:eu-central` as a key would aggregate every tenant in the region
into one number ([`metering/usage.rs:634`](../../apps/gateway/src/metering/usage.rs)).

**Logs.** Structured log fields carry `org_id` for attribution, and `telemetry.rs::redact`
strips credential and PII shapes from every log line, error payload and trace span, with a
startup self-check that halts the process if redaction is broken
([`security-whitepaper.md`](security-whitepaper.md) §6). What a log line does *not* carry is
message content.

**Enterprise surfaces.** SCIM tokens live in their own table in their own bearer namespace;
a token resolves to exactly one `org_id`, and listing or revoking one is org-scoped
([`repo.rs:3978`, `:3993`](../../apps/gateway/src/db/repo.rs)). SSO is the one lookup that
*cannot* carry an org id — `sso_start` resolves a connection from an email domain alone — so
domain ownership is enforced in the application layer before a row is written.

## 3. How it is verified

37 tests, grouped by what they exercise. Every one of them runs in `cargo test
--workspace`; those marked DB-backed skip when no test database is configured and run in CI
and under `scripts/test-integration.sh`.

**The suite that attempts real cross-tenant access** —
[`apps/gateway/tests/tenant_isolation.rs`](../../apps/gateway/tests/tenant_isolation.rs),
15 DB-backed tests. Each creates two genuinely separate organisations and has one try to
reach the other through the same repository functions the handlers call, so a handler that
bypassed the repository would not be covered by a source-reading check alone (`:1-10`).

| Line | Proves |
|---|---|
| `:18` | Knowing another org's exact API key id returns nothing. |
| `:47` | Nor can that key be revoked — the denial-of-service direction of the same bug. |
| `:79` | Another org's provider credential can be neither read nor deleted. |
| `:119` | Usage summaries and the request log never show another tenant's traffic. |
| `:190` | A non-member does not resolve an organisation even with a valid org id. |
| `:222` | Teams, budgets and policies: list, delete and rename are all org-scoped. |
| `:332` | Leading one project confers no authority over another in the same org. |
| `:410` | A team-scoped budget does not apply to a sibling team. |
| `:466` | A user-scoped budget resolves for one person only. |
| `:550` | One employee's usage summary excludes a colleague's spend. |
| `:649` | The two analytics aggregates stay inside one org, against a second org's live data. |
| `:791` | Per-member attribution crosses neither tenant nor person, and drops nothing. |
| `:968` | A second org cannot claim a domain the first already owns for SSO. |
| `:1055` | One org's provider listing never hides a model from another — catalogue, `/v1/models` or routing. |
| `:1226` | `POST /v1/feedback` on another org's request id answers 404 and does not name the model that served it. |

**The other 22**, by layer. `durable_cache.rs` and `security_regressions.rs` tests are
DB-backed; the `src/` ones are unit tests.

| Layer | Where | Proves |
|---|---|---|
| Durable cache | [`durable_cache.rs:114`](../../apps/gateway/tests/durable_cache.rs) | Org B never reads org A's promoted entry *with an identical fingerprint*. |
| Durable cache | [`durable_cache.rs:145`](../../apps/gateway/tests/durable_cache.rs) | A zero-retention org is never promoted at all (0 rows). |
| Cache key | [`cache/v2/key.rs:292`](../../apps/gateway/src/cache/v2/key.rs) | A different org id, epoch or user scope each produces a different key. |
| Cache scope | [`cache/v2/rules.rs:223`](../../apps/gateway/src/cache/v2/rules.rs) | A personal request is user-scoped or refused the cache. |
| Cache key | [`cache/fingerprint.rs:521`, `:543`, `:578`, `:605`](../../apps/gateway/src/cache/fingerprint.rs) | Four `a005_*` tests: images, tool blocks, field boundaries and Anthropic-only params all change the key. |
| Cross-user, end to end | [`security_regressions.rs:8266`](../../apps/gateway/tests/security_regressions.rs) | Two users asking one question about different images get their own answers. |
| Cross-user, end to end | [`security_regressions.rs:8302`](../../apps/gateway/tests/security_regressions.rs) | Two agent turns differing only in a `tool_result` are not served each other's. |
| Embedding credentials | [`security_regressions.rs:983`](../../apps/gateway/tests/security_regressions.rs) | An org with no key of its own gets no remote embedding; its prompt never goes on another org's key. |
| Embedding credentials | [`security_regressions.rs:1036`](../../apps/gateway/tests/security_regressions.rs) | With several orgs holding keys, each embeds on its own. |
| Model discovery | [`security_regressions.rs:6819`](../../apps/gateway/tests/security_regressions.rs) | A model another tenant's key discovered — an OpenAI fine-tune named after that org — is not in this tenant's catalogue. |
| Provider errors | [`security_regressions.rs:7537`](../../apps/gateway/tests/security_regressions.rs) | A 400 echoing `model_not_found` from one pooled tenant marks nothing for another. |
| Provider errors | [`security_regressions.rs:7757`](../../apps/gateway/tests/security_regressions.rs) | A 404 on a tenant's own key marks only that tenant. |
| Per-tenant secrets | [`mod a056_email_secrets`](../../apps/gateway/tests/security_regressions.rs) `:2765`, `:2902`, `:2998`, `:3079` | SMTP/Resend secrets sealed under the org's own tenant key and never returned; an org that never saved settings writes nothing; pre-fix plaintext is sealed in place; `rotate-master-key --apply` seals the remainder and a re-run is a no-op. |
| Per-tenant secrets | [`security_regressions.rs:1284`](../../apps/gateway/tests/security_regressions.rs) | Opt-in API-key reveal uses the tenant key and is always audited. |
| Counters | [`middleware/budget.rs:1431`](../../apps/gateway/src/middleware/budget.rs) | One org's regional spend does not block another's. |
| SQL, structurally | [`repo.rs:5105`](../../apps/gateway/src/db/repo.rs) | `every_tenant_scoped_query_names_org_id` reads `repo.rs` as source text and fails if a named tenant-scoped function does not filter on `org_id`. Limits in §6. |

**Live confirmation under concurrency.** The 2026-10-29 load test against production
observed cache sharing inside one organisation at 1500 concurrent requests — key A primes,
key B gets an exact hit ([`../qa/2026-10-29-load/report.md:22`](../qa/2026-10-29-load/report.md)).
Accounting was exact over 100 unique requests, no lost or double writes.

## 4. It gates every release

[`.gitlab-ci.yml`](../../.gitlab-ci.yml) has two stages, `check` then `PROD_deploy`
(`:19-20`). `gateway_checks` (`:34`) runs `cargo fmt --all --check`, `cargo clippy
--workspace --all-targets -- -D warnings` and `cargo test --workspace --locked
--no-fail-fast` (`:94`) inside a container with a disposable Postgres and Redis attached
(`AEGIS_TEST_DATABASE_URL`, `:86`), so the DB-backed tests above actually execute rather
than skip. `PROD_deploy` (`:135-136`) is in the later stage, so a failing job stops the
pipeline before anything reaches production — the fix for A-022. A cross-tenant regression
cannot be deployed without first turning the gate off.

## 5. What went wrong before, and what pins it now

Isolation here is not a design that has never been tested against reality. It is a design
that has failed twice and been rebuilt. Full detail in [`../audit.md`](../audit.md).

| Finding | What went wrong | Status and what pins it |
|---|---|---|
| **A-004** (Critical) | The semantic-cache embedder's BYOK fallback selected `encrypted_key FROM provider_credentials WHERE provider = $1 … LIMIT 1` with no `org_id` predicate: org A's system prompt and last user message were sent to an embedding API on org B's key — B billed, A's content in B's provider logs. Remote embedding was on by default. | fixed. Pinned by the two `a004_*` tests (`:983`, `:1036`). Remote embedding now also defaults off (A-053). |
| **A-005** (Critical) | The cache key hashed text parts only, so images and Anthropic `tool_use`/`tool_result` blocks never reached it. Two users of the *same* organisation asking "what does this show?" about different screenshots shared one entry — the common case, not the edge case, for agent traffic. | fixed. Key v2 covers every content part, images by digest, plus tools, schema and sampling params, and scopes personal requests to their user. Pinned by 4 unit tests in `fingerprint.rs` and 2 end-to-end (`:8266`, `:8302`). |
| **A-032** (Medium) | Fingerprint fields were joined with `\x1f`/`\x1e` separators that user content can contain, so two different conversations could hash identically. | fixed. Length-prefixed encoding in both key builders, injective by construction. |
| **A-036** (Medium) | The embedding model was picked by `HashMap` order, so the vector space differed per replica and restart; same-dimension model switches compared vectors from different spaces with no error at all. | fixed. One collection per org *and* embedding model *and* dimension; the pre-A-036 collection is never searched again. |
| **A-056** (High) | Org email settings stored `smtp_password` and `resend_api_key` as plaintext JSONB: a database read exposed them. | fixed. Sealed under the per-tenant HKDF key; the `Serialize` impl *errors* on an unsealed value, so a write cannot regress. Pinned by `mod a056_email_secrets`. Pre-fix rows stay plaintext on disk until their next read or a `rotate-master-key --apply` run. |
| **A-018** (High) | The provider circuit breaker was shared across tenants and fed by callers' own errors, so one tenant's bad requests could open a circuit for everyone. | fixed on the v2 path. Health keyed per provider + credential scope; client errors never open a circuit. The `legacy` strategy still carries the defect (D-021). |
| **A-033** (Medium) | Enabling zero-retention purged Redis only; L1, Qdrant and Postgres entries survived and were served again if it was turned off. | fixed. Per-org purge across every tier, with a cache epoch and reported partial failures. |

## 6. Limits of this verification

Read this section as carefully as §3. Each item is something a reviewer would otherwise
find on their own.

**"Memory" in roadmap row E1 has no referent.** There is no memory subsystem in
`apps/gateway/src` — no file matches `*memor*`, and every occurrence of "memory" in the
source means RAM (the in-process `MemoryStore`, the L1 LRU, `MemoryVectorStore`). The
nearest thing is the compressor's extractive state block
([`engine/compression/state.rs`](../../apps/gateway/src/engine/compression/state.rs)),
built from the turns of the request being compressed and persisted nowhere, per-org or
otherwise. Nothing about conversational memory was verified here, because there is nothing
to verify. Read the row as cache + database + vector + credential isolation.

**Tested versus reasoned.** §3 is tested. §2 is partly reasoned from reading the code: that
*every* query is org-scoped rests on the structural check plus the suite, not on exhaustive
enumeration of a 5,181-line file. And the structural check at `repo.rs:5105` is weaker than
its name suggests — it iterates a **hardcoded list of 24 function names** and asserts each
body mentions `org_id = $` (or a membership predicate, or the cache upsert's unique tuple).
A newly added tenant-scoped function is *not* automatically covered; someone has to add it
to that list. It is a tripwire on the queries it names, not a proof about the file.

**No external validation.** No penetration test, no external security audit, and no SOC 2,
ISO 27001 or HIPAA attestation ([`README.md`](README.md),
[`soc2-readiness.md`](soc2-readiness.md)). Everything here is our own code and our own
tests. A buyer who needs third-party assurance of this boundary does not have it yet.

**The live confirmation is narrower than it reads.** The 2026-10-29 report's "a different
org would miss" is reasoned, not measured: what was observed live was two keys *within one
organisation* sharing a hit. The cross-org miss is covered by tests, not by that run.

**SSO and SCIM were never tested against a real identity provider.** `tenant_isolation.rs:968`
proves the domain-ownership check and the database lookup. It does not prove an OIDC or SAML
login end to end, which no test has exercised against a real IdP
([`security-whitepaper.md`](security-whitepaper.md) §3, §10).

**Open and partial findings a reader of this page should know about:**

- **A-027** (Medium, *partial*). Routing's `FeedbackBook` is per-organisation, and an
  explicit rating or a re-ask moves only the rating tenant's own scope. But each
  organisation's estimate is shrunk toward a deployment-wide prior, by design, so that a
  small tenant benefits from everyone's evidence
  ([`engine/routing/feedback.rs:26-32`, `:98-106`](../../apps/gateway/src/engine/routing/feedback.rs)).
  That prior is fed only by observations no tenant can manufacture — an output check that
  ran — and the per-tenant offset is bounded, so it is not a channel a tenant can push data
  through. It is still shared state across tenants and should be described that way, not as
  "per-org and therefore isolated". Separately, the book is in-memory per replica and lost
  on restart: that is the part of A-027 still open.
- **A-046** (Low, *open*). Qdrant runs with no API key: `QDRANT__SERVICE__API_KEY` is set
  nowhere and the client cannot send one. Isolation between tenants' vectors is by
  collection, which holds for everything going through the gateway — but anything that can
  reach the Qdrant port directly can read every collection, so the control bounding this is
  network reachability (an unpublished port on an internal Docker network), not
  authentication. Needs either the key or a recorded decision.
- **A-034** (Medium, *open*). When the outer 180 s timeout fires, the budget reservation
  leaks and no usage record is written. Not a cross-tenant leak — it is confined to the
  organisation whose request timed out — but that organisation's own counters can drift, and
  reconciliation repairs only the org-level money counter.
- **A-045** (Low, *accepted*). A revoked API key may be honoured by another replica's
  in-process cache for up to 60 s. A revocation delay, bounded and documented, not a
  cross-tenant path.

## 7. If you find a leak

Email `security@aegis.dev`. A cross-tenant or cross-user leak is a Critical finding by
definition, and by `CLAUDE.md:90-93` the fix ships with a regression test in
[`security_regressions.rs`](../../apps/gateway/tests/security_regressions.rs) named after
the finding. That is the mechanism by which this page gets longer rather than quieter.
