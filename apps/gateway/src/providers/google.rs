//! Google Gemini adapter.
//!
//! Gemini departs from the OpenAI shape more than any other provider we support:
//!
//! * Messages are `contents`, each with `parts`, and the assistant role is `model`.
//! * The system prompt is `systemInstruction`, a parts object rather than a string.
//! * Sampling parameters live under `generationConfig`, with different names
//!   (`maxOutputTokens`, `stopSequences`).
//! * The model name is part of the **URL path**, not the body, and streaming is a
//!   different endpoint entirely.
//! * Token counts come back as `usageMetadata.promptTokenCount` /
//!   `candidatesTokenCount`.

use super::sse::is_done;
use super::{ChunkStream, Credential, Provider, StreamTimeouts};
use crate::error::{AegisError, Result};
use crate::types::{
    tool_call_arguments, tool_call_id, tool_call_name, Content, Message, NormalizedRequest,
    NormalizedResponse, Role, StreamChunk, TokenUsage, ToolCallDelta, WireShape,
};
use async_trait::async_trait;

/// Models served by Google.
const GOOGLE_MODELS: &[&str] = &[
    "gemini-2.5-flash",
    "gemini-2.5-pro",
    "gemini-2.0-flash",
    "gemini-1.5-flash",
    "gemini-1.5-pro",
    "gemini-2.5-flash-lite",
    "gemini-3.6-flash",
    "gemini-3.1-pro-preview",
];

/// The thought signature Google documents for a function call whose signature is not
/// available — a conversation that began on another model. Without one, Gemini 3 rejects
/// the call in the current turn, and the 400 ends the fallback chain.
pub const DUMMY_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";

/// Build a Gemini `generateContent` body from the canonical form.
///
/// Every message used to go out as `{"parts": [{"text": …}]}`: assistant tool calls and
/// tool results never became `functionCall` / `functionResponse`, so a tool loop routed to
/// Gemini came back empty (live QA, a Cline-shaped loop on gemini-3.8-flash).
pub fn build_body(request: &NormalizedRequest, model: &str) -> serde_json::Value {
    let bare = model.rsplit('/').next().unwrap_or(model);
    let gemini_3 = uses_thought_signatures(bare);

    // A tool result names its call by id; Gemini wants the function's name.
    let mut call_names: std::collections::HashMap<&str, &str> = std::collections::HashMap::new();
    for message in &request.messages {
        for call in message.tool_call_list() {
            if let (Some(id), Some(name)) = (tool_call_id(call), tool_call_name(call)) {
                call_names.insert(id, name);
            }
        }
    }

    let mut contents: Vec<serde_json::Value> = Vec::new();
    for message in request
        .messages
        .iter()
        .filter(|m| !matches!(m.role, Role::System | Role::Developer))
    {
        let (role, parts) = match message.role {
            Role::Assistant => ("model", model_parts(message, gemini_3)),
            Role::Tool => ("user", tool_response_parts(message, &call_names, gemini_3)),
            _ => (
                "user",
                message
                    .content
                    .as_ref()
                    .map(content_parts)
                    .unwrap_or_default(),
            ),
        };
        if parts.is_empty() {
            continue;
        }
        // Consecutive turns of one role are one content: every result for one model
        // turn arrives together, as Gemini expects.
        match contents.last_mut() {
            Some(last) if last["role"] == role => {
                if let Some(existing) = last["parts"].as_array_mut() {
                    existing.extend(parts);
                }
            }
            _ => contents.push(serde_json::json!({"role": role, "parts": parts})),
        }
    }

    let mut body = serde_json::json!({ "contents": contents });
    let map = body.as_object_mut().expect("constructed as an object");

    let system_text = request.system_text();
    if !system_text.is_empty() {
        map.insert(
            "systemInstruction".into(),
            serde_json::json!({"parts": [{"text": system_text}]}),
        );
    }

    let mut generation_config = serde_json::Map::new();
    if let Some(temperature) = request.temperature {
        generation_config.insert("temperature".into(), serde_json::json!(temperature));
    }
    if let Some(top_p) = request.top_p {
        generation_config.insert("topP".into(), serde_json::json!(top_p));
    }
    if let Some(max_tokens) = request.max_tokens {
        // On thinking models `maxOutputTokens` covers the thinking too, so a budget sized
        // for the visible answer was spent thinking and the answer came back cut off:
        // live QA got 10-16 visible tokens and `finish_reason: length` at max_tokens 400
        // (LQ-026; Google's thinking guide documents the truncated-or-empty outcome).
        // `max_tokens` keeps its meaning — the answer — and thinking gets room on top,
        // billed only when used.
        let limit = if thinks_by_default(bare) {
            // Never above the API's accepted range (1..=65536 for 2.5+ and 3.x).
            max_tokens
                .saturating_add(super::REASONING_ALLOWANCE_TOKENS)
                .min(GEMINI_MAX_OUTPUT_TOKENS.max(max_tokens))
        } else {
            max_tokens
        };
        generation_config.insert("maxOutputTokens".into(), serde_json::json!(limit));
    }
    if let Some(stop) = &request.stop {
        let sequences = match stop {
            serde_json::Value::String(s) => serde_json::json!([s]),
            other => other.clone(),
        };
        generation_config.insert("stopSequences".into(), sequences);
    }
    if !generation_config.is_empty() {
        map.insert(
            "generationConfig".into(),
            serde_json::Value::Object(generation_config),
        );
    }

    if !request.tools.is_empty() {
        let declarations: Vec<serde_json::Value> =
            request.tools.iter().map(function_declaration).collect();
        map.insert(
            "tools".into(),
            serde_json::json!([{
                "functionDeclarations": declarations
            }]),
        );
        if let Some(config) = tool_config(request.tool_choice.as_ref()) {
            map.insert("toolConfig".into(), config);
        }
    }

    body
}

/// A tool definition (OpenAI function, or Anthropic-shaped) as a Gemini function
/// declaration. Only the fields Gemini knows: it rejects an unknown one such as `strict`.
fn function_declaration(tool: &serde_json::Value) -> serde_json::Value {
    let function = tool.get("function").unwrap_or(tool);
    let mut declaration = serde_json::Map::new();
    if let Some(name) = function.get("name") {
        declaration.insert("name".into(), name.clone());
    }
    if let Some(description) = function.get("description").filter(|d| d.is_string()) {
        declaration.insert("description".into(), description.clone());
    }
    if let Some(parameters) = function
        .get("parameters")
        .or_else(|| function.get("input_schema"))
    {
        let mut parameters = parameters.clone();
        sanitize_gemini_schema(&mut parameters);
        declaration.insert("parameters".into(), parameters);
    }
    serde_json::Value::Object(declaration)
}

