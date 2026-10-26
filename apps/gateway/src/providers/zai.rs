//! Zhipu AI (Z.ai / BigModel) adapter. OpenAI-compatible chat completions for the GLM model family.
//!
//! Supports both:
//! - International Z.ai (`https://api.z.ai/api/paas/v4`) - default for global & self-hosted users
//! - Mainland China BigModel (`https://open.bigmodel.cn/api/paas/v4`) - domestic endpoint
//!
//! Automatically falls back between endpoints if no explicit base URL is specified,
//! ensuring API keys created on either portal work seamlessly without cryptic 401 errors.

use super::openai;
use super::{ChunkStream, Credential, Provider, StreamTimeouts};
use crate::error::{AegisError, Result};
use crate::types::{NormalizedRequest, NormalizedResponse, StreamChunk};
use async_trait::async_trait;
use std::time::Duration;

pub const INTERNATIONAL_BASE_URL: &str = "https://api.z.ai/api/paas/v4";
pub const MAINLAND_BASE_URL: &str = "https://open.bigmodel.cn/api/paas/v4";
/// Endpoint for GLM Coding Plan subscriptions. Keys issued under a coding plan
/// authenticate here and are rejected by the general endpoint above — verified
/// 2026-09-21 (both endpoints exist and are auth-gated; a coding-plan key 401s on
/// `api/paas/v4`). Without this in the chain, a valid coding-plan key shows as
/// unreachable in the Providers dashboard while every real request fails over and
/// fails, because the old two-endpoint fallback never tried the one base URL the
/// key actually works against.
pub const CODING_BASE_URL: &str = "https://api.z.ai/api/coding/paas/v4";

/// Every base URL a key without an explicit `base_url` is tried against, in order.
///
/// Exported so the credential-test path and the provider-health sweep probe exactly
/// the same chain the adapter serves real traffic through — a reachability display
/// that checks fewer endpoints than the adapter would fall back to reports
/// "unreachable" for keys that work.
pub const FALLBACK_BASE_URLS: &[&str] =
    &[INTERNATIONAL_BASE_URL, CODING_BASE_URL, MAINLAND_BASE_URL];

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

// One parameter per concern of a single POST; a bundling struct would only relocate
// them (see the same allowance on `Router::select_at_tier`).
#[allow(clippy::too_many_arguments)]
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
    // As in the shared `Provider::call`: honour the provider's own `Retry-After` on a 429
    // rather than falling back to the 2s default cooldown (track R review round 3).
    let retry_after = super::retry_after_header(response.headers());
    let body_str = response.text().await.unwrap_or_default();

    if !status.is_success() {
        return Err(AegisError::Provider {
            provider: provider.id().to_string(),
            status: status.as_u16(),
            message: super::with_retry_after(
                super::extract_provider_error(&body_str),
                status,
                retry_after,
            ),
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
        // With an explicit base_url the caller chose their endpoint; try only that.
        // Otherwise walk the whole chain: general international, coding plan, mainland.
        // The first success wins; if every base fails, the *primary* error is the one
        // worth surfacing (a key bad on api.z.ai is the fact to report, not whatever
        // open.bigmodel.cn said about a foreign key).
        // A named local, not a match on the `as_deref()` expression: the slice below
        // borrows the `Option`'s storage, and a scrutinee temporary would be dropped
        // at the end of the match while `bases` is still live.
        let explicit_base = credential.base_url.as_deref();
        let bases: &[&str] = match &explicit_base {
            Some(url) => std::slice::from_ref(url),
            None => FALLBACK_BASE_URLS,
        };

        let mut primary_err = None;
        for (i, base) in bases.iter().enumerate() {
            let url = format!("{}{}", base.trim_end_matches('/'), self.chat_path(model));
            match do_chat_post(
                self,
                http,
                &url,
                request,
                model,
                credential,
                timeout,
                idempotency_key,
            )
            .await
            {
                Ok(response) => return Ok(response),
                Err(e) => {
                    if i == 0 {
                        primary_err = Some(e);
                    }
                }
            }
        }
        Err(primary_err
            .expect("bases is never empty: it is either the explicit base or FALLBACK_BASE_URLS"))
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
        let explicit_base = credential.base_url.as_deref();
        let bases: &[&str] = match &explicit_base {
            Some(url) => std::slice::from_ref(url),
            None => FALLBACK_BASE_URLS,
        };

        let mut body = self.build_body(request, model);
        if let Some(map) = body.as_object_mut() {
            map.insert("stream".into(), serde_json::json!(true));
        }

        let headers =
            crate::providers::with_idempotency_key(self.auth_headers(credential), idempotency_key);

        let mut primary_err = None;
        for (i, base) in bases.iter().enumerate() {
            let url = format!("{}{}", base.trim_end_matches('/'), self.chat_path(model));
            match openai::open_stream(
                http,
                &url,
                body.clone(),
                headers.clone(),
                self.id(),
                timeouts,
                openai::parse_stream_chunk,
            )
            .await
            {
                Ok(stream) => return Ok(stream),
                Err(e) => {
                    if i == 0 {
                        primary_err = Some(e);
                    }
                }
            }
        }
        Err(primary_err
            .expect("bases is never empty: it is either the explicit base or FALLBACK_BASE_URLS"))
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

    #[test]
    fn the_fallback_chain_includes_the_coding_plan_endpoint() {
        // A GLM Coding Plan key authenticates only against /api/coding/paas/v4. If that
        // base is missing from the chain, a valid key is reported unreachable by every
        // probe that uses FALLBACK_BASE_URLS while the adapter simultaneously fails to
        // serve it — the exact "zai is unreachable" dashboard state.
        assert!(FALLBACK_BASE_URLS.contains(&CODING_BASE_URL));
        assert_eq!(FALLBACK_BASE_URLS.first(), Some(&INTERNATIONAL_BASE_URL));
        assert!(FALLBACK_BASE_URLS.contains(&MAINLAND_BASE_URL));
        // No duplicates: a double attempt doubles the provider-side error budget a
        // failing key burns on every request.
        let mut seen = std::collections::HashSet::new();
        for base in FALLBACK_BASE_URLS {
            assert!(
                seen.insert(base),
                "duplicate base URL in the zai fallback chain"
            );
        }
    }
}
