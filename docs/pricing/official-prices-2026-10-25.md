# Official model prices: OpenAI, Anthropic, Google (read 2026-10-25)

This document records what the three providers publish today for every chat model Aegis
prices, and the billing rules that decide what a request costs. It is the source of truth
for `apps/gateway/src/metering/pricing.rs` (the code seed) and for migration
`0027_correct_provider_prices_2026_10_25.sql`.

The same figures are in [`official-prices-2026-10-25.json`](official-prices-2026-10-25.json),
in machine-readable form. The gateway's unit tests (`metering::pricing::official_prices`)
load that file and fail when the seed disagrees with it. The DB-backed test
`pq001_after_migration_0027_every_official_model_carries_its_official_price` fails when the
migrated database disagrees. The tables below are generated from that JSON. To change a
price, edit the JSON, the seed and the migration together; the tests show you any you
missed.

**Read on:** 2026-10-25, every page below, from the provider's own site. No figure in this
document comes from memory, a third-party tracker or a reseller.

**Conventions.** Prices are USD per million tokens at the Standard tier: synchronous calls,
the global/default region, not batch, flex or priority. The gateway serves only that tier.
Regional processing is +10% at OpenAI (models released on or after 2026-03-05) and at
Anthropic (`inference_geo: "us"`, Claude 4.6 and later). Aegis never requests regional
processing, so no uplift is modelled. "Cache write" is the default-lifetime write
(Anthropic 5 minutes, OpenAI 30 minutes). "Long write" is Anthropic's 1-hour or OpenAI's
12-hour write, which the gateway cannot create (see [the audit](2026-10-25-audit.md), PQ-008).
A long-context band re-prices the **whole request** once the total prompt is **over** the
threshold. The total prompt counts uncached input plus cache reads plus cache writes.

## Sources

| Provider | Page | What it gave | Read |
|---|---|---|---|
| OpenAI | https://developers.openai.com/api/docs/pricing (https://platform.openai.com/docs/pricing now 301-redirects here; read through its Markdown export `…/pricing.md`) | Standard, Batch, Flex, Fast and Ultrafast tables; short (≤272K) and long (>272K) context columns; cached-input and 30m/12h cache-write prices | 2026-10-25 |
| OpenAI | https://developers.openai.com/api/docs/models and `…/models/<model-id>` (one page per model) | context window, max input, max output, modalities, Chat Completions support, snapshot status (Deprecated / Shut down) | 2026-10-25 |
| OpenAI | https://developers.openai.com/api/docs/deprecations | shutdown dates and replacements | 2026-10-25 |
| OpenAI | https://developers.openai.com/api/docs/guides/prompt-caching | cache-write rates (1.25x for 30 minutes, 2.5x for 12 hours on GPT-5.6 and later); reads 0.1x (0.05x on GPT-6.1 Sol); `cache_write_tokens` usage fields | 2026-10-25 |
| OpenAI | https://developers.openai.com/api/docs/guides/reasoning, https://developers.openai.com/api/docs/guides/token-counting | reasoning tokens "are billed as output tokens"; Chat Completions reports all generated tokens as `completion_tokens` | 2026-10-25 |
| OpenAI | https://github.com/openai/openai-python/blob/main/src/openai/types/completion_usage.py (OpenAI's official SDK, generated from its OpenAPI spec) | Chat Completions usage schema: `prompt_tokens_details.cached_tokens`, `prompt_tokens_details.cache_write_tokens`, `completion_tokens_details.reasoning_tokens` | 2026-10-25 |
| Anthropic | https://platform.claude.com/docs/en/about-claude/pricing | model price table (base input, 5m and 1h cache writes, cache hits, output), cache multipliers, Haiku 5.5 prompt-length pricing, batch and fast-mode tables | 2026-10-25 |
| Anthropic | https://platform.claude.com/docs/en/about-claude/models/overview and `…/models/<model>/overview` for Fable 5.1, Fable 5, Opus 5.5, Opus 5, Opus 4.8, 4.7, 4.6, 4.5, Sonnet 5.5, Sonnet 5, Sonnet 4.6, Sonnet 4.5, Haiku 5.5, Haiku 4.5 | API ids and aliases, context window, max output, thinking mode, status, retirement commitment | 2026-10-25 |
| Anthropic | https://platform.claude.com/docs/en/about-claude/model-deprecations | lifecycle status and retirement dates of every model | 2026-10-25 |
| Anthropic | https://platform.claude.com/docs/en/build-with-claude/prompt-caching | usage fields (`cache_read_input_tokens`, `cache_creation_input_tokens`, `cache_creation.ephemeral_5m/1h_input_tokens`), minimum cacheable lengths | 2026-10-25 |
| Anthropic | https://platform.claude.com/docs/en/build-with-claude/thinking | "the tokens Claude spends reasoning are billed as output tokens"; the billed count is the full thinking, not the summary | 2026-10-25 |
| Google | https://ai.google.dev/gemini-api/docs/pricing (read through its Markdown export `…/pricing.md.txt`) | paid-tier Standard prices per model, ≤200k / >200k bands, context-caching prices, dated price changes | 2026-10-25 |
| Google | https://ai.google.dev/gemini-api/docs/models and `…/models/<model-id>` | model codes, input/output token limits, capabilities | 2026-10-25 |
| Google | https://ai.google.dev/gemini-api/docs/deprecations, https://ai.google.dev/gemini-api/docs/changelog | shutdown dates, the 2.5 access restriction (2026-09-18), deprecated models routed to successors (2026-10-08), the `-latest` alias history | 2026-10-25 |
| Google | https://ai.google.dev/gemini-api/docs/caching, https://ai.google.dev/gemini-api/docs/thinking, https://ai.google.dev/api/generate-content#UsageMetadata | implicit caching, "response pricing is the sum of output tokens and thinking tokens", usage fields (`cachedContentTokenCount`, `thoughtsTokenCount`, `toolUsePromptTokenCount`) | 2026-10-25 |

