//! Integration tests for membership allocations (ADR-013).
//!
//! A membership allocation is a `budgets` row scoped to (team_id, user_id) together —
//! "how many tokens may this person spend inside this project." These tests prove the
//! database-level contracts the enforcement and roster code lean on: the upsert is
//! idempotent against the partial unique index, the relaxed `budgets_have_one_scope`
//! CHECK still refuses every other scope pairing, and the roster query attributes
//! allocations and usage to exactly one member in exactly one project.
//!
//! Skipped without `AEGIS_TEST_DATABASE_URL` — see `common` for why.

mod common;

use aegis_gateway::metering::usage::UsageEvent;
use common::{cleanup, create_key, create_org, create_org_on_plan, repo, setup, skip};
use uuid::Uuid;

#[tokio::test]
async fn upserting_an_allocation_twice_updates_rather_than_duplicating() {
    let Some((_, pool)) = setup().await else {
        return skip("upserting_an_allocation_twice_updates_rather_than_duplicating");
    };

    let org = create_org(&pool, "membership-upsert").await;
    let team = repo::create_team(&pool, org.org_id, "billing", None, None)
        .await
        .expect("team creation");
    repo::add_team_member(&pool, team.id, org.user_id, "member")
        .await
        .expect("membership");

    let first = repo::upsert_membership_budget(
        &pool,
        org.org_id,
        team.id,
        org.user_id,
        1_000_000,
        Some(500),
        true,
    )
    .await
    .expect("first upsert");
    assert_eq!(first.limit_mc, 1_000_000);
    assert_eq!(first.limit_tokens, Some(500));
    assert!(first.hard_limit);

    // The same membership allocated again with different numbers: must update the
    // existing row, not trip the partial unique index or leave two rows for `from_rows`
    // to fold.
    let second = repo::upsert_membership_budget(
        &pool,
        org.org_id,
        team.id,
        org.user_id,
        2_000_000,
        Some(1_000),
        false,
    )
    .await
    .expect("second upsert");
    assert_eq!(second.id, first.id, "the same row, updated");
    assert_eq!(second.limit_mc, 2_000_000);
    assert!(!second.hard_limit);

    let budgets = repo::list_budgets(&pool, org.org_id).await.expect("list");
    assert_eq!(
        budgets
            .iter()
            .filter(|b| b.team_id == Some(team.id) && b.user_id.is_some())
            .count(),
        1,
        "exactly one allocation row per (project, person)"
    );

    // Clearing removes it; a second clear honestly reports there was nothing left.
    assert!(
        repo::delete_membership_budget(&pool, org.org_id, team.id, org.user_id)
            .await
            .expect("delete")
    );
    assert!(
        !repo::delete_membership_budget(&pool, org.org_id, team.id, org.user_id)
            .await
            .expect("delete again")
    );

    cleanup(&pool, &org).await;
}

#[tokio::test]
async fn the_constraint_still_rejects_every_other_scope_pairing() {
    // 0015 relaxed `budgets_have_one_scope` to admit exactly one new set — {team, user}.
    // Everything else must still be refused, or "one scope per row" quietly becomes
    // "any scopes per row" and `from_rows` starts folding rows into scopes they never
    // named.
    let Some((_, pool)) = setup().await else {
        return skip("the_constraint_still_rejects_every_other_scope_pairing");
    };

    let org = create_org(&pool, "membership-constraint").await;
    let team = repo::create_team(&pool, org.org_id, "platform", None, None)
        .await
        .expect("team creation");
    let (_, key_id) = create_key(&pool, &org, "constraint probe").await;

    // team + key + user: three scopes on one row.
    let team_key_user = repo::create_budget(
        &pool,
        repo::NewBudget {
            org_id: org.org_id,
            team_id: Some(team.id),
            api_key_id: Some(key_id),
            user_id: Some(org.user_id),
            region: None,
            period: "monthly",
            limit_mc: 1_000,
            limit_tokens: None,
            hard_limit: true,
        },
    )
    .await;
    assert!(
        team_key_user.is_err(),
        "team + key + user on one row must violate budgets_have_one_scope"
    );

    // user + region: a person's allocation that is also geography-bound.
    let user_region = repo::create_budget(
        &pool,
        repo::NewBudget {
            org_id: org.org_id,
            team_id: None,
            api_key_id: None,
            user_id: Some(org.user_id),
            region: Some("eu-central"),
            period: "monthly",
            limit_mc: 1_000,
            limit_tokens: None,
            hard_limit: true,
        },
    )
    .await;
    assert!(
        user_region.is_err(),
        "user + region on one row must violate budgets_have_one_scope"
    );

    // The one newly-legal shape must be accepted, proving the relaxation is exactly as
    // wide as intended and no wider in either direction.
    repo::upsert_membership_budget(
        &pool,
        org.org_id,
        team.id,
        org.user_id,
        repo::UNCAPPED_MC,
        Some(10_000),
        true,
    )
    .await
    .expect("team + user must now be a legal scope");

    cleanup(&pool, &org).await;
}

