/**
 * How Aegis compares — a per-product matrix, not a per-category hand-wave.
 *
 * The table this replaces grouped four vendors into a row ("Portkey · Helicone · LiteLLM ·
 * Cloudflare") and gave the group one mark per column. That is unfair in both directions:
 * LiteLLM redacts Aadhaar and Cloudflare enforces budgets before the call, while the group
 * row said "partial"; and the group row claimed semantic caching that Helicone and
 * Cloudflare do not have. Anyone technical in the room would have caught it.
 *
 * Every mark below was read out of the vendor's own documentation on 2026-10-27, never from
 * a marketing page or a third-party listicle, and the differentiator columns were verified
 * twice. Where a vendor's marketing and its docs disagree, the docs win and the note says so.
 * `verdict` is deliberately blunt and `note` carries the distinction, because "no" with no
 * explanation is how a comparison table loses the room.
 *
 * Keep this honest. It is a sales asset only for as long as every cell survives being
 * checked by the person across the table.
 */

export const COMPARISON_VERIFIED = "2026-10-27";

/** Counted, not written out: a hand-typed total goes stale the first time a row is added. */
export const comparisonProductCount = () => PRODUCTS.length;

type Mark = "yes" | "partial" | "no" | "unknown";

interface Cell {
  v: Mark;
  /** The distinction. Shown on hover and in the expandable detail list. */
  n?: string;
}

interface Product {
  name: string;
  kind: string;
  /** Status note: acquisition, pivot, discontinuation. Shown under the name. */
  status?: string;
  isAegis?: boolean;
  cells: Record<string, Cell>;
}

/** Column groups, each rendered as its own table so no row needs 17 columns. */
export const GROUPS: { id: string; title: string; blurb: string; cols: { k: string; label: string }[] }[] = [
  {
    id: "routing",
    title: "Routing and model selection",
    blurb:
      "The question that separates a router from a load balancer: does it predict how well each model would answer this request, and let you set the bar it has to clear?",
    cols: [
      { k: "endpoint", label: "One OpenAI-compatible endpoint" },
      { k: "failover", label: "Provider failover" },
      { k: "quality", label: "Quality-aware selection" },
      { k: "bar", label: "Quality bar you set" },
      { k: "why", label: "Per-request reason, on live traffic" },
    ],
  },
  {
    id: "cache",
    title: "Caching and context compression",
    blurb:
      "Paying twice for the same answer, and paying for tokens the model did not need. Note the difference between a cache the gateway owns and passing through the provider's own prompt cache.",
    cols: [
      { k: "exact", label: "Exact cache (gateway's own)" },
      { k: "semantic", label: "Semantic cache" },
      { k: "compress", label: "Context compression" },
      { k: "compact", label: "Compaction to fit the window" },
      { k: "facts", label: "Fact retention measured" },
    ],
  },
  {
    id: "govern",
    title: "Privacy, budgets and control",
    blurb:
      "What a security review and a finance team ask for. A budget that alerts you after the money is gone is not a budget.",
    cols: [
      { k: "pii", label: "PII redacted before the provider sees it" },
      { k: "india", label: "Indian IDs (Aadhaar, PAN)" },
      { k: "budget", label: "Budget enforced before the call" },
      { k: "policy", label: "Model deny / pin per key or team" },
      { k: "sso", label: "SSO · SCIM · audit log" },
    ],
  },
  {
    id: "money",
    title: "Proving the saving, and what it costs you",
    blurb:
      "Everyone reports what you spent. The open question is what you would have spent otherwise — and no product in this table answers it except Aegis.",
    cols: [
      { k: "receipt", label: "Per-request cost vs the model you asked for" },
      { k: "split", label: "Savings split by routing / cache / compression" },
      { k: "latency", label: "Gateway overhead published" },
      { k: "selfhost", label: "Self-hostable" },
      { k: "pricing", label: "Pricing model" },
    ],
  },
];

