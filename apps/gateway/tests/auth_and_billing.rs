//! End-to-end integration tests for the Phase 1 and Phase 2 acceptance criteria.
//!
//! Phase 1 requires: signup, login, create key, list, revoke, and a revoked key being
//! rejected. Phase 2 requires a usage record with correct tokens and idempotent writes.
//! These run against a real database so the column mapping that
//! `docs/adr/0004-runtime-checked-sql.md` gives up at compile time is verified here
//! instead.

mod common;

use common::{
    cleanup, create_key, create_org, create_org_on_plan, repo, savings_share_bp, setup, skip,
};

#[tokio::test]
async fn the_full_key_lifecycle_works() {
    // The Phase 1 acceptance criterion, end to end.
    let Some((state, pool)) = setup().await else {
        return skip("the_full_key_lifecycle_works");
    };

    use aegis_gateway::crypto;
    use aegis_gateway::middleware::auth;

    let fixture = create_org(&pool, "lifecycle").await;
    let (plaintext, key_id) = create_key(&pool, &fixture, "production").await;

    // The key authenticates.
    let context = auth::authenticate_api_key(&state, &plaintext)
        .await
        .expect("a freshly created key must authenticate");
    assert_eq!(context.org_id, fixture.org_id);
    assert_eq!(context.api_key_id, Some(key_id));

    // It appears in the listing, with only its prefix.
    let keys = repo::list_api_keys(&pool, fixture.org_id)
        .await
        .expect("query");
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].name, "production");
    assert!(plaintext.starts_with(&keys[0].key_prefix));

    // The full key is not recoverable from the API surface.
    let serialized = serde_json::to_string(&keys[0]).expect("serialize");
    assert!(
        !serialized.contains(&plaintext),
        "the plaintext key leaked through serialization"
    );
    assert!(!serialized.contains("key_hash"), "the hash leaked");

    // Revoke it.
    assert!(repo::revoke_api_key(&pool, fixture.org_id, key_id)
        .await
        .expect("query"));

    // Caches must be invalidated, or the key keeps working for up to the TTL.
    auth::invalidate_key(
        state.store.as_ref(),
        &state.key_cache,
        &crypto::hash_token(&plaintext),
    )
    .await
    .expect("invalidate");

    // And now it is rejected.
    let err = auth::authenticate_api_key(&state, &plaintext)
        .await
        .expect_err("a revoked key must not authenticate");
    assert_eq!(err.error_type(), "unauthorized");

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn a_key_cannot_be_scoped_to_another_organisations_project() {
    // do_create_key inserted the caller-supplied team_id verbatim with no ownership
    // check — any org member could mint a key carrying another tenant's project id, and
    // every request that key later authenticated would resolve team_name/project-scoped
    // policy against a project it has no business touching. Found wiring the dashboard's
    // "create a key for this project" flow, which is what made this reachable through
    // the UI rather than only by hand-crafting the request body.
    let Some((state, pool)) = setup().await else {
        return skip("a_key_cannot_be_scoped_to_another_organisations_project");
    };
    use aegis_gateway::routes::management;
    use axum::extract::{Json, State};
    use axum::http::StatusCode;

    let fixture = create_org(&pool, "key-scope-home").await;
    let other_org = create_org(&pool, "key-scope-foreign").await;
    let foreign_team = repo::create_team(&pool, other_org.org_id, "not-yours", None, None)
        .await
        .expect("foreign team creation");

    let headers = owner_session_headers(&pool, &fixture).await;

    // A key scoped to another organisation's project is refused outright.
    let refused = management::create_key(
        State(state.clone()),
        headers.clone(),
        Json(management::CreateKeyRequest {
            name: "cross-tenant".to_string(),
            team_id: Some(foreign_team.id),
            rate_limit_per_minute: None,
            monthly_budget_mc: None,
            allowed_models: None,
            expires_at: None,
            assigned_to_user_id: None,
        }),
    )
    .await;
    assert_eq!(
        refused.status(),
        StatusCode::BAD_REQUEST,
        "CROSS-TENANT LEAK: a key was created scoped to another organisation's project"
    );

    // The unremarkable case — a key scoped to a project that actually belongs to the
    // caller's own org — must still work; this is a tenant-ownership check, not a ban on
    // project-scoped keys.
    let own_team = repo::create_team(&pool, fixture.org_id, "checkout", None, None)
        .await
        .expect("own team creation");
    let accepted = management::create_key(
        State(state.clone()),
        headers,
        Json(management::CreateKeyRequest {
            name: "in-tenant".to_string(),
            team_id: Some(own_team.id),
            rate_limit_per_minute: None,
            monthly_budget_mc: None,
            allowed_models: None,
            expires_at: None,
            assigned_to_user_id: None,
        }),
    )
    .await;
    assert_eq!(accepted.status(), StatusCode::CREATED);
    let body = body_json(accepted).await;
    assert_eq!(body["metadata"]["team_id"], own_team.id.to_string());

    cleanup(&pool, &fixture).await;
    cleanup(&pool, &other_org).await;
}