/// A usage record attributed to one member inside one project.
fn record_for(org_id: Uuid, team_id: Uuid, user_id: Uuid, tokens: i64, cost_mc: i64) -> UsageEvent {
    let now = chrono::Utc::now();
    UsageEvent {
        request_id: Uuid::new_v4(),
        org_id,
        api_key_id: None,
        team_id: Some(team_id),
        user_id: Some(user_id),
        requested_model: "openai/gpt-4o".into(),
        served_model: "openai/gpt-4o-mini".into(),
        provider: "openai".into(),
        input_tokens: tokens as u64,
        output_tokens: 0,
        cached_input_tokens: 0,
        cache_write_tokens: 0,
        tokens_estimated: false,
        baseline_cost_mc: cost_mc * 2,
        actual_cost_mc: cost_mc,
        input_cost_mc: 0,
        output_cost_mc: 0,
        gross_savings_mc: cost_mc,
        aegis_fee_mc: 0,
        routing_savings_mc: cost_mc,
        compression_savings_mc: 0,
        cache_savings_mc: 0,
        latency_ms: 100,
        gateway_overhead_ms: 0.5,
        cache_hit: false,
        cache_type: None,
        routing_reason: "complexity".into(),
        complexity_score: None,
        status_code: 200,
        error_type: None,
        tokens_saved_by_compression: 0,
        techniques_fired: None,
        cache_bust_hits: 0,
        explanation: Vec::new(),
        decision: None,
        region: None,
        reserved_mc: 0,
        reserved_tokens: 0,
        created_at: now,
    }
}