/// OpenAI's `tool_choice` as Gemini's `toolConfig.functionCallingConfig`.
fn tool_config(choice: Option<&serde_json::Value>) -> Option<serde_json::Value> {
    let config = match choice? {
        serde_json::Value::String(mode) => match mode.as_str() {
            "required" => serde_json::json!({"mode": "ANY"}),
            "none" => serde_json::json!({"mode": "NONE"}),
            _ => serde_json::json!({"mode": "AUTO"}),
        },
        named => match named.pointer("/function/name").and_then(|n| n.as_str()) {
            Some(name) => serde_json::json!({"mode": "ANY", "allowedFunctionNames": [name]}),
            None => return None,
        },
    };
    Some(serde_json::json!({ "functionCallingConfig": config }))
}

/// A model turn: its text, then a `functionCall` part per call, each carrying its thought
/// signature back (`extra_content.google.thought_signature`).
fn model_parts(message: &Message, gemini_3: bool) -> Vec<serde_json::Value> {
    let mut parts = message
        .content
        .as_ref()
        .map(content_parts)
        .unwrap_or_default();
    for (index, call) in message.tool_call_list().iter().enumerate() {
        let mut function_call = serde_json::json!({
            "name": tool_call_name(call).unwrap_or_default(),
            "args": tool_call_arguments(call),
        });
        if gemini_3 {
            if let Some(id) = tool_call_id(call).filter(|id| !id.is_empty()) {
                function_call["id"] = serde_json::json!(id);
            }
        }
        let mut part = serde_json::json!({ "functionCall": function_call });
        match thought_signature(call) {
            Some(signature) => part["thoughtSignature"] = serde_json::json!(signature),
            // Gemini 3 validates the first call of each step; a call made by another
            // model has no signature to give it.
            None if gemini_3 && index == 0 => {
                part["thoughtSignature"] = serde_json::json!(DUMMY_THOUGHT_SIGNATURE)
            }
            None => {}
        }
        parts.push(part);
    }
    parts
}

/// A canonical tool message as a `functionResponse` part, named after the call it
/// answers. A failed tool ([`crate::types::TOOL_ERROR_MARKER`]) reports under `error`, as
/// Google's reference asks. Images go in the response's own `parts` (inline) or after it
/// (by URL). A result whose call is unknown goes as text: Gemini has no way to accept it.
fn tool_response_parts(
    message: &Message,
    call_names: &std::collections::HashMap<&str, &str>,
    gemini_3: bool,
) -> Vec<serde_json::Value> {
    let id = message.tool_call_id.as_deref().unwrap_or_default();
    let mut text = Vec::new();
    let mut inline = Vec::new();
    let mut by_url = Vec::new();
    match &message.content {
        Some(Content::Text(t)) => text.push(t.clone()),
        Some(Content::Parts(parts)) => {
            for part in content_parts(&Content::Parts(parts.clone())) {
                if let Some(t) = part.get("text").and_then(|t| t.as_str()) {
                    text.push(t.to_string());
                } else if let Some(data) = part.get("inlineData") {
                    inline.push(serde_json::json!({ "inlineData": data }));
                } else {
                    by_url.push(part);
                }
            }
        }
        None => {}
    }
    let joined = text.join("\n");
    let (output, failed) = crate::types::strip_tool_error_marker(&joined);

    let Some(name) = call_names
        .get(id)
        .copied()
        .or(message.name.as_deref())
        .filter(|_| !id.is_empty() || message.name.is_some())
    else {
        let mut parts =
            vec![serde_json::json!({"text": format!("[Output of tool call {id}]\n{output}")})];
        parts.extend(by_url);
        return parts;
    };

    let mut function_response = serde_json::json!({
        "name": name,
        "response": if failed { serde_json::json!({"error": output}) } else { serde_json::json!({"output": output}) },
    });
    if gemini_3 && !id.is_empty() {
        function_response["id"] = serde_json::json!(id);
    }
    if !inline.is_empty() {
        function_response["parts"] = serde_json::Value::Array(inline);
    }
    let mut parts = vec![serde_json::json!({ "functionResponse": function_response })];
    parts.extend(by_url);
    parts
}

/// Canonical content as Gemini parts: text; `image_url` as `inlineData` (a `data:` URL) or
/// `fileData` (an https URL, which Gemini fetches); a `file` with inline data; audio.
/// Anything else (an Anthropic-native block) is dropped with a log line.
fn content_parts(content: &Content) -> Vec<serde_json::Value> {
    match content {
        Content::Text(text) if text.is_empty() => Vec::new(),
        Content::Text(text) => vec![serde_json::json!({"text": text})],
        Content::Parts(parts) => parts.iter().filter_map(gemini_part).collect(),
    }
}

fn gemini_part(part: &serde_json::Value) -> Option<serde_json::Value> {
    match part.get("type").and_then(|t| t.as_str()) {
        Some("text") | Some("refusal") => part
            .get("text")
            .or_else(|| part.get("refusal"))
            .and_then(|t| t.as_str())
            .filter(|t| !t.is_empty())
            .map(|t| serde_json::json!({"text": t})),
        Some("image_url") => {
            let url = part
                .pointer("/image_url/url")
                .or_else(|| part.get("image_url"))
                .and_then(|u| u.as_str())?;
            Some(match crate::types::parse_data_url(url) {
                Some((mime_type, data)) => {
                    serde_json::json!({"inlineData": {"mimeType": mime_type, "data": data}})
                }
                None => {
                    let mut file_data = serde_json::json!({ "fileUri": url });
                    if let Some(mime_type) = mime_type_from_url(url) {
                        file_data["mimeType"] = serde_json::json!(mime_type);
                    }
                    serde_json::json!({ "fileData": file_data })
                }
            })
        }
        Some("file") => {
            let data_url = part.pointer("/file/file_data").and_then(|d| d.as_str());
            match data_url.and_then(crate::types::parse_data_url) {
                Some((mime_type, data)) => {
                    Some(serde_json::json!({"inlineData": {"mimeType": mime_type, "data": data}}))
                }
                None => {
                    tracing::info!("dropping a file part Gemini cannot read (no inline data)");
                    None
                }
            }
        }
        Some("input_audio") => {
            let data = part.pointer("/input_audio/data").and_then(|d| d.as_str())?;
            let format = part
                .pointer("/input_audio/format")
                .and_then(|f| f.as_str())
                .unwrap_or("wav");
            Some(
                serde_json::json!({"inlineData": {"mimeType": format!("audio/{format}"), "data": data}}),
            )
        }
        other => {
            tracing::info!(part_type = ?other, "dropping a content part Gemini has no equivalent for");
            None
        }
    }
}

