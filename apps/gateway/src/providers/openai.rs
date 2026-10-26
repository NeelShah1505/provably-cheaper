//! OpenAI adapter, and the shared OpenAI-compatible translation layer.
//!
//! Six of our nine providers speak the OpenAI wire format (OpenAI itself, plus
//! OpenRouter, DeepSeek, Mistral, Groq, Moonshot, and any custom endpoint). The
//! translation functions here are `pub` so those adapters delegate rather than duplicate —
//! one place to fix a translation bug, one set of golden files to keep honest.

use super::sse::{is_done, SseDecoder};
use super::{ChunkStream, Credential, Provider, StreamTimeouts};
use crate::error::{AegisError, Result};
use crate::types::{
    Content, Message, NormalizedRequest, NormalizedResponse, Role, StreamChunk, TokenUsage,
    ToolCallDelta, WireShape, OPENAI_PART_TYPES,
};
use async_trait::async_trait;
use futures::StreamExt;

/// Build an OpenAI-format chat completion body.
///
/// `model` is passed separately from `request.model`: the requested model is the savings
/// baseline and must never be mutated, so the routing decision arrives as an argument.
pub fn build_body(request: &NormalizedRequest, model: &str) -> serde_json::Value {
    let mut body = serde_json::json!({
        "model": model,
        "messages": openai_messages(&request.messages),
    });

    let map = body.as_object_mut().expect("constructed as an object");

    if let Some(temperature) = request.temperature {
        map.insert("temperature".into(), serde_json::json!(temperature));
    }
    if let Some(top_p) = request.top_p {
        map.insert("top_p".into(), serde_json::json!(top_p));
    }
    if let Some(max_tokens) = request.max_tokens {
        map.insert("max_tokens".into(), serde_json::json!(max_tokens));
    }
    if !request.tools.is_empty() {
        map.insert("tools".into(), serde_json::json!(request.tools));
    }
    if let Some(tool_choice) = &request.tool_choice {
        map.insert("tool_choice".into(), tool_choice.clone());
    }
    if let Some(stop) = &request.stop {
        map.insert("stop".into(), stop.clone());
    }
    if let Some(response_format) = &request.response_format {
        map.insert("response_format".into(), response_format.clone());
    }
    if let Some(user) = &request.user {
        map.insert("user".into(), serde_json::json!(user));
    }
    if request.stream {
        map.insert("stream".into(), serde_json::json!(true));
        map.insert(
            "stream_options".into(),
            stream_options_with_usage(request.extra.get("stream_options")),
        );
    }

    // Parameters we do not model explicitly (seed, logit_bias, presence_penalty, and
    // whatever ships next) pass through untouched — except `stream_options` on a request
    // that is not streamed, which OpenAI answers with a 400.
    for (key, value) in &request.extra {
        if key == "stream_options" && !request.stream {
            continue;
        }
        map.entry(key.clone()).or_insert_with(|| value.clone());
    }

    body
}

/// The `stream_options` sent upstream: the client's own, with `include_usage` always on.
///
/// Without it OpenAI omits usage from streamed responses entirely and every streamed
/// request would be billed on the chars/4 estimate. The client's other options are kept;
/// whether the client sees the usage chunk is decided where the stream is rendered
/// (LQ-034), so asking for it here never changes what a client that did not ask receives.
pub fn stream_options_with_usage(client: Option<&serde_json::Value>) -> serde_json::Value {
    let mut options = client
        .and_then(|v| v.as_object())
        .cloned()
        .unwrap_or_default();
    options.insert("include_usage".into(), serde_json::json!(true));
    serde_json::Value::Object(options)
}

