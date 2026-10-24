//! Regression tests for the Critical and High findings in `docs/audit.md`, against a real
//! database. Each test names the finding it pins down.
//!
//! Skipped without `AEGIS_TEST_DATABASE_URL` — run `scripts/test-integration.sh`.

mod common;

use aegis_gateway::billing::features::PlanTier;
use aegis_gateway::config::{Config, Environment};
use aegis_gateway::routes::management;
use aegis_gateway::AppState;
use axum::extract::{Json, Query, State};
use axum::http::{HeaderMap, StatusCode};
use common::{cleanup, create_org, repo, setup, skip};
use std::sync::Arc;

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
            aegis_gateway::middleware::client_ip::ClientIp::unknown(),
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
            aegis_gateway::middleware::client_ip::ClientIp::unknown(),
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
        aegis_gateway::middleware::client_ip::ClientIp::unknown(),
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

// ---------------------------------------------------------------------------
// A-007: the login throttle keys on the connection, not on what the caller claims.
//
// These drive the real router, so the address comes from the connection (via
// `MockConnectInfo`, which stands in for `into_make_service_with_connect_info`) and the
// headers travel exactly as a client would send them.
// ---------------------------------------------------------------------------

/// A peer address no earlier run has used. With a real Redis store, a previous run's
/// 60-second window would otherwise still be counting against a fixed address.
/// `2001:db8::/32` is the IPv6 documentation range, so it is never a real client.
fn a007_fresh_peer() -> std::net::SocketAddr {
    let random = uuid::Uuid::new_v4().as_u128() & ((1u128 << 96) - 1);
    let address = std::net::Ipv6Addr::from((0x2001_0db8u128 << 96) | random);
    std::net::SocketAddr::new(address.into(), 40_000)
}

/// The rate limiter runs on Redis in production; use it when the harness provides one
/// (`scripts/test-integration.sh` always does).
async fn a007_with_production_store(state: aegis_gateway::AppState) -> aegis_gateway::AppState {
    match common::test_redis_store().await {
        Some(store) => aegis_gateway::AppState {
            store: std::sync::Arc::new(store),
            ..state
        },
        None => state,
    }
}

/// A wrong-password login carrying whatever forwarding headers the caller chose.
fn a007_login(
    email: &str,
    forwarded_for: &str,
    cf_connecting_ip: &str,
) -> axum::http::Request<axum::body::Body> {
    axum::http::Request::builder()
        .method("POST")
        .uri("/api/auth/login")
        .header("content-type", "application/json")
        .header("x-forwarded-for", forwarded_for)
        .header("cf-connecting-ip", cf_connecting_ip)
        .body(axum::body::Body::from(
            serde_json::json!({"email": email, "password": "not the password at all"}).to_string(),
        ))
        .expect("request builds")
}