#[tokio::test]
async fn usage_records_are_written_idempotently() {
    // Phase 2: the usage worker redelivers on restart, so a repeated insert must not
    // double-bill. This is the property that makes at-least-once delivery safe.
    let Some((_, pool)) = setup().await else {
        return skip("usage_records_are_written_idempotently");
    };

    use aegis_gateway::metering::savings::SavingsBreakdown;
    use aegis_gateway::metering::usage::UsageEvent;
    use aegis_gateway::money::MicroCents;
    use aegis_gateway::types::{CacheOutcome, RoutingReason, TokenUsage};
    use chrono::{Duration, Utc};

    let fixture = create_org(&pool, "idempotency").await;

    let event = UsageEvent::new(
        uuid::Uuid::new_v4(),
        fixture.org_id,
        None,
        None,
        "gpt-4o".into(),
        "gpt-4o-mini".into(),
        "openai".into(),
        TokenUsage {
            input_tokens: 1_000,
            output_tokens: 500,
            estimated: false,
            ..Default::default()
        },
        SavingsBreakdown::compute(MicroCents(7_500), MicroCents(450), 2_000),
        842,
        0.371,
        CacheOutcome::Miss,
        RoutingReason::Complexity,
        Some(0.21),
        200,
    );

    assert!(
        repo::insert_usage_record(&pool, &event)
            .await
            .expect("insert"),
        "the first insert should write a row"
    );

    // Five redeliveries of the identical event.
    for attempt in 0..5 {
        let written = repo::insert_usage_record(&pool, &event)
            .await
            .expect("insert");
        assert!(
            !written,
            "redelivery {attempt} wrote a duplicate row — this would double-bill"
        );
    }

    let summary = repo::usage_summary(
        &pool,
        fixture.org_id,
        Utc::now() - Duration::hours(1),
        Utc::now() + Duration::hours(1),
    )
    .await
    .expect("query");

    assert_eq!(summary.requests, 1, "exactly one record should exist");
    assert_eq!(summary.input_tokens, 1_000);
    assert_eq!(summary.output_tokens, 500);
    assert_eq!(summary.baseline_cost_mc, 7_500);
    assert_eq!(summary.actual_cost_mc, 450);
    assert_eq!(summary.gross_savings_mc, 7_050);
    assert_eq!(summary.aegis_fee_mc, 1_410);

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn the_database_rejects_a_fee_larger_than_the_saving() {
    // A defence in depth behind the arithmetic: even if application code were wrong, the
    // CHECK constraint stops an over-charge reaching the billing table.
    let Some((_, pool)) = setup().await else {
        return skip("the_database_rejects_a_fee_larger_than_the_saving");
    };

    let fixture = create_org(&pool, "constraint").await;

    let result = sqlx::query(
        "INSERT INTO usage_records
            (request_id, org_id, requested_model, served_model, provider,
             gross_savings_mc, aegis_fee_mc, status_code)
         VALUES ($1, $2, 'gpt-4o', 'gpt-4o-mini', 'openai', 1000, 5000, 200)",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(fixture.org_id)
    .execute(&pool)
    .await;

    assert!(
        result.is_err(),
        "the database accepted a fee larger than the saving it was charged on"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn the_database_rejects_a_cache_hit_that_cost_money() {
    let Some((_, pool)) = setup().await else {
        return skip("the_database_rejects_a_cache_hit_that_cost_money");
    };

    let fixture = create_org(&pool, "cache-constraint").await;

    let result = sqlx::query(
        "INSERT INTO usage_records
            (request_id, org_id, requested_model, served_model, provider,
             cache_hit, cache_type, actual_cost_mc, status_code)
         VALUES ($1, $2, 'gpt-4o', 'gpt-4o', 'openai', true, 'exact', 5000, 200)",
    )
    .bind(uuid::Uuid::new_v4())
    .bind(fixture.org_id)
    .execute(&pool)
    .await;

    assert!(
        result.is_err(),
        "the database accepted a cache hit with a non-zero cost"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn an_organisation_cannot_be_both_zero_retention_and_capturing_content() {
    // Principle 4 made structurally impossible rather than merely enforced in code.
    let Some((_, pool)) = setup().await else {
        return skip("an_organisation_cannot_be_both_zero_retention_and_capturing_content");
    };

    let fixture = create_org(&pool, "retention").await;

    let result = sqlx::query(
        "UPDATE organizations SET zero_retention = true, content_capture = true WHERE id = $1",
    )
    .bind(fixture.org_id)
    .execute(&pool)
    .await;

    assert!(
        result.is_err(),
        "an organisation was allowed to capture content while claiming zero retention"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn enabling_zero_retention_forces_content_capture_off() {
    // The repository handles the combination in one statement so a customer turning on
    // zero retention never hits a constraint error.
    let Some((_, pool)) = setup().await else {
        return skip("enabling_zero_retention_forces_content_capture_off");
    };

    let fixture = create_org(&pool, "retention-toggle").await;

    let with_capture = repo::update_org_settings(
        &pool,
        fixture.org_id,
        None,
        None,
        None,
        Some(true),
        None,
        None,
        None,
    )
    .await
    .expect("enable capture");
    assert!(with_capture.content_capture);

    let private = repo::update_org_settings(
        &pool,
        fixture.org_id,
        None,
        None,
        Some(true),
        None,
        None,
        None,
        None,
    )
    .await
    .expect("enable zero retention");

    assert!(private.zero_retention);
    assert!(
        !private.content_capture,
        "zero retention must force content capture off in the same statement"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn the_last_owner_cannot_be_removed() {
    // An organisation with no owner cannot be administered, and recovering one is a
    // manual database operation.
    let Some((_, pool)) = setup().await else {
        return skip("the_last_owner_cannot_be_removed");
    };

    let fixture = create_org(&pool, "last-owner").await;

    let err = repo::remove_member(&pool, fixture.org_id, fixture.user_id)
        .await
        .expect_err("removing the last owner must fail");
    assert!(format!("{err}").contains("last owner"), "{err}");

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn users_are_found_by_email_case_insensitively() {
    // People type their address with inconsistent capitalisation, and a login that fails
    // because of a capital letter is indistinguishable from a wrong password.
    let Some((_, pool)) = setup().await else {
        return skip("users_are_found_by_email_case_insensitively");
    };

    let fixture = create_org(&pool, "email-case").await;

    for variant in [
        fixture.email.clone(),
        fixture.email.to_uppercase(),
        format!("  {}  ", fixture.email),
    ] {
        let found = repo::find_user_by_email(&pool, variant.trim())
            .await
            .expect("query");
        assert!(
            found.is_some(),
            "the address {variant:?} did not resolve to the user"
        );
        assert_eq!(found.expect("user").id, fixture.user_id);
    }

    // A genuinely different address must not match.
    let other = repo::find_user_by_email(&pool, "nobody@test.invalid")
        .await
        .expect("query");
    assert!(other.is_none());

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn audit_entries_are_written_and_readable() {
    let Some((_, pool)) = setup().await else {
        return skip("audit_entries_are_written_and_readable");
    };

    let fixture = create_org(&pool, "audit").await;

    repo::write_audit_log(
        &pool,
        fixture.org_id,
        Some(fixture.user_id),
        "key.created",
        "api_key",
        None,
        Some(serde_json::json!({"name": "production"})),
    )
    .await
    .expect("audit write");

    let entries = repo::list_audit_logs(&pool, fixture.org_id, 10, 0)
        .await
        .expect("query");

    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].action, "key.created");
    assert_eq!(entries[0].org_id, fixture.org_id);

    cleanup(&pool, &fixture).await;
}

/// A session, built directly against the database rather than through the login
/// endpoint. `create_provider` requires `require_writer`, and — this is deliberate,
/// verified directly in `middleware/auth.rs::can_write` — an API key can *never* satisfy
/// that check, only a session with an `owner`/`admin` role can. Exercising the actual
/// exploit chain from the enterprise readiness audit means authenticating the way that
/// chain does: as a freshly signed-up owner, not an API key.
async fn owner_session_headers(
    pool: &sqlx::PgPool,
    fixture: &common::Fixture,
) -> axum::http::HeaderMap {
    use aegis_gateway::crypto;
    use aegis_gateway::db::repo;

    let generated = crypto::generate_session_token();
    repo::create_session(
        pool,
        fixture.user_id,
        &generated.hash,
        chrono::Utc::now() + chrono::Duration::days(1),
    )
    .await
    .expect("session creation");

    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::COOKIE,
        axum::http::HeaderValue::from_str(&format!("aegis_session={}", generated.plaintext))
            .unwrap(),
    );
    headers
}

/// The actual exploit chain from the enterprise readiness audit, run against the real
/// handler with a real database: an organisation on a plan that actually has BYOK — the
/// SSRF guard's job is to reject a malicious `base_url` regardless of who is asking, so
/// this deliberately uses a Pro-plan fixture to isolate that specific guard rather than
/// the separate plan-restriction check that now runs first (see
/// `a_free_plan_org_is_blocked_before_the_ssrf_check_ever_runs` below for that one). Before
/// `middleware::ssrf_guard` existed, this call succeeded and the credential was stored;
/// the very next step in the demonstrated chain (`POST /api/providers/{id}/test`) would
/// then have made the gateway itself issue a server-side request against it.
#[tokio::test]
async fn a_freshly_signed_up_org_cannot_register_a_provider_pointed_at_cloud_metadata() {
    use aegis_gateway::routes::management;
    use axum::extract::{Json, State};

    let Some((state, pool)) = setup().await else {
        return skip(
            "a_freshly_signed_up_org_cannot_register_a_provider_pointed_at_cloud_metadata",
        );
    };

    let fixture = create_org_on_plan(&pool, "ssrf-attacker", "pro").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    let request = management::CreateCredentialRequest {
        provider: "custom".to_string(),
        api_key: "irrelevant-for-this-test".to_string(),
        base_url: Some(
            "http://169.254.169.254/latest/meta-data/iam/security-credentials/".to_string(),
        ),
        label: None,
        is_default: Some(true),
    };

    let response = management::create_provider(State(state), headers, Json(request)).await;

    assert_eq!(
        response.status(),
        axum::http::StatusCode::BAD_REQUEST,
        "a base_url pointed at the cloud metadata service must be rejected, not stored"
    );

    // Confirm it truly was never persisted, not just that this one response looked right.
    let stored = repo::list_credentials(&pool, fixture.org_id)
        .await
        .expect("query");
    assert!(
        stored.is_empty(),
        "the SSRF-targeting credential must never reach storage: {stored:?}"
    );

    cleanup(&pool, &fixture).await;
}

/// The same chain with an ordinary, legitimate custom endpoint must still work — the
/// guard's job is to distinguish these two cases, not to break BYOK custom endpoints
/// generally.
#[tokio::test]
async fn a_legitimate_custom_endpoint_is_still_accepted() {
    use aegis_gateway::routes::management;
    use axum::extract::{Json, State};

    let Some((state, pool)) = setup().await else {
        return skip("a_legitimate_custom_endpoint_is_still_accepted");
    };

    let fixture = create_org_on_plan(&pool, "ssrf-legitimate", "pro").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    let request = management::CreateCredentialRequest {
        provider: "custom".to_string(),
        api_key: "sk-test-key".to_string(),
        base_url: Some("https://api.openai.com/v1".to_string()),
        label: Some("legitimate proxy".to_string()),
        is_default: Some(true),
    };

    let response = management::create_provider(State(state), headers, Json(request)).await;

    assert_eq!(
        response.status(),
        axum::http::StatusCode::CREATED,
        "a genuine public endpoint must not be rejected by the SSRF guard"
    );

    cleanup(&pool, &fixture).await;
}

// -----------------------------------------------------------------------------
// Plan-gated management writes — `billing::features`, enforced server-side.
//
// Before this, hiding a page in the dashboard was the *only* restriction on a Free-plan
// org's access to Pro/Team features: nothing on the backend checked plan, so a direct API
// call reached every one of these handlers regardless of what the caller was paying for.
// -----------------------------------------------------------------------------

/// A Free-plan org — what `common::create_org` gives every fixture — that has used its BYOK
/// allowance is refused for the plan, and refused *before* the SSRF guard even runs: the
/// plan checks are the first thing after role authorisation, so a credential the plan does
/// not allow never reaches the URL-validation code path in the first place. That URL is
/// otherwise identical to the malicious one two tests above use, so a CREATED here (or a
/// BAD_REQUEST from the SSRF guard instead of a plan_restricted 403) would mean the
/// ordering regressed, not just the plan limit.
///
/// Free includes BYOK up to two provider keys (commit `3ff632a`). This test used to assume
/// Free had no BYOK at all, which went unnoticed while every fixture was Enterprise and
/// `Dev` skipped plan gates (audit A-021, A-044).
#[tokio::test]
async fn a_free_plan_org_over_its_byok_limit_is_blocked_before_the_ssrf_check_ever_runs() {
    use aegis_gateway::crypto;
    use aegis_gateway::routes::management;
    use axum::extract::{Json, State};

    let Some((state, pool)) = setup().await else {
        return skip(
            "a_free_plan_org_over_its_byok_limit_is_blocked_before_the_ssrf_check_ever_runs",
        );
    };

    let fixture = create_org(&pool, "free-byok-attempt").await;
    // The two provider keys Free allows, already in use.
    let encrypted = crypto::encrypt(&state.config.master_key, b"sk-existing").expect("encrypt");
    for provider in ["openai", "anthropic"] {
        repo::create_credential(
            &pool,
            fixture.org_id,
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
    let headers = owner_session_headers(&pool, &fixture).await;

    let request = management::CreateCredentialRequest {
        provider: "custom".to_string(),
        api_key: "irrelevant-for-this-test".to_string(),
        base_url: Some(
            "http://169.254.169.254/latest/meta-data/iam/security-credentials/".to_string(),
        ),
        label: None,
        is_default: Some(true),
    };

    let response = management::create_provider(State(state), headers, Json(request)).await;

    assert_eq!(
        response.status(),
        axum::http::StatusCode::FORBIDDEN,
        "a Free-plan org over its BYOK limit must be rejected for the plan, not reach the \
         SSRF guard at all"
    );
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["error"]["type"], "plan_restricted");
    assert!(json["error"]["upgrade_url"].is_string());

    let stored = repo::list_credentials(&pool, fixture.org_id)
        .await
        .expect("query");
    assert_eq!(
        stored.len(),
        2,
        "only the two pre-existing keys: {stored:?}"
    );
    assert!(stored.iter().all(|c| c.provider != "custom"));

    cleanup(&pool, &fixture).await;
}

/// The same restriction, proven against `create_team` instead of `create_provider` — a
/// different gated feature (`TeamManagement`, Team plan, not `Byok`/Pro), and a different
/// handler, so this is not just re-testing the same guard twice under a new name.
#[tokio::test]
async fn a_free_plan_org_cannot_create_a_team() {
    use aegis_gateway::routes::management;
    use axum::extract::{Json, State};

    let Some((state, pool)) = setup().await else {
        return skip("a_free_plan_org_cannot_create_a_team");
    };

    let fixture = create_org(&pool, "free-team-attempt").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    let request = management::CreateTeamRequest {
        name: "shadow-project".to_string(),
        monthly_budget_mc: None,
        default_routing_mode: None,
    };
    let response =
        management::create_team(State(state.clone()), headers.clone(), Json(request)).await;
    assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let json: serde_json::Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(json["error"]["type"], "plan_restricted");

    // And once upgraded to Team, the identical request succeeds — proving this is a plan
    // check, not a role or validation problem that happened to also return 403.
    repo::update_org_plan(&pool, fixture.org_id, "team", savings_share_bp("team"))
        .await
        .expect("plan upgrade");
    let request = management::CreateTeamRequest {
        name: "shadow-project".to_string(),
        monthly_budget_mc: None,
        default_routing_mode: None,
    };
    let response = management::create_team(State(state), headers, Json(request)).await;
    assert_eq!(response.status(), axum::http::StatusCode::CREATED);

    cleanup(&pool, &fixture).await;
}

// -----------------------------------------------------------------------------
// Project (team) rename — `repo::update_team`.
// -----------------------------------------------------------------------------

/// A project's usage figures are keyed by `team_id`, never by name (confirmed by reading
/// `usage_summary_for_team`'s own `WHERE` clause) — renaming it must not touch a single row
/// in `usage_records`. This is the concrete proof behind that claim, not just a reading of
/// the query.
#[tokio::test]
async fn renaming_a_project_does_not_disturb_its_usage_history() {
    use aegis_gateway::metering::savings::SavingsBreakdown;
    use aegis_gateway::metering::usage::UsageEvent;
    use aegis_gateway::money::MicroCents;
    use aegis_gateway::types::{CacheOutcome, RoutingReason, TokenUsage};
    use chrono::{Duration, Utc};

    let Some((_, pool)) = setup().await else {
        return skip("renaming_a_project_does_not_disturb_its_usage_history");
    };

    let fixture = create_org(&pool, "rename-analytics").await;
    let team = repo::create_team(&pool, fixture.org_id, "genesis", None, None)
        .await
        .expect("team creation");

    let event = UsageEvent::new(
        uuid::Uuid::new_v4(),
        fixture.org_id,
        None,
        Some(team.id),
        "gpt-4o".into(),
        "gpt-4o-mini".into(),
        "openai".into(),
        TokenUsage {
            input_tokens: 1_000,
            output_tokens: 500,
            estimated: false,
            ..Default::default()
        },
        SavingsBreakdown::compute(MicroCents(7_500), MicroCents(450), 2_000),
        200,
        0.4,
        CacheOutcome::Miss,
        RoutingReason::Complexity,
        Some(0.2),
        200,
    );
    repo::insert_usage_record(&pool, &event)
        .await
        .expect("insert");

    let from = Utc::now() - Duration::hours(1);
    let to = Utc::now() + Duration::hours(1);
    let before = repo::usage_summary_for_team(&pool, fixture.org_id, team.id, from, to)
        .await
        .expect("query");
    assert_eq!(before.requests, 1);

    let renamed = repo::update_team(&pool, fixture.org_id, team.id, "renamed-project")
        .await
        .expect("query")
        .expect("team exists");
    assert_eq!(
        renamed.id, team.id,
        "renaming must not change the project's identity"
    );
    assert_eq!(renamed.name, "renamed-project");

    let after = repo::usage_summary_for_team(&pool, fixture.org_id, team.id, from, to)
        .await
        .expect("query");
    assert_eq!(after.requests, before.requests, "requests");
    assert_eq!(
        after.baseline_cost_mc, before.baseline_cost_mc,
        "baseline_cost_mc"
    );
    assert_eq!(
        after.actual_cost_mc, before.actual_cost_mc,
        "actual_cost_mc"
    );
    assert_eq!(
        after.gross_savings_mc, before.gross_savings_mc,
        "gross_savings_mc"
    );

    cleanup(&pool, &fixture).await;
}

/// The table's real `UNIQUE (org_id, name)` constraint must surface as a clean, expected
/// error a client can act on, not a raw database error.
#[tokio::test]
async fn renaming_a_project_to_a_name_already_taken_is_a_clean_conflict_not_a_500() {
    let Some((_, pool)) = setup().await else {
        return skip("renaming_a_project_to_a_name_already_taken_is_a_clean_conflict_not_a_500");
    };

    let fixture = create_org(&pool, "rename-conflict").await;
    repo::create_team(&pool, fixture.org_id, "alpha", None, None)
        .await
        .expect("team creation");
    let bravo = repo::create_team(&pool, fixture.org_id, "bravo", None, None)
        .await
        .expect("team creation");

    match repo::update_team(&pool, fixture.org_id, bravo.id, "alpha").await {
        Err(aegis_gateway::error::AegisError::BadRequest(msg)) => {
            assert!(msg.contains("already exists"), "{msg}");
        }
        other => panic!("expected a clean BadRequest conflict, got {other:?}"),
    }

    cleanup(&pool, &fixture).await;
}

// -----------------------------------------------------------------------------
// Request log, filterable by project — `repo::list_requests`'s new `team_id` parameter.
// -----------------------------------------------------------------------------

/// Two projects in the same org, one request each: filtering by a project's id returns
/// only that project's row, and no filter still returns both — this is an org-wide log
/// narrowed by an optional filter, not two different code paths that could disagree.
#[tokio::test]
async fn the_request_log_can_be_narrowed_to_one_project() {
    use aegis_gateway::metering::savings::SavingsBreakdown;
    use aegis_gateway::metering::usage::UsageEvent;
    use aegis_gateway::money::MicroCents;
    use aegis_gateway::types::{CacheOutcome, RoutingReason, TokenUsage};
    use chrono::{Duration, Utc};
    use uuid::Uuid;

    let Some((_, pool)) = setup().await else {
        return skip("the_request_log_can_be_narrowed_to_one_project");
    };

    let fixture = create_org(&pool, "request-log-by-project").await;
    let alpha = repo::create_team(&pool, fixture.org_id, "alpha", None, None)
        .await
        .expect("team creation");
    let bravo = repo::create_team(&pool, fixture.org_id, "bravo", None, None)
        .await
        .expect("team creation");

    let make_event = |team_id: Uuid| {
        UsageEvent::new(
            uuid::Uuid::new_v4(),
            fixture.org_id,
            None,
            Some(team_id),
            "gpt-4o".into(),
            "gpt-4o-mini".into(),
            "openai".into(),
            TokenUsage {
                input_tokens: 100,
                output_tokens: 50,
                estimated: false,
                ..Default::default()
            },
            SavingsBreakdown::compute(MicroCents(750), MicroCents(45), 2_000),
            120,
            0.3,
            CacheOutcome::Miss,
            RoutingReason::Complexity,
            Some(0.1),
            200,
        )
    };
    repo::insert_usage_record(&pool, &make_event(alpha.id))
        .await
        .expect("insert");
    repo::insert_usage_record(&pool, &make_event(bravo.id))
        .await
        .expect("insert");

    let from = Utc::now() - Duration::hours(1);
    let to = Utc::now() + Duration::hours(1);

    let alpha_only = repo::list_requests(
        &pool,
        fixture.org_id,
        from,
        to,
        100,
        0,
        Some(alpha.id),
        None,
    )
    .await
    .expect("query");
    assert_eq!(alpha_only.len(), 1);
    assert_eq!(alpha_only[0].team_id, Some(alpha.id));

    let bravo_only = repo::list_requests(
        &pool,
        fixture.org_id,
        from,
        to,
        100,
        0,
        Some(bravo.id),
        None,
    )
    .await
    .expect("query");
    assert_eq!(bravo_only.len(), 1);
    assert_eq!(bravo_only[0].team_id, Some(bravo.id));

    let unfiltered = repo::list_requests(&pool, fixture.org_id, from, to, 100, 0, None, None)
        .await
        .expect("query");
    assert_eq!(
        unfiltered.len(),
        2,
        "no team_id filter must return the whole org's log, same as before this filter existed"
    );

    cleanup(&pool, &fixture).await;
}

/// A request's routing-decision explanation, persisted by migration 0014, actually round
/// trips through a real database — proving the JSONB column and the `find_request`
/// drill-down agree with what `UsageEvent.explanation` set, not just that the code compiles.
#[tokio::test]
async fn a_requests_decision_trace_is_persisted_and_retrievable() {
    use aegis_gateway::metering::savings::SavingsBreakdown;
    use aegis_gateway::metering::usage::UsageEvent;
    use aegis_gateway::money::MicroCents;
    use aegis_gateway::types::{CacheOutcome, RoutingReason, TokenUsage};

    let Some((_, pool)) = setup().await else {
        return skip("a_requests_decision_trace_is_persisted_and_retrievable");
    };

    let fixture = create_org(&pool, "decision-trace").await;
    let request_id = uuid::Uuid::new_v4();

    let mut event = UsageEvent::new(
        request_id,
        fixture.org_id,
        None,
        None,
        "gpt-4o".into(),
        "gpt-4o-mini".into(),
        "openai".into(),
        TokenUsage {
            input_tokens: 100,
            output_tokens: 50,
            estimated: false,
            ..Default::default()
        },
        SavingsBreakdown::compute(MicroCents(750), MicroCents(45), 2_000),
        120,
        0.3,
        CacheOutcome::Miss,
        RoutingReason::Complexity,
        Some(0.1),
        200,
    );
    event.explanation = vec![
        "classified medium (score 0.52)".to_string(),
        "routed to a cheaper capable model".to_string(),
    ];
    repo::insert_usage_record(&pool, &event)
        .await
        .expect("insert");

    let row = repo::find_request(&pool, fixture.org_id, request_id)
        .await
        .expect("query")
        .expect("the request exists");
    let stored: Vec<String> = serde_json::from_value(
        row.explanation
            .expect("explanation must have been persisted"),
    )
    .expect("valid JSON array of strings");
    assert_eq!(stored, event.explanation);

    // Org-scoped, same as everything else this file proves: another organisation asking
    // for the same request id by mistake (or on purpose) gets nothing.
    let other = create_org(&pool, "decision-trace-other-org").await;
    assert!(
        repo::find_request(&pool, other.org_id, request_id)
            .await
            .expect("query")
            .is_none(),
        "CROSS-TENANT LEAK: a request from one org was readable by another"
    );

    cleanup(&pool, &fixture).await;
    cleanup(&pool, &other).await;
}

// -----------------------------------------------------------------------------
// TOTP two-factor authentication, end to end against real handlers and a real database.
//
// The algorithm was always correct in isolation (`enterprise::totp`, unit-tested with the
// RFC 6238 test vector); what did not exist was everything connecting it to a real login —
// no repo function read or wrote the secret column, no enrollment endpoint, and login
// never checked `totp_enabled`. This exercises the whole path a real account would go
// through: enroll, confirm with a real generated code, get blocked at login without one,
// log in with one, then disable and confirm login reverts to password-only. Found in the
// enterprise readiness audit.
// -----------------------------------------------------------------------------

/// Give a fixture a real, known password. `common::create_org` seeds an unusable
/// placeholder hash — fine for tests that never call `login`, wrong for these.
async fn set_known_password(pool: &sqlx::PgPool, fixture: &common::Fixture, password: &str) {
    use aegis_gateway::crypto;
    let hash = crypto::hash_password(password).expect("hash");
    sqlx::query("UPDATE users SET password_hash = $1 WHERE id = $2")
        .bind(hash)
        .bind(fixture.user_id)
        .execute(pool)
        .await
        .expect("set password");
}

/// Generate a currently-valid code for a secret, exactly as an authenticator app would.
fn code_for(secret: &str) -> String {
    use aegis_gateway::enterprise::totp;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    totp::generate_code(secret, now).expect("generate code")
}

#[tokio::test]
async fn totp_protects_login_end_to_end() {
    use aegis_gateway::routes::management;
    use axum::extract::{Json, State};
    use axum::http::StatusCode;

    let Some((state, pool)) = setup().await else {
        return skip("totp_protects_login_end_to_end");
    };

    let fixture = create_org(&pool, "totp-flow").await;
    let password = "correct horse battery staple 42";
    set_known_password(&pool, &fixture, password).await;
    let session_headers = owner_session_headers(&pool, &fixture).await;

    // Before enrollment: an ordinary password login succeeds with no code.
    let response = management::login(
        State(state.clone()),
        aegis_gateway::middleware::client_ip::ClientIp::unknown(),
        Json(management::LoginRequest {
            email: fixture.email.clone(),
            password: password.to_string(),
            totp_code: None,
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a password login must succeed before 2FA is ever enabled"
    );

    // Enroll. This stores a secret but must not enable enforcement yet.
    let response = management::totp_enroll(State(state.clone()), session_headers.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: serde_json::Value = body_json(response).await;
    let secret = body["secret"]
        .as_str()
        .expect("secret in response")
        .to_string();
    assert!(
        body["provisioning_uri"]
            .as_str()
            .unwrap_or_default()
            .starts_with("otpauth://totp/"),
        "must return a scannable provisioning URI"
    );

    let user_after_enroll = repo::find_user_by_id(&pool, fixture.user_id)
        .await
        .expect("query")
        .expect("user exists");
    assert!(
        !user_after_enroll.totp_enabled,
        "enrolling alone must not enable enforcement — only a confirmed code does"
    );

    // Confirm with the wrong code: must not enable it.
    let response = management::totp_confirm(
        State(state.clone()),
        session_headers.clone(),
        Json(management::TotpConfirmRequest {
            code: "000000".to_string(),
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // Confirm with the real code: now it is enabled.
    let response = management::totp_confirm(
        State(state.clone()),
        session_headers.clone(),
        Json(management::TotpConfirmRequest {
            code: code_for(&secret),
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let user_after_confirm = repo::find_user_by_id(&pool, fixture.user_id)
        .await
        .expect("query")
        .expect("user exists");
    assert!(user_after_confirm.totp_enabled);

    // Login with the correct password and no code: this is the actual enforcement check.
    // A stolen password must no longer be sufficient on its own.
    let response = management::login(
        State(state.clone()),
        aegis_gateway::middleware::client_ip::ClientIp::unknown(),
        Json(management::LoginRequest {
            email: fixture.email.clone(),
            password: password.to_string(),
            totp_code: None,
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "correct password with no TOTP code must be refused once 2FA is enabled"
    );
    let body: serde_json::Value = body_json(response).await;
    assert_eq!(
        body["error"]["type"], "totp_required",
        "the client must be able to tell 'need a code' apart from 'wrong password': {body:?}"
    );

    // Login with the correct password and a stale/wrong code: still refused.
    let response = management::login(
        State(state.clone()),
        aegis_gateway::middleware::client_ip::ClientIp::unknown(),
        Json(management::LoginRequest {
            email: fixture.email.clone(),
            password: password.to_string(),
            totp_code: Some("111111".to_string()),
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    // Login with the correct password and a valid code: succeeds.
    let response = management::login(
        State(state.clone()),
        aegis_gateway::middleware::client_ip::ClientIp::unknown(),
        Json(management::LoginRequest {
            email: fixture.email.clone(),
            password: password.to_string(),
            totp_code: Some(code_for(&secret)),
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "correct password + correct code must succeed"
    );
    assert!(
        response
            .headers()
            .get(axum::http::header::SET_COOKIE)
            .is_some(),
        "a successful TOTP login must still issue a session cookie"
    );

    // Disabling requires the password again, not just the session.
    let response = management::totp_disable(
        State(state.clone()),
        session_headers.clone(),
        Json(management::TotpDisableRequest {
            password: "definitely the wrong password".to_string(),
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "a session alone must not be enough to turn 2FA off"
    );

    let response = management::totp_disable(
        State(state.clone()),
        session_headers.clone(),
        Json(management::TotpDisableRequest {
            password: password.to_string(),
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    // Login now succeeds with no code again — enforcement genuinely turned off, and the
    // old secret cannot be reused: enrolling fresh would start over, not resurrect it.
    let response = management::login(
        State(state.clone()),
        aegis_gateway::middleware::client_ip::ClientIp::unknown(),
        Json(management::LoginRequest {
            email: fixture.email.clone(),
            password: password.to_string(),
            totp_code: None,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let user_after_disable = repo::find_user_by_id(&pool, fixture.user_id)
        .await
        .expect("query")
        .expect("user exists");
    assert!(!user_after_disable.totp_enabled);

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn totp_confirm_without_enrolling_first_is_rejected() {
    let Some((state, pool)) = setup().await else {
        return skip("totp_confirm_without_enrolling_first_is_rejected");
    };
    use aegis_gateway::routes::management;
    use axum::extract::{Json, State};

    let fixture = create_org(&pool, "totp-no-enroll").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    let response = management::totp_confirm(
        State(state),
        headers,
        Json(management::TotpConfirmRequest {
            code: "123456".to_string(),
        }),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn an_api_key_cannot_manage_totp() {
    // TOTP protects an account login, which an API key was never part of issuing.
    // Accepting one here would let a leaked, lower-privilege credential manage the very
    // control meant to protect against a leaked credential.
    let Some((state, pool)) = setup().await else {
        return skip("an_api_key_cannot_manage_totp");
    };
    use aegis_gateway::routes::management;
    use axum::extract::State;

    let fixture = create_org(&pool, "totp-api-key").await;
    let (plaintext, _key_id) = create_key(&pool, &fixture, "no-totp-access").await;

    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        axum::http::header::AUTHORIZATION,
        axum::http::HeaderValue::from_str(&format!("Bearer {plaintext}")).unwrap(),
    );

    let response = management::totp_enroll(State(state), headers).await;
    assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);

    cleanup(&pool, &fixture).await;
}

/// Parse a response body as JSON, for assertions that need to look inside it.
async fn body_json(response: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    serde_json::from_slice(&bytes).expect("valid JSON body")
}

// -----------------------------------------------------------------------------
// SCIM token self-service, end to end against real handlers and a real database.
//
// repo::create_scim_token existed and was tested in isolation; nothing in the management
// API ever called it, so a customer wanting SCIM provisioning had no way to get a token
// without a direct database write on our side. Found in the enterprise readiness audit.
// -----------------------------------------------------------------------------

#[tokio::test]
async fn scim_tokens_can_be_issued_listed_and_revoked() {
    use aegis_gateway::routes::management;
    use axum::extract::{Path, State};
    use axum::http::StatusCode;

    let Some((state, pool)) = setup().await else {
        return skip("scim_tokens_can_be_issued_listed_and_revoked");
    };

    // SCIM is an Enterprise feature; that it is refused below Enterprise is proven by
    // `security_regressions::a050_*`. This test is about the token lifecycle.
    let fixture = create_org_on_plan(&pool, "scim-self-service", "enterprise").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    // Issue one. The plaintext is only ever in this one response.
    let response = management::create_scim_token(State(state.clone()), headers.clone()).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = body_json(response).await;
    let token = body["token"].as_str().expect("plaintext token in response");
    assert!(
        token.starts_with("aegis_scim_"),
        "a SCIM token must be visually distinguishable from an ordinary API key: {token}"
    );
    let token_id: uuid::Uuid = body["id"].as_str().unwrap().parse().unwrap();

    // It actually authenticates a SCIM call.
    let scim_headers = {
        let mut h = axum::http::HeaderMap::new();
        h.insert(
            axum::http::header::AUTHORIZATION,
            axum::http::HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        h
    };
    let response = aegis_gateway::routes::enterprise::scim_list_users(
        State(state.clone()),
        scim_headers.clone(),
        axum::extract::Query(aegis_gateway::routes::enterprise::ScimQuery {
            filter: None,
            start_index: None,
            count: None,
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a freshly issued token must authenticate a real SCIM call"
    );

    // It shows up in the listing, without the hash.
    let response = management::list_scim_tokens(State(state.clone()), headers.clone()).await;
    let listed = body_json(response).await;
    let tokens = listed.as_array().expect("array response");
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0]["id"], token_id.to_string());
    assert!(tokens[0]["revoked_at"].is_null());
    assert!(
        serde_json::to_string(&tokens[0]).unwrap().len() < 200,
        "the listing must not carry the token hash or plaintext"
    );

    // Revoke it.
    let response =
        management::revoke_scim_token(State(state.clone()), headers.clone(), Path(token_id)).await;
    assert_eq!(response.status(), StatusCode::OK);

    // It no longer authenticates.
    let response = aegis_gateway::routes::enterprise::scim_list_users(
        State(state.clone()),
        scim_headers,
        axum::extract::Query(aegis_gateway::routes::enterprise::ScimQuery {
            filter: None,
            start_index: None,
            count: None,
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::UNAUTHORIZED,
        "a revoked SCIM token must stop authenticating immediately"
    );

    // Revoking it again is a clean 404, not a silent no-op or a 500.
    let response = management::revoke_scim_token(State(state), headers, Path(token_id)).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn an_enterprise_owner_can_configure_and_disable_sso() {
    // sso_connections (GET) was always read-only — repo::find_sso_connection existed with
    // no corresponding create, so the only way this row could ever be populated was a
    // direct database write. This is the first proof the write path — the actual
    // self-service configuration a customer's own admin performs — round-trips.
    use aegis_gateway::routes::enterprise;
    use axum::extract::State;
    use axum::http::StatusCode;

    let Some((state, pool)) = setup().await else {
        return skip("an_enterprise_owner_can_configure_and_disable_sso");
    };

    let fixture = create_org_on_plan(&pool, "sso-enterprise", "enterprise").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    let response = enterprise::upsert_sso_connection(
        State(state.clone()),
        headers.clone(),
        axum::extract::Json(enterprise::UpsertSsoConnectionRequest {
            issuer: "https://login.microsoftonline.com/tenant-id/v2.0".to_string(),
            client_id: "aegis-client".to_string(),
            client_secret: "super-secret-value".to_string(),
            email_domain: "sso-enterprise-test.example".to_string(),
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(
        body["connection"]["issuer"],
        "https://login.microsoftonline.com/tenant-id/v2.0"
    );
    assert_eq!(body["connection"]["is_active"], true);
    assert!(
        body["connection"].get("client_secret").is_none(),
        "the client secret must never round-trip in a response, encrypted or not"
    );

    // What the customer configured is what a real login attempt would resolve.
    let stored = repo::find_sso_connection(&pool, fixture.org_id)
        .await
        .expect("query")
        .expect("connection exists");
    assert_eq!(stored.client_id.as_deref(), Some("aegis-client"));
    assert_ne!(
        stored.client_secret_encrypted.as_deref(),
        Some("super-secret-value".as_bytes()),
        "the secret must be encrypted at rest, not stored as plaintext"
    );

    // Reconfiguring (a rotated secret) is the same call, not a second connection.
    let response = enterprise::upsert_sso_connection(
        State(state.clone()),
        headers.clone(),
        axum::extract::Json(enterprise::UpsertSsoConnectionRequest {
            issuer: "https://login.microsoftonline.com/tenant-id/v2.0".to_string(),
            client_id: "aegis-client".to_string(),
            client_secret: "rotated-secret-value".to_string(),
            email_domain: "sso-enterprise-test.example".to_string(),
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let count: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM sso_connections WHERE org_id = $1")
        .bind(fixture.org_id)
        .fetch_one(&pool)
        .await
        .expect("count query");
    assert_eq!(
        count.0, 1,
        "reconfiguring must update the one row, not insert a second"
    );

    // Disabling it is a soft disable a real login attempt honours immediately.
    let response = enterprise::disable_sso_connection(State(state), headers).await;
    assert_eq!(response.status(), StatusCode::OK);
    let after_disable = repo::find_sso_connection(&pool, fixture.org_id)
        .await
        .expect("query");
    assert!(
        after_disable.is_none(),
        "find_sso_connection filters on is_active, so a disabled connection must not resolve"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn sso_configuration_is_gated_on_the_enterprise_plan() {
    // The plan-gating check every write in this codebase uses — proven here specifically
    // because SSO is the one feature a customer would most expect "I'm the owner" to be
    // sufficient for, and it deliberately is not.
    use aegis_gateway::routes::enterprise;
    use axum::extract::State;
    use axum::http::StatusCode;

    let Some((state, pool)) = setup().await else {
        return skip("sso_configuration_is_gated_on_the_enterprise_plan");
    };

    let fixture = create_org_on_plan(&pool, "sso-team-plan", "team").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    let response = enterprise::upsert_sso_connection(
        State(state),
        headers,
        axum::extract::Json(enterprise::UpsertSsoConnectionRequest {
            issuer: "https://login.microsoftonline.com/tenant-id/v2.0".to_string(),
            client_id: "aegis-client".to_string(),
            client_secret: "super-secret-value".to_string(),
            email_domain: "sso-team-plan-test.example".to_string(),
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        StatusCode::FORBIDDEN,
        "an owner on the Team plan must not be able to configure SSO — that is Enterprise \
         only, being the owner does not override the plan gate"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn audit_log_access_is_gated_on_the_enterprise_plan() {
    // Regression test for a real gap found wiring the dashboard's own audit-log viewer:
    // audit_log_export and list_audit_log both called require_reader (role) but never
    // require_plan_feature (subscription) — so a Free-plan org could export its full
    // audit trail, though the pricing table sells "audit logs" as an Enterprise bullet.
    use aegis_gateway::routes::management;
    use axum::extract::{Query, State};
    use axum::http::StatusCode;

    let Some((state, pool)) = setup().await else {
        return skip("audit_log_access_is_gated_on_the_enterprise_plan");
    };

    let fixture = create_org(&pool, "audit-free-plan").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    let response = management::list_audit_log(
        State(state.clone()),
        headers.clone(),
        Query(management::AuditLogQuery {
            limit: None,
            offset: None,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = management::audit_log_export(
        State(state.clone()),
        headers.clone(),
        Query(management::AuditLogQuery {
            limit: None,
            offset: None,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    // And access returns once the org is actually on the Enterprise plan.
    repo::update_org_plan(
        &pool,
        fixture.org_id,
        "enterprise",
        savings_share_bp("enterprise"),
    )
    .await
    .expect("plan upgrade");
    let response = management::list_audit_log(
        State(state),
        headers,
        Query(management::AuditLogQuery {
            limit: None,
            offset: None,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn the_model_catalogue_marks_above_ceiling_models_for_a_free_plan_org() {
    // Regression test for a real UX bug found live on a fresh Free-plan signup: the
    // catalogue's `is_reachable` only ever asked "does *some* credential exist for this
    // provider" (the org's own, or the deployment's pooled shared keys) — on a deployment
    // with shared keys configured broadly, that made every model, Frontier tier included,
    // show as plain "Reachable" with nothing distinguishing it from a model the org's plan
    // could actually be routed to. A real request to one of those models is silently
    // served by the best model the plan's ceiling allows instead
    // (`openai_compat::plan_tier_ceiling`, the same ceiling `router.rs` enforces on every
    // dispatch) — so the catalogue was cosmetically accurate and functionally misleading.
    use aegis_gateway::routes::management;
    use axum::extract::State;
    use axum::http::StatusCode;

    let Some((state, pool)) = setup().await else {
        return skip("the_model_catalogue_marks_above_ceiling_models_for_a_free_plan_org");
    };

    let fixture = create_org(&pool, "catalogue-free-plan").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    let response = management::model_catalogue(State(state.clone()), headers).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;

    assert_eq!(body["plan"], "free");
    assert_eq!(body["plan_tier_ceiling"], "cheap");

    let models = body["models"].as_array().expect("models array");
    assert!(
        !models.is_empty(),
        "the seed pricing table must not be empty"
    );

    let mut saw_within_plan_cheap = false;
    let mut saw_above_plan_frontier = false;
    for model in models {
        let tier = model["tier"].as_str().expect("tier");
        let within_plan = model["within_plan_tier"]
            .as_bool()
            .expect("within_plan_tier must be a bool");
        match tier {
            "cheap" => {
                assert!(
                    within_plan,
                    "a cheap-tier model must be within a Free plan's ceiling"
                );
                saw_within_plan_cheap = true;
            }
            "frontier" => {
                assert!(
                    !within_plan,
                    "CROSS-TIER LEAK: a frontier-tier model was marked within a Free \
                     plan's ceiling — a Free org would see nothing distinguishing it from \
                     a model it can actually be routed to"
                );
                saw_above_plan_frontier = true;
            }
            _ => {}
        }
    }
    assert!(
        saw_within_plan_cheap,
        "the seed data must include a cheap-tier model"
    );
    assert!(
        saw_above_plan_frontier,
        "the seed data must include a frontier-tier model"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn the_model_catalogue_has_no_ceiling_for_a_paid_plan_org() {
    use aegis_gateway::routes::management;
    use axum::extract::State;
    use axum::http::StatusCode;

    let Some((state, pool)) = setup().await else {
        return skip("the_model_catalogue_has_no_ceiling_for_a_paid_plan_org");
    };

    let fixture = create_org_on_plan(&pool, "catalogue-enterprise-plan", "enterprise").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    let response = management::model_catalogue(State(state.clone()), headers).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;

    assert_eq!(body["plan"], "enterprise");
    assert!(
        body["plan_tier_ceiling"].is_null(),
        "a paid plan must have no ceiling at all"
    );

    let models = body["models"].as_array().expect("models array");
    assert!(
        models.iter().all(|m| m["within_plan_tier"] == true),
        "every model must be within plan for an org with no ceiling"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn the_model_catalogue_lifts_the_free_ceiling_once_the_org_has_its_own_provider_key() {
    // Dispatch (chat, streaming, /v1/messages, /v1/models) drops the Free plan's cheap-tier
    // ceiling for an org with a BYOK credential (`openai_compat::has_byok_credentials`): it
    // pays the provider itself. The catalogue kept the ceiling, so a Free org with its own
    // key saw frontier models marked "above your plan" that its requests were routed to.
    use aegis_gateway::routes::management;
    use axum::extract::State;
    use axum::http::StatusCode;

    let Some((state, pool)) = setup().await else {
        return skip(
            "the_model_catalogue_lifts_the_free_ceiling_once_the_org_has_its_own_provider_key",
        );
    };

    let fixture = create_org(&pool, "catalogue-free-byok").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    // Before any key of its own: the Free ceiling, as dispatch applies it.
    let body =
        body_json(management::model_catalogue(State(state.clone()), headers.clone()).await).await;
    assert_eq!(body["plan_tier_ceiling"], "cheap");

    let encrypted =
        aegis_gateway::crypto::encrypt(&state.config.master_key, b"sk-catalogue-byok-test")
            .expect("encrypt");
    repo::create_credential(
        &pool,
        fixture.org_id,
        "openai",
        &encrypted,
        Some("...test"),
        None,
        None,
        true,
    )
    .await
    .expect("credential");

    let response = management::model_catalogue(State(state.clone()), headers).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    // Still billed and reported as Free; only the ceiling follows the BYOK lift.
    assert_eq!(body["plan"], "free");
    assert!(
        body["plan_tier_ceiling"].is_null(),
        "a Free org with its own provider key is routed with no ceiling, so the catalogue \
         must not show one: {}",
        body["plan_tier_ceiling"]
    );
    let models = body["models"].as_array().expect("models array");
    assert!(
        models
            .iter()
            .any(|m| m["tier"] == "frontier" && m["within_plan_tier"] == true),
        "a frontier model must be within plan once the ceiling is lifted"
    );
    assert!(
        models.iter().all(|m| m["within_plan_tier"] == true),
        "no model may be marked above the plan when dispatch applies no ceiling"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn a_scim_token_is_scoped_to_the_organisation_that_issued_it() {
    use aegis_gateway::routes::management;
    use axum::extract::{Path, State};

    let Some((state, pool)) = setup().await else {
        return skip("a_scim_token_is_scoped_to_the_organisation_that_issued_it");
    };

    // Both on Enterprise: a lower plan is refused before the token is ever looked up
    // (A-050), which would make the cross-tenant assertion below pass for the wrong reason.
    let owner = create_org_on_plan(&pool, "scim-scope-owner", "enterprise").await;
    let other = create_org_on_plan(&pool, "scim-scope-other", "enterprise").await;

    let response = management::create_scim_token(
        State(state.clone()),
        owner_session_headers(&pool, &owner).await,
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::CREATED);
    let body = body_json(response).await;
    let token_id: uuid::Uuid = body["id"].as_str().unwrap().parse().unwrap();

    // The *other* organisation cannot revoke a token it does not own, even knowing its id.
    let response = management::revoke_scim_token(
        State(state),
        owner_session_headers(&pool, &other).await,
        Path(token_id),
    )
    .await;
    assert_eq!(
        response.status(),
        axum::http::StatusCode::NOT_FOUND,
        "cross-tenant revocation must fail exactly like a nonexistent token, not leak that \
         a token with this id exists elsewhere"
    );

    cleanup(&pool, &owner).await;
    cleanup(&pool, &other).await;
}

// -----------------------------------------------------------------------------
// Audit log export and admin-scoped investigation, end to end against real handlers and
// a real database.
//
// /api/admin/audit existed but could only ever show the calling admin's own
// organisation's log -- useless for its stated purpose (staff investigating a customer).
// No customer-facing audit export existed at all, despite the compliance whitepaper
// describing one. Found in the enterprise readiness audit.
// -----------------------------------------------------------------------------

async fn make_platform_admin(pool: &sqlx::PgPool, fixture: &common::Fixture) {
    sqlx::query("UPDATE users SET is_admin = true WHERE id = $1")
        .bind(fixture.user_id)
        .execute(pool)
        .await
        .expect("grant admin");
}

#[tokio::test]
async fn a_customer_can_export_their_own_audit_log() {
    use aegis_gateway::routes::management;
    use axum::extract::{Query, State};

    let Some((state, pool)) = setup().await else {
        return skip("a_customer_can_export_their_own_audit_log");
    };

    // Audit-log export is an Enterprise feature, proven separately by
    // `audit_log_access_is_gated_on_the_enterprise_plan`; this test is about the export.
    let fixture = create_org_on_plan(&pool, "audit-export", "enterprise").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    // Do something that actually writes an audit entry.
    let _ = management::create_scim_token(State(state.clone()), headers.clone()).await;

    let response = management::audit_log_export(
        State(state),
        headers,
        Query(management::AuditLogQuery {
            limit: None,
            offset: None,
        }),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .unwrap(),
        "application/x-ndjson; charset=utf-8"
    );

    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
    assert!(!lines.is_empty(), "expected at least one audit entry");
    for line in &lines {
        let parsed: serde_json::Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("line was not valid JSON ({e}): {line}"));
        assert_eq!(
            parsed["org_id"],
            fixture.org_id.to_string(),
            "every line must belong to the exporting organisation"
        );
    }

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn an_ordinary_member_cannot_reach_the_admin_audit_endpoint() {
    let Some((state, pool)) = setup().await else {
        return skip("an_ordinary_member_cannot_reach_the_admin_audit_endpoint");
    };
    use aegis_gateway::routes::admin;
    use axum::extract::{Query, State};

    let fixture = create_org(&pool, "not-an-admin").await;
    let headers = owner_session_headers(&pool, &fixture).await;

    let response = admin::audit_log(
        State(state),
        headers,
        Query(admin::AdminAuditQuery {
            org_id: None,
            limit: None,
            offset: None,
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        axum::http::StatusCode::NOT_FOUND,
        "an org owner who is not platform staff must not reach the admin surface"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn a_platform_admin_can_inspect_a_different_organisations_audit_log() {
    // The actual fix: an admin's own org membership must not determine which customer
    // they can investigate.
    use aegis_gateway::routes::{admin, management};
    use axum::extract::{Query, State};

    let Some((state, pool)) = setup().await else {
        return skip("a_platform_admin_can_inspect_a_different_organisations_audit_log");
    };

    let staff = create_org(&pool, "staff-account").await;
    make_platform_admin(&pool, &staff).await;
    let staff_headers = owner_session_headers(&pool, &staff).await;

    // Enterprise, because the audit entry below comes from issuing a SCIM token, which is
    // an Enterprise feature (A-050). On Free it is refused and writes no entry at all.
    let customer = create_org_on_plan(&pool, "customer-being-investigated", "enterprise").await;
    let customer_headers = owner_session_headers(&pool, &customer).await;
    // Give the customer's org a real audit entry to find.
    let issued =
        management::create_scim_token(State(state.clone()), customer_headers.clone()).await;
    assert_eq!(
        issued.status(),
        axum::http::StatusCode::CREATED,
        "the audit entry this test looks for comes from this call"
    );

    // Without org_id: every organisation's entries at once (the console's "All tenants"
    // view) -- not the admin's own org. Defaulting back to "your own org" would still not
    // be the useful case, the same argument that added org_id as a parameter in the first
    // place.
    let response = admin::audit_log(
        State(state.clone()),
        staff_headers.clone(),
        Query(admin::AdminAuditQuery {
            org_id: None,
            limit: None,
            offset: None,
        }),
    )
    .await;
    let body = body_json(response).await;
    assert!(body["org_id"].is_null());
    assert!(
        body["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["org_id"] == customer.org_id.to_string()),
        "an org_id-less query must include every organisation's entries, not just the admin's own"
    );

    // With org_id set to the customer: this is the fix. Before it, there was no way to
    // ever reach this data through the endpoint at all.
    let response = admin::audit_log(
        State(state),
        staff_headers,
        Query(admin::AdminAuditQuery {
            org_id: Some(customer.org_id),
            limit: None,
            offset: None,
        }),
    )
    .await;
    let body = body_json(response).await;
    assert_eq!(body["org_id"], customer.org_id.to_string());
    assert!(
        !body["entries"].as_array().unwrap().is_empty(),
        "a platform admin must be able to inspect a customer's audit log by org_id"
    );

    cleanup(&pool, &staff).await;
    cleanup(&pool, &customer).await;
}

// -----------------------------------------------------------------------------
// Admin console: creating and editing tenants as staff.
// -----------------------------------------------------------------------------

#[tokio::test]
async fn a_platform_admin_can_provision_a_tenant_with_an_owner_invite() {
    use aegis_gateway::routes::admin;
    use axum::extract::{Path, State};
    use axum::http::StatusCode;
    use axum::Json;
    use uuid::Uuid;

    let Some((state, pool)) = setup().await else {
        return skip("a_platform_admin_can_provision_a_tenant_with_an_owner_invite");
    };

    let staff = create_org(&pool, "provisioning-staff").await;
    make_platform_admin(&pool, &staff).await;
    let staff_headers = owner_session_headers(&pool, &staff).await;

    let owner_email = format!("provisioned-owner-{}@aegis.test", Uuid::new_v4());
    let response = admin::create_org(
        State(state.clone()),
        staff_headers.clone(),
        Json(admin::CreateOrgRequest {
            name: "Provisioned Tenant".into(),
            plan: Some("team".into()),
            owner_email: Some(owner_email.clone()),
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = body_json(response).await;
    assert_eq!(body["organization"]["plan"], "team");
    assert_eq!(body["organization"]["name"], "Provisioned Tenant");
    let new_org_id: Uuid = body["organization"]["id"]
        .as_str()
        .expect("org id")
        .parse()
        .expect("valid uuid");
    assert!(
        body["invite_url"]
            .as_str()
            .unwrap()
            .contains("/join?token="),
        "an owner_email must produce a real invite link: {body}"
    );

    // The invited address really is an owner of the new tenant, not just recorded in the
    // response — the same repo function every other membership check reads.
    let members = repo::list_members(&pool, new_org_id).await.expect("query");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].email, owner_email);
    assert_eq!(members[0].role, "owner");

    // A non-admin gets 404, not a org listing -- same trust boundary as every other admin
    // surface in this file.
    let response = admin::org_detail(
        State(state.clone()),
        owner_session_headers(&pool, &staff).await,
        Path(new_org_id),
    )
    .await;
    // (staff IS admin here, so this specific call succeeds -- confirmed separately below
    // that a non-admin is rejected; this call instead proves org_detail actually resolves
    // the tenant an admin just created.)
    assert_eq!(response.status(), StatusCode::OK);
    let detail = body_json(response).await;
    assert_eq!(detail["organization"]["id"], new_org_id.to_string());
    assert_eq!(detail["members"].as_array().unwrap().len(), 1);

    cleanup(&pool, &staff).await;
    cleanup(
        &pool,
        &common::Fixture {
            org_id: new_org_id,
            user_id: members[0].user_id,
            email: owner_email,
        },
    )
    .await;
}

#[tokio::test]
async fn a_platform_admin_can_change_a_different_tenants_plan() {
    use aegis_gateway::routes::admin;
    use axum::extract::{Path, State};
    use axum::http::StatusCode;
    use axum::Json;

    let Some((state, pool)) = setup().await else {
        return skip("a_platform_admin_can_change_a_different_tenants_plan");
    };

    let staff = create_org(&pool, "plan-change-staff").await;
    make_platform_admin(&pool, &staff).await;
    let staff_headers = owner_session_headers(&pool, &staff).await;

    let customer = create_org(&pool, "plan-change-customer").await;
    assert_eq!(
        repo::find_org(&pool, customer.org_id)
            .await
            .unwrap()
            .unwrap()
            .plan,
        "free"
    );

    let response = admin::update_org(
        State(state.clone()),
        staff_headers.clone(),
        Path(customer.org_id),
        Json(admin::AdminUpdateOrgRequest {
            plan: Some("enterprise".into()),
            name: None,
            billing_email: None,
            zero_retention: None,
            content_capture: None,
            default_routing_mode: None,
            default_rate_limit_per_minute: None,
            default_key_budget_mc: None,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(body["plan"], "enterprise");

    // Really persisted, not just echoed in the response.
    let reloaded = repo::find_org(&pool, customer.org_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reloaded.plan, "enterprise");
    assert_eq!(
        reloaded.savings_share_bp,
        aegis_gateway::money::savings_share_basis_points("enterprise") as i32
    );

    // An ordinary org owner -- not staff -- gets 404, same as every other admin endpoint.
    let non_admin_response = admin::update_org(
        State(state),
        owner_session_headers(&pool, &customer).await,
        Path(customer.org_id),
        Json(admin::AdminUpdateOrgRequest {
            plan: Some("free".into()),
            name: None,
            billing_email: None,
            zero_retention: None,
            content_capture: None,
            default_routing_mode: None,
            default_rate_limit_per_minute: None,
            default_key_budget_mc: None,
        }),
    )
    .await;
    assert_eq!(non_admin_response.status(), StatusCode::NOT_FOUND);

    cleanup(&pool, &staff).await;
    cleanup(&pool, &customer).await;
}

#[tokio::test]
async fn invite_and_accept_lifecycle_works() {
    let Some((state, pool)) = setup().await else {
        return skip("invite_and_accept_lifecycle_works");
    };

    use aegis_gateway::routes::management;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::Json;

    // Member invitation is a Team-plan feature (MASTER_BUILD.md frames Free/Pro as
    // individual-developer plans) — this test is about the invite/accept lifecycle itself,
    // not the plan gate, so the fixture starts on Team rather than let an unrelated 403
    // mask it.
    let fixture = create_org_on_plan(&pool, "invite_accept", "team").await;
    let owner_headers = owner_session_headers(&pool, &fixture).await;

    // 1. Invite a new colleague
    let invite_email = format!("colleague_{}@aegis.test", uuid::Uuid::new_v4());
    let response = management::invite_member(
        State(state.clone()),
        owner_headers,
        Json(management::InviteRequest {
            email: invite_email.clone(),
            role: "admin".into(),
            name: None,
        }),
    )
    .await;
    assert_eq!(response.status(), StatusCode::CREATED);
    let body = body_json(response).await;
    assert_eq!(body["invited"], invite_email);
    assert_eq!(body["role"], "admin");
    let invite_url = body["invite_url"].as_str().expect("must have invite_url");
    assert!(invite_url.contains("/join?token="));

    // Extract token from URL
    let token = invite_url
        .split("token=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap();

    // 2. Colleague accepts invite and sets password (min 12 chars)
    let new_password = "secure_password_123456";
    let accept_res = management::accept_invite(
        State(state.clone()),
        Json(management::AcceptInviteRequest {
            token: token.to_string(),
            password: new_password.to_string(),
            name: Some("Invited Admin".into()),
        }),
    )
    .await;
    assert_eq!(accept_res.status(), StatusCode::OK);
    let accept_body = body_json(accept_res).await;
    assert_eq!(accept_body["user"]["email"], invite_email);
    assert_eq!(accept_body["user"]["name"], "Invited Admin");

    // 3. Colleague can now log in with their newly set password
    let login_res = management::login(
        State(state.clone()),
        aegis_gateway::middleware::client_ip::ClientIp::unknown(),
        Json(management::LoginRequest {
            email: invite_email.clone(),
            password: new_password.to_string(),
            totp_code: None,
        }),
    )
    .await;
    assert_eq!(login_res.status(), StatusCode::OK);

    // 4. Second redemption of the exact same token MUST be rejected
    let second_accept = management::accept_invite(
        State(state),
        Json(management::AcceptInviteRequest {
            token: token.to_string(),
            password: "another_password_123456".to_string(),
            name: None,
        }),
    )
    .await;
    assert_eq!(second_accept.status(), StatusCode::BAD_REQUEST);

    cleanup(&pool, &fixture).await;
}

// ---------------------------------------------------------------------------
// Per-person attribution, against a real database.
//
// The unit tests prove `AuthContext` carries the assignee. These prove the column
// mapping all the way to `usage_records` and back, which is exactly the class of
// bug `docs/adr/0004-runtime-checked-sql.md` accepts cannot be caught at compile
// time.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_key_issued_to_a_person_attributes_its_usage_to_them() {
    let Some((state, pool)) = setup().await else {
        return skip("a_key_issued_to_a_person_attributes_its_usage_to_them");
    };

    use aegis_gateway::middleware::auth;
    use common::create_key_assigned;

    let fixture = create_org(&pool, "attribution").await;
    let (plaintext, _key_id) =
        create_key_assigned(&pool, &fixture, "alice-laptop", Some(fixture.user_id)).await;

    // The assignee survives the round trip through the key-resolution query.
    let context = auth::authenticate_api_key(&state, &plaintext)
        .await
        .expect("an assigned key must still authenticate");
    assert_eq!(
        context.user_id,
        Some(fixture.user_id),
        "the key's assignee must reach AuthContext through the real resolve_key query"
    );

    // And it reaches the billing record.
    let request_id = uuid::Uuid::new_v4();
    let mut event = aegis_gateway::metering::usage::UsageEvent::rejected(
        request_id,
        fixture.org_id,
        context.api_key_id,
        "gpt-4o".into(),
        200,
        "none",
        0.4,
    );
    event.user_id = context.user_id;
    repo::insert_usage_record(&pool, &event)
        .await
        .expect("usage insert");

    let stored: Option<(Option<uuid::Uuid>,)> =
        sqlx::query_as("SELECT user_id FROM usage_records WHERE request_id = $1")
            .bind(request_id)
            .fetch_optional(&pool)
            .await
            .expect("usage read");

    assert_eq!(
        stored.expect("the record must exist").0,
        Some(fixture.user_id),
        "user_id must persist to usage_records, or per-person spend cannot be reported"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn a_shared_key_records_no_person() {
    let Some((state, pool)) = setup().await else {
        return skip("a_shared_key_records_no_person");
    };

    use aegis_gateway::middleware::auth;

    let fixture = create_org(&pool, "shared-key").await;
    let (plaintext, _) = create_key(&pool, &fixture, "project-shared").await;

    let context = auth::authenticate_api_key(&state, &plaintext)
        .await
        .expect("a shared key must authenticate");
    assert_eq!(
        context.user_id, None,
        "an unassigned key must not invent a person — NULL is the correct answer"
    );

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn a_member_sees_only_the_keys_issued_to_them() {
    // The permission boundary that per-person assignment creates: once a key names a
    // person and carries their budget, listing every key in the org hands one colleague
    // another colleague's spending limit. Shared keys are left out of a member's view as
    // well — commit 7e56b24 ("member key isolation") narrowed it to their own keys on least
    // privilege, and this test used to assert the older own-plus-shared view (audit A-043).
    let Some((_state, pool)) = setup().await else {
        return skip("a_member_sees_only_the_keys_issued_to_them");
    };

    use common::create_key_assigned;

    let fixture = create_org(&pool, "key-visibility").await;

    // A second person in the same organisation.
    let colleague = repo::create_user(
        &pool,
        &format!("colleague-{}@aegis-test.local", uuid::Uuid::new_v4()),
        Some("hash"),
        None,
    )
    .await
    .expect("colleague");
    repo::add_member(&pool, fixture.org_id, colleague.id, "member", None)
        .await
        .expect("membership");

    let (_, mine) = create_key_assigned(&pool, &fixture, "mine", Some(fixture.user_id)).await;
    let (_, theirs) = create_key_assigned(&pool, &fixture, "theirs", Some(colleague.id)).await;
    let (_, shared) = create_key(&pool, &fixture, "shared").await;

    let visible = repo::list_api_keys_for_member(&pool, fixture.org_id, fixture.user_id)
        .await
        .expect("scoped list");
    let ids: Vec<uuid::Uuid> = visible.iter().map(|k| k.id).collect();

    assert_eq!(ids, vec![mine], "a member sees exactly their own key");
    assert!(
        !ids.contains(&theirs),
        "a member must NOT see a colleague's personal key"
    );
    assert!(
        !ids.contains(&shared),
        "a member must NOT see the org's shared, unassigned keys either"
    );

    // An admin still sees everything — the narrow view is a member restriction, not a
    // hole in administration.
    let all = repo::list_api_keys(&pool, fixture.org_id)
        .await
        .expect("admin list");
    let all_ids: Vec<uuid::Uuid> = all.iter().map(|k| k.id).collect();
    for key in [mine, theirs, shared] {
        assert!(all_ids.contains(&key), "an admin must see every key");
    }

    cleanup(&pool, &fixture).await;
}

// -----------------------------------------------------------------------------
// Onboarding tour completion.
// -----------------------------------------------------------------------------

/// A fresh signup has never completed onboarding; marking it complete persists (so
/// `GET /api/auth/me` reflects it on a later request, not just the response to the call
/// that set it) and is idempotent — replaying the tour from Settings and finishing it again
/// must not error just because it was already marked once.
#[tokio::test]
async fn completing_onboarding_persists_and_is_idempotent() {
    use aegis_gateway::routes::management;
    use axum::extract::State;

    let Some((state, pool)) = setup().await else {
        return skip("completing_onboarding_persists_and_is_idempotent");
    };

    let fixture = create_org(&pool, "onboarding").await;

    let before = repo::find_user_by_id(&pool, fixture.user_id)
        .await
        .expect("query")
        .expect("user exists");
    assert!(
        before.onboarding_completed_at.is_none(),
        "a fresh signup must not already be marked onboarded"
    );

    let headers = owner_session_headers(&pool, &fixture).await;
    let response = management::complete_onboarding(State(state.clone()), headers.clone()).await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);

    let after = repo::find_user_by_id(&pool, fixture.user_id)
        .await
        .expect("query")
        .expect("user exists");
    assert!(after.onboarding_completed_at.is_some());

    // Replaying the tour and finishing it again must not error.
    let response_again = management::complete_onboarding(State(state), headers).await;
    assert_eq!(response_again.status(), axum::http::StatusCode::OK);

    cleanup(&pool, &fixture).await;
}

#[tokio::test]
async fn clearing_a_keys_scope_returns_it_to_unrestricted_not_a_lockout() {
    // The bug this test exists to prevent: `allowed_models: []` cannot mean "no
    // restriction," because `engine::router::is_allowed` treats an empty-but-present
    // allowlist as "matches nothing" -- a total lockout. `clear_allowed_models` is the
    // only correct way back to unrestricted once a scope has been set.
    let Some((_, pool)) = setup().await else {
        return skip("clearing_a_keys_scope_returns_it_to_unrestricted_not_a_lockout");
    };

    let fixture = create_org(&pool, "clear-scope").await;
    let (_, key_id) = create_key(&pool, &fixture, "scoped").await;

    // Scope it to one provider.
    let scoped = repo::update_api_key(
        &pool,
        fixture.org_id,
        key_id,
        None,
        None,
        None,
        Some(serde_json::json!(["google"])),
        false,
        None,
    )
    .await
    .expect("query")
    .expect("key exists");
    assert_eq!(
        scoped.allowed_model_list(),
        Some(vec!["google".to_string()])
    );

    // An ordinary omitted-field update must leave that scope untouched.
    let untouched = repo::update_api_key(
        &pool,
        fixture.org_id,
        key_id,
        Some("renamed"),
        None,
        None,
        None,
        false,
        None,
    )
    .await
    .expect("query")
    .expect("key exists");
    assert_eq!(
        untouched.allowed_model_list(),
        Some(vec!["google".to_string()]),
        "omitting allowed_models must not touch a previously-set scope"
    );

    // Sending an empty array WITHOUT the clear flag must not silently lock the key out --
    // today's handler always sets clear_allowed_models from a dedicated field, but this
    // proves the repo function itself: an empty array with clear=false is still a real,
    // present (if unusual) allowlist, not a no-op.
    let emptied = repo::update_api_key(
        &pool,
        fixture.org_id,
        key_id,
        None,
        None,
        None,
        Some(serde_json::json!([])),
        false,
        None,
    )
    .await
    .expect("query")
    .expect("key exists");
    assert_eq!(
        emptied.allowed_model_list(),
        Some(Vec::<String>::new()),
        "an explicit empty array is a real (if total-lockout) allowlist, not silently ignored"
    );

    // The actual fix: clear_allowed_models=true returns the key to unrestricted.
    let cleared = repo::update_api_key(
        &pool,
        fixture.org_id,
        key_id,
        None,
        None,
        None,
        None,
        true,
        None,
    )
    .await
    .expect("query")
    .expect("key exists");
    assert_eq!(
        cleared.allowed_model_list(),
        None,
        "clear_allowed_models must return the key to unrestricted (None), not an empty \
         allowlist -- engine::router::is_allowed's own unit tests prove `None` is read as \
         unrestricted; this test proves the DB round-trip actually produces `None`, which \
         a bug in the CASE/COALESCE SQL above could silently break without touching that \
         router logic at all"
    );

    cleanup(&pool, &fixture).await;
}

/// LQ-017: an organisation that never saved email settings has SQL NULL at
/// `settings->'email'`; reading it used to fail to decode, and the owner's Settings and
/// Team pages answered 500 on the live deployment.
#[tokio::test]
async fn lq017_reading_email_settings_an_org_never_saved_is_none_not_an_error() {
    let Some((state, pool)) = setup().await else {
        return skip("lq017_reading_email_settings_an_org_never_saved_is_none_not_an_error");
    };
    let fixture = create_org(&pool, "lq017").await;

    let settings = repo::get_org_email_settings(&pool, state.config.master_keys(), fixture.org_id)
        .await
        .expect("an org with no email settings must not be an error");
    assert!(settings.is_none());

    cleanup(&pool, &fixture).await;
}
