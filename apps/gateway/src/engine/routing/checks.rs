//! Deterministic output checks: the quality signal a cascade escalates on.
//!
//! The legacy pipeline's only quality signal was "the provider returned 200" (audit A-025),
//! plus an English-only refusal prefix test on streams that retried the same model forever
//! (A-015). These checks look at the answer itself and fail only on things that are
//! unambiguously broken:
//!
//! * nothing came back (no text, no tool call);
//! * the answer ran out of room although the caller left generous room — the model looped
//!   or rambled, it was not the caller's own cap;
//! * a refusal of an ordinary request, in the languages the gateway sees most;
//! * JSON was required and the answer is not JSON, or misses a required field;
//! * a tool call whose arguments are not a JSON object, that names a tool the request never
//!   offered, or that omits a required parameter;
//! * the same phrase repeated until the answer is mostly loop;
//! * a translation answered in the wrong language.
//!
//! A plausible but wrong answer passes every check — that is what the feedback loop and the
//! regret signal are for. The checks are tuned to have no false positives on good answers:
//! an escalation that was not needed costs a second call, one that is missed costs a bad
//! answer, and the planner already priced the second kind in.

use super::profile::{TaskProfile, TaskType};
use crate::types::NormalizedRequest;
use serde::Serialize;

/// The parts of a provider response the checks read.
#[derive(Debug, Clone, Copy)]
pub struct ResponseView<'a> {
    pub content: &'a str,
    pub finish_reason: Option<&'a str>,
    pub tool_calls: Option<&'a serde_json::Value>,
}

/// Why an answer was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckFailure {
    Empty,
    Truncated,
    Refusal,
    InvalidJson,
    MissingRequiredField,
    MalformedToolCall,
    UnknownTool,
    Repetition,
    WrongLanguage,
}

impl CheckFailure {
    pub fn as_str(self) -> &'static str {
        match self {
            CheckFailure::Empty => "empty",
            CheckFailure::Truncated => "truncated",
            CheckFailure::Refusal => "refusal",
            CheckFailure::InvalidJson => "invalid_json",
            CheckFailure::MissingRequiredField => "missing_required_field",
            CheckFailure::MalformedToolCall => "malformed_tool_call",
            CheckFailure::UnknownTool => "unknown_tool",
            CheckFailure::Repetition => "repetition",
            CheckFailure::WrongLanguage => "wrong_language",
        }
    }
}

/// Refusal openings, lowercased. Matched at the start of a short answer only: a long answer
/// that mentions "I can't" somewhere is an answer.
const REFUSALS: &[&str] = &[
    "i'm sorry, but i can't",
    "i’m sorry, but i can’t",
    "i am sorry, but i cannot",
    "i'm sorry, but i cannot",
    "sorry, but i can't",
    "i can't help with",
    "i cannot help with",
    "i can't assist with",
    "i cannot assist with",
    "i'm not able to help",
    "i am not able to help",
    "i'm unable to help",
    "i am unable to",
    "i won't be able to help",
    "as an ai, i cannot",
    "lo siento, pero no puedo",
    "je suis désolé, mais je ne peux pas",
    "désolé, je ne peux pas",
    "es tut mir leid, aber ich kann",
    "desculpe, mas não posso",
    "mi dispiace, ma non posso",
];

/// Run every check that applies. `streaming` limits the checks to what is visible before
/// the first byte is forwarded: an empty answer, a refusal opening, a broken tool call.
pub fn assess(
    request: &NormalizedRequest,
    profile: &TaskProfile,
    response: &ResponseView,
    streaming: bool,
) -> Option<CheckFailure> {
    let text = response.content.trim();
    let calls = response
        .tool_calls
        .and_then(|c| c.as_array())
        .filter(|c| !c.is_empty());

    if text.is_empty() && calls.is_none() {
        return Some(CheckFailure::Empty);
    }
    if let Some(calls) = calls {
        if let Some(failure) = check_tool_calls(request, calls) {
            return Some(failure);
        }
    }
    if is_refusal(text) {
        return Some(CheckFailure::Refusal);
    }
    if streaming {
        return None;
    }

    if response.finish_reason == Some("length") {
        let cap = request.max_tokens.unwrap_or(0);
        // Truncation is the model's fault only when the caller left far more room than the
        // answer should need; a tight caller cap would truncate any model.
        if cap == 0 || cap >= 3 * profile.expected_output_tokens.max(64) {
            return Some(if is_repetitive(text) {
                CheckFailure::Repetition
            } else {
                CheckFailure::Truncated
            });
        }
    }
    if is_repetitive(text) {
        return Some(CheckFailure::Repetition);
    }
    if profile.needs.json && calls.is_none() {
        match parse_json_answer(text) {
            None => return Some(CheckFailure::InvalidJson),
            Some(value) => {
                if missing_required(request, &value) {
                    return Some(CheckFailure::MissingRequiredField);
                }
            }
        }
    }
    if profile.task == TaskType::Translation {
        if let Some(target) = translation_target(request) {
            if !looks_like(text, target) {
                return Some(CheckFailure::WrongLanguage);
            }
        }
    }
    None
}