#[tokio::test]
async fn a007_rotating_forwarded_headers_cannot_dodge_the_login_throttle() {
    use axum::extract::connect_info::MockConnectInfo;
    use tower::ServiceExt;

    let Some((state, pool)) = setup().await else {
        return skip("a007_rotating_forwarded_headers_cannot_dodge_the_login_throttle");
    };
    let state = a007_with_production_store(state).await;
    let fixture = common::create_org(&pool, "a007-login").await;

    // No proxy is trusted (the default), and this caller is not one anyway.
    let attacker =
        aegis_gateway::build_router(state.clone()).layer(MockConnectInfo(a007_fresh_peer()));

    // A password-guessing script that claims a brand-new address on every attempt —
    // the exact bypass: each claim used to be its own throttle bucket.
    for attempt in 0..20 {
        let claimed = format!("198.51.100.{attempt}");
        let response = attacker
            .clone()
            .oneshot(a007_login(&fixture.email, &claimed, &claimed))
            .await
            .expect("router responds");
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "attempt {attempt} is a wrong password, inside the 20/min allowance"
        );
    }
    let response = attacker
        .clone()
        .oneshot(a007_login(
            &fixture.email,
            "203.0.113.200, 198.51.100.201",
            "198.51.100.202",
        ))
        .await
        .expect("router responds");
    assert_eq!(
        response.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "the 21st attempt from one connection must be throttled, whatever its headers claim"
    );

    // The bucket belongs to that connection, not to everybody: another client still gets
    // an ordinary answer.
    let neighbour =
        aegis_gateway::build_router(state.clone()).layer(MockConnectInfo(a007_fresh_peer()));
    let response = neighbour
        .oneshot(a007_login(&fixture.email, "198.51.100.7", "198.51.100.7"))
        .await
        .expect("router responds");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    common::cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn a007_behind_a_trusted_proxy_the_throttle_follows_the_client_the_proxy_saw() {
    use aegis_gateway::middleware::client_ip::TrustedProxies;
    use axum::extract::connect_info::MockConnectInfo;
    use tower::ServiceExt;

    let Some((state, pool)) = setup().await else {
        return skip("a007_behind_a_trusted_proxy_the_throttle_follows_the_client_the_proxy_saw");
    };
    // The office deployment's shape: nginx reaching the gateway over a private Docker
    // bridge, and that bridge's range trusted.
    let config = aegis_gateway::config::Config {
        trusted_proxies: TrustedProxies::parse("172.16.0.0/12").expect("ranges"),
        ..(*state.config).clone()
    };
    let state = a007_with_production_store(aegis_gateway::AppState {
        config: std::sync::Arc::new(config),
        ..state
    })
    .await;
    let fixture = common::create_org(&pool, "a007-proxy").await;
    let nginx = std::net::SocketAddr::from(([172, 18, 0, 2], 50_000));
    let proxy = aegis_gateway::build_router(state.clone()).layer(MockConnectInfo(nginx));

    // The address nginx saw and appended. Everything left of it is the caller's to write,
    // and the caller writes something new every time, plus a CF-Connecting-IP that nginx
    // passes through untouched.
    let client = a007_fresh_peer().ip();
    for attempt in 0..20 {
        let chain = format!("198.51.100.{attempt}, {client}");
        let response = proxy
            .clone()
            .oneshot(a007_login(&fixture.email, &chain, "198.51.100.250"))
            .await
            .expect("router responds");
        assert_eq!(
            response.status(),
            StatusCode::UNAUTHORIZED,
            "attempt {attempt} is a wrong password, inside the 20/min allowance"
        );
    }
    let chain = format!("198.51.100.99, {client}");
    let response = proxy
        .clone()
        .oneshot(a007_login(&fixture.email, &chain, "198.51.100.251"))
        .await
        .expect("router responds");
    assert_eq!(
        response.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "the client nginx saw is throttled, whatever it wrote to the left of that"
    );

    // Another client behind the same proxy has its own bucket. Trusting the proxy is what
    // keeps everyone behind it from sharing one.
    let other = a007_fresh_peer().ip().to_string();
    let response = proxy
        .oneshot(a007_login(&fixture.email, &other, "198.51.100.252"))
        .await
        .expect("router responds");
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    common::cleanup(&pool, &fixture).await;
}

// ---------------------------------------------------------------------------
// A-006 — plan gates must not depend on the deployment environment.
// ---------------------------------------------------------------------------

/// A deployment in `environment` with an optional `AEGIS_PLAN_FLOOR`, on the real test
/// database.
fn deployment(
    pool: &sqlx::PgPool,
    environment: Environment,
    plan_floor: Option<PlanTier>,
) -> AppState {
    let mut config = Config::for_tests();
    config.environment = environment;
    config.plan_floor = plan_floor;
    AppState {
        config: Arc::new(config),
        db: Some(pool.clone()),
        ..AppState::for_tests()
    }
}

/// An owner's session, built directly against the database (see
/// `auth_and_billing.rs::owner_session_headers` for why the login endpoint is skipped).
async fn owner_session(pool: &sqlx::PgPool, fixture: &common::Fixture) -> HeaderMap {
    use aegis_gateway::crypto;

    let generated = crypto::generate_session_token();
    repo::create_session(
        pool,
        fixture.user_id,
        &generated.hash,
        chrono::Utc::now() + chrono::Duration::days(1),
    )
    .await
    .expect("session creation");
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::COOKIE,
        axum::http::HeaderValue::from_str(&format!("aegis_session={}", generated.plaintext))
            .unwrap(),
    );
    headers
}

/// Use up the two provider keys the Free plan allows, so the next one tests the limit.
async fn use_free_byok_allowance(state: &AppState, pool: &sqlx::PgPool, org_id: uuid::Uuid) {
    let encrypted =
        aegis_gateway::crypto::encrypt(&state.config.master_key, b"sk-existing").expect("encrypt");
    for provider in ["openai", "anthropic"] {
        repo::create_credential(
            pool,
            org_id,
            provider,
            &encrypted,
            Some("...ting"),
            None,
            None,
            true,
        )
        .await
        .expect("credential");
    }
}

