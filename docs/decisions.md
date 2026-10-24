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
`docs/roadmap.md` resume protocol rather than regenerated. Done in session 2: the
`MEMORY.md` / `.aegis/state.json` / `update-memory.sh` ritual is retired on this branch
(`MEMORY.md` is 300 KB and partly contradicts the code, A-048); `docs/progress.md` is the
handoff. The founder's hard stops are copied into `CLAUDE.md` so every future session sees
them.

## D-006 · 2026-10-24 · decided — Evals run offline against deterministic simulated providers

No provider API key exists anywhere in this project (and the mission forbids using real
secrets). Every pillar eval therefore runs fully offline: a labelled dataset plus a
*simulated provider* whose per-model quality, latency, and failure behaviour are drawn
from a committed, documented model-capability profile. This proves routing *decisions*,
cache *correctness*, and compression *fact retention* deterministically and repeatably.
It does **not** prove live answer quality from real models; that requires provider keys
(`founder-actions.md` FA-001) and the same harness has a `--live` mode stub for it.

## D-007 · 2026-10-24 · decided — Eval harness is its own crate driving the real engine

`apps/eval` (`aegis-eval`) links the gateway as a library and calls the real router,
fingerprint, semantic cache and compressor — never a re-implementation (the existing
Python scripts re-implemented the classifier with different weights, audit A-042). Two
private gateway functions it needs (`alternates_for`, `conversation_affinity_key`) are
copied verbatim and labelled as such. It is a workspace member so `cargo test --workspace`
covers it, but it is never built into the gateway image (the Dockerfile builds a stub).
Datasets, the simulator's world model, and every result set are committed under
`docs/evals/` so any number can be re-derived.

## D-008 · 2026-10-24 · decided — Use ONNX Runtime (via the existing `ort` crate) for eval embeddings

The cache eval uses the real bge-small-en-v1.5 model through the gateway's own
`local-embeddings` feature. That feature's `ort` dependency (pyke.io's `ort` 2.0.0-rc.10,
the de-facto Rust ONNX Runtime binding, already in `Cargo.lock`) fetches the official
Microsoft ONNX Runtime binary at build time via its `download-binaries` feature — note
this contradicts the comment above it in `apps/gateway/Cargo.toml`, which says that
feature is excluded. No new dependency was added; the eval only enables an existing
feature. The model files under `models/` were already present locally (gitignored).

## D-009 · 2026-10-24 · decided — Routing quality is judged against an oracle with explicit tolerances

"Routing accuracy" = the final model's acceptance probability is within 0.05 of the best
capable model's *and* its cost is at most 1.5× the cheapest model meeting that bar.
Under-routing gives quality away; over-routing wastes money. Reported alongside cost vs.
**passthrough** (what the customer pays today, and the savings-share billing baseline),
not only vs. "always the most expensive model", which flatters every router.

## D-010 · 2026-10-24 · decided — Stabilize fixes run in parallel git worktrees

ST4–ST11 are independent fixes in different modules. Each runs in its own git worktree
(`.claude/worktrees/`, gitignored) with its own test database (`aegis_test_st<N>`) and
Redis logical DB, so parallel test runs cannot interfere and no migration applied by one
branch can break another's test database. Each fix is reviewed adversarially by a separate
agent that tries to refute it before merge; must-fix findings go back for repair (up to two
rounds). Branches are merged one at a time, with the full real-DB suite after each merge.
Migration numbers were pre-assigned per task (0025–0031) to avoid collisions.

## D-011 · 2026-10-24 · decided — Client IP: socket peer, forwarded headers only from configured proxies

`middleware::client_ip::ClientIp` is the only reader of forwarding headers. It takes the
TCP peer, and believes `X-Forwarded-For` (walked from the right, the first hop that is not
our own proxy) and `CF-Connecting-IP` only when the peer is inside `AEGIS_TRUSTED_PROXIES`.
That setting is strict (invalid CIDR or `/0` fails startup; empty or `none` trusts nobody).
The gateway default trusts nobody. The self-hosted compose default trusts loopback and the
private ranges, because the published port binds to 127.0.0.1 and the proxy reaches it over
a private Docker network. Throttles key global-unicast IPv6 clients by /64 (one subscriber
usually holds a whole /64) and ULA/link-local addresses per address, so LAN devices keep
their own buckets. `ipnet` became a direct dependency (it was already in `Cargo.lock`
through hyper-util/reqwest). Deployment values are FA-008.
