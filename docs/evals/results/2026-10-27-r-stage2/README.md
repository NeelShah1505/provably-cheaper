# Track R stage 2 finished — cache v2 in the request path

Measured on 2026-10-27 from the track R worktree at the end of stage 2.
`scripts/eval.sh cache`, with the real bge-small-en-v1.5 ONNX embedder (`models/`), on the
119-probe main set and the 50-probe blind held-out set.

## The policy results are unchanged

Every **v2** row and every v2 per-category cell is byte-identical to
`2026-10-25-cache-v2`, which is the point: stage 2 moved the policy into the request path
and changed none of it.

| set | strategy | reuse of true repeats | false-hit rate | exact | semantic | $ saved |
|---|---|---|---|---|---|---|
| main, 119 probes | legacy | 97.7% | 50.4% (60) | 35 | 68 | $0.0185 |
| main, 119 probes | v2 | 68.2% | **0.0% (0)** | 15 | 15 | $0.0128 |
| held-out, 50 probes | legacy | 95.0% | 50.0% (25) | 17 | 27 | $0.0077 |
| held-out, 50 probes | v2 | 70.0% | **0.0% (0)** | 6 | 8 | $0.0054 |

Per category, v2: context 10/10, exact 11/12, format 5/5, near-duplicate 42/42,
non-deterministic 4/4, paraphrase 15/28, personal 6/6, quality tier 6/6, time-sensitive
6/6 (main set) — the same as 2026-10-25.

### The one number that moved, and why it is not this step's

`legacy`'s "$ of false hits" reads **$0.0353** on the main set and **$0.0140** on the
held-out set, against $0.0344 and $0.0137 on 2026-10-25. That is the dollar value of the
wrong answers the *legacy* strategy serves, priced from the pricing table, and the table
changed under both runs when track Q's price corrections (migration 0027/0028 and the
seed) landed on claude-overhaul before this step. Nothing in stage 2 touches
`apps/eval`, `cache::v2::rules`, `guard`, `key` or `admission` — `git diff 5044a03..HEAD`
over those paths is empty — and every v2 figure, including every false-hit list, is
identical.

## What the eval does *not* cover

The harness drives `cache::v2` directly over in-memory storage; it never enters
`routes::pipeline_v2` or `cache::v2::engine`. Everything stage 2 added — the tier
sequence, the epoch, the admission rule against the *planned* model, the control headers,
the streaming lookup and store, the purge — is therefore pinned by tests through the real
axum router instead (`routes::pipeline_v2::tests`, 17 cache tests) and against a real
database (`security_regressions::a033_*`, `lq022_*`). Four of those tests were re-run
against a deliberately reverted condition and fail without it.
