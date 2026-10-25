# Architecture Decision Records

Every significant technical decision, and **every deviation from `MASTER_BUILD.md`**, is
recorded here. `MASTER_BUILD.md` Part 15 rule 3 requires it: when the blueprint is
ambiguous or wrong, the resolution gets written down rather than silently applied.

The point is not ceremony. It is that six months from now, someone — possibly you — will
look at a piece of code that seems obviously wrong, and the only thing standing between
them and re-introducing the bug it was written to avoid is a record of why.

## Index

These records stand unless `docs/decisions.md` supersedes them. A record whose decision
no longer matches the code carries a `Status: superseded in part` line under its title
saying what changed and where (audit A-048); its body is left as written.

| ADR | Title | Status | Deviates from blueprint? |
|-----|-------|--------|--------------------------|
| [001](0001-rust-axum-gateway.md) | Rust and Axum for the gateway | Accepted | No — confirms Part 2 |
| [002](0002-money-as-integers.md) | Money as micro-cent integers | Accepted | No — implements Principle 9 |
| [003](0003-deployment-topology.md) | Single-server Hetzner topology | Accepted — **superseded in part** 2026-10-25, see the record's status line | No — confirms Part 10 |
| [004](0004-runtime-checked-sql.md) | Runtime-checked SQL instead of `query!` macros | Accepted | **Yes** — Part 2 and Part 12 |
| [005](0005-store-abstraction.md) | Key-value store behind a trait | Accepted | **Yes** — extends Part 2 |
| [006](0006-classifier-versioning.md) | Classifier versions and sign-constrained training | Accepted — **superseded in part** 2026-10-25, see the record's status line | Partial — reframes P5.3 |
| [007](0007-vertex-ai-jwt-signing.md) | `jsonwebtoken` for Vertex AI service-account auth | Accepted — **superseded in part** 2026-10-25, see the record's status line | **Yes** — new dependency outside Part 2 |
| [008](0008-tiered-durable-cache.md) | A durable, encrypted cache tier + wiring the semantic cache | Accepted — **superseded in part** 2026-10-25, see the record's status line | **Yes** — Part 5 specs two cache tiers, this adds a third |
| [009](0009-local-onnx-embeddings.md) | Local ONNX embeddings for the semantic cache | Proposed — not yet verified, see the ADR — **superseded in part** 2026-10-25, see the record's status line | **Yes** — new native-binary dependency outside Part 2 |
| [010](0010-qdrant-grpc-client.md) | Qdrant over gRPC, preferred over REST when configured | Accepted — compiled, linked, full test suite passes; not yet run against a live Qdrant — **superseded in part** 2026-10-25, see the record's status line | **Yes** — new gRPC dependency outside Part 2 |
| [011](0011-l1-streaming-tool-cache.md) | L1 in-process cache tier, streaming-response caching, tool-request caching | Accepted — reviewed and hardened (UTF-8, gating, metering fixes) before commit — **superseded in part** 2026-10-25, see the record's status line | **Yes** — supersedes Part 5's "skip cache if tools present" rule |
| [012](0012-regret-detection.md) | Regret detection: closed-loop bandit penalization on downgrades | Accepted — subject-scoped, zero-retention-excluded | No — new engine capability (session-14 deferral now satisfied) |
| [013](0013-membership-scoped-budgets.md) | Membership-scoped budgets — a member's allocation inside a project | Accepted — enforced per-member quotas, backfill deploys enforcement | **Yes** — extends Part 7's one-scope-per-budget-row rule with `{team, user}` |

## Writing a new one

Copy the structure of an existing record. Keep it short — a page is plenty. The sections
that matter are **Context** (what forced a decision), **Decision** (what was chosen), and
**Consequences** (what this costs, including what it makes harder).

A record that lists only advantages is not an ADR, it is marketing. State the trade-off
honestly, including the circumstances under which the decision should be revisited.

Number records sequentially. Never edit an accepted record to change its decision —
supersede it with a new one and update the status of the old.
