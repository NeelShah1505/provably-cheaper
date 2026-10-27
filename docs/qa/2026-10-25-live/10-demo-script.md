# Demo script — Aegis on https://aegis.aitglobalindia.com

Written for the founder presenting to the company. Everything below was run against the live
deployment and the request ids in brackets are in `02-request-log.jsonl`, so each claim can be
shown twice: once on screen, once in the record.

Build in production: `6b9ffaa` (releases 2a, 2b and 2c). Last verified 2026-10-27 05:46 IST,
9 of 9 live checks passing.

---

## Before you start (2 minutes)

1. Sign in at `/login`. Use the nav to move between pages.
2. Have a terminal ready with the base URL and your key exported:
   ```bash
   export AEGIS=https://aegis.aitglobalindia.com/api/v1
   export KEY=aegis_sk_...        # the member key
   ```
3. Keep this page open. The three "do not" items at the bottom matter.

---

## 1. One base URL, any provider (3 minutes)

The claim: a customer changes one URL and keeps their SDK.

```bash
curl -s $AEGIS/chat/completions -H "authorization: Bearer $KEY" \
  -H 'content-type: application/json' \
  -d '{"model":"openai/gpt-4o-mini","messages":[{"role":"user","content":"Name the capital of Japan in one word."}]}' \
  | jq -r '.choices[0].message.content'
```

Swap `openai/gpt-4o-mini` for `anthropic/claude-haiku-5-5` and `google/gemini-3.8-flash`: same
request shape, same response shape. Then show the headers that make it auditable:

```bash
curl -s -D - -o /dev/null $AEGIS/chat/completions -H "authorization: Bearer $KEY" \
  -H 'content-type: application/json' \
  -d '{"model":"auto","messages":[{"role":"user","content":"Classify this review as positive or negative: the box arrived crushed."}]}' \
  | grep -i '^x-aegis'
```

Point at: `x-aegis-model` (what served it), `x-aegis-requested-model`, `x-aegis-cost`,
`x-aegis-baseline-cost`, `x-aegis-savings`, `x-aegis-routing-explanation` (why, in words).

## 2. The savings are measured, not asserted (4 minutes)

Dashboard → **Savings**. Show cost against baseline and the per-model breakdown.

Then prove the number is real, from the providers' own price lists:

- Every OpenAI, Anthropic and Google row in the catalogue matches the official price sheets —
  59 of 59 rows checked on the live site [279].
- The cost charged equals usage × the official price on 18 of 18 live calls across the three
  providers, including provider-side cache reads [280–301].
- `docs/pricing/official-prices-2026-10-25.md` is the record, with source URLs and the date read.

If someone asks "how do I know the baseline isn't inflated": the baseline is the model the
customer asked for, named in `x-aegis-requested-model`, and a substitution forced by an outage
or a missing key claims no savings at all.

## 3. Governance a finance team can audit (4 minutes)

- **Budgets**: Budgets page. A request whose projected cost would cross the cap is refused with
  402 **before** any provider is called, so the cap cannot be overshot [LQ-030].
- **Policies**: Policies page. Show a deny rule (403 `model_not_allowed`, no upstream call) and
  a pin (served exactly on the pinned model) [LQ-029].
- **PII redaction**: turn on a redaction policy, then send a prompt with an email or a card
  number and show the request log: the provider received `[REDACTED:EMAIL]`. Verified on every
  path: plain, streamed, multi-part, system prompts, tool results, the Anthropic endpoint, and
  after compression [LQ-041].
- **Per-request receipts**: Requests page → a row → the explanation and the cost breakdown.

## 4. Agents work, whichever provider serves them (4 minutes)

This is the part that was broken a day ago and is now live.

