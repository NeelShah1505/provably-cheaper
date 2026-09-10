# Access Control in Aegis — the hierarchy, and where it is enforced

> Every rule below is enforced **server-side**, in the gateway. The dashboard hides
> controls a caller may not use, but hiding is a courtesy, not a control: a direct API
> call gets the same answer. Where the two could drift, the frontend mirrors a named
> backend guard and says so in a comment.

---

## 1. The five layers

A request is admitted only if it passes **every** layer that applies to it. They are
independent — being an owner does not buy you a feature your plan excludes, and being on
the Enterprise plan does not make a viewer a writer.

```
[1] Authentication   who are you?            session cookie | API key | SCIM token
[2] Tenancy          which org?              org_id on every query, no exceptions
[3] Org role         what may you do here?   owner > admin > member > viewer
[4] Project standing which projects?         org writer | that project's lead | nobody
[5] Plan features    does the plan include?  Free < Pro < Team < Enterprise
```

Plus one orthogonal flag, outside the tenant model entirely:

```
[*] Platform admin   users.is_admin          Aegis staff, cross-tenant, /api/admin/*
```

---

## 2. Layer by layer

### [1] Authentication — two credential types, deliberately unequal

| Credential | Obtained by | `can_read` | `can_write` | Notes |
|---|---|---|---|---|
| **Session cookie** | Login (`HttpOnly`, `SameSite=Lax`) | ✅ | Depends on role | Carries a `user_id`, so it can hold project standing |
| **API key** (`aegis_sk_…`) | Minted in the dashboard | ✅ | ❌ **never** | Serves inference; may read its org's management data |
| **SCIM token** | `/api/scim-tokens` | — | Provisioning only | `/scim/v2/*` only |

The important asymmetry: **an API key can never administer an organisation.**
`AuthContext::can_write()` returns `false` for a key regardless of who it was issued to
(`middleware/auth.rs`), so a leaked key cannot add members, change budgets, or claim
project-lead authority. It is proven by
`api_keys_cannot_administer_an_organisation` and
`assignment_does_not_grant_administrative_rights`.

### [2] Tenancy — structural, not a filter

Every query is scoped by `org_id`. In the cache this goes further: `org_id` is hashed
**into** the fingerprint (`cache/fingerprint.rs`), so two tenants' keys cannot collide
even if a future refactor drops a `WHERE`. Cross-tenant access is a 404, never a 403 —
confirming existence is itself a disclosure.

### [3] Organisation role — four roles, two capability gates

| Role | `can_read` | `can_write` | May manage keys | Typical use |
|---|---|---|---|---|
| **owner** | ✅ | ✅ | ✅ | Founder / billing owner. The last owner cannot be demoted or removed. |
| **admin** | ✅ | ✅ | ✅ | Runs the org day to day |
| **member** | ✅ | ❌ | ✅ | Engineer: mints their own keys, cannot change org settings |
| **viewer** | ✅ | ❌ | ❌ | Read-only: finance, leadership |

The three guards every management handler calls (`routes/management.rs`):

- `require_reader` → any authenticated caller in the org (`can_read`)
- `require_writer` → **owner or admin only** (`can_write`)
- `require_key_writer` → owner, admin, **or member** — key CRUD sits deliberately below
  org administration, because a member minting their own key is normal and does not imply
  authority over anyone else

### [4] Project standing — the layer that makes leads work

Projects (`teams`) have their own membership table with its own role:
`team_memberships.role ∈ {lead, member}`. This is **independent of the org role** — a
person who is an org `member` can be the `lead` of a project.

One shared function decides every project-scoped request, `assert_project_access`:

```
org owner/admin (can_write)      → allowed, any project in the org
this project's lead              → allowed, only the project(s) they lead
anyone else                      → 404 "project not found"
```

404 rather than 403 is deliberate: a lead of Project A asking about Project B must not
learn that Project B exists. It is one function called at the top of every project-scoped
handler, precisely so the check cannot drift out of sync across endpoints.

### [5] Plan features — independent of role

