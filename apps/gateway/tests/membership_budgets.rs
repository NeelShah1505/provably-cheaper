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
use common::{cleanup, create_key, create_org, repo, setup, skip};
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

    let colleague = repo::create_user(
        &pool,
        "roster-mate@test.invalid",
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
