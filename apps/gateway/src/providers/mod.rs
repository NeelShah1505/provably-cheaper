//! Provider adapters.
//!
//! Each upstream (OpenAI, Anthropic, Google, and anything OpenAI-compatible) implements
//! [`Provider`]. `MASTER_BUILD.md` Part 8 defines the trait and the rollout order.
//!
//! # Why translation is split from transport
//!
//! Every adapter exposes two **pure** functions — [`Provider::build_body`] and
//! [`Provider::parse_response`] — alongside the async `chat`. Request and response
//! translation is where provider bugs actually live, and keeping it free of I/O means the
//! golden-file tests in `tests/` can pin the exact JSON we send and the exact parsing of
//! what we get back, with no network and no mocking framework.

pub mod anthropic;
pub mod bedrock;
pub mod compat;
pub mod custom;
pub mod deepseek;
pub mod google;
pub mod grok;
pub mod groq;
pub mod minimax;
pub mod mistral;
pub mod mock;
pub mod moonshot;
pub mod nvidia;
pub mod openai;
pub mod openrouter;
pub mod pool;
pub mod qwen;
pub mod sse;
pub mod stream_timeouts;
pub mod vertex;
pub mod zai;

pub use stream_timeouts::StreamTimeouts;

use crate::config::Config;
use crate::error::{AegisError, Result};
use crate::types::{NormalizedRequest, NormalizedResponse, StreamChunk};
use async_trait::async_trait;
use futures::Stream;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// A stream of response chunks.
pub type ChunkStream = Pin<Box<dyn Stream<Item = Result<StreamChunk>> + Send>>;

/// Credentials for one upstream call.
///
/// Constructed per request from either the org's decrypted BYOK credential or a key from
/// our shared free-tier pool. Never logged, never serialized.
#[derive(Clone)]
pub struct Credential {
    /// The provider API key in plaintext. Lives only in memory, only for this request.
    pub api_key: String,
    /// Override base URL, for custom endpoints and self-hosted deployments.
    pub base_url: Option<String>,
}

impl Credential {
    /// Construct from a plaintext key.
    pub fn new(api_key: impl Into<String>) -> Credential {
        Credential {
            api_key: api_key.into(),
            base_url: None,
        }
    }

    /// Construct with a custom base URL.
    pub fn with_base_url(api_key: impl Into<String>, base_url: impl Into<String>) -> Credential {
        Credential {
            api_key: api_key.into(),
            base_url: Some(base_url.into()),
        }
    }
}

// A manual Debug impl: the derived one would print the key, and a stray `{:?}` in an
// error path is exactly how credentials end up in logs.
impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("api_key", &"[REDACTED]")
            .field("base_url", &self.base_url)
            .finish()
    }
}

/// One upstream provider.
#[async_trait]
pub trait Provider: Send + Sync {
    /// Stable provider identifier, matching `provider_credentials.provider`.
    fn id(&self) -> &'static str;

