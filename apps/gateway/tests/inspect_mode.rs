//! Tests for the temporary DPDP/policy outbound query inspection mode
//! (`AEGIS_DEBUG_INSPECT_PROMPT`).

mod common;

use aegis_gateway::config::Config;
use aegis_gateway::db::repo;
use aegis_gateway::providers::mock::{MockProvider, RecordedCall};
use aegis_gateway::providers::ProviderRegistry;
use aegis_gateway::AppState;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::sync::Arc;
use tower::ServiceExt;

async fn body_json(response: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("response body");
    serde_json::from_slice(&bytes).expect("valid json body")
}

struct MockPool {
    openai: Arc<MockProvider>,
    anthropic: Arc<MockProvider>,
    google: Arc<MockProvider>,
}

impl MockPool {
    fn total_calls(&self) -> u64 {
        self.openai.call_count() + self.anthropic.call_count() + self.google.call_count()
    }

    fn all_calls(&self) -> Vec<RecordedCall> {
        let mut out = self.openai.calls();
        out.extend(self.anthropic.calls());
        out.extend(self.google.calls());
        out
    }
}

fn state_with_mocks(pool: sqlx::PgPool, debug_inspect_prompt: bool) -> (AppState, MockPool) {
    let openai = Arc::new(MockProvider::serving("openai"));
    let anthropic = Arc::new(MockProvider::serving("anthropic"));
    let google = Arc::new(MockProvider::serving("google"));
    let mut registry = ProviderRegistry::with_builtins();
    registry.register(openai.clone());
    registry.register(anthropic.clone());
    registry.register(google.clone());

    let mut config = Config::for_tests();
    // Fixture organisations are created in the schema's default region.
    config.region = "eu-central".to_string();
    config.debug_inspect_prompt = debug_inspect_prompt;
    config
        .shared_provider_keys
        .insert("openai".into(), vec!["pooled-openai-key".into()]);
    config
        .shared_provider_keys
        .insert("anthropic".into(), vec!["pooled-anthropic-key".into()]);
    config
        .shared_provider_keys
        .insert("google".into(), vec!["pooled-google-key".into()]);

    let mut state = common::state_with(pool);
    state.config = Arc::new(config);
    state.providers = Arc::new(registry);
    (
        state,
        MockPool {
            openai,
            anthropic,
            google,
        },
    )
}

