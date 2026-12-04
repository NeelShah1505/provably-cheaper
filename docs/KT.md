# Aegis — Engineering Knowledge Transfer (KT) & Handoff

**Last updated:** 2026-12-04  
**Branch:** `claude-overhaul` (pushed to `origin/main` through commit `27467ab`)  
**Production URL:** `https://aegis.aitglobalindia.com`  
**GitLab Repo:** `https://git.aitglobalindia.com/neel.shah/Aegis`

This document is the practical engineering handoff for anyone taking over Aegis development, testing, or operations. For deep architectural rationale, refer to [`docs/architecture.md`](architecture.md), [`docs/ai-architecture.md`](ai-architecture.md), and [`docs/decisions.md`](decisions.md).

---

## 1. System Overview & Code Map

Aegis is a multi-tenant B2B LLM gateway with two main runtime apps and an offline eval crate:

| Component | Stack & Path | Responsibility |
|---|---|---|
| **Gateway** | Rust / Axum (`apps/gateway/`) | Inference endpoints (`/v1/chat/completions`, `/v1/messages`, `/v1/embeddings`, `/v1/models`, `/v1/feedback`, plus `/api/...` aliases), management API (`/api/*`), SSO/SCIM, rate limiting, budgets, routing/cache/compression engines, and background workers (`usage_writer`, `pricing_refresh`, `provider_health`, `reconciliation`, `scheduler`). |
| **Dashboard** | Next.js 15 / React 19 (`apps/web/`) | Customer & admin UI, nonce-CSP middleware (`apps/web/middleware.ts`), calling gateway `/api/*` via HttpOnly session cookies (`apps/web/lib/api.ts`). |
| **Offline Evals** | Rust (`apps/eval/`) | Replays routing, cache, and compression suites against the simulated world model (`scripts/eval.sh`). |
| **Infra** | `infra/` | Local dev dependencies (`infra/docker-compose.yml`: Postgres, Redis, Qdrant) and production self-hosted stack (`infra/docker-compose.self-hosted.yml`). |

Key Gateway Modules (`apps/gateway/src/`):
- `router.rs`: HTTP route registration (both bare `/v1/...` and `/api/v1/...` routes).
- `routes/openai_compat.rs` & `routes/anthropic_compat.rs`: Request parsing, auth, residency, rate limiting, PII/inspect handling, streaming/non-streaming execution, and OpenAI/Anthropic response serialization.
- `routes/pipeline_v2.rs`: Active v2 inference pipeline (`AEGIS_ROUTING_STRATEGY=v2` default; `legacy` is the kill switch).
- `routes/management.rs`, `routes/enterprise.rs`, `routes/admin.rs`: Org/user/key/policy/budget CRUD, billing/plan gating, SSO/SCIM, and admin endpoints.
- `engine/`:
  - `routing/`: v2 planner, classifier/profiler, checks, escalation, health, feedback.
  - `compression/`: v2 lossless cleanup + extractive window compaction.
  - `policy.rs`: JSON rule evaluator (`when` → `then`).
  - `pii.rs`: 17 built-in DPDP/secret regex redaction rules (`redact_request_pii`).
- `cache/v2/`: `rules.rs` (cacheability & scoping), `key.rs` (`exact_key` & `context_key`), `guard.rs` (salient-token verification), `admission.rs`, `engine.rs` (`L1` → Redis → Postgres `durable.rs` → Qdrant `semantic.rs`).
- `db/repo.rs` & `apps/gateway/migrations/`: All SQL queries and sequential startup migrations.

---

## 2. How Requests Flow (`pipeline_v2`)

1. **Auth & Isolation:** API key (`aegis_sk_...`) verified via L1 `key_cache` → Redis → Postgres (`middleware/auth.rs`). Every SQL query, cache key, vector collection, and log line is scoped by `org_id`.
2. **Residency & Rate Limit:** Region check (`AEGIS_REGION`) + atomic Redis Lua sliding-window check (`middleware/rate_limit.rs`):
   - Per-key limit: defaults to `AEGIS_DEFAULT_RATE_LIMIT=60` RPM on new keys unless overridden on `/keys` or org defaults.
   - Per-org limit: `free/default=10`, `pro=600`, `team=3000`, `enterprise=10000`, `api=10000` RPM.
