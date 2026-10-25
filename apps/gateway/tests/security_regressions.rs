//! Regression tests for the Critical and High findings in `docs/audit.md`, against a real
//! database. Each test names the finding it pins down.
//!
//! Skipped without `AEGIS_TEST_DATABASE_URL` — run `scripts/test-integration.sh`.

mod common;

use aegis_gateway::billing::features::PlanTier;
use aegis_gateway::config::{Config, Environment};
use aegis_gateway::routes::management;
use aegis_gateway::{build_router, AppState};
use axum::extract::{Json, Query, State};
use axum::http::{HeaderMap, StatusCode};
use common::{cleanup, create_key, create_org, repo, setup, skip, Fixture};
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

        // The model ceiling, checked while the org holds no provider key of its own: with
        // one, dispatch lifts the Free ceiling and the catalogue mirrors it (see
        // auth_and_billing's `..._lifts_the_free_ceiling_once_the_org_has_its_own_provider_key`).
        let models =
            body_json(management::model_catalogue(State(state.clone()), headers.clone()).await)
                .await;
        assert_eq!(models["plan"], "free", "{environment:?}");
        assert_eq!(models["plan_tier_ceiling"], "cheap", "{environment:?}");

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

        // What the dashboard is told: free, gated, on the Free plan's limits.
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
        // Before the org holds any provider key, so it is the floor — not the BYOK lift
        // dispatch and the catalogue also apply — that removes the ceiling here.
        let models =
            body_json(management::model_catalogue(State(state.clone()), headers.clone()).await)
                .await;
        assert_eq!(models["plan"], "free", "{environment:?}");
        assert!(
            models["plan_tier_ceiling"].is_null(),
            "{environment:?}: an Enterprise floor has no model ceiling"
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

/// ST5 review of A-006: a floor raises an organisation's limits; it never lowers them.
/// `api` ranks as `free` on the plan ladder, so a Pro or Team floor made an api org's
/// effective plan `pro`/`team` — and its organisation window 600 or 3,000 requests a
/// minute instead of the 10,000 the api plan is sold at. Pins both what the dashboard is
/// told and what the limiter enforces.
#[tokio::test]
async fn a006_a_plan_floor_never_lowers_an_api_orgs_request_limit() {
    let Some((_, pool)) = setup().await else {
        return skip("a006_a_plan_floor_never_lowers_an_api_orgs_request_limit");
    };

    for floor in [PlanTier::Pro, PlanTier::Team] {
        let state = deployment(&pool, Environment::SelfHosted, Some(floor));
        let fixture = common::create_org_on_plan(&pool, "a006-api-floor", "api").await;
        let headers = owner_session(&pool, &fixture).await;

        let plan =
            body_json(management::billing_plan(State(state.clone()), headers.clone()).await).await;
        assert_eq!(plan["plan"], "api");
        // Features follow the floor — raising them is what a floor is for...
        assert_eq!(plan["effective_plan"], floor.as_str(), "{floor:?}");
        // ...but the request limit stays the api plan's own.
        assert_eq!(
            plan["limits"]["requests_per_minute"], 10_000,
            "a {floor:?} floor must not lower an api org's window"
        );

        // And the limiter enforces the number the dashboard shows.
        let (key, _) = create_key(&pool, &fixture, "a006-api-floor").await;
        let auth = aegis_gateway::middleware::auth::authenticate_api_key(&state, &key)
            .await
            .expect("a fresh key authenticates");
        let decision = aegis_gateway::middleware::rate_limit::check(
            state.store.as_ref(),
            &auth,
            &state.config,
        )
        .await
        .expect("rate limit check");
        assert!(decision.allowed);
        assert_eq!(decision.scope, "organization");
        assert_eq!(decision.limit, 10_000, "{floor:?}");

        cleanup(&pool, &fixture).await;
    }
}

/// A-050: SCIM is an Enterprise feature (`billing::features`). The token endpoints checked
/// role and never plan, so a Free org's owner could mint a token with one API call and
/// provision users through `/scim/v2` — which never looked at the plan either. Its own
/// module so its helpers stay out of the way of the other findings' tests.
mod a050 {
    use super::*;
    use aegis_gateway::enterprise::scim::ScimUser;
    use aegis_gateway::routes::enterprise;
    use axum::extract::Path;
    use uuid::Uuid;

    /// The bearer header an identity provider's SCIM connector sends.
    fn bearer(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        headers
    }

    /// `GET /scim/v2/Users` — the first call an identity provider makes.
    async fn scim_list_users(state: &AppState, token: &str) -> StatusCode {
        enterprise::scim_list_users(
            State(state.clone()),
            bearer(token),
            Query(enterprise::ScimQuery {
                filter: None,
                start_index: None,
                count: None,
            }),
        )
        .await
        .status()
    }

    /// `POST /scim/v2/Users` — provisioning a new hire.
    async fn scim_provision(state: &AppState, token: &str, email: &str) -> StatusCode {
        let user: ScimUser = serde_json::from_value(serde_json::json!({
            "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
            "userName": email,
        }))
        .expect("a minimal SCIM user");
        enterprise::scim_create_user(State(state.clone()), bearer(token), Json(user))
            .await
            .status()
    }

    /// A token already in the database: what an org holds if it minted one while these
    /// endpoints were ungated, or was on Enterprise and has since moved down a plan.
    async fn token_already_held(pool: &PgPool, org_id: Uuid) -> (String, Uuid) {
        let generated = aegis_gateway::crypto::generate_scim_token();
        let id = repo::create_scim_token(pool, org_id, &generated.hash)
            .await
            .expect("token");
        (generated.plaintext, id)
    }

    async fn issue(state: &AppState, headers: &HeaderMap) -> axum::response::Response {
        management::create_scim_token(State(state.clone()), headers.clone()).await
    }

    async fn list(state: &AppState, headers: &HeaderMap) -> axum::response::Response {
        management::list_scim_tokens(State(state.clone()), headers.clone()).await
    }

    async fn revoke(state: &AppState, headers: &HeaderMap, id: Uuid) -> axum::response::Response {
        management::revoke_scim_token(State(state.clone()), headers.clone(), Path(id)).await
    }

    #[tokio::test]
    async fn a050_scim_endpoints_answer_403_to_every_plan_below_enterprise() {
        let Some((_, pool)) = setup().await else {
            return skip("a050_scim_endpoints_answer_403_to_every_plan_below_enterprise");
        };
        // Dev without a floor: the environment that used to open every gate (A-006).
        let state = deployment(&pool, Environment::Dev, None);

        for plan in ["free", "pro", "team"] {
            let fixture = common::create_org_on_plan(&pool, &format!("a050-{plan}"), plan).await;
            let headers = owner_session(&pool, &fixture).await;

            let response = issue(&state, &headers).await;
            assert_eq!(
                response.status(),
                StatusCode::FORBIDDEN,
                "{plan}: issuing a SCIM token"
            );
            assert_eq!(
                body_json(response).await["error"]["type"],
                "plan_restricted"
            );
            assert!(
                repo::list_scim_tokens(&pool, fixture.org_id)
                    .await
                    .expect("query")
                    .is_empty(),
                "{plan}: a refused request must not have issued a token"
            );

            let response = list(&state, &headers).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{plan}: listing");
            assert_eq!(
                body_json(response).await["error"]["type"],
                "plan_restricted"
            );

            // A token the org already holds can be neither managed nor used.
            let (token, token_id) = token_already_held(&pool, fixture.org_id).await;
            let response = revoke(&state, &headers, token_id).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "{plan}: revoking");
            assert_eq!(
                body_json(response).await["error"]["type"],
                "plan_restricted"
            );
            assert_eq!(
                scim_list_users(&state, &token).await,
                StatusCode::FORBIDDEN,
                "{plan}: a SCIM read below Enterprise"
            );
            let new_hire = format!("a050-{plan}-{}@test.invalid", Uuid::new_v4().simple());
            assert_eq!(
                scim_provision(&state, &token, &new_hire).await,
                StatusCode::FORBIDDEN,
                "{plan}: SCIM provisioning below Enterprise"
            );
            assert!(
                repo::find_user_by_email(&pool, &new_hire)
                    .await
                    .expect("query")
                    .is_none(),
                "{plan}: a refused provisioning call must not create the user"
            );

            cleanup(&pool, &fixture).await;
        }
    }

    #[tokio::test]
    async fn a050_an_enterprise_orgs_scim_token_works_only_while_it_stays_on_enterprise() {
        let Some((_, pool)) = setup().await else {
            return skip(
                "a050_an_enterprise_orgs_scim_token_works_only_while_it_stays_on_enterprise",
            );
        };
        let state = deployment(&pool, Environment::Dev, None);
        let fixture = common::create_org_on_plan(&pool, "a050-enterprise", "enterprise").await;
        let headers = owner_session(&pool, &fixture).await;

        let response = issue(&state, &headers).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = body_json(response).await;
        let token = body["token"].as_str().expect("plaintext token").to_string();
        let token_id: Uuid = body["id"].as_str().expect("id").parse().expect("uuid");

        let response = list(&state, &headers).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            body_json(response).await.as_array().expect("array").len(),
            1
        );
        assert_eq!(scim_list_users(&state, &token).await, StatusCode::OK);

        // Moved down to Team: the token is kept but inert. It cannot provision, and below
        // Enterprise the org cannot list or revoke it either.
        repo::update_org_plan(
            &pool,
            fixture.org_id,
            "team",
            common::savings_share_bp("team"),
        )
        .await
        .expect("downgrade");
        assert_eq!(scim_list_users(&state, &token).await, StatusCode::FORBIDDEN);
        assert_eq!(
            revoke(&state, &headers, token_id).await.status(),
            StatusCode::FORBIDDEN
        );

        // Back on Enterprise the same token is honoured again, and revoking it ends it.
        repo::update_org_plan(
            &pool,
            fixture.org_id,
            "enterprise",
            common::savings_share_bp("enterprise"),
        )
        .await
        .expect("upgrade");
        assert_eq!(scim_list_users(&state, &token).await, StatusCode::OK);
        assert_eq!(
            revoke(&state, &headers, token_id).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            scim_list_users(&state, &token).await,
            StatusCode::UNAUTHORIZED,
            "a revoked token stops authenticating at all"
        );

        cleanup(&pool, &fixture).await;
    }

    #[tokio::test]
    async fn a050_a_plan_floor_unlocks_scim_like_every_other_enterprise_feature() {
        let Some((_, pool)) = setup().await else {
            return skip("a050_a_plan_floor_unlocks_scim_like_every_other_enterprise_feature");
        };
        // The gate is the effective plan: a self-hosted install's Enterprise floor gives a
        // free org SCIM, exactly as it gives it SSO and the audit log.
        let floored = deployment(&pool, Environment::SelfHosted, Some(PlanTier::Enterprise));
        let fixture = create_org(&pool, "a050-floor").await;
        let headers = owner_session(&pool, &fixture).await;

        let response = issue(&floored, &headers).await;
        assert_eq!(response.status(), StatusCode::CREATED);
        let token = body_json(response).await["token"]
            .as_str()
            .expect("plaintext token")
            .to_string();
        assert_eq!(list(&floored, &headers).await.status(), StatusCode::OK);
        assert_eq!(scim_list_users(&floored, &token).await, StatusCode::OK);

        // The same org and token on a deployment without the floor: its own plan, Free.
        let unfloored = deployment(&pool, Environment::SelfHosted, None);
        assert_eq!(
            scim_list_users(&unfloored, &token).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            list(&unfloored, &headers).await.status(),
            StatusCode::FORBIDDEN
        );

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

// ---------------------------------------------------------------------------
// A-008: revealing an API key is opt-in per organisation, uses the tenant key, belongs to
// the key's assignee alone, and is always audited.
// ---------------------------------------------------------------------------

mod a008_key_reveal {
    use super::*;
    use crate::common::{cleanup, create_org, Fixture};
    use aegis_gateway::crypto;
    use axum::extract::Path;
    use axum::http::HeaderMap;
    use serde_json::json;
    use uuid::Uuid;

    /// A dashboard session for `user_id`, created directly in the database (the login
    /// endpoint is beside the point here).
    async fn session(pool: &sqlx::PgPool, user_id: Uuid) -> HeaderMap {
        let generated = crypto::generate_session_token();
        repo::create_session(
            pool,
            user_id,
            &generated.hash,
            chrono::Utc::now() + chrono::Duration::days(1),
        )
        .await
        .expect("session");
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            axum::http::HeaderValue::from_str(&format!("aegis_session={}", generated.plaintext))
                .unwrap(),
        );
        headers
    }

    /// Add someone to the fixture's organisation with `role`.
    async fn person(pool: &sqlx::PgPool, org: &Fixture, role: &str) -> Uuid {
        let user = repo::create_user(
            pool,
            &format!("a008-{role}-{}@aegis-test.local", Uuid::new_v4().simple()),
            Some("$argon2id$fake"),
            None,
        )
        .await
        .expect("user");
        repo::add_member(pool, org.org_id, user.id, role, None)
            .await
            .expect("membership");
        user.id
    }

    async fn delete_users(pool: &sqlx::PgPool, ids: &[Uuid]) {
        for id in ids {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(id)
                .execute(pool)
                .await;
        }
    }

    async fn create_key(
        state: &aegis_gateway::AppState,
        headers: &HeaderMap,
        body: serde_json::Value,
    ) -> serde_json::Value {
        let response = management::create_key(
            State(state.clone()),
            headers.clone(),
            Json(serde_json::from_value(body).unwrap()),
        )
        .await;
        assert_eq!(response.status(), StatusCode::CREATED);
        body_json(response).await
    }

    async fn reveal(
        state: &aegis_gateway::AppState,
        headers: &HeaderMap,
        key_id: Uuid,
    ) -> (StatusCode, serde_json::Value) {
        let response =
            management::reveal_key(State(state.clone()), headers.clone(), Path(key_id)).await;
        let status = response.status();
        (status, body_json(response).await)
    }

    async fn set_reveal(
        state: &aegis_gateway::AppState,
        headers: &HeaderMap,
        allow: bool,
    ) -> axum::response::Response {
        management::update_org(
            State(state.clone()),
            headers.clone(),
            Json(serde_json::from_value(json!({ "allow_key_reveal": allow })).unwrap()),
        )
        .await
    }

    async fn list_keys(state: &aegis_gateway::AppState, headers: &HeaderMap) -> serde_json::Value {
        let response = management::list_keys(State(state.clone()), headers.clone()).await;
        assert_eq!(response.status(), StatusCode::OK);
        body_json(response).await
    }

    async fn approve(
        state: &aegis_gateway::AppState,
        headers: &HeaderMap,
        request_id: Uuid,
    ) -> serde_json::Value {
        let response = management::approve_key_request(
            State(state.clone()),
            headers.clone(),
            Path(request_id),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        body_json(response).await
    }

    fn key_id(key: &serde_json::Value) -> Uuid {
        key["id"].as_str().expect("key id").parse().unwrap()
    }

    fn can_reveal(list: &serde_json::Value, id: Uuid) -> bool {
        list["keys"]
            .as_array()
            .unwrap()
            .iter()
            .find(|k| k["id"] == id.to_string())
            .unwrap_or_else(|| panic!("key {id} not listed"))["can_reveal"]
            == true
    }

    /// `(encrypted_key, encrypted_key_version)` exactly as stored.
    async fn stored_copy(pool: &sqlx::PgPool, key_id: Uuid) -> (Option<Vec<u8>>, Option<i16>) {
        sqlx::query_as("SELECT encrypted_key, encrypted_key_version FROM api_keys WHERE id = $1")
            .bind(key_id)
            .fetch_one(pool)
            .await
            .expect("key row")
    }

    /// A shared key carrying a copy the way migration 0018's code wrote one — under the
    /// global master key — inserted without naming `encrypted_key_version`, exactly like a
    /// gateway still running pre-0025 code during a rolling deploy.
    async fn legacy_key(
        pool: &sqlx::PgPool,
        org: &Fixture,
        master_key: &[u8; 32],
    ) -> (String, Uuid) {
        let generated = crypto::generate_api_key();
        let ciphertext = crypto::encrypt(master_key, generated.plaintext.as_bytes()).unwrap();
        let (id,): (Uuid,) = sqlx::query_as(
            "INSERT INTO api_keys (org_id, created_by, name, key_prefix, key_hash, encrypted_key)
             VALUES ($1, $2, 'legacy copy', $3, $4, $5) RETURNING id",
        )
        .bind(org.org_id)
        .bind(org.user_id)
        .bind(&generated.prefix)
        .bind(&generated.hash)
        .bind(&ciphertext)
        .fetch_one(pool)
        .await
        .expect("legacy key");
        (generated.plaintext, id)
    }

    #[tokio::test]
    async fn a008_reveal_is_off_by_default_and_new_keys_keep_no_copy() {
        let Some((state, pool)) = setup().await else {
            return skip("a008_reveal_is_off_by_default_and_new_keys_keep_no_copy");
        };
        let org = create_org(&pool, "a008-off").await;
        let owner = session(&pool, org.user_id).await;
        assert!(
            !repo::key_reveal_allowed(&pool, org.org_id).await.unwrap(),
            "organisations start with key reveal off"
        );

        let created = create_key(&state, &owner, json!({ "name": "no copy" })).await;
        assert!(created["key"].as_str().unwrap().starts_with("aegis_sk_"));
        assert_eq!(created["metadata"]["can_reveal"], false);
        assert!(created["warning"]
            .as_str()
            .unwrap()
            .contains("cannot be retrieved"));
        let id = key_id(&created["metadata"]);
        assert_eq!(
            stored_copy(&pool, id).await,
            (None, None),
            "with reveal off nothing reversible is stored"
        );

        // A legacy copy from before the setting existed is just as unrevealable: the
        // setting is checked before anything is decrypted.
        let (_, legacy_id) = legacy_key(&pool, &org, &state.config.master_key).await;
        for id in [id, legacy_id] {
            let (status, body) = reveal(&state, &owner, id).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_eq!(body["error"]["type"], "key_reveal_disabled");
            assert!(body.get("api_key").is_none(), "{body}");
        }

        let list = list_keys(&state, &owner).await;
        assert_eq!(list["reveal_enabled"], false);
        assert!(!can_reveal(&list, id));
        assert!(!can_reveal(&list, legacy_id));

        cleanup(&pool, &org).await;
    }

    #[tokio::test]
    async fn a008_enabled_reveal_uses_the_tenant_key_and_every_reveal_is_audited() {
        let Some((state, pool)) = setup().await else {
            return skip("a008_enabled_reveal_uses_the_tenant_key_and_every_reveal_is_audited");
        };
        let org = create_org(&pool, "a008-on").await;
        let owner = session(&pool, org.user_id).await;

        let response = set_reveal(&state, &owner, true).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_json(response).await["allow_key_reveal"], true);

        let created = create_key(&state, &owner, json!({ "name": "shared, recoverable" })).await;
        let plaintext = created["key"].as_str().unwrap().to_string();
        let id = key_id(&created["metadata"]);
        assert_eq!(created["metadata"]["can_reveal"], true);

        let (copy, version) = stored_copy(&pool, id).await;
        let copy = copy.expect("a copy is kept while reveal is on");
        assert_eq!(version, Some(2), "recorded as the per-tenant scheme");
        let tenant_key =
            crypto::derive_tenant_key(&state.config.master_key, &org.org_id.to_string());
        assert_eq!(
            crypto::decrypt(&tenant_key, &copy).unwrap(),
            plaintext.as_bytes()
        );
        assert!(
            crypto::decrypt(&state.config.master_key, &copy).is_err(),
            "never encrypted under the global master key"
        );

        let (status, body) = reveal(&state, &owner, id).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["api_key"], plaintext.as_str());
        let response = management::reveal_key(State(state.clone()), owner.clone(), Path(id)).await;
        assert_eq!(
            response
                .headers()
                .get(axum::http::header::CACHE_CONTROL)
                .expect("cache-control"),
            "no-store",
            "a revealed key must never be cached"
        );

        let audit = repo::list_audit_logs(&pool, org.org_id, 100, 0)
            .await
            .unwrap();
        let reveals = audit
            .iter()
            .filter(|e| e.action == "key.revealed" && e.resource_id == Some(id))
            .count();
        assert_eq!(reveals, 2, "every reveal is audited, not just the first");
        let entry = audit
            .iter()
            .find(|e| e.action == "key.revealed" && e.resource_id == Some(id))
            .expect("every reveal is audited");
        assert_eq!(entry.user_id, Some(org.user_id), "the actor is recorded");
        let metadata = entry.metadata.clone().unwrap_or_default();
        assert_eq!(metadata["prefix"], created["metadata"]["key_prefix"]);
        assert!(
            !metadata.to_string().contains(&plaintext),
            "the audit log never holds the key"
        );
        assert!(audit.iter().any(|e| e.action == "org.key_reveal_enabled"));

        cleanup(&pool, &org).await;
    }

    #[tokio::test]
    async fn a008_only_the_assignee_may_reveal_an_assigned_key() {
        let Some((state, pool)) = setup().await else {
            return skip("a008_only_the_assignee_may_reveal_an_assigned_key");
        };
        let org = create_org(&pool, "a008-assignee").await;
        let admin_id = person(&pool, &org, "admin").await;
        let member_id = person(&pool, &org, "member").await;
        let colleague_id = person(&pool, &org, "member").await;
        let owner = session(&pool, org.user_id).await;
        let admin = session(&pool, admin_id).await;
        let member = session(&pool, member_id).await;
        let colleague = session(&pool, colleague_id).await;
        assert_eq!(
            set_reveal(&state, &owner, true).await.status(),
            StatusCode::OK
        );

        let assigned = create_key(
            &state,
            &owner,
            json!({ "name": "member's key", "assigned_to_user_id": member_id }),
        )
        .await;
        let assigned_id = key_id(&assigned["metadata"]);
        let shared_id =
            key_id(&create_key(&state, &owner, json!({ "name": "shared" })).await["metadata"]);

        let (status, body) = reveal(&state, &member, assigned_id).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["api_key"], assigned["key"]);
        // An owner or admin taking a member's key was the A-008 flaw.
        for (who, headers) in [
            ("owner", &owner),
            ("admin", &admin),
            ("colleague", &colleague),
        ] {
            let (status, body) = reveal(&state, headers, assigned_id).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{who}: {body}");
            assert!(body.get("api_key").is_none());
        }

        // A shared key belongs to the organisation: its owners and admins only.
        for headers in [&owner, &admin] {
            assert_eq!(reveal(&state, headers, shared_id).await.0, StatusCode::OK);
        }
        assert_eq!(
            reveal(&state, &member, shared_id).await.0,
            StatusCode::FORBIDDEN
        );

        // An API key issued to the member resolves to them for attribution, but it is a
        // credential, not the person: it cannot read out the member's other keys.
        let (member_api_key, _) = crate::common::create_key_assigned(
            &pool,
            &org,
            "member's service key",
            Some(member_id),
        )
        .await;
        let mut bearer = HeaderMap::new();
        bearer.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_str(&format!("Bearer {member_api_key}")).unwrap(),
        );
        let (status, body) = reveal(&state, &bearer, assigned_id).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

        // The listing offers Reveal exactly where it would succeed.
        let owner_view = list_keys(&state, &owner).await;
        assert!(!can_reveal(&owner_view, assigned_id));
        assert!(can_reveal(&owner_view, shared_id));
        assert!(can_reveal(&list_keys(&state, &member).await, assigned_id));

        delete_users(&pool, &[admin_id, member_id, colleague_id]).await;
        cleanup(&pool, &org).await;
    }

    #[tokio::test]
    async fn a008_turning_reveal_off_purges_every_stored_copy_irreversibly() {
        let Some((state, pool)) = setup().await else {
            return skip("a008_turning_reveal_off_purges_every_stored_copy_irreversibly");
        };
        let org = create_org(&pool, "a008-purge").await;
        let other = create_org(&pool, "a008-purge-other").await;
        let owner = session(&pool, org.user_id).await;
        let other_owner = session(&pool, other.user_id).await;
        assert_eq!(
            set_reveal(&state, &owner, true).await.status(),
            StatusCode::OK
        );
        assert_eq!(
            set_reveal(&state, &other_owner, true).await.status(),
            StatusCode::OK
        );

        let first = create_key(&state, &owner, json!({ "name": "one" })).await;
        let second = create_key(&state, &owner, json!({ "name": "two" })).await;
        let (_, legacy_id) = legacy_key(&pool, &org, &state.config.master_key).await;
        let elsewhere = key_id(
            &create_key(&state, &other_owner, json!({ "name": "theirs" })).await["metadata"],
        );

        let org_view =
            body_json(management::get_org(State(state.clone()), owner.clone()).await).await;
        assert_eq!(org_view["stored_key_copies"], 3, "{org_view}");

        let response = set_reveal(&state, &owner, false).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(body_json(response).await["allow_key_reveal"], false);
        for id in [
            key_id(&first["metadata"]),
            key_id(&second["metadata"]),
            legacy_id,
        ] {
            assert_eq!(
                stored_copy(&pool, id).await,
                (None, None),
                "copy of {id} kept"
            );
        }
        let audit = repo::list_audit_logs(&pool, org.org_id, 100, 0)
            .await
            .unwrap();
        let entry = audit
            .iter()
            .find(|e| e.action == "org.key_reveal_disabled")
            .expect("turning reveal off is audited");
        assert_eq!(
            entry.metadata.clone().unwrap_or_default()["purged_key_copies"],
            3
        );

        // Another organisation's copies are its own business.
        assert!(stored_copy(&pool, elsewhere).await.0.is_some());

        // Irreversible: turning reveal back on brings nothing back...
        assert_eq!(
            set_reveal(&state, &owner, true).await.status(),
            StatusCode::OK
        );
        let (status, body) = reveal(&state, &owner, key_id(&first["metadata"])).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // ...while the keys themselves keep authenticating: only the copy went.
        let plaintext = first["key"].as_str().unwrap();
        assert!(repo::resolve_key(&pool, &crypto::hash_token(plaintext))
            .await
            .unwrap()
            .is_some());

        cleanup(&pool, &org).await;
        cleanup(&pool, &other).await;
    }

    #[tokio::test]
    async fn a008_legacy_copies_still_reveal_once_enabled_even_mid_key_rotation() {
        let Some((state, pool)) = setup().await else {
            return skip("a008_legacy_copies_still_reveal_once_enabled_even_mid_key_rotation");
        };
        // The deployment rotated its master key (A-039) and has not re-encrypted yet: the
        // legacy copy is sealed under what is now the previous key.
        let old: [u8; 32] = rand::random();
        let mut config = (*state.config).clone();
        config.master_key = rand::random();
        config.previous_master_keys = vec![old];
        let state = aegis_gateway::AppState {
            config: std::sync::Arc::new(config),
            ..state
        };

        let org = create_org(&pool, "a008-legacy").await;
        let owner = session(&pool, org.user_id).await;
        let (plaintext, legacy_id) = legacy_key(&pool, &org, &old).await;
        assert_eq!(
            stored_copy(&pool, legacy_id).await.1,
            Some(1),
            "a pre-0025 writer's copy is labelled legacy by the column default"
        );

        assert_eq!(
            reveal(&state, &owner, legacy_id).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            set_reveal(&state, &owner, true).await.status(),
            StatusCode::OK
        );
        let (status, body) = reveal(&state, &owner, legacy_id).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["api_key"], plaintext.as_str());

        cleanup(&pool, &org).await;
    }

    #[tokio::test]
    async fn a008_members_cannot_change_the_reveal_setting() {
        let Some((state, pool)) = setup().await else {
            return skip("a008_members_cannot_change_the_reveal_setting");
        };
        let org = create_org(&pool, "a008-member-toggle").await;
        let member_id = person(&pool, &org, "member").await;
        let member = session(&pool, member_id).await;

        assert_eq!(
            set_reveal(&state, &member, true).await.status(),
            StatusCode::FORBIDDEN
        );
        assert!(!repo::key_reveal_allowed(&pool, org.org_id).await.unwrap());

        delete_users(&pool, &[member_id]).await;
        cleanup(&pool, &org).await;
    }

    #[tokio::test]
    async fn a008_approved_key_requests_follow_the_reveal_setting() {
        let Some((state, pool)) = setup().await else {
            return skip("a008_approved_key_requests_follow_the_reveal_setting");
        };
        let org = create_org(&pool, "a008-approve").await;
        let member_id = person(&pool, &org, "member").await;
        let owner = session(&pool, org.user_id).await;
        let member = session(&pool, member_id).await;

        // Off: the approving admin is handed the key once, and nothing is stored.
        let request =
            repo::create_key_request(&pool, org.org_id, member_id, None, "off", None, None, None)
                .await
                .unwrap();
        let approved = approve(&state, &owner, request.id).await;
        assert!(approved["api_key"]
            .as_str()
            .unwrap()
            .starts_with("aegis_sk_"));
        assert!(approved["warning"].as_str().unwrap().contains("shown once"));
        assert_eq!(
            stored_copy(&pool, key_id(&approved["key"])).await,
            (None, None)
        );

        // On: a tenant-key copy the member — and only the member — can reveal. The approver
        // is not handed the key as well: that would let an owner or admin act as the
        // member, the harm A-008 closed (ST7 review).
        assert_eq!(
            set_reveal(&state, &owner, true).await.status(),
            StatusCode::OK
        );
        let request =
            repo::create_key_request(&pool, org.org_id, member_id, None, "on", None, None, None)
                .await
                .unwrap();
        let approved = approve(&state, &owner, request.id).await;
        let on_id = key_id(&approved["key"]);
        assert!(
            approved["api_key"].is_null(),
            "the approver received a key its requester can reveal: {approved}"
        );
        assert!(
            approved["warning"].as_str().unwrap().contains("Keys page"),
            "{approved}"
        );
        assert_eq!(
            approved["key"]["can_reveal"], false,
            "not for the approving owner"
        );
        assert_eq!(stored_copy(&pool, on_id).await.1, Some(2));
        let (status, body) = reveal(&state, &member, on_id).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        // What the member reveals is the key that was minted for them.
        let revealed = body["api_key"].as_str().expect("revealed key");
        let resolved = repo::resolve_key(&pool, &crypto::hash_token(revealed))
            .await
            .unwrap()
            .expect("the revealed key authenticates");
        assert_eq!(resolved.api_key_id, on_id);
        let audit = repo::list_audit_logs(&pool, org.org_id, 100, 0)
            .await
            .unwrap();
        let approval = audit
            .iter()
            .find(|e| e.action == "key_request.approved" && e.resource_id == Some(request.id))
            .expect("the approval is audited");
        assert_eq!(
            approval.metadata.clone().unwrap_or_default()["recoverable_copy"],
            true
        );

        delete_users(&pool, &[member_id]).await;
        cleanup(&pool, &org).await;
    }

    #[tokio::test]
    async fn a008_a_key_minted_while_reveal_is_being_turned_off_keeps_no_copy() {
        let Some((state, pool)) = setup().await else {
            return skip("a008_a_key_minted_while_reveal_is_being_turned_off_keeps_no_copy");
        };
        let org = create_org(&pool, "a008-race").await;
        let tenant_key =
            crypto::derive_tenant_key(&state.config.master_key, &org.org_id.to_string());
        let mint = |pool: sqlx::PgPool, org_id: Uuid| {
            let generated = crypto::generate_api_key();
            let copy = crypto::encrypt(&tenant_key, generated.plaintext.as_bytes()).unwrap();
            async move {
                repo::create_api_key(
                    &pool,
                    org_id,
                    None,
                    "minted mid-toggle",
                    &generated.prefix,
                    &generated.hash,
                    None,
                    60,
                    None,
                    None,
                    None,
                    None,
                    Some(&copy),
                )
                .await
            }
        };

        // The setting is checked when the row is written, whatever the caller read.
        let stale = mint(pool.clone(), org.org_id).await.expect("key");
        assert_eq!(stored_copy(&pool, stale.id).await, (None, None));
        assert!(!stale.can_reveal);

        // The race: `create_key` read "reveal on" and is about to insert its copy while an
        // owner's `set_allow_key_reveal(false)` has already purged but not yet committed.
        // Before the fix the insert went straight in after the purge, and the copy survived
        // with reveal off.
        repo::set_allow_key_reveal(&pool, org.org_id, true, Some(org.user_id))
            .await
            .unwrap();
        let mut turning_off = pool.begin().await.unwrap();
        sqlx::query("UPDATE organizations SET allow_key_reveal = false WHERE id = $1")
            .bind(org.org_id)
            .execute(&mut *turning_off)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE api_keys SET encrypted_key = NULL, encrypted_key_version = NULL
             WHERE org_id = $1 AND encrypted_key IS NOT NULL",
        )
        .bind(org.org_id)
        .execute(&mut *turning_off)
        .await
        .unwrap();

        let racing = tokio::spawn(mint(pool.clone(), org.org_id));
        // Let the insert reach the database and queue behind the toggle's row lock (or,
        // without the fix, simply finish) before the toggle commits.
        for _ in 0..300 {
            if racing.is_finished() {
                break;
            }
            let (queued,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'
                   AND query LIKE '%INSERT INTO api_keys%'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            if queued > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        turning_off.commit().await.unwrap();

        let key = racing.await.unwrap().expect("the insert still succeeds");
        assert_eq!(
            stored_copy(&pool, key.id).await,
            (None, None),
            "a copy written across the toggle survived with reveal off"
        );
        assert!(!key.can_reveal);
        assert_eq!(
            repo::count_api_key_copies(&pool, org.org_id).await.unwrap(),
            0
        );

        cleanup(&pool, &org).await;
    }

    /// Wait (up to ~5 s) until some backend is queued on a lock that backend `holder`
    /// holds: proof the concurrent statement under test reached the database and is
    /// waiting on exactly the transaction the test controls, not on another test's.
    async fn blocked_by(pool: &sqlx::PgPool, holder: i32) -> bool {
        for _ in 0..500 {
            let (waiting,): (i64,) = sqlx::query_as(
                "SELECT COUNT(*) FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))",
            )
            .bind(holder)
            .fetch_one(pool)
            .await
            .unwrap();
            if waiting > 0 {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        false
    }

    async fn backend_pid(conn: &mut sqlx::PgConnection) -> i32 {
        let (pid,): (i32,) = sqlx::query_as("SELECT pg_backend_pid()")
            .fetch_one(conn)
            .await
            .unwrap();
        pid
    }

    #[tokio::test]
    async fn a008_a_new_key_reports_the_copy_it_stored_not_the_one_it_offered() {
        let Some((state, pool)) = setup().await else {
            return skip("a008_a_new_key_reports_the_copy_it_stored_not_the_one_it_offered");
        };
        let org = create_org(&pool, "a008-offered").await;
        let owner = session(&pool, org.user_id).await;
        repo::set_allow_key_reveal(&pool, org.org_id, true, Some(org.user_id))
            .await
            .unwrap();

        // An owner is turning reveal off and holds the organisation row. The handler still
        // reads "on", so it encrypts a copy and offers it to `create_api_key`, which queues
        // behind the toggle, re-reads "off" and stores none. Before the ST7 fix the warning
        // and the audit line described the copy offered, not the row stored.
        let mut turning_off = pool.begin().await.unwrap();
        let toggle = backend_pid(&mut turning_off).await;
        sqlx::query("UPDATE organizations SET allow_key_reveal = false WHERE id = $1")
            .bind(org.org_id)
            .execute(&mut *turning_off)
            .await
            .unwrap();

        let creating = tokio::spawn({
            let (state, owner) = (state.clone(), owner.clone());
            async move {
                management::create_key(
                    State(state),
                    owner,
                    Json(serde_json::from_value(json!({ "name": "offered a copy" })).unwrap()),
                )
                .await
            }
        });
        let queued = blocked_by(&pool, toggle).await;
        turning_off.commit().await.unwrap();
        let response = creating.await.unwrap();
        assert!(
            queued,
            "the insert never queued behind the toggle, so this run proved nothing"
        );
        assert_eq!(response.status(), StatusCode::CREATED);
        let created = body_json(response).await;

        let id = key_id(&created["metadata"]);
        assert_eq!(stored_copy(&pool, id).await, (None, None));
        assert_eq!(created["metadata"]["can_reveal"], false);
        assert!(
            created["warning"]
                .as_str()
                .unwrap()
                .contains("cannot be retrieved"),
            "the warning promised a reveal that cannot happen: {created}"
        );
        let audit = repo::list_audit_logs(&pool, org.org_id, 100, 0)
            .await
            .unwrap();
        let entry = audit
            .iter()
            .find(|e| e.action == "key.created" && e.resource_id == Some(id))
            .expect("key creation is audited");
        assert_eq!(
            entry.metadata.clone().unwrap_or_default()["recoverable_copy"],
            false,
            "the audit line claimed a recoverable copy that was never stored"
        );

        cleanup(&pool, &org).await;
    }

    #[tokio::test]
    async fn a008_the_reveal_setting_never_changes_without_its_audit_line() {
        let Some((_state, pool)) = setup().await else {
            return skip("a008_the_reveal_setting_never_changes_without_its_audit_line");
        };
        let org = create_org(&pool, "a008-unaudited").await;

        // Fault injection: every audit write for this one organisation fails. A fixed
        // trigger name, dropped first, so a run that died half-way cannot leave a stale one.
        sqlx::raw_sql(
            "CREATE OR REPLACE FUNCTION a008_refuse_audit() RETURNS trigger LANGUAGE plpgsql
             AS $$ BEGIN RAISE EXCEPTION 'audit log unavailable (a008 fault injection)'; END $$;
             DROP TRIGGER IF EXISTS a008_refuse_audit ON audit_logs;",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(&format!(
            "CREATE TRIGGER a008_refuse_audit BEFORE INSERT ON audit_logs FOR EACH ROW
             WHEN (NEW.org_id = '{}') EXECUTE FUNCTION a008_refuse_audit()",
            org.org_id
        ))
        .execute(&pool)
        .await
        .unwrap();
        let refused = repo::set_allow_key_reveal(&pool, org.org_id, true, Some(org.user_id)).await;
        sqlx::raw_sql("DROP TRIGGER IF EXISTS a008_refuse_audit ON audit_logs")
            .execute(&pool)
            .await
            .unwrap();

        // Before the ST7 fix the change committed first and the audit line was best effort.
        assert!(refused.is_err(), "the change went through unaudited");
        assert!(
            !repo::key_reveal_allowed(&pool, org.org_id).await.unwrap(),
            "key reveal was turned on with no audit record"
        );

        // With the audit log writable, the change and its line land together, from the
        // repository call alone, naming who made it.
        repo::set_allow_key_reveal(&pool, org.org_id, true, Some(org.user_id))
            .await
            .unwrap();
        assert!(repo::key_reveal_allowed(&pool, org.org_id).await.unwrap());
        // A stored copy for turning reveal off to purge; which key sealed it is irrelevant.
        let (_, legacy_id) = legacy_key(&pool, &org, &rand::random()).await;
        assert_eq!(
            repo::set_allow_key_reveal(&pool, org.org_id, false, Some(org.user_id))
                .await
                .unwrap(),
            1,
            "turning reveal off purges the stored copy"
        );
        assert_eq!(stored_copy(&pool, legacy_id).await, (None, None));

        let audit = repo::list_audit_logs(&pool, org.org_id, 100, 0)
            .await
            .unwrap();
        let enabled = audit
            .iter()
            .find(|e| e.action == "org.key_reveal_enabled")
            .expect("turning reveal on is recorded");
        assert_eq!(enabled.user_id, Some(org.user_id));
        assert_eq!(enabled.resource_id, Some(org.org_id));
        assert_eq!(
            enabled.metadata.clone().unwrap_or_default()["allow_key_reveal"],
            true
        );
        let disabled = audit
            .iter()
            .find(|e| e.action == "org.key_reveal_disabled")
            .expect("turning reveal off is recorded");
        assert_eq!(
            disabled.metadata.clone().unwrap_or_default()["purged_key_copies"],
            1
        );
        assert_eq!(
            audit
                .iter()
                .filter(|e| e.action.starts_with("org.key_reveal_"))
                .count(),
            2,
            "the refused change left an audit line behind"
        );

        cleanup(&pool, &org).await;
    }

    #[tokio::test]
    async fn a008_turning_reveal_off_during_an_in_flight_create_leaves_no_copy() {
        let Some((state, pool)) = setup().await else {
            return skip("a008_turning_reveal_off_during_an_in_flight_create_leaves_no_copy");
        };
        let org = create_org(&pool, "a008-in-flight").await;
        repo::set_allow_key_reveal(&pool, org.org_id, true, Some(org.user_id))
            .await
            .unwrap();
        let tenant_key =
            crypto::derive_tenant_key(&state.config.master_key, &org.org_id.to_string());
        let generated = crypto::generate_api_key();
        let copy = crypto::encrypt(&tenant_key, generated.plaintext.as_bytes()).unwrap();

        // The real `create_api_key`, inside a transaction that has not committed: it holds
        // the organisation row FOR SHARE, as a create does between its insert and commit.
        let mut creating = pool.begin().await.unwrap();
        let create = backend_pid(&mut creating).await;
        let key = repo::create_api_key(
            &mut *creating,
            org.org_id,
            None,
            "in flight",
            &generated.prefix,
            &generated.hash,
            None,
            60,
            None,
            None,
            None,
            None,
            Some(&copy),
        )
        .await
        .expect("key");
        assert!(
            key.encrypted_key.is_some(),
            "reveal is still on, so it keeps a copy"
        );

        // The real `set_allow_key_reveal(false)` meanwhile: it must queue behind that lock,
        // so its purge runs after the insert commits and removes the copy with the rest.
        let turning_off = tokio::spawn({
            let pool = pool.clone();
            async move { repo::set_allow_key_reveal(&pool, org.org_id, false, Some(org.user_id)).await }
        });
        let queued = blocked_by(&pool, create).await;
        creating.commit().await.unwrap();
        let purged = turning_off.await.unwrap().expect("reveal turned off");
        assert!(
            queued,
            "the toggle did not queue behind the in-flight create, so this run proved nothing"
        );

        assert_eq!(purged, 1, "the copy committed mid-toggle was purged");
        assert_eq!(
            stored_copy(&pool, key.id).await,
            (None, None),
            "a copy survived turning reveal off"
        );
        assert_eq!(
            repo::count_api_key_copies(&pool, org.org_id).await.unwrap(),
            0
        );
        assert!(!repo::key_reveal_allowed(&pool, org.org_id).await.unwrap());

        cleanup(&pool, &org).await;
    }

    #[tokio::test]
    async fn a008_the_staff_console_never_offers_to_reveal_a_customer_key() {
        let Some((state, pool)) = setup().await else {
            return skip("a008_the_staff_console_never_offers_to_reveal_a_customer_key");
        };
        let staff = create_org(&pool, "a008-staff").await;
        sqlx::query("UPDATE users SET is_admin = true WHERE id = $1")
            .bind(staff.user_id)
            .execute(&pool)
            .await
            .unwrap();
        let staff_session = session(&pool, staff.user_id).await;

        let customer = create_org(&pool, "a008-customer").await;
        let owner = session(&pool, customer.user_id).await;
        assert_eq!(
            set_reveal(&state, &owner, true).await.status(),
            StatusCode::OK
        );
        let created = create_key(&state, &owner, json!({ "name": "shared, recoverable" })).await;
        let id = key_id(&created["metadata"]);
        // The organisation's own owner may reveal it, and a copy really is stored...
        assert_eq!(created["metadata"]["can_reveal"], true);
        assert!(stored_copy(&pool, id).await.0.is_some());

        // ...but staff never can, so the console is never told they could.
        let response = aegis_gateway::routes::admin::org_detail(
            State(state.clone()),
            staff_session,
            Path(customer.org_id),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let detail = body_json(response).await;
        let keys = detail["keys"].as_array().expect("keys");
        let listed = keys
            .iter()
            .find(|k| k["id"] == id.to_string())
            .expect("the key is listed for staff");
        assert_eq!(listed["can_reveal"], false, "{listed}");
        assert!(keys.iter().all(|k| k["can_reveal"] == false), "{detail}");
        assert!(listed.get("encrypted_key").is_none(), "{listed}");

        cleanup(&pool, &customer).await;
        cleanup(&pool, &staff).await;
    }
}

// ---------------------------------------------------------------------------
// A-039: the master key is rotatable — previous keys keep decrypting, and
// `rotate-master-key` re-encrypts every stored column, idempotently, and touches nothing
// it cannot read.
// ---------------------------------------------------------------------------

/// Serialises the tests that leave an organisation email secret in plaintext, the way a
/// pre-A-056 gateway stored it, against the tests that run `rotate-master-key --apply`.
///
/// Every other row a test writes is sealed under a key no other test holds, so a rotation
/// in a parallel test can only ever change its own rows. Plaintext needs no key: `--apply`
/// seals every plaintext secret it finds, another test's included, under its own throwaway
/// key, and that test would then fail mid-assertion.
static PLAINTEXT_EMAIL_SECRETS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

mod a039_master_key_rotation {
    use super::*;
    use crate::common::{cleanup, create_org, Fixture};
    use aegis_gateway::cache::durable::DurableCache;
    use aegis_gateway::crypto::{self, KeyScope, MasterKeys};
    use aegis_gateway::db::repo::{EncryptedColumn, OrgEmailSettings, StoredEmailSecret};
    use aegis_gateway::key_rotation::{self, RotationOptions, RotationReport};
    use uuid::Uuid;

    /// A fresh random master key. Every test here uses its own: a rotation walks the whole
    /// shared test database, and rows any other test wrote are simply unreadable to these
    /// keys — so a run can only ever change rows this test wrote.
    fn random_key() -> [u8; 32] {
        rand::random()
    }

    const PROVIDER_SECRET: &[u8] = b"sk-provider-secret-for-a039";
    const SSO_SECRET: &[u8] = b"sso-client-secret-for-a039";
    const TOTP_SECRET: &[u8] = b"JBSWY3DPEHPK3PXP";
    const CACHED_ANSWER: &[u8] = b"{\"cached\":\"answer\"}";
    const PROMPT: &[u8] = b"captured prompt";
    const ANSWER: &[u8] = b"captured response";
    const SMTP_PASSWORD: &str = "smtp-password-for-a039";
    const RESEND_KEY: &str = "re_resend_key_for_a039";

    /// One row in every encrypted column, all sealed under one key. The organisation's own
    /// row carries its two email secrets (audit A-056).
    struct Seeded {
        org: Fixture,
        credential: Uuid,
        legacy_copy: Uuid,
        legacy_plaintext: String,
        tenant_copy: Uuid,
        tenant_plaintext: String,
        sso: Uuid,
        cache: Uuid,
        captured: Uuid,
    }

    impl Seeded {
        fn rows(&self) -> Vec<(EncryptedColumn, Uuid)> {
            vec![
                (EncryptedColumn::ProviderCredentialKey, self.credential),
                (EncryptedColumn::ApiKeyCopy, self.legacy_copy),
                (EncryptedColumn::ApiKeyCopy, self.tenant_copy),
                (EncryptedColumn::SsoClientSecret, self.sso),
                (EncryptedColumn::TotpSecret, self.org.user_id),
                (EncryptedColumn::DurableCacheResponse, self.cache),
                (EncryptedColumn::CapturedPrompt, self.captured),
                (EncryptedColumn::CapturedResponse, self.captured),
                (EncryptedColumn::OrgSmtpPassword, self.org.org_id),
                (EncryptedColumn::OrgResendApiKey, self.org.org_id),
            ]
        }
    }

    async fn seed_rows_under(pool: &sqlx::PgPool, key: &[u8; 32]) -> Seeded {
        let org = create_org(pool, "a039").await;
        let tenant = crypto::derive_tenant_key(key, &org.org_id.to_string());
        let user = crypto::derive_user_key(key, &org.user_id.to_string());

        let credential = repo::create_credential(
            pool,
            org.org_id,
            "openai",
            &crypto::encrypt(key, PROVIDER_SECRET).unwrap(),
            Some("...a039"),
            None,
            None,
            true,
        )
        .await
        .expect("credential")
        .id;

        let legacy = crypto::generate_api_key();
        let legacy_copy = repo::create_api_key(
            pool,
            org.org_id,
            Some(org.user_id),
            "legacy",
            &legacy.prefix,
            &legacy.hash,
            None,
            60,
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .expect("legacy key")
        .id;
        sqlx::query(
            "UPDATE api_keys SET encrypted_key = $2, encrypted_key_version = 1 WHERE id = $1",
        )
        .bind(legacy_copy)
        .bind(crypto::encrypt(key, legacy.plaintext.as_bytes()).unwrap())
        .execute(pool)
        .await
        .expect("legacy copy");

        // A tenant-key copy only exists in an organisation that allows reveal (A-008);
        // `create_api_key` drops the copy otherwise.
        repo::set_allow_key_reveal(pool, org.org_id, true, Some(org.user_id))
            .await
            .expect("allow key reveal");
        let current = crypto::generate_api_key();
        let tenant_copy = repo::create_api_key(
            pool,
            org.org_id,
            Some(org.user_id),
            "tenant",
            &current.prefix,
            &current.hash,
            None,
            60,
            None,
            None,
            None,
            None,
            Some(&crypto::encrypt(&tenant, current.plaintext.as_bytes()).unwrap()),
        )
        .await
        .expect("tenant key")
        .id;

        let sso = repo::upsert_sso_connection(
            pool,
            org.org_id,
            "https://idp.a039.test",
            "client-a039",
            &crypto::encrypt(key, SSO_SECRET).unwrap(),
            &format!("{}.a039.test", org.org_id.simple()),
        )
        .await
        .expect("sso")
        .id;

        repo::set_totp_secret(
            pool,
            org.user_id,
            &crypto::encrypt(&user, TOTP_SECRET).unwrap(),
        )
        .await
        .expect("totp");

        repo::upsert_cache_entry(
            pool,
            org.org_id,
            &format!("a039-{}", Uuid::new_v4()),
            &crypto::encrypt(&tenant, CACHED_ANSWER).unwrap(),
            30,
        )
        .await
        .expect("cache entry");
        let (cache,): (Uuid,) = sqlx::query_as("SELECT id FROM cache_entries WHERE org_id = $1")
            .bind(org.org_id)
            .fetch_one(pool)
            .await
            .expect("cache id");

        // No code path writes captured_content today; the schema declares it encrypted
        // under the tenant key, so the rotation covers it all the same.
        let (captured,): (Uuid,) = sqlx::query_as(
            "INSERT INTO captured_content (org_id, request_id, prompt_encrypted, response_encrypted)
             VALUES ($1, gen_random_uuid(), $2, $3) RETURNING id",
        )
        .bind(org.org_id)
        .bind(crypto::encrypt(&tenant, PROMPT).unwrap())
        .bind(crypto::encrypt(&tenant, ANSWER).unwrap())
        .fetch_one(pool)
        .await
        .expect("captured content");

        // Through the real writer, so the stored form is exactly what the gateway writes.
        repo::save_org_email_settings(
            pool,
            MasterKeys::single(key),
            org.org_id,
            &OrgEmailSettings {
                provider: Some("smtp".into()),
                smtp_host: Some("smtp.a039.test".into()),
                smtp_password: Some(SMTP_PASSWORD.into()),
                resend_api_key: Some(RESEND_KEY.into()),
                ..OrgEmailSettings::default()
            },
        )
        .await
        .expect("email settings");

        Seeded {
            org,
            credential,
            legacy_copy,
            legacy_plaintext: legacy.plaintext,
            tenant_copy,
            tenant_plaintext: current.plaintext,
            sso,
            cache,
            captured,
        }
    }

    /// Every seeded ciphertext, byte for byte, in [`Seeded::rows`] order (`None` where a
    /// row is gone).
    async fn snapshot(pool: &sqlx::PgPool, seeded: &Seeded) -> Vec<Option<Vec<u8>>> {
        let queries = [
            (
                "SELECT encrypted_key FROM provider_credentials WHERE id = $1",
                seeded.credential,
            ),
            (
                "SELECT encrypted_key FROM api_keys WHERE id = $1",
                seeded.legacy_copy,
            ),
            (
                "SELECT encrypted_key FROM api_keys WHERE id = $1",
                seeded.tenant_copy,
            ),
            (
                "SELECT client_secret_encrypted FROM sso_connections WHERE id = $1",
                seeded.sso,
            ),
            (
                "SELECT totp_secret_encrypted FROM users WHERE id = $1",
                seeded.org.user_id,
            ),
            (
                "SELECT encrypted_response FROM cache_entries WHERE id = $1",
                seeded.cache,
            ),
            (
                "SELECT prompt_encrypted FROM captured_content WHERE id = $1",
                seeded.captured,
            ),
            (
                "SELECT response_encrypted FROM captured_content WHERE id = $1",
                seeded.captured,
            ),
            // The stored JSON value's text, exactly as the rotation walk reads it.
            (
                "SELECT convert_to((settings->'email'->'smtp_password')::text, 'UTF8')
                 FROM organizations WHERE id = $1",
                seeded.org.org_id,
            ),
            (
                "SELECT convert_to((settings->'email'->'resend_api_key')::text, 'UTF8')
                 FROM organizations WHERE id = $1",
                seeded.org.org_id,
            ),
        ];
        let mut out = Vec::new();
        for (sql, id) in queries {
            let row: Option<(Option<Vec<u8>>,)> = sqlx::query_as(sql)
                .bind(id)
                .fetch_optional(pool)
                .await
                .expect("snapshot");
            out.push(row.and_then(|(bytes,)| bytes));
        }
        out
    }

    async fn rotate(pool: &sqlx::PgPool, keys: MasterKeys<'_>, apply: bool) -> RotationReport {
        // A small batch so every column's walk crosses several transactions.
        let options = RotationOptions {
            apply,
            batch_size: 3,
        };
        key_rotation::rotate(pool, keys, &options)
            .await
            .expect("rotation runs")
    }

    #[tokio::test]
    async fn a039_rotation_reencrypts_every_column_and_a_rerun_changes_nothing() {
        let Some((_state, pool)) = setup().await else {
            return skip("a039_rotation_reencrypts_every_column_and_a_rerun_changes_nothing");
        };
        let _serial = PLAINTEXT_EMAIL_SECRETS.lock().await;
        let (old, new) = (random_key(), random_key());
        let seeded = seed_rows_under(&pool, &old).await;
        let previous = [old];

        let report = rotate(&pool, MasterKeys::new(&new, &previous), true).await;
        // Only this test's rows open under `old`, so the counts are exactly ours.
        let counts = |column| {
            let c = report.column(column).unwrap();
            (c.rotated, c.deleted)
        };
        assert_eq!(counts(EncryptedColumn::ProviderCredentialKey), (1, 0));
        assert_eq!(counts(EncryptedColumn::ApiKeyCopy), (2, 0));
        assert_eq!(counts(EncryptedColumn::SsoClientSecret), (1, 0));
        assert_eq!(counts(EncryptedColumn::TotpSecret), (1, 0));
        assert_eq!(
            counts(EncryptedColumn::DurableCacheResponse),
            (0, 1),
            "cache rows are deleted, not re-encrypted"
        );
        assert_eq!(counts(EncryptedColumn::CapturedPrompt), (1, 0));
        assert_eq!(counts(EncryptedColumn::CapturedResponse), (1, 0));
        // A-056: the organisation's SMTP password and Resend key rotate with the rest.
        assert_eq!(counts(EncryptedColumn::OrgSmtpPassword), (1, 0));
        assert_eq!(counts(EncryptedColumn::OrgResendApiKey), (1, 0));
        for (column, id) in seeded.rows() {
            let c = report.column(column).unwrap();
            assert!(
                !c.unreadable.contains(&id),
                "{} {id} unreadable",
                column.name()
            );
        }

        // Every row now opens under the new key alone — and no longer under the old one.
        let alone = MasterKeys::single(&new);
        let org = seeded.org.org_id.to_string();
        let user = seeded.org.user_id.to_string();
        let rows = snapshot(&pool, &seeded).await;
        let open = |index: usize, scope| {
            alone
                .decrypt(scope, rows[index].as_deref().expect("row present"))
                .expect("opens under the new key")
        };
        assert_eq!(open(0, KeyScope::Global), PROVIDER_SECRET);
        assert_eq!(
            open(1, KeyScope::Global),
            seeded.legacy_plaintext.as_bytes()
        );
        assert_eq!(
            open(2, KeyScope::Tenant(&org)),
            seeded.tenant_plaintext.as_bytes()
        );
        assert_eq!(open(3, KeyScope::Global), SSO_SECRET);
        assert_eq!(open(4, KeyScope::User(&user)), TOTP_SECRET);
        assert!(rows[5].is_none(), "the durable cache row was dropped");
        assert_eq!(open(6, KeyScope::Tenant(&org)), PROMPT);
        assert_eq!(open(7, KeyScope::Tenant(&org)), ANSWER);
        let email_secret = |index: usize| {
            StoredEmailSecret::from_json(rows[index].as_deref().expect("secret present"))
                .expect("stored as a sealed JSON value")
        };
        assert_eq!(
            email_secret(8).open(alone, &org).as_deref(),
            Some(SMTP_PASSWORD)
        );
        assert_eq!(
            email_secret(9).open(alone, &org).as_deref(),
            Some(RESEND_KEY)
        );
        assert_eq!(email_secret(8).open(MasterKeys::single(&old), &org), None);
        assert!(crypto::decrypt(&old, rows[0].as_deref().unwrap()).is_err());
        // A rotation changes the key, never the scheme.
        let (version,): (Option<i16>,) =
            sqlx::query_as("SELECT encrypted_key_version FROM api_keys WHERE id = $1")
                .bind(seeded.legacy_copy)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(version, Some(1));

        // A second run is a no-op.
        let again = rotate(&pool, MasterKeys::new(&new, &previous), true).await;
        for c in &again.columns {
            assert_eq!((c.rotated, c.deleted), (0, 0), "{}", c.column.name());
        }
        assert_eq!(
            snapshot(&pool, &seeded).await,
            rows,
            "a rerun rewrote something"
        );

        cleanup(&pool, &seeded.org).await;
    }

    #[tokio::test]
    async fn a039_a_wrong_previous_key_reports_every_row_and_modifies_nothing() {
        let Some((_state, pool)) = setup().await else {
            return skip("a039_a_wrong_previous_key_reports_every_row_and_modifies_nothing");
        };
        let _serial = PLAINTEXT_EMAIL_SECRETS.lock().await;
        let (old, new, wrong) = (random_key(), random_key(), random_key());
        let seeded = seed_rows_under(&pool, &old).await;
        let before = snapshot(&pool, &seeded).await;
        let previous = [wrong];

        let report = rotate(&pool, MasterKeys::new(&new, &previous), true).await;
        assert!(!report.is_complete(), "unreadable rows must fail the run");
        let rendered = report.render();
        for (column, id) in seeded.rows() {
            let c = report.column(column).unwrap();
            assert!(
                c.unreadable.contains(&id),
                "{} {id} not reported unreadable",
                column.name()
            );
            assert!(
                rendered.contains(&id.to_string()),
                "{id} missing from the report"
            );
        }
        assert!(rendered.contains("provider_credentials.encrypted_key"));
        assert_eq!(
            snapshot(&pool, &seeded).await,
            before,
            "an unreadable row was modified"
        );

        cleanup(&pool, &seeded.org).await;
    }

    #[tokio::test]
    async fn a039_a_dry_run_reports_the_work_and_writes_nothing() {
        let Some((_state, pool)) = setup().await else {
            return skip("a039_a_dry_run_reports_the_work_and_writes_nothing");
        };
        let (old, new) = (random_key(), random_key());
        let seeded = seed_rows_under(&pool, &old).await;
        let before = snapshot(&pool, &seeded).await;
        let previous = [old];

        let report = rotate(&pool, MasterKeys::new(&new, &previous), false).await;
        assert!(!report.applied);
        let c = report.column(EncryptedColumn::ApiKeyCopy).unwrap();
        assert_eq!(
            c.rotated, 2,
            "the dry run counts what --apply would re-encrypt"
        );
        let c = report
            .column(EncryptedColumn::DurableCacheResponse)
            .unwrap();
        assert_eq!(c.deleted, 1, "and what it would delete");
        for column in [
            EncryptedColumn::OrgSmtpPassword,
            EncryptedColumn::OrgResendApiKey,
        ] {
            assert_eq!(
                report.column(column).unwrap().rotated,
                1,
                "{}",
                column.name()
            );
        }
        assert_eq!(
            snapshot(&pool, &seeded).await,
            before,
            "a dry run wrote something"
        );

        cleanup(&pool, &seeded.org).await;
    }

    fn cached_response(content: &str) -> aegis_gateway::types::NormalizedResponse {
        aegis_gateway::types::NormalizedResponse {
            id: "r".into(),
            model: "openai/gpt-4o-mini".into(),
            content: content.into(),
            finish_reason: Some("stop".into()),
            tool_calls: None,
            usage: aegis_gateway::types::TokenUsage {
                input_tokens: 5,
                output_tokens: 5,
                estimated: false,
                ..Default::default()
            },
            raw: None,
        }
    }

    #[tokio::test]
    async fn a039_the_gateway_keeps_reading_rows_sealed_under_a_previous_key() {
        let Some((state, pool)) = setup().await else {
            return skip("a039_the_gateway_keeps_reading_rows_sealed_under_a_previous_key");
        };
        let (old, new) = (random_key(), random_key());
        let previous = [old];
        let org = create_org(&pool, "a039-reads").await;

        // Durable cache: an entry promoted before the rotation still hits.
        let fingerprint = format!("a039-read-{}", Uuid::new_v4());
        DurableCache::new(&pool, MasterKeys::single(&old), 30)
            .promote(
                &fingerprint,
                org.org_id,
                false,
                &cached_response("Paris"),
                "m",
            )
            .await
            .expect("promote");
        let hit = DurableCache::new(&pool, MasterKeys::new(&new, &previous), 30)
            .get(&fingerprint, org.org_id, false)
            .await
            .unwrap()
            .expect("still a hit through the previous key");
        assert_eq!(hit.response.content, "Paris");
        assert!(DurableCache::new(&pool, MasterKeys::single(&new), 30)
            .get(&fingerprint, org.org_id, false)
            .await
            .unwrap()
            .is_none());

        // Login with two-factor: a TOTP secret sealed under the old key still verifies,
        // so a rotation never locks a 2FA account out.
        let password = "a long enough password";
        let email = format!("a039-totp-{}@aegis-test.local", Uuid::new_v4().simple());
        let user = repo::create_user(
            &pool,
            &email,
            Some(&crypto::hash_password(password).unwrap()),
            None,
        )
        .await
        .unwrap();
        repo::add_member(&pool, org.org_id, user.id, "member", None)
            .await
            .unwrap();
        let secret = aegis_gateway::enterprise::totp::generate_secret();
        let sealed = crypto::encrypt(
            &crypto::derive_user_key(&old, &user.id.to_string()),
            secret.as_bytes(),
        )
        .unwrap();
        repo::set_totp_secret(&pool, user.id, &sealed)
            .await
            .unwrap();
        repo::enable_totp(&pool, user.id).await.unwrap();

        let mut rotating = (*state.config).clone();
        rotating.master_key = new;
        rotating.previous_master_keys = vec![old];
        let login = |config: aegis_gateway::config::Config| {
            let state = aegis_gateway::AppState {
                config: std::sync::Arc::new(config),
                ..state.clone()
            };
            let email = email.clone();
            let secret = secret.clone();
            async move {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                management::login(
                    State(state),
                    aegis_gateway::middleware::client_ip::ClientIp::unknown(),
                    Json(management::LoginRequest {
                        email,
                        password: password.to_string(),
                        totp_code: Some(
                            aegis_gateway::enterprise::totp::generate_code(&secret, now).unwrap(),
                        ),
                    }),
                )
                .await
                .status()
            }
        };
        assert_eq!(login(rotating.clone()).await, StatusCode::OK);
        // Without the previous key the secret cannot be opened at all: proof the login
        // above really went through it.
        rotating.previous_master_keys.clear();
        assert_ne!(login(rotating).await, StatusCode::OK);

        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user.id)
            .execute(&pool)
            .await;
        cleanup(&pool, &org).await;
    }
}

// ---------------------------------------------------------------------------
// A-056: an organisation's SMTP password and Resend key are sealed under its tenant key,
// never returned to the dashboard, upgraded from plaintext, and covered by rotation.
// ---------------------------------------------------------------------------

mod a056_email_secrets {
    use super::*;
    use crate::common::{cleanup, create_org};
    use aegis_gateway::crypto;
    use aegis_gateway::db::repo::EncryptedColumn;
    use aegis_gateway::key_rotation::{self, RotationOptions};
    use serde_json::json;
    use uuid::Uuid;

    const SMTP_PASSWORD: &str = "smtp-app-password-a056";
    const RESEND_KEY: &str = "re_resend_key_a056_never_shown";

    async fn session(pool: &sqlx::PgPool, user_id: Uuid) -> HeaderMap {
        let generated = crypto::generate_session_token();
        repo::create_session(
            pool,
            user_id,
            &generated.hash,
            chrono::Utc::now() + chrono::Duration::days(1),
        )
        .await
        .expect("session");
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            axum::http::HeaderValue::from_str(&format!("aegis_session={}", generated.plaintext))
                .unwrap(),
        );
        headers
    }

    async fn get_settings(
        state: &AppState,
        headers: &HeaderMap,
    ) -> (StatusCode, serde_json::Value) {
        let response = management::get_email_settings(State(state.clone()), headers.clone()).await;
        let status = response.status();
        (status, body_json(response).await)
    }

    async fn save_settings(
        state: &AppState,
        headers: &HeaderMap,
        body: serde_json::Value,
    ) -> (StatusCode, serde_json::Value) {
        let response = management::save_email_settings(
            State(state.clone()),
            headers.clone(),
            Json(serde_json::from_value(body).unwrap()),
        )
        .await;
        let status = response.status();
        (status, body_json(response).await)
    }

    /// `organizations.settings -> 'email'` exactly as stored.
    async fn stored_document(pool: &sqlx::PgPool, org_id: Uuid) -> serde_json::Value {
        let (document,): (Option<serde_json::Value>,) =
            sqlx::query_as("SELECT settings->'email' FROM organizations WHERE id = $1")
                .bind(org_id)
                .fetch_one(pool)
                .await
                .unwrap();
        document.unwrap_or(serde_json::Value::Null)
    }

    /// The whole `settings` column as text: where a leaked secret would be found.
    async fn settings_text(pool: &sqlx::PgPool, org_id: Uuid) -> String {
        let (text,): (String,) =
            sqlx::query_as("SELECT settings::text FROM organizations WHERE id = $1")
                .bind(org_id)
                .fetch_one(pool)
                .await
                .unwrap();
        text
    }

    /// Store a document exactly as a pre-A-056 gateway wrote one: every key present, the
    /// secrets in plaintext, `null` for what is unset.
    async fn store_legacy_plaintext(
        pool: &sqlx::PgPool,
        org_id: Uuid,
        smtp_password: &str,
        resend_api_key: &str,
    ) {
        sqlx::query(
            "UPDATE organizations SET settings = jsonb_set(settings, '{email}', $2::jsonb, true)
             WHERE id = $1",
        )
        .bind(org_id)
        .bind(json!({
            "provider": "smtp",
            "smtp_host": "smtp.legacy.test",
            "smtp_port": 587,
            "smtp_username": "mailer",
            "smtp_password": smtp_password,
            "smtp_secure": "starttls",
            "from_email": "Aegis <noreply@legacy.test>",
            "resend_api_key": resend_api_key,
        }))
        .execute(pool)
        .await
        .unwrap();
    }

    /// The stored secret `field` of `document`, opened with the tenant key the test
    /// configuration derives. Panics unless it is sealed.
    fn sealed_secret(
        state: &AppState,
        org_id: Uuid,
        document: &serde_json::Value,
        field: &str,
    ) -> String {
        let stored = &document[field];
        assert_eq!(stored["v"], 1, "{field} is not sealed: {document}");
        let blob = base64_decode(stored["ciphertext"].as_str().expect("ciphertext"));
        let tenant_key = crypto::derive_tenant_key(&state.config.master_key, &org_id.to_string());
        assert!(
            crypto::decrypt(&state.config.master_key, &blob).is_err(),
            "{field} is sealed under the raw master key, not the tenant key"
        );
        String::from_utf8(crypto::decrypt(&tenant_key, &blob).expect("opens under the tenant key"))
            .unwrap()
    }

    fn base64_decode(text: &str) -> Vec<u8> {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .expect("base64")
    }

    #[tokio::test]
    async fn a056_saved_email_secrets_are_sealed_under_the_tenant_key_and_never_returned() {
        let Some((state, pool)) = setup().await else {
            return skip(
                "a056_saved_email_secrets_are_sealed_under_the_tenant_key_and_never_returned",
            );
        };
        let org = create_org(&pool, "a056-sealed").await;
        let owner = session(&pool, org.user_id).await;

        // An organisation that never saved email settings has no `email` key at all. Reading
        // that used to fail outright, and with it every first save.
        let (status, body) = get_settings(&state, &owner).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_ne!(body["source"], "database");

        let (status, body) = save_settings(
            &state,
            &owner,
            json!({
                "provider": "smtp",
                "smtp_host": "smtp.a056.test",
                "smtp_port": 587,
                "smtp_username": "mailer",
                "smtp_password": SMTP_PASSWORD,
                "smtp_secure": "starttls",
                "from_email": "Aegis <noreply@a056.test>",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.to_string().contains(SMTP_PASSWORD), "{body}");

        // Stored sealed under the organisation's tenant key, nowhere in plaintext.
        assert!(!settings_text(&pool, org.org_id)
            .await
            .contains(SMTP_PASSWORD));
        let document = stored_document(&pool, org.org_id).await;
        assert_eq!(
            sealed_secret(&state, org.org_id, &document, "smtp_password"),
            SMTP_PASSWORD
        );

        // The dashboard is told the secret is configured, and nothing more.
        let (status, body) = get_settings(&state, &owner).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["configured"], true, "{body}");
        assert_eq!(body["source"], "database");
        assert_eq!(body["has_password"], true);
        assert!(!body.to_string().contains(SMTP_PASSWORD), "{body}");
        assert!(body.get("smtp_password").is_none(), "{body}");

        // Switching to Resend seals the new key and keeps the SMTP password, untouched.
        let (status, _) = save_settings(
            &state,
            &owner,
            json!({
                "provider": "resend",
                "resend_api_key": RESEND_KEY,
                "from_email": "Aegis <noreply@a056.test>",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let document = stored_document(&pool, org.org_id).await;
        assert_eq!(
            sealed_secret(&state, org.org_id, &document, "resend_api_key"),
            RESEND_KEY
        );
        assert_eq!(
            sealed_secret(&state, org.org_id, &document, "smtp_password"),
            SMTP_PASSWORD
        );
        let (_, body) = get_settings(&state, &owner).await;
        assert_eq!(body["has_api_key"], true, "{body}");
        assert!(!body.to_string().contains(RESEND_KEY), "{body}");

        // Re-saving with the dashboard's placeholder keeps both secrets exactly as stored.
        let (status, _) = save_settings(
            &state,
            &owner,
            json!({
                "provider": "resend",
                "resend_api_key": "re_•••••••• (stored securely)",
                "smtp_password": "",
                "from_email": "Aegis <noreply@a056.test>",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let unchanged = stored_document(&pool, org.org_id).await;
        assert_eq!(unchanged["resend_api_key"], document["resend_api_key"]);
        assert_eq!(unchanged["smtp_password"], document["smtp_password"]);

        // What sends the mail gets both back, decrypted.
        let settings = repo::get_org_email_settings(&pool, state.config.master_keys(), org.org_id)
            .await
            .unwrap()
            .expect("settings");
        assert_eq!(settings.smtp_password.as_deref(), Some(SMTP_PASSWORD));
        assert_eq!(settings.resend_api_key.as_deref(), Some(RESEND_KEY));

        // The audit trail says which credential changed, never what it is.
        let audit = repo::list_audit_logs(&pool, org.org_id, 100, 0)
            .await
            .unwrap();
        let updates: Vec<_> = audit
            .iter()
            .filter(|e| e.action == "org.email_settings_updated")
            .map(|e| e.metadata.clone().unwrap_or_default())
            .collect();
        assert_eq!(updates.len(), 3);
        for metadata in &updates {
            let text = metadata.to_string();
            assert!(
                !text.contains(SMTP_PASSWORD) && !text.contains(RESEND_KEY),
                "{text}"
            );
        }
        assert!(updates.iter().any(|m| m["smtp_password_replaced"] == true));
        assert!(updates.iter().any(|m| m["resend_api_key_replaced"] == true));
        assert!(
            updates
                .iter()
                .any(|m| m["smtp_password_replaced"] == false
                    && m["resend_api_key_replaced"] == false)
        );

        cleanup(&pool, &org).await;
    }

    /// LQ-017 on the sealed path. An organisation that never saved email settings has no
    /// `email` key (SQL NULL from `settings->'email'`); one whose key holds JSON `null`
    /// reads the same. The live deployment answered 500 for the first on `/settings` and
    /// `/team`. Both must answer 200 "not configured", read as `None` without the lazy
    /// sealing writing anything, be skipped by the rotation walk, and take a first save
    /// that is sealed like any other.
    #[tokio::test]
    async fn a056_an_org_that_never_saved_email_settings_reads_not_configured_and_nothing_is_written(
    ) {
        let Some((state, pool)) = setup().await else {
            return skip(
                "a056_an_org_that_never_saved_email_settings_reads_not_configured_and_nothing_is_written",
            );
        };
        let _serial = PLAINTEXT_EMAIL_SECRETS.lock().await;
        let keys = state.config.master_keys();

        let missing = create_org(&pool, "a056-null-missing").await;
        let json_null = create_org(&pool, "a056-null-json").await;
        sqlx::query("UPDATE organizations SET settings = settings - 'email' WHERE id = $1")
            .bind(missing.org_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE organizations SET settings = jsonb_set(settings, '{email}', 'null'::jsonb, true)
             WHERE id = $1",
        )
        .bind(json_null.org_id)
        .execute(&pool)
        .await
        .unwrap();

        for org in [&missing, &json_null] {
            let before = settings_text(&pool, org.org_id).await;

            let settings = repo::get_org_email_settings(&pool, keys, org.org_id)
                .await
                .expect("an org with no email settings must not be an error");
            assert!(settings.is_none());

            let owner = session(&pool, org.user_id).await;
            let (status, body) = get_settings(&state, &owner).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["configured"], false, "{body}");
            assert_eq!(body["provider"], "none", "{body}");
            assert_eq!(body["source"], "none", "{body}");
            assert_eq!(body["has_password"], false, "{body}");
            assert_eq!(body["has_api_key"], false, "{body}");

            // Nothing to seal, so the read wrote nothing.
            assert_eq!(settings_text(&pool, org.org_id).await, before);
        }

        // The rotation walk passes over both: nothing to seal, nothing unreadable.
        let report = key_rotation::rotate(&pool, keys, &RotationOptions::default())
            .await
            .expect("rotation runs");
        for column in [
            EncryptedColumn::OrgSmtpPassword,
            EncryptedColumn::OrgResendApiKey,
        ] {
            let c = report.column(column).unwrap();
            assert!(!c.unreadable.contains(&missing.org_id), "{}", column.name());
            assert!(
                !c.unreadable.contains(&json_null.org_id),
                "{}",
                column.name()
            );
        }

        // The first save from either state is sealed and then reads back as configured.
        for org in [&missing, &json_null] {
            let owner = session(&pool, org.user_id).await;
            let (status, body) = save_settings(
                &state,
                &owner,
                json!({
                    "provider": "resend",
                    "resend_api_key": RESEND_KEY,
                    "from_email": "Aegis <noreply@a056.test>",
                }),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let document = stored_document(&pool, org.org_id).await;
            assert_eq!(
                sealed_secret(&state, org.org_id, &document, "resend_api_key"),
                RESEND_KEY
            );
            assert!(!settings_text(&pool, org.org_id).await.contains(RESEND_KEY));
            let (status, body) = get_settings(&state, &owner).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body["configured"], true, "{body}");
            assert_eq!(body["has_api_key"], true, "{body}");
            assert!(!body.to_string().contains(RESEND_KEY), "{body}");
        }

        cleanup(&pool, &missing).await;
        cleanup(&pool, &json_null).await;
    }

    #[tokio::test]
    async fn a056_plaintext_email_secrets_from_before_the_fix_still_work_and_get_sealed() {
        let Some((state, pool)) = setup().await else {
            return skip(
                "a056_plaintext_email_secrets_from_before_the_fix_still_work_and_get_sealed",
            );
        };
        let _serial = PLAINTEXT_EMAIL_SECRETS.lock().await;
        let keys = state.config.master_keys();

        // Read path: the first read uses the plaintext and seals it in place.
        let read = create_org(&pool, "a056-legacy-read").await;
        store_legacy_plaintext(&pool, read.org_id, "legacy-smtp-read", "re_legacy_read").await;
        let settings = repo::get_org_email_settings(&pool, keys, read.org_id)
            .await
            .unwrap()
            .expect("legacy settings still read");
        assert_eq!(settings.smtp_password.as_deref(), Some("legacy-smtp-read"));
        assert_eq!(settings.resend_api_key.as_deref(), Some("re_legacy_read"));
        assert_eq!(settings.smtp_host.as_deref(), Some("smtp.legacy.test"));

        let text = settings_text(&pool, read.org_id).await;
        assert!(
            !text.contains("legacy-smtp-read") && !text.contains("re_legacy_read"),
            "the plaintext was not sealed by the read: {text}"
        );
        let document = stored_document(&pool, read.org_id).await;
        assert_eq!(
            sealed_secret(&state, read.org_id, &document, "smtp_password"),
            "legacy-smtp-read"
        );
        assert_eq!(
            sealed_secret(&state, read.org_id, &document, "resend_api_key"),
            "re_legacy_read"
        );
        assert_eq!(document["smtp_host"], "smtp.legacy.test", "{document}");

        // And it reads the same from then on, through the dashboard too.
        let again = repo::get_org_email_settings(&pool, keys, read.org_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again.smtp_password.as_deref(), Some("legacy-smtp-read"));
        let owner = session(&pool, read.user_id).await;
        let (status, body) = get_settings(&state, &owner).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["has_password"], true, "{body}");
        assert!(!body.to_string().contains("legacy-smtp-read"), "{body}");

        // Save path: a save that does not retype the secret seals the plaintext it keeps.
        let saved = create_org(&pool, "a056-legacy-save").await;
        store_legacy_plaintext(&pool, saved.org_id, "legacy-smtp-save", "re_legacy_save").await;
        let owner = session(&pool, saved.user_id).await;
        let (status, body) = save_settings(
            &state,
            &owner,
            json!({
                "provider": "smtp",
                "smtp_host": "smtp.legacy.test",
                "smtp_password": "•••••••• (stored securely)",
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!settings_text(&pool, saved.org_id)
            .await
            .contains("legacy-smtp-save"));
        let document = stored_document(&pool, saved.org_id).await;
        assert_eq!(
            sealed_secret(&state, saved.org_id, &document, "smtp_password"),
            "legacy-smtp-save"
        );
        assert_eq!(
            sealed_secret(&state, saved.org_id, &document, "resend_api_key"),
            "re_legacy_save"
        );

        cleanup(&pool, &read).await;
        cleanup(&pool, &saved).await;
    }

    #[tokio::test]
    async fn a056_rotate_master_key_seals_plaintext_email_secrets_and_a_rerun_changes_nothing() {
        let Some((state, pool)) = setup().await else {
            return skip(
                "a056_rotate_master_key_seals_plaintext_email_secrets_and_a_rerun_changes_nothing",
            );
        };
        let _serial = PLAINTEXT_EMAIL_SECRETS.lock().await;
        // The deployment's own key and no previous one: the plain "after upgrading, run it
        // once" case. Rows under any other key are unreadable to it and left alone.
        let keys = state.config.master_keys();
        let org = create_org(&pool, "a056-rotate").await;
        store_legacy_plaintext(&pool, org.org_id, "legacy-smtp-rotate", "re_legacy_rotate").await;
        let before = stored_document(&pool, org.org_id).await;
        let run = |apply: bool| {
            let pool = pool.clone();
            async move {
                key_rotation::rotate(
                    &pool,
                    keys,
                    &RotationOptions {
                        apply,
                        ..RotationOptions::default()
                    },
                )
                .await
                .expect("rotation runs")
            }
        };

        // A dry run counts the plaintext and writes nothing.
        let dry = run(false).await;
        for column in [
            EncryptedColumn::OrgSmtpPassword,
            EncryptedColumn::OrgResendApiKey,
        ] {
            let c = dry.column(column).unwrap();
            assert!(c.sealed >= 1, "{}: nothing to seal", column.name());
            assert!(!c.unreadable.contains(&org.org_id));
        }
        assert!(dry.render().contains("to seal"));
        assert_eq!(stored_document(&pool, org.org_id).await, before);

        // --apply seals both secrets under the current key; the values are unchanged.
        let applied = run(true).await;
        for column in [
            EncryptedColumn::OrgSmtpPassword,
            EncryptedColumn::OrgResendApiKey,
        ] {
            assert!(
                applied.column(column).unwrap().sealed >= 1,
                "{}",
                column.name()
            );
        }
        let text = settings_text(&pool, org.org_id).await;
        assert!(
            !text.contains("legacy-smtp-rotate") && !text.contains("re_legacy_rotate"),
            "{text}"
        );
        let after = stored_document(&pool, org.org_id).await;
        assert_eq!(
            sealed_secret(&state, org.org_id, &after, "smtp_password"),
            "legacy-smtp-rotate"
        );
        assert_eq!(
            sealed_secret(&state, org.org_id, &after, "resend_api_key"),
            "re_legacy_rotate"
        );
        assert_eq!(after["smtp_host"], before["smtp_host"]);
        let settings = repo::get_org_email_settings(&pool, keys, org.org_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            settings.smtp_password.as_deref(),
            Some("legacy-smtp-rotate")
        );

        // Sealed values are current from now on: a rerun leaves them exactly as they are.
        run(true).await;
        assert_eq!(
            stored_document(&pool, org.org_id).await,
            after,
            "a rerun rewrote a sealed secret"
        );

        cleanup(&pool, &org).await;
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

// ---------------------------------------------------------------------------------------
// A-001 class — SQL seeds that create logins with passwords published in this repository
// ---------------------------------------------------------------------------------------

/// SQL scripts that track Q (pricing) owned when this check was written, so their guard
/// could not land with it. Each entry must be removed once its guard lands — the check
/// fails while a guarded script is still listed, so the exemption cannot outlive the fix.
/// `scripts/seed.sql` needs the same guard as `scripts/dev-demo-accounts.sql`: the header
/// warning, the `-v i_am_local_dev` flag and the `current_database()` name check, all
/// before its first write (or its dev account and key move out of it).
const A001_GUARD_PENDING_IN_ANOTHER_TRACK: &[&str] = &["seed.sql"];

/// `scripts/seed.sql` creates a platform admin (`is_admin`, cross-tenant access to
/// `/api/admin`) and an API key, and `scripts/dev-demo-accounts.sql` re-enables ten demo
/// accounts — every credential written into this repository, the hole migration 0019
/// shipped (audit A-001), one `psql -f` away on any deployed database. Such a script must
/// say at the top that it is local-only, and refuse to run, before its first write, unless
/// the operator confirms the target is local AND the database is named like a local
/// dev/test one. Plain `aegis` must not pass the name check: it is the name the deploy
/// runbooks give the production database.
#[test]
fn a001_sql_seeds_with_published_credentials_refuse_to_run_outside_local_databases() {
    let scripts = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts");
    let name_check = regex::Regex::new(r"current_database\(\)\s*~\s*'([^']+)'").unwrap();
    let mut checked = Vec::new();
    let mut pending_but_guarded = Vec::new();
    for entry in std::fs::read_dir(&scripts).expect("scripts/ directory") {
        let path = entry.expect("directory entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("sql") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read the script");
        let seeds_password = text.contains("password_hash") && text.contains("$argon2id$");
        let seeds_api_key = text.contains("key_hash") && text.contains("'aegis_sk_");
        if !(seeds_password || seeds_api_key) {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();

        // Only statements count, not prose about them: drop comment lines first.
        let code: String = text
            .lines()
            .filter(|line| !line.trim_start().starts_with("--"))
            .map(|line| format!("{line}\n"))
            .collect();
        let upper = code.to_ascii_uppercase();
        let first_write = [
            "INSERT ",
            "UPDATE ",
            "DELETE ",
            "TRUNCATE ",
            "COPY ",
            "ALTER ",
            "CREATE ",
            "DROP ",
            "MERGE ",
        ]
        .iter()
        .filter_map(|keyword| upper.find(keyword))
        .min()
        .unwrap_or_else(|| panic!("scripts/{name} seeds a credential but never writes"));
        let flag = code.find("\\if :{?i_am_local_dev}");
        let name_pattern = name_check.captures(&code).map(|c| {
            let at = c.get(0).unwrap().start();
            (at, c[1].to_string())
        });
        let guarded = matches!(flag, Some(at) if at < first_write)
            && matches!(&name_pattern, Some((at, _)) if *at < first_write);

        if A001_GUARD_PENDING_IN_ANOTHER_TRACK.contains(&name.as_str()) {
            if guarded {
                pending_but_guarded.push(name);
            }
            continue;
        }

        let header: String = text
            .lines()
            .take_while(|line| line.trim_start().starts_with("--") || line.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            header.contains("LOCAL") && header.contains("refuses to run"),
            "scripts/{name} seeds a credential published in this repository: its header \
             must say, in capitals, that it is for LOCAL databases only and that it refuses \
             to run anywhere else (audit A-001)"
        );
        let flag = flag.unwrap_or_else(|| {
            panic!(
                "scripts/{name} seeds a credential published in this repository but never \
                 checks `\\if :{{?i_am_local_dev}}`: it must refuse to run unless the operator \
                 confirms the target is local (audit A-001)"
            )
        });
        assert!(
            flag < first_write,
            "scripts/{name}: the -v i_am_local_dev check must come before the first write"
        );
        let (at, pattern) = name_pattern.unwrap_or_else(|| {
            panic!(
                "scripts/{name} seeds a credential published in this repository but never \
                 checks `current_database() ~ '...'`: it must refuse to run unless the \
                 database is named like a local one (audit A-001)"
            )
        });
        assert!(
            at < first_write,
            "scripts/{name}: the database-name check must come before the first write"
        );
        // Postgres `~` and the regex crate agree on a pattern this simple.
        let pattern = regex::Regex::new(&pattern).expect("the name check is a valid regex");
        for deployed in [
            "aegis",
            "aegis_prod",
            "aegis_production",
            "postgres",
            "prod_aegis_test",
        ] {
            assert!(
                !pattern.is_match(deployed),
                "scripts/{name}'s name check admits `{deployed}`, a name a deployed database \
                 has or could have (docs/runbooks/deploy.md names production `aegis`)"
            );
        }
        for local in [
            "aegis_dev",
            "aegis_local",
            "aegis_e2e",
            "aegis_test",
            "aegis_test_wg",
        ] {
            assert!(
                pattern.is_match(local),
                "scripts/{name}'s name check refuses `{local}`, a local dev/test database"
            );
        }
        checked.push(name);
    }
    assert!(
        pending_but_guarded.is_empty(),
        "{pending_but_guarded:?} now carry their local-only guards: remove them from \
         A001_GUARD_PENDING_IN_ANOTHER_TRACK so this check covers them"
    );
    assert!(
        checked.iter().any(|name| name == "dev-demo-accounts.sql"),
        "scripts/dev-demo-accounts.sql carries a published password and must be covered \
         here; checked: {checked:?}"
    );
}
