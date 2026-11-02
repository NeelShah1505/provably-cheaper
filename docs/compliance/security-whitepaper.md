# Aegis security whitepaper

**Version 1.0 · Status: pre-certification**

Every control described here is implemented and covered by a test unless the section says
otherwise. Sections marked **Designed, not proven** describe intent; do not present them to
a customer as controls.

---

## 1. What Aegis is, in security terms

Aegis sits between a customer's application and their LLM providers. A request arrives with
an Aegis API key, is authenticated, checked against limits, possibly served from cache,
routed to a model, forwarded to a provider, and returned. That places Aegis in the data
path for prompts and completions — the most sensitive data most customers have.

The design consequence: **the safest thing Aegis can do with content is not keep it.** By
default it does not.

## 2. Data classification

| Class | Examples | Stored? | Encrypted at rest |
|---|---|---|---|
| Content | Prompts, completions, embeddings input | **Yes, in the exact-match cache, by default** — see below | **No** |
| Credentials | Provider API keys | Yes | AES-256-GCM, per-tenant key |
| Authenticators | Aegis API keys, passwords, TOTP secrets | Hash only | SHA-256 (keys), argon2id (passwords) |
| Metadata | Token counts, costs, model names, latency, routing reasons | Yes | Database-level |
| Identity | Email, name, org membership | Yes | Database-level |

Token counts and costs are metadata, not content. A usage record can tell you a request
used 4,120 input tokens and cost $0.031; it cannot tell you what was asked.

**Correction — an earlier version of this document claimed `content_capture` gates
whether content is stored. That was wrong, and was caught by an internal audit rather
than by a customer, which is not good enough but is the honest sequence of events.** The
schema has two flags: `zero_retention` and `content_capture`. Only `zero_retention` gates
anything at runtime — `cache/fingerprint.rs::cacheability()` checks it, and it alone,
before allowing a request into the exact-match cache. `content_capture` is read and
written by the API but consulted by no code path; the encrypted, per-tenant-keyed
`captured_content` table its own migration comment describes is never written to by
anything in the codebase today. Concretely:

- The **exact-match cache** stores the full prompt and completion as **plaintext JSON in
  Redis** (`cache/exact.rs`), with no application-level encryption — unlike provider
  credentials, which are AES-256-GCM encrypted before they ever reach storage. This is
  **on by default** for every organisation, for up to the configured TTL (24 hours by
  default), for the sole purpose of serving a byte-identical repeat request without
  paying a provider again.
- Setting `zero_retention: true` on an organisation is what actually removes content from
  this path — confirmed by `cache/fingerprint.rs`, not by the flag's name alone.
- `content_capture` should be treated as **not implemented** until this is corrected in
  code: either wire it to the table it was designed for, or remove the flag and the claim
  entirely rather than leave a control in the schema that does nothing.

Until the code is fixed, tell a customer the accurate thing: **content lives in Redis in
plaintext for any organisation that has not set `zero_retention`, for up to the cache TTL.
Set `zero_retention` if this is not acceptable.**

## 3. Authentication and authorisation

**API keys.** Generated with a CSPRNG using base62 rejection sampling — not modulo
reduction, which biases the output distribution (`crypto.rs::generate_api_key`). Stored as
a SHA-256 hash for authentication; lookup is constant-time (`crypto.rs::secure_compare`),
so response timing does not leak how much of a guessed key was correct. By default the
plaintext is shown once at creation and not recoverable. An organisation may opt in to
key reveal (`allow_key_reveal`, off by default): a recoverable copy is then encrypted with
that organisation's HKDF-derived key, only the person a key is assigned to may reveal it
(owners and admins only unassigned keys), every reveal is written to the audit log before
the key is returned, and turning the setting off deletes every stored copy (audit A-008).

