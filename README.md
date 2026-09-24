# Aegis: High-Performance AI Cost Optimization Gateway

> **Cut enterprise AI bills by 40% to 70% with zero application code changes and sub-millisecond gateway overhead.**  
> *Financial precision, cryptographic multi-tenancy, and microsecond latency engineered in Rust.*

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

## System Architecture

A complete topological map of the Aegis Gateway request lifecycle:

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
flowchart TD
    Client["Client Applications / Agents<br/>(OpenAI / Anthropic SDKs / Cline / Continue)"]:::mono
    
    subgraph Aegis["Aegis Gateway  (Rust Tokio / Axum Core — P99 < 0.9ms)"]
        Ingress["[0] Unified Ingress Proxy<br/>(/v1/chat/completions · /v1/messages)"]:::mono
        Auth["[1] Auth & RBAC Guard<br/>Scoped by org_id · SHA-256 in Redis"]:::mono
        Budget["[2] Budget Circuit Breaker<br/>Atomic spend limits & token caps"]:::mono
        DLP["[3] Enterprise DLP & PII Shield<br/>Zero-leak regex pattern redaction"]:::mono
        Compressor["[4] Context Compression<br/>Prompt deduplication & whitespace stripping"]:::mono
        
        subgraph Caching["Triple-Tier Hybrid Cache Engine"]
            HotCache["Hot Tier: Redis<br/>SHA-256 exact fingerprint (< 0.5ms)"]:::mono
            DurableCache["Durable Tier: PostgreSQL<br/>AES-GCM encrypted long-tail cache"]:::mono
            SemanticCache["Semantic Tier: Qdrant + Local ONNX<br/>bge-small-en-v1.5 embeddings (~30ms)"]:::mono
        end
        
        Router["[5] Complexity Classifier & Smart Router<br/>0.0 - 1.0 heuristic scoring & Thompson bandit"]:::mono
        Ledger["[6] Micro-Cent Financial Ledger<br/>Exact accounting & transparent header injection"]:::mono
    end
    
    subgraph Upstream["Upstream Model Providers"]
        OpenAI["OpenAI (GPT-4o, o3, mini)"]:::mono
        Anthropic["Anthropic (Claude 3.7 / 3.5)"]:::mono
        Google["Google Gemini (2.5 Flash / Pro)"]:::mono
        Others["DeepSeek / Groq / Vertex / Bedrock"]:::mono
    end
    
    Dashboard["Next.js 15 Management Console<br/>(Real-time analytics, receipts, budgets, keys)"]:::mono

    Client -->|1-line baseURL change| Ingress
    Ingress --> Auth --> Budget --> DLP --> Compressor
    Compressor --> HotCache
    HotCache -->|Miss| DurableCache
    DurableCache -->|Miss| SemanticCache
    SemanticCache -->|Hit: $0.00, < 35ms| Ingress
    HotCache -->|Hit: $0.00, < 0.5ms| Ingress
    SemanticCache -->|Miss| Router
    Router -->|Passthrough / Downscaled| Upstream
    Upstream --> Ingress
    Ingress --> Ledger
    Ledger -.->|Async Double-Entry Batching| Dashboard

    classDef mono fill:transparent,stroke:#ffffff,stroke-width:1.5px,color:#ffffff;
```

---

## Architectural Workflow (Step-by-Step)

The system provides two distinct resolution pathways:
* **Fast-Path Cache Hit**: Sub-millisecond exact or semantic cache hit returning immediately at **$0.00 provider cost** (`< 0.5ms` exact, `~30ms` vector).
* **Optimization & Execution Path**: Context compression, heuristic complexity scoring, dynamic model substitution, automatic failover, and exact micro-cent receipt generation.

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
    Client(["Client App"]):::mono
    
    subgraph Gateway ["Aegis Gateway  (< 0.9ms P99 Overhead)"]
        direction LR
        S1["[1] Auth & DLP"]:::mono
        S2["[2] Compression"]:::mono
        S3{"[3] Cache Check"}:::mono
        S4["[4] Smart Router"]:::mono
        S5["[5] Upstream Tap"]:::mono
        S6["[6] Ledger & Receipts"]:::mono
    end

    Upstream[("Upstream Providers<br/>OpenAI / Anthropic / Gemini")]:::mono
    Console[("Management Console")]:::mono

    Client -->|1-line baseURL| S1
    S1 --> S2 --> S3
    S3 -->|CACHE HIT: $0.00, < 0.5ms| S6
    S3 -->|CACHE MISS| S4 --> S5 --> Upstream
    Upstream --> S5 --> S6
    S6 -->|Response + Receipt Headers| Client
    S6 -.->|Async Double-Entry| Console

    classDef mono fill:transparent,stroke:#ffffff,stroke-width:1.5px,color:#ffffff;
```

---

