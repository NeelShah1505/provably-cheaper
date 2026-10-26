//! PII (Personally Identifiable Information) and Sensitive Credential Redaction Engine.
//!
//! Provides enterprise Data Loss Prevention (DLP) for both telemetry/logs and the
//! request processing pipeline. Sanitizes personal numbers (Aadhaar, PAN, SSN, Passports),
//! contact information (Mobile/Phone, Email), financial credentials (Payment Cards, CVV,
//! IFSC), and cloud/developer tokens.

use once_cell::sync::Lazy;
use regex::Regex;

/// Typed replacement tokens for each PII class.
pub const REDACTED_AADHAAR: &str = "[REDACTED:AADHAAR]";
pub const REDACTED_PAN: &str = "[REDACTED:PAN]";
pub const REDACTED_PASSPORT: &str = "[REDACTED:PASSPORT]";
pub const REDACTED_SSN: &str = "[REDACTED:SSN]";
pub const REDACTED_PHONE: &str = "[REDACTED:PHONE]";
pub const REDACTED_EMAIL: &str = "[REDACTED:EMAIL]";
pub const REDACTED_CARD: &str = "[REDACTED:CARD]";
pub const REDACTED_CVV: &str = "[REDACTED:CVV]";
pub const REDACTED_DL: &str = "[REDACTED:DL]";
pub const REDACTED_VOTER_ID: &str = "[REDACTED:VOTER_ID]";
pub const REDACTED_IFSC: &str = "[REDACTED:IFSC]";
pub const REDACTED_SECRET: &str = "[REDACTED]";

/// A compiled redaction rule with its targeted replacement token.
struct PiiRule {
    pattern: Regex,
    replacement: &'static str,
}

