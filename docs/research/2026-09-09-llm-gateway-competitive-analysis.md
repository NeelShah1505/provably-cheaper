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
   replica pays it independently.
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

One subsection per product. §2.7 (Helicone) is flagged lower-confidence — see its own note.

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

*Source: github.com/maximhq/bifrost (module tree), getmaxim.ai/bifrost docs and governance
articles. Open source (Go), commercial hosting available. Markets itself as "50x faster
than LiteLLM" with "<100µs overhead at 5k RPS" — a performance claim, not independently
benchmarked here.*

- **Caching**: advertised as "Semantic Caching... based on semantic similarity to reduce
  costs and latency," implemented as a `semanticcache` plugin inside a `framework/`
  layer that also holds `configstore/`, `logstore/`, and `vectorstore/` — i.e. the vector
  store is a first-class, swappable framework component, architecturally similar to
  GPTCache's pluggable-pipeline philosophy (§2.8) rather than a single hard-coded backend.
  Public docs describe this as "2-layer" (an exact-hash layer ahead of the vector-similarity
  layer) but don't publish the hash construction or default threshold.
- **Governance — a real, hierarchical budget model, close to Aegis's own**: Customer
  (org-wide) contains Teams (department-level) contains Virtual Keys (credential-level),
  and *every level holds its own independent budget, checked and charged in the same pass*
  — a single request is counted against its virtual-key budget, its team budget, and its
  customer budget simultaneously, and the request is admitted only if every level has
  headroom. This is structurally the same shape as Aegis's org/team/user budget scopes
  checked in one atomic pass (`middleware::budget::check_and_reserve`).
- **Routing**: "intelligent request distribution across multiple API keys and providers,"
  automatic fallback across 23+ providers, an "adaptive load balancer" — no scoring
  algorithm published.

**Worth adopting**: nothing new on governance — Aegis's own model already matches this
shape and goes one step further (a 402 names *every* breached scope, not just the first
one hit; Bifrost's public docs don't claim that granularity). The plugin-ized
`vectorstore`/cache architecture is a reasonable structural pattern if Aegis ever needs a
second semantic-cache backend, but is not urgent — Qdrant already serves that role.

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

*Source: this section could not be freshly verified against primary sources — WebFetch/
WebSearch tool access was unavailable for the remainder of this research pass (see the
methodology note at the top of this document; every other section above WAS verified
against a live fetch). What follows is recalled from general knowledge of the product,
not confirmed against current docs, and should be treated as lower-confidence than every
other row in this document until someone re-checks helicone.ai/features/caching directly.*

Helicone is proxy-based LLM observability with caching as a secondary feature, not its
core product (unlike Portkey/Kong/Bifrost, where caching is a headline capability). Caching
is opt-in per request via a `Helicone-Cache-Enabled: true` header, exact-match only (no
semantic layer), with TTL set via a standard `Cache-Control: max-age=<seconds>` header. A
distinguishing feature, if memory serves: a "bucket" mode that stores *several* cached
responses per unique request and returns one at random (or round-robin) rather than always
the same one — a deliberate compromise between "always identical" (a real cache hit) and
"always fresh" (no caching at all), useful for use cases like eval/testing harnesses that
want repeatable-but-not-identical outputs. **Not adopted as a finding**: given this section
is unverified, nothing here should inform a build decision until re-confirmed.

### 2.8 GPTCache

*Source: github.com/zilliztech/GPTCache, primary. A caching **library**, not a gateway —
several of the products above (and possibly Bifrost) are plausibly built on or inspired by
it; useful here as the reference architecture for "what a well-factored cache module looks
like," independent of any one company's marketing.*

- **A five-stage, fully swappable pipeline**: LLM Adapter (normalizes the calling API) →
  Embedding Generator → Vector Store → Cache Storage → Similarity Evaluator. Each stage is
  an interface with multiple implementations — embeddings via ONNX (a bundled
  `paraphrase-albert-onnx` model, ships with the library so it works with zero external
  config), OpenAI, Hugging Face, Cohere, fastText, or SentenceTransformers; similarity
  evaluation via vector distance, a dedicated model-based duplicate detector
  (`albert-duplicate-onnx`), exact string match, or BM25 ranking.
- **A named, configurable similarity threshold** (`Config(similarity_threshold=0.2)`,
  0–1 scale) — a single flat number, unlike Aegis's domain-adaptive threshold
  (`adaptive_threshold`, 0.82–0.96 depending on task domain), which is a real point of
  difference in Aegis's favor: GPTCache and most of the field ship one number for every
  request shape.
- **Real eviction policy choice**: LRU, FIFO, LFU, or random-replacement, selectable —
  this is the one thing GPTCache does structurally that Aegis's semantic cache tier
  currently does *not*: Aegis's `SemanticCache`/`VectorStore` has no eviction, TTL, or
  capacity bound of any kind today (§3.1).
- **Temperature-aware bypass**: higher `temperature` raises the probability of a
  deliberate cache miss, on the reasoning that a caller explicitly asking for sampling
  variety shouldn't reliably get a stored answer. Aegis independently arrived at the same
  idea via a hard cutoff (`CACHE_TEMPERATURE_CEILING = 0.7` — never cached above it, always
  eligible at or below it) rather than GPTCache's probabilistic curve; the binary cutoff is
  simpler to reason about and to test, and is not obviously worse for a product whose whole
  pitch is auditable savings — a probabilistic cache decision would be harder to explain to
  a customer asking "why wasn't this cached."

