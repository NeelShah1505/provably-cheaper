//! Regression tests for the Critical and High findings in `docs/audit.md`, against a real
//! database. Each test names the finding it pins down.
//!
//! Skipped without `AEGIS_TEST_DATABASE_URL` — run `scripts/test-integration.sh`.

mod common;

use aegis_gateway::config::Config;
use aegis_gateway::routes::management;
use aegis_gateway::{build_router, AppState};
use axum::extract::{Json, State};
use axum::http::StatusCode;
use common::{create_key, create_org, repo, setup, skip, Fixture};
use sqlx::PgPool;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower::ServiceExt;

/// The ten accounts migration 0019 seeds.
const DEMO_EMAILS: &[&str] = &[
    "dev-free@aegis.local",
    "dev-pro@aegis.local",
    "owner-team@aegis.local",
    "admin-team@aegis.local",
    "member-team@aegis.local",
    "viewer-team@aegis.local",
    "owner-enterprise@aegis.local",
    "admin-enterprise@aegis.local",
    "member-enterprise@aegis.local",
    "viewer-enterprise@aegis.local",
];

/// The password migration 0019 published in its own header comment. Asserting that it no
/// longer opens anything is the point of this test.
const PUBLISHED_DEMO_PASSWORD: &str = concat!("password", "123456");

async fn body_json(response: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .expect("body");
    serde_json::from_slice(&bytes).expect("json")
}

#[tokio::test]
async fn a001_seeded_demo_accounts_cannot_sign_in() {
    let Some((state, pool)) = setup().await else {
        return skip("a001_seeded_demo_accounts_cannot_sign_in");
    };

    for email in DEMO_EMAILS {
        let response = management::login(
            State(state.clone()),
            axum::http::HeaderMap::new(),
            Json(management::LoginRequest {
                email: email.to_string(),
                password: PUBLISHED_DEMO_PASSWORD.to_string(),
                totp_code: None,
            }),
        )
        .await;
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "{email} must not be able to sign in with the published demo password"
        );

        let user = repo::find_user_by_email(&pool, email)
            .await
            .expect("query")
            .expect("migration 0019 seeds this user");
        assert!(
            user.password_hash.is_none(),
            "{email}: password must be cleared"
        );
        assert!(!user.is_active(), "{email}: account must be disabled");
    }
}

