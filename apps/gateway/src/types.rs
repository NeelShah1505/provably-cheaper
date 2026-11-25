//! The internal request/response vocabulary.
//!
//! Every inbound request — OpenAI-shaped or Anthropic-shaped — is normalised into
//! [`NormalizedRequest`] at pipeline stage [4], and every provider response is normalised
//! back into [`NormalizedResponse`] at stage [8]. Adapters translate at the edges; the
//! engine only ever sees these types.
//!
//! # The canonical form: OpenAI-shaped
//!
//! Live QA (2026-10-25) found each adapter speaking its own dialect inside the engine:
//! Gemini `functionCall` objects and Anthropic `tool_use` blocks reached OpenAI clients
//! verbatim, and assistant tool calls and tool results were flattened to text on the way
//! to Anthropic and Gemini, so a tool loop broke whenever the router picked a provider the
//! client did not speak. Everything inside the gateway is now one shape:
//!
//! * An **assistant turn** carries its text in `content` (absent when it only called tools)
//!   and its calls in `tool_calls`: `[{id, type: "function", function: {name, arguments}}]`,
//!   `arguments` a JSON *string*, exactly as OpenAI sends it.
//! * Each **tool result** is its own [`Role::Tool`] message with `tool_call_id`; its content
//!   is text, or parts when it carries images. A failed tool's text starts with
//!   [`TOOL_ERROR_MARKER`] (Anthropic's `is_error`, which OpenAI cannot express).
//! * A **user image** is an OpenAI `image_url` part; inline bytes are a `data:` URL.
//!   A PDF is an OpenAI `file` part with a `data:` URL.
//! * **Response tool calls** ([`NormalizedResponse::tool_calls`]) use the same shape, and
//!   `finish_reason` uses OpenAI's vocabulary (`tool_calls` whenever calls are present).
//!
//! Provider-specific data a lossless round trip needs travels beside that shape without
//! leaking to other providers:
//!
//! * A Gemini **thought signature** rides on its tool call as
//!   `extra_content.google.thought_signature`, the field Google's own OpenAI-compatible API
//!   uses. Only the Gemini adapters read it; the OpenAI-family builder strips it.
//! * A `/v1/messages` request keeps the **messages the client sent** in
//!   [`NormalizedRequest::anthropic`], never serialised, so a Claude-served request goes
//!   upstream exactly as the client sent it — thinking blocks and their signatures,
//!   `cache_control`, documents — while any other provider gets the canonical form.
//!
//! Content parts outside OpenAI's vocabulary (an Anthropic `document` with a file id, a
//! `search_result`) stay in [`Content::Parts`] as the client sent them: the Anthropic
//! adapter passes them on, every other adapter drops them with a log line.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

/// Prefix on a canonical tool result's text when the tool failed.
///
/// Anthropic marks a failed tool with `is_error: true` on its `tool_result` block; OpenAI's
/// `tool` message has no such field, and dropping the flag would let a model treat an error
/// message as data. The Anthropic adapter turns the marker back into `is_error` and removes
/// it; the Gemini adapter sends the text under `error` instead of `output`.
pub const TOOL_ERROR_MARKER: &str = "[tool error] ";

/// The OpenAI content-part types every OpenAI-compatible provider understands. Anything
/// else in [`Content::Parts`] is provider-native and is not sent to that family.
pub const OPENAI_PART_TYPES: &[&str] = &["text", "image_url", "input_audio", "file", "refusal"];

/// A canonical (OpenAI-shaped) tool call.
pub fn canonical_tool_call(id: &str, name: &str, arguments: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "type": "function",
        "function": {"name": name, "arguments": arguments},
    })
}

/// The `id` of a canonical tool call.
pub fn tool_call_id(call: &serde_json::Value) -> Option<&str> {
    call.get("id").and_then(|v| v.as_str())
}

/// The function name of a canonical tool call.
pub fn tool_call_name(call: &serde_json::Value) -> Option<&str> {
    call.pointer("/function/name").and_then(|v| v.as_str())
}

/// The arguments of a canonical tool call as a JSON value.
///
/// OpenAI sends them as a JSON *string*; a call whose string does not parse, or that is
/// missing, becomes an empty object rather than failing the request, because Anthropic
/// (`input`) and Gemini (`args`) both require an object and the model can still see what
/// it called.
pub fn tool_call_arguments(call: &serde_json::Value) -> serde_json::Value {
    match call.pointer("/function/arguments") {
        Some(serde_json::Value::String(text)) if !text.trim().is_empty() => {
            match serde_json::from_str::<serde_json::Value>(text) {
                Ok(value @ serde_json::Value::Object(_)) => value,
                Ok(other) => serde_json::json!({ "value": other }),
                Err(_) => serde_json::json!({}),
            }
        }
        Some(value @ serde_json::Value::Object(_)) => value.clone(),
        _ => serde_json::json!({}),
    }
}

/// Split a `data:` URL into its media type and base64 payload.
///
/// Canonical inline images (and PDFs) are `data:<media type>;base64,<data>`, the form
/// OpenAI accepts; Anthropic and Gemini want the two halves separately.
pub fn parse_data_url(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    let media_type = meta.strip_suffix(";base64")?;
    let media_type = if media_type.is_empty() {
        "application/octet-stream"
    } else {
        media_type
    };
    Some((media_type, data))
}

/// The text of a tool result with [`TOOL_ERROR_MARKER`] removed, and whether it was there.
pub fn strip_tool_error_marker(text: &str) -> (&str, bool) {
    match text.strip_prefix(TOOL_ERROR_MARKER) {
        Some(rest) => (rest, true),
        None => (text, false),
    }
}

/// Who produced a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
    /// Anthropic's name for a system-adjacent developer message.
    Developer,
}

impl Role {
    /// The wire value used by OpenAI-compatible providers.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
            Role::Developer => "developer",
        }
    }
}

/// Message content: either plain text or an array of typed parts (vision, audio).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Content {
    /// The overwhelmingly common case.
    Text(String),
    /// Multimodal parts. Kept as raw JSON so a new part type from a provider does not
    /// require a gateway release to pass through.
    Parts(Vec<serde_json::Value>),
}

impl Content {
    /// Flatten to text for classification, fingerprinting, and token estimation.
    /// Non-text parts contribute their `text` field when present.
    pub fn as_text(&self) -> String {
        match self {
            Content::Text(t) => t.clone(),
            Content::Parts(parts) => parts
                .iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("\n"),
        }
    }

    /// True when any part is an image. Drives the vision capability requirement.
    pub fn has_image(&self) -> bool {
        match self {
            Content::Text(_) => false,
            Content::Parts(parts) => parts.iter().any(|p| {
                p.get("type")
                    .and_then(|t| t.as_str())
                    .is_some_and(|t| t.contains("image"))
            }),
        }
    }

    /// Character length of the textual content.
    pub fn text_len(&self) -> usize {
        self.as_text().len()
    }

    /// True when this content carries anything a provider would read: non-whitespace text,
    /// or any part that is not text (an image, audio, a file). LQ-040: a whitespace-only
    /// message was accepted and billed.
    pub fn has_substance(&self) -> bool {
        match self {
            Content::Text(text) => !text.trim().is_empty(),
            Content::Parts(parts) => {
                parts
                    .iter()
                    .any(|part| match part.get("type").and_then(|t| t.as_str()) {
                        Some("text") => part
                            .get("text")
                            .and_then(|t| t.as_str())
                            .is_some_and(|t| !t.trim().is_empty()),
                        _ => true,
                    })
            }
        }
    }
}

