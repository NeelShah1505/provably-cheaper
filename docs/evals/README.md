# Aegis evaluation harness

One command proves how the three core pillars — **routing, caching, compression** —
perform, old versus new, on committed datasets:

```bash
scripts/eval.sh                 # all three pillars, writes docs/evals/results/latest/
scripts/eval.sh routing         # one pillar
```

The harness (`apps/eval`) is a separate crate that links the gateway as a library and
drives the **real engine code**, not a re-implementation. Nothing calls a provider, needs a
key, or costs money. Results are deterministic: the same code and data give the same
numbers on any machine.

## What each eval measures

### Routing — `datasets/routing/*.jsonl` (198 requests)

Realistic B2B gateway traffic across 12 task types (chat, factual Q&A, extraction,
classification, summarisation, translation, rewriting, creative, coding, maths,
reasoning, agentic tool loops), plus vision and long-context (up to 300k tokens) requests
and 40 adversarial items written to break naive routers (short-but-hard, long-but-easy,
keyword traps, multilingual, "continue" after a hard failure). Each item is labelled
with a latent difficulty, its required capabilities, whether it is critical, and the
model the client requested (concrete model names as IDEs send them, or `auto`).

Protocol, identical for every strategy:

1. **Warm-up** on the train split (101 items) with feedback, so anything that learns gets
   the same history.
2. **Measure** on the held-out test split (97 items), feedback continuing online.
3. **5 seeds**, mean ± standard deviation reported.
4. Two scenarios: `normal`, and `outage` (Anthropic fully down plus a 3% transient error
   rate on every call).
5. Three objectives: `quality`, `balanced`, `economy`.

Metrics: pass rate (share answered acceptably), quality retention vs. always-best,
cost per request, cost vs. always-best and vs. passthrough, p50/p95 latency, **routing
accuracy** (final model acceptable *and* not more than 1.5× the cost of the cheapest
acceptable model), under-routing (quality given away), over-routing (money wasted),
escalation rate, fallback success, critical-task downgrades.

Reference strategies: `always-best` (the strongest model for everything — the most
expensive way to buy quality), `passthrough` (exactly the requested model — the
customer's status quo and the savings-share billing baseline), `legacy` (the router on
commit `613935d`), and the new router.

**The simulated provider.** Real model calls are replaced by a committed world model
(`world/models.json`): every model has a latent skill per task type, and an item of
difficulty *d* is answered acceptably with probability σ((skill − d) / 0.05), with a
long-context penalty and a seeded per-(model, task) deviation the router never sees. A
failed answer takes a concrete *shape* — refusal, truncation, broken JSON, malformed tool
call, wrong language, or plausible-but-wrong — so strategies with an output quality check
run their **real checker** on a synthesized response. Every strategy facing the same model
on the same item gets the same random draw (common random numbers), so comparisons are not
luck.

### Caching — `datasets/cache.jsonl` (119 cases)

Each case stores a *seed* request and then sends a *probe*. Probes that **must hit**:
exact repeats, paraphrases, generic questions from a different user, an answer produced by
a stronger model serving a weaker-mode caller. Probes that **must miss**: 42 near-duplicates
with a different meaning (`5 USD→EUR` vs `5 EUR→USD`, `15% of 200` vs `15% of 300`,
ibuprofen vs acetaminophen, enable vs disable 2FA), different context (another document,
image, contract, tool output, preceding turns), another user's personal request, a cheaper
or degraded-fallback answer served to a caller who asked for quality, time-sensitive
questions, and non-deterministic creative requests. All seeds share one org namespace, so
matching the *wrong* case's entry also counts as a false hit.

Embeddings: the real **bge-small-en-v1.5** (384-d) running in-process through ONNX
Runtime, the gateway's own `OnnxEmbedder`. (Production's default remote embedder cannot
run offline; thresholds behave similarly but not identically across embedding models.)

Metrics: hit rate on must-hit probes, **false-hit rate** (wrong answers served / probes),
hits by layer, cost saved by correct hits, and the cost "saved" by serving wrong answers.

### Compression — generated conversations (24)

Four scenario families (product planning, a coding agent with tool loops, a support
case with a screenshot, document analysis with large pasted reports), each in **two wire
shapes** (OpenAI `tool` messages and Anthropic `tool_use`/`tool_result` blocks, exactly as
the gateway normalises them) and three lengths. Facts — constraints, decisions,
instructions, identifiers, plain facts — are planted early and mid-conversation, phrased
both explicitly and casually, in user, assistant and tool messages.

Metrics: **fact retention** (evidence must survive, whitespace-insensitively, so lossless
minification is not penalised), critical retention (constraints + decisions +
instructions), **valid requests** (would a provider accept it: tool calls paired with their
results, user-first), code corruption (indented code lines byte-identical), image
retention, token reduction, fit within 200k / 128k / 32k windows, and a **turn-by-turn
replay** pricing every turn with provider prompt caching (cache read 0.1×, write 1.25×,
1,024-token minimum), which is what compression actually costs or saves in production.

## What this does and does not prove

**Proves:** that routing *decisions* match the stated objective given a model-quality
belief; that cache keys and admission rules never serve the wrong answer on these traps;
that compression keeps every planted fact, produces provider-valid requests, and what it
does to cost once provider caching is counted — all deterministically, on the real code.

**Does not prove:** real answer quality from real models. The world model's skill values
are documented assumptions consistent with each provider's published positioning, not
measurements, and the router's priors come from the same public knowledge — so the routing
eval measures the decision mechanism, classifier and policy logic, not the accuracy of the
priors. The harness has a `--live` hook for running the same datasets against real
providers once keys exist (`docs/founder-actions.md` FA-001), and the gateway's feedback
loop is designed to correct the priors from production outcomes.

**Known biases:** the author of the datasets also wrote the new pillars. Mitigations: a
held-out test split for routing, adversarial items written specifically against keyword
heuristics, cache traps chosen as the standard semantic-cache failure modes from published
work, and the baseline results committed *before* any pillar was rebuilt
(`results/2026-10-24-baseline/`).

## Files

| Path | What |
|------|------|
| `datasets/routing/*.jsonl` | Routing items (authoring format documented in `apps/eval/src/routing/dataset.rs`) |
| `datasets/cache.jsonl` | Cache seed/probe cases |
| `world/models.json` | Simulator ground truth (never read by the gateway) |
| `results/<date>-<label>/` | Committed result sets: `routing/cache/compression.{json,md}` |
| `HISTORY.md` | Every recorded run, newest first, with what changed |
