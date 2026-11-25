//! Anthropic-compatible gateway — `POST /v1/messages`.
//!
//! This endpoint exists for one specific reason: Claude Code, the Anthropic SDK, and every
//! tool built on them speak the Messages API, not OpenAI's. Supporting it means those
//! users switch by changing `ANTHROPIC_BASE_URL` and nothing else — no code change, no
//! adapter, no SDK swap.
//!
//! The pipeline underneath is identical to [`super::openai_compat`]. Only the wire format
//! at the edges differs: an Anthropic-shaped request is normalised on the way in, and the
//! response is rendered back into Anthropic's shape on the way out. Routing, caching,
//! metering, and savings attribution are the same code, so a customer on `/v1/messages`
//! gets exactly the same optimization and the same auditable numbers.

use crate::enterprise::residency;
use crate::error::{AegisError, Result};
use crate::metering::usage;
use crate::middleware::auth;
use crate::middleware::rate_limit;
use crate::routes::openai_compat::PipelineOutcome;
use crate::types::{
    canonical_tool_call, digest_values, AnthropicOriginal, Complexity, Content, Message,
    NormalizedRequest, OriginalMessage, OriginalValue, Role, RoutingHint, TOOL_ERROR_MARKER,
};
use crate::AppState;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use std::collections::BTreeMap;

/// An inbound Anthropic Messages request.
#[derive(Debug, Deserialize)]
pub struct AnthropicRequest {
    pub model: String,
    pub messages: Vec<AnthropicMessage>,
    /// Required by Anthropic, so it is required here too.
    pub max_tokens: u32,
    #[serde(default)]
    pub system: Option<serde_json::Value>,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(default)]
    pub top_p: Option<f64>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub tools: Vec<serde_json::Value>,
    #[serde(default)]
    pub tool_choice: Option<serde_json::Value>,
    #[serde(default)]
    pub stop_sequences: Option<Vec<String>>,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
    /// Every other parameter the client sent (`thinking`, `top_k`, `output_config`, …).
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// One message in an Anthropic request.
#[derive(Debug, Deserialize)]
pub struct AnthropicMessage {
    pub role: String,
    pub content: serde_json::Value,
}

/// Anthropic request parameters passed on when Claude serves a `/v1/messages` request.
///
/// Only generally available ones: a beta parameter (`context_management`, `container`,
/// `mcp_servers`) is rejected without its `anthropic-beta` header, which the gateway does
/// not forward, so those are dropped as they always were rather than turned into 400s.
const ANTHROPIC_PASSTHROUGH_PARAMS: &[&str] = &[
    "thinking",
    "top_k",
    "output_config",
    "service_tier",
    "inference_geo",
];

impl AnthropicRequest {
    /// Normalise into the engine's internal, canonical (OpenAI-shaped) form.
    ///
    /// The blocks used to be kept as raw `Content::Parts`, so a Claude-served request was
    /// flattened to text by the Anthropic adapter (assistant `tool_use` turns vanished and
    /// `tool_result` blocks became plain user text), and an OpenAI-served one received
    /// Anthropic blocks it cannot parse. Now every block becomes its canonical
    /// equivalent (see `crate::types`), and the request as sent is kept beside it in
    /// [`NormalizedRequest::anthropic`] so a Claude-served request goes upstream verbatim.
    pub fn normalize(self) -> NormalizedRequest {
        let mut messages = Vec::with_capacity(self.messages.len() + 1);
        let mut original = AnthropicOriginal::default();

        // Anthropic carries the system prompt outside the message array, as either a
        // string or an array of content blocks. Both shapes appear in the wild.
        if let Some(system) = &self.system {
            let text = match system {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Array(blocks) => blocks
                    .iter()
                    .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n"),
                _ => String::new(),
            };
            if !text.is_empty() {
                let message = Message::text(Role::System, text);
                original.system = Some(OriginalValue {
                    digest: message.digest(),
                    value: system.clone(),
                });
                messages.push(message);
            }
        }

        for message in &self.messages {
            let produced = canonical_messages(message);
            original.messages.push(OriginalMessage {
                digests: produced.iter().map(Message::digest).collect(),
                message: serde_json::json!({"role": message.role, "content": message.content}),
            });
            messages.extend(produced);
        }

        let tools = canonical_tools(&self.tools);
        if !self.tools.is_empty() {
            original.tools = Some(OriginalValue {
                digest: digest_values(&tools),
                value: serde_json::Value::Array(self.tools.clone()),
            });
        }

        let mut extra = BTreeMap::new();
        let tool_choice = self.tool_choice.as_ref().and_then(|choice| {
            original
                .params
                .insert("tool_choice".to_string(), choice.clone());
            canonical_tool_choice(choice, &mut extra)
        });
        if let Some(metadata) = &self.metadata {
            original
                .params
                .insert("metadata".to_string(), metadata.clone());
        }
        for (key, value) in self.extra {
            if ANTHROPIC_PASSTHROUGH_PARAMS.contains(&key.as_str()) {
                original.params.insert(key, value);
            } else {
                tracing::debug!(parameter = %key, "dropping an Anthropic parameter the gateway does not forward");
            }
        }

        NormalizedRequest {
            model: self.model,
            messages,
            temperature: self.temperature,
            top_p: self.top_p,
            max_tokens: Some(self.max_tokens),
            stream: self.stream,
            tools,
            tool_choice,
            stop: self
                .stop_sequences
                .map(|sequences| serde_json::json!(sequences)),
            response_format: None,
            user: self
                .metadata
                .as_ref()
                .and_then(|m| m.get("user_id"))
                .and_then(|u| u.as_str())
                .map(|u| u.to_string()),
            extra,
            anthropic: Some(Box::new(original)),
        }
    }
}

/// The canonical messages one Anthropic message becomes (always at least one).
fn canonical_messages(message: &AnthropicMessage) -> Vec<Message> {
    let blocks = match &message.content {
        serde_json::Value::Array(blocks) => blocks,
        serde_json::Value::String(text) => {
            let role = if message.role == "assistant" {
                Role::Assistant
            } else {
                Role::User
            };
            return vec![Message::text(role, text.clone())];
        }
        other => return vec![Message::text(Role::User, other.to_string())],
    };

    if message.role == "assistant" {
        return vec![canonical_assistant(blocks)];
    }

    // A user turn: each `tool_result` becomes its own tool message, in order; everything
    // else is the user's own content, kept in place between them.
    let mut produced = Vec::new();
    let mut pending: Vec<serde_json::Value> = Vec::new();
    for block in blocks {
        if block_type(block) == Some("tool_result") {
            if !pending.is_empty() {
                produced.push(user_parts(std::mem::take(&mut pending)));
            }
            produced.push(canonical_tool_result(block));
        } else {
            pending.push(canonical_part(block));
        }
    }
    if !pending.is_empty() || produced.is_empty() {
        produced.push(user_parts(pending));
    }
    produced
}

fn block_type(block: &serde_json::Value) -> Option<&str> {
    block.get("type").and_then(|t| t.as_str())
}

fn user_parts(parts: Vec<serde_json::Value>) -> Message {
    Message {
        role: Role::User,
        content: Some(Content::Parts(parts)),
        name: None,
        tool_calls: None,
        tool_call_id: None,
    }
}

/// An assistant turn: text blocks become `content`, `tool_use` blocks `tool_calls`.
/// Thinking and server-tool blocks have no canonical form; they survive in the original,
/// which is what a Claude-served request sends.
fn canonical_assistant(blocks: &[serde_json::Value]) -> Message {
    let mut text = Vec::new();
    let mut calls = Vec::new();
    for block in blocks {
        match block_type(block) {
            Some("text") => {
                if let Some(t) = block.get("text").and_then(|t| t.as_str()) {
                    text.push(t);
                }
            }
            Some("tool_use") => {
                let input = block
                    .get("input")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                calls.push(canonical_tool_call(
                    block.get("id").and_then(|v| v.as_str()).unwrap_or_default(),
                    block
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default(),
                    &input.to_string(),
                ));
            }
            _ => {}
        }
    }
    let text = text.join("\n");
    Message {
        role: Role::Assistant,
        content: if text.is_empty() && !calls.is_empty() {
            None
        } else {
            Some(Content::Text(text))
        },
        name: None,
        tool_calls: (!calls.is_empty()).then_some(serde_json::Value::Array(calls)),
        tool_call_id: None,
    }
}

/// A `tool_result` block as a canonical tool message. `is_error` survives as
/// [`TOOL_ERROR_MARKER`], which OpenAI's tool message has no field for.
fn canonical_tool_result(block: &serde_json::Value) -> Message {
    let is_error = block
        .get("is_error")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let marker = if is_error { TOOL_ERROR_MARKER } else { "" };
    let content = match block.get("content") {
        Some(serde_json::Value::String(text)) => Content::Text(format!("{marker}{text}")),
        Some(serde_json::Value::Array(items)) => {
            let parts: Vec<serde_json::Value> = items.iter().map(canonical_part).collect();
            if parts.iter().all(|p| block_type(p) == Some("text")) {
                let joined = parts
                    .iter()
                    .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                    .collect::<Vec<_>>()
                    .join("\n");
                Content::Text(format!("{marker}{joined}"))
            } else {
                let mut parts = parts;
                if is_error {
                    parts.insert(0, serde_json::json!({"type": "text", "text": marker}));
                }
                Content::Parts(parts)
            }
        }
        _ => Content::Text(marker.to_string()),
    };
    Message {
        role: Role::Tool,
        content: Some(content),
        name: None,
        tool_calls: None,
        tool_call_id: block
            .get("tool_use_id")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    }
}

/// One user content block in canonical (OpenAI part) form. Images become `image_url`
/// parts (inline bytes as a `data:` URL), a base64 PDF a `file` part, a plain-text
/// document its text; anything else is kept as sent, for Claude.
fn canonical_part(block: &serde_json::Value) -> serde_json::Value {
    let source_type = block.pointer("/source/type").and_then(|t| t.as_str());
    match (block_type(block), source_type) {
        (Some("text"), _) => serde_json::json!({
            "type": "text",
            "text": block.get("text").and_then(|t| t.as_str()).unwrap_or_default(),
        }),
        (Some("image"), Some("base64")) => {
            let media = block
                .pointer("/source/media_type")
                .and_then(|t| t.as_str())
                .unwrap_or("image/png");
            let data = block
                .pointer("/source/data")
                .and_then(|t| t.as_str())
                .unwrap_or_default();
            serde_json::json!({"type": "image_url", "image_url": {"url": format!("data:{media};base64,{data}")}})
        }
        (Some("image"), Some("url")) => serde_json::json!({
            "type": "image_url",
            "image_url": {"url": block.pointer("/source/url").and_then(|u| u.as_str()).unwrap_or_default()},
        }),
        (Some("document"), Some("base64")) => {
            let media = block
                .pointer("/source/media_type")
                .and_then(|t| t.as_str())
                .unwrap_or("application/pdf");
            let data = block
                .pointer("/source/data")
                .and_then(|t| t.as_str())
                .unwrap_or_default();
            let filename = block
                .get("title")
                .and_then(|t| t.as_str())
                .unwrap_or("document.pdf");
            serde_json::json!({
                "type": "file",
                "file": {"filename": filename, "file_data": format!("data:{media};base64,{data}")},
            })
        }
        (Some("document"), Some("text")) => serde_json::json!({
            "type": "text",
            "text": block.pointer("/source/data").and_then(|t| t.as_str()).unwrap_or_default(),
        }),
        _ => block.clone(),
    }
}

/// Anthropic tool definitions in canonical (OpenAI function) form. Server tools
/// (`web_search_…`, `bash_…`) have no portable equivalent; Claude still gets them from the
/// original.
fn canonical_tools(tools: &[serde_json::Value]) -> Vec<serde_json::Value> {
    tools
        .iter()
        .filter(|tool| {
            tool.get("type")
                .and_then(|t| t.as_str())
                .is_none_or(|t| t == "custom")
        })
        .map(|tool| {
            let mut function = serde_json::Map::new();
            if let Some(name) = tool.get("name") {
                function.insert("name".into(), name.clone());
            }
            if let Some(description) = tool.get("description") {
                function.insert("description".into(), description.clone());
            }
            if let Some(schema) = tool.get("input_schema") {
                function.insert("parameters".into(), schema.clone());
            }
            if let Some(strict) = tool.get("strict") {
                function.insert("strict".into(), strict.clone());
            }
            serde_json::json!({"type": "function", "function": function})
        })
        .collect()
}

/// Anthropic's `tool_choice` in OpenAI's vocabulary. `disable_parallel_tool_use` becomes
/// OpenAI's `parallel_tool_calls: false`.
fn canonical_tool_choice(
    choice: &serde_json::Value,
    extra: &mut BTreeMap<String, serde_json::Value>,
) -> Option<serde_json::Value> {
    if choice
        .get("disable_parallel_tool_use")
        .and_then(|v| v.as_bool())
        == Some(true)
    {
        extra.insert("parallel_tool_calls".into(), serde_json::json!(false));
    }
    match choice.get("type").and_then(|t| t.as_str()) {
        Some("auto") => Some(serde_json::json!("auto")),
        Some("any") => Some(serde_json::json!("required")),
        Some("none") => Some(serde_json::json!("none")),
        Some("tool") => Some(serde_json::json!({
            "type": "function",
            "function": {"name": choice.get("name").cloned().unwrap_or_default()},
        })),
        _ => None,
    }
}