/// The canonical messages as an OpenAI-compatible provider accepts them.
///
/// Canonical *is* OpenAI's shape, with two kinds of passenger that must not reach this
/// family: a Gemini thought signature on a tool call (`extra_content`), and content parts
/// outside OpenAI's vocabulary (an Anthropic `document`, a `search_result`), which these
/// providers answer with a 400. Both are dropped, the latter with a log line. A tool
/// result's images move to a user message after the run of tool messages: OpenAI accepts
/// only text in a tool message, and the model still needs to see the screenshot.
pub fn openai_messages(messages: &[Message]) -> Vec<serde_json::Value> {
    let mut out = Vec::with_capacity(messages.len());
    let mut held_images: Vec<serde_json::Value> = Vec::new();
    for message in messages {
        if message.role != Role::Tool && !held_images.is_empty() {
            out.push(serde_json::json!({
                "role": "user",
                "content": std::mem::take(&mut held_images),
            }));
        }
        let mut rendered = serde_json::to_value(message).unwrap_or_default();
        if let Some(calls) = rendered
            .get_mut("tool_calls")
            .and_then(|calls| calls.as_array_mut())
        {
            for call in calls {
                if let Some(call) = call.as_object_mut() {
                    call.remove("extra_content");
                }
            }
        }
        if let Some(Content::Parts(parts)) = &message.content {
            let mut kept: Vec<serde_json::Value> = Vec::with_capacity(parts.len());
            for part in parts {
                let kind = part.get("type").and_then(|t| t.as_str());
                if !kind.is_some_and(|k| OPENAI_PART_TYPES.contains(&k)) {
                    // `warn`, not `info`: this is context the model will never see, so
                    // the answer is about less than the caller attached (CLAUDE.md: never
                    // silently downgrade). Only the part's *type* is logged — never its
                    // text, a URL or base64 data (rule 3, no prompt content in logs).
                    tracing::warn!(part_type = ?kind, role = ?message.role, "dropping a content part OpenAI-compatible providers cannot read");
                    continue;
                }
                if message.role == Role::Tool && kind != Some("text") {
                    held_images.push(part.clone());
                    continue;
                }
                kept.push(part.clone());
            }
            // A turn must never go upstream as `content: []`: OpenAI answers 400, and a
            // provider 400 ends the fallback chain instead of trying the next model. It
            // happens whenever every part was dropped — a tool result that was only
            // an image, or a `/v1/messages` turn made only of Anthropic-native blocks
            // (`search_result`, a `document` with a file id), which `validate()` rightly
            // accepts as substance.
            if kept.is_empty() {
                // `warn`: the whole turn's content was substituted, so this is the loudest
                // case of the drop above — the model answers as if the attachment had
                // never been there.
                tracing::warn!(
                    role = ?message.role,
                    "a turn's entire content was unreadable by this provider and was replaced with a placeholder"
                );
                kept.push(if message.role == Role::Tool {
                    serde_json::json!({"type": "text", "text": "[The tool returned an image, attached below.]"})
                } else {
                    serde_json::json!({"type": "text", "text": "[Content this provider cannot read was omitted.]"})
                });
            }
            rendered["content"] = serde_json::Value::Array(kept);
        }
        out.push(rendered);
    }
    if !held_images.is_empty() {
        out.push(serde_json::json!({"role": "user", "content": held_images}));
    }
    out
}
/// Read OpenAI's usage block into normalised token counts.
///
/// OpenAI reports `prompt_tokens` with the cached portion **already inside it**, and
/// breaks the cached count out under `prompt_tokens_details.cached_tokens`. So the
/// uncached remainder is the difference, and treating `prompt_tokens` as full-rate input —
/// which is what this adapter did before the enterprise readiness audit — **over-counts**,
/// because OpenAI bills the cached portion at roughly a quarter of the input rate.
///
/// Note this is the exact opposite direction of Anthropic's error in the same code. Two
/// providers, two opposite biases, both invisible; normalising here is what makes a single
/// pricing rule correct for both.
///
/// `saturating_sub` rather than a subtraction: a provider reporting a cached count larger
/// than the prompt would otherwise wrap into an enormous token figure and an enormous bill.
fn parse_usage(u: &serde_json::Value) -> TokenUsage {
    let field = |name: &str| u.get(name).and_then(|v| v.as_u64()).unwrap_or(0);
    let prompt_tokens = field("prompt_tokens");
    let cached = u
        .pointer("/prompt_tokens_details/cached_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .min(prompt_tokens);
    // GPT-5.6 and later write eligible prompts to the cache by default and bill those
    // tokens at 1.25x input, reported as `prompt_tokens_details.cache_write_tokens` inside
    // `prompt_tokens` (pricing audit PQ-011). Older models omit the field: zero.
    let cache_write = u
        .pointer("/prompt_tokens_details/cache_write_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        .min(prompt_tokens.saturating_sub(cached));

    TokenUsage {
        input_tokens: prompt_tokens
            .saturating_sub(cached)
            .saturating_sub(cache_write),
        output_tokens: field("completion_tokens"),
        cached_input_tokens: cached,
        cache_write_tokens: cache_write,
        estimated: false,
    }
}

/// Parse an OpenAI-format chat completion response, with a caller-supplied usage parser.
///
/// Exists so OpenAI-*compatible* providers whose usage block diverges from OpenAI's own —
/// DeepSeek reports cache tokens under different field names entirely, see
/// [`crate::providers::deepseek`] — can reuse every other translation rule here (choice
/// extraction, tool calls, finish reason) without duplicating them just to swap out the one
/// part that actually differs.
pub fn parse_response_with_usage(
    body: &serde_json::Value,
    parse_usage: fn(&serde_json::Value) -> TokenUsage,
) -> Result<NormalizedResponse> {
    let choice = body
        .pointer("/choices/0")
        .ok_or_else(|| malformed("response contained no choices"))?;

    let content = choice
        .pointer("/message/content")
        .and_then(|c| c.as_str())
        .unwrap_or_default()
        .to_string();

    // Already the canonical shape; a compatible provider that sends `arguments` as an
    // object, or a call without an id, is brought into line so every renderer agrees.
    let tool_calls = choice
        .pointer("/message/tool_calls")
        .and_then(|calls| calls.as_array())
        .filter(|calls| !calls.is_empty())
        .map(|calls| {
            serde_json::Value::Array(
                calls
                    .iter()
                    .enumerate()
                    .map(|(index, call)| canonical_call(call, index))
                    .collect(),
            )
        });

    // Usage may be absent (some compatible providers omit it). The caller estimates in
    // that case and marks the record `estimated`, so an invoice can always be explained.
    let usage = body.get("usage").map(parse_usage).unwrap_or(TokenUsage {
        estimated: true,
        ..Default::default()
    });

    Ok(NormalizedResponse {
        id: body
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        model: body
            .get("model")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        content,
        finish_reason: if tool_calls.is_some() {
            Some("tool_calls".to_string())
        } else {
            choice
                .get("finish_reason")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        },
        tool_calls,
        usage,
        raw: Some(body.clone()),
    })
}

/// One response tool call in exactly the canonical shape.
fn canonical_call(call: &serde_json::Value, index: usize) -> serde_json::Value {
    let mut canonical = call.clone();
    if canonical
        .get("id")
        .and_then(|v| v.as_str())
        .is_none_or(str::is_empty)
    {
        canonical["id"] = serde_json::json!(format!("call_{index}"));
    }
    canonical["type"] = serde_json::json!("function");
    if let Some(arguments) = canonical.pointer_mut("/function/arguments") {
        if !arguments.is_string() {
            *arguments = serde_json::json!(arguments.to_string());
        }
    }
    canonical
}

/// Parse an OpenAI-format chat completion response.
pub fn parse_response(body: &serde_json::Value) -> Result<NormalizedResponse> {
    parse_response_with_usage(body, parse_usage)
}

/// Parse one OpenAI-format SSE payload, with a caller-supplied usage parser.
///
/// See [`parse_response_with_usage`] for why this exists.
pub fn parse_stream_chunk_with_usage(
    data: &str,
    parse_usage: fn(&serde_json::Value) -> TokenUsage,
) -> Result<Option<StreamChunk>> {
    if data.is_empty() || is_done(data) {
        return Ok(None);
    }

    let json: serde_json::Value = match serde_json::from_str(data) {
        Ok(json) => json,
        // A malformed chunk mid-stream must not kill the stream: the client has already
        // received tokens, and dropping the connection loses them.
        Err(_) => return Ok(None),
    };

    let delta = json
        .pointer("/choices/0/delta/content")
        .and_then(|c| c.as_str())
        .unwrap_or_default()
        .to_string();

    let finish_reason = json
        .pointer("/choices/0/finish_reason")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let usage = json.get("usage").filter(|u| !u.is_null()).map(parse_usage);

    // A tool-call delta carries its payload under `delta.tool_calls`, not
    // `delta.content` — a streamed function call is typically *all* tool-call chunks
    // with an empty or absent `content` on every one of them. `delta` above only ever
    // looks at `.content`, so without this the loop below is essential: every tool-call
    // chunk in a streamed response looked exactly like the harmless role-announcement
    // chunk the emptiness check further down is designed to drop, and was silently
    // discarded — the client streamed a response with the tool call missing from it, no
    // error, nothing to explain why. Found by re-deriving the real OpenAI streaming wire
    // format from scratch while auditing this gateway's IDE/SDK compatibility claims, not
    // from a bug report.
    //
    // OpenAI streams at most one tool-call fragment per chunk in practice; `id`/`name`
    // arrive only on the fragment that opens a call, every later fragment for the same
    // call carries just `index` and the next slice of `arguments`.
    let tool_call = json
        .pointer("/choices/0/delta/tool_calls/0")
        .and_then(|tc| {
            let index = tc.get("index").and_then(|v| v.as_u64())? as u32;
            Some(ToolCallDelta {
                index,
                id: tc.get("id").and_then(|v| v.as_str()).map(str::to_string),
                name: tc
                    .pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                arguments_fragment: tc
                    .pointer("/function/arguments")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                // Google's OpenAI-compatible endpoint carries thought signatures here.
                extra_content: tc.get("extra_content").cloned(),
            })
        });

    // A chunk with no delta, no tool-call payload, no finish reason, and no usage
    // carries nothing — this is what correctly drops OpenAI's role-only opening chunk.
    if delta.is_empty() && tool_call.is_none() && finish_reason.is_none() && usage.is_none() {
        return Ok(None);
    }

    Ok(Some(StreamChunk {
        delta,
        finish_reason,
        usage,
        raw: Some(data.to_string()),
        source_shape: Some(WireShape::OpenAiCompatible),
        tool_call,
        thinking: None,
    }))
}

/// Parse one OpenAI-format SSE payload.
pub fn parse_stream_chunk(data: &str) -> Result<Option<StreamChunk>> {
    parse_stream_chunk_with_usage(data, parse_usage)
}

fn malformed(message: &str) -> AegisError {
    AegisError::Provider {
        provider: "openai".to_string(),
        status: 502,
        message: message.to_string(),
    }
}

/// Open a streaming connection and decode it into [`StreamChunk`]s.
///
/// Shared by every OpenAI-compatible adapter, and by Anthropic, Gemini and Vertex, which
/// differ only in `parse`. That makes this the one place a streaming call is bounded in
/// time; see [`super::stream_timeouts`] for the three limits, and for why a
/// whole-request timeout was the wrong one (audit A-016).
pub async fn open_stream(
    http: &reqwest::Client,
    url: &str,
    body: serde_json::Value,
    headers: Vec<(String, String)>,
    provider_id: &'static str,
    timeouts: StreamTimeouts,
    parse: fn(&str) -> Result<Option<StreamChunk>>,
) -> Result<ChunkStream> {
    let started = tokio::time::Instant::now();

    // A reqwest `.timeout()` bounds the whole exchange, body included. Set to the provider
    // timeout, as it was, it cut every stream longer than that off mid-answer. It cannot
    // just be dropped either: the shared client's own default would then apply instead
    // (see `build_http_client`). So it is the stream's overall ceiling, the one
    // whole-exchange limit a stream does have; the phases inside it are bounded below.
    let mut builder = http.post(url).timeout(timeouts.max).json(&body);
    for (name, value) in headers {
        builder = builder.header(name, value);
    }

    // Time to response headers: the existing provider timeout, now applied to exactly
    // the phase it was always meant for.
    let response = match tokio::time::timeout(timeouts.response, builder.send()).await {
        Ok(sent) => sent.map_err(|e| {
            if e.is_timeout() {
                AegisError::ProviderTimeout(timeouts.response.as_secs())
            } else {
                AegisError::Provider {
                    provider: provider_id.to_string(),
                    status: 502,
                    message: e.to_string(),
                }
            }
        })?,
        Err(_) => return Err(AegisError::ProviderTimeout(timeouts.response.as_secs())),
    };

    let status = response.status();
    if !status.is_success() {
        let retry_after = super::retry_after_header(response.headers());
        // No short whole-request timeout bounds this read any more, so it gets the same
        // allowance as any other silence on a stream. A provider that sends an error
        // status and then stalls must not hold the attempt open for the full ceiling.
        let body = tokio::time::timeout(timeouts.idle, response.text())
            .await
            .ok()
            .and_then(|read| read.ok())
            .unwrap_or_default();
        return Err(AegisError::Provider {
            provider: provider_id.to_string(),
            status: status.as_u16(),
            message: super::with_retry_after(
                super::extract_provider_error(&body),
                status,
                retry_after,
            ),
        });
    }

    let byte_stream = response.bytes_stream().map(move |result| {
        result.map_err(|e| {
            if e.is_timeout() {
                // The only timeout on this request is the ceiling set on the builder
                // above, which `enforce` normally reaches first. Either way it is the same
                // limit, so it surfaces as the same error.
                AegisError::StreamTimeout {
                    limit: crate::error::StreamLimit::MaxDuration,
                    secs: timeouts.max.as_secs(),
                }
            } else {
                AegisError::Provider {
                    provider: provider_id.to_string(),
                    status: 502,
                    message: format!("stream interrupted: {e}"),
                }
            }
        })
    });

    // Enforced on the raw bytes, before SSE decoding, so the idle clock measures the
    // connection itself. Keep-alive pings and events the parser drops, such as an
    // Anthropic model's thinking deltas, are proof the upstream is alive even though they
    // produce no chunk; measured after parsing, a long think would read as a stall.
    let mut decoder = SseDecoder::new();
    let chunk_stream =
        super::stream_timeouts::enforce(byte_stream, timeouts, started).flat_map(move |result| {
            let chunks = match result {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    decoder
                        .push(&text)
                        .into_iter()
                        .filter_map(|payload| parse(&payload).transpose())
                        .collect::<Vec<_>>()
                }
                Err(e) => vec![Err(e)],
            };
            futures::stream::iter(chunks)
        });

    Ok(Box::pin(chunk_stream))
}

/// Models served directly by OpenAI.
const OPENAI_MODELS: &[&str] = &[
    "gpt-4o-mini",
    "gpt-4o",
    "gpt-3.5-turbo",
    "gpt-4-turbo",
    "gpt-4",
    "o3-mini",
    "o1-mini",
    "o1",
    "gpt-4.1-mini",
    "gpt-4.1",
    "gpt-5-mini",
    "gpt-5",
    "gpt-5-nano",
    "gpt-4.1-nano",
    "text-embedding-3-small",
    "text-embedding-3-large",
];

/// Whether a bare OpenAI model id belongs to a reasoning family: the o-series (`o1`, `o3`,
/// `o4-mini`, …) or GPT-5 onward (`gpt-5`, `gpt-5.1`, `gpt-5-nano`, `gpt-6-astra`, …).
pub fn is_reasoning_model(native: &str) -> bool {
    let id = native.to_ascii_lowercase();
    // The chat-tuned GPT-5 variants (`gpt-5-chat-latest`) are not reasoning models: they
    // take temperature and top_p like any chat model.
    if id.contains("-chat") {
        return false;
    }
    let o_series = id.len() >= 2 && id.starts_with('o') && id.as_bytes()[1].is_ascii_digit();
    let gpt_five_onward = id
        .strip_prefix("gpt-")
        .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| major >= 5);
    o_series || gpt_five_onward
}