async fn create_team(state: &AppState, headers: &HeaderMap) -> axum::response::Response {
    management::create_team(
        State(state.clone()),
        headers.clone(),
        Json(management::CreateTeamRequest {
            name: "a006-project".into(),
            monthly_budget_mc: None,
            default_routing_mode: None,
        }),
    )
    .await
}

async fn list_audit_log(state: &AppState, headers: &HeaderMap) -> axum::response::Response {
    management::list_audit_log(
        State(state.clone()),
        headers.clone(),
        Query(management::AuditLogQuery {
            limit: None,
            offset: None,
        }),
    )
    .await
}

async fn add_third_provider_key(state: &AppState, headers: &HeaderMap) -> axum::response::Response {
    management::create_provider(
        State(state.clone()),
        headers.clone(),
        Json(management::CreateCredentialRequest {
            provider: "google".into(),
            api_key: "AIza-a006-test-key".into(),
            base_url: None,
            label: None,
            is_default: Some(true),
        }),
    )
    .await
}

/// `require_plan_feature` returned Ok for every Dev and SelfHosted deployment, the Free
/// BYOK limit was skipped for SelfHosted, and `/api/billing/plan` and `/api/models`
/// reported a free org as Enterprise there — while an unset AEGIS_ENV meant Dev. Without a
/// plan floor, a free org is now a free org whatever the environment.
#[tokio::test]
async fn a006_a_free_org_stays_gated_in_dev_and_self_hosted_without_a_plan_floor() {
    let Some((_, pool)) = setup().await else {
        return skip("a006_a_free_org_stays_gated_in_dev_and_self_hosted_without_a_plan_floor");
    };

    for environment in [Environment::Dev, Environment::SelfHosted] {
        let state = deployment(&pool, environment, None);
        let fixture = create_org(&pool, "a006-gated").await;
        let headers = owner_session(&pool, &fixture).await;

        let response = create_team(&state, &headers).await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "{environment:?}: a Team feature must be refused to a free org"
        );
        assert_eq!(
            body_json(response).await["error"]["type"],
            "plan_restricted"
        );

        let response = list_audit_log(&state, &headers).await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "{environment:?}: an Enterprise feature must be refused to a free org"
        );

        use_free_byok_allowance(&state, &pool, fixture.org_id).await;
        let response = add_third_provider_key(&state, &headers).await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "{environment:?}: the Free plan's two-key BYOK limit must hold"
        );
        assert_eq!(
            repo::list_credentials(&pool, fixture.org_id)
                .await
                .expect("query")
                .len(),
            2
        );

        // What the dashboard is told: free, gated, capped at the cheap tier.
        let plan =
            body_json(management::billing_plan(State(state.clone()), headers.clone()).await).await;
        assert_eq!(plan["plan"], "free", "{environment:?}");
        assert_eq!(plan["effective_plan"], "free", "{environment:?}");
        assert_eq!(plan["features"]["byok"], true);
        for feature in [
            "savings",
            "budgets",
            "policies",
            "team_management",
            "enterprise",
        ] {
            assert_eq!(
                plan["features"][feature], false,
                "{environment:?}: {feature} must not be reported as included"
            );
        }
        assert_eq!(plan["limits"]["requests_per_minute"], 10);

        let models =
            body_json(management::model_catalogue(State(state.clone()), headers.clone()).await)
                .await;
        assert_eq!(models["plan"], "free", "{environment:?}");
        assert_eq!(models["plan_tier_ceiling"], "cheap", "{environment:?}");

        cleanup(&pool, &fixture).await;
    }
}

