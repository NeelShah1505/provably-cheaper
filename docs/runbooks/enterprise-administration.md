# Enterprise Administration — the flow, end to end

> How Aegis provisions an Enterprise tenant, how that tenant's own admin takes it from
> "just provisioned" to "the whole org signs in through us," and what every plan tier
> actually sees. Written because the pricing table has sold SSO/SCIM/audit/residency
> since Part 2 of `MASTER_BUILD.md`, and until this document's companion commit, half of
> it had no way to actually be configured — not from the dashboard, not from the API,
> only a direct database write. See `docs/adr/README.md`'s neighbourhood for the code;
> this is the operator's map of it.

---

## 1. The two sides of "the flow"

**Our side** — provisioning a tenant, staff-only, already built (`session 16`):
`/admin/orgs` → create tenant → set plan `enterprise` → an owner-invite email/link goes
out. See `docs/runbooks/launch.md` for the general shape; nothing about Enterprise
provisioning is different at this step.

**Their side** — the org's own admin, from "I got an email" to "everyone in the company
signs in through Aegis SSO." This is the flow that had no page to run on until now.

```
┌─────────────────────────────────────────────────────────────────────────┐
│ 1. Aegis staff provisions the tenant, plan = enterprise                  │
│    /admin/orgs → Create tenant → owner email → invite link generated     │
└──────────────────────────────┬────────────────────────────────────────────┘
                                 ▼
┌─────────────────────────────────────────────────────────────────────────┐
│ 2. The customer's owner accepts the invite, sets a password              │
│    /join?token=... → sets password → lands on /dashboard                 │
└──────────────────────────────┬────────────────────────────────────────────┘
                                 ▼
┌─────────────────────────────────────────────────────────────────────────┐
│ 3. First login: the onboarding tour fires automatically                  │
│    (owner/admin, Team or Enterprise plan, onboarding_completed_at unset) │
│    Five or six stops depending on plan — the sixth, "Security &          │
│    Compliance," only shows for Enterprise and now points at a real page. │
└──────────────────────────────┬────────────────────────────────────────────┘
                                 ▼
┌─────────────────────────────────────────────────────────────────────────┐
│ 4. Ordinary setup: projects, budgets, policies, a first API key          │
│    /team → create projects, name leads   /budgets → caps   /keys → issue │
│    (Identical to Team — nothing here is Enterprise-specific.)            │
└──────────────────────────────┬────────────────────────────────────────────┘
                                 ▼
┌─────────────────────────────────────────────────────────────────────────┐
│ 5. Security & Compliance — the Enterprise-only step                      │
│    /security                                                             │
│    a. Connect SSO: issuer + client ID + client secret + email domain,   │
│       from the org's own OIDC app registration (Entra ID, Okta, etc.)   │
│    b. Generate a SCIM token, paste it into the identity provider's       │
│       SCIM configuration screen alongside the SCIM base URL shown        │
│    c. (Optional, ongoing) Review the audit log; export JSONL for a SIEM │
└──────────────────────────────┬────────────────────────────────────────────┘
                                 ▼
┌─────────────────────────────────────────────────────────────────────────┐
│ 6. Steady state: the org signs in via SSO, is provisioned via SCIM       │
│    Login page → "Sign in with single sign-on" → identity provider →      │
│    /api/auth/sso/callback → session cookie, same as a password login     │
│    A new hire added at the IdP → SCIM POST /scim/v2/Users → an Aegis     │
│    account exists before their first login. A departure removed at the  │
│    IdP → SCIM DELETE → access gone immediately, no manual step.          │
└─────────────────────────────────────────────────────────────────────────┘
```

Step 5 is genuinely optional in the sense that Aegis works without it — password login,
manual member invites, everything Team already offers — but it is the entire reason a
company chose Enterprise over Team, so it is the step a customer-success handoff should
walk through live, not leave to be self-discovered.

---

## 2. What's actually on `/security`, and why each piece is shaped the way it is

| Card | What it does | Why |
|---|---|---|
| **Getting set up** | A two-item checklist, shown only until both are done | Neither SSO nor SCIM has an obvious "you're done" moment otherwise — the card disappears the moment either is configured, one at a time, not both-or-nothing |
| **Single sign-on** | Configure/reconfigure/disable one OIDC connection | `PUT`, not `POST`+`PATCH` — a connection is a singleton per org (`UNIQUE (org_id, protocol)`), so "set it" and "change it" are the same call |
| **SCIM provisioning** | Issue/revoke bearer tokens for the org's IdP | The plaintext token is shown exactly once, the same discipline an API key follows |
| **Data residency** | Read-only region display | Not a toggle on purpose — moving a live tenant's data is a migration, not a setting |
| **Audit log** | Last 20 entries + full JSONL export | Two separate endpoints (`GET /api/audit-log` for the viewer, `GET /api/audit-log.jsonl` for the file) rather than one with a format flag, so the download's `Content-Disposition` header never has to become conditional |