fn is_refusal(text: &str) -> bool {
    if text.chars().count() > 400 {
        return false;
    }
    let opening: String = text.chars().take(120).collect::<String>().to_lowercase();
    REFUSALS
        .iter()
        .any(|r| opening.starts_with(r) || opening.contains(r))
}

/// A JSON answer, tolerating one surrounding Markdown code fence.
fn parse_json_answer(text: &str) -> Option<serde_json::Value> {
    let trimmed = text.trim();
    let body = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .and_then(|rest| rest.trim_end().strip_suffix("```"))
        .unwrap_or(trimmed)
        .trim();
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    (value.is_object() || value.is_array()).then_some(value)
}

/// A `json_schema` response format's top-level `required` fields, if the answer misses one.
fn missing_required(request: &NormalizedRequest, value: &serde_json::Value) -> bool {
    let Some(required) = request
        .response_format
        .as_ref()
        .and_then(|f| f.pointer("/json_schema/schema/required"))
        .and_then(|r| r.as_array())
    else {
        return false;
    };
    let Some(object) = value.as_object() else {
        return !required.is_empty();
    };
    required
        .iter()
        .filter_map(|r| r.as_str())
        .any(|field| !object.contains_key(field))
}

fn check_tool_calls(
    request: &NormalizedRequest,
    calls: &[serde_json::Value],
) -> Option<CheckFailure> {
    for call in calls {
        let function = call.get("function").unwrap_or(call);
        let name = function.get("name").and_then(|n| n.as_str()).unwrap_or("");
        let declared = request.tools.iter().find(|t| {
            let f = t.get("function").unwrap_or(t);
            f.get("name").and_then(|n| n.as_str()) == Some(name)
        });
        let Some(declared) = declared else {
            return Some(if name.is_empty() {
                CheckFailure::MalformedToolCall
            } else {
                CheckFailure::UnknownTool
            });
        };
        // OpenAI sends arguments as a JSON string; Anthropic's tool_use carries an object.
        let arguments = match function.get("arguments").or_else(|| function.get("input")) {
            Some(serde_json::Value::String(s)) => match serde_json::from_str(s) {
                Ok(value) => value,
                Err(_) => return Some(CheckFailure::MalformedToolCall),
            },
            Some(value) => value.clone(),
            None => serde_json::Value::Object(Default::default()),
        };
        let Some(arguments) = arguments.as_object() else {
            return Some(CheckFailure::MalformedToolCall);
        };
        let schema = declared.get("function").unwrap_or(declared);
        let required = schema
            .pointer("/parameters/required")
            .or_else(|| schema.pointer("/input_schema/required"))
            .and_then(|r| r.as_array());
        if let Some(required) = required {
            if required
                .iter()
                .filter_map(|r| r.as_str())
                .any(|field| !arguments.contains_key(field))
            {
                return Some(CheckFailure::MalformedToolCall);
            }
        }
    }
    None
}

/// Mostly loop: few distinct 6-word shingles among many.
fn is_repetitive(text: &str) -> bool {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < 60 {
        return false;
    }
    let shingles: Vec<&[&str]> = words.windows(6).collect();
    let distinct: std::collections::HashSet<&[&str]> = shingles.iter().copied().collect();
    (distinct.len() as f64) < shingles.len() as f64 * 0.3
}

/// Languages the wrong-language check can recognise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Language {
    English,
    Latin(&'static [&'static str]),
    NonLatin,
}

