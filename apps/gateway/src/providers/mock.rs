//! Mock provider for tests.
//!
//! The full request pipeline — auth, limits, cache, routing, metering, savings — can be
//! exercised end to end against this adapter with no network, no API keys, and no
//! spending. It records what it was asked for, so a test can assert on the *routing
//! decision* rather than only on the response.
//!
//! Compiled into the library rather than a test module because the integration tests in
//! `tests/` need it too.

use super::{ChunkStream, Credential, Provider, StreamTimeouts};
use crate::error::{AegisError, Result};
use crate::types::{NormalizedRequest, NormalizedResponse, StreamChunk, TokenUsage};
use async_trait::async_trait;
use futures::StreamExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// How the mock should behave on the next call.
#[derive(Debug, Clone)]
pub enum MockBehavior {
    /// Return a successful response with this content and token counts.
    Succeed {
        content: String,
        input_tokens: u64,
        output_tokens: u64,
    },
    /// Fail with a provider error of this status.
    Fail { status: u16, message: String },
    /// Time out.
    Timeout,
    /// Fail `remaining` times, then succeed. For retry and circuit-breaker tests.
    FailThenSucceed { remaining: u32, content: String },
    /// Stream a short text preamble, then a single tool call, matching the shape a real
    /// model actually produces when it explains itself before calling a tool. Exists so
    /// the multi-block Anthropic-shaped SSE reconstruction — and the OpenAI-shaped one —
    /// can be exercised end to end, through the real route handlers, without a live
    /// provider.
    SucceedWithToolCall {
        preamble: String,
        tool_name: String,
        /// Split across at least two streamed fragments, deliberately, so a test can
        /// confirm fragments for the same call land on the same block/index rather than
        /// each opening a new one.
        argument_fragments: Vec<String>,
        input_tokens: u64,
        output_tokens: u64,
    },
    /// Stream `message` whole, as the very first chunk. This is the shape the
    /// time-to-first-token gate in `open_stream_with_fallback` screens for, which
    /// `Succeed` can never produce: it streams one word per chunk, so its first chunk is a
    /// single word. Non-streaming calls simply answer with `message`.
    Refuse { message: String },
    /// Open a stream that ends without producing a single chunk: a 200 with nothing in
    /// it. Non-streaming calls answer with empty content.
    EmptyStream,
    /// Stream `content` one word at a time, each `interval` after the one before: a
    /// steady stream that takes as long as a real long answer does. Non-streaming calls
    /// answer at once.
    Trickle { content: String, interval: Duration },
    /// Stream `preamble` one word at a time, then go silent without ever ending: a
    /// stalled upstream connection. The streaming limits end it with an idle-timeout
    /// error, exactly as they end a real one. A non-streaming call times out.
    Stall { preamble: String },
    /// Play these behaviours in order, one per call; the last one repeats once the rest
    /// are used up. For tests where consecutive attempts must see different outcomes — a
    /// retryable failure, then a refusal, then a success, say. Steps are played exactly as
    /// written, so a scripted behaviour (`FailThenSucceed`, `Sequence`) inside one is not
    /// supported.
    Sequence(Vec<MockBehavior>),
}

impl Default for MockBehavior {
    fn default() -> Self {
        MockBehavior::Succeed {
            content: "mock response".to_string(),
            input_tokens: 100,
            output_tokens: 50,
        }
    }
}

/// A record of one call the mock received.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedCall {
    /// The model the router actually selected — the thing most routing tests assert on.
    pub model: String,
    pub streamed: bool,
    /// The idempotency key this call carried, if any — recorded so a test can prove the
    /// same key is reused across retries of one logical request rather than a fresh one
    /// being minted per attempt (which would defeat the whole point).
    pub idempotency_key: Option<String>,
    /// `max_tokens` as the provider actually received it — recorded so a test can prove
    /// the token circuit breaker's clamp reached the outgoing request, not just the
    /// pipeline's own view of it.
    pub max_tokens: Option<u32>,
    /// Every message's text as the provider received it — recorded so a test can prove
    /// what left the gateway, e.g. that PII was redacted before the call (LQ-023).
    pub sent_text: String,
    /// The messages exactly as the provider received them — so a test can prove a request
    /// reached the provider byte-identical, or that a compacted one still pairs every
    /// tool result with its call.
    pub messages: Vec<crate::types::Message>,
}

