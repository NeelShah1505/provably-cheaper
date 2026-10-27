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
- **PII redaction**: **off until a policy turns it on** — do this step before the demo, or the
  echo below will show the raw email and look like a failure. Policies page → the preset
  **"Enterprise PII & Privacy Shield"** (badge *DLP Guard*), which is a rule with no condition
  and the action `redact_pii`. Then prove what the provider actually received by asking the
  model to echo the line back:

  ```bash
  curl -s $AEGIS/chat/completions -H "authorization: Bearer $KEY" \
    -H 'content-type: application/json' -H 'cache-control: no-store' \
    -d '{"model":"anthropic/claude-haiku-5-5","max_tokens":200,"messages":[{"role":"user",
         "content":"Repeat the following line back to me character for character, changing nothing: Contact ravi.kumar@northwind.co.in card 4111 1111 1111 1111 PAN ABCDE1234F"}]}' \
    | jq -r '.choices[0].message.content'
  ```

  With the policy off the line comes back verbatim; with it on the model can only echo the
  placeholders, because the placeholders are all it ever saw. Verified on every path: plain,
  streamed, multi-part, system prompts, tool results, the Anthropic endpoint, and after
  compression [LQ-041].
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

### 5a. The four routing modes, on one prompt (2 minutes)

`auto`, `balanced`, `economy`, `quality` and `speed` are selectable as the `model`. The
objective moves the **acceptance bar**, and the bar picks the model. Same prompt, three bars,
re-verified live 2026-10-27:

```bash
for M in economy balanced quality; do
  echo "== $M"
  curl -s -D - -o /dev/null $AEGIS/chat/completions -H "authorization: Bearer $KEY" \
    -H 'content-type: application/json' -H 'cache-control: no-store' \
    -d "{\"model\":\"$M\",\"max_tokens\":900,\"messages\":[{\"role\":\"user\",\"content\":\"Design a correct distributed rate limiter for a multi-region API that must enforce a global quota with at-most-once semantics, and justify the consistency trade-offs you accept.\"}]}" \
    | grep -iE 'x-aegis-(model|cost:|savings:)'
done
```

| Mode | Bar | Served | Cost | Saved |
|---|---|---|---|---|
| `economy` | 0.904 | `anthropic/claude-haiku-5-5` | $0.0025 | $0.2479 |
| `balanced` | 0.964 | `anthropic/claude-sonnet-4-6` | $0.0136 | $0.0318 |
| `quality` | 0.979 | `openai/gpt-5.1` | $0.0090 | $0.0363 |

All three classified the prompt identically (`task coding, difficulty 0.56 ± 0.15`), so the
only variable on screen is the bar. That is the product in one slide.

### 5b. Semantic cache — use these exact three prompts (1 minute)

The semantic tier needs a genuinely close paraphrase. A loosely reworded question misses and
makes the feature look broken on stage. These three were verified live, in this order:

```bash
ask() { curl -s -D - -o /dev/null $AEGIS/chat/completions -H "authorization: Bearer $KEY" \
  -H 'content-type: application/json' \
  -d "{\"model\":\"auto\",\"max_tokens\":64,\"messages\":[{\"role\":\"user\",\"content\":\"$1\"}]}" \
  | grep -iE 'x-aegis-(cache|cost:)'; }

ask "Explain what photosynthesis is in two sentences."   # cache: miss
ask "Explain in two sentences what photosynthesis is."   # cache: semantic, $0 (93% similar)
ask "In two sentences, describe what photosynthesis is." # cache: semantic, $0 (87% similar)
```

The explanation header says it in words: *"a differently-worded version of this request was
already answered (93% similar) and checked for matching numbers, names and negations"*.

### 5c. Compression — the only honest way to show it (3 minutes)

Compression v2 only compacts when a conversation genuinely overflows the model's window, so
it cannot be shown with a short prompt. `docs/qa/2026-10-25-live/tools/demo_compression.py`
builds one that does — 161k tokens of support history against `gpt-4o-mini`'s 128k window,
with six ticket numbers planted in turns that compaction has to summarise away:

```bash
python3 docs/qa/2026-10-25-live/tools/demo_compression.py > /tmp/payload.json
curl -s -D - -o /tmp/out.json $AEGIS/chat/completions -H "authorization: Bearer $KEY" \
  -H 'content-type: application/json' -H 'x-aegis-routing-hint: passthrough' \
  --data-binary @/tmp/payload.json | grep -i '^x-aegis-compression'
jq -r '.choices[0].message.content' /tmp/out.json
```

