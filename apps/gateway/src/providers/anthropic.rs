//! Anthropic Messages API adapter.
//!
//! Anthropic's wire format differs from OpenAI's in four ways that each cause a real bug
//! if missed, so each is handled explicitly below:
//!
//! 1. The system prompt is a **top-level `system` field**, not a message with
//!    `role: "system"`. Leaving it in the array is rejected outright.
//! 2. `max_tokens` is **required**. A request that omits it — perfectly legal against
//!    OpenAI — fails with a 400 unless we supply a default.
//! 3. Response content is an **array of typed blocks**, not a string.
//! 4. Streaming uses **named event types** (`content_block_delta`, `message_delta`)
//!    rather than OpenAI's uniform choice deltas, and usage arrives split across the
//!    opening and closing events.

use super::sse::is_done;
use super::{ChunkStream, Credential, Provider, StreamTimeouts};
use crate::error::{AegisError, Result};
use crate::types::{
    digest_values, AnthropicOriginal, Content, Message, NormalizedRequest, NormalizedResponse,
    OriginalMessage, Role, StreamChunk, ThinkingDelta, TokenUsage, ToolCallDelta, WireShape,
};
use async_trait::async_trait;

/// API version header value. Anthropic requires it on every request.
pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Fallback for `max_tokens` when the caller does not set one.
///
/// Anthropic rejects requests without it. 4096 is generous enough not to truncate normal
/// completions and small enough not to invite runaway cost on a caller's behalf.
pub const DEFAULT_MAX_TOKENS: u32 = 4_096;

/// Models served by Anthropic.
const ANTHROPIC_MODELS: &[&str] = &[
    "claude-3-5-haiku-20241022",
    "claude-3-5-haiku-latest",
    "claude-3-5-sonnet-20241022",
    "claude-3-5-sonnet-latest",
    "claude-3-haiku-20240307",
    "claude-3-opus-20240229",
    "claude-3-5-sonnet",
    "claude-3-5-haiku",
    "claude-sonnet-4-5",
    "claude-opus-4-5",
    "claude-sonnet-5",
    "claude-opus-5",
    "claude-haiku-4-5",
    "claude-opus-4-1",
];

/// Build an Anthropic Messages request body from the canonical form.
///
/// Before live QA (2026-10-25) every message went out as `"content": text`: an assistant
/// turn that only called tools became an empty turn Anthropic rejects, and tool results
/// became plain user text with no `tool_use_id`, so a tool loop routed to Claude failed.
/// Now each canonical message becomes its Anthropic blocks — text, `tool_use`,
/// `tool_result` (consecutive results merged into one user turn), images, documents —
/// and a `/v1/messages` request's own messages go out exactly as the client sent them
/// wherever nothing changed them since (see [`NormalizedRequest::anthropic`]).
pub fn build_body(request: &NormalizedRequest, model: &str) -> serde_json::Value {
    let original = request.anthropic.as_deref();
    let big_enough_to_cache = request.estimated_input_tokens() >= 1024;

    // System and developer messages are hoisted out of the array into `system`.
    let system_text = request.system_text();
    let system_original = original.and_then(|o| o.system.as_ref()).filter(|system| {
        !system_text.is_empty()
            && system.digest == Message::text(Role::System, &system_text).digest()
    });
    // Whether everything before the first message is as the client sent it: the condition,
    // with every earlier message, under which a thinking block the client replays is still
    // valid (Anthropic's history-editing check answers 400 to a replayed block after any
    // change to `system`, `tools` or an earlier message).
    let system_intact = match original {
        Some(o) => match &o.system {
            Some(_) => system_original.is_some(),
            None => system_text.is_empty(),
        },
        None => true,
    };

    let (mut tools, tools_intact) = build_tools(request, original);

    let conversation: Vec<&Message> = request
        .messages
        .iter()
        .filter(|m| !matches!(m.role, Role::System | Role::Developer))
        .collect();
    let built = build_messages(&conversation, original, system_intact && tools_intact);
    let messages = built.values;

    // Whether the client's own breakpoints survive is a property of the body being built,
    // not of the request as it arrived. `cache_control` rides along only where the
    // originals are replayed verbatim; once compression or PII redaction changes a
    // message, the canonical rebuild carries none. Judging by the originals therefore left
    // such a request with *zero* breakpoints — the whole prompt billed at the full input
    // rate on a request the client had explicitly marked — so Aegis places its own
    // whenever the body it is about to send has none of the client's.
    let client_breakpoints = messages.iter().any(contains_cache_control)
        || system_original.is_some_and(|system| contains_cache_control(&system.value))
        || tools.iter().any(contains_cache_control);
    let is_cacheable = big_enough_to_cache && !client_breakpoints;

    let mut body = serde_json::json!({
        "model": model,
        "messages": messages,
        "max_tokens": request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
    });

    let map = body.as_object_mut().expect("constructed as an object");

    if let Some(system) = system_original {
        let mut value = system.value.clone();
        if is_cacheable {
            if let Some(last) = value.as_array_mut().and_then(|blocks| blocks.last_mut()) {
                last["cache_control"] = serde_json::json!({"type": "ephemeral"});
            }
        }
        map.insert("system".into(), value);
    } else if !system_text.is_empty() {
        if is_cacheable {
            map.insert(
                "system".into(),
                serde_json::json!([
                    {
                        "type": "text",
                        "text": system_text,
                        "cache_control": {"type": "ephemeral"}
                    }
                ]),
            );
        } else {
            map.insert("system".into(), serde_json::json!(system_text));
        }
    }
    if let Some(temperature) = request.temperature {
        map.insert("temperature".into(), serde_json::json!(temperature));
    }
    if let Some(top_p) = request.top_p {
        map.insert("top_p".into(), serde_json::json!(top_p));
    }
    if !tools.is_empty() {
        if is_cacheable {
            if let Some(last) = tools.last_mut().and_then(|t| t.as_object_mut()) {
                last.insert(
                    "cache_control".into(),
                    serde_json::json!({"type": "ephemeral"}),
                );
            }
        }
        map.insert("tools".into(), serde_json::Value::Array(tools));
        if let Some(choice) = build_tool_choice(request, original) {
            map.insert("tool_choice".into(), choice);
        }
    }
    if let Some(stop) = &request.stop {
        // Anthropic calls this stop_sequences and requires an array.
        let sequences = match stop {
            serde_json::Value::String(s) => serde_json::json!([s]),
            other => other.clone(),
        };
        map.insert("stop_sequences".into(), sequences);
    }
    // Parameters only a `/v1/messages` client can have set, passed on as sent.
    if let Some(original) = original {
        for (key, value) in &original.params {
            if key == "tool_choice" {
                continue;
            }
            // `thinking` and the messages are one decision, not two. Every replayed
            // assistant turn loses its `thinking` block as soon as the history is not
            // exactly what the client sent (`build_messages` / `strip_thinking`), and an
            // enabled `thinking` in front of an assistant `tool_use` turn with no
            // thinking block is what Anthropic answers 400 to ("Expected `thinking` or
            // `redacted_thinking`") — and a provider 400 ends the fallback chain, the
            // failure class LQ-035 exists to prevent. Routine causes: the compressor
            // eliding a stale tool result, `collapse_whitespace` on the system prompt,
            // PII redaction of any turn. Omitted, the model answers without the replayed
            // reasoning (Anthropic's documented recovery) and the trait's `build_body`
            // puts `REASONING_ALLOWANCE_TOKENS` on top of `max_tokens` so the thinking it
            // still does by default has room.
            if key == "thinking" && !built.intact {
                tracing::info!(
                    "thinking omitted: the history upstream is not the one the client sent"
                );
                continue;
            }
            map.insert(key.clone(), value.clone());
        }
    }
    if request.stream {
        map.insert("stream".into(), serde_json::json!(true));
    }

    body
}

/// Whether `value` carries an Anthropic prompt-caching breakpoint anywhere inside it.
fn contains_cache_control(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            map.contains_key("cache_control") || map.values().any(contains_cache_control)
        }
        serde_json::Value::Array(items) => items.iter().any(contains_cache_control),
        _ => false,
    }
}

/// The tool list, and whether it is exactly what a `/v1/messages` client sent.
///
/// Any gateway breakpoint is placed by the caller, once it knows whether the client's own
/// breakpoints survived into the body.
fn build_tools(
    request: &NormalizedRequest,
    original: Option<&AnthropicOriginal>,
) -> (Vec<serde_json::Value>, bool) {
    let sent = original.and_then(|o| o.tools.as_ref());
    if let Some(sent) = sent.filter(|t| t.digest == digest_values(&request.tools)) {
        return (sent.value.as_array().cloned().unwrap_or_default(), true);
    }
    let mut tools = translate_tools(&request.tools, false);
    // Server tools (`web_search_…`, `bash_…`) have no canonical form, so compression could
    // not have changed them: they go on as sent even when the custom tools were rebuilt.
    if let Some(sent) = sent.and_then(|t| t.value.as_array()) {
        tools.extend(
            sent.iter()
                .filter(|tool| {
                    tool.get("type")
                        .and_then(|t| t.as_str())
                        .is_some_and(|t| t != "custom")
                })
                .cloned(),
        );
    }
    let intact = sent.is_none() && request.tools.is_empty();
    (tools, intact)
}

/// `tool_choice` in Anthropic's shape: a `/v1/messages` client's own, or the canonical
/// one translated (`required` is `any`, a named function `tool`, `parallel_tool_calls:
/// false` is `disable_parallel_tool_use`).
fn build_tool_choice(
    request: &NormalizedRequest,
    original: Option<&AnthropicOriginal>,
) -> Option<serde_json::Value> {
    if let Some(choice) = original.and_then(|o| o.params.get("tool_choice")) {
        return Some(choice.clone());
    }
    let mut choice = match &request.tool_choice {
        Some(serde_json::Value::String(mode)) => match mode.as_str() {
            "required" => serde_json::json!({"type": "any"}),
            "none" => serde_json::json!({"type": "none"}),
            _ => serde_json::json!({"type": "auto"}),
        },
        Some(named) if named.pointer("/function/name").is_some() => serde_json::json!({
            "type": "tool",
            "name": named.pointer("/function/name").cloned().unwrap_or_default(),
        }),
        _ => serde_json::json!({"type": "auto"}),
    };
    let serial = request
        .extra
        .get("parallel_tool_calls")
        .and_then(|v| v.as_bool())
        == Some(false);
    if serial && choice["type"] != "none" {
        choice["disable_parallel_tool_use"] = serde_json::json!(true);
    }
    if request.tool_choice.is_none() && !serial {
        return None;
    }
    Some(choice)
}

