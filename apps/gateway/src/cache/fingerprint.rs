//! Cache fingerprinting — pipeline stage [4].
//!
//! A fingerprint identifies "the same request asked again". Getting it wrong in either
//! direction is costly:
//!
//! * Too **loose** and two different requests collide, so one customer receives an answer
//!   computed for another. If those customers are different organisations, that is the
//!   company-ending failure of Part 13 item 2.
//! * Too **strict** and nothing ever hits, so the cache — one of the three savings
//!   mechanisms — silently delivers nothing.
//!
//! # Tenant scoping is structural, not a filter
//!
//! `org_id` is hashed **into** the fingerprint rather than checked after lookup. There is
//! therefore no code path, including a future refactor that forgets a `WHERE`, in which
//! one organisation's key can name another's entry: the keys simply do not collide.

use crate::types::{Content, NormalizedRequest};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Requests above this temperature are treated as non-deterministic and never cached.
///
/// From `MASTER_BUILD.md` Part 5 [5]. Above it, the caller is explicitly asking for
/// variety, and serving them a stored answer defeats what they asked for.
pub const CACHE_TEMPERATURE_CEILING: f64 = 0.85;

/// A tenant-scoped request fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Fingerprint(String);

impl Fingerprint {
    /// The hex digest.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The Redis key for this fingerprint within an organisation.
    pub fn cache_key(&self, org_id: Uuid) -> String {
        format!("aegis:cache:{org_id}:{}", self.0)
    }

    /// The prefix covering every cache entry for an organisation. Used to invalidate a
    /// whole tenant without touching anyone else's.
    pub fn org_prefix(org_id: Uuid) -> String {
        format!("aegis:cache:{org_id}:")
    }

    /// A cache v2 key ([`crate::cache::v2::key`]) as a tier key.
    ///
    /// The `v2:` stem keeps the two key spaces apart: a v1 fingerprint and a v2 key are
    /// built from different fields, so an entry stored by one must never be read by the
    /// other (the legacy fingerprint missed images and tool blocks entirely, audit A-005).
    /// It stays inside the same `aegis:cache:{org}:` prefix, so one org-wide invalidation
    /// still clears both.
    pub fn v2(digest: &str) -> Fingerprint {
        Fingerprint(format!("v2:{digest}"))
    }
}