Verified live 2026-10-27:

```
x-aegis-compression-before-tokens: 161705
x-aegis-compression-after-tokens:  74317
x-aegis-compression-tokens-saved:  87388
x-aegis-compression-ratio:         54.0%
x-aegis-compression-savings-estimate: $0.0131
```

…and the answer still lists all six ticket numbers (TKT-4471, 4498, 4512, 4530, 4555, 4571).
That is the whole claim in one screen: **46% of the tokens, none of the facts.** The routing
explanation spells out the mechanism — *"compacted 64 earlier turns into 36 quoted lines to fit
openai/gpt-4o-mini's 128000-token window"*.

Keep the payload under ~1 MB; the gateway answers `413` above its body limit.

### 5d. The `/compress` page — the version anyone can try (2 minutes)

`https://aegis.aitglobalindia.com/compress`, no account needed. It runs the **same** v2 engine
as live traffic, so what it reports is what a customer would get.

Two things to show, in this order:

1. **Run the example it ships with.** It carries terminal colour codes, a redrawn progress bar
   and a pretty-printed JSON tool result, so the **lossless** stage has real work to do — and
   its system prompt carries a timestamp and a request id, so the **cache-busting** warning
   fires. That warning is a good moment: it is the one thing on the page Aegis only *reports*
   and never silently fixes.
2. **Paste something long and pick "Qwen Max (smallest window)"**, then the **compaction**
   stage appears beneath it: how many turns were replaced, and how many verbatim quoted lines
   took their place.

   ```bash
   python3 docs/qa/2026-10-25-live/tools/demo_compression.py --page | pbcopy
   ```

   Verified live 2026-10-27: **35,603 → 23,962 tokens (32.7%), $0.0186 saved, 24 turns
   replaced by 15 quoted lines** — and all six ticket numbers still in the compacted prompt.

   **Pick that model deliberately.** The other options have 128k windows, which a conversation
   must exceed to be compacted at all — roughly half a megabyte of text. A firewall in front
   of the gateway refuses a body over about that same size, and it does so with an HTML page
   under HTTP 200, so the page can only report that something upstream ate the request. At 32k
   the paste is ~160 KB and nothing is near a limit. On a 128k model it works, but only just:
   a 519 KB paste gave 129,137 → 114,964 tokens, five kilobytes short of being refused.

Then scroll to **"What Aegis compresses"** — the eight techniques in the order the engine runs
them, each with the guarantee that bounds it. Once a preview has run, every row marks itself
`applied here` or `not needed here`, so the list and the report are the same list.

**The point to make out loud:** on a conversation that already fits, the page says *"not
needed: this conversation fits"* and explains why that is the right answer — for traffic that
fits, the cheapest thing available is the provider's own prompt cache, and rewriting the
prompt would forfeit that discount. A tool that reports a saving on every input is a tool that
is guessing. This one tells you when it did nothing.

## 6. Reliability, in one line each (2 minutes)

- A provider's failure moves the request to another provider at the same quality bar; only
  provider-side failures count toward a circuit breaker, so a customer's own bad request cannot
  take a provider out for everyone [LQ-003].
- `x-aegis-routing-hint: passthrough` is a contract: that model or an error, never a substitute
  [LQ-002].
- Every request produces a usage record and a cost, including abandoned streams.

## 7. Reading the request log on stage (4 minutes)

Dashboard → **Requests**. The page header tells the room the privacy posture before anyone
asks: *"Request logs keep metadata only, so prompt and response text is not shown here."*

**The eleven columns, left to right:**

| Column | What it shows |
|---|---|
| **Time** | `HH:MM:SS` over `Oct 27`, in your browser's time zone |
| **Project** | the team the key belongs to (only appears if the org has projects) |
| **Member** | who sent it; `-` for a shared key |
| **Requested** | what the client asked for — `AUTO`, `BALANCED`, a model name |
| **Served** | what actually answered it |
| **Routing** | the badge: `cache · exact` / `cache · semantic`, or `routed`, `policy`, `fallback`, `override`, `passthrough` — with the complexity score under it as `0.56 · Medium`, plus a `compressed` stamp when compression ran |
| **Tokens** | `in / out`, a green `cached` line, and an amber `-87,388 saved` line when compressed (hover it for *"Compressed from 161,705 tok"*) |
| **Cost** | what you were charged, with `in: $…` beneath |
| **Saved** | green, versus what the requested model would have cost |
| **Latency** | time to first token for streams, total otherwise |
| **Status** | `200`; amber for 4xx, red for 5xx |

