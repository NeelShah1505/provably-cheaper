# Enterprise readiness review

> **Review date:** 2026-08-26 (the review itself) · **Record written:** 2026-11-02 ·
> **Reviewer:** internal (Claude, acting as staff engineer, under the founder's instruction
> to "audit this project as if we are preparing to sell it to large enterprise customers").
>
> **What this is not.** Not an external security audit. Not a SOC 2 attestation — Aegis holds
> no third-party attestation at all; see [`soc2-readiness.md`](soc2-readiness.md). Not a
> penetration test; none has been scheduled. It is one engineer reading the enterprise code
> paths end to end and checking whether the capabilities the pricing table sells could
> actually be reached by a customer. Four of them could not.

This file exists because the review left no record. Its findings are cited in source comments
(`apps/gateway/src/router.rs:117`, `:197`, `:243`, `:281`, each citing "Found in the enterprise
readiness audit") and its fixes shipped, but the report itself lived in a claude.ai artifact
linked from `MEMORY.md`, which was removed from the working tree on 2026-11-02 (D-005). A
diligence reader following [`roadmap.md`](../roadmap.md) row E3 therefore saw an unexplained
`partial` against a product that already ships SSO, SCIM, TOTP and data residency. This is the
missing paper trail, not new work.

---

## 1. Scope

Read end to end: `apps/gateway/src/enterprise/` (SSO, SCIM, TOTP, licensing, residency),
`apps/gateway/src/billing/` (Stripe, invoicing, plan features), the enterprise and billing
handlers in `apps/gateway/src/routes/`, and the route table in
`apps/gateway/src/router.rs`. The question asked of each capability was narrower than
"is it correct" — it was **"can a paying customer reach it without us running SQL on their
behalf"**, because that is the gap unit tests cannot see.

Out of scope: cryptography review (covered in [`security-whitepaper.md`](security-whitepaper.md)),
tenant isolation ([`tenant-isolation.md`](tenant-isolation.md), roadmap E1),
subprocessor and data-flow questions ([`subprocessors.md`](subprocessors.md),
[`data-flow.md`](data-flow.md), [`dpa-template.md`](dpa-template.md)).

## 2. What ships, and how it is gated

SSO, SCIM and the audit-log export are Enterprise-only. TOTP is **not** plan-gated — a stolen
password should not be sufficient on any plan — and residency enforcement runs on every request
regardless of plan, from the region on the organisation record. Where there is a gate, it reads
the **effective plan**: the plan stored on the organisation, raised only by an explicit
`AEGIS_PLAN_FLOOR` (`apps/gateway/src/config.rs:591`). It is never the environment name. That
distinction is engineering rule 7 in [`CLAUDE.md`](../../CLAUDE.md) and was itself an audit
finding (A-006):
`require_plan_feature` used to return `Ok` for every `Dev` and `SelfHosted` deployment, and an
unset `AEGIS_ENV` meant `Dev`, so a cloud deploy missing one variable enforced no plan at all.
It is now enforced through one function — `require_plan_feature`
(`apps/gateway/src/routes/management.rs:79`, 12 call sites) — and `AEGIS_PLAN_FLOOR` and
`AEGIS_DEFAULT_PLAN` above `free` are refused outright when `AEGIS_ENV` is staging or prod
(`apps/gateway/src/config.rs:642`, `:661`), so the process will not start
in a configuration that gives away paid features.

**SSO (OIDC).** `apps/gateway/src/enterprise/sso.rs` validates an assertion: audience, issuer,
expiry with a ±120 s skew allowance (`:27`), single-use replay within a one-hour window (`:33`),
and email-domain pinning so a compromised IdP cannot assert an address outside the domains the
organisation claimed. The redirect dance, OIDC discovery, JWKS fetch and RS256 verification are
in `apps/gateway/src/routes/enterprise.rs` (`sso_start` at `:418`, `sso_callback` at `:504`).
Self-service configuration is `PUT`/`DELETE /api/auth/sso/connection` (`:744`, `:853`), owner or
admin plus Enterprise (`:750`-`:754`). SAML is rejected with a clear error rather than
half-handled. 27 unit tests in `sso.rs` cover the validation and JWKS paths.

**SCIM 2.0.** `apps/gateway/src/enterprise/scim.rs` implements RFC 7644 shapes; the wire layer
is `routes/enterprise.rs` (`ServiceProviderConfig` at `:382`, Users CRUD registered at
`router.rs:263`-`:274`). A `DELETE` deactivates rather than deletes, because usage records are
billing history and an audit question needs the user to still resolve. SCIM authenticates in its
own bearer namespace (`authenticate_scim`, `routes/enterprise.rs:59`) — never a session, never an
API key — and a token is honoured only while its organisation's effective plan still includes
SCIM, so a token outliving a downgrade stops working rather than quietly provisioning on.
Token issuance is `GET`/`POST /api/scim-tokens` and `DELETE /api/scim-tokens/{id}`
(`management.rs:2400`, `:2441`, `:2466`).

**TOTP.** `apps/gateway/src/enterprise/totp.rs`, RFC 6238, ±1 step (`:27`) and constant-time
comparison. Enrol/confirm/disable are `management.rs:569`, `:610`, `:676`, and login refuses a
correct password without a code once `totp_enabled` is set (`management.rs:465`). The secret is
decrypted under every configured master key so a rotation in progress cannot lock an account out
(A-039).

**Data residency.** `apps/gateway/src/enterprise/residency.rs`: each instance knows its own region
(`config.rs:465`, default `eu-central`) and refuses to serve an organisation pinned elsewhere.
Enforced on the inference path at `routes/openai_compat.rs:3017`, `:4927` and
`routes/anthropic_compat.rs:561`. Routing traffic to the right region is Cloudflare's job; this is
the backstop that makes a misrouted request fail loudly instead of processing EU data in us-east.

**Where it is tested.** `apps/gateway/tests/route_surface.rs` asserts the routing table itself —
TOTP (`:58`-`:60`), SCIM tokens (`:127`-`:131`), audit export (`:159`), SCIM 2.0 (`:181`-`:192`)
and SSO (`:198`-`:200`) are all probed for "a route matched". End-to-end against a real database:
`apps/gateway/tests/auth_and_billing.rs:1271` (issue → authenticate a real SCIM call → list
without leaking the hash → revoke → revoking again is a clean 404), `:1363` (configure and
disable SSO), `:1452` and `:1489` (SSO and audit export refuse every plan below Enterprise),
`:1782` (a customer exports their own log), `:1013` (TOTP login end to end).
`apps/gateway/tests/security_regressions.rs:722`, `:790`, `:854` pin A-050.
`apps/gateway/tests/tenant_isolation.rs:968` proves an organisation cannot claim another's SSO
email domain — without that check, `sso_start`'s domain-only lookup would redirect one tenant's
employees into another tenant's identity provider, which is account-takeover-shaped rather than a
UX bug. The application-layer check is `routes/enterprise.rs:789`.

## 3. Billing hooks

**`POST /api/billing/webhook`** (`router.rs:254`, handler `management.rs:5239`) is the only
endpoint in the codebase authenticated by neither a session nor an API key: Stripe can present
neither, so `Stripe-Signature` alone gates it (`management.rs:5254`). Three properties matter:

- **It fails closed.** With `STRIPE_WEBHOOK_SECRET` unset the handler returns 503 before looking
  at the body (`management.rs:5245`-`:5252`), and `verify_signature` fails closed independently.
  An unconfigured secret is never read as "accept everything Stripe-shaped" — which matters
  because the endpoint is a public URL and `checkout.session.completed` is an instruction to
  upgrade a plan.
- **It verifies the raw bytes.** The handler takes `axum::body::Bytes`, never `Json<T>`: parsing
  reformats the body, the signature covers `timestamp.payload`, and re-serialising is exactly the
  mistake that makes people give up and disable verification
  (`apps/gateway/src/billing/stripe.rs:1`-`:17`). The timestamp is checked against a 300 s
  tolerance (`stripe.rs:28`) and comparison is constant-time.
- **It returns 200 for verified-but-unhandled events.** Stripe sends dozens of event types;
  acknowledging one we do not act on tells Stripe to stop retrying into an endpoint with nothing
  to do (`management.rs:5265`-`:5272`). The same applies to a verified event with no matching
  organisation. A failed payment is recorded in the audit log and deliberately does **not**
  downgrade — Stripe retries for days, and an expired card should not cut off production traffic.

Twenty-two unit tests in `stripe.rs` cover the signature path, including secret rotation with
multiple signatures, stale replays, tampered payloads and the fail-closed case.

**Plan features.** `apps/gateway/src/billing/features.rs` is the single source of truth for the
plan/feature mapping: six features over four ordered tiers (`:23`, `:59`, `:82`, `:92`), with
an unrecognised plan name — including the sold-but-not-laddered `"api"` plan — falling to `Free`
because that can only under-grant (`:40`). `GET /api/billing/plan` (`management.rs:4661`)
hands the dashboard the same mapping the server enforces, so the nav never hardcodes it.

**Invoicing.** `apps/gateway/src/billing/invoice.rs` assembles an invoice from `usage_records`,
never from the Redis counters, and independently recomputes the period fee from total savings and
asserts it agrees with the sum of per-request fees (`:141`). See §6 for its wiring status.

## 4. What the review found, and fixed

Four capabilities the pricing table sells were implemented, unit-tested, and **unreachable**.
This is the failure class the review existed to catch: the code compiles, the unit tests pass,
and the endpoint 404s in production.

| Finding | What was actually wrong | What it meant for a customer | Fixed in |
|---|---|---|---|
| SSO could not complete, for two compounding reasons | `sso_start` built an OAuth `redirect_uri` pointing at `/api/auth/sso/callback` — and that route was never registered anywhere in the router, so the IdP's redirect landed on a 404. Tracing it surfaced a second, independent bug: `sso_start` itself was registered at `POST /api/sso/start`, neither the path nor the method its own doc comment and `redirect_uri` assumed. The route-surface test that exists to catch an unregistered handler had encoded the wrong path too, so it asserted the bug's shape instead of catching it | No SSO login could ever succeed, by any route, for any customer — against a feature sold at the Enterprise tier. The callback was not a stub to finish; it did not exist | `7615b8e` (2026-08-26), comment at `router.rs:275`-`:281`, callback at `routes/enterprise.rs:504` |
| SCIM token issuance was unreachable by API | `repo::create_scim_token` existed and was tested; nothing in the management API ever called it | A customer could not turn SCIM on without us running a direct database write on their behalf — so the headline procurement requirement (automatic deprovisioning of leavers) depended on a manual, unauditable step by Aegis staff | `7380c87` (2026-08-26), comment at `router.rs:195`-`:198` |
| The audit-log export had no customer route | `/api/admin/audit` existed but is gated by `is_admin` — a platform-staff flag, not an organisation role — so no customer could ever reach it. The compliance whitepaper's "audit log export (JSONL, SIEM-friendly)" described a capability nothing in the router provided. The admin endpoint was additionally scoped to the wrong organisation for its own stated purpose | A compliance claim already in front of prospects was false. An Enterprise buyer whose SIEM ingestion is a procurement gate would have discovered it during onboarding | `03812be` (2026-08-26), comment at `router.rs:240`-`:244`, handler `management.rs:4550` |
| TOTP could not be turned on | `totp_enabled` and `totp_secret_encrypted` had been on `users` since the initial schema and the RFC 6238 algorithm was always correct, but no repository function read or wrote the secret, there was no enrolment endpoint, and login never checked the column | An account owner who believed 2FA protected them was protected by a password alone — the worst shape of this bug class, because the schema column implied otherwise | `87a3034` (2026-08-26), comment at `router.rs:114`-`:117` |

A later review (`audit-1`, 2026-09-07) found the same pattern in billing: signature verification,
webhook parsing, plan-change decisions and checkout-body construction were all implemented and
tested, and `checkout_session_body()` had exactly one caller — its own unit test. `bd22fe1` wired
both directions, checkout and webhook. Two more plan-gating findings landed afterwards: the audit
export had no `require_plan_feature` call at all, so every plan including Free could export the
full trail (`34f9213`, 2026-09-14), and the three SCIM token endpoints checked role but never plan,
so a Free org's owner could mint a token and provision users (**A-050**, `72259be`, merged
`ea232d7`, 2026-10-25).

