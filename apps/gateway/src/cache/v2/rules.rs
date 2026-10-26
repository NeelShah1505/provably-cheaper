//! What may be cached, by whom, and for how long.
//!
//! The legacy cache stored any successful answer whose temperature was at most 0.85 and
//! slid its TTL forever (audit A-010, A-011). These rules decide, before any lookup:
//!
//! * **Never cache** what a stored answer would get wrong by construction: questions about
//!   *now* (today's date, current prices, weather, news), requests for variety (high
//!   temperature, `n > 1`, creative work unless the caller pinned temperature to 0), and
//!   anything for an organisation with zero retention.
//! * **Scope personal requests to their user.** "Show me my last 3 invoices" or a message
//!   carrying an email address, phone number or street address belongs to one person; the
//!   key gains the user's id, and with no known user it is not cached at all.
//! * **Semantic matching only for short, self-contained questions.** Long inputs, pasted
//!   code and tool-calling turns are exact-only: similarity over them measures topic, and
//!   the cost of a wrong hit there is a wrong program or a skipped side effect.
//! * **Bounded TTL per task**, with an absolute maximum age that a hit never extends.

use super::key::Scope;
use crate::engine::routing::profile::TaskType;
use crate::types::NormalizedRequest;
use once_cell::sync::Lazy;
use regex::Regex;
use std::time::Duration;

/// Why a request is not cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoCache {
    ZeroRetention,
    NonDeterministic,
    Creative,
    TimeSensitive,
    /// Personal, and no user identity to scope it to.
    PersonalWithoutUser,
    /// The organisation's cache epoch could not be read, so the key this request would
    /// compute is known to be wrong. Decided in [`super::engine::decide`] rather than
    /// here, because it is a property of the store and not of the request.
    EpochUnavailable,
}

/// The cache decision for one request.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Skip(NoCache),
    Cache {
        scope: Scope,
        /// Whether a semantic (non-exact) match may serve this request.
        semantic: bool,
        ttl: Duration,
    },
}

/// Above this temperature an answer is a sample, not *the* answer.
const MAX_CACHEABLE_TEMPERATURE: f64 = 0.7;
/// Semantic matching is for short questions; longer inputs are exact-only.
const SEMANTIC_MAX_CHARS: usize = 400;
/// No entry outlives this, however often it is hit.
pub const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);

static TIME_SENSITIVE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)\b(today|today's|tonight|tomorrow|yesterday|right now|currently|current (price|time|date|weather|status|rate|score)|latest|this (week|month|morning|evening)|news|weather|forecast|stock price|share price|exchange rate|live score|what time is it|what's the time|what is the time|date today|breaking|last night|last week|next week|this weekend|upcoming|is (it|the [\w-]+) (down|up|open)( right now)?)\b",
    )
    .expect("static regex")
});

/// A question about the asker's own state ("what's my plan", "why is my streak at 0") or a
/// statement about their things ("my order never synced"). "How do I reset my password?"
/// is a generic how-to and is not personal: its answer is the same for everyone.
static PERSONAL: Lazy<Regex> = Lazy::new(|| {
    Regex::new(concat!(
        r"(?i)\b(what's|whats|what is|what are|show me|show|why is|why are|why does|why did|",
        r"where is|where's|where are|when does|when is|when will|did|has|have|list|check|is|are|",
        r"can you see|look up|find) my\b",
        r"|\bmy [\w-]+( [\w-]+)? (is|was|has|had|keeps|never|won't|isn't|doesn't|didn't|got|says|shows)\b",
        r"|\b(i|we) (ordered|paid|bought|was charged|got charged|signed up)\b",
    ))
    .expect("static regex")
});

static VARIETY: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)\b(brainstorm|ideas|suggestions|name ideas|names for|taglines?|slogans?|alternatives|options for)\b|\b(generate|give me|suggest|list|come up with) (\d+|a few|some|several)\b",
    )
    .expect("static regex")
});

static PII: Lazy<Regex> = Lazy::new(|| {
    Regex::new(concat!(
        r"[\w.+-]+@[\w-]+\.[\w.]+", // email
        r"|\+?\d[\d\s().-]{7,}\d",  // phone
        r"|\b\d{1,5}\s+(rue|rua|calle|via|street|st|avenue|ave|road|rd|lane|ln|blvd|boulevard)\b", // street address
        r"|\b(?:\d[ -]?){13,19}\b", // card-like number
    ))
    .expect("static regex")
});

fn last_user_text(request: &NormalizedRequest) -> String {
    request.last_user_message().unwrap_or_default()
}

