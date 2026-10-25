//! OpenRouter adapter.
//!
//! An aggregator: model ids are namespaced (`anthropic/claude-sonnet-4-5`), so unlike the
//! other compatible providers the full id is what upstream expects. That difference is
//! handled by registering models under their OpenRouter names.

use crate::error::Result;
use crate::providers::{Credential, Provider};
use crate::types::{NormalizedRequest, NormalizedResponse, StreamChunk};
use async_trait::async_trait;

/// OpenRouter — aggregated access to many model families.
pub struct OpenRouterProvider;

#[async_trait]
impl Provider for OpenRouterProvider {
    fn id(&self) -> &'static str {
        "openrouter"
    }

    fn supported_models(&self) -> &[&'static str] {
        &[]
    }

    fn default_base_url(&self) -> &'static str {
        "https://openrouter.ai/api/v1"
    }

    fn chat_path(&self, _model: &str) -> String {
        "/chat/completions".to_string()
    }

    fn auth_headers(&self, credential: &Credential) -> Vec<(String, String)> {
        vec![
            (
                "Authorization".into(),
                format!("Bearer {}", credential.api_key),
            ),
            ("HTTP-Referer".into(), "https://aegis.dev".into()),
            ("X-Title".into(), "Aegis Gateway".into()),
        ]
    }

    fn supports(&self, model: &str) -> bool {
        // OpenRouter is an aggregator, but we must NOT claim support in the registry's
        // bare-name scan or for namespaced models whose provider prefix doesn't exist in
        // the registry. If we return `true` here unconditionally, `ProviderRegistry::for_model`
        // resolves "gpt-4o" → OpenRouter instead of OpenAI, and "nonexistent/model-x" never
        // returns `None`. The execution layer (`execute_with_fallback`,
        // `open_stream_with_fallback`) already falls back to OpenRouter when no direct
        // credential is found, so this registry check does not need to advertise that.
        //
        // Return `true` only for models explicitly prefixed "openrouter/" — models that are
        // native OpenRouter catalog identifiers and would be wrong on any other provider.
        model.starts_with("openrouter/")
    }

    fn build_body(&self, request: &NormalizedRequest, model: &str) -> serde_json::Value {
        // Our own canonical prefix never goes upstream (LQ-001): `openrouter/openai/gpt-4o`
        // is OpenRouter's `openai/gpt-4o`. OpenRouter's own one-segment ids, such as
        // `openrouter/auto`, keep it.
        let model = model
            .strip_prefix("openrouter/")
            .filter(|rest| rest.contains('/'))
            .unwrap_or(model);
        // OpenRouter expects namespaced model IDs like openai/gpt-4o or anthropic/claude-3.5-sonnet
        let normalized_model = if model.contains('/') {
            model.to_string()
        } else if model.starts_with("gpt-")
            || model.starts_with("o1")
            || model.starts_with("o3")
            || model.starts_with("text-embedding")
        {
            format!("openai/{model}")
        } else if model.starts_with("claude-") {
            format!("anthropic/{model}")
        } else if model.starts_with("gemini-") {
            format!("google/{model}")
        } else if model.starts_with("deepseek-") {
            format!("deepseek/{model}")
        } else {
            model.to_string()
        };

        crate::providers::openai::build_body(request, &normalized_model)
    }

    fn parse_response(&self, body: &serde_json::Value) -> Result<NormalizedResponse> {
        crate::providers::openai::parse_response(body)
    }

    fn parse_stream_chunk(&self, data: &str) -> Result<Option<StreamChunk>> {
        crate::providers::openai::parse_stream_chunk(data)
    }

    async fn chat_stream(
        &self,
        http: &reqwest::Client,
        request: &NormalizedRequest,
        model: &str,
        credential: &Credential,
        timeouts: crate::providers::StreamTimeouts,
        idempotency_key: Option<&str>,
    ) -> Result<crate::providers::ChunkStream> {
        let base = credential
            .base_url
            .as_deref()
            .unwrap_or_else(|| self.default_base_url());
        let url = format!("{}{}", base.trim_end_matches('/'), self.chat_path(model));
        let mut body = self.build_body(request, model);
        if let Some(map) = body.as_object_mut() {
            map.insert("stream".into(), serde_json::json!(true));
        }
        crate::providers::openai::open_stream(
            http,
            &url,
            body,
            crate::providers::with_idempotency_key(self.auth_headers(credential), idempotency_key),
            "openrouter",
            timeouts,
            crate::providers::openai::parse_stream_chunk,
        )
        .await
    }
}
