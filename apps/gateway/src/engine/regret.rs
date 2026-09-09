//! Regret detection for routing quality closed-loop feedback.
//!
//! When Aegis routes a request to a cheaper model (downgrade), the bandit assumes
//! the decision was successful unless evidence proves otherwise.
//!
//! # Signals of Regret
//! 1. **Immediate Re-prompt**: The client sends a near-identical query within a short window
//!    (e.g. <= 45s) after a downgraded response.
//! 2. **Explicit Dissatisfaction**: The follow-up query starts with phrases like:
//!    "that's wrong", "try again", "incorrect", "rewrite that", "that didn't work",
//!    "fix this error", "regenerate".
//!
//! When regret is detected, [`RegretDetector`] reports the penalized arm, and the UCB1
//! bandit records an arm failure, dampening confidence in that downgrade.
//!
//! # Scope and privacy (hardened in review)
//!
//! * Records are keyed by **subject** — the calling human where the key has an assignee,
//!   otherwise the API key itself — never by organisation alone. The first cut keyed on
//!   `org_id`, so in any multi-person organisation one user's "try again" penalized
//!   whatever downgrade a *different* user happened to receive within the window.
//! * **Zero-retention organisations are never recorded.** Their prompts must not outlive
//!   the request that carried them, even in process memory — the same structural
//!   exclusion every cache tier applies.
//! * Only a **200-character, lowercased sample** of the prompt is kept, and only for the
//!   45-second window: enough to recognize a re-ask, never enough to be a prompt archive.
//! * An explicit complaint consumes the **most recent** downgrade, not the first — the
//!   newest response is the one being complained about.

use crate::money::MicroCents;
use crate::types::Complexity;
use dashmap::DashMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Time window within which a retry or complaint triggers regret.
pub const REGRET_WINDOW: Duration = Duration::from_secs(45);

/// How much of a re-prompted question is retained for matching.
const PROMPT_SAMPLE_MAX_CHARS: usize = 200;

/// An in-flight dispatch record tracked for potential regret.
#[derive(Debug, Clone)]
pub struct DispatchedRecord {
    pub prompt_sample: String,
    pub served_model: String,
    pub requested_model: String,
    pub band: Complexity,
    pub cost: MicroCents,
    pub dispatched_at: Instant,
}

/// Who a potential regret is attributed to: the specific human where the key has an
/// assignee, otherwise the API key itself.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RegretSubject {
    pub org_id: Uuid,
    pub user_id: Option<Uuid>,
    pub api_key_id: Option<Uuid>,
}

impl RegretSubject {
    /// Build the subject for a request from its auth context.
    pub fn of(org_id: Uuid, user_id: Option<Uuid>, api_key_id: Option<Uuid>) -> Self {
        RegretSubject {
            org_id,
            user_id,
            api_key_id,
        }
    }
}

/// Thread-safe in-memory tracker for detecting user regret after a model downgrade.
#[derive(Debug, Default)]
pub struct RegretDetector {
    /// Recent downgraded dispatches, per subject.
    recent: DashMap<RegretSubject, Vec<DispatchedRecord>>,
}

impl RegretDetector {
    /// Create a new regret detector.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a dispatched request if it was a downgrade.
    ///
    /// No-op for zero-retention organisations and for non-downgrades.
    #[allow(clippy::too_many_arguments)] // same shape as `cache_hit_outcome`; a struct
                                         // here would just move the seven values one line up without making any call site
                                         // clearer.
    pub fn record_downgrade(
        &self,
        subject: &RegretSubject,
        zero_retention: bool,
        prompt: &str,
        requested_model: &str,
        served_model: &str,
        band: Complexity,
        cost: MicroCents,
    ) {
        if zero_retention || requested_model == served_model {
            return;
        }

        let record = DispatchedRecord {
            prompt_sample: truncate_sample(prompt),
            served_model: served_model.to_string(),
            requested_model: requested_model.to_string(),
            band,
            cost,
            dispatched_at: Instant::now(),
        };

        let mut entries = self.recent.entry(subject.clone()).or_default();
        let cutoff = Instant::now() - REGRET_WINDOW;
        entries.retain(|r| r.dispatched_at > cutoff);
        entries.push(record);
    }

    /// Check if an incoming prompt expresses regret or repeats a recently downgraded query.
    ///
    /// If regret is detected, returns `Some((band, served_model, cost))` of the penalized
    /// arm and consumes the record so one complaint penalizes exactly one decision.
    pub fn check_and_consume_regret(
        &self,
        subject: &RegretSubject,
        new_prompt: &str,
    ) -> Option<(Complexity, String, MicroCents)> {
        let mut entries = self.recent.get_mut(subject)?;
        let cutoff = Instant::now() - REGRET_WINDOW;
        entries.retain(|r| r.dispatched_at > cutoff);

        let normalized = new_prompt.trim().to_lowercase();
        if normalized.is_empty() {
            return None;
        }

        let is_explicit_complaint = is_dissatisfaction_phrase(&normalized);

        // Most recent first-match: an explicit complaint refers to the newest response,
        // not whatever downgrade happened to be sitting at index 0.
        let match_idx = entries.iter().rposition(|r| {
            if is_explicit_complaint {
                return true;
            }
            if r.prompt_sample == normalized {
                return true;
            }
            if r.prompt_sample.len() > 10 && normalized.contains(&r.prompt_sample) {
                return true;
            }
            if normalized.len() > 10 && r.prompt_sample.contains(&normalized) {
                return true;
            }
            false
        });

        match_idx.map(|idx| {
            let removed = entries.remove(idx);
            (removed.band, removed.served_model, removed.cost)
        })
    }
}