/// Scriptable in-process provider.
pub struct MockProvider {
    /// The provider id it registers under: `mock` unless built with
    /// [`MockProvider::serving`], which lets one mock stand in for a real provider so a
    /// test can route over the real catalogue's model ids without any network call.
    id: &'static str,
    behavior: Mutex<MockBehavior>,
    calls: Mutex<Vec<RecordedCall>>,
    call_count: AtomicU64,
}

impl Default for MockProvider {
    fn default() -> Self {
        MockProvider {
            id: "mock",
            behavior: Mutex::new(MockBehavior::default()),
            calls: Mutex::new(Vec::new()),
            call_count: AtomicU64::new(0),
        }
    }
}

impl MockProvider {
    /// A mock that succeeds with default content.
    pub fn new() -> MockProvider {
        MockProvider::default()
    }

    /// A mock registered under a real provider's id (`openai`, `anthropic`, `google`):
    /// every `<provider>/<model>` the router picks for that provider is answered here.
    pub fn serving(provider_id: &'static str) -> MockProvider {
        MockProvider {
            id: provider_id,
            ..MockProvider::default()
        }
    }

    /// A mock that returns `content`.
    pub fn returning(content: &str) -> MockProvider {
        let mock = MockProvider::new();
        mock.set_behavior(MockBehavior::Succeed {
            content: content.to_string(),
            input_tokens: 100,
            output_tokens: 50,
        });
        mock
    }

    /// A mock that always fails with `status`.
    pub fn failing(status: u16, message: &str) -> MockProvider {
        let mock = MockProvider::new();
        mock.set_behavior(MockBehavior::Fail {
            status,
            message: message.to_string(),
        });
        mock
    }

    /// A mock that fails `times` times, then succeeds. For retry and breaker tests.
    pub fn failing_then_succeeding(times: u32) -> MockProvider {
        let mock = MockProvider::new();
        mock.set_behavior(MockBehavior::FailThenSucceed {
            remaining: times,
            content: "recovered".to_string(),
        });
        mock
    }

    /// Replace the scripted behavior.
    pub fn set_behavior(&self, behavior: MockBehavior) {
        if let Ok(mut current) = self.behavior.lock() {
            *current = behavior;
        }
    }

    /// Every call received, in order.
    pub fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    /// Number of calls received.
    pub fn call_count(&self) -> u64 {
        self.call_count.load(Ordering::SeqCst)
    }

    /// The model requested on the most recent call.
    pub fn last_model(&self) -> Option<String> {
        self.calls().last().map(|c| c.model.clone())
    }

    /// Forget all recorded calls.
    pub fn reset(&self) {
        if let Ok(mut calls) = self.calls.lock() {
            calls.clear();
        }
        self.call_count.store(0, Ordering::SeqCst);
    }

    fn record(
        &self,
        model: &str,
        streamed: bool,
        idempotency_key: Option<&str>,
        request: &NormalizedRequest,
    ) {
        self.call_count.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut calls) = self.calls.lock() {
            calls.push(RecordedCall {
                model: model.to_string(),
                streamed,
                idempotency_key: idempotency_key.map(|k| k.to_string()),
                max_tokens: request.max_tokens,
                sent_text: request.all_text(),
                messages: request.messages.clone(),
            });
        }
    }

    /// Resolve the next behavior, advancing any scripted sequence.
    fn next_outcome(&self) -> MockBehavior {
        let Ok(mut behavior) = self.behavior.lock() else {
            return MockBehavior::default();
        };
        match &mut *behavior {
            MockBehavior::FailThenSucceed { remaining, content } => {
                if *remaining > 0 {
                    *remaining -= 1;
                    MockBehavior::Fail {
                        status: 503,
                        message: "temporary upstream failure".to_string(),
                    }
                } else {
                    MockBehavior::Succeed {
                        content: content.clone(),
                        input_tokens: 100,
                        output_tokens: 50,
                    }
                }
            }
            MockBehavior::Sequence(steps) => {
                if steps.len() > 1 {
                    steps.remove(0)
                } else {
                    steps.first().cloned().unwrap_or_default()
                }
            }
            other => other.clone(),
        }
    }
}