3. **Budget Reservation:** Atomic pre-call micro-cent (`i64`, `1 USD = 1,000,000`) reservation across org, team, key, and assignee scopes (`middleware/budget.rs`), settled after completion.
4. **PII Redaction (Pre-Cache):** If the active policy has `redact_pii: true`, `engine/pii.rs` masks all 17 built-in patterns (Aadhaar, PAN, Indian Passport, Driving License, Voter ID, IFSC, `+91`/E.164 phone, Email, Card, CVV, SSN, JWT, AWS/GitHub/Slack secrets) across text, multipart content blocks, and `tool_calls` JSON arguments *before* cache lookup and again *after* compression.
5. **Routing & Policy Evaluation (`engine/policy.rs`, `routes/pipeline_v2.rs`):**
   - Virtual model precedence: `"auto"` (`balanced`), `"economy"`, `"balanced"`, `"quality"`, `"speed"` override `X-Aegis-Routing-Hint`. Named models (e.g. `"openai/gpt-4o"`) honour `X-Aegis-Routing-Hint` (`passthrough`, `economy`, `balanced`, `quality`).
   - Policies support `when` (`complexity`, `model_requested`, `team`, `user`, `routing_mode`, `requires_tools`, `min_input_tokens`) and `then` (`redact_pii`, `model_tier`, `max_model_tier`, `pin_model`, `passthrough`, `routing_mode`, `deny`).
   - **Important:** `repo::find_active_policy` loads `ORDER BY created_at DESC LIMIT 1` — **only the newest active policy in an org applies**. Combine `redact_pii: true` inside any new policy rule set if you still want DPDP redaction active.
6. **Cache v2 (`cache/v2/`):**
   - `Scope::Org` for generic requests; `Scope::User` when `PERSONAL` regex (`"my..."`) matches (reads key assignee `auth.user_id` or OpenAI `"user"` body field; skips caching with `PersonalWithoutUser` if neither exists).
   - Semantic cache (`SEMANTIC_THRESHOLD = 0.82`) runs only for short (`<= 400` chars), tool-free, PII-free, non-code questions within the identical `context_key`, checked by `guard::check` (numbers, negations, opposites, entities, word swaps).
   - Bypass per request with `x-aegis-cache: bypass` or `Cache-Control: no-store`.
7. **Upstream Dispatch:** Uses org BYOK credentials from `/providers` first (`dispatch_credential` selects the oldest active credential per provider) or server shared keys if configured (`SHARED_*_KEYS`).

---

## 3. Recent Work Ready to Carry Forward (Nov–Dec 2026)

| Commit | Summary | Notes / Action Needed |
|---|---|---|
| `56819ba`..`d38caef` | **Temporary DPDP/Policy Outbound Inspection Mode** | Added `AEGIS_DEBUG_INSPECT_PROMPT` env flag (`false` default in code/compose; temporarily `true` via `${PROD_AEGIS_DEBUG_INSPECT_PROMPT:-true}` in `.gitlab-ci.yml`). Exposes `POST /api/v1/inspect` (`/v1/inspect`, `/api/inspect`) and `X-Aegis-Inspect: dry-run\|live` on OpenAI & Anthropic endpoints so QA can inspect the exact post-redaction, post-compression `outbound_query`. |
| `7a56254` | **Virtual-model policy `routing_mode` & `passthrough` inspect fix** | Added `RoutingHint::effective_mode_str`, `policy_context_for`, and `inspect_routing_mode` so `when.routing_mode` matches virtual models (`model: "economy"`) without requiring headers, and passthrough routes report `routing_mode: "passthrough"`. Live-verified (`47` API assertions + `11` Playwright UI checks, `0` failures). |
| `27467ab` | **`/connect` & `/docs` Base URL fix** | Added `getConnectUrls()` in `apps/web/lib/api.ts`, updating `BaseUrlCard.tsx` and `IntegrationGuides.tsx`. On same-origin reverse-proxy installs (`NEXT_PUBLIC_AEGIS_API_URL == site/browser origin`), `/connect` now renders `<origin>/api/v1` (OpenAI) and `<origin>/api` (Anthropic) instead of `:8080`. Local web checks passed; verify `27467ab`'s GitLab `PROD_deploy` job completed cleanly on `https://aegis.aitglobalindia.com`. |

### How to Turn Off Temporary Inspection Mode After QA Signs Off
1. In GitLab → **Settings → CI/CD → Variables**, set `PROD_AEGIS_DEBUG_INSPECT_PROMPT` = `false` (or revert the `:-true` default in `.gitlab-ci.yml`).
2. Re-run the `PROD_deploy` job on `main`.
3. Verify `POST https://aegis.aitglobalindia.com/api/v1/inspect` returns `404` and `X-Aegis-Inspect` headers are ignored.