export const PRODUCTS: Product[] = [
  {
    name: "Aegis",
    kind: "AI gateway",
    isAegis: true,
    cells: {
      endpoint: { v: "yes", n: "OpenAI and Anthropic shapes, same key, same base URL." },
      failover: { v: "yes", n: "Only provider-side failures open a breaker, so one tenant's bad request cannot take a provider out for everyone." },
      quality: { v: "yes", n: "Predicts acceptance per model for the classified task, then takes the cheapest clearing the bar." },
      bar: { v: "yes", n: "Five modes set the margin: quality 0.5%, balanced 2%, speed 3%, economy 8%. A separate ability floor bounds what a misjudged estimate can cost." },
      why: { v: "yes", n: "A sentence on every response naming the objective, difficulty, candidates, the bar and the model chosen." },
      exact: { v: "yes", n: "Three tiers: in-process, Redis, and durable Postgres encrypted per tenant." },
      semantic: { v: "yes", n: "Threshold adapts by task: 0.96 code, 0.92 reasoning, 0.82-0.88 prose. Tool traffic is excluded by design." },
      compress: { v: "yes", n: "Lossless pass on every request: terminal escapes, redrawn progress bars, JSON whitespace in tool output. Byte-stable, so the provider's prompt cache still matches." },
      compact: { v: "yes", n: "Only when the conversation will not fit. Task, first turn and latest turn pinned; removed turns leave a block quoted verbatim from them." },
      facts: { v: "yes", n: "93.8% of planted facts kept on the eval set, every critical one, against 34.7% for the compressor it replaced." },
      pii: { v: "yes", n: "Before every cache tier and again after compression. Covers text, multi-part, system prompts, tool results, tool-call arguments and embeddings input." },
      india: { v: "yes", n: "Aadhaar, PAN, Voter ID, IFSC, driving licence and passport as typed tokens, plus JWTs, AWS keys, GitHub and Slack tokens." },
      budget: { v: "yes", n: "A reservation sized from the request's projected cost, refused with 402 before any provider call. Pinned by a concurrency test against a nearly exhausted cap." },
      policy: { v: "yes", n: "Deny answers 403 with no upstream call; a pin serves exactly the pinned model." },
      sso: { v: "yes", n: "SAML and OIDC, SCIM provisioning, audit log." },
      receipt: { v: "yes", n: "Every response carries the actual cost and the baseline for the model that was requested." },
      split: { v: "yes", n: "Three headers per request: savings from routing, from cache, from compression." },
      latency: { v: "yes", n: "Measured 2026-10-27: 4 ms on a cache hit, ~7 ms routed. A semantic-cache miss adds 0.6-3.0 s while the embedding is computed - being fixed." },
      selfhost: { v: "yes", n: "Docker Compose, your infrastructure, your provider keys." },
      pricing: { v: "yes", n: "Plan fee plus a share of measured savings. No savings in a month means no share." },
    },
  },

  // ---- AI gateways -------------------------------------------------------
  {
    name: "Portkey",
    kind: "AI gateway",
    status: "Acquired by Palo Alto Networks, ~May 2026; folding into Prisma AIRS",
    cells: {
      endpoint: { v: "yes" },
      failover: { v: "yes", n: "Ordered fallback, static-weight load balancing, retries." },
      quality: { v: "no", n: "Four strategies: single, fallback, load balance, and conditional rules you write. No quality prediction. The acquisition press mentions 'semantic routing'; no Portkey doc describes it." },
      bar: { v: "no" },
      why: { v: "no", n: "Returns which target fired (last-used-option-index), never why. No header even names the provider that answered." },
      exact: { v: "yes" },
      semantic: { v: "yes", n: "Cosine, default threshold 0.95. Paid tier; docs disagree on whether Pro or Enterprise only." },
      compress: { v: "partial", n: "Via the third-party Headroom guardrail, which you deploy yourself. Portkey does not host it and it fails open." },
      compact: { v: "no" },
      facts: { v: "no" },
      pii: { v: "yes", n: "Redacted before the provider. Exactly seven types." },
      india: { v: "no", n: "Phone, email, location, IP, US SSN, names, credit card. Aadhaar and PAN only via hand-written regex." },
      budget: { v: "partial", n: "Rejects with 412 once the cap is hit, but spend is tracked from request logs, so the crossing request can overshoot. Models with no price on file count as zero." },
      policy: { v: "yes", n: "Org and workspace level; per-key unconfirmed." },
      sso: { v: "yes", n: "All Enterprise." },
      receipt: { v: "no" },
      split: { v: "no", n: "Cache hit-rate only." },
      latency: { v: "no" },
      selfhost: { v: "partial", n: "Gateway is MIT, but the control plane is proprietary and cannot be self-hosted. Hybrid puts only the data plane in your VPC." },
      pricing: { v: "yes", n: "Free tier, Pro $49/mo for 100K requests, then overage. Request-volume tiers." },
    },
  },
  {
    name: "Helicone",
    kind: "AI gateway + observability",
    status: "Acquired by Mintlify ~Mar 2026; their site now says 'no longer part of Mintlify'. Roadmap unsettled",
    cells: {
      endpoint: { v: "yes" },
      failover: { v: "yes", n: "Error failover and load balancing among equal-cost providers." },
      quality: { v: "no", n: "Cheapest provider first, then load balance. Marketing says 'intelligent routing'; docs back cost-first plus failover." },
      bar: { v: "no" },
      why: { v: "no", n: "No model, cost or rationale header documented." },
      exact: { v: "yes" },
      semantic: { v: "no", n: "Key is a hash of the body. Their blog discusses semantic caching as a concept; the product does not have it." },
      compress: { v: "partial", n: "Truncate / middle-out, but only when the input already exceeds the context window. Overflow rescue, not routine compression." },
      compact: { v: "partial", n: "Truncation, not a fact-preserving summary." },
      facts: { v: "no" },
      pii: { v: "no", n: "Omit-logs affects storage only; the body still reaches the backend. Their security feature blocks prompts, it does not redact them." },
      india: { v: "no" },
      budget: { v: "partial", n: "A cost-based rate limit returns 429, but docs never state the provider call is skipped. Dashboard spend limits are alerts." },
      policy: { v: "unknown" },
      sso: { v: "partial", n: "SSO on Enterprise. No SCIM or audit-log documentation found." },
      receipt: { v: "no" },
      split: { v: "partial", n: "Cache savings only." },
      latency: { v: "no" },
      selfhost: { v: "yes", n: "Platform Apache-2.0. The Rust gateway repo's sidebar says GPL-3.0 while its README says Apache - genuinely contradictory." },
      pricing: { v: "yes", n: "Free tier, Pro $79/mo, Team $799/mo. Per-unit overage rates not published." },
    },
  },
  {
    name: "LiteLLM",
    kind: "AI gateway (open source)",
    cells: {
      endpoint: { v: "yes" },
      failover: { v: "yes" },
      quality: { v: "partial", n: "The Auto Router classifies the prompt into simple/medium/complex/reasoning tiers and maps each tier to a model. That is request difficulty, not per-model quality prediction." },
      bar: { v: "no", n: "No configurable quality threshold." },
      why: { v: "partial", n: "Returns the tier, the mechanism that chose it and a numeric score - but not a cost-versus-quality justification." },
      exact: { v: "yes" },
      semantic: { v: "yes", n: "Redis, Valkey or Qdrant, cosine, configurable threshold. Their own docs warn it is for single-shot prompts and 'goes badly wrong on agentic traffic'." },
      compress: { v: "partial", n: "Beta, and SDK-only: selective elision with retrieval, not available on the proxy path." },
      compact: { v: "partial", n: "trim_messages() is plain truncation." },
      facts: { v: "partial", n: "One vendor benchmark on five tasks; it reports hunk overlap degrading from 0.582 to 0.361." },
      pii: { v: "yes", n: "Presidio runs as a pre-call hook and mutates the outbound request; originals can be restored in the response." },
      india: { v: "yes", n: "The only competitor covering them. Via Presidio: IN_PAN, IN_AADHAAR, IN_GSTIN, IN_VOTER. Requires deploying Presidio yourself and opting in per entity." },
      budget: { v: "yes", n: "Reservation enabled by default: estimates maximum cost from the request and rejects before dispatch. Needs Postgres, or the global check is skipped." },
      policy: { v: "yes", n: "Allowlist." },
      sso: { v: "yes", n: "Enterprise; SSO free up to 5 users." },
      receipt: { v: "no" },
      split: { v: "partial", n: "A cost dashboard with tabs, but auto-router savings are measured against the most expensive model in the router and explicitly 'account for caching in both directions' - so routing is not isolated." },
      latency: { v: "no" },
      selfhost: { v: "yes", n: "MIT, except the enterprise/ directory under a commercial licence." },
      pricing: { v: "yes", n: "Free self-hosted. Enterprise sales-quoted, 'never per token'; no public figures." },
    },
  },
  {
    name: "Cloudflare AI Gateway",
    kind: "AI gateway",
    cells: {
      endpoint: { v: "yes" },
      failover: { v: "yes" },
      quality: { v: "partial", n: "The closest of any hosted product: its Auto Router classifies task type and difficulty, then weighs expected quality against cost. But the pool is Cloudflare-managed and the quality metric is unpublished." },
      bar: { v: "no", n: "Allowlists only; no quality threshold to set." },
      why: { v: "partial", n: "A routing-reason header, but it is an eight-value enum - a category label, not candidates and scores." },
      exact: { v: "yes", n: "Identical requests only." },
      semantic: { v: "no", n: "Docs: 'We plan on adding semantic search for caching in the future.'" },
      compress: { v: "no", n: "The word does not appear in the AI Gateway docs." },
      compact: { v: "no" },
      facts: { v: "no" },
      pii: { v: "no", n: "DLP is real and in-gateway, but the actions are Pass, Flag and Block. It blocks; it does not redact." },
      india: { v: "no", n: "Predefined profiles cover US, AU, CA, FR, HK, ID, MY, PH, SG, TW, TH and UK national identifiers. No India entry." },
      budget: { v: "yes", n: "'Before sending a request to the provider, AI Gateway evaluates all applicable spend limit rules.' Eventually consistent, so a burst can briefly exceed." },
      policy: { v: "partial", n: "No per-key model policy; a token cannot be restricted to one gateway. Their recommended isolation is separate accounts." },
      sso: { v: "yes", n: "SSO free on all plans, SCIM Enterprise. But the audit log records only three AI Gateway actions: create, delete, edit gateway." },
      receipt: { v: "no" },
      split: { v: "no", n: "Analytics report cached-response percentage, with no dollar figure and no tokens-saved metric." },
      latency: { v: "no" },
      selfhost: { v: "no" },
      pricing: { v: "yes", n: "Core features free; you pay for logs, plus a 5% fee on credit purchases under Unified Billing." },
    },
  },
  {
    name: "Kong AI Gateway",
    kind: "API gateway",
    cells: {
      endpoint: { v: "yes" },
      failover: { v: "yes", n: "Retries, failover criteria, circuit breaker." },
      quality: { v: "no", n: "Load balancing plus a static priority chain. Their 'semantic' balancer matches the prompt against static model descriptions, not predicted quality." },
      bar: { v: "no" },
      why: { v: "no", n: "A header naming the resolved model - which, not why." },
      exact: { v: "yes", n: "Enterprise only." },
      semantic: { v: "yes", n: "Embeddings in Redis, Valkey or pgvector. Enterprise only." },
      compress: { v: "yes", n: "LLMLingua-2 before proxying. Enterprise only, and needs a private Docker image from Kong Support." },
      compact: { v: "no" },
      facts: { v: "no" },
      pii: { v: "yes", n: "Best entity coverage of any competitor. Redacts before the provider, with optional restore on response. Enterprise only." },
      india: { v: "partial", n: "Aadhaar is explicitly named under its national-ID category. PAN is not mentioned anywhere." },
      budget: { v: "partial", n: "Real currency budgets, but their own docs say cost 'is only reflected during the next request' - so the crossing request is fully dispatched and billed." },
      policy: { v: "yes", n: "Allow or deny per consumer and consumer group." },
      sso: { v: "yes", n: "OIDC and SAML, audit logs with 7-day retention in Konnect. SCIM asserted only by an Okta listing, not Kong's docs." },
      receipt: { v: "no", n: "Detailed cost accounting, no counterfactual." },
      split: { v: "no" },
      latency: { v: "no" },
      selfhost: { v: "partial", n: "Core Kong is Apache-2.0, but only six AI plugins are open source. Everything that makes it an AI gateway is Enterprise-tier." },
      pricing: { v: "yes", n: "Plus from $25/mo plus usage, with the AI plugins a paid add-on; Enterprise custom." },
    },
  },
  {
    name: "TrueFoundry",
    kind: "AI gateway",
    cells: {
      endpoint: { v: "yes" },
      failover: { v: "yes" },
      quality: { v: "no", n: "Request-complexity tiering. Their own docs say the classifier 'judges the request's difficulty, not the models' output quality'." },
      bar: { v: "no" },
      why: { v: "partial", n: "The best structured answer of any competitor: tier served, the cause, and the fallback chain with a reason per target. Still explains the tier, not a model-versus-model comparison." },
      exact: { v: "yes" },
      semantic: { v: "yes", n: "Cosine with a configurable threshold; returns the similarity score." },
      compress: { v: "partial", n: "OpenAI and Responses-API only, surfacing the provider's own capability." },
      compact: { v: "partial", n: "Conversation compaction, same narrow scope." },
      facts: { v: "no" },
      pii: { v: "yes", n: "Mutates the request, and can redact responses too. Managed SaaS only; self-hosted must bring its own engine." },
      india: { v: "partial", n: "Aadhaar appears in a marketing blog post, never in the reference docs, which decline to publish the entity list. PAN nowhere." },
      budget: { v: "yes", n: "Strongest of any competitor: enforce mode is default and the check runs before targets resolve." },
      policy: { v: "partial", n: "Allow-list per model account to teams or users. Denying one model, or scoping a key to a model list, is not documented." },
      sso: { v: "yes", n: "OIDC and SAML with SCIM. No audit-log documentation page." },
      receipt: { v: "partial", n: "Closest of any competitor: a per-request saving against the configured complex-tier baseline - but that is not the model the caller asked for, and it is a telemetry attribute, not a receipt returned to the caller." },
      split: { v: "partial", n: "Separates provider caching, gateway caching and auto-routing. Compression is not attributed." },
      latency: { v: "no" },
      selfhost: { v: "partial", n: "Self-hostable in your VPC, but proprietary - there is no gateway repository." },
      pricing: { v: "yes", n: "$25 per user per month on Pro with a request allowance; self-hosted gateway around $600/mo." },
    },
  },
  {
    name: "OmniRoute",
    kind: "Self-hosted gateway (MIT)",
    status: "81.6k stars, very active, but single-maintainer and aimed at individual developers",
    cells: {
      endpoint: { v: "yes", n: "Self-hosted only; no hosted endpoint." },
      failover: { v: "yes", n: "Quota-aware fallback with a circuit breaker." },
      quality: { v: "no", n: "Sixteen-factor weighted scoring dominated by health, inverse cost and inverse latency. Its quality factor carries 2-3% of the weight, is retrospective feedback, and is empty after a restart." },
      bar: { v: "no" },
      why: { v: "partial", n: "Live responses carry a strategy label only. The full ranked rationale exists on a preview endpoint that does not execute the request." },
      exact: { v: "yes" },
      semantic: { v: "yes", n: "Cosine at 0.8, Redis or memory, 30-minute TTL. Opt-in." },
      compress: { v: "yes", n: "Pre-dispatch token reduction. The 15-95% claim is the project's own, unmeasured." },
      compact: { v: "no" },
      facts: { v: "no" },
      pii: { v: "partial", n: "Redacts the outbound payload, but off by default - without the flag the guardrail only counts detections." },
      india: { v: "no", n: "Eleven built-in types, US and Brazil centric (CPF, CNPJ). No Aadhaar, no PAN." },
      budget: { v: "yes", n: "Middleware on every inference route, with a strict mode that returns 402 rather than overspending. Cost is recorded after the response, so one request can overshoot." },
      policy: { v: "yes", n: "Per-key allowed models and a hard forced-model pin." },
      sso: { v: "no", n: "OIDC login for the dashboard only. SAML and SCIM appear nowhere in the repository." },
      receipt: { v: "partial", n: "Reports cost avoided by the cache, and a dashboard estimate against list prices - never against the model the caller asked for." },
      split: { v: "partial", n: "Cache in dollars and compression in tokens, two of three, in mismatched units. Routing savings are not separated." },
      latency: { v: "no" },
      selfhost: { v: "yes", n: "MIT, actively developed." },
      pricing: { v: "yes", n: "Free. Note its documentation includes provider ban-evasion guidance, which is a terms-of-service risk for a company deployment." },
    },
  },
  {
    name: "Vercel AI Gateway",
    kind: "AI gateway",
    cells: {
      endpoint: { v: "yes" },
      failover: { v: "yes", n: "Chooses providers on recent uptime and latency." },
      quality: { v: "no", n: "Static rewrite rules plus sorting providers of the model you already named. It never picks a different model on quality grounds." },
      bar: { v: "no" },
      why: { v: "partial", n: "A readable reasoning string - but about provider ranking and failover, not model choice." },
      exact: { v: "no", n: "No gateway-owned cache. It injects breakpoints so the provider caches; identical requests still reach the provider." },
      semantic: { v: "no" },
      compress: { v: "no" },
      compact: { v: "no" },
      facts: { v: "no" },
      pii: { v: "no", n: "Their security section lists its whole control set; redaction is not in it. Prompts reach the provider in full." },
      india: { v: "no" },
      budget: { v: "partial", n: "Blocks with 402 before the request, but their docs call it 'a soft cap, not a hard limit' - the crossing request completes. BYOK spend is not counted at all." },
      policy: { v: "partial", n: "Team-wide deny and rewrite rules, and an allowlist that costs $0.10 per 1,000 requests. No per-key policy." },
      sso: { v: "partial", n: "SAML on Pro as a paid add-on, SCIM and audit logs Enterprise. No AI Gateway action appears in the audit log." },
      receipt: { v: "partial", n: "Returns a market-rate cost, but for the same inference - not for a different, requested model." },
      split: { v: "no" },
      latency: { v: "no" },
      selfhost: { v: "no", n: "Hosted only; the SDK is open source, the gateway is not." },
      pricing: { v: "yes", n: "No markup on tokens, but several governance features carry per-request surcharges." },
    },
  },

  // ---- Routers and aggregators ------------------------------------------
  {
    name: "OpenRouter",
    kind: "Router / aggregator",
    status: "Being acquired by Stripe, announced Aug 2026; product continuing",
    cells: {
      endpoint: { v: "yes" },
      failover: { v: "yes" },
      quality: { v: "partial", n: "Its Pareto router filters by a third-party benchmark percentile then sorts by price. A quality bar over a static ranking, not a prediction for your request." },
      bar: { v: "partial", n: "A minimum coding score mapped to tiers." },
      why: { v: "partial", n: "Opt-in metadata listing candidates and the outcome. Its summary field reads, literally, 'available=1, selected=OpenAI'." },
      exact: { v: "yes", n: "Its own cache, but opt-in and off by default." },
      semantic: { v: "no" },
      compress: { v: "partial", n: "Removes or truncates messages from the middle, and only on context overflow." },
      compact: { v: "partial", n: "Truncation, not a preserved summary." },
      facts: { v: "no" },
      pii: { v: "partial", n: "Input scanned before forwarding; matches become placeholders or a 403. Responses are not scanned." },
      india: { v: "no", n: "Its only national ID preset is US SSN. Aadhaar and PAN would need custom regex." },
      budget: { v: "yes", n: "'Budget checks run before the request is routed to a provider.' In-flight requests still complete." },
      policy: { v: "yes", n: "Allowlists per key and per member. No denylist." },
      sso: { v: "yes", n: "SAML and SCIM on Enterprise. No audit-log page either way." },
      receipt: { v: "no" },
      split: { v: "partial", n: "Isolates what caching saved. Nothing for routing or compression." },
      latency: { v: "no" },
      selfhost: { v: "no" },
      pricing: { v: "yes", n: "Inference at provider list price; 5.5% platform fee on credit purchases. BYOK free to $25k/mo, then 5%." },
    },
  },
  {
    name: "Not Diamond",
    kind: "Routing advisor — not in the request path",
    status: "Returns a model recommendation; you execute it yourself. Its blanks below are category differences, not gaps",
    cells: {
      endpoint: { v: "no", n: "Returns a model name; you then call that model with your own keys." },
      failover: { v: "no", n: "They assign failover to the gateway layer, by their own description." },
      quality: { v: "yes", n: "The strongest quality prediction in this table: a trained router predicting reward and cost per model at each step, with a published benchmark methodology." },
      bar: { v: "partial", n: "A cost-quality tradeoff dial from 0 to 10, rather than an explicit quality threshold." },
      why: { v: "no", n: "The response carries the chosen model and a session id. No rationale, confidence or predicted value." },
      exact: { v: "no" },
      semantic: { v: "no" },
      compress: { v: "no", n: "Their prompt optimisation rewrites prompts offline against an eval set, not at request time." },
      compact: { v: "no" },
      facts: { v: "no" },
      pii: { v: "no", n: "A different approach: a local agent extracts derived metadata so prompts never reach them at all." },
      india: { v: "no" },
      budget: { v: "no", n: "Architecturally cannot enforce one - it never sees the spend." },
      policy: { v: "unknown" },
      sso: { v: "partial", n: "SAML on Enterprise. SCIM and audit logs not mentioned." },
      receipt: { v: "no" },
      split: { v: "no", n: "Routing is its only lever, so there is nothing to split." },
      latency: { v: "no" },
      selfhost: { v: "partial", n: "Client SDK and an older router trainer are open source; the production router is not." },
      pricing: { v: "yes", n: "$0.05 per million tokens routed - a fee on routing, not a markup on tokens." },
    },
  },
  {
    name: "Requesty",
    kind: "Router / aggregator",
    cells: {
      endpoint: { v: "yes" },
      failover: { v: "yes" },
      quality: { v: "no", n: "A task-category classifier that reads only the first user message and matches it against route labels you write. Their docs say it 'never sees model names'." },
      bar: { v: "partial", n: "A confidence threshold on the category match, not on answer quality." },
      why: { v: "no", n: "Only the served model is returned; the match probabilities appear in a console test panel, not on live traffic." },
      exact: { v: "partial", n: "No cache of their own: 'the router doesn't store or return responses'. It inserts breakpoints so the provider caches." },
      semantic: { v: "no" },
      compress: { v: "no" },
      compact: { v: "no" },
      facts: { v: "no" },
      pii: { v: "partial", n: "Masks with synthetic values before the provider and restores them in the response. The entity list is not published." },
      india: { v: "no", n: "No India-specific identifier is mentioned anywhere in their docs." },
      budget: { v: "partial", n: "A hard block at the router when a spend limit is reached, but no doc states the check is per-request before dispatch." },
      policy: { v: "yes", n: "Reusable access lists per group and per key, enforced before dispatch." },
      sso: { v: "yes", n: "SAML and OIDC, SCIM by request, audit log on Enterprise." },
      receipt: { v: "no", n: "Returns the actual cost, with nothing to compare it against." },
      split: { v: "no", n: "Their savings tab reports prompt-caching dollars only." },
      latency: { v: "no" },
      selfhost: { v: "no" },
      pricing: { v: "yes", n: "Free tier, then a 5% markup on model cost." },
    },
  },

  // ---- No longer competing ----------------------------------------------
  {
    name: "Martian",
    kind: "Router — retired",
    status: "Pivoted to an interpretability lab. The router is gone; the commercial product is now 'Ship' under the Thesean AI brand",
    cells: {
      endpoint: { v: "yes", n: "The old gateway still answers, but its docs no longer mention routing at all." },
      failover: { v: "no", n: "Docs tell you to implement your own backoff." },
      quality: { v: "partial", n: "Ship takes the model you name as a quality bar and finds a cheaper way to meet it. The mechanism is deliberately undisclosed and there is no tunable." },
      bar: { v: "no" },
      why: { v: "no", n: "The model field echoes what you asked for, not what actually ran - less than a model name." },
      exact: { v: "no" }, semantic: { v: "no" }, compress: { v: "no" }, compact: { v: "no" }, facts: { v: "no" },
      pii: { v: "no" }, india: { v: "no" },
      budget: { v: "partial", n: "A prepaid balance gate only. No per-key or per-period cap." },
      policy: { v: "unknown" },
      sso: { v: "partial", n: "Okta OIDC on Enterprise. Their own page notes it does not deprovision users." },
      receipt: { v: "no" }, split: { v: "no" }, latency: { v: "no" }, selfhost: { v: "no" },
      pricing: { v: "partial", n: "A flat 50% of the reference model's token price. Both pricing pages return 404; rates are published only through the API." },
    },
  },
  // ---- Observability: beside the request path, not in it --------------
  {
    name: "Langfuse",
    kind: "Observability — not in the request path",
    status: "Acquired by ClickHouse, Jan 2026. A gateway is on its roadmap, not shipped",
    cells: {
      endpoint: { v: "no", n: "Its SDKs export traces in the background. Its own migration guide: 'Observability moves out of the request path'." },
      failover: { v: "no", n: "Their docs name routing, failover and caching as another product's features, not theirs." },
      quality: { v: "no" }, bar: { v: "no" }, why: { v: "no" },
      exact: { v: "no", n: "Their 'prompt caching' caches prompt template objects, not completions." },
      semantic: { v: "no" }, compress: { v: "no" }, compact: { v: "no" }, facts: { v: "no" },
      pii: { v: "no", n: "Masking runs before data reaches Langfuse. The prompt still goes to the provider unmodified - they say the two concerns 'exist independently'." },
      india: { v: "no" },
      budget: { v: "no", n: "Alerts only. Their own words: 'Enforcement belongs in the request path, which is a gateway job.'" },
      policy: { v: "no" },
      sso: { v: "yes", n: "OIDC on Enterprise, SAML not supported; SCIM and audit logs Enterprise." },
      receipt: { v: "no" },
      split: { v: "partial", n: "Reports cached tokens." },
      latency: { v: "no", n: "Not applicable - off the request path." },
      selfhost: { v: "yes", n: "MIT, with enterprise directories under a commercial licence." },
      pricing: { v: "yes", n: "Metered on telemetry ingested. Free to $2,499/mo." },
    },
  },
  {
    name: "Datadog",
    kind: "Observability — not in the request path",
    status: "An AI Gateway exists as an application-gated product preview, absent from the docs index",
    cells: {
      endpoint: { v: "no", n: "The GA product traces your gateway; it is not one. Their unlaunched preview would be." },
      failover: { v: "no" },
      quality: { v: "no", n: "The preview claims cost-based shifting. No quality prediction is documented anywhere." },
      bar: { v: "no" }, why: { v: "no" },
      exact: { v: "no" }, semantic: { v: "no" }, compress: { v: "no" }, compact: { v: "no" }, facts: { v: "no" },
      pii: { v: "partial", n: "Only via AI Guard, in limited access, and only with manual SDK integration - automatic instrumentation is not supported. It returns a redacted message and your own code must substitute it before calling the model." },
      india: { v: "partial", n: "Aadhaar has a named scanner rule. PAN does not exist in the catalogue." },
      budget: { v: "no", n: "Monitors and alerts." },
      policy: { v: "no" },
      sso: { v: "yes", n: "SAML, SCIM, audit trail." },
      receipt: { v: "no" },
      split: { v: "partial", n: "Net savings from the provider's prompt cache, aggregate not per request." },
      latency: { v: "no", n: "Not applicable - off the request path." },
      selfhost: { v: "no" },
      pricing: { v: "yes", n: "Metered per LLM span; free tier then $160/mo annual." },
    },
  },
  {
    name: "Arize AX / Phoenix",
    kind: "Observability — not in the request path",
    cells: {
      endpoint: { v: "no", n: "Phoenix ships a chat-completions proxy its own docs label 'not an AI gateway … non-production environments only'. AX has none." },
      failover: { v: "no" },
      quality: { v: "no" }, bar: { v: "no" }, why: { v: "no" },
      exact: { v: "no" }, semantic: { v: "no" }, compress: { v: "no" }, compact: { v: "no" }, facts: { v: "no" },
      pii: { v: "no", n: "Span masking runs in your application. The prompt reaches the provider unmodified; their PII evaluator scores traces, it does not redact." },
      india: { v: "no", n: "US-centric entity list." },
      budget: { v: "no", n: "Their only quota is on their own telemetry ingestion. Their cookbook says plainly: 'Arize AX doesn't block requests.'" },
      policy: { v: "no" },
      sso: { v: "partial", n: "SAML on Enterprise with audit logs. SCIM not mentioned anywhere." },
      receipt: { v: "no" }, split: { v: "no" },
      latency: { v: "no", n: "Not applicable - off the request path." },
      selfhost: { v: "partial", n: "Phoenix is Elastic License 2.0 - source-available, not OSI open source, despite marketing calling it open source. AX self-hosting is Enterprise only." },
      pricing: { v: "yes", n: "Metered on spans and storage; free then $50/mo." },
    },
  },
  {
    name: "Braintrust",
    kind: "Evals + optional gateway",
    status: "The only observability vendor with a real gateway — public preview, explicitly no SLA",
    cells: {
      endpoint: { v: "yes", n: "A genuine in-path proxy, regional endpoints, many providers. Optional, and preview." },
      failover: { v: "yes", n: "Opt-in per request via a header, across credentials. Caching is disabled on failover requests." },
      quality: { v: "no" }, bar: { v: "no" }, why: { v: "no" },
      exact: { v: "yes", n: "Encrypted with a key derived from your API key; by default scoped per user, and only cached when temperature is 0 or a seed is set." },
      semantic: { v: "no", n: "Verified absent across their gateway docs and changelog." },
      compress: { v: "no" }, compact: { v: "no" }, facts: { v: "no" },
      pii: { v: "no", n: "Ingestion redaction protects what Braintrust stores, not what reaches the provider. Private preview." },
      india: { v: "no", n: "Generic national-ID and tax-ID categories; neither Aadhaar nor PAN is named." },
      budget: { v: "no", n: "Stated outright in their docs: 'Braintrust doesn't offer hard spending limits that prevent usage' and 'Spend alerts are informational-only'." },
      policy: { v: "yes", n: "Selected-models restriction per org or project. Built-in models need disabling separately." },
      sso: { v: "yes", n: "SAML and OIDC Enterprise; SCIM Enterprise and in private preview; audit logging Enterprise." },
      receipt: { v: "no" }, split: { v: "no" },
      latency: { v: "no" },
      selfhost: { v: "partial", n: "The proxy repo is MIT; the platform is not open source and self-hosting is Enterprise." },
      pricing: { v: "yes", n: "Free, Pro $249/mo, metered on data and scores. The hosted gateway is free with your own keys." },
    },
  },

  // ---- Caching components ------------------------------------------------
  {
    name: "Redis LangCache",
    kind: "Semantic cache component — not a gateway",
    status: "Preview on every delivery path; no published rates",
    cells: {
      endpoint: { v: "no", n: "Your application calls it before and after its own provider call." },
      failover: { v: "no" }, quality: { v: "no" }, bar: { v: "no" }, why: { v: "no" },
      exact: { v: "yes", n: "Exact matching is a selectable strategy alongside semantic." },
      semantic: { v: "yes", n: "Fully managed embeddings with a fine-tuned model, threshold 0.5-1.0, default 0.85. The strongest standalone semantic cache here." },
      compress: { v: "no" }, compact: { v: "no" }, facts: { v: "no" },
      pii: { v: "no" }, india: { v: "no" }, budget: { v: "no" }, policy: { v: "no" },
      sso: { v: "partial", n: "At the Redis Cloud account level: SSO and audit logs yes, SCIM explicitly not supported." },
      receipt: { v: "partial", n: "Hit-rate metrics only. Their savings figure is an estimator - LangCache never sees token counts or prices." },
      split: { v: "no" },
      latency: { v: "no" },
      selfhost: { v: "partial", n: "Self-managed is a private preview needing a licence key. Note RedisVL's SemanticCache is separately MIT." },
      pricing: { v: "unknown", n: "'Consumption-based', with no rates published anywhere." },
    },
  },
  {
    name: "GPTCache",
    kind: "Caching library — not a gateway",
    status: "MIT, but no release since Aug 2024 and a README-declared freeze on new APIs and models",
    cells: {
      endpoint: { v: "no", n: "An in-process library. Its optional server has one OpenAI-only proxy route, off by default." },
      failover: { v: "no" }, quality: { v: "no" }, bar: { v: "no" }, why: { v: "no" },
      exact: { v: "yes" },
      semantic: { v: "yes", n: "Wide choice of embedding models, vector stores and evaluators, threshold configurable." },
      compress: { v: "no", n: "A real subtlety: its context processors shorten only the text used for the cache lookup. On a miss the original, untouched request goes to the provider." },
      compact: { v: "no" }, facts: { v: "no" },
      pii: { v: "no" }, india: { v: "no" }, budget: { v: "no" }, policy: { v: "no" },
      sso: { v: "no", n: "The optional server has no authentication at all and no tenancy." },
      receipt: { v: "no" }, split: { v: "no" }, latency: { v: "no" },
      selfhost: { v: "yes", n: "MIT." },
      pricing: { v: "yes", n: "Free." },
    },
  },

  {
    name: "Unify",
    kind: "Router — discontinued",
    status: "The router is switched off: API returns 404, docs purged, repositories archived. The company now does continual-learning research",
    cells: {
      endpoint: { v: "no", n: "Endpoint returns 404." },
      failover: { v: "partial", n: "Historical: fallback chains you declared yourself." },
      quality: { v: "partial", n: "Historical, and instructive: it once had a neural scoring function trained on LLM-judged data, with quality thresholds. All of it was deleted in Feb 2025, before the product shut down." },
      bar: { v: "partial", n: "Historical." },
      why: { v: "no" },
      exact: { v: "partial", n: "Historical, and client-side only; server-side caching was announced and never shipped." },
      semantic: { v: "no" }, compress: { v: "no" }, compact: { v: "no" }, facts: { v: "no" },
      pii: { v: "no", n: "The word 'redact' never appears in the entire documentation history." },
      india: { v: "no" },
      budget: { v: "no", n: "Prepaid balance only." },
      policy: { v: "no", n: "Per-request constraints, not enforced org policy." },
      sso: { v: "unknown" },
      receipt: { v: "no" }, split: { v: "no" }, latency: { v: "no" },
      selfhost: { v: "partial", n: "Self-hostable but not open source: private images, Enterprise only." },
      pricing: { v: "unknown", n: "Pricing page returns 404." },
    },
  },
];