## 5. Operator surface

[`../runbooks/enterprise-administration.md`](../runbooks/enterprise-administration.md) is the
operator's map: provisioning a tenant from `/admin/orgs`, the customer admin's path from invite
to "the whole org signs in through us", and what each plan tier actually sees. It is not restated
here. Day-two operations are in [`../runbooks/deploy.md`](../runbooks/deploy.md),
[`../runbooks/master-key-rotation.md`](../runbooks/master-key-rotation.md) and
[`../runbooks/restore.md`](../runbooks/restore.md).

## 6. Limits and open items

Stated plainly, in the same register as [`security-whitepaper.md`](security-whitepaper.md) §12.

- **SSO has never completed against a real identity provider.** Not Okta, not Entra ID / Azure AD,
  not Google. What is proven is the full OIDC authorization-code flow against synthetic tokens:
  state/CSRF verification, code exchange, JWKS discovery and key selection by `kid`, RS256
  verification against throwaway keypairs, and the validation checks above. The handler's own doc
  comment says so (`routes/enterprise.rs:480`-`:488`) and `7615b8e`'s message says so. Nothing in
  this repository, this document, or the whitepaper should be read as production validation.
  **SCIM is in the same position**: its shapes are tested against Okta's and Entra's
  deprovisioning payload formats, but it has never exchanged a real provisioning call.