/// The media type of a file by its URL's extension, when it is a common one.
fn mime_type_from_url(url: &str) -> Option<&'static str> {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase();
    let extension = path.rsplit('.').next()?;
    Some(match extension {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "pdf" => "application/pdf",
        _ => return None,
    })
}

/// A canonical tool call's Gemini thought signature, if it has one.
fn thought_signature(call: &serde_json::Value) -> Option<&str> {
    call.pointer("/extra_content/google/thought_signature")
        .and_then(|s| s.as_str())
}

/// Whether a Gemini model returns (and checks) thought signatures on function calls:
/// Gemini 3 and the `-latest` aliases, which point at it.
pub fn uses_thought_signatures(bare: &str) -> bool {
    let Some(rest) = bare.strip_prefix("gemini-") else {
        return false;
    };
    rest.ends_with("-latest")
        || rest
            .split(['-', '.'])
            .next()
            .and_then(|major| major.parse::<u32>().ok())
            .is_some_and(|major| major >= 3)
}

/// Remove JSON Schema keywords that Google's GenerativeLanguage API strictly rejects.
fn sanitize_gemini_schema(val: &mut serde_json::Value) {
    match val {
        serde_json::Value::Object(map) => {
            map.remove("additionalProperties");
            map.remove("$schema");
            map.remove("exclusiveMinimum");
            map.remove("exclusiveMaximum");
            map.remove("patternProperties");

            for child in map.values_mut() {
                sanitize_gemini_schema(child);
            }
        }
        serde_json::Value::Array(arr) => {
            for item in arr.iter_mut() {
                sanitize_gemini_schema(item);
            }
        }
        _ => {}
    }
}
/// The largest `maxOutputTokens` Gemini 2.5+ and 3.x accept.
const GEMINI_MAX_OUTPUT_TOKENS: u32 = 65_536;

/// Whether a Gemini model thinks unless told not to, and so needs the reasoning allowance.
///
/// Narrower than [`is_thinking_model`] (which picks the longer timeout for anything that
/// *can* think): Google's thinking guide lists 2.5 Flash-Lite as "Default Thinking: Off",
/// so for it the caller's `max_tokens` already bounds the answer alone (hotfix final
/// review).
pub fn thinks_by_default(bare: &str) -> bool {
    is_thinking_model(bare) && !bare.starts_with("gemini-2.5-flash-lite")
}

/// Gemini models that think by default: 2.5 and later, and the `-latest` aliases that
/// point at them.
pub fn is_thinking_model(bare: &str) -> bool {
    let Some(rest) = bare.strip_prefix("gemini-") else {
        return false;
    };
    if rest.ends_with("-latest") {
        return true;
    }
    let version: Vec<u32> = rest
        .split('-')
        .next()
        .unwrap_or("")
        .split('.')
        .map_while(|part| part.parse().ok())
        .collect();
    match version.as_slice() {
        [major, ..] if *major >= 3 => true,
        [2, minor, ..] => *minor >= 5,
        _ => false,
    }
}

/// Read Google's `usageMetadata` into normalised token counts.
///
/// Google follows OpenAI's convention: `promptTokenCount` **includes** the cached portion,
/// which is reported separately as `cachedContentTokenCount`. Same subtraction, same
/// reasoning, same `min` guard as the OpenAI adapter.
fn parse_usage(u: &serde_json::Value) -> TokenUsage {
    let field = |name: &str| u.get(name).and_then(|v| v.as_u64()).unwrap_or(0);
    let prompt_tokens = field("promptTokenCount");
    let cached = field("cachedContentTokenCount").min(prompt_tokens);

    TokenUsage {
        input_tokens: prompt_tokens.saturating_sub(cached),
        // Gemini 2.5+ thinking models report the reasoning they did separately, as
        // `thoughtsTokenCount`, and Google bills it at the output rate. Counting only
        // `candidatesTokenCount` under-billed every thinking answer; live QA saw
        // `completion_tokens: 0` on a request Google charged for (LQ-005). OpenAI and
        // Anthropic already fold reasoning into their output figure.
        output_tokens: field("candidatesTokenCount").saturating_add(field("thoughtsTokenCount")),
        cached_input_tokens: cached,
        // Context caching on Gemini is billed by storage duration, not per write.
        cache_write_tokens: 0,
        estimated: false,
    }
}

/// One `functionCall` part of a Gemini candidate.
struct GeminiCall {
    id: Option<String>,
    name: String,
    arguments: String,
    signature: Option<String>,
}

/// The visible text and the function calls in a candidate's parts. Thought summaries
/// (`"thought": true`) are not answer text.
fn candidate_parts(candidate: &serde_json::Value) -> (String, Vec<GeminiCall>) {
    let parts = candidate
        .pointer("/content/parts")
        .and_then(|p| p.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let text = parts
        .iter()
        .filter(|p| p.get("thought").and_then(|t| t.as_bool()) != Some(true))
        .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
        .collect::<Vec<_>>()
        .join("");
    let calls = parts
        .iter()
        .filter_map(|part| {
            let call = part.get("functionCall")?;
            Some(GeminiCall {
                id: call
                    .get("id")
                    .and_then(|v| v.as_str())
                    .filter(|id| !id.is_empty())
                    .map(str::to_string),
                name: call
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                arguments: call
                    .get("args")
                    .map(|args| args.to_string())
                    .unwrap_or_else(|| "{}".to_string()),
                signature: part
                    .get("thoughtSignature")
                    .and_then(|s| s.as_str())
                    .map(str::to_string),
            })
        })
        .collect();
    (text, calls)
}

/// An id for a call Gemini sent without one: stable for the same response and position,
/// so every renderer (and a cache replay) names the call the same way.
fn synthesized_call_id(response_id: &str, index: u32, name: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("{response_id}\x1f{index}\x1f{name}").as_bytes());
    let hex: String = digest.iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("call_{hex}")
}

/// The thought signature as canonical `extra_content`, the field Google's own
/// OpenAI-compatible API uses for it.
fn signature_extra(signature: &Option<String>) -> Option<serde_json::Value> {
    signature
        .as_ref()
        .map(|signature| serde_json::json!({"google": {"thought_signature": signature}}))
}

