# LLM Gateway Competitive Analysis — Caching & Smart Routing

> **Session 17 (2026-09-09).** Research requested by the founder: survey the open-source /
> documented LLM gateway landscape (LiteLLM, Bifrost, Kong AI Gateway, Portkey, Cloudflare
> AI Gateway, OpenRouter, Not Diamond, Helicone, GPTCache, Experiential, OmniRoute),
> compare each against what Aegis actually does today, and propose what to adopt —
> mechanics only, no code copied, preserving Aegis's differentiation (auditable savings,
> quality-guaranteed routing, integer money, tenant isolation).
>
> Method: Aegis's side is read from the committed source at `b8b58dd` (file references
> below). Each competitor's side is researched from primary sources (source code, official
> docs) by a dedicated research pass; claims carry source URLs, and unverified claims are
> marked. This document is the synthesis, not the raw research.
>
> **Provenance.** Bifrost, Helicone, GPTCache, Experiential and OmniRoute were verified
> against primary sources (repository code and official docs, cited inline). The LiteLLM
> and Portkey/Cloudflare sections were completed by a concurrent session on this machine
> whose web fetches succeeded before a shared account rate limit cut the research passes
> short; their specifics match the cited docs but were single-pass verified, not
> double-checked. (The original Helicone section was recalled from memory and flagged
> low-confidence in that pass; it has since been replaced with verified findings.)

---

## 1. What Aegis does today (the baseline)

Everything in this section is verified by reading the committed code, not from memory.

### 1.1 Cache tiers (pipeline stage [5])

Live lookup order in `execute_with_headroom` (`routes/openai_compat.rs:428`):

```
token clamp → free-tier allowance → [5a] exact (Redis)
            → [5a-warm] durable (Postgres, encrypted) → [5b] semantic (Qdrant)
            → provider execution → populate hot + semantic on miss
```

| Tier | Store | Key / scope | TTL | Notes |
|---|---|---|---|---|
| Exact (hot) | Redis | SHA-256 fingerprint, `org_id` hashed in (`cache/fingerprint.rs`) | `cache_ttl` (24h default) | Corrupt entry = miss + delete; per-org prefix invalidation |
| Durable | Postgres | Same fingerprint, per-tenant HKDF-encrypted (`cache/durable.rs`, ADR-008) | 30-day sliding | Only promoted once the hot tier proves a repeat; survives the 24h window |
| Semantic | Qdrant | Per-org collection, cosine ≥ 0.95 default (`cache/semantic.rs`) | — | Embeds system prompt + last user message; domain-scoped; hit promotes the new wording into the exact tier |

