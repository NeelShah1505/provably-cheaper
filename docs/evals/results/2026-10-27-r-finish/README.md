# Track R, round-4 verification — 2026-10-27

The three pillar evals re-run **on the merged tree**: track R's branch with
claude-overhaul `78539c3` (the whole track X merge, plus the three released fixes on top of
it) merged in, and the round-4 review findings fixed. The stage-1 and stage-2 numbers in
`../2026-10-27-r-stage1/` and `../2026-10-27-r-stage2/` were measured before that merge, so
these supersede them as the figures that describe what the lead will integrate.

Commands, from the worktree root:

```
bash scripts/eval.sh routing     --out <scratch>/routing
bash scripts/eval.sh compression --out <scratch>/compression
bash scripts/eval.sh cache       --out <scratch>/cache     # needs ./models
```

## Routing — v2 unmoved, two cells of drift

`routing.md` against `../2026-10-27-r-stage1/routing.md`: 34 of 36 cells byte-identical.
The two that moved are both v2 and both within the run's own confidence interval:

| cell | $/req before | $/req after | routing acc. before | after |
|---|---|---|---|---|
| v2 / economy / outage | $0.00581 | $0.00586 | 52.2% | 52.2% |
| v2 / balanced / stream | $0.00595 | $0.00594 | 54.2% | 54.6% |

Pass rate, quality-vs-best, p50/p95, under/over-spend and **critical downgrades (0.0 on
every v2 cell)** are unchanged everywhere. Both cells are explained by the two round-4
changes that touch selection at all: the regret observation now lands on the asking
organisation's scope only (`feedback::record_served`), so the blended prior for a re-asked
model is very slightly weaker, and the named-model passthrough's fallbacks are now
cross-provider, which is an outage-scenario change by construction.

The pillar regression the stage-1 README recorded against the release-2a baseline
(`routing-release2a-baseline.md`: +1.0% to +1.6% cost per request, -2.1 to -3.1 pp routing
accuracy, pass rate unchanged in all nine cells) is **unchanged by this round** — it is
neither worse nor fixed here, and it still wants a founder sign-off before the demo.

## Compression — v2 unmoved, the legacy arm materially better

`compression.md`: both v2 rows byte-identical. The `legacy` row improved, which is the
merge rather than this track: `bc356a3` (truncation keeps a user turn that carries an
image) and `7be9b96` (a truncated window begins on a user turn) land on the legacy
compressor, the one compression v2 replaced on the v2 path.

| headline, `legacy` | before | after |
|---|---|---|
| valid requests | 41.7% | 100.0% |
| code corrupted | 50.0% | 0.0% |
| images kept | 33% | 100% |
| prefix-cache share | 38.4% | 42.4% |

## Cache — v2 unmoved, the legacy arm's LQ-047 gate now real

`cache.md` and `cache-holdout.md`: every v2 row byte-identical (holdout included: 68.2%
should-hit, **0.0% false-hit**). The `legacy` arm improved, which is the merge's
`8963b85` (LQ-047/A-005, tool traffic is not semantically cacheable) reaching the extracted
`openai_compat::cache_lookup` where this branch had moved that code:

| | before | after |
|---|---|---|
| legacy false-hit rate | 50.4% | 47.9% |
| legacy false hits | 60 | 57 |
| legacy `context` category | 3/10 | 6/10 |
| legacy holdout `context` | 0/4 | 1/4 |

That is the merge working as intended on the arm it was written for, and it is the evidence
that the port of `carries_tool_traffic` into the extracted lookup is live rather than dead
code.
