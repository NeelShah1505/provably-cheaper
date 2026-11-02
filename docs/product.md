# Aegis — product

**Aegis cuts a company's AI bill without cutting the quality of its answers, and proves
it request by request.** It is a gateway that sits between a company's applications and
every LLM provider: teams change one base URL, and from then on every request is routed
to the cheapest model that keeps the quality the task needs, repeated questions are
answered from a safe cache, long conversations are fitted to the chosen model, and spend
is governed with budgets, roles and audit trails.

Business context comes from `MASTER_BUILD.md` Part 0 (decision D-003 records that as an
assumption the founder should confirm).

## Who it is for

1. **Developers** with large personal AI API bills — IDE agents (Claude Code, Cursor,
   Cline, aider) and SDK users. Free tier, then Pro.
2. **Startups and small teams** needing shared keys, per-team budgets and spend visibility.
   Team plan.
3. **Enterprises** needing SSO/SCIM, audit logs, data residency, zero-retention and a
   self-hosted install. Enterprise plan.
4. **Platforms** building on Aegis's infrastructure. Usage-based API plan.

## What it does

| capability | what the customer gets | where |
|---|---|---|
| Quality-aware routing | Each request served by the cheapest model predicted to answer within the customer's tolerance of the model they asked for; critical requests never downgraded; every decision explained in a response header | `engine/routing` |
| Safe caching | Exact repeats and genuine paraphrases answered at $0 — never across tenants or users, never across different documents or images, never for questions about *now*, never a weaker model's answer to a caller who asked for a stronger one | `cache/v2` |
| Context fitting | Conversations that outgrow a model's window are condensed into verbatim quotes of what matters; everything that fits is left alone so the provider's own prompt cache keeps working | `engine/compression` |
| Reliability | Multi-provider fallback at the same quality bar, per-credential circuit breakers, bounded retries and streams | `engine/routing/health.rs`, routes |
| Governance | Orgs, teams, roles, per-key/team/project budgets with hard and soft limits, policies (allow/deny/pin models), approval workflows, rate limits | `middleware/`, `management.rs` |
| Proof | Per-request baseline cost, actual cost, savings and fee; dashboards by day, team, key and model; CSV/JSONL exports; audit log | `metering/`, dashboard |
| Enterprise | SAML/OIDC SSO, SCIM, TOTP, audit export, residency, zero retention, self-hosted Docker stack | `enterprise/`, `infra/` |

Works with both wire formats (OpenAI `/v1/chat/completions`, Anthropic `/v1/messages`),
streaming and not, across 16 provider adapters, with the customer's own keys (BYOK) or
Aegis's pooled keys.

## Plans and pricing

| plan | price | included |
|---|---|---|
| Free | $0 | 10k requests/month on shared low-cost models, basic dashboard |
| Pro | $29/month + 20% of verified savings | BYOK, unlimited requests, full optimisation engine, semantic caching, savings dashboard |
| Team | $299/month + 15% of verified savings | up to 10 seats, roles, per-team budgets, alerts |
| Enterprise | from $2,000/month + 10% of verified savings | SSO/SAML, SCIM, audit logs, data residency, self-hosted, SLA |
| API/Platform | $0.0001/request + provider passthrough | volume licensing |

**Savings share:** `gross_savings = cost on the requested model − actual cost` (zero on a
cache hit), fee = share × gross savings, only when positive. Fees are charged only on
provider-reported token counts; estimated compression savings are shown but never billed
(audit A-020). A new org always starts on Free — a paid plan comes only from Stripe checkout
or a platform admin (A-002).

## Why customers pick it

* **It measures quality, not just cost.** Competing gateways route by price tiers or
  rules; Aegis predicts per-request acceptance and refuses to save money where quality would
  suffer, and every routing, cache and compression claim is backed by an eval anyone can
  rerun (`scripts/eval.sh`).
* **Savings are auditable.** Every response carries its baseline, actual cost and
  explanation; the savings dashboard reconciles them.
* **Fast and self-hostable.** A single Rust binary with sub-millisecond decision overhead;
  the same product runs in the customer's own network for regulated industries.
* **Safe by construction for multi-tenant use.** Tenant and user scoping is in every key,
  query and vector space, pinned by regression tests.

## Current state (2026-11-02)

Deployed and serving live traffic. The production-grade foundation (security, tenancy,
budgets, CI gate) and all three rebuilt engines — routing, caching and compression — are in
the request path behind `AEGIS_ROUTING_STRATEGY`, whose default is `v2`, with `legacy` as
the kill switch (decision D-021). Measured results are in
[`docs/evals/HISTORY.md`](evals/HISTORY.md) and the architecture in
[`docs/ai-architecture.md`](ai-architecture.md).

See `docs/progress.md` for what is still open, `docs/roadmap.md` for the checklist,
`docs/audit.md` for the findings and their status, and `docs/founder-actions.md` for the
credential rotations and business decisions that are still outstanding.