**Fingerprint construction** (`cache/fingerprint.rs:61`): domain-separated SHA-256 over
`org_id`, model, every message (role + text, with `\x1f`/`\x1e` separators so message
boundaries can't alias), `temperature`/`top_p`/`max_tokens` (fixed 6-decimal rendering),
`response_format`, `stop`, and every unmodelled parameter (`extra`, BTreeMap-ordered).
Tenant isolation is structural — orgs' keys cannot collide.

**Eligibility** (`cacheability()`): `zero_retention` → tool-use → `stream` →
`temperature > 0.7` are all excluded, in that order.

### 1.2 Provider prompt-cache interplay (upstream caching)

- Cached-token pricing is normalized per provider convention — Anthropic (additive),
  OpenAI/Google (subtractive, clamped), DeepSeek's top-level `prompt_cache_hit_tokens`
  (hand-written adapter, `providers/deepseek.rs`).
- Anthropic `cache_control` injection exists for multi-turn conversations.
- **Conversation affinity** (`openai_compat.rs` ~660): the served model is pinned in Redis
  for a 30-minute sliding window per conversation key, and `Router::route` honours it
  (`affinity_model`) — this is upstream-KV-cache stickiness, the same idea OpenRouter
  ships (§2.5).
- Prefix cache-bust *detection* (`engine/cache_bust.rs`): scans the system prompt for
  timestamps/UUIDs that silently invalidate provider prefix caches. Detect-only, by design.

### 1.3 Routing (pipeline stage [6b], `engine/router.rs`)

Precedence: caller `passthrough` escape hatch → org policy → complexity-band × routing-mode
ladder → passthrough. The complex band is never downgraded in any mode — enforced twice
(`RoutingHint::target_tier` returns `None`, and `route()` returns before tier logic runs).

Candidate selection (`select_at_tier`):

1. `cheaper_alternatives` from the pricing table, filtered by capability (tools / vision /
   context incl. `max_tokens` / chat), org allowlist (wildcards, provider scopes),
   configured providers, and circuit availability.
2. Sorted by **effective price** = `blended_per_mtok` × health penalty (`1/success_rate`,
   capped 8×) × latency penalty (≤ +60% at 4× median latency).
3. **Task-domain soft re-rank**: preferred providers within a 25% price band move up —
   a re-rank, never a filter.
4. **Bandit** reorders within the already-permitted set (can narrow, never widen).
5. Budget pressure (`budget_pressure`) tightens the tier as headroom shrinks
   (Critical → Cheap, Tight → Mid), measured in "requests like this one remaining".
6. Conversation-affinity pin wins if the pinned model still passes every check.

Health (`engine/fallback.rs`): per-provider circuit breaker (5 consecutive failures →
open 30s → half-open with a single-probe slot), graded `HealthScore` from a 120s rolling
success window (min sample 5) + EWMA latency (α=0.2). Fallback chain:
selected → cross-provider `alternates_for()` → requested model last. Retries: 2, backoff
100ms/400ms, only 429/408/5xx/timeout/store errors; `Idempotency-Key` minted per
fallback-chain attempt and reused across that attempt's internal retries; outer request
deadline (180s default); streaming shares the same retry/fallback path.

### 1.4 Budgets

Four-plus scopes (org / team / key / region, plus per-person and token ceilings), enforced
by **atomic reserve-then-true-up** (`middleware/budget.rs`) before dispatch — a 402 names
every breached scope. Money is `i64` micro-cents end to end. Free-tier allowance checked
per request. Threshold alerts delivered by a scheduled worker.

### 1.5 Known gaps (honest baseline, all pre-existing this session)

1. **No in-process L1 cache** — every cacheable request pays a Redis round trip, and every
   replica pays it independently. Notably, **no surveyed competitor ships one either** —
   the field's answer to multi-node consistency is a shared store, which our Redis hot
   tier already is. A latency optimization, not a competitive gap; §3 deliberately does
   not prioritize it.
2. **No request coalescing** — N identical concurrent misses all reach the provider.
3. **Streaming responses are never cached** (`Cacheability::Streaming` excludes them from
   lookup *and* store).
4. **The semantic tier is practically unreachable**: the local ONNX embedder has never
   been provisioned in any environment, and remote embedding is opt-in (`false` by
   default) — so stage [5b] has still never fired outside a test.
5. Compression is lossless-only (whitespace collapse, message dedupe, JSON minify) — no
   LLMLingua-style lossy compression (deliberate: needs an eval harness + ADR).
6. Health is per-*provider* only — there is no per-model or per-deployment cooldown.

---

## 2. Competitor findings

One subsection per product. (Provenance in the header note above.)

### 2.1 LiteLLM

*Source: docs.litellm.ai (Routing, Caching sections), primary. Fully open source
(BerriAI/litellm), so these are documented, inspectable defaults, not marketing claims.*

- **Routing — seven strategies, operator picks one, not a composite score**: simple-shuffle
  (default; weighted by configured RPM/TPM, or a manual `weight`, or uniform random if
  neither is set), usage-based-v2 (routes to whichever deployment has the *lowest current
  TPM* this minute, async, Redis-backed counters), latency-based (rolling response-time
  cache per deployment, optional `lowest_latency_buffer` percentage so the single fastest
  deployment doesn't take 100% of traffic), least-busy (concurrent in-flight call count),
  cost-based (reads `litellm_model_cost_map`, unlisted models default to $1/token so they
  sort last rather than erroring), a `CustomRoutingStrategyBase` escape hatch, and priority
  ordering (`order=1/2/3` tiers, lower tried first, each tier exhausts its own retries
  before falling to the next). **The key structural difference from Aegis: these are
  mutually exclusive, operator-selected strategies** — a deployment optimizes for cost *or*
  latency *or* load, not a blended score. Common underneath all of them: cooldowns (a
  deployment is excluded for a window after `allowed_fails` failures/minute, triggered by
  429/401/404/408/5xx), exponential backoff on rate limits, and a context-window pre-check
  that filters deployments before scoring even runs.
- **Caching — breadth over depth**: eight backends (in-memory, disk, Redis, S3, GCS, and
  three semantic variants — Qdrant, Redis, Valkey). Semantic caching embeds the **entire
  `messages` array**, not just the latest turn, and the docs carry an explicit, honest
  warning: *"it is a poor fit for multi-turn or agentic workloads"* because consecutive
  turns in an agent loop are near-duplicates of each other, so the semantic cache serves
  stale replies repeatedly. Real per-request cache control exists as ordinary metadata:
  `ttl`, `s-maxage`, `no-cache`, `no-store`, and a `namespace` field callers can set to
  bucket their own cache entries — plus `semantic_cache_scope: end_user`, which isolates
  the semantic cache per authenticated end-user rather than sharing hits across every user
  of one virtual key (the default). A `/cache/ping` and `/cache/delete` endpoint exist for
  operators.

**Worth adopting**: per-request cache-control metadata (`ttl`/`no-cache`/`no-store`/
`namespace`) — Aegis's `ExactCache` takes one fixed TTL at construction time and
`fingerprint::compute()` has no namespace input, so a caller has no way today to force a
fresh answer or bucket two differently-worded prompts together. **Worth noting, not
adopting**: LiteLLM's own semantic-cache warning about multi-turn/agentic workloads is a
real, general risk — Aegis's `embedding_text()` already narrows to system prompt + last
user message specifically to reduce this (LiteLLM embeds the whole array), which is the
more defensible design, not something to weaken to match LiteLLM's approach.

### 2.2 Bifrost (Maxim AI)

*Source: github.com/maximhq/bifrost source (plugins/semanticcache/\*.go,
plugins/governance/\*.go, core/), docs.getbifrost.ai. Apache-2.0, ~7.9k stars, 23+
providers, 100k+ LOC Go. Markets "<100µs overhead at 5k RPS"; the OSS deployment is
effectively single-node (multi-node state sync is Enterprise-only).*

- **Caching (`semanticcache` plugin) — verified from source**: no in-memory L1; a
  "direct" (hash) path and a "semantic" (embedding) path, **both stored in the same
  swappable external vector store** (Redis/Valkey, Qdrant, Weaviate, Pinecone). Direct
  path: `request_hash` = xxhash64 of deeply-sorted canonical JSON (`input` lowercased +
  trimmed, `params`), with set-shaped fields (tools, stop sequences) sorted before
  hashing (map-iteration order would otherwise cause silent misses), plus a separate
  `params_hash`; the entry ID is a deterministic **UUIDv5 over (cache key, request_hash,
  params_hash, [provider, model])** — every filter is baked into the ID, so the exact
  lookup is a single O(1) point-get. Defaults: TTL 5m, semantic threshold 0.8. Semantic
  path (only on a direct miss): embedding through the gateway's own provider stack, then
  nearest-neighbour with **hard filters on cache key, `params_hash`, and optionally
  provider/model** — a near-duplicate prompt under different sampling parameters can
  never cross-match. Per-request headers override TTL/threshold/no-store.
- **Scoping**: a mandatory `x-bf-cache-key` header (tenant/session namespace) or the
  cache bypasses entirely; no per-team cache configuration surface in OSS.
- **Streaming**: an accumulator buffers chunks and writes exactly one entry on the final
  chunk; hits replay chunk-by-chunk; a flag prevents re-caching a replayed hit. Writes
  are async — the first identical request is always a miss.
- **Multi-turn guard**: `conversation_history_threshold` (default **3**) skips caching
  once a conversation exceeds N messages — a cheap correctness guard against exactly the
  stale-answer risk LiteLLM's own semantic-cache warning describes (§2.1).
- **Routing & retries**: per-request fallback chains where each rung re-runs the full
  pipeline with its own retry budget; **three-way error classification** — 401/402/403
  kill the credential and rotate with *no* backoff, 429 rotates *with* backoff
  (account-level quota), 5xx/network retries the same key with jittered exponential
  backoff; all credentials dead → a distinct `upstream_credentials_exhausted` error.
  Circuit breakers and the adaptive (5s-recomputed) load balancer are Enterprise-only;
  OSS routing is weighted-random key selection.
- **Governance**: Customer → Team → Virtual Key → Provider-config nested budgets (float
  USD, *not* integers), rate limits checked before budgets, **no cost reservation**
  (in-flight spend can overshoot a limit), async post-call charging with
  `RequestID+AttemptNumber` idempotency, rolling or UTC calendar/fiscal windows, and
  **temporary budget overrides** (`max_limit + override_amount` for N cycles, without
  mutating the stored config). OSS governance state is per-node; multi-node unsupported.
- The **Complexity Router** (OSS, beta) is Bifrost's analogue of our classifier: embeds
  the last user message against ≤750 reference phrases, abstains below a similarity
  floor, and applies an **upward-only ratchet per session** (never downgrade
  mid-session; 24h expiry; recognizes Codex/Claude Code session headers) — independently
  converging on the same protect-quality instinct as our mode ladder's complex band.
- **"Tool schema pruning" (from third-party comparison tables): not found** in the OSS
  repo or docs — only MCP tool include-list narrowing exists. Treat the claim as
  unverified or Enterprise marketing.

**Worth adopting**: the `params_hash` hard filter on semantic lookups (§3.9 — the single
most valuable finding in this survey for us); `conversation_history_threshold` (§3.10);
three-way retry classification with credential rotation (§3.14); calendar/fiscal budget
windows + temporary overrides (a governance nicety our fixed rolling windows lack);
the fully-scoped deterministic-ID trick if we ever move the exact tier into Qdrant
itself.

### 2.3 Kong AI Gateway

*Source: developer.konghq.com (AI Gateway v2 docs), github.com/Kong/kong plugin tree.
Researched from primary docs; plugin source for the headline features is **Enterprise,
closed-source** — the OSS repo ships only 6 AI plugins (proxy, prompt-guard,
prompt-template, prompt-decorator, request/response transformer).*

- **Caching (Enterprise `ai-semantic-cache`)**: Redis (Redis Stack/Valkey) or
  Postgres+pgvector backend. Embeds the trailing `message_countback` messages (default
  **1**, range 1–1000) with per-role ignore flags (`ignore_system_prompts` etc.).
  `cache_ttl` default **300s**. `exact_caching` flag exists but the docs state similarity
  matching still runs regardless — and the exact-hash key composition is **not
  documented**. `stop_on_failure: false` default: a cache outage never fails the LLM call
  (same philosophy as ours: corrupt entry = miss).
- **Prompt compression (Enterprise)**: LLMLingua-2 via a **sidecar Docker service**
  (private Cloudsmith image, Kong-support token required). Compresses tagged spans or the
  whole prompt; ratio- or target-token-driven. No published quality/latency benchmarks.
- **Dollar-based limiting — verified, but weaker than ours**: `tokens_count_strategy:
  cost` charges per-1M input/output rates, sliding/fixed/calendar windows, redis/local/
  cluster counters, `partition_by` model/provider, `X-AI-RateLimit-*` headers. **Cost is
  counted post-response** ("reflected during the next request") — an over-budget request
  still completes, and model limits bind on the *requested* model, so a failover bypasses
  them. Aegis's pre-dispatch atomic reservation is strictly stronger.
- **Routing (v2 `ai-model.config.balancer`)**: weighted RR, consistent-hashing on a
  header, least-connections, **lowest-usage (by tokens *or cost*)**, **lowest-latency
  (peak EWMA, `tpot` vs `e2e`)**, **semantic** (embeds the prompt and matches it against
  target *model descriptions* in a vector DB), and priority groups (tiered failover).
  Health: `max_fails` counts *total* failures in `fail_timeout` (not consecutive), reset
  only on success after the window — sticky-unhealthy by design.
- **Model cost management**: per-model cache_read cost + **TTL-tiered cache_write costs**
  and a `context_window_factor` for >200k pricing — a more complete pricing model of
  provider prompt caching than most.

**Worth adopting**: trailing-N-messages + role-ignore embedding knobs (finer control
than our fixed system+last-user); cache-status labels on cost/token metrics (we record
cache outcomes but don't label cost by tier); semantic *routing* (prompt embedding vs
model descriptions — pairs naturally with our existing TaskDomain classifier); total-
failure health counting as a complement to consecutive-failure breakers.

### 2.4 Portkey & Cloudflare AI Gateway

*Source: portkey.ai/docs (product/ai-gateway/cache-simple-and-semantic), primary.
developers.cloudflare.com/ai-gateway (features/caching), primary. Grouped together: both
are managed-first products with the same core caching pattern — exact match ahead of
anything smarter — implemented at opposite ends of the sophistication spectrum.*

**Portkey** runs **two-tier caching**: exact match on the full request body first
(`messages`/`prompt`, `model`, `temperature`, `max_tokens`, every other parameter, plus
metadata headers and namespace), and semantic search **only on a miss** — the same
"cheap check first, expensive check only if needed" order Aegis's own three-tier lookup
already follows (exact → durable → semantic). The semantic embedding pipeline is
configurable across OpenAI/Azure/Gemini/Vertex Embeddings with a vector store of Milvus or
Pinecone, default similarity threshold **0.95**, and a semantic hit still requires an exact
match on model/temperature/max_tokens plus at least one user message — notably, **a
changed system prompt does not affect a semantic hit** (only the user-facing text is
compared). TTL is governed by an **org-wide ceiling** (60s–90 days, default 7 days) that a
request-level `max_age` may only lower, never raise — a governance pattern Aegis's own
fixed `AEGIS_*` env-var TTLs don't offer today. Semantic caching is capped at ≤4 messages
and 8,191 tokens.

**Cloudflare AI Gateway** is the blunt-instrument end: **exact-match only**, computed as
`SHA-256(provider + endpoint + model + auth header + full request body)`. No semantic
layer exists — the docs list it as a stated future feature, not a current gap being hidden.
TTL ranges 60 seconds to 30 days (default 5 minutes if unset). What's genuinely useful here
is the **per-request control surface**, exposed as three ordinary headers:
`cf-aig-skip-cache` (bypass entirely), `cf-aig-cache-ttl` (override duration), and
`cf-aig-cache-key` (**explicit override** — lets a caller group two requests it considers
equivalent under one cache bucket, deliberately, rather than relying on the gateway's own
fingerprint to happen to match).

**Worth adopting**: Portkey's org-wide TTL ceiling with a request-level-may-only-lower
override — cheap to add now that the admin console (session 16) already has a place to put
an org setting, and closes a real gap: Aegis's hot/durable TTLs are fixed process config
today, not something an org or an admin can tune per-tenant. Cloudflare's explicit
`cache-key` override is the same idea LiteLLM's `namespace` field expresses (§2.1) —
worth building once, serving both use cases (force a cache-key group, or force a fresh
answer).

### 2.5 OpenRouter

*Source: openrouter.ai/docs (primary). Managed service, not self-hostable — the ideas are
the value here.*

- **Default routing** (the interesting one): filter to providers without a significant
  outage in the last **30 seconds**, then among stable low-cost candidates **select
  weighted by the inverse square of the price** — load-spreading across cheap providers
  rather than hammering the single cheapest. Everything else is fallback order. Knobs:
  `sort` (price/throughput/latency), percentile thresholds (`preferred_max_latency`,
  `preferred_min_throughput` as p50–p99 objects over a rolling 5-minute window — misses
  *deprioritize*, never exclude), quantization preference, `max_price`, `data_collection`,
  ZDR filtering, `partition: none` (sort globally across fallback models, not per-model).
- **Resilience**: model-level fallback array (any error triggers the next model — context
  overflows, moderation, 429s, downtime); billing follows the model actually used.
  Platform 429s carry `X-RateLimit-Limit/Remaining/Reset`; `Retry-After` set when every
  attempted provider returned a retry hint; **the original provider's status code is
  preserved in `error.metadata.provider_code`** — normalized rate-limit transparency
  across wildly different upstreams.
- **Caching**: full Anthropic `cache_control` passthrough **plus cross-provider
  translation** (Anthropic `cache_control` ↔ OpenAI `prompt_cache_breakpoint`, Bedrock
  conversion). Provider **sticky routing when cache reads are cheaper than prompt
  tokens** — session identified by hashing first system + first user message (or an
  explicit `session_id`), stickiness expires after 10 idle minutes. Billing multipliers
  per provider modeled (Anthropic write 1.25×/2×, read 0.1×; DeepSeek read 0.1×; OpenAI
  read 0.25–0.5×). **New: a gateway-side exact response cache** (`X-OpenRouter-Cache:
  true`, opt-in; key = API key + model + endpoint + streaming mode + SHA-256 of body;
  only 200s; TTL 300s default / 86400s max; hits free; no coalescing; disabled under ZDR).
- **Metadata**: models.dev (community, MIT) maintains per-model TOML with per-provider
  pricing including **cache-read and cache-write rates**, context limits, capability
  flags — an open data source Aegis's pricing table could diff against (we already store
  an OpenRouter reference table; this is a second, structured one).

**Worth adopting**: inverse-square price-weighted load-spreading (our router picks THE
cheapest — a thundering-herd on one provider); normalized `X-RateLimit-*` + preserved
`provider_code` on errors; cache-aware provider stickiness (we pin the *model* for KV
affinity; OpenRouter additionally sticks the *provider* when the provider's own cache
read is the cheap path); percentile (p50–p99) latency thresholds over a short rolling
window instead of a single EWMA.

### 2.6 Not Diamond

*Source: docs.notdiamond.ai, github.com/Not-Diamond (SDKs open-source; the router itself
is a hosted closed model).*

- Routing is a **server-side API call** (`/v2/modelRouter/modelSelect`) returning one
  chosen `{provider, model}` — the SDKs are thin clients; the caller uses their own keys.
- A continuous **`cost_quality_tradeoff` knob (0–10)**: 0 = quality-first, 10 = always
  cheapest, blended in between. This is a nicer surface than our four discrete modes for
  API-tier customers who want to tune the dial themselves.
- **Custom routers**: tenants upload (input, response, score) triples — evaluator-agnostic,
  minimum 15 samples — and get a hosted router trained in minutes. A feedback loop via
  `session_id`. Architecture undisclosed, but their open research repos (IRT-Router ACL'25,
  RoRF random-forest routing) hint at classifier-based per-prompt routing.
- Their Code router claims "reduces long-horizon coding-agent cost by 30%+" (marketing,
  unverifiable).

**Worth adopting**: the continuous tradeoff knob (a superset of our mode ladder, cheap to
expose per-key alongside `default_routing_mode`); the scored-feedback loop concept —
which our bandit already implements in-house and *keeps on our infrastructure*, a genuine
advantage over Not Diamond's hosted model for enterprise buyers.

### 2.7 Helicone

*Source: github.com/Helicone/helicone + docs.helicone.ai (primary). Apache-2.0; the
gateway itself runs on Cloudflare Workers with ClickHouse analytics off the critical
path. (This section replaced an earlier from-memory draft flagged low-confidence —
everything below is docs-verified.)*

- **Caching: exact-match only, edge-replicated** — no semantic layer. Stored in
  Cloudflare Workers KV (300+ PoPs), not Redis or ClickHouse. Key = hash of the cache
  seed + request URL + **full request body** + selected headers + bucket index. The
  control surface is ordinary headers: `Helicone-Cache-Enabled`; `Cache-Control:
  max-age` (default 7 days, max 365); `Helicone-Cache-Bucket-Max-Size` (default 1, max
  20 — a bucket >1 stores *multiple* responses per key and serves one at random, a
  deliberate diversity compromise for eval/test workloads); `Helicone-Cache-Seed` (a
  namespace; changing it pseudo-invalidates); and **`Helicone-Cache-Ignore-Keys`: a
  comma-separated list of JSON fields excluded from the hash** — a caller whose agent
  framework injects a per-turn `timestamp` or `prompt_cache_key` into every request can
  exclude those fields and still hit the cache.
- **Router**: configured entirely in the model string — `"gpt-4o-mini"` auto-routes to
  the cheapest provider with instant failover; `"model/provider"` locks (no failover);
  `"model/azure/<deployment>"` pins a BYOK deployment; `"a,a/b,c"` is an explicit
  ordered fallback chain; `"!openai,..."` excludes. Failover triggers: 429, 401, 400,
  408, 500+.
- **Rate limits**: an IETF-style policy header (`"quota;w=<seconds>;u=<request|cents>;
  s=<segment>"`) — **`u=cents` is spend-based rate limiting enforced at the edge** —
  scoped globally, per-user, or per-property; strictly windowed, **no cumulative
  budgets**, no soft/hard distinction; 429 with `Helicone-RateLimit-*` response headers.

**Worth adopting**: `Ignore-Keys` (volatile-field exclusion) is the perfect complement to
our cache-bust *detection* — today we can tell a customer "your framework busts your own
provider cache" but cannot offer them the fix (§3.12); response buckets are a cheap
diversity feature; the normalized rate-limit response headers echo OpenRouter's pattern
(§2.5, §3.7).

### 2.8 GPTCache

*Source: github.com/zilliztech/GPTCache, primary. A caching **library**, not a gateway —
several of the products above (and possibly Bifrost) are plausibly built on or inspired by
it; useful here as the reference architecture for "what a well-factored cache module looks
like," independent of any one company's marketing.*

- **A staged, fully swappable pipeline** (order fixed in `cache.init`, source-verified):
  enable-gate → **pre-process / context selection** (what text represents the request —
  `last_content`, `all_content`, template-parameter hashing, plus RAG-context modes
  including LLM-filtered `selective_context` and `summarization_context`) →
  **embedding** (ONNX `paraphrase-albert-onnx` bundled; OpenAI/HF/Cohere/
  SentenceTransformers/fastText) → **vector recall** (top-k; FAISS/Milvus/Qdrant/Redis/
  pgvector/…) → **similarity evaluation / rerank** (vector distance, an ONNX
  cross-encoder duplicate detector, Cohere rerank, time-weighted) → **session filter** →
  post-process → scalar cache storage (SQLite default; Redis/Postgres/…) → **eviction**
  (LRU/FIFO/LFU/random, in-process or Redis-backed).
- The two stages most products dropped when they copied this pipeline are the two most
  worth knowing: **context selection** — deciding *what embeds* is a design decision with
  correctness consequences; Aegis's system-prompt + last-user-message choice
  (`semantic::embedding_text`) is a context-selection policy, and a deliberate one — and
  the **session filter**: a hit is suppressed if that answer was already served within
  the *same conversation*, cheap insurance against the stale-repeat problem (§3.10).
- **A single flat similarity threshold** for every request shape — configurable, but not
  adaptive. Unlike Aegis's `adaptive_threshold` (`cache/semantic.rs:335`: Code 0.96 /
  Reasoning 0.92 / Language-General 0.82–0.88), a genuine point of difference in Aegis's
  favor.