    /// Models this adapter can serve, as bare names.
    fn supported_models(&self) -> &[&'static str];

    /// Default API base URL.
    fn default_base_url(&self) -> &'static str;

    /// Translate a normalised request into this provider's request body. Pure.
    fn build_body(&self, request: &NormalizedRequest, model: &str) -> serde_json::Value;

    /// Translate a provider response body back into our normalised form. Pure.
    fn parse_response(&self, body: &serde_json::Value) -> Result<NormalizedResponse>;

    /// Parse one SSE `data:` line from a streaming response. Pure.
    ///
    /// Returns `Ok(None)` for lines that carry no content (keep-alives, terminators).
    fn parse_stream_chunk(&self, data: &str) -> Result<Option<StreamChunk>>;

    /// The chat completions path appended to the base URL.
    fn chat_path(&self, model: &str) -> String;

    /// Authentication headers for this provider.
    fn auth_headers(&self, credential: &Credential) -> Vec<(String, String)>;

    /// True when this adapter can serve `model`.
    fn supports(&self, model: &str) -> bool {
        let bare = model.split_once('/').map(|(_, m)| m).unwrap_or(model);
        self.supported_models().contains(&bare)
    }

    /// Execute a non-streaming chat completion.
    ///
    /// `idempotency_key`, when the caller supplies one, is sent as an `Idempotency-Key`
    /// header. OpenAI and Anthropic both honour it server-side: a retried request that
    /// carries the same key as a prior attempt returns the prior attempt's result instead
    /// of executing again. Without it, a request that times out on our side *after* the
    /// provider actually finished has no way to be recognised as a duplicate, and the
    /// automatic retry above this call bills the same logical request twice against our
    /// own provider account — invisible to any customer, real against our own COGS.
    /// Providers with no such mechanism (Gemini, most OpenAI-compatible aggregators)
    /// simply receive and ignore an unrecognised header, so this is safe to send
    /// unconditionally rather than gated per provider. Found in the enterprise readiness
    /// audit.
    async fn chat(
        &self,
        http: &reqwest::Client,
        request: &NormalizedRequest,
        model: &str,
        credential: &Credential,
        timeout: Duration,
        idempotency_key: Option<&str>,
    ) -> Result<NormalizedResponse> {
        let base = credential
            .base_url
            .as_deref()
            .unwrap_or_else(|| self.default_base_url());
        let url = format!("{}{}", base.trim_end_matches('/'), self.chat_path(model));

        let mut builder = http
            .post(&url)
            .timeout(timeout)
            .json(&self.build_body(request, model));
        for (name, value) in with_idempotency_key(self.auth_headers(credential), idempotency_key) {
            builder = builder.header(name, value);
        }

        let response = builder.send().await.map_err(|e| {
            if e.is_timeout() {
                AegisError::ProviderTimeout(timeout.as_secs())
            } else {
                AegisError::Provider {
                    provider: self.id().to_string(),
                    status: 502,
                    // `e` renders the URL but never headers, so no key can appear here.
                    message: e.to_string(),
                }
            }
        })?;

        let status = response.status();
        let retry_after = retry_after_header(response.headers());
        let body = response.text().await.unwrap_or_default();

        if !status.is_success() {
            return Err(AegisError::Provider {
                provider: self.id().to_string(),
                status: status.as_u16(),
                message: with_retry_after(extract_provider_error(&body), status, retry_after),
            });
        }

        let json: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| AegisError::Provider {
                provider: self.id().to_string(),
                status: 502,
                message: format!("unparseable response: {e}"),
            })?;

        self.parse_response(&json)
    }

    /// Execute a streaming chat completion.
    ///
    /// See [`Provider::chat`]'s doc comment for what `idempotency_key` is for. It applies
    /// here too: `open_stream_with_fallback` retries opening a stream exactly like
    /// `call_with_retries` retries a non-streaming call, so the same double-billing risk
    /// exists on this path.
    ///
    /// `timeouts` rather than `chat`'s single whole-request timeout: one deadline on the
    /// whole exchange cut every long stream off mid-answer (audit A-016). See
    /// [`stream_timeouts`] for the three limits a stream gets instead. Every HTTP adapter
    /// enforces them through [`openai::open_stream`].
    async fn chat_stream(
        &self,
        http: &reqwest::Client,
        request: &NormalizedRequest,
        model: &str,
        credential: &Credential,
        timeouts: StreamTimeouts,
        idempotency_key: Option<&str>,
    ) -> Result<ChunkStream>;
}

/// Build the shared HTTP client every provider call goes through.
///
/// One client for the whole process, so connections to each provider are pooled across
/// requests. A fresh client per request would add a TLS handshake to every upstream call
/// and blow the latency budget entirely.
///
/// The client-wide `timeout` is only a default for requests that set none of their own.
/// Every provider call sets one: a non-streaming call its provider timeout, a streaming
/// call its overall ceiling ([`StreamTimeouts::max`]). The streaming one must replace the
/// default, not inherit it. A reqwest timeout spans the whole response body, so this
/// default (the reasoning timeout, 120 s) would otherwise cut every stream that ran past
/// it, which is audit A-016 again with a longer fuse.
///
/// In the library rather than `main.rs` so that tests can build the exact client
/// production uses: a test on `reqwest::Client::new()`, which has no timeout at all, can
/// never see that interaction.
pub fn build_http_client(config: &Config) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .pool_max_idle_per_host(32)
        .pool_idle_timeout(Duration::from_secs(90))
        .timeout(config.provider_timeout_reasoning)
        .connect_timeout(Duration::from_secs(10))
        .user_agent(concat!("aegis-gateway/", env!("CARGO_PKG_VERSION")))
        .build()
}