/**
 * The claims that survived checking every other product in the table.
 *
 * Each names how far the nearest competitor got, because "only we do this" is worth
 * nothing to a buyer who already suspects it is marketing — and because naming the
 * runner-up is what proves the list came from reading their docs rather than ours.
 */
const ONLY_AEGIS: { title: string; body: string; closest: string }[] = [
  {
    title: "A per-request receipt against the model you asked for",
    body:
      "Every response carries what it cost and what the model you requested would have cost for the same answer. That difference is the number the savings share is invoiced on, so the bill can be audited one request at a time.",
    closest:
      "TrueFoundry measures a per-request saving, but against its own configured complex-tier model rather than the one the caller asked for, and only as a telemetry attribute rather than something returned to the caller. Vercel returns a market rate for the same inference, not a different model. Everyone else reports only what you spent.",
  },
  {
    title: "Savings split across routing, caching and compression",
    body:
      "Three headers on every request, summing exactly to the total. A finance team can see which of the three lowered a given bill instead of taking one blended figure on trust.",
    closest:
      "TrueFoundry separates caching from routing but not compression; OmniRoute separates caching from compression but not routing, and in mismatched units. OpenRouter and Requesty isolate caching alone. Nobody splits all three.",
  },
  {
    title: "A quality bar you set, not a cheaper model chosen for you",
    body:
      "Aegis predicts how well each reachable model would answer this request, and takes the cheapest one clearing the margin your mode allows - with a separate ability floor so a misjudged estimate cannot drop a hard request onto a weak model.",
    closest:
      "Not Diamond has the strongest quality prediction of anyone here, but it is an advisor that returns a model name rather than a gateway. Cloudflare's Auto Router weighs expected quality against cost but publishes no metric and offers no bar to set. Everything else is load balancing, static fallback order, or request-difficulty tiering.",
  },
  {
    title: "An explanation in words, on live traffic",
    body:
      "Every response says which router served it, the task and difficulty it judged, the bar, the candidates considered and why the chosen model cleared it.",
    closest:
      "Cloudflare returns an eight-value enum. OpenRouter's summary field reads, literally, “available=1, selected=OpenAI”. TrueFoundry names the tier and the fallback chain. OmniRoute has a full rationale, but only on a preview endpoint that does not execute the request.",
  },
  {
    title: "Indian identifiers redacted out of the box",
    body:
      "Aadhaar, PAN, Voter ID, IFSC, driving licence and passport as typed tokens, before the prompt leaves for the provider and again after compression.",
    closest:
      "LiteLLM reaches Aadhaar and PAN, but only by deploying Presidio yourself and enabling each entity. Kong names Aadhaar and not PAN. Datadog has an Aadhaar scanner, for telemetry. No other product covers PAN at all.",
  },
  {
    title: "Compression that is measured for what it kept, not just what it removed",
    body:
      "93.8% of planted facts retained on a published eval set, against 34.7% for the compressor it replaced, and it only compacts when the conversation will not otherwise fit.",
    closest:
      "Kong and OmniRoute compress and publish no retention figure. LiteLLM's own benchmark reports accuracy degrading. Nobody else compresses at all.",
  },
];