/// One message in a conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Content>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    /// Construct a simple text message.
    pub fn text(role: Role, content: impl Into<String>) -> Message {
        Message {
            role,
            content: Some(Content::Text(content.into())),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        }
    }

    /// Textual content, or an empty string.
    pub fn text_content(&self) -> String {
        self.content
            .as_ref()
            .map(|c| c.as_text())
            .unwrap_or_default()
    }

    /// The canonical tool calls of an assistant turn, as an array (empty when none).
    pub fn tool_call_list(&self) -> &[serde_json::Value] {
        self.tool_calls
            .as_ref()
            .and_then(|calls| calls.as_array())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Whether this message gives a provider anything to read: text or another part, or
    /// a tool call.
    pub fn has_substance(&self) -> bool {
        self.content.as_ref().is_some_and(Content::has_substance)
            || !self.tool_call_list().is_empty()
    }

    /// A digest of everything a provider would see in this message.
    ///
    /// Recorded when a `/v1/messages` request is normalised, beside the message the client
    /// sent, and compared when the request is built for Anthropic: equal means nothing
    /// (compression, PII redaction) changed the message since, so the client's own blocks
    /// can go upstream verbatim; different means the canonical form is what has to be sent,
    /// or a redaction would be undone.
    pub fn digest(&self) -> String {
        sha256_hex(&serde_json::to_vec(self).unwrap_or_default())
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Digest of a list of JSON values (the canonical tool list, the system text).
pub fn digest_values(values: &[serde_json::Value]) -> String {
    sha256_hex(&serde_json::to_vec(values).unwrap_or_default())
}

/// One message of a `/v1/messages` request exactly as the client sent it.
///
/// One Anthropic message can become several canonical ones — a user turn carrying two
/// `tool_result` blocks and a question is two [`Role::Tool`] messages and a user message —
/// so the original is matched against the run of canonical messages it produced.
#[derive(Debug, Clone, PartialEq)]
pub struct OriginalMessage {
    /// [`Message::digest`] of each canonical message this one produced, in order.
    pub digests: Vec<String>,
    /// `{"role": …, "content": …}` as sent.
    pub message: serde_json::Value,
}

/// A part of a `/v1/messages` request other than its messages (the system prompt, the tool
/// list), as sent, with the digest of the canonical form it became.
#[derive(Debug, Clone, PartialEq)]
pub struct OriginalValue {
    pub digest: String,
    pub value: serde_json::Value,
}

/// What a `/v1/messages` request carried that the canonical form cannot hold.
///
/// Never serialised: not to the OpenAI-family wire format (whose builder serialises
/// messages directly), not into a cache entry, and never accepted from a client, so an
/// OpenAI-shaped request cannot smuggle Anthropic blocks past redaction. A request that is
/// serialised and read back simply loses it and is rendered from the canonical form.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnthropicOriginal {
    /// Every message, in order. Matched by digest, so a message compression or redaction
    /// changed (or removed) simply stops matching and is rebuilt from its canonical form.
    pub messages: Vec<OriginalMessage>,
    /// The `system` value as sent (a string or blocks with their `cache_control`), keyed by
    /// the digest of the system text it flattened to.
    pub system: Option<OriginalValue>,
    /// The tool definitions as sent (server tools, `cache_control`, `strict`), keyed by the
    /// digest of the canonical tool list.
    pub tools: Option<OriginalValue>,
    /// Request parameters only Anthropic understands — `thinking`, `top_k`,
    /// `output_config`, `tool_choice` in Anthropic's own shape, … — sent only when Claude
    /// serves the request.
    pub params: BTreeMap<String, serde_json::Value>,
    /// Whether a PII policy redacted anything on this request (LQ-023/LQ-024, A-031).
    ///
    /// The canonical messages carry the redaction; these originals do not, and they are
    /// what goes upstream wherever a message's digest still matches. A `thinking` block's
    /// text lives *only* here — `canonical_assistant` has no canonical home for it — so a
    /// PAN a client put in one would be replayed straight past the policy, and the digest
    /// gate cannot see it because the canonical message never held it. Any redaction
    /// therefore also means: replay nobody's reasoning (`strip_thinking` on every
    /// original) and do not ask for more (`thinking` is left off the body, and the
    /// default allowance covers what the model still does on its own).
    pub redactions_applied: bool,
}

impl AnthropicOriginal {
    /// Whether the client configured extended thinking itself (LQ-035: then its own
    /// `max_tokens` already covers the thinking, and no allowance is added).
    pub fn configures_thinking(&self) -> bool {
        self.params.contains_key("thinking")
    }

    /// Whether anything the client sent carries a prompt-cache breakpoint. Anthropic
    /// accepts at most four, so the gateway adds none of its own when the client placed any.
    pub fn has_cache_control(&self) -> bool {
        self.messages
            .iter()
            .map(|original| &original.message)
            .chain(self.system.iter().map(|original| &original.value))
            .chain(self.tools.iter().map(|original| &original.value))
            .any(contains_cache_control)
    }

    /// A digest of everything here, for the cache fingerprint: two `/v1/messages`
    /// requests whose canonical forms agree but whose thinking blocks or Anthropic-only
    /// parameters (`top_k`, `thinking`) differ must not share a cache entry (A-005).
    pub fn fingerprint_digest(&self) -> String {
        let mut hasher = Sha256::new();
        for original in &self.messages {
            hasher.update(original.message.to_string().as_bytes());
            hasher.update(b"\x1e");
        }
        for original in self.system.iter().chain(self.tools.iter()) {
            hasher.update(original.value.to_string().as_bytes());
            hasher.update(b"\x1e");
        }
        for (key, value) in &self.params {
            hasher.update(key.as_bytes());
            hasher.update(b"\x1f");
            hasher.update(value.to_string().as_bytes());
            hasher.update(b"\x1e");
        }
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}

fn contains_cache_control(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            map.contains_key("cache_control") || map.values().any(contains_cache_control)
        }
        serde_json::Value::Array(items) => items.iter().any(contains_cache_control),
        _ => false,
    }
}

/// A normalised request, the single form the engine operates on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedRequest {
    /// The model the caller asked for. Never mutated — it is the savings baseline.
    pub model: String,
    pub messages: Vec<Message>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<serde_json::Value>,
    /// Caller-supplied end-user identifier, passed through for provider abuse tooling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    /// Parameters we do not model explicitly, preserved so provider-specific options
    /// survive the round trip.
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
    /// What a `/v1/messages` client sent beyond the canonical form. `None` for every
    /// OpenAI-shaped request; see [`AnthropicOriginal`].
    #[serde(skip)]
    pub anthropic: Option<Box<AnthropicOriginal>>,
}

impl NormalizedRequest {
    /// A minimal request, for tests and internal probes.
    pub fn simple(model: &str, prompt: &str) -> NormalizedRequest {
        NormalizedRequest {
            model: model.to_string(),
            messages: vec![Message::text(Role::User, prompt)],
            temperature: None,
            top_p: None,
            max_tokens: None,
            stream: false,
            tools: Vec::new(),
            tool_choice: None,
            stop: None,
            response_format: None,
            user: None,
            extra: BTreeMap::new(),
            anthropic: None,
        }
    }

    /// Whether the client configured thinking itself on a `/v1/messages` request.
    pub fn configures_thinking(&self) -> bool {
        self.anthropic
            .as_ref()
            .is_some_and(|original| original.configures_thinking())
    }

