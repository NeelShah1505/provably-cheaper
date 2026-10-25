# ADR 0011 — L1 in-process cache tier, streaming-response caching, and tool-request caching

Status: superseded in part (2026-10-25) — the temperature cut-off is 0.85, not 0.7 (`cache/fingerprint.rs` `CACHE_TEMPERATURE_CEILING`, raised in `7e56b24`; A-048), and Anthropic-surface streaming (`/v1/messages`) now consults the exact tiers and replays Anthropic named events (`routes/anthropic_compat.rs`, `StreamReplayer::to_anthropic_sse_chunks`). The semantic threshold that A-048 lists against this record is recorded on ADR-0008.

Status: Accepted (code reviewed and hardened in the same session it was found; see below)
Date: 2026-09-09
Deviates from: **`MASTER_BUILD.md` Part 5** (cache rules), extends **ADR-008** (tier model)

## Context

Three cache exclusions dated from the original blueprint and were costing real money:

1. **Every cacheable request paid a Redis round trip** — no in-process tier.
2. **Streaming requests were never cached at all** — and streaming is the majority of
   agent/IDE traffic (Cursor, Claude Code, Cline all stream). The exact tier was
   structurally blind to most of the traffic the product exists to optimize.
3. **Tool requests were never cached** — on the theory that "a cached tool call would
   skip the side effect the caller wanted." That reasoning was wrong: the *side effect*
   runs on the caller's side after the model *asks* for it. Replaying a stored
   tool-call suggestion for a byte-identical request (same tools, same messages, same
   sampling) is semantically identical to the model deciding the same thing again.

A batch implementing all three appeared in the working tree (origin: the founder's
parallel work). It passed its own tests but carried real defects found in review —
UTF-8 corruption in the ANSI compressor, an ungated L1 populate that cached
temperature-0.9 responses, an unmetered streaming cache hit, org-keyed regret
attribution, and immediate durable promotion of every streamed response.

## Decision

1. **Adopt all three behaviors**, hardened:
   - **L1 tier**: 32-shard in-process LRU in front of Redis, 300s TTL default,
     per-entry byte cap (256 KiB default) so entry count alone can't become a memory
     incident, all limits operator-configurable (`AEGIS_L1_CACHE_*`).
   - **Streaming cache**: a `StreamAccumulator` reassembles SSE chunks into a
     `NormalizedResponse`; a `StreamReplayer` emits a valid OpenAI-compatible SSE
     stream from a cached response. A streaming hit is **fully metered** — $0 actual
     cost, full baseline as savings, a usage event — per Principle 2 ("meter
     everything"). Durable promotion stays repeat-driven (ADR-008), never immediate.
   - **Tool requests cacheable**: `tools` and `tool_choice` are hashed into the
     fingerprint (required — two requests differing only in tool schemas must never
     collide), temperature > 0.7 still excludes.
   - One shared `tiered_exact_lookup`/`tiered_exact_store` pair serves both the
     streaming and non-streaming pipelines — the streaming copy had already drifted
     from the non-streaming one within one session of existing.
2. **Anthropic-surface streaming** (`/v1/messages`) does not yet consult the cache —
   its replay needs Anthropic-shaped named events. Follow-up work, not a blocker.

## Consequences

- **Part 5's "skip cache if … tools present" rule is superseded** for the exact tiers;
  zero-retention and temperature rules are unchanged.
- Streaming hits now appear in usage records with `cache_hit: true` — dashboards and
  the savings proof see streaming savings for the first time.
- L1 is per-replica: an org-wide cache invalidation takes up to the L1 TTL (5 min
  default) to fully propagate. Acceptable today; revisit if orgs need instant purge.
- A cached streaming replay emits tool-call chunks before content chunks — valid for
  OpenAI SDK accumulation, but a client strictly assuming provider-specific chunk
  ordering could notice. No such client is known.
- Revisit if: memory pressure shows L1's byte cap is wrong, or Anthropic-surface
  streaming customers report missing cache hits (then build the named-event replayer).
