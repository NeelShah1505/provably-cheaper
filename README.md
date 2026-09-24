# Aegis: High-Performance AI Cost Optimization Gateway

<p align="center">
  <strong>Cut enterprise AI bills by 40% to 70% with zero application code changes and sub-millisecond gateway overhead.</strong><br>
  <em>Engineered for financial precision, cryptographic multi-tenancy, and microsecond latency.</em>
</p>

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

## Executive Summary

Enterprises and scale-ups are bleeding budget on unoptimized LLM calls. Over **60% of enterprise AI spend is pure waste**:
* **Overprovisioned Models**: Complex frontier models (`GPT-4o`, `Claude 3.7 Sonnet`) dispatched for mechanical tasks (data extraction, summarization, JSON schema normalization).
* **Zero Cache Leverage**: Repetitive or semantically identical queries hit upstreams repeatedly at full price and full network latency.
* **Context Bloat**: Large system instructions, repetitive agent frameworks, and excessive whitespace needlessly consumed on every turn.
* **Opaque Billing**: No per-request receipts, no double-entry ledger, and no hard spend circuit breakers.

**Aegis is an intelligent, high-throughput reverse proxy and financial control plane for LLMs.** Built in memory-safe **Rust**, Aegis drops directly between client applications and providers (OpenAI, Anthropic, Google Gemini, DeepSeek, Groq, Bedrock) via a **single-line `baseURL` change**, enforcing context compression, multi-tiered semantic caching, and dynamic complexity routing in **less than 1ms of gateway overhead**.

---

## End-to-End Request Pipeline Workflow

Every request submitted through Aegis flows through a deterministic 7-stage pipeline. The system provides two distinct resolution pathways:
1. **Fast-Path Cache Hit**: Sub-millisecond exact or semantic cache hit returning immediately at **$0.00 provider cost**.
2. **Optimization & Execution Path**: Context compression, heuristic complexity scoring, dynamic model substitution, automatic failover, and exact micro-cent receipt generation.

```mermaid
flowchart TD
    %% Styling
    classDef client fill:#f9f9f9,stroke:#333,stroke-width:2px;
    classDef gateway fill:#eef6ff,stroke:#2563eb,stroke-width:2px;
    classDef cache fill:#f0fdf4,stroke:#16a34a,stroke-width:2px;
    classDef routing fill:#fefce8,stroke:#ca8a04,stroke-width:2px;
    classDef upstream fill:#fdf2f8,stroke:#db2777,stroke-width:2px;
    classDef ledger fill:#faf5ff,stroke:#7c3aed,stroke-width:2px;

    Client["Client App / Agent<br/>(OpenAI / Anthropic SDK / Cline / Continue)"]:::client

    subgraph Aegis["Aegis Gateway Pipeline (Rust / Axum Hot-Path)"]
        direction TB
        
        %% Ingress & Security
        subgraph Stage1["1. Ingress & Security Guard (< 0.15ms)"]
            Auth["[1a] API Key Auth & Scoping<br/>SHA-256 lookup in Redis / LRU"]
            RateLimit["[1b] Rate Limiter<br/>Sliding-window Lua per key & org"]
            Budget["[1c] Budget Circuit Breaker<br/>Atomic spend reservation"]
            DLP["[1d] Enterprise DLP / PII Sanitizer<br/>Redacts PAN, Aadhaar, SSN, API keys"]
        end
        
        %% Compression & Normalization
        subgraph Stage2["2. Context Compression (< 0.20ms)"]
            Compressor["Prompt Compaction<br/>Whitespace collapse + System prompt deduplication"]
        end

        %% Triple-Tier Caching
        subgraph Stage3["3. Triple-Tier Cache Hierarchy"]
            L1Exact["Hot Tier: Redis Exact Cache<br/>SHA-256 fingerprint (<0.5ms)"]:::cache
            L2Durable["Durable Tier: PostgreSQL<br/>AES-GCM encrypted long-tail"]:::cache
            L3Semantic["Semantic Vector Tier: Qdrant + ONNX<br/>Local bge-small-en-v1.5 embeddings (<30ms)"]:::cache
        end

        %% Routing Engine
        subgraph Stage4["4. Complexity Classifier & Router (< 0.50ms)"]
            Classifier["Syntactic Complexity Classifier<br/>Heuristics + Reasoning Terms + Tools (0.0 - 1.0)"]:::routing
            Bandit["Thompson-Sampling Bandit<br/>Adaptive provider latency & error balancer"]:::routing
            Selector["Model Selector & Capability Filter<br/>Quality-safe downscaling to Economy tier"]:::routing
        end

        %% Upstream Execution
        subgraph Stage5["5. Resilient Provider Transport"]
            CircuitBreaker["Circuit Breaker & Fallback Chain<br/>Zero-delay failover on provider outage"]:::upstream
            StreamTap["Zero-Copy SSE Stream Tap<br/>Real-time token & chunk metering"]:::upstream
        end

        %% Financial Accounting
        subgraph Stage6["6. Financial Ledger & Receipt Generation (< 0.10ms)"]
            PricingCalc["Micro-Cent Pricing Engine<br/>Baseline vs Actual exact delta"]:::ledger
            HeaderInject["Receipt Header Injection<br/>x-aegis-cost, x-aegis-savings, x-aegis-model"]:::ledger
            AsyncEmit["Async Ledger Stream (Redis Streams)<br/>Background double-entry batching to PostgreSQL"]:::ledger
        end
    end

    subgraph Providers["Upstream AI Providers"]
        OpenAI["OpenAI (GPT-4o, o3, mini)"]
        Anthropic["Anthropic (Claude 3.7 / 3.5)"]
        Google["Google Gemini (2.5 Flash / Pro)"]
        Others["DeepSeek / Groq / Vertex / Bedrock"]
    end

    UI["Aegis Management Dashboard (Next.js 15)<br/>Live receipts, spend controls, analytics, & key management"]:::client

    %% Connections
    Client -->|1-line baseURL change| Auth
    Auth --> RateLimit --> Budget --> DLP --> Compressor
    Compressor --> L1Exact
    
    %% Cache evaluation flow
    L1Exact -->|Miss| L2Durable
    L2Durable -->|Miss| L3Semantic
    
    %% Fast-Path Hit
    L1Exact ---->|HIT: < 0.5ms, $0.00| HeaderInject
    L2Durable --->|HIT: < 3.0ms, $0.00| HeaderInject
    L3Semantic -->|HIT: > 85% similarity, ~30ms, $0.00| HeaderInject
    
    %% Miss -> Routing
    L3Semantic -->|MISS| Classifier
    Classifier --> Bandit --> Selector
    Selector --> CircuitBreaker
    
    %% Execution
    CircuitBreaker -->|HTTP / SSE Stream| Providers
    Providers --> StreamTap
    StreamTap --> PricingCalc
    PricingCalc --> HeaderInject
    HeaderInject -->|Return Response + Receipts| Client
    
    %% Persistence
    PricingCalc --> AsyncEmit
    AsyncEmit -.-> UI
```