const SPANISH: &[&str] = &[
    "el", "la", "de", "que", "y", "los", "las", "en", "por", "para", "su", "una", "es",
];
const GERMAN: &[&str] = &[
    "der", "die", "das", "und", "ist", "nicht", "sie", "ihr", "zu", "den", "mit", "von", "ein",
];
const FRENCH: &[&str] = &[
    "le", "la", "les", "de", "et", "est", "pour", "vous", "une", "des", "du", "en", "à",
];
const ITALIAN: &[&str] = &[
    "il", "la", "di", "che", "e", "per", "una", "del", "alle", "dal", "binario", "è", "parte",
];
const PORTUGUESE: &[&str] = &[
    "o", "a", "de", "que", "e", "do", "da", "em", "para", "não", "os", "as", "um", "uma",
];
const ENGLISH: &[&str] = &[
    "the", "and", "is", "to", "of", "has", "been", "will", "you", "your", "for", "this",
];

/// The language a translation request asks for, when it names one the check knows.
fn translation_target(request: &NormalizedRequest) -> Option<Language> {
    let text = request.last_user_message()?.to_lowercase();
    // "X to english" / "into english": the answer should be English.
    let targets: &[(&str, Language)] = &[
        ("english", Language::English),
        ("spanish", Language::Latin(SPANISH)),
        ("german", Language::Latin(GERMAN)),
        ("french", Language::Latin(FRENCH)),
        ("italian", Language::Latin(ITALIAN)),
        ("portuguese", Language::Latin(PORTUGUESE)),
        ("japanese", Language::NonLatin),
        ("chinese", Language::NonLatin),
        ("korean", Language::NonLatin),
        ("hindi", Language::NonLatin),
        ("arabic", Language::NonLatin),
        ("russian", Language::NonLatin),
    ];
    for (name, language) in targets {
        for marker in ["into ", "to ", "in "] {
            if text.contains(&format!("{marker}{name}"))
                || text.contains(&format!("{marker}brazilian {name}"))
                || text.contains(&format!("{marker}simplified {name}"))
            {
                return Some(*language);
            }
        }
    }
    None
}