impl std::fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Compute the fingerprint of a request for one organisation.
///
/// Everything that can change the response is hashed: the tenant, the requested model,
/// the full message sequence — every content part, tool call and tool-call id — every
/// sampling parameter, the tool definitions and choice, the response format, and what a
/// `/v1/messages` request carried beyond the canonical form. Two requests share a
/// fingerprint only when a provider would be expected to produce the same answer for both.
///
/// Version 2 (audit A-005): version 1 hashed each message's *text*, which leaves out
/// images, and Anthropic `tool_use`/`tool_result` blocks were kept as parts with no text
/// to hash, so two requests that differed only in an attached screenshot or a tool's
/// output shared a key and one user could be served the answer about another's image.
/// Every field is now length-prefixed, so no two different requests can encode alike.
/// Version 1 keys simply stop matching: the first request after the upgrade misses, which
/// is the safe direction.
pub fn compute(request: &NormalizedRequest, org_id: Uuid) -> Fingerprint {
    let mut hasher = Sha256::new();

    // Tenant first, so the digest is structurally scoped.
    hasher.update(b"aegis-fingerprint-v2\0");
    field(&mut hasher, b"org", org_id.as_bytes());
    field(&mut hasher, b"model", request.model.as_bytes());

    count(&mut hasher, b"messages", request.messages.len());
    for message in &request.messages {
        field(&mut hasher, b"role", message.role.as_str().as_bytes());
        match &message.content {
            None => field(&mut hasher, b"no-content", b""),
            Some(Content::Text(text)) => field(&mut hasher, b"text", text.as_bytes()),
            // Each part whole: an image by its data or URL, a document, a tool block.
            Some(Content::Parts(parts)) => {
                count(&mut hasher, b"parts", parts.len());
                for part in parts {
                    field(&mut hasher, b"part", part.to_string().as_bytes());
                }
            }
        }
        optional(
            &mut hasher,
            b"name",
            message.name.as_deref().map(str::as_bytes),
        );
        optional(
            &mut hasher,
            b"tool_calls",
            message
                .tool_calls
                .as_ref()
                .map(|c| c.to_string().into_bytes())
                .as_deref(),
        );
        optional(
            &mut hasher,
            b"tool_call_id",
            message.tool_call_id.as_deref().map(str::as_bytes),
        );
    }

    // Sampling parameters change the output distribution, so they change the identity.
    field(
        &mut hasher,
        b"temperature",
        format_option(request.temperature).as_bytes(),
    );
    field(
        &mut hasher,
        b"top_p",
        format_option(request.top_p).as_bytes(),
    );
    field(
        &mut hasher,
        b"max_tokens",
        request
            .max_tokens
            .map(|v| v.to_string())
            .unwrap_or_default()
            .as_bytes(),
    );
    optional(
        &mut hasher,
        b"response_format",
        request
            .response_format
            .as_ref()
            .map(|f| f.to_string().into_bytes())
            .as_deref(),
    );
    optional(
        &mut hasher,
        b"stop",
        request
            .stop
            .as_ref()
            .map(|s| s.to_string().into_bytes())
            .as_deref(),
    );
    count(&mut hasher, b"tools", request.tools.len());
    for tool in &request.tools {
        field(&mut hasher, b"tool", tool.to_string().as_bytes());
    }
    optional(
        &mut hasher,
        b"tool_choice",
        request
            .tool_choice
            .as_ref()
            .map(|c| c.to_string().into_bytes())
            .as_deref(),
    );

    // Unmodelled parameters (seed, logit_bias, ...) also change the answer. `extra` is a
    // BTreeMap, so iteration order is deterministic.
    count(&mut hasher, b"extra", request.extra.len());
    for (key, value) in &request.extra {
        field(&mut hasher, b"key", key.as_bytes());
        field(&mut hasher, b"value", value.to_string().as_bytes());
    }

    // Thinking blocks, `top_k`, `thinking`: what a `/v1/messages` request carries that the
    // canonical form does not.
    optional(
        &mut hasher,
        b"anthropic",
        request
            .anthropic
            .as_ref()
            .map(|original| original.fingerprint_digest().into_bytes())
            .as_deref(),
    );

    Fingerprint(hex::encode(hasher.finalize()))
}

/// One tagged, length-prefixed field: no value can run into the next one.
fn field(hasher: &mut Sha256, tag: &[u8], bytes: &[u8]) {
    hasher.update((tag.len() as u64).to_le_bytes());
    hasher.update(tag);
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// A field that may be absent, encoded distinctly from present-and-empty.
fn optional(hasher: &mut Sha256, tag: &[u8], bytes: Option<&[u8]>) {
    match bytes {
        Some(bytes) => {
            hasher.update([1u8]);
            field(hasher, tag, bytes);
        }
        None => {
            hasher.update([0u8]);
            field(hasher, tag, b"");
        }
    }
}

/// The number of entries in a list that follows.
fn count(hasher: &mut Sha256, tag: &[u8], n: usize) {
    field(hasher, tag, &(n as u64).to_le_bytes());
}

/// Format an optional float stably.
///
/// `{:?}` on an `f64` is not a stable representation across values that compare equal, so
/// a fixed-precision rendering is used instead — otherwise the same request could hash
/// two different ways.
fn format_option(value: Option<f64>) -> String {
    value.map(|v| format!("{v:.6}")).unwrap_or_default()
}

/// Why a request is or is not cacheable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cacheability {
    /// Safe to cache.
    Cacheable,
    /// The caller asked for variety.
    NonDeterministic,
    /// Tool calls have side effects; a stored answer would skip them.
    ToolUse,
    /// The organisation has opted out of retention entirely.
    ZeroRetention,
    /// Streaming responses are passed through live.
    Streaming,
}

impl Cacheability {
    /// True when this request may use the cache.
    pub fn is_cacheable(&self) -> bool {
        matches!(self, Cacheability::Cacheable)
    }

    /// Label for metrics and logs.
    pub fn as_str(&self) -> &'static str {
        match self {
            Cacheability::Cacheable => "cacheable",
            Cacheability::NonDeterministic => "non_deterministic",
            Cacheability::ToolUse => "tool_use",
            Cacheability::ZeroRetention => "zero_retention",
            Cacheability::Streaming => "streaming",
        }
    }
}