    /// Reject a request no provider could do anything useful with (LQ-040).
    ///
    /// Live QA: a message of nothing but whitespace was accepted, answered and billed, and
    /// a tool whose `function.name` was `42` went all the way to Google and came back as a
    /// `provider_error` 400 — which also ends the fallback chain. Both are the caller's
    /// mistake and get a clear `invalid_request` before any routing or spend.
    pub fn validate(&self) -> std::result::Result<(), String> {
        let conversation = self
            .messages
            .iter()
            .filter(|m| !matches!(m.role, Role::System | Role::Developer));
        let mut any_conversation = false;
        let mut any_substance = false;
        for message in conversation {
            any_conversation = true;
            // An empty tool result is fine on its own (a command with no output), but it
            // is not evidence that the *request* says anything: counting it as substance
            // let the live-QA symptom through whenever a tool message was present, which
            // in agentic traffic is nearly always ([tool_call, tool "", user "   "]).
            // Some message still has to carry text, parts or a call of its own.
            any_substance |= message.has_substance();
        }
        if any_conversation && !any_substance {
            return Err(
                "messages contain no content: every message is empty or whitespace. \
                 Send at least one message with text or another content part."
                    .to_string(),
            );
        }
        for (index, tool) in self.tools.iter().enumerate() {
            validate_tool(tool).map_err(|problem| format!("tools[{index}]: {problem}"))?;
        }
        Ok(())
    }

