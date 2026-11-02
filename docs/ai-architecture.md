# AI architecture: routing, caching, compression

How Aegis decides which model answers, when a stored answer may be reused, and how a
long conversation is fitted to a model, before and after the October 2026 rebuild. Every
number here comes from the offline eval harness (`apps/eval`, `scripts/eval.sh`) and is
recorded with its method and caveats in [`docs/evals/HISTORY.md`](evals/HISTORY.md).

> **Status (2026-11-02).** All three engines — `engine::routing`, `cache::v2`,
> `engine::compression` — are **in the production request path** on both wire formats
> (`/v1/chat/completions` and `/v1/messages`, streaming and not), behind
> `AEGIS_ROUTING_STRATEGY`, whose default is `v2`; `legacy` is the kill switch that
> restores the previous pillars without a rollback (decision D-021). Live on the office
> deployment since 2026-10-29.
>
> Measured on the merged tree, so these are the numbers production runs rather than what
> each track measured alone ([`docs/evals/HISTORY.md`](evals/HISTORY.md), 2026-10-27):
>
> | pillar | legacy | v2 |
> |---|---|---|
> | routing — suite passed | 89.5% ±1.7, 4.0 critical downgrades | **94.6% ±0.5, 0.0 critical downgrades** |
> | caching — false hits | 57 | **0** |
> | compression — facts kept | 34.7% (33.3% of critical facts) | **93.8% (100% of critical facts)** |
>
> Routing holds that quality at the same share of passthrough cost (36.6% vs 35.6%).
> Each figure's method and caveats are recorded with the run; the grading is against the
> simulated world model in `apps/eval`, not an LLM judge on production traffic, and
> production-sampled verification is still outstanding.

## In one page

Aegis sits between a company's applications and every LLM provider. Each request passes
three decisions, and the product's value is how well it makes them:

1. **Which model?** Routing predicts, for this request, how likely each capable model is
   to answer acceptably, and picks the cheapest one whose predicted quality is within the
   customer's tolerance of the model they asked for (or of the best model, for `auto`).
2. **Can a stored answer be reused?** Caching reuses an answer only when the new request
   is the same question in the same context, for a caller entitled to it, and the stored
   answer came from a model at least as good as the one this caller would get.
3. **Does the conversation fit?** Compression leaves anything that fits the chosen model
   alone — except lossless clean-up — and only when a conversation outgrows the window
   does it condense the oldest middle turns into a verbatim, quoted summary.

The previous versions optimised the cost line and could not see quality. The rebuild
measures quality first and saves money only where quality is provably preserved:

| pillar | before | after |
|---|---|---|
| Routing (balanced, held-out test split) | 86.6% of requests answered acceptably, 13.4% failures, 4 critical-task downgrades | **97.5% acceptable, 2.5% failures, 0 critical downgrades**, 48% of the cost of always serving the requested model |
| Routing (quality mode) | 91.3% at 77% of passthrough cost | **99.2% at 61%** — matches passthrough quality for 39% less |
| Caching (119 + 50 held-out probes) | **50% of probes got a wrong answer** (other users', other documents', other numbers') | **0 wrong answers in-sample; 4% on the blind held-out run**, 68–70% of true repeats reused |
| Compression (conversation outgrows the window) | 35% of facts kept, 42% of requests valid, 50% of code corrupted, 87% *more* expensive than not compressing | **94% of facts and 100% of constraints kept, 100% valid, no code or image damaged**, 18% cheaper than legacy |

**What this does not yet prove.** The evals run against simulated providers whose
quality profile is a documented assumption (decision D-006); they prove the decisions, not
real answer quality. Live evals need provider keys (founder action FA-001). The datasets
were written by the same team that wrote the pillars; held-out splits and a blind cache set
reduce, but do not remove, that bias.

## How the three work together

```mermaid
flowchart TD
    R[Request] --> P[Profile<br/>task, difficulty ± error,<br/>capabilities, criticality]
    P --> RT[Routing plan<br/>cheapest model within ε<br/>of the reference]
    RT --> CR{Cache rules<br/>cacheable? scope?<br/>semantic allowed?}
    CR -- no --> C
    CR -- yes --> CL[Cache lookup<br/>exact key → context-scoped<br/>semantic + guard]
    CL -- hit, from an equal or<br/>stronger model --> OUT[Answer]
    CL -- miss --> C[Compression<br/>lossless always;<br/>compact only to fit<br/>the routed model]
    C --> X[Call primary model]
    X --> CK{Output checks}
    CK -- fail --> ESC[Escalate to next model<br/>in the plan]
    ESC --> X
    CK -- pass --> ADM{Store?<br/>complete, checked,<br/>not a fallback}
    ADM --> OUT
    X -- provider error --> FB[Fallback: same quality bar,<br/>another provider first]
    FB --> X
    OUT --> FBK[Feedback: checks, regret,<br/>explicit ratings → per-org<br/>ability corrections]
    FBK -.-> RT
```

The order matters and each pillar uses the others' outputs:

* **Routing runs first** because it is pure computation (microseconds) and every later step
  needs its answer. The cache asks "would this cached answer be good enough for the model
  this caller is routed to?" (quality admission), and compression needs the routed model's
  context window.
* **One profile serves all three.** The task type and criticality that routing computes
  also set the cache TTL and never-cache rules and how much compression may remove.
* **The output checks are shared.** The same deterministic checks that make routing
  escalate also decide whether an answer may enter the cache, so a truncated or refused
  answer can neither be served to the user as good nor be replayed to the next one.
* **Compression is cache-aware.** It keeps the provider's prompt prefix byte-stable, so
  the provider's own prompt cache (75–90% discount on repeated input) keeps working;
  routing's cost estimate includes that discount for the model already holding the cache
  (prompt-cache affinity).

## Routing

### Before

```mermaid
flowchart LR
    Q[Last user message] --> K[Substring keyword<br/>score 0..1]
    K --> B{Band}
    B -- simple --> T1[Target tier: Cheap]
    B -- medium --> T2[Target tier: Mid]
    B -- complex --> T3[No substitution]
    T1 --> S[Cheapest model<br/>at or below tier]
    T2 --> S
    S --> UCB[UCB1 bandit<br/>success = HTTP 200]
    UCB --> F[Fallback: 2 cheaper-first<br/>alternates + requested]
```

Quality was a four-value tier label, several of them wrong; "Mid" acted as a ceiling, so
balanced behaved like economy (A-017); the classifier matched `"rust"` inside "trust"
(A-028); health was cross-tenant and counted callers' own 400s (A-018); the bandit learned
from "HTTP 200 = success" (A-025, A-027). Nothing measured whether a routed answer was any
good.

### After — `apps/gateway/src/engine/routing/`

```mermaid
flowchart LR
    REQ[Request] --> PR[profile.rs<br/>12 task types · difficulty<br/>+ fitted error model ·<br/>criticality · needs]
    REG[registry.rs<br/>per-model, per-task ability,<br/>latency, reasoning tokens] --> PL
    PRICE[(Price table)] --> PL
    FB[feedback.rs<br/>per-org ability offsets] --> PL
    H[health.rs<br/>per-credential breakers] --> PL
    PR --> PL[planner.rs<br/>P accept = mean over residuals of<br/>σ((ability − difficulty − r)/s)]
    PL --> PLAN[Plan: primary · escalation ladder ·<br/>fallbacks · degraded flag ·<br/>explanation]
    PLAN --> CHK[checks.rs<br/>empty · truncated · refusal ·<br/>bad JSON · bad tool call ·<br/>loops · wrong language]
```

* **Predicted acceptance per model**, from a per-task ability prior (registry) against an
  estimated difficulty. The difficulty model is a ridge regression on whole-word request
  features, fitted on the train split only; the planner averages over its *held-out error
  distribution* (40 quantiles, heavier for coding/maths/reasoning), so an uncertain
  estimate buys a safety margin instead of a bad bet.
* **The rule:** the cheapest capable model whose predicted acceptance is within ε of the
  reference (the named model, or the best capable model for `auto`). ε = 0.005 quality,
  0.02 balanced, 0.08 economy, ≤ 0.005 for critical requests. A named model is never
  replaced by one more than 0.03 / 0.10 / 0.20 ability below it, whatever the estimate
  says — the estimate's worst misses are large, and this bounds what one costs.
* **Critical requests** (explicit header/policy; medical, legal, financial-integrity,
  security, durability and live-incident language; or a hard request on a deliberately
  chosen top model) are planned as hard (difficulty ≥ 0.7), never cascaded, and only
  served by profiled models.
* **Cascade** when it pays: a cheaper first attempt whose *detectable* failures escalate,
  used only if `p₀ + (1 − p₀)·δ·p₁` clears the bar and saves ≥ 10%.
* **Fallbacks** come from the same acceptable set, other providers first; only when
  nothing acceptable is reachable does the plan include a weaker model, marked
  `degraded` — never silent.
* **Health** per (provider, credential): only provider-side errors count; 429s cool down
  one credential; half-open probes are expiring leases (fixes A-018, A-024).
* **Feedback** learns an ability offset per (org, model, task) by online maximum
  likelihood from signals production can observe (check failures, regret re-asks, explicit
  ratings), pooled model-wide and shrunk toward the deployment-wide estimate.

### Alternatives considered

| option | why not (or not yet) |
|---|---|
| Train a learned router (matrix factorisation, BERT classifier) on preference data | Published routers plateau and kNN over frozen embeddings matches them; with ~200 labelled requests a learned router would overfit. The planner's structure (ability vs difficulty) is what those routers learn implicitly, and here it is inspectable. Revisit with production labels. |
| LLM-as-router (ask a small model to rate difficulty) | Adds 100–500 ms and a paid call to every request; difficulty estimation is already the measured bottleneck, so this is the most promising next step for hard requests only (see headroom below). |
| Keep the tier ladder, fix the bugs | Tiers cannot express "within 2 points of the requested model"; the eval showed the ladder's failure is structural. |
| Pure bandit / online learning | Needs volume per (org, task, model) that small tenants never reach; kept as a correction on top of priors, not the decision itself. |

### Results — test split, 97 requests × 5 seeds (`results/2026-10-24-routing-v2/`)

| mode | legacy pass | v2 pass | legacy cost* | v2 cost* | critical downgrades (legacy → v2) |
|---|---|---|---|---|---|
| quality | 91.3% | **99.2%** | 76.8% | **60.6%** | 3 → **0** |
| balanced | 86.6% | **97.5%** | **34.8%** | 47.8% | 4 → **0** |
| economy | 88.2% | **94.4%** | **42.0%** | 44.2% | 4 → **0** |

\* cost as a share of passthrough (serving exactly the requested model). Always serving the
strongest model costs 594% of passthrough for 99.8%.

Outage (Anthropic down + 3% transient errors): v2 balanced 96.9% vs legacy 88.0%,
passthrough 83.1%. Streaming-only traffic: 97.1%. Ablations: the feedback loop recovers
2.0 of the 2.4 points a silent model regression costs; a perfect difficulty estimate would
add 2.1 points (the main remaining headroom); with registry priors deliberately perturbed
(σ 0.05) v2 still beats legacy by 10 points but makes critical downgrades — registry
accuracy matters most for critical traffic.

**Honest caveat:** in balanced and economy mode v2 spends more than legacy. Nearly all of
the difference is a handful of hard requests that legacy routed to cheap models and failed;
legacy's lower cost is mostly wrong answers.

## Caching

### Before

```mermaid
flowchart LR
    REQ[Request] --> FP[SHA-256 over org + model +<br/>message TEXT + params<br/>joined with \x1f]
    FP --> L1[L1 → Redis → Postgres]
    L1 -- miss --> SEM[Embed system + last user msg;<br/>top-1 at ~0.82; same model + temp]
    SEM --> HIT[Hit — any stored answer,<br/>sliding TTL]
```

Images and tool blocks never reached the key, so users received each other's answers
about different screenshots and documents (A-005); one org's prompts could be embedded with
another org's key (A-004); any successful answer was stored, including truncated, refused
and fallback ones (A-011); a semantic hit ignored routing mode and quality (A-009); and
"5 USD to EUR" served "5 EUR to USD" (A-010).

### After — `apps/gateway/src/cache/v2/`

```mermaid
flowchart LR
    REQ[Request + routed model] --> RU[rules.rs<br/>never: about now, variety,<br/>zero retention · personal → user scope ·<br/>PII/long/code/tools → exact only]
    RU --> EK[key.rs exact key<br/>length-prefixed SHA-256 over every<br/>part, images by digest, tools, format,<br/>params, scope, epoch]
    EK --> AD{admission.rs<br/>cached model ≥ routed model?}
    EK -- miss --> CK[context key<br/>= everything but the question]
    CK --> NN[Nearest questions in the<br/>SAME context, sim ≥ 0.82]
    NN --> G[guard.rs<br/>numbers · negation · opposites ·<br/>reversed relations · names ·<br/>word swaps]
    G --> AD
    AD -- yes --> HIT[Hit]
    STORE[Answer] --> PG{admission.rs<br/>complete · checked ·<br/>not a fallback} --> SAVE[Store with<br/>served model, TTL ≤ 30 d]
```

### In the request path

On the `v2` strategy (`AEGIS_ROUTING_STRATEGY`, the default), both wire formats —
`/v1/chat/completions` and `/v1/messages`, streaming and not — run this policy over the
existing tiers (`cache::v2::engine`). The legacy strategy keeps the legacy cache, and the
two key spaces never meet: a v2 key is stored under its own `v2:` stem, because the two are
built from different fields.

The order is fixed by what each question needs to know:

1. **plan first.** Admission compares the stored answer's model with the model *this*
   request would be served by, which is a question the legacy cache asked before routing
   had run, and therefore not at all (A-009). An exact routing decision — a passthrough, a
   policy pin (LQ-002) — is served only by its own model's answers.
2. **PII redaction is already done** (LQ-023/LQ-024), so no key and no embedding is ever
   computed over a secret. Two requests differing only in the email they carry redact to
   the same text and are one entry.
3. **`rules::decide`**, on the task from the plan's profile, the caller's identity (the
   key's assignee, the session user, or the caller-declared `user`) and the organisation's
   zero-retention setting.
4. **exact tiers** L1 → Redis → durable Postgres, under `key::exact_key`. A lower tier's
   hit refills the tiers above it *with the entry as it stands*, so a refill cannot restart
   an answer's clock: every v2 entry carries an absolute expiry from `decide`, capped at
   `rules::MAX_AGE`, and that wins over any tier's own TTL (A-011).
5. **semantic tier** only if the rules allow it, restricted to the request's own
   `key::context_key` namespace (a keyword payload filter in Qdrant, indexed), up to three
   candidates at or above the threshold, each one put to `guard::check` and then to
   admission. The matched vector is never re-upserted, so a hit cannot extend an entry's
   life (A-011).
6. **store** only what `admission::admit` passes. A streamed answer is judged on the finish
   reason the provider actually reported, not the `stop` the stream accumulator substitutes
   for a missing one. The durable write is spawned, never awaited (A-023).

Cache-hit savings are priced on the same baseline a miss would use
(`anchor_model_for_scoped`), so a hit on `auto`, `balanced` or `economy` reports its real
saving instead of the `$0` a virtual name used to price at (A-038). Those savings **do**
carry the savings-share fee: a hit's actual cost is a measured `$0`, not an estimate, so
unlike the compression figures A-020 keeps out of the fee there is nothing approximate to
over-bill. The fee is pinned by
`a_cache_hit_charges_the_savings_share_fee_on_its_measured_saving`.

### Per-request control and invalidation

| what the caller sends | effect |
|---|---|
| `Cache-Control: no-cache` | the lookup is skipped; the answer may still be stored |
| `Cache-Control: no-store` | neither read nor stored |
| `x-aegis-cache: bypass` | the same as `no-store`, for clients whose SDK owns `Cache-Control` |

All three are honoured on **every** strategy and both wire formats, streaming and not:
the header is the caller's instruction about their own data, so it cannot depend on which
pipeline an operator has selected. They were `v2`-only for one review round — a caller who
sent `no-store` while the deployment was on the `legacy` kill switch was served from cache
and stored anyway — which is pinned now by
`cache_control_is_honoured_on_the_kill_switch_too` (track R review round 4).

The response's `x-aegis-cache` header reports `exact`, `semantic`, `miss`, `skipped` (the
rules refused this request, including `skip_epoch_unavailable` when the cache epoch cannot
be read — the key would be wrong, so CLAUDE.md rule 4 says skip) or `bypass` (the caller
asked for it).

`POST /api/cache/purge` (owner/admin) clears everything an organisation has cached. It
bumps an org-level **cache epoch** — a Redis counter read once per cacheable request (a
`GET`, after the rules decide, so a request nothing will cache pays nothing for it) and
folded into every key, so one increment orphans every entry in every tier, including the
in-process L1 of replicas this process cannot reach — and then deletes the content itself:
L1, Redis, the encrypted durable rows and the organisation's vector collections. Turning
zero retention on runs the same purge (A-033).

Each tier is best-effort so one dependency being down cannot leave the others untouched,
but a failure is **reported**, never swallowed: the response names the tiers that failed
and answers `207` (the epoch moved, so the answers are unaddressable but some content
survives) or `500` (the epoch did not move — nothing outside this replica was invalidated,
so the operator must retry). The `cache.purged` audit row records the same, so the trail
matches what happened.

**Data at rest in the two durable tiers differs, deliberately.** The durable Postgres tier
encrypts the stored answer per tenant (`KeyScope::Tenant`, `cache/durable.rs`). The
semantic tier stores the redacted question *and* the answer unencrypted in Qdrant, because
a vector store has nowhere to put a per-tenant key and the payload is what the salient-token
guard compares. PII redaction runs before either (LQ-023), so this is not a secrets
exposure — but an operator with Qdrant access, or a Qdrant compromise, can read customers'
questions as text. **Qdrant must therefore be on a private network with encryption at
rest**; see the deploy runbook. The nightly expiry sweep is also scoped to the org ids this
deployment knows, so a Qdrant shared with another Aegis install is safe.

### Alternatives considered

| option | decision |
|---|---|
| Tune the similarity threshold per task (vCache-style learned thresholds) | Built the sweep instead of tuning: hit and false-hit rates are flat from 0.70 to 0.90 once the guard runs, so the threshold is not the lever. Per-entry learned thresholds need production verification data. |
| Verify every semantic hit with an LLM judge | Most accurate, but adds a model call to the hit path. Reserved for guard rejections with very high similarity (the remaining misses) — not built. |
| Cache tool-calling turns semantically | Rejected: a wrong hit there is a skipped or wrong side effect. Exact only. |

### Results (`results/2026-10-25-cache-v2/`)

| set | strategy | reuse of true repeats | wrong answers served |
|---|---|---|---|
| main, 119 probes | legacy | 97.7% | **50.4%** (60) |
| main, 119 probes | v2 | 68.2% | **0.0%** (0) |
| held-out, 50 probes, blind run | legacy | 95.0% | 50.0% (25) |
| held-out, 50 probes, blind run | v2 | 70.0% | **4.0%** (2) — both gaps then fixed |

Every probe category except paraphrase is now fully correct (context, personal, quality
tier, time-sensitive, near-duplicates, variety, format). The ~30% of paraphrases missed are
synonym swaps the guard cannot distinguish from meaning swaps; a miss costs one model call.

## Compression

### Before

Nine rewriting passes on every request: whitespace collapsing (destroying Python/YAML
indentation, A-013), JSON re-serialisation (reordering keys, A-030), flattening multi-part
content (deleting images and tool blocks, A-012), and keeping the last 20 messages by count
(orphaning tool results so providers reject the request, A-014). Rewriting the prefix every
turn also forfeited the provider's prompt-cache discount.

### After — `apps/gateway/src/engine/compression/`

```mermaid
flowchart LR
    REQ[Request + routed model window] --> LL[lossless.rs<br/>ANSI · progress bars ·<br/>JSON whitespace, byte-exact]
    LL --> FIT{fits window −<br/>max_tokens − margin?}
    FIT -- yes --> OUT[Send — prefix unchanged,<br/>provider cache keeps working]
    FIT -- no --> T[Group into atomic turns<br/>tool call + results together]
    T --> KEEP[Keep: system, first user turn,<br/>latest turn, image turns last]
    KEEP --> CUT[Remove oldest middle turns,<br/>count rounded to a stride<br/>so the cut moves rarely]
    CUT --> ST[state.rs: verbatim lines —<br/>constraints, decisions, IDs,<br/>figures, user's own words —<br/>as a USER message]
    ST --> OUT2[Send compacted]
    CUT -- cannot fit --> NF[Report does_not_fit →<br/>route to a larger window]
```

### Alternatives considered

| option | decision |
|---|---|
| LLM-written summaries of old turns | Abstractive summaries can invent or soften facts and cost a model call per compaction; extractive quoting cannot hallucinate. Kept as a future option for very long sessions. |
| Retrieval of whole old turns by relevance to the latest question | Changes the prefix every turn (cache misses) and risks pulling a tool result without its call; the state block includes the highest-signal lines instead. |
| Always compress to save tokens | The replay showed it costs more: providers bill a cached prefix at 10% of input. Fit-only is cheaper whenever a cache exists. |

### Results — 24 conversations, two wire shapes (`results/2026-10-24-compression-v2/`)

| view | strategy | facts kept | constraints/decisions/instructions | valid requests | code damaged | images kept | fits | replay cost (cached) |
|---|---|---|---|---|---|---|---|---|
| fits the window | legacy | 34.7% | 33.3% | 41.7% | 50% | 33% | 100% | $7.81 |
| fits the window | **v2** | **100%** | **100%** | **100%** | **0%** | **100%** | 100% | **$4.28** (= no compression) |
| must compact | legacy | 34.7% | 33.3% | 41.7% | 50% | 33% | 79% | $7.81 |
| must compact | **v2** | **93.8%** | **100%** | **100%** | **0%** | **100%** | **100%** | **$6.43** |

Weak spot: facts stated with no name, number or obligation word survive 70% of the time
(the user's own words are kept when the budget allows; an assistant's unmarked remark
usually is not).

## What is next

1. **Live evals** on the same datasets with provider keys (FA-001), replacing the simulated
   quality profile with measured answer quality.
2. **Difficulty estimation** — the measured headroom (≈2 points): a small-model difficulty
   rater for requests the lexical model is unsure about.
3. **Cache verification** for high-similarity guard rejections, to recover missed
   paraphrases without serving wrong answers.
4. **Joint tuning** (P4): compression budgets that let routing use a cheaper,
   smaller-window model when a conversation can be safely compacted.

## Sources

Routing: Dekoninck et al., *A Unified Approach to Routing and Cascading for LLMs* (ICML
2025) — cascade routing is optimal given good quality estimates, and quality estimation is
the bottleneck; RouterBench / RouterEval findings that learned routers plateau and kNN on
embeddings is a strong baseline. Caching: vCache (2025) on per-entry thresholds with error
bounds; GPTCache-style semantic caching failure modes. Compression: provider prompt-caching
documentation (Anthropic, OpenAI, Google) — byte-identical prefixes, read discounts of
75–90%, write premiums and minimum cacheable lengths — which the replay prices.