- **SAML is not implemented.** `enterprise/sso.rs` validates SAML-shaped assertions, but
  `sso_callback` rejects a SAML connection explicitly. A buyer who requires SAML rather than
  OIDC is not served today.
- **Self-hosted licensing is library-only.** `apps/gateway/src/enterprise/license.rs` implements
  offline-verifiable, signed licenses with a 30-day grace period, and is unit-tested — but
  `license::verify` has no call site anywhere in the gateway. `config.rs:463` reads
  `AEGIS_LICENSE_SIGNING_SECRET` and nothing consumes it. Self-hosted plan unlocking is done today
  by `AEGIS_DEFAULT_PLAN` / `AEGIS_PLAN_FLOOR`, not by a license.
- **Invoice assembly is not wired.** `billing::invoice::Invoice::build` has no caller outside its
  own tests; only `subscription_price` is used, at `management.rs:4697`. Invoices are not generated
  or sent by the gateway.
- **The webhook is not in the route-surface test.** `apps/gateway/tests/route_surface.rs` covers
  `/api/billing/plan`, `/credits` and `/referral` (`:161`-`:163`) but neither
  `/api/billing/webhook` nor `/api/billing/checkout` — the exact two routes a previous review
  found unreachable. `PUT`/`DELETE /api/auth/sso/connection` is likewise absent from that list.
