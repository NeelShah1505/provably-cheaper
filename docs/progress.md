# Progress Log — `claude-overhaul` mission

Resume protocol: read `CLAUDE.md`, this file, and `docs/roadmap.md`, then continue from
"Next" below. Newest entries at the top.

## Current state

- **Branch:** `claude-overhaul`. **Live in production:** `46acb7f` (deployed 2026-10-25 13:52 IST):
  the LQ hotfixes plus Claude 4.7+ sampling fix, OpenAI cache writes, privacy fixes.
- **Live QA** (`docs/qa/2026-10-25-live/`, 276 logged requests, $0.19 spent): verified fixed live —
  LQ-001/002/003/005/017/018/023/024/026 and the Gemini half of LQ-031; privacy re-check passes on
  every path (LQ-041). Open: billing of Anthropic/OpenAI and many discovered rows (LQ-037, 31 of 55
  official rows wrong on `/v1/models`), cross-provider tools (P0 for agents), legacy compression
  fact loss (LQ-033), time-sensitive cache (LQ-032), Claude thinking truncation (LQ-035), retired
  models (LQ-036), streamed usage (LQ-034), stale nginx cache (FA-017, founder).
- **Release 2a in flight (2026-10-26 03:30 IST).** Integration worktree `.claude/worktrees/integration-r2`
  (branch `integration-r2`) holds merged and checked tracks **C** (org secrets sealed), **D** (CSP
  follow-ups), **G** (legacy scripts), **P** (dashboard); web lint/typecheck/72 unit/build/98 smoke pass.
  Approved, waiting to merge after Q: **S** (`track-s`: migration 0030 revokes keys published in git
  history, disables the seed admin; D-022, FA-021). Approved: **Q** (pricing at official prices +
  model reachability, migrations 0028/0029; final isolation fix in workflow run `wf_3f76232d-197`,
  script `scratchpad/wave7q.js`) and **H** (PII hardening; final fix run `wf_ccac255d-ec0`, script `scratchpad/wave7h.js`; earlier run `wf_13f729af-7d6`, script
  `scratchpad/wave7.js`). Release 2b: **X** (tools, worktree `wf_ec75c059-18b-1`) and **R** (pillars v2,
  worktree `wf_5f297119-5b2-1`) are paused at WIP commits until 2a ships.
- Integration of Q and S, then evals, E2E and a three-lens review of the merged branch: workflow run
  `wf_eb2e3c49-4ab`, script `scratchpad/wave6_integrate.js`.
- A recurring watchdog (every 30 min) resumes workflows the session limit stops; `caffeinate` keeps
  the Mac awake while plugged in.
- **Next:** merge Q → C → X → R → P → D → G in an integration worktree with the full real-DB
  suite after each, evals, E2E; deploy (push `origin/main`); run `tools/batch_03_release2.py`
  (catalogue, cost vs the official record, Claude, retired, stream, validation, tools,
  anthropic_tools, cache2, strategy, feedback) plus batch-2 routing/named/compression/multiturn;
  then E (embeddings, self-hosted env) and ST9 (budget reservations) on the merged head; final QA
  report `docs/qa/2026-10-25-live/10-final-report.md`.
- **Founder actions before the demo:** FA-017 (purge nginx cache), FA-019 (key model list),
  FA-020 (rotate QA credentials after testing).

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

### 2026-10-25 — session 2 (cont., afternoon)

- Follow-up deploy 1 (`46acb7f`) live 13:52 IST. Re-checks: smoke 13/17 (Claude Haiku 5.5 and Fable
  5.1 now answer; the four failures are provider-retired models), privacy re-check 12/12 PASS,
  Gemini thinking billed and given room (requests 273–274), request ids and stored costs reconcile.
- New live defects LQ-032..LQ-045 recorded; Anthropic's pricing page read directly to confirm track
  Q's Anthropic prices (incl. Sonnet 5.5 cache reads at 0.05x).
- Root cause of the stale pages (LQ-013) confirmed: the previous build sent `s-maxage=31536000`;
  the current build is dynamic with `no-store`, so only the founder's proxy purge remains.
- Every workflow (Q fix, X, R, P resume, C review) died at the 14:20 session limit; Q's partial fix
  saved as a WIP commit (`e13a454`); relaunched as two workflows with fixed worktrees and WIP
  discipline (see Current state).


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