## How each provider bills a request

| | OpenAI | Anthropic | Google (Gemini API) |
|---|---|---|---|
| Reasoning / thinking tokens | Billed as output. Included in `completion_tokens` (Chat Completions); itemised in `completion_tokens_details.reasoning_tokens` | Billed as output. Included in `usage.output_tokens`, at the full thinking length even when only a summary (or nothing) is returned | Billed as output ("output price (including thinking tokens)"). Reported **separately** as `thoughtsTokenCount`, not inside `candidatesTokenCount` |
| Cached input (reads) | `prompt_tokens` **includes** `prompt_tokens_details.cached_tokens`; reads cost 10% of input on GPT-5.x and later (5% on GPT-6.1 Sol), 25% on GPT-4.1 and o-series, 50% on GPT-4o | `input_tokens` **excludes** cache; `cache_read_input_tokens` is additive. Reads cost 10% of input (2.5% on Fable 5.1, 5% on Opus 5.5 and Sonnet 5.5) | `promptTokenCount` **includes** `cachedContentTokenCount`. Implicit-cache reads cost 10% of input (5% on Gemini 4 Argon) |
| Cache writes | GPT-5.6 and later: 1.25x input for the 30-minute default, 2.5x for a 12-hour lifetime (Responses API only). `prompt_tokens_details.cache_write_tokens` reports them, inside `prompt_tokens`. Earlier models: no write charge | 1.25x input (5 minutes), 2x input (1 hour); `cache_creation_input_tokens`, split by TTL in `cache_creation` | No per-token write charge for implicit caching. Explicit caches bill storage per Mtok per hour (not modelled; the gateway creates none) |
| Long context | GPT-6 family, GPT-5.6, GPT-5.5, GPT-5.4: over 272K input, the whole request bills 2x input and cache, 1.5x output | Haiku 5.5 only: over 100,000 prompt tokens, $0.50/$2.50 for the whole request. Every other current model bills its full 1M window at the standard rate | 2.5 Pro and 3.1 Pro: over 200k, higher input, cache and output rates for the whole request |
| Tool tokens | billed at model rates | tool definitions and results are input tokens | `toolUsePromptTokenCount` (built-in tool prompts) is billed as input; the adapter does not read it (PQ-011) |

## OpenAI