/// Marker appended to a rate-limited provider error's message when the provider sent a
/// `Retry-After`. `AegisError::Provider` has no field for it (and fifty-odd construction
/// sites), so the hint travels in the message, where [`retry_after_of`] reads it back.
///
/// Round 4 changed it from `" (retry after 60s)"`, which was prose an upstream aggregator
/// could plausibly put in its own 429 body — and then Aegis read another gateway's text as
/// its own marker and cooled the credential for up to [`MAX_RETRY_AFTER_SECS`] on a
/// provider that had asked for nothing. This spelling is a machine token, the parse is
/// anchored to the end of the string, and [`strip_retry_after_marker`] takes it off before
/// the message reaches the caller, so no customer reads it either.
const RETRY_AFTER_MARKER: &str = " [aegis-retry-after=";

/// Longest `Retry-After` honoured, seconds: anything longer is past every request deadline
/// and is better answered by failing over.
const MAX_RETRY_AFTER_SECS: u64 = 60;

/// A `Retry-After` header in delta-seconds form (the form providers send on 429s).
pub fn retry_after_header(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<u64>()
        .ok()
        .map(|secs| Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS)))
}

/// `message`, with the provider's `Retry-After` noted on a 429.
pub fn with_retry_after(
    message: String,
    status: reqwest::StatusCode,
    retry_after: Option<Duration>,
) -> String {
    match retry_after {
        Some(after) if status.as_u16() == 429 => {
            format!("{message}{RETRY_AFTER_MARKER}{}s]", after.as_secs())
        }
        _ => message,
    }
}

/// The `Retry-After` a rate-limited provider error carries, if any (see
/// [`with_retry_after`]). Routing v2's retry delay is never shorter than it.
pub fn retry_after_of(error: &AegisError) -> Option<Duration> {
    let AegisError::Provider {
        status: 429,
        message,
        ..
    } = error
    else {
        return None;
    };
    // Anchored to the end: the marker is the last thing `with_retry_after` writes, so
    // anything that merely *contains* the token mid-message is a provider's own text and
    // is not read as Aegis's hint.
    let body = message.strip_suffix("s]")?;
    let tail = &body[body.rfind(RETRY_AFTER_MARKER)? + RETRY_AFTER_MARKER.len()..];
    let secs: u64 = tail.parse().ok()?;
    Some(Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS)))
}

/// `message` without the [`RETRY_AFTER_MARKER`] the adapters append, for the copy the
/// caller reads. A provider error's message is shown to the customer verbatim, and Aegis's
/// own internal retry hint is not part of what their provider said.
pub fn strip_retry_after_marker(message: &str) -> &str {
    let Some(body) = message.strip_suffix("s]") else {
        return message;
    };
    match body.rfind(RETRY_AFTER_MARKER) {
        Some(at) if body[at + RETRY_AFTER_MARKER.len()..].parse::<u64>().is_ok() => &message[..at],
        _ => message,
    }
}

/// Append an `Idempotency-Key` header when the caller supplied one.
///
/// One place for this rather than repeating the `if let Some` in every adapter's
/// `chat_stream`, all of which build their headers the same way before calling
/// [`openai::open_stream`].
pub fn with_idempotency_key(
    mut headers: Vec<(String, String)>,
    idempotency_key: Option<&str>,
) -> Vec<(String, String)> {
    if let Some(key) = idempotency_key {
        headers.push(("Idempotency-Key".to_string(), key.to_string()));
    }
    headers
}