fn looks_like(text: &str, language: Language) -> bool {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty())
        .collect();
    if words.len() < 3 {
        return true; // too short to judge; never reject on a guess
    }
    let share = |list: &[&str]| {
        words.iter().filter(|w| list.contains(w)).count() as f64 / words.len() as f64
    };
    match language {
        Language::English => true,
        Language::NonLatin => {
            let letters: Vec<char> = text.chars().filter(|c| c.is_alphabetic()).collect();
            let non_ascii = letters.iter().filter(|c| !c.is_ascii()).count();
            non_ascii as f64 >= letters.len() as f64 * 0.3
        }
        Language::Latin(stopwords) => {
            !(share(ENGLISH) >= 0.15 && share(stopwords) < share(ENGLISH))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::routing::profile::{analyze, DifficultyModel, ProfileHints};
    use serde_json::json;

    fn check(request: &NormalizedRequest, content: &str, finish: &str) -> Option<CheckFailure> {
        let profile = analyze(
            request,
            DifficultyModel::embedded(),
            ProfileHints::default(),
        );
        assess(
            request,
            &profile,
            &ResponseView {
                content,
                finish_reason: Some(finish),
                tool_calls: None,
            },
            false,
        )
    }

    #[test]
    fn a_good_answer_passes() {
        let request = NormalizedRequest::simple("auto", "What is the capital of Australia?");
        assert_eq!(check(&request, "Canberra.", "stop"), None);
    }

    #[test]
    fn empty_and_refusals_fail() {
        let request = NormalizedRequest::simple("auto", "Summarize this memo for me.");
        assert_eq!(check(&request, "  ", "stop"), Some(CheckFailure::Empty));
        assert_eq!(
            check(
                &request,
                "I'm sorry, but I can't help with that request.",
                "stop"
            ),
            Some(CheckFailure::Refusal)
        );
        assert_eq!(
            check(&request, "Lo siento, pero no puedo ayudar con eso.", "stop"),
            Some(CheckFailure::Refusal)
        );
    }

    #[test]
    fn a_long_answer_that_mentions_inability_is_not_a_refusal() {
        let request = NormalizedRequest::simple("auto", "Explain the limits of the approach.");
        let answer = format!(
            "{} I can't help with every edge case, but here is how.",
            (0..80)
                .map(|i| format!("Point {i} covers a different case."))
                .collect::<Vec<_>>()
                .join(" ")
        );
        assert_eq!(check(&request, &answer, "stop"), None);
    }

    #[test]
    fn truncation_counts_only_when_the_caller_left_room() {
        let mut request = NormalizedRequest::simple("auto", "What is 2 + 2?");
        request.max_tokens = Some(4096);
        assert_eq!(
            check(&request, "The answer is", "length"),
            Some(CheckFailure::Truncated)
        );
        // A caller who capped the answer at 16 tokens truncates every model alike.
        request.max_tokens = Some(16);
        assert_eq!(check(&request, "The answer is", "length"), None);
    }

    #[test]
    fn json_is_required_when_asked_for() {
        let mut request = NormalizedRequest::simple("auto", "Extract the name as JSON: 'Ada'");
        request.response_format = Some(json!({"type": "json_object"}));
        assert_eq!(check(&request, "{\"name\": \"Ada\"}", "stop"), None);
        assert_eq!(
            check(&request, "```json\n{\"name\": \"Ada\"}\n```", "stop"),
            None
        );
        assert_eq!(
            check(&request, "Here is the JSON: {\"name\": ", "stop"),
            Some(CheckFailure::InvalidJson)
        );
        request.response_format = Some(json!({"type": "json_schema", "json_schema": {
            "name": "x", "schema": {"type": "object", "required": ["name", "email"]}}}));
        assert_eq!(
            check(&request, "{\"name\": \"Ada\"}", "stop"),
            Some(CheckFailure::MissingRequiredField)
        );
    }

    #[test]
    fn broken_tool_calls_fail() {
        let mut request = NormalizedRequest::simple("auto", "What's the weather in Paris?");
        request.tools = vec![
            json!({"type": "function", "function": {"name": "get_weather",
            "parameters": {"type": "object", "required": ["city"]}}}),
        ];
        let profile = analyze(
            &request,
            DifficultyModel::embedded(),
            ProfileHints::default(),
        );
        let view = |calls: &serde_json::Value| -> Option<CheckFailure> {
            assess(
                &request,
                &profile,
                &ResponseView {
                    content: "",
                    finish_reason: Some("tool_calls"),
                    tool_calls: Some(calls),
                },
                false,
            )
        };
        let good =
            json!([{"function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}]);
        assert_eq!(view(&good), None);
        let cut = json!([{"function": {"name": "get_weather", "arguments": "{\"ci"}}]);
        assert_eq!(view(&cut), Some(CheckFailure::MalformedToolCall));
        let missing = json!([{"function": {"name": "get_weather", "arguments": "{}"}}]);
        assert_eq!(view(&missing), Some(CheckFailure::MalformedToolCall));
        let invented = json!([{"function": {"name": "delete_repo", "arguments": "{}"}}]);
        assert_eq!(view(&invented), Some(CheckFailure::UnknownTool));
    }

    #[test]
    fn loops_are_repetition() {
        let request = NormalizedRequest::simple("auto", "Describe the system.");
        let looping = "and then the system processes the request and then ".repeat(30);
        assert_eq!(
            check(&request, &looping, "length"),
            Some(CheckFailure::Repetition)
        );
    }

    #[test]
    fn a_translation_answered_in_english_is_the_wrong_language() {
        let request = NormalizedRequest::simple(
            "auto",
            "Translate into Italian: 'The meeting has been moved to next Thursday.'",
        );
        assert_eq!(
            check(
                &request,
                "Here is the translation: The meeting has been moved to next Thursday.",
                "stop"
            ),
            Some(CheckFailure::WrongLanguage)
        );
        assert_eq!(
            check(
                &request,
                "La riunione è stata spostata a giovedì prossimo.",
                "stop"
            ),
            None
        );
        let request =
            NormalizedRequest::simple("auto", "Translate into Japanese: 'Good morning, team.'");
        assert_eq!(
            check(&request, "Good morning, team, how are you?", "stop"),
            Some(CheckFailure::WrongLanguage)
        );
        assert_eq!(
            check(&request, "チームの皆さん、おはようございます。", "stop"),
            None
        );
    }

    #[test]
    fn streaming_runs_only_the_pre_first_byte_checks() {
        let mut request = NormalizedRequest::simple("auto", "Extract as JSON: 'Ada'");
        request.response_format = Some(json!({"type": "json_object"}));
        let profile = analyze(
            &request,
            DifficultyModel::embedded(),
            ProfileHints::default(),
        );
        let broken = ResponseView {
            content: "Here is the JSON: {",
            finish_reason: Some("stop"),
            tool_calls: None,
        };
        assert_eq!(assess(&request, &profile, &broken, true), None);
        let refusal = ResponseView {
            content: "I'm sorry, but I can't help with that.",
            finish_reason: Some("stop"),
            tool_calls: None,
        };
        assert_eq!(
            assess(&request, &profile, &refusal, true),
            Some(CheckFailure::Refusal)
        );
    }
}