```bash
# A tool call comes back in standard OpenAI shape even though Claude served it.
curl -s $AEGIS/chat/completions -H "authorization: Bearer $KEY" -H 'content-type: application/json' \
  -H 'x-aegis-routing-hint: passthrough' \
  -d '{"model":"anthropic/claude-haiku-5-5","max_tokens":256,
       "tools":[{"type":"function","function":{"name":"get_weather",
                 "parameters":{"type":"object","properties":{"city":{"type":"string"}},"required":["city"]}}}],
       "messages":[{"role":"user","content":"What is the weather in Paris right now?"}]}' \
  | jq '.choices[0].message.tool_calls, .choices[0].finish_reason'
```

- Standard shape on OpenAI and Claude, with `finish_reason: tool_calls` [302, 305].
- The Anthropic-style endpoint returns `tool_use` for all three providers, Gemini included
  [320, 323, 326] — that path failed completely before this release.
- A coding-agent loop (read a file, fix the bug, write it back) produces a correct fix [313, 314].
- Streams carry token usage on all three providers [329–331].
- A retired model gives a clear `410 model_retired` naming its replacement, with no provider
  call and no spend [335, 336].

## 5. The three pillars, now serving live traffic (3 minutes)

Every response says which router served it and why:

```bash
curl -s -D - -o /dev/null $AEGIS/chat/completions -H "authorization: Bearer $KEY" \
  -H 'content-type: application/json' \
  -d '{"model":"auto","max_tokens":32,"messages":[{"role":"user","content":"Capital of Japan? One word."}]}' \
  | grep -iE 'x-aegis-(routing-strategy|routing-explanation)'
```

Live: `strategy=v2`, with an explanation such as *"balanced objective: task factual_qa,
difficulty 0.06 ± 0.15; chose anthropic/claude-haiku-5-5"* [444].

- **Cache**: ask something twice → `x-aegis-cache: exact` at `$0` [448]. Ask for today's date →
  `cache=skipped`, never a stale answer [446]. Need a fresh answer on purpose? Send
  `cache-control: no-store` → `cache=bypass` [449].
- **Compression**: a long conversation keeps its facts (93.8% measured, against 34.7% before).
- **Routing**: a named model is a quality floor, not a suggestion — a hard prompt is never
  quietly dropped to a cheap model, and a substitution forced by an outage claims no savings
  and charges no fee.
- **Undo**: if anything misbehaves, set the GitLab variable `PROD_AEGIS_ROUTING_STRATEGY=legacy`
  and re-run the deploy — the previous router returns with no code change (D-021).

## 6. Reliability, in one line each (2 minutes)

- A provider's failure moves the request to another provider at the same quality bar; only
  provider-side failures count toward a circuit breaker, so a customer's own bad request cannot
  take a provider out for everyone [LQ-003].
- `x-aegis-routing-hint: passthrough` is a contract: that model or an error, never a substitute
  [LQ-002].
- Every request produces a usage record and a cost, including abandoned streams.

---

## Do not show these

1. ~~Long agent conversations~~ — **safe to demo now.** Compression v2 is live: on the
   measured set it keeps 93.8% of planted facts and every critical one, against legacy's 34.7%
   (`docs/evals/HISTORY.md`, 2026-10-27). A conversation that fits the window reaches the
   provider unchanged, and no compression saving is claimed when nothing was compressed.
2. ~~Repeated questions~~ — **safe to demo now.** Release 2c (live 05:45) made the cache
   verified: ask the same thing twice and show `x-aegis-cache: exact` with `$0` [448]; a
   time-sensitive question is not cached at all (`cache=skipped`) [446]; and
   `-H 'cache-control: no-store'` or `-H 'x-aegis-cache: bypass'` forces a fresh answer
   [449, 450]. Tool conversations never use the semantic tier.
3. **Gemini 2.5 or GPT-4 Turbo.** Their providers retired them. Ask the key's owner to remove
   them from the key's allowed list (FA-019).

## If something looks wrong on stage

- Re-run the request with `-H 'x-aegis-routing-hint: passthrough'`: that pins the named model
  and takes routing out of the picture.
- Every response carries `x-aegis-request-id`; the Requests page finds it, and the stored cost
  matches the header to the micro-cent [LQ-045].