/// Parse a Gemini response into the canonical form.
///
/// Function calls become OpenAI-shaped `tool_calls` with the thought signature riding as
/// `extra_content.google.thought_signature`, and `finish_reason` is `tool_calls` when there
/// are any: live QA found the raw parts (`{"functionCall": …, "thoughtSignature": …}`) in
/// OpenAI clients' `message.tool_calls`, with `finish_reason: "stop"`.
pub fn parse_response(body: &serde_json::Value) -> Result<NormalizedResponse> {
    let candidate = body
        .pointer("/candidates/0")
        .ok_or_else(|| malformed("response contained no candidates"))?;
    let response_id = body
        .get("responseId")
        .and_then(|v| v.as_str())
        .unwrap_or("");

    let (content, calls) = candidate_parts(candidate);
    let tool_calls: Vec<serde_json::Value> = calls
        .iter()
        .enumerate()
        .map(|(index, call)| {
            let id = call
                .id
                .clone()
                .unwrap_or_else(|| synthesized_call_id(response_id, index as u32, &call.name));
            let mut canonical = crate::types::canonical_tool_call(&id, &call.name, &call.arguments);
            if let Some(extra) = signature_extra(&call.signature) {
                canonical["extra_content"] = extra;
            }
            canonical
        })
        .collect();

    let usage = body
        .get("usageMetadata")
        .map(parse_usage)
        .unwrap_or(TokenUsage {
            estimated: true,
            ..Default::default()
        });

    let finish_reason = if tool_calls.is_empty() {
        candidate
            .get("finishReason")
            .and_then(|v| v.as_str())
            .map(normalize_finish_reason)
    } else {
        Some("tool_calls".to_string())
    };

    Ok(NormalizedResponse {
        id: response_id.to_string(),
        model: body
            .get("modelVersion")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        content,
        finish_reason,
        tool_calls: (!tool_calls.is_empty()).then_some(serde_json::Value::Array(tool_calls)),
        usage,
        raw: Some(body.clone()),
    })
}

/// Map Gemini's SCREAMING_CASE finish reasons onto the OpenAI vocabulary our clients
/// already branch on.
fn normalize_finish_reason(raw: &str) -> String {
    match raw {
        "STOP" => "stop".to_string(),
        "MAX_TOKENS" => "length".to_string(),
        "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" => {
            "content_filter".to_string()
        }
        other => other.to_ascii_lowercase(),
    }
}

/// Parse one Gemini SSE payload on its own.
///
/// A function call arrives as its own part, `{"functionCall": {"name": ..., "args":
/// {...}}}`, alongside (or instead of) any text parts, and whole: Gemini does not fragment
/// a call's arguments. Without the state [`GeminiStream`] keeps, a call is numbered by its
/// position in this payload; a stream goes through [`sequence_stream`], which numbers calls
/// across the whole response and splits a payload carrying several.
pub fn parse_stream_chunk(data: &str) -> Result<Option<StreamChunk>> {
    let mut chunks = GeminiStream::default().chunks_for(data);
    Ok((!chunks.is_empty()).then(|| chunks.remove(0)))
}

/// What a Gemini stream has said so far that later events depend on.
#[derive(Debug, Default)]
pub struct GeminiStream {
    /// Calls announced so far: the next call's index.
    calls: u32,
    response_id: Option<String>,
}

impl GeminiStream {
    /// The chunks one SSE payload becomes: the first carries the text, then one per
    /// function call; the finish reason and usage ride on the last.
    pub fn chunks_for(&mut self, data: &str) -> Vec<StreamChunk> {
        if data.is_empty() || is_done(data) {
            return Vec::new();
        }
        let Ok(json) = serde_json::from_str::<serde_json::Value>(data) else {
            return Vec::new();
        };
        if self.response_id.is_none() {
            self.response_id = json
                .get("responseId")
                .and_then(|v| v.as_str())
                .map(str::to_string);
        }
        let (delta, calls) = json
            .pointer("/candidates/0")
            .map(candidate_parts)
            .unwrap_or_default();
        let mut finish_reason = json
            .pointer("/candidates/0/finishReason")
            .and_then(|v| v.as_str())
            .map(normalize_finish_reason);
        let usage = json.get("usageMetadata").map(parse_usage);

        let response_id = self.response_id.clone().unwrap_or_default();
        let tool_calls: Vec<ToolCallDelta> =
            calls
                .into_iter()
                .map(|call| {
                    let index = self.calls;
                    self.calls += 1;
                    ToolCallDelta {
                        index,
                        id: Some(call.id.clone().unwrap_or_else(|| {
                            synthesized_call_id(&response_id, index, &call.name)
                        })),
                        name: Some(call.name.clone()),
                        arguments_fragment: call.arguments.clone(),
                        extra_content: signature_extra(&call.signature),
                    }
                })
                .collect();
        // Gemini reports STOP after calling a function; OpenAI clients look for
        // `tool_calls` before running the tool.
        if self.calls > 0 && finish_reason.as_deref() == Some("stop") {
            finish_reason = Some("tool_calls".to_string());
        }

        if delta.is_empty() && tool_calls.is_empty() && finish_reason.is_none() && usage.is_none() {
            return Vec::new();
        }

        // Text and a function call never share a chunk. Gemini routinely answers with both
        // in one payload (`[{"text": "I'll read the file first."}, {"functionCall": …}]`),
        // and a renderer opens one content block per chunk — `BlockTracker::events_for` on
        // `/v1/messages` emits a chunk's tool call *or* its text — so the prose was dropped
        // from the stream entirely. One chunk per piece, in the order Gemini sent them.
        let mut chunks: Vec<StreamChunk> = Vec::with_capacity(1 + tool_calls.len());
        if !delta.is_empty() || tool_calls.is_empty() {
            chunks.push(StreamChunk {
                delta,
                source_shape: Some(WireShape::Google),
                ..Default::default()
            });
        }
        for call in tool_calls {
            chunks.push(StreamChunk {
                source_shape: Some(WireShape::Google),
                tool_call: Some(call),
                ..Default::default()
            });
        }
        // The payload itself rides on the first chunk only, so a surface that forwards raw
        // data (never this one: no client speaks Gemini's wire shape) cannot send it twice.
        if let Some(first) = chunks.first_mut() {
            first.raw = Some(data.to_string());
        }
        if let Some(last) = chunks.last_mut() {
            last.finish_reason = finish_reason;
            last.usage = usage;
        }
        chunks
    }
}