The current lineup is GPT-6 Astra (flagship), GPT-6.1 Sol and GPT-6 Sol (balanced), and
GPT-6 Luna (high volume), plus the GPT-5.6 Sol, Terra and Luna family. OpenAI shut down
GPT-4.1 nano, o4-mini, o3-mini, o1, o1-pro, GPT-4 Turbo, GPT-4 and GPT-3.5 Turbo on
2026-10-23. It has scheduled shutdowns for GPT-5, GPT-5 mini, GPT-5 nano and o3 on
2026-12-11, for GPT-4o, GPT-4o mini, GPT-4.1 and GPT-4.1 mini on 2027-01-14, and for
GPT-5.1 and GPT-5.4 nano on 2027-04-01. Every model below supports text and image input,
function calling, streaming and prompt caching through `v1/chat/completions`, except the
embedding models.

GPT-5.6 Sol's $4.00/$20.00 is promotional, "available at least through November 21, 2026".
The model page describes it as a 20% cut on input and 33% on output. It may revert after
that date; check the page.

| Model id | Display name | Status | Input | Cached input | Cache write | Long write | Output | Long-context band | Context | Max output | In Aegis catalogue |
|---|---|---|---|---|---|---|---|---|---|---|---|
| `gpt-6-astra` | GPT-6 Astra | active | $10.00 | $1.00 | $12.50 | $25.00 | $50.00 | > 272,000: in $20.00, cached $2.00, write $25.00, out $75.00 | 1,050,000 (max input 922,000) | 128,000 | yes |
| `gpt-6.1-sol` | GPT-6.1 Sol | active | $2.00 | $0.10 | $2.50 | $5.00 | $10.00 | > 272,000: in $4.00, cached $0.20, write $5.00, out $15.00 | 1,050,000 (max input 922,000) | 128,000 | yes |
| `gpt-6-sol` | GPT-6 Sol | active | $2.00 | $0.20 | $2.50 | $5.00 | $10.00 | > 272,000: in $4.00, cached $0.40, write $5.00, out $15.00 | 1,050,000 (max input 922,000) | 128,000 | yes |
| `gpt-6-luna` | GPT-6 Luna | active | $0.10 | $0.01 | $0.125 | $0.25 | $0.50 | > 272,000: in $0.20, cached $0.02, write $0.25, out $0.75 | 1,050,000 (max input 922,000) | 128,000 | yes |
| `gpt-5.6-sol` | GPT-5.6 Sol | active | $4.00 | $0.40 | $5.00 | $10.00 | $20.00 | > 272,000: in $8.00, cached $0.80, write $10.00, out $30.00 | 1,050,000 (max input 922,000) | 128,000 | yes |
| `gpt-5.6-terra` | GPT-5.6 Terra | active | $2.00 | $0.20 | $2.50 | $5.00 | $12.00 | > 272,000: in $4.00, cached $0.40, write $5.00, out $18.00 | 1,050,000 (max input 922,000) | 128,000 | yes |
| `gpt-5.6-luna` | GPT-5.6 Luna | active | $0.20 | $0.02 | $0.25 | $0.50 | $1.20 | > 272,000: in $0.40, cached $0.04, write $0.50, out $1.80 | 1,050,000 (max input 922,000) | 128,000 | yes |
| `gpt-5.5` | GPT-5.5 | active | $5.00 | $0.50 | — | — | $30.00 | > 272,000: in $10.00, cached $1.00, out $45.00 | 1,050,000 | 128,000 | yes |
| `gpt-5.4` | GPT-5.4 | active | $2.50 | $0.25 | — | — | $15.00 | > 272,000: in $5.00, cached $0.50, out $22.50 | 1,050,000 | 128,000 | yes |
| `gpt-5.4-mini` | GPT-5.4 mini | active | $0.75 | $0.075 | — | — | $4.50 | flat | 400,000 (max input 272,000) | 128,000 | yes |
| `gpt-5.4-nano` | GPT-5.4 nano (deprecated) | deprecated, shuts down 2027-04-01 → `gpt-6-luna` | $0.20 | $0.02 | — | — | $1.25 | flat | 400,000 (max input 272,000) | 128,000 | yes |
| `gpt-5.2` | GPT-5.2 | active | $1.75 | $0.175 | — | — | $14.00 | flat | 400,000 | 128,000 | yes |
| `gpt-5.1` | GPT-5.1 (deprecated) | deprecated, shuts down 2027-04-01 → `gpt-6-sol` | $1.25 | $0.125 | — | — | $10.00 | flat | 400,000 | 128,000 | yes |
| `gpt-5` | GPT-5 (deprecated) | deprecated, shuts down 2026-12-11 → `gpt-5.6-sol` | $1.25 | $0.125 | — | — | $10.00 | flat | 400,000 (max input 272,000) | 128,000 | yes |
| `gpt-5-mini` | GPT-5 mini (deprecated) | deprecated, shuts down 2026-12-11 → `gpt-5.6-terra` | $0.25 | $0.025 | — | — | $2.00 | flat | 400,000 (max input 272,000) | 128,000 | yes |
| `gpt-5-nano` | GPT-5 nano (deprecated) | deprecated, shuts down 2026-12-11 → `gpt-5.6-luna` | $0.05 | $0.005 | — | — | $0.40 | flat | 400,000 (max input 272,000) | 128,000 | yes |
| `gpt-4.1` | GPT-4.1 (deprecated) | deprecated, shuts down 2027-01-14 → `gpt-6-luna` | $2.00 | $0.50 | — | — | $8.00 | flat | 1,047,576 | 32,768 | yes |
| `gpt-4.1-mini` | GPT-4.1 mini (deprecated) | deprecated, shuts down 2027-01-14 → `gpt-6-luna` | $0.40 | $0.10 | — | — | $1.60 | flat | 1,047,576 | 32,768 | yes |
| `gpt-4o` | GPT-4o (deprecated) | deprecated, shuts down 2027-01-14 → `gpt-6-luna` | $2.50 | $1.25 | — | — | $10.00 | flat | 128,000 | 16,384 | yes |
| `gpt-4o-mini` | GPT-4o mini (deprecated) | deprecated, shuts down 2027-01-14 → `gpt-6-luna` | $0.15 | $0.075 | — | — | $0.60 | flat | 128,000 | 16,384 | yes |
| `o3` | o3 (deprecated) | deprecated, shuts down 2026-12-11 → `gpt-5.6-sol` | $2.00 | $0.50 | — | — | $8.00 | flat | 200,000 | 100,000 | yes |
| `gpt-4.1-nano` | GPT-4.1 nano (retired) | retired 2026-10-23 → `gpt-5.6-luna` | $0.10 | $0.025 | — | — | $0.40 | flat | 1,047,576 | 32,768 | no (priced, never routed) |
| `o4-mini` | o4-mini (retired) | retired 2026-10-23 → `gpt-5.6-terra` | $1.10 | $0.275 | — | — | $4.40 | flat | 200,000 | 100,000 | no (priced, never routed) |
| `gpt-4-turbo` | GPT-4 Turbo (retired) | retired 2026-10-23 → `gpt-5.6-sol` | $10.00 | — | — | — | $30.00 | flat | 128,000 | 4,096 | no (priced, never routed) |
| `text-embedding-3-small` | Embedding 3 small | active | $0.02 | — | — | — | $0.00 | flat | 8,191 | — | yes |
| `text-embedding-3-large` | Embedding 3 large | active | $0.13 | — | — | — | $0.00 | flat | 8,191 | — | yes |

