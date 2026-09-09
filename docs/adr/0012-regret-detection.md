# ADR 0012 — Regret detection: closed-loop bandit penalization on downgrades

Status: Accepted (hardened in review; see Context)
Date: 2026-09-09
Deviates from: nothing in `MASTER_BUILD.md` (new engine capability) — but session 14
explicitly deferred regret detection "needs its own ADR before code," which this is.

## Context

The router downgrades simple/medium requests to cheaper models and records the outcome
in the bandit — but only ever *successes*. A downgrade the customer immediately found
wrong ("that's wrong", "try again", or an instant near-identical re-prompt) was recorded
as a win. Over time the bandit could grow confident in downgrades that real humans
regret. Session 14 deferred this pending verification infrastructure; a working
implementation later appeared in the tree (founder's parallel work) with two design
flaws: regret was keyed by *organisation* (one user's "try again" penalized a colleague's
unrelated downgrade within the window), and it stored raw prompt text for zero-retention
organisations.

## Decision

Adopt regret detection, hardened:

- Track downgrades (requested ≠ served) in process memory for a **45-second window**,
  keyed by **subject** — `(org, user_id, api_key_id)` — never org alone.
- A regret signal is either an **explicit dissatisfaction phrase** ("that's wrong",
  "try again", "regenerate", …) or a **near-identical re-prompt** (exact or substring
  match of the truncated sample). A signal consumes the **most recent** record — the
  newest response is the one being complained about.
- On regret, the bandit records an arm *failure* for the penalized model, damping
  future downgrades to it in that complexity band.
- **Zero-retention organisations are never recorded** — their prompts must not outlive
  the request that carried them, even in memory. Only a **200-char lowercased sample**
  is ever kept, so the tracker can never become a prompt archive.

## Consequences

- The bandit now hears about bad downgrades within seconds, from real customer
  behaviour, with no new infrastructure.
- The complaint-phrase list is English-only and small: false negatives (unrecognized
  complaints) simply don't penalize; false positives are bounded by the window and
  per-subject scoping. An embedding-based similarity matcher is a natural later
  upgrade — deliberately not built now (it would reintroduce the embedder dependency
  the semantic tier already gates on).
- Regret state is per-process and unsampled: a multi-replica deployment penalizes the
  bandit on whichever replica saw the re-prompt. Acceptable — the bandit itself is
  already per-process today.
- Revisit if: downgrades visibly over-correct (bandit too pessimistic after legitimate
  "try again" retries that were not quality complaints), or non-English traffic
  dominates.
