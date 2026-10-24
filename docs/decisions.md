# Decisions and Assumptions

Every significant decision or assumption made during the `claude-overhaul` mission, with
reasoning. Older architecture decisions live in `docs/adr/` (ADR-0001..0013) and remain
valid unless superseded here. Entries marked **ASSUMPTION** are business calls the founder
should confirm or overrule; they are also listed in the final report.

Format: `D-NNN · date · status` — status is `decided`, `ASSUMPTION`, or `superseded by D-x`.

---

## D-001 · 2026-10-24 · decided — All work happens on branch `claude-overhaul`

Founder instruction. Nothing is pushed to any remote and `main` is never touched; the
founder decides what to merge. Commits are conventional and land after every completed task.

## D-002 · 2026-10-24 · decided — Track `docs/` and `*.md` in git again

Commit `0909d6f` added `docs/` and `*.md` to `.gitignore`. Existing docs stayed tracked
(git ignores rules for already-tracked files) but every *new* doc — this file, the audit,
the eval results — would have been silently dropped. The mission makes docs a deliverable,
so the rule is removed. **If the intent was to keep docs out of the company GitLab remote,
re-add the rule on the branch you push, not on this one** (see `founder-actions.md` FA-004).

## D-003 · 2026-10-24 · ASSUMPTION — Business context comes from `MASTER_BUILD.md` Part 0

`docs/FOUNDER_BRIEF.md` does not exist. The business model, tiers, prices, and target users
are taken from `MASTER_BUILD.md` Part 0 (Free / Pro $29 + 20% savings share / Team $299 +
15% / Enterprise $2k+ + 10% / API usage-based), which the code already implements. Where
the code and the blueprint disagree, the blueprint wins unless an ADR says otherwise.

## D-004 · 2026-10-24 · decided — Integration tests use an isolated database, never the dev DB

The local `aegis` Postgres database holds real local data (7 orgs). Integration tests run
against a separate `aegis_test` database and Redis logical DB 15:

```
AEGIS_TEST_DATABASE_URL=postgres://aegis:aegis_dev_password@localhost:5432/aegis_test
AEGIS_TEST_REDIS_URL=redis://localhost:6379/15
```

Running them this way surfaced 11 real failures that a plain `cargo test` hides (the
DB-gated tests skip silently without these variables). See `audit.md` A-001..A-003.

## D-005 · 2026-10-24 · decided — Keep and revise the existing `CLAUDE.md` rather than `/init`

The existing `CLAUDE.md` is a useful behavioural contract (money as integers, org scoping,
no secrets in logs). It is revised in place to point at the new `docs/progress.md` /
`docs/roadmap.md` resume protocol rather than regenerated.

## D-006 · 2026-10-24 · decided — Evals run offline against deterministic simulated providers

No provider API key exists anywhere in this project (and the mission forbids using real
secrets). Every pillar eval therefore runs fully offline: a labelled dataset plus a
*simulated provider* whose per-model quality, latency, and failure behaviour are drawn
from a committed, documented model-capability profile. This proves routing *decisions*,
cache *correctness*, and compression *fact retention* deterministically and repeatably.
It does **not** prove live answer quality from real models; that requires provider keys
(`founder-actions.md` FA-001) and the same harness has a `--live` mode stub for it.
