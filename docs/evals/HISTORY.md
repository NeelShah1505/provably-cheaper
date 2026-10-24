# Eval history

Every recorded run, newest first. Each entry links its full result set.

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
