# Track R stage 1 finished — routing v2 + compression v2 on the request path

Measured on 2026-10-27 from the track R worktree at the end of stage 1 (claude-overhaul
576e100 merged in). `scripts/eval.sh routing` and `scripts/eval.sh compression`, 5 seeds,
198 routing items (101 train / 97 test) and 24 compression conversations.

| file | what |
|------|------|
| `routing.json` / `.md` | this build |
| `routing-release2a-baseline.json` / `.md` | the same harness with `apps/gateway/src` at release 2a (5044a03), so the routing delta is attributable to track R's engine-side changes alone |
| `compression.json` / `.md` | this build |

## Compression

Byte-identical to `2026-10-24-compression-v2`: fact retention 100% / 100% critical with
every conversation fitting, and 93.8% facts, 100% critical, 100% valid requests, 0% code
corrupted, 58.5% token reduction under pressure. Legacy stays at 34.7% / 33.3%.

## Routing

Versus the release 2a baseline above (same host, same dataset, same harness), v2:

* pass rate **unchanged in every one of the 9 mode x scenario cells** (quality 99.4% /
  balanced 97.9% / economy 96.1% normal; outage 98.8 / 96.9 / 94.2);
* cost per request **+1.0% to +1.6%** (balanced normal $0.005809 -> $0.005902);
* routing accuracy **-2.1 to -3.1 pp**, every point of it moving into *over*-routing
  (balanced normal: accuracy 57.7% -> 54.6%, over 29.9% -> 33.0%), while under-routing is
  flat or better and critical downgrades stay at 0.0.

Why: stage 1 added profiles for the models the live keys actually call (Haiku 5.5, Opus
5.5, Sonnet 5.5, GPT-6 Astra, GPT-5.1, the Gemini `-latest` aliases and the Flash Lites),
and A-049 made the token estimator count tool calls, `tool_use`/`tool_result` blocks and
images. Both make more candidates scoreable, so a profiled model now wins ties an
unprofiled tier default used to take. The eval scores "accuracy" as picking exactly the
reference model, so paying ~1% more for a profiled model it did not nominate reads as
over-routing; the quality numbers it is there to protect did not move.

Legacy also shifts (pass rate +0.2 to +1.7 pp in quality/balanced, -0.4 to -1.5 pp in
economy/outage; cost -4% to +10%), because the legacy classifier reads the same A-049
estimate.

The request-path work in this step (the named-model floor, the like-for-like substitution,
the breaker bypass) is **eval-neutral by construction**: the harness drives
`engine::routing` directly and never enters `routes::pipeline_v2`. Verified by running the
routing eval before and after that commit — the two `routing.json` files are identical.
