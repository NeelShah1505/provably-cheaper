# Demo briefing — the whole product, in and out

Written for the founder, to be studied before presenting to the quorum. `10-demo-script.md`
is the timed walkthrough; **this** document is the background that lets you answer anything
asked afterwards.

Everything stated here was either read out of the code on this branch or measured against
the live deployment on 2026-10-27. Where a number came from a live call, the header or
explanation that produced it is quoted, so you can reproduce it on stage.

Build live: `152f63a`. Site: https://aegis.aitglobalindia.com.

---

## 0. Are we good to go?

Yes, with four things you should know before you walk in.

| | |
|---|---|
| **Live and verified** | All three pillars serve real traffic. Prices match the providers' own sheets on 59 of 59 catalogue rows. Agents work on all three providers, both API shapes, streamed and not. |
| **Caveat 1** | **PII redaction is off until you turn it on.** It is a policy, not a default. Apply the preset before the demo or the redaction step will look broken. |
| ~~Caveat 2~~ | **Resolved.** The public `/compress` page ran the old compressor and lost facts; since `0ed55ae` it runs the same v2 engine as live traffic and names each stage (LQ-051). It is now worth demoing — §4a. |
| **Caveat 3** | **Failed requests are mostly absent from the request log** (LQ-020). Say "every served request is here"; do not promise error visibility. |
| **Caveat 4** | **Send `max_tokens` ≥ 2000 for hard prompts.** Reasoning models get 4096 tokens of thinking room on top of your `max_tokens`; a hard question on a small budget can spend it all thinking, return empty, and trigger a paid escalation. |

Avoid the four provider-retired models (FA-019). Everything else on the key answers.

---

## 1. The product in one paragraph

Aegis is one endpoint that stands in front of OpenAI, Anthropic and Google. A customer
changes one line — the base URL — and keeps their SDK, their code and their request shape.
In return Aegis does three things they cannot do themselves: it sends each request to the
cheapest model that will still do the job (**routing**), it refuses to pay twice for the same
answer (**caching**), and it fits long conversations into the window without losing the facts
(**compression**). Around that sit the controls a finance or security team needs: budgets that
cannot be overshot, policies that pin or forbid models, PII stripped before it leaves the
building, and a per-request receipt that explains every decision in words. The business model
is a plan fee plus a share of *measured* savings — which is why every number in the product
is computed against what the customer actually asked for, not against a list price we chose.

---

## 2. Pillar 1 — Smart routing

### What it decides

For every request: which model answers, and why. The answer is always visible in
`x-aegis-routing-explanation`.

### Step 1: classification

A **heuristic** classifier (not a model call — it adds no latency and no cost) reads the
request and produces two things:

- a **task label**: `chat`, `factual_qa`, `summarization`, `coding`, `math` and others
- a **difficulty score** from 0.00 to 1.00, with a confidence band (`± 0.15`)

The signals it uses are exactly what the dashboard shows you in the expanded request row:

| Signal | Effect |
|---|---|
| Tool calling requested | **floors** the score at 0.40 |
| Asks for analysis or reasoning | raises |
| Code generation / refactor intent | raises |
| Fenced code block present | raises |
| Explanatory / comparison query | raises |
| Chained multi-step instructions | raises |
| Extensive input context (>1.5k tokens) | raises |
| Deep conversation history (>8 turns) | raises |
| Single short query | lowers |
| Mechanical / low-complexity vocabulary | lowers |

Bands: **Simple** below 0.35, **Medium** 0.35–0.70, **Complex** above 0.70.

> Why heuristics and not a classifier model? Because a model call to decide a model call
> costs money and adds a round trip on every single request. If someone asks, that is the
> answer — and the eval harness is how we know the heuristics are good enough.

### Step 2: the acceptance bar

This is the idea worth explaining slowly, because it is the whole product.

For each candidate model Aegis predicts the probability that its answer would be **accepted**
for this task at this difficulty. The chosen objective sets a **bar**. Aegis then picks the
**cheapest** model whose predicted acceptance clears the bar.