- **Real eviction policy choice** (LRU/FIFO/LFU/random) — the one thing GPTCache does
  structurally that Aegis's semantic tier does not: `SemanticCache` has no eviction, TTL,
  or capacity bound of any kind today (§3.1). GPTCache's own documented weakness is a
  caution for ours: its eviction counted entry *lines*, not bytes — a self-documented
  OOM risk.
- **Temperature-aware probabilistic bypass** (post-process `temperature_softmax`:
  temperature 0.0 always serves the cached answer, toward 2.0 increasingly bypasses).
  Aegis independently arrived at the same instinct as a hard cutoff
  (`CACHE_TEMPERATURE_CEILING = 0.7`); the binary cutoff is simpler to test and to
  explain, and not obviously worse for a product whose pitch is auditable savings — a
  probabilistic cache decision would be harder to explain to a customer asking "why
  wasn't this cached."

**Worth adopting**: an eviction/expiry policy for the semantic cache tier, full stop — see
§3.1; the session-filter concept, folded into §3.10's multi-turn guards.

### 2.9 Experiential

*Source: github.com/experientiallabs/experiential, source-verified
(`exp/runtime/gateway/prompt_cache_affinity.py`, `budgets.py`,
`native/src/waterfall.rs`), experientiallabs.ai. Early-stage (repo created 2026-06),
~3.4k stars. Architecturally a **hybrid** — Python control plane plus a Rust native data
plane compiled as a Python extension (PyO3) — not the pure-Rust gateway its positioning
can make it appear.*