/// The explicit replacement for the environment bypass: `AEGIS_PLAN_FLOOR` unlocks every
/// gate and ceiling for a free org — and changes nothing it is billed for.
#[tokio::test]
async fn a006_a_plan_floor_unlocks_a_free_org_without_changing_what_it_is_billed() {
    let Some((_, pool)) = setup().await else {
        return skip("a006_a_plan_floor_unlocks_a_free_org_without_changing_what_it_is_billed");
    };

    for environment in [Environment::Dev, Environment::SelfHosted] {
        let state = deployment(&pool, environment, Some(PlanTier::Enterprise));
        let fixture = create_org(&pool, "a006-floor").await;
        let headers = owner_session(&pool, &fixture).await;

        assert_eq!(
            create_team(&state, &headers).await.status(),
            StatusCode::CREATED,
            "{environment:?}: an Enterprise floor includes Team features"
        );
        assert_eq!(
            list_audit_log(&state, &headers).await.status(),
            StatusCode::OK,
            "{environment:?}: an Enterprise floor includes Enterprise features"
        );
        use_free_byok_allowance(&state, &pool, fixture.org_id).await;
        assert_eq!(
            add_third_provider_key(&state, &headers).await.status(),
            StatusCode::CREATED,
            "{environment:?}: above Free there is no BYOK key limit"
        );

        let plan =
            body_json(management::billing_plan(State(state.clone()), headers.clone()).await).await;
        assert_eq!(plan["effective_plan"], "enterprise", "{environment:?}");
        for feature in [
            "byok",
            "savings",
            "budgets",
            "policies",
            "team_management",
            "enterprise",
        ] {
            assert_eq!(
                plan["features"][feature], true,
                "{environment:?}: {feature}"
            );
        }
        assert_eq!(plan["limits"]["requests_per_minute"], 10_000);
        assert!(plan["limits"]["monthly_request_allowance"].is_null());
        // Billing follows the stored plan, never the floor.
        assert_eq!(plan["plan"], "free", "{environment:?}");
        assert_eq!(plan["savings_share_bp"], 0);
        assert_eq!(plan["subscription_mc"], 0);

        let models =
            body_json(management::model_catalogue(State(state.clone()), headers.clone()).await)
                .await;
        assert_eq!(models["plan"], "free", "{environment:?}");
        assert!(
            models["plan_tier_ceiling"].is_null(),
            "{environment:?}: an Enterprise floor has no model ceiling"
        );

        // The floor is evaluated per request; nothing about the org itself changed.
        let stored = repo::find_org(&pool, fixture.org_id)
            .await
            .expect("query")
            .expect("org exists");
        assert_eq!(stored.plan, "free");
        assert_eq!(stored.savings_share_bp, 0);

        cleanup(&pool, &fixture).await;
    }
}

/// A-004: the semantic cache's embedder spends only credentials the requesting
/// organisation is entitled to — the deployment's own pooled key, or the organisation's
/// own org-level BYOK key. Its own module so its helpers and imports stay out of the way
/// of the other findings' tests in this file.
mod a004 {
    use super::*;
    use aegis_gateway::cache::embed::{Embedder, ProviderEmbedder};
    use aegis_gateway::config::Config;
    use aegis_gateway::providers::pool::SharedKeyPool;
    use aegis_gateway::providers::ProviderRegistry;
    use sqlx::PgPool;
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    /// One request the mock embeddings endpoint received.
    #[derive(Debug, Clone)]
    struct EmbeddingCall {
        authorization: String,
        model: String,
        input: String,
    }