**Dashboard sessions.** HTTP-only, `SameSite=Lax`, `Secure` cookies. No token ever reaches
JavaScript, which removes session theft from the consequences of an XSS. Sign-in and
sign-up are throttled per client address, taken from the TCP peer and from forwarding
headers only when they come from a configured trusted proxy (`AEGIS_TRUSTED_PROXIES`;
IPv6 clients are throttled per /64; audit A-007).

**Plans and features.** Feature gates read one effective plan — the billed plan, raised
only by an explicit `AEGIS_PLAN_FLOOR` that cloud deployments are not allowed to set. Self-
service signup always starts on Free; paid plans come only from billing or a platform admin
(audit A-002, A-006). SCIM token management is behind the Enterprise gate (audit A-050,
fixed in `72259be`): every SCIM endpoint answers 403 to a plan below Enterprise, pinned by
`a050_scim_endpoints_answer_403_to_every_plan_below_enterprise`.

**Passwords.** argon2id with parameters set for interactive login. Never logged, never
returned.

**Two-factor.** TOTP (RFC 6238) with a replay window (`enterprise/totp.rs`).

**SSO.** OIDC and SAML assertion validation checks audience, issuer, expiry, and replay
(`enterprise/sso.rs`). **Designed, not proven:** never tested against a real identity
provider.

**SCIM.** RFC 7644 user provisioning and deprovisioning (`enterprise/scim.rs`,
`routes/enterprise.rs`). SCIM tokens live in their own table with their own bearer
namespace — a SCIM token can deprovision every member of an organisation, so it is
deliberately not an ordinary API key. Deprovisioning revokes every API key the removed user
created, because removing a membership while leaving their keys live is exactly the access
a departed employee should lose first.

## 4. Tenant isolation

This is the control that matters most, and it is enforced structurally.

- Every tenant-scoped repository function takes `org_id` and filters on it. There is no
  "get by id" that omits it.
- `db::repo::every_tenant_scoped_query_names_org_id` reads the repository's own source and
  fails if a tenant query is added without an `org_id` predicate. Convention is not relied
  on; the build enforces it.
- `apps/gateway/tests/tenant_isolation.rs` attempts real cross-tenant reads against a live
  database and requires each to fail.
- Cache keys hash `org_id`, so two tenants sending byte-identical prompts get different
  keys. Semantic-cache vectors live in per-organisation collections, separated again by
  embedding model and dimension, and an organisation's prompts are embedded only with the
  deployment's own key or that organisation's own key — never another organisation's
  (audit A-004, fixed). The audit also found that the cache key ignored images and tool
  blocks, so two *users of the same organisation* could receive each other's answers about
  different screenshots or documents (A-005); the rebuilt cache keys every content part and
  scopes personal requests to their user, and ships with the v2 request pipeline.
- Rate limit, budget, and spend counters are all keyed by tenant. A regional spend counter
  keyed by region alone would aggregate every tenant in that region — that specific mistake
  has a test against it.

## 5. Credential handling

Provider credentials are encrypted with AES-256-GCM under `AEGIS_MASTER_KEY`. Durable cache
entries, captured content and opt-in API-key copies are encrypted with per-organisation keys
derived from it via HKDF, so one tenant's derived key yields nothing about another's.
Ciphertext is stored in a column marked non-serialisable in Rust, meaning it cannot be
returned through an API response even by an accidental `SELECT *` reaching a JSON encoder.

`AEGIS_MASTER_KEY` is supplied by the environment and never written to disk by the
application. It can be rotated without re-entering credentials: the new key encrypts, the
old one is supplied as `AEGIS_MASTER_KEY_PREVIOUS` for decryption, and `aegis-gateway
rotate-master-key --apply` re-encrypts every protected column in resumable batches
(`docs/runbooks/master-key-rotation.md`, audit A-039). Losing every copy of the key renders
stored credentials unreadable; this is intended — a recovery path for us is a recovery path
for an attacker.

## 6. Logging, Redaction, and Data Loss Prevention (DLP)

No secret or sensitive PII is ever logged or leaked to external LLM providers without explicit policy consent. This is not a coding guideline — it is a tested, multi-layered security system.