- **No response cache at all — instead, provider prefix-cache affinity.** The caching
  story is `prompt_cache_affinity.py`: hash the conversation's stable *stem* (the leading
  system/developer messages), tenant-namespaced as SHA-256(org, identity, stem) → an
  `xpl-…` routing hint that lands same-stem requests on the provider node holding the
  warm prefix cache. Their cited measurement: shared-stem turns hit the provider cache
  2/8 without the hint vs 7/8 with it. Same instinct as our conversation affinity (§1.2)
  with a different anchor — and a third independent datapoint (with OpenRouter §2.5 and
  OmniRoute §2.10) that provider-prefix-cache affinity is where the field converges.
- **Streaming waterfall failover semantics** (Rust, `waterfall.rs`): an ordered ladder
  of deployments where **no failover happens after the first semantic event reaches the
  caller**; refusal deltas are buffered (≤64KB / 256 events) so a refusal-only attempt
  can fail over invisibly; and each attempt's **first-byte timeout allowance scales with
  input size** (flat base + slope × bytes/4), so a legitimate large prefill is not
  misclassified as a dead lane.
- **Budgets done the Aegis way** — the closest peer to our own model anywhere in this
  survey: integer micro-USD, four nested scopes, **atomic reserve-before-admit then
  settle**, an explicit lenient/strict policy for unpriced attempts, backfill of a new
  limit against the period's prior attempts, and a **20% long-context pricing margin**
  (inputs within 20% below a long-context tier reserve at the premium rate, preventing
  settle-time overruns at exactly the boundary our Gemini `LongContextTier` models).
