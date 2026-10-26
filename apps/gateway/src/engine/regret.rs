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
    /// What routing v2 planned for the answer, when v2 served it: a re-ask is then a
    /// negative served-answer observation for that model on that task in the v2 feedback
    /// book, which needs the task and the acceptance the planner predicted.
    pub v2: Option<RegretV2>,
}

/// Routing v2's view of a dispatched answer, carried so a later re-ask can be attributed.
#[derive(Debug, Clone, PartialEq)]
pub struct RegretV2 {
    /// [`crate::engine::routing::TaskType::as_str`] of the answered request.
    pub task: String,
    /// The planner's predicted acceptance for the model that answered.
    pub p_accept: f64,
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
        self.record_downgrade_with(
            subject,
            zero_retention,
            prompt,
            requested_model,
            served_model,
            band,
            cost,
            None,
        );
    }

    /// [`RegretDetector::record_downgrade`], carrying routing v2's plan for the answer.
    #[allow(clippy::too_many_arguments)]
    pub fn record_downgrade_with(
        &self,
        subject: &RegretSubject,
        zero_retention: bool,
        prompt: &str,
        requested_model: &str,
        served_model: &str,
        band: Complexity,
        cost: MicroCents,
        v2: Option<RegretV2>,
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
            v2,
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
        self.check_and_consume_record(subject, new_prompt)
            .map(|r| (r.band, r.served_model, r.cost))
    }

    /// [`RegretDetector::check_and_consume_regret`], returning the whole consumed record.
    pub fn check_and_consume_record(
        &self,
        subject: &RegretSubject,
        new_prompt: &str,
    ) -> Option<DispatchedRecord> {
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
            if token_overlap_similarity(&r.prompt_sample, &normalized) >= 0.70 {
                return true;
            }
            false
        });

        match_idx.map(|idx| entries.remove(idx))
    }

    /// Record a downgrade locally and propagate it to the shared store for cross-replica sync.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_downgrade_distributed(
        &self,
        store: Option<&dyn crate::store::KvStore>,
        subject: &RegretSubject,
        zero_retention: bool,
        prompt: &str,
        requested_model: &str,
        served_model: &str,
        band: Complexity,
        cost: MicroCents,
    ) {
        self.record_downgrade_distributed_with(
            store,
            subject,
            zero_retention,
            prompt,
            requested_model,
            served_model,
            band,
            cost,
            None,
        )
        .await;
    }

    /// [`RegretDetector::record_downgrade_distributed`], carrying routing v2's plan.
    #[allow(clippy::too_many_arguments)]
    pub async fn record_downgrade_distributed_with(
        &self,
        store: Option<&dyn crate::store::KvStore>,
        subject: &RegretSubject,
        zero_retention: bool,
        prompt: &str,
        requested_model: &str,
        served_model: &str,
        band: Complexity,
        cost: MicroCents,
        v2: Option<RegretV2>,
    ) {
        self.record_downgrade_with(
            subject,
            zero_retention,
            prompt,
            requested_model,
            served_model,
            band,
            cost,
            v2.clone(),
        );

        if zero_retention || requested_model == served_model {
            return;
        }

        if let Some(store) = store {
            let sample = truncate_sample(prompt);
            let payload = serde_json::json!({
                "prompt_sample": sample,
                "served_model": served_model,
                "requested_model": requested_model,
                "band": band.as_str(),
                "cost_mc": cost.0,
                "v2_task": v2.as_ref().map(|v| v.task.clone()),
                "v2_p_accept": v2.as_ref().map(|v| v.p_accept),
            });
            if let Ok(json) = serde_json::to_string(&payload) {
                let key = format!("aegis:regret:subject:{}", subject.cache_key());
                let _ = store.set_ex(&key, &json, REGRET_WINDOW).await;
            }
        }
    }

    /// Check for regret across both local memory and the shared store.
    pub async fn check_and_consume_regret_distributed(
        &self,
        store: Option<&dyn crate::store::KvStore>,
        subject: &RegretSubject,
        new_prompt: &str,
    ) -> Option<(Complexity, String, MicroCents)> {
        self.check_and_consume_record_distributed(store, subject, new_prompt)
            .await
            .map(|r| (r.band, r.served_model, r.cost))
    }

    /// [`RegretDetector::check_and_consume_regret_distributed`], returning the whole record
    /// (including routing v2's plan for the answer, when v2 served it).
    pub async fn check_and_consume_record_distributed(
        &self,
        store: Option<&dyn crate::store::KvStore>,
        subject: &RegretSubject,
        new_prompt: &str,
    ) -> Option<DispatchedRecord> {
        if let Some(res) = self.check_and_consume_record(subject, new_prompt) {
            if let Some(store) = store {
                let key = format!("aegis:regret:subject:{}", subject.cache_key());
                let _ = store.del(&key).await;
            }
            return Some(res);
        }

        let store = store?;
        let key = format!("aegis:regret:subject:{}", subject.cache_key());
        let val = store.get(&key).await.ok().flatten()?;
        let parsed: serde_json::Value = serde_json::from_str(&val).ok()?;

        let sample = parsed.get("prompt_sample")?.as_str()?.to_string();
        let served_model = parsed.get("served_model")?.as_str()?.to_string();
        let requested_model = parsed
            .get("requested_model")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let v2 = match (
            parsed.get("v2_task").and_then(|v| v.as_str()),
            parsed.get("v2_p_accept").and_then(|v| v.as_f64()),
        ) {
            (Some(task), Some(p_accept)) => Some(RegretV2 {
                task: task.to_string(),
                p_accept,
            }),
            _ => None,
        };
        let band_str = parsed.get("band")?.as_str()?;
        let band = match band_str {
            "simple" => Complexity::Simple,
            "complex" => Complexity::Complex,
            _ => Complexity::Medium,
        };
        let cost_mc = parsed.get("cost_mc")?.as_i64()?;

        let normalized = new_prompt.trim().to_lowercase();
        if normalized.is_empty() {
            return None;
        }

        let is_explicit_complaint = is_dissatisfaction_phrase(&normalized);
        let matches = is_explicit_complaint
            || sample == normalized
            || (sample.len() > 10 && normalized.contains(&sample))
            || (normalized.len() > 10 && sample.contains(&normalized))
            || token_overlap_similarity(&sample, &normalized) >= 0.70;

        if matches {
            let _ = store.del(&key).await;
            Some(DispatchedRecord {
                prompt_sample: sample,
                served_model,
                requested_model,
                band,
                cost: MicroCents(cost_mc),
                dispatched_at: Instant::now(),
                v2,
            })
        } else {
            None
        }
    }
}