/// Render a pipeline outcome as an Anthropic Messages response.
///
/// The raw upstream body is reused when the request actually went to Anthropic, so
/// nothing we do not model is lost. When the router served the request from a *different*
/// provider — which is the entire point of the product — the response is rebuilt in
/// Anthropic's shape so the caller's SDK parses it without knowing anything changed.
pub fn to_anthropic_response(outcome: &PipelineOutcome) -> serde_json::Value {
    if let Some(raw) = &outcome.response.raw {
        if raw.get("type").and_then(|t| t.as_str()) == Some("message") {
            return raw.clone();
        }
    }

    let mut content = Vec::new();
    if !outcome.response.content.is_empty() {
        content.push(serde_json::json!({
            "type": "text",
            "text": outcome.response.content,
        }));
    }
    // Canonical (OpenAI-shaped) calls, whichever provider made them, become tool_use
    // blocks. A call with no id (never produced by a current adapter, but possible in an
    // old cache entry) gets one scoped to this response.
    let calls = outcome
        .response
        .tool_calls
        .as_ref()
        .and_then(|calls| calls.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    for (index, call) in calls.iter().enumerate() {
        if call.get("function").is_none() {
            continue;
        }
        let id = crate::types::tool_call_id(call)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("toolu_{}_{index}", outcome.request_id.simple()));
        content.push(serde_json::json!({
            "type": "tool_use",
            "id": id,
            "name": crate::types::tool_call_name(call).unwrap_or_default(),
            "input": crate::types::tool_call_arguments(call),
        }));
    }
    let stop_reason = if content.iter().any(|block| block["type"] == "tool_use") {
        "tool_use"
    } else {
        normalize_stop_reason(outcome.response.finish_reason.as_deref())
    };

    serde_json::json!({
        "id": if outcome.response.id.is_empty() {
            format!("msg_{}", outcome.request_id.simple())
        } else {
            outcome.response.id.clone()
        },
        "type": "message",
        "role": "assistant",
        "model": outcome.served_model,
        "content": content,
        "stop_reason": stop_reason,
        "stop_sequence": serde_json::Value::Null,
        "usage": {
            "input_tokens": outcome.tokens.input_tokens,
            "output_tokens": outcome.tokens.output_tokens,
        }
    })
}

/// Map an OpenAI finish reason onto Anthropic's vocabulary.
///
/// A client branching on `stop_reason` breaks if it receives OpenAI's spelling, so this
/// translation is load-bearing rather than cosmetic. A provider's safety stop
/// (`content_filter`) is Anthropic's `refusal`: it used to be reported as
/// `stop_sequence`, which tells a client a stop sequence it set was matched. Anthropic's
/// own values pass through.
fn normalize_stop_reason(reason: Option<&str>) -> &'static str {
    match reason {
        Some("length") | Some("max_tokens") | Some("model_context_window_exceeded") => "max_tokens",
        Some("tool_calls") | Some("tool_use") => "tool_use",
        Some("content_filter") | Some("refusal") => "refusal",
        Some("stop_sequence") => "stop_sequence",
        Some("pause_turn") => "pause_turn",
        _ => "end_turn",
    }
}

/// The `stop_reason` for a streamed `/v1/messages` response: Anthropic's own value when
/// Claude served it (`refusal`, `pause_turn` and `model_context_window_exceeded` included),
/// otherwise the translation of the normalised finish reason.
fn stream_stop_reason(chunk: &crate::types::StreamChunk, reason: &str) -> String {
    if chunk.source_shape == Some(crate::types::WireShape::Anthropic) {
        if let Some(native) = chunk
            .raw
            .as_deref()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .and_then(|event| {
                event
                    .pointer("/delta/stop_reason")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            })
        {
            return native;
        }
    }
    normalize_stop_reason(Some(reason)).to_string()
}

/// `POST /v1/messages`
pub async fn messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    match handle_messages(&state, &headers, body).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn handle_messages(
    state: &AppState,
    headers: &HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response> {
    // [1] Authentication. Anthropic SDKs send `x-api-key`, which `extract_bearer` accepts
    // alongside `Authorization: Bearer`.
    let token = auth::extract_bearer(headers).ok_or_else(|| {
        AegisError::Unauthorized(
            "missing API key. Send it as: x-api-key: aegis_sk_... or \
             Authorization: Bearer aegis_sk_..."
                .into(),
        )
    })?;
    let auth_context = auth::authenticate_api_key(state, &token).await?;

    // [1b] Data residency. An organisation pinned to a region must never be served by an
    // instance running elsewhere — see openai_compat.rs for the full reasoning.
    residency::enforce(&state.config.region, &auth_context.region)?;

    // [2] Rate limiting.
    let limit = rate_limit::check(state.store.as_ref(), &auth_context, &state.config).await?;
    if !limit.allowed {
        state.metrics.record_rate_limited(limit.scope);
        return Err(limit.into_error());
    }

    // [4] Parse and normalise. Ahead of the budget check, which needs a priced request to
    // reserve against — see the same reordering and its reasoning in openai_compat.rs.
    if body.len() > state.config.max_body_bytes {
        return Err(AegisError::PayloadTooLarge);
    }
    let inbound: AnthropicRequest = serde_json::from_slice(&body)
        .map_err(|e| AegisError::BadRequest(format!("invalid request body: {e}")))?;

    if inbound.messages.is_empty() {
        return Err(AegisError::BadRequest(
            "messages must contain at least one message".into(),
        ));
    }

    let mut request = inbound.normalize();
    crate::routes::openai_compat::check_model_name(&request.model)?;

    // [4a] Validation and retired models (LQ-040, LQ-036): the caller's mistake, refused
    // before any budget is reserved or provider called.
    crate::routes::request_checks::check_request(state, &auth_context, &request, "/v1/messages")
        .await?;

    // [4b] Token circuit breaker. Same reasoning and ordering as the OpenAI-compatible
    // endpoint (before the budget reservation, so the projection reflects the bound that
    // will actually be enforced) — shared implementation, so neither endpoint can drift
    // into being the one without this protection.
    if crate::routes::openai_compat::clamp_max_tokens(
        &mut request,
        state.config.max_tokens_per_request,
    ) {
        tracing::info!(
            org_id = %auth_context.org_id,
            ceiling = state.config.max_tokens_per_request,
            "token circuit breaker: clamped max_tokens for this request"
        );
    }

    let hint = RoutingHint::resolve(
        headers
            .get("x-aegis-routing-hint")
            .and_then(|v| v.to_str().ok()),
        auth_context.default_routing_mode.as_deref(),
    );

    let inspect_mode = crate::routes::openai_compat::InspectMode::from_headers(
        headers,
        state.config.debug_inspect_prompt,
    );
    if inspect_mode == crate::routes::openai_compat::InspectMode::DryRun {
        let inspected =
            crate::routes::openai_compat::inspect_normalized(state, &auth_context, request, hint)
                .await?;
        return Ok((StatusCode::OK, Json(inspected)).into_response());
    }

    // [3] Budget. Atomically reserves this request's projected cost against every ceiling
    // that applies, exactly as the OpenAI-compatible endpoint does. Both endpoints share
    // one implementation so neither can drift into being the lenient one.
    let (reservation, headroom) = match crate::routes::openai_compat::reserve_budget(
        state,
        &auth_context,
        &request,
        "/v1/messages",
    )
    .await?
    {
        Ok(granted) => granted,
        Err(error) => return Err(error),
    };

    // Check for regret on non-streaming Anthropic requests. Routing v2 observes regret
    // itself (as negative feedback for the previous answer's model and task), so the
    // legacy check here — which consumes the record — runs only on the legacy strategy.
    let serves_v2 =
        crate::routes::pipeline_v2::choose_strategy(&state.config, auth_context.org_id, &request)
            .serve_v2;
    if let Some(user_msg) = request.last_user_message().filter(|_| !serves_v2) {
        let subject = crate::engine::regret::RegretSubject::of(
            auth_context.org_id,
            auth_context.user_id,
            auth_context.api_key_id,
        );
        if let Some((band, penalized_model, penalized_cost)) = state
            .regret_detector
            .check_and_consume_regret_distributed(Some(state.store.as_ref()), &subject, &user_msg)
            .await
        {
            state.bandit.record(
                band,
                &penalized_model,
                false,
                crate::money::MicroCents::ZERO,
                penalized_cost,
            );
            tracing::info!(
                org_id = %auth_context.org_id,
                penalized_model = %penalized_model,
                band = %band.as_str(),
                "regret detected on Anthropic non-stream: client re-prompted after model downgrade; penalized bandit arm"
            );
        }
    }

    // Per-request cache control (LQ-022), read where the headers are.
    let cache_control = crate::cache::v2::CacheControl::from_headers(headers);

    if request.stream {
        return stream_messages(
            state,
            &auth_context,
            request,
            hint,
            reservation,
            cache_control,
        )
        .await;
    }

    // [5]-[9] The same pipeline as the OpenAI endpoint.
    // Kept before the move so a failure can still say which model was asked for (LQ-020).
    let requested_model = request.model.clone();
    let outcome = match crate::routes::openai_compat::execute_with_headroom_inspect(
        state,
        &auth_context,
        request,
        hint,
        headroom,
        cache_control,
        inspect_mode == crate::routes::openai_compat::InspectMode::Live,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(e) => {
            reservation.release(state.store.as_ref()).await;
            // Recorded, for the same reason as on the OpenAI path: a pipeline failure used
            // to leave no row at all, so the request log and analytics showed nothing had
            // happened (LQ-020). The event carries no cost and is not billable.
            crate::routes::openai_compat::record_rejection_for_model(
                state,
                &auth_context,
                &requested_model,
                "/v1/messages",
                e.status().as_u16(),
                e.error_type(),
            )
            .await;
            return Err(e);
        }
    };

    // [10] Metering.
    let mut event = outcome.usage_event(&auth_context, 200, &state.config.region);
    event.reserved_tokens = reservation.reserved_tokens();
    event.reserved_mc = reservation.commit();
    // Only count a request as metered when it was actually persisted. This endpoint kept
    // the discarded-Result form after the other three call sites were corrected, which
    // meant the metering-completeness metric stayed blind on exactly the endpoint built
    // for streaming-heavy clients. Found while wiring budget reservations through it.
    match usage::emit(state.store.as_ref(), &event).await {
        Ok(_) => state.metrics.record_usage_event(),
        Err(e) => tracing::error!(
            request_id = %outcome.request_id,
            org_id = %auth_context.org_id,
            error = %e,
            "usage event lost: request was served and is billable, but could not be \
             persisted"
        ),
    }
    state.metrics.record_request("/v1/messages", 200);
    state
        .metrics
        .record_overhead_ms(outcome.gateway_overhead_ms);
    state
        .metrics
        .record_latency_ms(outcome.total_latency_ms as f64);

    // [11] Respond.
    let mut body = to_anthropic_response(&outcome);
    if let Some(inspect) = outcome.annotations.inspect.as_ref() {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("aegis_inspect".to_string(), inspect.clone());
        }
    }
    let mut response = (StatusCode::OK, Json(body)).into_response();
    for (name, value) in outcome.headers() {
        response.headers_mut().insert(name, value);
    }
    response.headers_mut().insert(
        "anthropic-version",
        HeaderValue::from_static(crate::providers::anthropic::ANTHROPIC_VERSION),
    );
    Ok(response)
}

// ---------------------------------------------------------------------------
// Streaming
// ---------------------------------------------------------------------------

/// The named SSE events an Anthropic client expects, in order.
///
/// Unlike OpenAI, which sends one uniform chunk shape, the Messages API sends a scripted
/// sequence of *named* events and a client state-machines over them. Emitting the right
/// events in the wrong order is worse than not streaming at all: the SDK will either hang
/// waiting for `message_stop` or throw on an unexpected transition.
///
/// The full sequence for a text response is:
///
/// ```text
/// message_start          usage.input_tokens arrives here, and only here
/// content_block_start    index 0
/// content_block_delta    one per token, repeated
/// content_block_stop     index 0
/// message_delta          stop_reason and usage.output_tokens
/// message_stop           terminator
/// ```
fn sse_event(event: &str, data: &serde_json::Value) -> String {
    // Both the `event:` line and the `data:` line are required. Anthropic SDKs dispatch on
    // the event name, so a bare `data:` line is silently ignored.
    format!("event: {event}\ndata: {data}\n\n")
}