- **The learned router** (the headline): collects OTel traces as requests flow through;
  `exp build` compiles them into a per-customer routing policy, and can fine-tune an
  open model the customer owns via Tinker.

**Worth adopting, as a direction not a task**: the same instinct as our bandit, scaled
up — see §4.2. Concretely adoptable now: the 20% long-context reservation margin and
unknown-cost policy (§3.13); input-scaled first-byte allowance for streaming attempts
(§3.15).

### 2.10 OmniRoute

*Source: github.com/diegosouzapw/OmniRoute + GitHub API repo metadata + README. **Repo
metadata verified via API: 63,176 stars, 8,827 forks, created 2026-02-13, pushed
2026-09-09 — genuinely major, not vaporware.** TypeScript, MIT, one OpenAI-compatible
endpoint aimed at coding agents. Self-reported operational numbers ("1.47B free
tokens/month", "352 providers", "15–95% compression savings") remain UNVERIFIED and read
as marketing; the mechanics below are what the project documents.*

- **Caching**: a semantic response cache, a `cache-optimized` combo strategy, and
  **`cacheAffinity`** — pinning repeat prompt prefixes to the same upstream account so
  *that provider's own* prefix cache stays warm — plus cache-savings telemetry headers.
  The third independent convergence on provider-prefix-cache affinity in this survey
  (with Experiential §2.9 and OpenRouter §2.5). Aegis's version (§1.2) pins to the exact
  *model* that built the KV cache — the technically correct granularity — and
  additionally detects the far more common adjacent failure mode: agent frameworks
  busting their own prefix cache with fresh timestamps/UUIDs (`engine::cache_bust`) —
  detection nobody else surveyed does.
- **Routing**: 19 named strategies, including **reset-aware routing keyed to provider
  quota-reset windows** (steer toward a provider whose quota window just rolled over —
  an idea nothing else in this survey has) and quota-aware 4-tier fallback
  (Subscription → API → Cheap → Free); provider circuit breakers, per-key cooldown +
  backoff, and per-model lockout — one failing model is isolated without cascading to
  sibling models on the same provider.
- **"Fusion"**: fan a request out to a panel of models, then a judge model synthesizes
  one answer — the one genuinely distinct capability in this survey that nothing else,
  including Aegis, has (§4.2).
- **"Auto"** (claimed multi-factor composite across health/quota/latency/task-fit) is
  conceptually what Aegis's `select_at_tier` already does, with real weights instead of
  an unverified "16 factors."

**Worth adopting, cautiously and on the idea's own merits**: reset-aware routing (needs
per-provider quota-window knowledge we don't model yet — a real, cheap, novel edge);
per-model lockout as a health granularity between provider and credential; Fusion-style
ensemble as a speculative later mode (§4.2). **Not adopting**: the free-tier-key
arbitrage business model — a different product entirely from a paid B2B gateway with
contractual provider relationships and savings-share billing.

---

## 3. Gap analysis & proposed changes

Ranked by a mix of risk and how cheap the fix is, drawing on every competitor above, not
just one.

> **Recommended build order** (the section numbers are append-order from two research
> passes; this paragraph is the actual priority): **§3.9 and §3.1 first** — both close
> correctness holes in the semantic tier, which is about to become reachable for the
> first time (the remote-embedding opt-in shipped session 15), so its guards should exist
> before traffic can reach it. Then §3.2/§3.12/§3.3 (cache control surfaces), §3.10
> (multi-turn guards), §3.11 (load-spreading), §3.4–§3.7 (routing signals, error
> transparency), and §3.13–§3.15 (budget/streaming hardening) in that order.

### 3.1 The semantic cache tier has no eviction, TTL, or expiry at all — highest priority

`cache::semantic::SemanticEntry` carries a `stored_at` timestamp already, but nothing ever
reads it back to expire an entry. Every product surveyed that ships a semantic cache has
*some* answer to "when does this stop being trusted" — GPTCache's explicit eviction-policy
choice (§2.8), Portkey's org-wide TTL ceiling (§2.4). Aegis's own durable tier, two files
over, has exemplary discipline here (sliding TTL, scheduled purge, promote-only-on-proof)
and the semantic tier — arguably the *more* sensitive of the two, since a stale semantic
hit degrades silently rather than simply missing — has none of it.

**Proposed**: give `SemanticCache` the same sliding-TTL-plus-scheduled-purge shape
`DurableCache` already has, using the `stored_at` field that already exists. Mostly wiring
an existing timestamp into the existing purge worker, not new infrastructure.

### 3.2 No per-request cache control

LiteLLM (§2.1) and Cloudflare (§2.4) both ship this as ordinary request metadata/headers:
force a fresh answer (`no-cache`), skip storing (`no-store`), override the TTL, or
explicitly bucket two prompts together under one cache key (`namespace` / `cache-key`).
Aegis's `ExactCache` takes one fixed TTL at construction and `fingerprint::compute()` has
no namespace input — a caller has no way today to say any of this.

**Proposed**: a small `x-aegis-cache-control` request header, parsed into a struct threaded
through `cacheability()` and folded into `fingerprint::compute()` as an optional namespace
segment. Additive, no schema change.

### 3.3 Cache TTLs are global process config, not per-tenant policy

Portkey's org-wide TTL ceiling (a request may only ask for *less* than the org default,
never more) is a real governance pattern Aegis lacks — today's `AEGIS_CACHE_TTL_SECS` and
`durable_cache_ttl_days` are fixed at process start for every tenant. Now that the admin
console exists (session 16), this is a cheap, natural extension.