/// Decide whether a request may be served from, or stored in, the cache.
///
/// Order matters: the organisation-level opt-out is checked first, because a
/// zero-retention tenant must never have its content considered for storage for any
/// reason.
pub fn cacheability(request: &NormalizedRequest, zero_retention: bool) -> Cacheability {
    if zero_retention {
        return Cacheability::ZeroRetention;
    }
    if request
        .temperature
        .is_some_and(|t| t > CACHE_TEMPERATURE_CEILING)
    {
        return Cacheability::NonDeterministic;
    }
    Cacheability::Cacheable
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Message, Role};

    fn org() -> Uuid {
        Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap()
    }

    fn other_org() -> Uuid {
        Uuid::parse_str("22222222-2222-2222-2222-222222222222").unwrap()
    }

    #[test]
    fn identical_requests_share_a_fingerprint() {
        let a = NormalizedRequest::simple("gpt-4o", "What is 2+2?");
        let b = NormalizedRequest::simple("gpt-4o", "What is 2+2?");
        assert_eq!(compute(&a, org()), compute(&b, org()));
    }

    #[test]
    fn the_same_request_from_different_orgs_never_collides() {
        // The single most important property in this module.
        let request = NormalizedRequest::simple("gpt-4o", "What is 2+2?");
        let mine = compute(&request, org());
        let theirs = compute(&request, other_org());
        assert_ne!(mine, theirs);
        assert_ne!(mine.cache_key(org()), theirs.cache_key(other_org()));
    }

    #[test]
    fn cache_keys_are_prefixed_by_organisation() {
        let request = NormalizedRequest::simple("gpt-4o", "hi");
        let key = compute(&request, org()).cache_key(org());
        assert!(key.starts_with(&Fingerprint::org_prefix(org())));
        assert!(!key.starts_with(&Fingerprint::org_prefix(other_org())));
    }

    #[test]
    fn different_prompts_differ() {
        let a = NormalizedRequest::simple("gpt-4o", "What is 2+2?");
        let b = NormalizedRequest::simple("gpt-4o", "What is 2+3?");
        assert_ne!(compute(&a, org()), compute(&b, org()));
    }

    #[test]
    fn different_models_differ() {
        let a = NormalizedRequest::simple("gpt-4o", "hi");
        let b = NormalizedRequest::simple("gpt-4o-mini", "hi");
        assert_ne!(compute(&a, org()), compute(&b, org()));
    }

    #[test]
    fn sampling_parameters_change_the_fingerprint() {
        let base = NormalizedRequest::simple("gpt-4o", "hi");

        let warm = NormalizedRequest {
            temperature: Some(0.5),
            ..base.clone()
        };
        assert_ne!(compute(&base, org()), compute(&warm, org()));

        let capped = NormalizedRequest {
            max_tokens: Some(100),
            ..base.clone()
        };
        assert_ne!(compute(&base, org()), compute(&capped, org()));

        let nucleus = NormalizedRequest {
            top_p: Some(0.9),
            ..base.clone()
        };
        assert_ne!(compute(&base, org()), compute(&nucleus, org()));
    }

    #[test]
    fn message_boundaries_cannot_be_confused() {
        // Without separators, ["ab","c"] and ["a","bc"] would hash the same and one
        // conversation could be served another's answer.
        let first = NormalizedRequest {
            messages: vec![
                Message::text(Role::User, "ab"),
                Message::text(Role::User, "c"),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let second = NormalizedRequest {
            messages: vec![
                Message::text(Role::User, "a"),
                Message::text(Role::User, "bc"),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        assert_ne!(compute(&first, org()), compute(&second, org()));
    }

    #[test]
    fn role_changes_change_the_fingerprint() {
        let as_user = NormalizedRequest {
            messages: vec![Message::text(Role::User, "same text")],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let as_system = NormalizedRequest {
            messages: vec![Message::text(Role::System, "same text")],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        assert_ne!(compute(&as_user, org()), compute(&as_system, org()));
    }

    #[test]
    fn unmodelled_parameters_are_included() {
        // A seed changes the answer; ignoring it would return the wrong cached response.
        let mut with_seed = NormalizedRequest::simple("gpt-4o", "hi");
        with_seed.extra.insert("seed".into(), serde_json::json!(42));
        let mut other_seed = NormalizedRequest::simple("gpt-4o", "hi");
        other_seed
            .extra
            .insert("seed".into(), serde_json::json!(43));

        assert_ne!(compute(&with_seed, org()), compute(&other_seed, org()));
    }

    #[test]
    fn fingerprints_are_stable_across_calls() {
        let request = NormalizedRequest::simple("gpt-4o", "stability check");
        let first = compute(&request, org());
        for _ in 0..50 {
            assert_eq!(compute(&request, org()), first);
        }
    }

    #[test]
    fn fingerprint_is_a_full_sha256_digest() {
        let fingerprint = compute(&NormalizedRequest::simple("gpt-4o", "hi"), org());
        assert_eq!(fingerprint.as_str().len(), 64);
        assert!(fingerprint.as_str().chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn fingerprint_does_not_leak_prompt_content() {
        // Cache keys appear in Redis, in logs, and in metrics labels.
        let request = NormalizedRequest::simple("gpt-4o", "my secret business plan");
        let key = compute(&request, org()).cache_key(org());
        assert!(!key.contains("secret"));
        assert!(!key.contains("business"));
    }

    #[test]
    fn zero_retention_orgs_are_never_cached() {
        // Checked before anything else, and it wins unconditionally.
        let request = NormalizedRequest::simple("gpt-4o", "hi");
        assert_eq!(cacheability(&request, true), Cacheability::ZeroRetention);
        assert!(!cacheability(&request, true).is_cacheable());
    }

    #[test]
    fn tool_requests_are_cacheable_and_hashed_deterministically() {
        let mut req_a = NormalizedRequest::simple("gpt-4o", "book a flight");
        req_a.tools = vec![serde_json::json!({"type": "function", "function": {"name": "book"}})];
        assert_eq!(cacheability(&req_a, false), Cacheability::Cacheable);
        assert!(cacheability(&req_a, false).is_cacheable());

        let mut req_b = NormalizedRequest::simple("gpt-4o", "book a flight");
        req_b.tools = vec![serde_json::json!({"type": "function", "function": {"name": "cancel"}})];

        assert_ne!(compute(&req_a, org()), compute(&req_b, org()));
    }

    #[test]
    fn high_temperature_requests_are_never_cached() {
        let mut request = NormalizedRequest::simple("gpt-4o", "write me a poem");
        request.temperature = Some(0.9);
        assert_eq!(
            cacheability(&request, false),
            Cacheability::NonDeterministic
        );

        // At and below the ceiling, caching is allowed.
        request.temperature = Some(CACHE_TEMPERATURE_CEILING);
        assert_eq!(cacheability(&request, false), Cacheability::Cacheable);
        request.temperature = Some(0.0);
        assert_eq!(cacheability(&request, false), Cacheability::Cacheable);
    }

    #[test]
    fn streaming_requests_are_cacheable() {
        let request = NormalizedRequest {
            stream: true,
            ..NormalizedRequest::simple("gpt-4o", "hi")
        };
        assert_eq!(cacheability(&request, false), Cacheability::Cacheable);
        assert!(cacheability(&request, false).is_cacheable());
    }

    #[test]
    fn ordinary_requests_are_cacheable() {
        let request = NormalizedRequest::simple("gpt-4o", "What is the capital of France?");
        assert!(cacheability(&request, false).is_cacheable());
    }

    #[test]
    fn no_two_distinct_requests_in_a_large_sample_collide() {
        // A blunt collision check across many shapes and both tenants.
        use std::collections::HashSet;
        let mut seen = HashSet::new();
        for i in 0..1_000 {
            for org_id in [org(), other_org()] {
                let request = NormalizedRequest::simple("gpt-4o", &format!("question {i}"));
                assert!(
                    seen.insert(compute(&request, org_id).as_str().to_string()),
                    "collision at i={i}"
                );
            }
        }
        assert_eq!(seen.len(), 2_000);
    }
    // -----------------------------------------------------------------------------------
    // A-005: everything that changes the answer changes the key
    // -----------------------------------------------------------------------------------

    fn with_user_parts(parts: Vec<serde_json::Value>) -> NormalizedRequest {
        NormalizedRequest {
            messages: vec![Message {
                role: Role::User,
                content: Some(crate::types::Content::Parts(parts)),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            }],
            ..NormalizedRequest::simple("gpt-4o", "")
        }
    }

    #[test]
    fn a005_requests_differing_only_in_an_image_get_different_keys() {
        let ask = |url: &str| {
            with_user_parts(vec![
                serde_json::json!({"type": "text", "text": "What does this show?"}),
                serde_json::json!({"type": "image_url", "image_url": {"url": url}}),
            ])
        };
        assert_ne!(
            compute(&ask("data:image/png;base64,AAAA"), org()),
            compute(&ask("data:image/png;base64,BBBB"), org())
        );
        assert_ne!(
            compute(&ask("https://example.com/a.png"), org()),
            compute(&ask("https://example.com/b.png"), org())
        );
        assert_eq!(
            compute(&ask("https://example.com/a.png"), org()),
            compute(&ask("https://example.com/a.png"), org())
        );
    }

    #[test]
    fn a005_requests_differing_only_in_a_tool_result_or_call_get_different_keys() {
        let turn = |output: &str, arguments: &str| NormalizedRequest {
            messages: vec![
                Message::text(Role::User, "summarize the file"),
                Message {
                    role: Role::Assistant,
                    content: None,
                    name: None,
                    tool_calls: Some(serde_json::json!([{"id": "c", "type": "function",
                        "function": {"name": "read", "arguments": arguments}}])),
                    tool_call_id: None,
                },
                Message {
                    role: Role::Tool,
                    content: Some(crate::types::Content::Text(output.into())),
                    name: None,
                    tool_calls: None,
                    tool_call_id: Some("c".into()),
                },
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let base = compute(&turn("alpha", "{\"p\":\"a\"}"), org());
        assert_ne!(base, compute(&turn("beta", "{\"p\":\"a\"}"), org()));
        assert_ne!(base, compute(&turn("alpha", "{\"p\":\"b\"}"), org()));
        // An Anthropic tool_result block kept as a part (a request built from blocks).
        let block = |output: &str| {
            with_user_parts(vec![
                serde_json::json!({"type": "tool_result", "tool_use_id": "t", "content": output}),
            ])
        };
        assert_ne!(compute(&block("one"), org()), compute(&block("two"), org()));
    }

    #[test]
    fn a005_field_boundaries_are_unambiguous() {
        // Version 1 separated fields with bytes that can appear in content.
        let split = |a: &str, b: &str| {
            with_user_parts(vec![
                serde_json::json!({"type": "text", "text": a}),
                serde_json::json!({"type": "text", "text": b}),
            ])
        };
        assert_ne!(
            compute(&split("ab", "c"), org()),
            compute(&split("a", "bc"), org())
        );
        let mut chose = NormalizedRequest::simple("gpt-4o", "hi");
        chose.tool_choice = Some(serde_json::json!("required"));
        assert_ne!(
            compute(&chose, org()),
            compute(&NormalizedRequest::simple("gpt-4o", "hi"), org())
        );
        let mut formatted = NormalizedRequest::simple("gpt-4o", "hi");
        formatted.response_format = Some(serde_json::json!({"type": "json_object"}));
        assert_ne!(
            compute(&formatted, org()),
            compute(&NormalizedRequest::simple("gpt-4o", "hi"), org())
        );
    }

    #[test]
    fn a005_anthropic_only_parameters_and_thinking_blocks_change_the_key() {
        let original = |top_k: u32| crate::types::AnthropicOriginal {
            params: [("top_k".to_string(), serde_json::json!(top_k))]
                .into_iter()
                .collect(),
            ..Default::default()
        };
        let a = NormalizedRequest {
            anthropic: Some(Box::new(original(10))),
            ..NormalizedRequest::simple("claude-sonnet-4-6", "hi")
        };
        let b = NormalizedRequest {
            anthropic: Some(Box::new(original(40))),
            ..a.clone()
        };
        assert_ne!(compute(&a, org()), compute(&b, org()));
    }
}