### The domain-ownership check most SSO implementations skip

`sso_start` resolves "sign in with SSO" from an email address alone — `WHERE
LOWER(email_domain) = LOWER($1)`, no `org_id`. Nothing on the schema stops two tenants
from both configuring `acme.com`; only the write path does
(`repo::sso_domain_claimed_by_another_org`, checked before every save). Skipping this
check is the exact shape of bug that would let one company's employees get silently
routed into a different company's identity provider — tested explicitly in
`tests/tenant_isolation.rs::an_organisation_cannot_claim_another_organisations_sso_email_domain`.

---

## 3. What each plan tier actually sees — the dashboard is not one dashboard

Every gated capability in `billing::features::Feature` maps to exactly one dashboard
page enforcing it, confirmed by audit this session (`grep -rl UpgradeRequired
app/(dashboard)`):

| Plan | Nav sections visible | What's new versus the tier below |
|---|---|---|
| **Free** | Overview, Requests, Keys, Models, Billing, Settings | The baseline: shared models, no BYOK, no team |
| **Pro** | + Providers, Savings & ROI | Bring-your-own-key, the savings/ROI breakdown |
| **Team** | + Budgets, Policies, Projects & People | Multi-seat org features — inviting a second person at all is gated here, not just a capability an existing member gets |
| **Enterprise** | + Security & Compliance | SSO, SCIM, audit log, data residency |

A page below its plan's minimum renders `UpgradeRequired`, not a 404 or a blank nav slot
— the customer sees exactly what they'd get by upgrading and a direct link to `/billing`,
rather than wondering whether the feature exists at all. This is enforced twice,
independently: the nav hides the link (UX), and every write endpoint calls
`require_plan_feature` (the actual gate — a direct API call from a Free-plan org still
gets a `403 plan_restricted`, nav or no nav).

**Found and fixed this session**: `audit_log_export` and the org's own `/keys` listing
both had zero plan gate at all — any plan, Free included, could pull the full audit
trail. `require_reader` (checked: is this person allowed to read *anything* in the org)
is a different question from `require_plan_feature` (checked: does the org's
*subscription* include this at all) — the two are independent, and this endpoint had
only the first. Both new audit endpoints (`GET /api/audit-log`, `GET
/api/audit-log.jsonl`) now check both, proven by
`tests/auth_and_billing.rs::audit_log_access_is_gated_on_the_enterprise_plan`.

---

## 4. Honest gaps — what this flow does not yet cover

1. **SAML is not implemented.** The schema is ready (`protocol`, `metadata_xml`,
   `certificate` all exist on `sso_connections`), and `sso_callback`'s own doc comment
   states SAML is explicitly out of scope for the current OIDC implementation. An
   Enterprise prospect whose IdP only speaks SAML (older ADFS deployments, some legacy
   Okta configurations) cannot self-serve SSO today.
2. **The OIDC flow has never been run against a real identity provider.** The full
   authorization-code flow — state/CSRF, code exchange, key discovery, signature
   verification, replay detection — is implemented and unit-tested against synthetic
   assertions, but "does a real Entra ID or Okta tenant complete this successfully" is
   unverified, same caveat `sso_callback`'s own doc comment already carries.
3. **No self-service region migration.** The Security page deliberately shows region as
   read-only rather than pretending a support-mediated data migration is a dashboard
   toggle — correct, but it means there is genuinely no self-service path here, only
   "contact your account team."
4. **The audit-log viewer shows the last 20 entries with no pagination controls in the
   UI** — the backend supports `limit`/`offset` (`GET /api/audit-log`), the frontend
   client function accepts them, but the page itself doesn't yet expose a "load more."
   For anything beyond a quick recent-activity check, the JSONL export is the real tool.
5. **Not verified against real infrastructure.** Docker has been unavailable on this
   machine since session 13 — every claim above is proven by unit tests, a handler-level
   integration test suite that compiles and skips without a database (and passes in CI,
   which provisions one), and a live browser session against a throwaway mock. None of
   it has run against a real Postgres.
