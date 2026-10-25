# Live QA — defect register

Severity: **P0** security breach, cross-tenant leak, secret exposure, major billing error,
budget bypass, data loss · **P1** wrong routing/caching/compression result, cost mismatch,
broken core flow · **P2** incorrect analytics, poor UX, missing explainability, non-blocking
edge case · **P3** cosmetic or documentation.

Evidence refers to request ids in `02-request-log.jsonl` (every id is also in the
deployment's own request log and audit trail).

| id | sev | title | status |
|---|---|---|---|
| LQ-001 | P0 | Direct OpenAI and Anthropic calls send the canonical `provider/model` id upstream; both providers reject it, so neither provider works with direct keys | **fixed on branch** `3d24923`; deploy pending |
| LQ-002 | P1 | A `passthrough` request for `openai/gpt-4.1-mini` was served by `google/gemini-pro-latest` through fallback, without `x-aegis-degraded` | **fixed on branch** `3d24923`; deploy pending |
| LQ-003 | P1 | Circuit breaker counts client-class errors (400/404) and is keyed per provider across all tenants: six failing requests opened all three providers for ~30 s for everyone | **fixed on branch** `3d24923` (4xx no longer counts); per-credential health is wave 3b |
| LQ-004 | P1 | Catalogue offers retired Google models (`gemini-2.5-flash`, `-flash-lite`, `-pro`); prices and ids of several entries unverified against official pages | **fixed on branch** `3d24923` (2.5 models retired, migration 0026); full catalogue audit in progress |
| LQ-005 | **P1 (billing)** | Gemini thinking tokens are not billed (request 29: `finish_reason: length` at `max_tokens: 64`, `completion_tokens: 0`, cost for 0 output tokens). Also: an empty fallback answer (0 completion tokens, no content) was returned as HTTP 200 and billed; thinking models return empty text at small `max_tokens` with `completion_tokens: 0` while the provider bills thinking tokens | **fixed on branch** `3d24923` (thoughtsTokenCount billed as output); deploy pending |
| LQ-006 | P2 | Upstream 400/404 are relayed as 400/404 `provider_error` to the client although the catalogue offered the model | H |
| LQ-007 | P2 | The gateway is not reachable on `:8080` from outside the office network; the working public base URL is `https://aegis.aitglobalindia.com/api/v1` (nginx). Customer-facing docs and SDK snippets must say so, or the port must be opened | founder decision (FA-014) |
| LQ-008 | P3 | Two `Strict-Transport-Security` headers on dashboard responses (nginx `max-age=31536000` and the app's `max-age=63072000; includeSubDomains`); browsers honour the first | founder: remove the nginx header or make them identical |
| LQ-009 | P3 | Auto-generated catalogue display names such as `OPENAI (gpt-5.1)`, `ANTHROPIC (claude-haiku-5-5)` | Q |
| LQ-010 | P3 | `GET /api/v1/models` answers without authentication (generic catalogue with prices). Prices are public information; noted for the security review | open |
| LQ-011 | P3 | A model that does not exist (`nosuch/model-x`) is reported as "not permitted by this API key's allowed scope" (403) instead of "unknown model"; the scope check runs before existence. Harmless, but misleading when debugging | open |
| LQ-013 | **P0 (demo)** | A proxy cache in front of the dashboard serves year-old HTML of `/`, `/keys` and `/providers` from the previous build to every browser (keyed on Chrome's `Accept-Encoding`); Keys and Providers render blank, the home page is stale | founder: purge + disable the nginx proxy cache (FA-017) |
| LQ-014 | P2 | As a member, `/security` calls `GET /api/audit-log` and `/team` calls `GET /api/org/settings/email`; both answer 403 and the browser console shows errors. Member views should not call admin-only APIs (or should render the permission state quietly) | P track (page states) |
| LQ-015 | P3 | No dashboard page has an `<h1>`; screen readers get no page title heading | P track |
| LQ-016 | PASS | Cost header equals usage × catalogue price to the micro-dollar for gemini-flash-latest, gemini-pro-latest, gemini-3.8-flash (requests 26–28); exact-repeat cache hit served at $0 (requests 30–31) | — |
| LQ-017 | **P1** | As the owner, `GET /api/org/settings/email` answers **500** on `/settings` and `/team`: `repo::get_org_email_settings` decodes `settings->'email'` as a non-optional JSON value, and an org that never saved email settings has SQL NULL there | **fixed on branch** `9a1eee3` |
| LQ-018 | P2 | The `x-aegis-request-id` a client receives is not the id its record is stored under (request 26: header `b937414f…`, stored `0adb2c77…`); the correlation middleware overwrote the handler's id. Nothing can be looked up by the id a customer quotes | **fixed on branch** `153307a` |
| LQ-019 | P1 | The exact cache answers a request for one model with another model's answer: stored rows show `anthropic/claude-sonnet-4-5` requests served from cache by `google/gemini-pro-latest` (records `c58a8e5f`, `1997db60`). Keys use the requested model, not the served one (audit A-009) | cache v2 admission (wave 3b); until then do not demo "named model + cache" |
| LQ-020 | P2 | Failed requests (400/403/404/503) never appear in the request log or analytics: 14 rows stored for this org, all 200s, while 13 of the test requests failed. Errors, denials and outages are invisible to the manager | open — wave 4 (D1 logging) |
| LQ-021 | PASS | Stored request costs equal the per-request `x-aegis-cost` headers to the micro-cent for every batch-1 request (196, 3014, 202, 6, 2, 0 µ¢); month-to-date spend in `/api/org` ($0.00357) equals the sum of the test log | — |
| LQ-022 | P3 | No per-request way to bypass the cache (`Cache-Control: no-cache` or an `x-aegis-*` header): an integration cannot ask for a fresh answer, and a test cannot avoid hits | open — cache v2 (wave 3b) |
| LQ-023 | **P1 (privacy)** | Turning PII redaction on does not stop an unredacted answer cached earlier from being served: request 71 (redaction on) returned the raw email from the exact cache seeded by request 70 (no policy). The lookup runs on the unredacted request (audit A-031) | **fixed on branch** `dee154d` (redaction before every cache tier) |
| LQ-024 | **P1 (policy)** | A PII rule scoped to another user (`when.user = nobody-qa@…`) redacted this user's request (request 68): the rule's `when` clause is ignored for redaction (audit A-031) | **fixed on branch** `dee154d` (only matching rules) |
| LQ-025 | P2 | Redaction gaps (requests 41–47): internal URLs and free-form passwords are not detected; spaced digits, base64, full-width digits and "dot/at" spellings pass; a value split across turns is reassembled by the model | documented limit; detector hardening is a follow-up |
| LQ-026 | **P1 (quality + billing)** | Gemini thinking models (`gemini-flash-latest`, 3.x) spend most of `max_tokens` thinking: at `max_tokens` 400 the visible answers stopped after 10–16 tokens with `finish_reason: length` (requests 72–74), and only the visible tokens were billed (LQ-005). Anything the router sends to Gemini with a modest `max_tokens` comes back truncated | **fixed on branch** `4c26b0a` (4,096-token thinking allowance, Gemini and OpenAI reasoning models) |
| LQ-027 | P3 | A request refused because its *projected* cost exceeds the remaining budget says "Budget exceeded: $0.0000 spent against a $0.001 limit" (request 84) without naming the projection | open |
| LQ-028 | PASS | PII patterns redacted before the provider (requests 34–40, 69): Indian mobile, Aadhaar-like, PAN-like, card, SSN-like, AWS key, JWT, email | — |
| LQ-029 | PASS | Policy deny answers 403 `model_not_allowed` with no upstream call (request 49); a policy pin serves the pinned model, `routing=policy` (request 50) | — |
| LQ-030 | PASS | Budgets are checked before the provider: a request whose projection exceeds a $0.001 cap is refused with 402 and no spend (request 84); five concurrent requests against the cap: four served, one refused because in-flight reservations would cross it, total spend stayed below the cap (requests 63–67) | — |
| LQ-031 | **P0 (billing)** | Gemini prices in the live catalogue are migration 0023's pattern rewrite, not Google's: gemini-3.8-flash and gemini-flash-latest billed at $0.10/$0.40 against Google's $0.75/$3.75 (about 8x low); gemini-pro-latest at $1.25/$10 against 3.1 Pro Preview's $2/$12; 2.5 Flash at $0.10/$0.40 against $0.30/$2.50. Every Gemini cost and saving shown so far is wrong (source: ai.google.dev/gemini-api/docs/pricing, 2026-10-22) | **fixed on branch** `4c26b0a` (migration 0027, versioned); full catalogue audit (OpenAI, Anthropic) still running |
| LQ-012 | info | `x-api-key: <aegis key>` is accepted as authentication on the OpenAI-shaped endpoint (Anthropic SDK compatibility); worth stating in the API docs | open |

Phase 1 authentication and validation checks (no spend, requests 17–25): missing key → 401
`unauthorized`; malformed key → 401; well-formed unknown key → 401 "invalid or revoked";
invalid JSON → 400 `invalid_request` with the parser position only; empty `messages` → 400;
unknown model and a model of an unconfigured provider → 403 `model_not_allowed` with no
upstream call. No response leaked internals. **All pass.**

## Details

### LQ-001 — provider-prefixed model ids reach OpenAI and Anthropic (P0)

- Evidence: requests 1, 2 and 8 (`openai/gpt-4o-mini`, `gpt-4o-mini`, `openai/gpt-5.1`) →
  400 "provider error: invalid model ID" from OpenAI; requests 4 and 9 (`openai/gpt-5`,
  `openai/gpt-6-astra`) → OpenAI failed, Anthropic fallback → 404 "model:
  anthropic/claude-fable-5-1", which is Anthropic echoing the id it received.
- Root cause: `providers/mod.rs` `Provider::chat`/`chat_stream` pass the canonical id to
  `build_body`; `providers/openai.rs` and `providers/anthropic.rs` send it verbatim.
  `providers/google.rs` strips the prefix itself, which is why Google answers.
- Impact: with direct provider keys, two of the three configured providers never answer; every
  such request also feeds the breaker (LQ-003) and triggers cross-provider fallback (LQ-002).
- Predates the overhaul (same code on the pre-overhaul `main`); the previous deployments must
  have used OpenRouter, whose ids are `vendor/model`.

### LQ-002 — passthrough served by another provider (P1)

- Evidence: request 3: `x-aegis-model: google/gemini-pro-latest`, `x-aegis-routing: fallback`,
  cost $0.000010 against a baseline of $0.000003, `completion_tokens: 0`.
- `alternates_for()` picks same-or-higher-tier models from other providers regardless of the
  passthrough hint or a policy pin.

### LQ-003 — breaker fed by client errors, shared across tenants (P1)

- Evidence: requests 11–15 (`claude-sonnet-4-6`, `anthropic/claude-opus-4-5`,
  `google/gemini-3.8-flash`, `google/gemini-flash-latest`, Anthropic-native
  `claude-sonnet-4-6`) → 503 `all_providers_failed` in 37–115 ms; request 16 to
  `google/gemini-flash-latest` 90 s later → 200.
- `engine/fallback.rs`: 5 consecutive failures → Open for 30 s; `record_failure` is called for
  every provider error regardless of status.

### LQ-004 — stale catalogue (P1)

- Evidence: requests 5–7 and 10: Google 404 "This model … is no longer available to new users.
  Please update your code to use models/gemini-3.8-flash / gemini-3.5-flash-lite /
  gemini-3.1-pro-preview".
- The pricing track audits every entry against the official pricing pages and produces the
  corrective migration.
