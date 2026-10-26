//! Streaming response accumulator and replayer for cache hits.
//!
//! # Problem
//!
//! Over 80% of agent and IDE traffic (Cursor, Claude Code, Cline) uses streaming (`stream: true`).
//! Gateways that only cache non-streaming responses miss >80% of cache opportunities.
//!
//! # Solution
//!
//! 1. [`StreamAccumulator`]: Taps live SSE chunks arriving from an upstream provider,
//!    reassembling deltas, usage, and tool call fragments into a canonical [`NormalizedResponse`].
//! 2. [`StreamReplayer`]: Replays a cached [`NormalizedResponse`] back out as a realistic,
//!    valid SSE stream (`data: {...}\n\n` + `data: [DONE]\n\n`), achieving <1ms time-to-first-token.

use crate::types::{NormalizedResponse, StreamChunk, TokenUsage, ToolCallDelta, WireShape};
use axum::body::Bytes;
use std::collections::BTreeMap;
use uuid::Uuid;

/// Internal accumulator for incremental tool call fragments.
#[derive(Debug, Default, Clone)]
struct AccumulatedToolCall {
    index: u32,
    id: Option<String>,
    name: Option<String>,
    arguments: String,
    /// A Gemini thought signature (`extra_content.google.thought_signature`) the call has to
    /// carry back on the next turn; dropping it here made a cached Gemini 3 tool call a 400
    /// on replay.
    extra_content: Option<serde_json::Value>,
}

/// Accumulates streaming chunks into a complete [`NormalizedResponse`].
#[derive(Debug, Default)]
pub struct StreamAccumulator {
    content: String,
    finish_reason: Option<String>,
    usage: Option<TokenUsage>,
    tool_calls: BTreeMap<u32, AccumulatedToolCall>,
    output_chars: u64,
}

impl StreamAccumulator {
    /// Create a new empty accumulator.
    pub fn new() -> Self {
        Self::default()
    }

    /// Ingest a single stream chunk from an upstream provider.
    pub fn push_chunk(&mut self, chunk: &StreamChunk) {
        if !chunk.delta.is_empty() {
            self.output_chars += chunk.delta.chars().count() as u64;
            self.content.push_str(&chunk.delta);
        }

        if let Some(reason) = &chunk.finish_reason {
            self.finish_reason = Some(reason.clone());
        }

        if let Some(usage) = chunk.usage {
            let entry = self.usage.get_or_insert_with(TokenUsage::default);
            if usage.input_tokens > 0 {
                entry.input_tokens = usage.input_tokens;
            }
            if usage.output_tokens > 0 {
                entry.output_tokens = usage.output_tokens;
            }
            if usage.cached_input_tokens > 0 {
                entry.cached_input_tokens = usage.cached_input_tokens;
            }
            if usage.cache_write_tokens > 0 {
                entry.cache_write_tokens = usage.cache_write_tokens;
            }
        }

        if let Some(tc) = &chunk.tool_call {
            let acc = self
                .tool_calls
                .entry(tc.index)
                .or_insert_with(|| AccumulatedToolCall {
                    index: tc.index,
                    id: tc.id.clone(),
                    name: tc.name.clone(),
                    arguments: String::new(),
                    extra_content: None,
                });

            if tc.id.is_some() && acc.id.is_none() {
                acc.id = tc.id.clone();
            }
            if tc.name.is_some() && acc.name.is_none() {
                acc.name = tc.name.clone();
            }
            acc.arguments.push_str(&tc.arguments_fragment);
            if tc.extra_content.is_some() && acc.extra_content.is_none() {
                acc.extra_content = tc.extra_content.clone();
            }
        }
    }

    /// Assembles the accumulated data into a canonical [`NormalizedResponse`].
    /// The finish reason the provider actually reported, if it reported one.
    ///
    /// [`StreamAccumulator::finish`] substitutes `stop` for a missing reason so clients
    /// always see one; cache v2's admission must not be fooled by that substitution — a
    /// stream that never reported a reason may have been cut off (audit A-011), so it
    /// asks here instead.
    pub fn reported_finish_reason(&self) -> Option<&str> {
        self.finish_reason.as_deref()
    }