`require_plan_feature` (backed by `billing::features`) gates capability by subscription
tier: BYOK providers, policies, budgets, savings reports, team management. A Free-plan
**owner** is still an owner — just not on a plan that includes the feature — and gets a
`403 plan_restricted` carrying an upgrade URL, not a generic denial.

### [*] Platform admin — outside the tenant model

`users.is_admin` marks Aegis staff. It gates `/api/admin/*` (cross-tenant tenant list,
audit trail, system metrics, pricing reload) and is **not** an org role: it is granted by
direct database write only, never through the API. A non-admin hitting an admin route
gets **404**, not 403 — the console does not advertise itself.

---

## 3. Worked examples

| Caller | Action | Result | Why |
|---|---|---|---|
| Org `viewer` | Read savings | ✅ | `require_reader` |
| Org `viewer` | Create a budget | ❌ 403 | `require_writer` |
| Org `member` | Mint their own API key | ✅ | `require_key_writer` |
| Org `member` | Invite a teammate | ❌ 403 | `require_writer` |
| Project **lead** (org member) | Read their project's roster | ✅ | `assert_project_access` |
| Project **lead** | Set a member's allocation in their project | ✅ | `assert_project_access` |
| Project **lead** | Read *another* project's roster | ❌ **404** | No standing; existence not confirmed |
| Project **lead** | Read every project's spend (`/api/analytics/projects`) | ❌ 403 | Org-wide ⇒ `require_writer` |
| Project **lead** | Per-member usage **in their project** (`?team_id=`) | ✅ | Project-scoped ⇒ reader + standing |
| Org `admin` | Per-member usage **org-wide** | ✅ | `require_writer` |
| Any member | Their own usage (`/api/me/usage`) | ✅ | Self-scoped, needs no standing |
| **API key** | Any of the writes above | ❌ 403 | `can_write()` is false for keys |
| Free-plan **owner** | Add a BYOK provider | ❌ 403 `plan_restricted` | Layer 5 |
| Another org's admin | Anything of yours | ❌ 404 | Layer 2 |

---

## 4. Why per-member usage has two different guards

`GET /api/analytics/members` is the one endpoint whose access rule depends on its
argument, so it is worth stating plainly:

- **`?team_id=<project>`** — "who spent what *inside this project*." A lead is entitled to
  that about their own project → `require_reader` + `assert_project_access`.
- **No `team_id`** — every person in the organisation, across every project. That is an
  org-wide disclosure of individual spend → `require_writer`.

Without the split, either leads could not see their own project's members (breaking the
role), or a lead could read the whole organisation through the unscoped form (breaking
the boundary).

---

## 5. Where it is proven

- `middleware/auth.rs` — `can_read`/`can_write`, and the tests
  `only_owners_and_admins_may_write`, `api_keys_cannot_administer_an_organisation`
- `routes/management.rs` — the four guards and `assert_project_access`
- `tests/route_surface.rs::the_management_api_rejects_anonymous_callers_rather_than_serving_them`
  — fires real anonymous requests at sensitive routes and asserts 401
- `tests/tenant_isolation.rs` — cross-tenant denial, project-lead scoping
  (`a_project_lead_is_only_a_lead_of_the_team_they_were_added_to`), per-person attribution
- `lib/auth-context.tsx` — the frontend mirror: `canWrite` tracks `require_writer`,
  `canManageKeys` tracks `require_key_writer`, named to track the backend guard they
  shadow

---

## 6. Known gaps (honest)

1. **API keys read org-wide management data.** Any valid key can call every
   `require_reader` endpoint within its own org (never cross-tenant). This is the
   documented design in `MASTER_BUILD.md` Part 6 ("session or API-key auth, org-scoped"),
   not an oversight — narrowing it to per-key read scopes is a product change needing its
   own ADR.
2. **Project standing is lead-or-nothing.** A project *member* (`role = 'member'`) has no
   read standing over their own project's roster or figures — only leads and org writers
   do. A "project viewer" tier would need a new rung.
3. **SSO/SCIM are IdP-unproven.** Both are wired and shape-tested; neither has exchanged a
   real assertion with a live Okta/Entra tenant.