/// The largest completion OpenAI's reasoning models accept (o3/o4-mini: 100,000).
const OPENAI_REASONING_MAX_OUTPUT_TOKENS: u64 = 100_000;

/// Whether `native` is an OpenAI reasoning model that will reason on this request — the
/// condition under which it gets the reasoning allowance. For budget projections.
pub fn reasons_by_default_for(native: &str, effort: Option<&serde_json::Value>) -> bool {
    is_reasoning_model(native) && reasons_by_default(native, effort)
}

/// Whether an OpenAI reasoning model will actually reason on this request.
///
/// `reasoning_effort: "none"` turns it off, and GPT-5.1 and 5.2 default to `none` when the
/// caller says nothing (OpenAI's model pages); for those the reasoning allowance would only
/// loosen the caller's bound on the answer (hotfix final review).
fn reasons_by_default(model: &str, effort: Option<&serde_json::Value>) -> bool {
    match effort.and_then(|v| v.as_str()) {
        Some("none") => false,
        Some(_) => true,
        None => {
            let id = model.to_ascii_lowercase();
            !(id.starts_with("gpt-5.1") || id.starts_with("gpt-5.2"))
        }
    }
}

/// Rewrite a chat body into the shape OpenAI's reasoning models accept.
///
/// They reject `max_tokens` ("use max_completion_tokens instead") and non-default
/// sampling, penalty and `stop` parameters with a 400. The gateway sets `max_tokens` on
/// every request (`clamp_max_tokens`) and the router can send a request that set
/// `temperature` to `gpt-5-nano`, so without this every such call failed — and a 400 ends
/// the fallback chain (hotfix review of LQ-001).
///
/// `max_completion_tokens` becomes the smaller of the client's own value and the clamped
/// `max_tokens`: keeping a larger client value let one request bypass the per-request
/// token ceiling the budget reservation is sized from (hotfix re-review).
fn adapt_for_reasoning_model(body: &mut serde_json::Value, model: &str) {
    let Some(map) = body.as_object_mut() else {
        return;
    };
    let reasons = reasons_by_default(model, map.get("reasoning_effort"));
    if let Some(clamped) = map.remove("max_tokens").and_then(|v| v.as_u64()) {
        let effective = match map.get("max_completion_tokens").and_then(|v| v.as_u64()) {
            // The caller used the reasoning-aware parameter itself: respected, within the cap.
            Some(client) => client.min(clamped),
            // A classic `max_tokens` sizes the answer; the reasoning gets room on top, or
            // a routed simple request came back empty (LQ-026, as on Gemini). Not when the
            // model will not reason: then max_tokens alone bounds the answer.
            None if reasons => clamped
                .saturating_add(u64::from(super::REASONING_ALLOWANCE_TOKENS))
                .min(OPENAI_REASONING_MAX_OUTPUT_TOKENS.max(clamped)),
            None => clamped,
        };
        map.insert("max_completion_tokens".into(), serde_json::json!(effective));
    }
    for unsupported in [
        "temperature",
        "top_p",
        "presence_penalty",
        "frequency_penalty",
        "logprobs",
        "top_logprobs",
        "logit_bias",
        "stop",
    ] {
        map.remove(unsupported);
    }
}

