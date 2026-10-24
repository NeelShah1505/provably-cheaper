//! Cache keys v2: everything that changes the answer, encoded so it cannot be forged.
//!
//! The legacy fingerprint hashed `Content::as_text()` — text parts only — so images and
//! Anthropic `tool_use` / `tool_result` blocks never reached the key, and two users asking
//! "what does this show?" about different screenshots shared one entry (audit A-005). It
//! also joined fields with `\x1f`/`\x1e` separators that user content can contain, so two
//! different conversations could encode identically (A-032).
//!
//! Here every field is length-prefixed (the encoding is injective by construction), and
//! the key covers every message part — images by a digest of their bytes or URL, tool
//! calls and tool results verbatim — plus the tools offered, the response format, every
//! sampling parameter, unknown pass-through parameters, the requested model, the user scope
//! when the request is personal, and an invalidation epoch.
//!
//! Two keys come out of one request:
//!
//! * the **exact key**, over all of the above;
//! * the **context key**, the same with the last user message's *text* left out. Semantic
//!   matching happens only between requests with an identical context key — same system
//!   prompt, same earlier turns, same documents, same images, same tools and format — so a
//!   paraphrase of the question can hit, but the same question about a different document
//!   cannot.

use crate::types::{Content, Message, NormalizedRequest, Role};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Who may share an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Any caller in the organisation.
    Org,
    /// One end user (a personal request: their account, their documents).
    User(String),
}

struct Encoder(Sha256);

impl Encoder {
    fn new(domain: &str) -> Encoder {
        let mut e = Encoder(Sha256::new());
        e.field(domain.as_bytes());
        e
    }

    /// Length-prefixed field: no byte sequence inside one field can impersonate a boundary.
    fn field(&mut self, bytes: &[u8]) {
        self.0.update((bytes.len() as u64).to_le_bytes());
        self.0.update(bytes);
    }

    fn json(&mut self, value: &serde_json::Value) {
        self.field(canonical(value).as_bytes());
    }

    fn finish(self) -> String {
        hex(&self.0.finalize())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Canonical JSON with object keys sorted at every level, independent of how `serde_json`
/// was compiled (with or without `preserve_order`).
pub fn canonical(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let inner: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        serde_json::to_string(k).unwrap_or_default(),
                        canonical(&map[k])
                    )
                })
                .collect();
            format!("{{{}}}", inner.join(","))
        }
        serde_json::Value::Array(items) => {
            format!(
                "[{}]",
                items.iter().map(canonical).collect::<Vec<_>>().join(",")
            )
        }
        other => other.to_string(),
    }
}

/// A content part with any image payload replaced by its digest: a key must depend on the
/// image, but need not carry megabytes of base64.
fn part_for_key(part: &serde_json::Value) -> serde_json::Value {
    let kind = part.get("type").and_then(|t| t.as_str()).unwrap_or("");
    if !kind.contains("image") {
        return part.clone();
    }
    let payload = canonical(part);
    serde_json::json!({
        "type": kind,
        "image_sha256": hex(&Sha256::digest(payload.as_bytes())),
    })
}

fn encode_message(e: &mut Encoder, m: &Message, omit_text: bool) {
    e.field(m.role.as_str().as_bytes());
    e.field(m.name.as_deref().unwrap_or("").as_bytes());
    e.field(m.tool_call_id.as_deref().unwrap_or("").as_bytes());
    match &m.content {
        None => e.field(b"none"),
        Some(Content::Text(text)) => {
            e.field(b"text");
            e.field(if omit_text { b"" } else { text.as_bytes() });
        }
        Some(Content::Parts(parts)) => {
            e.field(b"parts");
            e.field(&(parts.len() as u64).to_le_bytes());
            for part in parts {
                let is_text = part.get("type").and_then(|t| t.as_str()) == Some("text");
                if omit_text && is_text {
                    e.field(b"text-omitted");
                } else {
                    e.json(&part_for_key(part));
                }
            }
        }
    }
    match &m.tool_calls {
        Some(calls) => e.json(calls),
        None => e.field(b""),
    }
}

fn encode(
    domain: &str,
    org: Uuid,
    epoch: u64,
    scope: &Scope,
    request: &NormalizedRequest,
    omit_last_user_text: bool,
) -> String {
    let mut e = Encoder::new(domain);
    e.field(org.as_bytes());
    e.field(&epoch.to_le_bytes());
    match scope {
        Scope::Org => e.field(b"org"),
        Scope::User(user) => {
            e.field(b"user");
            e.field(user.as_bytes());
        }
    }
    e.field(request.model.as_bytes());
    let last_user = request.messages.iter().rposition(|m| m.role == Role::User);
    e.field(&(request.messages.len() as u64).to_le_bytes());
    for (i, m) in request.messages.iter().enumerate() {
        encode_message(&mut e, m, omit_last_user_text && Some(i) == last_user);
    }
    e.field(&(request.tools.len() as u64).to_le_bytes());
    for tool in &request.tools {
        e.json(tool);
    }
    for value in [
        &request.tool_choice,
        &request.response_format,
        &request.stop,
    ] {
        match value {
            Some(v) => e.json(v),
            None => e.field(b""),
        }
    }
    e.field(format!("{:?}", request.temperature).as_bytes());
    e.field(format!("{:?}", request.top_p).as_bytes());
    e.field(format!("{:?}", request.max_tokens).as_bytes());
    // Parameters the gateway does not model (seed, n, logit_bias, reasoning effort…) can
    // all change the answer, so all of them are part of the key.
    e.json(&serde_json::to_value(&request.extra).unwrap_or_default());
    e.finish()
}