Not added to the seed: the `-pro` models (GPT-5.5 Pro, 5.4 Pro, 5.2 Pro, 5 Pro, o3-pro).
They are not served on Chat Completions; the GPT-5.5 Pro model page says
"Chat Completions: Not supported". Also not added: the specialised or access-controlled
models (`chat-latest`, `gpt-5.3-codex`, `gpt-5-search-api`, `gpt-5.6-cyber`,
`gpt-rosalind-*`) and the realtime, audio, image and transcription families.

## Anthropic

The current models are Claude Fable 5.1, Opus 5.5, Sonnet 5.5 and Haiku 5.5. Fable 5,
Opus 5, Opus 4.8, 4.7, 4.6, 4.5, Sonnet 5, Sonnet 4.6 and Haiku 4.5 are "legacy": still
served, with no retirement date. Sonnet 4.5 is deprecated and retires on 2026-11-30, with
Sonnet 5.5 as its replacement. Opus 4.1 retired on 2026-08-05, and Opus 4, Sonnet 4,
Sonnet 3.7, Haiku 3.5 and Haiku 3 retired earlier in 2026. Claude Mythos 5.1 and Mythos 5
have limited availability (verified organisations only), so they are not seeded. Every
current model accepts text and images and supports tool use.

Model ids from the 4.6 generation onward are dateless pinned snapshots. Opus 4.5, Sonnet
4.5 and Haiku 4.5 use aliases that resolve to `claude-opus-4-5-20251101`,
`claude-sonnet-4-5-20250929` and `claude-haiku-4-5-20251001`; the gateway resolves those
snapshot ids to the alias rows.

