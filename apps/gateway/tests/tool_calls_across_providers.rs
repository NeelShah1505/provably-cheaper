//! Tool calls, tool results and images through the real router, whichever provider
//! serves and whichever API surface the client used.
//!
//! # Why this exists
//!
//! Live QA (2026-10-25) found each adapter speaking its own dialect: Gemini `functionCall`
//! parts and Anthropic `tool_use` blocks reached OpenAI clients verbatim; a Cline-shaped
//! loop routed to Gemini came back empty because tool calls and results went upstream as
//! plain text; `/v1/messages` traffic routed to Claude was flattened to text, and routed to
//! an OpenAI-family provider carried Anthropic blocks it cannot parse. Every test here sends
//! a request through `build_router` to the real adapter, which talks HTTP to a local
//! stand-in for the provider that records the body it received. No network, no database.

use aegis_gateway::metering::pricing::{ModelPricing, PricingSnapshot, PricingTable};
use aegis_gateway::money::MicroCents;
use aegis_gateway::providers::{
    anthropic::AnthropicProvider, google::GoogleProvider, openai::OpenAiProvider, ChunkStream,
    Credential, Provider, ProviderRegistry, StreamTimeouts,
};
use aegis_gateway::types::{ModelTier, NormalizedRequest, NormalizedResponse, StreamChunk};
use aegis_gateway::{build_router, AppState};
use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;

// ---------------------------------------------------------------------------------------
// The stand-in provider
// ---------------------------------------------------------------------------------------

/// What the stand-in answers: a JSON body, or an SSE stream of `data:` payloads (each
/// entry already includes any `event:` line it needs).
#[derive(Clone)]
enum Reply {
    Json(Value),
    Sse(Vec<String>),
}

/// A local HTTP server standing in for a provider's API. It answers every request with
/// the next scripted reply (the last one repeats) and records each body it received.
struct StandIn {
    base_url: String,
    seen: Arc<Mutex<Vec<(String, Value)>>>,
}

impl StandIn {
    async fn start(replies: Vec<Reply>) -> StandIn {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let replies = Arc::new(Mutex::new(replies));
        let handler = {
            let seen = Arc::clone(&seen);
            move |uri: axum::http::Uri, body: axum::body::Bytes| {
                let seen = Arc::clone(&seen);
                let replies = Arc::clone(&replies);
                async move {
                    let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    seen.lock().unwrap().push((uri.to_string(), parsed));
                    let reply = {
                        let mut replies = replies.lock().unwrap();
                        if replies.len() > 1 {
                            replies.remove(0)
                        } else {
                            replies[0].clone()
                        }
                    };
                    match reply {
                        Reply::Json(value) => axum::response::Response::builder()
                            .header("content-type", "application/json")
                            .body(Body::from(value.to_string()))
                            .unwrap(),
                        Reply::Sse(events) => {
                            let text: String = events.concat();
                            axum::response::Response::builder()
                                .header("content-type", "text/event-stream")
                                .body(Body::from(text))
                                .unwrap()
                        }
                    }
                }
            }
        };
        let app = axum::Router::new().fallback(handler);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        StandIn {
            base_url: format!("http://{address}"),
            seen,
        }
    }

    /// The JSON body of the `n`th request the provider received, and its path.
    fn request(&self, n: usize) -> (String, Value) {
        self.seen.lock().unwrap()[n].clone()
    }

    fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

/// A real adapter whose calls go to the stand-in instead of the provider's API. Everything
/// but the base URL is the adapter's own: body building, parsing, streaming.
struct Redirected {
    inner: Arc<dyn Provider>,
    base_url: String,
}

#[async_trait::async_trait]
impl Provider for Redirected {
    fn id(&self) -> &'static str {
        self.inner.id()
    }
    fn supported_models(&self) -> &[&'static str] {
        self.inner.supported_models()
    }
    fn default_base_url(&self) -> &'static str {
        self.inner.default_base_url()
    }
    fn build_body(&self, request: &NormalizedRequest, model: &str) -> Value {
        self.inner.build_body(request, model)
    }
    fn parse_response(&self, body: &Value) -> aegis_gateway::error::Result<NormalizedResponse> {
        self.inner.parse_response(body)
    }
    fn parse_stream_chunk(&self, data: &str) -> aegis_gateway::error::Result<Option<StreamChunk>> {
        self.inner.parse_stream_chunk(data)
    }
    fn chat_path(&self, model: &str) -> String {
        self.inner.chat_path(model)
    }
    fn auth_headers(&self, credential: &Credential) -> Vec<(String, String)> {
        self.inner.auth_headers(credential)
    }
    async fn chat(
        &self,
        http: &reqwest::Client,
        request: &NormalizedRequest,
        model: &str,
        credential: &Credential,
        timeout: Duration,
        idempotency_key: Option<&str>,
    ) -> aegis_gateway::error::Result<NormalizedResponse> {
        let local = Credential::with_base_url(credential.api_key.clone(), self.base_url.clone());
        self.inner
            .chat(http, request, model, &local, timeout, idempotency_key)
            .await
    }
    async fn chat_stream(
        &self,
        http: &reqwest::Client,
        request: &NormalizedRequest,
        model: &str,
        credential: &Credential,
        timeouts: StreamTimeouts,
        idempotency_key: Option<&str>,
    ) -> aegis_gateway::error::Result<ChunkStream> {
        let local = Credential::with_base_url(credential.api_key.clone(), self.base_url.clone());
        self.inner
            .chat_stream(http, request, model, &local, timeouts, idempotency_key)
            .await
    }
}