---

## Detailed Pipeline Lifecycle

| Stage | Subsystem | Latency | Action / Guarantees |
| :--- | :--- | :--- | :--- |
| **01. Ingress & Auth** | `middleware::auth` | `< 0.05ms` | Hashes API key via SHA-256; validates tenant permissions; binds cryptographic `org_id` to request context. |
| **02. Spend Guard** | `middleware::budget` | `< 0.10ms` | Atomic reserve-then-true-up counter check in Redis; immediately halts requests with `402 Payment Required` if limit exceeded. |
| **03. DLP Sanitization** | `engine::pii` | `< 0.15ms` | High-speed pattern scan detecting credit cards, Aadhaar, PAN, SSNs, and leaked developer keys before network egress. |
| **04. Compression** | `engine::compressor` | `< 0.20ms` | Normalizes whitespace and deduplicates repetitive system prompts across turns (saves **20% to 50% input tokens**). |
| **05. Cache Hierarchy** | `cache::{exact, semantic}` | `< 0.5ms` (Exact)<br/>`< 35ms` (Vector) | Checks Redis L1 & Postgres L2 exact SHA-256 fingerprint. On miss, evaluates Qdrant vector space with local ONNX embeddings (`bge-small-en-v1.5`). |
| **06. Smart Routing** | `engine::classifier` | `< 0.50ms` | Analyzes syntactic complexity (0.0 to 1.0). Trivial tasks downscale to Economy (`$0.15/Mtok`); complex reasoning stays on Frontier (`$2.50+/Mtok`). |
| **07. Upstream Transport** | `providers::*` | Network | Connects to provider with retry/failover circuit breaker; taps SSE stream without adding buffering latency. |
| **08. Financial Ledger** | `metering::usage` | `< 0.05ms` | Calculates exact baseline vs. actual cost in **integer micro-cents**; injects `X-Aegis-*` headers; queues double-entry usage event. |

---

## Transparent Receipt Example: In Flight

When a client requests a frontier model (`openai/gpt-4o`) for a simple task, Aegis optimizes the request in real time:

```mermaid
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

Aegis conforms 100% to the OpenAI and Anthropic REST schemas. Point your existing client to Aegis by changing **one single line**:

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
| **Complexity-Aware Routing** | ❌ None | ❌ Static round-robin / fallback | **✅ Heuristic + Multi-Armed Bandit** |
| **Semantic Vector Cache** | ❌ None | Optional external vector DB | **✅ Local In-Process ONNX + Qdrant** |
| **Context Compression** | ❌ None | Basic truncation | **✅ Whitespace + System Deduplication** |
| **Cryptographic Multi-Tenancy** | ❌ None | Partial / App-level | **✅ Strict org_id scoping on all keys & queries** |
| **Enterprise DLP / PII Shield** | ❌ None | Add-on plugin | **✅ Built-in zero-leak regex engine** |
| **Deployment Model** | Cloud-only | Cloud / Self-hosted | **Self-hosted Docker / Kubernetes / Cloud** |

---

## Monorepo Architecture

```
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