| Model id | Display name | Status | Input | Cached input | Cache write | Long write | Output | Long-context band | Context | Max output | In Aegis catalogue |
|---|---|---|---|---|---|---|---|---|---|---|---|
| `claude-fable-5-1` | Claude Fable 5.1 | active | $10.00 | $0.25 | $12.50 | $20.00 | $50.00 | flat | 1,000,000 | 128,000 | yes |
| `claude-fable-5` | Claude Fable 5 | legacy → `claude-fable-5-1` | $10.00 | $1.00 | $12.50 | $20.00 | $50.00 | flat | 1,000,000 | 128,000 | yes |
| `claude-opus-5-5` | Claude Opus 5.5 | active | $4.00 | $0.20 | $5.00 | $8.00 | $20.00 | flat | 1,000,000 | 128,000 | yes |
| `claude-opus-5` | Claude Opus 5 | legacy → `claude-opus-5-5` | $5.00 | $0.50 | $6.25 | $10.00 | $25.00 | flat | 1,000,000 | 128,000 | yes |
| `claude-opus-4-8` | Claude Opus 4.8 | legacy → `claude-opus-5-5` | $5.00 | $0.50 | $6.25 | $10.00 | $25.00 | flat | 1,000,000 | 128,000 | yes |
| `claude-opus-4-7` | Claude Opus 4.7 | legacy → `claude-opus-5-5` | $5.00 | $0.50 | $6.25 | $10.00 | $25.00 | flat | 1,000,000 | 128,000 | yes |
| `claude-opus-4-6` | Claude Opus 4.6 | legacy → `claude-opus-5-5` | $5.00 | $0.50 | $6.25 | $10.00 | $25.00 | flat | 1,000,000 | 128,000 | yes |
| `claude-opus-4-5` | Claude Opus 4.5 | legacy → `claude-opus-5-5` | $5.00 | $0.50 | $6.25 | $10.00 | $25.00 | flat | 200,000 | 64,000 | yes |
| `claude-sonnet-5-5` | Claude Sonnet 5.5 | active | $2.00 | $0.10 | $2.50 | $4.00 | $10.00 | flat | 1,000,000 | 128,000 | yes |
| `claude-sonnet-5` | Claude Sonnet 5 | legacy → `claude-sonnet-5-5` | $2.00 | $0.20 | $2.50 | $4.00 | $10.00 | flat | 1,000,000 | 128,000 | yes |
| `claude-sonnet-4-6` | Claude Sonnet 4.6 | legacy → `claude-sonnet-5-5` | $3.00 | $0.30 | $3.75 | $6.00 | $15.00 | flat | 1,000,000 | 128,000 | yes |
| `claude-sonnet-4-5` | Claude Sonnet 4.5 (deprecated) | deprecated, shuts down 2026-11-30 → `claude-sonnet-5-5` | $3.00 | $0.30 | $3.75 | $6.00 | $15.00 | flat | 200,000 | 64,000 | yes |
| `claude-haiku-5-5` | Claude Haiku 5.5 | active | $0.10 | $0.01 | $0.125 | $0.20 | $0.50 | > 100,000: in $0.50, cached $0.05, write $0.625, out $2.50 | 1,000,000 | 128,000 | yes |
| `claude-haiku-4-5` | Claude Haiku 4.5 | legacy → `claude-haiku-5-5` | $1.00 | $0.10 | $1.25 | $2.00 | $5.00 | flat | 200,000 | 64,000 | yes |
| `claude-opus-4-1` | Claude Opus 4.1 (retired) | retired 2026-08-05 → `claude-opus-4-8` | $15.00 | $1.50 | $18.75 | $30.00 | $75.00 | flat | 200,000 | — | no (priced, never routed) |
| `claude-3-5-haiku` | Claude 3.5 Haiku (retired) | retired 2026-02-19 → `claude-haiku-4-5` | $0.80 | $0.08 | $1.00 | $1.60 | $4.00 | flat | 200,000 | — | no (priced, never routed) |

