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

## Routing and compression did not move

Run for evidence rather than assumed: `scripts/eval.sh routing` and
`scripts/eval.sh compression` from this build produce files **byte-identical** to
`2026-10-27-r-stage1/routing.md` and `compression.md`. Stage 2 touches no file under
`apps/gateway/src/engine` or `apps/eval` (`git diff a80e6c0..HEAD` over those paths is
empty), so this is what it had to be.

## The never-cache rules needed no change

Brief item 3 asked for the rules to be checked against the live prompts. Both
time-sensitive requests in the live log are already refused by `rules::TIME_SENSITIVE`:
"What is today's date? Answer in ISO format." (requests 217-218, LQ-032) matches on
`today's`, and the weather tool request (199-200) on `weather`. Both are pinned by
`a_question_about_today_always_reaches_the_provider`, which also asserts the
`skip_time_sensitive` metric. The regex is deliberately unchanged: it is eval input, and
the time-sensitive category already scores 6/6 with 0 false hits.

## What the eval does *not* cover

The harness drives `cache::v2` directly over in-memory storage; it never enters
`routes::pipeline_v2` or `cache::v2::engine`. Everything stage 2 added — the tier
sequence, the epoch, the admission rule against the *planned* model, the control headers,
the streaming lookup and store, the purge — is therefore pinned by tests through the real
axum router instead (`routes::pipeline_v2::tests`, 17 cache tests) and against a real
database (`security_regressions::a033_*`, `lq022_*`). Four of those tests were re-run
against a deliberately reverted condition and fail without it.

## ASSUMPTION — cache-hit savings carry the savings-share fee

Brief item 10 asked for this to be stated rather than left to fall out of the code. A-038
prices a cache hit on the baseline a miss would have used, so a hit on `auto`, `balanced`
or `economy` now reports a real saving where it used to report `$0`. That saving **does**
enter the savings-share fee.

The reason it is consistent with A-020, which keeps compression savings *out* of the fee:
A-020 excludes **estimates**. Compression savings are computed from a chars/4 token guess,
so billing a share of them bills a share of an approximation. A cache hit's actual cost is
a measured `$0` — no provider call was made, nothing is approximated — and the baseline is
the same priced figure a miss would have carried. Aegis avoided the entire call, which is
precisely what the savings share is for.

For the lead: this belongs in `docs/decisions.md` as an ASSUMPTION. It is a business call
and it changes invoices — repeat traffic on virtual model names grows a savings-share line
it did not previously carry, because it previously reported no saving at all. It is pinned
by `a_cache_hit_charges_the_savings_share_fee_on_its_measured_saving`
(`routes::pipeline_v2::tests`), which asserts the fee is exactly the org's `savings_share_bp`
of the hit's gross saving, so the policy cannot change silently.
