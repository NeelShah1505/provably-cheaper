//! Regression tests for the Critical and High findings in `docs/audit.md`, against a real
//! database. Each test names the finding it pins down.
//!
//! Skipped without `AEGIS_TEST_DATABASE_URL` — run `scripts/test-integration.sh`.

mod common;

use aegis_gateway::billing::features::PlanTier;
use aegis_gateway::config::{Config, Environment};
use aegis_gateway::routes::management;
use aegis_gateway::{build_router, AppState};
use axum::extract::{Json, Path, Query, State};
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
    org_with_byok_provider_endpoint(pool, state, label, "openai", base_url).await
}

/// [`org_with_byok_endpoint`] for any provider's adapter.
async fn org_with_byok_provider_endpoint(
    pool: &PgPool,
    state: &AppState,
    label: &str,
    provider: &str,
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
        provider,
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

/// Send one streaming request to `path`, read its first body frame, then drop the body —
/// what an IDE or agent client cancelling an answer partway does. GPT-6 Astra, so that even
/// this short prompt projects a reservation above zero.
async fn stream_and_disconnect(state: &AppState, key: &str, path: &str) -> StatusCode {
    use futures::StreamExt;
    let body = if path == "/v1/messages" {
        serde_json::json!({
            "model": "openai/gpt-6-astra",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "Write a long story about a lighthouse."}],
            "stream": true
        })
    } else {
        serde_json::json!({
            "model": "openai/gpt-6-astra",
            "messages": [{"role": "user", "content": "Write a long story about a lighthouse."}],
            "stream": true
        })
    };
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .header("x-aegis-routing-hint", "passthrough")
        .body(axum::body::Body::from(body.to_string()))
        .expect("request builds");
    let response = build_router(state.clone())
        .oneshot(request)
        .await
        .expect("the router always answers");
    let status = response.status();
    let mut frames = response.into_body().into_data_stream();
    let first = frames.next().await.expect("a first frame").expect("frame");
    assert!(!first.is_empty());
    drop(frames);
    status
}

/// Integration review (release 2): usage was recorded by code after the upstream loop
/// inside the response body's generator, so a client that disconnected mid-stream — hyper
/// drops the body — produced no usage event at all. The provider billed the tokens, Aegis
/// recorded $0, and the budget reservation leaked. The request is now metered when the body
/// is dropped: its prompt and the output delivered, flagged as an estimate.
#[tokio::test]
async fn a_stream_the_client_abandons_midway_is_still_metered() {
    let Some(pool) = common::test_pool().await else {
        return skip("a_stream_the_client_abandons_midway_is_still_metered");
    };
    for path in ["/v1/chat/completions", "/v1/messages"] {
        // One word at once, the next after 400 ms, then the usage chunk: the client leaves
        // in between.
        let (base_url, _) = fake_upstream(vec![Reply {
            words: vec!["Once ", "upon ", "a ", "time"],
            gap: Duration::from_millis(400),
            stall: false,
        }])
        .await;
        let state = streaming_state(pool.clone(), |_| {});
        let (fixture, key) =
            org_with_byok_endpoint(&pool, &state, "abandoned-stream", &base_url).await;

        let status = stream_and_disconnect(&state, &key, path).await;
        assert_eq!(status, StatusCode::OK, "{path}");

        let mut events = Vec::new();
        for _ in 0..30 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            events = pq_usage_events(&state).await;
            if !events.is_empty() {
                break;
            }
        }
        assert_eq!(
            events.len(),
            1,
            "{path}: the abandoned stream is metered once"
        );
        let event = &events[0];
        assert_eq!(
            event.error_type.as_deref(),
            Some(aegis_gateway::routes::stream_meter::CLIENT_DISCONNECTED),
            "{path}"
        );
        assert!(
            event.tokens_estimated,
            "{path}: no usage chunk arrived, so it is an estimate"
        );
        assert!(event.input_tokens > 0, "{path}: the prompt is billed");
        assert!(event.actual_cost_mc > 0, "{path}: billed, not $0");
        // The reservation was committed into the event: the key's spend counter holds the
        // metered cost. Leaked, it would hold the projection (16,384 output tokens of
        // GPT-6 Astra, about $0.82), and reconciliation would never correct it.
        let spend: i64 = state
            .store
            .get(&aegis_gateway::metering::usage::key_spend_key(
                event.api_key_id.expect("an API key request"),
                chrono::Utc::now(),
            ))
            .await
            .unwrap()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        assert_eq!(
            spend, event.actual_cost_mc,
            "{path}: the reservation is committed into the event, not leaked"
        );
        // Nothing more arrives later: metered exactly once.
        tokio::time::sleep(Duration::from_millis(1_200)).await;
        assert_eq!(pq_usage_events(&state).await.len(), 1, "{path}");
        cleanup(&pool, &fixture).await;
    }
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
    for covered in ["dev-demo-accounts.sql", "seed.sql"] {
        assert!(
            checked.iter().any(|name| name == covered),
            "scripts/{covered} carries a published credential and must be covered here; \
             checked: {checked:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------
// PQ: the 2026-10-25 pricing audit (docs/pricing/2026-10-25-audit.md)
//
// What production bills must equal what OpenAI, Anthropic and Google bill. These pin the
// corrective migration against the live catalogue's state, and the request path end to
// end — an API key from the database, a BYOK credential whose base URL is a loopback
// fake OpenAI, the real adapter and the full router — against the official sheet.
// ---------------------------------------------------------------------------------------

const PQ_OFFICIAL: &str = include_str!("../../../docs/pricing/official-prices-2026-10-25.json");
const PQ_MIGRATION_0028: &str =
    include_str!("../migrations/0028_correct_provider_prices_2026_10_25.sql");

fn pq_official_models() -> Vec<serde_json::Value> {
    let sheet: serde_json::Value = serde_json::from_str(PQ_OFFICIAL).expect("sheet parses");
    sheet["models"].as_array().expect("models").clone()
}

/// Basis points of `input` a published cache price is; `None` bills at the input rate.
fn pq_bp(price: &serde_json::Value, input: i64) -> i32 {
    price
        .as_i64()
        .map(|p| (p * 10_000 / input) as i32)
        .unwrap_or(10_000)
}

/// The current `model_pricing` row for `model_id`, as the loader reads it.
async fn pq_current_row(
    executor: impl sqlx::PgExecutor<'_>,
    model_id: &str,
) -> Option<repo::PricingRow> {
    sqlx::query_as::<_, repo::PricingRow>(
        "SELECT model_id, provider, display_name, tier, input_cost_per_mtok_mc,
                output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
                supports_chat, is_active, source, cache_read_bp, cache_write_bp,
                long_context_threshold_tokens, long_context_input_per_mtok_mc,
                long_context_output_per_mtok_mc
         FROM model_pricing WHERE model_id = $1 AND effective_to IS NULL",
    )
    .bind(model_id)
    .fetch_optional(executor)
    .await
    .expect("query")
}

fn pq_assert_row_is_official(row: &repo::PricingRow, model: &serde_json::Value) {
    let id = model["id"].as_str().unwrap();
    let input = model["input"].as_i64().unwrap();
    assert_eq!(row.input_cost_per_mtok_mc, input, "{id}: input");
    assert_eq!(
        row.output_cost_per_mtok_mc,
        model["output"].as_i64().unwrap(),
        "{id}: output"
    );
    assert_eq!(
        row.cache_read_bp,
        pq_bp(&model["cached_input"], input),
        "{id}: cache read"
    );
    assert_eq!(
        row.cache_write_bp,
        pq_bp(&model["cache_write"], input),
        "{id}: cache write"
    );
    assert_eq!(
        row.context_window as i64,
        model["context_window"].as_i64().unwrap(),
        "{id}: context"
    );
    assert_eq!(row.tier, model["tier"].as_str().unwrap(), "{id}: tier");
    assert_eq!(
        row.display_name,
        model["display_name"].as_str().unwrap(),
        "{id}: name"
    );
    let long = &model["long_context"];
    assert_eq!(
        row.long_context_threshold_tokens,
        long["over_tokens"].as_i64(),
        "{id}: long-context threshold"
    );
    assert_eq!(
        row.long_context_input_per_mtok_mc,
        long["input"].as_i64(),
        "{id}"
    );
    assert_eq!(
        row.long_context_output_per_mtok_mc,
        long["output"].as_i64(),
        "{id}"
    );
    assert!(row.source.contains("2026-10-25"), "{id}: {}", row.source);
    if !model["in_catalogue"].as_bool().unwrap() {
        assert!(!row.is_active, "{id} is retired at its provider");
    }
}

#[tokio::test]
async fn pq001_after_migration_0028_every_official_model_carries_its_official_price() {
    let Some(pool) = common::test_pool().await else {
        return skip("pq001_after_migration_0028_every_official_model_carries_its_official_price");
    };
    for model in pq_official_models() {
        let id = model["id"].as_str().unwrap();
        let row = pq_current_row(&pool, id)
            .await
            .unwrap_or_else(|| panic!("{id} has no current row after migration 0028"));
        pq_assert_row_is_official(&row, &model);
    }
    // Every id retired at its provider is inactive.
    for retired in aegis_gateway::metering::pricing::RETIRED_MODEL_IDS {
        if let Some(row) = pq_current_row(&pool, retired).await {
            assert!(!row.is_active, "{retired} is retired but active");
        }
    }
}

/// A transaction for replaying migration 0028 on simulated production rows, rolled back
/// by the caller. The tests that do this run in parallel and rewrite the same rows, so
/// each holds a transaction-scoped advisory lock: without it, two replays deadlock on the
/// current-row unique index.
async fn pq_migration_tx(pool: &PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('pq001-migration-0028-replay'))")
        .execute(&mut *tx)
        .await
        .expect("advisory lock");
    tx
}

/// The replays' lock, held by a test that commits rows to `model_pricing` (a probe row,
/// the credential test's discovered rows) from before its first write until after its
/// cleanup. Hold the returned transaction for that long; dropping it releases the lock.
///
/// A replay counts and fingerprints the whole current catalogue inside one READ
/// COMMITTED transaction, so a row another test committed between two of its reads —
/// pq015's discovered row, pq003's probe — failed "migration 0028 is idempotent" at random
/// (3 runs in 10, fix round 2 review). REPEATABLE READ in the replay is no cure: its
/// snapshot is taken by the statement that waits for this lock, so a writer that held the
/// lock would leave rows the replay's UPDATEs could fail to serialise against.
async fn pq_catalogue_write_lock(pool: &PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    pq_migration_tx(pool).await
}

/// Put a live-catalogue row in place of whatever current row `model_id` has, as model
/// discovery or migrations 0022/0023 left it in production.
async fn pq_insert_live_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    model_id: &str,
    provider: &str,
    input: i64,
    output: i64,
    active: bool,
    source: &str,
) {
    sqlx::query(
        "UPDATE model_pricing SET effective_to = NOW()
         WHERE model_id = $1 AND effective_to IS NULL",
    )
    .bind(model_id)
    .execute(&mut **tx)
    .await
    .expect("close the current row");
    sqlx::query(
        "INSERT INTO model_pricing
            (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
             output_cost_per_mtok_mc, context_window, is_active, source)
         VALUES ($1, $2, 'stale', 'cheap', $3, $4, 128000, $5, $6)",
    )
    .bind(model_id)
    .bind(provider)
    .bind(input)
    .bind(output)
    .bind(active)
    .bind(source)
    .execute(&mut **tx)
    .await
    .expect("live row");
}

#[tokio::test]
async fn pq001_migration_0028_corrects_the_live_catalogue_and_is_safe_to_rerun() {
    let Some(pool) = common::test_pool().await else {
        return skip("pq001_migration_0028_corrects_the_live_catalogue_and_is_safe_to_rerun");
    };
    // Everything below runs in one transaction that is rolled back: the shared test
    // database ends exactly as it started.
    let mut tx = pq_migration_tx(&pool).await;

    // The live catalogue's state on 2026-10-25 (docs/qa/2026-10-25-live): GPT-6 Astra
    // discovered at a placeholder price and name, a bare-name duplicate row at a stale
    // price, gpt-4-turbo and a floating Gemini alias still offered.
    sqlx::query(
        "UPDATE model_pricing
         SET input_cost_per_mtok_mc = 1250000, output_cost_per_mtok_mc = 10000000,
             context_window = 400000, display_name = 'OPENAI (gpt-6-astra)',
             cache_read_bp = 10000, cache_write_bp = 10000,
             long_context_threshold_tokens = NULL, long_context_input_per_mtok_mc = NULL,
             long_context_output_per_mtok_mc = NULL,
             source = 'Discovered via live openai /models endpoint 2026-10-24 — UNVERIFIED'
         WHERE model_id = 'openai/gpt-6-astra' AND effective_to IS NULL",
    )
    .execute(&mut *tx)
    .await
    .expect("stale astra");
    sqlx::query(
        "UPDATE model_pricing SET is_active = true
         WHERE model_id = 'openai/gpt-4-turbo' AND effective_to IS NULL",
    )
    .execute(&mut *tx)
    .await
    .expect("revive gpt-4-turbo");
    for (model_id, provider, input, output) in [
        ("gpt-4o-mini", "openai", 150_000_i64, 600_000_i64),
        ("google/gemini-flash-latest", "google", 100_000, 400_000),
    ] {
        pq_insert_live_row(
            &mut tx,
            model_id,
            provider,
            input + 1,
            output,
            true,
            "stale",
        )
        .await;
    }
    // Rows model discovery and 0022/0023 left in production that no exact sheet id names
    // (2026-10-25 review): dated snapshots, which `resolve()` matches before the dateless
    // model, and variants, previews, non-chat models and floating names 0023 priced by
    // pattern. Plus rows the migration must leave alone: an aggregator's copy of a
    // direct id, and another provider's model.
    let discovered = "Discovered via live /models endpoint 2026-10-24 — UNVERIFIED";
    for (model_id, provider, input, output, source) in [
        (
            "openai/gpt-5.4-mini-2026-03-17",
            "openai",
            400_000_i64,
            1_600_000_i64,
            discovered,
        ),
        (
            "anthropic/claude-haiku-4-5-20251001",
            "anthropic",
            800_000,
            4_000_000,
            discovered,
        ),
        (
            "anthropic/claude-opus-4-5@20251101",
            "anthropic",
            5_000_000,
            25_000_000,
            discovered,
        ),
        (
            "openai/o4-mini-2025-04-16",
            "openai",
            400_000,
            1_600_000,
            discovered,
        ),
        (
            "google/gemini-3.1-pro-preview-customtools",
            "google",
            1_250_000,
            10_000_000,
            discovered,
        ),
        (
            "google/gemini-pro-latest",
            "google",
            1_250_000,
            10_000_000,
            discovered,
        ),
        (
            "gemini-flash-latest",
            "google",
            100_000,
            400_000,
            discovered,
        ),
        (
            "google/gemini-flash-lite-latest",
            "google",
            100_000,
            400_000,
            discovered,
        ),
        (
            "google/gemma-4-31b-it",
            "google",
            2_500_000,
            10_000_000,
            discovered,
        ),
        ("google/lyria-3-preview", "google", 1_500_000, 0, discovered),
        (
            "openai/chat-latest",
            "openai",
            2_500_000,
            10_000_000,
            "operator — 2026-09-01",
        ),
        (
            "openrouter/openai/gpt-4-turbo",
            "openrouter",
            2_500_000,
            10_000_000,
            discovered,
        ),
        ("zai/pq001-probe", "zai", 1_000_000, 2_000_000, discovered),
    ] {
        pq_insert_live_row(&mut tx, model_id, provider, input, output, true, source).await;
    }
    sqlx::query(
        "UPDATE model_pricing SET supports_chat = false
         WHERE model_id = 'google/lyria-3-preview' AND effective_to IS NULL",
    )
    .execute(&mut *tx)
    .await
    .expect("lyria is not a chat model");
    let rows_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_pricing")
        .fetch_one(&mut *tx)
        .await
        .unwrap();

    sqlx::raw_sql(PQ_MIGRATION_0028)
        .execute(&mut *tx)
        .await
        .expect("migration 0028 runs");

    let models = pq_official_models();
    let official = |id: &str| models.iter().find(|m| m["id"] == id).unwrap().clone();
    let astra = pq_current_row(&mut *tx, "openai/gpt-6-astra")
        .await
        .unwrap();
    pq_assert_row_is_official(&astra, &official("openai/gpt-6-astra"));
    let superseded: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM model_pricing
         WHERE model_id = 'openai/gpt-6-astra' AND effective_to IS NOT NULL
           AND input_cost_per_mtok_mc = 1250000",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        superseded, 1,
        "the price production billed with is closed, not overwritten"
    );
    // The bare-name row is corrected too, under its own id.
    let bare = pq_current_row(&mut *tx, "gpt-4o-mini").await.unwrap();
    assert_eq!(
        (bare.input_cost_per_mtok_mc, bare.output_cost_per_mtok_mc),
        (150_000, 600_000)
    );
    assert_eq!(bare.display_name, "GPT-4o mini (deprecated)");
    for retired in ["openai/gpt-4-turbo", "google/gemini-flash-latest"] {
        assert!(
            !pq_current_row(&mut *tx, retired).await.unwrap().is_active,
            "{retired} must no longer be offered"
        );
    }
    // A dated snapshot is re-priced as its model, whichever date spelling it carries.
    for (snapshot, model, active) in [
        (
            "openai/gpt-5.4-mini-2026-03-17",
            "openai/gpt-5.4-mini",
            true,
        ),
        (
            "anthropic/claude-haiku-4-5-20251001",
            "anthropic/claude-haiku-4-5",
            true,
        ),
        (
            "anthropic/claude-opus-4-5@20251101",
            "anthropic/claude-opus-4-5",
            true,
        ),
        ("openai/o4-mini-2025-04-16", "openai/o4-mini", false),
    ] {
        let row = pq_current_row(&mut *tx, snapshot).await.unwrap();
        let sheet = official(model);
        assert_eq!(
            (
                row.input_cost_per_mtok_mc,
                row.output_cost_per_mtok_mc,
                row.cache_read_bp,
                row.cache_write_bp,
                row.context_window as i64,
            ),
            (
                sheet["input"].as_i64().unwrap(),
                sheet["output"].as_i64().unwrap(),
                pq_bp(&sheet["cached_input"], sheet["input"].as_i64().unwrap()),
                pq_bp(&sheet["cache_write"], sheet["input"].as_i64().unwrap()),
                sheet["context_window"].as_i64().unwrap(),
            ),
            "{snapshot} bills as {model}"
        );
        assert_eq!(row.is_active, active, "{snapshot}");
        assert!(
            row.display_name.contains("(snapshot "),
            "{}",
            row.display_name
        );
    }
    // The price aliases bill as their target in both spellings, and are never offered.
    for (alias, target) in [
        ("google/gemini-pro-latest", "google/gemini-3.1-pro-preview"),
        ("gemini-flash-latest", "google/gemini-3.6-flash"),
        (
            "google/gemini-flash-lite-latest",
            "google/gemini-3.5-flash-lite",
        ),
        ("google/gemini-3.5-flash", "google/gemini-3.6-flash"),
    ] {
        let row = pq_current_row(&mut *tx, alias)
            .await
            .unwrap_or_else(|| panic!("{alias} has a row"));
        let sheet = official(target);
        assert_eq!(
            (
                row.input_cost_per_mtok_mc,
                row.output_cost_per_mtok_mc,
                row.long_context_threshold_tokens
            ),
            (
                sheet["input"].as_i64().unwrap(),
                sheet["output"].as_i64().unwrap(),
                sheet["long_context"]["over_tokens"].as_i64()
            ),
            "{alias} bills as {target}"
        );
        assert!(!row.is_active, "{alias} is never offered");
    }
    // Everything else of the three providers is unverified: inactive, never deleted, its
    // stored price kept for a human to correct. Whatever the row's source said.
    for residue in [
        "google/gemini-3.1-pro-preview-customtools",
        "google/gemma-4-31b-it",
        "google/lyria-3-preview",
        "openai/chat-latest",
    ] {
        let row = pq_current_row(&mut *tx, residue).await.unwrap();
        assert!(!row.is_active, "{residue} must not be offered or routed");
    }
    // Other providers' rows and aggregator rows are not this migration's business.
    for (untouched, input) in [
        ("openrouter/openai/gpt-4-turbo", 2_500_000),
        ("zai/pq001-probe", 1_000_000),
    ] {
        let row = pq_current_row(&mut *tx, untouched).await.unwrap();
        assert!(row.is_active, "{untouched}");
        assert_eq!(
            row.input_cost_per_mtok_mc, input,
            "{untouched} keeps its price"
        );
    }
    // No current row of the three providers is active unless it carries a sheet price.
    let unverified_active: Vec<String> = sqlx::query_scalar(
        "SELECT model_id FROM model_pricing
         WHERE effective_to IS NULL AND is_active
           AND provider IN ('openai', 'anthropic', 'google')
           AND source NOT LIKE '%verified 2026-10-25%'",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert!(unverified_active.is_empty(), "{unverified_active:?}");
    let rows_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_pricing")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert!(
        rows_after > rows_before,
        "the migration only ever adds rows"
    );

    // A second run changes nothing. (Its temp tables are dropped at commit; inside this
    // one transaction they are dropped by hand first.)
    sqlx::raw_sql(
        "DROP TABLE official_prices_0028, price_aliases_0028, alias_targets_0028, retired_0028,
                    price_targets_0028, superseded_0028, grok_thresholds_0028",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    let fingerprint = "SELECT COUNT(*)::TEXT || ':' || COALESCE(SUM(id), 0)::TEXT || ':' ||
                              COALESCE(SUM(CASE WHEN is_active THEN 1 ELSE 0 END), 0)::TEXT
                       FROM model_pricing WHERE effective_to IS NULL";
    let before_rerun: String = sqlx::query_scalar(fingerprint)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(PQ_MIGRATION_0028)
        .execute(&mut *tx)
        .await
        .expect("a second run succeeds");
    let after_rerun: String = sqlx::query_scalar(fingerprint)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(before_rerun, after_rerun, "migration 0028 is idempotent");
    let rows_after_rerun: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_pricing")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(rows_after_rerun, rows_after);

    tx.rollback().await.expect("rollback");
}