    pub fn finish(
        self,
        response_id: String,
        served_model: String,
        estimated_input_tokens: u64,
    ) -> NormalizedResponse {
        let tool_calls_json = if !self.tool_calls.is_empty() {
            let calls: Vec<serde_json::Value> = self
                .tool_calls
                .into_values()
                .map(|tc| {
                    let mut call = serde_json::json!({
                        "id": tc.id.unwrap_or_else(|| format!("call_{}", tc.index)),
                        "type": "function",
                        "function": {
                            "name": tc.name.unwrap_or_default(),
                            "arguments": tc.arguments,
                        }
                    });
                    if let Some(extra) = tc.extra_content {
                        call["extra_content"] = extra;
                    }
                    call
                })
                .collect();
            Some(serde_json::Value::Array(calls))
        } else {
            None
        };

        let usage = self.usage.unwrap_or_else(|| TokenUsage {
            input_tokens: estimated_input_tokens,
            output_tokens: (self.output_chars / 4).max(1),
            estimated: true,
            ..Default::default()
        });

        NormalizedResponse {
            id: response_id,
            model: served_model,
            content: self.content,
            finish_reason: self.finish_reason.or_else(|| Some("stop".into())),
            tool_calls: tool_calls_json,
            usage,
            raw: None,
        }
    }
}

/// Replays a [`NormalizedResponse`] into OpenAI-compatible SSE events.
pub struct StreamReplayer;