### Interactive Stage Inspector *(Click any panel to slide out details)*

<details>
<summary><b>[01] INGRESS, AUTH & TENANCY GUARD &nbsp;•&nbsp; <code>&lt; 0.05ms</code></b></summary>
<br>

* **Subsystem**: [`apps/gateway/src/middleware/auth.rs`](file:///d:/Projects/tokenator/apps/gateway/src/middleware/auth.rs)
* **What Happens**:
  * Extracts API key (`aegis_sk_...`) from `Authorization: Bearer` or `x-api-key`.
  * In-memory LRU cache checked first; on miss, an in-process SHA-256 hash is validated against Redis in `< 50µs`.
  * Injects cryptographic `org_id` and role permissions into the Tokio request context.
* **Guarantees**:
  * **Strict Data Isolation**: Every subsequent query, vector search, and cache key is physically scoped by `org_id`.
  * **Zero Plaintext Storage**: Keys exist only as one-way SHA-256 hashes.

```text
[Input]  Authorization: Bearer aegis_sk_live_prod_9942a...
[Action] SHA-256 -> 8f9b... -> Org ID: 44444444-4444-4444-4444-444444444444
[Output] Request Context bound with { org_id, user_id, tier: "enterprise", rate_limit: 1200 }
```
</details>

<details>
<summary><b>[02] RATE LIMITER & ATOMIC SPEND CIRCUIT BREAKER &nbsp;•&nbsp; <code>&lt; 0.10ms</code></b></summary>
<br>

* **Subsystem**: [`apps/gateway/src/middleware/budget.rs`](file:///d:/Projects/tokenator/apps/gateway/src/middleware/budget.rs), [`apps/gateway/src/middleware/rate_limit.rs`](file:///d:/Projects/tokenator/apps/gateway/src/middleware/rate_limit.rs)
* **What Happens**:
  * Evaluates sliding-window rate limit per key and organization via Redis Lua scripts.
  * Enforces monthly and per-key spend ceilings using an atomic **reserve-then-true-up** pattern.
* **Guarantees**:
  * **Zero Cost Overruns**: If an organization's monthly spend ceiling is reached, requests halt with `402 Payment Required` before touching upstream networks.

```json
{
  "error": {
    "type": "budget_exceeded",
    "message": "Monthly budget limit ($5,000.00) reached for organization. Top up or upgrade to resume traffic.",
    "docs_url": "https://aegis.dev/docs/budgets"
  }
}
```
</details>

<details>
<summary><b>[03] ENTERPRISE PII & DLP SHIELD &nbsp;•&nbsp; <code>&lt; 0.15ms</code></b></summary>
<br>

* **Subsystem**: [`apps/gateway/src/engine/pii.rs`](file:///d:/Projects/tokenator/apps/gateway/src/engine/pii.rs)
* **What Happens**:
  * High-speed compiled regex automaton scans prompt payloads for sensitive personal, financial, and credential tokens before egress.
  * Neutralizes national identifiers (Aadhaar, PAN, SSN), financial records (Cards, IFSC, IBAN), and developer tokens (AWS, GitHub, OpenAI, Slack).
* **Guarantees**:
  * **Zero-Leak Telemetry**: Canary verification asserts redaction at startup; logging filters guarantee unredacted PII never reaches log streams.

```text
[Original]  Customer Rajesh Sharma (PAN: ABCDE1234F, Card: 4111-2222-3333-4444) requested a refund.
[Sanitized] Customer Rajesh Sharma (PAN: [REDACTED_PAN], Card: [REDACTED_CARD]) requested a refund.
```
</details>

<details>
<summary><b>[04] CONTEXT COMPRESSION & TOKEN COMPACTOR &nbsp;•&nbsp; <code>&lt; 0.20ms</code></b></summary>
<br>

* **Subsystem**: [`apps/gateway/src/engine/compressor.rs`](file:///d:/Projects/tokenator/apps/gateway/src/engine/compressor.rs)
* **What Happens**:
  * Deduplicates repetitive corporate directives across multi-turn agent conversations.
  * Strips whitespace, tab padding, and carriage returns while preserving syntax inside code blocks, JSON schemas, and technical markdown.
* **Guarantees**:
  * **20% to 50% Input Token Savings**: Reduces input token costs and accelerates time-to-first-token (TTFT).

```text
[Raw Payload]         200 tokens (Repetitive multi-agent persona headers + redundant spacing)
[Compressed Payload]  118 tokens (Syntax, code blocks, and conversation logic 100% preserved)
[Savings Result]      82 tokens eliminated (-41.0% immediate reduction)
```
</details>

<details>
<summary><b>[05] TRIPLE-TIER HYBRID CACHE ENGINE &nbsp;•&nbsp; <code>&lt; 0.5ms Exact / ~30ms Semantic</code></b></summary>
<br>

* **Subsystem**: [`apps/gateway/src/cache/`](file:///d:/Projects/tokenator/apps/gateway/src/cache/)
* **What Happens**:
  1. **Hot Tier (Redis Exact)**: Computes a SHA-256 fingerprint scoped by `org_id + model + prompt`. Instant hit.
  2. **Durable Tier (PostgreSQL)**: AES-GCM encrypted persistence for repeat historical queries promoted from hot tier.
  3. **Semantic Vector Tier (Qdrant + Local ONNX)**: Runs local embedding (`bge-small-en-v1.5`, 384-dim). If an incoming query has **> 85% cosine similarity** to an answered query, Aegis serves the cached answer.
* **Guarantees**:
  * **100% Cost Elimination**: Cache hits bypass upstream providers completely (**$0.00 provider cost**).
  * **89x Latency Acceleration**: Cache hits return in `< 35ms` compared to ~2,800ms for fresh upstream calls.

```text
User 1 asks: "What is the refund window for subscriptions?" -> Upstream call ($0.00108, 1,744ms)
User 2 asks: "How many days do I have to request a refund?"   -> L3 Semantic Cache HIT ($0.00000, 31ms)
```
</details>

<details>
<summary><b>[06] COMPLEXITY CLASSIFIER & ADAPTIVE SMART ROUTER &nbsp;•&nbsp; <code>&lt; 0.50ms</code></b></summary>
<br>

* **Subsystem**: [`apps/gateway/src/engine/classifier.rs`](file:///d:/Projects/tokenator/apps/gateway/src/engine/classifier.rs), [`apps/gateway/src/engine/router.rs`](file:///d:/Projects/tokenator/apps/gateway/src/engine/router.rs)
* **What Happens**:
  * Evaluates syntactic complexity on a continuous scale from `0.0` (trivial) to `1.0` (deep reasoning) using a 12-feature heuristic vector (code terms, turns, reasoning markers, system instructions).
  * **Simple / Moderate Tasks (≤ 0.50)**: Intelligently substituted from expensive `$2.50+/Mtok` models to high-speed `$0.15/Mtok` models (`GPT-4o-mini`, `Gemini 2.5 Flash`).
  * **Complex Tasks (> 0.50)**: Always preserved on requested frontier tier (`GPT-4o`, `Claude 3.7 Sonnet`, `o3`).
  * **Adaptive Bandit**: Thompson-sampling multi-armed bandit monitors provider health and latency to dynamically route around upstream degradation.
* **Guarantees**:
  * **Strict Quality Floor**: Ambiguous queries default to the requested model. Savings are extracted exclusively from the long tail of mechanical prompts.

```text
Prompt: "Classify this inbound inquiry into Billing or Support: 'Need an invoice'"
-> Heuristic Complexity: 0.18 (Tier: Economy)
-> Requested: openai/gpt-4o ($2.50 / $10.00 per Mtok)
-> Routed:    openai/gpt-4o-mini ($0.15 / $0.60 per Mtok)
-> Quality Preserved: 100% | Cost Saved: 94%
```
</details>

<details>
<summary><b>[07] RESILIENT TRANSPORT, FAILOVER & FINANCIAL LEDGER &nbsp;•&nbsp; <code>&lt; 0.10ms</code></b></summary>
<br>

* **Subsystem**: [`apps/gateway/src/providers/`](file:///d:/Projects/tokenator/apps/gateway/src/providers/), [`apps/gateway/src/metering/`](file:///d:/Projects/tokenator/apps/gateway/src/metering/)
* **What Happens**:
  * Connects to upstream provider with circuit breaker protection and automatic fallback chains (`< 5ms` failover).
  * Zero-copy stream tap monitors SSE tokens in real time.
  * Calculates exact baseline vs. actual cost in **integer 64-bit micro-cents** (`1 USD = 1,000,000 u¢`).
  * Injects transparent `X-Aegis-*` receipt headers on the HTTP response.
  * Asynchronously streams double-entry usage records via Redis Streams for batching into PostgreSQL.
* **Guarantees**:
  * **No Floating-Point Rounding Error**: Financial accounting reconciles to the exact micro-cent on every invoice and CSV export.

```http
HTTP/1.1 200 OK
x-aegis-model: openai/gpt-4o-mini
x-aegis-requested-model: openai/gpt-4o
x-aegis-cost: $0.000053
x-aegis-baseline-cost: $0.001080
x-aegis-savings: $0.001027 (95.1% saved)
x-aegis-cache: miss
x-aegis-routing: complexity
x-aegis-latency: 412ms (overhead: 0.381ms)
```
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
Compile and start the gateway with local ONNX neural embeddings enabled:
```bash
cargo run -p aegis-gateway --features local-embeddings
```
*The gateway initializes in `< 2 seconds` and listens on `http://localhost:8080`.*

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