    /// An OpenAI-shaped `/embeddings` endpoint on a loopback port that records every
    /// call. The credentials below point their `base_url` here, so no prompt and no key
    /// ever leaves the machine.
    async fn mock_embeddings_endpoint() -> (String, Arc<Mutex<Vec<EmbeddingCall>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&calls);
        let app = axum::Router::new().route(
            "/embeddings",
            axum::routing::post(
                move |headers: axum::http::HeaderMap, Json(body): Json<serde_json::Value>| {
                    let recorded = Arc::clone(&recorded);
                    async move {
                        recorded.lock().unwrap().push(EmbeddingCall {
                            authorization: headers
                                .get("authorization")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or_default()
                                .to_string(),
                            model: body["model"].as_str().unwrap_or_default().to_string(),
                            input: body["input"].as_str().unwrap_or_default().to_string(),
                        });
                        Json(serde_json::json!({"data": [{"embedding": [0.25, 0.5, 0.75]}]}))
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback port");
        let address = listener.local_addr().expect("bound address");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), calls)
    }

    /// Store an org-level BYOK OpenAI credential, as the dashboard would, pointed at the
    /// mock endpoint. Marked default, like a first key added on the providers page.
    async fn store_openai_credential(pool: &PgPool, org_id: Uuid, key: &str, base_url: &str) {
        let master_key = Config::for_tests().master_key;
        let encrypted =
            aegis_gateway::crypto::encrypt(&master_key, key.as_bytes()).expect("encrypt");
        repo::create_credential(
            pool,
            org_id,
            "openai",
            &encrypted,
            Some(&key[key.len() - 4..]),
            Some(base_url),
            Some("a004 test key"),
            true,
        )
        .await
        .expect("credential");
    }

    /// The production embedder against the real database, with no pooled keys: the
    /// deployment has no credential of its own, so the only key an organisation could
    /// ever embed with is its own.
    fn embedder_without_a_pool(pool: PgPool) -> ProviderEmbedder {
        ProviderEmbedder::new(
            Arc::new(ProviderRegistry::with_builtins()),
            Arc::new(SharedKeyPool::new()),
            Arc::new(Config::for_tests()),
            reqwest::Client::builder()
                .no_proxy()
                .build()
                .expect("http client"),
            Some(pool),
        )
    }

    #[tokio::test]
    async fn a004_an_org_without_a_key_never_embeds_on_another_orgs_key() {
        let Some((_state, pool)) = setup().await else {
            return skip("a004_an_org_without_a_key_never_embeds_on_another_orgs_key");
        };
        let (base_url, calls) = mock_embeddings_endpoint().await;

        // Org A has its own org-level OpenAI key; org B has no credential at all.
        let org_a = common::create_org(&pool, "a004-has-key").await;
        let org_b = common::create_org(&pool, "a004-no-key").await;
        store_openai_credential(&pool, org_a.org_id, "sk-a004-org-a-own-key", &base_url).await;

        let embedder = embedder_without_a_pool(pool.clone());

        // Before the fix the fallback was `WHERE provider = 'openai'` across every
        // tenant, which handed B's prompt to the provider on A's key: A billed, B's
        // content in A's provider logs.
        assert_eq!(
            embedder
                .embed(org_b.org_id, "org B's confidential question")
                .await,
            None,
            "an organisation with no key of its own gets no remote embedding"
        );
        assert!(
            calls.lock().unwrap().is_empty(),
            "org B's prompt must never be sent on another organisation's key"
        );

        // A embeds on its own key, with the configured model.
        assert_eq!(
            embedder.embed(org_a.org_id, "org A's question").await,
            Some(vec![0.25, 0.5, 0.75])
        );
        {
            let calls = calls.lock().unwrap();
            assert_eq!(calls.len(), 1);
            assert_eq!(calls[0].authorization, "Bearer sk-a004-org-a-own-key");
            assert_eq!(calls[0].input, "org A's question");
            assert_eq!(calls[0].model, "text-embedding-3-small");
        }

        // And B still gets nothing once A's key has been used.
        assert_eq!(
            embedder.embed(org_b.org_id, "org B, asking again").await,
            None
        );
        assert_eq!(calls.lock().unwrap().len(), 1);

        common::cleanup(&pool, &org_a).await;
        common::cleanup(&pool, &org_b).await;
    }

    #[tokio::test]
    async fn a004_each_org_embeds_on_its_own_key_when_several_orgs_have_one() {
        let Some((_state, pool)) = setup().await else {
            return skip("a004_each_org_embeds_on_its_own_key_when_several_orgs_have_one");
        };
        let (base_url, calls) = mock_embeddings_endpoint().await;

        // The first organisation's key is the older default — exactly the row the old
        // unscoped `ORDER BY is_default DESC, created_at LIMIT 1` chose for everyone.
        let first = common::create_org(&pool, "a004-first").await;
        let second = common::create_org(&pool, "a004-second").await;
        store_openai_credential(&pool, first.org_id, "sk-a004-first-org-key", &base_url).await;
        store_openai_credential(&pool, second.org_id, "sk-a004-second-org-key", &base_url).await;

        let embedder = embedder_without_a_pool(pool.clone());
        assert!(embedder
            .embed(second.org_id, "the second org's question")
            .await
            .is_some());
        assert!(embedder
            .embed(first.org_id, "the first org's question")
            .await
            .is_some());

        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].input, "the second org's question");
        assert_eq!(calls[0].authorization, "Bearer sk-a004-second-org-key");
        assert_eq!(calls[1].input, "the first org's question");
        assert_eq!(calls[1].authorization, "Bearer sk-a004-first-org-key");

        common::cleanup(&pool, &first).await;
        common::cleanup(&pool, &second).await;
    }
}