impl StreamReplayer {
    /// Convert a cached response into an iterator of SSE Bytes chunks.
    ///
    /// `client_wants_usage` is `request.wants_stream_usage()`, and the stream is shaped the
    /// same way the live path shapes it (LQ-034): usage arrives as OpenAI's own trailing
    /// `choices: []` chunk when the client asked for it, and not at all when it did not.
    /// A cache hit used to attach `usage` to the finish chunk either way, so an SDK
    /// waiting for the usage-only chunk reported nothing for a cached turn, and a client
    /// that never asked for usage received it on every hit.
    pub fn to_sse_chunks(
        response: &NormalizedResponse,
        request_id: &Uuid,
        served_model: &str,
        client_wants_usage: bool,
    ) -> Vec<Bytes> {
        let mut chunks = Vec::new();
        let created = chrono::Utc::now().timestamp();
        let model_name = served_model;

        // 1. Tool calls replay (if present)
        if let Some(serde_json::Value::Array(calls)) = &response.tool_calls {
            for (idx, call) in calls.iter().enumerate() {
                let call_id = call.get("id").and_then(|v| v.as_str()).unwrap_or("call_0");
                let fn_name = call
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let fn_args = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();

                let mut entry = serde_json::json!({
                    "index": idx as u32,
                    "id": call_id,
                    "type": "function",
                    "function": {
                        "name": fn_name,
                        "arguments": fn_args
                    }
                });
                if let Some(extra) = call.get("extra_content") {
                    entry["extra_content"] = extra.clone();
                }
                let payload = serde_json::json!({
                    "id": format!("chatcmpl-{request_id}"),
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": model_name,
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "tool_calls": [entry]
                        },
                        "finish_reason": null
                    }]
                });
                chunks.push(Bytes::from(format!("data: {payload}\n\n")));
            }
        }

        // 2. Content replay (if present)
        if !response.content.is_empty() {
            // Split into natural burst chunks (~40 chars or whitespace boundaries)
            let text = &response.content;
            let mut start = 0;
            while start < text.len() {
                let mut end = (start + 64).min(text.len());
                // Try not to split UTF-8 or words
                while !text.is_char_boundary(end) {
                    end += 1;
                }
                let slice = &text[start..end];
                let payload = serde_json::json!({
                    "id": format!("chatcmpl-{request_id}"),
                    "object": "chat.completion.chunk",
                    "created": created,
                    "model": model_name,
                    "choices": [{
                        "index": 0,
                        "delta": {
                            "content": slice
                        },
                        "finish_reason": null
                    }]
                });
                chunks.push(Bytes::from(format!("data: {payload}\n\n")));
                start = end;
            }
        }

        // 3. Final chunk with finish_reason and usage
        let finish_reason = response
            .finish_reason
            .clone()
            .unwrap_or_else(|| "stop".into());
        let final_payload = serde_json::json!({
            "id": format!("chatcmpl-{request_id}"),
            "object": "chat.completion.chunk",
            "created": created,
            "model": model_name,
            "choices": [{
                "index": 0,
                "delta": {},
                "finish_reason": finish_reason
            }],
        });
        chunks.push(Bytes::from(format!("data: {final_payload}\n\n")));

        // 3b. The usage chunk, in the shape and only in the cases the live path uses.
        if client_wants_usage {
            let usage = crate::routes::openai_compat::openai_usage_chunk(
                request_id,
                model_name,
                &response.usage,
            );
            chunks.push(Bytes::from(format!("data: {usage}\n\n")));
        }

        // 4. Final [DONE] sentinel
        chunks.push(Bytes::from_static(b"data: [DONE]\n\n"));

        chunks
    }

    /// Convert a cached response into Anthropic-compatible SSE Bytes chunks.
    pub fn to_anthropic_sse_chunks(
        response: &NormalizedResponse,
        request_id: &Uuid,
        served_model: &str,
    ) -> Vec<Bytes> {
        let mut chunks = Vec::new();
        let msg_id = format!("msg_{}", request_id.simple());

        // 1. message_start
        let msg_start = serde_json::json!({
            "type": "message_start",
            "message": {
                "id": msg_id,
                "type": "message",
                "role": "assistant",
                "model": served_model,
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": {
                    "input_tokens": response.usage.input_tokens,
                    "output_tokens": 0
                }
            }
        });
        chunks.push(Bytes::from(format!(
            "event: message_start\ndata: {msg_start}\n\n"
        )));

        let mut block_index = 0u32;

        // 2. Tool calls replay (if present)
        if let Some(serde_json::Value::Array(calls)) = &response.tool_calls {
            for call in calls {
                let call_id = call.get("id").and_then(|v| v.as_str()).unwrap_or("toolu_0");
                let fn_name = call
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let fn_args = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();

                let block_start = serde_json::json!({
                    "type": "content_block_start",
                    "index": block_index,
                    "content_block": {
                        "type": "tool_use",
                        "id": call_id,
                        "name": fn_name,
                        "input": {}
                    }
                });
                chunks.push(Bytes::from(format!(
                    "event: content_block_start\ndata: {block_start}\n\n"
                )));

                if !fn_args.is_empty() {
                    let delta = serde_json::json!({
                        "type": "content_block_delta",
                        "index": block_index,
                        "delta": {
                            "type": "input_json_delta",
                            "partial_json": fn_args
                        }
                    });
                    chunks.push(Bytes::from(format!(
                        "event: content_block_delta\ndata: {delta}\n\n"
                    )));
                }

                let block_stop = serde_json::json!({
                    "type": "content_block_stop",
                    "index": block_index
                });
                chunks.push(Bytes::from(format!(
                    "event: content_block_stop\ndata: {block_stop}\n\n"
                )));
                block_index += 1;
            }
        }

        // 3. Content replay (if present)
        if !response.content.is_empty() {
            let block_start = serde_json::json!({
                "type": "content_block_start",
                "index": block_index,
                "content_block": {
                    "type": "text",
                    "text": ""
                }
            });
            chunks.push(Bytes::from(format!(
                "event: content_block_start\ndata: {block_start}\n\n"
            )));

            let text = &response.content;
            let mut start = 0;
            while start < text.len() {
                let mut end = (start + 64).min(text.len());
                while !text.is_char_boundary(end) {
                    end += 1;
                }
                let slice = &text[start..end];
                let delta = serde_json::json!({
                    "type": "content_block_delta",
                    "index": block_index,
                    "delta": {
                        "type": "text_delta",
                        "text": slice
                    }
                });
                chunks.push(Bytes::from(format!(
                    "event: content_block_delta\ndata: {delta}\n\n"
                )));
                start = end;
            }

            let block_stop = serde_json::json!({
                "type": "content_block_stop",
                "index": block_index
            });
            chunks.push(Bytes::from(format!(
                "event: content_block_stop\ndata: {block_stop}\n\n"
            )));
        }

        // 4. message_delta
        let stop_reason = match response.finish_reason.as_deref() {
            Some("length") | Some("max_tokens") => "max_tokens",
            Some("tool_calls") | Some("tool_use") => "tool_use",
            Some("content_filter") => "stop_sequence",
            _ => "end_turn",
        };
        let msg_delta = serde_json::json!({
            "type": "message_delta",
            "delta": {
                "stop_reason": stop_reason,
                "stop_sequence": null
            },
            "usage": {
                "output_tokens": response.usage.output_tokens
            }
        });
        chunks.push(Bytes::from(format!(
            "event: message_delta\ndata: {msg_delta}\n\n"
        )));

        // 5. message_stop
        let msg_stop = serde_json::json!({
            "type": "message_stop"
        });
        chunks.push(Bytes::from(format!(
            "event: message_stop\ndata: {msg_stop}\n\n"
        )));

        chunks
    }
    pub fn to_stream_chunks(response: &NormalizedResponse) -> Vec<StreamChunk> {
        let mut chunks = Vec::new();

        if let Some(serde_json::Value::Array(calls)) = &response.tool_calls {
            for (idx, call) in calls.iter().enumerate() {
                let call_id = call
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let fn_name = call
                    .get("function")
                    .and_then(|f| f.get("name"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string());
                let fn_args = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();

                chunks.push(StreamChunk {
                    delta: String::new(),
                    finish_reason: None,
                    usage: None,
                    raw: None,
                    source_shape: Some(WireShape::OpenAiCompatible),
                    tool_call: Some(ToolCallDelta {
                        index: idx as u32,
                        id: call_id,
                        name: fn_name,
                        arguments_fragment: fn_args,
                        extra_content: call.get("extra_content").cloned(),
                    }),
                    thinking: None,
                });
            }
        }

        if !response.content.is_empty() {
            chunks.push(StreamChunk {
                delta: response.content.clone(),
                finish_reason: None,
                usage: None,
                raw: None,
                source_shape: Some(WireShape::OpenAiCompatible),
                tool_call: None,
                thinking: None,
            });
        }

        chunks.push(StreamChunk {
            delta: String::new(),
            finish_reason: response
                .finish_reason
                .clone()
                .or_else(|| Some("stop".into())),
            usage: Some(response.usage),
            raw: None,
            source_shape: Some(WireShape::OpenAiCompatible),
            tool_call: None,
            thinking: None,
        });

        chunks
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_accumulator_assembles_text_and_usage() {
        let mut acc = StreamAccumulator::new();
        acc.push_chunk(&StreamChunk {
            delta: "Hello ".into(),
            ..Default::default()
        });
        acc.push_chunk(&StreamChunk {
            delta: "world!".into(),
            finish_reason: Some("stop".into()),
            usage: Some(TokenUsage {
                input_tokens: 10,
                output_tokens: 2,
                ..Default::default()
            }),
            ..Default::default()
        });

        let response = acc.finish("resp_1".into(), "gpt-4o".into(), 10);
        assert_eq!(response.content, "Hello world!");
        assert_eq!(response.finish_reason.as_deref(), Some("stop"));
        assert_eq!(response.usage.input_tokens, 10);
        assert_eq!(response.usage.output_tokens, 2);
    }

    #[test]
    fn stream_accumulator_assembles_tool_calls() {
        let mut acc = StreamAccumulator::new();
        acc.push_chunk(&StreamChunk {
            tool_call: Some(ToolCallDelta {
                index: 0,
                id: Some("call_abc".into()),
                name: Some("get_weather".into()),
                arguments_fragment: "{\"loc".into(),
                extra_content: None,
            }),
            ..Default::default()
        });
        acc.push_chunk(&StreamChunk {
            tool_call: Some(ToolCallDelta {
                index: 0,
                id: None,
                name: None,
                arguments_fragment: "ation\": \"London\"}".into(),
                extra_content: None,
            }),
            finish_reason: Some("tool_calls".into()),
            ..Default::default()
        });

        let response = acc.finish("resp_2".into(), "gpt-4o".into(), 15);
        assert_eq!(response.finish_reason.as_deref(), Some("tool_calls"));
        let calls = response.tool_calls.expect("should have tool calls");
        let first = &calls[0];
        assert_eq!(first["id"], "call_abc");
        assert_eq!(first["function"]["name"], "get_weather");
        assert_eq!(first["function"]["arguments"], "{\"location\": \"London\"}");
    }

    #[test]
    fn stream_replayer_generates_valid_sse_chunks() {
        let resp = NormalizedResponse {
            id: "chatcmpl-test".into(),
            model: "gpt-4o".into(),
            content: "The capital of France is Paris.".into(),
            finish_reason: Some("stop".into()),
            tool_calls: None,
            usage: TokenUsage {
                input_tokens: 8,
                output_tokens: 7,
                ..Default::default()
            },
            raw: None,
        };

        let chunks = StreamReplayer::to_sse_chunks(&resp, &Uuid::new_v4(), "gpt-4o", false);
        assert!(chunks.len() >= 3);
        assert_eq!(
            chunks.last().unwrap(),
            &Bytes::from_static(b"data: [DONE]\n\n")
        );

        let combined = chunks
            .iter()
            .map(|c| String::from_utf8_lossy(c).to_string())
            .collect::<String>();
        assert!(combined.contains("Paris"));
        assert!(combined.contains("\"finish_reason\":\"stop\""));
    }

    /// LQ-034: a cache hit must end the way the live path ends, so the same client does
    /// not get two stream shapes depending on which answered.
    #[test]
    fn lq034_a_replayed_stream_carries_usage_only_when_the_client_asked() {
        let resp = NormalizedResponse {
            id: "chatcmpl-test".into(),
            model: "gpt-4o".into(),
            content: "Paris.".into(),
            finish_reason: Some("stop".into()),
            tool_calls: None,
            usage: TokenUsage {
                input_tokens: 8,
                output_tokens: 7,
                cached_input_tokens: 4,
                ..Default::default()
            },
            raw: None,
        };
        let payloads = |wants: bool| -> Vec<serde_json::Value> {
            StreamReplayer::to_sse_chunks(&resp, &Uuid::new_v4(), "gpt-4o", wants)
                .iter()
                .filter_map(|chunk| {
                    String::from_utf8_lossy(chunk)
                        .strip_prefix("data: ")
                        .map(str::trim)
                        .filter(|data| *data != "[DONE]")
                        .and_then(|data| serde_json::from_str(data).ok())
                })
                .collect()
        };

        let silent = payloads(false);
        assert!(
            silent.iter().all(|p| p.get("usage").is_none()),
            "a client that did not ask gets no usage: {silent:?}"
        );

        let asked = payloads(true);
        let last = asked.last().expect("at least the usage chunk");
        assert_eq!(
            last["choices"],
            serde_json::json!([]),
            "OpenAI's usage chunk carries no choices: {last}"
        );
        assert_eq!(last["usage"]["prompt_tokens"], 12, "input plus cached");
        assert_eq!(last["usage"]["completion_tokens"], 7);
        assert_eq!(last["usage"]["prompt_tokens_details"]["cached_tokens"], 4);
        assert!(
            asked[..asked.len() - 1]
                .iter()
                .all(|p| p.get("usage").is_none()),
            "and no other chunk does: {asked:?}"
        );
    }

    #[test]
    fn stream_replayer_generates_valid_anthropic_sse_chunks() {
        let resp = NormalizedResponse {
            id: "msg_test".into(),
            model: "claude-3-5-sonnet".into(),
            content: "Anthropic stream test.".into(),
            finish_reason: Some("stop".into()),
            tool_calls: None,
            usage: TokenUsage {
                input_tokens: 12,
                output_tokens: 5,
                ..Default::default()
            },
            raw: None,
        };

        let chunks =
            StreamReplayer::to_anthropic_sse_chunks(&resp, &Uuid::new_v4(), "claude-3-5-sonnet");
        assert!(chunks.len() >= 4);

        let combined = chunks
            .iter()
            .map(|c| String::from_utf8_lossy(c).to_string())
            .collect::<String>();
        assert!(combined.contains("event: message_start"));
        assert!(combined.contains("event: content_block_start"));
        assert!(combined.contains("event: content_block_delta"));
        assert!(combined.contains("event: content_block_stop"));
        assert!(combined.contains("event: message_delta"));
        assert!(combined.contains("event: message_stop"));
        assert!(combined.contains("Anthropic stream test."));
    }
}