/// Lowercase, trim, and truncate a prompt sample to the retention cap — by `char`s, so
/// a multi-byte boundary never panics or splits a code point.
fn truncate_sample(prompt: &str) -> String {
    let trimmed = prompt.trim().to_lowercase();
    if trimmed.chars().count() <= PROMPT_SAMPLE_MAX_CHARS {
        trimmed
    } else {
        trimmed.chars().take(PROMPT_SAMPLE_MAX_CHARS).collect()
    }
}

/// Returns true if a prompt starts with an explicit dissatisfaction phrase.
fn is_dissatisfaction_phrase(text: &str) -> bool {
    const COMPLAINT_PREFIXES: &[&str] = &[
        "that's wrong",
        "that is wrong",
        "try again",
        "incorrect",
        "rewrite that",
        "that didn't work",
        "this didn't work",
        "fix this error",
        "regenerate",
        "no, that's not right",
        "no that is not right",
        "you misunderstood",
    ];

    COMPLAINT_PREFIXES
        .iter()
        .any(|prefix| text.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn org() -> Uuid {
        Uuid::parse_str("33333333-3333-3333-3333-333333333333").unwrap()
    }

    fn user_a() -> RegretSubject {
        RegretSubject::of(org(), Some(Uuid::new_v4()), None)
    }

    fn user_b() -> RegretSubject {
        RegretSubject::of(org(), Some(Uuid::new_v4()), None)
    }

    #[test]
    fn detects_exact_reprompt_within_window() {
        let detector = RegretDetector::new();
        let subject = user_a();
        detector.record_downgrade(
            &subject,
            false,
            "how do I sort a list in Rust?",
            "gpt-4o",
            "gpt-4o-mini",
            Complexity::Simple,
            MicroCents::from_cents(1),
        );

        let regret = detector.check_and_consume_regret(&subject, "how do I sort a list in Rust?");
        assert!(regret.is_some());
        let (band, model, cost) = regret.unwrap();
        assert_eq!(band, Complexity::Simple);
        assert_eq!(model, "gpt-4o-mini");
        assert_eq!(cost, MicroCents::from_cents(1));

        // Consuming removes it; second check should return None
        assert!(detector
            .check_and_consume_regret(&subject, "how do I sort a list in Rust?")
            .is_none());
    }

    #[test]
    fn detects_explicit_dissatisfaction() {
        let detector = RegretDetector::new();
        let subject = user_a();
        detector.record_downgrade(
            &subject,
            false,
            "write an sql query",
            "gpt-4o",
            "gpt-4o-mini",
            Complexity::Medium,
            MicroCents::from_cents(2),
        );

        let regret = detector.check_and_consume_regret(&subject, "that's wrong, please fix it");
        assert!(regret.is_some());
        let (band, model, _) = regret.unwrap();
        assert_eq!(band, Complexity::Medium);
        assert_eq!(model, "gpt-4o-mini");
    }

    #[test]
    fn ignores_non_downgrades() {
        let detector = RegretDetector::new();
        let subject = user_a();
        detector.record_downgrade(
            &subject,
            false,
            "explain quantum physics",
            "gpt-4o",
            "gpt-4o", // same model
            Complexity::Complex,
            MicroCents::from_cents(10),
        );

        assert!(detector
            .check_and_consume_regret(&subject, "explain quantum physics")
            .is_none());
    }

    #[test]
    fn one_users_complaint_never_penalizes_another_users_downgrade() {
        // The regression this file exists to prevent: keying by org alone meant any
        // colleague's "try again" within 45s penalized somebody else's routing decision.
        let detector = RegretDetector::new();
        let a = user_a();
        let b = user_b();
        detector.record_downgrade(
            &a,
            false,
            "write an sql query",
            "gpt-4o",
            "gpt-4o-mini",
            Complexity::Medium,
            MicroCents::from_cents(2),
        );

        assert!(detector
            .check_and_consume_regret(&b, "that's wrong, fix it")
            .is_none());
        // And the original is still there for its own subject to regret.
        assert!(detector
            .check_and_consume_regret(&a, "that's wrong, fix it")
            .is_some());
    }

    #[test]
    fn zero_retention_orgs_are_never_recorded() {
        let detector = RegretDetector::new();
        let subject = user_a();
        detector.record_downgrade(
            &subject,
            true,
            "confidential question",
            "gpt-4o",
            "gpt-4o-mini",
            Complexity::Simple,
            MicroCents::from_cents(1),
        );

        assert!(detector
            .check_and_consume_regret(&subject, "confidential question")
            .is_none());
    }

    #[test]
    fn prompt_samples_are_truncated_to_the_retention_cap() {
        let detector = RegretDetector::new();
        let subject = user_a();
        let long_prompt = "x".repeat(5_000);
        detector.record_downgrade(
            &subject,
            false,
            &long_prompt,
            "gpt-4o",
            "gpt-4o-mini",
            Complexity::Simple,
            MicroCents::from_cents(1),
        );

        let entries = detector.recent.get(&subject).unwrap();
        assert_eq!(entries[0].prompt_sample.len(), PROMPT_SAMPLE_MAX_CHARS);
    }

    #[test]
    fn a_complaint_penalizes_the_most_recent_downgrade() {
        let detector = RegretDetector::new();
        let subject = user_a();
        detector.record_downgrade(
            &subject,
            false,
            "first question",
            "gpt-4o",
            "gpt-4o-mini",
            Complexity::Simple,
            MicroCents::from_cents(1),
        );
        detector.record_downgrade(
            &subject,
            false,
            "second question",
            "claude-opus",
            "claude-haiku",
            Complexity::Medium,
            MicroCents::from_cents(3),
        );

        // "try again" refers to the newest response, not index 0.
        let (_, model, _) = detector
            .check_and_consume_regret(&subject, "try again")
            .unwrap();
        assert_eq!(model, "claude-haiku");
    }
}