**Click any row** and it expands in place (there is no separate page — it is an inline
dropdown). What you get, in order:

1. **A fallback banner**, only if the request fell back: *"The requested model X could not
   answer (its provider failed or was unavailable), so Y answered instead."*
2. **The complexity score card** — the headline number, e.g. `0.56` out of `1.00`, labelled
   `Medium`, on a spectrum bar marked `Simple (below 0.35)` / `Medium (0.35 – 0.70)` /
   `Complex (above 0.70)`. If the served model differs from the requested one, a line reads
   `Requested: … → Served: … (complexity)`.
3. **"Signals the classifier found:"** — the actual features behind that score, as chips like
   `raises Complex Reasoning Detected`, `floor 0.40 Tool Calling Active`,
   `raises Chained Multi-Step Instructions`, `lowers Single Short Query`. **This is the "why"
   the room will ask for.** Hover a chip for its impact.
4. **"Decision steps"** — the gateway's own numbered trace, the same sentences as
   `x-aegis-routing-explanation`: the objective, the candidates considered, the acceptance
   bar, the window check, and the compaction line when compression ran.

On a **cache hit** there is no score (cache hits are never classified), so the card instead
reads `Routing / No complexity score` with a one-line reason — and the decision steps carry
the plain-English cache sentence, e.g. *"served from Aegis's semantic cache — a
differently-worded version of this request was already answered (93% similar)"*.

**Two honest caveats, so nobody catches you out:**

- **Failed requests are mostly not in this log** (LQ-020). Only `402` budget, `429` rate
  limit, `403` region and `410` retired-model rejections are written. Validation `400`s,
  policy denials, unknown-model `404`s and provider `5xx`s are not. Do not say "you can see
  your errors here" — say "every *served* request is here, and error logging is the next
  item on the roadmap".
- The rows that *are* written for rejections show `-` for member and project and `$0.00`
  cost, so a project filter hides them.

**Filters:** project pills along the top, a member dropdown once a project is selected, and
clicking a name in *"Who sent what in this project"*. There is no date picker, no status
filter and no search — the view is the last 30 days, newest 200 requests.

## 8. Where to make the requests from

Any of these; pick by audience.

- **`curl`** — what this script uses. Best for the room, because the `x-aegis-*` headers are
  the evidence and curl puts them on screen. Use `-D -` to print them.
- **An existing OpenAI SDK** — the actual sales point. Change one line:
  `base_url="https://aegis.aitglobalindia.com/api/v1"`, keep the Aegis key as the API key,
  keep every other line of their code. Showing a five-line Python script run unchanged lands
  harder than curl with a non-technical audience.
- **An existing Anthropic SDK** — `/api/v1/messages` speaks the Anthropic shape with
  `x-api-key` and `anthropic-version`. Verified live.
- **Cline / Continue / Cursor in VS Code** — point the extension at the same base URL as an
  "OpenAI-compatible" provider with the Aegis key. Good for the agent story, but it hides the
  headers, so use it to show *work happening* and switch to curl to show *why*. Decide in
  advance: an extension that silently retries can make the live log confusing.
- The dashboard has **no playground page** — there is nowhere in the UI to type a prompt. Do
  not plan to demo from the browser alone.

Streaming works on all three providers and carries usage in the final chunk, so an extension
that streams still produces a complete, costed request-log row.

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
4. ~~The public `/compress` page~~ — **safe to demo now.** It ran the legacy compressor and
   lost four of six planted facts; since `0ed55ae` it runs the same v2 engine as live traffic
   and names each stage (LQ-051). See §5d — it is now one of the better things to show.
5. **A hard prompt with a small `max_tokens`.** A reasoning model gets
   `REASONING_ALLOWANCE_TOKENS` (4096) on top of the `max_tokens` you send, and a genuinely
   hard question can spend all of it thinking and return empty content. The cascade then
   escalates to a stronger model and you pay for both — one stage question cost $0.107 that
   way. Send `max_tokens` of 2000+ for anything hard and this does not happen.

## If something looks wrong on stage

- Re-run the request with `-H 'x-aegis-routing-hint: passthrough'`: that pins the named model
  and takes routing out of the picture.
- Every response carries `x-aegis-request-id`; the Requests page finds it, and the stored cost
  matches the header to the micro-cent [LQ-045].