So the objective does not pick a model. It picks a *bar*. Measured live on one prompt
(`task coding, difficulty 0.56 ± 0.15` in all three cases):

| Mode | Bar | Chosen | Cost | Saved |
|---|---|---|---|---|
| `economy` | 0.904 | `anthropic/claude-haiku-5-5` | $0.0025 | $0.2479 |
| `balanced` | 0.964 | `anthropic/claude-sonnet-4-6` | $0.0136 | $0.0318 |
| `quality` | 0.979 | `openai/gpt-5.1` | $0.0090 | $0.0363 |

The five selectable modes are ordinary `model` values: `auto`, `balanced`, `economy`,
`quality`, `speed`. `speed` optimises for latency and chose `openai/gpt-4o-mini` on a trivial
prompt where the others chose Haiku.

### Step 3: the window check

Before dispatch, Aegis checks the conversation fits the chosen model's context window, minus
the caller's output allowance and a safety margin (2% of the window, at least 256 tokens). If
it does not fit, Aegis **prefers re-planning to a model with a bigger window** over compacting
the conversation. Only when no such model is available does compression run. The explanation
says which happened — either *"fits …'s 1000000-token window; sent unchanged"* or *"the
conversation (~N tokens) does not fit X's window; re-planned to Y rather than compacting it"*.

### Step 4: the cascade

Some plans include an escalation: *"cascade: escalates to `google/gemini-3.8-flash` when an
output check fails"*. If the cheap model returns something that fails a check (notably an
empty answer), the stronger model is tried and **both attempts are billed** — the request log
and the cost header reflect the true total. This is honest, but it is why a hard prompt with a
small `max_tokens` can cost ten cents: see Caveat 4.

### The guarantees to quote

- **A named model is a quality floor, not a suggestion.** A hard prompt is never quietly
  dropped to a cheap model.
- **`x-aegis-routing-hint: passthrough` is a contract**: that model answers or you get an
  error — never a substitute.
- **A substitution forced by an outage claims no savings and charges no fee.** The baseline is
  always the model the customer asked for, named in `x-aegis-requested-model`.
- **Only provider-side failures open a circuit breaker**, so one customer's malformed request
  cannot take a provider offline for everyone else (LQ-003).

### The kill switch

`AEGIS_ROUTING_STRATEGY` = `v2` (default) | `legacy` | `shadow` | `ab:<0-100>`. Set the GitLab
variable `PROD_AEGIS_ROUTING_STRATEGY=legacy` and re-deploy to put the previous router back
with no code change (D-021). `x-aegis-routing-strategy` on every response says which is live.

---

## 3. Pillar 2 — Caching

### The tiers, in lookup order

1. **L1** — in-process, in the gateway's own memory. Fastest; not even a Redis round trip.
2. **Redis** — shared across gateway instances.
3. **Durable Postgres** — survives restarts.
4. **Semantic** — Qdrant vector search over embeddings, for *differently worded* questions.

Tiers 1–3 are the **exact** tier: same request, same answer. Tier 4 is the interesting one.

### The exact fingerprint (v2)

Length-prefixed and covers **every** content part, images, tool blocks, the tool list,
`tool_choice` and `response_format` — plus `org_id`. Length-prefixing matters: without it,
two different conversations could concatenate to the same string. Including `org_id` is why
one tenant can never read another's cached answer even given a byte-identical prompt.

### The semantic tier

- Matches on the embedding of the **last question**.
- Similarity threshold is **adaptive by task domain**, because the cost of a wrong match
  differs by domain:

  | Domain | Threshold | Why |
  |---|---|---|
  | Code | 0.96 | one changed variable changes the program |
  | Reasoning | 0.92 | high precision needed |
  | Language / General | 0.82–0.88 | natural paraphrasing should match |

- Similarity is **necessary but not sufficient**. A candidate must also pass `admits`: same
  embedding model, same requested model, same sampling parameters, inside the sliding TTL, and
  **not from this very conversation**. A rejected match is a miss, never an error.