## Google (Gemini API)

Gemini 4 Argon became generally available on 2026-10-13. 3.8 Flash is the Flash model
Google recommends; 3.6 Flash is the previous one, and 3.5 and 3.1 Flash-Lite are the
low-cost models. Since 2026-09-18 the 2.5 models are "limited to users who have actively
used them in the past". They are not deprecated and are still on the price sheet, but a
new user gets a 404 (live QA LQ-004). `gemini-3.7-flash` and `gemini-3.5-flash` were
deprecated on 2026-10-08, and Google routes their requests to `gemini-3.8-flash` and
`gemini-3.6-flash`. The 2.0 models shut down on 2026-06-01, `gemini-3-pro-preview` on
2026-03-09 and `gemini-3.1-flash-lite-preview` on 2026-05-25. Every model below takes
text, image, video, audio and PDF input and supports function calling.

Prices listed are for text, image and video input. Audio input costs more (for example,
$0.50 on 3.1 Flash-Lite and $1.00 on 3.6 and 3.8 Flash); the gateway meters text.

| Model id | Display name | Status | Input | Cached input | Cache write | Long write | Output | Long-context band | Context | Max output | In Aegis catalogue |
|---|---|---|---|---|---|---|---|---|---|---|---|
| `gemini-4-argon` | Gemini 4 Argon | active | $2.00 | $0.10 | — | — | $10.00 | flat | 1,048,576 | 65,536 | yes |
| `gemini-3.8-flash` | Gemini 3.8 Flash | active | $0.75 | $0.075 | — | — | $3.75 | flat | 1,048,576 | 65,536 | yes |
| `gemini-3.6-flash` | Gemini 3.6 Flash | active | $0.75 | $0.075 | — | — | $3.75 | flat | 1,048,576 | 65,536 | yes |
| `gemini-3.5-flash-lite` | Gemini 3.5 Flash-Lite | active | $0.30 | $0.03 | — | — | $2.50 | flat | 1,048,576 | 65,536 | yes |
| `gemini-3.1-flash-lite` | Gemini 3.1 Flash-Lite | active, shuts down 2027-05-07 → `gemini-3.5-flash-lite` | $0.25 | $0.025 | — | — | $1.50 | flat | 1,048,576 | 65,536 | yes |
| `gemini-3.1-pro-preview` | Gemini 3.1 Pro Preview | preview | $2.00 | $0.20 | — | — | $12.00 | > 200,000: in $4.00, cached $0.40, out $18.00 | 1,048,576 | 65,536 | yes |
| `gemini-3-flash-preview` | Gemini 3 Flash Preview (legacy) | legacy-preview → `gemini-3.6-flash` | $0.50 | $0.05 | — | — | $3.00 | flat | 1,048,576 | 65,536 | no (priced, never routed) |
| `gemini-3.7-flash` | Gemini 3.7 Flash (deprecated) | deprecated → `gemini-3.8-flash` | $0.75 | $0.075 | — | — | $3.75 | flat | 1,048,576 | 65,536 | no (priced, never routed) |
| `gemini-2.5-pro` | Gemini 2.5 Pro (existing users only) | restricted → `gemini-3.1-pro-preview` | $1.25 | $0.125 | — | — | $10.00 | > 200,000: in $2.50, cached $0.25, out $15.00 | 1,048,576 | 65,536 | no (priced, never routed) |
| `gemini-2.5-flash` | Gemini 2.5 Flash (existing users only) | restricted → `gemini-3.8-flash` | $0.30 | $0.03 | — | — | $2.50 | flat | 1,048,576 | 65,536 | no (priced, never routed) |
| `gemini-2.5-flash-lite` | Gemini 2.5 Flash-Lite (existing users only) | restricted → `gemini-3.5-flash-lite` | $0.10 | $0.01 | — | — | $0.40 | flat | 1,048,576 | 65,536 | no (priced, never routed) |