/// Key for an exact repeat of this request.
pub fn exact_key(org: Uuid, epoch: u64, scope: &Scope, request: &NormalizedRequest) -> String {
    encode("aegis-cache-v2/exact", org, epoch, scope, request, false)
}

/// Key for the request's context: everything except the last user message's text.
pub fn context_key(org: Uuid, epoch: u64, scope: &Scope, request: &NormalizedRequest) -> String {
    encode("aegis-cache-v2/context", org, epoch, scope, request, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn org() -> Uuid {
        Uuid::from_u128(1)
    }

    fn with_image(url: &str) -> NormalizedRequest {
        let mut r = NormalizedRequest::simple("auto", "");
        r.messages = vec![Message {
            role: Role::User,
            content: Some(Content::Parts(vec![
                json!({"type": "text", "text": "what does this show?"}),
                json!({"type": "image_url", "image_url": {"url": url}}),
            ])),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        }];
        r
    }

    #[test]
    fn different_images_never_share_a_key() {
        // Audit A-005: images never reached the legacy fingerprint.
        let a = with_image("data:image/png;base64,AAAA");
        let b = with_image("data:image/png;base64,BBBB");
        assert_ne!(
            exact_key(org(), 0, &Scope::Org, &a),
            exact_key(org(), 0, &Scope::Org, &b)
        );
        assert_ne!(
            context_key(org(), 0, &Scope::Org, &a),
            context_key(org(), 0, &Scope::Org, &b)
        );
    }

    #[test]
    fn anthropic_tool_results_are_part_of_the_key() {
        let block = |content: &str| {
            let mut r = NormalizedRequest::simple("auto", "what failed?");
            r.messages.insert(
                0,
                Message {
                    role: Role::User,
                    content: Some(Content::Parts(vec![json!({"type": "tool_result",
                        "tool_use_id": "t1", "content": content})])),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                },
            );
            r
        };
        assert_ne!(
            exact_key(org(), 0, &Scope::Org, &block("test_a FAILED")),
            exact_key(org(), 0, &Scope::Org, &block("test_b FAILED"))
        );
    }

    #[test]
    fn separators_in_content_cannot_forge_a_collision() {
        // Audit A-032: "\x1f"-joined fields could be shifted between messages.
        let mut a = NormalizedRequest::simple("auto", "x\u{1f}user\u{1f}y");
        let mut b = NormalizedRequest::simple("auto", "x");
        b.messages.push(Message::text(Role::User, "y"));
        a.max_tokens = Some(10);
        b.max_tokens = Some(10);
        assert_ne!(
            exact_key(org(), 0, &Scope::Org, &a),
            exact_key(org(), 0, &Scope::Org, &b)
        );
    }

    #[test]
    fn the_context_key_ignores_only_the_last_question() {
        let a = NormalizedRequest::simple("auto", "How do I reset my password?");
        let b = NormalizedRequest::simple("auto", "I forgot my password, how can I reset it?");
        assert_eq!(
            context_key(org(), 0, &Scope::Org, &a),
            context_key(org(), 0, &Scope::Org, &b)
        );
        assert_ne!(
            exact_key(org(), 0, &Scope::Org, &a),
            exact_key(org(), 0, &Scope::Org, &b)
        );
        let mut c = b.clone();
        c.messages
            .insert(0, Message::text(Role::System, "You are a hotel concierge."));
        assert_ne!(
            context_key(org(), 0, &Scope::Org, &a),
            context_key(org(), 0, &Scope::Org, &c)
        );
    }

    #[test]
    fn tenant_user_scope_epoch_and_parameters_all_separate_entries() {
        let r = NormalizedRequest::simple("auto", "hello");
        let base = exact_key(org(), 0, &Scope::Org, &r);
        assert_ne!(base, exact_key(Uuid::from_u128(2), 0, &Scope::Org, &r));
        assert_ne!(base, exact_key(org(), 1, &Scope::Org, &r));
        assert_ne!(base, exact_key(org(), 0, &Scope::User("u-1".into()), &r));
        let mut t = r.clone();
        t.max_tokens = Some(50);
        assert_ne!(base, exact_key(org(), 0, &Scope::Org, &t));
        let mut f = r.clone();
        f.response_format = Some(json!({"type": "json_object"}));
        assert_ne!(base, exact_key(org(), 0, &Scope::Org, &f));
        let mut x = r.clone();
        x.extra.insert("seed".into(), json!(7));
        assert_ne!(base, exact_key(org(), 0, &Scope::Org, &x));
    }

    #[test]
    fn canonical_json_is_key_order_independent() {
        assert_eq!(
            canonical(&json!({"b": 1, "a": {"d": 2, "c": 3}})),
            canonical(&json!({"a": {"c": 3, "d": 2}, "b": 1}))
        );
    }
}
