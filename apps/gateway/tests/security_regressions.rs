//! Regression tests for the Critical and High findings in `docs/audit.md`, against a real
//! database. Each test names the finding it pins down.
//!
//! Skipped without `AEGIS_TEST_DATABASE_URL` — run `scripts/test-integration.sh`.

mod common;

use aegis_gateway::routes::management;
use axum::extract::{Json, State};
use axum::http::StatusCode;
use common::{repo, setup, skip};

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