### Telemetry & Log Sanitization (`telemetry.rs`)
`telemetry.rs::redact` continuously filters all application logs, error payloads, and OpenTelemetry trace spans against comprehensive credential and PII patterns:
- **National Identifiers**: Indian UIDAI Aadhaar numbers, PAN cards, Indian Driving Licenses, Voter IDs (EPIC), and US Social Security Numbers (SSN).
- **Travel Credentials**: Indian and International Passport numbers.
- **Contact Details**: Indian 10-digit mobile numbers (+91 prefix), international E.164 phone formats, and RFC 5322 email addresses.
- **Financial Data**: 16-digit credit/debit card numbers (Visa, Mastercard, RuPay, Amex), CVVs, Indian IFSC codes, and IBANs.
- **Developer & Cloud Credentials**: OpenAI keys (`sk-`), Anthropic keys (`sk-ant-`), AWS Access Keys (`AKIA...`), GitHub PATs (`ghp_...`, `github_pat_...`), Slack tokens (`xoxb-...`), JWT tokens, and generic Bearer credentials.

The application runs a **self-check at startup** (`init()`) that asserts redaction successfully neutralizes sensitive patterns before serving any traffic. If redaction is compromised, the process halts immediately rather than quietly writing secrets into Loki or Datadog. Because of this, `RUST_LOG=debug` is safe to enable in production.

### Inbound Prompt DLP Shield (`engine::pii`)
For enterprise compliance (e.g. GDPR, DPDP Act 2023, HIPAA, PCI-DSS), organisations can enforce routing policies with `redact_pii: true`. The gateway inspects prompt messages across both OpenAI-compatible and Anthropic-compatible endpoints, replacing sensitive entities with typed redaction tokens (e.g., `[REDACTED:AADHAAR]`, `[REDACTED:PAN]`, `[REDACTED:CARD]`, `[REDACTED:PHONE]`, `[REDACTED:EMAIL]`) before dispatching payloads to external AI model providers.

Redaction runs before every cache tier and again after compression, applies only the
policy rules whose conditions match, and covers text and multi-part content, tool results, and
`/v1/embeddings` input (audit A-031, fixed).

Sixteen compiled rules cover twelve typed classes — `AADHAAR`, `PAN`, `PASSPORT`, `SSN`,
`PHONE`, `EMAIL`, `CARD`, `CVV`, `DL`, `VOTER_ID`, `IFSC` — plus a bare `[REDACTED]` for
credential shapes: JWTs, AWS access key ids, GitHub personal access tokens and Slack tokens.

**Tool-call arguments are redacted** (this document previously said they were not; that was
corrected on 2026-10-27). An assistant turn's `tool_calls[].function.arguments` is redacted on
the OpenAI surface, and an Anthropic `tool_use.input` is redacted after normalisation into the
same field — both pinned by tests in `engine::pii`
(`an_anthropic_tool_use_input_is_redacted_after_normalize` and its OpenAI-surface sibling).

**Known limit (LQ-025, open):** the detectors are pattern-based, so they find *structured*
identifiers. They do not find free-form secrets with no fixed shape — a password written in
prose, an internal hostname or URL, digits spaced or written in non-ASCII numerals, or a value
that has been base64-encoded first. Hardening is written and under review on a separate track
and is not in this release. State this plainly in a security review: Aegis removes identifiers
it can recognise, and is not a substitute for not pasting secrets into a prompt.

## 7. Transport and network

- TLS required in production; the configuration validator refuses to start a
  production-like environment with an `http://` app URL.
- HSTS, `X-Content-Type-Options`, `X-Frame-Options: DENY`, `Referrer-Policy`, and a
  restrictive `Permissions-Policy` on every response (`middleware/security_headers.rs`).