fn model(model_id: &str, provider: &str) -> ModelPricing {
    ModelPricing {
        model_id: model_id.into(),
        provider: provider.into(),
        display_name: model_id.into(),
        tier: ModelTier::Premium,
        input_per_mtok: MicroCents::from_usd_per_mtok(1.0),
        output_per_mtok: MicroCents::from_usd_per_mtok(4.0),
        context_window: 200_000,
        supports_tools: true,
        supports_vision: true,
        supports_chat: true,
        is_active: true,
        source: "test".into(),
        cache: Default::default(),
        long_context: None,
    }
}

/// State whose only provider is `adapter`, redirected to `stand_in`, offering `model_id`;
/// returns it with a bearer token that authenticates against it.
fn gateway(adapter: Arc<dyn Provider>, stand_in: &StandIn, model_id: &str) -> (AppState, String) {
    let provider_id = adapter.id();
    let mut registry = ProviderRegistry::with_builtins();
    registry.register(Arc::new(Redirected {
        inner: adapter,
        base_url: stand_in.base_url.clone(),
    }));
    let mut config = aegis_gateway::config::Config::for_tests();
    config.shared_provider_keys.clear();
    config
        .shared_provider_keys
        .insert(provider_id.to_string(), vec!["pooled-test-key".into()]);
    let mut table = PricingTable::new();
    table.insert(model(model_id, provider_id));
    let state = AppState {
        config: Arc::new(config),
        pricing: Arc::new(RwLock::new(PricingSnapshot::from_table(table))),
        providers: Arc::new(registry),
        ..AppState::for_tests()
    };

    let token = format!(
        "aegis_sk_{}",
        "t".repeat(aegis_gateway::crypto::API_KEY_RANDOM_LEN)
    );
    state.key_cache.put(
        &aegis_gateway::crypto::hash_token(&token),
        aegis_gateway::db::repo::KeyContext {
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
            org_region: state.config.region.clone(),
            team_name: None,
            user_email: None,
            key_default_routing_mode: None,
            team_default_routing_mode: None,
            org_default_routing_mode: None,
        },
    );
    (state, token)
}

/// Send `body` to `path` through the full router with the passthrough hint, so the named
/// model serves; returns the status and the raw response body.
async fn send(state: &AppState, token: &str, path: &str, body: &Value) -> (u16, String) {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .header("x-aegis-routing-hint", "passthrough")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = build_router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The JSON payloads of an SSE body, `[DONE]` excluded.
fn sse_payloads(body: &str) -> Vec<Value> {
    body.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter(|data| *data != "[DONE]")
        .map(|data| serde_json::from_str(data).expect("every SSE payload is JSON"))
        .collect()
}

// ---------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------

/// Cline's loop, OpenAI-shaped: the model read a file and the client sends its contents.
fn cline_loop(model: &str) -> Value {
    json!({
        "model": model,
        "temperature": 0,
        "messages": [
            {"role": "system", "content": "You are Cline, a coding agent."},
            {"role": "user", "content": "average() in stats.py returns the wrong value. Fix it."},
            {"role": "assistant", "content": null, "tool_calls": [{
                "id": "call_read_1", "type": "function",
                "function": {"name": "read_file", "arguments": "{\"path\":\"stats.py\"}"}
            }]},
            {"role": "tool", "tool_call_id": "call_read_1",
             "content": "def average(xs):\n    return sum(xs) / (len(xs) + 1)\n"},
            {"role": "user", "content": "Please apply the fix."}
        ],
        "tools": [{"type": "function", "function": {
            "name": "read_file", "description": "Read a file",
            "parameters": {"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}
        }}]
    })
}

/// Claude Code's loop, Anthropic-shaped, with a thinking block and a cache breakpoint.
fn claude_code_loop(model: &str) -> Value {
    json!({
        "model": model,
        "max_tokens": 1024,
        "thinking": {"type": "adaptive"},
        "system": [{"type": "text", "text": "You are Claude Code.", "cache_control": {"type": "ephemeral"}}],
        "tools": [{"name": "Read", "description": "Read a file",
                   "input_schema": {"type": "object", "properties": {"file_path": {"type": "string"}}}}],
        "messages": [
            {"role": "user", "content": [{"type": "text", "text": "Fix average() in stats.py"}]},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "", "signature": "EqQBsig-claude"},
                {"type": "text", "text": "I'll read the file."},
                {"type": "tool_use", "id": "toolu_01", "name": "Read", "input": {"file_path": "stats.py"}}
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_01",
                 "content": [{"type": "text", "text": "def average(xs):\n    return sum(xs) / (len(xs) + 1)"}]},
                {"type": "text", "text": "Go ahead."}
            ]}
        ]
    })
}

fn anthropic_tool_use_reply() -> Value {
    // Shaped like live QA's claude-sonnet-4-6 answer, `caller` included.
    json!({
        "id": "msg_01", "type": "message", "role": "assistant", "model": "claude-sonnet-4-6",
        "content": [{"caller": {"type": "direct"}, "id": "toolu_42", "input": {"path": "stats.py"},
                     "name": "read_file", "type": "tool_use"}],
        "stop_reason": "tool_use", "stop_sequence": null,
        "usage": {"input_tokens": 120, "output_tokens": 30}
    })
}

