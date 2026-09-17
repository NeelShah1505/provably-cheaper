//! Zhipu AI (Z.ai / BigModel) adapter. OpenAI-compatible chat completions for the GLM model family.
//!
//! Supports both:
//! - International Z.ai (`https://api.z.ai/api/paas/v4`) - default for global & self-hosted users
//! - Mainland China BigModel (`https://open.bigmodel.cn/api/paas/v4`) - domestic endpoint
//!
//! Automatically falls back between endpoints if no explicit base URL is specified,
//! ensuring API keys created on either portal work seamlessly without cryptic 401 errors.

use super::openai;
use super::{ChunkStream, Credential, Provider};
use crate::error::{AegisError, Result};
use crate::types::{NormalizedRequest, NormalizedResponse, StreamChunk};
use async_trait::async_trait;
use std::time::Duration;

pub const INTERNATIONAL_BASE_URL: &str = "https://api.z.ai/api/paas/v4";
pub const MAINLAND_BASE_URL: &str = "https://open.bigmodel.cn/api/paas/v4";

pub const MODELS: &[&str] = &[
    "glm-5.3",
    "glm-5.3-flash",
    "glm-5",
    "glm-4.5",
    "glm-4.5-air",
    "glm-4.5-flash",
    "glm-4-plus",
    "glm-4-air",
    "glm-4-flash",
    "glm-4-long",
    "glm-zero-preview",
    "glm-4v-plus",
    "glm-4v",
    "glm-4-0520",
    "glm-4-airx",
    "codegeex-4",
];

pub struct ZaiProvider;

fn sanitize_zai_body(mut body: serde_json::Value, bare_model: &str) -> serde_json::Value {
    if let Some(map) = body.as_object_mut() {
        // BigModel requires temperature > 0.0 (typically 0.01 - 1.0)
        if let Some(temp) = map.get("temperature").and_then(|t| t.as_f64()) {
            if temp <= 0.0 {
                map.insert("temperature".into(), serde_json::json!(0.01));
            }
        }

        // GLM-5.3 / GLM-5 series thinking configuration:
        // Deep Thinking is mandatory for GLM-5.3; "thinking": {"type": "disabled"} causes 400 error.
        if bare_model.starts_with("glm-5.3") {
            if let Some(thinking) = map.get_mut("thinking") {
                if let Some(t_obj) = thinking.as_object_mut() {
                    if t_obj.get("type").and_then(|t| t.as_str()) == Some("disabled") {
                        t_obj.insert("type".into(), serde_json::json!("enabled"));
                    }
                }
            }
        }
    }
    body
}

async fn do_chat_post(
    provider: &ZaiProvider,
    http: &reqwest::Client,
    url: &str,
    request: &NormalizedRequest,
    model: &str,
    credential: &Credential,
    timeout: Duration,
    idempotency_key: Option<&str>,
) -> Result<NormalizedResponse> {
    let body = provider.build_body(request, model);
    let mut builder = http.post(url).timeout(timeout).json(&body);

    for (name, value) in
        crate::providers::with_idempotency_key(provider.auth_headers(credential), idempotency_key)
    {
        builder = builder.header(name, value);
    }

    let response = builder.send().await.map_err(|e| {
        if e.is_timeout() {
            AegisError::ProviderTimeout(timeout.as_secs())
        } else {
            AegisError::Provider {
                provider: provider.id().to_string(),
                status: 502,
                message: e.to_string(),
            }
        }
    })?;

    let status = response.status();
    let body_str = response.text().await.unwrap_or_default();

    if !status.is_success() {
        return Err(AegisError::Provider {
            provider: provider.id().to_string(),
            status: status.as_u16(),
            message: super::extract_provider_error(&body_str),
        });
    }

    let json: serde_json::Value =
        serde_json::from_str(&body_str).map_err(|e| AegisError::Provider {
            provider: provider.id().to_string(),
            status: 502,
            message: e.to_string(),
        })?;

    provider.parse_response(&json)
}