### Scheduled Gemini price increases

Google prints these on the price sheet today. The table does not apply them on the day
(see the audit, PQ-010):

| Model | Through | Then | From |
|---|---|---|---|
| `gemini-4-argon` | $2.00 in / $10.00 out / $0.10 cached | $4.00 / $20.00 / $0.20 | 2026-12-01 |
| `gemini-3.8-flash` | $0.75 / $3.75 / $0.075 | $1.50 / $7.50 / $0.15 | 2027-01-01 |
| `gemini-3.6-flash` | $0.75 / $3.75 / $0.075 | $1.50 / $7.50 / $0.15 | 2027-01-01 |

### Floating and deprecated names

Aegis sends each of these to Google exactly as the caller wrote it. Only the bill follows
another model's prices (a *price alias*, `metering::pricing::PRICE_ALIASES`): an ordinary
alias would change the model Google is asked for, and Google documents no current target
for some of them (CLAUDE.md rule 4). None is offered in `/v1/models` or chosen by the
router.

| Name | What Google serves today | Aegis sends | Billed as |
|---|---|---|---|
| `gemini-flash-latest` | `gemini-3.5-flash` (changelog 2026-05-19), which Google routes to `gemini-3.6-flash` (2026-10-08) | `gemini-flash-latest` | `google/gemini-3.6-flash` |
| `gemini-pro-latest` | last documented target `gemini-3-pro-preview` (2026-01-21), shut down 2026-03-09 with `gemini-3.1-pro-preview` as its replacement. **Google documents no newer target.** | `gemini-pro-latest` | `google/gemini-3.1-pro-preview` (ASSUMPTION, PQ-004) |
| `gemini-flash-lite-latest` | not documented | `gemini-flash-lite-latest` | `google/gemini-3.5-flash-lite`, the dearer current Flash-Lite |
| `gemini-3.5-flash` | routed to `gemini-3.6-flash` | `gemini-3.5-flash` | `google/gemini-3.6-flash` |
| `gemini-3.7-flash` | routed to `gemini-3.8-flash` | `gemini-3.7-flash` | its own row, $0.75 / $3.75 (retired in Aegis, so never offered) |

`gemini-flash` is different: it is an Aegis shorthand no provider serves, so it is an
ordinary alias. Aegis serves and bills it as `google/gemini-3.8-flash` (it was the retired
2.5 Flash).

Not added: Gemini Live, TTS, Transcribe, image (Nano Banana), Omni Flash video and
Robotics models (not chat completions), and `gemini-embedding-2` ($0.20 text). The
semantic cache embeds locally or on OpenAI's embedding models.

## What could not be verified

- **`gemini-pro-latest`'s current target.** It is not documented anywhere on Google's
  site, so Aegis sends the name as requested and bills it at the price of the documented
  replacement of its last documented target (above).
- **The OpenAI embedding models' input limit** (8,191 tokens in the seed). Their model
  pages show only the price, so the figure is carried over unchanged.
- **The context windows of retired Claude Opus 4.1 and Claude 3.5 Haiku.** Their prices
  come from today's pricing page, which still lists them, but they have no current model
  page. 200K is carried over unchanged.
- **Gemini 2.0 Flash ($0.10/$0.40).** It is gone from the price sheet; this is its last
  public price, and it is retired in the seed.
- **The Chat Completions field name for OpenAI cache writes.** The prompt-caching guide
  documents `input_tokens_details.cache_write_tokens` for the Responses API. The Chat
  Completions name, `prompt_tokens_details.cache_write_tokens`, comes from OpenAI's
  official Python SDK, which is generated from its API spec, and not from a docs page.
- **Vertex AI and Bedrock prices** were outside this audit. Google's pricing page says
  Vertex prices "may differ" from the Gemini API's, so the seed's Vertex rows need their
  own check (audit PQ-014).