fn gemini_function_call_reply() -> Value {
    // Shaped like live QA's gemini-3.8-flash answer.
    json!({
        "candidates": [{"content": {"role": "model", "parts": [{
            "functionCall": {"args": {"path": "stats.py"}, "id": "call_1503061", "name": "read_file"},
            "thoughtSignature": "EpYCsig-gemini"
        }]}, "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 10, "thoughtsTokenCount": 20},
        "modelVersion": "gemini-3.8-flash", "responseId": "resp-1"
    })
}

fn openai_tool_call_reply(name: &str) -> Value {
    json!({
        "id": "chatcmpl-1", "object": "chat.completion", "model": "gpt-4o-mini",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": null, "tool_calls": [{
            "id": "call_9", "type": "function",
            "function": {"name": name, "arguments": "{\"file_path\":\"stats.py\"}"}
        }]}, "finish_reason": "tool_calls"}],
        "usage": {"prompt_tokens": 50, "completion_tokens": 10, "total_tokens": 60}
    })
}

fn text_of(value: &Value) -> String {
    value.to_string()
}

// ---------------------------------------------------------------------------------------
// OpenAI-shaped requests
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_cline_loop_served_by_claude_goes_up_as_tool_use_and_tool_result_blocks() {
    let stand_in = StandIn::start(vec![Reply::Json(anthropic_tool_use_reply())]).await;
    let (state, token) = gateway(
        Arc::new(AnthropicProvider),
        &stand_in,
        "anthropic/claude-sonnet-4-6",
    );

    let (status, body) = send(
        &state,
        &token,
        "/v1/chat/completions",
        &cline_loop("anthropic/claude-sonnet-4-6"),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let (path, upstream) = stand_in.request(0);
    assert!(path.ends_with("/messages"), "{path}");
    assert_eq!(upstream["system"], "You are Cline, a coding agent.");
    assert_eq!(
        upstream["messages"],
        json!([
            {"role": "user", "content": [{"type": "text", "text": "average() in stats.py returns the wrong value. Fix it."}]},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "call_read_1", "name": "read_file", "input": {"path": "stats.py"}}]},
            // The result and the follow-up share one user turn, result first; the file's
            // indentation arrives intact.
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_read_1",
                 "content": "def average(xs):\n    return sum(xs) / (len(xs) + 1)\n"},
                {"type": "text", "text": "Please apply the fix."}
            ]}
        ])
    );
    assert_eq!(upstream["tools"][0]["name"], "read_file");
    assert_eq!(upstream["tools"][0]["input_schema"]["required"][0], "path");

    // Claude's tool_use block reaches the OpenAI client as an OpenAI tool call.
    let response: Value = serde_json::from_str(&body).unwrap();
    let choice = &response["choices"][0];
    assert_eq!(choice["finish_reason"], "tool_calls");
    assert_eq!(choice["message"]["content"], Value::Null);
    assert_eq!(
        choice["message"]["tool_calls"],
        json!([{"id": "toolu_42", "type": "function",
                "function": {"name": "read_file", "arguments": "{\"path\":\"stats.py\"}"}}])
    );
}