**Proposed**: `default_cache_ttl_seconds` / `max_cache_ttl_seconds` on org settings, surfaced
through the existing `PATCH /api/org` and `PATCH /api/admin/orgs/{id}`.

### 3.4 Provider health is a smoothed mean, with no tail signal

OpenRouter (§2.5) deprioritizes — never hard-blocks — a provider past a p50/p75/p90/p99
latency or throughput cutoff over a rolling window. Aegis's `HealthScore` is a pure EWMA of
the mean (α=0.2); a provider with occasional severe outliers amid mostly-fast responses
won't move that average much, but will hurt every streaming/agentic caller who lands on the
slow tail.

**Proposed**: track a rolling p90 (or a simple bucketed histogram) alongside the existing
EWMA, contributing a secondary, independent penalty.

### 3.5 No per-account health tracking within a single provider

OmniRoute's (§2.10) account-level cooldown tier is more granular than Aegis's current
per-*provider* health scoring — relevant once an org holds multiple credentials for the
same provider (the schema already allows it; nothing currently distinguishes their health).

**Proposed**: extend `fallback::HealthScore` to key on `(provider, credential_id)` rather
than `provider` alone, for orgs with more than one credential per provider.

### 3.6 No routing mode that optimizes purely for speed

The existing five modes (`passthrough`/`quality`/`balanced`/`economy`/`auto`) cover cost
and quality trade-offs; nothing says "fastest candidate right now, cost aside" — the exact
thing OpenRouter's `sort=latency` and LiteLLM's latency-based strategy exist to offer, and
what a voice agent or real-time chat customer would actually want. Not Diamond's continuous
`cost_quality_tradeoff` knob (§2.6) is a related, larger idea: a dial instead of discrete
modes.