- **The live Stripe call is untested.** Request building and response parsing are covered; the
  `.send()` itself is not, because no Stripe account has been available to test against — the same
  line every provider adapter in this codebase draws.
- **A-046 (Low, open).** Qdrant runs with no API key and the client cannot send one; it is bounded
  only by the port being unpublished in `infra/docker-compose.self-hosted.yml`. For a self-hosted
  Enterprise install this is a control the customer's own security review will ask about. Needs
  either the key or an explicit decision record. See [`../audit.md`](../audit.md) A-046.
- **A-034 (Medium, open).** A request killed by the outer 180 s timeout leaks its budget
  reservation and is never metered: the customer is over-blocked and work already paid for goes
  unbilled. Reconciliation repairs the organisation money counter only — not the team, key or user
  keys — and only after the same drift is seen on two runs 24 h apart. See
  [`../audit.md`](../audit.md) A-034.
- **No attestation, no pen test, no restore drill.** Carried from
  [`soc2-readiness.md`](soc2-readiness.md) and the whitepaper's gap table; this review changes
  none of them.
- **One stale cross-reference.** `security-whitepaper.md:81` still says SCIM token management is
  "being brought under the Enterprise gate (audit A-050, in progress)". A-050 is fixed
  (`72259be`); the whitepaper line predates the merge.

Current open-item state is tracked in [`../audit.md`](../audit.md) and the "Current state" section
of [`../progress.md`](../progress.md), which are authoritative over this file if they disagree.