    /// Whether the caller asked for a final usage chunk on a streamed response
    /// (`stream_options.include_usage`, LQ-034).
    pub fn wants_stream_usage(&self) -> bool {
        self.extra
            .get("stream_options")
            .and_then(|options| options.get("include_usage"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }

    /// Concatenated text of every message. Used for classification and estimation.
    pub fn all_text(&self) -> String {
        self.messages
            .iter()
            .map(|m| m.text_content())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The final user message — the strongest signal of what is actually being asked.
    pub fn last_user_message(&self) -> Option<String> {
        self.messages
            .iter()
            .rev()
            .find(|m| m.role == Role::User)
            .map(|m| m.text_content())
    }

    /// The first user message — used for conversation affinity pinning across multi-turn sessions.
    pub fn first_user_message(&self) -> Option<String> {
        self.messages
            .iter()
            .find(|m| m.role == Role::User)
            .map(|m| m.text_content())
    }

    /// Combined system and developer prompt text.
    pub fn system_text(&self) -> String {
        self.messages
            .iter()
            .filter(|m| matches!(m.role, Role::System | Role::Developer))
            .map(|m| m.text_content())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// True when the request needs tool calling.
    pub fn requires_tools(&self) -> bool {
        !self.tools.is_empty()
    }

    /// True when any message carries an image.
    pub fn requires_vision(&self) -> bool {
        self.messages
            .iter()
            .filter_map(|m| m.content.as_ref())
            .any(|c| c.has_image())
    }

    /// Rough input token count.
    ///
    /// Deliberately an estimate: running a real tokenizer for every candidate model on
    /// the hot path would blow the sub-millisecond budget, and this figure is used only
    /// for routing, context-window fitting and pre-flight budget projection. Actual billing
    /// always uses the token counts the provider reports. Four characters per token is the
    /// long-standing approximation for English text and code; message framing adds a few
    /// tokens each.
    ///
    /// Everything a provider bills as input counts (audit A-049): assistant `tool_calls`,
    /// Anthropic `tool_use` / `tool_result` blocks and documents (by their JSON), and
    /// images at a flat [`IMAGE_INPUT_TOKENS`] each. The previous version counted only
    /// `text` fields, so a tool-heavy Claude Code conversation estimated about a third of
    /// its real size: under-reserved budgets, and routing to models whose window it did
    /// not fit. Routing v2's profile (`engine::routing::profile::estimate_input_tokens`)
    /// delegates here, so the router, the budget projection and compression agree.
    pub fn estimated_input_tokens(&self) -> u64 {
        let mut chars: u64 = 0;
        let mut images: u64 = 0;
        for m in &self.messages {
            match &m.content {
                Some(Content::Text(t)) => chars += t.chars().count() as u64,
                Some(Content::Parts(parts)) => {
                    for p in parts {
                        let (part_chars, part_images) = estimate_part(p);
                        chars += part_chars;
                        images += part_images;
                    }
                }
                None => {}
            }
            if let Some(calls) = &m.tool_calls {
                chars += calls.to_string().chars().count() as u64;
            }
        }
        let tools: u64 = self
            .tools
            .iter()
            .map(|t| t.to_string().chars().count() as u64)
            .sum();
        (chars + tools) / 4 + self.messages.len() as u64 * 4 + images * IMAGE_INPUT_TOKENS
    }
}

/// One content part's text length and image count, without ever measuring binary.
///
/// A part that is neither text nor a recognised image used to be stringified whole, so an
/// Anthropic `document` block or a `tool_result` nesting an image counted its base64 payload
/// at a character each: a 2 MB PDF estimated about 500,000 tokens and could refuse a request
/// on a budget projection it never deserved (review of track R, round 3). Binary is charged
/// like an image; everything else keeps its JSON, which is what the provider actually reads.
fn estimate_part(part: &serde_json::Value) -> (u64, u64) {
    let kind = part.get("type").and_then(|t| t.as_str()).unwrap_or("");
    if kind.contains("image") || kind == "document" {
        return (0, 1);
    }
    if let Some(text) = part.get("text").and_then(|t| t.as_str()) {
        return (text.chars().count() as u64, 0);
    }
    // A tool result can nest blocks of its own, including images.
    if let Some(nested) = part.get("content").and_then(|c| c.as_array()) {
        let mut chars = 0;
        let mut images = 0;
        for inner in nested {
            let (c, i) = estimate_part(inner);
            chars += c;
            images += i;
        }
        // The wrapper's own keys (type, tool_use_id) are a handful of tokens.
        return (chars + 32, images);
    }
    // tool_use input and anything else: its JSON, with any inline base64 left out of the
    // count — `data:` URLs and `source.data` are payload, not prose.
    let mut copy = part.clone();
    let mut images = 0;
    if let Some(data) = copy.pointer_mut("/source/data") {
        if data.is_string() {
            *data = serde_json::Value::String(String::new());
            images += 1;
        }
    }
    let text = copy.to_string();
    let counted = match text.find("data:") {
        Some(_) => text
            .split("data:")
            .next()
            .map(|head| head.chars().count() as u64 + 32)
            .unwrap_or(32),
        None => text.chars().count() as u64,
    };
    (counted, images)
}

/// Estimated input tokens per image: roughly what a one-megapixel image costs on OpenAI and
/// Anthropic. Used by [`NormalizedRequest::estimated_input_tokens`].
pub const IMAGE_INPUT_TOKENS: u64 = 1_200;

/// Check one tool definition: an OpenAI function (`{type, function: {name, parameters}}`)
/// or an Anthropic custom tool (`{name, input_schema}`). Other kinds (Anthropic server
/// tools, which Anthropic itself names) pass.
fn validate_tool(tool: &serde_json::Value) -> std::result::Result<(), String> {
    let (name, schema, schema_field) = if let Some(function) = tool.get("function") {
        (
            function.get("name"),
            function.get("parameters"),
            "function.parameters",
        )
    } else if tool
        .get("type")
        .and_then(|t| t.as_str())
        .is_none_or(|t| t == "custom")
        && tool.get("name").is_some()
    {
        (tool.get("name"), tool.get("input_schema"), "input_schema")
    } else {
        return Ok(());
    };
    match name {
        Some(serde_json::Value::String(name)) if is_valid_tool_name(name) => {}
        Some(serde_json::Value::String(_)) => {
            return Err(
                "function name must be 1-64 characters of letters, digits, '_' or '-'".to_string(),
            )
        }
        Some(_) => return Err("function name must be a string".to_string()),
        None => return Err("function name is required".to_string()),
    }
    match schema {
        None | Some(serde_json::Value::Object(_)) => Ok(()),
        Some(_) => Err(format!("{schema_field} must be a JSON object")),
    }
}

/// `^[a-zA-Z0-9_-]{1,64}$`: the rule OpenAI and Anthropic both enforce (LQ-040).
///
/// An earlier revision also allowed the dot, because Gemini's own grammar does and MCP
/// bridges emit dotted names routinely (`github.create_issue`). Validating with the most
/// permissive provider's rule is the wrong way round: a dotted name passes here, routing
/// picks an OpenAI- or Anthropic-served candidate, and the request dies as a provider 400
/// — which ends the fallback chain, the exact failure LQ-040 was filed to stop. A gateway
/// 400 naming the problem is what the caller can act on, so the stricter rule wins.
fn is_valid_tool_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Token counts for one request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    /// Input tokens billed at the model's full input rate.
    ///
    /// **Excludes** cached tokens. Providers disagree about this, so the adapters
    /// normalise: OpenAI reports `prompt_tokens` with the cached portion already inside
    /// it, so its adapter subtracts; Anthropic reports cache tokens as separate additive
    /// fields, so its adapter leaves this alone. Both end up meaning the same thing here,
    /// which is the entire point of normalising.
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Input tokens served from the provider's own prompt cache, billed at a discount.
    ///
    /// Every major provider bills these at a fraction of the full input rate (OpenAI and
    /// Google around 25%, Anthropic 10% on a read). Folding them into `input_tokens`
    /// over-bills; ignoring them entirely under-bills. Before this field existed Aegis did
    /// both, in opposite directions on different providers, and neither was visible — the
    /// single largest metering-accuracy gap found in the enterprise readiness audit.
    #[serde(default)]
    pub cached_input_tokens: u64,
    /// Input tokens written *into* the provider's prompt cache on this request.
    ///
    /// Anthropic charges a **premium** for these (125% of the input rate) — the cost of
    /// populating a cache that makes later requests cheaper. Counting them as ordinary
    /// input tokens under-bills by 25% of the write. Providers that do not charge
    /// separately for cache writes report zero here.
    #[serde(default)]
    pub cache_write_tokens: u64,
    /// True when the provider did not report usage and we estimated it. Surfaced in the
    /// usage record so a customer disputing an invoice can see which figures were exact.
    #[serde(default)]
    pub estimated: bool,
}

impl TokenUsage {
    /// Total tokens across every input class and output.
    ///
    /// Cached and cache-write tokens are real tokens the model processed — a request whose
    /// prompt was 99% cache hit still sent that prompt. Excluding them would make a
    /// context-window check pass for a request that cannot fit.
    pub fn total(&self) -> u64 {
        self.input_tokens + self.cached_input_tokens + self.cache_write_tokens + self.output_tokens
    }

    /// Every input token the model saw, at any rate.
    pub fn total_input(&self) -> u64 {
        self.input_tokens + self.cached_input_tokens + self.cache_write_tokens
    }

    /// Whether any part of this request touched the provider's prompt cache.
    ///
    /// Surfaced on the usage record so a customer can see *why* two identical-looking
    /// requests cost different amounts, which is otherwise the most confusing line on an
    /// invoice.
    pub fn used_prompt_cache(&self) -> bool {
        self.cached_input_tokens > 0 || self.cache_write_tokens > 0
    }
}

/// A normalised provider response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NormalizedResponse {
    pub id: String,
    /// The model that actually served the request, as reported by the provider.
    pub model: String,
    pub content: String,
    /// OpenAI's vocabulary (`stop`, `length`, `tool_calls`, `content_filter`), whichever
    /// provider answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// Canonical (OpenAI-shaped) tool calls — see the module docs. Never a provider's own
    /// objects: live QA found Gemini `functionCall` and Anthropic `tool_use` objects in
    /// OpenAI clients' `message.tool_calls`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<serde_json::Value>,
    pub usage: TokenUsage,
    /// The provider's own response body, preserved for faithful passthrough.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Value>,
}

/// Which wire format a [`StreamChunk`]'s `raw` field is written in.
///
/// This gateway serves two streaming API surfaces — OpenAI-shaped
/// (`/v1/chat/completions`) and Anthropic-shaped (`/v1/messages`) — and the provider the
/// router actually selects is independent of which surface the caller used: an
/// OpenAI-shaped request can be served by the Anthropic adapter, an Anthropic-shaped one
/// by an OpenAI-compatible adapter, whenever that is the cheaper or better-fit model.
/// `raw` is always the literal bytes the *provider* sent, in the *provider's* wire format
/// — forwarding it verbatim is only correct when that happens to match the format the
/// caller's own client library expects. Everywhere else, the normalised `delta`/
/// `tool_call`/`finish_reason` fields are what has to drive reconstruction instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireShape {
    /// OpenAI, and everything that speaks its wire format verbatim: OpenRouter,
    /// DeepSeek, Mistral, Groq, Moonshot, any custom OpenAI-compatible endpoint.
    OpenAiCompatible,
    Anthropic,
    /// Google Gemini's own format — not verbatim-forwardable to either of the other two.
    Google,
}

/// One fragment of a streamed tool/function call.
///
/// Every provider's streaming tool-call wire format is shaped differently — OpenAI
/// indexes calls within a single `delta.tool_calls` array; Anthropic gives each call its
/// own numbered content block with a start/delta/stop lifecycle; Gemini sends a
/// `functionCall` part, usually whole rather than incrementally. This is the shape the
/// engine normalises all three into, so either API surface this gateway serves can render
/// a tool call back out in its own wire format, regardless of which provider actually
/// produced it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallDelta {
    /// Which call this fragment belongs to, stable across an entire streamed response —
    /// OpenAI's own `index`, or a position assigned while translating a provider (like
    /// Anthropic) that does not natively index tool calls the same way.
    pub index: u32,
    /// Present only on the fragment that announces a new call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A fragment of the arguments/input JSON. An empty string is a real, valid value —
    /// some providers send an empty first fragment purely to announce the call before any
    /// argument text exists yet.
    #[serde(default)]
    pub arguments_fragment: String,
    /// Provider data the call must carry back on the next turn — a Gemini thought
    /// signature as `{"google": {"thought_signature": …}}` (see the module docs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_content: Option<serde_json::Value>,
}

/// One event of a streamed Anthropic thinking block (`thinking` or `redacted_thinking`).
///
/// Claude models that think by default stream thinking blocks — often with empty text,
/// always with a signature — and a `/v1/messages` client must get them back unchanged to
/// replay them on the next turn: a thinking block missing from the middle of a replayed
/// history is a 400 on accounts the preserved-thinking check enforces. The OpenAI-shaped
/// surface ignores these, so thinking never leaks into OpenAI `content`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThinkingDelta {
    /// The upstream block index, the same for every event of one block.
    pub index: u32,
    /// On the event that opens the block: the `content_block` as announced, verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<serde_json::Value>,
    /// On a later event: the `delta` object (`thinking_delta` / `signature_delta`), verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<serde_json::Value>,
}

