# Aegis system architecture

What runs, where data lives, how a request flows, and where the security boundaries
are. For the three decision engines (routing, caching, compression) see
[`ai-architecture.md`](ai-architecture.md). For operations see [`runbooks/`](runbooks/), and
for the developer handoff see [`KT.md`](KT.md).

## Components

```mermaid
flowchart LR
    subgraph Clients
        APP[Customer apps & SDKs<br/>OpenAI / Anthropic wire format]
        IDE[IDE agents<br/>Claude Code, Cursor…]
        BROWSER[Dashboard users]
    end
    subgraph Aegis
        GW[Gateway — Rust/Axum<br/>apps/gateway]
        WEB[Dashboard — Next.js 15<br/>apps/web]
    end
    subgraph State
        PG[(Postgres<br/>orgs, keys, usage,<br/>budgets, audit, durable cache)]
        RD[(Redis<br/>rate limits, budget counters,<br/>hot cache, regret window)]
        QD[(Qdrant<br/>semantic-cache vectors)]
    end
    PROV[16 provider adapters<br/>OpenAI, Anthropic, Google, Bedrock,<br/>Vertex, Mistral, DeepSeek, Groq, …]
    APP -->|/v1/chat/completions, /v1/messages| GW
    IDE --> GW
    BROWSER --> WEB
    WEB -->|/api/* session cookie| GW
    GW --> PG
    GW --> RD
    GW --> QD
    GW -->|org BYOK key or pooled key| PROV
```

* **Gateway** (`apps/gateway`): one binary serving the inference API (OpenAI- and
  Anthropic-compatible, streaming and not), the management API for the dashboard, SCIM,
  SSO callbacks, health/readiness and Prometheus metrics. Background workers (scheduler)
  run in the same process: usage writer, pricing refresh, budget alerts, provider health
  sweep, reconciliation, nightly cache purge.
* **Dashboard** (`apps/web`): Next.js App Router, rendered per request with a nonce-based
  Content-Security-Policy; talks only to the gateway's `/api/*` with an HttpOnly session
  cookie.
* **Postgres**: the system of record. Tables: `organizations`, `users`, `org_memberships`,
  `teams`, `team_memberships`, `sessions`, `auth_tokens`, `api_keys`, `key_requests`,
  `provider_credentials` (AES-256-GCM encrypted), `routing_policies`, `budgets`,
  `budget_alerts`, `usage_records` (partitioned monthly), `daily_aggregates`, `invoices`,
  `referral_credits`, `audit_logs`, `scim_tokens`, `sso_connections`, `cache_entries`
  (durable cache, tenant-key encrypted), `captured_content`, `model_pricing`,
  `model_aliases`, `openrouter_pricing_reference`, `provider_health_events`. Migrations run
  at startup (`apps/gateway/migrations`, sequential).
* **Redis**: anything that must be atomic across replicas and fast — sliding-window rate
  limits, budget reservations (`INCRBY` + Lua), the hot exact-cache tier, the regret window,
  revoked-key fan-out. Configured `noeviction` with AOF in self-hosted, because losing a
  budget counter hands a tenant its budget back.
* **Qdrant**: semantic-cache vectors, one collection per (org, embedding model, dimension)
  (decision D-014).

## Request pipeline (inference)

The order below is the v2 pipeline (routing before the cache, because the cache admits a
stored answer only for callers routed to an equal-or-weaker model). It is the order
production runs, on both wire formats, behind `AEGIS_ROUTING_STRATEGY` (default `v2`);
`legacy` restores the old order — cache first, then route — as a kill switch that needs no
rollback (decision D-021).

```mermaid
sequenceDiagram
    participant C as Client
    participant G as Gateway
    participant R as Redis
    participant P as Postgres
    participant V as Provider
    C->>G: POST /v1/chat/completions (Bearer aegis_sk_…)
    G->>G: auth (hash lookup, LRU) · residency · rate limit
    G->>R: budget check-and-reserve (atomic, all scopes)
    G->>G: plan route (profile → registry → planner)
    G->>R: exact cache lookup (L1 in-process, then Redis)
    G->>G: compress to the routed model's window
    G->>V: call primary (retries with jitter, fallbacks by plan)
    V-->>G: response / stream
    G->>G: output checks → escalate if a check fails
    G->>R: settle reservation to actual cost
    G-->>C: response + x-aegis-* headers (model, cost, savings, explanation)
    G->>P: usage record (async writer) · cache store if admitted
```

Hard rules in the pipeline:

* **Tenant scope everywhere.** Every SQL query names `org_id`; every cache key, vector
  collection and embedding credential is per organisation (and per user for personal
  requests). Audit A-004/A-005 were the two places this used to fail; both are fixed and
  pinned by `tests/security_regressions.rs` and `tests/tenant_isolation.rs`.
* **Money is integer micro-cents** (`i64`, 1 USD = 1,000,000). Billing uses the token
  counts providers report; estimates are labelled as such and never billed.
* **Budgets are reserved before the call** and settled after it; an abandoned stream keeps
  what it generated, a timed-out request releases its reservation (A-019, A-034).