#[tokio::test]
async fn pq001_after_migration_0028_every_provider_row_bills_its_sheet_price_or_is_inactive() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "pq001_after_migration_0028_every_provider_row_bills_its_sheet_price_or_is_inactive",
        );
    };
    let mut tx = pq_migration_tx(&pool).await;

    // The rows the public GET /api/v1/models of the production deployment still billed
    // wrongly on 2026-10-25 14:10 IST, after migration 0026 and the Gemini-only price
    // correction had run (lead's brief for the pricing fix round), as discovery and
    // 0022/0023 wrote them: (id, provider, input, output, tier, chat). Ids the brief names
    // by family only (the antigravity, deep-research, robotics and computer-use previews,
    // the TTS, Lyria and native-audio rows) are represented by one row each.
    let discovered = "Discovered via live /models endpoint 2026-10-24 — UNVERIFIED";
    let production: &[(&str, &str, i64, i64, &str, bool)] = &[
        (
            "google/gemini-3.1-pro-preview-customtools",
            "google",
            1_250_000,
            10_000_000,
            "premium",
            true,
        ),
        (
            "google/gemini-3.1-flash-lite-preview",
            "google",
            100_000,
            400_000,
            "cheap",
            true,
        ),
        (
            "google/gemini-flash-lite-latest",
            "google",
            100_000,
            400_000,
            "cheap",
            true,
        ),
        (
            "gemini-flash-lite-latest",
            "google",
            100_000,
            400_000,
            "cheap",
            true,
        ),
        (
            "google/gemini-omni-1.1-flash",
            "google",
            100_000,
            400_000,
            "cheap",
            true,
        ),
        (
            "google/gemini-omni-flash-preview",
            "google",
            100_000,
            400_000,
            "cheap",
            true,
        ),
        (
            "google/gemini-nano-banana-2.1",
            "google",
            100_000,
            400_000,
            "cheap",
            true,
        ),
        (
            "google/nano-banana-pro-preview",
            "google",
            100_000,
            400_000,
            "cheap",
            true,
        ),
        (
            "google/gemma-4-26b-a4b-it",
            "google",
            2_500_000,
            10_000_000,
            "frontier",
            true,
        ),
        (
            "google/gemma-4-31b-it",
            "google",
            2_500_000,
            10_000_000,
            "frontier",
            true,
        ),
        (
            "google/gemini-4-argon",
            "google",
            2_500_000,
            10_000_000,
            "frontier",
            true,
        ),
        (
            "google/antigravity-preview-10-2026",
            "google",
            2_500_000,
            10_000_000,
            "frontier",
            true,
        ),
        (
            "google/deep-research-pro-preview-12-2025",
            "google",
            2_500_000,
            10_000_000,
            "frontier",
            true,
        ),
        (
            "google/gemini-robotics-er-1.5-preview",
            "google",
            2_500_000,
            10_000_000,
            "frontier",
            true,
        ),
        (
            "google/gemini-2.5-computer-use-preview-10-2025",
            "google",
            2_500_000,
            10_000_000,
            "frontier",
            true,
        ),
        (
            "google/lyria-realtime-exp",
            "google",
            1_500_000,
            0,
            "mid",
            false,
        ),
        (
            "google/gemini-3.6-flash-preview-tts",
            "google",
            1_500_000,
            0,
            "mid",
            false,
        ),
        (
            "google/gemini-3.6-flash-native-audio-preview",
            "google",
            1_500_000,
            0,
            "mid",
            false,
        ),
        (
            "openai/gpt-4",
            "openai",
            2_500_000,
            10_000_000,
            "frontier",
            true,
        ),
        (
            "openai/chat-latest",
            "openai",
            2_500_000,
            10_000_000,
            "frontier",
            true,
        ),
        (
            "openai/gpt-3.5-turbo",
            "openai",
            150_000,
            600_000,
            "cheap",
            true,
        ),
        (
            "openai/gpt-3.5-turbo-16k",
            "openai",
            150_000,
            600_000,
            "cheap",
            true,
        ),
        (
            "openai/gpt-3.5-turbo-instruct",
            "openai",
            150_000,
            600_000,
            "cheap",
            true,
        ),
        (
            "openai/babbage-002",
            "openai",
            20_000,
            20_000,
            "cheap",
            false,
        ),
        (
            "openai/davinci-002",
            "openai",
            20_000,
            20_000,
            "cheap",
            false,
        ),
        (
            "openai/gpt-4.1",
            "openai",
            2_500_000,
            10_000_000,
            "premium",
            true,
        ),
        (
            "openai/gpt-4.1-nano",
            "openai",
            150_000,
            600_000,
            "cheap",
            true,
        ),
        (
            "openai/gpt-5-nano-2025-08-07",
            "openai",
            150_000,
            600_000,
            "cheap",
            true,
        ),
        (
            "anthropic/claude-haiku-4-5-20251001",
            "anthropic",
            800_000,
            4_000_000,
            "cheap",
            true,
        ),
        (
            "anthropic/claude-fable-5",
            "anthropic",
            5_000_000,
            25_000_000,
            "frontier",
            true,
        ),
        (
            "anthropic/claude-fable-5-1",
            "anthropic",
            5_000_000,
            25_000_000,
            "frontier",
            true,
        ),
        (
            "anthropic/claude-haiku-5-5",
            "anthropic",
            800_000,
            4_000_000,
            "cheap",
            true,
        ),
        (
            "anthropic/claude-opus-5-5",
            "anthropic",
            5_000_000,
            25_000_000,
            "frontier",
            true,
        ),
        (
            "anthropic/claude-sonnet-5",
            "anthropic",
            3_000_000,
            15_000_000,
            "premium",
            true,
        ),
        (
            "anthropic/claude-sonnet-5-5",
            "anthropic",
            3_000_000,
            15_000_000,
            "premium",
            true,
        ),
        (
            "claude-sonnet-5-5",
            "anthropic",
            3_000_000,
            15_000_000,
            "premium",
            true,
        ),
    ];
    for &(model_id, provider, input, output, tier, chat) in production {
        pq_insert_live_row(&mut tx, model_id, provider, input, output, true, discovered).await;
        sqlx::query(
            "UPDATE model_pricing SET tier = $2, supports_chat = $3
             WHERE model_id = $1 AND effective_to IS NULL",
        )
        .bind(model_id)
        .bind(tier)
        .bind(chat)
        .execute(&mut *tx)
        .await
        .expect("tier and chat flag");
    }
    // A row the Gemini-only correction already re-priced, at the right price, but with
    // no cache discount (the column default): Google bills cache reads at 10% of input.
    sqlx::query(
        "UPDATE model_pricing SET cache_read_bp = 10000,
             source = 'https://ai.google.dev/gemini-api/docs/pricing (2026-10-22), verified 2026-10-25; migration 0027'
         WHERE model_id = 'google/gemini-3.8-flash' AND effective_to IS NULL",
    )
    .execute(&mut *tx)
    .await
    .expect("gemini-only correction");

    sqlx::raw_sql(PQ_MIGRATION_0028)
        .execute(&mut *tx)
        .await
        .expect("migration 0028 runs");

    // The sheet row that prices a stored id: its own, its provider-qualified spelling, or
    // the model a dated snapshot belongs to.
    let models = pq_official_models();
    let sheet_row = |row: &repo::PricingRow| {
        let qualified = if row.model_id.contains('/') {
            row.model_id.clone()
        } else {
            format!("{}/{}", row.provider, row.model_id)
        };
        let base = aegis_gateway::metering::pricing::snapshot_base(&qualified)
            .unwrap_or(&qualified)
            .to_string();
        models
            .iter()
            .find(|m| m["id"] == qualified.as_str() || m["id"] == base.as_str())
            .cloned()
    };
    let current: Vec<repo::PricingRow> = sqlx::query_as::<_, repo::PricingRow>(
        "SELECT model_id, provider, display_name, tier, input_cost_per_mtok_mc,
                output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
                supports_chat, is_active, source, cache_read_bp, cache_write_bp,
                long_context_threshold_tokens, long_context_input_per_mtok_mc,
                long_context_output_per_mtok_mc
         FROM model_pricing
         WHERE effective_to IS NULL AND provider IN ('openai', 'anthropic', 'google')",
    )
    .fetch_all(&mut *tx)
    .await
    .expect("current rows");
    assert!(current.len() > production.len());

    for row in &current {
        let id = &row.model_id;
        if !row.is_active {
            // Inactive: never offered or routed. Still priced, so it must not be $0 for
            // a chat model somebody names explicitly.
            continue;
        }
        let sheet = sheet_row(row).unwrap_or_else(|| {
            panic!("{id} is active, but no official price applies to it: {row:?}")
        });
        let input = sheet["input"].as_i64().unwrap();
        assert_eq!(
            (
                row.input_cost_per_mtok_mc,
                row.output_cost_per_mtok_mc,
                row.cache_read_bp,
                row.cache_write_bp,
                row.long_context_threshold_tokens,
                row.long_context_input_per_mtok_mc,
                row.long_context_output_per_mtok_mc,
            ),
            (
                input,
                sheet["output"].as_i64().unwrap(),
                pq_bp(&sheet["cached_input"], input),
                pq_bp(&sheet["cache_write"], input),
                sheet["long_context"]["over_tokens"].as_i64(),
                sheet["long_context"]["input"].as_i64(),
                sheet["long_context"]["output"].as_i64(),
            ),
            "{id} bills its official price"
        );
        assert_eq!(
            row.supports_chat,
            sheet["chat"].as_bool().unwrap_or(true),
            "{id}: only the embedding models on the sheet are active non-chat rows"
        );
        assert!(sheet["in_catalogue"].as_bool().unwrap(), "{id} is retired");
    }

    // Each production row the brief names, explicitly.
    let row = |rows: &[repo::PricingRow], id: &str| {
        rows.iter()
            .find(|r| r.model_id == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} has a current row"))
    };
    let prices = |r: &repo::PricingRow| (r.input_cost_per_mtok_mc, r.output_cost_per_mtok_mc);
    for (id, official) in [
        ("google/gemini-4-argon", (2_000_000, 10_000_000)),
        ("openai/gpt-4.1", (2_000_000, 8_000_000)),
        ("openai/gpt-5-nano-2025-08-07", (50_000, 400_000)),
        (
            "anthropic/claude-haiku-4-5-20251001",
            (1_000_000, 5_000_000),
        ),
        ("anthropic/claude-fable-5", (10_000_000, 50_000_000)),
        ("anthropic/claude-fable-5-1", (10_000_000, 50_000_000)),
        ("anthropic/claude-haiku-5-5", (100_000, 500_000)),
        ("anthropic/claude-opus-5-5", (4_000_000, 20_000_000)),
        ("anthropic/claude-sonnet-5", (2_000_000, 10_000_000)),
        ("anthropic/claude-sonnet-5-5", (2_000_000, 10_000_000)),
        ("claude-sonnet-5-5", (2_000_000, 10_000_000)),
    ] {
        let current = row(&current, id);
        assert!(current.is_active, "{id}");
        assert_eq!(prices(&current), official, "{id}");
    }
    let haiku = row(&current, "anthropic/claude-haiku-5-5");
    assert_eq!(
        (
            haiku.long_context_threshold_tokens,
            haiku.long_context_input_per_mtok_mc,
            haiku.long_context_output_per_mtok_mc
        ),
        (Some(100_000), Some(500_000), Some(2_500_000)),
        "Haiku 5.5 bills $0.50/$2.50 over 100K"
    );
    assert_eq!(
        row(&current, "google/gemini-3.8-flash").cache_read_bp,
        1_000,
        "Google cache reads at 10% of input"
    );
    // Floating names bill as their target in both spellings, and are never offered.
    for alias in [
        "google/gemini-flash-lite-latest",
        "gemini-flash-lite-latest",
    ] {
        let alias = row(&current, alias);
        assert!(!alias.is_active);
        assert_eq!(
            prices(&alias),
            (300_000, 2_500_000),
            "priced as 3.5 Flash-Lite"
        );
    }
    // Retired at the provider, or with no verified price: inactive, kept, never deleted.
    for &(id, _, input, output, _, _) in production {
        let current = row(&current, id);
        if !current.is_active {
            assert!(
                sheet_row(&current).is_some()
                    || aegis_gateway::metering::pricing::is_price_alias(id)
                    || (
                        current.input_cost_per_mtok_mc,
                        current.output_cost_per_mtok_mc
                    ) == (input, output),
                "{id}: an unverified row keeps its stored price for a human to correct"
            );
        }
    }
    for inactive in [
        "google/gemini-3.1-pro-preview-customtools",
        "google/gemini-3.1-flash-lite-preview",
        "google/gemini-omni-1.1-flash",
        "google/gemini-nano-banana-2.1",
        "google/gemma-4-31b-it",
        "google/antigravity-preview-10-2026",
        "google/lyria-realtime-exp",
        "google/gemini-3.6-flash-preview-tts",
        "openai/gpt-4",
        "openai/chat-latest",
        "openai/gpt-3.5-turbo-16k",
        "openai/babbage-002",
        "openai/gpt-4.1-nano",
    ] {
        assert!(!row(&current, inactive).is_active, "{inactive}");
    }

    tx.rollback().await.expect("rollback");
}

#[tokio::test]
async fn pq003_a_model_deactivated_in_the_database_still_prices_after_a_refresh() {
    let Some((state, pool)) = setup().await else {
        return skip("pq003_a_model_deactivated_in_the_database_still_prices_after_a_refresh");
    };
    // A model an operator deactivated. `load_pricing` used to skip it, so it vanished
    // from the table and an explicit request for it was passed through unpriced and
    // metered at $0 while the provider billed it.
    let catalogue_lock = pq_catalogue_write_lock(&pool).await;
    let model_id = format!("openai/pq003-probe-{}", uuid::Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO model_pricing
            (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
             output_cost_per_mtok_mc, context_window, is_active, source)
         VALUES ($1, 'openai', 'probe', 'mid', 2000000, 8000000, 128000, false,
                 'pq003 probe — verified 2026-10-25')",
    )
    .bind(&model_id)
    .execute(&pool)
    .await
    .expect("probe row");

    aegis_gateway::workers::pricing_refresh::refresh_once(&state)
        .await
        .expect("refresh");
    let pricing = state.pricing();
    let usage = aegis_gateway::types::TokenUsage {
        input_tokens: 1_000,
        output_tokens: 500,
        ..Default::default()
    };
    assert_eq!(
        pricing.cost_of(&model_id, &usage).map(|c| c.as_i64()),
        Some(6_000),
        "a deactivated model is still priced: 1,000 x $2 + 500 x $8 per Mtok"
    );
    assert!(
        !pricing.all().any(|m| m.model_id == model_id),
        "but it is never routed to or listed"
    );

    let _ = sqlx::query("DELETE FROM model_pricing WHERE model_id = $1")
        .bind(&model_id)
        .execute(&pool)
        .await;
    drop(catalogue_lock);
}

#[tokio::test]
async fn pq012_the_openrouter_reference_never_reaches_a_billed_price() {
    let Some((state, pool)) = setup().await else {
        return skip("pq012_the_openrouter_reference_never_reaches_a_billed_price");
    };
    // OpenRouter reports its own price for the same model id. Refreshing that reference
    // and then the billing table must leave the direct-provider price alone.
    let row = aegis_gateway::metering::openrouter_reference::OpenRouterPricingRow {
        model_id: "openai/gpt-6-astra".into(),
        display_name: "reseller".into(),
        context_length: Some(1),
        input_per_mtok_mc: Some(1),
        output_per_mtok_mc: Some(1),
        cache_read_per_mtok_mc: Some(0),
        cache_write_per_mtok_mc: Some(0),
        raw: serde_json::json!({}),
    };
    repo::replace_openrouter_pricing_reference(&pool, &[row])
        .await
        .expect("reference stored");
    aegis_gateway::workers::pricing_refresh::refresh_once(&state)
        .await
        .expect("refresh");
    let astra = state
        .pricing()
        .get("openai/gpt-6-astra")
        .cloned()
        .expect("priced");
    assert_eq!(astra.input_per_mtok.as_i64(), 10_000_000);
    assert_eq!(astra.output_per_mtok.as_i64(), 50_000_000);
}

/// A loopback OpenAI-compatible endpoint that answers every chat completion with "ok" and
/// `usage` (omitted when `None`), as JSON or as a two-chunk SSE stream depending on the
/// request's own `stream` flag.
async fn pq_fake_openai(usage: Option<serde_json::Value>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address");
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |Json(body): Json<serde_json::Value>| {
            let usage = usage.clone();
            async move {
                let model = body["model"].as_str().unwrap_or_default().to_string();
                if body["stream"].as_bool() == Some(true) {
                    let chunk = serde_json::json!({
                        "object": "chat.completion.chunk", "model": model,
                        "choices": [{"index": 0, "delta": {"content": "ok"}, "finish_reason": null}]
                    });
                    let mut last = serde_json::json!({
                        "object": "chat.completion.chunk", "model": model,
                        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}]
                    });
                    if let Some(usage) = usage {
                        last["usage"] = usage;
                    }
                    axum::response::Response::builder()
                        .header("content-type", "text/event-stream")
                        .body(axum::body::Body::from(format!(
                            "data: {chunk}\n\ndata: {last}\n\ndata: [DONE]\n\n"
                        )))
                        .expect("valid response")
                } else {
                    let mut reply = serde_json::json!({
                        "id": "chatcmpl-pq", "object": "chat.completion", "model": model,
                        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"},
                                     "finish_reason": "stop"}]
                    });
                    if let Some(usage) = usage {
                        reply["usage"] = usage;
                    }
                    axum::response::IntoResponse::into_response(Json(reply))
                }
            }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{address}/v1")
}

/// The usage block of a GPT-6 Astra answer: 2,000 prompt tokens of which 1,000 were cache
/// reads, 1,500 completion tokens of which 1,000 were reasoning. Officially
/// 1,000 x $10 + 1,000 x $1 + 1,500 x $50 per Mtok = $0.086 = 86,000 micro-cents.
fn pq_astra_usage() -> serde_json::Value {
    serde_json::json!({
        "prompt_tokens": 2_000, "completion_tokens": 1_500, "total_tokens": 3_500,
        "prompt_tokens_details": {"cached_tokens": 1_000},
        "completion_tokens_details": {"reasoning_tokens": 1_000}
    })
}