/// One chunk of a streaming response.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StreamChunk {
    /// Incremental text.
    pub delta: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// Usage, present only on the final chunk for most providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    /// The raw SSE `data:` payload, in `source_shape`'s wire format — safe to forward
    /// verbatim only when that matches the caller's own surface. See [`WireShape`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    /// The wire format `raw` is written in. `None` only for a chunk with no `raw` at all
    /// (there is nothing to guard, so nothing to shape-check).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_shape: Option<WireShape>,
    /// Present when this chunk is (also) carrying a fragment of a tool/function call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call: Option<ToolCallDelta>,
    /// Present when this chunk is an event of a streamed thinking block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingDelta>,
}

/// Capability tier of a model. Ordered: `Cheap < Mid < Premium < Frontier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ModelTier {
    Cheap,
    Mid,
    Premium,
    Frontier,
}

impl ModelTier {
    /// Parse a tier from its database representation, defaulting to `Mid` for unknown
    /// values — the conservative choice, since it neither over- nor under-promises.
    pub fn parse(raw: &str) -> ModelTier {
        match raw.to_ascii_lowercase().as_str() {
            "cheap" => ModelTier::Cheap,
            "premium" => ModelTier::Premium,
            "frontier" => ModelTier::Frontier,
            _ => ModelTier::Mid,
        }
    }

    /// Wire/database representation.
    pub fn as_str(self) -> &'static str {
        match self {
            ModelTier::Cheap => "cheap",
            ModelTier::Mid => "mid",
            ModelTier::Premium => "premium",
            ModelTier::Frontier => "frontier",
        }
    }
}

/// Complexity band assigned by the classifier at stage [6a].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Complexity {
    Simple,
    Medium,
    Complex,
}

impl Complexity {
    /// Band a raw 0.0–1.0 score using the thresholds in `MASTER_BUILD.md` Part 5 [6a].
    pub fn from_score(score: f32) -> Complexity {
        if score < 0.35 {
            Complexity::Simple
        } else if score <= 0.7 {
            Complexity::Medium
        } else {
            Complexity::Complex
        }
    }

    /// Wire representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Complexity::Simple => "simple",
            Complexity::Medium => "medium",
            Complexity::Complex => "complex",
        }
    }
}

/// Why a request was routed the way it was. Recorded on every usage record so any
/// routing decision can be explained after the fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutingReason {
    /// An explicit org policy matched.
    Policy,
    /// The classifier selected a cheaper model.
    Complexity,
    /// The primary choice failed and we fell back.
    Fallback,
    /// The requested model's provider was unavailable, so the closest available model
    /// served the request instead.
    ///
    /// Distinct from `Policy`, which is what this used to be recorded as. An outage and a
    /// deliberate policy decision look identical on a usage record labelled `policy`, and
    /// the difference is exactly what an incident timeline needs. Within the plan and the
    /// allow-list this substitution picks the cheapest available model at the requested
    /// tier or above (like for like, never routed up to the dearest model the org can
    /// reach); its price can still differ from the requested one — see `x-aegis-cost`
    /// against `x-aegis-baseline-cost`.
    ProviderUnavailable,
    /// Served from cache.
    Cache,
    /// Sent to the requested model unchanged.
    Passthrough,
    /// The caller forced passthrough via `X-Aegis-Routing-Hint`.
    UserOverride,
}

impl RoutingReason {
    /// Wire representation, stored in `usage_records.routing_reason`.
    pub fn as_str(self) -> &'static str {
        match self {
            RoutingReason::Policy => "policy",
            RoutingReason::Complexity => "complexity",
            RoutingReason::Fallback => "fallback",
            RoutingReason::ProviderUnavailable => "provider_unavailable",
            RoutingReason::Cache => "cache",
            RoutingReason::Passthrough => "passthrough",
            RoutingReason::UserOverride => "user_override",
        }
    }
}

/// Cache lookup outcome at stage [5].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheOutcome {
    Exact,
    Semantic,
    Miss,
    /// Caching was not attempted (non-deterministic request, or zero-retention org).
    Skipped,
    /// The caller asked for the cache to be skipped — `Cache-Control: no-store` or
    /// `x-aegis-cache: bypass` (LQ-022).
    Bypass,
}

impl CacheOutcome {
    /// Wire representation, used in the `X-Aegis-Cache` header.
    pub fn as_str(self) -> &'static str {
        match self {
            CacheOutcome::Exact => "exact",
            CacheOutcome::Semantic => "semantic",
            CacheOutcome::Miss => "miss",
            CacheOutcome::Skipped => "skipped",
            CacheOutcome::Bypass => "bypass",
        }
    }

    /// True when the response was served without an upstream call.
    pub fn is_hit(self) -> bool {
        matches!(self, CacheOutcome::Exact | CacheOutcome::Semantic)
    }
}

/// Caller-supplied routing hint from the `X-Aegis-Routing-Hint` header.
///
/// [`RoutingHint::Passthrough`] is the escape hatch that Part 13 item 5 says must always
/// be available: trust outranks savings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RoutingHint {
    /// Let the engine decide. Behaves as [`RoutingHint::Balanced`].
    #[default]
    Auto,
    /// Use exactly the requested model. Never downgrade.
    ///
    /// The escape hatch of `MASTER_BUILD.md` Part 13 item 5: it outranks every other
    /// consideration, including organisation policy, and always remains available.
    Passthrough,
    /// Substitute only where the saving is nearly free.
    ///
    /// Simple requests drop one tier; medium and complex ones are served on the model the
    /// caller asked for. For customer-facing output, where a marginal saving is not worth
    /// a marginal risk.
    Quality,
    /// The default trade: simple requests go cheap, medium go mid, complex are untouched.
    Balanced,
    /// Trade harder. Simple *and* medium requests go to the cheap tier.
    ///
    /// For internal tooling, batch work, and high-volume low-stakes traffic. Complex
    /// requests are still never downgraded — no mode can do that.
    Economy,
}

/// Every model name the router resolves itself instead of dispatching it to a provider.
///
/// One list, in one place, because this was spelled out independently in five
/// (`RoutingHint::from_model_str`, `engine::fallback`, two chains in `metering::pricing`,
/// `routes::pipeline_v2`) and they had already drifted: `from_model_str` omits `speed`,
/// because there is no `RoutingHint::Speed` — `speed` is selectable as a model value but is
/// not a routing hint — and `pipeline_v2::is_virtual_model` existed to patch that gap back
/// up. Adding or renaming a virtual model needed five edits and one of them was already
/// wrong (audit A-047).
///
/// `cheap` is here for the same reason [`RoutingHint::parse`] accepts it: it was the
/// documented spelling before the modes were named.
pub const VIRTUAL_MODEL_NAMES: [&str; 6] =
    ["auto", "balanced", "quality", "economy", "speed", "cheap"];

/// Whether `model` names a routing mode rather than a model to dispatch to.
///
/// Trimmed and case-insensitive, like every other comparison against a caller-supplied
/// model string.
pub fn is_virtual_model(model: &str) -> bool {
    let trimmed = model.trim();
    VIRTUAL_MODEL_NAMES
        .iter()
        .any(|name| trimmed.eq_ignore_ascii_case(name))
}

impl RoutingHint {
    /// Parse the header value. Unknown values fall back to `Auto` rather than erroring —
    /// a typo in a hint should not fail a paid request.
    ///
    /// `cheap` is accepted as a synonym for `economy`: it was the documented value before
    /// the modes were named, and breaking a header a customer already sends to save money
    /// would be a poor way to reward them for using it.
    pub fn parse(raw: Option<&str>) -> RoutingHint {
        match raw.map(|r| r.trim().to_ascii_lowercase()).as_deref() {
            Some("passthrough") => RoutingHint::Passthrough,
            Some("quality") => RoutingHint::Quality,
            Some("balanced") => RoutingHint::Balanced,
            Some("economy") | Some("cheap") => RoutingHint::Economy,
            _ => RoutingHint::Auto,
        }
    }