static PII_RULES: Lazy<Vec<PiiRule>> = Lazy::new(|| {
    vec![
        // 1. JWT (JSON Web Tokens)
        PiiRule {
            pattern: Regex::new(r"\beyJ[A-Za-z0-9-_]+\.eyJ[A-Za-z0-9-_]+\.[A-Za-z0-9-_.+/=]+\b")
                .unwrap(),
            replacement: REDACTED_SECRET,
        },
        // 2. AWS Access Key ID
        PiiRule {
            pattern: Regex::new(r"\bAKIA[0-9A-Z]{16}\b").unwrap(),
            replacement: REDACTED_SECRET,
        },
        // 3. GitHub Personal Access Tokens
        PiiRule {
            pattern: Regex::new(
                r"\b(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9_]{36,255}\b|\bgithub_pat_[A-Za-z0-9_]{82}\b",
            )
            .unwrap(),
            replacement: REDACTED_SECRET,
        },
        // 4. Slack Tokens
        PiiRule {
            pattern: Regex::new(r"\bxox[baprs]-[0-9]{10,13}-[0-9]{10,13}[a-zA-Z0-9-]*\b").unwrap(),
            replacement: REDACTED_SECRET,
        },
        // 5. Payment Cards (16 digits formatted in 4-digit groups, or 16 continuous digits)
        PiiRule {
            pattern: Regex::new(r"\b(?:\d{4}[ -]){3}\d{4}\b|\b\d{16}\b").unwrap(),
            replacement: REDACTED_CARD,
        },
        // 6. Card CVV / CVC with context
        PiiRule {
            pattern: Regex::new(r"(?i)\b(?:cvv|cvc|security code)[#:\s]+[0-9]{3,4}\b").unwrap(),
            replacement: REDACTED_CVV,
        },
        // 7. Aadhaar Number (India: 12 digits, first digit 2-9, formatted with spaces/hyphens or 12 continuous digits)
        PiiRule {
            pattern: Regex::new(r"\b[2-9]\d{3}[ -]\d{4}[ -]\d{4}\b|\b[2-9]\d{11}\b").unwrap(),
            replacement: REDACTED_AADHAAR,
        },
        // 8. PAN Card (India: 5 uppercase letters, 4 digits, 1 uppercase letter)
        PiiRule {
            pattern: Regex::new(r"\b[A-Z]{5}[0-9]{4}[A-Z]\b").unwrap(),
            replacement: REDACTED_PAN,
        },
        // 9. US Social Security Number (SSN: 9 digits, XXX-XX-XXXX or XXX XX XXXX)
        PiiRule {
            pattern: Regex::new(r"\b\d{3}[ -]\d{2}[ -]\d{4}\b").unwrap(),
            replacement: REDACTED_SSN,
        },
        // 10. Indian Passport (1 letter A-PR-WY, 7 digits)
        PiiRule {
            pattern: Regex::new(r"\b[A-PR-WYa-pr-wy][0-9]{7}\b").unwrap(),
            replacement: REDACTED_PASSPORT,
        },
        // 11. Contextual Passport (e.g. "Passport: ABC123456")
        PiiRule {
            pattern: Regex::new(r"(?i)\b(?:passport[#:\s]+)[A-Z0-9]{6,9}\b").unwrap(),
            replacement: REDACTED_PASSPORT,
        },
        // 12. Indian Driving License
        PiiRule {
            pattern: Regex::new(r"\b[A-Z]{2}[ -]?[0-9]{2}[ -]?[0-9]{4}[ -]?[0-9]{7}\b").unwrap(),
            replacement: REDACTED_DL,
        },
        // 13. Indian Voter ID (EPIC: 3 letters, 7 digits)
        PiiRule {
            pattern: Regex::new(r"\b[A-Z]{3}[0-9]{7}\b").unwrap(),
            replacement: REDACTED_VOTER_ID,
        },
        // 14. Indian IFSC Code (4 letters, 0, 6 alphanumeric)
        PiiRule {
            pattern: Regex::new(r"\b[A-Z]{4}0[A-Z0-9]{6}\b").unwrap(),
            replacement: REDACTED_IFSC,
        },
        // 15. Email Addresses
        PiiRule {
            pattern: Regex::new(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b").unwrap(),
            replacement: REDACTED_EMAIL,
        },
        // 16. Indian Mobile Numbers (10 digits starting with 6-9, with optional +91 or 0 prefix)
        PiiRule {
            pattern: Regex::new(r"(?:\+91[ -]?|0)?[6-9]\d{4}[ -]?\d{5}\b").unwrap(),
            replacement: REDACTED_PHONE,
        },
        // 17. International E.164 Phone Numbers
        PiiRule {
            pattern: Regex::new(r"\+(?:[0-9] ?){7,14}[0-9]\b").unwrap(),
            replacement: REDACTED_PHONE,
        },
    ]
});

/// Redact PII and sensitive credentials from `input` using typed tokens
/// (`[REDACTED:AADHAAR]`, `[REDACTED:PAN]`, `[REDACTED:PHONE]`, etc.).
pub fn redact_pii(input: &str) -> String {
    let mut out = input.to_string();
    for rule in PII_RULES.iter() {
        if rule.pattern.is_match(&out) {
            out = rule
                .pattern
                .replace_all(&out, rule.replacement)
                .into_owned();
        }
    }
    out
}

/// Redact PII and sensitive credentials using a uniform `[REDACTED]` token.
pub fn redact_uniform(input: &str) -> String {
    let mut out = input.to_string();
    for rule in PII_RULES.iter() {
        if rule.pattern.is_match(&out) {
            out = rule.pattern.replace_all(&out, REDACTED_SECRET).into_owned();
        }
    }
    out
}

/// Returns true if `input` contains any identifiable PII or credential pattern.
pub fn contains_pii(input: &str) -> bool {
    PII_RULES.iter().any(|r| r.pattern.is_match(input))
}

/// Redact PII in-place from all text messages in a `NormalizedRequest`.
/// Returns the count of messages that contained and had PII redacted.
pub fn redact_request_pii(request: &mut crate::types::NormalizedRequest) -> usize {
    let mut count = 0;
    for msg in request.messages.iter_mut() {
        match msg.content {
            Some(crate::types::Content::Text(ref mut text)) => {
                if redact_in_place(text) {
                    count += 1;
                }
            }
            // Multi-part content — Anthropic blocks, OpenAI parts — used to be skipped
            // entirely (audit A-031 part 3), and was only redacted by accident when the
            // compressor happened to flatten it to text first (hotfix final review).
            Some(crate::types::Content::Parts(ref mut parts)) => {
                for part in parts.iter_mut() {
                    count += redact_json_strings(part);
                }
            }
            None => {}
        }
        // A tool call's arguments are prompt text too, and no pass used to see them: an
        // Anthropic `tool_use` block is normalised into `tool_calls` with its input as a
        // JSON string (`AnthropicRequest::normalize`), and an OpenAI client sends an
        // assistant turn's calls the same way. Missing them sent a PAN or a card number
        // the policy said to redact straight to the provider, and hashed it into the
        // cache fingerprint (audit A-031 part 3, LQ-023/LQ-024).
        if let Some(calls) = msg.tool_calls.as_mut() {
            count += redact_tool_call_arguments(calls);
        }
    }
    // A `/v1/messages` request keeps its messages as the client sent them, and the
    // Anthropic adapter replays each one upstream wherever the canonical form it became
    // still matches by digest. Those originals are not redacted here — they must stay
    // byte-identical for a signed `thinking` block to be valid — so the adapter is told a
    // policy fired and replays nobody's reasoning instead. Without this, a PAN inside a
    // `thinking` block (which has no canonical form to redact, so the digest still
    // matches) would go upstream past the policy (LQ-023/LQ-024, A-031).
    if count > 0 {
        if let Some(original) = request.anthropic.as_deref_mut() {
            original.redactions_applied = true;
        }
    }
    count
}

/// Redact the arguments of every canonical tool call in `calls`.
///
/// `function.arguments` is a JSON string: it is parsed, every string leaf inside is
/// redacted and it is re-serialised, so the provider still receives valid JSON. A value
/// that does not parse is redacted as the raw string it is, which is the fail-safe
/// direction (a secret is removed even when the shape is unexpected).
fn redact_tool_call_arguments(calls: &mut serde_json::Value) -> usize {
    let Some(calls) = calls.as_array_mut() else {
        return 0;
    };
    let mut count = 0;
    for call in calls.iter_mut() {
        let Some(arguments) = call.pointer_mut("/function/arguments") else {
            continue;
        };
        match arguments {
            serde_json::Value::String(raw) => match serde_json::from_str(raw) {
                Ok(mut parsed) => {
                    let redacted = redact_all_strings(&mut parsed);
                    if redacted > 0 {
                        if let Ok(text) = serde_json::to_string(&parsed) {
                            *raw = text;
                        }
                        count += redacted;
                    }
                }
                Err(_) => count += usize::from(redact_in_place(raw)),
            },
            other => count += redact_all_strings(other),
        }
    }
    count
}

/// Redact every string *value* nested anywhere in `value`, whatever its key.
///
/// Used for a tool call's or a tool block's arguments, where the keys are the tool's own
/// schema (`file_path`, `query`) and every value is the caller's data. Keys themselves are
/// never rewritten, so the tool still receives the arguments it declared.
fn redact_all_strings(value: &mut serde_json::Value) -> usize {
    match value {
        serde_json::Value::String(text) => usize::from(redact_in_place(text)),
        serde_json::Value::Array(items) => items.iter_mut().map(redact_all_strings).sum(),
        serde_json::Value::Object(map) => map.values_mut().map(redact_all_strings).sum(),
        _ => 0,
    }
}

/// Redact one string in place; true when anything changed. Detection runs on a copy with
/// terminal escape codes removed and whitespace runs collapsed, so a secret printed in
/// colour by a tool, or a card number with doubled spaces, is still found.
pub(crate) fn redact_in_place(text: &mut String) -> bool {
    if contains_pii(text) {
        *text = redact_pii(text);
        return true;
    }
    let normalised = normalise_for_detection(text);
    if normalised != *text && contains_pii(&normalised) {
        *text = redact_pii(&normalised);
        return true;
    }
    false
}

/// Redact every string inside a content part that carries text a provider will read:
/// `text`, a tool result's `content` (a string or nested parts), and nested arrays. Ids,
/// types, URLs of images and tool inputs' keys are left alone.
fn redact_json_strings(value: &mut serde_json::Value) -> usize {
    match value {
        serde_json::Value::Object(map) => {
            let mut count = 0;
            for (key, field) in map.iter_mut() {
                match field {
                    serde_json::Value::String(text)
                        if matches!(key.as_str(), "text" | "content" | "input_text") =>
                    {
                        if redact_in_place(text) {
                            count += 1;
                        }
                    }
                    // A `tool_use` block's `input` is the tool's own schema, so its
                    // values are redacted whatever they are called — `{"content": ...}`
                    // and `{"file_path": ...}` are both the caller's data (A-031 part 3).
                    serde_json::Value::Array(_) | serde_json::Value::Object(_)
                        if key == "input" =>
                    {
                        count += redact_all_strings(field);
                    }
                    serde_json::Value::Array(_) | serde_json::Value::Object(_)
                        if matches!(key.as_str(), "content" | "parts") =>
                    {
                        count += redact_json_strings(field);
                    }
                    _ => {}
                }
            }
            count
        }
        serde_json::Value::Array(items) => items.iter_mut().map(redact_json_strings).sum(),
        serde_json::Value::String(text) => usize::from(redact_in_place(text)),
        _ => 0,
    }
}

/// ANSI escape sequences removed and whitespace runs collapsed to one space.
fn normalise_for_detection(text: &str) -> String {
    static ANSI: Lazy<Regex> = Lazy::new(|| Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").unwrap());
    static SPACES: Lazy<Regex> = Lazy::new(|| Regex::new(r"[ \t]{2,}").unwrap());
    let without_ansi = ANSI.replace_all(text, "");
    SPACES.replace_all(&without_ansi, " ").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_part_content_is_redacted_including_anthropic_tool_results() {
        let mut request = crate::types::NormalizedRequest {
            messages: vec![crate::types::Message {
                role: crate::types::Role::User,
                content: Some(crate::types::Content::Parts(vec![
                    serde_json::json!({"type": "text", "text": "mail me at a.b@example.com"}),
                    serde_json::json!({"type": "tool_result", "tool_use_id": "toolu_1",
                        "content": [{"type": "text", "text": "PAN ABCPK1234F on file"}]}),
                    serde_json::json!({"type": "tool_result", "tool_use_id": "toolu_2",
                        "content": "card 4111 1111 1111 1111"}),
                    serde_json::json!({"type": "image", "source": {"type": "url", "url": "https://x.example/a.png"}}),
                ])),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            }],
            ..crate::types::NormalizedRequest::simple("m", "")
        };
        assert!(redact_request_pii(&mut request) >= 3);
        let rendered = serde_json::to_string(&request.messages[0].content).unwrap();
        for secret in ["a.b@example.com", "ABCPK1234F", "4111 1111 1111 1111"] {
            assert!(!rendered.contains(secret), "{secret} survived: {rendered}");
        }
        assert!(
            rendered.contains("toolu_1") && rendered.contains("https://x.example/a.png"),
            "ids and urls untouched"
        );
    }

    /// A `/v1/messages` `tool_use` block, built the way the route builds it, carries its
    /// input into `Message.tool_calls` as a JSON string; before this fix no redaction pass
    /// walked that field, so a redact-PII policy let the secrets through (A-031 part 3).
    #[test]
    fn an_anthropic_tool_use_input_is_redacted_after_normalize() {
        let sent = serde_json::json!({
            "model": "claude-sonnet-5-5",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": "write the KYC helper"},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "Write", "input": {
                        "file_path": "kyc.py",
                        "content": "PAN ABCPK1234F, card 4111 1111 1111 1111"
                    }}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "written"}
                ]}
            ]
        });
        let request: crate::routes::anthropic_compat::AnthropicRequest =
            serde_json::from_value(sent).expect("a valid /v1/messages body");
        let mut request = request.normalize();
        assert!(
            redact_request_pii(&mut request) >= 1,
            "the tool input must be counted, so the post-compression pass sees it too"
        );
        let rendered = serde_json::to_string(&request.messages).unwrap();
        for secret in ["ABCPK1234F", "4111 1111 1111 1111"] {
            assert!(!rendered.contains(secret), "{secret} survived: {rendered}");
        }
        assert!(
            rendered.contains("toolu_1") && rendered.contains("kyc.py"),
            "the call's id and its non-PII arguments are untouched: {rendered}"
        );
    }

    /// The same for an OpenAI-surface assistant turn, which sends `tool_calls` directly.
    #[test]
    fn an_openai_assistant_tool_call_argument_is_redacted() {
        let mut request = crate::types::NormalizedRequest {
            messages: vec![crate::types::Message {
                role: crate::types::Role::Assistant,
                content: None,
                name: None,
                tool_calls: Some(serde_json::json!([crate::types::canonical_tool_call(
                    "call_1",
                    "search_crm",
                    "{\"query\":\"a.b@customer.com\",\"limit\":5}"
                )])),
                tool_call_id: None,
            }],
            ..crate::types::NormalizedRequest::simple("m", "")
        };
        assert_eq!(redact_request_pii(&mut request), 1);
        let rendered = serde_json::to_string(&request.messages).unwrap();
        assert!(!rendered.contains("a.b@customer.com"), "{rendered}");
        let arguments =
            crate::types::tool_call_arguments(&request.messages[0].tool_calls.as_ref().unwrap()[0]);
        assert_eq!(
            arguments["limit"], 5,
            "the arguments are still valid JSON after redaction: {arguments}"
        );
        assert!(arguments["query"].as_str().unwrap().contains("REDACTED"));
    }

    #[test]
    fn test_redacts_aadhaar_number() {
        let text1 = "My Aadhaar number is 5432 1234 5678 for verification";
        let out1 = redact_pii(text1);
        assert!(out1.contains(REDACTED_AADHAAR), "{out1}");
        assert!(!out1.contains("5432 1234 5678"));

        let text2 = "Aadhaar: 9876-5432-1098.";
        let out2 = redact_pii(text2);
        assert!(out2.contains(REDACTED_AADHAAR), "{out2}");
        assert!(!out2.contains("9876-5432-1098"));
    }

    #[test]
    fn test_redacts_pan_card() {
        let text = "Customer PAN is ABCDE1234F submitted on Friday";
        let out = redact_pii(text);
        assert!(out.contains(REDACTED_PAN), "{out}");
        assert!(!out.contains("ABCDE1234F"));
    }

    #[test]
    fn test_redacts_passport_numbers() {
        let text_in = "Holder passport K1234567 issued at Delhi";
        let out_in = redact_pii(text_in);
        assert!(out_in.contains(REDACTED_PASSPORT), "{out_in}");
        assert!(!out_in.contains("K1234567"));

        let text_ctx = "Passport: A87654321 expiry 2030";
        let out_ctx = redact_pii(text_ctx);
        assert!(out_ctx.contains(REDACTED_PASSPORT), "{out_ctx}");
        assert!(!out_ctx.contains("A87654321"));
    }

    #[test]
    fn test_redacts_mobile_numbers() {
        let text_in = "Call me at +91 9876543210 or 9823456789";
        let out_in = redact_pii(text_in);
        assert!(out_in.contains(REDACTED_PHONE), "{out_in}");
        assert!(!out_in.contains("9876543210"));
        assert!(!out_in.contains("9823456789"));
    }

    #[test]
    fn test_redacts_email_addresses() {
        let text = "Send invoices to billing.lead@corp.example.com immediately";
        let out = redact_pii(text);
        assert!(out.contains(REDACTED_EMAIL), "{out}");
        assert!(!out.contains("billing.lead@corp.example.com"));
    }

    #[test]
    fn test_redacts_payment_cards() {
        let text = "Charging Visa card 4111 2222 3333 4444 for subscription";
        let out = redact_pii(text);
        assert!(out.contains(REDACTED_CARD), "{out}");
        assert!(!out.contains("4111 2222 3333 4444"));
    }

    #[test]
    fn test_redacts_us_ssn() {
        let text = "Tax ID is SSN 123-45-6789 on the W2 form";
        let out = redact_pii(text);
        assert!(out.contains(REDACTED_SSN), "{out}");
        assert!(!out.contains("123-45-6789"));
    }

    #[test]
    fn test_redacts_aws_and_github_tokens() {
        let text =
            "Deploying with AKIAIOSFODNN7EXAMPLE and ghp_1234567890abcdefghijklmnopqrstuvwxyz";
        let out = redact_pii(text);
        assert!(out.contains(REDACTED_SECRET), "{out}");
        assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(!out.contains("ghp_1234567890abcdef"));
    }

    #[test]
    fn test_leaves_ordinary_text_intact() {
        let clean =
            "The quick brown fox jumps over the lazy dog. Latency was 24ms and savings $0.05.";
        assert_eq!(redact_pii(clean), clean);
    }
}