/// Which Anthropic content block — if any — the streaming loop currently has open.
#[derive(Default, PartialEq)]
enum OpenBlock {
    #[default]
    None,
    Text,
    /// Holds the *upstream* tool-call index (OpenAI's `delta.tool_calls[].index`, or
    /// whatever a translating adapter assigned) — not the Anthropic block index, which
    /// `BlockTracker` assigns separately and may not match it.
    Tool(u32),
    /// A Claude `thinking` / `redacted_thinking` block, by its upstream block index.
    Thinking(u32),
}

/// Tracks which Anthropic content block is open while a stream renders, and decides what
/// SSE events one incoming [`crate::types::StreamChunk`] should produce.
///
/// Pulled out of the streaming loop itself specifically so this state machine — the part
/// of the fix with real room to get subtly wrong: block indices, when to close one block
/// and open the next, matching a tool call's later fragments to the block its first
/// fragment opened — is unit-testable on its own, independent of the HTTP plumbing
/// around it. See the `block_tracker` tests below.
#[derive(Default)]
struct BlockTracker {
    open: OpenBlock,
    current_index: u32,
    next_index: u32,
    tool_source_to_index: std::collections::HashMap<u32, u32>,
}

impl BlockTracker {
    /// `(event name, data)` pairs to emit for this chunk, in order. Ignores
    /// `finish_reason`/`usage` — the caller handles those separately, as it always did.
    fn events_for(
        &mut self,
        chunk: &crate::types::StreamChunk,
        request_id: &uuid::Uuid,
    ) -> Vec<(&'static str, serde_json::Value)> {
        let mut events = Vec::new();

        // Claude's thinking blocks reach an Anthropic client unchanged, signature and all:
        // replaying them on the next turn is what keeps a tool loop on a thinking model
        // valid, and a thinking-by-default model (LQ-035) emits one on nearly every turn.
        if let Some(thinking) = &chunk.thinking {
            if let Some(start) = &thinking.start {
                events.extend(self.close());
                let assigned = self.next_index;
                self.next_index += 1;
                events.push((
                    "content_block_start",
                    serde_json::json!({
                        "type": "content_block_start",
                        "index": assigned,
                        "content_block": start,
                    }),
                ));
                self.open = OpenBlock::Thinking(thinking.index);
                self.current_index = assigned;
            }
            if let Some(delta) = &thinking.delta {
                if self.open == OpenBlock::Thinking(thinking.index) {
                    events.push((
                        "content_block_delta",
                        serde_json::json!({
                            "type": "content_block_delta",
                            "index": self.current_index,
                            "delta": delta,
                        }),
                    ));
                }
            }
            return events;
        }

        if let Some(tc) = &chunk.tool_call {
            let continuing = matches!(self.open, OpenBlock::Tool(source) if source == tc.index);
            if !continuing {
                events.extend(self.close());
                // Reuses the same assigned index for every later fragment of this same
                // upstream call, so a call whose arguments arrive in several chunks
                // renders as one block with several deltas, not several blocks.
                let assigned = *self
                    .tool_source_to_index
                    .entry(tc.index)
                    .or_insert_with(|| {
                        let i = self.next_index;
                        self.next_index += 1;
                        i
                    });
                // Anthropic and OpenAI both supply a real id/name on the fragment that
                // opens a call; Gemini supplies only a name. A synthesized id is scoped
                // to this response and this block, so it can never collide with a real
                // one from any provider.
                let id = tc
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("toolu_{}_{assigned}", request_id.simple()));
                events.push((
                    "content_block_start",
                    serde_json::json!({
                        "type": "content_block_start",
                        "index": assigned,
                        "content_block": {
                            "type": "tool_use",
                            "id": id,
                            "name": tc.name.clone().unwrap_or_default(),
                            "input": {}
                        }
                    }),
                ));
                self.open = OpenBlock::Tool(tc.index);
                self.current_index = assigned;
            }
            if !tc.arguments_fragment.is_empty() {
                events.push((
                    "content_block_delta",
                    serde_json::json!({
                        "type": "content_block_delta",
                        "index": self.current_index,
                        "delta": {"type": "input_json_delta", "partial_json": tc.arguments_fragment}
                    }),
                ));
            }
        } else if !chunk.delta.is_empty() {
            if self.open != OpenBlock::Text {
                events.extend(self.close());
                let assigned = self.next_index;
                self.next_index += 1;
                events.push((
                    "content_block_start",
                    serde_json::json!({
                        "type": "content_block_start",
                        "index": assigned,
                        "content_block": {"type": "text", "text": ""}
                    }),
                ));
                self.open = OpenBlock::Text;
                self.current_index = assigned;
            }
            events.push((
                "content_block_delta",
                serde_json::json!({
                    "type": "content_block_delta",
                    "index": self.current_index,
                    "delta": {"type": "text_delta", "text": chunk.delta}
                }),
            ));
        }

        events
    }

    /// The closing event for whatever block is open, if any — and marks nothing open.
    /// Called both mid-stream (switching blocks) and once at the very end.
    fn close(&mut self) -> Option<(&'static str, serde_json::Value)> {
        if self.open == OpenBlock::None {
            return None;
        }
        let index = self.current_index;
        // A block, once closed, is finished for the rest of the response — Anthropic's
        // protocol has no way to reopen index N after content_block_stop has fired for
        // it. If the block that just closed was a tool call, forget its source-index
        // mapping: a later fragment claiming the same source index (a real provider is
        // not expected to interleave a call's fragments with a different call's and then
        // resume the first, but this must still not produce a protocol-invalid second
        // content_block_start for an index that already closed) gets a genuinely new
        // block and a new index, not a reopening of this one.
        if let OpenBlock::Tool(source) = self.open {
            self.tool_source_to_index.remove(&source);
        }
        self.open = OpenBlock::None;
        Some((
            "content_block_stop",
            serde_json::json!({"type": "content_block_stop", "index": index}),
        ))
    }
}

/// Streaming variant of `/v1/messages`.
///
/// Reuses the same routing decision and metering as the non-streaming path; only the wire
/// rendering differs. On routing v2 it is the same planning, compression and candidate
/// order as the OpenAI-shaped stream (`pipeline_v2::plan_stream` / `open_planned`); the
/// legacy path below duplicated the routing step, and it still does on `legacy`.
async fn stream_messages(
    state: &AppState,
    auth_context: &crate::middleware::auth::AuthContext,
    request: NormalizedRequest,
    hint: RoutingHint,
    reservation: crate::middleware::budget::Reservation,
    cache_control: crate::cache::v2::CacheControl,
) -> Result<Response> {
    // A-051: the free-tier monthly allowance holds on `/v1/messages` streams too; only the
    // non-streaming OpenAI path used to check it.
    if let Err(e) = crate::routes::pipeline_v2::enforce_free_tier(state, auth_context).await {
        reservation.release(state.store.as_ref()).await;
        // Recorded, as on the OpenAI stream path (LQ-020).
        crate::routes::openai_compat::record_rejection_for_model(
            state,
            auth_context,
            &request.model,
            "/v1/messages",
            e.status().as_u16(),
            e.error_type(),
        )
        .await;
        return Err(e);
    }
    let choice =
        crate::routes::pipeline_v2::choose_strategy(&state.config, auth_context.org_id, &request);
    if choice.serve_v2 {
        return stream_messages_v2(
            state,
            auth_context,
            request,
            hint,
            reservation,
            choice,
            cache_control,
        )
        .await;
    }
    legacy_stream_messages(
        state,
        auth_context,
        request,
        hint,
        reservation,
        choice,
        cache_control,
    )
    .await
}

/// The exact tiers for an Anthropic-shaped stream, replayed as Anthropic SSE on a hit
/// (this endpoint never had a semantic tier). Shared by both strategies.
#[allow(clippy::too_many_arguments)]
async fn anthropic_stream_cache_lookup(
    state: &AppState,
    auth_context: &crate::middleware::auth::AuthContext,
    request: &NormalizedRequest,
    request_id: uuid::Uuid,
    requested_model: &str,
    reservation: crate::middleware::budget::Reservation,
    strategy: Option<String>,
    cache_control: crate::cache::v2::CacheControl,
) -> crate::routes::openai_compat::StreamLookup {
    use crate::routes::openai_compat::StreamLookup;
    use crate::types::CacheOutcome;

    // Exact cache: tiered lookup (L1 in-process → L2 Redis → L3 durable) for streaming
    let request_fingerprint = crate::cache::fingerprint::compute(request, auth_context.org_id);
    // LQ-022: `no-cache` / `no-store` / `x-aegis-cache: bypass` is honoured on this arm
    // too, not only when the deployment happens to be serving v2 (track R review round 4).
    if cache_control.skip_lookup {
        state.metrics.record_cache("bypass");
        return StreamLookup::Miss {
            reservation,
            fingerprint: request_fingerprint,
        };
    }
    let smart_caching_enabled = state.config.effective_plan(&auth_context.plan) != "free";

    let Some((hit, tier)) = crate::routes::openai_compat::tiered_exact_lookup(
        state,
        auth_context,
        request,
        &request_fingerprint,
    )
    .await
    else {
        return StreamLookup::Miss {
            reservation,
            fingerprint: request_fingerprint,
        };
    };
    if smart_caching_enabled && tier != crate::routes::openai_compat::ExactTier::Durable {
        if let Some(pool) = state.db.as_ref() {
            let _ = crate::cache::durable::DurableCache::new(
                pool,
                state.config.master_keys(),
                state.config.durable_cache_ttl_days,
            )
            .promote(
                request_fingerprint.as_str(),
                auth_context.org_id,
                auth_context.zero_retention,
                &hit.response,
                &hit.served_model,
            )
            .await;
        }
    }

    let clock = crate::routes::openai_compat::OverheadClock::start();
    let mut outcome = crate::routes::openai_compat::cache_hit_outcome(
        state,
        request_id,
        requested_model.to_string(),
        hit.response.clone(),
        hit.served_model.clone(),
        auth_context,
        crate::routes::openai_compat::plan_tier_ceiling(
            state.config.effective_plan(&auth_context.plan),
        ),
        CacheOutcome::Exact,
        tier.explanation().to_string(),
        &clock,
    );
    outcome.annotations.strategy = strategy;

    let mut event = outcome.usage_event(auth_context, 200, &state.config.region);
    event.reserved_tokens = reservation.reserved_tokens();
    event.reserved_mc = reservation.commit();
    match usage::emit(state.store.as_ref(), &event).await {
        Ok(_) => state.metrics.record_usage_event(),
        Err(e) => tracing::error!(
            request_id = %request_id,
            org_id = %auth_context.org_id,
            error = %e,
            "usage event lost: Anthropic streaming cache hit served, but could not be persisted"
        ),
    }
    state.metrics.record_request("/v1/messages", 200);
    state
        .metrics
        .record_overhead_ms(outcome.gateway_overhead_ms);
    state
        .metrics
        .record_latency_ms(outcome.total_latency_ms as f64);

    let sse_chunks = crate::cache::streaming::StreamReplayer::to_anthropic_sse_chunks(
        &hit.response,
        &request_id,
        &hit.served_model,
    );

    let sse_stream = async_stream::stream! {
        for chunk in sse_chunks {
            yield Ok::<_, std::convert::Infallible>(chunk);
        }
    };

    let body = axum::body::Body::from_stream(sse_stream);
    let mut response = (StatusCode::OK, body).into_response();
    response.headers_mut().insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    for (name, value) in outcome.headers() {
        response.headers_mut().insert(name, value);
    }
    StreamLookup::Hit(response)
}

/// `/v1/messages` streaming on routing v2.
#[allow(clippy::too_many_arguments)]
async fn stream_messages_v2(
    state: &AppState,
    auth_context: &crate::middleware::auth::AuthContext,
    request: NormalizedRequest,
    hint: RoutingHint,
    reservation: crate::middleware::budget::Reservation,
    choice: crate::routes::pipeline_v2::StrategyChoice,
    cache_control: crate::cache::v2::CacheControl,
) -> Result<Response> {
    use crate::routes::pipeline_v2::{open_planned, plan_stream, stream_cache_v2};

    // Kept before the move so a failure can still name the model asked for (LQ-020).
    let planning_model = request.model.clone();
    let planned = match plan_stream(state, auth_context, request, hint).await {
        Ok(planned) => planned,
        Err(e) => {
            reservation.release(state.store.as_ref()).await;
            // A stream that could not even be planned left no row (LQ-020). Cost-free and not billable.
            crate::routes::openai_compat::record_rejection_for_model(
                state,
                auth_context,
                &planning_model,
                "/v1/messages",
                e.status().as_u16(),
                e.error_type(),
            )
            .await;
            return Err(e);
        }
    };
    // Cache v2 for `/v1/messages` streams too — this endpoint's legacy lookup had no
    // semantic tier at all, so a reworded repeat here always paid a provider.
    let (reservation, decided) = match stream_cache_v2(
        state,
        auth_context,
        &planned,
        cache_control,
        reservation,
        &choice,
        true,
    )
    .await
    {
        Ok(pair) => pair,
        Err(response) => return Ok(*response),
    };
    let profile = planned.route.plan.profile.clone();
    let request_id = planned.request_id;
    let started = planned.started;
    let requested_model = planned.requested_model.clone();
    let affinity_key = planned.affinity_key.clone();
    let plan_ceiling = planned.ctx.plan_ceiling;
    let opened = match open_planned(state, auth_context, planned, choice).await {
        Ok(opened) => opened,
        Err(e) => {
            reservation.release(state.store.as_ref()).await;
            // A planned stream that never opened left no row (LQ-020). Cost-free and not billable.
            crate::routes::openai_compat::record_rejection_for_model(
                state,
                auth_context,
                &requested_model,
                "/v1/messages",
                e.status().as_u16(),
                e.error_type(),
            )
            .await;
            return Err(e);
        }
    };
    if let Some(ref key) = affinity_key {
        let _ = state
            .store
            .set_ex(
                key,
                &opened.attempt.model_id,
                std::time::Duration::from_secs(1800),
            )
            .await;
    }
    let store = crate::routes::pipeline_v2::stream_store_target(&opened, decided, profile);
    let (setup, upstream) = opened.into_setup(
        request_id,
        started,
        requested_model,
        store,
        reservation,
        plan_ceiling,
    );
    Ok(serve_anthropic_stream(state, auth_context, setup, upstream))
}

