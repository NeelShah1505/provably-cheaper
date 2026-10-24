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
