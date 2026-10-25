# Aegis: High-Performance AI Cost Optimization Gateway

> **Cut enterprise AI bills by 40% to 70% with zero application code changes and sub-millisecond gateway overhead.**  
> *Financial precision, cryptographic multi-tenancy, and microsecond latency engineered in Rust.*

<p align="center">
  <img src="https://img.shields.io/badge/Language-Rust_2021-DEA584?style=for-the-badge&logo=rust&logoColor=white" alt="Rust" />
  <img src="https://img.shields.io/badge/Runtime-Tokio_%2B_Axum-black?style=for-the-badge&logo=tokio&logoColor=white" alt="Tokio" />
  <img src="https://img.shields.io/badge/Gateway_Overhead-P99_%3C_0.9ms-00D26A?style=for-the-badge" alt="Latency" />
  <img src="https://img.shields.io/badge/Accounting-Integer_Micro--Cents-0070F3?style=for-the-badge" alt="Financial Math" />
  <img src="https://img.shields.io/badge/Caching-Triple--Tier_Hybrid-8A2BE2?style=for-the-badge" alt="Caching" />
  <img src="https://img.shields.io/badge/Frontend-Next.js_15_App_Router-black?style=for-the-badge&logo=next.js&logoColor=white" alt="Next.js" />
  <img src="https://img.shields.io/badge/Storage-PostgreSQL_%2B_Redis-336791?style=for-the-badge&logo=postgresql&logoColor=white" alt="Postgres" />
  <img src="https://img.shields.io/badge/Vector_Engine-Qdrant_%2B_ONNX_Local-E6194B?style=for-the-badge&logo=qdrant&logoColor=white" alt="Qdrant" />
</p>

---

## What is Aegis? (The 10-Second Concept)

**Aegis is an intelligent, high-throughput reverse proxy and financial control plane for LLMs.** Built in memory-safe **Rust**, Aegis drops directly between client applications and providers (OpenAI, Anthropic, Google Gemini, DeepSeek, Groq, Bedrock) via a **single-line `baseURL` change**.

It automatically eliminates enterprise AI waste through **context compression**, **triple-tier caching**, and **intelligent model downscaling**—adding **less than 1ms of gateway overhead**.

```text
+-----------------------------------------------------------------------------------------------+
|                                    THE AEGIS ARCHITECTURE                                     |
+-----------------------------------------------------------------------------------------------+
|  Client Applications / AI Agents / Engineers                                                  |
|         │                                                                                     |
|         │  (1-Line Change: baseURL = "http://aegis-gateway:8080/v1")                          |
|         ▼                                                                                     |
|  ┌─────────────────────────────────────────────────────────────────────────────────────────┐  |
|  │                               AEGIS GATEWAY (RUST HOT-PATH)                             │  |
|  │  -------------------------------------------------------------------------------------  │  |
|  │  [1. Guard]      Validate key (SHA-256), enforce monthly budgets, and scrub PII/keys    │  |
|  │  [2. Compress]   Strip prompt whitespace & duplicate multi-turn system instructions     │  |
|  │  [3. Cache]      Was this asked before? ──► (HIT) Return immediately ($0.00, < 0.5ms)   │  |
|  │  [4. Classify]   Is this query complex?                                                 │  |
|  │                  • Simple   ──► Downscale to GPT-4o-mini ($0.15/Mtok vs $2.50/Mtok)     │  |
|  │                  • Complex  ──► Preserve requested GPT-4o (100% Quality Guarantee)      │  |
|  │  [5. Transport]  Zero-delay failover circuit breaker & streaming token tap              │  |
|  │  [6. Ledger]     Calculate exact micro-cent delta & inject transparent receipt headers  │  |
|  └─────────────────────────────────────────────────────────────────────────────────────────┘  |
|         │                                                                                     |
|         ▼                                                                                     |
|  Upstream Providers (OpenAI, Anthropic, Google Gemini, DeepSeek, Groq, Bedrock)               |
+-----------------------------------------------------------------------------------------------+
```

---

## How Aegis Cuts AI Spend by 40% – 70%

Enterprises routinely overspend by 60%+ on LLM APIs. Aegis tackles this with **three concrete optimization levers**:

```text
                                  THREE COST-REDUCTION LEVERS
                                  
     [ Lever 1: Caching ]           [ Lever 2: Compression ]           [ Lever 3: Downscaling ]
      Saves 100% per hit              Saves 20% to 50% tokens            Saves 70% to 94% cost
 ─────────────────────────────    ─────────────────────────────    ─────────────────────────────
 Identical or semantically         Repetitive system prompts &      Simple classification, JSON,
 equivalent queries return         redundant whitespace stripped    or summarization tasks routed
 instantly from Redis / Qdrant    before network transmission.     to high-speed Economy models.
 Cost: $0.00 | Latency: < 35ms     Preserves all code and syntax.   Frontier quality untouched.
```