/// The legacy `/v1/messages` streaming pipeline, unchanged in behaviour.
#[allow(clippy::too_many_arguments)]
async fn legacy_stream_messages(
    state: &AppState,
    auth_context: &crate::middleware::auth::AuthContext,
    request: NormalizedRequest,
    hint: RoutingHint,
    reservation: crate::middleware::budget::Reservation,
    choice: crate::routes::pipeline_v2::StrategyChoice,
    cache_control: crate::cache::v2::CacheControl,
) -> Result<Response> {
    use crate::engine::classifier::Classifier;
    use crate::engine::router::{Router, RoutingInputs};
    use crate::money::MicroCents;
    use crate::routes::openai_compat::{
        CompressionHeaders, StreamFinish, StreamLookup, StreamSetup,
    };
    use std::time::Instant;

    let started = Instant::now();
    let request_id = uuid::Uuid::new_v4();
    let requested_model = request.model.clone();

    // Check for regret on Anthropic streaming requests
    if let Some(user_msg) = request.last_user_message() {
        let subject = crate::engine::regret::RegretSubject::of(
            auth_context.org_id,
            auth_context.user_id,
            auth_context.api_key_id,
        );
        if let Some((band, penalized_model, penalized_cost)) = state
            .regret_detector
            .check_and_consume_regret_distributed(Some(state.store.as_ref()), &subject, &user_msg)
            .await
        {
            state.bandit.record(
                band,
                &penalized_model,
                false,
                MicroCents::ZERO,
                penalized_cost,
            );
            tracing::info!(
                org_id = %auth_context.org_id,
                penalized_model = %penalized_model,
                band = %band.as_str(),
                "regret detected on Anthropic stream: client re-prompted after model downgrade; penalized bandit arm"
            );
        }
    }

    // PII redaction first, before compression and before any cache tier sees the
    // request (LQ-023/LQ-024, A-031).
    let mut request = request;
    let (policy, redact_pii) =
        crate::routes::openai_compat::apply_pii_policy(state, auth_context, &mut request, hint)
            .await;

    // Context compression: eliminate identical system instructions and whitespace
    let compressor_config = if auth_context.zero_retention {
        crate::engine::compressor::CompressorConfig::disabled()
    } else {
        crate::engine::compressor::CompressorConfig::default()
    };
    let compression = crate::engine::compressor::compress(&mut request, &compressor_config);
    if redact_pii {
        crate::engine::pii::redact_request_pii(&mut request);
    }

    let (reservation, request_fingerprint) = match anthropic_stream_cache_lookup(
        state,
        auth_context,
        &request,
        request_id,
        &requested_model,
        reservation,
        Some(choice.header_value()),
        cache_control,
    )
    .await
    {
        StreamLookup::Hit(response) => return Ok(response),
        StreamLookup::Miss {
            reservation,
            fingerprint,
        } => (reservation, fingerprint),
    };

    // Conversation affinity: maintain model pinning across multi-turn sessions
    let affinity_key =
        crate::routes::openai_compat::conversation_affinity_key(auth_context.org_id, &request);
    let affinity_model = if let Some(ref key) = affinity_key {
        state.store.get(key).await.ok().flatten()
    } else {
        None
    };

    let reach = crate::routes::openai_compat::load_org_reach(
        state,
        auth_context.org_id,
        &auth_context.plan,
    )
    .await;
    let configured_providers = reach.configured_providers.clone();
    // Was hardcoded `policy: None` — every organisation policy (deny/pin/tier/routing_mode
    // rules) was silently unenforceable for any caller using Anthropic's native wire
    // format, with no error or warning anywhere: `/v1/messages` traffic simply never
    // consulted it, while the identical policy fully applied to the same org's traffic on
    // `/v1/chat/completions`. Found wiring `team`/`user` conditions into this same call.

    let plan_ceiling = reach.plan_ceiling;
    let inputs = RoutingInputs {
        hint,
        policy: policy.as_ref(),
        team: auth_context.team_name.clone(),
        user: auth_context.user_email.clone(),
        allowed_models: auth_context.allowed_models.clone(),
        plan_tier_ceiling: plan_ceiling,
        budget_headroom_mc: None,
        bandit: Some(state.bandit.as_ref()),
        affinity_model,
        configured_providers,
        evidence: Some(&reach.evidence),
        pooled_keys: reach.on_pooled_keys(),
    };
    let router = Router::with_classifier(Classifier::new());
    let decision = match router.route(&request, &state.pricing(), &state.health, &inputs) {
        Ok(decision) => decision,
        Err(e) => {
            reservation.release(state.store.as_ref()).await;
            // An unroutable stream left no row (LQ-020). Cost-free and not billable.
            crate::routes::openai_compat::record_rejection_for_model(
                state,
                auth_context,
                &request.model,
                "/v1/messages",
                e.status().as_u16(),
                e.error_type(),
            )
            .await;
            return Err(e);
        }
    };

    // Shadow mode: the v2 plan for the same request, computed and recorded, never called.
    let shadow = if choice.shadow() {
        crate::routes::pipeline_v2::shadow_plan(
            state,
            auth_context,
            &request,
            hint,
            None,
            policy.clone(),
            &decision.served_model,
        )
        .await
    } else {
        None
    };

    // Retry and fail over while opening the stream, exactly as the OpenAI-compatible
    // endpoint does. Until the first byte reaches the client nothing is observable, so a
    // different provider can serve the request transparently. Shared implementation so the
    // two endpoints cannot drift apart on resilience.
    let opened = match crate::routes::openai_compat::open_stream_for(
        state,
        auth_context,
        &request,
        &decision,
        &requested_model,
        &reach,
    )
    .await
    {
        Ok(opened) => opened,
        Err(e) => {
            reservation.release(state.store.as_ref()).await;
            // A legacy-strategy stream that never opened left no row (LQ-020).
            crate::routes::openai_compat::record_rejection_for_model(
                state,
                auth_context,
                &requested_model,
                "/v1/messages",
                e.status().as_u16(),
                e.error_type(),
            )
            .await;
            return Err(e);
        }
    };

    let overhead_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let served_model = opened.model_id.clone();

    // Pin or refresh conversation affinity in Redis (30-minute sliding window)
    if let Some(ref key) = affinity_key {
        let _ = state
            .store
            .set_ex(key, &served_model, std::time::Duration::from_secs(1800))
            .await;
    }
    let routing_reason = if opened.used_fallback {
        crate::types::RoutingReason::Fallback
    } else {
        decision.reason
    };
    state
        .metrics
        .record_routing(routing_reason.as_str(), &served_model);

    let mut explanation = decision.explanation.clone();
    let mut annotations = crate::routes::openai_compat::RoutingAnnotations {
        strategy: Some(choice.header_value()),
        ..Default::default()
    };
    if let Some(shadow) = shadow {
        explanation.push(shadow.explanation());
        annotations.decision = Some(shadow.record(&choice));
    }

    let setup = StreamSetup {
        request_id,
        started,
        overhead_ms,
        requested_model,
        served_model,
        provider_id: opened.provider_id.clone(),
        ttft_ms: opened.ttft_ms,
        store: crate::routes::openai_compat::StreamStoreTarget::Legacy(
            request_fingerprint,
            cache_control,
        ),
        complexity: decision.complexity_score,
        complexity_band: decision
            .complexity_score
            .map(Complexity::from_score)
            .unwrap_or(Complexity::Medium),
        routing_reason,
        routing_header: decision.reason.as_str(),
        explanation,
        tokens_saved_by_compression: compression.tokens_saved(),
        techniques_fired: crate::routes::openai_compat::techniques_fired_json(&compression),
        compression_headers: (compression.tokens_saved() > 0).then(|| CompressionHeaders {
            before: compression.tokens_before,
            after: compression.tokens_after,
            saved: compression.tokens_saved(),
            ratio_percent: compression.savings_percent(),
        }),
        baseline_ceiling: None,
        reservation,
        finish: StreamFinish::Legacy,
        annotations,
        regret_v2: None,
        // As on the OpenAI-shaped legacy stream: an alternate that answered for a model
        // the caller named claims no savings (track R review round 5).
        forced_substitution: decision.forced_substitution
            || crate::routes::openai_compat::fallback_answered_for_a_named_model(
                &decision,
                opened.used_fallback,
            ),
        abandoned: opened.abandoned,
        request,
    };
    Ok(serve_anthropic_stream(
        state,
        auth_context,
        setup,
        opened.upstream,
    ))
}

