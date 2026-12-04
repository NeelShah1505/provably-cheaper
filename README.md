# Aegis

Aegis is a B2B LLM gateway: one OpenAI- and Anthropic-compatible endpoint in front of 16
providers. For every request it routes to the cheapest model that holds the quality the
task needs, serves a cached answer when reuse is provably safe, and compresses a long
context only when it no longer fits the chosen model. Around that it provides
organisation/team/budget governance, SSO, SCIM, audit logs and a dashboard.

Customers change one `baseURL` and keep their existing SDK, wire format and model names.
Both formats are supported, streaming and not: `/v1/chat/completions` and `/v1/messages`.

- Product framing: [`docs/product.md`](docs/product.md), and
  [`docs/investor/how-aegis-works.md`](docs/investor/how-aegis-works.md) in plain language.
- System overview: [`docs/architecture.md`](docs/architecture.md).
- The three decision engines, with results and caveats:
  [`docs/ai-architecture.md`](docs/ai-architecture.md).

## Status

All three engines — `engine::routing`, `cache::v2`, `engine::compression` — are in the
production request path on both wire formats, behind `AEGIS_ROUTING_STRATEGY`. The default
is `v2`; `legacy` is the kill switch that restores the previous pillars without a rollback
(decision D-021 in [`docs/decisions.md`](docs/decisions.md)). What is deployed and what is
still open is tracked in [`docs/progress.md`](docs/progress.md) and
[`docs/audit.md`](docs/audit.md); this is pre-launch software and there is no uptime SLA.

## The three pillars

Each pillar is bounded by a guarantee, because the failure mode that matters is not a
missed saving — it is a quietly worse answer. The rule throughout is CLAUDE.md rule 4:
when unsure, keep the requested model, keep more context, skip the cache.

**Routing — [`apps/gateway/src/engine/routing/`](apps/gateway/src/engine/routing/).** A
request is profiled (task type, estimated difficulty with a fitted error model,
capabilities, criticality). The planner scores each capable model's predicted acceptance
from a per-task ability prior and picks the cheapest one within ε of the reference model,
averaging over the difficulty estimator's held-out error distribution so an uncertain
estimate buys a safety margin instead of a cheap bet. Deterministic output checks (empty,
truncated, refusal, bad JSON, bad tool call, loops, wrong language) escalate up a ladder
before the caller sees anything; fallbacks stay at the same quality bar, and a weaker model
is used only when nothing acceptable is reachable, marked `degraded` in the response.
*Guarantee:* critical requests (explicit header or policy; medical, legal,
financial-integrity, security, durability, live-incident language) are never cascaded or
downgraded, and **a model named explicitly is served as named** — substitution requires a
model at least as good on both predicted acceptance and raw ability, which nothing cheaper
clears. Routing savings therefore come from asking for `auto` (decision D-025).

**Caching — [`apps/gateway/src/cache/v2/`](apps/gateway/src/cache/v2/).** Rules first
(never cache questions about *now*, requests wanting variety, or zero-retention orgs;
personal questions are user-scoped; PII, long, code and tool-calling requests are exact
match only). The exact key is a length-prefixed hash over every part of the request —
images by digest, tools, response format, parameters, scope and the org's cache epoch —
checked against L1, Redis and the durable Postgres tier. The semantic tier searches only
within the request's own context namespace, and every candidate passes a salient-token
guard (numbers, negation, opposites, reversed relations, names, word swaps) before
admission. *Guarantee:* a stored answer is served only when it came from a model at least
as good as the one this caller would be routed to, to a caller entitled to it, and only
complete, checked, non-fallback answers are ever stored. `Cache-Control: no-cache` /
`no-store` and `x-aegis-cache: bypass` are honoured on every strategy, including the kill
switch.

**Compression — [`apps/gateway/src/engine/compression/`](apps/gateway/src/engine/compression/).**
Lossless clean-up always (ANSI escapes, progress bars, JSON whitespace — byte-exact).
Anything that fits the routed model's window after that is sent untouched, which is the
point: providers discount an unchanged prefix by 75–90%, so rewriting one to save tokens
usually costs more than it saves. Only when a conversation outgrows the window are the
oldest middle turns dropped — grouped into atomic turns so a tool result never loses its
call — and replaced by a verbatim, quoted state block of constraints, decisions, IDs,
figures and the user's own words. *Guarantee:* extractive quoting only, so compaction
cannot invent or soften a fact; the system prompt, the first user turn and the latest turn
are always kept; if it still cannot fit, compression reports `does_not_fit` and routing
moves to a larger window rather than truncating.

## Measured results

Every figure below is from the merged-tree run recorded in
[`docs/evals/HISTORY.md`](docs/evals/HISTORY.md) (2026-10-27) — the configuration
production runs, not what each track measured alone. Routing is the held-out test split in
economy mode, streaming; caching is the policy's own probe set; compression is 24
conversations under pressure.