### 1. Complexity-Aware Model Downscaling (Save 70% – 94%)
* **The Reality**: ~80% of enterprise queries sent to expensive frontier models (`GPT-4o` @ `$2.50/Mtok`, `Claude 3.7 Sonnet` @ `$3.00/Mtok`) are simple tasks: categorizing tickets, formatting JSON, basic text summaries, or extracting entities.
* **The Solution**: Aegis evaluates prompt complexity on-the-fly (`0.0` to `1.0`) using an in-process 12-feature heuristic vector.
  * **Simple / Moderate (≤ 0.50)**: Routed to lightning-fast `$0.15/Mtok` models (`GPT-4o-mini`, `Gemini 2.5 Flash`).
  * **Complex / Reasoning (> 0.50)**: Kept strictly on the requested frontier model.
* **Strict Quality Guarantee**: If any doubt or ambiguity exists, Aegis **always routes to the requested model**. Quality on hard tasks is never compromised.

### 2. Triple-Tier Hybrid Caching (Save 100% & 89x Faster)
1. **L1 Hot Tier (Redis Exact)**: SHA-256 fingerprint matches return in **`< 0.5ms`**.
2. **L2 Durable Tier (PostgreSQL)**: AES-GCM encrypted persistence for repeat long-tail queries.
3. **L3 Semantic Vector Tier (Qdrant + Local ONNX)**: Runs local `bge-small-en-v1.5` embeddings. When a user asks an already-answered question with different phrasing, Aegis detects the **> 85% cosine similarity** and returns the cached answer in **`~30ms` with `$0.00` provider cost**.