- A hit **refreshes the entry's TTL**, so popular answers stay warm.
- The explanation says it in words: *"a differently-worded version of this request was already
  answered (93% similar) and checked for matching numbers, names and negations."*
- **Tool traffic never uses this tier** (LQ-047, fixed in release 2c). An embedding of the last
  question cannot see a tool definition, a model's tool call or a tool's result, so matching on
  it was unsound. This was a real bug found in live testing.
- **Zero-retention organisations are never cached at all** — the lookup returns immediately.

### Every value of `x-aegis-cache`

| Value | Meaning |
|---|---|
| `miss` | nothing matched; the provider answered |
| `exact` | byte-identical request already answered → **$0** |
| `semantic` | close paraphrase already answered → **$0** |
| `skipped` | Aegis decided this request *must not* be cached — e.g. a time-sensitive question ("what is today's date?") |
| `bypass` | the caller forced a fresh answer with `cache-control: no-store` or `x-aegis-cache: bypass` |

The `skipped` case is the one that wins trust: it shows the cache is not a blunt instrument.

---

## 4. Pillar 3 — Context compression

### When it runs

Only when the conversation does **not** fit the model's window after the output allowance and
safety margin are set aside. If it fits, the prompt reaches the provider unchanged and **no
compression saving is claimed**. This is why you cannot demo compression with a short prompt,
and why the demo needs `demo_compression.py`.

A **lossless pass** always runs regardless: whitespace trimming, duplicate block referencing,
JSON minification, and trimming stale tool outputs (terminal escape codes, JSON whitespace).

### What it does when it must compact

Leading system turns and the first user turn are **pinned** (the head). Later system turns are
pinned too. The *middle* of the conversation is compacted into quoted lines that preserve the
facts; the recent tail is kept intact.

### Measured, live, on 2026-10-27

161k tokens of support history against `gpt-4o-mini`'s 128k window, with six ticket numbers
planted in turns that compaction had to summarise away:

```
x-aegis-compression-before-tokens: 161705
x-aegis-compression-after-tokens:  74317
x-aegis-compression-tokens-saved:  87388
x-aegis-compression-ratio:         54.0%
x-aegis-compression-savings-estimate: $0.0131
```

Explanation: *"compacted 64 earlier turns into 36 quoted lines to fit openai/gpt-4o-mini's
128000-token window (~197859 → ~110471 tokens, estimated)"*.

The model was then asked to list every ticket number in the conversation. It returned **all
six**. That is the claim: **46% of the tokens, none of the facts.**

Offline, on the measured eval set, compression v2 keeps **93.8%** of planted facts and every
critical one, against legacy's **34.7%** (`docs/evals/HISTORY.md`).

### Where you can see compressed tokens

This is a question you asked, and the answer has three parts:

1. **The request log's `Compressed` column** (added `0ed55ae`) — an amber `-87.4k` with
   `161.7k → 74.3k` beneath it, and the exact figures on hover. A `-` when nothing was
   compressed, which is most rows. This is the one to point at on stage.
2. **Response headers** — the four shown above, plus
   `x-aegis-compression-savings-estimate`. Set only when tokens were actually saved. These are
   the complete, exact numbers. Same four on the Anthropic surface.
3. **The expanded row, Decision steps** — the compaction sentence quoted above, plus a
   `compressed` stamp in the Routing column.
4. **The `/compress` page** — before, after, and each stage's own contribution, for any
   conversation you paste. See §4a.

