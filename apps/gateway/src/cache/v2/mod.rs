//! Response cache v2: correctness first, then hit rate.
//!
//! The eval measured the legacy cache at a 97.7% hit rate and a **50.4% false-hit rate** —
//! half of all probes got someone else's or a wrong answer — with two tenant/user leak paths
//! (audit A-004, A-005) and no protection against caching bad answers (A-009, A-010, A-011,
//! A-032). The rebuild changes the order of questions:
//!
//! 1. [`rules`] — may this request be cached at all, for whom ([`key::Scope`]), how long,
//!    and may a *similar* question serve it, or only an exact repeat?
//! 2. [`key`] — exact and context keys over everything that changes the answer, injectively
//!    encoded, tenant- and user-scoped, with an invalidation epoch.
//! 3. Semantic matching only within an identical context key, above the similarity
//!    threshold, **and** past the [`guard`] that checks numbers, negations, opposites,
//!    entities and word swaps.
//! 4. [`admission`] — only complete, check-passing, non-fallback answers are stored, and a
//!    cached answer only serves callers whose routed model it is at least as able as.
//!
//! This module is the policy. The storage tiers (in-process, Redis, Postgres, Qdrant) keep
//! their existing implementations and are keyed by these keys.

pub mod admission;
pub mod engine;
pub mod guard;
pub mod key;
pub mod rules;

pub use engine::CacheControl;

/// Cosine similarity above which two short questions in the same context are candidates
/// for the same answer. Set a priori for bge-small-class embeddings and *not* tuned on the
/// eval: correctness is the guard's job, so the threshold only has to keep unrelated
/// questions apart. `docs/evals/` reports the full threshold sweep.
pub const SEMANTIC_THRESHOLD: f32 = 0.82;
