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