| pillar | legacy | v2 |
|---|---|---|
| Routing — share of the suite answered acceptably | 89.5% ±1.7, 4.0 critical downgrades | 94.6% ±0.5, 0.0 critical downgrades |
| Routing — cost as a share of passthrough | 35.6% | 36.6% |
| Caching — false hits (wrong answers served) | 57 | 0 |
| Caching — true repeats missed | 0 | 14 |
| Compression — facts kept | 34.7% | 93.8% |
| Compression — critical facts kept | 33.3% | 100% |
| Compression — replay cost (no compression: $4.283) | $7.783 | $6.434 |

Read that as: v2 answers five more points of the routing suite with no critical downgrade,
at the same share of passthrough cost; it serves none of the wrong answers legacy served,
at the price of missing 14 true repeats, where a miss costs one provider call and a false
hit costs a wrong answer; and it keeps 93.8% of planted facts and every critical fact,
where legacy kept a third and cost 82% more than not compressing at all.

**How this is measured, and what it does not prove.** The harness is
[`apps/eval/`](apps/eval/), run by [`scripts/eval.sh`](scripts/eval.sh). Grading is against
the simulated world model in `apps/eval` — not an LLM judge, and not production traffic — so
these numbers prove the *decisions*, not real answer quality; each model's assumed quality
profile is data ([`docs/evals/world/models.json`](docs/evals/world/models.json)) and a
recorded assumption. The datasets were written by the same team that wrote the pillars,
which held-out splits and a blind cache set reduce but do not remove. Evals against live
providers are still outstanding (founder action FA-001), as is production-sampled
verification. Methodology and per-run caveats:
[`docs/evals/README.md`](docs/evals/README.md).

Separately, a load and correctness run
([`docs/qa/2026-10-29-load/report.md`](docs/qa/2026-10-29-load/report.md)) held 1500
concurrent cache hits and 300 concurrent misses with no errors and gateway self-overhead
flat at about 8 ms, with accounting exact under load.

## Quickstart

Local infrastructure, then the gateway and the dashboard in a terminal each, all from the
repository root:

```bash
cp .env.example .env                                 # once; it sets AEGIS_ENV=dev
docker compose -f infra/docker-compose.yml up -d     # postgres, redis, qdrant

(cd apps/gateway && cargo run)                       # gateway on :8080
(cd apps/web && npm install && npm run dev)          # dashboard on :3000
```

`AEGIS_ENV` has no default on purpose: without it the gateway refuses to start rather than
assume `dev`. Without a `.env`, prefix the command with `AEGIS_ENV=dev`. The semantic cache
uses a hash embedder until a real ONNX model is provisioned; to run the local embedder,
follow [`docs/runbooks/local-embeddings-setup.md`](docs/runbooks/local-embeddings-setup.md)
and add `--features local-embeddings`.

Create an organisation and an API key in the dashboard, then change one line in the client:

```python
from openai import OpenAI

client = OpenAI(
    base_url="http://localhost:8080/v1",   # was https://api.openai.com/v1
    api_key="aegis_sk_...",                # an Aegis key, not a provider key
)
```

Or against the endpoint directly. `model: "auto"` is what enables routing; naming a model
pins it (D-025).

```bash
curl -sS http://localhost:8080/v1/chat/completions \
  -H "Authorization: Bearer aegis_sk_..." \
  -H "Content-Type: application/json" \
  -d '{"model":"auto","messages":[{"role":"user","content":"Classify this ticket as bug, question or feature: the export button does nothing."}]}' \
  -D -
```

The response headers are the receipt: `x-aegis-model` and `x-aegis-requested-model`,
`x-aegis-cost` and `x-aegis-baseline-cost`, `x-aegis-savings`, `x-aegis-cache`
(`exact` / `semantic` / `miss` / `skipped` / `bypass`), `x-aegis-routing-strategy`,
`x-aegis-routing-explanation`, and `x-aegis-degraded` when no acceptable model was
reachable. The Anthropic format works the same way at `/v1/messages`.

`/v1/embeddings` is served too, on the same key, budget and PII policy as chat. It honours
the model you ask for and refuses a model that is not an embedding model, rather than
quietly answering from a different one.

For a self-hosted install — the whole product, built from source, against an external
Postgres — see [`infra/docker-compose.self-hosted.yml`](infra/docker-compose.self-hosted.yml)
and [`infra/self-hosted.env.example`](infra/self-hosted.env.example), which document every
variable the stack reads (`DATABASE_URL`, `AEGIS_MASTER_KEY`, `REDIS_PASSWORD`,
`AEGIS_ROUTING_STRATEGY`, `AEGIS_DEFAULT_PLAN`, `AEGIS_PLAN_FLOOR`,
`AEGIS_DEBUG_INSPECT_PROMPT` among them). Plans are unlocked by explicit configuration,
never by the environment name. On same-origin reverse-proxy deployments where `/api/*`
forwards to the gateway (as shown on `/connect`), external OpenAI SDKs point at
`<origin>/api/v1` and Anthropic SDKs at `<origin>/api`. Deployment, recovery, and
engineering handoff procedures are in [`docs/runbooks/`](docs/runbooks/) and
[`docs/KT.md`](docs/KT.md).