/// Room a thinking model gets on top of the answer budget a caller set.
///
/// Gemini 2.5+ and OpenAI's reasoning models count their hidden reasoning against the same
/// output limit as the answer. Requests written for ordinary chat models size `max_tokens`
/// for the answer alone, so on a thinking model the reasoning ate the budget and the answer
/// came back truncated or empty (LQ-026). Reasoning tokens are billed only when generated,
/// so the allowance costs nothing unless the model uses it; budget reservations are still
/// sized from `max_tokens`, so a hard cap can be overshot by at most this allowance at the
/// model's output price per in-flight request.
pub const REASONING_ALLOWANCE_TOKENS: u32 = 4096;

/// The id a provider's own API knows a model by.
///
/// Inside the gateway a model is named canonically, `provider/model` (`openai/gpt-5`),
/// because two providers can offer models with the same bare name. The provider's API only
/// knows the bare name: OpenAI answers `400 invalid model ID` for `openai/gpt-5` and
/// Anthropic `404 model: anthropic/claude-…`. Live QA on 2026-10-25 found exactly that on
/// every direct OpenAI and Anthropic call (LQ-001), because those two adapters sent the
/// canonical id verbatim while the others stripped it themselves.
///
/// Only the adapter's *own* prefix is removed: OpenRouter's native ids are themselves
/// `vendor/model`, so `openai/gpt-5` sent to the OpenRouter adapter must stay as it is.
pub fn native_model_id<'a>(provider_id: &str, model: &'a str) -> &'a str {
    model
        .strip_prefix(provider_id)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(model)
}

/// Translate common non-English (notably Chinese from Zhipu/BigModel/Qwen) error messages
/// into actionable English explanations with the original message attached.
pub fn translate_provider_message(msg: &str) -> String {
    if msg.contains("账户欠费") || msg.contains("无可用资源包") {
        format!("{msg} (Account has insufficient balance or no available resource pack; please top up your provider account)")
    } else if msg.contains("API Key不存在")
        || msg.contains("API Key 不存在")
        || msg.contains("ApiKey不存在")
    {
        format!("{msg} (API key does not exist on this endpoint. If using a Z.ai global account, ensure base URL is https://api.z.ai/api/paas/v4)")
    } else if msg.contains("身份验证失败") {
        format!("{msg} (Authentication failed: invalid or expired API key for this endpoint)")
    } else if msg.contains("不支持关闭思考") {
        format!("{msg} (This model requires Deep Thinking mode and cannot disable thinking)")
    } else if msg.contains("模型不存在") {
        format!("{msg} (Model does not exist on this provider account; verify model ID or account permissions)")
    } else if msg.contains("参数非法") || msg.contains("参数错误") {
        format!("{msg} (Invalid request parameter for upstream provider)")
    } else if msg.contains("达到速率限制") || msg.contains("频率过高") {
        format!("{msg} (Rate limit reached on provider)")
    } else if msg.contains("模型当前访问量过大") {
        format!("{msg} (Model is experiencing high upstream traffic; please retry shortly)")
    } else if msg.contains("系统检测到内容包含不安全或敏感信息") {
        format!("{msg} (Content flagged by provider safety filters)")
    } else {
        msg.to_string()
    }
}

/// Pull a human-readable message out of a provider error body.
///
/// Providers disagree on the shape (`error.message`, `message`, `error` as a bare
/// string), and a caller debugging a 400 needs the actual reason, not `"see upstream"`.
pub fn extract_provider_error(body: &str) -> String {
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(body) {
        for path in [
            json.pointer("/error/message"),
            json.pointer("/error"),
            json.pointer("/message"),
            json.pointer("/detail"),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(text) = path.as_str() {
                return crate::telemetry::redact(&translate_provider_message(text));
            }
        }
    }
    // Fall back to a bounded, redacted slice of the raw body.
    let trimmed: String = body.chars().take(500).collect();
    crate::telemetry::redact(&translate_provider_message(&trimmed))
}

/// Registry of available adapters.
#[derive(Default)]
pub struct ProviderRegistry {
    providers: HashMap<String, Arc<dyn Provider>>,
}

impl ProviderRegistry {
    /// An empty registry.
    pub fn new() -> ProviderRegistry {
        ProviderRegistry::default()
    }