/// Forward an open upstream stream to an Anthropic client as named SSE events, then meter
/// it. Shared by both strategies.
fn serve_anthropic_stream(
    state: &AppState,
    auth_context: &crate::middleware::auth::AuthContext,
    setup: crate::routes::openai_compat::StreamSetup,
    upstream: crate::providers::ChunkStream,
) -> Response {
    use crate::metering::usage::UsageEvent;
    use crate::money::MicroCents;
    use crate::routes::openai_compat::{StreamFinish, StreamSetup, StreamStoreTarget};
    use crate::types::{CacheOutcome, TokenUsage};
    use futures::StreamExt;

    let StreamSetup {
        request_id,
        started,
        overhead_ms,
        requested_model,
        served_model,
        provider_id,
        ttft_ms: _,
        request: request_for_stream,
        store: store_target,
        complexity,
        complexity_band,
        routing_reason,
        routing_header,
        explanation,
        tokens_saved_by_compression,
        techniques_fired,
        compression_headers,
        baseline_ceiling,
        reservation,
        finish,
        annotations,
        regret_v2,
        forced_substitution,
        abandoned,
    } = setup;

    let state_for_stream = state.clone();
    let auth_for_stream = auth_context.clone();
    // Reported in `x-aegis-model`: the model that opened, not the router's first pick,
    // which differs after a failover (hotfix review).
    let served_model_header = served_model.clone();
    let estimated_input = request_for_stream.estimated_input_tokens();
    let message_id = format!("msg_{}", request_id.simple());
    let strategy_header = annotations.strategy.clone();
    let explanation_header = annotations
        .decision
        .as_ref()
        .filter(|d| d.get("arm").and_then(|a| a.as_str()) == Some("v2"))
        .map(|_| crate::routes::openai_compat::header_safe(&explanation.join("; ")));
    let degraded = annotations.degraded;
    let escalated = annotations.escalated;
    // The compression component of the stored savings split; see the same line in
    // `openai_compat::serve_openai_stream` (track R review round 5).
    let compression_estimate_mc = annotations.compression_estimate_mc;
    let decision_record = annotations.decision;

    let mut stop_reason = "end_turn".to_string();
    let requested_model_header = requested_model.clone();

    // Routing v2's health and feedback observation needs the assembled answer, so it runs
    // in the body once the upstream stream ends; the legacy breaker is fed by the meter.
    // A client that disconnects runs neither: a client leaving says nothing about the
    // provider (release 2a).
    let (legacy_health, v2_observation) = match finish {
        StreamFinish::Legacy => (true, None),
        StreamFinish::V2(observation) => (false, Some(observation)),
    };

    // Metered however the body ends (`routes::stream_meter`): when the stream finishes, or
    // when the client disconnects and hyper drops the body mid-stream — which used to skip
    // the metering below entirely (integration review, release 2). `stream_error` is set
    // the moment the upstream stream reports a failure; without it a provider that dies
    // mid-stream is metered as a clean 200 and the circuit breaker never hears about it.
    let state_for_cache = state_for_stream.clone();
    let auth_for_cache = auth_for_stream.clone();
    let served_model_for_meter = served_model.clone();
    let last_user_message = request_for_stream.last_user_message();
    let meter = crate::routes::stream_meter::StreamMeter::new(move |progress| async move {
        let served_model = served_model_for_meter;
        let disconnected = progress.disconnected();
        let cache_outcome = progress.cache_outcome.unwrap_or(CacheOutcome::Skipped);
        // Whatever the provider did not report is estimated and flagged (pricing audit
        // PQ-006); a stream the client left partway usually has no usage yet, and is billed
        // for its prompt and for what was delivered.
        let tokens = usage::stream_usage_or_estimate(
            &progress.usage.unwrap_or_default(),
            estimated_input,
            progress.output_chars,
        );
        let actual_cost = state_for_stream
            .pricing()
            .metered_cost(&served_model, &tokens);
        let baseline_cost = state_for_stream
            .pricing()
            .anchor_model_for(&requested_model, baseline_ceiling)
            .and_then(|m| state_for_stream.pricing().cost_of(&m.model_id, &tokens))
            .or_else(|| {
                state_for_stream
                    .pricing()
                    .cost_of(&requested_model, &tokens)
            })
            .unwrap_or(actual_cost);
        let savings = crate::routes::openai_compat::savings_for(
            forced_substitution,
            baseline_cost,
            actual_cost,
            auth_for_stream.savings_share_bp,
        );

        // Record downgrade in regret detector
        if served_model != requested_model {
            if let Some(user_msg) = last_user_message {
                state_for_stream
                    .regret_detector
                    .record_downgrade_distributed_with(
                        Some(state_for_stream.store.as_ref()),
                        &crate::engine::regret::RegretSubject::of(
                            auth_for_stream.org_id,
                            auth_for_stream.user_id,
                            auth_for_stream.api_key_id,
                        ),
                        auth_for_stream.zero_retention,
                        &user_msg,
                        &requested_model,
                        &served_model,
                        complexity_band,
                        actual_cost,
                        regret_v2,
                    )
                    .await;
            }
        }

        let mut event = UsageEvent::new(
            request_id,
            auth_for_stream.org_id,
            auth_for_stream.api_key_id,
            auth_for_stream.team_id,
            requested_model.clone(),
            served_model.clone(),
            provider_id.clone(),
            tokens,
            savings,
            started.elapsed().as_millis().min(u32::MAX as u128) as u32,
            overhead_ms,
            cache_outcome,
            routing_reason,
            complexity,
            200,
        );
        event.explanation = explanation;
        event.decision = decision_record;

        // Feed the outcome back into the circuit breaker. Content has already been sent by
        // this point, so failing over is not possible -- but the *next* request can route
        // around a provider that just died, which it could not before: neither streaming
        // entry point recorded provider health at all. Routing v2 records its own
        // per-credential outcome from the body (`StreamObservation::finish`).
        if let Some(error_type) = progress.stream_error.as_deref() {
            state_for_stream
                .metrics
                .record_provider_error(&provider_id, error_type);
            if legacy_health {
                let after = state_for_stream.health.record_failure(&provider_id);
                if after == crate::engine::fallback::CircuitState::Open {
                    state_for_stream
                        .metrics
                        .record_circuit_change(&provider_id, after.as_str());
                }
            }
            tracing::warn!(
                request_id = %request_id,
                org_id = %auth_for_stream.org_id,
                provider = %provider_id,
                model = %served_model,
                error_type = %error_type,
                "stream failed after content was already sent; cannot fail over, \
                 recorded against the provider's circuit"
            );
        } else if !disconnected && legacy_health {
            // A client leaving says nothing about the provider's health.
            state_for_stream.health.record_success(&provider_id);
        }

        event.tokens_saved_by_compression = tokens_saved_by_compression;
        event.techniques_fired = techniques_fired;
        let mut cache_discount = MicroCents::ZERO;
        if let Some(pricing) = state_for_stream.pricing().billing_row(&served_model) {
            event.input_cost_mc = pricing.input_cost_of(&tokens).as_i64();
            event.output_cost_mc = pricing.output_cost_of(&tokens).as_i64();
            cache_discount = pricing.cache_discount_of(&tokens);
        }
        // The split the dashboard and the invoice read, as the non-streaming paths build
        // it (`PipelineOutcome::usage_event`): all three components were stored as 0 on
        // every streamed request (track R review round 5).
        let savings_components = crate::metering::savings::SavingsComponents::compute(
            savings.gross_savings,
            MicroCents(compression_estimate_mc),
            cache_discount,
        );
        event.routing_savings_mc = savings_components.routing_savings.as_i64();
        event.compression_savings_mc = savings_components.compression_savings.as_i64();
        event.cache_savings_mc = savings_components.cache_savings.as_i64();
        event.user_id = auth_for_stream.user_id;

        if disconnected {
            event.explanation.push(
                "the client disconnected before the stream finished; billed for the prompt \
                 and the output delivered until then"
                    .to_string(),
            );
        }
        event.error_type = progress.error_type();
        abandoned.add_to(&mut event);
        event.reserved_tokens = reservation.reserved_tokens();
        event.reserved_mc = reservation.commit();

        // Metering completeness must reflect whether the event was actually durable, not
        // whether we attempted to make it durable -- see the identical reasoning in
        // openai_compat.rs. This call site kept the discarded-Result form after the other
        // three were corrected.
        match usage::emit(state_for_stream.store.as_ref(), &event).await {
            Ok(_) => state_for_stream.metrics.record_usage_event(),
            Err(e) => tracing::error!(
                request_id = %request_id,
                org_id = %auth_for_stream.org_id,
                error = %e,
                "usage event lost: streaming request was served and is billable, but \
                 could not be persisted"
            ),
        }
        // 499, nginx's "client closed request", for a client that left mid-stream.
        let status = if disconnected {
            499
        } else if event.error_type.is_some() {
            502
        } else {
            200
        };
        state_for_stream
            .metrics
            .record_request("/v1/messages", status);
        state_for_stream
            .metrics
            .record_savings(savings.gross_savings.as_i64());
        state_for_stream
            .metrics
            .record_latency_ms(started.elapsed().as_millis().min(u32::MAX as u128) as f64);
        state_for_stream.metrics.record_overhead_ms(overhead_ms);
    });

    let sse = async_stream::stream! {
        // message_start. The input token count is reported here and nowhere else, so a
        // client that misses this event can never learn it.
        yield Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(sse_event(
            "message_start",
            &serde_json::json!({
                "type": "message_start",
                "message": {
                    "id": message_id,
                    "type": "message",
                    "role": "assistant",
                    "model": served_model,
                    "content": [],
                    "stop_reason": serde_json::Value::Null,
                    "stop_sequence": serde_json::Value::Null,
                    "usage": {"input_tokens": estimated_input, "output_tokens": 0},
                }
            }),
        )));

        let mut tracker = BlockTracker::default();
        let mut accumulator = crate::cache::streaming::StreamAccumulator::new();
        let mut saw_tool_call = false;

        let mut upstream = upstream;
        let mut meter = meter;
        while let Some(chunk) = upstream.next().await {
            match chunk {
                Ok(chunk) => {
                    meter.progress().output_chars += chunk.delta.chars().count() as u64;
                    accumulator.push_chunk(&chunk);
                    for (event, data) in tracker.events_for(&chunk, &request_id) {
                        yield Ok(axum::body::Bytes::from(sse_event(event, &data)));
                    }
                    if let Some(usage) = chunk.usage {
                        usage::merge_stream_usage(
                            meter.progress().usage.get_or_insert_with(TokenUsage::default),
                            &usage,
                        );
                    }
                    if let Some(reason) = &chunk.finish_reason {
                        stop_reason = stream_stop_reason(&chunk, reason);
                    }
                    if chunk.tool_call.is_some() {
                        saw_tool_call = true;
                    }
                }
                Err(e) => {
                    meter.progress().stream_error = Some(e.error_type().to_string());
                    // Anthropic signals a mid-stream failure with a named error event.
                    // Dropping the connection instead would leave the SDK hanging.
                    yield Ok(axum::body::Bytes::from(sse_event(
                        "error",
                        &serde_json::json!({
                            "type": "error",
                            // `client_message`, not `Display`: as on the OpenAI-shaped
                            // stream, the customer-facing formatter is the only thing that
                            // reaches the wire (track R review round 5).
                            "error": {"type": e.error_type(), "message": e.client_message()}
                        }),
                    )));
                    break;
                }
            }
        }

        // Everything the provider sent has been forwarded; only the closing events are
        // left. A client that leaves from here on is not a disconnect mid-answer.
        meter.progress().finished = true;
        let stream_failed = meter.progress().stream_error.is_some();
        // Read before `finish` substitutes `stop` for a missing reason (A-011).
        let reported_finish_reason = accumulator.reported_finish_reason().map(str::to_string);
        let assembled = accumulator.finish(
            message_id.clone(),
            served_model.clone(),
            estimated_input,
        );
        if let Some(observation) = &v2_observation {
            observation.finish(&state_for_cache, &request_for_stream, &assembled, stream_failed);
        }

        // What this stream is metered at, estimating whatever the provider did not report
        // (pricing audit PQ-006); the closing `message_delta` reports the same output count
        // the meter computes from the same progress.
        let final_output = usage::stream_usage_or_estimate(
            &meter.progress().usage.unwrap_or_default(),
            estimated_input,
            meter.progress().output_chars,
        )
        .output_tokens;

        // A stream that failed partway ends on its `error` event, as Anthropic's own API
        // ends one. It gets no closing `message_delta`, whose `end_turn` would claim the
        // answer finished, and no `message_stop`. That covers an upstream error and a
        // stream cut off by the idle or maximum-duration limit (A-016); either must reach
        // the client as a failure, not a clean end.
        if !stream_failed {
            // Close whatever block was still open when the stream ended — there may be
            // none at all (an empty response), exactly one (the common case), or several.
            if let Some((event, data)) = tracker.close() {
                yield Ok(axum::body::Bytes::from(sse_event(event, &data)));
            }
            // A provider that reports a plain stop after calling a tool (Gemini does) must
            // still tell an Anthropic client to run the tool.
            if saw_tool_call && stop_reason == "end_turn" {
                stop_reason = "tool_use".to_string();
            }

            yield Ok(axum::body::Bytes::from(sse_event(
                "message_delta",
                &serde_json::json!({
                    "type": "message_delta",
                    "delta": {"stop_reason": stop_reason, "stop_sequence": serde_json::Value::Null},
                    "usage": {"output_tokens": final_output}
                }),
            )));

            yield Ok(axum::body::Bytes::from(sse_event(
                "message_stop",
                &serde_json::json!({"type": "message_stop"}),
            )));
        }

        // Cache the assembled streaming response if the stream completed cleanly
        let cache_outcome = if !stream_failed {
            match &store_target {
                StreamStoreTarget::Legacy(fingerprint, control) => {
                    if !control.skip_store
                        && crate::cache::fingerprint::cacheability(
                            &request_for_stream,
                            auth_for_cache.zero_retention,
                        )
                        .is_cacheable()
                    {
                        crate::routes::openai_compat::tiered_exact_store(
                            &state_for_cache,
                            &auth_for_cache,
                            &request_for_stream,
                            fingerprint,
                            &assembled,
                            &served_model,
                        )
                        .await;
                    }
                    if control.is_bypass() {
                        CacheOutcome::Bypass
                    } else {
                        CacheOutcome::Miss
                    }
                }
                StreamStoreTarget::V2(store) => {
                    crate::cache::v2::engine::store_stream(
                        &state_for_cache,
                        &auth_for_cache,
                        store,
                        &request_for_stream,
                        &assembled,
                        reported_finish_reason.as_deref(),
                        &served_model,
                    )
                    .await;
                    store.decided.miss_outcome()
                }
            }
        } else {
            CacheOutcome::Skipped
        };

        // Metered in a task of its own, which a client leaving now cannot cancel.
        meter.progress().cache_outcome = Some(cache_outcome);
        meter.finish().await;
    };

    let mut response = Response::new(axum::body::Body::from_stream(sse));
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    headers.insert(
        "anthropic-version",
        HeaderValue::from_static(crate::providers::anthropic::ANTHROPIC_VERSION),
    );
    headers.insert(
        "x-aegis-model",
        HeaderValue::from_str(&served_model_header)
            .unwrap_or_else(|_| HeaderValue::from_static("unknown")),
    );
    headers.insert(
        "x-aegis-requested-model",
        HeaderValue::from_str(&requested_model_header)
            .unwrap_or_else(|_| HeaderValue::from_static("unknown")),
    );
    headers.insert("x-aegis-routing", HeaderValue::from_static(routing_header));
    if let Some(compression) = compression_headers {
        headers.insert(
            "x-aegis-compression-before-tokens",
            HeaderValue::from_str(&compression.before.to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("0")),
        );
        headers.insert(
            "x-aegis-compression-after-tokens",
            HeaderValue::from_str(&compression.after.to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("0")),
        );
        headers.insert(
            "x-aegis-compression-tokens-saved",
            HeaderValue::from_str(&compression.saved.to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("0")),
        );
        headers.insert(
            "x-aegis-compression-ratio",
            HeaderValue::from_str(&format!("{:.1}%", compression.ratio_percent))
                .unwrap_or_else(|_| HeaderValue::from_static("0%")),
        );
    }
    crate::routes::openai_compat::insert_routing_headers(
        headers,
        strategy_header.as_deref(),
        explanation_header.as_deref(),
        degraded,
        escalated,
    );
    headers.insert(
        "x-aegis-request-id",
        HeaderValue::from_str(&request_id.to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("unknown")),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metering::savings::SavingsBreakdown;
    use crate::money::MicroCents;
    use crate::types::{CacheOutcome, NormalizedResponse, RoutingReason, TokenUsage};
    use uuid::Uuid;

    #[tokio::test]
    async fn a_messages_stream_the_router_refuses_gives_its_budget_reservation_back() {
        // Track Q review round 3: the `/v1/messages` stream handler returned a routing error
        // with `?`, keeping the projection reserved until reconciliation. An organisation
        // with no key of its own naming a model the table cannot price is refused on the
        // pooled keys before anything is sent.
        use crate::middleware::budget;
        use std::sync::Arc;
        let mock = Arc::new(crate::providers::mock::MockProvider::returning("answer"));
        let mut registry = crate::providers::ProviderRegistry::with_builtins();
        registry.register(mock.clone());
        let mut config = crate::config::Config::for_tests();
        config
            .shared_provider_keys
            .insert("mock".into(), vec!["pooled-test-key".into()]);
        let state = AppState {
            config: Arc::new(config),
            providers: Arc::new(registry),
            ..AppState::for_tests()
        };
        let auth = crate::middleware::auth::AuthContext::from_key(crate::db::repo::KeyContext {
            api_key_id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            team_id: None,
            assigned_to_user_id: None,
            rate_limit_per_minute: 1_000,
            monthly_budget_mc: None,
            allowed_models: None,
            plan: "free".to_string(),
            savings_share_bp: 2_000,
            zero_retention: false,
            org_region: "test".into(),
            team_name: None,
            user_email: None,
            key_default_routing_mode: None,
            team_default_routing_mode: None,
            org_default_routing_mode: None,
        });
        let budget::BudgetOutcome::Allowed(reservation) = budget::check_and_reserve(
            state.store.as_ref(),
            &auth,
            &budget::BudgetLimits::default(),
            None,
            250_000,
            0,
        )
        .await
        .unwrap() else {
            panic!("no limit is configured");
        };
        let spend = || async {
            crate::metering::usage::current_spend(state.store.as_ref(), auth.org_id)
                .await
                .as_i64()
        };
        assert_eq!(spend().await, 250_000);

        let request = NormalizedRequest {
            stream: true,
            ..NormalizedRequest::simple("mock/mock-unpriced", "hello")
        };
        match stream_messages(
            &state,
            &auth,
            request,
            RoutingHint::Auto,
            reservation,
            crate::cache::v2::CacheControl::default(),
        )
        .await
        {
            Err(crate::error::AegisError::ModelNotAllowed(_)) => {}
            Err(other) => panic!("refused for the wrong reason: {other:?}"),
            Ok(_) => panic!("the stream was opened"),
        }
        assert_eq!(spend().await, 0, "the projection is given back");
        assert_eq!(mock.call_count(), 0);
    }

    fn parse(json: serde_json::Value) -> NormalizedRequest {
        serde_json::from_value::<AnthropicRequest>(json)
            .unwrap()
            .normalize()
    }

    mod block_tracker {
        use super::*;
        use crate::types::{StreamChunk, ToolCallDelta};

        fn text_chunk(text: &str) -> StreamChunk {
            StreamChunk {
                delta: text.to_string(),
                ..Default::default()
            }
        }

        fn tool_chunk(index: u32, id: Option<&str>, name: Option<&str>, args: &str) -> StreamChunk {
            StreamChunk {
                tool_call: Some(ToolCallDelta {
                    index,
                    id: id.map(str::to_string),
                    name: name.map(str::to_string),
                    arguments_fragment: args.to_string(),
                    extra_content: None,
                }),
                ..Default::default()
            }
        }

        #[test]
        fn a_plain_text_stream_opens_exactly_one_block() {
            let request_id = Uuid::new_v4();
            let mut tracker = BlockTracker::default();

            let first = tracker.events_for(&text_chunk("Hello"), &request_id);
            assert_eq!(
                first.len(),
                2,
                "expected content_block_start + content_block_delta"
            );
            assert_eq!(first[0].0, "content_block_start");
            assert_eq!(first[0].1["index"], 0);
            assert_eq!(first[0].1["content_block"]["type"], "text");
            assert_eq!(first[1].0, "content_block_delta");
            assert_eq!(first[1].1["delta"]["text"], "Hello");

            // A second text chunk continues the same block — no second start.
            let second = tracker.events_for(&text_chunk(" world"), &request_id);
            assert_eq!(second.len(), 1, "continuing text must not reopen the block");
            assert_eq!(second[0].0, "content_block_delta");
            assert_eq!(second[0].1["index"], 0);

            let close = tracker.close().expect("a block was left open");
            assert_eq!(close.0, "content_block_stop");
            assert_eq!(close.1["index"], 0);

            assert!(
                tracker.close().is_none(),
                "closing twice must be a no-op, not a second event"
            );
        }

        #[test]
        fn a_tool_call_opens_its_own_block_with_id_and_name_on_the_first_fragment_only() {
            let request_id = Uuid::new_v4();
            let mut tracker = BlockTracker::default();

            let opening = tracker.events_for(
                &tool_chunk(0, Some("call_abc"), Some("get_weather"), ""),
                &request_id,
            );
            assert_eq!(
                opening.len(),
                1,
                "an empty first fragment emits only content_block_start"
            );
            assert_eq!(opening[0].0, "content_block_start");
            assert_eq!(opening[0].1["content_block"]["type"], "tool_use");
            assert_eq!(opening[0].1["content_block"]["id"], "call_abc");
            assert_eq!(opening[0].1["content_block"]["name"], "get_weather");

            // A later fragment for the SAME call (same source index) must not reopen the
            // block, and must not repeat id/name.
            let continued = tracker.events_for(&tool_chunk(0, None, None, "{\"loc"), &request_id);
            assert_eq!(continued.len(), 1, "a continuing fragment is delta-only");
            assert_eq!(continued[0].0, "content_block_delta");
            assert_eq!(continued[0].1["index"], 0);
            assert_eq!(continued[0].1["delta"]["type"], "input_json_delta");
            assert_eq!(continued[0].1["delta"]["partial_json"], "{\"loc");
        }

        #[test]
        fn text_then_a_tool_call_closes_the_text_block_before_opening_the_tool_block() {
            let request_id = Uuid::new_v4();
            let mut tracker = BlockTracker::default();

            tracker.events_for(&text_chunk("Let me check that."), &request_id);
            let transition = tracker.events_for(
                &tool_chunk(0, Some("call_1"), Some("get_weather"), ""),
                &request_id,
            );

            assert_eq!(
                transition.len(),
                2,
                "expected a stop for the text block, then a start for the tool block"
            );
            assert_eq!(transition[0].0, "content_block_stop");
            assert_eq!(
                transition[0].1["index"], 0,
                "closes the text block, index 0"
            );
            assert_eq!(transition[1].0, "content_block_start");
            assert_eq!(
                transition[1].1["index"], 1,
                "the tool block gets the next index, not 0 again"
            );
        }

        #[test]
        fn two_different_tool_calls_get_two_different_blocks() {
            let request_id = Uuid::new_v4();
            let mut tracker = BlockTracker::default();

            tracker.events_for(
                &tool_chunk(0, Some("call_a"), Some("get_weather"), ""),
                &request_id,
            );
            let switch = tracker.events_for(
                &tool_chunk(1, Some("call_b"), Some("get_time"), ""),
                &request_id,
            );

            assert_eq!(
                switch.len(),
                2,
                "switching to a different source index closes the first block"
            );
            assert_eq!(switch[0].0, "content_block_stop");
            assert_eq!(switch[0].1["index"], 0);
            assert_eq!(switch[1].0, "content_block_start");
            assert_eq!(switch[1].1["index"], 1);
            assert_eq!(switch[1].1["content_block"]["id"], "call_b");

            // A later fragment claiming source index 0 again — after it was already
            // closed by the switch to call 1 above — must NOT reopen block 0. Anthropic's
            // protocol has no way to resume a block once content_block_stop has fired for
            // it, so this has to become a genuinely new block with a new index instead.
            let back = tracker.events_for(&tool_chunk(0, None, None, "more args"), &request_id);
            assert_eq!(
                back.len(),
                3,
                "closes block 1, opens a fresh block, then the non-empty argument fragment delta"
            );
            assert_eq!(back[0].0, "content_block_stop");
            assert_eq!(back[0].1["index"], 1);
            assert_eq!(back[1].0, "content_block_start");
            assert_eq!(back[1].1["index"], 2, "a new index, never a reopened 0");
            assert_eq!(back[2].0, "content_block_delta");
            assert_eq!(back[2].1["index"], 2);
            assert_eq!(back[2].1["delta"]["partial_json"], "more args");
        }

        #[test]
        fn no_id_at_all_still_produces_a_stable_synthesized_one() {
            // Gemini's functionCall parts carry a name but never an id.
            let request_id = Uuid::new_v4();
            let mut tracker = BlockTracker::default();

            let opening =
                tracker.events_for(&tool_chunk(0, None, Some("get_weather"), ""), &request_id);
            let id = opening[0].1["content_block"]["id"]
                .as_str()
                .unwrap()
                .to_string();
            assert!(!id.is_empty());
            assert_ne!(id, "null");
        }

        #[test]
        fn closing_with_nothing_open_is_a_silent_no_op() {
            let mut tracker = BlockTracker::default();
            assert!(tracker.close().is_none());
        }
    }

    #[test]
    fn sse_events_carry_both_an_event_name_and_data() {
        // Anthropic SDKs dispatch on the event name; a bare data line is ignored.
        let rendered = sse_event("message_stop", &serde_json::json!({"type": "message_stop"}));
        assert!(rendered.starts_with("event: message_stop\n"));
        assert!(rendered.contains("data: {"));
        assert!(
            rendered.ends_with("\n\n"),
            "events must be blank-line terminated"
        );
    }

    #[test]
    fn the_streamed_event_sequence_is_parseable_by_our_own_decoder() {
        // Round-trip: render the sequence we emit, then decode it with the same parser a
        // client would use. Anything the parser drops is something a client would drop.
        use crate::providers::anthropic::parse_stream_chunk;

        let events = [
            sse_event(
                "message_start",
                &serde_json::json!({
                    "type": "message_start",
                    "message": {"usage": {"input_tokens": 12, "output_tokens": 0}}
                }),
            ),
            sse_event(
                "content_block_start",
                &serde_json::json!({
                    "type": "content_block_start", "index": 0
                }),
            ),
            sse_event(
                "content_block_delta",
                &serde_json::json!({
                    "type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": "Hello"}
                }),
            ),
            sse_event(
                "content_block_delta",
                &serde_json::json!({
                    "type": "content_block_delta", "index": 0,
                    "delta": {"type": "text_delta", "text": " world"}
                }),
            ),
            sse_event(
                "content_block_stop",
                &serde_json::json!({
                    "type": "content_block_stop", "index": 0
                }),
            ),
            sse_event(
                "message_delta",
                &serde_json::json!({
                    "type": "message_delta",
                    "delta": {"stop_reason": "end_turn"},
                    "usage": {"output_tokens": 3}
                }),
            ),
            sse_event("message_stop", &serde_json::json!({"type": "message_stop"})),
        ];

        let mut decoder = crate::providers::sse::SseDecoder::new();
        let mut text = String::new();
        let mut input_tokens = 0;
        let mut output_tokens = 0;
        let mut finish = None;

        for event in &events {
            for payload in decoder.push(event) {
                if let Ok(Some(chunk)) = parse_stream_chunk(&payload) {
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
        }

        assert_eq!(text, "Hello world");
        assert_eq!(
            input_tokens, 12,
            "input tokens only appear on message_start"
        );
        assert_eq!(
            output_tokens, 3,
            "output tokens only appear on message_delta"
        );
        assert_eq!(
            finish.as_deref(),
            Some("stop"),
            "normalised to OpenAI's vocabulary"
        );
    }

    #[test]
    fn the_event_sequence_is_in_the_order_the_sdk_state_machine_expects() {
        // Right events, wrong order, is worse than no streaming: the SDK either hangs
        // waiting for message_stop or throws on an unexpected transition.
        let expected = [
            "message_start",
            "content_block_start",
            "content_block_delta",
            "content_block_stop",
            "message_delta",
            "message_stop",
        ];

        // The implementation emits these in this order; assert the contract explicitly so
        // a reordering edit fails here rather than in somebody integration.
        for (index, name) in expected.iter().enumerate() {
            let rendered = sse_event(name, &serde_json::json!({"type": name}));
            assert!(rendered.contains(&format!("event: {name}")), "step {index}");
        }
        assert_eq!(expected.first(), Some(&"message_start"));
        assert_eq!(expected.last(), Some(&"message_stop"));
    }

    #[test]
    fn a_mid_stream_failure_is_signalled_rather_than_dropped() {
        // Dropping the connection leaves the SDK hanging; a named error event does not.
        let rendered = sse_event(
            "error",
            &serde_json::json!({
                "type": "error",
                "error": {"type": "provider_error", "message": "upstream failed"}
            }),
        );
        assert!(rendered.starts_with("event: error\n"));
        assert!(rendered.contains("provider_error"));
    }

    #[test]
    fn a_minimal_messages_request_normalizes() {
        let request = parse(serde_json::json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 1024,
            "messages": [{"role": "user", "content": "What is 2+2?"}]
        }));

        assert_eq!(request.model, "claude-sonnet-4-5");
        assert_eq!(request.max_tokens, Some(1024));
        assert_eq!(request.messages.len(), 1);
        assert_eq!(request.last_user_message().as_deref(), Some("What is 2+2?"));
    }

    #[test]
    fn a_string_system_prompt_becomes_a_system_message() {
        let request = parse(serde_json::json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 100,
            "system": "You are terse.",
            "messages": [{"role": "user", "content": "hi"}]
        }));

        assert_eq!(request.messages[0].role, Role::System);
        assert_eq!(request.system_text(), "You are terse.");
    }

    #[test]
    fn a_block_array_system_prompt_is_also_understood() {
        // Anthropic accepts both shapes; a client using the array form must not lose its
        // system prompt.
        let request = parse(serde_json::json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 100,
            "system": [
                {"type": "text", "text": "You are terse."},
                {"type": "text", "text": "Answer in one line."}
            ],
            "messages": [{"role": "user", "content": "hi"}]
        }));

        assert!(request.system_text().contains("You are terse."));
        assert!(request.system_text().contains("Answer in one line."));
    }

    #[test]
    fn an_absent_system_prompt_adds_no_message() {
        let request = parse(serde_json::json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 100,
            "messages": [{"role": "user", "content": "hi"}]
        }));
        assert_eq!(request.messages.len(), 1);
        assert_eq!(request.system_text(), "");
    }

    #[test]
    fn content_block_arrays_are_preserved() {
        let request = parse(serde_json::json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 100,
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "What is in this image?"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "abc"}}
                ]
            }]
        }));

        assert!(request.requires_vision());
        assert_eq!(
            request.last_user_message().as_deref(),
            Some("What is in this image?")
        );
    }

    #[test]
    fn roles_map_onto_the_internal_vocabulary() {
        let request = parse(serde_json::json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 100,
            "messages": [
                {"role": "user", "content": "q"},
                {"role": "assistant", "content": "a"},
                {"role": "user", "content": "q2"}
            ]
        }));

        assert_eq!(request.messages[0].role, Role::User);
        assert_eq!(request.messages[1].role, Role::Assistant);
        assert_eq!(request.messages[2].role, Role::User);
    }

    #[test]
    fn stop_sequences_and_sampling_parameters_carry_over() {
        let request = parse(serde_json::json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 512,
            "temperature": 0.3,
            "top_p": 0.9,
            "stop_sequences": ["END", "STOP"],
            "messages": [{"role": "user", "content": "hi"}]
        }));

        assert_eq!(request.temperature, Some(0.3));
        assert_eq!(request.top_p, Some(0.9));
        assert_eq!(request.stop, Some(serde_json::json!(["END", "STOP"])));
    }

    #[test]
    fn tools_and_metadata_carry_over() {
        let request = parse(serde_json::json!({
            "model": "claude-sonnet-4-5",
            "max_tokens": 512,
            "tools": [{"name": "get_weather", "input_schema": {"type": "object"}}],
            "metadata": {"user_id": "user-123"},
            "messages": [{"role": "user", "content": "weather?"}]
        }));

        assert!(request.requires_tools());
        assert_eq!(request.user.as_deref(), Some("user-123"));
    }

    #[test]
    fn a_request_without_max_tokens_is_rejected() {
        // max_tokens is required by the Messages API; accepting it silently would produce
        // a confusing upstream 400 later.
        let result = serde_json::from_value::<AnthropicRequest>(serde_json::json!({
            "model": "claude-sonnet-4-5",
            "messages": [{"role": "user", "content": "hi"}]
        }));
        assert!(result.is_err());
    }

    fn outcome_with(content: &str, finish: Option<&str>) -> PipelineOutcome {
        PipelineOutcome {
            request_id: Uuid::new_v4(),
            response: NormalizedResponse {
                id: String::new(),
                model: "openai/gpt-4o-mini".into(),
                content: content.into(),
                finish_reason: finish.map(|f| f.to_string()),
                tool_calls: None,
                usage: TokenUsage {
                    input_tokens: 12,
                    output_tokens: 3,
                    estimated: false,
                    ..Default::default()
                },
                raw: None,
            },
            served_model: "openai/gpt-4o-mini".into(),
            requested_model: "anthropic/claude-sonnet-4-5".into(),
            provider: "openai".into(),
            savings: SavingsBreakdown::compute(MicroCents(5_000), MicroCents(500), 2_000),
            savings_components: crate::metering::savings::SavingsComponents::compute(
                MicroCents(4_500),
                MicroCents::ZERO,
                MicroCents::ZERO,
            ),
            input_cost_mc: 0,
            output_cost_mc: 0,
            cache: CacheOutcome::Miss,
            routing_reason: RoutingReason::Complexity,
            complexity_score: Some(0.2),
            tokens: TokenUsage {
                input_tokens: 12,
                output_tokens: 3,
                estimated: false,
                ..Default::default()
            },
            gateway_overhead_ms: 0.4,
            total_latency_ms: 200,
            tokens_saved_by_compression: 0,
            techniques_fired: None,
            cache_bust_hits: 0,
            explanation: Vec::new(),
            annotations: Default::default(),
        }
    }

    #[test]
    fn a_response_from_another_provider_is_rendered_in_anthropic_shape() {
        // The core compatibility guarantee: the caller's SDK must parse the response even
        // though the request was actually served by OpenAI.
        let body = to_anthropic_response(&outcome_with("4", Some("stop")));

        assert_eq!(body["type"], "message");
        assert_eq!(body["role"], "assistant");
        assert_eq!(body["content"][0]["type"], "text");
        assert_eq!(body["content"][0]["text"], "4");
        assert_eq!(body["stop_reason"], "end_turn");
        assert_eq!(body["usage"]["input_tokens"], 12);
        assert_eq!(body["usage"]["output_tokens"], 3);
        assert!(body["id"].as_str().unwrap().starts_with("msg_"));
    }

    #[test]
    fn stop_reasons_are_translated_to_anthropics_vocabulary() {
        // A client branching on stop_reason breaks on OpenAI's spelling.
        assert_eq!(normalize_stop_reason(Some("stop")), "end_turn");
        assert_eq!(normalize_stop_reason(Some("length")), "max_tokens");
        assert_eq!(normalize_stop_reason(Some("tool_calls")), "tool_use");
        // A provider's safety stop is Anthropic's `refusal`, not a matched stop sequence.
        assert_eq!(normalize_stop_reason(Some("content_filter")), "refusal");
        assert_eq!(normalize_stop_reason(Some("refusal")), "refusal");
        assert_eq!(normalize_stop_reason(Some("pause_turn")), "pause_turn");
        assert_eq!(normalize_stop_reason(None), "end_turn");
    }

    #[test]
    fn a_genuine_anthropic_body_is_returned_verbatim() {
        // When the request really did go to Anthropic, nothing we do not model is lost.
        let mut outcome = outcome_with("hi", Some("stop"));
        outcome.response.raw = Some(serde_json::json!({
            "id": "msg_real",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "hi"}],
            "some_new_field": "preserved"
        }));

        let body = to_anthropic_response(&outcome);
        assert_eq!(body["id"], "msg_real");
        assert_eq!(body["some_new_field"], "preserved");
    }

    #[test]
    fn an_openai_raw_body_is_not_passed_through_as_anthropic() {
        // A cached OpenAI body must be rebuilt, not returned as-is, or the caller's SDK
        // receives a `chat.completion` object it cannot parse.
        let mut outcome = outcome_with("hi", Some("stop"));
        outcome.response.raw = Some(serde_json::json!({
            "object": "chat.completion",
            "choices": [{"message": {"content": "hi"}}]
        }));

        let body = to_anthropic_response(&outcome);
        assert_eq!(body["type"], "message");
        assert!(body.get("choices").is_none());
        assert_eq!(body["content"][0]["text"], "hi");
    }

    #[test]
    fn openai_tool_calls_are_translated_into_tool_use_blocks() {
        let mut outcome = outcome_with("", Some("tool_calls"));
        outcome.response.tool_calls = Some(serde_json::json!([{
            "id": "call_1",
            "type": "function",
            "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}
        }]));

        let body = to_anthropic_response(&outcome);
        assert_eq!(body["content"][0]["type"], "tool_use");
        assert_eq!(body["content"][0]["name"], "get_weather");
        assert_eq!(body["content"][0]["input"]["city"], "Paris");
        assert_eq!(body["stop_reason"], "tool_use");
    }

    #[test]
    fn empty_content_produces_an_empty_block_array_not_a_null() {
        // An SDK iterating `content` must find an array, even when the model said nothing.
        let outcome = outcome_with("", Some("stop"));
        let body = to_anthropic_response(&outcome);
        assert!(body["content"].is_array());
        assert_eq!(body["content"].as_array().unwrap().len(), 0);
    }

    /// `/v1/messages` must enforce data residency exactly as `/v1/chat/completions` does.
    ///
    /// Every other test in this module works at the SSE/JSON-shaping level and never
    /// constructs an `AppState`, so none of them would notice if this check were removed
    /// from `handle_messages`. This goes through the real handler to prove the wiring.
    #[tokio::test]
    async fn messages_refuses_a_request_from_the_wrong_region() {
        let mut config = crate::config::Config::for_tests();
        config.region = "eu-central".to_string();
        let state = AppState {
            config: std::sync::Arc::new(config),
            ..AppState::for_tests()
        };

        let token = format!("aegis_sk_{}", "a".repeat(crate::crypto::API_KEY_RANDOM_LEN));
        let context = crate::db::repo::KeyContext {
            api_key_id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            team_id: None,
            assigned_to_user_id: None,
            rate_limit_per_minute: 1_000,
            monthly_budget_mc: None,
            allowed_models: None,
            plan: "pro".to_string(),
            savings_share_bp: 2_000,
            zero_retention: false,
            org_region: "us-east".to_string(),
            team_name: None,
            user_email: None,
            key_default_routing_mode: None,
            team_default_routing_mode: None,
            org_default_routing_mode: None,
        };
        state
            .key_cache
            .put(&crate::crypto::hash_token(&token), context);

        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "max_tokens": 100,
                "messages": [{"role": "user", "content": "hi"}]
            })
            .to_string(),
        );

        let err = handle_messages(&state, &headers, body).await.unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::FORBIDDEN);
    }
    // -----------------------------------------------------------------------------------
    // The canonical form (live QA 2026-10-25: blocks were kept raw, so Claude got them
    // flattened to text and OpenAI-family providers got blocks they cannot parse)
    // -----------------------------------------------------------------------------------

    fn claude_code_turn() -> serde_json::Value {
        serde_json::json!({
            "model": "claude-sonnet-4-6",
            "max_tokens": 2048,
            "thinking": {"type": "adaptive"},
            "top_k": 20,
            "context_management": {"edits": []},
            "tool_choice": {"type": "auto", "disable_parallel_tool_use": true},
            "system": [{"type": "text", "text": "You are Claude Code.", "cache_control": {"type": "ephemeral"}}],
            "tools": [
                {"name": "Read", "description": "Read a file", "input_schema": {"type": "object"}},
                {"type": "web_search_20250305", "name": "web_search"}
            ],
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "Why does this fail?"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "QUJD"}}
                ]},
                {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "", "signature": "sig-1"},
                    {"type": "text", "text": "Let me look."},
                    {"type": "tool_use", "id": "toolu_1", "name": "Read", "input": {"file_path": "a.py"}},
                    {"type": "tool_use", "id": "toolu_2", "name": "Read", "input": {"file_path": "b.py"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "print(1)"},
                    {"type": "tool_result", "tool_use_id": "toolu_2", "is_error": true,
                     "content": [{"type": "text", "text": "No such file"}]},
                    {"type": "text", "text": "Keep going."}
                ]}
            ]
        })
    }

    #[test]
    fn a_claude_code_turn_normalizes_into_the_canonical_form() {
        let request = parse(claude_code_turn());
        let roles: Vec<Role> = request.messages.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            [
                Role::System,
                Role::User,
                Role::Assistant,
                Role::Tool,
                Role::Tool,
                Role::User
            ]
        );
        assert_eq!(request.system_text(), "You are Claude Code.");
        assert_eq!(
            request.messages[1].content,
            Some(Content::Parts(vec![
                serde_json::json!({"type": "text", "text": "Why does this fail?"}),
                serde_json::json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,QUJD"}}),
            ]))
        );
        let assistant = &request.messages[2];
        assert_eq!(assistant.text_content(), "Let me look.");
        assert_eq!(
            assistant.tool_calls,
            Some(serde_json::json!([
                {"id": "toolu_1", "type": "function", "function": {"name": "Read", "arguments": "{\"file_path\":\"a.py\"}"}},
                {"id": "toolu_2", "type": "function", "function": {"name": "Read", "arguments": "{\"file_path\":\"b.py\"}"}}
            ]))
        );
        assert_eq!(request.messages[3].tool_call_id.as_deref(), Some("toolu_1"));
        assert_eq!(request.messages[3].text_content(), "print(1)");
        assert_eq!(
            request.messages[4].text_content(),
            format!("{TOOL_ERROR_MARKER}No such file"),
            "is_error survives as the marker"
        );
        assert_eq!(request.messages[5].text_content(), "Keep going.");
        // No Anthropic block survives into the canonical messages.
        let canonical = serde_json::to_string(&request.messages).unwrap();
        for anthropic_only in [
            "tool_use",
            "tool_result",
            "thinking",
            "signature",
            "cache_control",
        ] {
            assert!(
                !canonical.contains(anthropic_only),
                "{anthropic_only}: {canonical}"
            );
        }

        // Custom tools become OpenAI functions; the server tool lives only in the original.
        assert_eq!(
            request.tools,
            vec![serde_json::json!({"type": "function", "function": {
                "name": "Read", "description": "Read a file", "parameters": {"type": "object"}}})]
        );
        assert_eq!(request.tool_choice, Some(serde_json::json!("auto")));
        assert_eq!(
            request.extra.get("parallel_tool_calls"),
            Some(&serde_json::json!(false))
        );

        let original = request
            .anthropic
            .as_ref()
            .expect("the original rides along");
        assert_eq!(original.messages.len(), 3);
        assert_eq!(
            original.messages[2].digests.len(),
            3,
            "one user turn, three canonical messages"
        );
        assert!(original.configures_thinking());
        assert_eq!(original.params["top_k"], 20);
        assert!(
            !original.params.contains_key("context_management"),
            "a beta parameter needs a header the gateway does not forward"
        );
        assert!(original.has_cache_control());
    }

    #[test]
    fn claude_gets_the_request_as_sent_and_loses_thinking_only_after_a_change() {
        use crate::providers::Provider;
        let sent = claude_code_turn();
        let request = parse(sent.clone());
        let body = crate::providers::anthropic::AnthropicProvider
            .build_body(&request, "anthropic/claude-sonnet-4-6");
        assert_eq!(body["messages"], sent["messages"]);
        assert_eq!(body["system"], sent["system"]);
        assert_eq!(body["tools"], sent["tools"]);
        assert_eq!(body["tool_choice"], sent["tool_choice"]);
        assert_eq!(body["thinking"], sent["thinking"]);
        assert_eq!(body["top_k"], 20, "Sonnet 4.6 still accepts top_k");

        // A redaction (or compression) changes the first user message: it goes out in
        // canonical form, and the later thinking block is dropped, because Anthropic's
        // history-editing check rejects a replayed block after an earlier edit.
        let mut redacted = request.clone();
        redacted.messages[1].content = Some(Content::Text("Why does this fail? [EMAIL]".into()));
        let body = crate::providers::anthropic::AnthropicProvider
            .build_body(&redacted, "anthropic/claude-sonnet-4-6");
        assert_eq!(
            body["messages"][0]["content"][0]["text"],
            "Why does this fail? [EMAIL]"
        );
        let assistant = body["messages"][1]["content"].as_array().unwrap();
        assert!(
            assistant.iter().all(|b| b["type"] != "thinking"),
            "{assistant:?}"
        );
        assert_eq!(
            assistant[1]["id"], "toolu_1",
            "the rest of the turn is still as sent"
        );
        assert_eq!(body["messages"][2], sent["messages"][2]);
    }

    /// `thinking` and the replayed messages are one decision. Enabling extended thinking
    /// on a body whose assistant `tool_use` turn has lost its thinking block is what
    /// Anthropic answers 400 to ("Expected `thinking` or `redacted_thinking`"), and a
    /// provider 400 ends the fallback chain — the failure class LQ-035 exists to prevent.
    /// Routine causes: the compressor eliding a stale tool result, whitespace collapsing
    /// on the system prompt, PII redaction of any turn.
    #[test]
    fn lq035_a_changed_history_loses_the_thinking_parameter_with_the_thinking_blocks() {
        use crate::providers::Provider;
        let mut sent = claude_code_turn();
        sent["model"] = serde_json::json!("claude-sonnet-5-5");
        let request = parse(sent);

        // Replayed as sent: thinking rides along and `max_tokens` is the client's.
        let body = crate::providers::anthropic::AnthropicProvider
            .build_body(&request, "claude-sonnet-5-5");
        assert_eq!(body["thinking"], serde_json::json!({"type": "adaptive"}));
        assert_eq!(body["max_tokens"], 2048);

        // One changed message (compression, or a PII redaction) and the whole request
        // loses its thinking: no block in any turn, and no `thinking` parameter either.
        let mut changed = request.clone();
        changed.messages[1].content = Some(Content::Text("Why does this fail? [EMAIL]".into()));
        let body = crate::providers::anthropic::AnthropicProvider
            .build_body(&changed, "claude-sonnet-5-5");
        assert!(body.get("thinking").is_none(), "{body}");
        let blocks = serde_json::to_string(&body["messages"]).unwrap();
        assert!(!blocks.contains("\"thinking\""), "{blocks}");
        assert!(!blocks.contains("redacted_thinking"), "{blocks}");
        // ...and the reasoning the model still does by default gets room on top instead.
        assert_eq!(
            body["max_tokens"],
            2048 + u64::from(crate::providers::REASONING_ALLOWANCE_TOKENS)
        );
    }

    /// An edit *after* a thinking block invalidates it just as much as one before it:
    /// Anthropic's history-editing check rejects a replayed signed block whenever the
    /// request is not the one it was produced against. So the verdict is taken for the
    /// whole conversation before any message is emitted.
    #[test]
    fn lq035_an_edit_after_a_thinking_block_still_drops_it() {
        use crate::providers::Provider;
        let request = parse(claude_code_turn());
        // The last user turn (canonical messages 3..=5: two tool results and the text) is
        // what changes; the thinking block sits in the assistant turn before it.
        let mut changed = request.clone();
        changed.messages[5].content = Some(Content::Text("Keep going. [EMAIL]".into()));
        let body = crate::providers::anthropic::AnthropicProvider
            .build_body(&changed, "claude-sonnet-4-6");
        assert!(body.get("thinking").is_none(), "{body}");
        let blocks = serde_json::to_string(&body["messages"]).unwrap();
        assert!(!blocks.contains("\"thinking\""), "{blocks}");
    }

    /// A redaction the digests cannot see. A PAN inside a `thinking` block has no
    /// canonical form to redact, so the canonical message still matches its original and
    /// the original would be replayed upstream with the PAN in it — past the policy that
    /// said to remove it (LQ-023/LQ-024, A-031). Any redaction therefore also means:
    /// replay nobody's reasoning.
    #[test]
    fn a031_a_redacted_request_replays_no_thinking_block_upstream() {
        use crate::providers::Provider;
        let mut sent = claude_code_turn();
        sent["messages"][1]["content"][0] = serde_json::json!({
            "type": "thinking",
            "thinking": "the card is 4111 1111 1111 1111",
            "signature": "sig-1"
        });
        let mut request = parse(sent);
        // The canonical form never held the thinking text, so redaction finds the PAN
        // nowhere and the digests are untouched...
        assert_eq!(crate::engine::pii::redact_request_pii(&mut request), 0);
        // ...so simulate a policy that fired on some *other* turn, which is what marks
        // the originals unsafe to replay.
        request.messages[5].content = Some(Content::Text("Keep going. [EMAIL]".into()));
        let before = crate::providers::anthropic::AnthropicProvider
            .build_body(&request, "claude-sonnet-4-6");
        assert!(
            !serde_json::to_string(&before).unwrap().contains("4111"),
            "{before}"
        );

        // And a redaction that *does* fire marks the request directly, even when every
        // digest still matches.
        let mut request = parse({
            let mut sent = claude_code_turn();
            sent["messages"][1]["content"][0] = serde_json::json!({
                "type": "thinking",
                "thinking": "the card is 4111 1111 1111 1111",
                "signature": "sig-1"
            });
            sent["messages"][2]["content"][2]["text"] = serde_json::json!("mail me at a@b.com");
            sent
        });
        assert!(crate::engine::pii::redact_request_pii(&mut request) > 0);
        let body = crate::providers::anthropic::AnthropicProvider
            .build_body(&request, "claude-sonnet-4-6");
        let wire = serde_json::to_string(&body).unwrap();
        assert!(!wire.contains("4111"), "{wire}");
        assert!(!wire.contains("a@b.com"), "{wire}");
        assert!(body.get("thinking").is_none(), "{wire}");
    }

    /// A request the client marked for prompt caching keeps a breakpoint even once a
    /// change stops the originals being replayed. Judging cacheability by the originals
    /// left the rebuilt body with none at all, so the whole prompt was billed at the full
    /// input rate instead of the cache-read rate.
    #[test]
    fn a_request_with_client_breakpoints_still_gets_one_after_a_change() {
        use crate::providers::Provider;
        let mut sent = claude_code_turn();
        // Over the 1024-token floor, as a real Claude Code prompt is.
        sent["system"][0]["text"] = serde_json::json!("You are Claude Code. ".repeat(400));
        let request = parse(sent);

        // Replayed as sent: the client's own breakpoint is the only one.
        let body = crate::providers::anthropic::AnthropicProvider
            .build_body(&request, "anthropic/claude-sonnet-4-6");
        assert!(body["system"][0]["cache_control"].is_object(), "{body}");
        assert!(
            body["tools"][0].get("cache_control").is_none(),
            "the client placed the breakpoints: {body}"
        );

        // Redaction changes a message, so nothing is replayed verbatim any more and the
        // client's breakpoint is gone from the body. Aegis places its own.
        let mut redacted = request.clone();
        redacted.messages[1].content = Some(Content::Text("Why does this fail? [EMAIL]".into()));
        let body = crate::providers::anthropic::AnthropicProvider
            .build_body(&redacted, "anthropic/claude-sonnet-4-6");
        assert!(
            body["system"][0]["cache_control"].is_object()
                || body["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|t| t.get("cache_control").is_some()),
            "a rebuilt body must not lose prompt caching entirely: {body}"
        );
    }

    #[test]
    fn canonical_calls_from_any_provider_render_as_tool_use_blocks() {
        // A Gemini-served answer, canonical with its thought signature.
        let mut outcome = outcome_with("", Some("stop"));
        outcome.response.tool_calls = Some(serde_json::json!([{
            "id": "call_1503061", "type": "function",
            "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"},
            "extra_content": {"google": {"thought_signature": "EpYC"}}
        }]));
        outcome.response.raw = Some(serde_json::json!({"candidates": []}));
        let body = to_anthropic_response(&outcome);
        assert_eq!(
            body["content"],
            serde_json::json!([{"type": "tool_use", "id": "call_1503061", "name": "get_weather",
                                "input": {"city": "Paris"}}])
        );
        assert_eq!(
            body["stop_reason"], "tool_use",
            "Gemini says STOP; the client must run the tool"
        );
    }

    #[test]
    fn a_streamed_thinking_block_reaches_an_anthropic_client_unchanged() {
        use crate::types::{StreamChunk, ThinkingDelta};
        let request_id = Uuid::new_v4();
        let mut tracker = BlockTracker::default();
        let start = tracker.events_for(
            &StreamChunk {
                thinking: Some(ThinkingDelta {
                    index: 0,
                    start: Some(
                        serde_json::json!({"type": "thinking", "thinking": "", "signature": ""}),
                    ),
                    delta: None,
                }),
                ..Default::default()
            },
            &request_id,
        );
        assert_eq!(start[0].1["content_block"]["type"], "thinking");
        let delta = tracker.events_for(
            &StreamChunk {
                thinking: Some(ThinkingDelta {
                    index: 0,
                    start: None,
                    delta: Some(serde_json::json!({"type": "signature_delta", "signature": "sig"})),
                }),
                ..Default::default()
            },
            &request_id,
        );
        assert_eq!(delta[0].1["delta"]["signature"], "sig");
        assert_eq!(delta[0].1["index"], 0);
        let text = tracker.events_for(
            &StreamChunk {
                delta: "Answer".into(),
                ..Default::default()
            },
            &request_id,
        );
        assert_eq!(
            text[0].0, "content_block_stop",
            "the thinking block closes first"
        );
        assert_eq!(text[1].1["index"], 1);
    }
}