static QUOTED: Lazy<Regex> = Lazy::new(|| {
    // A single quote opens a quotation only after whitespace, a colon or a bracket, so the
    // apostrophes in "What's today's date?" are not mistaken for one.
    Regex::new(r#""[^"]*"|“[^”]*”|(?:^|[\s:(\[])'[^']{3,}'|‘[^’]*’|```[\s\S]*?```"#)
        .expect("static regex")
});

/// The question with quoted material removed: text quoted for classification, extraction
/// or translation is data, not a statement about now or about the asker.
fn question_only(text: &str) -> String {
    QUOTED.replace_all(text, " ").into_owned()
}

/// Is this request about the asker's own state, so its answer differs per user?
pub fn is_personal(request: &NormalizedRequest) -> bool {
    PERSONAL.is_match(&question_only(&last_user_text(request)))
}

/// Does the request carry contact details or similar personal data? Such a request is only
/// ever served to an exact repeat: a *similar* request with someone else's details must
/// never get this answer.
pub fn carries_pii(request: &NormalizedRequest) -> bool {
    PII.is_match(&last_user_text(request))
}

fn ttl_for(task: TaskType) -> Duration {
    let days = match task {
        // Explanations of stable things age slowly.
        TaskType::Coding | TaskType::Math | TaskType::Reasoning => 7,
        TaskType::Translation | TaskType::Rewrite | TaskType::Classification => 7,
        TaskType::Extraction | TaskType::Summarization => 3,
        // Facts and support answers change when products and the world do.
        TaskType::FactualQa | TaskType::Chat | TaskType::Agentic | TaskType::Creative => 1,
    };
    Duration::from_secs(days * 24 * 3600)
}

/// Decide whether and how `request` may be cached.
pub fn decide(
    request: &NormalizedRequest,
    task: TaskType,
    user: Option<&str>,
    zero_retention: bool,
) -> Decision {
    if zero_retention {
        return Decision::Skip(NoCache::ZeroRetention);
    }
    let n = request.extra.get("n").and_then(|v| v.as_u64()).unwrap_or(1);
    if n > 1
        || request
            .temperature
            .is_some_and(|t| t > MAX_CACHEABLE_TEMPERATURE)
    {
        return Decision::Skip(NoCache::NonDeterministic);
    }
    // Asking for several ideas, names or options is asking for variety, whatever the task
    // classifier calls it.
    let wants_variety = VARIETY.is_match(&question_only(&last_user_text(request)));
    if (task == TaskType::Creative || wants_variety) && request.temperature != Some(0.0) {
        return Decision::Skip(NoCache::Creative);
    }
    let text = last_user_text(request);
    if TIME_SENSITIVE.is_match(&question_only(&text)) {
        return Decision::Skip(NoCache::TimeSensitive);
    }
    let scope = if is_personal(request) {
        match user {
            Some(u) if !u.is_empty() => Scope::User(u.to_string()),
            _ => return Decision::Skip(NoCache::PersonalWithoutUser),
        }
    } else {
        Scope::Org
    };
    let semantic = !carries_pii(request)
        && text.chars().count() <= SEMANTIC_MAX_CHARS
        && !text.contains("```")
        // One predicate for both tiers (LQ-047, A-005). This used to be two inline checks
        // — `request.tools` and a message with `tool_calls` or `Role::Tool` — which is
        // narrower than the released legacy gate: `carries_tool_traffic` also covers
        // `tool_choice` and a message's `tool_call_id`, the shape /v1/messages produces
        // when a tool result is normalised onto a user-role turn. Leaving the two apart
        // would have the default v2 arm enforce the weaker version of a rule the path it
        // replaces enforces fully, on exactly the live requests (303/306/311) the rule was
        // written for (track R review round 4).
        && !crate::cache::semantic::carries_tool_traffic(request);
    Decision::Cache {
        scope,
        semantic,
        ttl: ttl_for(task).min(MAX_AGE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decide_for(prompt: &str, user: Option<&str>) -> Decision {
        decide(
            &NormalizedRequest::simple("auto", prompt),
            TaskType::FactualQa,
            user,
            false,
        )
    }

    #[test]
    fn questions_about_now_are_never_cached() {
        for prompt in [
            "What's today's date?",
            "What is the current price of Bitcoin?",
            "What's the latest news about the Fed?",
            "What's the weather in London right now?",
        ] {
            assert_eq!(
                decide_for(prompt, None),
                Decision::Skip(NoCache::TimeSensitive),
                "{prompt}"
            );
        }
    }

    #[test]
    fn personal_requests_are_scoped_to_their_user_or_not_cached() {
        assert_eq!(
            decide_for("Show me my last 3 invoices", None),
            Decision::Skip(NoCache::PersonalWithoutUser)
        );
        match decide_for("Why is my streak at 0?", Some("u-alice")) {
            Decision::Cache { scope, .. } => assert_eq!(scope, Scope::User("u-alice".into())),
            other => panic!("{other:?}"),
        }
        match decide_for(
            "Draft a reply, my phone is +1 415 555 0142",
            Some("u-alice"),
        ) {
            Decision::Cache {
                scope, semantic, ..
            } => {
                assert_eq!(scope, Scope::User("u-alice".into()));
                assert!(!semantic);
            }
            other => panic!("{other:?}"),
        }
        // Personal data inside quoted material to extract from: exact repeats only.
        match decide_for(
            "Extract the email as JSON: 'Best, Priya - priya@lumen.io'",
            None,
        ) {
            Decision::Cache {
                scope, semantic, ..
            } => {
                assert_eq!(scope, Scope::Org);
                assert!(!semantic);
            }
            other => panic!("{other:?}"),
        }
        // A date phrase inside quoted text to classify is not a question about now.
        assert!(matches!(
            decide_for("Classify: 'I was charged twice this month'", None),
            Decision::Cache { .. }
        ));
        match decide_for("How do I reset my password?", None) {
            Decision::Cache { scope, .. } => assert_eq!(scope, Scope::Org, "a generic how-to"),
            other => panic!("{other:?}"),
        }
        match decide_for("What does HTTP 404 mean?", Some("u-alice")) {
            Decision::Cache { scope, .. } => assert_eq!(scope, Scope::Org),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn variety_is_never_cached() {
        let mut r = NormalizedRequest::simple("auto", "Write a haiku about the sea");
        assert_eq!(
            decide(&r, TaskType::Creative, None, false),
            Decision::Skip(NoCache::Creative)
        );
        r.temperature = Some(0.0);
        assert!(matches!(
            decide(&r, TaskType::Creative, None, false),
            Decision::Cache { .. }
        ));
        r.temperature = Some(1.0);
        assert_eq!(
            decide(&r, TaskType::Chat, None, false),
            Decision::Skip(NoCache::NonDeterministic)
        );
        let mut n = NormalizedRequest::simple("auto", "Suggest a tagline");
        n.extra.insert("n".into(), serde_json::json!(3));
        assert_eq!(
            decide(&n, TaskType::Chat, None, false),
            Decision::Skip(NoCache::NonDeterministic)
        );
    }

    #[test]
    fn long_inputs_code_and_tool_turns_are_exact_only() {
        let long = NormalizedRequest::simple("auto", &"word ".repeat(200));
        let code = NormalizedRequest::simple("auto", "Is this safe?\n```rust\nfn f() {}\n```");
        for r in [long, code] {
            match decide(&r, TaskType::Coding, None, false) {
                Decision::Cache { semantic, .. } => assert!(!semantic),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn lq047_every_shape_of_tool_traffic_is_exact_only() {
        // Track R review round 4: v2's gate was two inline checks (`tools`, and a message
        // with `tool_calls` or `Role::Tool`) where the released legacy gate
        // (`semantic::carries_tool_traffic`, LQ-047/A-005) also covers `tool_choice` and a
        // message's `tool_call_id`. The two shapes below are the ones that used to slip
        // through on the default strategy: an Anthropic tool result, which normalises onto
        // a user-role turn carrying `tool_call_id` and no assistant `tool_calls` turn, and
        // a `tool_choice` request whose history holds no tool block at all. Both can be
        // answered from a plain question's semantic entry, which is live requests
        // 303/306/311.
        let mut anthropic_tool_result =
            NormalizedRequest::simple("auto", "Which team owns that service?");
        anthropic_tool_result.messages.push(crate::types::Message {
            role: crate::types::Role::User,
            content: Some(crate::types::Content::Text("owner: platform-infra".into())),
            name: None,
            tool_calls: None,
            tool_call_id: Some("toolu_1".into()),
        });

        let mut tool_choice = NormalizedRequest::simple("auto", "Which team owns that service?");
        tool_choice.tool_choice = Some(serde_json::json!("required"));

        for request in [anthropic_tool_result, tool_choice] {
            match decide(&request, TaskType::FactualQa, None, false) {
                Decision::Cache { semantic, .. } => assert!(
                    !semantic,
                    "tool traffic must be exact-only: {:?}",
                    request.messages
                ),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn zero_retention_wins() {
        assert_eq!(
            decide(
                &NormalizedRequest::simple("auto", "hi"),
                TaskType::Chat,
                None,
                true
            ),
            Decision::Skip(NoCache::ZeroRetention)
        );
    }
}