### 3. Context Window Compaction (Save 20% – 50% Input Tokens)
* Deduplicates repeated system directives across multi-turn agent conversations.
* Collapses useless whitespace, trailing tabs, and blank lines while preserving indentation inside code blocks (` ``` `), JSON schemas, and technical markdown.

---

<a id="system-architecture"></a>
## System Architecture & Pipeline Stages

Explore Aegis across the 5 pipeline stages. Click any tab header below to toggle its diagram, or use the **[Previous] / [Next]** controls to step through each subsystem:

| [Tab 1: System Topology](#tab-1-system-topology) | [Tab 2: Ingress & Security](#tab-2-ingress-security) | [Tab 3: Triple Cache](#tab-3-triple-cache) | [Tab 4: Smart Router](#tab-4-smart-router) | [Tab 5: Financial Ledger](#tab-5-financial-ledger) |
| :---: | :---: | :---: | :---: | :---: |

---

<details id="tab-1-system-topology" name="architecture-pipeline" open>
<summary><b>&bull; [STAGE 1 OF 5] Tab 1: End-to-End System Topology</b> &mdash; <i>[Active Stage &bull; Click to toggle]</i></summary>
<br>

| **[ACTIVE] Tab 1: System Topology** | [Tab 2: Ingress & Security](#tab-2-ingress-security) | [Tab 3: Triple Cache](#tab-3-triple-cache) | [Tab 4: Smart Router](#tab-4-smart-router) | [Tab 5: Financial Ledger](#tab-5-financial-ledger) |
| :---: | :---: | :---: | :---: | :---: |

A high-level view of how client requests flow through the Aegis Gateway, check the cache layer, dispatch to upstream providers, and stream double-entry accounting to the management console:

```mermaid
%%{init: {
  'theme': 'base',
  'themeVariables': {
    'darkMode': true,
    'background': 'transparent',
    'mainBkg': 'transparent',
    'nodeBkg': 'transparent',
    'clusterBkg': 'transparent',
    'clusterBorder': '#ffffff',
    'nodeBorder': '#ffffff',
    'lineColor': '#ffffff',
    'textColor': '#ffffff',
    'primaryColor': 'transparent',
    'primaryTextColor': '#ffffff',
    'primaryBorderColor': '#ffffff',
    'secondaryColor': 'transparent',
    'secondaryTextColor': '#ffffff',
    'secondaryBorderColor': '#ffffff',
    'tertiaryColor': 'transparent',
    'tertiaryTextColor': '#ffffff',
    'tertiaryBorderColor': '#ffffff',
    'edgeLabelBackground': '#0d1117'
  }
}}%%
flowchart LR
    Client(["Client Applications"]):::mono
    
    subgraph Aegis ["Aegis Gateway  (Rust Core — P99 < 0.9ms)"]
        direction LR
        Ingress["[1] Ingress & Auth"]:::mono
        Guard["[2] Budget & DLP"]:::mono
        Compress["[3] Compression"]:::mono
        Router["[4] Smart Router"]:::mono
        Transport["[5] Upstream Tap"]:::mono
        Ledger["[6] Ledger Engine"]:::mono
    end

    subgraph Caches ["Data & Cache Tier"]
        Cache["Redis Hot + Postgres Durable + Qdrant Vector"]:::mono
    end

    subgraph Providers ["Upstream AI Providers"]
        LLMs["OpenAI · Anthropic · Gemini · Bedrock"]:::mono
    end

    Dashboard[("Next.js Console")]:::mono

    Client -->|1-line baseURL| Ingress
    Ingress --> Guard --> Compress
    Compress <--> Cache
    Compress --> Router
    Router --> Transport --> LLMs
    LLMs --> Transport --> Ledger
    Ledger -.->|Async Double-Entry| Dashboard
    Ledger -->|Response + Receipts| Client

    classDef mono fill:transparent,stroke:#ffffff,stroke-width:1.5px,color:#ffffff;
```

| Previous Stage | Quick Tab Jump | Next Pipeline Stage |
| :--- | :---: | ---: |
| *(Pipeline Ingress)* | **[1: Topology]** &bull; [2: Ingress](#tab-2-ingress-security) &bull; [3: Cache](#tab-3-triple-cache) &bull; [4: Router](#tab-4-smart-router) &bull; [5: Ledger](#tab-5-financial-ledger) | [**Next Stage: Tab 2 (Ingress & Security) &rarr;**](#tab-2-ingress-security) |

> **Next**: Click **[STAGE 2 OF 5]** directly below &darr; (opens Stage 2 and automatically closes Stage 1).

</details>

---

<details id="tab-2-ingress-security" name="architecture-pipeline">
<summary><b>&bull; [STAGE 2 OF 5] Tab 2: Ingress, Auth, Budget & DLP Guard (&lt; 0.50ms)</b> &mdash; <i>[Click to open Stage 2]</i></summary>
<br>

| [Tab 1: System Topology](#tab-1-system-topology) | **[ACTIVE] Tab 2: Ingress & Security** | [Tab 3: Triple Cache](#tab-3-triple-cache) | [Tab 4: Smart Router](#tab-4-smart-router) | [Tab 5: Financial Ledger](#tab-5-financial-ledger) |
| :---: | :---: | :---: | :---: | :---: |
<br>

* **Subsystems**: [`apps/gateway/src/middleware/auth.rs`](file:///d:/Projects/tokenator/apps/gateway/src/middleware/auth.rs), [`apps/gateway/src/middleware/budget.rs`](file:///d:/Projects/tokenator/apps/gateway/src/middleware/budget.rs), [`apps/gateway/src/engine/pii.rs`](file:///d:/Projects/tokenator/apps/gateway/src/engine/pii.rs), [`apps/gateway/src/engine/compressor.rs`](file:///d:/Projects/tokenator/apps/gateway/src/engine/compressor.rs)
* **What Happens**:
  1. **Auth & Scoping**: API key extracted from `Authorization: Bearer` or `x-api-key`; SHA-256 validated in Redis in `< 50µs`; cryptographic `org_id` bound to request context.
  2. **Rate Limiting & Spend Guard**: Redis Lua sliding window checks rate limits; atomic **reserve-then-true-up** enforces monthly caps. Breached budgets reject immediately with `402 Payment Required`.
  3. **Enterprise DLP & PII Shield**: Compiled regex automaton scrubs Aadhaar, PAN, SSNs, credit cards, and leaked API tokens before egress.
  4. **Context Compression**: Deduplicates multi-turn system prompts and normalizes whitespace while protecting code block syntax (**-41% token savings**).

```mermaid
%%{init: {
  'theme': 'base',
  'themeVariables': {
    'darkMode': true,
    'background': 'transparent',
    'mainBkg': 'transparent',
    'nodeBkg': 'transparent',
    'clusterBkg': 'transparent',
    'clusterBorder': '#ffffff',
    'nodeBorder': '#ffffff',
    'lineColor': '#ffffff',
    'textColor': '#ffffff',
    'primaryColor': 'transparent',
    'primaryTextColor': '#ffffff',
    'primaryBorderColor': '#ffffff',
    'edgeLabelBackground': '#0d1117'
  }
}}%%
flowchart TD
    Req["Incoming HTTP Request<br/>(Bearer aegis_sk_...)"]:::mono
    
    subgraph IngressSecurity ["Ingress & Security Guard Pipeline (< 0.50ms)"]
        Auth["[1. Auth] SHA-256 Key Hash in Redis<br/>Inject org_id & permissions context (< 0.05ms)"]:::mono
        RateLimit{"[2. Rate Limit] Sliding Window Lua<br/>Within limit? (< 0.10ms)"}:::mono
        Budget{"[3. Spend Guard] Reserve-then-true-up<br/>Monthly limit OK? (< 0.10ms)"}:::mono
        DLP["[4. DLP Shield] Compiled Regex Engine<br/>Redact Aadhaar, PAN, SSN, Cards, API keys (< 0.15ms)"]:::mono
        Compress["[5. Compression] Whitespace & System Deduplication<br/>20% to 50% token reduction (< 0.20ms)"]:::mono
    end

    Reject429["HTTP 429 Too Many Requests"]:::mono
    Reject402["HTTP 402 Payment Required<br/>Monthly ceiling breached"]:::mono
    Next["Proceed to Cache Hierarchy"]:::mono

    Req --> Auth --> RateLimit
    RateLimit -->|Exceeded| Reject429
    RateLimit -->|OK| Budget
    Budget -->|Exceeded| Reject402
    Budget -->|OK| DLP --> Compress --> Next

    classDef mono fill:transparent,stroke:#ffffff,stroke-width:1.5px,color:#ffffff;
```
| Previous Pipeline Stage | Quick Tab Jump | Next Pipeline Stage |
| :--- | :---: | ---: |
| [**&larr; Prev: Tab 1 (Topology)**](#tab-1-system-topology) | [1: Topology](#tab-1-system-topology) &bull; **[2: Ingress]** &bull; [3: Cache](#tab-3-triple-cache) &bull; [4: Router](#tab-4-smart-router) &bull; [5: Ledger](#tab-5-financial-ledger) | [**Next Stage: Tab 3 (Triple Cache) &rarr;**](#tab-3-triple-cache) |

> **Next**: Click **[STAGE 3 OF 5]** directly below &darr; to switch to Triple-Tier Caching (automatically closes Stage 2).

</details>

---

<details id="tab-3-triple-cache" name="architecture-pipeline">
<summary><b>&bull; [STAGE 3 OF 5] Tab 3: Triple-Tier Hybrid Caching (&lt; 0.5ms Exact / ~30ms Semantic)</b> &mdash; <i>[Click to open Stage 3]</i></summary>
<br>

| [Tab 1: System Topology](#tab-1-system-topology) | [Tab 2: Ingress & Security](#tab-2-ingress-security) | **[ACTIVE] Tab 3: Triple Cache** | [Tab 4: Smart Router](#tab-4-smart-router) | [Tab 5: Financial Ledger](#tab-5-financial-ledger) |
| :---: | :---: | :---: | :---: | :---: |
<br>

* **Subsystem**: [`apps/gateway/src/cache/`](file:///d:/Projects/tokenator/apps/gateway/src/cache/)
* **What Happens**:
  1. **Tier 1 (Redis Hot Cache)**: SHA-256 fingerprint lookup scoped by `org_id + model + prompt`. Sub-millisecond instant hit.
  2. **Tier 2 (PostgreSQL Durable)**: AES-GCM encrypted persistence for repeat long-tail queries promoted from hot tier.
  3. **Tier 3 (Qdrant + Local ONNX)**: Runs local `bge-small-en-v1.5` embeddings in `< 15ms`. If an incoming query has **≥ 85% cosine similarity** to an already-answered query, Aegis serves the cached response.
* **Guarantees**:
  * **100% Cost Elimination**: Cache hits bypass upstream providers completely (**$0.00 provider cost**).
  * **89x Latency Acceleration**: Cache hits return in `< 35ms` compared to ~2,800ms for fresh upstream calls.

```mermaid
%%{init: {
  'theme': 'base',
  'themeVariables': {
    'darkMode': true,
    'background': 'transparent',
    'mainBkg': 'transparent',
    'nodeBkg': 'transparent',
    'clusterBkg': 'transparent',
    'clusterBorder': '#ffffff',
    'nodeBorder': '#ffffff',
    'lineColor': '#ffffff',
    'textColor': '#ffffff',
    'primaryColor': 'transparent',
    'primaryTextColor': '#ffffff',
    'primaryBorderColor': '#ffffff',
    'edgeLabelBackground': '#0d1117'
  }
}}%%
flowchart TD
    Prompt["Cleaned Prompt Payload + org_id"]:::mono

    subgraph CachingPipeline ["Triple-Tier Hybrid Cache Evaluation"]
        L1{"[Tier 1: Redis Hot Cache]<br/>Exact SHA-256 Match?"}:::mono
        L2{"[Tier 2: Postgres Durable]<br/>Historical Match?"}:::mono
        Embed["[Local ONNX Engine]<br/>Generate 384-dim bge-small vector (< 15ms)"]:::mono
        L3{"[Tier 3: Qdrant Vector]<br/>Cosine Similarity ≥ 85%?"}:::mono
    end

    FastReturn["Return Cached Response<br/>Cost: $0.00  •  Latency: < 0.5ms"]:::mono
    SemanticReturn["Return Semantic Match<br/>Cost: $0.00  •  Latency: ~30ms"]:::mono
    RouteMiss["Cache Miss: Proceed to Complexity Router"]:::mono

    Prompt --> L1
    L1 -->|HIT| FastReturn
    L1 -->|MISS| L2
    L2 -->|HIT| FastReturn
    L2 -->|MISS| Embed --> L3
    L3 -->|HIT| SemanticReturn
    L3 -->|MISS| RouteMiss

    classDef mono fill:transparent,stroke:#ffffff,stroke-width:1.5px,color:#ffffff;
```
| Previous Pipeline Stage | Quick Tab Jump | Next Pipeline Stage |
| :--- | :---: | ---: |
| [**&larr; Prev: Tab 2 (Ingress & Security)**](#tab-2-ingress-security) | [1: Topology](#tab-1-system-topology) &bull; [2: Ingress](#tab-2-ingress-security) &bull; **[3: Cache]** &bull; [4: Router](#tab-4-smart-router) &bull; [5: Ledger](#tab-5-financial-ledger) | [**Next Stage: Tab 4 (Smart Router) &rarr;**](#tab-4-smart-router) |

> **Next**: Click **[STAGE 4 OF 5]** directly below &darr; to switch to Complexity Router (automatically closes Stage 3).

</details>

---

<details id="tab-4-smart-router" name="architecture-pipeline">
<summary><b>&bull; [STAGE 4 OF 5] Tab 4: Complexity Classifier & Adaptive Router (&lt; 0.50ms)</b> &mdash; <i>[Click to open Stage 4]</i></summary>
<br>

| [Tab 1: System Topology](#tab-1-system-topology) | [Tab 2: Ingress & Security](#tab-2-ingress-security) | [Tab 3: Triple Cache](#tab-3-triple-cache) | **[ACTIVE] Tab 4: Smart Router** | [Tab 5: Financial Ledger](#tab-5-financial-ledger) |
| :---: | :---: | :---: | :---: | :---: |
<br>

* **Subsystem**: [`apps/gateway/src/engine/classifier.rs`](file:///d:/Projects/tokenator/apps/gateway/src/engine/classifier.rs), [`apps/gateway/src/engine/router.rs`](file:///d:/Projects/tokenator/apps/gateway/src/engine/router.rs), [`apps/gateway/src/engine/bandit.rs`](file:///d:/Projects/tokenator/apps/gateway/src/engine/bandit.rs)
* **What Happens**:
  1. **12-Feature Syntactic Vector**: Evaluates token count, turns, code terms, reasoning markers (`analyze`, `prove`, `debug`), and tool definitions.
  2. **Complexity Scoring**: Grades query difficulty between `0.0` (trivial) and `1.0` (complex reasoning).
     * **Score ≤ 0.50**: Downscaled to high-speed Economy tier (`GPT-4o-mini`, `Gemini 2.5 Flash`) saving 94% on cost.
     * **Score > 0.50**: Preserved on requested Frontier tier (`GPT-4o`, `Claude 3.7 Sonnet`).
  3. **Adaptive Bandit**: Thompson-sampling multi-armed bandit dynamically balances provider health, error rates, and latency.
  4. **Failover Circuit Breaker**: If primary provider is unreachable, switches to failover candidate in `< 5ms`.

```mermaid
%%{init: {
  'theme': 'base',
  'themeVariables': {
    'darkMode': true,
    'background': 'transparent',
    'mainBkg': 'transparent',
    'nodeBkg': 'transparent',
    'clusterBkg': 'transparent',
    'clusterBorder': '#ffffff',
    'nodeBorder': '#ffffff',
    'lineColor': '#ffffff',
    'textColor': '#ffffff',
    'primaryColor': 'transparent',
    'primaryTextColor': '#ffffff',
    'primaryBorderColor': '#ffffff',
    'edgeLabelBackground': '#0d1117'
  }
}}%%
flowchart TD
    Input["Uncached Request (Requested: openai/gpt-4o)"]:::mono

    subgraph RouterPipeline ["Complexity Classification & Adaptive Routing (< 0.50ms)"]
        FeatureVec["12-Feature Syntactic Vector<br/>(Turns, tokens, code terms, reasoning markers)"]:::mono
        Classifier{"Heuristic Classifier<br/>Score: 0.00 to 1.00"}:::mono
        Downscale["Route to Economy Tier<br/>(gpt-4o-mini @ $0.15/Mtok)"]:::mono
        Frontier["Preserve Frontier Model<br/>(gpt-4o @ $2.50/Mtok)"]:::mono
        Bandit["Thompson-Sampling Bandit<br/>Provider health, latency, & error balancing"]:::mono
        CircuitBreaker{"Circuit Breaker<br/>Provider healthy?"}:::mono
    end

    Failover["Zero-Delay Failover Chain<br/>(Switch provider in < 5ms)"]:::mono
    Execute["Dispatch Upstream SSE Stream"]:::mono

    Input --> FeatureVec --> Classifier
    Classifier -->|Score under 0.50: Economy Tier| Downscale
    Classifier -->|Score over 0.50: Frontier Tier| Frontier
    Downscale --> Bandit
    Frontier --> Bandit
    Bandit --> CircuitBreaker
    CircuitBreaker -->|Healthy| Execute
    CircuitBreaker -->|Degraded or Offline| Failover --> Execute

    classDef mono fill:transparent,stroke:#ffffff,stroke-width:1.5px,color:#ffffff;
```
| Previous Pipeline Stage | Quick Tab Jump | Next Pipeline Stage |
| :--- | :---: | ---: |
| [**&larr; Prev: Tab 3 (Triple Cache)**](#tab-3-triple-cache) | [1: Topology](#tab-1-system-topology) &bull; [2: Ingress](#tab-2-ingress-security) &bull; [3: Cache](#tab-3-triple-cache) &bull; **[4: Router]** &bull; [5: Ledger](#tab-5-financial-ledger) | [**Next Stage: Tab 5 (Financial Ledger) &rarr;**](#tab-5-financial-ledger) |

> **Next**: Click **[STAGE 5 OF 5]** directly below &darr; to switch to Financial Ledger (automatically closes Stage 4).

</details>

---

<details id="tab-5-financial-ledger" name="architecture-pipeline">
<summary><b>&bull; [STAGE 5 OF 5] Tab 5: Integer Micro-Cent Financial Ledger & Receipts (&lt; 0.10ms)</b> &mdash; <i>[Click to open Stage 5]</i></summary>
<br>

| [Tab 1: System Topology](#tab-1-system-topology) | [Tab 2: Ingress & Security](#tab-2-ingress-security) | [Tab 3: Triple Cache](#tab-3-triple-cache) | [Tab 4: Smart Router](#tab-4-smart-router) | **[ACTIVE] Tab 5: Financial Ledger** |
| :---: | :---: | :---: | :---: | :---: |
<br>

* **Subsystem**: [`apps/gateway/src/metering/`](file:///d:/Projects/tokenator/apps/gateway/src/metering/), [`apps/gateway/src/workers/`](file:///d:/Projects/tokenator/apps/gateway/src/workers/)
* **What Happens**:
  1. **Zero-Copy Stream Tap**: Measures streaming SSE tokens in real time with zero buffering overhead.
  2. **Micro-Cent Arithmetic**: Computes exact baseline vs. actual cost in **integer 64-bit micro-cents** (`1 USD = 1,000,000 µ¢`). Eliminates all floating-point rounding errors.
  3. **Receipt Header Injection**: Attaches transparent `X-Aegis-Cost`, `X-Aegis-Baseline-Cost`, and `X-Aegis-Savings` headers directly to the response.
  4. **Double-Entry Persistence**: Asynchronously emits events via Redis Streams (`XADD aegis:usage:stream`). Background worker batches records into PostgreSQL partitioned tables (`usage_events_y2026m09`) for live dashboard reporting.

```mermaid
%%{init: {
  'theme': 'base',
  'themeVariables': {
    'darkMode': true,
    'background': 'transparent',
    'mainBkg': 'transparent',
    'nodeBkg': 'transparent',
    'clusterBkg': 'transparent',
    'clusterBorder': '#ffffff',
    'nodeBorder': '#ffffff',
    'lineColor': '#ffffff',
    'textColor': '#ffffff',
    'primaryColor': 'transparent',
    'primaryTextColor': '#ffffff',
    'primaryBorderColor': '#ffffff',
    'edgeLabelBackground': '#0d1117'
  }
}}%%
flowchart TD
    StreamIn["Streaming Chunks from Upstream Provider"]:::mono

    subgraph LedgerPipeline ["Micro-Cent Financial Accounting (< 0.10ms)"]
        StreamTap["Zero-Copy SSE Stream Tap<br/>Real-time input/output token counting"]:::mono
        MathEngine["Integer Micro-Cent Engine (i64)<br/>Baseline ($0.001080) vs Actual ($0.000053)"]:::mono
        Headers["Receipt Header Injection<br/>(x-aegis-cost, x-aegis-savings, x-aegis-model)"]:::mono
        StreamXADD["Redis Stream Ingestion<br/>XADD aegis:usage:stream"]:::mono
    end

    ClientOut["Client Receives Response + Verifiable Receipts"]:::mono
    Worker["Background Worker<br/>Idempotent Batch Flush"]:::mono
    PG["PostgreSQL Partitioned Tables<br/>(usage_events_y2026m09)"]:::mono
    UI["Management Console Analytics"]:::mono

    StreamIn --> StreamTap --> MathEngine
    MathEngine --> Headers --> ClientOut
    MathEngine --> StreamXADD
    StreamXADD --> Worker --> PG --> UI

    classDef mono fill:transparent,stroke:#ffffff,stroke-width:1.5px,color:#ffffff;
```
| Previous Pipeline Stage | Quick Tab Jump | Architecture Top |
| :--- | :---: | ---: |
| [**&larr; Prev: Tab 4 (Smart Router)**](#tab-4-smart-router) | [1: Topology](#tab-1-system-topology) &bull; [2: Ingress](#tab-2-ingress-security) &bull; [3: Cache](#tab-3-triple-cache) &bull; [4: Router](#tab-4-smart-router) &bull; **[5: Ledger]** | [**&uarr; Back to Architecture Top**](#system-architecture) |

> **Pipeline Complete**: Click **[STAGE 1 OF 5]** above to return to the beginning.

</details>

---

## Transparent Receipt Example: In Flight

When a client requests a frontier model (`openai/gpt-4o`) for a simple task, Aegis optimizes the request in real time:

```mermaid
%%{init: {
  'theme': 'base',
  'themeVariables': {
    'darkMode': true,
    'background': 'transparent',
    'actorBkg': 'transparent',
    'actorBorder': '#ffffff',
    'actorTextColor': '#ffffff',
    'actorLineColor': '#ffffff',
    'signalColor': '#ffffff',
    'signalTextColor': '#ffffff',
    'labelBoxBkgColor': 'transparent',
    'labelBoxBorderColor': '#ffffff',
    'labelTextColor': '#ffffff',
    'loopTextColor': '#ffffff',
    'noteBkgColor': 'transparent',
    'noteBorderColor': '#ffffff',
    'noteTextColor': '#ffffff',
    'activationBkgColor': 'transparent',
    'activationBorderColor': '#ffffff'
  }
}}%%
sequenceDiagram
    autonumber
    actor App as Client Application
    participant Aegis as Aegis Gateway (Rust)
    participant Redis as Redis Cache & Limits
    participant Upstream as Upstream Provider (gpt-4o-mini)
    participant DB as PostgreSQL Ledger

    App->>Aegis: POST /v1/chat/completions (model: "gpt-4o", prompt: "Summarize status")
    activate Aegis
    Aegis->>Redis: Check SHA-256 Key & Reserve Budget
    Redis-->>Aegis: Budget OK, Key Verified
    Note over Aegis: Context Compression: 200 tokens -> 118 tokens (-41%)
    Note over Aegis: Complexity Scored: 0.22 (Low) -> Downscale to gpt-4o-mini
    Aegis->>Upstream: Forward to gpt-4o-mini ($0.15/Mtok instead of $2.50/Mtok)
    Upstream-->>Aegis: Streaming SSE Chunks
    Note over Aegis: Calculate integer micro-cents:<br/>Baseline: $0.001080 | Actual: $0.000053 | Net Saved: 95.1%
    Aegis->>DB: Async emit usage & double-entry record
    Aegis-->>App: 200 OK + Transparent Receipts (x-aegis-* headers)
    deactivate Aegis
```

### Verifiable HTTP Response Headers
```http
HTTP/1.1 200 OK
content-type: application/json
x-aegis-model: openai/gpt-4o-mini
x-aegis-requested-model: openai/gpt-4o
x-aegis-cost: $0.000053
x-aegis-baseline-cost: $0.001080
x-aegis-savings: $0.001027
x-aegis-cache: miss
x-aegis-routing: complexity
x-aegis-compression-before-tokens: 200
x-aegis-compression-after-tokens: 118
x-aegis-compression-tokens-saved: 82
x-aegis-compression-ratio: 41.0%
x-aegis-latency: 412ms (overhead: 0.381ms)
```

---

## 1-Line Drop-in Integration

Aegis conforms 100% to the standard OpenAI and Anthropic REST schemas. Point your existing client to Aegis by changing **one single line**:

### Python (OpenAI SDK)
```python
from openai import OpenAI

client = OpenAI(
    base_url="http://localhost:8080/v1",  # Point to Aegis Gateway
    api_key="aegis_sk_your_org_key_here"  # Your Aegis API Key
)

response = client.chat.completions.create(
    model="openai/gpt-4o",
    messages=[{"role": "user", "content": "Extract customer intent from this email."}]
)
```

### TypeScript / Node.js
```typescript
import OpenAI from "openai";

const openai = new OpenAI({
  baseURL: "http://localhost:8080/v1",
  apiKey: "aegis_sk_your_org_key_here",
});

const completion = await openai.chat.completions.create({
  model: "openai/gpt-4o",
  messages: [{ role: "user", content: "Summarize this quarterly update." }],
});
```

### Anthropic SDK
```typescript
import Anthropic from "@anthropic-ai/sdk";

const anthropic = new Anthropic({
  baseURL: "http://localhost:8080",
  apiKey: "aegis_sk_your_org_key_here",
});

const message = await anthropic.messages.create({
  model: "claude-3-5-sonnet-20241022",
  max_tokens: 1024,
  messages: [{ role: "user", content: "Draft an executive briefing." }],
});
```

### VS Code & Cursor (Cline / Continue.dev)
Point your editor's coding assistant to Aegis to instantly meter, cache, and audit developer LLM queries:
* **Base URL**: `http://localhost:8080/v1`
* **API Key**: `aegis_sk_your_key_here`
* **Model**: Any supported identifier (e.g. `openai/gpt-4o`, `anthropic/claude-3.7-sonnet`)

---

## Competitive Architecture Matrix

| Architectural Capability | Direct Provider API | Python-Based Proxies (LiteLLM) | Aegis Enterprise Gateway |
| :--- | :---: | :---: | :---: |
| **Hot-Path Runtime** | N/A | Python / FastAPI (GIL bound) | **Rust + Tokio + Axum (Zero GC)** |
| **Gateway Latency (P99)** | N/A | 15ms – 55ms | **< 0.9ms** |
| **Cost Math & Billing** | Float approximations | Approximate floats | **64-bit Integer Micro-Cents** |
| **Complexity-Aware Routing** | None | Static round-robin / fallback | **Heuristic + Multi-Armed Bandit** |
| **Semantic Vector Cache** | None | Optional external vector DB | **Local In-Process ONNX + Qdrant** |
| **Context Compression** | None | Basic truncation | **Whitespace + System Deduplication** |
| **Cryptographic Multi-Tenancy** | None | Partial / App-level | **Strict org_id scoping on all keys & queries** |
| **Enterprise DLP / PII Shield** | None | Add-on plugin | **Built-in zero-leak regex engine** |
| **Deployment Model** | Cloud-only | Cloud / Self-hosted | **Self-hosted Docker / Kubernetes / Cloud** |

---

## Monorepo Architecture

```text
aegis/
├── apps/
│   ├── gateway/                  # Core Rust + Axum High-Throughput Gateway
│   │   ├── migrations/           # PostgreSQL partitioned migrations (0001 - 0021)
│   │   ├── src/
│   │   │   ├── cache/            # Triple-tier cache (Redis exact, Postgres durable, Qdrant semantic)
│   │   │   ├── classifier/       # Syntactic complexity classifier & bandit router
│   │   │   ├── compression/      # Token compaction & whitespace collapse
│   │   │   ├── enterprise/       # SSO, TOTP, SCIM, and multi-tenant residency
│   │   │   ├── metering/         # Integer micro-cent pricing & usage attribution
│   │   │   ├── middleware/       # Auth, rate limiting, and budget circuit breakers
│   │   │   ├── providers/        # 10+ Provider adapters (OpenAI, Anthropic, Google, Vertex, etc.)
│   │   │   └── workers/          # Background reconciliation, usage flusher, & alert dispatchers
│   │   └── tests/                # Comprehensive end-to-end and integration suites
│   ├── web/                      # Next.js 15 (React 19) Management Console & Dashboard
│   │   ├── app/                  # App Router: analytics, audit, billing, budgets, policies, keys
│   │   ├── components/           # Deskwork design system: interactive arena, pipeline visualizer
│   │   └── lib/                  # Gateway client & auth context
│   └── vscode-extension/         # Aegis VS Code extension for Cline & Continue.dev
├── docs/                         # Architecture Decision Records (ADRs), specs, runbooks, compliance
├── infra/                        # Docker Compose, Prometheus alerts, Grafana dashboards, k6 loadtests
├── models/                       # Local ONNX neural embedding models (bge-small-en-v1.5)
├── scripts/                      # Verification suites, phase checkers, and traffic generators
└── sdks/                         # Lightweight client packages for Python & TypeScript
```

---

## Quickstart: Running Locally in 3 Steps

### 1. Provision Infrastructure
Start PostgreSQL, Redis, and Qdrant in detached mode:
```bash
docker compose -f infra/docker-compose.yml up -d
```

### 2. Start the Rust Gateway
Create your local `.env` once, then compile and start the gateway with local ONNX neural
embeddings enabled:
```bash
[ -f .env ] || cp .env.example .env   # once: sets AEGIS_ENV=dev and the local service URLs
cargo run -p aegis-gateway --features local-embeddings
```
*The gateway initializes in `< 2 seconds` and listens on `http://localhost:8080`.*
`AEGIS_ENV` has no default on purpose: without it the gateway refuses to start rather than
guess `dev` (a deployment that forgot it used to run with the development master key). To
run without a `.env`, prefix the command with `AEGIS_ENV=dev`.

### 3. Launch the Management Dashboard
```bash
cd apps/web
npm install
npm run dev
```
*Access the control room at `http://localhost:3000` to inspect live request traces, savings analytics, policy configurations, and team budgets.*

---

## Verification & Quality Assurance

Aegis enforces enterprise rigor across the entire codebase:
* **840+ Passing Unit & Integration Tests** executed in **~1.5 seconds**.
* **Zero Warnings** enforced via `cargo clippy --all-targets -- -D warnings`.
* **Design-Token & Type Safety** verified across all Next.js dashboard surfaces.

```bash
# Run complete unit test suite
cargo test --lib

# Run formatting and linting guards
cargo fmt --check
cargo clippy --all-targets -- -D warnings
```

---

## License & Security
Proprietary software. All rights reserved. For commercial inquiries, security whitepapers, or enterprise self-hosted deployment assistance, refer to [`docs/compliance/security-whitepaper.md`](docs/compliance/security-whitepaper.md).
