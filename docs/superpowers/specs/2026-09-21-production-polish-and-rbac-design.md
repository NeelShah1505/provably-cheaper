# Production Polish, Smart Routing Diagnostics & RBAC Enforcement Design Spec

**Date:** 2026-09-21  
**Status:** Approved for Implementation  
**Audience:** Aegis Engineering & Founders  

---

## 1. Problem Statement & User Findings

### 1.1 Complexity Score Flatlining at 0.75 for Cline Prompts
- **Observed Behavior:** Every prompt sent via the Cline extension in VS Code (even a single-word message like "meow") received a complexity score of `0.75`.
- **Root Cause:** In `apps/gateway/src/engine/classifier.rs`:
  ```rust
  if features.tools > 0.0 {
      return 0.75;
  }
  ```
  Because coding assistants like Cline pass tool definitions (`tools: [...]`) on every request, `features.tools` is always `1.0`. The classifier performed an immediate early return of `0.75`, completely skipping text heuristics, length normalization, triviality dampeners, and reasoning terms.
- **Solution:** Eliminate the hardcoded early return. Allow the full heuristic feature vector to evaluate dynamically. Apply tool calling as a graduated floor or weighted feature (e.g. baseline `0.35`–`0.40` Balanced tier floor rather than `0.75` Frontier tier). Simple prompts like "meow" or "what is 2+2" will score `0.20`–`0.35` (Economy/Balanced), while complex coding/reasoning prompts will score `0.75`–`0.95` (Frontier).

### 1.2 "Provider Unavailable" Rendered as "PASSTHROUGH" Instead of "FALLBACK"
- **Observed Behavior:** When a requested model (e.g. `zai/glm-5.3`) failed due to unconfigured credentials or an open circuit, the substitution to `vertex/gemini-2.5-pro` displayed a `PASSTHROUGH` badge instead of `FALLBACK`.
- **Root Cause:** The gateway assigns `reason: RoutingReason::ProviderUnavailable` (string `"provider_unavailable"`). In `apps/web/app/(dashboard)/requests/page.tsx`, `REASON_LABEL` only defined `complexity`, `policy`, `fallback`, `user_override`, and `passthrough`. Because `"provider_unavailable"` was missing, `REASON_LABEL[row.routing_reason] ?? "passthrough"` defaulted to `passthrough`.
- **Solution:** Add `provider_unavailable: "fallback"` (with tone `"pending"`) to `REASON_LABEL` and `REASON_TONE`. In `DecisionTrace`, replace the generic complexity explanation with a dedicated **[FALLBACK ROUTING ACTIVATED]** banner detailing the primary failure and failover candidate.

### 1.3 High Initial TTFT Latency (8.5s)
- **Observed Behavior:** The request took `8541ms` before the first token reached the client.
- **Root Cause:** The failover loop attempted to open an upstream stream to the primary provider (`zai`). Because ZAI was unreachable or unconfigured, the socket hung until the network timeout (~7.5s) expired before failing over to Vertex.
- **Solution:** Fail fast on unconfigured credentials or known open circuits before initiating network connections. If a provider has no valid credential or its circuit breaker is already tripped, skip directly to the next healthy candidate in `< 5ms`.

### 1.4 API Keys RBAC & Allowed Scope Enforcement
- **Observed Behavior:** Members and viewers could view the "Create API Key" form, create multiple keys for themselves or on the same email, and edit allowed scopes and rate limits.
- **Root Cause:** `canManageKeysForRole` allowed `member`, and `require_key_writer` on the gateway checked `matches!(role, "owner" | "admin" | "member")`.
- **Solution:**
  - Restrict `require_key_writer` and `canManageKeys` strictly to `owner` and `admin`.
  - Provide a dedicated **"Request API Key / Top-Up"** flow for members.
  - Make `Allowed Scope`, `Rate Limit`, and `Budget` strictly read-only for members.
  - Enable `can_reveal` for members on keys specifically assigned to their `user_id`.
  - Add organizational default key rate limit and monthly budget settings in `Settings` &rarr; `Organization`.
  - Show actual organizational defaults in key creation placeholders (`Org default (60 req/min)`).

### 1.5 Audit Logs Governance & Layout
- **Observed Behavior:** Members in Enterprise orgs could view `/audit`; the Actor column showed truncated UUIDs (`ecedc1e8`); columns were clipped (`p 21, :02:36 T`); details showed unparsed JSON strings.
- **Root Cause:**
  - `list_audit_log` used `require_reader` instead of `require_writer`.
  - `list_audit_logs` SQL query did not join `users` table to fetch user name and email.
  - `renderAuditDetails` checked `"api_key.created"` instead of `"key.created"`, falling back to `JSON.stringify()`.
- **Solution:**
  - Gate `list_audit_log` and `audit_log_export` to `require_writer`.
  - Hide `/audit` from sidebar for non-admins; show access restricted on direct load.
  - `LEFT JOIN users u ON a.user_id = u.id` in `repo::list_audit_logs` and return `actor_name` and `actor_email`.
  - Add human-readable renderers for `key.created`, `key.revealed`, `key.revoked`, etc.
  - Fix table layout column widths to prevent clipping and unnecessary horizontal scroll.

---

## 2. Architecture & Data Flow

```mermaid
graph TD
    Client[Client e.g. Cline / SDK] --> Gateway[Aegis Gateway]
    Gateway --> Classifier[Classifier v1/v2: Heuristic Feature Scoring]
    Classifier --> DynamicScore[Dynamic Score 0.00 - 1.00]
    
    DynamicScore --> Router[Routing Engine]
    Router --> Bandit[UCB1 Multi-Armed Bandit: Online Learning]
    Bandit --> SelectedModel[Selected Model Candidate]
    
    SelectedModel --> CircuitCheck{Provider Health & Credentials?}
    CircuitCheck -->|Fast Fail / Circuit Open| Fallback[Instant Failover Candidate < 5ms]
    CircuitCheck -->|Healthy & Keyed| Upstream[Upstream Provider Execution]
    
    Upstream --> StreamMeter[Streaming Token Metering & TTFT]
    Fallback --> StreamMeter
    
    StreamMeter --> RegretDetector[Regret & Feedback Loop]
    RegretDetector -->|Closed-Loop Reward / Penalty| Bandit
```

---

## 3. The 4 Layers of Smart Routing Intelligence (For Product Presentation)

1. **Layer 1: Deterministic Heuristic Scoring (0.5ms)**:
   Extracts 12 structural, syntactical, and semantic signals (reasoning verbs, code blocks, chaining connectives, prompt token length, conversation turns, mechanical task vocabulary). Produces an explainable 0.00–1.00 complexity score.
2. **Layer 2: Capability & Policy Guardrails**:
   Enforces organizational allowlists, provider rate limits, budget ceilings, and feature requirements (e.g. tool calling, vision, JSON mode).
3. **Layer 3: Outcome-Driven UCB1 Multi-Armed Bandit**:
   Balances exploration of new/cheaper models with exploitation of proven high-margin models. Adjusts model selection dynamically based on historical quality and cost outcomes.
4. **Layer 4: Closed-Loop Regret Detection**:
   Monitors immediate follow-ups (repeats within 45s, phrases like "try again" or "that didn't work"). Automatically penalizes underperforming models, allowing the routing engine to continuously learn and self-heal.