* **Streams are bounded** by an idle timeout (60 s) and a total maximum (15 min), not by the
  provider request timeout, and every upstream re-open counts toward a hard attempt limit
  (A-015, A-016).

## Security model

| boundary | mechanism |
|---|---|
| API keys | Shown once; SHA-256 stored for auth. A recoverable copy exists only if the org opts in (`allow_key_reveal`), encrypted with the HKDF tenant key; only the assignee may reveal an assigned key; every reveal audited (A-008, D-015). |
| Sessions | HttpOnly, `SameSite=Lax`, `Secure` outside development; CSRF risk low with strict-origin CORS and JSON-only bodies. Login and signup throttled per client IP, taken from the socket peer and from forwarding headers only via `AEGIS_TRUSTED_PROXIES` (A-007, D-011). |
| Roles | owner / admin / member / viewer per org; API keys can never administer an org (`docs/rbac.md`). |
| Plans | Gated on `Config::effective_plan` only — the billed plan raised by an explicit `AEGIS_PLAN_FLOOR` (self-hosted); never by `AEGIS_ENV`, which fails closed (A-006, D-012). Signup can never grant a paid plan (A-002). |
| Provider credentials | AES-256-GCM under `AEGIS_MASTER_KEY`; `AEGIS_MASTER_KEY_PREVIOUS` + `aegis-gateway rotate-master-key` for rotation (A-039, runbook). |
| Dashboard | Nonce-based CSP with `strict-dynamic`, `frame-ancestors 'none'`, HSTS on https deployments (A-035). |
| Secrets in logs | Redaction layer in `telemetry.rs` (tested); CI never prints the env file (A-003). |
| Enterprise | SAML/OIDC SSO, SCIM provisioning, TOTP, audit log export, data residency checks, zero-retention orgs. |

## Deployment

```mermaid
flowchart TB
    subgraph Office server (self-hosted, GitLab CI deploy on main)
        NGINX[aaPanel nginx reverse proxy<br/>TLS termination]
        subgraph docker compose: infra/docker-compose.self-hosted.yml
            GWC[gateway :8080]
            WEBC[web :3000]
            RDC[(redis, AOF, password)]
            QDC[(qdrant)]
        end
        NGINX --> GWC
        NGINX --> WEBC
        GWC --> RDC
        GWC --> QDC
    end
    EXTPG[(External managed Postgres)]
    GWC --> EXTPG
```

* **CI/CD** (`.gitlab-ci.yml`): merge requests and `main` run `gateway_checks` (fmt,
  clippy, every test against disposable Postgres and Redis containers) and `web_checks`
  (lint, typecheck, tests, build); only `main` deploys, one deploy at a time. The first run on
  the real runner is founder action FA-006.
* **Configuration**: every setting is an environment variable documented in `.env.example`
  and `infra/self-hosted.env.example`. Startup validates them and refuses to run on an
  invalid or unsafe value (unset `AEGIS_ENV`, a plan floor in the cloud, a malformed trusted
  proxy range, an embedding model that is not one).
* **Rollback**: for the office server, [`docs/runbooks/office-server-deploy.md`](runbooks/office-server-deploy.md)
  and, for this release, [`deploy-claude-overhaul.md`](runbooks/deploy-claude-overhaul.md);
  [`deploy.md`](runbooks/deploy.md) describes the planned Coolify cloud topology instead.
  Migrations are additive and non-destructive, so rolling the gateway image back keeps
  working against a newer schema. The fastest partial rollback is the
  `AEGIS_ROUTING_STRATEGY=legacy` kill switch, which reverts the whole v2 request path
  without touching data or redeploying an image (decision D-021).

## Code map

| path | what |
|---|---|
| `apps/gateway/src/routes/` | `openai_compat.rs`, `anthropic_compat.rs` (inference), `management.rs` (dashboard API), `enterprise.rs` (SSO/SCIM), `admin.rs` (staff) |
| `apps/gateway/src/engine/` | `routing/` (v2), `compression/` (v2), legacy `router.rs` / `compressor.rs` / `classifier.rs` / `bandit.rs`, `policy.rs`, `pii.rs`, `regret.rs`, `fallback.rs` |
| `apps/gateway/src/cache/` | `v2/` (policy: rules, keys, guard, admission), tiers (`l1.rs`, `exact.rs`, `durable.rs`), `semantic.rs` + `qdrant_grpc.rs`, `embed.rs` / `onnx_embed.rs` |
| `apps/gateway/src/providers/` | one adapter per provider, `pool.rs` (shared keys), `sse.rs` |
| `apps/gateway/src/middleware/` | `auth.rs`, `budget.rs`, `rate_limit.rs`, `client_ip.rs`, `ssrf_guard.rs`, `security_headers.rs` |
| `apps/gateway/src/metering/` | `pricing.rs`, `usage.rs`, `savings.rs` |
| `apps/gateway/src/db/repo.rs` | all SQL |
| `apps/eval/` | offline eval harness (routing, cache, compression) |
| `apps/web/` | dashboard |
