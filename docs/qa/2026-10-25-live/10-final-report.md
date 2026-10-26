# Live QA and release report — Aegis, 2026-10-25 to 2026-10-27

Written for the founder. Every claim here was measured against the live deployment at
https://aegis.aitglobalindia.com, and every bracketed number is a request id in
`02-request-log.jsonl`, which holds the full record: what was sent, every `x-aegis-*` header,
the usage, the cost the gateway reported, the cost recomputed from the providers' own price
sheets, and a verdict.

**Spend on live testing: $0.27** against the $5 ceiling in `00-access-and-safety-register.md`.

---

## Verdict

**READY FOR THE COMPANY DEMO, with the script in `10-demo-script.md` and three things not to
show.** The claims the product is sold on — correct prices, measured savings, governance that
holds, and agents that work on any provider — are true on the live site and backed by request
ids. Two rebuilt internals (compression and the cache policy) are written and reviewed but not
live, which is why the script avoids very long conversations and repeated questions.

---

## What was wrong when testing started, and what is true now

| Area | 2026-10-25 | Now | Evidence |
|---|---|---|---|
| OpenAI and Anthropic direct keys | Every request failed: the gateway sent its own `provider/model` id upstream | Both work; 13 of the 17 models on the test key answer, and the other 4 are retired by their providers | [236–252] |
| Prices | 31 of 55 catalogue rows disagreed with the providers: Claude Haiku 5.5 billed 8× high, Fable 5.1 and GPT-6 Astra under-billed, GPT-4.1 high | All 59 rows match the official sheets; billed cost equals usage × official price on 18 of 18 live calls, cache reads included | [279], [280–301] |
| Models offered | Retired and non-chat models (image, text-to-speech, music) were listed and routable | Only models a request can be served by: 31 for the test key, 194 public, none retired or non-chat | [278] |
| Tool calls (agents) | Broken on Gemini and Claude: provider-native shapes leaked to OpenAI clients; Anthropic-native tools on `/v1/messages` failed outright | Standard shape on all three providers, streamed and not; the Anthropic surface returns `tool_use` for all three | [302–416] |
| PII redaction | A rule scoped to one user redacted everyone's traffic; an answer cached before the policy was served after it | Correct on every path: plain, streamed, multi-part, system prompts, tool results, `/v1/messages`, and after compression | [259–270] |
| Budgets and policies | — | A projection over the cap is refused before any provider call; deny answers 403 with no upstream call; a pin serves exactly the pinned model | [LQ-029], [LQ-030] |
| Dashboard | `/`, `/keys`, `/providers` served a year-old build whose assets 404'd | Current build everywhere, `no-store`, no missing assets | re-checked 2026-10-26 23:00 |
| Request records | Clients received a request id different from the stored one | They match, and the stored cost equals the header to the micro-cent | [LQ-018], [LQ-045] |

## Released in these two days

- **Release 2a** (`5044a03`, live 2026-10-26 23:54): provider prices to the official sheets
  (migration 0028), model reachability (0029), revocation of the API keys found in git history
  (0030), prices for seed-only models (0031), organisation SMTP/Resend secrets sealed under the
  tenant key, dashboard design tokens and page states with the live layout fixes, CSP
  follow-ups, legacy scripts removed or made safe.
- **Release 2b** (`2b09cbd` … `46348a2`, live 2026-10-27 02:45): one canonical tool-call form
  across every provider and both API surfaces, usage on every stream, room for Claude's
  thinking, a clear `410 model_retired`, gateway-side validation, a cache fingerprint that
  covers images and tool blocks.
- **Pending deploy** (`78539c3`, pushed 03:03): tool traffic skips the semantic cache
  (LQ-047). Both GitLab jobs pass on this commit in GitLab's own images (`ci_gate.sh`), and
  production still answered tool requests from the semantic tier at 04:30, so the commit has
  not reached the host. The pipeline's own status is the missing piece and only the founder can
  read it.

## Three deploy failures found and fixed

The pipeline had been failing before this work and would have kept failing.

1. **A test pool shared across runtimes** deadlocked `gateway_checks`: it sat 46 minutes at
   zero CPU, so the job timed out and nothing deployed (`1357e26`, `da7dc80`).
2. **A newer clippy on the runner** (1.99 against 1.88 locally) rejected a `match` that should
   be a `?`, with warnings as errors (`fdcf7ff`).
3. **An unset build argument is an empty string**, so `new URL("")` threw and the dashboard
   image never built — the gateway half of every deploy was landing and the dashboard half was
   not (`46348a2`).

Each is now pinned by a test or a gate: `scratchpad/ci_gate.sh` runs both GitLab jobs in
GitLab's own images, with a real Postgres and Redis and a timeout, before any push.

## What is not live, and what it costs you

| Gap | Effect in a demo | Where it is |
|---|---|---|
| Compression v2 (LQ-033) | A 30-turn, ~40k-token conversation is truncated and can lose facts planted early, while reporting compression savings | Written and reviewed on `worktree-wf_5f297119-5b2-1`; three open findings being fixed |
| Cache v2 (LQ-032, LQ-019, LQ-022) | A repeated question can be answered from cache, including a time-sensitive one; no per-request way to bypass | Same branch, stage 2 approved by both reviewers |
| Routing v2 (LQ-043, complex-prompt downgrades) | The old router can send a hard prompt to a cheap model in `auto`, `balanced` and `speed`, and quality mode can pick a frontier model for a one-liner | Same branch; **not** deployed deliberately: three findings including one where a forced downgrade was still billed as a saving |
| Failed requests in the log (LQ-020) | A 4xx or 5xx does not appear in the request log or analytics | Open, wave 4 |
| Gemini 2.5 (LQ-036) | An org with its own Google key still gets Google's 404 rather than our 410 | Decision D-023, founder to confirm |
| Cost header precision (LQ-044) | Above $0.01 the header shows four decimals; the stored cost is exact | Open, cosmetic |

## What only you can do

| Action | Why it matters |
|---|---|
| **FA-022** revoke the GitHub and GitLab tokens embedded in this machine's git remote URLs | They were printed into a session transcript |
| **FA-021** check usage on the API keys that were published in git history and re-issue keys for anything that used them | Migration 0030 revokes them; the follow-up is yours |
| **FA-019** remove the four provider-retired models from the test key's allowed list | They can only fail |
| **FA-020** rotate the two dashboard passwords and the QA key shared for testing | They passed through chat |
| **D-020** confirm: a named model without a hint may be served by a cheaper one | It is the product's default behaviour and the source of its savings |

## How this was tested

- 416 live requests, graded deterministically where the task allows (facts, executed code,
  parsed JSON, tool calls) and by a strong model through the gateway where it does not.
- Prices recomputed from `docs/pricing/official-prices-2026-10-25.json`, read from the
  providers' own pages, never from the gateway's own catalogue.
- Owner-side changes (policies, budgets, keys) made through the dashboard API with the owner's
  session, each named `QA-TEMP …`, recorded in `04-owner-changes.jsonl` and removed afterwards.
- Credentials were kept in 0600 files outside the repository, never printed, logged or
  committed; the request log is scrubbed of anything key-shaped.