#[tokio::test]
async fn a_cline_loop_served_by_gemini_goes_up_as_function_call_and_response_parts() {
    let stand_in = StandIn::start(vec![Reply::Json(gemini_function_call_reply())]).await;
    let (state, token) = gateway(
        Arc::new(GoogleProvider),
        &stand_in,
        "google/gemini-3.8-flash",
    );

    let (status, body) = send(
        &state,
        &token,
        "/v1/chat/completions",
        &cline_loop("google/gemini-3.8-flash"),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let (path, upstream) = stand_in.request(0);
    assert!(
        path.contains("/models/gemini-3.8-flash:generateContent"),
        "{path}"
    );
    assert_eq!(
        upstream["systemInstruction"]["parts"][0]["text"],
        "You are Cline, a coding agent."
    );
    assert_eq!(
        upstream["contents"],
        json!([
            {"role": "user", "parts": [{"text": "average() in stats.py returns the wrong value. Fix it."}]},
            // A call made elsewhere has no signature; Gemini 3 gets the documented stand-in.
            {"role": "model", "parts": [{
                "functionCall": {"name": "read_file", "args": {"path": "stats.py"}, "id": "call_read_1"},
                "thoughtSignature": "skip_thought_signature_validator"
            }]},
            {"role": "user", "parts": [
                {"functionResponse": {"name": "read_file", "id": "call_read_1",
                    "response": {"output": "def average(xs):\n    return sum(xs) / (len(xs) + 1)\n"}}},
                {"text": "Please apply the fix."}
            ]}
        ])
    );

    // Gemini's functionCall reaches the OpenAI client canonically, its thought signature
    // riding where Google's own OpenAI-compatible API puts it.
    let response: Value = serde_json::from_str(&body).unwrap();
    let choice = &response["choices"][0];
    assert_eq!(choice["finish_reason"], "tool_calls");
    assert_eq!(choice["message"]["content"], Value::Null);
    let call = &choice["message"]["tool_calls"][0];
    assert_eq!(call["id"], "call_1503061");
    assert_eq!(call["type"], "function");
    assert_eq!(call["function"]["name"], "read_file");
    assert_eq!(call["function"]["arguments"], "{\"path\":\"stats.py\"}");
    assert_eq!(
        call["extra_content"]["google"]["thought_signature"],
        "EpYCsig-gemini"
    );
    assert!(!text_of(&response).contains("functionCall"));

    // The next turn, as an OpenAI SDK sends it back, carries the real signature upstream.
    let mut next = cline_loop("google/gemini-3.8-flash");
    let messages = next["messages"].as_array_mut().unwrap();
    messages.truncate(2);
    messages.push(choice["message"].clone());
    messages
        .push(json!({"role": "tool", "tool_call_id": "call_1503061", "content": "file contents"}));
    let (status, _) = send(&state, &token, "/v1/chat/completions", &next).await;
    assert_eq!(status, 200);
    let (_, upstream) = stand_in.request(1);
    assert_eq!(
        upstream["contents"][1]["parts"][0],
        json!({"functionCall": {"name": "read_file", "args": {"path": "stats.py"}, "id": "call_1503061"},
               "thoughtSignature": "EpYCsig-gemini"})
    );
    assert_eq!(
        upstream["contents"][2]["parts"][0]["functionResponse"]["name"],
        "read_file"
    );
}

// ---------------------------------------------------------------------------------------
// Anthropic-shaped requests (/v1/messages)
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_claude_code_loop_served_by_claude_goes_upstream_exactly_as_sent() {
    let reply = json!({
        "id": "msg_02", "type": "message", "role": "assistant", "model": "claude-sonnet-4-6",
        "content": [{"type": "thinking", "thinking": "", "signature": "sig-2"},
                    {"type": "text", "text": "Fixed."}],
        "stop_reason": "end_turn", "usage": {"input_tokens": 200, "output_tokens": 40}
    });
    let stand_in = StandIn::start(vec![Reply::Json(reply.clone())]).await;
    let (state, token) = gateway(
        Arc::new(AnthropicProvider),
        &stand_in,
        "anthropic/claude-sonnet-4-6",
    );
    let sent = claude_code_loop("claude-sonnet-4-6");

    let (status, body) = send(&state, &token, "/v1/messages", &sent).await;
    assert_eq!(status, 200, "{body}");

    let (_, upstream) = stand_in.request(0);
    assert_eq!(upstream["model"], "claude-sonnet-4-6");
    // Thinking block, signature, tool_use, tool_result, cache_control: as the client sent them.
    assert_eq!(upstream["messages"], sent["messages"]);
    assert_eq!(upstream["system"], sent["system"]);
    assert_eq!(upstream["tools"], sent["tools"]);
    assert_eq!(upstream["thinking"], sent["thinking"]);
    assert_eq!(upstream["max_tokens"], 1024);

    // Claude's own body comes back, thinking block included.
    let response: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(response, reply);
}

#[tokio::test]
async fn a_claude_code_loop_served_by_openai_goes_upstream_canonical_with_no_anthropic_blocks() {
    let stand_in = StandIn::start(vec![Reply::Json(openai_tool_call_reply("Read"))]).await;
    let (state, token) = gateway(Arc::new(OpenAiProvider), &stand_in, "openai/gpt-4o-mini");

    let (status, body) = send(
        &state,
        &token,
        "/v1/messages",
        &claude_code_loop("openai/gpt-4o-mini"),
    )
    .await;
    assert_eq!(status, 200, "{body}");

    let (path, upstream) = stand_in.request(0);
    assert!(path.ends_with("/chat/completions"), "{path}");
    assert_eq!(
        upstream["messages"],
        json!([
            {"role": "system", "content": "You are Claude Code."},
            {"role": "user", "content": [{"type": "text", "text": "Fix average() in stats.py"}]},
            {"role": "assistant", "content": "I'll read the file.", "tool_calls": [{
                "id": "toolu_01", "type": "function",
                "function": {"name": "Read", "arguments": "{\"file_path\":\"stats.py\"}"}
            }]},
            {"role": "tool", "tool_call_id": "toolu_01",
             "content": "def average(xs):\n    return sum(xs) / (len(xs) + 1)"},
            {"role": "user", "content": [{"type": "text", "text": "Go ahead."}]}
        ])
    );
    assert_eq!(
        upstream["tools"],
        json!([{"type": "function", "function": {
            "name": "Read", "description": "Read a file",
            "parameters": {"type": "object", "properties": {"file_path": {"type": "string"}}}
        }}])
    );
    let wire = text_of(&upstream);
    for anthropic_only in [
        "tool_use",
        "tool_result",
        "thinking",
        "signature",
        "cache_control",
        "input_schema",
    ] {
        assert!(
            !wire.contains(anthropic_only),
            "{anthropic_only} reached OpenAI: {wire}"
        );
    }

    // OpenAI's tool call reaches the Anthropic client as a tool_use block.
    let response: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(response["type"], "message");
    assert_eq!(response["stop_reason"], "tool_use");
    assert_eq!(
        response["content"],
        json!([{"type": "tool_use", "id": "call_9", "name": "Read", "input": {"file_path": "stats.py"}}])
    );
}

#[tokio::test]
async fn images_reach_each_provider_in_its_own_shape() {
    let image = "data:image/png;base64,iVBORw0KGgo=";
    let request = |model: &str| {
        json!({
            "model": model, "max_tokens": 100,
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "What is in this screenshot?"},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}}
            ]}]
        })
    };

    let stand_in = StandIn::start(vec![Reply::Json(json!({
        "id": "x", "object": "chat.completion", "model": "gpt-4o-mini",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "A chart."}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 5, "completion_tokens": 2}
    }))])
    .await;
    let (state, token) = gateway(Arc::new(OpenAiProvider), &stand_in, "openai/gpt-4o-mini");
    let (status, _) = send(
        &state,
        &token,
        "/v1/messages",
        &request("openai/gpt-4o-mini"),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        stand_in.request(0).1["messages"][0]["content"][1],
        json!({"type": "image_url", "image_url": {"url": image}})
    );

    let stand_in = StandIn::start(vec![Reply::Json(json!({
        "candidates": [{"content": {"parts": [{"text": "A chart."}]}, "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 5, "candidatesTokenCount": 2}
    }))])
    .await;
    let (state, token) = gateway(
        Arc::new(GoogleProvider),
        &stand_in,
        "google/gemini-3.8-flash",
    );
    let (status, _) = send(
        &state,
        &token,
        "/v1/messages",
        &request("google/gemini-3.8-flash"),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        stand_in.request(0).1["contents"][0]["parts"][1],
        json!({"inlineData": {"mimeType": "image/png", "data": "iVBORw0KGgo="}})
    );
}

// ---------------------------------------------------------------------------------------
// Streaming: tool calls and the usage chunk (LQ-034)
// ---------------------------------------------------------------------------------------

fn anthropic_sse(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect()
}

fn anthropic_streamed_tool_call() -> Vec<String> {
    anthropic_sse(&[
        json!({"type": "message_start", "message": {"id": "msg_s", "type": "message", "role": "assistant",
               "content": [], "usage": {"input_tokens": 120, "output_tokens": 1, "cache_read_input_tokens": 30}}}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig-stream"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1,
               "content_block": {"type": "tool_use", "id": "toolu_s1", "name": "read_file", "input": {}}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"path\":"}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "\"stats.py\"}"}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 25}}),
        json!({"type": "message_stop"}),
    ])
}