#[async_trait]
impl Provider for ZaiProvider {
    fn id(&self) -> &'static str {
        "zai"
    }

    fn supported_models(&self) -> &[&'static str] {
        MODELS
    }

    fn default_base_url(&self) -> &'static str {
        INTERNATIONAL_BASE_URL
    }

    fn supports(&self, model: &str) -> bool {
        let bare = model.split_once('/').map(|(_, m)| m).unwrap_or(model);
        self.supported_models().contains(&bare)
            || bare.starts_with("glm-")
            || bare.starts_with("codegeex")
            || bare.starts_with("cogview")
    }

    fn build_body(&self, request: &NormalizedRequest, model: &str) -> serde_json::Value {
        let bare = model.split_once('/').map(|(_, m)| m).unwrap_or(model);
        let raw_body = openai::build_body(request, bare);
        sanitize_zai_body(raw_body, bare)
    }

    fn parse_response(&self, body: &serde_json::Value) -> Result<NormalizedResponse> {
        openai::parse_response(body)
    }

    fn parse_stream_chunk(&self, data: &str) -> Result<Option<StreamChunk>> {
        openai::parse_stream_chunk(data)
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

    async fn chat(
        &self,
        http: &reqwest::Client,
        request: &NormalizedRequest,
        model: &str,
        credential: &Credential,
        timeout: Duration,
        idempotency_key: Option<&str>,
    ) -> Result<NormalizedResponse> {
        let explicit_base = credential.base_url.as_deref();
        let primary_base = explicit_base.unwrap_or(INTERNATIONAL_BASE_URL);
        let primary_url = format!(
            "{}{}",
            primary_base.trim_end_matches('/'),
            self.chat_path(model)
        );

        let res = do_chat_post(
            self,
            http,
            &primary_url,
            request,
            model,
            credential,
            timeout,
            idempotency_key,
        )
        .await;

        // If no explicit base_url was set and the primary endpoint failed with auth/model error,
        // fall back automatically to the mainland China BigModel endpoint.
        if explicit_base.is_none() && res.is_err() {
            let fallback_base = if primary_base == INTERNATIONAL_BASE_URL {
                MAINLAND_BASE_URL
            } else {
                INTERNATIONAL_BASE_URL
            };
            let fallback_url = format!(
                "{}{}",
                fallback_base.trim_end_matches('/'),
                self.chat_path(model)
            );

            if let Ok(fallback_res) = do_chat_post(
                self,
                http,
                &fallback_url,
                request,
                model,
                credential,
                timeout,
                idempotency_key,
            )
            .await
            {
                return Ok(fallback_res);
            }
        }

        res
    }

    async fn chat_stream(
        &self,
        http: &reqwest::Client,
        request: &NormalizedRequest,
        model: &str,
        credential: &Credential,
        timeout: Duration,
        idempotency_key: Option<&str>,
    ) -> Result<ChunkStream> {
        let explicit_base = credential.base_url.as_deref();
        let primary_base = explicit_base.unwrap_or(INTERNATIONAL_BASE_URL);
        let primary_url = format!(
            "{}{}",
            primary_base.trim_end_matches('/'),
            self.chat_path(model)
        );

        let mut body = self.build_body(request, model);
        if let Some(map) = body.as_object_mut() {
            map.insert("stream".into(), serde_json::json!(true));
        }

        let headers =
            crate::providers::with_idempotency_key(self.auth_headers(credential), idempotency_key);

        let res = openai::open_stream(
            http,
            &primary_url,
            body.clone(),
            headers.clone(),
            self.id(),
            timeout,
            openai::parse_stream_chunk,
        )
        .await;

        if explicit_base.is_none() && res.is_err() {
            let fallback_base = if primary_base == INTERNATIONAL_BASE_URL {
                MAINLAND_BASE_URL
            } else {
                INTERNATIONAL_BASE_URL
            };
            let fallback_url = format!(
                "{}{}",
                fallback_base.trim_end_matches('/'),
                self.chat_path(model)
            );

            if let Ok(fallback_res) = openai::open_stream(
                http,
                &fallback_url,
                body,
                headers,
                self.id(),
                timeout,
                openai::parse_stream_chunk,
            )
            .await
            {
                return Ok(fallback_res);
            }
        }

        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zai_reports_identity_and_models() {
        let provider = ZaiProvider;
        assert_eq!(provider.id(), "zai");
        assert_eq!(provider.default_base_url(), INTERNATIONAL_BASE_URL);
        assert!(provider.supports("glm-4-flash"));
        assert!(provider.supports("zai/glm-4-plus"));
        assert!(provider.supports("zai/codegeex-4"));
        assert!(provider.supports("zai/glm-5.3"));
        assert!(provider.supports("glm-5.3-flash"));
        assert!(provider.supports("glm-custom-variant"));
    }

    #[test]
    fn zai_sanitizes_temperature_zero() {
        let provider = ZaiProvider;
        let mut req = NormalizedRequest::simple("glm-4-flash", "test");
        req.temperature = Some(0.0);
        let body = provider.build_body(&req, "glm-4-flash");
        assert_eq!(body["temperature"], 0.01);
    }
}
