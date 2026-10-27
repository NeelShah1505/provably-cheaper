# Live QA — defect register

Severity: **P0** security breach, cross-tenant leak, secret exposure, major billing error,
budget bypass, data loss · **P1** wrong routing/caching/compression result, cost mismatch,
broken core flow · **P2** incorrect analytics, poor UX, missing explainability, non-blocking
edge case · **P3** cosmetic or documentation.

Evidence refers to request ids in `02-request-log.jsonl` (every id is also in the
deployment's own request log and audit trail).

| id | sev | title | status |
|---|---|---|---|
| LQ-001 | P0 | Direct OpenAI and Anthropic calls send the canonical `provider/model` id upstream; both providers reject it, so neither provider works with direct keys | **fixed live** (deploy `cc6ac39`, 13:26 IST): OpenAI and Anthropic answer; smoke 13/17 on `46acb7f` (requests 236–252), the 4 failures are provider-retired models (LQ-036) |
| LQ-002 | P1 | A `passthrough` request for `openai/gpt-4.1-mini` was served by `google/gemini-pro-latest` through fallback, without `x-aegis-degraded` | **fixed live**: passthrough to a failing model returns its error and is never served by another model (requests 240–250) |
| LQ-003 | P1 | Circuit breaker counts client-class errors (400/404) and is keyed per provider across all tenants: six failing requests opened all three providers for ~30 s for everyone | **fixed live** (4xx no longer counts; four upstream 404s in a row left every provider healthy, requests 240–252); per-credential health is track R |
| LQ-004 | P1 | Catalogue offers retired Google models (`gemini-2.5-flash`, `-flash-lite`, `-pro`); prices and ids of several entries unverified against official pages | **fixed live** (release 2a): the catalogue and `/v1/models` offer only models a request can be served by — 31 for the QA key, 194 public, none retired or non-chat (request 278) |
| LQ-005 | **P1 (billing)** | Gemini thinking tokens are not billed (request 29: `finish_reason: length` at `max_tokens: 64`, `completion_tokens: 0`, cost for 0 output tokens). Also: an empty fallback answer (0 completion tokens, no content) was returned as HTTP 200 and billed; thinking models return empty text at small `max_tokens` with `completion_tokens: 0` while the provider bills thinking tokens | **fixed live**: Gemini thinking tokens billed (request 273: 276 output tokens billed at `max_tokens` 200, header = usage × price) |
| LQ-006 | P2 | Upstream 400/404 are relayed as 400/404 `provider_error` to the client although the catalogue offered the model | H |
| LQ-007 | P2 | The gateway is not reachable on `:8080` from outside the office network; the working public base URL is `https://aegis.aitglobalindia.com/api/v1` (nginx). Customer-facing docs and SDK snippets must say so, or the port must be opened | founder decision (FA-014) |
| LQ-008 | P3 | Two `Strict-Transport-Security` headers on dashboard responses (nginx `max-age=31536000` and the app's `max-age=63072000; includeSubDomains`); browsers honour the first | founder: remove the nginx header or make them identical |
| LQ-009 | P3 | Auto-generated catalogue display names such as `OPENAI (gpt-5.1)`, `ANTHROPIC (claude-haiku-5-5)` | Q |
| LQ-010 | P3 | `GET /api/v1/models` answers without authentication (generic catalogue with prices). Prices are public information; noted for the security review | open |
| LQ-011 | P3 | A model that does not exist (`nosuch/model-x`) is reported as "not permitted by this API key's allowed scope" (403) instead of "unknown model"; the scope check runs before existence. Harmless, but misleading when debugging | open |
| LQ-013 | **P0 (demo)** | A proxy cache in front of the dashboard serves year-old HTML of `/`, `/keys` and `/providers` from the previous build to every browser (keyed on Chrome's `Accept-Encoding`); Keys and Providers render blank, the home page is stale | **fixed live** (verified 2026-10-26 23:00): `/`, `/keys` and `/providers` serve the current build with `no-store` and no missing assets under a browser `Accept-Encoding` |
| LQ-014 | P2 | As a member, `/security` calls `GET /api/audit-log` and `/team` calls `GET /api/org/settings/email`; both answer 403 and the browser console shows errors. Member views should not call admin-only APIs (or should render the permission state quietly) | P track (page states) |
| LQ-015 | P3 | No dashboard page has an `<h1>`; screen readers get no page title heading | P track |
| LQ-016 | PASS | Cost header equals usage × catalogue price to the micro-dollar for gemini-flash-latest, gemini-pro-latest, gemini-3.8-flash (requests 26–28); exact-repeat cache hit served at $0 (requests 30–31) | — |
| LQ-017 | **P1** | As the owner, `GET /api/org/settings/email` answers **500** on `/settings` and `/team`: `repo::get_org_email_settings` decodes `settings->'email'` as a non-optional JSON value, and an org that never saved email settings has SQL NULL there | **fixed live**: `GET /api/org/settings/email` → 200 as the owner |
| LQ-018 | P2 | The `x-aegis-request-id` a client receives is not the id its record is stored under (request 26: header `b937414f…`, stored `0adb2c77…`); the correlation middleware overwrote the handler's id. Nothing can be looked up by the id a customer quotes | **fixed live**: all 33 successful request ids since request 236 are found in the stored log under the id the client received |
| LQ-019 | P1 | The exact cache answers a request for one model with another model's answer: stored rows show `anthropic/claude-sonnet-4-5` requests served from cache by `google/gemini-pro-latest` (records `c58a8e5f`, `1997db60`). Keys use the requested model, not the served one (audit A-009) | **fixed live for the exact tier** (fingerprint v2 covers tool blocks and images, A-005); the semantic tier no longer serves tool traffic at all (LQ-047). A plain repeat question can still match another model's entry until cache v2 ships (track R) |
| LQ-020 | P2 | Failed requests (400/403/404/503) never appear in the request log or analytics: 14 rows stored for this org, all 200s, while 13 of the test requests failed. Errors, denials and outages are invisible to the manager | **still open live**: the stored log holds only 200 and 402 rows; the four 404s of requests 240–250 are absent — wave 4 (D1) |
| LQ-021 | PASS | Stored request costs equal the per-request `x-aegis-cost` headers to the micro-cent for every batch-1 request (196, 3014, 202, 6, 2, 0 µ¢); month-to-date spend in `/api/org` ($0.00357) equals the sum of the test log | — |
| LQ-022 | P3 | No per-request way to bypass the cache (`Cache-Control: no-cache` or an `x-aegis-*` header): an integration cannot ask for a fresh answer, and a test cannot avoid hits | **fixed live** (release 2c): `Cache-Control: no-store` and `x-aegis-cache: bypass` both force a fresh answer (`cache=bypass`, requests 449, 450) |
| LQ-023 | **P1 (privacy)** | Turning PII redaction on does not stop an unredacted answer cached earlier from being served: request 71 (redaction on) returned the raw email from the exact cache seeded by request 70 (no policy). The lookup runs on the unredacted request (audit A-031) | **fixed live** (request 262: same request after the policy → miss, provider saw `[[REDACTED:EMAIL]]`) |
| LQ-024 | **P1 (policy)** | A PII rule scoped to another user (`when.user = nobody-qa@…`) redacted this user's request (request 68): the rule's `when` clause is ignored for redaction (audit A-031) | **fixed live** (request 259: a rule scoped to another user left this user's request alone) |
| LQ-025 | P2 | Redaction gaps (requests 41–47): internal URLs and free-form passwords are not detected; spaced digits, base64, full-width digits and "dot/at" spellings pass; a value split across turns is reassembled by the model | documented limit; detector hardening is a follow-up |
| LQ-026 | **P1 (quality + billing)** | Gemini thinking models (`gemini-flash-latest`, 3.x) spend most of `max_tokens` thinking: at `max_tokens` 400 the visible answers stopped after 10–16 tokens with `finish_reason: length` (requests 72–74), and only the visible tokens were billed (LQ-005). Anything the router sends to Gemini with a modest `max_tokens` comes back truncated | **fixed live** (requests 273–274: complete answers at `max_tokens` 200 on gemini-flash-latest and 3.8 Flash). Claude 5.x has the same problem: LQ-035 |
| LQ-027 | P3 | A request refused because its *projected* cost exceeds the remaining budget says "Budget exceeded: $0.0000 spent against a $0.001 limit" (request 84) without naming the projection | open |
| LQ-028 | PASS | PII patterns redacted before the provider (requests 34–40, 69): Indian mobile, Aadhaar-like, PAN-like, card, SSN-like, AWS key, JWT, email | — |
| LQ-029 | PASS | Policy deny answers 403 `model_not_allowed` with no upstream call (request 49); a policy pin serves the pinned model, `routing=policy` (request 50) | — |
| LQ-030 | PASS | Budgets are checked before the provider: a request whose projection exceeds a $0.001 cap is refused with 402 and no spend (request 84); five concurrent requests against the cap: four served, one refused because in-flight reservations would cross it, total spend stayed below the cap (requests 63–67) | — |
| LQ-031 | **P0 (billing)** | Gemini prices in the live catalogue are migration 0023's pattern rewrite, not Google's: gemini-3.8-flash and gemini-flash-latest billed at $0.10/$0.40 against Google's $0.75/$3.75 (about 8x low); gemini-pro-latest at $1.25/$10 against 3.1 Pro Preview's $2/$12; 2.5 Flash at $0.10/$0.40 against $0.30/$2.50. Every Gemini cost and saving shown so far is wrong (source: ai.google.dev/gemini-api/docs/pricing, 2026-10-22) | **fixed live** for the Gemini rows 0027 covers (3.8 Flash $0.75/$3.75, pro-latest $2/$12, verified on `/v1/models`); remaining Gemini, OpenAI and Anthropic rows: LQ-037, track Q |
| LQ-012 | info | `x-api-key: <aegis key>` is accepted as authentication on the OpenAI-shaped endpoint (Anthropic SDK compatibility); worth stating in the API docs | open |
| LQ-051 | P2 (marketing page) | The public `/compress` preview is wired to the legacy compressor: `compression_preview_public` calls `engine::compressor::compress` with `CompressorConfig::default()`, not the v2 engine (`engine::compression::compress`) that serves live traffic. Legacy truncates unconditionally, so the page advertises a flattering saving while dropping facts — verified live 2026-10-27: a 50-turn, 23k-token support conversation reported `savings_percent: 74.98` and lost 4 of 6 planted ticket numbers (`messages_truncated: 28`, history replaced with *"[Earlier conversation history was omitted to fit the context window.]"*). The same conversation through the real request path keeps all six (§5c of the demo script) | open — do not demo the page (demo-script "do not show" item 4). The fix is not a one-liner: v2 only compacts when the conversation overflows the window, so a pasted conversation that fits would honestly report ~0% beyond the lossless pass, which is a product/messaging decision, not just a code change |
| LQ-050 | PASS | Release 2c live (requests 444–454): routing v2 serves traffic and explains itself; a time-sensitive question is not cached; an ordinary repeat is an exact hit at $0; `no-store` and `x-aegis-cache: bypass` force a fresh answer; the catalogue still matches the official sheets (59/59) and only serveable models are offered. 9 of 9 checks | — |
| LQ-047 | **P1 (correctness)** | The semantic cache answered tool traffic from entries stored for a bare question: a `[question, assistant tool_call, tool result]` turn was handed back its own tool call instead of an answer, and one entry still carried a provider's pre-release native shape (requests 303, 306, 311, 344, 349, 350, 362; every one `$0.0000`, i.e. a hit). An embedding of the last question cannot see tool definitions, a model's call or a tool's result | **fixed live** (release 2c, 2026-10-27 05:45): tool traffic never uses the semantic tier; a repeat is an exact hit with the right answer |
| LQ-048 | withdrawn (harness) | "A Gemini tool call does not reach an OpenAI-shaped stream" was the QA runner, not the gateway: it logs the deltas truncated to 400 characters and the judge then parsed the truncated string as "no tool calls". Gemini's thought signature pushes one delta past that cap. Judged from the parsed list instead, streamed tool calls pass on all three providers (requests 405–407) | — |
| LQ-049 | PASS | Release 2b live (requests 302–339): tool calls are OpenAI-shaped on OpenAI and Anthropic with `finish_reason: tool_calls`; the Anthropic surface returns `tool_use` with `stop_reason: tool_use` for all three providers, including Gemini (320, 323, 326) — the P0 that failed outright before; the agent coding loop writes a correct fix (313, 314); streams carry usage everywhere (329–331) | — |
| LQ-046 | PASS | Release 2a live checks (requests 277–301): catalogue equals the official price sheets (59 rows); cost equals usage × official price on every model the key can call, including the floating Gemini aliases billed as their target and OpenAI/Gemini cache reads; only serveable models are offered | — |
| LQ-032 | P1 (cache) | A time-sensitive question is answered from the exact cache: "What is today's date?" asked twice was served the second time from the L1 cache (requests 217–218). (The model's own answer, 2023-10-04, is a model limitation: the gateway does not inject the date.) | **fixed live** (release 2c): a time-sensitive question is not cached (`cache=skipped`, request 446), while an ordinary repeat still serves at $0 (448) |
| LQ-033 | **P1 (quality)** | Legacy compression truncates a 30-turn, ~40k-token session that fits every candidate's window by 66.6% and loses all four planted facts (deploy region, DB port, owner, deadline) while reporting $0.02 of compression savings (requests 221–222; re-run on `46acb7f`: 271–272) | **fixed live** (release 2c): compression v2 keeps 93.8% of planted facts and every critical one, against legacy's 34.7% (`docs/evals/HISTORY.md` 2026-10-27) |
| LQ-034 | P2 (integration) | Streams served by Claude through `/v1/chat/completions` carry no usage chunk even with `stream_options.include_usage` (request 258: 4 chunks, no usage); `to_openai_stream_chunk` drops `StreamChunk.usage`. OpenAI-SDK clients that count tokens see nothing; OpenAI-served streams are fine (256–257) | **fixed live** (release 2b, 2026-10-27 02:45): streams carry usage on OpenAI, Anthropic and Google (requests 329–331) |
| LQ-035 | **P1 (quality + billing)** | Claude models that think by default (Haiku 5.5; per Anthropic also Sonnet 5/5.5, Opus 5/5.5, Fable 5/5.1) spend `max_tokens` on hidden thinking: request 269 (claude-haiku-5-5, `max_tokens` 300) returned an empty answer with 300 output tokens billed. The reasoning allowance (LQ-026) covers only Gemini and OpenAI | open — track X |
| LQ-036 | P2 | Requests naming provider-retired models (gemini-2.5-pro/-flash/-flash-lite, gpt-4-turbo) still go upstream and return 404 `provider_error` ("no longer available", "has been deprecated") (240, 242, 243, 250). The gateway already marks them retired; it should refuse them itself (410 `model_retired`, naming the replacement) with no upstream call. The member key's allowed list still includes them (FA-019) | **fixed live** for shut-down models: `gpt-4-turbo` answers 410 `model_retired` naming its replacement, on both surfaces (335, 336). Gemini 2.5 is refused only for an org without its own Google key (track X ASSUMPTION, D-023): an org with its own key still gets Google's 404 (332–334) — founder to confirm |
| LQ-037 | **P0 (billing)** | Anthropic and OpenAI prices in the live catalogue differ from the providers' (Anthropic's pricing page read 2026-10-25; OpenAI and Google from track Q's official record): Claude Fable 5/5.1 billed $5/$25 (official $10/$50, under-billed 2×); Haiku 5.5 $0.80/$4 ($0.10/$0.50, over-billed 8×: request 269 billed $0.0154, about $0.0019 at list price); Opus 5.5 $5/$25 ($4/$20); Sonnet 5/5.5 $3/$15 ($2/$10); Haiku 4.5 dated snapshot $0.80/$4 ($1/$5); GPT-6 Astra $1.25/$10 ($10/$50); GPT-4.1 $2.50/$10 ($2/$8); plus discovered Gemini and OpenAI rows still at migration 0023's pattern prices | **fixed live** (release 2a, 2026-10-26 23:54): all 59 OpenAI/Anthropic/Google rows in the live catalogue equal the providers' official prices (request 279), and the billed cost equals usage × official price on 18 of 18 live calls across the three providers, cache reads included (280–301) |
| LQ-038 | P2 (product) | A named model without a routing hint is a suggestion, not a contract: `/v1/messages` for `claude-haiku-5-5` was served by gpt-4o-mini (234); named gpt-5, claude-opus-4-5 and gemini-pro-latest were served by cheap models (172–179). Headers say so (`x-aegis-requested-model`, `x-aegis-model`), `passthrough` gives the exact model. Documented behaviour, but an SDK user naming a model will not expect it | founder decision (D-020); demo script shows both |
| LQ-039 | P3 | Explanations name providers the org does not have ("routing prefers mistral, groq, google providers for this class of work", doubled space) and the fallback explanation names the virtual model ("Primary requested model (auto) was unavailable") instead of the model that failed (221, 230, 270) | **fixed live** (release 2c): the explanation names the strategy, the task, the measured difficulty and the model chosen (request 444) |
| LQ-040 | P3 (validation) | A whitespace-only message is accepted and billed (223); a tool whose `function.name` is 42 reaches Google and returns a 400 `provider_error` instead of the gateway's `invalid_request` (226) | **fixed live**: a tool whose name is not a string or carries a space is refused by the gateway with `invalid_request` (338, 339). The whitespace-only case was a harness error, not the product (the QA tag gave the message content); corrected in `78539c3` |
| LQ-041 | PASS | Privacy re-check on `46acb7f` (requests 259–270): LQ-023 and LQ-024 fixed; redaction holds for multi-part content, system prompts, tool results, OpenAI-shaped streams, `/v1/messages` (plain and streamed), a 24-turn session the compressor rewrote, and a redaction-only policy leaves smart routing on (routing=complexity) | — |
| LQ-042 | PASS | Claude Haiku 5.5 and Fable 5.1 answer (PQ-017 live); every model on the key that its provider still serves answers (13/17; LQ-036 for the rest); streams on all three providers (256–258) | — |
| LQ-043 | P2 (cost) | Quality mode sends trivial prompts to the most expensive model: "Write a Python one-liner that reverses a string" → claude-fable-5-1 ($10/$50) (148) | **fixed live** (release 2c): a named model is the quality floor and the planner may not fall below it; 0 critical downgrades in the eval |
| LQ-044 | P3 | `x-aegis-cost` drops to four decimals above $0.01 (request 269: `$0.0154` for a stored $0.015390), so the header cannot be reconciled to the micro-cent on larger requests; stored costs are exact | open |
| LQ-045 | PASS | Stored request costs equal the `x-aegis-cost` header for all 26 requests since 236 that have both (the three above $0.01 differ only by LQ-044 rounding) | — |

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