/// The `messages` array, and whether the request upstream is the one the client sent.
struct BuiltMessages {
    values: Vec<serde_json::Value>,
    /// `system`, `tools` and every message are exactly as the client sent them, nothing
    /// was redacted, and no `thinking` block was dropped: the one condition under which a
    /// replayed `thinking` block is still valid upstream, and so the one condition under
    /// which `thinking` may be enabled on the body.
    intact: bool,
}

/// Where one entry of the body's `messages` array comes from.
enum Piece {
    /// The client's own message, `originals[index]`.
    Sent(usize),
    /// Rebuilt from the canonical message `conversation[index]`.
    Rebuilt(usize),
}

/// The `messages` array. A client's original message is used whenever the canonical
/// messages it became are all still there and unchanged; everything else is built from
/// the canonical form. `prefix_intact` says whether `system` and `tools` are as sent.
///
/// Decided in two passes, because whether a replayed `thinking` block is valid is a
/// property of the *whole* history, not of the messages before it: an edit anywhere
/// invalidates every signed block in the request, and a block kept in front of an edit
/// would be a 400 that ends the fallback chain. So nothing is emitted until the verdict
/// for the whole conversation is known.
fn build_messages(
    conversation: &[&Message],
    original: Option<&AnthropicOriginal>,
    prefix_intact: bool,
) -> BuiltMessages {
    let originals: &[OriginalMessage] = original.map(|o| o.messages.as_slice()).unwrap_or(&[]);
    let digests: Vec<String> = if originals.is_empty() {
        Vec::new()
    } else {
        conversation.iter().map(|m| m.digest()).collect()
    };

    let mut plan: Vec<Piece> = Vec::new();
    // A redaction is an edit the digests cannot show: a PAN inside a `thinking` block has
    // no canonical form to redact, so the canonical message still matches and the
    // original would be replayed with the PAN in it. Treating any redaction as an edit
    // strips every thinking block instead, which is both what the policy requires
    // (LQ-023/LQ-024, A-031) and what Anthropic's history-editing check requires.
    let mut intact = prefix_intact && !original.is_some_and(|o| o.redactions_applied);
    let mut cursor = 0;
    let mut index = 0;
    while index < conversation.len() {
        let matched = originals.iter().enumerate().skip(cursor).find(|(_, o)| {
            !o.digests.is_empty()
                && digests
                    .get(index..index + o.digests.len())
                    .is_some_and(|run| run == o.digests.as_slice())
        });
        if let Some((position, original)) = matched {
            // An original skipped over was removed (by compression): the history is no
            // longer the client's exact history.
            intact &= position == cursor;
            plan.push(Piece::Sent(position));
            cursor = position + 1;
            index += original.digests.len();
            continue;
        }
        // Built from the canonical form, so the history differs from what any replayed
        // thinking block was produced against.
        intact = intact && originals.is_empty();
        plan.push(Piece::Rebuilt(index));
        index += 1;
    }

    let mut out: Vec<serde_json::Value> = Vec::new();
    for piece in plan {
        match piece {
            Piece::Sent(position) => {
                let mut message = originals[position].message.clone();
                if !intact {
                    strip_thinking(&mut message);
                }
                if message_has_content(&message) {
                    push_merged(&mut out, message);
                }
            }
            Piece::Rebuilt(index) => {
                if let Some(message) = canonical_message(conversation[index], &out) {
                    push_merged(&mut out, message);
                }
            }
        }
    }
    BuiltMessages {
        values: out,
        intact,
    }
}

/// Remove `thinking` / `redacted_thinking` blocks. Sent after a history edit they are a
/// 400 (Anthropic's history-editing check); omitted, the model simply answers without
/// that turn's earlier reasoning, which is the documented recovery.
fn strip_thinking(message: &mut serde_json::Value) {
    if let Some(blocks) = message.get_mut("content").and_then(|c| c.as_array_mut()) {
        blocks.retain(|block| {
            !matches!(
                block.get("type").and_then(|t| t.as_str()),
                Some("thinking") | Some("redacted_thinking")
            )
        });
    }
}

fn message_has_content(message: &serde_json::Value) -> bool {
    match message.get("content") {
        Some(serde_json::Value::String(text)) => !text.trim().is_empty(),
        Some(serde_json::Value::Array(blocks)) => !blocks.is_empty(),
        _ => false,
    }
}

/// Append `message`, merging it into the previous turn when the roles match: Anthropic
/// wants every tool result for one assistant turn in a single user turn, followed by any
/// text the user added.
fn push_merged(out: &mut Vec<serde_json::Value>, message: serde_json::Value) {
    if let Some(last) = out.last_mut() {
        if last.get("role") == message.get("role") {
            let mut blocks = content_blocks(last.get("content"));
            blocks.extend(content_blocks(message.get("content")));
            last["content"] = serde_json::Value::Array(blocks);
            return;
        }
    }
    out.push(message);
}

fn content_blocks(content: Option<&serde_json::Value>) -> Vec<serde_json::Value> {
    match content {
        Some(serde_json::Value::Array(blocks)) => blocks.clone(),
        Some(serde_json::Value::String(text)) if !text.trim().is_empty() => {
            vec![serde_json::json!({"type": "text", "text": text})]
        }
        _ => Vec::new(),
    }
}

/// One canonical message as an Anthropic message, or `None` when nothing in it can be
/// sent (Anthropic rejects an empty turn and a whitespace-only text block).
fn canonical_message(message: &Message, built: &[serde_json::Value]) -> Option<serde_json::Value> {
    match message.role {
        Role::Assistant => {
            let mut blocks = Vec::new();
            if let Some(content) = &message.content {
                blocks.extend(content_to_blocks(content));
            }
            for call in message.tool_call_list() {
                blocks.push(serde_json::json!({
                    "type": "tool_use",
                    "id": crate::types::tool_call_id(call).unwrap_or_default(),
                    "name": crate::types::tool_call_name(call).unwrap_or_default(),
                    "input": crate::types::tool_call_arguments(call),
                }));
            }
            (!blocks.is_empty())
                .then(|| serde_json::json!({"role": "assistant", "content": blocks}))
        }
        Role::Tool => {
            let block = tool_result_block(message, built);
            Some(serde_json::json!({"role": "user", "content": [block]}))
        }
        _ => {
            let blocks = message
                .content
                .as_ref()
                .map(content_to_blocks)
                .unwrap_or_default();
            (!blocks.is_empty()).then(|| serde_json::json!({"role": "user", "content": blocks}))
        }
    }
}

/// A canonical tool message as a `tool_result` block, `is_error` restored from the marker.
///
/// A result whose call is not in the turn just before it (history truncated between them,
/// audit A-014) is a 400 at Anthropic and would end the fallback chain, so it goes as
/// text instead: the model still sees the output.
fn tool_result_block(message: &Message, built: &[serde_json::Value]) -> serde_json::Value {
    let id = message.tool_call_id.as_deref().unwrap_or_default();
    let mut blocks = message
        .content
        .as_ref()
        .map(content_to_blocks)
        .unwrap_or_default();
    let mut is_error = false;
    if let Some(first) = blocks.first_mut().filter(|b| b["type"] == "text") {
        let text = first["text"].as_str().unwrap_or_default().to_string();
        let (rest, marked) = crate::types::strip_tool_error_marker(&text);
        is_error = marked;
        first["text"] = serde_json::json!(rest);
    }
    blocks.retain(|b| {
        b["type"] != "text" || b["text"].as_str().is_some_and(|t| !t.trim().is_empty())
    });

    if id.is_empty() || !called_in_previous_turn(built, id) {
        let mut text = format!("[Output of tool call {id}]");
        for block in &blocks {
            if let Some(t) = block["text"].as_str() {
                text.push('\n');
                text.push_str(t);
            }
        }
        return serde_json::json!({"type": "text", "text": text});
    }

    let mut block = serde_json::json!({"type": "tool_result", "tool_use_id": id});
    match blocks.as_slice() {
        [] => {}
        [only] if only["type"] == "text" => block["content"] = only["text"].clone(),
        _ => block["content"] = serde_json::Value::Array(blocks),
    }
    if is_error {
        block["is_error"] = serde_json::json!(true);
    }
    block
}

/// Whether the most recent assistant turn already built issued the call `id`.
fn called_in_previous_turn(built: &[serde_json::Value], id: &str) -> bool {
    built
        .iter()
        .rev()
        .find(|m| m["role"] == "assistant")
        .and_then(|m| m["content"].as_array())
        .is_some_and(|blocks| {
            blocks
                .iter()
                .any(|b| b["type"] == "tool_use" && b["id"] == id)
        })
}

/// Canonical content as Anthropic content blocks. Text becomes text blocks (never an
/// empty one), `image_url` an image block (base64 from a `data:` URL, otherwise by URL), a
/// `file` with inline data a document block; Anthropic-native parts pass through; audio,
/// which Claude cannot take, is dropped with a log line.
fn content_to_blocks(content: &Content) -> Vec<serde_json::Value> {
    match content {
        Content::Text(text) => {
            if text.trim().is_empty() {
                Vec::new()
            } else {
                vec![serde_json::json!({"type": "text", "text": text})]
            }
        }
        Content::Parts(parts) => parts.iter().filter_map(part_to_block).collect(),
    }
}