- The dashboard sends a Content-Security-Policy with a fresh nonce on every page: only
  scripts it rendered itself run (no `'unsafe-inline'` or `'unsafe-eval'` scripts), the
  browser may connect only to the dashboard and the gateway, and it cannot be framed. It
  also sends HSTS when its configured URL is https (`apps/web/middleware.ts`,
  `apps/web/lib/security-headers.ts`).
- CORS is scoped to the configured dashboard origin, with credentials allowed only there.
- Request bodies are capped before parsing, so an oversized body is rejected without being
  read into memory.

## 8. Availability and failure behaviour

The failure modes are chosen deliberately, and they are not all "fail closed":

- **Budget check fails open.** If Redis is unreachable, spend reads as zero and the request
  proceeds. During an outage of *our* infrastructure we would rather serve traffic and
  reconcile afterwards than reject paying customers. Exposure is bounded by outage duration
  and surfaced by the reconciliation worker.
- **Licence validation fails open.** An expired or unreachable licence degrades to a
  warning. A licensing problem must never be an outage.
- **Provider circuit breakers fail over.** Today a provider's circuit opens after five
  consecutive failures for 30 seconds. The audit found that this breaker was shared across
  tenants and fed by callers' own errors (A-018); the v2 pipeline keys health per
  credential and counts only provider-side failures, with expiring half-open probes.
- **Routing is quality-floored.** The v2 router (shipping with the v2 pipeline) never
  serves a critical request — explicit, or detected from medical, legal, financial,
  security, durability or live-incident language — below the quality of the model the
  caller asked for without flagging the response `x-aegis-degraded`, and never replaces a
  named model with one more than a mode-specific margin less able. Measured results are in
  `docs/ai-architecture.md`.

## 9. Data residency

An organisation can pin itself to a region. Each gateway instance knows its own region and
refuses to serve an organisation pinned elsewhere (`enterprise/residency.rs`). Geographic
routing is a load-balancer concern; this module is the backstop that makes a misrouted
request fail loudly rather than quietly process data in the wrong jurisdiction.

## 10. Known gaps

Stated plainly, because a security reviewer will find these anyway and it is better they
find them here.

| Gap | Impact | Status |
|---|---|---|
| No SOC 2 / ISO 27001 attestation | Blocks regulated buyers | See `soc2-readiness.md` |
| No penetration test | Unknown unknowns | Not scheduled |
| SSO/SCIM never tested against a real IdP | Enterprise onboarding may fail | Shapes tested; integration unproven |
| Backups never restored | Restore path unproven | Runbook + script exist; drill not run |
| No formal incident response exercise | Response time unknown | Runbooks exist |
| Load test: run, but from one client | Behaviour under sustained or multi-region load unknown | Run 2026-10-29 against production: 1,500 concurrent cache hits and 300 concurrent misses, 0 errors, gateway overhead flat ~8 ms. The single client machine was what capped the test. `docs/qa/2026-10-29-load/report.md` |
| Production secrets were printed in CI job logs before the fix (audit A-003) | Anyone with log access could read the master key and database password | Printing removed; rotation and log erasure are an operator action |
| Seeded demo accounts shipped in a migration (A-001) | Account takeover on deployments that have not applied the fix | Disabled by migration 0024 on next deploy; manual SQL until then |
| Org email settings stored SMTP / Resend secrets in plaintext (A-056) | A database read exposed them | **Fixed.** Sealed under the per-tenant key, and the serialiser refuses an unsealed value, so a write cannot regress. Rows written before the fix are sealed on next read or by `rotate-master-key --apply`; until then they remain plaintext on disk |
| Qdrant runs without an API key (A-046) | Reachable only on the internal network | Open |
| Tool-call arguments not redacted (LQ-025) | PII in tool-call arguments reaches the provider | See §6; fix not in this release |
| New CI gate never run on the production runner | Deploy gate unproven | Operator action |

The full list, with evidence and status for every finding, is `docs/audit.md`.

## 11. Reporting a vulnerability

Email `security@aegis.dev`. We will acknowledge within two business days. Please do not
open a public issue.