const MARK_GLYPH: Record<Mark, string> = {
  yes: "●",
  partial: "◐",
  no: "○",
  unknown: "?",
};

const MARK_LABEL: Record<Mark, string> = {
  yes: "Yes",
  partial: "Partial",
  no: "No",
  unknown: "Not documented",
};

/** Ink for a yes, amber for a partial, line for a no — the legend the old table used. */
function markClass(v: Mark): string {
  if (v === "yes") return "text-[var(--color-ink)]";
  if (v === "partial") return "text-[var(--color-amber)]";
  if (v === "unknown") return "text-[var(--color-muted-light)]";
  return "text-[var(--color-line-dark)]";
}

/**
 * One themed table. Four of these beat one seventeen-column monster: every row still fits
 * a laptop, and each table answers one question a buyer actually asks.
 */
function Matrix({ group }: { group: (typeof GROUPS)[number] }) {
  return (
    <section className="space-y-3">
      <div>
        <h3 className="font-serif text-lg font-bold text-[var(--color-ink)]">{group.title}</h3>
        <p className="mt-1 max-w-3xl text-xs font-medium leading-relaxed text-[var(--color-muted)]">
          {group.blurb}
        </p>
      </div>

      {/* Horizontal scroll rather than wrapping: a comparison matrix that reflows into
          stacked cards stops being a comparison. */}
      <div className="overflow-x-auto rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface)] shadow-[3px_3px_0_var(--shadow-color)]">
        <table className="w-full border-collapse text-left text-xs">
          <thead>
            <tr className="border-b border-[var(--color-ink)] bg-[var(--color-surface2)]">
              <th scope="col" className="sticky left-0 z-10 bg-[var(--color-surface2)] px-3 py-3 font-bold text-[var(--color-ink)]">
                Product
              </th>
              {group.cols.map((c) => (
                <th
                  key={c.k}
                  scope="col"
                  className="min-w-[104px] px-2 py-3 text-center text-[11px] font-bold text-[var(--color-muted)]"
                >
                  {c.label}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {PRODUCTS.map((p) => (
              <tr
                key={p.name}
                className={`border-b border-[var(--color-line)] last:border-0 ${
                  p.isAegis ? "bg-[var(--color-surface2)]" : ""
                }`}
              >
                <th
                  scope="row"
                  className={`sticky left-0 z-10 px-3 py-3 align-top ${
                    p.isAegis ? "bg-[var(--color-surface2)]" : "bg-[var(--color-surface)]"
                  }`}
                >
                  <span className={`block font-bold ${p.isAegis ? "text-sm" : ""} text-[var(--color-ink)]`}>
                    {p.name}
                  </span>
                  <span className="mt-0.5 block text-[10px] font-normal text-[var(--color-muted-light)]">
                    {p.kind}
                  </span>
                  {p.status && (
                    <span className="mt-1 block max-w-[220px] text-[10px] font-medium leading-snug text-[var(--color-amber)]">
                      {p.status}
                    </span>
                  )}
                </th>
                {group.cols.map((c) => {
                  const cell = p.cells[c.k] ?? { v: "unknown" as Mark };
                  return (
                    <td key={c.k} className="px-2 py-3 text-center align-top">
                      {/* The glyph carries the verdict; the note carries the distinction,
                          and a comparison table without the distinction is marketing. */}
                      <abbr
                        title={`${MARK_LABEL[cell.v]}${cell.n ? ` — ${cell.n}` : ""}`}
                        className={`cursor-help text-sm font-bold no-underline ${markClass(cell.v)}`}
                      >
                        {MARK_GLYPH[cell.v]}
                      </abbr>
                      {cell.n && (
                        <span className="mx-auto mt-1 block max-w-[150px] text-[10px] font-medium leading-snug text-[var(--color-muted-light)]">
                          {cell.n.length > 96 ? `${cell.n.slice(0, 95)}…` : cell.n}
                        </span>
                      )}
                    </td>
                  );
                })}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </section>
  );
}

/**
 * The one-screen version. The four themed matrices and the twenty-product grid still live
 * below, in a disclosure — but the demo, and most buyers, want a single table where Aegis
 * is one column and the names they have already shortlisted are the others. Capabilities
 * run down the side so the Aegis column reads as a clean stripe of filled dots against the
 * competitors' patchwork, and the two rows that decide it sit highlighted at the bottom.
 *
 * Columns are a curated six, not all twenty: the self-hosted gateway a buyer asks Aegis
 * about by name (OmniRoute), the two best-known proxies (Portkey, LiteLLM), the largest
 * marketplace (OpenRouter) and the hyperscaler option (Cloudflare). Every mark is the same
 * cell, read from the same docs, as the full grid — nothing is softened for the summary.
 */
const HEADLINE_COLS = [
  "Aegis",
  "OmniRoute",
  "Portkey",
  "LiteLLM",
  "OpenRouter",
  "Cloudflare AI Gateway",
] as const;

const HEADLINE_ROWS: { k: string; label: string; highlight?: boolean }[] = [
  { k: "quality", label: "Picks the model by predicted quality — per request" },
  { k: "bar", label: "A quality bar you set, not a cheaper model chosen for you" },
  { k: "why", label: "Plain-English routing reason on every live response" },
  { k: "semantic", label: "Semantic cache, threshold adapting to the task" },
  { k: "compress", label: "Context compression — fewer prompt tokens actually sent" },
  { k: "compact", label: "Compaction to fit the context window" },
  { k: "pii", label: "PII redacted before the provider sees it" },
  { k: "india", label: "Indian IDs — Aadhaar & PAN — out of the box" },
  { k: "budget", label: "Budget enforced before the call, not after" },
  { k: "sso", label: "SSO · SCIM · audit log" },
  { k: "selfhost", label: "Self-hostable" },
  { k: "receipt", label: "Per-request saving vs the exact model you asked for", highlight: true },
  { k: "split", label: "…split across routing · cache · compression", highlight: true },
];

const BY_NAME: Record<string, Product> = Object.fromEntries(PRODUCTS.map((p) => [p.name, p]));

/** Short column headers — the full names are long and the table has to fit a laptop. */
const COL_LABEL: Record<string, string> = {
  "Cloudflare AI Gateway": "Cloudflare",
};

function HeadlineTable() {
  return (
    <div className="overflow-x-auto rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface)] shadow-[3px_3px_0_var(--shadow-color)]">
      <table className="w-full border-collapse text-left text-xs">
        <thead>
          <tr className="border-b border-[var(--color-ink)] bg-[var(--color-surface2)]">
            <th scope="col" className="sticky left-0 z-10 bg-[var(--color-surface2)] px-3 py-3 font-bold text-[var(--color-ink)]">
              Capability
            </th>
            {HEADLINE_COLS.map((name) => {
              const aegis = name === "Aegis";
              return (
                <th
                  key={name}
                  scope="col"
                  className={`min-w-[84px] px-2 py-3 text-center align-bottom text-[11px] font-bold ${
                    aegis
                      ? "bg-[var(--color-positive-bg)] text-[var(--color-ink)]"
                      : "text-[var(--color-muted)]"
                  }`}
                >
                  {COL_LABEL[name] ?? name}
                </th>
              );
            })}
          </tr>
        </thead>
        <tbody>
          {HEADLINE_ROWS.map((row) => (
            <tr
              key={row.k}
              className={`border-b border-[var(--color-line)] last:border-0 ${
                row.highlight ? "bg-[var(--color-positive-bg)]" : ""
              }`}
            >
              <th
                scope="row"
                className={`sticky left-0 z-10 max-w-[260px] px-3 py-2.5 align-middle text-[11px] font-semibold leading-snug text-[var(--color-ink)] ${
                  row.highlight ? "bg-[var(--color-positive-bg)]" : "bg-[var(--color-surface)]"
                }`}
              >
                {row.label}
              </th>
              {HEADLINE_COLS.map((name) => {
                const cell = BY_NAME[name]?.cells[row.k] ?? { v: "unknown" as Mark };
                const aegis = name === "Aegis";
                return (
                  <td
                    key={name}
                    className={`px-2 py-2.5 text-center align-middle ${
                      aegis && !row.highlight ? "bg-[var(--color-surface2)]" : ""
                    }`}
                  >
                    <abbr
                      title={`${name} — ${MARK_LABEL[cell.v]}${cell.n ? `: ${cell.n}` : ""}`}
                      className={`cursor-help text-base font-bold no-underline ${markClass(cell.v)}`}
                    >
                      {MARK_GLYPH[cell.v]}
                    </abbr>
                  </td>
                );
              })}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}

export function CompetitorComparison() {
  return (
    <div className="space-y-6">
      <HeadlineTable />

      <div className="flex flex-wrap items-center gap-x-5 gap-y-2 text-xs text-[var(--color-muted-light)]">
        <span><strong className="text-[var(--color-ink)]">●</strong> Yes</span>
        <span><strong className="text-[var(--color-amber)]">◐</strong> Partial</span>
        <span><strong className="text-[var(--color-line-dark)]">○</strong> No</span>
        <span><strong className="text-[var(--color-muted-light)]">?</strong> Not documented</span>
        <span className="font-medium">Hover any mark for the detail.</span>
      </div>

      {/* The sentence a buyer should leave with. The two highlighted rows above are the
          whole argument: everyone tells you what you spent; only Aegis tells you what you
          would have spent on the model you actually asked for, and splits the difference
          three ways. The band names how far the nearest competitor got, so it survives
          someone checking it. */}
      <div className="rounded-2xl border-[1.5px] border-[var(--color-positive)] bg-[var(--color-positive-bg)] p-5">
        <h3 className="font-serif text-lg font-bold text-[var(--color-ink)]">
          Why Aegis, in one line
        </h3>
        <p className="mt-1 text-xs font-medium leading-relaxed text-[var(--color-muted)]">
          Every other product here is observability, a proxy, or a marketplace bolted onto one
          of those. Aegis is the only one that <strong className="text-[var(--color-ink)]">chooses
          the model by predicted quality against a bar you set</strong>, then{" "}
          <strong className="text-[var(--color-ink)]">proves the saving per request against the
          exact model you asked for</strong> — split across routing, cache and compression.
        </p>
        <dl className="mt-4 space-y-3">
          {ONLY_AEGIS.slice(0, 3).map((item) => (
            <div key={item.title}>
              <dt className="text-xs font-bold text-[var(--color-ink)]">{item.title}</dt>
              <dd className="mt-0.5 text-xs font-medium leading-relaxed text-[var(--color-muted)]">
                {item.body}{" "}
                <span className="text-[var(--color-ink)]"><strong>Closest:</strong> {item.closest}</span>
              </dd>
            </div>
          ))}
        </dl>
      </div>

      {/* Nothing researched is thrown away: the full twenty-product grid, every capability,
          the rest of the only-Aegis claims and the methodology live here, collapsed by
          default so the page reads as one table. */}
      <details className="group rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface2)]">
        <summary className="cursor-pointer list-none px-5 py-4 text-sm font-bold text-[var(--color-ink)] [&::-webkit-details-marker]:hidden">
          <span className="group-open:hidden">▸ </span>
          <span className="hidden group-open:inline">▾ </span>
          See all {PRODUCTS.length} products, every capability, and how this was checked
        </summary>

        <div className="space-y-10 px-5 pb-6">
          {GROUPS.map((g) => (
            <Matrix key={g.id} group={g} />
          ))}

          <div className="rounded-2xl border-[1.5px] border-[var(--color-positive)] bg-[var(--color-positive-bg)] p-5">
            <h3 className="font-serif text-lg font-bold text-[var(--color-ink)]">
              What no other product in this table does
            </h3>
            <p className="mt-1 text-xs font-medium text-[var(--color-muted)]">
              Checked against all {PRODUCTS.length - 1} of them, in their own documentation.
            </p>
            <dl className="mt-4 space-y-3">
              {ONLY_AEGIS.map((item) => (
                <div key={item.title}>
                  <dt className="text-xs font-bold text-[var(--color-ink)]">{item.title}</dt>
                  <dd className="mt-0.5 text-xs font-medium leading-relaxed text-[var(--color-muted)]">
                    {item.body}{" "}
                    <span className="text-[var(--color-ink)]"><strong>Closest:</strong> {item.closest}</span>
                  </dd>
                </div>
              ))}
            </dl>
          </div>

          <div className="rounded-2xl border border-[var(--color-ink)] bg-[var(--color-surface)] p-5 text-xs leading-relaxed text-[var(--color-muted)]">
            <p className="font-bold text-[var(--color-ink)]">How this was checked</p>
            <p className="mt-2">
              Every mark was read from the vendor&apos;s own documentation on {COMPARISON_VERIFIED},
              never from a marketing page or a third-party comparison, and the columns that decide
              the argument were verified twice. Where a vendor&apos;s marketing and its docs
              disagree, the docs win and the note says so — several products advertise
              &ldquo;intelligent routing&rdquo; that their documentation describes as load
              balancing. Products are marked <strong className="text-[var(--color-ink)]">?</strong>{" "}
              rather than <strong className="text-[var(--color-ink)]">○</strong> where we could
              find no documentation either way.
            </p>
            <p className="mt-2">
              Capability definitions are strict on purpose. <em>Quality-aware selection</em> means
              predicting how well each model would answer <em>this</em> request and taking the
              cheapest one that clears a bar — not routing to the cheapest model, nor balancing
              load, nor sorting a static benchmark table. <em>Context compression</em> means fewer
              prompt tokens reaching the provider, which is not the same as truncating an
              overflowing conversation. <em>Budget enforced before the call</em> means the cap
              cannot be overshot; several products block only after the crossing request has been
              dispatched and billed, and say so in their own docs.
            </p>
            <p className="mt-2">
              This is a snapshot of a market that moves monthly. Two products here were acquired
              this year, one pivoted away from routing entirely and one has been switched off. If
              you are evaluating any of them, check the date above and re-read their docs.
            </p>
          </div>
        </div>
      </details>
    </div>
  );
}