fn part_to_block(part: &serde_json::Value) -> Option<serde_json::Value> {
    match part.get("type").and_then(|t| t.as_str()) {
        Some("text") | Some("refusal") => {
            let text = part
                .get("text")
                .or_else(|| part.get("refusal"))
                .and_then(|t| t.as_str())
                .unwrap_or_default();
            if text.trim().is_empty() {
                return None;
            }
            let mut block = serde_json::json!({"type": "text", "text": text});
            if let Some(cache_control) = part.get("cache_control") {
                block["cache_control"] = cache_control.clone();
            }
            Some(block)
        }
        Some("image_url") => {
            let url = part
                .pointer("/image_url/url")
                .or_else(|| part.get("image_url"))
                .and_then(|u| u.as_str())?;
            Some(match crate::types::parse_data_url(url) {
                Some((media_type, data)) => serde_json::json!({
                    "type": "image",
                    "source": {"type": "base64", "media_type": media_type, "data": data},
                }),
                None => serde_json::json!({
                    "type": "image",
                    "source": {"type": "url", "url": url},
                }),
            })
        }
        Some("file") => {
            let data_url = part.pointer("/file/file_data").and_then(|d| d.as_str());
            match data_url.and_then(crate::types::parse_data_url) {
                Some((media_type, data)) => Some(serde_json::json!({
                    "type": "document",
                    "source": {"type": "base64", "media_type": media_type, "data": data},
                })),
                None => {
                    tracing::info!("dropping a file part Claude cannot read (no inline data)");
                    None
                }
            }
        }
        Some("input_audio") => {
            tracing::info!("dropping an audio part: Claude does not accept audio input");
            None
        }
        // Anthropic's own blocks (an image by file id, a document, a search result) kept
        // from a `/v1/messages` request.
        Some(_) => Some(part.clone()),
        None => None,
    }
}

/// Translate OpenAI-style tool definitions into Anthropic's shape.
///
/// OpenAI nests the definition under `function` with `parameters`; Anthropic flattens it
/// and calls the schema `input_schema`. When `is_cacheable` is true, the final tool
/// receives an ephemeral `cache_control` breakpoint, caching all tools for 90% savings.
fn translate_tools(tools: &[serde_json::Value], is_cacheable: bool) -> Vec<serde_json::Value> {
    let total = tools.len();
    tools
        .iter()
        .enumerate()
        .map(|(i, tool)| {
            let mut translated = if let Some(function) = tool.get("function") {
                let mut translated = serde_json::json!({
                    "name": function.get("name").cloned().unwrap_or_default(),
                    "description": function.get("description").cloned().unwrap_or_default(),
                    "input_schema": function
                        .get("parameters")
                        .cloned()
                        .unwrap_or_else(|| serde_json::json!({"type": "object"})),
                });
                if let Some(strict) = function.get("strict") {
                    translated["strict"] = strict.clone();
                }
                translated
            } else {
                // Already in Anthropic shape.
                tool.clone()
            };
            if is_cacheable && i + 1 == total {
                if let Some(obj) = translated.as_object_mut() {
                    obj.insert(
                        "cache_control".into(),
                        serde_json::json!({"type": "ephemeral"}),
                    );
                }
            }
            translated
        })
        .collect()
}
/// Read Anthropic's usage block into normalised token counts.
///
/// Anthropic reports cache tokens as **separate, additive** fields:
/// `input_tokens` counts only the uncached remainder, and
/// `cache_read_input_tokens` / `cache_creation_input_tokens` sit alongside it. A request
/// with an 8,000-token cached prefix and 50 new tokens reports `input_tokens: 50`.
///
/// Reading only `input_tokens` — which is what this adapter did before the enterprise
/// readiness audit — therefore **under-counts** such a request by 8,000 tokens, and
/// under-counting is the direction that quietly loses money on a product whose entire
/// claim is that its cost figures reconcile against the provider's own bill.
fn parse_usage(u: &serde_json::Value) -> TokenUsage {
    let field = |name: &str| u.get(name).and_then(|v| v.as_u64()).unwrap_or(0);
    TokenUsage {
        input_tokens: field("input_tokens"),
        output_tokens: field("output_tokens"),
        cached_input_tokens: field("cache_read_input_tokens"),
        cache_write_tokens: field("cache_creation_input_tokens"),
        estimated: false,
    }
}

/// Parse an Anthropic Messages response into the canonical form.
///
/// `tool_use` blocks become OpenAI-shaped `tool_calls`: live QA found the raw blocks
/// (`{"caller": …, "id": "toolu_…", "input": …, "type": "tool_use"}`) in OpenAI clients'
/// `message.tool_calls`, with `finish_reason: "tool_use"`. The raw body is kept, so a
/// `/v1/messages` client still receives Claude's response exactly, thinking included.
pub fn parse_response(body: &serde_json::Value) -> Result<NormalizedResponse> {
    let blocks = body
        .get("content")
        .and_then(|c| c.as_array())
        .ok_or_else(|| malformed("response contained no content blocks"))?;

    // Concatenate every text block; ignore thinking and other block types for the
    // normalised text view (the raw body is preserved for passthrough).
    let content = blocks
        .iter()
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("text"))
        .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("");

    let calls: Vec<serde_json::Value> = blocks
        .iter()
        .filter(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_use"))
        .map(|b| {
            let input = b
                .get("input")
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            crate::types::canonical_tool_call(
                b.get("id").and_then(|v| v.as_str()).unwrap_or_default(),
                b.get("name").and_then(|v| v.as_str()).unwrap_or_default(),
                &input.to_string(),
            )
        })
        .collect();

    let usage = body.get("usage").map(parse_usage).unwrap_or(TokenUsage {
        estimated: true,
        ..Default::default()
    });

    let finish_reason = if calls.is_empty() {
        body.get("stop_reason")
            .and_then(|v| v.as_str())
            .map(finish_reason_for)
    } else {
        Some("tool_calls".to_string())
    };

    Ok(NormalizedResponse {
        id: body
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        model: body
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        content,
        finish_reason,
        tool_calls: (!calls.is_empty()).then_some(serde_json::Value::Array(calls)),
        usage,
        raw: Some(body.clone()),
    })
}

/// Anthropic's `stop_reason` in OpenAI's vocabulary, which [`NormalizedResponse`] uses.
///
/// A safety `refusal` is OpenAI's `content_filter` (LQ-035); `/v1/messages` clients still
/// get `refusal`, from the raw body or the raw stream event.
pub fn finish_reason_for(stop_reason: &str) -> String {
    match stop_reason {
        "end_turn" | "stop_sequence" | "pause_turn" => "stop",
        "max_tokens" | "model_context_window_exceeded" => "length",
        "tool_use" => "tool_calls",
        "refusal" => "content_filter",
        other => other,
    }
    .to_string()
}

/// Parse one Anthropic SSE payload.
pub fn parse_stream_chunk(data: &str) -> Result<Option<StreamChunk>> {
    if data.is_empty() || is_done(data) {
        return Ok(None);
    }
    let Ok(json) = serde_json::from_str::<serde_json::Value>(data) else {
        return Ok(None);
    };

    let block_index = json.get("index").and_then(|v| v.as_u64()).map(|v| v as u32);

    match json.get("type").and_then(|t| t.as_str()) {
        Some("content_block_delta") => {
            let delta_type = json.pointer("/delta/type").and_then(|t| t.as_str());
            // Thinking text and its signature, for an Anthropic client that replays them.
            if matches!(delta_type, Some("thinking_delta") | Some("signature_delta")) {
                return Ok(Some(StreamChunk {
                    raw: Some(data.to_string()),
                    source_shape: Some(WireShape::Anthropic),
                    thinking: Some(ThinkingDelta {
                        index: block_index.unwrap_or_default(),
                        start: None,
                        delta: json.get("delta").cloned(),
                    }),
                    ..Default::default()
                }));
            }

            let text_delta = json
                .pointer("/delta/text")
                .and_then(|t| t.as_str())
                .unwrap_or_default()
                .to_string();

            // A tool call's arguments stream as `input_json_delta` fragments on this same
            // event type, under `/delta/partial_json` rather than `/delta/text` — this
            // function only ever looked at `.text`, so every fragment of a streamed tool
            // call's arguments looked content-free and was dropped, and the block-start
            // event that announces the call's id/name (below) fared no better: it fell
            // into the `_ => Ok(None)` catch-all this match used to end with. Between the
            // two, a caller streaming a tool call through Anthropic's own surface received
            // text only, with the call itself missing entirely — no error, same silent
            // failure mode as the OpenAI-side version of this bug. Found the same way:
            // re-deriving the real wire format while auditing this gateway's compatibility
            // claims, not from a report.
            let partial_json = json.pointer("/delta/partial_json").and_then(|v| v.as_str());

            if text_delta.is_empty() && partial_json.is_none() {
                return Ok(None);
            }

            let tool_call = partial_json.map(|fragment| ToolCallDelta {
                index: block_index.unwrap_or_default(),
                id: None,
                name: None,
                arguments_fragment: fragment.to_string(),
                extra_content: None,
            });

            Ok(Some(StreamChunk {
                delta: text_delta,
                finish_reason: None,
                usage: None,
                raw: Some(data.to_string()),
                source_shape: Some(WireShape::Anthropic),
                tool_call,
                thinking: None,
            }))
        }
        // Announces a new content block. A `tool_use` block carries the call's id and
        // name; a thinking block (with its signature, or a redacted one with its data) is
        // kept for Anthropic clients. A `text` block opening carries nothing the deltas
        // that follow do not.
        Some("content_block_start") => {
            let block_type = json.pointer("/content_block/type").and_then(|t| t.as_str());
            if matches!(block_type, Some("thinking") | Some("redacted_thinking")) {
                return Ok(Some(StreamChunk {
                    raw: Some(data.to_string()),
                    source_shape: Some(WireShape::Anthropic),
                    thinking: Some(ThinkingDelta {
                        index: block_index.unwrap_or_default(),
                        start: json.get("content_block").cloned(),
                        delta: None,
                    }),
                    ..Default::default()
                }));
            }
            if block_type != Some("tool_use") {
                return Ok(None);
            }
            Ok(Some(StreamChunk {
                delta: String::new(),
                finish_reason: None,
                usage: None,
                raw: Some(data.to_string()),
                source_shape: Some(WireShape::Anthropic),
                tool_call: Some(ToolCallDelta {
                    index: block_index.unwrap_or_default(),
                    id: json
                        .pointer("/content_block/id")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    name: json
                        .pointer("/content_block/name")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    arguments_fragment: String::new(),
                    extra_content: None,
                }),
                thinking: None,
            }))
        }
        // The closing event carries the stop reason and the output token count. Input
        // tokens arrived back on message_start, so the caller stitches them together.
        // The reason is translated to OpenAI's vocabulary; `raw` keeps Anthropic's.
        Some("message_delta") => Ok(Some(StreamChunk {
            delta: String::new(),
            finish_reason: json
                .pointer("/delta/stop_reason")
                .and_then(|v| v.as_str())
                .map(finish_reason_for),
            usage: json.get("usage").map(parse_usage),
            raw: Some(data.to_string()),
            source_shape: Some(WireShape::Anthropic),
            tool_call: None,
            thinking: None,
        })),
        Some("message_start") => {
            // Input and cache token counts are only ever reported here, so a stream that
            // misses this event can never learn them.
            let usage = json.pointer("/message/usage").map(parse_usage);
            Ok(usage.map(|usage| StreamChunk {
                delta: String::new(),
                finish_reason: None,
                usage: Some(usage),
                raw: Some(data.to_string()),
                source_shape: Some(WireShape::Anthropic),
                tool_call: None,
                thinking: None,
            }))
        }
        _ => Ok(None),
    }
}