#[tokio::test]
async fn the_roster_attributes_allocations_and_usage_to_one_member_in_one_project() {
    let Some((_, pool)) = setup().await else {
        return skip("the_roster_attributes_allocations_and_usage_to_one_member_in_one_project");
    };

    let org = create_org(&pool, "membership-roster").await;
    let checkout = repo::create_team(&pool, org.org_id, "checkout", None, None)
        .await
        .expect("team creation");
    let infra = repo::create_team(&pool, org.org_id, "infra", None, None)
        .await
        .expect("team creation");

    // Unique per run, like every address `common::create_org` makes: a fixed one outlived
    // any run that failed before its cleanup, and every later run then failed on the
    // unique email.
    let colleague = repo::create_user(
        &pool,
        &format!("roster-mate-{}@test.invalid", Uuid::new_v4().simple()),
        Some("$argon2id$fake"),
        None,
    )
    .await
    .expect("user creation");

    repo::add_team_member(&pool, checkout.id, org.user_id, "lead")
        .await
        .expect("membership");
    repo::add_team_member(&pool, checkout.id, colleague.id, "member")
        .await
        .expect("membership");
    // The same person, in a second project — the case that distinguishes a membership
    // allocation from both a team budget and a user budget.
    repo::add_team_member(&pool, infra.id, org.user_id, "member")
        .await
        .expect("membership");

    // Alice: 400 tokens / 5_000 mc in checkout, 700 tokens / 9_000 mc in infra.
    // Colleague: 200 tokens / 2_000 mc in checkout.
    repo::insert_usage_record(
        &pool,
        &record_for(org.org_id, checkout.id, org.user_id, 400, 5_000),
    )
    .await
    .expect("insert");
    repo::insert_usage_record(
        &pool,
        &record_for(org.org_id, infra.id, org.user_id, 700, 9_000),
    )
    .await
    .expect("insert");
    repo::insert_usage_record(
        &pool,
        &record_for(org.org_id, checkout.id, colleague.id, 200, 2_000),
    )
    .await
    .expect("insert");

    // Allocate Alice tokens in checkout only; tokens-only, so the money side carries
    // the UNCAPPED_MC sentinel.
    repo::upsert_membership_budget(
        &pool,
        org.org_id,
        checkout.id,
        org.user_id,
        repo::UNCAPPED_MC,
        Some(1_000),
        true,
    )
    .await
    .expect("allocation");

    let roster = repo::list_team_members_with_usage(&pool, org.org_id, checkout.id)
        .await
        .expect("roster query");

    let alice = roster
        .iter()
        .find(|m| m.user_id == org.user_id)
        .expect("alice on the checkout roster");
    assert_eq!(alice.allocation_tokens, Some(1_000));
    assert_eq!(alice.allocation_mc, Some(repo::UNCAPPED_MC));
    assert_eq!(alice.hard_limit, Some(true));
    assert_eq!(
        (alice.used_tokens, alice.used_mc),
        (400, 5_000),
        "checkout's roster must count only checkout traffic — not alice's infra spend"
    );

    let mate = roster
        .iter()
        .find(|m| m.user_id == colleague.id)
        .expect("colleague on the checkout roster");
    assert_eq!(mate.allocation_tokens, None, "never allocated");
    assert_eq!(mate.hard_limit, None);
    assert_eq!((mate.used_tokens, mate.used_mc), (200, 2_000));

    // And the infra roster sees alice's infra figures with no allocation, because the
    // allocation lives on the (checkout, alice) row, not on alice or on checkout alone.
    let infra_roster = repo::list_team_members_with_usage(&pool, org.org_id, infra.id)
        .await
        .expect("roster query");
    let alice_infra = infra_roster
        .iter()
        .find(|m| m.user_id == org.user_id)
        .expect("alice on the infra roster");
    assert_eq!(alice_infra.allocation_tokens, None);
    assert_eq!((alice_infra.used_tokens, alice_infra.used_mc), (700, 9_000));

    cleanup(&pool, &org).await;
    let _ = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(colleague.id)
        .execute(&pool)
        .await;
}

#[tokio::test]
async fn the_roster_never_reads_another_organisations_usage() {
    // The usage subquery is the one place the roster touches live traffic figures, so
    // it is the one place a dropped org_id becomes a cross-tenant leak. Proven against
    // a second org's live data, not an empty database.
    let Some((_, pool)) = setup().await else {
        return skip("the_roster_never_reads_another_organisations_usage");
    };

    let ours = create_org(&pool, "roster-ours").await;
    let theirs = create_org(&pool, "roster-theirs").await;

    let our_team = repo::create_team(&pool, ours.org_id, "our project", None, None)
        .await
        .expect("team creation");
    let their_team = repo::create_team(&pool, theirs.org_id, "their project", None, None)
        .await
        .expect("team creation");

    repo::add_team_member(&pool, our_team.id, ours.user_id, "member")
        .await
        .expect("membership");
    repo::add_team_member(&pool, their_team.id, theirs.user_id, "member")
        .await
        .expect("membership");

    repo::insert_usage_record(
        &pool,
        &record_for(theirs.org_id, their_team.id, theirs.user_id, 999, 999_999),
    )
    .await
    .expect("insert");

    let roster = repo::list_team_members_with_usage(&pool, ours.org_id, our_team.id)
        .await
        .expect("roster query");
    let member = roster
        .iter()
        .find(|m| m.user_id == ours.user_id)
        .expect("our member");
    assert_eq!(
        (member.used_tokens, member.used_mc),
        (0, 0),
        "CROSS-TENANT LEAK: our roster included another org's usage"
    );

    cleanup(&pool, &ours).await;
    cleanup(&pool, &theirs).await;
}

// ---------------------------------------------------------------------------
// Handler-level: the allocation endpoints, run against the real handlers with a real
// database, the same way `tests/auth_and_billing.rs` exercises the guarded surface.
// ---------------------------------------------------------------------------