## Governance and enterprise

Organisations, teams and roles (owner/admin/member/viewer, see
[`docs/rbac.md`](docs/rbac.md)); budgets per key, team and project with soft and hard
limits, reserved before a call and settled after it; routing policies that allow, deny or
pin models; rate limits; SAML/OIDC SSO, SCIM provisioning, TOTP; audit logs with export;
data residency checks and zero-retention organisations. Every response carries its baseline
cost, actual cost and savings, which is what the savings-share fee is computed from — on
provider-reported token counts only, never on estimates.

Tenant isolation is the boundary the whole design is organised around: every SQL query,
cache key, embedding credential, vector collection and log line is scoped by `org_id`, and
any cross-tenant leak is a Critical finding. Each fix ships with a regression test;
[`apps/gateway/tests/`](apps/gateway/tests/) holds them, with `security_regressions.rs`
pinning every audit finding by name.

## Repository layout

```text
apps/
  gateway/              Rust/Axum binary: inference API, management API, SCIM, SSO,
                        health and metrics, plus the background workers
    src/routes/         openai_compat.rs, anthropic_compat.rs, management.rs,
                        enterprise.rs, admin.rs, health.rs, pipeline_v2/
    src/engine/         routing/ and compression/ (v2), policy.rs, pii.rs, regret.rs,
                        and the legacy router.rs / compressor.rs / classifier.rs
    src/cache/          v2/ (rules, key, guard, admission, engine), tiers (l1, exact,
                        durable), semantic.rs + qdrant_grpc.rs, embedders
    src/providers/      16 provider adapters, pool.rs (shared keys), sse.rs
    src/metering/       pricing.rs, usage.rs, savings.rs
    src/middleware/     auth, budget, rate_limit, client_ip, ssrf_guard, security_headers
    src/db/repo.rs      all SQL lives here; migrations/ run at startup
    tests/              integration suites; DB-backed ones skip without a test database
  web/                  Next.js 15 / React 19 dashboard (design tokens: docs/design.md)
  eval/                 aegis-eval, the offline harness that drives the real engine
                        against simulated providers
  vscode-extension/, chrome-extension/
docs/                   architecture, engines, audit, decisions, evals/, runbooks/, qa/
infra/                  docker-compose.yml (local infra), docker-compose.self-hosted.yml
                        (the whole product), prometheus/, grafana/, loadtest/
models/                 local ONNX embedding model, provisioned separately
scripts/                eval.sh, test-integration.sh, e2e.sh, seed and demo SQL
sdks/                   python/ and typescript/ client packages
```

## Documentation

| document | what it covers |
|---|---|
| [`docs/ai-architecture.md`](docs/ai-architecture.md) | Routing, caching and compression: before, after, alternatives considered, results |
| [`docs/architecture.md`](docs/architecture.md) | Components, request pipeline, data stores, security boundaries, deployment |
| [`docs/product.md`](docs/product.md) | Who it is for, what they get, plans and pricing |
| [`docs/evals/`](docs/evals/) | Methodology, [`HISTORY.md`](docs/evals/HISTORY.md), datasets, world model, results |
| [`docs/audit.md`](docs/audit.md) | Security and correctness findings with evidence and status |
| [`docs/runbooks/`](docs/runbooks/) | Deploy, restore, master-key rotation, local embeddings |
| [`docs/decisions.md`](docs/decisions.md) | Decisions and recorded assumptions (D-001 onward) |
| [`docs/KT.md`](docs/KT.md) | Engineering KT & handoff guide (recent changes, flags, operations, gotchas) |
| [`CLAUDE.md`](CLAUDE.md) | Engineering rules, where things live, the commands that gate a change |

## Checks

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace                     # DB-backed tests skip here...
bash scripts/test-integration.sh           # ...so run them on aegis_test, never `aegis`
(cd apps/web && npm run lint && npm run typecheck && npm run build)
bash scripts/eval.sh all                   # routing, cache and compression evals
```

Any change to routing, caching or compression runs `scripts/eval.sh` before and after, and
the result is recorded in [`docs/evals/HISTORY.md`](docs/evals/HISTORY.md). Nothing is
claimed without a run behind it.

## License

Proprietary. All rights reserved. Security documentation:
[`docs/compliance/security-whitepaper.md`](docs/compliance/security-whitepaper.md).