/// The OpenAI adapter.
pub struct OpenAiProvider;

#[async_trait]
impl Provider for OpenAiProvider {
    fn id(&self) -> &'static str {
        "openai"
    }

    fn supported_models(&self) -> &[&'static str] {
        OPENAI_MODELS
    }

    fn default_base_url(&self) -> &'static str {
        "https://api.openai.com/v1"
    }

    fn build_body(&self, request: &NormalizedRequest, model: &str) -> serde_json::Value {
        // The free `build_body` is shared with OpenRouter, whose ids keep their vendor
        // prefix, so the canonical id is narrowed here, in OpenAI's own adapter (LQ-001).
        let native = super::native_model_id(self.id(), model);
        let mut body = build_body(request, native);
        if is_reasoning_model(native) {
            adapt_for_reasoning_model(&mut body, native);
        }
        body
    }

    fn parse_response(&self, body: &serde_json::Value) -> Result<NormalizedResponse> {
        parse_response(body)
    }

    fn parse_stream_chunk(&self, data: &str) -> Result<Option<StreamChunk>> {
        parse_stream_chunk(data)
    }

    fn chat_path(&self, _model: &str) -> String {
        "/chat/completions".to_string()
    }

    fn auth_headers(&self, credential: &Credential) -> Vec<(String, String)> {
        vec![(
            "authorization".to_string(),
            format!("Bearer {}", credential.api_key),
        )]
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
            let options = stream_options_with_usage(map.get("stream_options"));
            map.insert("stream_options".into(), options);
        }
        open_stream(
            http,
            &url,
            body,
            super::with_idempotency_key(self.auth_headers(credential), idempotency_key),
            "openai",
            timeouts,
            parse_stream_chunk,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_write_tokens_are_split_out_of_the_prompt_total() {
        // PQ-011: GPT-5.6 and later bill cache writes at 1.25x input and report them inside
        // prompt_tokens.
        let usage = parse_usage(&serde_json::json!({
            "prompt_tokens": 5_000,
            "completion_tokens": 10,
            "prompt_tokens_details": {"cached_tokens": 1_000, "cache_write_tokens": 3_000}
        }));
        assert_eq!(usage.cached_input_tokens, 1_000);
        assert_eq!(usage.cache_write_tokens, 3_000);
        assert_eq!(usage.input_tokens, 1_000);
        assert_eq!(
            usage.total_input(),
            5_000,
            "every prompt token is billed exactly once"
        );
    }

    #[test]
    fn cached_tokens_are_subtracted_from_the_prompt_total() {
        // OpenAI reports `prompt_tokens` with the cached portion already inside it. Billing
        // the whole figure at the full input rate -- which this adapter did before the
        // enterprise readiness audit -- over-charges, because OpenAI discounts the cached
        // part to roughly a quarter. Note this is the exact opposite of Anthropic's bias
        // in the same code, which is why normalising here rather than in the pricing layer
        // is what makes one pricing rule correct for both.
        let body = serde_json::json!({
            "id": "chatcmpl-1",
            "model": "gpt-4o",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"},
                         "finish_reason": "stop"}],
            "usage": {
                "prompt_tokens": 10_000,
                "completion_tokens": 20,
                "prompt_tokens_details": {"cached_tokens": 9_000}
            }
        });

        let usage = parse_response(&body).unwrap().usage;
        assert_eq!(usage.input_tokens, 1_000, "the uncached remainder");
        assert_eq!(usage.cached_input_tokens, 9_000);
        assert_eq!(
            usage.total_input(),
            10_000,
            "the parts must still sum to what the provider reported"
        );
    }

    #[test]
    fn a_cached_count_larger_than_the_prompt_cannot_wrap() {
        // Defensive: an OpenAI-compatible provider reporting nonsense must not produce an
        // enormous token count through unsigned wraparound, which would produce an
        // enormous invoice line from a single malformed response.
        let body = serde_json::json!({
            "id": "chatcmpl-1",
            "model": "gpt-4o",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "hi"},
                         "finish_reason": "stop"}],
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 5,
                "prompt_tokens_details": {"cached_tokens": 999_999}
            }
        });

        let usage = parse_response(&body).unwrap().usage;
        assert_eq!(usage.input_tokens, 0);
        assert_eq!(
            usage.cached_input_tokens, 100,
            "clamped to the prompt total"
        );
        assert_eq!(usage.total_input(), 100);
    }
    use crate::types::{Message, Role};

    fn request() -> NormalizedRequest {
        NormalizedRequest {
            temperature: Some(0.2),
            max_tokens: Some(256),
            ..NormalizedRequest::simple("gpt-4o", "What is 2+2?")
        }
    }

    #[test]
    fn reasoning_models_get_max_completion_tokens_and_no_sampling_parameters() {
        // OpenAI answers 400 to `max_tokens` or a non-default temperature on these models,
        // and the router can send any request (temperature 0.2 here) to gpt-5-nano.
        for model in ["openai/gpt-5-nano", "openai/gpt-6-astra", "openai/o3-mini"] {
            let body = OpenAiProvider.build_body(&request(), model);
            assert_eq!(body["model"], model.trim_start_matches("openai/"));
            assert_eq!(
                body["max_completion_tokens"],
                256 + super::super::REASONING_ALLOWANCE_TOKENS,
                "{model}"
            );
            assert!(body.get("max_tokens").is_none(), "{model}");
            assert!(body.get("temperature").is_none(), "{model}");
        }
        // GPT-5.1 does not reason unless asked (default effort "none"): no allowance, but
        // still the reasoning-family parameter shape.
        let body = OpenAiProvider.build_body(&request(), "openai/gpt-5.1");
        assert_eq!(body["max_completion_tokens"], 256);
        assert!(body.get("temperature").is_none());
        let mut high = request();
        high.extra
            .insert("reasoning_effort".into(), serde_json::json!("high"));
        let body = OpenAiProvider.build_body(&high, "openai/gpt-5.1");
        assert_eq!(
            body["max_completion_tokens"],
            256 + super::super::REASONING_ALLOWANCE_TOKENS
        );
        // An explicit "none" turns the allowance off for any family.
        let mut off = request();
        off.extra
            .insert("reasoning_effort".into(), serde_json::json!("none"));
        let body = OpenAiProvider.build_body(&off, "openai/gpt-5-nano");
        assert_eq!(body["max_completion_tokens"], 256);
        // Everything else keeps the classic parameters.
        for model in ["openai/gpt-4.1", "openai/gpt-4o-mini"] {
            let body = OpenAiProvider.build_body(&request(), model);
            assert_eq!(body["max_tokens"], 256, "{model}");
            assert_eq!(body["temperature"], 0.2, "{model}");
            assert!(body.get("max_completion_tokens").is_none(), "{model}");
        }
        // OpenRouter shares the free builder and must not be rewritten.
        let body = build_body(&request(), "openai/gpt-5-nano");
        assert_eq!(body["max_tokens"], 256);

        // A client's own max_completion_tokens never exceeds the clamped ceiling.
        let mut with_client_value = request();
        with_client_value
            .extra
            .insert("max_completion_tokens".into(), serde_json::json!(100_000));
        let body = OpenAiProvider.build_body(&with_client_value, "openai/gpt-5");
        assert_eq!(body["max_completion_tokens"], 256);
        let mut smaller = request();
        smaller
            .extra
            .insert("max_completion_tokens".into(), serde_json::json!(100));
        let body = OpenAiProvider.build_body(&smaller, "openai/gpt-5");
        assert_eq!(body["max_completion_tokens"], 100);
    }

    #[test]
    fn reasoning_families_are_recognised_by_id() {
        for id in [
            "gpt-5",
            "gpt-5-mini",
            "gpt-5.1",
            "gpt-6-astra",
            "o1",
            "o3-mini",
            "o4-mini",
        ] {
            assert!(is_reasoning_model(id), "{id}");
        }
        for id in [
            "gpt-4o",
            "gpt-4.1-mini",
            "gpt-4-turbo",
            "omni-moderation-latest",
            "gpt-3.5-turbo",
            "gpt-5-chat-latest",
        ] {
            assert!(!is_reasoning_model(id), "{id}");
        }
    }

    #[test]
    fn body_carries_the_served_model_not_the_requested_one() {
        // The core routing invariant: we send the model we chose, while the request keeps
        // the original for baseline pricing.
        let req = request();
        let body = build_body(&req, "gpt-4o-mini");
        assert_eq!(body["model"], "gpt-4o-mini");
        assert_eq!(req.model, "gpt-4o", "the request must not be mutated");
    }

    #[test]
    fn body_includes_supplied_parameters_only() {
        let body = build_body(&request(), "gpt-4o");
        assert_eq!(body["temperature"], 0.2);
        assert_eq!(body["max_tokens"], 256);
        // Never send a parameter the caller did not set — defaults differ per provider.
        assert!(body.get("top_p").is_none());
        assert!(body.get("stop").is_none());
        assert!(body.get("stream").is_none());
    }

    #[test]
    fn streaming_requests_ask_for_usage() {
        // Without stream_options.include_usage we cannot bill a streamed request from
        // reported tokens and would have to estimate every one.
        let req = NormalizedRequest {
            stream: true,
            ..request()
        };
        let body = build_body(&req, "gpt-4o");
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[test]
    fn unknown_parameters_pass_through() {
        let mut req = request();
        req.extra.insert("seed".into(), serde_json::json!(42));
        req.extra
            .insert("presence_penalty".into(), serde_json::json!(0.5));
        let body = build_body(&req, "gpt-4o");
        assert_eq!(body["seed"], 42);
        assert_eq!(body["presence_penalty"], 0.5);
    }

    #[test]
    fn explicit_parameters_win_over_extras() {
        // If a caller somehow supplies both, the modelled field is authoritative.
        let mut req = request();
        req.extra
            .insert("temperature".into(), serde_json::json!(0.99));
        let body = build_body(&req, "gpt-4o");
        assert_eq!(body["temperature"], 0.2);
    }

    #[test]
    fn messages_serialize_in_openai_shape() {
        let req = NormalizedRequest {
            messages: vec![
                Message::text(Role::System, "Be terse."),
                Message::text(Role::User, "Hi"),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        };
        let body = build_body(&req, "gpt-4o");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][0]["content"], "Be terse.");
        assert_eq!(body["messages"][1]["role"], "user");
        // Absent optional fields must not be emitted as nulls.
        assert!(body["messages"][0].get("name").is_none());
        assert!(body["messages"][0].get("tool_calls").is_none());
    }

    #[test]
    fn tools_are_forwarded_with_their_choice() {
        let mut req = request();
        req.tools = vec![serde_json::json!({"type": "function", "function": {"name": "f"}})];
        req.tool_choice = Some(serde_json::json!("auto"));
        let body = build_body(&req, "gpt-4o");
        assert_eq!(body["tools"][0]["function"]["name"], "f");
        assert_eq!(body["tool_choice"], "auto");
    }

    #[test]
    fn response_parsing_extracts_content_and_usage() {
        let body = serde_json::json!({
            "id": "chatcmpl-123",
            "model": "gpt-4o-mini-2024-07-18",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "4"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 12, "completion_tokens": 1, "total_tokens": 13}
        });
        let parsed = parse_response(&body).unwrap();
        assert_eq!(parsed.id, "chatcmpl-123");
        assert_eq!(parsed.content, "4");
        assert_eq!(parsed.model, "gpt-4o-mini-2024-07-18");
        assert_eq!(parsed.finish_reason.as_deref(), Some("stop"));
        assert_eq!(parsed.usage.input_tokens, 12);
        assert_eq!(parsed.usage.output_tokens, 1);
        assert!(!parsed.usage.estimated);
    }

    #[test]
    fn missing_usage_is_flagged_as_estimated() {
        // Compatible providers sometimes omit usage. We must mark it, never invent it.
        let body = serde_json::json!({
            "id": "x",
            "model": "some-model",
            "choices": [{"message": {"content": "hi"}, "finish_reason": "stop"}]
        });
        let parsed = parse_response(&body).unwrap();
        assert!(parsed.usage.estimated);
        assert_eq!(parsed.usage.input_tokens, 0);
    }

    #[test]
    fn tool_call_responses_are_preserved() {
        let body = serde_json::json!({
            "id": "x", "model": "gpt-4o",
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{"id": "call_1", "type": "function",
                                    "function": {"name": "get_weather", "arguments": "{}"}}]
                },
                "finish_reason": "tool_calls"
            }],
            "usage": {"prompt_tokens": 20, "completion_tokens": 5}
        });
        let parsed = parse_response(&body).unwrap();
        assert_eq!(parsed.content, "", "null content must not panic");
        assert_eq!(
            parsed.tool_calls.as_ref().unwrap()[0]["function"]["name"],
            "get_weather"
        );
        assert_eq!(parsed.finish_reason.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn responses_without_choices_are_rejected() {
        let body = serde_json::json!({"id": "x", "model": "m", "choices": []});
        assert!(parse_response(&body).is_err());
    }

    #[test]
    fn raw_body_is_retained_for_faithful_passthrough() {
        let body = serde_json::json!({
            "id": "x", "model": "m",
            "choices": [{"message": {"content": "hi"}, "finish_reason": "stop"}],
            "system_fingerprint": "fp_abc"
        });
        let parsed = parse_response(&body).unwrap();
        // Clients depending on fields we do not model must still receive them.
        assert_eq!(parsed.raw.unwrap()["system_fingerprint"], "fp_abc");
    }

    #[test]
    fn stream_chunks_decode_content_deltas() {
        let chunk = parse_stream_chunk(r#"{"choices":[{"delta":{"content":"Hello"},"index":0}]}"#)
            .unwrap()
            .unwrap();
        assert_eq!(chunk.delta, "Hello");
        assert!(chunk.finish_reason.is_none());
    }

    #[test]
    fn done_sentinel_and_empty_payloads_yield_nothing() {
        assert!(parse_stream_chunk("[DONE]").unwrap().is_none());
        assert!(parse_stream_chunk("").unwrap().is_none());
    }

    #[test]
    fn malformed_chunks_are_skipped_rather_than_killing_the_stream() {
        // The client has already received tokens; dropping the connection loses them.
        assert!(parse_stream_chunk("{not json").unwrap().is_none());
        assert!(parse_stream_chunk("null").unwrap().is_none());
    }

    #[test]
    fn role_only_first_chunk_is_ignored() {
        // OpenAI opens every stream with a delta carrying only the role.
        assert!(
            parse_stream_chunk(r#"{"choices":[{"delta":{"role":"assistant"}}]}"#)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_streamed_tool_call_chunk_is_not_silently_dropped() {
        // Streamed function calling looks exactly like this on the wire: `content` is
        // absent from every one of these chunks, only `tool_calls` carries data. Before
        // the fix, this chunk was indistinguishable from the harmless role-only opener
        // above and was dropped the same way — the client's tool call simply never
        // arrived, no error raised anywhere.
        let chunk = parse_stream_chunk(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_abc123","type":"function","function":{"name":"get_weather","arguments":""}}]}}]}"#,
        )
        .unwrap()
        .expect("a tool-call delta must be kept, not treated as content-free");

        // The forwarding loop in routes/openai_compat.rs prefers `raw` verbatim over
        // reconstructing from `delta` *when the caller connected via the OpenAI-shaped
        // endpoint*, specifically so a shape this module doesn't model explicitly reaches
        // that client byte-for-byte. It also has to reconstruct correctly when the
        // caller connected via /v1/messages instead, which is what the structured
        // `tool_call` field below exists for.
        let raw = chunk
            .raw
            .clone()
            .expect("raw payload must be preserved for passthrough");
        assert!(raw.contains("tool_calls"));
        assert!(raw.contains("get_weather"));
        assert_eq!(chunk.source_shape, Some(WireShape::OpenAiCompatible));

        let tc = chunk
            .tool_call
            .expect("must carry a normalised ToolCallDelta too");
        assert_eq!(tc.index, 0);
        assert_eq!(tc.id.as_deref(), Some("call_abc123"));
        assert_eq!(tc.name.as_deref(), Some("get_weather"));
        assert_eq!(tc.arguments_fragment, "");
    }

    #[test]
    fn a_streamed_tool_call_argument_fragment_is_also_kept() {
        // Arguments arrive as a stream of partial JSON string fragments across many
        // chunks, each with an empty function.arguments except for that one fragment —
        // exactly the shape that looked content-free under the old check.
        let chunk = parse_stream_chunk(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"loc"}}]}}]}"#,
        )
        .unwrap()
        .expect("an argument-fragment chunk must be kept");
        assert!(chunk.raw.unwrap().contains("loc"));
    }

    #[test]
    fn final_chunk_usage_is_captured_for_billing() {
        let chunk = parse_stream_chunk(
            r#"{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":50}}"#,
        )
        .unwrap()
        .unwrap();
        let usage = chunk.usage.unwrap();
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.output_tokens, 50);
        assert!(!usage.estimated);
    }

    #[test]
    fn finish_reason_chunk_is_emitted() {
        let chunk = parse_stream_chunk(r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#)
            .unwrap()
            .unwrap();
        assert_eq!(chunk.finish_reason.as_deref(), Some("stop"));
        assert_eq!(chunk.delta, "");
    }

    #[test]
    fn auth_header_uses_bearer_scheme() {
        let headers = OpenAiProvider.auth_headers(&Credential::new("sk-test-key"));
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].0, "authorization");
        assert_eq!(headers[0].1, "Bearer sk-test-key");
    }

    #[test]
    fn adapter_metadata_is_correct() {
        let provider = OpenAiProvider;
        assert_eq!(provider.id(), "openai");
        assert_eq!(provider.default_base_url(), "https://api.openai.com/v1");
        assert_eq!(provider.chat_path("gpt-4o"), "/chat/completions");
        assert!(provider.supports("gpt-4o"));
        assert!(!provider.supports("claude-opus-4-5"));
    }

    // -----------------------------------------------------------------------------------
    // Canonical messages to the OpenAI family
    // -----------------------------------------------------------------------------------

    fn tool_loop_with_passengers() -> NormalizedRequest {
        let mut call =
            crate::types::canonical_tool_call("call_1", "read_file", "{\"path\":\"a.py\"}");
        // A Gemini thought signature from an earlier turn Gemini served.
        call["extra_content"] = serde_json::json!({"google": {"thought_signature": "EpYC"}});
        NormalizedRequest {
            messages: vec![
                Message::text(Role::System, "Be brief."),
                Message {
                    role: Role::User,
                    content: Some(Content::Parts(vec![
                        serde_json::json!({"type": "text", "text": "Look"}),
                        serde_json::json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AA"}}),
                        // Anthropic-native, from /v1/messages: no OpenAI equivalent.
                        serde_json::json!({"type": "document", "source": {"type": "file", "file_id": "file_1"}}),
                    ])),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                },
                Message {
                    role: Role::Assistant,
                    content: None,
                    name: None,
                    tool_calls: Some(serde_json::json!([call])),
                    tool_call_id: None,
                },
                Message {
                    role: Role::Tool,
                    content: Some(Content::Parts(vec![
                        serde_json::json!({"type": "text", "text": "here"}),
                        serde_json::json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,BB"}}),
                    ])),
                    name: None,
                    tool_calls: None,
                    tool_call_id: Some("call_1".into()),
                },
                Message::text(Role::User, "Fix it"),
            ],
            ..NormalizedRequest::simple("gpt-4o", "")
        }
    }

    #[test]
    fn canonical_messages_reach_openai_without_provider_native_passengers() {
        let body = build_body(&tool_loop_with_passengers(), "gpt-4o");
        assert_eq!(
            body["messages"],
            serde_json::json!([
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": [
                    {"type": "text", "text": "Look"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA"}}
                ]},
                {"role": "assistant", "tool_calls": [{"id": "call_1", "type": "function",
                    "function": {"name": "read_file", "arguments": "{\"path\":\"a.py\"}"}}]},
                // OpenAI accepts only text in a tool message: the image follows the run of
                // tool results as a user turn.
                {"role": "tool", "tool_call_id": "call_1", "content": [{"type": "text", "text": "here"}]},
                {"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:image/png;base64,BB"}}]},
                {"role": "user", "content": "Fix it"}
            ])
        );
    }

    #[test]
    fn stream_options_keep_the_clients_own_and_always_ask_for_usage() {
        let mut request = NormalizedRequest {
            stream: true,
            ..request()
        };
        request.extra.insert(
            "stream_options".into(),
            serde_json::json!({"include_usage": false, "include_obfuscation": false}),
        );
        let body = build_body(&request, "gpt-4o");
        assert_eq!(
            body["stream_options"],
            serde_json::json!({"include_usage": true, "include_obfuscation": false})
        );
        // On a request that is not streamed, OpenAI answers stream_options with a 400.
        request.stream = false;
        assert!(build_body(&request, "gpt-4o")
            .get("stream_options")
            .is_none());
    }

    #[test]
    fn response_tool_calls_are_brought_into_the_canonical_shape() {
        // An OpenAI-compatible provider that sends arguments as an object and no id.
        let body = serde_json::json!({
            "id": "x", "model": "m",
            "choices": [{"message": {"role": "assistant", "content": "",
                "tool_calls": [{"function": {"name": "f", "arguments": {"a": 1}}}]},
                "finish_reason": "stop"}]
        });
        let parsed = parse_response(&body).unwrap();
        assert_eq!(
            parsed.tool_calls,
            Some(serde_json::json!([{"id": "call_0", "type": "function",
                "function": {"name": "f", "arguments": "{\"a\":1}"}}]))
        );
        assert_eq!(parsed.finish_reason.as_deref(), Some("tool_calls"));
    }

    #[test]
    fn a_streamed_tool_call_keeps_googles_thought_signature() {
        let chunk = parse_stream_chunk(
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"c","type":"function","function":{"name":"f","arguments":""},"extra_content":{"google":{"thought_signature":"s"}}}]}}]}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            chunk.tool_call.unwrap().extra_content.unwrap()["google"]["thought_signature"],
            "s"
        );
    }

    /// `open_stream` against a real HTTP exchange on a loopback port: the time limits under
    /// test (A-016) live in reqwest and in the body stream, so nothing short of a socket
    /// exercises them.
    mod streaming_limits {
        use super::*;
        use crate::error::StreamLimit;
        use std::time::{Duration, Instant};

        /// What the fake upstream does with every request it receives.
        #[derive(Clone)]
        struct Script {
            /// Delay before the response headers are sent.
            headers_after: Duration,
            status: u16,
            /// SSE payloads, each sent `gap` after the one before it.
            events: Vec<String>,
            gap: Duration,
            /// After the last event, hold the connection open and send nothing more.
            stall: bool,
        }

        impl Script {
            /// A clean stream of `words` delta chunks, `gap` apart, then `[DONE]`.
            fn words(words: usize, gap: Duration) -> Script {
                let mut events: Vec<String> = (0..words)
                    .map(|i| {
                        serde_json::json!({"choices": [{"index": 0, "delta": {"content": format!("w{i} ")}}]})
                            .to_string()
                    })
                    .collect();
                events.push("[DONE]".to_string());
                Script {
                    headers_after: Duration::ZERO,
                    status: 200,
                    events,
                    gap,
                    stall: false,
                }
            }
        }

        /// Serve `script` on a loopback port; returns the chat completions URL.
        async fn fake_upstream(script: Script) -> String {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind a loopback port");
            let address = listener.local_addr().expect("bound address");
            let app = axum::Router::new().route(
                "/v1/chat/completions",
                axum::routing::post(move || {
                    let script = script.clone();
                    async move {
                        tokio::time::sleep(script.headers_after).await;
                        let body = async_stream::stream! {
                            for event in script.events {
                                tokio::time::sleep(script.gap).await;
                                yield Ok::<_, std::convert::Infallible>(
                                    axum::body::Bytes::from(format!("data: {event}\n\n")),
                                );
                            }
                            if script.stall {
                                std::future::pending::<()>().await;
                            }
                        };
                        axum::response::Response::builder()
                            .status(script.status)
                            .header("content-type", "text/event-stream")
                            .body(axum::body::Body::from_stream(body))
                            .expect("valid response")
                    }
                }),
            );
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            format!("http://{address}/v1/chat/completions")
        }

        /// Drain a stream into its text and every error it yielded, giving up after a
        /// handful of errors: before the fix a timed-out reqwest body failed again on every
        /// poll and never ended.
        async fn drain(mut stream: ChunkStream) -> (String, Vec<AegisError>) {
            let mut text = String::new();
            let mut errors = Vec::new();
            while let Some(item) = stream.next().await {
                match item {
                    Ok(chunk) => text.push_str(&chunk.delta),
                    Err(e) => errors.push(e),
                }
                if errors.len() >= 3 {
                    break;
                }
            }
            (text, errors)
        }

        /// The client production builds, with every provider timeout at one second: the
        /// client-wide default timeout is then one second too, so a stream that inherited
        /// it would be cut exactly like one given the provider timeout directly.
        fn production_client_with_one_second_timeouts() -> reqwest::Client {
            let mut config = crate::config::Config::for_tests();
            config.provider_timeout = Duration::from_secs(1);
            config.provider_timeout_reasoning = Duration::from_secs(1);
            crate::providers::build_http_client(&config).expect("client builds")
        }

        fn limits(response: Duration, idle: Duration, max: Duration) -> StreamTimeouts {
            StreamTimeouts {
                response,
                idle,
                max,
            }
        }

        async fn open(
            client: &reqwest::Client,
            url: &str,
            timeouts: StreamTimeouts,
        ) -> Result<ChunkStream> {
            open_stream(
                client,
                url,
                serde_json::json!({}),
                vec![],
                "openai",
                timeouts,
                parse_stream_chunk,
            )
            .await
        }

        fn limit_of(error: &AegisError) -> StreamLimit {
            match error {
                AegisError::StreamTimeout { limit, .. } => *limit,
                other => panic!("expected a stream timeout, got {other:?}"),
            }
        }

        #[tokio::test]
        async fn a016_a_stream_longer_than_the_provider_timeout_is_delivered_whole() {
            // Eight words a quarter of a second apart: two seconds of steady output against
            // a one-second provider timeout. Before the fix the whole-request reqwest timeout
            // cut this off mid-answer at one second.
            let url = fake_upstream(Script::words(8, Duration::from_millis(250))).await;
            let started = Instant::now();
            let stream = open(
                &production_client_with_one_second_timeouts(),
                &url,
                limits(
                    Duration::from_secs(1),
                    Duration::from_secs(1),
                    Duration::from_secs(30),
                ),
            )
            .await
            .expect("the stream opens");

            let (text, errors) = drain(stream).await;
            assert!(
                errors.is_empty(),
                "a steady stream must not be cut: {errors:?}"
            );
            assert_eq!(text, "w0 w1 w2 w3 w4 w5 w6 w7 ");
            assert!(started.elapsed() >= Duration::from_secs(2));
        }

        #[tokio::test]
        async fn a016_a_stalled_stream_ends_with_an_idle_timeout_error() {
            // Two words, then a connection that stays open and silent. The provider
            // timeout here is ten seconds, so only the idle limit can end this quickly.
            let mut script = Script::words(2, Duration::from_millis(50));
            script.events.pop(); // no [DONE]: the upstream stalls instead of finishing
            script.stall = true;
            let url = fake_upstream(script).await;
            let started = Instant::now();
            let stream = open(
                &reqwest::Client::new(),
                &url,
                limits(
                    Duration::from_secs(10),
                    Duration::from_millis(400),
                    Duration::from_secs(30),
                ),
            )
            .await
            .expect("the stream opens");

            let (text, errors) = drain(stream).await;
            assert_eq!(text, "w0 w1 ", "everything before the stall is delivered");
            assert_eq!(
                errors.len(),
                1,
                "one error, then the stream ends: {errors:?}"
            );
            assert_eq!(limit_of(&errors[0]), StreamLimit::Idle);
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "cut after the idle window, not at some later deadline: {:?}",
                started.elapsed()
            );
        }

        #[tokio::test]
        async fn a016_a_stream_is_cut_at_its_ceiling_even_while_data_flows() {
            let url = fake_upstream(Script::words(200, Duration::from_millis(50))).await;
            let started = Instant::now();
            let stream = open(
                &reqwest::Client::new(),
                &url,
                limits(
                    Duration::from_secs(5),
                    Duration::from_secs(5),
                    Duration::from_secs(1),
                ),
            )
            .await
            .expect("the stream opens");

            let (text, errors) = drain(stream).await;
            assert!(
                !text.is_empty(),
                "what arrived inside the ceiling is delivered"
            );
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(limit_of(&errors[0]), StreamLimit::MaxDuration);
            assert!(started.elapsed() < Duration::from_secs(5));
        }

        #[tokio::test]
        async fn a016_the_wait_for_response_headers_is_still_the_provider_timeout() {
            let mut script = Script::words(1, Duration::ZERO);
            script.headers_after = Duration::from_secs(10);
            let url = fake_upstream(script).await;
            let started = Instant::now();
            let result = open(
                &reqwest::Client::new(),
                &url,
                limits(
                    Duration::from_secs(1),
                    Duration::from_secs(60),
                    Duration::from_secs(900),
                ),
            )
            .await;

            assert!(
                matches!(result, Err(AegisError::ProviderTimeout(1))),
                "headers that never come are a provider timeout, retryable like any other"
            );
            assert!(started.elapsed() < Duration::from_secs(5));
        }

        #[tokio::test]
        async fn a016_an_error_status_with_a_stalled_body_still_fails_promptly() {
            // With no short whole-request timeout left, reading an error body needs its
            // own bound, or a provider that sends 500 and then hangs would hold the attempt
            // open until the stream's fifteen-minute ceiling.
            let mut script = Script::words(0, Duration::ZERO);
            script.events.clear();
            script.status = 500;
            script.stall = true;
            let url = fake_upstream(script).await;
            let started = Instant::now();
            let result = open(
                &reqwest::Client::new(),
                &url,
                limits(
                    Duration::from_secs(5),
                    Duration::from_millis(400),
                    Duration::from_secs(900),
                ),
            )
            .await;

            assert!(
                matches!(result, Err(AegisError::Provider { status: 500, .. })),
                "the provider's status still reaches the fallback chain"
            );
            assert!(started.elapsed() < Duration::from_secs(5));
        }
    }
}