/// A session for any user, built directly against the database (see
/// `auth_and_billing.rs::owner_session_headers` for why the login endpoint is skipped).
async fn session_headers(pool: &sqlx::PgPool, user_id: Uuid) -> axum::http::HeaderMap {
    use aegis_gateway::crypto;

    let generated = crypto::generate_session_token();
    repo::create_session(
        pool,
        user_id,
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

async fn response_json(response: axum::response::Response) -> serde_json::Value {
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
        .await
        .expect("body");
    serde_json::from_slice(&body).expect("json body")
}

#[tokio::test]
async fn a_writer_sets_and_clears_an_allocation_through_the_handler() {
    let Some((state, pool)) = setup().await else {
        return skip("a_writer_sets_and_clears_an_allocation_through_the_handler");
    };

    let org = create_org_on_plan(&pool, "allocation-writer", "team").await;
    let headers = session_headers(&pool, org.user_id).await;
    let team = repo::create_team(&pool, org.org_id, "gateway", None, None)
        .await
        .expect("team creation");
    repo::add_team_member(&pool, team.id, org.user_id, "member")
        .await
        .expect("membership");

    use aegis_gateway::routes::management;
    use axum::extract::{Json, Path, State};

    let response = management::set_member_allocation(
        State(state.clone()),
        headers.clone(),
        Path((team.id, org.user_id)),
        Json(management::SetAllocationRequest {
            limit_tokens: Some(5_000),
            limit_mc: None,
            hard_limit: true,
        }),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);

    let roster = repo::list_team_members_with_usage(&pool, org.org_id, team.id)
        .await
        .expect("roster query");
    let member = roster
        .iter()
        .find(|m| m.user_id == org.user_id)
        .expect("member");
    assert_eq!(member.allocation_tokens, Some(5_000));
    assert_eq!(member.allocation_mc, Some(repo::UNCAPPED_MC));

    // The roster endpoint speaks the dashboard's envelope: {"members": [...]}, each row
    // carrying the allocation fields — not the bare array the page used to crash on.
    let response =
        management::list_team_members(State(state.clone()), headers.clone(), Path(team.id)).await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let body = response_json(response).await;
    let members = body
        .get("members")
        .and_then(|m| m.as_array())
        .expect("wrapped members array");
    let expected = org.user_id.to_string();
    let row = members
        .iter()
        .find(|m| m.get("user_id").and_then(|v| v.as_str()) == Some(expected.as_str()))
        .expect("member row");
    assert!(
        row.get("allocation_tokens").is_some() && row.get("used_tokens").is_some(),
        "roster rows carry allocation and usage, got {row}"
    );

    // An allocation for someone not on the roster is refused rather than stored.
    let stranger = repo::create_user(
        &pool,
        &format!("stranger-{}@test.invalid", Uuid::new_v4().simple()),
        Some("$argon2id$fake"),
        None,
    )
    .await
    .expect("user creation");
    repo::add_member(&pool, org.org_id, stranger.id, "member", None)
        .await
        .expect("org membership — but no project membership");
    let response = management::set_member_allocation(
        State(state.clone()),
        headers.clone(),
        Path((team.id, stranger.id)),
        Json(management::SetAllocationRequest {
            limit_tokens: Some(1_000),
            limit_mc: None,
            hard_limit: true,
        }),
    )
    .await;
    assert_eq!(
        response.status(),
        axum::http::StatusCode::BAD_REQUEST,
        "an allocation must require the person to be on the project's roster"
    );

    // Clearing works once, then honestly reports nothing was there.
    let response = management::clear_member_allocation(
        State(state.clone()),
        headers.clone(),
        Path((team.id, org.user_id)),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let response = management::clear_member_allocation(
        State(state.clone()),
        headers,
        Path((team.id, org.user_id)),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::NOT_FOUND);

    cleanup(&pool, &org).await;
    let _ = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(stranger.id)
        .execute(&pool)
        .await;
}

#[tokio::test]
async fn a_lead_of_one_project_cannot_allocate_in_another() {
    // Project-scoped standing, not org-wide: a lead may allocate inside the project they
    // lead, and nowhere else. Another project in the same organisation answers 403: since
    // commit eb60f73 any project member may view a project and every org reader can list
    // them all, so inside the org a project's existence is no secret and
    // `assert_project_lead_or_writer` is a plain authority check. A project in another
    // organisation still answers 404 — that one must not even be confirmed to exist.
    //
    // This test asserted 404 for both, from before eb60f73, and nobody noticed because it
    // crashed earlier on its own plan set-up (a price passed as basis points; audit A-021).
    let Some((state, pool)) = setup().await else {
        return skip("a_lead_of_one_project_cannot_allocate_in_another");
    };

    let org = create_org_on_plan(&pool, "allocation-lead", "team").await;

    // Unique, like every fixture: a fixed address left behind by one failed run would make
    // every later run fail at this line instead of at the assertion that matters.
    let lead = repo::create_user(
        &pool,
        &format!("lead-{}@test.invalid", Uuid::new_v4().simple()),
        Some("$argon2id$fake"),
        None,
    )
    .await
    .expect("user creation");
    repo::add_member(&pool, org.org_id, lead.id, "member", None)
        .await
        .expect("org membership");

    let ours = repo::create_team(&pool, org.org_id, "ours", None, None)
        .await
        .expect("team creation");
    let theirs = repo::create_team(&pool, org.org_id, "theirs", None, None)
        .await
        .expect("team creation");
    repo::add_team_member(&pool, ours.id, lead.id, "lead")
        .await
        .expect("lead of ours");
    repo::add_team_member(&pool, theirs.id, org.user_id, "member")
        .await
        .expect("the owner sits on theirs");

    let headers = session_headers(&pool, lead.id).await;

    use aegis_gateway::routes::management;
    use axum::extract::{Json, Path, State};

    let allocation = || management::SetAllocationRequest {
        limit_tokens: Some(1_000),
        limit_mc: None,
        hard_limit: true,
    };

    let response = management::set_member_allocation(
        State(state.clone()),
        headers.clone(),
        Path((theirs.id, org.user_id)),
        Json(allocation()),
    )
    .await;
    assert_eq!(
        response.status(),
        axum::http::StatusCode::FORBIDDEN,
        "a lead of one project must not allocate in another project of the same org"
    );

    // A project in a different organisation: not even confirmed to exist.
    let other = create_org_on_plan(&pool, "allocation-lead-other", "team").await;
    let foreign = repo::create_team(&pool, other.org_id, "foreign", None, None)
        .await
        .expect("team creation");
    repo::add_team_member(&pool, foreign.id, other.user_id, "member")
        .await
        .expect("membership");
    let response = management::set_member_allocation(
        State(state.clone()),
        headers.clone(),
        Path((foreign.id, other.user_id)),
        Json(allocation()),
    )
    .await;
    assert_eq!(
        response.status(),
        axum::http::StatusCode::NOT_FOUND,
        "another organisation's project must answer 404, not 403"
    );
    cleanup(&pool, &other).await;

    // Their own project: allowed, which is the workflow the feature exists for.
    repo::add_team_member(&pool, ours.id, org.user_id, "member")
        .await
        .expect("the owner sits on ours too");
    let response = management::set_member_allocation(
        State(state.clone()),
        headers,
        Path((ours.id, org.user_id)),
        Json(allocation()),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::OK);

    cleanup(&pool, &org).await;
    let _ = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(lead.id)
        .execute(&pool)
        .await;
}

#[tokio::test]
async fn a_free_plan_org_cannot_set_an_allocation() {
    // The allocation endpoints are budget features: hiding the control in the dashboard
    // is not the restriction, the 403 is.
    let Some((state, pool)) = setup().await else {
        return skip("a_free_plan_org_cannot_set_an_allocation");
    };

    let org = create_org(&pool, "allocation-free").await;
    let headers = session_headers(&pool, org.user_id).await;
    let team = repo::create_team(&pool, org.org_id, "free project", None, None)
        .await
        .expect("team creation");
    repo::add_team_member(&pool, team.id, org.user_id, "member")
        .await
        .expect("membership");

    use aegis_gateway::routes::management;
    use axum::extract::{Json, Path, State};

    let response = management::set_member_allocation(
        State(state),
        headers,
        Path((team.id, org.user_id)),
        Json(management::SetAllocationRequest {
            limit_tokens: Some(1_000),
            limit_mc: None,
            hard_limit: true,
        }),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);

    let budgets = repo::list_budgets(&pool, org.org_id).await.expect("query");
    assert!(
        budgets
            .iter()
            .all(|b| !(b.team_id == Some(team.id) && b.user_id.is_some())),
        "no allocation row may be written for a plan that does not include budgets"
    );

    cleanup(&pool, &org).await;
}

#[tokio::test]
async fn the_request_log_narrows_to_one_member_and_names_them() {
    // The member filter on `list_requests` and the LEFT JOIN users that resolves
    // `usage_records.user_id` to a name — the requests page's Member column and its
    // roster drill-down both lean on these two behaviours.
    let Some((_, pool)) = setup().await else {
        return skip("the_request_log_narrows_to_one_member_and_names_them");
    };

    let org = create_org(&pool, "log-member").await;
    let team = repo::create_team(&pool, org.org_id, "checkout", None, None)
        .await
        .expect("team creation");

    let colleague = repo::create_user(
        &pool,
        &format!("log-mate-{}@test.invalid", Uuid::new_v4().simple()),
        Some("$argon2id$fake"),
        Some("Log Mate"),
    )
    .await
    .expect("user creation");

    repo::add_team_member(&pool, team.id, org.user_id, "lead")
        .await
        .expect("membership");
    repo::add_team_member(&pool, team.id, colleague.id, "member")
        .await
        .expect("membership");

    repo::insert_usage_record(
        &pool,
        &record_for(org.org_id, team.id, org.user_id, 100, 1_000),
    )
    .await
    .expect("insert");
    repo::insert_usage_record(
        &pool,
        &record_for(org.org_id, team.id, colleague.id, 200, 2_000),
    )
    .await
    .expect("insert");

    let from = chrono::Utc::now() - chrono::Duration::hours(1);
    let to = chrono::Utc::now() + chrono::Duration::hours(1);

    let mate_only = repo::list_requests(
        &pool,
        org.org_id,
        from,
        to,
        100,
        0,
        Some(team.id),
        Some(colleague.id),
    )
    .await
    .expect("query");
    assert_eq!(
        mate_only.len(),
        1,
        "the member filter narrows within the project"
    );
    assert_eq!(mate_only[0].user_id, Some(colleague.id));
    assert_eq!(
        mate_only[0].user_name.as_deref(),
        Some("Log Mate"),
        "the log resolves usage_records.user_id to a name via LEFT JOIN users"
    );

    // Unfiltered: both members' records come back, each attributed.
    let all = repo::list_requests(&pool, org.org_id, from, to, 100, 0, Some(team.id), None)
        .await
        .expect("query");
    assert_eq!(all.len(), 2);
    assert!(
        all.iter().all(|r| r.user_id.is_some()),
        "every attributed record carries its member id"
    );

    cleanup(&pool, &org).await;
    let _ = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(colleague.id)
        .execute(&pool)
        .await;
}

#[tokio::test]
async fn creating_a_project_with_a_budget_number_gets_an_enforced_budget_row() {
    // teams.monthly_budget_mc used to be where the create form's figure went to die —
    // written, never read by enforcement. The handler now mirrors it into a real budget
    // row, and answers in the {"team": ...} envelope the dashboard reads.
    let Some((state, pool)) = setup().await else {
        return skip("creating_a_project_with_a_budget_number_gets_an_enforced_budget_row");
    };

    let org = create_org_on_plan(&pool, "budgeted-create", "team").await;
    let headers = session_headers(&pool, org.user_id).await;

    use aegis_gateway::routes::management;
    use axum::extract::{Json, State};

    let response = management::create_team(
        State(state),
        headers,
        Json(management::CreateTeamRequest {
            name: "budgeted".into(),
            monthly_budget_mc: Some(500_000),
            default_routing_mode: None,
        }),
    )
    .await;
    assert_eq!(response.status(), axum::http::StatusCode::CREATED);

    let body = response_json(response).await;
    let team_id: Uuid = body["team"]["id"]
        .as_str()
        .expect("the response is wrapped as {\"team\": ...}")
        .parse()
        .expect("team id parses");

    let budget = repo::find_team_budget(&pool, org.org_id, team_id)
        .await
        .expect("query")
        .expect("the project's budget figure became an enforced budget row");
    assert_eq!(budget.limit_mc, 500_000);
    assert!(budget.hard_limit);

    cleanup(&pool, &org).await;
}