fn malformed(message: &str) -> AegisError {
    AegisError::Provider {
        provider: "anthropic".to_string(),
        status: 502,
        message: message.to_string(),
    }
}

/// Number a Claude stream's tool calls 0, 1, 2… in the order they open.
///
/// Anthropic numbers content blocks, thinking and text included, so a thinking model's
/// first call is block 1 or 2; forwarded as the call's `index`, an OpenAI client that keeps
/// calls in an array by index got a hole at 0. Thinking blocks keep their block index (the
/// `/v1/messages` renderer keys them separately).
pub fn sequence_tool_calls(upstream: ChunkStream) -> ChunkStream {
    use futures::StreamExt;
    let mut ordinals: std::collections::HashMap<u32, u32> = std::collections::HashMap::new();
    Box::pin(upstream.map(move |item| {
        item.map(|mut chunk| {
            if let Some(call) = chunk.tool_call.as_mut() {
                let next = ordinals.len() as u32;
                call.index = *ordinals.entry(call.index).or_insert(next);
            }
            chunk
        })
    }))
}

/// `(major, minor)` of a Claude model id: `claude-haiku-5-5` is 5.5,
/// `claude-3-5-sonnet-20241022` is 3.5, `claude-sonnet-5` is 5.0. Date suffixes are not
/// versions, so one- and two-digit parts only.
fn claude_version(native: &str) -> Option<(u32, u32)> {
    let numbers: Vec<u32> = native
        .split('-')
        .filter(|part| !part.is_empty() && part.len() <= 2)
        .filter_map(|part| part.parse().ok())
        .collect();
    match numbers.as_slice() {
        [major, minor, ..] => Some((*major, *minor)),
        [major] => Some((*major, 0)),
        [] => None,
    }
}

/// Whether a Claude model rejects `temperature`, `top_p` and `top_k`.
///
/// Anthropic's deprecations page ("API parameter deprecations") says Claude 4.7 and later —
/// Opus 5.5, Sonnet 5.5, Haiku 5.5, Fable 5.1 — answer 400 to a non-default value. Clients
/// written for older models send them routinely, and a 400 ends the fallback chain, so they
/// are dropped for those models (pricing audit PQ-017; `top_k`, which only a `/v1/messages`
/// client can send, since LQ-035). Versions are read from the id: `claude-haiku-5-5` is
/// 5.5, `claude-3-5-sonnet-20241022` is 3.5.
pub fn rejects_sampling_parameters(native: &str) -> bool {
    claude_version(native).is_some_and(|version| version >= (4, 7))
}

/// Whether a Claude model thinks when the request says nothing about thinking.
///
/// Anthropic's model reference (2026-10): Haiku 5.5, Sonnet 5 and 5.5, Opus 5 and 5.5
/// run adaptive thinking when `thinking` is omitted, and Fable 5 / 5.1 always think; the
/// thinking is billed as output and counts against `max_tokens`. Opus 4.7 / 4.8 and every
/// 4.6-or-older model do not think unless asked. So: Claude 5 and later.
pub fn thinks_by_default(native: &str) -> bool {
    native.starts_with("claude-") && claude_version(native).is_some_and(|(major, _)| major >= 5)
}

/// The largest `max_tokens` Claude 5 models accept (128K, Anthropic's model reference).
pub const CLAUDE_MAX_OUTPUT_TOKENS: u32 = 128_000;

/// Anthropic's floor for `thinking.budget_tokens`. A smaller budget is a 400.
pub const MIN_THINKING_BUDGET: u32 = 1024;

/// Whether a Claude model predates extended thinking and so takes no `thinking` block at
/// all (Anthropic introduced it with Claude 3.7).
fn predates_extended_thinking(native: &str) -> bool {
    claude_version(native).is_some_and(|version| version < (3, 7))
}

/// Whether `native` is the model the caller actually asked for, rather than one routing
/// chose in its place. Compared bare, because the caller names it with a provider prefix
/// (`anthropic/claude-opus-5-5`) and the adapter is given the provider-native id (LQ-001).
fn is_the_requested_model(request: &NormalizedRequest, native: &str) -> bool {
    request.model.rsplit('/').next() == Some(native)
}

/// Whether a `/v1/messages` client's own `thinking.budget_tokens` still fits the
/// `max_tokens` the operator's clamp left — the condition under which [`build_body`]
/// keeps the client's `thinking` as a budget rather than dropping it for the default
/// allowance. [`crate::middleware::budget`] reserves against the same answer, so a
/// request whose budget no longer fits is reserved with the allowance included.
pub fn client_thinking_budget_fits(request: &NormalizedRequest) -> bool {
    let max_tokens = u64::from(request.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS));
    let budget = request
        .anthropic
        .as_deref()
        .and_then(|original| original.params.get("thinking"))
        .and_then(|thinking| thinking.get("budget_tokens"))
        .and_then(|budget| budget.as_u64());
    match budget {
        Some(budget) if budget >= max_tokens => max_tokens
            .checked_sub(u64::from(MIN_THINKING_BUDGET))
            .is_some_and(|fitted| fitted >= u64::from(MIN_THINKING_BUDGET)),
        _ => true,
    }
}

/// The Anthropic adapter.
pub struct AnthropicProvider;