    /// Register an adapter.
    pub fn register(&mut self, provider: Arc<dyn Provider>) {
        self.providers.insert(provider.id().to_string(), provider);
    }

    /// Look up by provider id.
    pub fn get(&self, id: &str) -> Option<Arc<dyn Provider>> {
        self.providers.get(id).cloned()
    }

    /// The adapter for a canonical `provider/model` id.
    pub fn for_model(&self, model_id: &str) -> Option<Arc<dyn Provider>> {
        if let Some((provider_id, _)) = model_id.split_once('/') {
            if let Some(provider) = self.get(provider_id) {
                return Some(provider);
            }
        }
        // Bare model name: find any adapter claiming it.
        self.providers
            .values()
            .find(|p| p.supports(model_id))
            .cloned()
    }

    /// Registered provider ids, sorted.
    pub fn ids(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self.providers.keys().map(|k| k.as_str()).collect();
        ids.sort_unstable();
        ids
    }

    /// Number of registered adapters.
    pub fn len(&self) -> usize {
        self.providers.len()
    }

    /// True when nothing is registered.
    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
    }

    /// Registry with every shipped adapter.
    ///
    /// Phase 1 adapters (openai, anthropic, google, custom) plus the Phase 5 expansion
    /// (openrouter, moonshot, deepseek, mistral, groq).
    pub fn with_builtins() -> ProviderRegistry {
        let mut registry = ProviderRegistry::new();
        registry.register(Arc::new(openai::OpenAiProvider));
        registry.register(Arc::new(anthropic::AnthropicProvider));
        registry.register(Arc::new(google::GoogleProvider));
        registry.register(Arc::new(custom::CustomProvider));
        registry.register(Arc::new(openrouter::OpenRouterProvider));
        registry.register(Arc::new(moonshot::MoonshotProvider));
        registry.register(Arc::new(deepseek::DeepSeekProvider));
        registry.register(Arc::new(mistral::MistralProvider));
        registry.register(Arc::new(groq::GroqProvider));
        registry.register(Arc::new(vertex::VertexProvider::new()));
        registry.register(Arc::new(zai::ZaiProvider));
        registry.register(Arc::new(nvidia::NvidiaProvider));
        registry.register(Arc::new(bedrock::BedrockProvider));
        registry.register(Arc::new(minimax::MiniMaxProvider));
        registry.register(Arc::new(grok::GrokProvider));
        registry.register(Arc::new(qwen::QwenProvider));
        registry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_model_id_strips_only_the_adapters_own_prefix() {
        assert_eq!(native_model_id("openai", "openai/gpt-5"), "gpt-5");
        assert_eq!(native_model_id("openai", "gpt-5"), "gpt-5");
        assert_eq!(
            native_model_id("anthropic", "anthropic/claude-sonnet-4-6"),
            "claude-sonnet-4-6"
        );
        // OpenRouter's own ids are vendor/model and must survive.
        assert_eq!(
            native_model_id("openrouter", "openai/gpt-5"),
            "openai/gpt-5"
        );
        assert_eq!(
            native_model_id("openrouter", "openrouter/openai/gpt-5"),
            "openai/gpt-5"
        );
        // A prefix that merely starts with the provider id is not the provider's prefix.
        assert_eq!(
            native_model_id("openai", "openai-compat/x"),
            "openai-compat/x"
        );
    }

    /// Run `provider.chat` against a local stand-in for its API and return the JSON body
    /// the provider would have received.
    async fn body_sent_upstream(
        provider: &dyn Provider,
        canonical_model: &str,
    ) -> serde_json::Value {
        use axum::{routing::post, Json, Router};
        let seen = Arc::new(std::sync::Mutex::new(None::<serde_json::Value>));
        let record = {
            let seen = Arc::clone(&seen);
            move |Json(body): Json<serde_json::Value>| {
                let seen = Arc::clone(&seen);
                async move {
                    *seen.lock().unwrap() = Some(body);
                    // Valid for both shapes: OpenAI reads `choices`, Anthropic `content`.
                    Json(serde_json::json!({
                        "id": "x", "model": "m", "role": "assistant", "type": "message",
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "pong"}, "finish_reason": "stop"}],
                        "content": [{"type": "text", "text": "pong"}],
                        "stop_reason": "end_turn",
                        "usage": {"prompt_tokens": 3, "completion_tokens": 1, "input_tokens": 3, "output_tokens": 1}
                    }))
                }
            }
        };
        let app = Router::new()
            .route("/chat/completions", post(record.clone()))
            .route("/messages", post(record));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let request = NormalizedRequest::simple(canonical_model, "Reply with: pong");
        let credential = Credential::with_base_url("test-key", format!("http://{address}"));
        provider
            .chat(
                &reqwest::Client::new(),
                &request,
                canonical_model,
                &credential,
                Duration::from_secs(5),
                None,
            )
            .await
            .expect("the stand-in answers 200");
        let body = seen.lock().unwrap().take();
        body.expect("the adapter called its API")
    }

    #[test]
    fn a_rate_limit_retry_after_survives_into_the_error_and_back() {
        let message = with_retry_after(
            "slow down".into(),
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            Some(Duration::from_secs(7)),
        );
        let error = AegisError::Provider {
            provider: "openai".into(),
            status: 429,
            message,
        };
        assert_eq!(retry_after_of(&error), Some(Duration::from_secs(7)));
        // Only a 429 carries it, and a missing hint is none.
        assert_eq!(
            with_retry_after(
                "boom".into(),
                reqwest::StatusCode::BAD_GATEWAY,
                Some(Duration::from_secs(7))
            ),
            "boom"
        );
        let plain = AegisError::Provider {
            provider: "openai".into(),
            status: 429,
            message: "slow down".into(),
        };
        assert_eq!(retry_after_of(&plain), None);
    }

    #[test]
    fn an_upstreams_own_retry_prose_is_not_read_as_aegiss_marker() {
        // Track R review round 4: the marker used to be the prose " (retry after 60s)", so
        // an aggregator whose 429 body formats its errors the same way had its text read
        // as Aegis's own hint and cooled the credential for a minute on a provider that
        // asked for none. The marker is now a machine token anchored to the end of the
        // message, and the caller never sees it.
        for body in [
            "quota exceeded (retry after 60s)",
            "quota exceeded [aegis-retry-after=60s] and then some",
            "quota exceeded [aegis-retry-after=soons]",
        ] {
            let error = AegisError::Provider {
                provider: "openrouter".into(),
                status: 429,
                message: body.to_string(),
            };
            assert_eq!(retry_after_of(&error), None, "{body}");
            assert_eq!(strip_retry_after_marker(body), body, "{body}");
        }

        let ours = with_retry_after(
            "slow down".into(),
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            Some(Duration::from_secs(30)),
        );
        assert_eq!(strip_retry_after_marker(&ours), "slow down");
        assert!(
            !AegisError::Provider {
                provider: "openai".into(),
                status: 429,
                message: ours,
            }
            .client_message()
            .contains("aegis-retry-after"),
            "Aegis's retry bookkeeping is not part of the provider's message to the caller"
        );
    }

    #[tokio::test]
    async fn lq001_openai_and_anthropic_receive_their_native_model_ids() {
        // Live QA: OpenAI answered `400 invalid model ID` and Anthropic `404 model:
        // anthropic/claude-…` because the canonical id went upstream verbatim.
        let body = body_sent_upstream(&openai::OpenAiProvider, "openai/gpt-4o-mini").await;
        assert_eq!(body["model"], "gpt-4o-mini");

        let body =
            body_sent_upstream(&anthropic::AnthropicProvider, "anthropic/claude-sonnet-4-6").await;
        assert_eq!(body["model"], "claude-sonnet-4-6");

        // OpenRouter shares OpenAI's body builder but its ids keep the vendor prefix.
        let body = body_sent_upstream(&openrouter::OpenRouterProvider, "openai/gpt-4o-mini").await;
        assert_eq!(body["model"], "openai/gpt-4o-mini");
        // ...and our own `openrouter/` prefix (discovered OpenRouter rows) never goes out,
        // while OpenRouter's own one-segment ids keep theirs.
        let body =
            body_sent_upstream(&openrouter::OpenRouterProvider, "openrouter/openai/gpt-4o").await;
        assert_eq!(body["model"], "openai/gpt-4o");
        let body = body_sent_upstream(&openrouter::OpenRouterProvider, "openrouter/auto").await;
        assert_eq!(body["model"], "openrouter/auto");
    }

    #[test]
    fn builtin_registry_has_every_shipped_provider() {
        let registry = ProviderRegistry::with_builtins();
        for expected in [
            "openai",
            "anthropic",
            "google",
            "custom",
            "openrouter",
            "moonshot",
            "deepseek",
            "mistral",
            "groq",
            "vertex",
            "zai",
            "nvidia",
            "bedrock",
            "minimax",
            "grok",
            "qwen",
        ] {
            assert!(
                registry.get(expected).is_some(),
                "missing provider: {expected}"
            );
        }
        assert_eq!(registry.len(), 16);
    }

    #[test]
    fn canonical_model_ids_route_to_their_provider() {
        let registry = ProviderRegistry::with_builtins();
        assert_eq!(registry.for_model("openai/gpt-4o").unwrap().id(), "openai");
        assert_eq!(
            registry
                .for_model("anthropic/claude-sonnet-4-5")
                .unwrap()
                .id(),
            "anthropic"
        );
        assert_eq!(
            registry.for_model("google/gemini-2.5-flash").unwrap().id(),
            "google"
        );
    }

    #[test]
    fn bare_model_names_resolve_to_a_capable_provider() {
        let registry = ProviderRegistry::with_builtins();
        assert_eq!(registry.for_model("gpt-4o").unwrap().id(), "openai");
    }

    #[test]
    fn unknown_models_resolve_to_nothing() {
        let registry = ProviderRegistry::with_builtins();
        assert!(registry.for_model("nonexistent/model-x").is_none());
    }

    #[test]
    fn credential_debug_never_prints_the_key() {
        // The whole reason for the manual Debug impl.
        let credential = Credential::new("sk-proj-supersecret-value-here");
        let rendered = format!("{credential:?}");
        assert!(!rendered.contains("supersecret"), "{rendered}");
        assert!(rendered.contains("[REDACTED]"));
    }

    #[test]
    fn provider_errors_are_extracted_from_every_common_shape() {
        assert_eq!(
            extract_provider_error(r#"{"error":{"message":"invalid model"}}"#),
            "invalid model"
        );
        assert_eq!(
            extract_provider_error(r#"{"error":"quota exceeded"}"#),
            "quota exceeded"
        );
        assert_eq!(
            extract_provider_error(r#"{"message":"bad request"}"#),
            "bad request"
        );
        assert_eq!(
            extract_provider_error(r#"{"detail":"not found"}"#),
            "not found"
        );
    }

    #[test]
    fn provider_error_extraction_redacts_leaked_credentials() {
        // Providers sometimes echo the offending key back in the error message.
        let body =
            r#"{"error":{"message":"Incorrect API key provided: sk-proj-abcdefghijklmnop123456"}}"#;
        let extracted = extract_provider_error(body);
        assert!(!extracted.contains("abcdefghijklmnop"), "{extracted}");
        assert!(extracted.contains("[REDACTED]"));
    }

    #[test]
    fn unparseable_error_bodies_are_bounded_and_safe() {
        let huge = "x".repeat(10_000);
        let extracted = extract_provider_error(&huge);
        assert!(extracted.len() <= 500);

        assert_eq!(extract_provider_error(""), "");
        assert_eq!(
            extract_provider_error("<html>502 Bad Gateway</html>"),
            "<html>502 Bad Gateway</html>"
        );
    }

    #[test]
    fn supports_matches_bare_and_qualified_names() {
        let provider = openai::OpenAiProvider;
        assert!(provider.supports("gpt-4o"));
        assert!(provider.supports("openai/gpt-4o"));
        assert!(!provider.supports("claude-sonnet-4-5"));
    }
}