impl RegretSubject {
    /// Distinct key for distributed Redis keying.
    pub fn cache_key(&self) -> String {
        format!(
            "{}:{}:{}",
            self.org_id,
            self.user_id.unwrap_or_default(),
            self.api_key_id.unwrap_or_default()
        )
    }
}

/// Compute word-level Jaccard token overlap similarity between two strings.
pub fn token_overlap_similarity(s1: &str, s2: &str) -> f64 {
    let tokens1: std::collections::HashSet<&str> = s1.split_whitespace().collect();
    let tokens2: std::collections::HashSet<&str> = s2.split_whitespace().collect();
    if tokens1.is_empty() || tokens2.is_empty() {
        return 0.0;
    }
    let intersection = tokens1.intersection(&tokens2).count();
    let union = tokens1.union(&tokens2).count();
    if union == 0 {
        0.0
    } else {
        intersection as f64 / union as f64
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

/// Returns true if a prompt starts with an explicit dissatisfaction phrase in English,
/// Spanish, French, German, Chinese, Japanese, Hindi, Portuguese, or Russian.
fn is_dissatisfaction_phrase(text: &str) -> bool {
    const COMPLAINT_PREFIXES: &[&str] = &[
        // English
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
        "not what i asked",
        "not what i wanted",
        "you missed",
        "you forgot",
        "does not compile",
        "syntax error",
        "hallucination",
        "bad response",
        "incomplete response",
        "wrong output",
        // Spanish
        "está mal",
        "esta mal",
        "intenta de nuevo",
        "inténtalo de nuevo",
        "incorrecto",
        "no funciona",
        "reescribe esto",
        "corrige esto",
        // French
        "c'est faux",
        "c'est incorrect",
        "réessaie",
        "recommence",
        "ça ne marche pas",
        "corrige cette erreur",
        // German
        "das ist falsch",
        "versuch es noch einmal",
        "nochmal",
        "nicht korrekt",
        "das funktioniert nicht",
        "korrigiere das",
        // Chinese
        "不对",
        "错了",
        "重新生成",
        "重试",
        "回答错误",
        "写错了",
        // Japanese
        "違います",
        "やり直して",
        "間違っています",
        "再生成",
        "正しくありません",
        // Hindi
        "यह गलत है",
        "फिर से कोशिश करो",
        "गलत उत्तर",
        "दोबारा लिखो",
        // Portuguese
        "está errado",
        "tente novamente",
        "incorreto",
        "não funciona",
        "reescreva isso",
        // Russian
        "это неправильно",
        "попробуй снова",
        "неверно",
        "перепиши",
        "исправь ошибку",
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

    #[test]
    fn detects_multilingual_dissatisfaction() {
        let detector = RegretDetector::new();
        let subject = user_a();

        // Spanish complaint
        detector.record_downgrade(
            &subject,
            false,
            "escribe una funcion en python",
            "gpt-4o",
            "gpt-4o-mini",
            Complexity::Medium,
            MicroCents::from_cents(2),
        );
        let regret = detector.check_and_consume_regret(&subject, "está mal, corrígelo por favor");
        assert!(regret.is_some());

        // German complaint
        detector.record_downgrade(
            &subject,
            false,
            "erklaere quantenphysik",
            "gpt-4o",
            "gpt-4o-mini",
            Complexity::Medium,
            MicroCents::from_cents(2),
        );
        let regret = detector.check_and_consume_regret(&subject, "das ist falsch");
        assert!(regret.is_some());

        // Hindi complaint
        detector.record_downgrade(
            &subject,
            false,
            "kavita likho",
            "gpt-4o",
            "gpt-4o-mini",
            Complexity::Medium,
            MicroCents::from_cents(2),
        );
        let regret = detector.check_and_consume_regret(&subject, "यह गलत है");
        assert!(regret.is_some());
    }

    #[test]
    fn detects_fuzzy_token_overlap_reprompt() {
        let detector = RegretDetector::new();
        let subject = user_a();

        detector.record_downgrade(
            &subject,
            false,
            "how do I reverse a singly linked list in python",
            "gpt-4o",
            "gpt-4o-mini",
            Complexity::Medium,
            MicroCents::from_cents(2),
        );

        // Near-identical prompt with slight refinement (high word overlap)
        let regret = detector.check_and_consume_regret(
            &subject,
            "how do I reverse a singly linked list in python with unit tests",
        );
        assert!(regret.is_some());
        let (band, model, _) = regret.unwrap();
        assert_eq!(band, Complexity::Medium);
        assert_eq!(model, "gpt-4o-mini");
    }
}