#[async_trait]
impl Provider for AnthropicProvider {
    fn id(&self) -> &'static str {
        "anthropic"
    }

    fn supported_models(&self) -> &[&'static str] {
        ANTHROPIC_MODELS
    }

    fn default_base_url(&self) -> &'static str {
        "https://api.anthropic.com/v1"
    }

    fn build_body(&self, request: &NormalizedRequest, model: &str) -> serde_json::Value {
        // Anthropic's API knows `claude-…`, never `anthropic/claude-…` (LQ-001).
        let native = super::native_model_id(self.id(), model);
        let mut body = build_body(request, native);
        let Some(map) = body.as_object_mut() else {
            return body;
        };
        if rejects_sampling_parameters(native) {
            map.remove("temperature");
            map.remove("top_p");
            map.remove("top_k");
        }
        // LQ-035: a Claude 5 model thinks unless told otherwise, and the thinking counts
        // against `max_tokens` — live QA got an empty answer with all 300 output tokens
        // billed (request 269, Haiku 5.5). As for Gemini and OpenAI's reasoning models,
        // `max_tokens` keeps meaning the answer and thinking gets room on top, billed only
        // when used. Thinking is never turned off instead: `{type: "disabled"}` and
        // `budget_tokens` are 400s on several of these models. A client that configured
        // thinking itself sized `max_tokens` for it.
        // A client's own `thinking.budget_tokens` must stay *below* `max_tokens` or
        // Anthropic answers 400, and a 400 ends the fallback chain (the failure class
        // LQ-035 guards against). The operator's `max_tokens_per_request` clamp runs
        // before any adapter, so a `/v1/messages` request that was consistent when the
        // client sent it (32000 / 24000) can reach here inconsistent (16384 / 24000).
        // The budget is lowered to fit rather than the operator's ceiling lifted; below
        // Anthropic's 1024 floor there is no budget that fits, so `thinking` is omitted
        // and the default allowance below applies instead.
        if let (Some(max_tokens), Some(budget)) = (
            map.get("max_tokens").and_then(|v| v.as_u64()),
            map.get("thinking")
                .and_then(|t| t.get("budget_tokens"))
                .and_then(|v| v.as_u64()),
        ) {
            if budget >= max_tokens {
                match max_tokens.checked_sub(u64::from(MIN_THINKING_BUDGET)) {
                    Some(fitted) if fitted >= u64::from(MIN_THINKING_BUDGET) => {
                        tracing::info!(
                            model = %native,
                            "thinking budget lowered to fit the request's max_tokens"
                        );
                        map["thinking"]["budget_tokens"] = serde_json::json!(fitted);
                    }
                    _ => {
                        tracing::info!(
                            model = %native,
                            "max_tokens leaves no room for a thinking budget; thinking omitted"
                        );
                        map.remove("thinking");
                    }
                }
            }
        }
        // The client configured `thinking` for the model it *named*. Routing may serve a
        // different one, and `thinking` is not a parameter every Claude model accepts in
        // every shape: `{"type": "adaptive"}` is the Claude 5 mode, and nothing before
        // 3.7 takes a `thinking` block at all. Sent to a model that does not know it the
        // request is a 400 — which ends the fallback chain, when on the requested model it
        // would have worked. So a *substituted* model is served without the client's
        // thinking configuration, and the default allowance below covers the reasoning
        // budget instead. The requested model keeps the request exactly as sent even where
        // the gateway cannot tell whether that model takes the mode: dropping it there
        // would silently reduce reasoning the client asked for by name (CLAUDE.md: never
        // silently downgrade; when unsure, keep the request as sent).
        if map.contains_key("thinking")
            && (predates_extended_thinking(native) || !is_the_requested_model(request, native))
        {
            tracing::info!(
                model = %native,
                "thinking omitted: not the model the client configured it for"
            );
            map.remove("thinking");
        }
        // Whether the client's own thinking configuration survived into the body. Every
        // path that drops it — the clamp reconciliation above, a substituted model, a
        // history that is no longer the client's (`build_body`) — lands here, so the
        // allowance covers the thinking the model still does on its own.
        let thinking_omitted = request.configures_thinking() && !map.contains_key("thinking");
        if thinks_by_default(native) && (!request.configures_thinking() || thinking_omitted) {
            if let Some(answer) = map.get("max_tokens").and_then(|v| v.as_u64()) {
                let answer = answer.min(u64::from(u32::MAX)) as u32;
                let limit = answer
                    .saturating_add(super::REASONING_ALLOWANCE_TOKENS)
                    .min(CLAUDE_MAX_OUTPUT_TOKENS.max(answer));
                map.insert("max_tokens".into(), serde_json::json!(limit));
            }
        }
        // A forced `tool_choice` goes upstream as the client set it. An earlier revision
        // relaxed `any`/`tool` to `auto` for a hardcoded list of models said to answer 400
        // to it, which no live request or current doc section confirms. Guessing wrong
        // costs more than the 400 it avoids: the client asked for a call, would silently
        // receive prose, and would read `tool_calls[0]` of nothing (CLAUDE.md: never
        // silently downgrade; when unsure, keep the request as sent). If a 400 is ever
        // observed, the catalogue is where the model's limits belong, not a name table.
        body
    }

    fn parse_response(&self, body: &serde_json::Value) -> Result<NormalizedResponse> {
        parse_response(body)
    }

    fn parse_stream_chunk(&self, data: &str) -> Result<Option<StreamChunk>> {
        parse_stream_chunk(data)
    }

    fn chat_path(&self, _model: &str) -> String {
        "/messages".to_string()
    }

    fn auth_headers(&self, credential: &Credential) -> Vec<(String, String)> {
        vec![
            ("x-api-key".to_string(), credential.api_key.clone()),
            (
                "anthropic-version".to_string(),
                ANTHROPIC_VERSION.to_string(),
            ),
        ]
    }

    async fn chat_stream(
        &self,
        http: &reqwest::Client,
        request: &NormalizedRequest,
        model: &str,
        credential: &Credential,
        timeouts: StreamTimeouts,
        idempotency_key: Option<&str>,
    ) -> Result<ChunkStream> {
        let base = credential
            .base_url
            .as_deref()
            .unwrap_or_else(|| self.default_base_url());
        let url = format!("{}{}", base.trim_end_matches('/'), self.chat_path(model));
        let mut body = self.build_body(request, model);
        if let Some(map) = body.as_object_mut() {
            map.insert("stream".into(), serde_json::json!(true));
        }
        super::openai::open_stream(
            http,
            &url,
            body,
            super::with_idempotency_key(self.auth_headers(credential), idempotency_key),
            "anthropic",
            timeouts,
            parse_stream_chunk,
        )
        .await
        .map(sequence_tool_calls)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_4_7_and_later_never_receive_temperature_or_top_p() {
        let request = NormalizedRequest {
            temperature: Some(0.0),
            top_p: Some(0.9),
            ..NormalizedRequest::simple("anthropic/claude-haiku-5-5", "hi")
        };
        for model in [
            "anthropic/claude-haiku-5-5",
            "anthropic/claude-fable-5-1",
            "claude-opus-4-7",
            "claude-sonnet-5-5",
        ] {
            let body = AnthropicProvider.build_body(&request, model);
            assert!(body.get("temperature").is_none(), "{model}");
            assert!(body.get("top_p").is_none(), "{model}");
        }
        for model in [
            "anthropic/claude-sonnet-4-6",
            "claude-opus-4-5",
            "claude-3-5-sonnet-20241022",
            "claude-opus-4-5-20251101",
        ] {
            let body = AnthropicProvider.build_body(&request, model);
            assert_eq!(body["temperature"], 0.0, "{model}");
        }
    }

    #[test]
    fn cache_tokens_are_additive_and_all_captured() {
        // Anthropic reports cache tokens as *separate* fields: `input_tokens` counts only
        // the uncached remainder. Reading it alone -- which this adapter did before the
        // enterprise readiness audit -- silently under-counts a heavily-cached request by
        // the entire cached prefix, which for a long system prompt is most of the request.
        let body = serde_json::json!({
            "id": "msg_1",
            "model": "claude-sonnet-5",
            "content": [{"type": "text", "text": "hi"}],
            "usage": {
                "input_tokens": 50,
                "output_tokens": 10,
                "cache_read_input_tokens": 8_000,
                "cache_creation_input_tokens": 1_200
            }
        });

        let usage = parse_response(&body).unwrap().usage;
        assert_eq!(usage.input_tokens, 50, "the uncached remainder only");
        assert_eq!(usage.cached_input_tokens, 8_000);
        assert_eq!(usage.cache_write_tokens, 1_200);
        assert_eq!(
            usage.total_input(),
            9_250,
            "every input token the model saw, at whatever rate"
        );
    }

    #[test]
    fn a_response_without_cache_fields_reports_no_cached_tokens() {
        let body = serde_json::json!({
            "id": "msg_1",
            "model": "claude-sonnet-5",
            "content": [{"type": "text", "text": "hi"}],
            "usage": {"input_tokens": 100, "output_tokens": 10}
        });
        let usage = parse_response(&body).unwrap().usage;
        assert_eq!(usage.cached_input_tokens, 0);
        assert_eq!(usage.cache_write_tokens, 0);
        assert_eq!(usage.total_input(), 100);
    }
    use crate::types::{Message, Role};

    fn request_with_system() -> NormalizedRequest {
        NormalizedRequest {
            messages: vec![
                Message::text(Role::System, "You are terse."),
                Message::text(Role::User, "Hello"),
                Message::text(Role::Assistant, "Hi."),
                Message::text(Role::User, "What is 2+2?"),
            ],
            temperature: Some(0.3),
            ..NormalizedRequest::simple("claude-sonnet-4-5", "")
        }
    }

    #[test]
    fn system_prompt_is_hoisted_out_of_the_message_array() {
        // Anthropic rejects a system-role message outright, so this is a hard requirement.
        let body = build_body(&request_with_system(), "claude-sonnet-4-5");
        assert_eq!(body["system"], "You are terse.");
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert!(
            messages.iter().all(|m| m["role"] != "system"),
            "a system role leaked into the message array"
        );
    }

    #[test]
    fn max_tokens_is_always_present() {
        // Required by Anthropic. Omitting it turns a valid OpenAI-shaped request into a
        // 400 the caller never made a mistake to earn.
        let mut req = request_with_system();
        req.max_tokens = None;
        let body = build_body(&req, "claude-sonnet-4-5");
        assert_eq!(body["max_tokens"], DEFAULT_MAX_TOKENS);

        req.max_tokens = Some(100);
        assert_eq!(build_body(&req, "claude-sonnet-4-5")["max_tokens"], 100);
    }

    #[test]
    fn only_user_and_assistant_roles_are_emitted() {
        let req = NormalizedRequest {
            messages: vec![
                Message::text(Role::User, "q"),
                Message::text(Role::Assistant, "a"),
                Message::text(Role::Tool, "tool result"),
            ],
            ..NormalizedRequest::simple("claude-sonnet-4-5", "")
        };
        let body = build_body(&req, "claude-sonnet-4-5");
        for message in body["messages"].as_array().unwrap() {
            let role = message["role"].as_str().unwrap();
            assert!(
                role == "user" || role == "assistant",
                "illegal role: {role}"
            );
        }
    }

    #[test]
    fn requests_with_no_system_prompt_omit_the_field() {
        let req = NormalizedRequest::simple("claude-sonnet-4-5", "hi");
        let body = build_body(&req, "claude-sonnet-4-5");
        assert!(
            body.get("system").is_none(),
            "empty system must be omitted, not sent as ''"
        );
    }

    #[test]
    fn stop_string_is_promoted_to_an_array() {
        let mut req = request_with_system();
        req.stop = Some(serde_json::json!("END"));
        let body = build_body(&req, "claude-sonnet-4-5");
        assert_eq!(body["stop_sequences"], serde_json::json!(["END"]));

        req.stop = Some(serde_json::json!(["A", "B"]));
        assert_eq!(
            build_body(&req, "claude-sonnet-4-5")["stop_sequences"],
            serde_json::json!(["A", "B"])
        );
    }

    #[test]
    fn openai_tool_definitions_are_translated() {
        let mut req = request_with_system();
        req.tools = vec![serde_json::json!({
            "type": "function",
            "function": {
                "name": "get_weather",
                "description": "Get weather",
                "parameters": {"type": "object", "properties": {"city": {"type": "string"}}}
            }
        })];
        let body = build_body(&req, "claude-sonnet-4-5");
        let tool = &body["tools"][0];
        assert_eq!(tool["name"], "get_weather");
        assert_eq!(tool["description"], "Get weather");
        assert_eq!(tool["input_schema"]["properties"]["city"]["type"], "string");
        assert!(
            tool.get("function").is_none(),
            "OpenAI nesting must be flattened"
        );
    }

    #[test]
    fn native_anthropic_tools_pass_through_unchanged() {
        let mut req = request_with_system();
        req.tools = vec![serde_json::json!({
            "name": "native", "input_schema": {"type": "object"}
        })];
        let body = build_body(&req, "claude-sonnet-4-5");
        assert_eq!(body["tools"][0]["name"], "native");
    }

    #[test]
    fn response_content_blocks_are_concatenated() {
        let body = serde_json::json!({
            "id": "msg_01",
            "model": "claude-sonnet-4-5",
            "content": [
                {"type": "text", "text": "The answer "},
                {"type": "text", "text": "is 4."}
            ],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 15, "output_tokens": 8}
        });
        let parsed = parse_response(&body).unwrap();
        assert_eq!(parsed.content, "The answer is 4.");
        assert_eq!(parsed.id, "msg_01");
        // NormalizedResponse speaks OpenAI's vocabulary; the raw body keeps Anthropic's.
        assert_eq!(parsed.finish_reason.as_deref(), Some("stop"));
        assert_eq!(parsed.raw.as_ref().unwrap()["stop_reason"], "end_turn");
        assert_eq!(parsed.usage.input_tokens, 15);
        assert_eq!(parsed.usage.output_tokens, 8);
        assert!(!parsed.usage.estimated);
    }

    #[test]
    fn non_text_blocks_are_excluded_from_the_text_view() {
        let body = serde_json::json!({
            "id": "msg_02", "model": "claude-opus-4-5",
            "content": [
                {"type": "thinking", "thinking": "internal reasoning"},
                {"type": "text", "text": "visible answer"}
            ],
            "usage": {"input_tokens": 1, "output_tokens": 1}
        });
        let parsed = parse_response(&body).unwrap();
        assert_eq!(parsed.content, "visible answer");
        assert!(!parsed.content.contains("internal reasoning"));
    }

    #[test]
    fn tool_use_blocks_become_canonical_tool_calls() {
        // Shaped exactly like live QA's claude-sonnet-4-6 response, whose raw block reached
        // an OpenAI client's message.tool_calls with finish_reason "tool_use".
        let body = serde_json::json!({
            "id": "msg_03", "model": "claude-sonnet-4-6", "type": "message", "role": "assistant",
            "content": [{
                "caller": {"type": "direct"},
                "id": "toolu_01ABC", "input": {"city": "Paris"},
                "name": "get_weather", "type": "tool_use"
            }],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 30, "output_tokens": 12}
        });
        let parsed = parse_response(&body).unwrap();
        assert_eq!(
            parsed.tool_calls,
            Some(serde_json::json!([{
                "id": "toolu_01ABC",
                "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}
            }]))
        );
        assert_eq!(parsed.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(parsed.content, "");
        // The raw body, `caller` and all, is what a /v1/messages client still receives.
        assert_eq!(
            parsed.raw.unwrap()["content"][0]["caller"]["type"],
            "direct"
        );
    }

    #[test]
    fn malformed_responses_are_rejected() {
        assert!(parse_response(&serde_json::json!({"id": "x"})).is_err());
    }

    #[test]
    fn streaming_input_tokens_come_from_message_start() {
        let chunk = parse_stream_chunk(
            r#"{"type":"message_start","message":{"usage":{"input_tokens":42,"output_tokens":0}}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(chunk.usage.unwrap().input_tokens, 42);
        assert_eq!(chunk.delta, "");
    }

    #[test]
    fn streaming_text_deltas_decode() {
        let chunk = parse_stream_chunk(
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(chunk.delta, "Hello");
    }

    #[test]
    fn a_tool_use_content_block_start_is_kept_with_its_id_and_name() {
        // Before this session's fix, every content_block_start fell into the catch-all
        // that correctly drops a text block's content-free opener — including this one,
        // which carries the only place a streamed tool call's id and name ever appear.
        let chunk = parse_stream_chunk(
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_01","name":"get_weather","input":{}}}"#,
        )
        .unwrap()
        .expect("a tool_use block-start must be kept, not dropped like a text block-start");

        let tc = chunk.tool_call.expect("must carry a ToolCallDelta");
        assert_eq!(tc.index, 1);
        assert_eq!(tc.id.as_deref(), Some("toolu_01"));
        assert_eq!(tc.name.as_deref(), Some("get_weather"));
        assert_eq!(tc.arguments_fragment, "");
        assert_eq!(chunk.source_shape, Some(WireShape::Anthropic));
    }

    #[test]
    fn a_text_content_block_start_is_still_dropped() {
        // The fix must not turn every content_block_start into a kept event — only the
        // tool_use ones carry anything worth forwarding.
        assert!(parse_stream_chunk(
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn a_tool_use_argument_fragment_is_kept_even_with_no_text() {
        // input_json_delta carries its payload under `delta.partial_json`, not
        // `delta.text` — the field this function's `delta` extraction has always looked
        // at. Before the fix, every fragment of a streamed tool call's arguments looked
        // exactly as content-free as a chunk carrying nothing at all.
        let chunk = parse_stream_chunk(
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"loc"}}"#,
        )
        .unwrap()
        .expect("a partial_json fragment must be kept");

        assert_eq!(chunk.delta, "", "no text delta on a tool-argument fragment");
        let tc = chunk.tool_call.expect("must carry a ToolCallDelta");
        assert_eq!(tc.index, 1);
        assert_eq!(tc.arguments_fragment, "{\"loc");
        assert!(tc.id.is_none(), "a continuing fragment names no id");
    }

    #[test]
    fn streaming_output_tokens_come_from_message_delta() {
        let chunk = parse_stream_chunk(
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":25}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(chunk.finish_reason.as_deref(), Some("stop"));
        assert_eq!(chunk.usage.unwrap().output_tokens, 25);
    }

    #[test]
    fn structural_stream_events_produce_nothing() {
        for event in [
            r#"{"type":"ping"}"#,
            r#"{"type":"content_block_start","index":0}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_stop"}"#,
        ] {
            assert!(parse_stream_chunk(event).unwrap().is_none(), "{event}");
        }
    }

    #[test]
    fn a_full_streamed_conversation_reconstructs_the_text_and_usage() {
        // End to end over a realistic event sequence: the concatenated deltas must equal
        // the intended message, and both token counts must be recoverable.
        let events = [
            r#"{"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":0}}}"#,
            r#"{"type":"content_block_start","index":0}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"text":"2"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"text":" + "}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"text":"2 = 4"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":7}}"#,
            r#"{"type":"message_stop"}"#,
        ];

        let mut text = String::new();
        let mut input_tokens = 0;
        let mut output_tokens = 0;
        let mut finish = None;
        for event in events {
            if let Some(chunk) = parse_stream_chunk(event).unwrap() {
                text.push_str(&chunk.delta);
                if let Some(usage) = chunk.usage {
                    if usage.input_tokens > 0 {
                        input_tokens = usage.input_tokens;
                    }
                    if usage.output_tokens > 0 {
                        output_tokens = usage.output_tokens;
                    }
                }
                if chunk.finish_reason.is_some() {
                    finish = chunk.finish_reason;
                }
            }
        }
        assert_eq!(text, "2 + 2 = 4");
        assert_eq!(input_tokens, 10);
        assert_eq!(output_tokens, 7);
        assert_eq!(finish.as_deref(), Some("stop"));
    }

    #[test]
    fn auth_uses_x_api_key_and_a_version_header() {
        let headers = AnthropicProvider.auth_headers(&Credential::new("sk-ant-test"));
        assert!(headers
            .iter()
            .any(|(k, v)| k == "x-api-key" && v == "sk-ant-test"));
        assert!(headers
            .iter()
            .any(|(k, v)| k == "anthropic-version" && v == ANTHROPIC_VERSION));
        // Anthropic does not use bearer auth; sending one silently fails to authenticate.
        assert!(!headers.iter().any(|(k, _)| k == "authorization"));
    }

    #[test]
    fn adapter_metadata_is_correct() {
        let provider = AnthropicProvider;
        assert_eq!(provider.id(), "anthropic");
        assert_eq!(provider.chat_path("claude-sonnet-4-5"), "/messages");
        assert!(provider.supports("claude-sonnet-4-5"));
        assert!(provider.supports("anthropic/claude-opus-4-5"));
        assert!(!provider.supports("gpt-4o"));
    }

    #[test]
    fn anthropic_cache_control_injected_when_cacheable() {
        let large_prompt = "system instruction ".repeat(300); // > 1024 tokens
        let mut request = NormalizedRequest::simple("claude-sonnet-4-5", "hello");
        request
            .messages
            .insert(0, Message::text(Role::System, &large_prompt));
        request.tools = vec![serde_json::json!({
            "type": "function",
            "function": {
                "name": "lookup",
                "description": "lookup tool",
                "parameters": {"type": "object"}
            }
        })];

        let body = build_body(&request, "claude-sonnet-4-5");
        let system = &body["system"];
        assert!(system.is_array());
        assert_eq!(system[0]["cache_control"]["type"], "ephemeral");

        let tools = &body["tools"];
        assert!(tools.is_array());
        assert_eq!(tools[0]["cache_control"]["type"], "ephemeral");
    }
    // -----------------------------------------------------------------------------------
    // Canonical tool loops (live QA 2026-10-25: tool calls and results were flattened to
    // text, so a tool loop routed to Claude failed)
    // -----------------------------------------------------------------------------------

    fn call(id: &str, name: &str, arguments: &str) -> serde_json::Value {
        crate::types::canonical_tool_call(id, name, arguments)
    }

    fn tool_result(id: &str, content: Content) -> Message {
        Message {
            role: Role::Tool,
            content: Some(content),
            name: None,
            tool_calls: None,
            tool_call_id: Some(id.to_string()),
        }
    }

    fn assistant_calling(calls: Vec<serde_json::Value>) -> Message {
        Message {
            role: Role::Assistant,
            content: None,
            name: None,
            tool_calls: Some(serde_json::Value::Array(calls)),
            tool_call_id: None,
        }
    }

    /// System, user, an assistant tool call, its result, and a follow-up: the 4-turn loop.
    fn tool_loop(user: Content, result: Content) -> NormalizedRequest {
        NormalizedRequest {
            messages: vec![
                Message::text(Role::System, "You are a coding agent."),
                Message {
                    role: Role::User,
                    content: Some(user),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                },
                assistant_calling(vec![call("call_1", "read_file", "{\"path\":\"a.py\"}")]),
                tool_result("call_1", result),
                Message::text(Role::User, "Now fix it."),
            ],
            tools: vec![serde_json::json!({"type": "function", "function": {
                "name": "read_file", "parameters": {"type": "object"}}})],
            ..NormalizedRequest::simple("anthropic/claude-sonnet-4-6", "")
        }
    }

    #[test]
    fn a_four_turn_tool_loop_becomes_tool_use_and_tool_result_blocks() {
        let request = tool_loop(
            Content::Text("What does a.py do?".into()),
            Content::Text("def f():\n    return 1\n".into()),
        );
        let body = AnthropicProvider.build_body(&request, "anthropic/claude-sonnet-4-6");
        assert_eq!(body["system"], "You are a coding agent.");
        assert_eq!(
            body["messages"],
            serde_json::json!([
                {"role": "user", "content": [{"type": "text", "text": "What does a.py do?"}]},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "call_1", "name": "read_file", "input": {"path": "a.py"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "call_1", "content": "def f():\n    return 1\n"},
                    {"type": "text", "text": "Now fix it."}
                ]}
            ])
        );
    }

    #[test]
    fn images_become_image_blocks_in_user_turns_and_tool_results() {
        let request = tool_loop(
            Content::Parts(vec![
                serde_json::json!({"type": "text", "text": "Compare these."}),
                serde_json::json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}),
                serde_json::json!({"type": "image_url", "image_url": {"url": "https://example.com/b.jpg"}}),
            ]),
            Content::Parts(vec![
                serde_json::json!({"type": "text", "text": "screenshot taken"}),
                serde_json::json!({"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,BBBB"}}),
            ]),
        );
        let body = build_body(&request, "claude-sonnet-4-6");
        assert_eq!(
            body["messages"][0]["content"],
            serde_json::json!([
                {"type": "text", "text": "Compare these."},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
                {"type": "image", "source": {"type": "url", "url": "https://example.com/b.jpg"}}
            ])
        );
        assert_eq!(
            body["messages"][2]["content"][0],
            serde_json::json!({"type": "tool_result", "tool_use_id": "call_1", "content": [
                {"type": "text", "text": "screenshot taken"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "BBBB"}}
            ]})
        );
    }

    #[test]
    fn a_failed_tool_is_sent_back_with_is_error_and_the_marker_removed() {
        let request = tool_loop(
            Content::Text("Run it".into()),
            Content::Text(format!(
                "{}command not found",
                crate::types::TOOL_ERROR_MARKER
            )),
        );
        let block = &build_body(&request, "claude-sonnet-4-6")["messages"][2]["content"][0];
        assert_eq!(block["is_error"], true);
        assert_eq!(block["content"], "command not found");
    }

    #[test]
    fn parallel_tool_results_share_one_user_turn_in_order() {
        let request = NormalizedRequest {
            messages: vec![
                Message::text(Role::User, "Read both"),
                assistant_calling(vec![call("a", "read", "{}"), call("b", "read", "{}")]),
                tool_result("a", Content::Text("A".into())),
                tool_result("b", Content::Text("B".into())),
            ],
            ..NormalizedRequest::simple("claude-sonnet-4-6", "")
        };
        let body = build_body(&request, "claude-sonnet-4-6");
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        let ids: Vec<&str> = messages[2]["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| b["tool_use_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["a", "b"]);
    }

    #[test]
    fn a14_a_tool_result_whose_call_was_truncated_away_goes_as_text_not_a_400() {
        let request = NormalizedRequest {
            messages: vec![
                Message::text(Role::User, "continue"),
                tool_result("call_gone", Content::Text("old output".into())),
            ],
            ..NormalizedRequest::simple("claude-sonnet-4-6", "")
        };
        let body = build_body(&request, "claude-sonnet-4-6");
        let wire = body["messages"].to_string();
        assert!(!wire.contains("tool_result"), "{wire}");
        assert!(
            wire.contains("old output"),
            "the model still sees it: {wire}"
        );
    }

    #[test]
    fn no_empty_or_whitespace_only_text_block_is_ever_sent() {
        // Anthropic rejects both; an assistant turn that only called tools used to go out
        // as `"content": ""`.
        let request = NormalizedRequest {
            messages: vec![
                Message::text(Role::User, "go"),
                Message {
                    content: Some(Content::Text("   ".into())),
                    ..assistant_calling(vec![call("c", "run", "{}")])
                },
                tool_result("c", Content::Text(String::new())),
                Message::text(Role::Assistant, ""),
                Message::text(Role::User, "and?"),
            ],
            ..NormalizedRequest::simple("claude-sonnet-4-6", "")
        };
        let body = build_body(&request, "claude-sonnet-4-6");
        for message in body["messages"].as_array().unwrap() {
            let blocks = message["content"].as_array().unwrap();
            assert!(!blocks.is_empty(), "{message}");
            for block in blocks {
                if block["type"] == "text" {
                    assert!(
                        !block["text"].as_str().unwrap().trim().is_empty(),
                        "{block}"
                    );
                }
            }
        }
        assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
    }

    #[test]
    fn a_forced_tool_choice_is_translated_into_anthropics_vocabulary() {
        let mut request = tool_loop(Content::Text("q".into()), Content::Text("r".into()));
        request.tool_choice =
            Some(serde_json::json!({"type": "function", "function": {"name": "read_file"}}));
        let body = AnthropicProvider.build_body(&request, "anthropic/claude-sonnet-4-6");
        assert_eq!(
            body["tool_choice"],
            serde_json::json!({"type": "tool", "name": "read_file"})
        );

        request.tool_choice = Some(serde_json::json!("required"));
        request
            .extra
            .insert("parallel_tool_calls".into(), serde_json::json!(false));
        let body = AnthropicProvider.build_body(&request, "anthropic/claude-sonnet-4-6");
        assert_eq!(
            body["tool_choice"],
            serde_json::json!({"type": "any", "disable_parallel_tool_use": true})
        );
    }

    #[test]
    fn lq035_claude_5_models_get_room_to_think_on_top_of_the_answer_budget() {
        // Live QA request 269: claude-haiku-5-5 at max_tokens 300 spent all 300 thinking
        // and answered with nothing.
        let request = NormalizedRequest {
            max_tokens: Some(300),
            ..NormalizedRequest::simple("anthropic/claude-haiku-5-5", "Answer briefly.")
        };
        for model in [
            "anthropic/claude-haiku-5-5",
            "claude-sonnet-5",
            "claude-sonnet-5-5",
            "claude-opus-5",
            "claude-opus-5-5",
            "claude-fable-5",
            "claude-fable-5-1",
        ] {
            let body = AnthropicProvider.build_body(&request, model);
            assert_eq!(
                body["max_tokens"],
                300 + super::super::REASONING_ALLOWANCE_TOKENS,
                "{model}"
            );
            // Thinking is never configured on the client's behalf: `disabled` and
            // `budget_tokens` are 400s on several of these models.
            assert!(body.get("thinking").is_none(), "{model}");
        }
        for model in [
            "claude-opus-4-8",
            "claude-opus-4-7",
            "claude-sonnet-4-6",
            "claude-haiku-4-5",
        ] {
            assert_eq!(
                AnthropicProvider.build_body(&request, model)["max_tokens"],
                300,
                "{model}"
            );
        }
        // Capped at the 128K maximum output.
        let big = NormalizedRequest {
            max_tokens: Some(127_000),
            ..request.clone()
        };
        assert_eq!(
            AnthropicProvider.build_body(&big, "claude-haiku-5-5")["max_tokens"],
            CLAUDE_MAX_OUTPUT_TOKENS
        );
        // A /v1/messages client that configured thinking sized max_tokens for it.
        let configured = NormalizedRequest {
            anthropic: Some(Box::new(AnthropicOriginal {
                params: [(
                    "thinking".to_string(),
                    serde_json::json!({"type": "adaptive"}),
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            })),
            ..request
        };
        let body = AnthropicProvider.build_body(&configured, "claude-haiku-5-5");
        assert_eq!(body["max_tokens"], 300);
        assert_eq!(body["thinking"]["type"], "adaptive");
    }

    /// The digest gate is the only thing between a `redact_pii` policy and the client's
    /// own unredacted blocks: `AnthropicOriginal` holds a `/v1/messages` request's
    /// messages byte-for-byte and they are replayed upstream wherever a message's digest
    /// still matches. Redaction rewrites the canonical message, the digest stops
    /// matching, and the turn is rebuilt from the redacted form — but nothing used to
    /// pin that, so a `#[serde(skip)]` field on `Message`, a `digest()` over text alone
    /// or a looser run match in `build_messages` would send the PAN upstream with all
    /// 1374 lib tests green (A-031, LQ-023/LQ-024).
    #[test]
    fn a031_a_redacted_tool_block_is_rebuilt_rather_than_replayed_as_sent() {
        const PAN: &str = "4111 1111 1111 1111";
        let sent = serde_json::json!({
            "model": "claude-sonnet-5-5",
            "max_tokens": 1024,
            "system": "You are a payments assistant.",
            "tools": [{"name": "charge", "input_schema": {"type": "object"}}],
            "messages": [
                {"role": "user", "content": "charge this card"},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "charge",
                     "input": {"content": format!("card {PAN}")}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1",
                     "content": format!("charged card {PAN}")}
                ]}
            ]
        });
        let normalize = |body: &serde_json::Value| {
            serde_json::from_value::<crate::routes::anthropic_compat::AnthropicRequest>(
                body.clone(),
            )
            .unwrap()
            .normalize()
        };

        // Nothing redacted: the client's own blocks are what goes upstream.
        let request = normalize(&sent);
        let verbatim = AnthropicProvider.build_body(&request, "claude-sonnet-5-5");
        assert_eq!(verbatim["messages"], sent["messages"]);
        assert_eq!(verbatim["system"], sent["system"]);

        // Redacted: every copy of the PAN is gone from the body, including the one in the
        // `tool_use` input and the one in the `tool_result`.
        let mut request = normalize(&sent);
        assert!(crate::engine::pii::redact_request_pii(&mut request) >= 2);
        let body = AnthropicProvider.build_body(&request, "claude-sonnet-5-5");
        let wire = serde_json::to_string(&body).unwrap();
        assert!(!wire.contains("4111"), "{wire}");
        assert!(wire.contains("REDACTED"), "{wire}");
    }

    /// The same gate on the `system` block: a redacted system prompt is rebuilt, not
    /// replayed from `AnthropicOriginal::system`.
    #[test]
    fn a031_a_redacted_system_prompt_is_rebuilt_rather_than_replayed_as_sent() {
        let sent = serde_json::json!({
            "model": "claude-sonnet-5-5",
            "max_tokens": 1024,
            "system": [{"type": "text", "text": "The operator is ops@example.com."}],
            "messages": [{"role": "user", "content": "hello"}]
        });
        let normalize = |body: &serde_json::Value| {
            serde_json::from_value::<crate::routes::anthropic_compat::AnthropicRequest>(
                body.clone(),
            )
            .unwrap()
            .normalize()
        };
        assert_eq!(
            AnthropicProvider.build_body(&normalize(&sent), "claude-sonnet-5-5")["system"],
            sent["system"]
        );

        let mut request = normalize(&sent);
        assert!(crate::engine::pii::redact_request_pii(&mut request) >= 1);
        let body = AnthropicProvider.build_body(&request, "claude-sonnet-5-5");
        let wire = serde_json::to_string(&body).unwrap();
        assert!(!wire.contains("ops@example.com"), "{wire}");
        assert!(wire.contains("REDACTED"), "{wire}");
    }

    /// A client configures `thinking` for the model it *named*. Routing may serve a
    /// different one, and `{"type": "adaptive"}` is the Claude 5 mode — sent to a model
    /// that predates it the request is a 400 that ends the fallback chain, when on the
    /// requested model it would have worked.
    #[test]
    fn lq035_a_substituted_model_is_not_sent_the_clients_thinking_configuration() {
        let request = NormalizedRequest {
            max_tokens: Some(2048),
            anthropic: Some(Box::new(AnthropicOriginal {
                params: [(
                    "thinking".to_string(),
                    serde_json::json!({"type": "adaptive"}),
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            })),
            ..NormalizedRequest::simple("anthropic/claude-opus-5-5", "hi")
        };
        // The model the client named keeps the request exactly as sent.
        let body = AnthropicProvider.build_body(&request, "claude-opus-5-5");
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["max_tokens"], 2048);

        // Anything routing substituted is served without it, and the default allowance
        // covers the reasoning budget instead.
        for substituted in ["claude-haiku-4-5", "claude-sonnet-4-6", "claude-haiku-5-5"] {
            let body = AnthropicProvider.build_body(&request, substituted);
            assert!(body.get("thinking").is_none(), "{substituted}: {body}");
        }
        // Claude 5 thinks anyway, so it gets the room; a pre-5 model does not think.
        assert_eq!(
            AnthropicProvider.build_body(&request, "claude-haiku-5-5")["max_tokens"],
            2048 + u64::from(super::super::REASONING_ALLOWANCE_TOKENS)
        );
        assert_eq!(
            AnthropicProvider.build_body(&request, "claude-sonnet-4-6")["max_tokens"],
            2048
        );
    }

    /// Nothing before Claude 3.7 takes a `thinking` block at all.
    #[test]
    fn lq035_a_model_predating_extended_thinking_is_never_sent_thinking() {
        let request = NormalizedRequest {
            max_tokens: Some(512),
            anthropic: Some(Box::new(AnthropicOriginal {
                params: [(
                    "thinking".to_string(),
                    serde_json::json!({"type": "enabled", "budget_tokens": 2048}),
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            })),
            ..NormalizedRequest::simple("anthropic/claude-3-5-sonnet-20241022", "hi")
        };
        assert!(AnthropicProvider
            .build_body(&request, "claude-3-5-sonnet-20241022")
            .get("thinking")
            .is_none());
    }

    #[test]
    fn top_k_is_stripped_with_temperature_and_top_p_on_claude_4_7_and_later() {
        let request = NormalizedRequest {
            anthropic: Some(Box::new(AnthropicOriginal {
                params: [("top_k".to_string(), serde_json::json!(40))]
                    .into_iter()
                    .collect(),
                ..Default::default()
            })),
            ..NormalizedRequest::simple("claude-haiku-5-5", "hi")
        };
        assert!(AnthropicProvider
            .build_body(&request, "claude-haiku-5-5")
            .get("top_k")
            .is_none());
        assert_eq!(
            AnthropicProvider.build_body(&request, "claude-sonnet-4-6")["top_k"],
            40
        );
    }

    #[test]
    fn claude_model_capabilities_are_read_from_the_id() {
        assert!(thinks_by_default("claude-haiku-5-5"));
        assert!(thinks_by_default("claude-sonnet-5-20260301"));
        assert!(!thinks_by_default("claude-opus-4-8"));
        assert!(!thinks_by_default("claude-3-5-sonnet-20241022"));
    }

    /// A forced choice is the client's instruction, kept whatever the model is: relaxing
    /// it to `auto` would answer prose to a caller that reads `tool_calls[0]`.
    #[test]
    fn a_forced_tool_choice_reaches_every_claude_model_as_sent() {
        let request = NormalizedRequest {
            tools: vec![serde_json::json!({
                "type": "function",
                "function": {"name": "get_weather", "parameters": {"type": "object"}}
            })],
            tool_choice: Some(serde_json::json!("required")),
            ..NormalizedRequest::simple("claude-opus-5-5", "weather in Paris?")
        };
        for model in ["claude-opus-5-5", "claude-sonnet-5-5", "claude-fable-5-1"] {
            let body = AnthropicProvider.build_body(&request, model);
            assert_eq!(body["tool_choice"]["type"], "any", "{model}: {body}");
        }
    }

    /// The operator's `max_tokens_per_request` clamp runs before the adapter, so a client
    /// budget that fitted when it was sent can arrive larger than `max_tokens` — a 400
    /// that ends the fallback chain. The budget is lowered to fit instead.
    #[test]
    fn a_client_thinking_budget_is_lowered_to_fit_a_clamped_max_tokens() {
        let sent = serde_json::json!({
            "model": "claude-sonnet-5-5",
            "max_tokens": 32000,
            "thinking": {"type": "enabled", "budget_tokens": 24000},
            "messages": [{"role": "user", "content": "hello"}]
        });
        let parsed: crate::routes::anthropic_compat::AnthropicRequest =
            serde_json::from_value(sent).unwrap();
        let mut request = parsed.normalize();
        // What the clamp leaves the adapter (config default 16384).
        request.max_tokens = Some(16384);
        let body = AnthropicProvider.build_body(&request, "claude-sonnet-5-5");
        assert_eq!(body["max_tokens"], 16384, "the operator's ceiling stands");
        assert_eq!(body["thinking"]["budget_tokens"], 16384 - 1024);
        assert_eq!(body["thinking"]["type"], "enabled");

        // Below Anthropic's 1024 floor nothing fits: thinking is omitted and the model's
        // default allowance applies on top of the answer budget instead.
        request.max_tokens = Some(1500);
        let body = AnthropicProvider.build_body(&request, "claude-sonnet-5-5");
        assert!(body.get("thinking").is_none(), "{body}");
        assert_eq!(
            body["max_tokens"],
            1500 + u64::from(super::super::REASONING_ALLOWANCE_TOKENS)
        );
    }

    // -----------------------------------------------------------------------------------
    // Responses and streams
    // -----------------------------------------------------------------------------------

    #[test]
    fn a_refusal_is_content_filter_in_openai_vocabulary() {
        let body = serde_json::json!({
            "id": "m", "model": "claude-fable-5-1", "type": "message",
            "content": [], "stop_reason": "refusal",
            "usage": {"input_tokens": 3, "output_tokens": 0}
        });
        assert_eq!(
            parse_response(&body).unwrap().finish_reason.as_deref(),
            Some("content_filter")
        );
        assert_eq!(finish_reason_for("model_context_window_exceeded"), "length");
        assert_eq!(finish_reason_for("pause_turn"), "stop");
    }

    #[test]
    fn streamed_thinking_blocks_and_signatures_are_kept_for_anthropic_clients() {
        let start = parse_stream_chunk(
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
        )
        .unwrap()
        .expect("a thinking block-start is kept");
        let thinking = start.thinking.expect("as a thinking event");
        assert_eq!(thinking.index, 0);
        assert_eq!(thinking.start.unwrap()["type"], "thinking");
        assert_eq!(start.delta, "", "thinking is never answer text");

        for delta in [
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"step"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}"#,
        ] {
            let chunk = parse_stream_chunk(delta).unwrap().unwrap();
            assert_eq!(chunk.delta, "");
            assert!(chunk.thinking.unwrap().delta.is_some());
        }
        let redacted = parse_stream_chunk(
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"enc"}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(redacted.thinking.unwrap().start.unwrap()["data"], "enc");
    }

    #[tokio::test]
    async fn streamed_tool_calls_are_numbered_from_zero_whatever_their_block_index() {
        use futures::StreamExt;
        let events = [
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"a","name":"f","input":{}}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#,
            r#"{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"b","name":"f","input":{}}}"#,
        ];
        let chunks: Vec<crate::error::Result<StreamChunk>> = events
            .iter()
            .filter_map(|e| parse_stream_chunk(e).transpose())
            .collect();
        let sequenced: Vec<StreamChunk> =
            sequence_tool_calls(Box::pin(futures::stream::iter(chunks)))
                .map(|c| c.unwrap())
                .collect()
                .await;
        let indices: Vec<u32> = sequenced
            .iter()
            .filter_map(|c| c.tool_call.as_ref().map(|t| t.index))
            .collect();
        assert_eq!(indices, [0, 0, 1]);
    }
}