#[tokio::test]
async fn a002_signup_cannot_self_grant_a_paid_plan() {
    let Some((state, pool)) = setup().await else {
        return skip("a002_signup_cannot_self_grant_a_paid_plan");
    };

    for asked in ["enterprise", "team", "pro"] {
        let email = format!(
            "selfgrant-{asked}-{}@aegis-test.local",
            uuid::Uuid::new_v4()
        );
        let response = management::signup(
            State(state.clone()),
            axum::http::HeaderMap::new(),
            Json(management::SignupRequest {
                email: email.clone(),
                password: "a long enough password".into(),
                name: None,
                plan: Some(asked.into()),
                org_name: Some(format!("Self grant {asked}")),
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = body_json(response).await;
        assert_eq!(
            body["organization"]["plan"], "free",
            "asking for {asked} at signup must not grant it"
        );
        assert_eq!(body["organization"]["savings_share_bp"], 0);
        assert_eq!(
            body["intended_plan"], asked,
            "the requested plan comes back as the checkout target"
        );
    }

    // With no plan in the request, the deployment default applies (free in tests).
    let response = management::signup(
        State(state.clone()),
        axum::http::HeaderMap::new(),
        Json(management::SignupRequest {
            email: format!("noplan-{}@aegis-test.local", uuid::Uuid::new_v4()),
            password: "a long enough password".into(),
            name: None,
            plan: None,
            org_name: None,
        }),
    )
    .await;
    let body = body_json(response).await;
    assert_eq!(body["organization"]["plan"], "free");
    assert!(body["intended_plan"].is_null());

    let _ = pool;
}

#[tokio::test]
async fn a002_new_orgs_get_the_savings_share_of_their_plan() {
    let Some((_state, pool)) = setup().await else {
        return skip("a002_new_orgs_get_the_savings_share_of_their_plan");
    };

    for (plan, expected_bp) in [
        ("free", 0),
        ("pro", 2_000),
        ("team", 1_500),
        ("enterprise", 1_000),
    ] {
        let user = repo::create_user(
            &pool,
            &format!("share-{plan}-{}@aegis-test.local", uuid::Uuid::new_v4()),
            Some("$argon2id$fake"),
            None,
        )
        .await
        .expect("user");
        let org = repo::create_org_with_owner(
            &pool,
            &format!("share {plan}"),
            &format!("share-{plan}-{}", uuid::Uuid::new_v4().simple()),
            plan,
            user.id,
        )
        .await
        .expect("org");
        assert_eq!(
            org.savings_share_bp, expected_bp,
            "a {plan} org must bill the {plan} savings share"
        );
    }
}

// ---------------------------------------------------------------------------------------
// A-016: streams are bounded by silence and length, never by the provider timeout
//
// End to end, with nothing mocked between the HTTP request and the socket: an API key
// from the database, an encrypted BYOK credential whose base URL is a loopback fake
// upstream, the real OpenAI adapter, the production HTTP client (whose own default
// timeout a stream must not inherit), and the full router with its request deadline.
// ---------------------------------------------------------------------------------------

/// What the fake upstream streams back for one request.
#[derive(Clone)]
struct Reply {
    words: Vec<&'static str>,
    gap: Duration,
    /// After the words, hold the connection open and send nothing, instead of finishing.
    stall: bool,
}

/// A loopback OpenAI-compatible endpoint that plays `replies` in order, one per request
/// (the last one repeats), counting the requests it served. Returns its base URL.
async fn fake_upstream(replies: Vec<Reply>) -> (String, Arc<AtomicUsize>) {
    let served = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&served);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address");
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move || {
            let index = counter.fetch_add(1, Ordering::SeqCst);
            let reply = replies[index.min(replies.len() - 1)].clone();
            async move {
                let body = async_stream::stream! {
                    for word in reply.words {
                        tokio::time::sleep(reply.gap).await;
                        let chunk = serde_json::json!({
                            "object": "chat.completion.chunk",
                            "choices": [{"index": 0, "delta": {"content": word}, "finish_reason": null}]
                        });
                        yield Ok::<_, std::convert::Infallible>(
                            axum::body::Bytes::from(format!("data: {chunk}\n\n")),
                        );
                    }
                    if reply.stall {
                        std::future::pending::<()>().await;
                    }
                    let last = serde_json::json!({
                        "object": "chat.completion.chunk",
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 12, "completion_tokens": 8}
                    });
                    yield Ok(axum::body::Bytes::from(format!("data: {last}\n\ndata: [DONE]\n\n")));
                };
                axum::response::Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(axum::body::Body::from_stream(body))
                    .expect("valid response")
            }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}/v1"), served)
}

/// Application state on the test database with the production HTTP client, after `tune`
/// has adjusted the config.
fn streaming_state(pool: PgPool, tune: impl FnOnce(&mut Config)) -> AppState {
    let mut config = Config::for_tests();
    // The fixture organisations are created in the schema's default region; an instance
    // elsewhere would refuse them before any stream opened.
    config.region = "eu-central".to_string();
    tune(&mut config);
    AppState {
        http: aegis_gateway::providers::build_http_client(&config).expect("client builds"),
        config: Arc::new(config),
        db: Some(pool),
        ..AppState::for_tests()
    }
}

/// An organisation whose only provider is a BYOK OpenAI credential pointing at
/// `base_url`, and an API key for it. Inserted through the repository directly: the
/// SSRF guard on the API path would, rightly, refuse a loopback address.
async fn org_with_byok_endpoint(
    pool: &PgPool,
    state: &AppState,
    label: &str,
    base_url: &str,
) -> (Fixture, String) {
    let fixture = create_org(pool, label).await;
    let (key, _) = create_key(pool, &fixture, label).await;
    let encrypted = aegis_gateway::crypto::encrypt(
        &state.config.master_key,
        b"sk-a016-placeholder-not-a-real-key",
    )
    .expect("encrypt");
    repo::create_credential(
        pool,
        fixture.org_id,
        "openai",
        &encrypted,
        Some("...-key"),
        Some(base_url),
        Some("A-016 fake upstream"),
        true,
    )
    .await
    .expect("credential");
    (fixture, key)
}

/// One deterministic, so cacheable, streaming request through the full router.
async fn stream_through_router(state: &AppState, key: &str) -> (StatusCode, String) {
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            serde_json::json!({
                "model": "openai/gpt-4o-mini",
                "messages": [{"role": "user", "content": "Summarise the plot of Hamlet."}],
                "stream": true,
                "temperature": 0.0
            })
            .to_string(),
        ))
        .expect("request builds");
    let response = build_router(state.clone())
        .oneshot(request)
        .await
        .expect("the router always answers");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn a016_a_byok_stream_longer_than_the_provider_timeout_is_delivered_whole() {
    let Some(pool) = common::test_pool().await else {
        return skip("a016_a_byok_stream_longer_than_the_provider_timeout_is_delivered_whole");
    };
    let words = vec![
        "To ", "be ", "or ", "not ", "to ", "be, ", "that ", "is ", "the ", "question",
    ];
    let (base_url, served) = fake_upstream(vec![Reply {
        words: words.clone(),
        gap: Duration::from_millis(250),
        stall: false,
    }])
    .await;
    // Every provider timeout at one second, so the shared client's default timeout is one
    // second too. The stream runs for two and a half.
    let state = streaming_state(pool.clone(), |config| {
        config.provider_timeout = Duration::from_secs(1);
        config.provider_timeout_reasoning = Duration::from_secs(1);
    });
    let (fixture, key) = org_with_byok_endpoint(&pool, &state, "a016-long", &base_url).await;

    let started = Instant::now();
    let (status, sse) = stream_through_router(&state, &key).await;

    assert_eq!(status, StatusCode::OK);
    assert!(
        !sse.contains("\"error\""),
        "a steady stream must not be cut at the provider timeout: {sse}"
    );
    for word in &words {
        assert!(
            sse.contains(&format!("\"{word}\"")),
            "missing {word:?}: {sse}"
        );
    }
    assert!(sse.contains("[DONE]"), "{sse}");
    assert!(started.elapsed() >= Duration::from_millis(2_500));
    assert_eq!(served.load(Ordering::SeqCst), 1);

    common::cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn a016_a_stalled_byok_stream_is_cut_with_an_error_and_never_cached() {
    let Some(pool) = common::test_pool().await else {
        return skip("a016_a_stalled_byok_stream_is_cut_with_an_error_and_never_cached");
    };
    let (base_url, served) = fake_upstream(vec![
        Reply {
            words: vec!["Half ", "an ", "answer "],
            gap: Duration::from_millis(50),
            stall: true,
        },
        Reply {
            words: vec!["The ", "whole ", "answer"],
            gap: Duration::from_millis(50),
            stall: false,
        },
    ])
    .await;
    let state = streaming_state(pool.clone(), |config| {
        config.provider_timeout = Duration::from_secs(1);
        config.provider_timeout_reasoning = Duration::from_secs(1);
        config.stream_idle_timeout = Duration::from_secs(1);
    });
    let (fixture, key) = org_with_byok_endpoint(&pool, &state, "a016-stall", &base_url).await;

    let started = Instant::now();
    let (status, sse) = stream_through_router(&state, &key).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the headers went out before the stall"
    );
    assert!(
        sse.contains("\"Half \""),
        "what arrived is delivered: {sse}"
    );
    assert!(
        sse.contains("\"provider_timeout\"") && sse.contains("idle timeout"),
        "the stall must end in an error event naming the idle limit: {sse}"
    );
    assert!(
        !sse.contains("[DONE]"),
        "a cut-off stream must not end with the completion sentinel: {sse}"
    );
    assert!(started.elapsed() < Duration::from_secs(15));

    // Asked again, the request reaches the upstream: the half answer was not cached in
    // any tier.
    let (status, sse) = stream_through_router(&state, &key).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        sse.contains("\"whole \"") && sse.contains("[DONE]"),
        "{sse}"
    );
    assert_eq!(
        served.load(Ordering::SeqCst),
        2,
        "a truncated stream must never be served from cache"
    );

    common::cleanup(&pool, &fixture).await;
}