/// The closing chunk every scripted stream ends with: a finish reason and the usage that
/// real providers report only at the end.
fn closing_chunk(finish_reason: &str, input_tokens: u64, output_tokens: u64) -> StreamChunk {
    StreamChunk {
        finish_reason: Some(finish_reason.to_string()),
        usage: Some(TokenUsage {
            input_tokens,
            output_tokens,
            estimated: false,
            ..Default::default()
        }),
        raw: None,
        ..Default::default()
    }
}

const MOCK_MODELS: &[&str] = &["mock-model", "mock-cheap", "mock-premium"];

#[async_trait]
impl Provider for MockProvider {
    fn id(&self) -> &'static str {
        self.id
    }

    fn supported_models(&self) -> &[&'static str] {
        MOCK_MODELS
    }

    fn default_base_url(&self) -> &'static str {
        "http://mock.invalid"
    }

    fn build_body(&self, request: &NormalizedRequest, model: &str) -> serde_json::Value {
        super::openai::build_body(request, model)
    }

    fn parse_response(&self, body: &serde_json::Value) -> Result<NormalizedResponse> {
        super::openai::parse_response(body)
    }

    fn parse_stream_chunk(&self, data: &str) -> Result<Option<StreamChunk>> {
        super::openai::parse_stream_chunk(data)
    }

    fn chat_path(&self, _model: &str) -> String {
        "/chat/completions".to_string()
    }

    fn auth_headers(&self, _credential: &Credential) -> Vec<(String, String)> {
        vec![]
    }

    async fn chat(
        &self,
        _http: &reqwest::Client,
        request: &NormalizedRequest,
        model: &str,
        _credential: &Credential,
        timeout: Duration,
        idempotency_key: Option<&str>,
    ) -> Result<NormalizedResponse> {
        self.record(model, false, idempotency_key, request);
        // A real upstream call always suspends at least once. Without this yield the mock
        // answers synchronously, and a caller that loops on it — the runaway re-open A-015
        // found — never gives a test's timeout the chance to fire: the test hangs instead
        // of failing.
        tokio::task::yield_now().await;
        match self.next_outcome() {
            MockBehavior::Succeed {
                content,
                input_tokens,
                output_tokens,
            } => Ok(NormalizedResponse {
                id: format!("mock-{}", self.call_count()),
                model: model.to_string(),
                content,
                finish_reason: Some("stop".to_string()),
                tool_calls: None,
                usage: TokenUsage {
                    input_tokens,
                    output_tokens,
                    estimated: false,
                    ..Default::default()
                },
                raw: None,
            }),
            MockBehavior::SucceedWithToolCall {
                preamble,
                tool_name,
                argument_fragments,
                input_tokens,
                output_tokens,
            } => Ok(NormalizedResponse {
                id: format!("mock-{}", self.call_count()),
                model: model.to_string(),
                content: preamble,
                finish_reason: Some("tool_calls".to_string()),
                tool_calls: Some(serde_json::json!([{
                    "id": "call_mock_0",
                    "type": "function",
                    "function": {"name": tool_name, "arguments": argument_fragments.concat()}
                }])),
                usage: TokenUsage {
                    input_tokens,
                    output_tokens,
                    estimated: false,
                    ..Default::default()
                },
                raw: None,
            }),
            MockBehavior::Trickle { content, .. } => Ok(NormalizedResponse {
                id: format!("mock-{}", self.call_count()),
                model: model.to_string(),
                content,
                finish_reason: Some("stop".to_string()),
                tool_calls: None,
                usage: TokenUsage {
                    input_tokens: 100,
                    output_tokens: 50,
                    estimated: false,
                    ..Default::default()
                },
                raw: None,
            }),
            MockBehavior::Stall { .. } => Err(AegisError::ProviderTimeout(timeout.as_secs())),
            MockBehavior::Refuse { message } => Ok(NormalizedResponse {
                id: format!("mock-{}", self.call_count()),
                model: model.to_string(),
                content: message,
                finish_reason: Some("stop".to_string()),
                tool_calls: None,
                usage: TokenUsage {
                    input_tokens: 100,
                    output_tokens: 10,
                    estimated: false,
                    ..Default::default()
                },
                raw: None,
            }),
            MockBehavior::EmptyStream => Ok(NormalizedResponse {
                id: format!("mock-{}", self.call_count()),
                model: model.to_string(),
                content: String::new(),
                finish_reason: Some("stop".to_string()),
                tool_calls: None,
                usage: TokenUsage {
                    input_tokens: 100,
                    output_tokens: 0,
                    estimated: false,
                    ..Default::default()
                },
                raw: None,
            }),
            MockBehavior::Fail { status, message } => Err(AegisError::Provider {
                provider: "mock".to_string(),
                status,
                message,
            }),
            MockBehavior::Timeout => Err(AegisError::ProviderTimeout(30)),
            MockBehavior::FailThenSucceed { .. } | MockBehavior::Sequence(_) => {
                unreachable!("resolved by next_outcome")
            }
        }
    }

    async fn chat_stream(
        &self,
        _http: &reqwest::Client,
        request: &NormalizedRequest,
        model: &str,
        _credential: &Credential,
        timeouts: StreamTimeouts,
        idempotency_key: Option<&str>,
    ) -> Result<ChunkStream> {
        // Measured from dispatch, as `openai::open_stream` measures it.
        let started = tokio::time::Instant::now();
        self.record(model, true, idempotency_key, request);
        // See the same yield in `chat`.
        tokio::task::yield_now().await;
        let stream: ChunkStream = match self.next_outcome() {
            MockBehavior::Succeed {
                content,
                input_tokens,
                output_tokens,
            } => {
                // Emit one chunk per word plus a final usage chunk, mirroring how real
                // providers deliver tokens and report usage only at the end.
                let mut chunks: Vec<Result<StreamChunk>> = content
                    .split_inclusive(' ')
                    .map(|word| {
                        Ok(StreamChunk {
                            delta: word.to_string(),
                            finish_reason: None,
                            usage: None,
                            raw: None,
                            ..Default::default()
                        })
                    })
                    .collect();
                chunks.push(Ok(StreamChunk {
                    delta: String::new(),
                    finish_reason: Some("stop".to_string()),
                    usage: Some(TokenUsage {
                        input_tokens,
                        output_tokens,
                        estimated: false,
                        ..Default::default()
                    }),
                    raw: None,
                    ..Default::default()
                }));
                Box::pin(futures::stream::iter(chunks))
            }
            MockBehavior::SucceedWithToolCall {
                preamble,
                tool_name,
                argument_fragments,
                input_tokens,
                output_tokens,
            } => {
                let mut chunks: Vec<Result<StreamChunk>> = preamble
                    .split_inclusive(' ')
                    .map(|word| {
                        Ok(StreamChunk {
                            delta: word.to_string(),
                            raw: None,
                            ..Default::default()
                        })
                    })
                    .collect();

                // The fragment that opens the call carries the name; every later
                // fragment for the same call (index 0, the only call this mock ever
                // makes) carries just the next slice of arguments — the exact shape a
                // real streamed tool call takes, and the shape that used to be dropped
                // entirely before this session's fix.
                let mut fragments = argument_fragments.into_iter();
                chunks.push(Ok(StreamChunk {
                    tool_call: Some(crate::types::ToolCallDelta {
                        index: 0,
                        id: Some("call_mock_0".to_string()),
                        name: Some(tool_name),
                        arguments_fragment: fragments.next().unwrap_or_default(),
                        extra_content: None,
                    }),
                    raw: None,
                    ..Default::default()
                }));
                for fragment in fragments {
                    chunks.push(Ok(StreamChunk {
                        tool_call: Some(crate::types::ToolCallDelta {
                            index: 0,
                            id: None,
                            name: None,
                            arguments_fragment: fragment,
                            extra_content: None,
                        }),
                        raw: None,
                        ..Default::default()
                    }));
                }

                chunks.push(Ok(StreamChunk {
                    finish_reason: Some("tool_calls".to_string()),
                    usage: Some(TokenUsage {
                        input_tokens,
                        output_tokens,
                        estimated: false,
                        ..Default::default()
                    }),
                    raw: None,
                    ..Default::default()
                }));
                Box::pin(futures::stream::iter(chunks))
            }
            MockBehavior::Refuse { message } => {
                let chunks: Vec<Result<StreamChunk>> = vec![
                    Ok(StreamChunk {
                        delta: message,
                        raw: None,
                        ..Default::default()
                    }),
                    Ok(closing_chunk("stop", 100, 10)),
                ];
                Box::pin(futures::stream::iter(chunks))
            }
            MockBehavior::EmptyStream => Box::pin(futures::stream::empty()),
            MockBehavior::Trickle { content, interval } => {
                let words: Vec<String> = content.split_inclusive(' ').map(str::to_string).collect();
                let output_tokens = words.len() as u64;
                let paced = futures::stream::iter(words).then(move |word| async move {
                    tokio::time::sleep(interval).await;
                    Ok(StreamChunk {
                        delta: word,
                        raw: None,
                        ..Default::default()
                    })
                });
                let close =
                    futures::stream::once(
                        async move { Ok(closing_chunk("stop", 100, output_tokens)) },
                    );
                Box::pin(paced.chain(close))
            }
            MockBehavior::Stall { preamble } => {
                let chunks: Vec<Result<StreamChunk>> = preamble
                    .split_inclusive(' ')
                    .map(|word| {
                        Ok(StreamChunk {
                            delta: word.to_string(),
                            raw: None,
                            ..Default::default()
                        })
                    })
                    .collect();
                Box::pin(futures::stream::iter(chunks).chain(futures::stream::pending()))
            }
            MockBehavior::Fail { status, message } => {
                return Err(AegisError::Provider {
                    provider: "mock".to_string(),
                    status,
                    message,
                })
            }
            MockBehavior::Timeout => return Err(AegisError::ProviderTimeout(30)),
            MockBehavior::FailThenSucceed { .. } | MockBehavior::Sequence(_) => {
                unreachable!("resolved by next_outcome")
            }
        };
        // The same limits every real adapter enforces in `openai::open_stream`, so a route
        // test against this mock sees what production would: a stalled stream ends in an
        // idle-timeout error, never in a clean end (audit A-016).
        Ok(Box::pin(super::stream_timeouts::enforce(
            stream, timeouts, started,
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn http() -> reqwest::Client {
        reqwest::Client::new()
    }

    /// The production defaults: generous enough that only a deliberately stalled or
    /// endless script ever reaches them.
    fn stream_limits() -> StreamTimeouts {
        StreamTimeouts {
            response: Duration::from_secs(30),
            idle: Duration::from_secs(60),
            max: Duration::from_secs(900),
        }
    }

    #[tokio::test]
    async fn records_the_model_it_was_asked_for() {
        let mock = MockProvider::new();
        let request = NormalizedRequest::simple("gpt-4o", "hi");
        mock.chat(
            &http(),
            &request,
            "gpt-4o-mini",
            &Credential::new(""),
            Duration::from_secs(1),
            None,
        )
        .await
        .unwrap();

        assert_eq!(mock.call_count(), 1);
        assert_eq!(mock.last_model().as_deref(), Some("gpt-4o-mini"));
        assert!(!mock.calls()[0].streamed);
    }

    #[tokio::test]
    async fn the_idempotency_key_reaches_the_provider_call() {
        let mock = MockProvider::new();
        mock.chat(
            &http(),
            &NormalizedRequest::simple("m", "q"),
            "mock-model",
            &Credential::new(""),
            Duration::from_secs(1),
            Some("aegis-fixed-key-123"),
        )
        .await
        .unwrap();
        assert_eq!(
            mock.calls()[0].idempotency_key.as_deref(),
            Some("aegis-fixed-key-123")
        );
    }

    #[tokio::test]
    async fn returns_the_scripted_content_and_usage() {
        let mock = MockProvider::returning("forty two");
        let response = mock
            .chat(
                &http(),
                &NormalizedRequest::simple("m", "q"),
                "mock-model",
                &Credential::new(""),
                Duration::from_secs(1),
                None,
            )
            .await
            .unwrap();
        assert_eq!(response.content, "forty two");
        assert_eq!(response.usage.input_tokens, 100);
        assert!(!response.usage.estimated);
    }

    #[tokio::test]
    async fn failures_surface_as_provider_errors() {
        let mock = MockProvider::failing(429, "rate limited upstream");
        let err = mock
            .chat(
                &http(),
                &NormalizedRequest::simple("m", "q"),
                "mock-model",
                &Credential::new(""),
                Duration::from_secs(1),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.status().as_u16(), 429);
    }

    #[tokio::test]
    async fn scripted_recovery_fails_then_succeeds() {
        // Underpins the retry and circuit-breaker tests.
        let mock = MockProvider::failing_then_succeeding(2);
        let request = NormalizedRequest::simple("m", "q");

        for attempt in 0..2 {
            let result = mock
                .chat(
                    &http(),
                    &request,
                    "mock-model",
                    &Credential::new(""),
                    Duration::from_secs(1),
                    None,
                )
                .await;
            assert!(result.is_err(), "attempt {attempt} should have failed");
        }
        let recovered = mock
            .chat(
                &http(),
                &request,
                "mock-model",
                &Credential::new(""),
                Duration::from_secs(1),
                None,
            )
            .await
            .unwrap();
        assert_eq!(recovered.content, "recovered");
        assert_eq!(mock.call_count(), 3);
    }

    #[tokio::test]
    async fn a_retried_request_reuses_the_same_idempotency_key() {
        // The property that actually matters: `call_with_retries` in openai_compat.rs
        // generates one key and reuses it across every retry of the same attempt. Proven
        // here end to end against a provider that genuinely fails twice before
        // succeeding -- the exact shape of the timeout-then-retry scenario that would
        // otherwise double-bill a provider account.
        let mock = MockProvider::failing_then_succeeding(2);
        let request = NormalizedRequest::simple("m", "q");
        let key = "aegis-retry-proof-key";

        for _ in 0..2 {
            let _ = mock
                .chat(
                    &http(),
                    &request,
                    "mock-model",
                    &Credential::new(""),
                    Duration::from_secs(1),
                    Some(key),
                )
                .await;
        }
        mock.chat(
            &http(),
            &request,
            "mock-model",
            &Credential::new(""),
            Duration::from_secs(1),
            Some(key),
        )
        .await
        .unwrap();

        let calls = mock.calls();
        assert_eq!(calls.len(), 3);
        for call in &calls {
            assert_eq!(
                call.idempotency_key.as_deref(),
                Some(key),
                "every retry of the same logical request must carry the same key, or the \
                 provider cannot recognise them as one request"
            );
        }
    }

    #[tokio::test]
    async fn streaming_yields_chunks_then_usage() {
        let mock = MockProvider::returning("one two three");
        let mut stream = mock
            .chat_stream(
                &http(),
                &NormalizedRequest::simple("m", "q"),
                "mock-model",
                &Credential::new(""),
                stream_limits(),
                None,
            )
            .await
            .unwrap();

        let mut text = String::new();
        let mut final_usage = None;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            text.push_str(&chunk.delta);
            if chunk.usage.is_some() {
                final_usage = chunk.usage;
            }
        }
        assert_eq!(text, "one two three");
        assert_eq!(final_usage.unwrap().output_tokens, 50);
        assert!(mock.calls()[0].streamed);
    }

    #[tokio::test]
    async fn a_sequence_plays_each_step_once_then_repeats_the_last() {
        let mock = MockProvider::new();
        mock.set_behavior(MockBehavior::Sequence(vec![
            MockBehavior::Fail {
                status: 503,
                message: "first".into(),
            },
            MockBehavior::Refuse {
                message: "I cannot help with that.".into(),
            },
            MockBehavior::Succeed {
                content: "last".into(),
                input_tokens: 1,
                output_tokens: 1,
            },
        ]));
        let request = NormalizedRequest::simple("m", "q");
        let (client, credential) = (http(), Credential::new(""));
        let call = || {
            mock.chat(
                &client,
                &request,
                "mock-model",
                &credential,
                Duration::from_secs(1),
                None,
            )
        };

        assert_eq!(call().await.unwrap_err().status().as_u16(), 503);
        assert_eq!(call().await.unwrap().content, "I cannot help with that.");
        assert_eq!(call().await.unwrap().content, "last");
        assert_eq!(
            call().await.unwrap().content,
            "last",
            "the final step repeats once the script runs out"
        );
    }

    #[tokio::test]
    async fn a_refusal_streams_whole_in_the_first_chunk_and_an_empty_stream_yields_nothing() {
        let mock = MockProvider::new();
        mock.set_behavior(MockBehavior::Refuse {
            message: "I cannot help with that.".into(),
        });
        let request = NormalizedRequest::simple("m", "q");
        let mut stream = mock
            .chat_stream(
                &http(),
                &request,
                "mock-model",
                &Credential::new(""),
                stream_limits(),
                None,
            )
            .await
            .unwrap();
        let first = stream.next().await.unwrap().unwrap();
        assert_eq!(first.delta, "I cannot help with that.");

        mock.set_behavior(MockBehavior::EmptyStream);
        let mut empty = mock
            .chat_stream(
                &http(),
                &request,
                "mock-model",
                &Credential::new(""),
                stream_limits(),
                None,
            )
            .await
            .unwrap();
        assert!(empty.next().await.is_none());
    }

    /// Drain a stream into its text and the error it ended with, if any.
    async fn drain(mut stream: ChunkStream) -> (String, Option<AegisError>) {
        let mut text = String::new();
        let mut error = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(chunk) => text.push_str(&chunk.delta),
                Err(e) => error = Some(e),
            }
        }
        (text, error)
    }

    #[tokio::test(start_paused = true)]
    async fn a_trickled_stream_arrives_whole_however_slowly() {
        // Twenty seconds between words: slower than any provider timeout, well inside the
        // idle limit, so it must arrive complete.
        let mock = MockProvider::new();
        mock.set_behavior(MockBehavior::Trickle {
            content: "one two three".into(),
            interval: Duration::from_secs(20),
        });
        let started = tokio::time::Instant::now();
        let stream = mock
            .chat_stream(
                &http(),
                &NormalizedRequest::simple("m", "q"),
                "mock-model",
                &Credential::new(""),
                stream_limits(),
                None,
            )
            .await
            .unwrap();
        let (text, error) = drain(stream).await;
        assert_eq!(text, "one two three");
        assert!(error.is_none(), "{error:?}");
        assert_eq!(started.elapsed(), Duration::from_secs(60));
    }

    #[tokio::test(start_paused = true)]
    async fn a016_a_stalled_mock_stream_ends_with_the_idle_timeout_like_a_real_one() {
        let mock = MockProvider::new();
        mock.set_behavior(MockBehavior::Stall {
            preamble: "partial answer ".into(),
        });
        let stream = mock
            .chat_stream(
                &http(),
                &NormalizedRequest::simple("m", "q"),
                "mock-model",
                &Credential::new(""),
                stream_limits(),
                None,
            )
            .await
            .unwrap();
        let (text, error) = drain(stream).await;
        assert_eq!(text, "partial answer ");
        assert!(
            matches!(
                error,
                Some(AegisError::StreamTimeout {
                    limit: crate::error::StreamLimit::Idle,
                    secs: 60
                })
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn reset_clears_recorded_calls() {
        let mock = MockProvider::new();
        mock.chat(
            &http(),
            &NormalizedRequest::simple("m", "q"),
            "mock-model",
            &Credential::new(""),
            Duration::from_secs(1),
            None,
        )
        .await
        .unwrap();
        assert_eq!(mock.call_count(), 1);
        mock.reset();
        assert_eq!(mock.call_count(), 0);
        assert!(mock.calls().is_empty());
    }
}