**Proposed, small**: a sixth mode reweighting the existing composite score toward
`health.latency_ms` almost exclusively — no new subsystem, the signal already exists.
**Proposed, larger, later**: consider whether a continuous 0–10 dial (Not Diamond's shape)
is worth exposing per-key alongside the discrete modes, once the field-tested demand for it
is clearer than it is today.

### 3.7 No caller-side normalized error/rate-limit metadata

OpenRouter (§2.5) preserves the *original* provider's HTTP status in
`error.metadata.provider_code` while also emitting its own normalized
`X-RateLimit-Limit/Remaining/Reset` — a customer's client code gets one consistent
rate-limit contract across wildly different upstreams, without losing the original signal
for debugging. Not currently something Aegis's client-facing error responses expose in a
structured way.

**Proposed**: worth a follow-up audit of `AegisError`'s HTTP responses specifically for
rate-limit and provider-failure cases, once the higher-priority items above are done.

### 3.8 Compression is lossless-only, by design — the market is trending lossy

Kong's "AI Prompt Compressor" (LLMLingua-2 via a sidecar) and OmniRoute's 12-engine
"Compression Studios" both trade some answer fidelity for bigger token savings. Aegis's own
`engine::compressor` states its constraint explicitly: compression must be "lossless in
effect," and every current transform honors that. This is a real design decision worth
keeping as the default, not something to abandon for a bigger savings number — see §4.

**Proposed, if built at all**: a clearly-labeled, explicitly opt-in "aggressive" mode a
customer turns on knowingly. Never the default. Needs its own eval harness and ADR before
any lossy technique ships, per this project's standing rule on new eval/ML infrastructure —
the same gate already invoked for the semantic-cache and cascade/regret-detection work.

### 3.9 Semantic hits ignore model and sampling parameters — correctness, highest priority

`SemanticCache::get` (`cache/semantic.rs:361`) searches purely by embedding + threshold,
and `SemanticEntry` records no model or sampling parameters. So "same wording, different
settings" — temperature 0.0 vs 0.5, `max_tokens` 100 vs 4000, or the identical prompt
sent to a *different requested model* — correctly misses the exact tier (different
fingerprint) and then hits the semantic tier anyway, serving an answer computed under
different conditions. Every surveyed implementation that thought about this guards it:
Portkey requires an exact match on model/temperature/max_tokens even for a semantic hit
(§2.4); Bifrost hard-filters on `params_hash` and optionally provider/model (§2.2).

**Proposed**: store the requested model and a params digest on `SemanticEntry` (as Qdrant
payload fields), and filter the similarity search on both. Small change; closes the last
unguarded boundary of the tier.

### 3.10 No multi-turn / stale-answer guards on the semantic tier

Three products independently guard against serving a stale or self-repeating answer
inside one conversation: Bifrost's `conversation_history_threshold` (skip caching past N
messages, default 3 — §2.2), GPTCache's session filter (suppress a hit already served in
this session — §2.8), and LiteLLM's explicit "poor fit for multi-turn/agentic workloads"
warning (§2.1). Aegis has none: a 40-turn agent conversation whose final turn resembles
turn 3's question can be served turn 3's answer.

**Proposed**: a message-count ceiling for semantic lookup *and* store (Bifrost's default
of 3 is a reasonable start), plus recording the conversation key so a hit can be
suppressed when that exact conversation already consumed it. Cheap, and it directly
protects the agentic workloads that are our target market.

### 3.11 Winner-takes-all selection concentrates traffic on one provider

`select_at_tier` sorts and takes the best candidate — every request with the same inputs
lands on the same provider until its health degrades. OpenRouter's default instead
selects among stable low-cost candidates **weighted by the inverse square of price**
(§2.5), spreading load and surviving the cheapest provider being briefly slow; LiteLLM's
`lowest_latency_buffer` (§2.1) is the same instinct applied to latency.

**Proposed**: among candidates within a band of the best effective price (the existing
25% domain band is the natural precedent), draw weighted by `1/price²` rather than taking
the first. Deterministic per-request behaviour — which our reproducible decision traces
need — is preserved by seeding the draw with the request id.

### 3.12 Detection without remedy: volatile fields can't be excluded from the hash

We detect the volatile system-prompt fields (timestamps/UUIDs) that bust provider prefix
caches (`engine/cache_bust.rs`, detect-only by design). Helicone's `Ignore-Keys` (§2.7)
is the remedy shape: a caller-declared list of JSON fields excluded from the cache hash,
so a framework-injected `timestamp` stops defeating *our* exact tier too, not just the
provider's.

**Proposed**: an opt-in ignore-fields list (per-org setting and/or request header),
normalized out in `fingerprint::compute()`. Must be opt-in: it changes the hash, so
enabling it invalidates that tenant's existing cache entries by design.

### 3.13 Reservation edge cases: long-context margins and unpriced models

Experiential (§2.9) hardens the same reserve-then-settle model we use with two details we
lack: reservations for inputs within 20% below a long-context price tier are taken at the
premium rate — preventing settle-time overruns at exactly the boundary our Gemini
`LongContextTier` models sit on — and unpriced models get an explicit lenient/strict
policy, where our pricing-miss fallback reserves **$0**, i.e. under-reserves precisely
when we know least.

**Proposed**: a boundary margin on tiered-price projections in `budget::project_cost`,
and a config for unpriced-model reservations (strict = refuse, lenient = reserve at a
high default). Both are small extensions of existing code.

### 3.14 Retry classification lumps credential death with transient failure

Bifrost (§2.2) splits errors three ways — 401/402/403 kill the credential (rotate
immediately, *no* backoff), 429 rotates with backoff, 5xx retries in place. Aegis's
`fallback::is_retryable` treats 429/408/5xx identically against the same provider, so a
dead BYOK credential burns the full retry budget plus backoff on every request before
fallback fires.