The `/api/requests` response still carries only `tokens_saved_by_compression`; the column
derives "before" as `input_tokens + tokens_saved_by_compression`. The Savings page shows
compression as **money only** ("From compression — tokens removed before the request was
sent"), never as tokens or a ratio.

### 4a. The `/compress` page

Public, no account needed, and since `0ed55ae` it runs the **same v2 engine as live traffic**
(it previously ran the legacy compressor and lost facts — LQ-051). It reports the two stages
apart, which is the part worth explaining:

- **Lossless** — what every request gets, whether it fits or not.
- **Compaction** — only when it will not fit, with the turns replaced and the number of
  verbatim quoted lines that took their place.

On a conversation that fits it says *"not needed: this conversation fits"* and explains why
that is correct rather than disappointing. The **"What Aegis compresses"** section below lists
every technique in the order the engine runs them, each with the guarantee that bounds it, and
after a run each row marks itself `applied here` or `not needed here`.

Use it for the argument that a tool reporting a saving on every input is guessing.

---

## 5. PII redaction (the DLP shield)

### How to turn it on

Policies page → preset **"Enterprise PII & Privacy Shield"** (badge *DLP Guard*). It is a rule
with an empty condition and the action `redact_pii: true`, so it applies to all traffic.
**It is off by default** — verified live: with no policy, an email echoes back verbatim.

### What it detects

Sixteen compiled rules over twelve typed classes, each replaced with a typed token:

`[REDACTED:AADHAAR]` · `[REDACTED:PAN]` · `[REDACTED:PASSPORT]` · `[REDACTED:SSN]` ·
`[REDACTED:PHONE]` · `[REDACTED:EMAIL]` · `[REDACTED:CARD]` · `[REDACTED:CVV]` ·
`[REDACTED:DL]` · `[REDACTED:VOTER_ID]` · `[REDACTED:IFSC]`

plus a bare `[REDACTED]` for credential shapes: **JWTs**, **AWS access key ids**, **GitHub
personal access tokens** and **Slack tokens**.

The Indian identifiers (Aadhaar, PAN, Voter ID, IFSC, DL) are the point for a DPDP
conversation — this is not a US-centric detector list bolted onto an Indian product.

### Where it runs

**Before every cache tier, and again after compression.** Both matter:

- Before the cache, so a redacted prompt is what gets fingerprinted and stored — an answer
  cached before the policy existed is not served after it.
- After compression, so text that compaction moved or re-quoted is re-checked.

Coverage: plain text, multi-part content, system prompts, tool results,
`tool_calls[].function.arguments` on the OpenAI surface, Anthropic `tool_use.input` after
normalisation, and `/v1/embeddings` input. Verified live on every one of those paths.

### The honest limit (LQ-025)

The detectors are **pattern-based**: they find structured identifiers. They do **not** find a
password written in prose, an internal hostname or URL, digits spaced out or in non-ASCII
numerals, or a value base64-encoded first. Hardening is written and under review on a separate
track, not in this release.

Say it plainly if asked: *Aegis removes identifiers it can recognise. It is not a substitute
for a policy of not pasting secrets into prompts.* Overclaiming here is how a security review
becomes a legal problem.

### Separately: secrets never reach the logs

A different layer (`telemetry.rs`) redacts secrets from log output, and the gateway runs a
**self-check at startup** asserting that redaction works before it serves any traffic. If
redaction were broken, the process halts rather than quietly writing secrets to a log sink.
That is why `RUST_LOG=debug` is safe in production.

---

## 6. Policies and budgets

### Policies

Rules with a condition and an action. The presets in the UI are the demo:

| Preset | What it does |
|---|---|
| **Enterprise PII & Privacy Shield** | `redact_pii` on all traffic |
| **Never downgrade complex work** | requests classified `complex` go to the model asked for; simple and medium still route for cost |
| **Send simple requests to economy models** | tier-forces the cheap end |

Actions available: `passthrough`, `tier`, `pin`, `deny`, `redact_pii`.

The two to show: a **deny** rule answers `403 model_not_allowed` **with no upstream call** —
nothing is spent — and a **pin** serves exactly the pinned model. In the request log both
appear with the Routing badge `policy`, and the expanded row says *"An organisation or project
policy decided the model for this request, so it was not scored for complexity."*

### Budgets

The important property: **the cap cannot be overshot.** Aegis computes the request's
*projected* cost and refuses with `402 budget_exceeded` **before any provider is called**. It
is a reservation, not an after-the-fact check — which is what makes it safe under concurrency.
The test that pins this fires many concurrent requests at a nearly-exhausted cap and requires
final spend to stay under the limit.

Routing is also **budget-aware**: when a hard cap is close, remaining headroom steers the
router toward cheaper models rather than simply failing. The `402` rows *are* written to the
request log (they are one of the four rejection types that are).

---

## 7. Where the prices come from

A question the quorum will ask, because the entire business model rests on it.

- **Nothing is fetched from providers at runtime.** There is no live price API call. Prices
  live in the `model_pricing` catalogue in Postgres, seeded and corrected by migrations
  (`0027_correct_gemini_prices.sql`, `0028_correct_provider_prices_2026_10_25.sql`,
  `0031_seed_only_model_prices.sql` and others).
- **The source of truth for those migrations is a dated snapshot** read by hand from the
  providers' own public pricing pages: `docs/pricing/official-prices-2026-10-25.json` and its
  `.md` twin, which records the source URL and the date read for every row.
- **The QA harness recomputes every cost from that snapshot**, never from the gateway's own
  catalogue — so the check is independent of the thing being checked. Result: all **59 of 59**
  catalogue rows match the official sheets, and billed cost equalled usage × official price on
  **18 of 18** live calls across all three providers, provider-side cache reads included.
- **Money is integer micro-cents** (1 USD = 1,000,000). A float never touches a stored
  monetary value. This is why the stored cost matches the header to the micro-cent.
- **Price aliases**: some ids are *priced as* another model (e.g. `google/gemini-pro-latest`
  is billed as `google/gemini-3.1-pro-preview`) while still being sent upstream as requested.
  Separately, *dispatch* aliases change which model actually serves (`claude-3-5-sonnet` →
  `anthropic/claude-sonnet-4-5`).

**The honest caveat:** prices are a dated snapshot, so they drift when a provider changes its
sheet. The answer to "how do you keep up?" is that re-auditing against the published pages is
a routine with a documented record, not that it is automatic. Do not claim a live feed.

### How a cost is computed

Input tokens × input rate + output tokens × output rate, with cached-read and reasoning
tokens priced at their own rates where the provider has them. The baseline is the same
arithmetic for the model the customer **asked for**. Savings = baseline − actual, split in the
headers into `routing`, `cache` and `compression` so the three pillars are separately
attributable — which is what makes a savings-share invoice auditable.

---

## 8. DPDP Act 2023 and GDPR

There is a full compliance pack in `docs/compliance/`: `security-whitepaper.md`,
`subprocessors.md`, `dpa-template.md` (GDPR Art. 28), `data-flow.md`, `soc2-readiness.md`.

Its framing is the one to adopt on stage, because it is the credible one:

> **Status: pre-certification.** Aegis holds no third-party audit attestation today. This pack
> describes controls that are **implemented and tested in code**, and separates them explicitly
> from controls that are **designed but unproven**.

### The three claims that are implemented

**1. Prompts and completions are not stored by default.**
`zero_retention` defaults **on** for every organisation. Content capture is a separate opt-in
flag. Usage records carry token counts, costs and routing decisions — never message content.
The dashboard states this on the Requests page itself: *"Request logs keep metadata only."*
Settings → **Data handling** shows both flags, deliberately **read-only** in the UI, because
toggling them invalidates the cache and must be audited; changing them is a support action or
`PATCH /api/org`. The semantic cache is the one place content is retained, and only when the
customer enables it.

**2. One customer cannot see another's data.**
Enforced structurally, not by convention. Every tenant-scoped query takes an `org_id` and
includes it in the `WHERE` clause. A test **reads the repository's own source** and fails if a
tenant query is added without one. A second suite attempts real cross-tenant reads against a
live database and requires them to fail. Cache keys, embedding credentials, vector collections
and log lines are all org-scoped too.

**3. Provider credentials cannot be read back — by anyone, including us.**
AES-256-GCM under a key derived per tenant via HKDF. The ciphertext column is marked
non-serialisable so it cannot leak through an API response even by accident; the API returns a
four-character hint and nothing else. Losing `AEGIS_MASTER_KEY` makes every stored credential
permanently unreadable — that is the intended property, not a limitation.

### What maps to which obligation

| Obligation | What Aegis provides |
|---|---|
| Data minimisation (GDPR Art. 5, DPDP s.6) | zero-retention by default; metadata-only logs |
| Purpose limitation on third-country transfer | PII stripped before the payload leaves for a provider; typed Indian identifiers covered |
| Processor obligations (GDPR Art. 28) | `dpa-template.md` |
| Subprocessor disclosure | `subprocessors.md` — every third party that can touch customer data |
| Security of processing (Art. 32 / DPDP s.8) | per-tenant encryption, tenant isolation tests, startup redaction self-check |
| Records of processing / auditability | audit log; per-request receipts with cost and decision trace |
| DPIA input | `data-flow.md` — what data exists, where it goes, how long it lives |

### What we explicitly do not claim

No SOC 2, ISO 27001 or HIPAA attestation. No penetration test has been performed. No incident
response drill has been run (runbooks exist; the drills have not happened). Backups have never
been restored — the restore runbook is written and scripted but the drill is pending. There is
no automated DSAR/erasure endpoint; retention is answered against the cache's own records.

**Anyone who needs an attestation today should not buy yet** — and saying so is worth more in
an enterprise room than a claim you cannot support.

---

## 9. The request log, click by click

See §7 of `10-demo-script.md` for the on-stage version. The essentials:

**Eleven columns:** Time · Project · Member · Requested · Served · Routing · Tokens · Cost ·
Saved · Latency · Status.

**Clicking a row expands it in place** — there is no separate detail page. (An API endpoint
`GET /api/requests/{id}` exists but the dashboard does not use it; everything in the dropdown
comes from data already loaded with the list.) In order you get:

1. a **fallback banner**, only if it fell back
2. the **complexity score card** — the number out of 1.00, its band, and a spectrum bar marked
   at 0.35 and 0.70; plus `Requested: … → Served: … (complexity)` when they differ
3. **"Signals the classifier found:"** — the actual features behind the score, as chips
   (`floor 0.40 Tool Calling Active`, `raises Complex Reasoning Detected`, …). **This is the
   "why" the room will ask for.**
4. **"Decision steps"** — the gateway's own numbered trace: objective, candidates considered,
   the acceptance bar, the window check, the compaction line.

On a **cache hit** there is no score — cache hits are never classified — so the card reads
`Routing / No complexity score` and the decision steps carry the plain-English cache sentence
instead.

**Filters:** project pills, a member dropdown once a project is selected, and clicking a name
in "Who sent what in this project". No date picker, no status filter, no search, no
pagination: the view is the last 30 days, newest 200.

---

## 10. Where to make the requests from

| Surface | Use it for | Caveat |
|---|---|---|
| **`curl -D -`** | the evidence — the `x-aegis-*` headers *are* the proof | looks technical |
| **An existing OpenAI SDK** | the actual sales point: change `base_url`, keep every other line | hides headers |
| **An existing Anthropic SDK** | `/api/v1/messages`, with `x-api-key` + `anthropic-version` | verified live |
| **Cline / Continue / Cursor** | the agent story — real work happening | hides headers; silent retries can confuse the live log |

Recommendation: **curl for the three pillars, an SDK snippet for the one-line-change pitch,
and an IDE extension only if you want the agent narrative.** Then switch back to curl to show
*why* each request went where it went.

The dashboard has **no playground page** — there is nowhere in the UI to type a prompt. Do not
plan to demo from the browser alone.

Streaming works on all three providers and carries usage in the final chunk, so an extension
that streams still produces a complete, costed request-log row.

---

## 11. Header reference

Every one of these was observed live on 2026-10-27.

| Header | Example | Meaning |
|---|---|---|
| `x-aegis-request-id` | `930777f5-…` | finds the row in the Requests page |
| `x-aegis-requested-model` | `auto` | what the client asked for — the savings baseline |
| `x-aegis-model` | `anthropic/claude-haiku-5-5` | what actually answered |
| `x-aegis-routing-strategy` | `v2` | which router is live |
| `x-aegis-routing` | `complexity` | the reason class |
| `x-aegis-routing-explanation` | *(a sentence)* | the full why, in words |
| `x-aegis-cache` | `miss` / `exact` / `semantic` / `skipped` / `bypass` | cache outcome |
| `x-aegis-cost` | `$0.000006` | what you were charged |
| `x-aegis-cost-input` / `-output` | `$0.000002` | split |
| `x-aegis-baseline-cost` | `$0.000560` | the requested model's cost |
| `x-aegis-savings` | `$0.000554` | baseline − actual |
| `x-aegis-savings-routing` / `-cache` / `-compression` | `$0.000554` | attributed per pillar |
| `x-aegis-tokens-input` / `-output` | `21` / `7` | usage |
| `x-aegis-latency` | `3581ms (overhead: 2214ms)` | total, and Aegis's own share |
| `x-aegis-compression-before-tokens` | `161705` | only when compression ran |
| `x-aegis-compression-after-tokens` | `74317` | " |
| `x-aegis-compression-tokens-saved` | `87388` | " |
| `x-aegis-compression-ratio` | `54.0%` | " |
| `x-aegis-compression-savings-estimate` | `$0.0131` | " |

Note `x-aegis-latency` exposes Aegis's own overhead honestly. On a cache hit it is
near-nothing; on a routed miss the overhead shown above is classification plus dispatch.

---

## 12. Hard questions, honest answers

**"How do I know the baseline isn't inflated?"**
The baseline is the model the customer asked for, named in `x-aegis-requested-model` on every
response. A substitution forced by an outage claims no savings at all.

**"What if routing sends my hard work to a cheap model?"**
It does not: a named model is a quality floor, `passthrough` is a contract, and the acceptance
bar is published in the explanation. Apply the "Never downgrade complex work" policy if you
want it belt-and-braces.

**"Is the cache going to give me a stale answer?"**
A time-sensitive question is not cached at all (`cache=skipped`). A paraphrase match must clear
a domain-specific similarity threshold *and* match the model, sampling parameters and embedding
model, and must not come from the same conversation. And `no-store` always forces a fresh call.

**"Does compression lose information?"**
It keeps 93.8% of planted facts on the measured set and every critical one. Live, a 54%
reduction kept all six planted ticket numbers. It only runs when the conversation would not
otherwise fit, and no saving is claimed when nothing was compressed.

**"Where do the prices come from?"**
A dated snapshot read from the providers' own pages, with source URLs; re-audited as a routine.
Not a live feed — and all 59 catalogue rows currently match.

**"Are you GDPR/DPDP compliant?"**
We are pre-certification with no attestation. Here are the controls implemented and tested in
code, here is the gap list, here is the DPA. (Then hand over `docs/compliance/`.)

**"Can I see my failed requests?"**
Not yet, beyond budget, rate-limit, region and retired-model rejections. It is the next item
on the roadmap (LQ-020, wave 4).

**"What happens if your router misbehaves in production?"**
One GitLab variable and a re-deploy puts the previous router back, with no code change.

---

## 13. Still open (say these before you are asked)

| Gap | Effect |
|---|---|
| LQ-020 | 4xx/5xx mostly absent from the request log and analytics |
| LQ-025 | PII detectors find structured identifiers only; free-form secrets are not detected |
| LQ-044 | cost header shows 4 decimals above $0.01 (cosmetic; stored cost is exact) |
| FA-001 | routing quality is measured against a simulated world, not live providers |
| D-023 | Gemini 2.5 404-vs-410 scope — founder decision |

And the founder actions that are yours alone: **FA-019** trim the four retired models from the
test key, **FA-020** rotate the QA credentials shared for testing, **FA-021** follow up on the
keys published in git history, **FA-022** revoke the tokens embedded in this machine's git
remote URLs.
