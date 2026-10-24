---
name: run-evals
description: Run Aegis's offline pillar evals (routing, cache, compression), compare with the recorded results, and record a new run in docs/evals/HISTORY.md. Use whenever routing, caching or compression code changes, or when asked for eval numbers.
---

# Run and record the pillar evals

The harness is `apps/eval` (`aegis-eval`); it drives the gateway's real engine code against
committed datasets and simulated providers. Nothing calls a provider or needs a key.

1. Build and run (uses real bge-small embeddings when `models/bge-small-en-v1.5/` exists):
   ```bash
   bash scripts/eval.sh routing  --out /tmp/eval-routing
   bash scripts/eval.sh cache    --out /tmp/eval-cache
   bash scripts/eval.sh compression --out /tmp/eval-compression
   ./target/release/aegis-eval routing-ablations --out /tmp/eval-routing   # feedback, cascade, drift
   ```
2. Compare with the latest recorded results under `docs/evals/results/` (routing:
   `2026-10-24-routing-v2`, compression: `2026-10-24-compression-v2`, cache:
   `2026-10-25-cache-v2`). Any change in a headline number needs an explanation.
3. Tuning rules, so results stay honest:
   - Never tune routing on the test split. Use `./target/release/aegis-eval routing-tune`
     (train split, 5-fold cross-fitted difficulty). Refit the difficulty model only with
     `./target/release/aegis-eval fit --write` (train split only).
   - Never tune the cache on `datasets/cache_holdout.jsonl`. If a change is driven by a
     held-out failure, label later held-out numbers "post-hoc".
   - Report every look at a test or held-out set in the HISTORY entry.
4. Record: copy the run into `docs/evals/results/<date>-<label>/` and add an entry at the top
   of `docs/evals/HISTORY.md` with what changed, the headline table, and caveats.