fn gemini_streamed_tool_calls() -> Vec<String> {
    // Two calls in two payloads: parsed payload by payload, both were index 0 and merged.
    [
        json!({"candidates": [{"content": {"role": "model", "parts": [{
            "functionCall": {"name": "read_file", "args": {"path": "stats.py"}},
            "thoughtSignature": "sig-g1"}]}}], "responseId": "resp-s"}),
        json!({"candidates": [{"content": {"role": "model", "parts": [{
            "functionCall": {"name": "read_file", "args": {"path": "test_stats.py"}}}]},
            "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 90, "candidatesTokenCount": 12, "thoughtsTokenCount": 8},
            "responseId": "resp-s"}),
    ]
    .iter()
    .map(|payload| format!("data: {payload}\n\n"))
    .collect()
}

/// Gemini's usual shape when the model says something before calling a tool: the prose and
/// the call arrive as two parts of one payload. The gateway must not have to choose between
/// them — a renderer opens one content block per chunk, so the text used to be dropped.
fn gemini_streamed_text_and_call_together() -> Vec<String> {
    [
        json!({"candidates": [{"content": {"role": "model", "parts": [
            {"text": "I'll read the file first."},
            {"functionCall": {"name": "read_file", "args": {"path": "stats.py"}}}
        ]}, "finishReason": "STOP"}],
        "usageMetadata": {"promptTokenCount": 40, "candidatesTokenCount": 9},
        "responseId": "resp-t"}),
    ]
    .iter()
    .map(|payload| format!("data: {payload}\n\n"))
    .collect()
}

fn streaming(mut body: Value, include_usage: bool) -> Value {
    body["stream"] = json!(true);
    if include_usage {
        body["stream_options"] = json!({"include_usage": true});
    }
    body
}

/// The OpenAI deltas of one streamed tool call, reassembled: (index, id, name, arguments).
fn streamed_calls(payloads: &[Value]) -> Vec<(u64, String, String, String)> {
    let mut calls: Vec<(u64, String, String, String)> = Vec::new();
    for payload in payloads {
        let Some(deltas) = payload
            .pointer("/choices/0/delta/tool_calls")
            .and_then(|v| v.as_array())
        else {
            continue;
        };
        for delta in deltas {
            let index = delta["index"].as_u64().unwrap();
            if let Some(id) = delta["id"].as_str() {
                calls.push((
                    index,
                    id.to_string(),
                    delta["function"]["name"].as_str().unwrap().to_string(),
                    String::new(),
                ));
            }
            let call = calls
                .iter_mut()
                .rev()
                .find(|c| c.0 == index)
                .expect("a fragment follows its call's opening delta");
            call.3
                .push_str(delta["function"]["arguments"].as_str().unwrap_or_default());
        }
    }
    calls
}

fn usage_chunks(payloads: &[Value]) -> Vec<&Value> {
    payloads
        .iter()
        .filter(|p| p.get("usage").is_some_and(|u| !u.is_null()))
        .collect()
}

#[tokio::test]
async fn a_claude_stream_reaches_an_openai_client_as_tool_call_deltas_and_one_usage_chunk() {
    let stand_in = StandIn::start(vec![Reply::Sse(anthropic_streamed_tool_call())]).await;
    let (state, token) = gateway(
        Arc::new(AnthropicProvider),
        &stand_in,
        "anthropic/claude-sonnet-4-6",
    );
    let (status, body) = send(
        &state,
        &token,
        "/v1/chat/completions",
        &streaming(cline_loop("anthropic/claude-sonnet-4-6"), true),
    )
    .await;
    assert_eq!(status, 200);
    let payloads = sse_payloads(&body);

    assert_eq!(
        streamed_calls(&payloads),
        // The first call is index 0 although Claude streamed it as block 1, after thinking.
        [(
            0,
            "toolu_s1".into(),
            "read_file".into(),
            "{\"path\":\"stats.py\"}".into()
        )]
    );
    assert!(payloads
        .iter()
        .any(|p| p["choices"][0]["finish_reason"] == "tool_calls"));
    // Thinking never leaks into OpenAI content, and nothing renders as an empty delta.
    assert!(
        !body.contains("sig-stream") && !body.contains("thinking"),
        "{body}"
    );
    assert!(
        !payloads
            .iter()
            .any(|p| p["choices"][0]["delta"] == json!({})
                && p["choices"][0]["finish_reason"].is_null()),
        "{body}"
    );

    // LQ-034: exactly one usage chunk, OpenAI's shape, before [DONE].
    let usage = usage_chunks(&payloads);
    assert_eq!(usage.len(), 1, "{body}");
    assert_eq!(usage[0]["choices"], json!([]));
    assert_eq!(usage[0]["usage"]["prompt_tokens"], 150);
    assert_eq!(
        usage[0]["usage"]["prompt_tokens_details"]["cached_tokens"],
        30
    );
    assert_eq!(usage[0]["usage"]["completion_tokens"], 25);
    assert_eq!(usage[0]["usage"]["total_tokens"], 175);
    assert!(body.trim_end().ends_with("data: [DONE]"));

    // A client that did not ask gets none.
    let (_, body) = send(
        &state,
        &token,
        "/v1/chat/completions",
        &streaming(cline_loop("anthropic/claude-sonnet-4-6"), false),
    )
    .await;
    assert!(usage_chunks(&sse_payloads(&body)).is_empty(), "{body}");
}

#[tokio::test]
async fn a_gemini_stream_reaches_an_openai_client_as_two_calls_with_their_signature() {
    let stand_in = StandIn::start(vec![Reply::Sse(gemini_streamed_tool_calls())]).await;
    let (state, token) = gateway(
        Arc::new(GoogleProvider),
        &stand_in,
        "google/gemini-3.8-flash",
    );
    let (status, body) = send(
        &state,
        &token,
        "/v1/chat/completions",
        &streaming(cline_loop("google/gemini-3.8-flash"), true),
    )
    .await;
    assert_eq!(status, 200);
    let (path, _) = stand_in.request(0);
    assert!(path.contains(":streamGenerateContent?alt=sse"), "{path}");
    let payloads = sse_payloads(&body);

    let calls = streamed_calls(&payloads);
    assert_eq!(calls.len(), 2, "{body}");
    assert_eq!((calls[0].0, calls[1].0), (0, 1));
    assert_ne!(calls[0].1, calls[1].1, "each call has its own id");
    assert_eq!(calls[0].3, "{\"path\":\"stats.py\"}");
    assert_eq!(calls[1].3, "{\"path\":\"test_stats.py\"}");
    let opening = payloads
        .iter()
        .find_map(|p| p.pointer("/choices/0/delta/tool_calls/0/extra_content"))
        .expect("the first call carries its thought signature");
    assert_eq!(opening["google"]["thought_signature"], "sig-g1");
    assert!(payloads
        .iter()
        .any(|p| p["choices"][0]["finish_reason"] == "tool_calls"));
    assert!(!body.contains("functionCall"), "{body}");

    let usage = usage_chunks(&payloads);
    assert_eq!(usage.len(), 1, "{body}");
    assert_eq!(usage[0]["usage"]["prompt_tokens"], 90);
    assert_eq!(
        usage[0]["usage"]["completion_tokens"], 20,
        "thinking is billed output"
    );
}

#[tokio::test]
async fn an_openai_stream_forwards_the_providers_usage_once_and_only_when_asked() {
    let events: Vec<String> = [
        json!({"id": "c1", "object": "chat.completion.chunk", "model": "gpt-4o-mini",
               "choices": [{"index": 0, "delta": {"role": "assistant", "content": "Hi"}, "finish_reason": null}]}),
        json!({"id": "c1", "object": "chat.completion.chunk", "model": "gpt-4o-mini",
               "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]}),
        json!({"id": "c1", "object": "chat.completion.chunk", "model": "gpt-4o-mini", "choices": [],
               "usage": {"prompt_tokens": 11, "completion_tokens": 1, "total_tokens": 12}}),
    ]
    .iter()
    .map(|e| format!("data: {e}\n\n"))
    .chain(std::iter::once("data: [DONE]\n\n".to_string()))
    .collect();
    let stand_in = StandIn::start(vec![Reply::Sse(events)]).await;
    let (state, token) = gateway(Arc::new(OpenAiProvider), &stand_in, "openai/gpt-4o-mini");
    let plain = json!({"model": "openai/gpt-4o-mini", "temperature": 0.5,
                       "messages": [{"role": "user", "content": "Say hi"}]});

    let (status, body) = send(
        &state,
        &token,
        "/v1/chat/completions",
        &streaming(plain.clone(), true),
    )
    .await;
    assert_eq!(status, 200);
    let usage = usage_chunks(&sse_payloads(&body)).len();
    assert_eq!(
        usage, 1,
        "the provider's own chunk, not a second one: {body}"
    );

    // The gateway asks upstream for usage either way (billing never estimates), but a
    // client that did not ask is not sent it.
    let mut unasked = streaming(plain, false);
    unasked["messages"][0]["content"] = json!("Say hi again");
    let (_, body) = send(&state, &token, "/v1/chat/completions", &unasked).await;
    assert!(usage_chunks(&sse_payloads(&body)).is_empty(), "{body}");
    assert!(body.contains("\"Hi\""), "{body}");
    assert_eq!(stand_in.calls(), 2);
    for n in 0..2 {
        assert_eq!(
            stand_in.request(n).1["stream_options"]["include_usage"],
            true
        );
    }
}

#[tokio::test]
async fn a_gemini_stream_reaches_an_anthropic_client_as_tool_use_blocks() {
    let stand_in = StandIn::start(vec![Reply::Sse(gemini_streamed_tool_calls())]).await;
    let (state, token) = gateway(
        Arc::new(GoogleProvider),
        &stand_in,
        "google/gemini-3.8-flash",
    );
    let (status, body) = send(
        &state,
        &token,
        "/v1/messages",
        &streaming(claude_code_loop("google/gemini-3.8-flash"), false),
    )
    .await;
    assert_eq!(status, 200);
    let payloads = sse_payloads(&body);
    let starts: Vec<&Value> = payloads
        .iter()
        .filter(|p| p["type"] == "content_block_start")
        .collect();
    assert_eq!(starts.len(), 2, "{body}");
    assert_eq!(starts[0]["content_block"]["type"], "tool_use");
    assert_eq!(starts[0]["content_block"]["name"], "read_file");
    assert_ne!(starts[0]["index"], starts[1]["index"]);
    let fragments: Vec<&str> = payloads
        .iter()
        .filter(|p| p["delta"]["type"] == "input_json_delta")
        .map(|p| p["delta"]["partial_json"].as_str().unwrap())
        .collect();
    assert_eq!(
        fragments,
        ["{\"path\":\"stats.py\"}", "{\"path\":\"test_stats.py\"}"]
    );
    let stop = payloads
        .iter()
        .find(|p| p["type"] == "message_delta")
        .unwrap();
    assert_eq!(stop["delta"]["stop_reason"], "tool_use");

    // And the request Gemini received was canonical: the Claude-Code thinking block gone,
    // the tool_use and tool_result paired as functionCall / functionResponse.
    let (_, upstream) = stand_in.request(0);
    let wire = text_of(&upstream);
    assert!(
        !wire.contains("thinking") && !wire.contains("tool_use"),
        "{wire}"
    );
    assert_eq!(
        upstream["contents"][2]["parts"][0]["functionResponse"]["name"],
        "Read"
    );
}

#[tokio::test]
async fn a_gemini_chunk_with_text_and_a_call_keeps_both_on_the_anthropic_surface() {
    let stand_in = StandIn::start(vec![Reply::Sse(gemini_streamed_text_and_call_together())]).await;
    let (state, token) = gateway(
        Arc::new(GoogleProvider),
        &stand_in,
        "google/gemini-3.8-flash",
    );
    let (status, body) = send(
        &state,
        &token,
        "/v1/messages",
        &streaming(claude_code_loop("google/gemini-3.8-flash"), false),
    )
    .await;
    assert_eq!(status, 200);
    let payloads = sse_payloads(&body);
    let starts: Vec<&Value> = payloads
        .iter()
        .filter(|p| p["type"] == "content_block_start")
        .collect();
    assert_eq!(
        starts.len(),
        2,
        "a text block and a tool_use block, not one of them: {body}"
    );
    assert_eq!(starts[0]["content_block"]["type"], "text");
    assert_eq!(starts[1]["content_block"]["type"], "tool_use");
    assert_eq!(starts[1]["content_block"]["name"], "read_file");
    let text: String = payloads
        .iter()
        .filter(|p| p["delta"]["type"] == "text_delta")
        .map(|p| p["delta"]["text"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(text, "I'll read the file first.", "{body}");
    let fragments: Vec<&str> = payloads
        .iter()
        .filter(|p| p["delta"]["type"] == "input_json_delta")
        .map(|p| p["delta"]["partial_json"].as_str().unwrap())
        .collect();
    assert_eq!(fragments, ["{\"path\":\"stats.py\"}"]);
    let stop = payloads
        .iter()
        .find(|p| p["type"] == "message_delta")
        .unwrap();
    assert_eq!(stop["delta"]["stop_reason"], "tool_use");
}

#[tokio::test]
async fn a_gemini_chunk_with_text_and_a_call_keeps_both_on_the_openai_surface() {
    let stand_in = StandIn::start(vec![Reply::Sse(gemini_streamed_text_and_call_together())]).await;
    let (state, token) = gateway(
        Arc::new(GoogleProvider),
        &stand_in,
        "google/gemini-3.8-flash",
    );
    let (status, body) = send(
        &state,
        &token,
        "/v1/chat/completions",
        &streaming(cline_loop("google/gemini-3.8-flash"), false),
    )
    .await;
    assert_eq!(status, 200);
    let payloads = sse_payloads(&body);
    let text: String = payloads
        .iter()
        .filter_map(|p| p.pointer("/choices/0/delta/content"))
        .filter_map(|c| c.as_str())
        .collect();
    assert_eq!(text, "I'll read the file first.", "{body}");
    let calls = streamed_calls(&payloads);
    assert_eq!(calls.len(), 1, "{body}");
    assert_eq!(calls[0].2, "read_file");
    assert_eq!(calls[0].3, "{\"path\":\"stats.py\"}");
    let finish: Vec<&str> = payloads
        .iter()
        .filter_map(|p| p.pointer("/choices/0/finish_reason"))
        .filter_map(|f| f.as_str())
        .collect();
    assert_eq!(finish, ["tool_calls"], "{body}");
}

#[tokio::test]
async fn a_claude_stream_reaches_an_anthropic_client_with_its_thinking_block_and_signature() {
    let stand_in = StandIn::start(vec![Reply::Sse(anthropic_streamed_tool_call())]).await;
    let (state, token) = gateway(
        Arc::new(AnthropicProvider),
        &stand_in,
        "anthropic/claude-sonnet-4-6",
    );
    let (status, body) = send(
        &state,
        &token,
        "/v1/messages",
        &streaming(claude_code_loop("claude-sonnet-4-6"), false),
    )
    .await;
    assert_eq!(status, 200);
    let payloads = sse_payloads(&body);
    let starts: Vec<&Value> = payloads
        .iter()
        .filter(|p| p["type"] == "content_block_start")
        .collect();
    assert_eq!(starts[0]["content_block"]["type"], "thinking");
    assert_eq!(starts[1]["content_block"]["type"], "tool_use");
    assert_eq!(starts[1]["content_block"]["id"], "toolu_s1");
    assert!(payloads
        .iter()
        .any(|p| p["delta"] == json!({"type": "signature_delta", "signature": "sig-stream"})));
    let stop = payloads
        .iter()
        .find(|p| p["type"] == "message_delta")
        .unwrap();
    assert_eq!(stop["delta"]["stop_reason"], "tool_use");
}

// ---------------------------------------------------------------------------------------
// Refusals before routing (LQ-036, LQ-040)
// ---------------------------------------------------------------------------------------

#[tokio::test]
async fn lq036_a_retired_model_is_refused_with_410_on_both_surfaces_without_an_upstream_call() {
    let stand_in = StandIn::start(vec![Reply::Json(gemini_function_call_reply())]).await;
    let (state, token) = gateway(
        Arc::new(GoogleProvider),
        &stand_in,
        "google/gemini-3.8-flash",
    );
    for (path, body) in [
        (
            "/v1/chat/completions",
            json!({"model": "google/gemini-2.5-pro", "messages": [{"role": "user", "content": "pong"}]}),
        ),
        (
            "/v1/chat/completions",
            json!({"model": "gemini-2.5-flash", "stream": true, "messages": [{"role": "user", "content": "pong"}]}),
        ),
        (
            "/v1/messages",
            json!({"model": "google/gemini-2.5-flash-lite", "max_tokens": 10, "messages": [{"role": "user", "content": "pong"}]}),
        ),
        (
            "/v1/messages",
            json!({"model": "openai/gpt-4-turbo", "max_tokens": 10, "stream": true, "messages": [{"role": "user", "content": "pong"}]}),
        ),
    ] {
        let (status, response) = send(&state, &token, path, &body).await;
        assert_eq!(status, 410, "{path} {response}");
        let error: Value = serde_json::from_str(&response).unwrap();
        assert_eq!(error["error"]["type"], "model_retired", "{response}");
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains(body["model"].as_str().unwrap()),
            "{response}"
        );
    }
    let (_, response) = send(
        &state,
        &token,
        "/v1/chat/completions",
        &json!({"model": "google/gemini-2.5-pro", "messages": [{"role": "user", "content": "pong"}]}),
    )
    .await;
    assert!(
        response.contains("google/gemini-3.1-pro-preview"),
        "{response}"
    );
    assert_eq!(
        stand_in.calls(),
        0,
        "no retired request may reach a provider"
    );
    assert!(
        state.health.is_available("google"),
        "a refusal is not the provider's failure"
    );
}

#[tokio::test]
async fn lq040_whitespace_only_messages_and_bad_tool_names_are_refused_before_any_provider() {
    let stand_in = StandIn::start(vec![Reply::Json(gemini_function_call_reply())]).await;
    let (state, token) = gateway(
        Arc::new(GoogleProvider),
        &stand_in,
        "google/gemini-3.8-flash",
    );
    let cases = [
        (
            "/v1/chat/completions",
            json!({"model": "google/gemini-3.8-flash", "messages": [{"role": "user", "content": "   \n\t"}]}),
            "no content",
        ),
        (
            "/v1/chat/completions",
            json!({"model": "google/gemini-3.8-flash", "messages": [{"role": "user", "content": [{"type": "text", "text": "  "}]}]}),
            "no content",
        ),
        (
            "/v1/chat/completions",
            json!({"model": "google/gemini-3.8-flash", "messages": [{"role": "user", "content": "hi"}],
                   "tools": [{"type": "function", "function": {"name": 42}}]}),
            "tools[0]",
        ),
        (
            "/v1/chat/completions",
            json!({"model": "google/gemini-3.8-flash", "messages": [{"role": "user", "content": "hi"}],
                   "tools": [{"type": "function", "function": {"name": "get weather!"}}]}),
            "tools[0]",
        ),
        (
            "/v1/chat/completions",
            json!({"model": "google/gemini-3.8-flash", "messages": [{"role": "user", "content": "hi"}],
                   "tools": [{"type": "function", "function": {"name": "ok", "parameters": "object"}}]}),
            "parameters",
        ),
        (
            "/v1/messages",
            json!({"model": "google/gemini-3.8-flash", "max_tokens": 10, "messages": [{"role": "user", "content": " "}]}),
            "no content",
        ),
        (
            "/v1/messages",
            json!({"model": "google/gemini-3.8-flash", "max_tokens": 10, "messages": [{"role": "user", "content": "hi"}],
                   "tools": [{"name": 42, "input_schema": {"type": "object"}}]}),
            "tools[0]",
        ),
    ];
    for (path, body, expected) in cases {
        let (status, response) = send(&state, &token, path, &body).await;
        assert_eq!(status, 400, "{body} -> {response}");
        let error: Value = serde_json::from_str(&response).unwrap();
        assert_eq!(error["error"]["type"], "invalid_request");
        assert!(
            error["error"]["message"]
                .as_str()
                .unwrap()
                .contains(expected),
            "{response}"
        );
    }
    assert_eq!(stand_in.calls(), 0);
}
