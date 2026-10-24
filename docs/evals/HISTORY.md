# Eval history

Every recorded run, newest first. Each entry links its full result set.

## 2026-10-24 — Compression v2 (engine::compression, not yet in the request path) — `results/2026-10-24-compression-v2/`

**Eval changes in this run (applied to every strategy, so the legacy row is re-measured):**
token counting now includes tool blocks and images (audit A-049 — the old estimator made
Anthropic-shaped conversations look ~3x smaller); a JSON tool output's indentation no
longer counts as "code" (minifying JSON is lossless; the fact check was already
whitespace-insensitive for that reason); a **pressure** view at a window of about half of
what each conversation needs, because every conversation fits the 128k headline window
and a compressor that never compacts would otherwise score perfectly untested; and five
**unmarked** facts (no name, number or obligation word, four from the user, one from the
assistant), added after v2 first scored 100% retention under pressure, to probe the
limits of extractive selection. The legacy row moves slightly (34.7% vs 35.1%) because of
the added facts.

| view | strategy | fact retention | critical | unmarked | valid | code corrupted | images | token reduction | fits | replay cost (cached) |
|---|---|---|---|---|---|---|---|---|---|---|
| headline 128k | none | 100% | 100% | 100% | 100% | 0% | 100% | 0% | 100% | $4.283 |
| headline 128k | legacy | 34.7% | 33.3% | — | 41.7% | 50% | 33% | 73.4% | 100% | $7.808 |
| headline 128k | **v2** | **100%** | **100%** | **100%** | **100%** | **0%** | **100%** | 0.3% | 100% | **$4.275** |
| pressure | none | 100% | 100% | 100% | 100% | 0% | 100% | 0% | **8%** | ($4.283, does not fit) |
| pressure | legacy | 34.7% | 33.3% | 33.3% | 41.7% | 50% | 33% | 73.4% | 79% | $7.808 |
| pressure | **v2** | **93.8%** | **100%** | 70.0% | **100%** | **0%** | **100%** | 58.5% | **100%** | **$6.434** |

- When the conversation fits the routed model's window (all of them at 128k), v2 changes
  nothing but ANSI codes, progress bars and JSON whitespace, so it keeps every fact and
  the provider prompt cache (77.8% of input billed at the cache-read rate) and costs
  marginally less than not compressing. Legacy costs 82% more than not compressing.
- Under pressure, v2 is the only strategy that both fits and stays valid: 100% of requests
  fit and are provider-valid, no code or image is damaged, every constraint, decision and
  instruction survives, and 93.8% of all facts. Stride-aligned cuts keep 64% of replay
  input cacheable even while compacting.
- **Limits, honestly:** unmarked facts are the weak spot — 70% kept (the user's own words
  are kept when budget allows; the assistant-stated one is usually lost). The importance
  signals (obligation words, identifiers, names) are general, but they were written by the
  author of the generator; live traffic will differ. A lost fact is never silent in the
  sense that the state block says lines were left out, but the model cannot know which.

## 2026-10-24 — Routing v2 (engine::routing, not yet in the request path) — `results/2026-10-24-routing-v2/`

**How the configuration was chosen, and how often the test split was looked at.** The
difficulty model is fitted on the train split only (`aegis-eval fit`, ridge, LOO-CV). The
per-mode tolerances were checked on the train split with 5-fold cross-fitted difficulty
(`aegis-eval routing-tune`), which confirmed the a-priori presets (ε 0.005 / 0.02 / 0.08) on
the knee of the frontier and that the cascade saves ~10% at equal quality there. The test
split was run during development: twice before the protocol existed (iterations 1–2,
which exposed the critical-request and named-model failure modes fixed by the difficulty
floor and the ability-drop bound), then once with the frozen planner, then again after the
feedback-loop redesign that the drift ablation forced (the first loop version had no
measurable effect at all). Treat the test numbers as lightly tuned, not pristine.

**Routing** (test split, 97 items × 5 seeds):

| mode | strategy | pass rate | cost vs passthrough | routing acc. | under | over | critical downgrades |
|---|---|---|---|---|---|---|---|
| quality | legacy | 91.3% | 76.8% | 16.3% | 16.7% | 67.0% | 3.0 |
| quality | **v2** | **99.2%** | **60.6%** | 30.9% | 6.0% | 63.1% | **0** |
| balanced | legacy | 86.6% | 34.8% | 23.5% | 22.5% | 54.0% | 4.0 |
| balanced | **v2** | **97.5%** | 47.8% | **42.3%** | 12.6% | 45.2% | **0** |
| economy | legacy | 88.2% | 42.0% | 25.4% | 22.7% | 52.0% | 4.0 |
| economy | **v2** | **94.4%** | 44.2% | **52.6%** | 17.1% | 30.3% | **0** |