---

## 4. Production Deployment & CI/CD

Production runs on the office server (`AIT-aapnel-51` runner) via `.gitlab-ci.yml` + `infra/docker-compose.self-hosted.yml` (details in [`docs/runbooks/office-server-deploy.md`](runbooks/office-server-deploy.md)):
- **Reverse Proxy:** Nginx/aaPanel terminates TLS for `https://aegis.aitglobalindia.com`, routing `/api/*` to gateway (`GATEWAY_PORT`, default `7006` → container `:8080`) and `/` to web (`WEB_PORT`, default `3000`).
- **Build-Time Env Vars:** `NEXT_PUBLIC_SITE_URL` and `NEXT_PUBLIC_AEGIS_API_URL` (`AEGIS_APP_URL` / `AEGIS_API_PUBLIC_URL`, bare origin with **no** `/api` suffix) are baked into `apps/web` during `docker compose build`.
- **Pipeline Stages on `main`:**
  1. `check`: `gateway_checks` (`cargo fmt`, `clippy`, full test suite with Postgres 16 + Redis 7 containers) and `web_checks` (`lint`, `typecheck`, `npm test`, both same-host and HTTPS `next build` + `check:headers`).
  2. `PROD_deploy`: generates `infra/self-hosted.env` from `PROD_*` GitLab CI variables (`umask 077`, never printed) and runs `docker compose -f infra/docker-compose.self-hosted.yml --env-file infra/self-hosted.env build && down && up -d`.
  3. `evals`: manual/scheduled offline eval job.
- **Health Checks:** `GET /api/health`, `GET /api/ready`, `GET /api/status`.
- **Emergency Rollback:** Set GitLab CI variable `PROD_AEGIS_ROUTING_STRATEGY=legacy` and re-run `PROD_deploy` to revert to the legacy routing/cache/compression path with zero schema or image rollback.

---

## 5. Local Development & Verification

```bash
# 1. Start local Postgres, Redis, Qdrant
docker compose -f infra/docker-compose.yml up -d
cp .env.example .env   # sets AEGIS_ENV=dev

# 2. Run Gateway (port 8080) & Web Dashboard (port 3000)
(cd apps/gateway && cargo run)
(cd apps/web && npm install && npm run dev)

# 3. Verification Gates (before pushing)
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked                              # non-DB tests
bash scripts/test-integration.sh                             # DB-backed tests against aegis_test (never `aegis`)

cd apps/web
npm test && npm run lint && npm run typecheck
NEXT_PUBLIC_SITE_URL=https://aegis.example.com NEXT_PUBLIC_AEGIS_API_URL=https://api.aegis.example.com npm run build
NEXT_PUBLIC_SITE_URL=https://aegis.example.com NEXT_PUBLIC_AEGIS_API_URL=https://api.aegis.example.com npm run check:headers
```

*(Note: `apps/web/.env.local` targets `http://localhost:8080`, so pass `NEXT_PUBLIC_SITE_URL` / `NEXT_PUBLIC_AEGIS_API_URL` inline when running `check:headers` locally.)*

---

## 6. Known Operational Gotchas & Open Items

- **Turn off debug inspect after QA:** `PROD_AEGIS_DEBUG_INSPECT_PROMPT` defaults to `true` in `.gitlab-ci.yml` until QA finishes.
- **Policy DSL limits:** Only the newest active policy row applies; `redact_pii: true` covers only the 17 built-in regex patterns in `engine/pii.rs`; `Condition` does not yet filter by `task_type` (e.g. blocking coding questions) or custom keywords.
- **High-throughput apps (e.g., HRMS chatbots):** Raise `rate_limit_per_minute` on production API keys (default is `60` RPM), pass `"user": "<end_user_id>"` plus `x-aegis-cache: bypass` for mutable per-user data (`"pending leaves?"` does not match `PERSONAL` regex), and configure multiple providers under `/providers` (`dispatch_credential` uses one key per provider rather than round-robin).
- **Open audit/roadmap items:** See [`docs/progress.md`](progress.md) and [`docs/roadmap.md`](roadmap.md) (`A-034` timeout reservation leak, `A-046` Qdrant API key, `F1` final walkthrough, `PP3` remaining E2E journeys).