**Proposed**: classify auth failures as rotate-now (skip backoff, mark the credential
dead for the remainder of the request), keep 429/5xx as in-place retries; with
per-credential health (§3.5) the rotation has somewhere to record what it learned.
Bifrost-style temporary budget overrides and calendar-aligned windows are a natural
governance follow-on.

### 3.15 Streaming attempts share one blunt timeout

Experiential (§2.9) scales each streaming attempt's first-byte allowance by input size
(flat base + slope × bytes/4) so a large prefill isn't misread as a dead lane, and
freezes failover once the first event has reached the caller.

**Proposed**: an input-scaled first-byte allowance inside `open_stream_with_fallback`,
and an explicit test asserting no failover is attempted after first byte-out (we believe
our streaming path already freezes post-first-byte — that belief should be a test, not a
belief).

---

## 4. What we deliberately keep (differentiation)

### 4.1 Not adopting

Adopting the field's *ideas* does not mean adopting the field's *defaults*. Three explicit
non-adoptions, and the reasoning for each:

1. **Lossless-only compression stays the default.** The one place a competitor's default
   behavior (Kong, OmniRoute) directly contradicts a principle already written into Aegis's
   own code (`engine::compressor`'s own doc comment: *"compression must be lossless in
   effect"*). A lossy mode, if it ships at all, is opt-in — see §3.8.
2. **No free-tier key arbitrage.** OmniRoute's actual pitch (§2.10) is pooling hundreds of
   providers' free-tier keys into a shared quota catalogue — a personal-use arbitrage tool,
   not a fit for a paid B2B gateway built on contractual provider relationships and
   savings-share billing. A different business, not a feature gap.
3. **Not Diamond's and Kong's headline routing claims stay unadopted, for lack of anything
   concrete to adopt.** Neither discloses a real routing mechanism in public — Not
   Diamond's is a hosted black-box model; Kong's semantic-routing and lowest-usage/latency
   balancer are Enterprise-only with no published algorithm. Aegis's own routing is already
   *more* transparent than either: a published `routing_reason`, an explicit domain/
   complexity classifier, and a persisted, human-readable per-request decision trace
   (shipped session 16). There's nothing to extract from either beyond the framing both
   already validate — predicting the right model per request, cheaply, is the right problem
   to be solving — which Aegis is already solving, and showing its work while doing it.

### 4.2 Speculative, explicitly not scoped now

Two ideas from the survey that are genuinely interesting and genuinely *not* ready to
build — flagged here so they're on record rather than lost, not because either is close to
a decision:

1. **A Fusion-style ensemble routing mode** (OmniRoute, §2.10; unverified source, real
   idea): fan a request out to a panel of models, then a judge model synthesizes one
   answer, for the rare case where cost genuinely doesn't matter and correctness does. A
   real, distinct capability nothing in Aegis or the rest of this survey has. Would need its
   own design pass — judge-model selection, cost/latency budget for the fan-out, and almost
   certainly its own plan gate (Enterprise-only) given the multiplied provider cost.
2. **Traffic-informed distillation** (Experiential, §2.9): periodically training a small
   in-house classifier — or eventually a distilled model — from Aegis's own accumulated
   routing outcomes, as a much larger extension of what the UCB1 bandit already does live
   and lightly. Not a small project; needs its own ADR per this project's standing rule on
   new eval/ML infrastructure before any code, the same gate already invoked for the
   semantic-cache and cascade/regret-detection work.

### 4.3 What Aegis already does better than the field

What the survey confirms Aegis is already ahead on, not merely competitive — each
independently verified against the actual module, not assumed from the architecture doc:

- **A three-tier cache no competitor surveyed matches.** Hot exact (Redis) → durable
  encrypted, promote-only-after-proof (Postgres) → domain-adaptive semantic (Qdrant).
  Portkey's two-tier (exact-then-semantic) is the closest analogue in this survey and still
  lacks the middle "prove it repeats before paying to keep it encrypted" step.
- **Domain-adaptive semantic threshold** (0.82–0.96 by task domain) where every other
  product surveyed — Portkey (0.95 flat), GPTCache (0.2 flat, configurable but still one
  number) — uses a single flat number for every request shape.
- **Structural tenant isolation**: `org_id` is hashed *into* the cache fingerprint, not
  checked as a filter after lookup — no code path, including a future refactor that drops a
  `WHERE` clause, can let one tenant's key collide with another's. None of the products
  surveyed describe this level of guarantee in public docs.
- **Conversation-affinity KV-cache pinning, at the correct granularity.** Pins to the exact
  *model* that already built a provider's prompt cache, not merely the account/provider —
  more precise than OmniRoute's own (unverified) prefix-pinning claim — plus active
  cache-bust *detection* (§1.2), which nothing else surveyed does at all.
- **One composite routing decision, not a menu of single-signal strategies.** LiteLLM makes
  an operator choose cost-only *or* latency-only *or* least-busy-only. Aegis folds price,
  graded provider health, bandit-informed outcomes, domain fit, and budget pressure into one
  ranked decision by default, and still exposes five selectable modes for when a customer
  wants to steer it.
- **Budget governance that reports every breach, not just the first.** Matches Bifrost's
  headline nested Customer→Team→Key model (§2.2) and exceeds its publicly documented
  granularity: a 402 names *every* scope breached in one pass, not the first one hit.
- **Integer money with pre-dispatch atomic reservation.** Bifrost budgets in float USD
  with no reservation (in-flight spend can overshoot a limit); Kong's dollar-based
  limiting charges post-response (§2.3); Helicone has no cumulative budgets at all
  (§2.7). Aegis's `i64` micro-cents + `check_and_reserve` + settle-exactly-once is the
  strongest budget mechanics in this survey — Experiential (§2.9) is the only peer, and
  its implementation is single-node SQLite.

Net read: the caching and routing "gap" the founder asked this survey to check for is real
in specific, narrow places (§3), not in the overall architecture — the three-tier cache,
the composite routing decision, and the persisted decision trace are each more
sophisticated than anything documented in this survey, LiteLLM's and OpenRouter's breadth
of *configuration knobs* being the main place the field is genuinely ahead on choice, not
on the underlying mechanism.