/// Send one passthrough request through the full router; returns status, headers, body.
async fn pq_send(
    state: &AppState,
    key: &str,
    path: &str,
    body: serde_json::Value,
) -> (StatusCode, HeaderMap, String) {
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .header("x-aegis-routing-hint", "passthrough")
        .body(axum::body::Body::from(body.to_string()))
        .expect("request builds");
    let response = build_router(state.clone())
        .oneshot(request)
        .await
        .expect("the router always answers");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// Every usage event this state's request path emitted.
async fn pq_usage_events(state: &AppState) -> Vec<aegis_gateway::metering::usage::UsageEvent> {
    state
        .store
        .stream_read(aegis_gateway::metering::usage::USAGE_STREAM, "0", 100)
        .await
        .expect("usage stream")
        .into_iter()
        .map(|entry| serde_json::from_str(&entry.payload).expect("a usage event"))
        .collect()
}

fn pq_header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_else(|| panic!("missing {name}"))
}

#[tokio::test]
async fn pq001_the_cost_and_baseline_of_a_named_model_equal_the_official_price() {
    let Some(pool) = common::test_pool().await else {
        return skip("pq001_the_cost_and_baseline_of_a_named_model_equal_the_official_price");
    };
    let base_url = pq_fake_openai(Some(pq_astra_usage())).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) = org_with_byok_endpoint(&pool, &state, "pq001-cost", &base_url).await;

    let (status, headers, body) = pq_send(
        &state,
        &key,
        "/v1/chat/completions",
        serde_json::json!({
            "model": "openai/gpt-6-astra",
            "messages": [{"role": "user", "content": "Say ok."}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(pq_header(&headers, "x-aegis-model"), "openai/gpt-6-astra");
    // $0.086 exactly, rendered by the same formatter for both headers: the baseline of a
    // request for a named model is that model's own price, from the same table.
    assert_eq!(pq_header(&headers, "x-aegis-cost"), "$0.0860");
    assert_eq!(pq_header(&headers, "x-aegis-baseline-cost"), "$0.0860");
    assert_eq!(pq_header(&headers, "x-aegis-tokens-cached"), "1000");

    let events = pq_usage_events(&state).await;
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(event.actual_cost_mc, 86_000, "to the micro-cent");
    assert_eq!(event.baseline_cost_mc, 86_000);
    assert_eq!(
        (
            event.input_tokens,
            event.cached_input_tokens,
            event.output_tokens
        ),
        (1_000, 1_000, 1_500)
    );
    assert!(!event.tokens_estimated);

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn pq005_a_streamed_request_bills_its_cached_tokens() {
    let Some(pool) = common::test_pool().await else {
        return skip("pq005_a_streamed_request_bills_its_cached_tokens");
    };
    let base_url = pq_fake_openai(Some(pq_astra_usage())).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) = org_with_byok_endpoint(&pool, &state, "pq005-stream", &base_url).await;

    let (status, _, sse) = pq_send(
        &state,
        &key,
        "/v1/chat/completions",
        serde_json::json!({
            "model": "openai/gpt-6-astra",
            "messages": [{"role": "user", "content": "Say ok."}],
            "stream": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(sse.contains("[DONE]"), "{sse}");

    let events = pq_usage_events(&state).await;
    assert_eq!(events.len(), 1, "{events:?}");
    // The streaming merge used to keep only input and output: the 1,000 cache reads
    // vanished from the bill ($0.085 instead of $0.086).
    assert_eq!(events[0].cached_input_tokens, 1_000);
    assert_eq!(events[0].actual_cost_mc, 86_000);

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn pq005_a_streamed_anthropic_surface_request_bills_its_cached_tokens() {
    let Some(pool) = common::test_pool().await else {
        return skip("pq005_a_streamed_anthropic_surface_request_bills_its_cached_tokens");
    };
    let base_url = pq_fake_openai(Some(pq_astra_usage())).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) = org_with_byok_endpoint(&pool, &state, "pq005-messages", &base_url).await;

    let (status, _, sse) = pq_send(
        &state,
        &key,
        "/v1/messages",
        serde_json::json!({
            "model": "openai/gpt-6-astra",
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "Say ok."}],
            "stream": true
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{sse}");
    assert!(sse.contains("message_stop"), "{sse}");

    let events = pq_usage_events(&state).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].cached_input_tokens, 1_000);
    assert_eq!(events[0].actual_cost_mc, 86_000);
    assert!(!events[0].tokens_estimated);

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn pq006_a_response_without_usage_is_billed_as_a_flagged_estimate_never_zero() {
    let Some(pool) = common::test_pool().await else {
        return skip("pq006_a_response_without_usage_is_billed_as_a_flagged_estimate_never_zero");
    };
    // The provider answered but reported no usage at all.
    let base_url = pq_fake_openai(None).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) = org_with_byok_endpoint(&pool, &state, "pq006-nousage", &base_url).await;

    let (status, _, body) = pq_send(
        &state,
        &key,
        "/v1/chat/completions",
        serde_json::json!({
            "model": "openai/gpt-6-astra",
            "messages": [{"role": "user", "content": "Say ok."}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let events = pq_usage_events(&state).await;
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert!(
        event.tokens_estimated,
        "an estimate is always flagged as one"
    );
    assert!(event.input_tokens > 0 && event.output_tokens > 0);
    // Priced at the official rates, never $0.
    let expected = event.input_tokens as i64 * 10 + event.output_tokens as i64 * 50;
    assert_eq!(event.actual_cost_mc, expected);
    assert!(event.actual_cost_mc > 0);

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn pq006_a_stream_whose_usage_is_all_zeros_is_billed_as_a_flagged_estimate() {
    let Some(pool) = common::test_pool().await else {
        return skip("pq006_a_stream_whose_usage_is_all_zeros_is_billed_as_a_flagged_estimate");
    };
    // The provider sent a usage block, but every count in it was zero. The non-streaming
    // path already estimated such a response; the streaming one metered it at $0 and
    // recorded the zeros as exact (2026-10-25 pricing review).
    let zeros = serde_json::json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0});
    let base_url = pq_fake_openai(Some(zeros)).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) = org_with_byok_endpoint(&pool, &state, "pq006-zeros", &base_url).await;

    for (stream, prompt) in [
        (true, "Say ok, streamed."),
        (false, "Say ok, in one piece."),
    ] {
        let (status, _, body) = pq_send(
            &state,
            &key,
            "/v1/chat/completions",
            serde_json::json!({
                "model": "openai/gpt-6-astra",
                "messages": [{"role": "user", "content": prompt}],
                "stream": stream
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    let events = pq_usage_events(&state).await;
    assert_eq!(events.len(), 2, "{events:?}");
    for event in &events {
        assert!(
            event.tokens_estimated,
            "an estimate is always flagged: {event:?}"
        );
        assert!(
            event.input_tokens > 0 && event.output_tokens > 0,
            "{event:?}"
        );
        // GPT-6 Astra's official $10 / $50 per Mtok: 10 and 50 micro-cents a token.
        assert_eq!(
            event.actual_cost_mc,
            event.input_tokens as i64 * 10 + event.output_tokens as i64 * 50,
            "{event:?}"
        );
    }

    cleanup(&pool, &fixture).await;
}

/// A loopback Anthropic Messages endpoint that streams one answer the way Anthropic does:
/// input and cache counts on `message_start`, the output count on `message_delta`.
/// 50 uncached input tokens, 8,000 cache reads, 1,200 cache writes and 500 output tokens.
async fn pq_fake_anthropic() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address");
    let app = axum::Router::new().route(
        "/v1/messages",
        axum::routing::post(|Json(body): Json<serde_json::Value>| async move {
            assert_eq!(
                body["model"], "claude-sonnet-5-5",
                "Anthropic is sent its own model id (LQ-001)"
            );
            assert_eq!(body["stream"], true, "this fake only streams");
            let events = [
                serde_json::json!({"type": "message_start", "message": {
                    "id": "msg_pq005", "type": "message", "role": "assistant",
                    "model": "claude-sonnet-5-5", "content": [],
                    "usage": {"input_tokens": 50, "cache_read_input_tokens": 8_000,
                              "cache_creation_input_tokens": 1_200, "output_tokens": 1}}}),
                serde_json::json!({"type": "content_block_start", "index": 0,
                                   "content_block": {"type": "text", "text": ""}}),
                serde_json::json!({"type": "content_block_delta", "index": 0,
                                   "delta": {"type": "text_delta", "text": "ok"}}),
                serde_json::json!({"type": "content_block_stop", "index": 0}),
                serde_json::json!({"type": "message_delta",
                                   "delta": {"stop_reason": "end_turn"},
                                   "usage": {"output_tokens": 500}}),
                serde_json::json!({"type": "message_stop"}),
            ];
            let sse: String = events
                .iter()
                .map(|event| {
                    format!(
                        "event: {}\ndata: {event}\n\n",
                        event["type"].as_str().unwrap()
                    )
                })
                .collect();
            axum::response::Response::builder()
                .header("content-type", "text/event-stream")
                .body(axum::body::Body::from(sse))
                .expect("valid response")
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{address}/v1")
}

#[tokio::test]
async fn pq005_a_streamed_claude_request_bills_its_cache_writes_through_the_anthropic_adapter() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "pq005_a_streamed_claude_request_bills_its_cache_writes_through_the_anthropic_adapter",
        );
    };
    // The case that motivated PQ-005, through the real Anthropic adapter rather than an
    // OpenAI-shaped fake: the 1,200 cache-write tokens bill at 125% of input. Official
    // Claude Sonnet 5.5 prices: 50 x $2 + 8,000 x $0.10 + 1,200 x $2.50 + 500 x $10 per
    // Mtok = 100 + 800 + 3,000 + 5,000 micro-cents. Before the streaming merge kept every
    // class, this bill was 100 + 5,000.
    let base_url = pq_fake_anthropic().await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) =
        org_with_byok_provider_endpoint(&pool, &state, "pq005-claude", "anthropic", &base_url)
            .await;

    for (path, prompt) in [
        ("/v1/chat/completions", "Say ok over chat completions."),
        ("/v1/messages", "Say ok over messages."),
    ] {
        let (status, headers, sse) = pq_send(
            &state,
            &key,
            path,
            serde_json::json!({
                "model": "anthropic/claude-sonnet-5-5",
                "max_tokens": 64,
                "messages": [{"role": "user", "content": prompt}],
                "stream": true
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{path}: {sse}");
        assert_eq!(
            pq_header(&headers, "x-aegis-model"),
            "anthropic/claude-sonnet-5-5"
        );
        assert!(sse.contains("ok"), "{path}: {sse}");
    }

    let events = pq_usage_events(&state).await;
    assert_eq!(events.len(), 2, "{events:?}");
    for event in &events {
        assert_eq!(
            (
                event.input_tokens,
                event.cached_input_tokens,
                event.cache_write_tokens,
                event.output_tokens
            ),
            (50, 8_000, 1_200, 500),
            "{event:?}"
        );
        assert_eq!(event.actual_cost_mc, 8_900, "{event:?}");
        assert!(!event.tokens_estimated, "{event:?}");
    }

    cleanup(&pool, &fixture).await;
}

/// A loopback Gemini API that answers every `generateContent` call with "ok", 1,000 prompt
/// tokens, 100 answer and 400 thinking tokens, and records each request path it was sent.
async fn pq_fake_google() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address");
    let paths = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = paths.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let seen = seen.clone();
        async move {
            seen.lock().unwrap().push(uri.path().to_string());
            Json(serde_json::json!({
                "candidates": [{"content": {"role": "model", "parts": [{"text": "ok"}]},
                                "finishReason": "STOP"}],
                "usageMetadata": {"promptTokenCount": 1_000, "candidatesTokenCount": 100,
                                  "thoughtsTokenCount": 400, "totalTokenCount": 1_500}
            }))
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}/v1beta"), paths)
}

#[tokio::test]
async fn pq004_a_floating_gemini_name_reaches_google_as_requested_and_bills_as_its_price_target() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "pq004_a_floating_gemini_name_reaches_google_as_requested_and_bills_as_its_price_target",
        );
    };
    // `gemini-pro-latest` used to be an ordinary alias, so a request for it was sent to
    // Google as gemini-3.1-pro-preview, a target Google does not document (CLAUDE.md rule
    // 4: keep the requested model when unsure). It is a price alias now: Google is sent
    // the name the caller used, and only the bill follows 3.1 Pro Preview — $2 / $12 per
    // Mtok: 1,000 x $2 + (100 + 400 thinking) x $12 = 2,000 + 6,000 micro-cents.
    let (base_url, paths) = pq_fake_google().await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) =
        org_with_byok_provider_endpoint(&pool, &state, "pq004-latest", "google", &base_url).await;

    for (requested, prompt) in [
        ("google/gemini-pro-latest", "Say ok, canonically."),
        ("gemini-pro-latest", "Say ok, bare."),
    ] {
        let (status, headers, body) = pq_send(
            &state,
            &key,
            "/v1/chat/completions",
            serde_json::json!({
                "model": requested,
                "messages": [{"role": "user", "content": prompt}]
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{requested}: {body}");
        assert_eq!(
            pq_header(&headers, "x-aegis-model"),
            "google/gemini-pro-latest",
            "{requested}"
        );
    }
    assert_eq!(
        *paths.lock().unwrap(),
        vec![
            "/v1beta/models/gemini-pro-latest:generateContent".to_string(),
            "/v1beta/models/gemini-pro-latest:generateContent".to_string(),
        ],
        "Google is sent the floating name itself, never its price target"
    );

    let events = pq_usage_events(&state).await;
    assert_eq!(events.len(), 2, "{events:?}");
    for event in &events {
        assert_eq!(event.served_model, "google/gemini-pro-latest");
        assert_eq!((event.input_tokens, event.output_tokens), (1_000, 500));
        assert_eq!(event.actual_cost_mc, 8_000, "{event:?}");
    }

    cleanup(&pool, &fixture).await;
}

/// A loopback OpenAI `/v1/embeddings` endpoint, reporting `usage` (omitted when `None`).
async fn pq_fake_openai_embeddings(usage: Option<serde_json::Value>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address");
    let app = axum::Router::new().route(
        "/v1/embeddings",
        axum::routing::post(move |Json(body): Json<serde_json::Value>| {
            let usage = usage.clone();
            async move {
                let mut reply = serde_json::json!({
                    "object": "list", "model": body["model"],
                    "data": [{"object": "embedding", "index": 0, "embedding": [0.1, 0.2, 0.3]}]
                });
                if let Some(usage) = usage {
                    reply["usage"] = usage;
                }
                Json(reply)
            }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{address}/v1")
}

#[tokio::test]
async fn pq018_an_embedding_request_is_metered_and_counts_against_the_budget() {
    let Some(pool) = common::test_pool().await else {
        return skip("pq018_an_embedding_request_is_metered_and_counts_against_the_budget");
    };
    // `/v1/embeddings` emitted no usage event at all: every embedding the provider billed
    // was free to the customer and invisible to budgets (2026-10-25 pricing review).
    let base_url = pq_fake_openai_embeddings(Some(
        serde_json::json!({"prompt_tokens": 1_000, "total_tokens": 1_000}),
    ))
    .await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) = org_with_byok_endpoint(&pool, &state, "pq018-embed", &base_url).await;

    let (status, _, body) = pq_send(
        &state,
        &key,
        "/v1/embeddings",
        serde_json::json!({"model": "text-embedding-3-small", "input": "Embed this sentence."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let events = pq_usage_events(&state).await;
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(event.served_model, "openai/text-embedding-3-small");
    assert_eq!(event.org_id, fixture.org_id);
    assert_eq!((event.input_tokens, event.output_tokens), (1_000, 0));
    assert!(!event.tokens_estimated);
    // $0.02 per Mtok: 1,000 tokens are 20 micro-cents, all of it input.
    assert_eq!(event.actual_cost_mc, 20);
    assert_eq!(event.input_cost_mc, 20);
    // The org's month-to-date spend counter, which budget enforcement reads, moved by it.
    let spend = state
        .store
        .get(&aegis_gateway::metering::usage::org_spend_key(
            fixture.org_id,
            event.created_at,
        ))
        .await
        .expect("store")
        .expect("a spend counter");
    assert_eq!(spend, "20");

    cleanup(&pool, &fixture).await;
}

/// A loopback OpenAI embeddings endpoint that records every request body it receives.
async fn embeddings_fake_recording() -> (String, Arc<std::sync::Mutex<Vec<serde_json::Value>>>) {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address");
    let app = axum::Router::new().route(
        "/v1/embeddings",
        axum::routing::post(move |Json(body): Json<serde_json::Value>| {
            let sink = Arc::clone(&sink);
            async move {
                sink.lock().unwrap().push(body.clone());
                Json(serde_json::json!({
                    "object": "list", "model": body["model"],
                    "data": [{"object": "embedding", "index": 0, "embedding": [0.1, 0.2]}],
                    "usage": {"prompt_tokens": 1_000, "total_tokens": 1_000}
                }))
            }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}/v1"), seen)
}

/// Integration review (release 2): `/v1/embeddings` never loaded the organisation's policy,
/// so embedding input reached the provider unredacted with `redact_pii` on; and it skipped
/// the budget reservation, so an organisation over its hard budget could embed without
/// limit, each request added to spend only after it was served.
#[tokio::test]
async fn lq020_a_request_that_fails_in_the_pipeline_still_reaches_the_request_log() {
    let Some(pool) = common::test_pool().await else {
        return skip("lq020_a_request_that_fails_in_the_pipeline_still_reaches_the_request_log");
    };
    // A BYOK endpoint on a closed port: every provider attempt fails to connect, so the
    // pipeline exhausts its candidates and returns rather than producing a response.
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) =
        org_with_byok_endpoint(&pool, &state, "lq020-dead", "http://127.0.0.1:1").await;

    for (label, stream) in [("non-streaming", false), ("streaming", true)] {
        let before = pq_usage_events(&state).await.len();
        let (status, _, body) = pq_send(
            &state,
            &key,
            "/v1/chat/completions",
            serde_json::json!({
                "model": "gpt-4o-mini",
                "messages": [{"role": "user", "content": "hello"}],
                "stream": stream,
            }),
        )
        .await;
        assert!(
            !status.is_success(),
            "{label}: a dead provider must not answer 2xx: {status} {body}"
        );

        // The point of the test. A failure inside the pipeline used to return the error
        // having written nothing at all, so the request was absent from the request log and
        // from analytics: the customer got an error their own dashboard said never happened
        // (LQ-020). `usage::emit`'s stated principle is that a rejection produces a record
        // too, and these paths were the exception.
        let events = pq_usage_events(&state).await;
        // Exactly one, not merely at least one. Several of these failure paths sit under
        // handlers that already record their own rejections (`request_checks` for a retired
        // model, `reserve_budget` for a 402), and a second row for the same request would
        // show the customer two failures where there was one.
        assert_eq!(
            events.len(),
            before + 1,
            "{label}: expected exactly one usage event for one failed request ({before} before, {} after) -- none means the failure is invisible in the request log, two means it is double-counted",
            events.len()
        );
        let event = events.last().expect("an event was emitted");
        assert_eq!(event.org_id, fixture.org_id, "{label}: wrong tenant");
        assert!(
            !event.status_code.to_string().starts_with('2'),
            "{label}: the recorded row should carry the failure status, got {}",
            event.status_code
        );
        assert!(
            event.error_type.is_some(),
            "{label}: the row must say why it failed, so the log can show it"
        );
        assert_eq!(
            event.requested_model, "gpt-4o-mini",
            "{label}: the row must name the model that was asked for"
        );
        // And it cost nothing: a rejection is recorded for visibility, never billed.
        assert_eq!(event.actual_cost_mc, 0, "{label}");
        assert!(!event.is_billable(), "{label}");
    }
}

#[tokio::test]
async fn a052_embeddings_serve_the_requested_model_and_refuse_a_non_embedding_one() {
    let Some(pool) = common::test_pool().await else {
        return skip("a052_embeddings_serve_the_requested_model_and_refuse_a_non_embedding_one");
    };
    let (base_url, seen) = embeddings_fake_recording().await;
    let state = streaming_state(pool.clone(), |_| {});
    let (_fixture, key) = org_with_byok_endpoint(&pool, &state, "embed-model", &base_url).await;

    // A named embedding model is the one dispatched, not the cheapest row of the moment.
    let (status, _, body) = pq_send(
        &state,
        &key,
        "/v1/embeddings",
        serde_json::json!({"model": "text-embedding-3-large", "input": ["hello"]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sent = seen.lock().unwrap().last().cloned().expect("forwarded");
    assert_eq!(sent["model"], "text-embedding-3-large", "{sent}");

    // A chat model is refused rather than quietly answered by an embedder. The handler
    // used to ignore `model` entirely, so this would have returned 200 and vectors from
    // something the caller never asked for.
    let before = seen.lock().unwrap().len();
    let (status, _, body) = pq_send(
        &state,
        &key,
        "/v1/embeddings",
        serde_json::json!({"model": "openai/gpt-4o", "input": ["hello"]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.contains("not an embedding model"),
        "the refusal should say why: {body}"
    );
    assert_eq!(
        seen.lock().unwrap().len(),
        before,
        "a refused request must not reach a provider"
    );
}

#[tokio::test]
async fn embeddings_follow_the_pii_policy_and_the_hard_budget() {
    let Some(pool) = common::test_pool().await else {
        return skip("embeddings_follow_the_pii_policy_and_the_hard_budget");
    };
    let (base_url, seen) = embeddings_fake_recording().await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) = org_with_byok_endpoint(&pool, &state, "embed-policy", &base_url).await;
    repo::create_policy(
        &pool,
        fixture.org_id,
        "redact",
        &serde_json::json!([{"when": {}, "then": {"redact_pii": true}}]),
    )
    .await
    .expect("policy");

    let (status, _, body) = pq_send(
        &state,
        &key,
        "/v1/embeddings",
        serde_json::json!({
            "model": "text-embedding-3-small",
            "input": ["contact a.b@example.com", "card 4111 1111 1111 1111", "no pii here"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let sent = seen.lock().unwrap().last().cloned().expect("forwarded");
    // Audit A-052: the model the caller asked for is the model dispatched. This test
    // already captured the forwarded body and would have passed while the handler
    // overwrote `model` with whatever row was cheapest.
    assert_eq!(
        sent["model"], "text-embedding-3-small",
        "the requested embedding model was not the one dispatched: {sent}"
    );
    let forwarded = sent["input"].to_string();
    assert!(!forwarded.contains("a.b@example.com"), "{forwarded}");
    assert!(!forwarded.contains("4111 1111 1111 1111"), "{forwarded}");
    assert!(forwarded.contains("[REDACTED:EMAIL]"), "{forwarded}");
    assert!(forwarded.contains("no pii here"), "{forwarded}");

    // Reserved before dispatch and committed into the event: the key's spend counter holds
    // exactly the metered cost.
    let events = pq_usage_events(&state).await;
    assert_eq!(events.len(), 1, "{events:?}");
    let spend: i64 = state
        .store
        .get(&aegis_gateway::metering::usage::key_spend_key(
            events[0].api_key_id.expect("key"),
            events[0].created_at,
        ))
        .await
        .unwrap()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    assert_eq!(spend, events[0].actual_cost_mc);

    // Over a hard organisation budget, the request is refused before the provider is
    // called.
    repo::create_budget(
        &pool,
        repo::NewBudget {
            org_id: fixture.org_id,
            team_id: None,
            api_key_id: None,
            user_id: None,
            region: None,
            period: "monthly",
            limit_mc: 1,
            limit_tokens: None,
            hard_limit: true,
        },
    )
    .await
    .expect("budget");
    // As the budgets API does after a write: the limits are cached per key.
    aegis_gateway::middleware::budget::invalidate_limits(state.store.as_ref(), fixture.org_id)
        .await;
    let calls_before = seen.lock().unwrap().len();
    let (status, _, body) = pq_send(
        &state,
        &key,
        "/v1/embeddings",
        serde_json::json!({"model": "text-embedding-3-small", "input": "one more"}),
    )
    .await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED, "{body}");
    assert_eq!(
        seen.lock().unwrap().len(),
        calls_before,
        "the provider is never called over a hard budget"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn pq018_an_embedding_response_without_usage_is_billed_as_a_flagged_estimate() {
    let Some(pool) = common::test_pool().await else {
        return skip("pq018_an_embedding_response_without_usage_is_billed_as_a_flagged_estimate");
    };
    let base_url = pq_fake_openai_embeddings(None).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) =
        org_with_byok_endpoint(&pool, &state, "pq018-embed-nousage", &base_url).await;

    // 400 characters in two inputs: an estimated 100 tokens at four characters a token.
    let (status, _, body) = pq_send(
        &state,
        &key,
        "/v1/embeddings",
        serde_json::json!({
            "model": "text-embedding-3-small",
            "input": ["a".repeat(150), "b".repeat(250)]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let events = pq_usage_events(&state).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].tokens_estimated);
    assert_eq!(events[0].input_tokens, 100);
    // 100 x $0.02 per Mtok is 2 micro-cents: an estimate, never $0.
    assert_eq!(events[0].actual_cost_mc, 2);

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn pq007_the_model_catalogue_publishes_every_billed_price_and_no_retired_model() {
    // No database needed: the unauthenticated catalogue is the seed table. Before the
    // 2026-10-25 audit it published two prices per model (no cache or long-context
    // rates), offered models their providers had shut down, and named rows
    // "OPENAI (gpt-5.1)".
    let request = axum::http::Request::builder()
        .method("GET")
        .uri("/v1/models")
        .body(axum::body::Body::empty())
        .expect("request builds");
    let response = build_router(AppState::for_tests())
        .oneshot(request)
        .await
        .expect("the router always answers");
    assert_eq!(response.status(), StatusCode::OK);
    let catalogue = body_json(response).await;
    let entries = catalogue["data"].as_array().expect("a model list");
    let entry = |id: &str| entries.iter().find(|m| m["id"] == id).cloned();

    let astra = entry("openai/gpt-6-astra").expect("GPT-6 Astra is offered");
    let aegis = &astra["aegis"];
    assert_eq!(aegis["display_name"], "GPT-6 Astra");
    assert_eq!(aegis["input_cost_per_mtok_micro_cents"], 10_000_000);
    assert_eq!(aegis["output_cost_per_mtok_micro_cents"], 50_000_000);
    assert_eq!(aegis["cached_input_cost_per_mtok_micro_cents"], 1_000_000);
    assert_eq!(aegis["cache_write_cost_per_mtok_micro_cents"], 12_500_000);
    assert_eq!(aegis["long_context"]["applies_above_input_tokens"], 272_000);
    assert_eq!(
        aegis["long_context"]["input_cost_per_mtok_micro_cents"],
        20_000_000
    );
    // The bare name is listed with the same prices it bills at.
    assert_eq!(entry("gpt-6-astra").expect("bare name")["aegis"], *aegis);

    for retired in [
        "openai/gpt-4-turbo",
        "gpt-4-turbo",
        "google/gemini-2.5-flash-lite",
        "google/gemini-2.5-pro",
        "google/gemini-flash-latest",
        "gemini-flash-latest",
        "anthropic/claude-opus-4-1",
    ] {
        assert!(entry(retired).is_none(), "{retired} is retired but offered");
    }
    for model in entries {
        let name = model["aegis"]["display_name"].as_str().unwrap_or_default();
        if ["openai", "anthropic", "google"].contains(&model["owned_by"].as_str().unwrap_or("")) {
            assert!(
                !name.starts_with("OPENAI (")
                    && !name.starts_with("ANTHROPIC (")
                    && !name.starts_with("GOOGLE ("),
                "{name} is a placeholder name"
            );
        }
    }
}

// ---------------------------------------------------------------------------------------
// Model reachability: only what a request can actually be served by is offered or routed
// (the founder's request; LQ-004, PQ-015; `engine::reachability`). Through the real
// handlers, the full request path and a loopback provider.
// ---------------------------------------------------------------------------------------

/// A loopback OpenAI: `GET /v1/models` lists `listed`; a chat completion for a model in
/// `missing` gets OpenAI's `404 model_not_found`, while `down` is set every other model
/// gets a `503`, and otherwise "ok". `calls` records the model of every chat completion
/// it was sent.
struct ReachFakeOpenAi {
    base_url: String,
    missing: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
    calls: Arc<std::sync::Mutex<Vec<String>>>,
    down: Arc<std::sync::atomic::AtomicBool>,
}

async fn reach_fake_openai(listed: &[String]) -> ReachFakeOpenAi {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address");
    let missing = Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
    let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let down = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let listing = serde_json::json!({
        "object": "list",
        "data": listed.iter().map(|id| serde_json::json!({"id": id, "object": "model"}))
            .collect::<Vec<_>>(),
    });
    let (missing_in, calls_in, down_in) = (missing.clone(), calls.clone(), down.clone());
    let app = axum::Router::new()
        .route(
            "/v1/models",
            axum::routing::get(move || {
                let listing = listing.clone();
                async move { Json(listing) }
            }),
        )
        .route(
            "/v1/chat/completions",
            axum::routing::post(move |Json(body): Json<serde_json::Value>| {
                let (missing, calls, down) = (missing_in.clone(), calls_in.clone(), down_in.clone());
                async move {
                    let model = body["model"].as_str().unwrap_or_default().to_string();
                    calls.lock().unwrap().push(model.clone());
                    let is_missing = missing.lock().unwrap().contains(&model);
                    if !is_missing && down.load(Ordering::SeqCst) {
                        return axum::response::IntoResponse::into_response((
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({"error": {
                                "message": "The server is overloaded. Please try again later.",
                                "type": "server_error"
                            }})),
                        ));
                    }
                    if is_missing {
                        return axum::response::IntoResponse::into_response((
                            StatusCode::NOT_FOUND,
                            Json(serde_json::json!({"error": {
                                "message": format!(
                                    "The model `{model}` does not exist or you do not have access to it."
                                ),
                                "type": "invalid_request_error",
                                "code": "model_not_found"
                            }})),
                        ));
                    }
                    axum::response::IntoResponse::into_response(Json(serde_json::json!({
                        "id": "chatcmpl-reach", "object": "chat.completion", "model": model,
                        "choices": [{"index": 0,
                                     "message": {"role": "assistant", "content": "ok"},
                                     "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 10, "completion_tokens": 5,
                                  "total_tokens": 15}
                    })))
                }
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    ReachFakeOpenAi {
        base_url: format!("http://{address}/v1"),
        missing,
        calls,
        down,
    }
}

/// `GET /v1/models` through the full router; the listed ids.
async fn reach_listed_ids(state: &AppState, key: Option<&str>, query: &str) -> Vec<String> {
    let mut request = axum::http::Request::builder()
        .method("GET")
        .uri(format!("/v1/models{query}"));
    if let Some(key) = key {
        request = request.header("authorization", format!("Bearer {key}"));
    }
    let response = build_router(state.clone())
        .oneshot(request.body(axum::body::Body::empty()).unwrap())
        .await
        .expect("the router always answers");
    assert_eq!(response.status(), StatusCode::OK);
    body_json(response).await["data"]
        .as_array()
        .expect("data")
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect()
}

/// The `/api/models` entry for `model_id`, as the org's owner sees it.
async fn reach_catalogue_entry(
    state: &AppState,
    headers: &HeaderMap,
    model_id: &str,
) -> serde_json::Value {
    let body =
        body_json(management::model_catalogue(State(state.clone()), headers.clone()).await).await;
    body["models"]
        .as_array()
        .expect("models")
        .iter()
        .find(|m| m["model_id"] == model_id)
        .unwrap_or_else(|| panic!("{model_id} is in the catalogue"))
        .clone()
}

const REACH_VIRTUAL: [&str; 5] = ["auto", "economy", "speed", "quality", "balanced"];

/// The model a credential-gap substitution must serve for `requested`: the cheapest chat
/// model an organisation with keys for `providers` and these listings can reach, at
/// `requested`'s tier or above (`engine::router::passthrough_capped`, the rule
/// `openai_compat::alternates_for` follows).
fn reach_cheapest_at_or_above(
    state: &AppState,
    requested: &str,
    providers: &[&str],
    evidence: &aegis_gateway::engine::reachability::Evidence,
) -> String {
    let pricing = state.pricing();
    let tier = pricing.get(requested).expect("priced").tier;
    let configured: std::collections::HashSet<String> =
        providers.iter().map(|p| p.to_string()).collect();
    pricing
        .all()
        .filter(|m| m.tier >= tier && m.supports_chat)
        .filter(|m| {
            aegis_gateway::engine::reachability::reasons(
                m,
                &pricing,
                Some(&configured),
                Some(evidence),
                None,
                aegis_gateway::engine::reachability::Surface::Chat,
            )
            .is_empty()
        })
        .min_by(|a, b| {
            a.blended_per_mtok()
                .cmp(&b.blended_per_mtok())
                .then_with(|| a.model_id.cmp(&b.model_id))
        })
        .expect("something is reachable")
        .model_id
        .clone()
}

#[tokio::test]
async fn pq015_a_discovered_unpriced_id_is_recorded_but_never_billed_listed_or_routed() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "pq015_a_discovered_unpriced_id_is_recorded_but_never_billed_listed_or_routed",
        );
    };
    // The credential test commits discovered rows to the shared catalogue.
    let catalogue_lock = pq_catalogue_write_lock(&pool).await;
    let unique = &uuid::Uuid::new_v4().simple().to_string()[..10];
    let unpriced = format!("gpt-reach-{unique}");
    let tts = format!("tts-reach-{unique}");
    let fake = reach_fake_openai(&["gpt-4o-mini".to_string(), unpriced.clone(), tts.clone()]).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) =
        org_with_byok_endpoint(&pool, &state, "reach-discovery", &fake.base_url).await;
    let credential = repo::list_credentials(&pool, fixture.org_id).await.unwrap()[0].id;
    let headers = owner_session(&pool, &fixture).await;

    // The credential test lists the key's models.
    let body = body_json(
        management::test_provider(State(state.clone()), headers.clone(), Path(credential)).await,
    )
    .await;
    assert_eq!(body["ok"], true, "{body}");

    // Availability is recorded, org-scoped, every listed id included.
    let listings = repo::list_provider_model_discovery(&pool, fixture.org_id)
        .await
        .unwrap();
    assert_eq!(listings.len(), 1);
    assert_eq!(listings[0].0, "openai");
    assert!(listings[0].1.contains(&unpriced) && listings[0].1.contains(&tts));

    // The listing came from the tenant's own base URL (a loopback fake here), so none of
    // its ids is written to the platform's shared price list: a custom endpoint's ids can
    // be anything, names private to the tenant included (integration review, release 2).
    let canonical = format!("openai/{unpriced}");
    let recorded: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM model_pricing WHERE model_id = ANY($1) AND effective_to IS NULL",
    )
    .bind(vec![canonical.clone(), format!("openai/{tts}")])
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        recorded, 0,
        "a custom endpoint's listing adds no price-list row"
    );

    // The provider's own endpoint records the id as "discovered, unpriced"
    // (`management::discovered_unpriced_row`, written as the credential test writes it);
    // from here on, what such a row does.
    let inserted = repo::batch_upsert_discovered_models(
        &pool,
        &[management::discovered_unpriced_row("openai", &unpriced)],
    )
    .await
    .unwrap();
    assert_eq!(inserted, 1);
    aegis_gateway::workers::pricing_refresh::refresh_once(&state)
        .await
        .unwrap();

    // No guessed price: an inactive "discovered, unpriced" row, shown to an operator...
    let (source, active, input, output): (String, bool, i64, i64) = sqlx::query_as(
        "SELECT source, is_active, input_cost_per_mtok_mc, output_cost_per_mtok_mc
         FROM model_pricing WHERE model_id = $1 AND effective_to IS NULL",
    )
    .bind(&canonical)
    .fetch_one(&pool)
    .await
    .expect("the discovered id is recorded");
    assert!(
        source.starts_with(aegis_gateway::engine::reachability::DISCOVERED_UNPRICED),
        "{source}"
    );
    assert!(!active);
    assert_eq!((input, output), (0, 0));
    assert!(repo::list_discovered_unpriced_models(&pool, i64::MAX, 0)
        .await
        .unwrap()
        .iter()
        .any(|m| m.model_id == canonical));
    assert!(
        repo::count_discovered_unpriced_models(&pool, Some("openai"))
            .await
            .unwrap()
            >= 1
    );

    // ...that the pricing table never loads (it was reloaded above), so nothing
    // bills or routes it at a made-up price,
    assert!(state.pricing().get(&canonical).is_none());
    // nor lists it, for the key or for anyone.
    let listed = reach_listed_ids(&state, Some(&key), "").await;
    assert!(
        listed.contains(&"openai/gpt-4o-mini".to_string()),
        "{listed:?}"
    );
    for absent in [&canonical, &unpriced, &format!("openai/{tts}")] {
        assert!(!listed.contains(absent), "{absent} listed: {listed:?}");
    }
    assert!(!reach_listed_ids(&state, None, "?all=true")
        .await
        .contains(&canonical));

    // An explicit request still reaches the provider as named; it is billed nothing rather
    // than a placeholder (the unknown-model path, logged loudly — PQ-006).
    let (status, response_headers, response) = pq_send(
        &state,
        &key,
        "/v1/chat/completions",
        serde_json::json!({"model": canonical, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(pq_header(&response_headers, "x-aegis-model"), canonical);
    assert_eq!(fake.calls.lock().unwrap().last().unwrap(), &unpriced);
    let events = pq_usage_events(&state).await;
    assert_eq!(events.last().unwrap().actual_cost_mc, 0);

    // A new key for the provider makes the old listing meaningless: it is dropped.
    let encrypted =
        aegis_gateway::crypto::encrypt(&state.config.master_key, b"sk-reach-second").unwrap();
    repo::create_credential(
        &pool,
        fixture.org_id,
        "openai",
        &encrypted,
        Some("...cond"),
        Some(&fake.base_url),
        None,
        false,
    )
    .await
    .unwrap();
    assert!(repo::list_provider_model_discovery(&pool, fixture.org_id)
        .await
        .unwrap()
        .is_empty());

    sqlx::query("DELETE FROM model_pricing WHERE model_id = ANY($1)")
        .bind(vec![
            canonical.clone(),
            format!("openai/{tts}"),
            unpriced.clone(),
            tts.clone(),
        ])
        .execute(&pool)
        .await
        .unwrap();
    drop(catalogue_lock);
    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn lq004_an_org_whose_google_listing_lacks_gemini_2_5_pro_sees_it_not_listed_by_provider() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "lq004_an_org_whose_google_listing_lacks_gemini_2_5_pro_sees_it_not_listed_by_provider",
        );
    };
    let (base_url, paths) = pq_fake_google().await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) =
        org_with_byok_provider_endpoint(&pool, &state, "reach-google", "google", &base_url).await;
    let headers = owner_session(&pool, &fixture).await;
    // What Google's ListModels returned for this org's key (names without `models/`).
    repo::record_provider_model_discovery(
        &pool,
        fixture.org_id,
        "google",
        &[
            "gemini-3.8-flash".to_string(),
            "gemini-3.1-pro-preview".to_string(),
        ],
    )
    .await
    .unwrap();

    let pro_2_5 = reach_catalogue_entry(&state, &headers, "google/gemini-2.5-pro").await;
    assert_eq!(pro_2_5["is_reachable"], false);
    assert_eq!(pro_2_5["unreachable_reason"], "not_listed_by_provider");
    let flash_3_6 = reach_catalogue_entry(&state, &headers, "google/gemini-3.6-flash").await;
    assert_eq!(flash_3_6["is_reachable"], false);
    assert_eq!(flash_3_6["unreachable_reason"], "not_listed_by_provider");
    let flash_3_8 = reach_catalogue_entry(&state, &headers, "google/gemini-3.8-flash").await;
    assert_eq!(flash_3_8["is_reachable"], true, "{flash_3_8}");
    assert!(flash_3_8["unreachable_reason"].is_null());
    // The org has no Anthropic key, and only its own keys are used once it has one.
    let haiku = reach_catalogue_entry(&state, &headers, "anthropic/claude-haiku-5-5").await;
    assert_eq!(haiku["unreachable_reason"], "not_configured");

    // `/v1/models` for its key agrees.
    let listed = reach_listed_ids(&state, Some(&key), "").await;
    assert!(listed.contains(&"google/gemini-3.8-flash".to_string()));
    assert!(!listed.contains(&"google/gemini-3.6-flash".to_string()));
    assert!(!listed.contains(&"google/gemini-2.5-pro".to_string()));

    // The router does not choose what the key cannot call: an `auto` request is routed
    // among the models the listing has, never to 3.6 Flash.
    // Each request its own conversation, so the first one's affinity does not pin the next.
    let send = |model: &str, prompt: &str| {
        let state = state.clone();
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::json!({
                    "model": model,
                    "messages": [{"role": "user", "content": prompt}]
                })
                .to_string(),
            ))
            .unwrap();
        async move {
            let response = build_router(state).oneshot(request).await.unwrap();
            let status = response.status();
            let served = pq_header(response.headers(), "x-aegis-model").to_string();
            let explanation = response
                .headers()
                .get("x-aegis-routing-explanation")
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_string();
            (status, served, explanation)
        }
    };
    let (status, served, explanation) = send("auto", "Reply with the word ok.").await;
    assert_eq!(status, StatusCode::OK, "{explanation}");
    assert!(
        ["google/gemini-3.8-flash", "google/gemini-3.1-pro-preview"].contains(&served.as_str()),
        "{served}: {explanation}"
    );
    assert!(
        paths
            .lock()
            .unwrap()
            .iter()
            .all(|path| !path.contains("gemini-3.6-flash")),
        "{:?}",
        paths.lock().unwrap()
    );

    // A request that names 3.6 Flash is sent to it: a listing can be hours old, and the
    // caller named the model (CLAUDE.md rule 4). Google's own 404 is what substitutes a
    // named model (`lq004_a_named_model_the_listing_lacks_is_tried_and_its_404_substitutes_it`);
    // the listing alone did, with an explanation that was false for a model priced or
    // granted since the listing was taken (track Q review round 3).
    let (status, served, explanation) =
        send("google/gemini-3.6-flash", "Reply with the word yes.").await;
    assert_eq!(status, StatusCode::OK, "{explanation}");
    assert_eq!(served, "google/gemini-3.6-flash", "{explanation}");
    assert!(
        !explanation.contains("not in the model list"),
        "{explanation}"
    );
    assert!(paths
        .lock()
        .unwrap()
        .iter()
        .any(|path| path.contains("gemini-3.6-flash")));

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn lq004_a_model_not_found_marks_the_model_unavailable_for_that_scope_only_and_a_success_clears_it(
) {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "lq004_a_model_not_found_marks_the_model_unavailable_for_that_scope_only_and_a_success_clears_it",
        );
    };
    let fake = reach_fake_openai(&[]).await;
    fake.missing.lock().unwrap().insert("gpt-4.1".to_string());
    let mut state = streaming_state(pool.clone(), |_| {});
    // The marks live in the shared store: the real Redis when the suite has one.
    if let Some(redis) = common::test_redis_store().await {
        state.store = Arc::new(redis);
    }
    let (org_a, key_a) =
        org_with_byok_endpoint(&pool, &state, "reach-unavailable-a", &fake.base_url).await;
    let (org_b, key_b) =
        org_with_byok_endpoint(&pool, &state, "reach-unavailable-b", &fake.base_url).await;
    let scope_a = aegis_gateway::engine::reachability::credential_scope(org_a.org_id, true);
    let scope_b = aegis_gateway::engine::reachability::credential_scope(org_b.org_id, true);
    let unavailable = |scope: String| {
        let store = state.store.clone();
        async move {
            aegis_gateway::engine::reachability::load_unavailable(store.as_ref(), &scope).await
        }
    };
    let pool_before = unavailable("pool".to_string()).await;
    let ask = |key: String| {
        let state = state.clone();
        async move {
            pq_send(
                &state,
                &key,
                "/v1/chat/completions",
                serde_json::json!({
                    "model": "openai/gpt-4.1",
                    "messages": [{"role": "user", "content": "Say ok."}]
                }),
            )
            .await
        }
    };

    // An explicit request gets the provider's answer, from that model and no other.
    let (status, _, body) = ask(key_a.clone()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(fake.calls.lock().unwrap().iter().all(|m| m == "gpt-4.1"));
    // It never counts toward the circuit: every other org's OpenAI traffic is untouched.
    assert!(state.health.is_available("openai"));

    // Unavailable for org A's keys only.
    assert!(unavailable(scope_a.clone())
        .await
        .contains("openai/gpt-4.1"));
    assert!(unavailable(scope_b.clone()).await.is_empty());
    assert_eq!(unavailable("pool".to_string()).await, pool_before);
    let headers_a = owner_session(&pool, &org_a).await;
    let headers_b = owner_session(&pool, &org_b).await;
    let entry_a = reach_catalogue_entry(&state, &headers_a, "openai/gpt-4.1").await;
    assert_eq!(entry_a["is_reachable"], false);
    assert_eq!(entry_a["unreachable_reason"], "unavailable");
    let entry_b = reach_catalogue_entry(&state, &headers_b, "openai/gpt-4.1").await;
    assert_eq!(entry_b["is_reachable"], true, "{entry_b}");
    assert!(!reach_listed_ids(&state, Some(&key_a), "")
        .await
        .contains(&"openai/gpt-4.1".to_string()));
    assert!(reach_listed_ids(&state, Some(&key_b), "")
        .await
        .contains(&"openai/gpt-4.1".to_string()));

    // OpenAI grants access; the next success under org A's scope clears the mark.
    fake.missing.lock().unwrap().clear();
    let (status, _, body) = ask(key_a.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(unavailable(scope_a).await.is_empty());
    let entry_a = reach_catalogue_entry(&state, &headers_a, "openai/gpt-4.1").await;
    assert_eq!(entry_a["is_reachable"], true, "{entry_a}");

    cleanup(&pool, &org_a).await;
    cleanup(&pool, &org_b).await;
}

#[tokio::test]
async fn v1_models_for_a_key_lists_exactly_the_reachable_models_its_allow_list_permits() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "v1_models_for_a_key_lists_exactly_the_reachable_models_its_allow_list_permits",
        );
    };
    let fake = reach_fake_openai(&[]).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) =
        org_with_byok_endpoint(&pool, &state, "reach-v1-models", &fake.base_url).await;
    repo::record_provider_model_discovery(
        &pool,
        fixture.org_id,
        "openai",
        &[
            "gpt-4o-mini".to_string(),
            "gpt-4.1".to_string(),
            "gpt-4.1-2025-04-14".to_string(),
            "text-embedding-3-small".to_string(),
        ],
    )
    .await
    .unwrap();
    sqlx::query("UPDATE api_keys SET allowed_models = $1 WHERE org_id = $2")
        .bind(serde_json::json!([
            "openai/gpt-4o-mini",
            "openai/gpt-4.1",
            "openai/gpt-5.1",
            "anthropic/claude-haiku-5-5",
            "openai/text-embedding-3-small"
        ]))
        .bind(fixture.org_id)
        .execute(&pool)
        .await
        .unwrap();

    let pricing = state.pricing();
    let canonical = |ids: Vec<String>| -> std::collections::BTreeSet<String> {
        ids.into_iter()
            .filter(|id| !REACH_VIRTUAL.contains(&id.as_str()))
            .map(|id| pricing.get(&id).map(|m| m.model_id.clone()).unwrap_or(id))
            .collect()
    };
    let listed = reach_listed_ids(&state, Some(&key), "").await;
    // gpt-5.1 is allowed but not listed for the key, Claude has no key, the embedding
    // model is not a chat model.
    assert_eq!(
        canonical(listed.clone()),
        ["openai/gpt-4.1", "openai/gpt-4o-mini"]
            .into_iter()
            .map(String::from)
            .collect(),
        "{listed:?}"
    );
    for virtual_model in REACH_VIRTUAL {
        assert!(listed.contains(&virtual_model.to_string()));
    }
    // `?all=true` adds the non-chat models it can reach.
    assert!(
        canonical(reach_listed_ids(&state, Some(&key), "?all=true").await)
            .contains("openai/text-embedding-3-small")
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn the_public_model_list_is_the_priced_chat_catalogue_without_tts_image_or_embedding_rows() {
    // No key, no database: the public catalogue.
    let state = AppState::for_tests();
    let listed = reach_listed_ids(&state, None, "").await;
    assert!(listed.contains(&"openai/gpt-4o-mini".to_string()));
    let pricing = state.pricing();
    for id in listed
        .iter()
        .filter(|id| !REACH_VIRTUAL.contains(&id.as_str()))
    {
        let model = pricing
            .get_exact(id)
            .or_else(|| pricing.get(id))
            .unwrap_or_else(|| panic!("{id} is priced"));
        assert!(model.supports_chat, "{id} is not a chat model");
        assert!(model.is_active, "{id} is not current");
        assert!(
            !aegis_gateway::engine::reachability::is_unpriced(model),
            "{id} has no verified price"
        );
    }
    assert!(!listed.contains(&"openai/text-embedding-3-small".to_string()));
    assert!(!listed.contains(&"openai/gpt-4-turbo".to_string()));
    assert!(reach_listed_ids(&state, None, "?all=true")
        .await
        .contains(&"openai/text-embedding-3-small".to_string()));
}

// ---------------------------------------------------------------------------------------
// Reachability, fix round 2: a credential gap is served like for like, marks need real
// evidence and cannot be grown by a tenant, credential changes reset what was learned,
// listings speak only for the key requests use, and no tenant sees another's discovery.
// ---------------------------------------------------------------------------------------

/// A loopback that answers as OpenAI (`…/chat/completions`), Anthropic (`…/messages`) and
/// Google (anything else: `models/{model}:generateContent`). `seen` records the model of
/// each OpenAI and Anthropic call and the path of each Google one.
async fn reach_fake_any_provider() -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address");
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorder = seen.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri, body: axum::body::Bytes| {
        let seen = recorder.clone();
        async move {
            let path = uri.path().to_string();
            let request: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
            let model = request["model"].as_str().unwrap_or_default().to_string();
            if path.ends_with("/chat/completions") {
                seen.lock().unwrap().push(model.clone());
                Json(serde_json::json!({
                    "id": "chatcmpl-reach", "object": "chat.completion", "model": model,
                    "choices": [{"index": 0,
                                 "message": {"role": "assistant", "content": "ok"},
                                 "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5,
                              "total_tokens": 15}
                }))
            } else if path.ends_with("/messages") {
                seen.lock().unwrap().push(model.clone());
                Json(serde_json::json!({
                    "id": "msg_reach", "type": "message", "role": "assistant",
                    "model": model, "content": [{"type": "text", "text": "ok"}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 10, "output_tokens": 5}
                }))
            } else {
                seen.lock().unwrap().push(path);
                Json(serde_json::json!({
                    "candidates": [{"content": {"role": "model", "parts": [{"text": "ok"}]},
                                    "finishReason": "STOP"}],
                    "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 5,
                                      "totalTokenCount": 15}
                }))
            }
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}"), seen)
}

/// Add a BYOK credential for `provider` at `base_url` to an existing organisation.
async fn reach_add_credential(
    pool: &PgPool,
    state: &AppState,
    fixture: &Fixture,
    provider: &str,
    base_url: &str,
) -> uuid::Uuid {
    let encrypted =
        aegis_gateway::crypto::encrypt(&state.config.master_key, b"sk-reach-placeholder")
            .expect("encrypt");
    repo::create_credential(
        pool,
        fixture.org_id,
        provider,
        &encrypted,
        Some("...lder"),
        Some(base_url),
        Some("reachability fake upstream"),
        true,
    )
    .await
    .expect("credential")
    .id
}

/// A prompt the router never downgrades (complex), so only its substitution rule can move
/// a request off the model it names.
const REACH_COMPLEX_PROMPT: &str = "Analyze this stack trace, diagnose the root cause, and \
     architect a fix that prevents the same class of bug across the codebase.";

#[tokio::test]
async fn lq004_a_named_model_the_keys_cannot_reach_is_served_like_for_like_never_by_a_frontier_model(
) {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "lq004_a_named_model_the_keys_cannot_reach_is_served_like_for_like_never_by_a_frontier_model",
        );
    };
    // Fix round 2 review: an org with OpenAI, Anthropic and Google keys whose OpenAI key
    // was told gpt-4.1 does not exist had every non-exact request naming it served by the
    // most expensive model it could reach — Fable 5.1 or GPT-6 Astra at $10 / $50 — and
    // billed so. (A Google listing that lacks a named model no longer substitutes it at
    // all: the model is tried, track Q review round 3. The listing here still narrows
    // which Google models can substitute gpt-4.1.)
    let (base, seen) = reach_fake_any_provider().await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) = org_with_byok_provider_endpoint(
        &pool,
        &state,
        "reach-like-for-like",
        "google",
        &format!("{base}/v1beta"),
    )
    .await;
    reach_add_credential(&pool, &state, &fixture, "openai", &format!("{base}/v1")).await;
    reach_add_credential(&pool, &state, &fixture, "anthropic", &format!("{base}/v1")).await;
    let listed_google = [
        "gemini-3.8-flash".to_string(),
        "gemini-3.1-pro-preview".to_string(),
    ];
    repo::record_provider_model_discovery(&pool, fixture.org_id, "google", &listed_google)
        .await
        .unwrap();
    let scope = aegis_gateway::engine::reachability::credential_scope(fixture.org_id, true);
    aegis_gateway::engine::reachability::mark_unavailable(
        state.store.as_ref(),
        &scope,
        "openai/gpt-4.1",
    )
    .await;
    let mut evidence = aegis_gateway::engine::reachability::Evidence::default();
    evidence.add_listing("google", listed_google.iter().cloned());
    evidence.unavailable.insert("openai/gpt-4.1".to_string());

    let pricing = state.pricing();
    // The frontier models are within reach: the old rule would have chosen one.
    let configured: std::collections::HashSet<String> = ["openai", "anthropic", "google"]
        .into_iter()
        .map(String::from)
        .collect();
    for frontier in ["anthropic/claude-fable-5-1", "openai/gpt-6-astra"] {
        assert!(aegis_gateway::engine::reachability::reasons(
            pricing.get(frontier).unwrap(),
            &pricing,
            Some(&configured),
            Some(&evidence),
            None,
            aegis_gateway::engine::reachability::Surface::Chat,
        )
        .is_empty());
    }

    for (requested, reason) in [(
        "openai/gpt-4.1",
        "does not exist for your organisation's key",
    )] {
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::json!({
                    "model": requested,
                    "messages": [{"role": "user", "content": REACH_COMPLEX_PROMPT}]
                })
                .to_string(),
            ))
            .unwrap();
        let response = build_router(state.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let served = pq_header(response.headers(), "x-aegis-model").to_string();
        let explanation = response
            .headers()
            .get("x-aegis-routing-explanation")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_eq!(status, StatusCode::OK, "{requested}: {explanation}");
        let expected = reach_cheapest_at_or_above(
            &state,
            requested,
            &["openai", "anthropic", "google"],
            &evidence,
        );
        assert_eq!(served, expected, "{requested}: {explanation}");
        let served_model = pricing.get(&served).unwrap();
        let requested_model = pricing.get(requested).unwrap();
        assert!(served_model.tier >= requested_model.tier, "never weaker");
        for frontier in ["anthropic/claude-fable-5-1", "openai/gpt-6-astra"] {
            assert!(
                served_model.blended_per_mtok() < pricing.get(frontier).unwrap().blended_per_mtok(),
                "{requested} was routed up to {served}"
            );
        }
        assert!(explanation.contains(reason), "{explanation}");
    }
    // The model OpenAI said does not exist was not sent upstream.
    let seen = seen.lock().unwrap().clone();
    assert!(seen.iter().all(|call| call != "gpt-4.1"), "{seen:?}");

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn lq004_a_substitution_forced_by_a_credential_gap_or_an_outage_claims_no_savings_and_no_fee()
{
    let Some(pool) = common::test_pool().await else {
        return skip(
            "lq004_a_substitution_forced_by_a_credential_gap_or_an_outage_claims_no_savings_and_no_fee",
        );
    };
    // Integration review (release 2): a credential gap or an open circuit is served by the
    // cheapest reachable model at the requested tier or above, which usually costs less
    // than the model named. The difference was booked as savings and the savings share
    // (20% on Pro) charged on it — a fee for a swap forced by a missing key or an outage.
    let (base, _seen) = reach_fake_any_provider().await;
    let state = streaming_state(pool.clone(), |_| {});
    let fixture = common::create_org_on_plan(&pool, "forced-sub-fee", "pro").await;
    let (key, _) = create_key(&pool, &fixture, "forced-sub-fee").await;
    for provider in ["openai", "anthropic"] {
        reach_add_credential(&pool, &state, &fixture, provider, &format!("{base}/v1")).await;
    }
    let scope = aegis_gateway::engine::reachability::credential_scope(fixture.org_id, true);
    // A credential gap: Anthropic told this org's key Fable 5.1 ($10 / $50) does not
    // exist, so the cheapest reachable frontier model serves it.
    aegis_gateway::engine::reachability::mark_unavailable(
        state.store.as_ref(),
        &scope,
        "anthropic/claude-fable-5-1",
    )
    .await;

    let send = |model: &'static str| {
        let state = state.clone();
        let key = key.clone();
        async move {
            let request = axum::http::Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("authorization", format!("Bearer {key}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({
                        "model": model,
                        "messages": [{"role": "user", "content": REACH_COMPLEX_PROMPT}]
                    })
                    .to_string(),
                ))
                .unwrap();
            let response = build_router(state).oneshot(request).await.unwrap();
            let status = response.status();
            let headers = response.headers().clone();
            (status, headers)
        }
    };

    let (status, headers) = send("anthropic/claude-fable-5-1").await;
    assert_eq!(status, StatusCode::OK);
    let gap_served = pq_header(&headers, "x-aegis-model").to_string();
    assert_ne!(gap_served, "anthropic/claude-fable-5-1");

    // An outage: Anthropic's circuit is open — in the process-wide breaker the legacy
    // router reads, and in routing v2's per-credential one for this organisation's own key
    // (`engine::routing::health`), which is the book v2 decides a named model on since
    // another tenant's incident must not substitute this tenant's (A-018, track R review
    // round 1).
    for _ in 0..aegis_gateway::engine::fallback::FAILURE_THRESHOLD {
        state.health.record_failure("anthropic");
    }
    for _ in 0..5 {
        state.routing_v2.health.record(
            "anthropic",
            &scope,
            aegis_gateway::engine::routing::health::CallOutcome::ProviderError,
            std::time::Instant::now(),
        );
    }
    let (status, headers) = send("anthropic/claude-sonnet-4-6").await;
    assert_eq!(status, StatusCode::OK);
    let outage_served = pq_header(&headers, "x-aegis-model").to_string();
    assert!(!outage_served.starts_with("anthropic/"), "{outage_served}");
    assert_eq!(
        pq_header(&headers, "x-aegis-routing"),
        "provider_unavailable"
    );
    assert!(
        pq_header(&headers, "x-aegis-routing-explanation").contains("no savings fee"),
        "the customer is told how the substitution is billed"
    );

    let pricing = state.pricing();
    let events = pq_usage_events(&state).await;
    assert_eq!(events.len(), 2, "{events:?}");
    for (requested, served) in [
        ("anthropic/claude-fable-5-1", gap_served.as_str()),
        ("anthropic/claude-sonnet-4-6", outage_served.as_str()),
    ] {
        let event = events
            .iter()
            .find(|e| e.requested_model == requested)
            .unwrap_or_else(|| panic!("no usage event for {requested}: {events:?}"));
        assert_eq!(event.served_model, served);
        assert!(event.actual_cost_mc > 0, "{event:?}");
        // Not vacuous: billed against the requested model, as before the fix, this
        // request would have carried a savings fee.
        let tokens = aegis_gateway::types::TokenUsage {
            input_tokens: event.input_tokens,
            output_tokens: event.output_tokens,
            ..Default::default()
        };
        let requested_cost = pricing.cost_of(requested, &tokens).unwrap();
        let old = aegis_gateway::metering::savings::SavingsBreakdown::compute(
            requested_cost,
            aegis_gateway::money::MicroCents::new(event.actual_cost_mc),
            aegis_gateway::money::savings_share_basis_points("pro"),
        );
        assert!(
            old.aegis_fee.as_i64() > 0,
            "{requested}: the substitute {served} must be cheaper for this test to bite"
        );
        // The fix: no savings claimed, no fee.
        assert_eq!(event.aegis_fee_mc, 0, "{requested} -> {served}");
        assert_eq!(event.gross_savings_mc, 0, "{requested} -> {served}");
        assert_eq!(event.baseline_cost_mc, event.actual_cost_mc);
    }

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn lq004_a_404_for_an_id_the_catalogue_does_not_know_marks_nothing() {
    let Some(pool) = common::test_pool().await else {
        return skip("lq004_a_404_for_an_id_the_catalogue_does_not_know_marks_nothing");
    };
    // Fix round 2 review: every model-not-found answer was marked, unknown ids included,
    // and every org without keys of its own shares the `pool` scope — a tenant looping
    // random 1-2 KB model names grew a map every pooled request reads and parses.
    let unique = uuid::Uuid::new_v4().simple().to_string();
    let unknown = format!("gpt-nonexistent-{unique}");
    let fake = reach_fake_openai(&[]).await;
    fake.missing.lock().unwrap().insert(unknown.clone());
    let mut state = streaming_state(pool.clone(), |_| {});
    if let Some(redis) = common::test_redis_store().await {
        state.store = Arc::new(redis);
    }
    let (fixture, key) =
        org_with_byok_endpoint(&pool, &state, "reach-unknown-404", &fake.base_url).await;
    let scope = aegis_gateway::engine::reachability::credential_scope(fixture.org_id, true);

    let (status, _, body) = pq_send(
        &state,
        &key,
        "/v1/chat/completions",
        serde_json::json!({
            "model": format!("openai/{unknown}"),
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(fake.calls.lock().unwrap().as_slice(), [unknown.as_str()]);
    assert!(
        state
            .store
            .get(&format!("aegis:model_unavailable:{scope}"))
            .await
            .unwrap()
            .is_none(),
        "nothing is written for an id no surface would ever offer"
    );

    // A 404 for a model the catalogue prices still marks it.
    fake.missing.lock().unwrap().insert("gpt-4.1".to_string());
    let (status, _, body) = pq_send(
        &state,
        &key,
        "/v1/chat/completions",
        serde_json::json!({
            "model": "openai/gpt-4.1",
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let marks =
        aegis_gateway::engine::reachability::load_unavailable(state.store.as_ref(), &scope).await;
    assert_eq!(
        marks,
        ["openai/gpt-4.1".to_string()].into_iter().collect(),
        "only the priced model is marked"
    );

    let _ = state
        .store
        .del(&format!("aegis:model_unavailable:{scope}"))
        .await;
    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn lq004_adding_or_deleting_a_providers_key_clears_what_the_old_key_was_told() {
    let Some(pool) = common::test_pool().await else {
        return skip("lq004_adding_or_deleting_a_providers_key_clears_what_the_old_key_was_told");
    };
    // Fix round 2 review: only a success cleared a mark, and a non-exact request for a
    // marked model is never sent to it, so a replaced key stayed "unavailable" for a day.
    let fake = reach_fake_openai(&[]).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, _key) =
        org_with_byok_endpoint(&pool, &state, "reach-key-change", &fake.base_url).await;
    let headers = owner_session(&pool, &fixture).await;
    let scope = aegis_gateway::engine::reachability::credential_scope(fixture.org_id, true);
    let marks = || {
        let store = state.store.clone();
        let scope = scope.clone();
        async move {
            aegis_gateway::engine::reachability::load_unavailable(store.as_ref(), &scope).await
        }
    };
    let mark_both = || {
        let store = state.store.clone();
        let scope = scope.clone();
        async move {
            for model in ["openai/gpt-4.1", "google/gemini-3.8-flash"] {
                aegis_gateway::engine::reachability::mark_unavailable(
                    store.as_ref(),
                    &scope,
                    model,
                )
                .await;
            }
        }
    };

    // Deleting the OpenAI key clears OpenAI's marks and nobody else's.
    mark_both().await;
    let credential = repo::list_credentials(&pool, fixture.org_id).await.unwrap()[0].id;
    let response =
        management::delete_provider(State(state.clone()), headers.clone(), Path(credential)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        marks().await,
        ["google/gemini-3.8-flash".to_string()]
            .into_iter()
            .collect()
    );

    // So does adding one.
    mark_both().await;
    let response = management::create_provider(
        State(state.clone()),
        headers.clone(),
        Json(management::CreateCredentialRequest {
            provider: "openai".into(),
            api_key: "sk-reach-new-key".into(),
            base_url: None,
            label: None,
            is_default: None,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(
        marks().await,
        ["google/gemini-3.8-flash".to_string()]
            .into_iter()
            .collect()
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn lq004_the_credential_test_records_a_listing_only_for_the_key_requests_go_out_on() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "lq004_the_credential_test_records_a_listing_only_for_the_key_requests_go_out_on",
        );
    };
    // Fix round 2 review: dispatch spends an org's first key for a provider; testing a
    // second key, from a project with access to fewer models, recorded *its* listing as
    // the org's reach while requests kept going out on the first.
    let first = reach_fake_openai(&["gpt-4o-mini".to_string(), "gpt-4.1".to_string()]).await;
    let second = reach_fake_openai(&["gpt-4o-mini".to_string()]).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, _key) =
        org_with_byok_endpoint(&pool, &state, "reach-two-keys", &first.base_url).await;
    let first_id = repo::list_credentials(&pool, fixture.org_id).await.unwrap()[0].id;
    let second_id = reach_add_credential(&pool, &state, &fixture, "openai", &second.base_url).await;
    let headers = owner_session(&pool, &fixture).await;

    let body = body_json(
        management::test_provider(State(state.clone()), headers.clone(), Path(second_id)).await,
    )
    .await;
    assert_eq!(body["ok"], true, "{body}");
    assert!(
        repo::list_provider_model_discovery(&pool, fixture.org_id)
            .await
            .unwrap()
            .is_empty(),
        "the second key's listing does not speak for the key requests use"
    );

    let body = body_json(
        management::test_provider(State(state.clone()), headers.clone(), Path(first_id)).await,
    )
    .await;
    assert_eq!(body["ok"], true, "{body}");
    let listings = repo::list_provider_model_discovery(&pool, fixture.org_id)
        .await
        .unwrap();
    assert_eq!(listings.len(), 1);
    assert!(listings[0].1.contains(&"gpt-4.1".to_string()));

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn a_placeholder_row_another_tenants_key_discovered_is_not_in_this_tenants_catalogue() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "a_placeholder_row_another_tenants_key_discovered_is_not_in_this_tenants_catalogue",
        );
    };
    // Fix round 2 review (CLAUDE.md rule 2): the first discovery wrote every id any
    // org's key listed into the shared price list — an org's own OpenAI fine-tunes,
    // named after the org, among them — and `/api/models` now lists inactive rows too.
    let catalogue_lock = pq_catalogue_write_lock(&pool).await;
    let unique = &uuid::Uuid::new_v4().simple().to_string()[..10];
    let fine_tune = format!("ft:gpt-4o-mini:acme-{unique}:secret:abc");
    let row_id = format!("openai/{fine_tune}");
    sqlx::query(
        "INSERT INTO model_pricing
            (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
             output_cost_per_mtok_mc, context_window, is_active, source)
         VALUES ($1, 'openai', 'OPENAI (ft)', 'mid', 2500000, 10000000, 128000, false,
                 'Discovered via live openai /models endpoint 2026-09-02 — UNVERIFIED')",
    )
    .bind(&row_id)
    .execute(&pool)
    .await
    .expect("legacy discovered row");
    let fake = reach_fake_openai(&[]).await;
    let state = streaming_state(pool.clone(), |_| {});
    aegis_gateway::workers::pricing_refresh::refresh_once(&state)
        .await
        .expect("refresh");
    assert!(state.pricing().get_exact(&row_id).is_some(), "loaded");

    let (owner, _) = org_with_byok_endpoint(&pool, &state, "reach-ft-owner", &fake.base_url).await;
    let (other, _) = org_with_byok_endpoint(&pool, &state, "reach-ft-other", &fake.base_url).await;
    repo::record_provider_model_discovery(
        &pool,
        owner.org_id,
        "openai",
        &["gpt-4o-mini".to_string(), fine_tune.clone()],
    )
    .await
    .unwrap();
    let ids = |headers: HeaderMap| {
        let state = state.clone();
        async move {
            body_json(management::model_catalogue(State(state), headers).await).await["models"]
                .as_array()
                .expect("models")
                .iter()
                .map(|m| m["model_id"].as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        }
    };

    let theirs = ids(owner_session(&pool, &other).await).await;
    assert!(
        !theirs.contains(&row_id),
        "another tenant's discovery leaked"
    );
    assert!(theirs.contains(&"openai/gpt-4o-mini".to_string()));
    // The org whose key listed it sees it, and why it cannot be routed.
    let headers = owner_session(&pool, &owner).await;
    assert!(ids(headers.clone()).await.contains(&row_id));
    let entry = reach_catalogue_entry(&state, &headers, &row_id).await;
    assert_eq!(entry["unreachable_reason"], "unpriced");

    sqlx::query("DELETE FROM model_pricing WHERE model_id = $1")
        .bind(&row_id)
        .execute(&pool)
        .await
        .unwrap();
    drop(catalogue_lock);
    cleanup(&pool, &owner).await;
    cleanup(&pool, &other).await;
}

// ---------------------------------------------------------------------------------------
// Reachability, track Q review round 3: the fallback chain never ends on a model the
// keys cannot serve, a listing alone never substitutes a named model, listings age out
// and are refreshed by the health sweep, and nothing unpriced runs on the pooled keys.
// ---------------------------------------------------------------------------------------

/// One `/v1/chat/completions` request naming `model` with a prompt the router never
/// downgrades; returns status, the served model, the routing explanation and the body.
async fn reach_send_complex(
    state: &AppState,
    key: &str,
    model: &str,
    stream: bool,
) -> (StatusCode, String, String, String) {
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            serde_json::json!({
                "model": model,
                "messages": [{"role": "user", "content": REACH_COMPLEX_PROMPT}],
                "stream": stream
            })
            .to_string(),
        ))
        .unwrap();
    let response = build_router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let served = response
        .headers()
        .get("x-aegis-model")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let explanation = response
        .headers()
        .get("x-aegis-routing-explanation")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        served,
        explanation,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

#[tokio::test]
async fn lq004_the_fallback_chain_never_ends_on_a_named_model_the_keys_cannot_reach() {
    let Some(pool) = common::test_pool().await else {
        return skip("lq004_the_fallback_chain_never_ends_on_a_named_model_the_keys_cannot_reach");
    };
    // Track Q review round 3: OpenAI told this org's key that gpt-4.1 does not exist, so a
    // request naming it is substituted like for like. The chain still ended on gpt-4.1:
    // during an outage of the substitute (and its alternates) it made one more call, to
    // a model that 404s, refreshed the 24 h mark, and the client got "model does not
    // exist" instead of the real 503.
    let fake = reach_fake_openai(&[]).await;
    fake.missing.lock().unwrap().insert("gpt-4.1".to_string());
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) =
        org_with_byok_endpoint(&pool, &state, "reach-chain-tail", &fake.base_url).await;
    let scope = aegis_gateway::engine::reachability::credential_scope(fixture.org_id, true);
    aegis_gateway::engine::reachability::mark_unavailable(
        state.store.as_ref(),
        &scope,
        "openai/gpt-4.1",
    )
    .await;
    fake.down.store(true, Ordering::SeqCst);

    for stream in [false, true] {
        fake.calls.lock().unwrap().clear();
        let (status, _, _, body) = reach_send_complex(&state, &key, "openai/gpt-4.1", stream).await;
        let calls = fake.calls.lock().unwrap().clone();
        assert!(
            !calls.is_empty(),
            "stream={stream}: the substitute was tried"
        );
        assert!(
            calls.iter().all(|model| model != "gpt-4.1"),
            "stream={stream}: {calls:?}"
        );
        assert_ne!(status, StatusCode::OK, "stream={stream}: {body}");
        assert_ne!(status, StatusCode::NOT_FOUND, "stream={stream}: {body}");
        assert!(!body.contains("does not exist"), "stream={stream}: {body}");
    }

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn lq004_a_named_model_the_listing_lacks_is_tried_and_its_404_substitutes_it() {
    let Some(pool) = common::test_pool().await else {
        return skip("lq004_a_named_model_the_listing_lacks_is_tried_and_its_404_substitutes_it");
    };
    // Track Q review round 3 (CLAUDE.md rule 4): a listing can be hours or days old, so a
    // request naming a model the listing lacks is sent to it. The provider's own 404 marks
    // it, and from then on a request naming it is served like for like.
    let fake = reach_fake_openai(&[]).await;
    fake.missing.lock().unwrap().insert("gpt-4.1".to_string());
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) =
        org_with_byok_endpoint(&pool, &state, "reach-listing-tried", &fake.base_url).await;
    let pricing = state.pricing();
    let listed: Vec<String> = pricing
        .all()
        .filter(|m| m.provider == "openai" && m.model_id != "openai/gpt-4.1")
        .map(|m| aegis_gateway::engine::reachability::native_id(m, &pricing).to_string())
        .collect();
    repo::record_provider_model_discovery(&pool, fixture.org_id, "openai", &listed)
        .await
        .unwrap();
    let headers = owner_session(&pool, &fixture).await;
    let entry = reach_catalogue_entry(&state, &headers, "openai/gpt-4.1").await;
    assert_eq!(entry["unreachable_reason"], "not_listed_by_provider");

    // Named: tried, and OpenAI's answer is what the caller gets.
    let (status, _, explanation, body) =
        reach_send_complex(&state, &key, "openai/gpt-4.1", false).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{explanation}: {body}");
    assert_eq!(fake.calls.lock().unwrap().as_slice(), ["gpt-4.1"]);
    let scope = aegis_gateway::engine::reachability::credential_scope(fixture.org_id, true);
    assert!(
        aegis_gateway::engine::reachability::load_unavailable(state.store.as_ref(), &scope)
            .await
            .contains("openai/gpt-4.1")
    );
    let entry = reach_catalogue_entry(&state, &headers, "openai/gpt-4.1").await;
    assert_eq!(entry["is_reachable"], false);

    // Now OpenAI has said so: the next request naming it is substituted, never sent there.
    fake.calls.lock().unwrap().clear();
    let (status, served, explanation, body) =
        reach_send_complex(&state, &key, "openai/gpt-4.1", false).await;
    assert_eq!(status, StatusCode::OK, "{explanation}: {body}");
    let mut evidence = aegis_gateway::engine::reachability::Evidence::default();
    evidence.add_listing("openai", listed.iter().cloned());
    evidence.unavailable.insert("openai/gpt-4.1".to_string());
    assert_eq!(
        served,
        reach_cheapest_at_or_above(&state, "openai/gpt-4.1", &["openai"], &evidence),
        "{explanation}"
    );
    assert!(
        explanation.contains("does not exist for your organisation's key"),
        "{explanation}"
    );
    assert!(fake
        .calls
        .lock()
        .unwrap()
        .iter()
        .all(|model| model != "gpt-4.1"));

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn lq004_a_provider_listing_older_than_a_week_restricts_nothing() {
    let Some(pool) = common::test_pool().await else {
        return skip("lq004_a_provider_listing_older_than_a_week_restricts_nothing");
    };
    // Track Q review round 3: `discovered_at` was written and never read, so a listing
    // hid every model priced after the org's last credential test, indefinitely.
    let fake = reach_fake_openai(&[]).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) =
        org_with_byok_endpoint(&pool, &state, "reach-listing-age", &fake.base_url).await;
    repo::record_provider_model_discovery(
        &pool,
        fixture.org_id,
        "openai",
        &["gpt-4o-mini".to_string()],
    )
    .await
    .unwrap();
    let headers = owner_session(&pool, &fixture).await;
    let age = |days: i32| {
        let pool = pool.clone();
        async move {
            sqlx::query(
                "UPDATE provider_model_discovery
                 SET discovered_at = NOW() - make_interval(days => $2) WHERE org_id = $1",
            )
            .bind(fixture.org_id)
            .bind(days)
            .execute(&pool)
            .await
            .unwrap();
        }
    };

    // Inside the bound the listing narrows reach.
    age(aegis_gateway::engine::reachability::LISTING_MAX_AGE_DAYS - 1).await;
    let entry = reach_catalogue_entry(&state, &headers, "openai/gpt-4.1").await;
    assert_eq!(entry["unreachable_reason"], "not_listed_by_provider");
    assert!(!reach_listed_ids(&state, Some(&key), "")
        .await
        .contains(&"openai/gpt-4.1".to_string()));

    // Past it, it restricts nothing: the model is reachable and offered again.
    age(aegis_gateway::engine::reachability::LISTING_MAX_AGE_DAYS + 1).await;
    assert!(repo::list_provider_model_discovery(&pool, fixture.org_id)
        .await
        .unwrap()
        .is_empty());
    let entry = reach_catalogue_entry(&state, &headers, "openai/gpt-4.1").await;
    assert_eq!(entry["is_reachable"], true, "{entry}");
    assert!(reach_listed_ids(&state, Some(&key), "")
        .await
        .contains(&"openai/gpt-4.1".to_string()));

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn lq004_the_health_sweep_refreshes_the_dispatch_keys_listing_and_creates_none() {
    let Some(pool) = common::test_pool().await else {
        return skip("lq004_the_health_sweep_refreshes_the_dispatch_keys_listing_and_creates_none");
    };
    // Track Q review round 3: the sweep already GETs every credential's `/models` every
    // few hours and threw the body away, so only a manual Test ever recorded a listing,
    // and a model priced or granted after it stayed hidden until someone tested again.
    let first = reach_fake_openai(&["gpt-4o-mini".to_string(), "gpt-4.1".to_string()]).await;
    let second = reach_fake_openai(&["gpt-4o-mini".to_string()]).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, _key) =
        org_with_byok_endpoint(&pool, &state, "reach-sweep-listing", &first.base_url).await;
    let second_id = reach_add_credential(&pool, &state, &fixture, "openai", &second.base_url).await;
    let credentials = repo::list_credentials(&pool, fixture.org_id).await.unwrap();
    let dispatch = credentials.iter().find(|c| c.id != second_id).unwrap();
    let other = credentials.iter().find(|c| c.id == second_id).unwrap();
    let sweep = |credential: &repo::ProviderCredential, is_dispatch_key: bool| {
        let (state, credential) = (state.clone(), credential.clone());
        async move {
            aegis_gateway::workers::provider_health::sweep_credential(
                &state,
                &credential,
                is_dispatch_key,
            )
            .await
        }
    };
    let listings = || {
        let pool = pool.clone();
        async move {
            repo::list_provider_model_discovery(&pool, fixture.org_id)
                .await
                .unwrap()
        }
    };

    // No credential test, no listing: the sweep does not create one, so the org's reach
    // is not narrowed by a listing nobody looked at.
    assert_eq!(sweep(dispatch, true).await, Some(true));
    assert!(listings().await.is_empty());

    // What a Test recorded long ago, before the key gained gpt-4.1.
    repo::record_provider_model_discovery(
        &pool,
        fixture.org_id,
        "openai",
        &["gpt-4o-mini".to_string()],
    )
    .await
    .unwrap();

    // The second key is not the one requests go out on: its listing never speaks for
    // the org, even if the sweep took it for the dispatch key (the write checks).
    for claimed in [false, true] {
        assert_eq!(sweep(other, claimed).await, Some(true));
        let now = listings().await;
        assert_eq!(now.len(), 1);
        assert_eq!(now[0].1, ["gpt-4o-mini"]);
    }

    // The dispatch key's sweep refreshes the listing with what it lists now.
    assert_eq!(sweep(dispatch, true).await, Some(true));
    let now = listings().await;
    assert_eq!(now.len(), 1);
    assert!(now[0].1.contains(&"gpt-4.1".to_string()), "{now:?}");
    let headers = owner_session(&pool, &fixture).await;
    let entry = reach_catalogue_entry(&state, &headers, "openai/gpt-4.1").await;
    assert_eq!(entry["is_reachable"], true, "{entry}");

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn pq015_an_unpriced_model_is_refused_on_the_pooled_keys_and_passed_through_on_byok() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "pq015_an_unpriced_model_is_refused_on_the_pooled_keys_and_passed_through_on_byok",
        );
    };
    // Track Q review round 3: discovery records a newly listed id as "discovered,
    // unpriced", so the table cannot price it. An organisation on the platform's pooled
    // keys naming it was served on a key Aegis pays for and metered at $0, past the plan
    // ceiling and the budget projection. ASSUMPTION (for the founder): refused on the
    // pool; an organisation on its own keys keeps the passthrough, as it pays its provider.
    // The mock provider stands in for a pooled provider so no real API is ever called.
    let mock = Arc::new(aegis_gateway::providers::mock::MockProvider::returning(
        "ok",
    ));
    let mut registry = aegis_gateway::providers::ProviderRegistry::with_builtins();
    registry.register(mock.clone());
    let state = AppState {
        providers: Arc::new(registry),
        ..streaming_state(pool.clone(), |config| {
            config
                .shared_provider_keys
                .insert("mock".into(), vec!["pooled-mock-key".into()]);
        })
    };
    let unique = &uuid::Uuid::new_v4().simple().to_string()[..10];
    let unpriced = format!("mock/discovered-{unique}");
    assert!(state.pricing().billing_row(&unpriced).is_none());

    // No key of its own: the pooled keys.
    let pooled = create_org(&pool, "reach-pooled-unpriced").await;
    let (pooled_key, _) = create_key(&pool, &pooled, "reach-pooled-unpriced").await;
    for hint in [None, Some("passthrough")] {
        let mut request = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("authorization", format!("Bearer {pooled_key}"))
            .header("content-type", "application/json");
        if let Some(hint) = hint {
            request = request.header("x-aegis-routing-hint", hint);
        }
        let response = build_router(state.clone())
            .oneshot(
                request
                    .body(axum::body::Body::from(
                        serde_json::json!({
                            "model": unpriced,
                            "messages": [{"role": "user", "content": "hi"}]
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN, "hint {hint:?}");
        let body = body_json(response).await;
        assert!(
            body.to_string().contains("no price on this platform"),
            "{body}"
        );
    }
    assert_eq!(mock.call_count(), 0, "nothing reached the pooled provider");

    // Its own key for the provider: passed through as named, billed nothing rather than
    // a made-up price (PQ-006).
    let (byok, byok_key) = org_with_byok_provider_endpoint(
        &pool,
        &state,
        "reach-byok-unpriced",
        "mock",
        "http://mock.invalid",
    )
    .await;
    let (status, headers, body) = pq_send(
        &state,
        &byok_key,
        "/v1/chat/completions",
        serde_json::json!({"model": unpriced, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(pq_header(&headers, "x-aegis-model"), unpriced);
    assert_eq!(mock.call_count(), 1);
    let events = pq_usage_events(&state).await;
    assert_eq!(events.last().unwrap().actual_cost_mc, 0);

    cleanup(&pool, &pooled).await;
    cleanup(&pool, &byok).await;
}

#[tokio::test]
async fn pq015_a_named_unverified_model_is_refused_on_the_pooled_keys_by_routing_v2() {
    let Some(pool) = common::test_pool().await else {
        return skip("pq015_a_named_unverified_model_is_refused_on_the_pooled_keys_by_routing_v2");
    };
    // Track R review round 1: routing v2's named-model passthrough
    // (`pipeline_v2::named_model_route`) skipped `refuse_unpriced_model_on_the_pool`,
    // which the `Directive::Exact` branch and the legacy router both apply. A row whose
    // price is a placeholder (`UNVERIFIED`, `LEGACY_DISCOVERED`) *is* loaded, unlike a
    // "discovered, unpriced" one, so `pricing.get` found it, `servable` was true with
    // `Unpriced` among the reasons, and the request was dispatched on Aegis's own key and
    // metered at $0 — the hole the release 2a guard exists to close.
    let catalogue_lock = pq_catalogue_write_lock(&pool).await;
    let unique = &uuid::Uuid::new_v4().simple().to_string()[..10];
    let unverified = format!("mock/unverified-{unique}");
    sqlx::query(
        "INSERT INTO model_pricing
            (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
             output_cost_per_mtok_mc, context_window, is_active, source)
         VALUES ($1, 'mock', 'MOCK (unverified)', 'mid', 2500000, 10000000, 128000, true, $2)",
    )
    .bind(&unverified)
    .bind(format!(
        "listed 2026-10-20 — {}",
        aegis_gateway::metering::pricing::UNVERIFIED
    ))
    .execute(&pool)
    .await
    .expect("an unverified row");

    let mock = Arc::new(aegis_gateway::providers::mock::MockProvider::returning(
        "ok",
    ));
    let mut registry = aegis_gateway::providers::ProviderRegistry::with_builtins();
    registry.register(mock.clone());
    let state = AppState {
        providers: Arc::new(registry),
        ..streaming_state(pool.clone(), |config| {
            config
                .shared_provider_keys
                .insert("mock".into(), vec!["pooled-mock-key".into()]);
        })
    };
    aegis_gateway::workers::pricing_refresh::refresh_once(&state)
        .await
        .expect("refresh");
    let row = state
        .pricing()
        .get(&unverified)
        .expect("the unverified row is loaded, so the planner can see it")
        .clone();
    assert!(aegis_gateway::engine::reachability::is_unpriced(&row));

    // A pooled-keys org naming it: refused, with nothing dispatched and no usage record.
    let pooled = create_org(&pool, "r-pooled-unverified").await;
    let (pooled_key, _) = create_key(&pool, &pooled, "r-pooled-unverified").await;
    let (status, _, body) = pq_send(
        &state,
        &pooled_key,
        "/v1/chat/completions",
        serde_json::json!({"model": unverified, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(
        body.to_string()
            .contains("no verified price on this platform"),
        "{body}"
    );
    assert_eq!(mock.call_count(), 0, "nothing reached the pooled provider");

    // Its own key for the provider: passed through as named, as the legacy router does.
    let (byok, byok_key) = org_with_byok_provider_endpoint(
        &pool,
        &state,
        "r-byok-unverified",
        "mock",
        "http://mock.invalid",
    )
    .await;
    let (status, headers, body) = pq_send(
        &state,
        &byok_key,
        "/v1/chat/completions",
        serde_json::json!({"model": unverified, "messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(pq_header(&headers, "x-aegis-model"), unverified);
    assert_eq!(mock.call_count(), 1);

    sqlx::query("DELETE FROM model_pricing WHERE model_id = $1")
        .bind(&unverified)
        .execute(&pool)
        .await
        .unwrap();
    drop(catalogue_lock);
    cleanup(&pool, &pooled).await;
    cleanup(&pool, &byok).await;
}

// ---------------------------------------------------------------------------------------
// Reachability, track Q review round 3 fix: on the shared `pool` scope no tenant can place
// a mark for another. Only HTTP 404/410 opening with the provider's own not-found sentence
// about the id it was sent counts, and under `pool` only the gateway's own probe confirms.
// ---------------------------------------------------------------------------------------

/// What [`reach_fake_scripted`] answers a chat completion with: `Some((status, message))`
/// for an OpenAI-shaped error, `None` for a success.
type ReachScript =
    Arc<std::sync::Mutex<Box<dyn Fn(&serde_json::Value) -> Option<(StatusCode, String)> + Send>>>;

/// A loopback OpenAI whose answer to each `/v1/chat/completions` body the test scripts.
/// Every body received is recorded.
async fn reach_fake_scripted() -> (
    String,
    ReachScript,
    Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address");
    let script: ReachScript = Arc::new(std::sync::Mutex::new(Box::new(|_| None)));
    let bodies = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (script_in, bodies_in) = (script.clone(), bodies.clone());
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move |Json(body): Json<serde_json::Value>| {
            let (script, bodies) = (script_in.clone(), bodies_in.clone());
            async move {
                bodies.lock().unwrap().push(body.clone());
                let model = body["model"].as_str().unwrap_or_default().to_string();
                let answer = (script.lock().unwrap())(&body);
                match answer {
                    Some((status, message)) => axum::response::IntoResponse::into_response((
                        status,
                        Json(serde_json::json!({"error": {
                            "message": message, "type": "invalid_request_error"
                        }})),
                    )),
                    None => axum::response::IntoResponse::into_response(Json(serde_json::json!({
                        "id": "chatcmpl-reach", "object": "chat.completion", "model": model,
                        "choices": [{"index": 0,
                                     "message": {"role": "assistant", "content": "ok"},
                                     "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 10, "completion_tokens": 5,
                                  "total_tokens": 15}
                    }))),
                }
            }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}/v1"), script, bodies)
}

/// The OpenAI adapter with its default base URL moved to a loopback fake: the pooled keys
/// carry no base URL, so this is how a pooled request (and the gateway's confirmation
/// probe) reaches a fake instead of the real API.
struct ReachPooledOpenAi {
    base_url: &'static str,
}

#[async_trait::async_trait]
impl aegis_gateway::providers::Provider for ReachPooledOpenAi {
    fn id(&self) -> &'static str {
        "openai"
    }
    fn supported_models(&self) -> &[&'static str] {
        &[]
    }
    fn default_base_url(&self) -> &'static str {
        self.base_url
    }
    fn build_body(
        &self,
        request: &aegis_gateway::types::NormalizedRequest,
        model: &str,
    ) -> serde_json::Value {
        aegis_gateway::providers::openai::OpenAiProvider.build_body(request, model)
    }
    fn parse_response(
        &self,
        body: &serde_json::Value,
    ) -> aegis_gateway::error::Result<aegis_gateway::types::NormalizedResponse> {
        aegis_gateway::providers::openai::OpenAiProvider.parse_response(body)
    }
    fn parse_stream_chunk(
        &self,
        data: &str,
    ) -> aegis_gateway::error::Result<Option<aegis_gateway::types::StreamChunk>> {
        aegis_gateway::providers::openai::OpenAiProvider.parse_stream_chunk(data)
    }
    fn chat_path(&self, model: &str) -> String {
        aegis_gateway::providers::openai::OpenAiProvider.chat_path(model)
    }
    fn auth_headers(
        &self,
        credential: &aegis_gateway::providers::Credential,
    ) -> Vec<(String, String)> {
        aegis_gateway::providers::openai::OpenAiProvider.auth_headers(credential)
    }
    async fn chat_stream(
        &self,
        http: &reqwest::Client,
        request: &aegis_gateway::types::NormalizedRequest,
        model: &str,
        credential: &aegis_gateway::providers::Credential,
        timeouts: aegis_gateway::providers::StreamTimeouts,
        idempotency_key: Option<&str>,
    ) -> aegis_gateway::error::Result<aegis_gateway::providers::ChunkStream> {
        let at_fake = aegis_gateway::providers::Credential::with_base_url(
            credential.api_key.clone(),
            self.base_url,
        );
        aegis_gateway::providers::openai::OpenAiProvider
            .chat_stream(http, request, model, &at_fake, timeouts, idempotency_key)
            .await
    }
}

/// A state whose only pooled provider is OpenAI, on one pooled key unique to this run, at
/// `base_url`. Its own in-memory store, so no other test's `pool` marks can meet its own.
/// Returns the state and that key's fingerprint.
fn reach_pooled_state(pool: &PgPool, base_url: &str) -> (AppState, String) {
    use aegis_gateway::providers::Provider as _;
    let pooled_key = format!("sk-pool-reach-{}", uuid::Uuid::new_v4().simple());
    let fingerprint = aegis_gateway::engine::reachability::key_fingerprint(&pooled_key);
    let adapter = ReachPooledOpenAi {
        base_url: Box::leak(base_url.to_string().into_boxed_str()),
    };
    assert_eq!(adapter.id(), "openai");
    let mut registry = aegis_gateway::providers::ProviderRegistry::with_builtins();
    registry.register(Arc::new(adapter));
    let state = AppState {
        providers: Arc::new(registry),
        ..streaming_state(pool.clone(), |config| {
            config.shared_provider_keys.clear();
            config
                .shared_provider_keys
                .insert("openai".into(), vec![pooled_key]);
        })
    };
    (state, fingerprint)
}

/// Whether a chat body is the gateway's own confirmation probe
/// (`reachability::confirmation_probe`).
fn reach_is_probe(body: &serde_json::Value) -> bool {
    body["messages"][0]["content"] == "ping" && body["messages"].as_array().map(Vec::len) == Some(1)
}

#[tokio::test]
async fn lq004_a_400_echoing_model_not_found_from_one_pooled_tenant_marks_nothing_for_another() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "lq004_a_400_echoing_model_not_found_from_one_pooled_tenant_marks_nothing_for_another",
        );
    };
    // Track Q review round 3 (both reviewers' must-fix): a Free-plan org on the pooled
    // keys sent fields whose values OpenAI echoes in its 400 — an unknown top-level key
    // (forwarded verbatim through `extra`) and a `response_format` type. The message then
    // held `model_not_found` and the model id, which counted as "no such model" on any
    // status, and the `pool` mark took gpt-4o-mini away from every pooled organisation for
    // 24 h. No real provider is called: the pooled key points at a loopback fake.
    let (base_url, script, bodies) = reach_fake_scripted().await;
    *script.lock().unwrap() = Box::new(|body: &serde_json::Value| {
        if body.get("model_not_found_gpt-4o-mini").is_some() {
            return Some((
                StatusCode::BAD_REQUEST,
                "Unrecognized request argument supplied: model_not_found_gpt-4o-mini".into(),
            ));
        }
        let format = body["response_format"]["type"].as_str()?;
        (format != "text").then(|| {
            (
                StatusCode::BAD_REQUEST,
                format!(
                    "Invalid value: '{format}'. Supported values are: 'text', 'json_object', \
                     and 'json_schema'."
                ),
            )
        })
    });
    let (state, fingerprint) = reach_pooled_state(&pool, &base_url);
    let attacker = create_org(&pool, "reach-pool-echo-a").await;
    let (attacker_key, _) = create_key(&pool, &attacker, "reach-pool-echo-a").await;
    let victim = create_org(&pool, "reach-pool-echo-b").await;
    let (victim_key, _) = create_key(&pool, &victim, "reach-pool-echo-b").await;

    for (i, extra) in [
        serde_json::json!({"model_not_found_gpt-4o-mini": 1}),
        serde_json::json!({"response_format": {"type": "model_not_found gpt-4o-mini"}}),
    ]
    .into_iter()
    .enumerate()
    {
        let mut body = serde_json::json!({
            "model": "openai/gpt-4o-mini",
            "messages": [{"role": "user", "content": format!("{REACH_COMPLEX_PROMPT} ({i})")}]
        });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (status, _, response) =
            pq_send(&state, &attacker_key, "/v1/chat/completions", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    }
    let sent = bodies.lock().unwrap().clone();
    assert_eq!(
        sent.len(),
        2,
        "both requests reached the provider: {sent:?}"
    );
    assert!(
        !sent.iter().any(reach_is_probe),
        "a 400 is not even a reason to probe"
    );

    // Nothing is marked on the pool...
    let marks =
        aegis_gateway::engine::reachability::load_unavailable(state.store.as_ref(), "pool").await;
    assert!(marks.is_empty(), "{marks:?}");
    assert!(
        !marks.contains(&aegis_gateway::engine::reachability::mark_entry(
            "openai/gpt-4o-mini",
            Some(&fingerprint)
        ))
    );
    // ...so another pooled organisation still sees, lists and is served gpt-4o-mini.
    let headers = owner_session(&pool, &victim).await;
    let entry = reach_catalogue_entry(&state, &headers, "openai/gpt-4o-mini").await;
    assert_eq!(entry["is_reachable"], true, "{entry}");
    assert!(entry["unreachable_reason"].is_null(), "{entry}");
    assert!(reach_listed_ids(&state, Some(&victim_key), "")
        .await
        .contains(&"openai/gpt-4o-mini".to_string()));
    let (status, served, explanation, body) =
        reach_send_complex(&state, &victim_key, "openai/gpt-4o-mini", false).await;
    assert_eq!(status, StatusCode::OK, "{explanation}: {body}");
    assert_eq!(served, "openai/gpt-4o-mini", "{explanation}");
    assert_eq!(
        bodies.lock().unwrap().last().unwrap()["model"],
        "gpt-4o-mini"
    );

    cleanup(&pool, &attacker).await;
    cleanup(&pool, &victim).await;
}

#[tokio::test]
async fn lq004_on_the_pooled_keys_only_the_gateways_own_probe_confirms_a_model_not_found() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "lq004_on_the_pooled_keys_only_the_gateways_own_probe_confirms_a_model_not_found",
        );
    };
    // Track Q review round 3: under `pool` an answer to a tenant's request is shaped by what
    // that tenant sent, and the mark it places is read by every pooled organisation. The
    // request's not-found answer is only a reason to ask; the gateway asks the pooled key
    // itself with a request it composes, and only that answer marks the model.
    let (base_url, script, bodies) = reach_fake_scripted().await;
    let (state, fingerprint) = reach_pooled_state(&pool, &base_url);
    let first = common::create_org_on_plan(&pool, "reach-pool-probe-a", "pro").await;
    let (first_key, _) = create_key(&pool, &first, "reach-pool-probe-a").await;
    let other = common::create_org_on_plan(&pool, "reach-pool-probe-b", "pro").await;
    let (other_key, _) = create_key(&pool, &other, "reach-pool-probe-b").await;
    let other_headers = owner_session(&pool, &other).await;
    let pool_marks = || {
        let store = state.store.clone();
        async move {
            aegis_gateway::engine::reachability::load_unavailable(store.as_ref(), "pool").await
        }
    };
    let entry =
        |model: &str| aegis_gateway::engine::reachability::mark_entry(model, Some(&fingerprint));
    let ask = |key: String, model: &'static str, prompt: &'static str| {
        let state = state.clone();
        async move {
            pq_send(
                &state,
                &key,
                "/v1/chat/completions",
                serde_json::json!({
                    "model": model,
                    "messages": [{"role": "user", "content": prompt}]
                }),
            )
            .await
        }
    };

    // 1. The tenant's request gets a not-found answer the pooled key does not stand by:
    //    the probe succeeds, so nothing is marked and every pooled org keeps the model.
    *script.lock().unwrap() = Box::new(|body: &serde_json::Value| {
        (body["model"] == "gpt-4o-mini" && !reach_is_probe(body)).then(|| {
            (
                StatusCode::NOT_FOUND,
                "The model `gpt-4o-mini` does not exist or you do not have access to it.".into(),
            )
        })
    });
    let (status, _, response) =
        ask(first_key.clone(), "openai/gpt-4o-mini", "Name a colour.").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{response}");
    let sent = bodies.lock().unwrap().clone();
    assert_eq!(sent.len(), 2, "the request and one probe: {sent:?}");
    assert!(reach_is_probe(&sent[1]) && sent[1]["model"] == "gpt-4o-mini");
    assert!(
        !reach_is_probe(&sent[0]),
        "the probe carries nothing of the request"
    );
    assert!(!pool_marks().await.contains(&entry("openai/gpt-4o-mini")));
    let mini = reach_catalogue_entry(&state, &other_headers, "openai/gpt-4o-mini").await;
    assert_eq!(mini["is_reachable"], true, "{mini}");
    // A repeat inside the probe interval does not probe again.
    let (status, _, _) = ask(first_key.clone(), "openai/gpt-4o-mini", "Name a fruit.").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(bodies.lock().unwrap().len(), 3);

    // 2. The pooled key genuinely cannot call gpt-4.1: the probe hears the same answer, and
    //    the model is unavailable for every pooled organisation.
    *script.lock().unwrap() = Box::new(|body: &serde_json::Value| {
        (body["model"] == "gpt-4.1").then(|| {
            (
                StatusCode::NOT_FOUND,
                "The model `gpt-4.1` does not exist or you do not have access to it.".into(),
            )
        })
    });
    bodies.lock().unwrap().clear();
    let (status, _, response) = ask(first_key.clone(), "openai/gpt-4.1", "Name a city.").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{response}");
    let sent = bodies.lock().unwrap().clone();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(reach_is_probe(&sent[1]));
    assert!(pool_marks().await.contains(&entry("openai/gpt-4.1")));
    assert!(state.health.is_available("openai"), "never a circuit event");
    let gpt_4_1 = reach_catalogue_entry(&state, &other_headers, "openai/gpt-4.1").await;
    assert_eq!(gpt_4_1["is_reachable"], false);
    assert_eq!(gpt_4_1["unreachable_reason"], "unavailable");
    assert!(!reach_listed_ids(&state, Some(&other_key), "")
        .await
        .contains(&"openai/gpt-4.1".to_string()));
    // Another pooled org naming it is served like for like, told whose key it was.
    bodies.lock().unwrap().clear();
    let (status, served, explanation, body) =
        reach_send_complex(&state, &other_key, "openai/gpt-4.1", false).await;
    assert_eq!(status, StatusCode::OK, "{explanation}: {body}");
    assert_ne!(served, "openai/gpt-4.1", "{explanation}");
    assert!(
        explanation.contains("does not exist for the platform's shared key"),
        "{explanation}"
    );
    assert!(bodies
        .lock()
        .unwrap()
        .iter()
        .all(|body| body["model"] != "gpt-4.1"));

    // 3. Access granted: the next success on the pooled key clears the mark for everyone.
    *script.lock().unwrap() = Box::new(|_| None);
    let (status, _, response) = ask(first_key.clone(), "openai/gpt-4.1", "Name a river.").await;
    assert_eq!(status, StatusCode::OK, "{response}");
    assert!(!pool_marks().await.contains(&entry("openai/gpt-4.1")));
    let gpt_4_1 = reach_catalogue_entry(&state, &other_headers, "openai/gpt-4.1").await;
    assert_eq!(gpt_4_1["is_reachable"], true, "{gpt_4_1}");

    cleanup(&pool, &first).await;
    cleanup(&pool, &other).await;
}

#[tokio::test]
async fn lq004_a_404_for_the_dispatched_model_on_a_tenants_own_key_marks_only_that_tenant() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "lq004_a_404_for_the_dispatched_model_on_a_tenants_own_key_marks_only_that_tenant",
        );
    };
    // Track Q review round 3: under an organisation's own scope the provider's not-found
    // answer marks at once (only that organisation hears it), but only when it is about
    // exactly the id that was sent, and never for anyone else.
    let (base_url, script, bodies) = reach_fake_scripted().await;
    let mut state = streaming_state(pool.clone(), |_| {});
    if let Some(redis) = common::test_redis_store().await {
        state.store = Arc::new(redis);
    }
    let (org_a, key_a) = org_with_byok_endpoint(&pool, &state, "reach-own-404-a", &base_url).await;
    let (org_b, _key_b) = org_with_byok_endpoint(&pool, &state, "reach-own-404-b", &base_url).await;
    let scope_a = aegis_gateway::engine::reachability::credential_scope(org_a.org_id, true);
    let scope_b = aegis_gateway::engine::reachability::credential_scope(org_b.org_id, true);
    let marks = |scope: String| {
        let store = state.store.clone();
        async move {
            aegis_gateway::engine::reachability::load_unavailable(store.as_ref(), &scope).await
        }
    };
    let pool_before = marks("pool".to_string()).await;
    let ask = |prompt: &'static str| {
        let (state, key) = (state.clone(), key_a.clone());
        async move {
            pq_send(
                &state,
                &key,
                "/v1/chat/completions",
                serde_json::json!({
                    "model": "openai/gpt-4.1",
                    "messages": [{"role": "user", "content": prompt}]
                }),
            )
            .await
        }
    };

    // A 404 about another model than the one sent marks nothing.
    *script.lock().unwrap() = Box::new(|_| {
        Some((
            StatusCode::NOT_FOUND,
            "The model `gpt-4.1-mini` does not exist or you do not have access to it.".into(),
        ))
    });
    let (status, _, _) = ask("Name a planet.").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(marks(scope_a.clone()).await.is_empty());

    // The provider's own sentence about the id it was sent marks org A's scope only, with
    // no probe.
    *script.lock().unwrap() = Box::new(|_| {
        Some((
            StatusCode::NOT_FOUND,
            "The model `gpt-4.1` does not exist or you do not have access to it.".into(),
        ))
    });
    bodies.lock().unwrap().clear();
    let (status, _, _) = ask("Name a star.").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        marks(scope_a.clone()).await,
        ["openai/gpt-4.1".to_string()].into_iter().collect()
    );
    assert!(marks(scope_b).await.is_empty());
    assert_eq!(marks("pool".to_string()).await, pool_before);
    assert!(!bodies.lock().unwrap().iter().any(reach_is_probe));

    let _ = state
        .store
        .del(&format!("aegis:model_unavailable:{scope_a}"))
        .await;
    cleanup(&pool, &org_a).await;
    cleanup(&pool, &org_b).await;
}

#[tokio::test]
async fn lq004_a_listing_longer_than_any_real_one_is_neither_recorded_nor_refreshed() {
    let Some(pool) = common::test_pool().await else {
        return skip("lq004_a_listing_longer_than_any_real_one_is_neither_recorded_nor_refreshed");
    };
    // Track Q review round 3: a custom endpoint's `/models` is a server the tenant controls;
    // every id it lists became a probe candidate, a discovery row and part of a listing read
    // on every request, and the sweep read it on every replica. Past the cap it is ignored.
    let unique = &uuid::Uuid::new_v4().simple().to_string()[..10];
    let prefix = format!("gpt-reach-cap-{unique}");
    let listed: Vec<String> = (0..=aegis_gateway::engine::reachability::MAX_LISTED_IDS)
        .map(|i| format!("{prefix}-{i}"))
        .collect();
    let fake = reach_fake_openai(&listed).await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, _key) =
        org_with_byok_endpoint(&pool, &state, "reach-listing-cap", &fake.base_url).await;
    let credential = repo::list_credentials(&pool, fixture.org_id).await.unwrap()[0].clone();
    let headers = owner_session(&pool, &fixture).await;

    let body = body_json(
        management::test_provider(State(state.clone()), headers.clone(), Path(credential.id)).await,
    )
    .await;
    assert_eq!(body["ok"], true, "{body}");
    assert!(repo::list_provider_model_discovery(&pool, fixture.org_id)
        .await
        .unwrap()
        .is_empty());
    let (rows,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM model_pricing WHERE model_id LIKE $1")
            .bind(format!("openai/{prefix}-%"))
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rows, 0, "no discovery row for an over-long listing");

    // The sweep does not replace a recorded listing with it either.
    repo::record_provider_model_discovery(
        &pool,
        fixture.org_id,
        "openai",
        &["gpt-4o-mini".to_string()],
    )
    .await
    .unwrap();
    assert_eq!(
        aegis_gateway::workers::provider_health::sweep_credential(&state, &credential, true).await,
        Some(true)
    );
    let now = repo::list_provider_model_discovery(&pool, fixture.org_id)
        .await
        .unwrap();
    assert_eq!(now.len(), 1);
    assert_eq!(now[0].1, ["gpt-4o-mini"]);

    sqlx::query("DELETE FROM model_pricing WHERE model_id LIKE $1")
        .bind(format!("openai/{prefix}-%"))
        .execute(&pool)
        .await
        .unwrap();
    cleanup(&pool, &fixture).await;
}

/// A-033: turning zero retention on, and `POST /api/cache/purge`, must remove the content
/// from every tier — not only from Redis, which is all the switch used to clear.
#[tokio::test]
async fn a033_purging_and_zero_retention_clear_every_cache_tier() {
    let Some((state, pool)) = setup().await else {
        return skip("a033_purging_and_zero_retention_clear_every_cache_tier");
    };
    let fixture = common::create_org_on_plan(&pool, "a033-purge", "pro").await;
    let headers = owner_session(&pool, &fixture).await;

    // One durable row and one hot entry for this organisation, as a served answer leaves.
    let response = aegis_gateway::types::NormalizedResponse {
        id: "r".into(),
        model: "openai/gpt-4o-mini".into(),
        content: "Canberra.".into(),
        finish_reason: Some("stop".into()),
        tool_calls: None,
        usage: aegis_gateway::types::TokenUsage {
            input_tokens: 5,
            output_tokens: 5,
            ..Default::default()
        },
        raw: None,
    };
    let seed = |state: &AppState| {
        let state = state.clone();
        let response = response.clone();
        async move {
            let fingerprint = aegis_gateway::cache::fingerprint::Fingerprint::v2("a033");
            aegis_gateway::cache::durable::DurableCache::new(
                state.db.as_ref().unwrap(),
                state.config.master_keys(),
                7,
            )
            .promote(
                fingerprint.as_str(),
                fixture.org_id,
                false,
                &response,
                "openai/gpt-4o-mini",
            )
            .await
            .expect("durable write");
            aegis_gateway::cache::exact::ExactCache::new(
                state.store.as_ref(),
                Duration::from_secs(300),
            )
            .put_by_fingerprint(
                &fingerprint,
                fixture.org_id,
                false,
                &response,
                "openai/gpt-4o-mini",
            )
            .await
            .expect("redis write");
            fingerprint
        }
    };
    let durable = |state: &AppState, fingerprint: String| {
        let state = state.clone();
        async move {
            aegis_gateway::cache::durable::DurableCache::new(
                state.db.as_ref().unwrap(),
                state.config.master_keys(),
                7,
            )
            .get(&fingerprint, fixture.org_id, false)
            .await
            .expect("durable read")
        }
    };

    let fingerprint = seed(&state).await;
    assert!(
        durable(&state, fingerprint.as_str().to_string())
            .await
            .is_some(),
        "the fixture seeded a durable row"
    );

    let purge = management::purge_cache(State(state.clone()), headers.clone()).await;
    assert_eq!(purge.status(), StatusCode::OK);
    let purged = body_json(purge).await;
    assert_eq!(purged["epoch"], 1, "the epoch moved");
    assert!(purged["durable_rows"].as_u64().unwrap() >= 1);
    assert!(
        durable(&state, fingerprint.as_str().to_string())
            .await
            .is_none(),
        "the durable row is gone, not merely unaddressable"
    );
    assert!(
        aegis_gateway::cache::exact::ExactCache::new(
            state.store.as_ref(),
            Duration::from_secs(300)
        )
        .get_by_fingerprint(&fingerprint, fixture.org_id, false)
        .await
        .expect("redis read")
        .is_none(),
        "the Redis entry is gone"
    );

    // And the same when zero retention is switched on, which used to clear Redis only.
    let fingerprint = seed(&state).await;
    let response = management::update_org(
        State(state.clone()),
        headers.clone(),
        Json(serde_json::from_value(serde_json::json!({ "zero_retention": true })).unwrap()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        durable(&state, fingerprint.as_str().to_string())
            .await
            .is_none(),
        "zero retention must not leave an encrypted durable row behind (A-033)"
    );

    cleanup(&pool, &fixture).await;
}

/// A-033: a semantic store that refuses the drop is reported, through the router, as a
/// partial purge — 207 with `failed_tiers == ["semantic"]` and the epoch moved anyway.
///
/// Track R review round 4: `QdrantVectorStore::drop_collection` checks the HTTP status so a
/// refused purge reaches `failed_tiers`, and the unit path was covered, but the shape the
/// dashboard and an operator actually read was never exercised end to end. The epoch
/// assertion is the other half of the contract: a drop that failed must still invalidate
/// every key, or a partial purge would leave the old answers servable as well as stored.
#[tokio::test]
async fn a033_a_semantic_store_that_refuses_the_drop_is_reported_as_a_partial_purge() {
    let Some((state, pool)) = setup().await else {
        return skip("a033_a_semantic_store_that_refuses_the_drop_is_reported_as_a_partial_purge");
    };
    let state = AppState {
        semantic_store: Arc::new(common::UndroppableVectorStore::new()),
        ..state
    };
    let fixture = common::create_org_on_plan(&pool, "a033-partial-purge", "pro").await;
    let headers = owner_session(&pool, &fixture).await;

    let before = aegis_gateway::cache::v2::engine::read_epoch(&state, fixture.org_id).await;
    let purge = management::purge_cache(State(state.clone()), headers).await;
    assert_eq!(
        purge.status(),
        StatusCode::MULTI_STATUS,
        "a tier whose content survived is a partial purge, not a success"
    );
    let purged = body_json(purge).await;
    assert_eq!(
        purged["failed_tiers"],
        serde_json::json!(["semantic"]),
        "{purged}"
    );
    assert_eq!(
        purged["vectors_dropped"],
        serde_json::json!(false),
        "{purged}"
    );
    let after = aegis_gateway::cache::v2::engine::read_epoch(&state, fixture.org_id).await;
    assert_ne!(
        after, before,
        "the epoch still moved, so nothing stored is addressable: {purged}"
    );

    cleanup(&pool, &fixture).await;
}

/// A-033 / track R review round 5: enabling zero retention while a cache tier refuses the
/// purge returns 503 from inside the handler, *after* `repo::update_org_settings` has
/// already committed the setting — and the early return used to skip the
/// `org.settings_updated` audit row entirely. The retention change landed with no record of
/// who turned it on or when, in the one handler whose own comment says "retention toggles
/// are exactly the changes an auditor asks about", and precisely in the incident where the
/// record matters most.
#[tokio::test]
async fn a033_zero_retention_is_audited_even_when_the_purge_could_not_finish() {
    let Some((state, pool)) = setup().await else {
        return skip("a033_zero_retention_is_audited_even_when_the_purge_could_not_finish");
    };
    let state = AppState {
        semantic_store: Arc::new(common::UndroppableVectorStore::new()),
        ..state
    };
    let fixture = common::create_org_on_plan(&pool, "a033-audit-partial", "pro").await;
    let headers = owner_session(&pool, &fixture).await;

    let response = management::update_org(
        State(state.clone()),
        headers,
        Json(serde_json::from_value(serde_json::json!({ "zero_retention": true })).unwrap()),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "a purge that left content behind is still not a success"
    );

    let audit = repo::list_audit_logs(&pool, fixture.org_id, 100, 0)
        .await
        .expect("the audit log reads back");
    let entry = audit
        .iter()
        .find(|e| e.action == "org.settings_updated")
        .expect("the committed retention change is recorded whatever the purge did");
    assert_eq!(
        entry.user_id,
        Some(fixture.user_id),
        "the actor is recorded"
    );
    let metadata = entry.metadata.clone().unwrap_or_default();
    assert_eq!(
        metadata["zero_retention"],
        serde_json::json!(true),
        "{metadata}"
    );
    assert_eq!(
        metadata["purge_failed_tiers"],
        serde_json::json!(["semantic"]),
        "and the row says what the purge could not remove: {metadata}"
    );

    cleanup(&pool, &fixture).await;
}

/// LQ-022: only an owner or admin may purge an organisation's cache. A gateway API key is
/// not a dashboard session, and no session at all is not an owner.
#[tokio::test]
async fn lq022_purging_a_cache_needs_an_owner_session() {
    let Some((state, pool)) = setup().await else {
        return skip("lq022_purging_a_cache_needs_an_owner_session");
    };
    let fixture = common::create_org_on_plan(&pool, "lq022-purge", "pro").await;

    let response = management::purge_cache(State(state.clone()), HeaderMap::new()).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let (token, _) = create_key(&pool, &fixture, "purge-key").await;
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::AUTHORIZATION,
        axum::http::HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    let response = management::purge_cache(State(state.clone()), headers).await;
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "an inference key authenticates but cannot administer an organisation"
    );

    // The realistic privilege escalation for a destructive org-wide route: a logged-in
    // member of the same organisation. `require_writer` is what refuses them, and until
    // now nothing pinned it on this route — an inference key fails on a different check,
    // so a refactor to a plain `authenticate_management` would have kept every assertion
    // above green (track R review round 3).
    let member = repo::create_user(
        &pool,
        &format!("lq022-member-{}@aegis-test.local", uuid::Uuid::new_v4()),
        Some("$argon2id$fake"),
        None,
    )
    .await
    .expect("member user");
    repo::add_member(&pool, fixture.org_id, member.id, "member", None)
        .await
        .expect("membership");
    let generated = aegis_gateway::crypto::generate_session_token();
    repo::create_session(
        &pool,
        member.id,
        &generated.hash,
        chrono::Utc::now() + chrono::Duration::days(1),
    )
    .await
    .expect("member session");
    let mut member_headers = HeaderMap::new();
    member_headers.insert(
        axum::http::header::COOKIE,
        axum::http::HeaderValue::from_str(&format!("aegis_session={}", generated.plaintext))
            .unwrap(),
    );
    let response = management::purge_cache(State(state.clone()), member_headers).await;
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "a member session is not an owner or admin"
    );

    // And a purge an owner *is* allowed to run does not reach another organisation's
    // epoch, which is what keeps one tenant's purge out of another's keys.
    let other = common::create_org_on_plan(&pool, "lq022-purge-other", "pro").await;
    let before = aegis_gateway::cache::v2::engine::read_epoch(&state, other.org_id).await;
    let owner = owner_session(&pool, &fixture).await;
    let purge = management::purge_cache(State(state.clone()), owner).await;
    assert_eq!(purge.status(), StatusCode::OK);
    assert_eq!(
        aegis_gateway::cache::v2::engine::read_epoch(&state, other.org_id).await,
        before,
        "another organisation's cache epoch is untouched"
    );

    let _ = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(member.id)
        .execute(&pool)
        .await;
    cleanup(&pool, &other).await;
    cleanup(&pool, &fixture).await;
}

// ---------------------------------------------------------------------------------------
// A-005: the cache key covers every content part, tool call and tool result
// ---------------------------------------------------------------------------------------

/// An OpenAI-compatible upstream that answers every chat completion with a numbered
/// answer and counts the calls, so a cache hit is visible as a missing call.
async fn a005_numbered_upstream() -> (String, Arc<AtomicUsize>) {
    let served = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let address = listener.local_addr().expect("bound address");
    let counter = Arc::clone(&served);
    let app = axum::Router::new().route(
        "/v1/chat/completions",
        axum::routing::post(move || {
            let counter = Arc::clone(&counter);
            async move {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                axum::Json(serde_json::json!({
                    "id": format!("chatcmpl-{n}"), "object": "chat.completion", "model": "gpt-4o-mini",
                    "choices": [{"index": 0, "finish_reason": "stop",
                                 "message": {"role": "assistant", "content": format!("answer {n}")}}],
                    "usage": {"prompt_tokens": 20, "completion_tokens": 3, "total_tokens": 23}
                }))
            }
        }),
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{address}/v1"), served)
}

async fn a005_send(state: &AppState, key: &str, path: &str, body: serde_json::Value) -> String {
    let request = axum::http::Request::builder()
        .method("POST")
        .uri(path)
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .expect("request builds");
    let response = build_router(state.clone())
        .oneshot(request)
        .await
        .expect("the router always answers");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    String::from_utf8_lossy(&bytes).into_owned()
}

#[tokio::test]
async fn a005_two_users_asking_the_same_question_about_different_images_get_their_own_answers() {
    let Some(pool) = common::test_pool().await else {
        return skip(
            "a005_two_users_asking_the_same_question_about_different_images_get_their_own_answers",
        );
    };
    let (base_url, served) = a005_numbered_upstream().await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) = org_with_byok_endpoint(&pool, &state, "a005-image", &base_url).await;
    let ask = |image: &str| {
        serde_json::json!({
            "model": "openai/gpt-4o-mini", "temperature": 0,
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "What does this screenshot show?"},
                {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{image}")}}
            ]}]
        })
    };

    let first = a005_send(&state, &key, "/v1/chat/completions", ask("VXNlckE=")).await;
    // The exact repeat is a cache hit: the cache is live in this test.
    let repeat = a005_send(&state, &key, "/v1/chat/completions", ask("VXNlckE=")).await;
    assert_eq!(served.load(Ordering::SeqCst), 1, "{repeat}");
    // Same words, different image: version 1 of the key hashed only the text, and served
    // the first user's answer about the first user's screenshot.
    let second = a005_send(&state, &key, "/v1/chat/completions", ask("VXNlckI=")).await;
    assert_eq!(served.load(Ordering::SeqCst), 2, "{second}");
    assert!(
        first.contains("answer 1") && second.contains("answer 2"),
        "{first} {second}"
    );

    common::cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn a005_two_agent_turns_differing_only_in_a_tool_result_are_not_served_each_others_answer() {
    let Some(pool) = common::test_pool().await else {
        return skip("a005_two_agent_turns_differing_only_in_a_tool_result_are_not_served_each_others_answer");
    };
    let (base_url, served) = a005_numbered_upstream().await;
    let state = streaming_state(pool.clone(), |_| {});
    let (fixture, key) = org_with_byok_endpoint(&pool, &state, "a005-tool", &base_url).await;
    // Claude Code's shape: the tool output is a tool_result block, which version 1 of the
    // key never saw.
    let turn = |file: &str| {
        serde_json::json!({
            "model": "openai/gpt-4o-mini", "max_tokens": 200, "temperature": 0,
            "messages": [
                {"role": "user", "content": "Summarise config.yaml"},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "toolu_1", "name": "Read",
                                                   "input": {"file_path": "config.yaml"}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": file}]}
            ]
        })
    };

    a005_send(&state, &key, "/v1/messages", turn("region: eu-central-1")).await;
    a005_send(&state, &key, "/v1/messages", turn("region: eu-central-1")).await;
    assert_eq!(
        served.load(Ordering::SeqCst),
        1,
        "the exact repeat is a hit"
    );
    let other = a005_send(&state, &key, "/v1/messages", turn("region: us-east-1")).await;
    assert_eq!(served.load(Ordering::SeqCst), 2, "{other}");
    assert!(other.contains("answer 2"), "{other}");

    common::cleanup(&pool, &fixture).await;
}