/// Re-sequence a Gemini stream parsed payload by payload (Google and Vertex both open
/// theirs with [`parse_stream_chunk`] through `openai::open_stream`) so calls are numbered
/// across the response: parsed one payload at a time, two calls in two payloads both had
/// index 0 and were merged into one call by every renderer.
pub fn sequence_stream(upstream: ChunkStream) -> ChunkStream {
    use futures::StreamExt;
    let mut state = GeminiStream::default();
    Box::pin(upstream.flat_map(move |item| {
        let chunks: Vec<Result<StreamChunk>> = match item {
            Ok(chunk) => match chunk.raw.as_deref() {
                Some(raw) => state.chunks_for(raw).into_iter().map(Ok).collect(),
                None => vec![Ok(chunk)],
            },
            Err(e) => vec![Err(e)],
        };
        futures::stream::iter(chunks)
    }))
}

fn malformed(message: &str) -> AegisError {
    AegisError::Provider {
        provider: "google".to_string(),
        status: 502,
        message: message.to_string(),
    }
}

/// The Google adapter.
pub struct GoogleProvider;

#[async_trait]
impl Provider for GoogleProvider {
    fn id(&self) -> &'static str {
        "google"
    }

    fn supported_models(&self) -> &[&'static str] {
        GOOGLE_MODELS
    }

    fn default_base_url(&self) -> &'static str {
        "https://generativelanguage.googleapis.com/v1beta"
    }

    fn build_body(&self, request: &NormalizedRequest, model: &str) -> serde_json::Value {
        build_body(request, model)
    }

    fn parse_response(&self, body: &serde_json::Value) -> Result<NormalizedResponse> {
        parse_response(body)
    }

    fn parse_stream_chunk(&self, data: &str) -> Result<Option<StreamChunk>> {
        parse_stream_chunk(data)
    }

    /// Gemini puts the model in the path, so the bare name must be extracted from a
    /// canonical `google/gemini-...` id.
    fn chat_path(&self, model: &str) -> String {
        let bare = model.split_once('/').map(|(_, m)| m).unwrap_or(model);
        format!("/models/{bare}:generateContent")
    }

    fn auth_headers(&self, credential: &Credential) -> Vec<(String, String)> {
        // Header auth rather than ?key=: a query parameter would land in access logs and
        // proxy caches. Part 9 forbids secrets in logs, including someone else's.
        vec![("x-goog-api-key".to_string(), credential.api_key.clone())]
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
        let bare = model.split_once('/').map(|(_, m)| m).unwrap_or(model);
        let url = format!(
            "{}/models/{bare}:streamGenerateContent?alt=sse",
            base.trim_end_matches('/')
        );
        super::openai::open_stream(
            http,
            &url,
            self.build_body(request, model),
            super::with_idempotency_key(self.auth_headers(credential), idempotency_key),
            "google",
            timeouts,
            parse_stream_chunk,
        )
        .await
        .map(sequence_stream)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_content_tokens_are_subtracted_from_the_prompt_total() {
        // Google follows OpenAI's convention: promptTokenCount includes the cached part.
        let body = serde_json::json!({
            "candidates": [{
                "content": {"parts": [{"text": "hi"}]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 5_000,
                "candidatesTokenCount": 20,
                "cachedContentTokenCount": 4_500
            }
        });

        let usage = parse_response(&body).unwrap().usage;
        assert_eq!(usage.input_tokens, 500);
        assert_eq!(usage.cached_input_tokens, 4_500);
        assert_eq!(usage.total_input(), 5_000);
    }

    #[test]
    fn thinking_models_get_room_to_think_on_top_of_the_answer_budget() {
        // LQ-026: at max_tokens 400 the thinking used ~385 tokens and the answer stopped
        // after a dozen words.
        let request = NormalizedRequest {
            max_tokens: Some(400),
            ..NormalizedRequest::simple("google/gemini-flash-latest", "Write three sentences.")
        };
        for model in [
            "google/gemini-flash-latest",
            "gemini-3.8-flash",
            "google/gemini-2.5-pro",
            "gemini-pro-latest",
        ] {
            let body = build_body(&request, model);
            assert_eq!(
                body["generationConfig"]["maxOutputTokens"],
                400 + super::super::REASONING_ALLOWANCE_TOKENS,
                "{model}"
            );
        }
        for model in [
            "gemini-2.0-flash",
            "gemini-1.5-pro",
            "gemini-2.5-flash-lite",
        ] {
            assert_eq!(
                build_body(&request, model)["generationConfig"]["maxOutputTokens"],
                400,
                "{model}"
            );
        }
    }

    #[test]
    fn thinking_tokens_are_billed_as_output() {
        // LQ-005: a thinking model that spends its whole budget reasoning returns no text,
        // `candidatesTokenCount` 0 and a non-zero `thoughtsTokenCount`, and Google bills
        // those thoughts at the output rate.
        let body = serde_json::json!({
            "candidates": [{"content": {"parts": []}, "finishReason": "MAX_TOKENS"}],
            "usageMetadata": {
                "promptTokenCount": 8,
                "candidatesTokenCount": 0,
                "thoughtsTokenCount": 37,
                "totalTokenCount": 45
            }
        });
        assert_eq!(parse_response(&body).unwrap().usage.output_tokens, 37);

        let with_text = serde_json::json!({
            "candidates": [{"content": {"parts": [{"text": "pong"}]}, "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 8, "candidatesTokenCount": 2, "thoughtsTokenCount": 120}
        });
        assert_eq!(parse_response(&with_text).unwrap().usage.output_tokens, 122);
    }
    use crate::types::{Message, Role};

    fn request() -> NormalizedRequest {
        NormalizedRequest {
            messages: vec![
                Message::text(Role::System, "Be brief."),
                Message::text(Role::User, "Hello"),
                Message::text(Role::Assistant, "Hi"),
                Message::text(Role::User, "2+2?"),
            ],
            temperature: Some(0.4),
            max_tokens: Some(512),
            ..NormalizedRequest::simple("gemini-2.5-flash", "")
        }
    }

    #[test]
    fn messages_become_contents_with_parts() {
        let body = build_body(&request(), "gemini-2.5-flash");
        let contents = body["contents"].as_array().unwrap();
        assert_eq!(
            contents.len(),
            3,
            "the system message must not appear in contents"
        );
        assert_eq!(contents[0]["role"], "user");
        assert_eq!(contents[0]["parts"][0]["text"], "Hello");
    }

    #[test]
    fn assistant_role_is_renamed_to_model() {
        // Gemini rejects "assistant"; this rename is not cosmetic.
        let body = build_body(&request(), "gemini-2.5-flash");
        assert_eq!(body["contents"][1]["role"], "model");
    }

    #[test]
    fn system_prompt_becomes_system_instruction() {
        let body = build_body(&request(), "gemini-2.5-flash");
        assert_eq!(body["systemInstruction"]["parts"][0]["text"], "Be brief.");
    }

    #[test]
    fn sampling_parameters_move_into_generation_config_with_google_names() {
        // A non-thinking model, so maxOutputTokens is the caller's figure unchanged; the
        // thinking allowance has its own test.
        let body = build_body(&request(), "gemini-2.0-flash");
        assert_eq!(body["generationConfig"]["temperature"], 0.4);
        assert_eq!(body["generationConfig"]["maxOutputTokens"], 512);
        // The OpenAI spellings must not appear at the top level.
        assert!(body.get("temperature").is_none());
        assert!(body.get("max_tokens").is_none());
    }

    #[test]
    fn generation_config_is_omitted_when_nothing_is_set() {
        let plain = NormalizedRequest::simple("gemini-2.5-flash", "hi");
        let body = build_body(&plain, "gemini-2.5-flash");
        assert!(body.get("generationConfig").is_none());
        assert!(body.get("systemInstruction").is_none());
    }

    #[test]
    fn model_travels_in_the_url_not_the_body() {
        let provider = GoogleProvider;
        assert_eq!(
            provider.chat_path("google/gemini-2.5-flash"),
            "/models/gemini-2.5-flash:generateContent"
        );
        assert_eq!(
            provider.chat_path("gemini-2.5-pro"),
            "/models/gemini-2.5-pro:generateContent"
        );
        let body = build_body(&request(), "gemini-2.5-flash");
        assert!(
            body.get("model").is_none(),
            "Gemini rejects a model field in the body"
        );
    }

    #[test]
    fn response_parsing_extracts_text_and_usage() {
        let body = serde_json::json!({
            "candidates": [{
                "content": {"parts": [{"text": "4"}], "role": "model"},
                "finishReason": "STOP"
            }],
            "usageMetadata": {
                "promptTokenCount": 11, "candidatesTokenCount": 1, "totalTokenCount": 12
            },
            "modelVersion": "gemini-2.5-flash"
        });
        let parsed = parse_response(&body).unwrap();
        assert_eq!(parsed.content, "4");
        assert_eq!(parsed.usage.input_tokens, 11);
        assert_eq!(parsed.usage.output_tokens, 1);
        assert_eq!(parsed.model, "gemini-2.5-flash");
    }

    #[test]
    fn finish_reasons_are_normalized_to_the_openai_vocabulary() {
        // Clients branch on these strings; leaking Gemini's spelling breaks them.
        assert_eq!(normalize_finish_reason("STOP"), "stop");
        assert_eq!(normalize_finish_reason("MAX_TOKENS"), "length");
        assert_eq!(normalize_finish_reason("SAFETY"), "content_filter");
        assert_eq!(
            normalize_finish_reason("PROHIBITED_CONTENT"),
            "content_filter"
        );
        assert_eq!(normalize_finish_reason("OTHER"), "other");
    }

    #[test]
    fn multi_part_responses_are_concatenated() {
        let body = serde_json::json!({
            "candidates": [{
                "content": {"parts": [{"text": "part one "}, {"text": "part two"}]},
                "finishReason": "STOP"
            }]
        });
        assert_eq!(parse_response(&body).unwrap().content, "part one part two");
    }

    #[test]
    fn missing_usage_metadata_is_flagged_estimated() {
        let body = serde_json::json!({
            "candidates": [{"content": {"parts": [{"text": "hi"}]}, "finishReason": "STOP"}]
        });
        assert!(parse_response(&body).unwrap().usage.estimated);
    }

    #[test]
    fn responses_without_candidates_are_rejected() {
        assert!(parse_response(&serde_json::json!({"usageMetadata": {}})).is_err());
    }

    #[test]
    fn stream_chunks_decode_text_and_final_usage() {
        let chunk =
            parse_stream_chunk(r#"{"candidates":[{"content":{"parts":[{"text":"Hel"}]}}]}"#)
                .unwrap()
                .unwrap();
        assert_eq!(chunk.delta, "Hel");

        let final_chunk = parse_stream_chunk(
            r#"{"candidates":[{"content":{"parts":[{"text":"lo"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":2}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(final_chunk.delta, "lo");
        assert_eq!(final_chunk.finish_reason.as_deref(), Some("stop"));
        assert_eq!(final_chunk.usage.unwrap().output_tokens, 2);
    }

    #[test]
    fn a_function_call_chunk_with_no_text_is_kept_not_dropped() {
        // A functionCall part carries no `text` field at all — the `delta` extraction
        // above only ever joins `.text` fields, so a chunk carrying nothing but a
        // function call looked exactly as empty as one carrying nothing at all and was
        // dropped by the emptiness check before this session's fix.
        let chunk = parse_stream_chunk(
            r#"{"candidates":[{"content":{"parts":[
                {"functionCall":{"name":"get_weather","args":{"location":"Paris"}}}
            ]}}]}"#,
        )
        .unwrap()
        .expect("a function-call-only chunk must be kept");

        assert_eq!(chunk.delta, "");
        let tc = chunk.tool_call.expect("must carry a ToolCallDelta");
        assert_eq!(tc.name.as_deref(), Some("get_weather"));
        assert!(tc.arguments_fragment.contains("Paris"));
        assert_eq!(chunk.source_shape, Some(WireShape::Google));
    }

    #[test]
    fn a_function_call_alongside_text_in_the_same_chunk_keeps_both() {
        // Both pieces survive, in separate chunks: a renderer opens one content block per
        // chunk, so text sharing a chunk with a call was dropped on `/v1/messages`.
        let chunks = GeminiStream::default().chunks_for(
            r#"{"candidates":[{"content":{"parts":[
                {"text":"Let me check that."},
                {"functionCall":{"name":"get_weather","args":{"location":"Paris"}}}
            ],"role":"model"},"finishReason":"STOP"}]}"#,
        );
        assert_eq!(chunks.len(), 2, "one chunk for the text, one for the call");
        assert_eq!(chunks[0].delta, "Let me check that.");
        assert!(
            chunks[0].tool_call.is_none(),
            "the text chunk carries no call"
        );
        assert_eq!(
            chunks[0].finish_reason, None,
            "the finish rides on the last"
        );
        assert_eq!(chunks[1].delta, "");
        assert_eq!(
            chunks[1].tool_call.as_ref().unwrap().name.as_deref(),
            Some("get_weather")
        );
        assert_eq!(chunks[1].finish_reason.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn empty_stream_chunks_yield_nothing() {
        assert!(parse_stream_chunk(r#"{"candidates":[]}"#)
            .unwrap()
            .is_none());
        assert!(parse_stream_chunk("").unwrap().is_none());
        assert!(parse_stream_chunk("{bad json").unwrap().is_none());
    }

    #[test]
    fn api_key_travels_in_a_header_not_the_query_string() {
        // A ?key= parameter would be captured by every access log and proxy in the path.
        let headers = GoogleProvider.auth_headers(&Credential::new("AIzaTestKey"));
        assert_eq!(headers[0].0, "x-goog-api-key");
        assert_eq!(headers[0].1, "AIzaTestKey");
        assert!(!GoogleProvider
            .chat_path("gemini-2.5-flash")
            .contains("key="));
    }

    #[test]
    fn tools_are_wrapped_in_function_declarations() {
        let mut req = request();
        req.tools = vec![serde_json::json!({
            "type": "function",
            "function": {
                "name": "lookup",
                "parameters": {
                    "$schema": "http://json-schema.org/draft-07/schema#",
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "query": {
                            "type": "string",
                            "exclusiveMinimum": 1
                        }
                    }
                }
            }
        })];
        let body = build_body(&req, "gemini-2.5-flash");
        assert_eq!(
            body["tools"][0]["functionDeclarations"][0]["name"],
            "lookup"
        );
        let params = &body["tools"][0]["functionDeclarations"][0]["parameters"];
        assert!(params.get("$schema").is_none());
        assert!(params.get("additionalProperties").is_none());
        assert!(params["properties"]["query"]
            .get("exclusiveMinimum")
            .is_none());
    }
    // -----------------------------------------------------------------------------------
    // Canonical tool loops (live QA 2026-10-25: a Cline loop on gemini-3.8-flash came back
    // empty because calls and results went up as plain text, and Gemini's own parts
    // reached OpenAI clients as `tool_calls`)
    // -----------------------------------------------------------------------------------

    fn signed_call(id: &str, signature: Option<&str>) -> serde_json::Value {
        let mut call = crate::types::canonical_tool_call(id, "read_file", "{\"path\":\"a.py\"}");
        if let Some(signature) = signature {
            call["extra_content"] = serde_json::json!({"google": {"thought_signature": signature}});
        }
        call
    }

    fn tool_loop(call: serde_json::Value, result: Content) -> NormalizedRequest {
        NormalizedRequest {
            messages: vec![
                Message::text(Role::System, "You are a coding agent."),
                Message::text(Role::User, "What does a.py do?"),
                Message {
                    role: Role::Assistant,
                    content: None,
                    name: None,
                    tool_calls: Some(serde_json::json!([call])),
                    tool_call_id: None,
                },
                Message {
                    role: Role::Tool,
                    content: Some(result),
                    name: None,
                    tool_calls: None,
                    tool_call_id: Some("call_1".into()),
                },
                Message::text(Role::User, "Now fix it."),
            ],
            tools: vec![serde_json::json!({"type": "function", "function": {
                "name": "read_file", "description": "Read", "strict": true,
                "parameters": {"type": "object", "additionalProperties": false}}})],
            ..NormalizedRequest::simple("google/gemini-3.8-flash", "")
        }
    }

    #[test]
    fn a_four_turn_tool_loop_becomes_function_call_and_function_response_parts() {
        let request = tool_loop(
            signed_call("call_1", Some("EpYCsig")),
            Content::Text("def f():\n    return 1".into()),
        );
        let body = build_body(&request, "google/gemini-3.8-flash");
        assert_eq!(
            body["contents"],
            serde_json::json!([
                {"role": "user", "parts": [{"text": "What does a.py do?"}]},
                {"role": "model", "parts": [{
                    "functionCall": {"name": "read_file", "args": {"path": "a.py"}, "id": "call_1"},
                    "thoughtSignature": "EpYCsig"
                }]},
                {"role": "user", "parts": [
                    {"functionResponse": {"name": "read_file", "id": "call_1",
                        "response": {"output": "def f():\n    return 1"}}},
                    {"text": "Now fix it."}
                ]}
            ])
        );
        assert_eq!(
            body["systemInstruction"]["parts"][0]["text"],
            "You are a coding agent."
        );
        // Gemini rejects fields it does not know, such as OpenAI's `strict`.
        assert_eq!(
            body["tools"][0]["functionDeclarations"][0],
            serde_json::json!({"name": "read_file", "description": "Read", "parameters": {"type": "object"}})
        );
    }

    #[test]
    fn a_call_made_by_another_model_gets_the_stand_in_signature_only_on_gemini_3() {
        let request = tool_loop(signed_call("call_1", None), Content::Text("ok".into()));
        let body = build_body(&request, "google/gemini-3.8-flash");
        assert_eq!(
            body["contents"][1]["parts"][0]["thoughtSignature"],
            DUMMY_THOUGHT_SIGNATURE
        );
        // Older models neither need a signature nor know call ids.
        let body = build_body(&request, "gemini-2.0-flash");
        let part = &body["contents"][1]["parts"][0];
        assert!(part.get("thoughtSignature").is_none(), "{part}");
        assert!(part["functionCall"].get("id").is_none(), "{part}");
        assert!(body["contents"][2]["parts"][0]["functionResponse"]
            .get("id")
            .is_none());
    }

    #[test]
    fn a_thought_signature_survives_the_round_trip_to_the_next_request() {
        // Live QA's gemini-3.8-flash answer, exactly as it came back.
        let response = parse_response(&serde_json::json!({
            "candidates": [{"content": {"role": "model", "parts": [{
                "functionCall": {"args": {"city": "Paris"}, "id": "call_1503061", "name": "get_weather"},
                "thoughtSignature": "EpYCsigFromGoogle"
            }]}, "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 20, "candidatesTokenCount": 5},
            "responseId": "r1"
        }))
        .unwrap();
        assert_eq!(response.finish_reason.as_deref(), Some("tool_calls"));
        assert_eq!(response.content, "");
        let calls = response.tool_calls.clone().unwrap();
        assert_eq!(
            calls,
            serde_json::json!([{
                "id": "call_1503061", "type": "function",
                "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"},
                "extra_content": {"google": {"thought_signature": "EpYCsigFromGoogle"}}
            }])
        );

        // The client sends the call back as the assistant turn; the signature goes with it.
        let next = NormalizedRequest {
            messages: vec![
                Message::text(Role::User, "Weather in Paris?"),
                Message {
                    role: Role::Assistant,
                    content: None,
                    name: None,
                    tool_calls: Some(calls),
                    tool_call_id: None,
                },
                Message {
                    role: Role::Tool,
                    content: Some(Content::Text("18C".into())),
                    name: None,
                    tool_calls: None,
                    tool_call_id: Some("call_1503061".into()),
                },
            ],
            ..NormalizedRequest::simple("google/gemini-3.8-flash", "")
        };
        let body = build_body(&next, "google/gemini-3.8-flash");
        assert_eq!(
            body["contents"][1]["parts"][0]["thoughtSignature"],
            "EpYCsigFromGoogle"
        );
        assert_eq!(
            body["contents"][2]["parts"][0]["functionResponse"],
            serde_json::json!({"name": "get_weather", "id": "call_1503061", "response": {"output": "18C"}})
        );
    }

    #[test]
    fn images_become_inline_data_or_file_data_and_tool_result_images_ride_in_the_response() {
        let mut request = tool_loop(
            signed_call("call_1", Some("s")),
            Content::Parts(vec![
                serde_json::json!({"type": "text", "text": "screenshot"}),
                serde_json::json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}),
            ]),
        );
        request.messages[1].content = Some(Content::Parts(vec![
            serde_json::json!({"type": "text", "text": "Compare"}),
            serde_json::json!({"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,BBBB"}}),
            serde_json::json!({"type": "image_url", "image_url": {"url": "https://example.com/c.webp?x=1"}}),
            // An Anthropic-native block from /v1/messages that Gemini has no form for.
            serde_json::json!({"type": "search_result", "source": "x", "title": "t", "content": []}),
        ]));
        let body = build_body(&request, "google/gemini-3.8-flash");
        assert_eq!(
            body["contents"][0]["parts"],
            serde_json::json!([
                {"text": "Compare"},
                {"inlineData": {"mimeType": "image/jpeg", "data": "BBBB"}},
                {"fileData": {"fileUri": "https://example.com/c.webp?x=1", "mimeType": "image/webp"}}
            ])
        );
        assert_eq!(
            body["contents"][2]["parts"][0]["functionResponse"],
            serde_json::json!({"name": "read_file", "id": "call_1",
                "response": {"output": "screenshot"},
                "parts": [{"inlineData": {"mimeType": "image/png", "data": "AAAA"}}]})
        );
    }

    #[test]
    fn a_failed_tool_reports_under_error_and_an_unknown_call_goes_as_text() {
        let request = tool_loop(
            signed_call("call_1", Some("s")),
            Content::Text(format!(
                "{}permission denied",
                crate::types::TOOL_ERROR_MARKER
            )),
        );
        let body = build_body(&request, "google/gemini-3.8-flash");
        assert_eq!(
            body["contents"][2]["parts"][0]["functionResponse"]["response"],
            serde_json::json!({"error": "permission denied"})
        );

        let mut orphan = request.clone();
        orphan.messages.remove(2);
        let body = build_body(&orphan, "google/gemini-3.8-flash");
        let wire = body["contents"].to_string();
        assert!(!wire.contains("functionResponse"), "{wire}");
        assert!(wire.contains("permission denied"));
    }

    #[test]
    fn tool_choice_becomes_function_calling_config() {
        let mut request = tool_loop(signed_call("call_1", Some("s")), Content::Text("r".into()));
        for (choice, expected) in [
            (
                serde_json::json!("auto"),
                serde_json::json!({"mode": "AUTO"}),
            ),
            (
                serde_json::json!("required"),
                serde_json::json!({"mode": "ANY"}),
            ),
            (
                serde_json::json!("none"),
                serde_json::json!({"mode": "NONE"}),
            ),
            (
                serde_json::json!({"type": "function", "function": {"name": "read_file"}}),
                serde_json::json!({"mode": "ANY", "allowedFunctionNames": ["read_file"]}),
            ),
        ] {
            request.tool_choice = Some(choice);
            assert_eq!(
                build_body(&request, "gemini-3.8-flash")["toolConfig"]["functionCallingConfig"],
                expected
            );
        }
    }

    #[test]
    fn a_call_without_an_id_gets_a_stable_synthesized_one_and_thought_text_is_not_answer() {
        let body = serde_json::json!({
            "candidates": [{"content": {"parts": [
                {"text": "thinking about it", "thought": true},
                {"text": "Checking."},
                {"functionCall": {"name": "f", "args": {}}},
                {"functionCall": {"name": "g", "args": {"x": 1}}}
            ]}, "finishReason": "STOP"}],
            "responseId": "resp-9"
        });
        let first = parse_response(&body).unwrap();
        let second = parse_response(&body).unwrap();
        assert_eq!(first.content, "Checking.");
        assert_eq!(
            first.tool_calls, second.tool_calls,
            "stable for the same response"
        );
        let calls = first.tool_calls.unwrap();
        assert_ne!(calls[0]["id"], calls[1]["id"]);
        assert!(calls[0]["id"].as_str().unwrap().starts_with("call_"));
        assert!(calls[0].get("extra_content").is_none());
    }

    #[test]
    fn a_stream_numbers_calls_across_payloads_and_splits_parallel_ones() {
        let mut stream = GeminiStream::default();
        let first = stream.chunks_for(
            r#"{"responseId":"r","candidates":[{"content":{"parts":[{"text":"On it."},{"functionCall":{"name":"a","args":{}},"thoughtSignature":"sig"},{"functionCall":{"name":"b","args":{"k":2}}}]}}]}"#,
        );
        assert_eq!(
            first.len(),
            3,
            "one chunk for the text and one per call, so no piece shares a content block"
        );
        assert_eq!(first[0].delta, "On it.");
        assert!(first[0].tool_call.is_none());
        let a = first[1].tool_call.as_ref().unwrap();
        let b = first[2].tool_call.as_ref().unwrap();
        assert_eq!((a.index, b.index), (0, 1));
        assert_eq!(
            a.extra_content.as_ref().unwrap()["google"]["thought_signature"],
            "sig"
        );
        assert_eq!(b.arguments_fragment, "{\"k\":2}");

        let last = stream.chunks_for(
            r#"{"responseId":"r","candidates":[{"content":{"parts":[{"functionCall":{"name":"c","args":{}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1}}"#,
        );
        assert_eq!(last.len(), 1);
        assert_eq!(
            last[0].tool_call.as_ref().unwrap().index,
            2,
            "never index 0 again"
        );
        assert_eq!(last[0].finish_reason.as_deref(), Some("tool_calls"));
        assert!(last[0].usage.is_some());
    }
}