#[tokio::test]
async fn inspect_is_disabled_by_default_and_leaves_zero_trace() {
    let Some(pool) = common::test_pool().await else {
        return common::skip("inspect_is_disabled_by_default_and_leaves_zero_trace");
    };
    let (state, mocks) = state_with_mocks(pool.clone(), false);
    let fixture = common::create_org_on_plan(&pool, "inspect-off", "enterprise").await;
    let (key, _) = common::create_key(&pool, &fixture, "inspect-off-key").await;
    let router = aegis_gateway::build_router(state);

    let res = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/inspect")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "model": "auto",
                        "messages": [{"role": "user", "content": "hi"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND);

    // When disabled, X-Aegis-Inspect headers on /v1/chat/completions are ignored.
    let chat_res = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/chat/completions")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .header("x-aegis-inspect", "dry-run")
                .body(Body::from(
                    serde_json::json!({
                        "model": "openai/gpt-4o-mini",
                        "messages": [{"role": "user", "content": "hi"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(chat_res.status(), StatusCode::OK);
    let body = body_json(chat_res).await;
    assert!(body.get("aegis_inspect").is_none(), "{body}");
    assert!(body.get("choices").is_some(), "{body}");
    assert_eq!(mocks.total_calls(), 1);

    common::cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn inspect_requires_auth_when_enabled() {
    let Some(pool) = common::test_pool().await else {
        return common::skip("inspect_requires_auth_when_enabled");
    };
    let (state, _) = state_with_mocks(pool, true);
    let router = aegis_gateway::build_router(state);

    let res = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/inspect")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "model": "auto",
                        "messages": [{"role": "user", "content": "hi"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn inspect_redacts_dpdp_pii_across_all_routing_modes_and_named_models() {
    let Some(pool) = common::test_pool().await else {
        return common::skip("inspect_redacts_dpdp_pii_across_all_routing_modes_and_named_models");
    };
    let (state, mocks) = state_with_mocks(pool.clone(), true);
    let fixture = common::create_org_on_plan(&pool, "inspect-on", "enterprise").await;
    let (key, _) = common::create_key(&pool, &fixture, "inspect-on-key").await;

    repo::create_policy(
        &pool,
        fixture.org_id,
        "DPDP Redaction + Tier Policy",
        &serde_json::json!([
            {"when": {}, "then": {"redact_pii": true}},
            {"when": {"model_requested": "openai/gpt-4o"}, "then": {"passthrough": true}}
        ]),
    )
    .await
    .expect("policy created");

    let router = aegis_gateway::build_router(state);
    let payload_with_pii = |model: &str| {
        serde_json::json!({
            "model": model,
            "messages": [
                {
                    "role": "user",
                    "content": "Verify Aadhaar 2345 6789 0123, PAN ABCDE1234F, Mobile +91 9876543210, Email test@example.com"
                },
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {
                            "name": "lookup_kyc",
                            "arguments": "{\"pan\":\"ABCDE1234F\"}"
                        }
                    }]
                },
                {
                    "role": "tool",
                    "tool_call_id": "call_1",
                    "content": "ok"
                }
            ]
        })
        .to_string()
    };

    for model in [
        "auto",
        "economy",
        "balanced",
        "quality",
        "speed",
        "openai/gpt-4o",
    ] {
        let res = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/inspect")
                    .header("authorization", format!("Bearer {key}"))
                    .header("content-type", "application/json")
                    .body(Body::from(payload_with_pii(model)))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "model={model}");
        let body = body_json(res).await;
        assert_eq!(body["mode"], "dry_run");
        assert_eq!(body["provider_called"], false);
        assert_eq!(body["requested_model"], model);
        assert_eq!(body["policy"]["active_policy"], true);
        assert_eq!(body["policy"]["redact_pii_applied"], true);
        assert!(
            body["policy"]["redactions_count"].as_u64().unwrap_or(0) >= 2,
            "{body}"
        );
        if model == "openai/gpt-4o" {
            assert_eq!(body["routed_model"], "openai/gpt-4o");
            assert_eq!(body["policy"]["routing_action"], "passthrough");
        }
        let serialized_outbound = body["outbound_query"].to_string();
        assert!(
            serialized_outbound.contains("[REDACTED:AADHAAR]"),
            "{serialized_outbound}"
        );
        assert!(
            serialized_outbound.contains("[REDACTED:PAN]"),
            "{serialized_outbound}"
        );
        assert!(
            serialized_outbound.contains("[REDACTED:PHONE]"),
            "{serialized_outbound}"
        );
        assert!(
            serialized_outbound.contains("[REDACTED:EMAIL]"),
            "{serialized_outbound}"
        );
        assert!(
            !serialized_outbound.contains("2345 6789 0123"),
            "{serialized_outbound}"
        );
        assert!(
            !serialized_outbound.contains("ABCDE1234F"),
            "{serialized_outbound}"
        );
        assert!(
            !serialized_outbound.contains("9876543210"),
            "{serialized_outbound}"
        );
        assert!(
            !serialized_outbound.contains("test@example.com"),
            "{serialized_outbound}"
        );
    }

    // Also works via X-Aegis-Inspect: dry-run on /api/v1/chat/completions and /api/v1/messages.
    // Virtual model names (`auto` = balanced) take precedence over X-Aegis-Routing-Hint, while
    // named models (like `openai/gpt-4o-mini` when not pinned/passthrough by policy) honor the hint.
    let chat_dry_hinted = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/chat/completions")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .header("x-aegis-inspect", "dry-run")
                .header("x-aegis-routing-hint", "economy")
                .body(Body::from(payload_with_pii("openai/gpt-4o-mini")))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(chat_dry_hinted.status(), StatusCode::OK);
    let chat_dry_hinted_body = body_json(chat_dry_hinted).await;
    assert_eq!(chat_dry_hinted_body["mode"], "dry_run");
    assert_eq!(chat_dry_hinted_body["routing_mode"], "economy");

    let chat_dry_virtual = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/chat/completions")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .header("x-aegis-inspect", "dry-run")
                .body(Body::from(payload_with_pii("economy")))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(chat_dry_virtual.status(), StatusCode::OK);
    let chat_dry_virtual_body = body_json(chat_dry_virtual).await;
    assert_eq!(chat_dry_virtual_body["mode"], "dry_run");
    assert_eq!(chat_dry_virtual_body["routing_mode"], "economy");

    let anthropic_dry = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/messages")
                .header("x-api-key", &key)
                .header("content-type", "application/json")
                .header("x-aegis-inspect", "dry-run")
                .body(Body::from(
                    serde_json::json!({
                        "model": "auto",
                        "max_tokens": 128,
                        "messages": [{"role": "user", "content": "PAN ABCDE1234F"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(anthropic_dry.status(), StatusCode::OK);
    let anthropic_dry_body = body_json(anthropic_dry).await;
    assert_eq!(anthropic_dry_body["mode"], "dry_run");
    assert!(anthropic_dry_body["outbound_query"]
        .to_string()
        .contains("[REDACTED:PAN]"));
    assert!(!anthropic_dry_body["outbound_query"]
        .to_string()
        .contains("ABCDE1234F"));

    assert_eq!(
        mocks.total_calls(),
        0,
        "dry-run must never call upstream providers"
    );
    common::cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn inspect_live_mode_returns_exact_redacted_query_alongside_model_answer() {
    let Some(pool) = common::test_pool().await else {
        return common::skip(
            "inspect_live_mode_returns_exact_redacted_query_alongside_model_answer",
        );
    };
    let (state, mocks) = state_with_mocks(pool.clone(), true);
    let fixture = common::create_org_on_plan(&pool, "inspect-live", "enterprise").await;
    let (key, _) = common::create_key(&pool, &fixture, "inspect-live-key").await;

    repo::create_policy(
        &pool,
        fixture.org_id,
        "DPDP Redaction",
        &serde_json::json!([{"when": {}, "then": {"redact_pii": true}}]),
    )
    .await
    .expect("policy created");

    let router = aegis_gateway::build_router(state);
    let res = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/chat/completions")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .header("x-aegis-inspect", "live")
                .body(Body::from(
                    serde_json::json!({
                        "model": "auto",
                        "messages": [{"role": "user", "content": "Check Aadhaar 2345 6789 0123 and PAN ABCDE1234F"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert!(body.get("choices").is_some(), "{body}");
    assert_eq!(body["aegis_inspect"]["mode"], "live");
    assert_eq!(body["aegis_inspect"]["provider_called"], true);
    let outbound = body["aegis_inspect"]["outbound_query"].to_string();
    assert!(outbound.contains("[REDACTED:AADHAAR]"), "{outbound}");
    assert!(outbound.contains("[REDACTED:PAN]"), "{outbound}");
    assert!(!outbound.contains("2345 6789 0123"), "{outbound}");
    assert!(!outbound.contains("ABCDE1234F"), "{outbound}");

    let calls = mocks.all_calls();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].sent_text.contains("[REDACTED:AADHAAR]"));
    assert!(calls[0].sent_text.contains("[REDACTED:PAN]"));
    assert!(!calls[0].sent_text.contains("2345 6789 0123"));
    assert!(!calls[0].sent_text.contains("ABCDE1234F"));

    common::cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn inspect_matches_virtual_model_policies_and_reports_passthrough_mode() {
    let Some(pool) = common::test_pool().await else {
        return common::skip("inspect_matches_virtual_model_policies_and_reports_passthrough_mode");
    };
    let (state, mocks) = state_with_mocks(pool.clone(), true);
    let fixture = common::create_org_on_plan(&pool, "inspect-vpolicy", "enterprise").await;
    let (key, _) = common::create_key(&pool, &fixture, "inspect-vpolicy-key").await;

    repo::create_policy(
        &pool,
        fixture.org_id,
        "Economy Pin + DPDP",
        &serde_json::json!([{
            "when": {"routing_mode": "economy"},
            "then": {"redact_pii": true, "pin_model": "openai/gpt-4o-mini"}
        }]),
    )
    .await
    .expect("policy created");

    let router = aegis_gateway::build_router(state);
    let econ_res = router
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/inspect")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "model": "economy",
                        "messages": [{"role": "user", "content": "PAN ABCDE1234F"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(econ_res.status(), StatusCode::OK);
    let econ_body = body_json(econ_res).await;
    assert_eq!(econ_body["routed_model"], "openai/gpt-4o-mini");
    assert_eq!(
        econ_body["policy"]["routing_action"],
        "pin_model:openai/gpt-4o-mini"
    );
    assert_eq!(econ_body["policy"]["redact_pii_applied"], true);
    assert!(econ_body["outbound_query"]
        .to_string()
        .contains("[REDACTED:PAN]"));

    let pass_res = router
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/inspect")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .header("x-aegis-routing-hint", "passthrough")
                .body(Body::from(
                    serde_json::json!({
                        "model": "openai/gpt-4o",
                        "messages": [{"role": "user", "content": "hello"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(pass_res.status(), StatusCode::OK);
    let pass_body = body_json(pass_res).await;
    assert_eq!(pass_body["routing_mode"], "passthrough");
    assert_eq!(pass_body["routed_model"], "openai/gpt-4o");
    assert_eq!(mocks.total_calls(), 0);

    common::cleanup(&pool, &fixture).await;
}