**Worth adopting**: an eviction/expiry policy for the semantic cache tier, full stop — see
§3.1. GPTCache's specific choice of policy (LRU/FIFO/LFU/random) matters
less than the fact that Aegis has none at all right now.

### 2.9 Experiential

*Source: github.com/experientiallabs/experiential (README), experientiallabs.ai. Small,
early-stage, open source. The one product surveyed here whose core idea is genuinely
different in kind, not just in degree, from what Aegis or any other gateway in this
document does.*

Experiential is a BYOK/self-hosted/marketplace gateway (1000+ models, zero markup) whose
distinguishing feature is that it **learns a router from the customer's own production
traffic**: it collects OpenTelemetry traces as requests flow through, and an `exp build`
command compiles those traces into "a custom router or model optimized for quality, speed,
and cost." Beyond that, it can go one step further and **fine-tune an actual open model the
customer owns** on that same traffic, via an integration with Tinker. Everything else about
it — permissions, per-use-case budgets — is conventional gateway governance, not novel.

**Worth adopting, as a direction not a task**: Aegis's UCB1 bandit
(`engine::bandit`) already does a live, lightweight version of "learn from real
traffic" — it folds real outcome data into routing scores continuously. Experiential's
idea is the much larger version of the same instinct: periodically training an actual
small classifier (or eventually a distilled model) from Aegis's own accumulated routing
outcomes, rather than relying on the hand-tuned classifier alone. This is explicitly a
speculative, large, later-phase idea (§4.2), not something to start now — it would need its
own design work and likely its own ADR given this project's standing rule on new eval/ML
infrastructure.

### 2.10 OmniRoute

*Source: github.com/diegosouzapw/OmniRoute (README). **Read with real skepticism**: the
README makes claims that don't hold up to scrutiny for a project of its apparent size and
maturity — "550+ contributors," a live catalogue of "1.47 billion free tokens/month,"
"16-factor live scoring" with no methodology shown, "36 CLI/agent compatibility." None of
these numbers are independently verified here, and several read as generated/inflated
marketing copy rather than measured facts. What follows extracts the underlying *feature
ideas*, not the numbers — a reasonable idea is still worth having an opinion on regardless
of who claims to have built it well.*

- **"Combos"**: 19 named routing strategies, including cost-optimized (minimize $/request
  from a live pricing catalogue), priority (drain each provider fully before the next), and
  two genuinely distinct *modes*, not just scoring variants — **Auto** (a claimed
  multi-factor composite score across health/quota/latency/task-fit/quality — conceptually
  close to what Aegis's `select_at_tier` already does, though OmniRoute's specific "16
  factors" is unverified) and **Fusion** (fan a request out to a panel of models, then a
  judge model synthesizes one answer) — the latter is a real, distinct capability nothing
  else surveyed in this document has, and nothing in Aegis has either.
- **Multi-layer resilience, three independent tiers**: a provider-level circuit breaker
  (trips on 5xx/408), an account-level cooldown (exponential backoff honouring
  `Retry-After`), and a per-model lockout that isolates one failing model without
  cascading to sibling models on the same provider. The *account-level* tier is more
  granular than what Aegis's shared-key-pool health tracking does today (Aegis's health
  scoring, per §1.3 above, is per-*provider*, not per-account-within-a-provider — relevant only if an org ever holds multiple credentials for the same
  provider, which the schema already allows but nothing currently tracks separately).
- **Prompt-prefix pinning**: routes a reusable prompt prefix consistently to the same
  provider account so *that provider's own* server-side prefix cache stays warm across
  calls. This is a blunter version of what Aegis already does — Aegis's conversation
  affinity (§1.2) pins to the exact *model* that already built the KV cache, which is the
  technically correct granularity (a KV cache is per-model, not merely per-account), and
  Aegis additionally *detects* the far more common failure mode this doesn't address at
  all: an agent framework silently busting its own prefix cache by embedding a fresh
  timestamp/UUID into the system prompt every turn (`engine::cache_bust`, detect-only).
  Nothing surveyed elsewhere in this document does that detection.

**Worth adopting, cautiously and on the idea's own merits, not the source's claims**: a
Fusion-style ensemble mode as an opt-in, expensive "maximum quality" tier — a real gap,
genuinely useful for the rare high-stakes request, and not something copied from a verified
working implementation (§4.2). **Worth adopting, concretely**: per-account (not just
per-provider) health tracking, if/when an org holds multiple credentials for one provider —
currently unaddressed in Aegis, a real and fairly cheap extension of the existing
`fallback::HealthScore` machinery. **Not adopting**: the free-tier-key-arbitrage business
model this project is actually built around — a different product entirely from a paid B2B
gateway with contractual provider relationships and savings-share billing.

---

## 3. Gap analysis & proposed changes

Ranked by a mix of risk and how cheap the fix is, drawing on every competitor above, not
just one.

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

Net read: the caching and routing "gap" the founder asked this survey to check for is real
in specific, narrow places (§3), not in the overall architecture — the three-tier cache,
the composite routing decision, and the persisted decision trace are each more
sophisticated than anything documented in this survey, LiteLLM's and OpenRouter's breadth
of *configuration knobs* being the main place the field is genuinely ahead on choice, not
on the underlying mechanism.