    /// Resolve the mode for one request.
    ///
    /// An explicit header always wins, recognised or not — same reasoning as [`Self::parse`]
    /// itself: a typo should not fail a paid request, not fall through to a default the
    /// caller never asked for. Only an *absent* (or blank) header consults `default_mode`,
    /// which the caller has already coalesced from key -> project -> org (see
    /// `AuthContext::default_routing_mode`). Nothing set anywhere lands on `Auto`, exactly
    /// as it always has.
    pub fn resolve(header: Option<&str>, default_mode: Option<&str>) -> RoutingHint {
        match header.map(str::trim) {
            Some(raw) if !raw.is_empty() => RoutingHint::parse(Some(raw)),
            _ => RoutingHint::parse(default_mode),
        }
    }

    /// Wire value, for logging and for the routing explanation.
    pub fn as_str(self) -> &'static str {
        match self {
            RoutingHint::Auto => "auto",
            RoutingHint::Passthrough => "passthrough",
            RoutingHint::Quality => "quality",
            RoutingHint::Balanced => "balanced",
            RoutingHint::Economy => "economy",
        }
    }

    /// Match a model string to a virtual routing mode, if any.
    pub fn from_model_str(model: &str) -> Option<RoutingHint> {
        match model.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(RoutingHint::Auto),
            "balanced" => Some(RoutingHint::Balanced),
            "quality" => Some(RoutingHint::Quality),
            "economy" | "cheap" => Some(RoutingHint::Economy),
            _ => None,
        }
    }

    /// Effective routing mode string for policy matching and inspection telemetry,
    /// resolving virtual model names (`auto`, `balanced`, `quality`, `economy`, `cheap`,
    /// `speed`) ahead of the caller's routing hint header.
    pub fn effective_mode_str(model: &str, hint: RoutingHint) -> &'static str {
        if model.trim().eq_ignore_ascii_case("speed") {
            return "speed";
        }
        RoutingHint::from_model_str(model).unwrap_or(hint).as_str()
    }

    /// The tier this mode targets for a given complexity band.
    ///
    /// `None` means "do not substitute at all" — serve the requested model. Complex is
    /// `None` in every mode: that is the quality guarantee, and it is expressed here as
    /// well as enforced by control flow in [`crate::engine::router::Router::route`] so
    /// that a future mode cannot accidentally opt out of it.
    pub fn target_tier(self, complexity: Complexity) -> Option<ModelTier> {
        match complexity {
            Complexity::Complex => None,
            Complexity::Medium => match self {
                RoutingHint::Passthrough | RoutingHint::Quality => None,
                RoutingHint::Auto | RoutingHint::Balanced => Some(ModelTier::Mid),
                RoutingHint::Economy => Some(ModelTier::Cheap),
            },
            Complexity::Simple => match self {
                RoutingHint::Passthrough => None,
                RoutingHint::Quality => Some(ModelTier::Mid),
                RoutingHint::Auto | RoutingHint::Balanced | RoutingHint::Economy => {
                    Some(ModelTier::Cheap)
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a049_a_pdf_or_a_nested_image_is_charged_like_an_image_not_its_base64() {
        // A 2 MB PDF: measured as text it was ~500k tokens and could refuse a request on a
        // budget projection it never deserved (review of track R, round 3).
        let payload = "A".repeat(2_000_000);
        let document = NormalizedRequest {
            messages: vec![Message {
                role: Role::User,
                content: Some(Content::Parts(vec![
                    serde_json::json!({"type": "text", "text": "Summarise this contract."}),
                    serde_json::json!({
                        "type": "document",
                        "source": {"type": "base64", "media_type": "application/pdf", "data": payload}
                    }),
                ])),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            }],
            ..NormalizedRequest::simple("m", "")
        };
        let estimate = document.estimated_input_tokens();
        // Measured as text the payload alone would be 500,000 tokens; as an image it is a
        // flat IMAGE_INPUT_TOKENS plus the prose beside it.
        assert!(
            estimate < IMAGE_INPUT_TOKENS + 1_000,
            "a PDF must not be counted character by character, got {estimate}"
        );
        assert!(
            estimate >= IMAGE_INPUT_TOKENS,
            "it still costs an image, got {estimate}"
        );

        // A tool result that nests an image: the image counts, its bytes do not.
        let nested = NormalizedRequest {
            messages: vec![Message {
                role: Role::User,
                content: Some(Content::Parts(vec![serde_json::json!({
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "content": [
                        {"type": "text", "text": "here is the screenshot"},
                        {"type": "image", "source": {"type": "base64", "data": "B".repeat(500_000)}}
                    ]
                })])),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            }],
            ..NormalizedRequest::simple("m", "")
        };
        let nested_estimate = nested.estimated_input_tokens();
        assert!(
            nested_estimate < IMAGE_INPUT_TOKENS + 1_000,
            "a nested image must not be counted as text, got {nested_estimate}"
        );

        // Prose and tool inputs still count, so the A-049 fix itself is not undone.
        let prose = NormalizedRequest {
            messages: vec![Message {
                role: Role::User,
                content: Some(Content::Parts(vec![serde_json::json!({
                    "type": "tool_use",
                    "id": "toolu_2",
                    "name": "write_file",
                    "input": {"path": "a.rs", "content": "x".repeat(4_000)}
                })])),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            }],
            ..NormalizedRequest::simple("m", "")
        };
        assert!(
            prose.estimated_input_tokens() > 900,
            "a tool input is text the provider reads"
        );
    }
    use super::*;

    #[test]
    fn a049_the_input_estimate_counts_tool_calls_tool_blocks_and_images() {
        // Before A-049 only `text` fields counted, so each of these estimated as framing
        // alone (4 tokens per message) and a tool-heavy conversation looked tiny.
        let framing_only = |r: &NormalizedRequest| r.messages.len() as u64 * 4;

        let mut tool_call = NormalizedRequest::simple("auto", "");
        tool_call.messages[0].role = Role::Assistant;
        tool_call.messages[0].content = None;
        tool_call.messages[0].tool_calls = Some(serde_json::json!([{
            "id": "call_1", "type": "function",
            "function": {"name": "read_file", "arguments": "x".repeat(400)}
        }]));
        assert!(tool_call.estimated_input_tokens() >= framing_only(&tool_call) + 100);

        let mut blocks = NormalizedRequest::simple("auto", "");
        blocks.messages[0].content = Some(Content::Parts(vec![
            serde_json::json!({"type": "tool_use", "id": "t1", "name": "grep",
                "input": {"pattern": "y".repeat(400)}}),
            serde_json::json!({"type": "tool_result", "tool_use_id": "t1",
                "content": "z".repeat(4_000)}),
        ]));
        assert!(blocks.estimated_input_tokens() >= framing_only(&blocks) + 1_100);

        let mut image = NormalizedRequest::simple("auto", "");
        image.messages[0].content = Some(Content::Parts(vec![serde_json::json!({
            "type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}
        })]));
        assert_eq!(
            image.estimated_input_tokens(),
            framing_only(&image) + IMAGE_INPUT_TOKENS
        );
    }

    #[test]
    fn complexity_bands_match_the_specified_thresholds() {
        assert_eq!(Complexity::from_score(0.0), Complexity::Simple);
        assert_eq!(Complexity::from_score(0.34), Complexity::Simple);
        assert_eq!(Complexity::from_score(0.35), Complexity::Medium);
        assert_eq!(Complexity::from_score(0.70), Complexity::Medium);
        assert_eq!(Complexity::from_score(0.71), Complexity::Complex);
        assert_eq!(Complexity::from_score(1.0), Complexity::Complex);
    }

    #[test]
    fn tiers_are_ordered_by_capability() {
        assert!(ModelTier::Cheap < ModelTier::Mid);
        assert!(ModelTier::Mid < ModelTier::Premium);
        assert!(ModelTier::Premium < ModelTier::Frontier);
    }

    #[test]
    fn unknown_tier_is_treated_as_mid() {
        // Conservative: an unrecognised tier must not be assumed cheap and substituted in.
        assert_eq!(ModelTier::parse("who-knows"), ModelTier::Mid);
        assert_eq!(ModelTier::parse("CHEAP"), ModelTier::Cheap);
    }

    #[test]
    fn routing_hint_parsing_is_forgiving() {
        assert_eq!(
            RoutingHint::parse(Some("passthrough")),
            RoutingHint::Passthrough
        );
        assert_eq!(
            RoutingHint::parse(Some("  PASSTHROUGH ")),
            RoutingHint::Passthrough
        );
        // `cheap` is the legacy spelling of `economy` and must keep working: a customer
        // already sending it is trying to save money, and silently downgrading them to
        // default behaviour would be the worst possible response to that.
        assert_eq!(RoutingHint::parse(Some("cheap")), RoutingHint::Economy);
        assert_eq!(RoutingHint::parse(Some("economy")), RoutingHint::Economy);
        assert_eq!(RoutingHint::parse(Some("quality")), RoutingHint::Quality);
        assert_eq!(RoutingHint::parse(Some("balanced")), RoutingHint::Balanced);
        assert_eq!(RoutingHint::parse(Some("nonsense")), RoutingHint::Auto);
        assert_eq!(RoutingHint::parse(None), RoutingHint::Auto);
    }

    #[test]
    fn an_explicit_header_always_outranks_a_default_mode() {
        assert_eq!(
            RoutingHint::resolve(Some("quality"), Some("economy")),
            RoutingHint::Quality
        );
        // Even a header the parser cannot recognise wins over a valid default -- a typo
        // must degrade to auto, not silently substitute the organisation's preference.
        assert_eq!(
            RoutingHint::resolve(Some("nonsense"), Some("economy")),
            RoutingHint::Auto
        );
    }

    #[test]
    fn an_absent_header_falls_through_to_the_default_mode() {
        assert_eq!(
            RoutingHint::resolve(None, Some("economy")),
            RoutingHint::Economy
        );
        assert_eq!(
            RoutingHint::resolve(Some("  "), Some("economy")),
            RoutingHint::Economy,
            "a blank header is the same as no header at all"
        );
    }

    #[test]
    fn nothing_set_anywhere_still_lands_on_auto() {
        assert_eq!(RoutingHint::resolve(None, None), RoutingHint::Auto);
    }

    #[test]
    fn no_mode_can_downgrade_a_complex_request() {
        // The quality guarantee, asserted against the mode table itself rather than only
        // against the router's control flow — so a mode added later cannot opt out of it
        // by accident.
        for mode in [
            RoutingHint::Auto,
            RoutingHint::Passthrough,
            RoutingHint::Quality,
            RoutingHint::Balanced,
            RoutingHint::Economy,
        ] {
            assert_eq!(
                mode.target_tier(Complexity::Complex),
                None,
                "{mode:?} must never target a tier for a complex request"
            );
        }
    }

    #[test]
    fn the_modes_form_a_monotonic_ladder() {
        // Each mode must trade at least as hard as the one above it, or the names lie.
        // Quality never substitutes a medium request; balanced sends it mid; economy
        // sends it cheap.
        assert_eq!(RoutingHint::Quality.target_tier(Complexity::Medium), None);
        assert_eq!(
            RoutingHint::Balanced.target_tier(Complexity::Medium),
            Some(ModelTier::Mid)
        );
        assert_eq!(
            RoutingHint::Economy.target_tier(Complexity::Medium),
            Some(ModelTier::Cheap)
        );

        // On simple requests quality still takes the easy saving, and economy takes the
        // cheapest available.
        assert_eq!(
            RoutingHint::Quality.target_tier(Complexity::Simple),
            Some(ModelTier::Mid)
        );
        assert_eq!(
            RoutingHint::Economy.target_tier(Complexity::Simple),
            Some(ModelTier::Cheap)
        );

        // Passthrough substitutes nothing, at any band.
        for band in [Complexity::Simple, Complexity::Medium, Complexity::Complex] {
            assert_eq!(RoutingHint::Passthrough.target_tier(band), None);
        }
    }

    #[test]
    fn auto_and_balanced_are_the_same_trade() {
        // `auto` is the default and is documented as balanced behaviour. If these ever
        // diverge, the default silently changes for every customer who sends no header.
        for band in [Complexity::Simple, Complexity::Medium, Complexity::Complex] {
            assert_eq!(
                RoutingHint::Auto.target_tier(band),
                RoutingHint::Balanced.target_tier(band)
            );
        }
    }

    #[test]
    fn openai_request_shape_deserializes() {
        let body = serde_json::json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "system", "content": "You are terse."},
                {"role": "user", "content": "What is 2+2?"}
            ],
            "temperature": 0.2,
            "stream": false
        });
        let req: NormalizedRequest = serde_json::from_value(body).unwrap();
        assert_eq!(req.model, "gpt-4o");
        assert_eq!(req.messages.len(), 2);
        assert_eq!(req.last_user_message().as_deref(), Some("What is 2+2?"));
        assert_eq!(req.system_text(), "You are terse.");
        assert!(!req.stream);
    }

    #[test]
    fn multimodal_content_is_understood() {
        let body = serde_json::json!({
            "model": "gpt-4o",
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "What is in this picture?"},
                    {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}
                ]
            }]
        });
        let req: NormalizedRequest = serde_json::from_value(body).unwrap();
        assert!(req.requires_vision());
        assert_eq!(
            req.last_user_message().as_deref(),
            Some("What is in this picture?")
        );
    }

    #[test]
    fn unknown_provider_parameters_survive_the_round_trip() {
        // A provider adds a parameter tomorrow; we must pass it through, not drop it.
        let body = serde_json::json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "hi"}],
            "seed": 42,
            "logit_bias": {"50256": -100}
        });
        let req: NormalizedRequest = serde_json::from_value(body).unwrap();
        assert_eq!(req.extra.get("seed"), Some(&serde_json::json!(42)));
        assert!(req.extra.contains_key("logit_bias"));
    }

    #[test]
    fn tool_requests_are_detected() {
        let body = serde_json::json!({
            "model": "gpt-4o",
            "messages": [{"role": "user", "content": "weather?"}],
            "tools": [{"type": "function", "function": {"name": "get_weather"}}]
        });
        let req: NormalizedRequest = serde_json::from_value(body).unwrap();
        assert!(req.requires_tools());
        assert!(!req.requires_vision());
    }

    #[test]
    fn token_estimation_scales_with_content() {
        let short = NormalizedRequest::simple("gpt-4o", "hi");
        let long = NormalizedRequest::simple("gpt-4o", &"word ".repeat(1_000));
        assert!(long.estimated_input_tokens() > short.estimated_input_tokens() * 100);
        // ~5000 characters at 4 chars/token, plus framing.
        assert!((1_200..1_400).contains(&long.estimated_input_tokens()));
    }

    #[test]
    fn empty_request_estimates_do_not_panic() {
        let req = NormalizedRequest {
            messages: vec![],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        assert_eq!(req.estimated_input_tokens(), 0);
        assert_eq!(req.last_user_message(), None);
        assert_eq!(req.all_text(), "");
    }

    #[test]
    fn cache_outcome_hit_detection() {
        assert!(CacheOutcome::Exact.is_hit());
        assert!(CacheOutcome::Semantic.is_hit());
        assert!(!CacheOutcome::Miss.is_hit());
        assert!(!CacheOutcome::Skipped.is_hit());
    }
    #[test]
    fn lq040_a_request_with_nothing_to_read_is_invalid() {
        let blank = NormalizedRequest::simple("gpt-4o", " \n\t ");
        assert!(blank.validate().unwrap_err().contains("no content"));
        let blank_parts = NormalizedRequest {
            messages: vec![Message {
                role: Role::User,
                content: Some(Content::Parts(vec![
                    serde_json::json!({"type": "text", "text": "  "}),
                ])),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            }],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        assert!(blank_parts.validate().is_err());
        // An image alone, or a system prompt with a real question, is content.
        let image_only = NormalizedRequest {
            messages: vec![Message {
                role: Role::User,
                content: Some(Content::Parts(vec![
                    serde_json::json!({"type": "image_url", "image_url": {"url": "https://x/y.png"}}),
                ])),
                name: None,
                tool_calls: None,
                tool_call_id: None,
            }],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        assert!(image_only.validate().is_ok());
        assert!(NormalizedRequest::simple("gpt-4o", "hi").validate().is_ok());

        // An empty tool result does not make a whitespace-only request substantial: this
        // is the common agentic shape, and it used to short-circuit the whole check.
        let only_a_tool_result = NormalizedRequest {
            messages: vec![
                Message {
                    role: Role::Assistant,
                    content: None,
                    name: None,
                    tool_calls: Some(serde_json::json!([canonical_tool_call(
                        "call_1", "Bash", "{}"
                    )])),
                    tool_call_id: None,
                },
                Message {
                    role: Role::Tool,
                    content: Some(Content::Text(String::new())),
                    name: None,
                    tool_calls: None,
                    tool_call_id: Some("call_1".into()),
                },
                Message::text(Role::User, "   "),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        assert!(
            only_a_tool_result.validate().is_ok(),
            "the assistant turn's call is substance in its own right"
        );
        let whitespace_after_a_tool_result = NormalizedRequest {
            messages: only_a_tool_result.messages[1..].to_vec(),
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        assert!(
            whitespace_after_a_tool_result.validate().is_err(),
            "an empty tool result plus a whitespace user turn says nothing"
        );
    }

    #[test]
    fn lq040_tool_definitions_must_have_a_valid_name_and_object_parameters() {
        let with_tool = |tool: serde_json::Value| NormalizedRequest {
            tools: vec![tool],
            ..NormalizedRequest::simple("gpt-4o", "hi")
        };
        for bad in [
            serde_json::json!({"type": "function", "function": {"name": 42}}),
            serde_json::json!({"type": "function", "function": {"name": ""}}),
            serde_json::json!({"type": "function", "function": {"name": "a".repeat(65)}}),
            serde_json::json!({"type": "function", "function": {"name": "has space"}}),
            serde_json::json!({"type": "function", "function": {}}),
            serde_json::json!({"type": "function", "function": {"name": "ok", "parameters": []}}),
            serde_json::json!({"name": 7, "input_schema": {"type": "object"}}),
            serde_json::json!({"name": "ok", "input_schema": "object"}),
            // An MCP bridge's dotted name. Only Gemini's grammar allows it; OpenAI and
            // Anthropic answer 400, and a provider 400 ends the fallback chain — so the
            // caller gets a gateway 400 naming the problem instead (LQ-040, round-2
            // review). Validating with the most permissive provider's rule let the
            // request through to die on whichever candidate routing happened to pick.
            serde_json::json!({"type": "function", "function": {"name": "github.create_issue"}}),
        ] {
            assert!(with_tool(bad.clone()).validate().is_err(), "{bad}");
        }
        for good in [
            serde_json::json!({"type": "function", "function": {"name": "get_weather-v2", "parameters": {"type": "object"}}}),
            serde_json::json!({"type": "function", "function": {"name": "a".repeat(64)}}),
            serde_json::json!({"name": "Read", "input_schema": {"type": "object"}}),
            // An Anthropic server tool, named by Anthropic.
            serde_json::json!({"type": "web_search_20250305", "name": "web_search"}),
        ] {
            assert!(with_tool(good.clone()).validate().is_ok(), "{good}");
        }
    }

    #[test]
    fn a047_every_virtual_name_is_recognised_including_the_one_from_model_str_omits() {
        // Audit A-047. Five places spelled this list out and they had drifted: `speed` is a
        // selectable model value but not a `RoutingHint`, so `from_model_str` returns
        // `None` for it. Anything keyed off `from_model_str` alone therefore treated
        // `speed` as a concrete model to dispatch.
        for name in VIRTUAL_MODEL_NAMES {
            assert!(
                is_virtual_model(name),
                "{name} is not recognised as virtual"
            );
            assert!(
                is_virtual_model(&name.to_ascii_uppercase()),
                "{name} is case-sensitive"
            );
            assert!(
                is_virtual_model(&format!("  {name}\t")),
                "{name} is whitespace-sensitive"
            );
        }

        // The specific gap, named so a regression is unambiguous.
        assert!(is_virtual_model("speed"));
        assert!(RoutingHint::from_model_str("speed").is_none());

        // Every name `from_model_str` does map must also be virtual, or the two disagree.
        for name in ["auto", "balanced", "quality", "economy", "cheap"] {
            assert!(RoutingHint::from_model_str(name).is_some());
            assert!(is_virtual_model(name));
        }

        assert_eq!(
            RoutingHint::effective_mode_str("economy", RoutingHint::Auto),
            "economy"
        );
        assert_eq!(
            RoutingHint::effective_mode_str("speed", RoutingHint::Auto),
            "speed"
        );
        assert_eq!(
            RoutingHint::effective_mode_str("auto", RoutingHint::Economy),
            "auto"
        );
        assert_eq!(
            RoutingHint::effective_mode_str("openai/gpt-4o", RoutingHint::Passthrough),
            "passthrough"
        );

        // And a real model is not swallowed by the list.
        for name in [
            "openai/gpt-4o",
            "anthropic/claude-fable-5-1",
            "autopilot",
            "",
        ] {
            assert!(!is_virtual_model(name), "{name} must stay concrete");
        }
    }

    #[test]
    fn canonical_helpers_read_tool_calls_and_data_urls() {
        let call = canonical_tool_call("c", "f", "{\"a\":1}");
        assert_eq!(tool_call_id(&call), Some("c"));
        assert_eq!(tool_call_name(&call), Some("f"));
        assert_eq!(tool_call_arguments(&call), serde_json::json!({"a": 1}));
        assert_eq!(
            tool_call_arguments(&canonical_tool_call("c", "f", "not json")),
            serde_json::json!({})
        );
        assert_eq!(
            parse_data_url("data:image/png;base64,AAAA"),
            Some(("image/png", "AAAA"))
        );
        assert_eq!(parse_data_url("https://example.com/a.png"), None);
        assert_eq!(strip_tool_error_marker("[tool error] boom"), ("boom", true));
    }
}
