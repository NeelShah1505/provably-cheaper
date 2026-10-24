# Progress Log — `claude-overhaul` mission

Resume protocol: read `CLAUDE.md`, this file, and `docs/roadmap.md`, then continue from
"Next" below. Newest entries at the top.

## Current state

- **Branch:** `claude-overhaul` (local only, never pushed)
- **Deployed:** the founder deployed the branch to `https://aegis.aitglobalindia.com` on
  2026-10-25 02:09 IST (`origin/main` = `da4176b`, Release A: security fixes, legacy engines).
- **Live QA started** (`docs/qa/2026-10-25-live/`): 25 requests, spend $0.000011. Found a P0
  (LQ-001: direct OpenAI/Anthropic calls send the `provider/model` id upstream, so neither
  provider answers), LQ-002 passthrough served by another provider, LQ-003 breaker fed by
  client errors across tenants, LQ-004 retired Google models in the catalogue. Auth and input
  validation checks all pass.
- **In progress (workflows):** `wf_847e4ca6-9f2` ST9 finish; `wf_a499ad0c-f80` wave-3a
  resume (B review, C/D/G/P continue — the first attempt died at the session limit with work
  uncommitted); `wf_ea3a1eb1-b39` hotfix H (model ids, breaker, passthrough fallback, empty
  answers) + pricing/catalogue audit Q against official prices; `wf_e5e4253c-775` live QA
  harness L (`aegis-eval live-qa`, remote gateway, founder-held key, evidence log).
- **Next:** merge H → founder deploys (FA-015) → run the paid live phases (routing matrix,
  cache, compression, PII, cost accuracy; ≤ $5) → merge Q, ST9, 3a tracks → wave 3b (pillars in
  the request path) → wave 4 → final QA package (`docs/qa/2026-10-25-live/10-final-report.md`).
- **Blockers:** none for code work. Live-provider evals need keys (FA-001); offline evals don't.

## How to run things (verified 2026-10-24)

```bash
docker compose -f infra/docker-compose.yml up -d          # postgres, redis, qdrant (local)
cargo test --workspace                                     # 1081 pass, DB tests SKIP silently
# DB-backed integration tests — isolated DB, never the dev `aegis` DB (decision D-004):
docker exec aegis-postgres-1 psql -U aegis -d postgres -c "CREATE DATABASE aegis_test"  # once
AEGIS_TEST_DATABASE_URL=postgres://aegis:aegis_dev_password@localhost:5432/aegis_test \
AEGIS_TEST_REDIS_URL=redis://localhost:6379/15 cargo test --workspace --tests --no-fail-fast
cd apps/web && npm run typecheck && npm run lint && npm run build
```

## Log

### 2026-10-25 — session 2 (cont.)

- Merged ST11 (`e20ecf4`), ST5 (`f916268`), ST4 (`f0041d5`), ST7 (`7741acd`, migration
  renumbered to 0025 — the repo enforces sequential versions, D-017), ST8 (`636d038`). Full
  real-DB suite green after each merge (auth_and_billing 39/39, membership_budgets 9/9 — the
  11 baseline failures are gone). Docs: audit statuses, A-050..A-058 recorded, D-012..D-017,
  FA-009..FA-011.
- **Compression v2** (`5e4c624`): lossless-first, fit-only compaction; eval gained a pressure
  view, corrected token counting and unmarked facts. Under pressure 93.8% facts / 100%
  critical / 100% valid / 0% code damage (legacy 34.7 / 33.3 / 41.7 / 50).
- **Cache v2 policy** (`f6c4d94`, held-out set `31323b6`): 0 false hits on the main set
  (legacy 60); blind held-out run 4.0% (legacy 50%), 0% after fixing the two exposed gaps;
  hit rate ~70%.
- Docs: `ai-architecture.md` (`6419928`), `architecture.md` (`8856995`), `product.md`
  (`2614038`).

### 2026-10-24 — session 2 (cont.)

- First stabilize workflow hit the session limit: ST4, ST5, ST6, ST11 finished; ST7–ST9
  interrupted mid-way (work kept in their worktrees). ST6 reviewed (approve) and merged
  (`02e7eb7`), plus its review should-fixes (`c05ffc5`, FA-008, D-011).
- **Routing v2** (`218ce24`, `210fc7c`): `engine::routing` — task profile, registry,
  planner, checks, per-credential health, ability-offset feedback. Eval: `fit` (train
  split only), `routing-tune` (5-fold cross-fitted, train only), stream/drift scenarios,
  ablations. Test split, balanced: 97.5% pass at 47.8% of passthrough cost (legacy 86.6% at
  34.8%), 0 critical downgrades (legacy 4); quality mode beats legacy on quality and cost.
  Honest caveats in HISTORY.md (test split viewed 4 times during development; balanced
  costs more than legacy's balanced).

### 2026-10-24 — session 2

- **ST1 + ST2 committed** (`3901eb4`): migration 0024 disables the seeded demo accounts;
  signup plan is only an intention (`intended_plan` → billing checkout); savings share
  always from plan; `AEGIS_DEFAULT_PLAN` defaults to `free`, self-hosted compose sets
  `enterprise` explicitly. `tests/security_regressions.rs` 3/3 against the real DB.
- **ST3**: `.gitlab-ci.yml` no longer prints the env file (presence check by name only,
  file written with `umask 077`); new `check` stage (fmt, clippy, all tests against
  disposable Postgres/Redis containers; web lint/typecheck/build) gates `PROD_deploy`;
  `resource_group: production`. Never run on the real runner (FA-006). YAML parsed and the
  presence check simulated locally.
- **U2**: `CLAUDE.md` rewritten for this mission. It covers the resume protocol, the hard
  stops, the repo and docs map, the engineering rules and the commands (134 lines). The
  `MEMORY.md` ritual is retired here (D-005).
- ST4–ST11 launched as workflow `wf_9cfa6fd1-171`. There are 7 worktrees, each with its
  own `aegis_test_st<N>` DB, and an adversarial review per fix (D-010).

### 2026-10-24 — session 1 (cont.)

- `docs/audit.md`: 49 findings (5 Critical, 21 High). Security sub-audit by agent failed to
  report; redone directly.
- `scripts/test-integration.sh`: real-DB integration run, isolated DB.
- Eval harness `apps/eval` + datasets + world model; `scripts/eval.sh`.
- **Baselines recorded** (`docs/evals/results/2026-10-24-baseline/`, summary in
  `docs/evals/HISTORY.md`): routing legacy balanced 86.6% pass / 34.8% of passthrough cost /
  23.5% routing accuracy; cache 97.7% hit rate but 50.4% false-hit rate; compression 35.1%
  fact retention, 41.7% provider-valid, and 87% more expensive than no compression once
  provider caching is priced.

### 2026-10-24 — session 1

- Located repo (`Aegis/Aegis`), already on `claude-overhaul`, clean tree.
- Baseline: `cargo test` 1081 pass / 0 fail (DB-gated tests skipped). With a real DB:
  **11 failures** across `auth_and_billing` (7) and `membership_budgets` (4).
- Web: `typecheck` clean, `build` clean, **`lint` fails** (12 undeclared design tokens + 1
  hook-deps warning).
- Found two Critical issues: seeded demo accounts with a published password ship in a
  migration (A-001), and signup self-grants any paid plan with an `enterprise` default
  (A-002).
- `.gitignore` was dropping all new docs; fixed (D-002).