Passthrough: 99.4% at 100%; always-best: 99.8% at 594%.

- **Quality mode** beats legacy on every metric: +7.9 points at 21% lower cost, and
  matches passthrough quality (99.2 vs 99.4) at 61% of its cost.
- **Balanced** cuts failures from 13.4% to 2.5% of requests, but costs 37% more than
  legacy's balanced mode (47.8% vs 34.8% of passthrough). Most of the difference is a few
  hard requests legacy fails cheaply: one 220k-token analysis on a requested `gpt-5` is half
  of v2's spend on the split. Measured in failures per dollar, legacy's "savings" are mostly
  wrong answers.
- **Economy** is +6.2 points at about legacy's cost (44.2% vs 42.0%).
- **Critical requests**: zero downgrades in every mode in the normal and stream scenarios
  (legacy: 3–4). In the outage scenario, 2 critical requests whose requested Anthropic model
  is down are served below its quality — always-best and passthrough show the same 2,
  because no equivalent model is reachable — and v2 flags them `degraded`.
- **Outage** (Anthropic down + 3% transient errors): v2 holds 96.9% in balanced (legacy
  88.0%, passthrough 83.1%), fallback success 80–100%.
- **Stream** (every request streamed, so only pre-first-byte checks run): v2 97.1%
  balanced — the cascade matters little in this world (see ablations).
- Latency p50 is lower than legacy's in every mode (balanced 1.5 s vs 1.6 s); p95 is
  higher (18.6 s vs 13.2 s) because hard requests now go to slower, stronger models.

**Ablations** (balanced, `routing-ablations.md`):

| variant | normal | drift (flash-lite −0.15) | drift-5x (gpt-5-mini −0.20, 5× warm-up) |
|---|---|---|---|
| v2 | 97.5% | 96.5% | **97.1%** |
| v2, no feedback loop | 97.5% | 96.5% | 95.1% |
| v2, no cascade | 97.9% | 96.9% | 95.5% |
| v2, registry priors perturbed (σ 0.05) | 96.7%, 3.0 crit. downgrades | 95.3% | 95.5% |
| v2, perfect difficulty (upper bound) | 99.6% | 99.2% | 99.2% |
| legacy | 86.6% | 86.4% | 88.5% |

- The feedback loop recovers 2.0 of the 2.4 points a silent model regression costs, once
  there is traffic to learn from; at the eval's base volume it neither helps nor hurts.
- Difficulty estimation is the main remaining headroom: a perfect estimate would add 2.1
  points at ~22% higher cost. Held-out difficulty error: MAE 0.142, r 0.675.
- With badly wrong priors v2 still beats legacy by 10 points, but makes critical downgrades:
  registry accuracy matters most for critical traffic — the live-eval founder action
  (FA-001) and the feedback loop are the mitigations.
- The cascade is a wash in this world (failures are mostly undetectable); on the train split
  it saved ~10% at equal quality, so it stays on.

## 2026-10-24 — Baseline (legacy pillars, commit `613935d`) — `results/2026-10-24-baseline/`

Recorded before any pillar was changed.

**Routing** (test split, 97 items × 5 seeds, `balanced`, normal scenario):

| strategy | pass rate | $/request | cost vs passthrough | routing accuracy | under-routed | over-routed |
|---|---|---|---|---|---|---|
| always-best | 99.8% | $0.08626 | 594% | 0.0% | 1.0% | 99.0% |
| passthrough | 99.4% | $0.01452 | 100% | 2.1% | 3.1% | 94.8% |
| legacy | 86.6% | $0.00505 | 34.8% | 23.5% | 22.5% | 54.0% |

Legacy saves 65% versus passthrough but gives away 12.8 points of pass rate: hard
requests without trigger keywords go to nano/flash-lite models ("Is 2^61−1 prime? Prove
it.", a warfarin-dosing question, a JWT security audit), while an `auto` summary was sent to
a $10/$50-per-Mtok model at 190× the cost of an adequate one. The bandit's forced
exploration spreads traffic across a dozen cheap models.

**Caching** (119 cases, bge-small embeddings): hit rate 97.7% on must-hit probes, but a
**50.4% false-hit rate** — 60 wrong answers, including 36 of 42 near-duplicate traps, 4/4
personal requests across users, 6/6 time-sensitive questions, and 7/10 different-context
requests (another document, image, contract).

**Compression** (24 conversations): 73% token reduction, but **35.1% fact retention**,
**41.7% of requests provider-valid**, 50% of code blocks corrupted, 67% of images dropped —
and once provider prompt caching is priced in, **87% more expensive than not compressing**
($7.26 vs $3.88 over the replay), because rewriting the prompt prefix every turn forfeits
the provider's cache discount.
