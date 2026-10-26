//! Cross-tenant isolation tests.
//!
//! `MASTER_BUILD.md` Part 13 item 2 calls a cross-tenant leak company-ending, and Part 9
//! item 4 requires integration tests that attempt cross-tenant access and confirm it
//! fails. This file is that requirement.
//!
//! Each test creates two genuinely separate organisations and has one deliberately try to
//! reach the other's data through the real repository functions — the same code the API
//! handlers call. A test that only checked a `WHERE` clause by reading source would not
//! catch a handler that bypasses the repository; these go through the actual query path.

mod common;

use common::{cleanup, create_key, create_org, repo, setup, skip};
use uuid::Uuid;

#[tokio::test]
async fn an_organisation_cannot_read_another_organisations_api_key() {
    let Some((_, pool)) = setup().await else {
        return skip("an_organisation_cannot_read_another_organisations_api_key");
    };

    let victim = create_org(&pool, "victim").await;
    let attacker = create_org(&pool, "attacker").await;
    let (_, victim_key_id) = create_key(&pool, &victim, "victim-production").await;

    // The victim can see their own key.
    let own = repo::find_api_key(&pool, victim.org_id, victim_key_id)
        .await
        .expect("query");
    assert!(own.is_some(), "an org must be able to read its own key");

    // The attacker, knowing the exact key id, gets nothing.
    let stolen = repo::find_api_key(&pool, attacker.org_id, victim_key_id)
        .await
        .expect("query");
    assert!(
        stolen.is_none(),
        "CROSS-TENANT LEAK: one organisation read another organisation's API key"
    );

    cleanup(&pool, &victim).await;
    cleanup(&pool, &attacker).await;
}

#[tokio::test]
async fn an_organisation_cannot_revoke_another_organisations_key() {
    let Some((_, pool)) = setup().await else {
        return skip("an_organisation_cannot_revoke_another_organisations_key");
    };

    let victim = create_org(&pool, "victim-revoke").await;
    let attacker = create_org(&pool, "attacker-revoke").await;
    let (_, victim_key_id) = create_key(&pool, &victim, "production").await;

    let revoked = repo::revoke_api_key(&pool, attacker.org_id, victim_key_id)
        .await
        .expect("query");
    assert!(
        !revoked,
        "an org revoked another org's key — denial of service"
    );

    // And the key still works for its owner.
    let key = repo::find_api_key(&pool, victim.org_id, victim_key_id)
        .await
        .expect("query")
        .expect("key still exists");
    assert!(
        key.is_usable(),
        "the victim's key was disabled by another tenant"
    );

    cleanup(&pool, &victim).await;
    cleanup(&pool, &attacker).await;
}

#[tokio::test]
async fn an_organisation_cannot_read_another_organisations_provider_credential() {
    // The most sensitive data we hold: a customer's own provider key.
    let Some((_, pool)) = setup().await else {
        return skip("an_organisation_cannot_read_another_organisations_provider_credential");
    };

    let victim = create_org(&pool, "victim-cred").await;
    let attacker = create_org(&pool, "attacker-cred").await;

    let credential = repo::create_credential(
        &pool,
        victim.org_id,
        "openai",
        b"encrypted-bytes-here",
        Some("...abcd"),
        None,
        Some("production"),
        true,
    )
    .await
    .expect("credential creation");

    let stolen = repo::find_credential(&pool, attacker.org_id, credential.id)
        .await
        .expect("query");
    assert!(
        stolen.is_none(),
        "CROSS-TENANT LEAK: one organisation read another organisation's provider credential"
    );

    let deleted = repo::delete_credential(&pool, attacker.org_id, credential.id)
        .await
        .expect("query");
    assert!(!deleted, "an org deleted another org's provider credential");

    cleanup(&pool, &victim).await;
    cleanup(&pool, &attacker).await;
}

#[tokio::test]
async fn usage_records_are_never_visible_across_tenants() {
    let Some((state, pool)) = setup().await else {
        return skip("usage_records_are_never_visible_across_tenants");
    };

    use aegis_gateway::metering::savings::SavingsBreakdown;
    use aegis_gateway::metering::usage::UsageEvent;
    use aegis_gateway::money::MicroCents;
    use aegis_gateway::types::{CacheOutcome, RoutingReason, TokenUsage};
    use chrono::{Duration, Utc};

    let victim = create_org(&pool, "victim-usage").await;
    let attacker = create_org(&pool, "attacker-usage").await;

    let event = UsageEvent::new(
        uuid::Uuid::new_v4(),
        victim.org_id,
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
        200,
        0.4,
        CacheOutcome::Miss,
        RoutingReason::Complexity,
        Some(0.2),
        200,
    );
    let inserted = repo::insert_usage_record(&pool, &event)
        .await
        .expect("insert");
    assert!(inserted, "the usage record should have been written");

    let from = Utc::now() - Duration::hours(1);
    let to = Utc::now() + Duration::hours(1);

    let own = repo::usage_summary(&pool, victim.org_id, from, to)
        .await
        .expect("query");
    assert_eq!(own.requests, 1, "an org must see its own usage");

    let stolen = repo::usage_summary(&pool, attacker.org_id, from, to)
        .await
        .expect("query");
    assert_eq!(
        stolen.requests, 0,
        "CROSS-TENANT LEAK: usage from another organisation appeared in the summary"
    );

    let rows = repo::list_requests(&pool, attacker.org_id, from, to, 100, 0, None, None)
        .await
        .expect("query");
    assert!(
        rows.is_empty(),
        "CROSS-TENANT LEAK: another organisation's requests appeared in the log"
    );

    drop(state);
    cleanup(&pool, &victim).await;
    cleanup(&pool, &attacker).await;
}

#[tokio::test]
async fn a_user_cannot_reach_an_organisation_they_do_not_belong_to() {
    let Some((_, pool)) = setup().await else {
        return skip("a_user_cannot_reach_an_organisation_they_do_not_belong_to");
    };

    let victim = create_org(&pool, "victim-org").await;
    let outsider = create_org(&pool, "outsider-org").await;

    // The membership check is part of the query, so an outsider gets nothing even with a
    // valid organisation id.
    let reachable = repo::find_org_for_user(&pool, victim.org_id, outsider.user_id)
        .await
        .expect("query");
    assert!(
        reachable.is_none(),
        "CROSS-TENANT LEAK: a non-member resolved another organisation"
    );

    // The genuine member can.
    let own = repo::find_org_for_user(&pool, victim.org_id, victim.user_id)
        .await
        .expect("query");
    assert!(
        own.is_some(),
        "a member must be able to reach their own org"
    );

    cleanup(&pool, &victim).await;
    cleanup(&pool, &outsider).await;
}

#[tokio::test]
async fn teams_budgets_and_policies_are_all_org_scoped() {
    // A sweep across the remaining tenant-owned resources, so a newly added one is less
    // likely to be the one nobody checked.
    let Some((_, pool)) = setup().await else {
        return skip("teams_budgets_and_policies_are_all_org_scoped");
    };

    let victim = create_org(&pool, "victim-sweep").await;
    let attacker = create_org(&pool, "attacker-sweep").await;

    let team = repo::create_team(&pool, victim.org_id, "engineering", Some(1_000_000), None)
        .await
        .expect("team creation");
    let budget = repo::create_budget(
        &pool,
        repo::NewBudget {
            org_id: victim.org_id,
            team_id: None,
            api_key_id: None,
            user_id: None,
            region: None,
            period: "monthly",
            limit_mc: 500_000,
            limit_tokens: None,
            hard_limit: true,
        },
    )
    .await
    .expect("budget creation");
    let policy = repo::create_policy(
        &pool,
        victim.org_id,
        "default",
        &serde_json::json!([{"when": {}, "then": {"passthrough": true}}]),
    )
    .await
    .expect("policy creation");

    assert!(
        repo::list_teams(&pool, attacker.org_id)
            .await
            .expect("query")
            .is_empty(),
        "CROSS-TENANT LEAK: teams"
    );
    assert!(
        repo::list_budgets(&pool, attacker.org_id)
            .await
            .expect("query")
            .is_empty(),
        "CROSS-TENANT LEAK: budgets"
    );
    assert!(
        repo::list_policies(&pool, attacker.org_id)
            .await
            .expect("query")
            .is_empty(),
        "CROSS-TENANT LEAK: policies"
    );

    assert!(!repo::delete_team(&pool, attacker.org_id, team.id)
        .await
        .expect("query"));
    assert!(!repo::delete_budget(&pool, attacker.org_id, budget.id)
        .await
        .expect("query"));
    assert!(!repo::delete_policy(&pool, attacker.org_id, policy.id)
        .await
        .expect("query"));
    assert!(
        repo::update_team(&pool, attacker.org_id, team.id, "pwned")
            .await
            .expect("query")
            .is_none(),
        "CROSS-TENANT LEAK: an attacker organisation renamed a victim's project"
    );
    // The name really is untouched, not just the row count.
    assert_eq!(
        repo::list_teams(&pool, victim.org_id).await.expect("query")[0].name,
        "engineering"
    );

    // The owner still has all three.
    assert_eq!(
        repo::list_teams(&pool, victim.org_id)
            .await
            .expect("query")
            .len(),
        1
    );
    assert_eq!(
        repo::list_budgets(&pool, victim.org_id)
            .await
            .expect("query")
            .len(),
        1
    );
    assert_eq!(
        repo::list_policies(&pool, victim.org_id)
            .await
            .expect("query")
            .len(),
        1
    );

    cleanup(&pool, &victim).await;
    cleanup(&pool, &attacker).await;
}

#[tokio::test]
async fn a_project_lead_is_only_a_lead_of_the_team_they_were_added_to() {
    // team_memberships existed since migration 0001 with no write path anywhere in the
    // application — a team could be created and nobody could ever actually join it. This
    // proves the write path (added for IG-1 §1) and, more importantly, that leading one
    // team confers no authority over a different one, even within the same organisation.
    let Some((_, pool)) = setup().await else {
        return skip("a_project_lead_is_only_a_lead_of_the_team_they_were_added_to");
    };

    let org = create_org(&pool, "project-lead").await;
    // Unique per run, like every address `common::create_org` makes: a fixed one outlived
    // any run that failed before its cleanup, and every later run then failed on the
    // unique email.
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

    let led_team = repo::create_team(&pool, org.org_id, "led-project", None, None)
        .await
        .expect("team creation");
    let other_team = repo::create_team(&pool, org.org_id, "other-project", None, None)
        .await
        .expect("team creation");
    repo::add_team_member(&pool, led_team.id, lead.id, "lead")
        .await
        .expect("team membership");

    assert_eq!(
        repo::role_in_team(&pool, led_team.id, lead.id)
            .await
            .expect("query"),
        Some("lead".to_string())
    );
    assert_eq!(
        repo::role_in_team(&pool, other_team.id, lead.id)
            .await
            .expect("query"),
        None,
        "leading one project must not resolve as leading a different one"
    );

    // Changing role is an upsert, not a duplicate row.
    repo::add_team_member(&pool, led_team.id, lead.id, "member")
        .await
        .expect("role change");
    assert_eq!(
        repo::role_in_team(&pool, led_team.id, lead.id)
            .await
            .expect("query"),
        Some("member".to_string())
    );

    assert!(repo::remove_team_member(&pool, led_team.id, lead.id)
        .await
        .expect("query"));
    assert_eq!(
        repo::role_in_team(&pool, led_team.id, lead.id)
            .await
            .expect("query"),
        None
    );

    cleanup(&pool, &org).await;
    let _ = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(lead.id)
        .execute(&pool)
        .await;
}

#[tokio::test]
async fn team_membership_and_budgets_do_not_leak_across_teams_in_the_same_org() {
    let Some((_, pool)) = setup().await else {
        return skip("team_membership_and_budgets_do_not_leak_across_teams_in_the_same_org");
    };

    let org = create_org(&pool, "same-org-teams").await;
    let team_a = repo::create_team(&pool, org.org_id, "team-a", None, None)
        .await
        .expect("team creation");
    let team_b = repo::create_team(&pool, org.org_id, "team-b", None, None)
        .await
        .expect("team creation");

    // team_belongs_to_org is the guard every project-scoped handler runs first. Both teams
    // belong to this org; a random id must not.
    assert!(repo::team_belongs_to_org(&pool, team_a.id, org.org_id)
        .await
        .expect("query"));
    assert!(
        !repo::team_belongs_to_org(&pool, Uuid::new_v4(), org.org_id)
            .await
            .expect("query")
    );

    repo::create_budget(
        &pool,
        repo::NewBudget {
            org_id: org.org_id,
            team_id: Some(team_a.id),
            api_key_id: None,
            user_id: None,
            region: None,
            period: "monthly",
            limit_mc: 100_000,
            limit_tokens: Some(50_000),
            hard_limit: true,
        },
    )
    .await
    .expect("budget creation");

    let budgets = repo::list_budgets(&pool, org.org_id).await.expect("query");
    let team_a_budget = budgets
        .iter()
        .find(|b| b.team_id == Some(team_a.id))
        .expect("team_a's budget must be listed");
    assert_eq!(team_a_budget.limit_tokens, Some(50_000));
    assert!(
        !budgets.iter().any(|b| b.team_id == Some(team_b.id)),
        "a budget scoped to team_a must not also apply to team_b"
    );

    cleanup(&pool, &org).await;
}

#[tokio::test]
async fn a_user_scoped_budget_only_names_one_person() {
    let Some((_, pool)) = setup().await else {
        return skip("a_user_scoped_budget_only_names_one_person");
    };

    let org = create_org(&pool, "user-budget").await;
    let other = repo::create_user(
        &pool,
        &format!("other-{}@test.invalid", Uuid::new_v4().simple()),
        Some("$argon2id$fake"),
        None,
    )
    .await
    .expect("user creation");
    repo::add_member(&pool, org.org_id, other.id, "member", None)
        .await
        .expect("org membership");

    repo::create_budget(
        &pool,
        repo::NewBudget {
            org_id: org.org_id,
            team_id: None,
            api_key_id: None,
            user_id: Some(org.user_id),
            region: None,
            period: "monthly",
            limit_mc: 25_000,
            limit_tokens: None,
            hard_limit: true,
        },
    )
    .await
    .expect("budget creation");

    let budgets = repo::list_budgets(&pool, org.org_id).await.expect("query");
    assert!(budgets.iter().any(|b| b.user_id == Some(org.user_id)));
    assert!(
        !budgets.iter().any(|b| b.user_id == Some(other.id)),
        "a budget scoped to one person must not resolve for a different one"
    );

    // A membership allocation (ADR-013) is a different thing from a user budget: the
    // same person, scoped to one project. Both must coexist as separate rows — and the
    // membership row still must not resolve for the other person.
    let project = repo::create_team(&pool, org.org_id, "payments", None, None)
        .await
        .expect("team creation");
    repo::upsert_membership_budget(
        &pool,
        org.org_id,
        project.id,
        org.user_id,
        repo::UNCAPPED_MC,
        Some(5_000),
        true,
    )
    .await
    .expect("allocation");

    let budgets = repo::list_budgets(&pool, org.org_id).await.expect("query");
    assert_eq!(
        budgets
            .iter()
            .filter(|b| b.user_id == Some(org.user_id))
            .count(),
        2,
        "the user-scoped budget and the membership allocation are two rows"
    );
    assert!(
        budgets
            .iter()
            .any(|b| b.team_id == Some(project.id) && b.user_id == Some(org.user_id)),
        "the membership row names both the project and the person"
    );

    cleanup(&pool, &org).await;
    let _ = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(other.id)
        .execute(&pool)
        .await;
}

#[tokio::test]
async fn per_person_usage_summaries_only_include_that_persons_own_keys() {
    // The whole point of `assigned_to_user_id` and `usage_records.user_id`: "what did this
    // employee spend" must be answerable, and must not include a colleague's spend.
    let Some((_, pool)) = setup().await else {
        return skip("per_person_usage_summaries_only_include_that_persons_own_keys");
    };

    let org = create_org(&pool, "per-person-usage").await;
    let colleague = repo::create_user(
        &pool,
        &format!("colleague-{}@test.invalid", Uuid::new_v4().simple()),
        Some("$argon2id$fake"),
        None,
    )
    .await
    .expect("user creation");
    repo::add_member(&pool, org.org_id, colleague.id, "member", None)
        .await
        .expect("org membership");

    let now = chrono::Utc::now();
    let record_for = |user_id: Uuid, cost_mc: i64| aegis_gateway::metering::usage::UsageEvent {
        request_id: Uuid::new_v4(),
        org_id: org.org_id,
        api_key_id: None,
        team_id: None,
        user_id: Some(user_id),
        requested_model: "openai/gpt-4o".into(),
        served_model: "openai/gpt-4o-mini".into(),
        provider: "openai".into(),
        input_tokens: 100,
        output_tokens: 50,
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
    };

    repo::insert_usage_record(&pool, &record_for(org.user_id, 1_000))
        .await
        .expect("insert");
    repo::insert_usage_record(&pool, &record_for(org.user_id, 2_000))
        .await
        .expect("insert");
    repo::insert_usage_record(&pool, &record_for(colleague.id, 9_000))
        .await
        .expect("insert");

    let from = now - chrono::Duration::hours(1);
    let to = now + chrono::Duration::hours(1);

    let owner_summary = repo::usage_summary_for_user(&pool, org.org_id, org.user_id, from, to)
        .await
        .expect("query");
    assert_eq!(owner_summary.requests, 2);
    assert_eq!(owner_summary.actual_cost_mc, 3_000);

    let colleague_summary = repo::usage_summary_for_user(&pool, org.org_id, colleague.id, from, to)
        .await
        .expect("query");
    assert_eq!(colleague_summary.requests, 1);
    assert_eq!(
        colleague_summary.actual_cost_mc, 9_000,
        "CROSS-PERSON LEAK: one employee's usage summary included a colleague's spend"
    );

    cleanup(&pool, &org).await;
    let _ = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(colleague.id)
        .execute(&pool)
        .await;
}

#[tokio::test]
async fn analytics_series_and_project_rollups_stay_inside_one_organisation() {
    // The two queries behind the analytics view. Both aggregate across a whole org, which
    // is exactly the shape that leaks another tenant's figures if `org_id` is ever dropped
    // from the WHERE clause — so both are proven here against a second org's live data,
    // not just against an empty database.
    let Some((_, pool)) = setup().await else {
        return skip("analytics_series_and_project_rollups_stay_inside_one_organisation");
    };

    let ours = create_org(&pool, "analytics-ours").await;
    let theirs = create_org(&pool, "analytics-theirs").await;

    let project = repo::create_team(&pool, ours.org_id, "checkout", None, None)
        .await
        .expect("team creation");

    let now = chrono::Utc::now();
    let record =
        |org_id: Uuid, team_id: Option<Uuid>, cost_mc: i64, at: chrono::DateTime<chrono::Utc>| {
            aegis_gateway::metering::usage::UsageEvent {
                request_id: Uuid::new_v4(),
                org_id,
                api_key_id: None,
                team_id,
                user_id: None,
                requested_model: "openai/gpt-4o".into(),
                served_model: "openai/gpt-4o-mini".into(),
                provider: "openai".into(),
                input_tokens: 100,
                output_tokens: 50,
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
                created_at: at,
            }
        };

    // Two requests today on the project, one today with no project, one yesterday.
    let yesterday = now - chrono::Duration::days(1);
    for event in [
        record(ours.org_id, Some(project.id), 1_000, now),
        record(ours.org_id, Some(project.id), 2_000, now),
        record(ours.org_id, None, 500, now),
        record(ours.org_id, Some(project.id), 4_000, yesterday),
        // The neighbour's traffic, which must never appear in any figure below.
        record(theirs.org_id, None, 99_000, now),
    ] {
        repo::insert_usage_record(&pool, &event)
            .await
            .expect("insert");
    }

    let from = yesterday - chrono::Duration::hours(1);
    let to = now + chrono::Duration::hours(1);

    // --- Daily series, whole org ---
    let series = repo::daily_usage_series(&pool, ours.org_id, from, to, None)
        .await
        .expect("query");
    let total: i64 = series.iter().map(|d| d.actual_cost_mc).sum();
    assert_eq!(
        total, 7_500,
        "CROSS-TENANT LEAK or wrong grouping: expected only this org's 1000+2000+500+4000"
    );
    assert!(
        series.windows(2).all(|w| w[0].day <= w[1].day),
        "the series must come back oldest first — a chart plots it in the order given"
    );

    // --- Daily series, narrowed to one project ---
    let project_series = repo::daily_usage_series(&pool, ours.org_id, from, to, Some(project.id))
        .await
        .expect("query");
    let project_total: i64 = project_series.iter().map(|d| d.actual_cost_mc).sum();
    assert_eq!(
        project_total, 7_000,
        "the project filter must exclude the unattributed 500 request"
    );

    // --- Per-project rollup ---
    let projects = repo::usage_by_team(&pool, ours.org_id, from, to)
        .await
        .expect("query");
    assert_eq!(
        projects.len(),
        2,
        "one row for the project, one unattributed"
    );

    let named = projects
        .iter()
        .find(|p| p.team_id == Some(project.id))
        .expect("the project's own row");
    assert_eq!(named.team_name.as_deref(), Some("checkout"));
    assert_eq!(named.requests, 3);
    assert_eq!(named.actual_cost_mc, 7_000);

    let unattributed = projects
        .iter()
        .find(|p| p.team_id.is_none())
        .expect("unattributed spend is reported, not dropped");
    assert_eq!(unattributed.actual_cost_mc, 500);
    assert!(
        unattributed.team_name.is_none(),
        "unattributed spend has no project name to borrow"
    );

    assert!(
        projects[0].actual_cost_mc >= projects[1].actual_cost_mc,
        "highest spend first, so the table needs no client-side sort"
    );

    cleanup(&pool, &ours).await;
    cleanup(&pool, &theirs).await;
}

#[tokio::test]
async fn per_member_usage_attributes_tokens_to_the_right_person_and_project() {
    // The query behind the "by member" tables on Savings and Requests. Three properties
    // matter and each has bitten a similar query in this codebase before: it must not
    // cross tenants, it must not silently drop the shared-key traffic that has no person
    // attached (or the rows stop summing to the org total), and the project filter must
    // actually narrow rather than being ignored.
    let Some((_, pool)) = setup().await else {
        return skip("per_member_usage_attributes_tokens_to_the_right_person_and_project");
    };

    let ours = create_org(&pool, "member-usage-ours").await;
    let theirs = create_org(&pool, "member-usage-theirs").await;

    // A second person in the same organisation, so "grouped by member" has something to
    // separate rather than one row that would pass by accident.
    let colleague = repo::create_user(
        &pool,
        &format!("colleague-{}@test.invalid", Uuid::new_v4().simple()),
        Some("$argon2id$fake"),
        Some("Colleague"),
    )
    .await
    .expect("colleague creation");
    repo::add_member(
        &pool,
        ours.org_id,
        colleague.id,
        "member",
        Some(ours.user_id),
    )
    .await
    .expect("membership");

    let checkout = repo::create_team(&pool, ours.org_id, "checkout", None, None)
        .await
        .expect("team creation");
    let infra = repo::create_team(&pool, ours.org_id, "infra", None, None)
        .await
        .expect("team creation");

    let now = chrono::Utc::now();
    let record =
        |org_id: Uuid, team_id: Option<Uuid>, user_id: Option<Uuid>, input: u64, output: u64| {
            aegis_gateway::metering::usage::UsageEvent {
                request_id: Uuid::new_v4(),
                org_id,
                api_key_id: None,
                team_id,
                user_id,
                requested_model: "openai/gpt-4o".into(),
                served_model: "openai/gpt-4o-mini".into(),
                provider: "openai".into(),
                input_tokens: input,
                output_tokens: output,
                cached_input_tokens: 0,
                cache_write_tokens: 0,
                tokens_estimated: false,
                baseline_cost_mc: 2_000,
                actual_cost_mc: 1_000,
                input_cost_mc: 0,
                output_cost_mc: 0,
                gross_savings_mc: 1_000,
                aegis_fee_mc: 0,
                routing_savings_mc: 1_000,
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
        };

    for event in [
        // The owner: two requests in checkout, one in infra.
        record(ours.org_id, Some(checkout.id), Some(ours.user_id), 100, 10),
        record(ours.org_id, Some(checkout.id), Some(ours.user_id), 200, 20),
        record(ours.org_id, Some(infra.id), Some(ours.user_id), 999, 99),
        // The colleague: one request in checkout.
        record(ours.org_id, Some(checkout.id), Some(colleague.id), 50, 5),
        // A shared project key with nobody attached — real spend, no person.
        record(ours.org_id, Some(checkout.id), None, 7, 3),
        // The neighbour, which must never appear in any figure below.
        record(theirs.org_id, None, Some(theirs.user_id), 500_000, 500_000),
    ] {
        repo::insert_usage_record(&pool, &event)
            .await
            .expect("insert");
    }

    let from = now - chrono::Duration::hours(1);
    let to = now + chrono::Duration::hours(1);

    // --- Whole organisation, every project ---
    let all = repo::usage_by_member(&pool, ours.org_id, None, from, to)
        .await
        .expect("query");

    let owner_row = all
        .iter()
        .find(|m| m.user_id == Some(ours.user_id))
        .expect("the owner's row");
    assert_eq!(owner_row.requests, 3);
    assert_eq!(
        owner_row.input_tokens, 1_299,
        "input tokens sum across both projects"
    );
    assert_eq!(owner_row.output_tokens, 129);
    assert_eq!(owner_row.user_email.as_deref(), Some(ours.email.as_str()));

    let colleague_row = all
        .iter()
        .find(|m| m.user_id == Some(colleague.id))
        .expect("the colleague's row");
    assert_eq!(colleague_row.requests, 1);
    assert_eq!(colleague_row.input_tokens, 50);
    assert_eq!(colleague_row.output_tokens, 5);

    let unattributed = all
        .iter()
        .find(|m| m.user_id.is_none())
        .expect("shared-key spend is reported, not dropped — the rows must sum to the org");
    assert_eq!(unattributed.requests, 1);
    assert!(
        unattributed.user_email.is_none(),
        "spend with no person attached has no identity to borrow"
    );

    let total_requests: i64 = all.iter().map(|m| m.requests).sum();
    assert_eq!(
        total_requests, 5,
        "CROSS-TENANT LEAK or dropped rows: this org made exactly 5 requests"
    );

    assert!(
        all.windows(2)
            .all(|w| w[0].actual_cost_mc >= w[1].actual_cost_mc),
        "highest spend first, so the table needs no client-side sort"
    );

    // --- Narrowed to one project ---
    let in_checkout = repo::usage_by_member(&pool, ours.org_id, Some(checkout.id), from, to)
        .await
        .expect("query");

    let owner_in_checkout = in_checkout
        .iter()
        .find(|m| m.user_id == Some(ours.user_id))
        .expect("the owner's checkout row");
    assert_eq!(
        owner_in_checkout.requests, 2,
        "the project filter must exclude the owner's infra request"
    );
    assert_eq!(
        owner_in_checkout.input_tokens, 300,
        "100 + 200 in checkout; the 999 in infra must not be counted"
    );
    assert_eq!(owner_in_checkout.output_tokens, 30);

    cleanup(&pool, &ours).await;
    cleanup(&pool, &theirs).await;
}

#[tokio::test]
async fn an_organisation_cannot_claim_another_organisations_sso_email_domain() {
    // sso_start resolves "sign in with SSO" from an email address alone — it has no
    // org_id in its WHERE clause, only LOWER(email_domain) = LOWER($1). Without an
    // application-layer check, nothing on the schema (only UNIQUE(org_id, protocol),
    // never on email_domain itself) stops two tenants from both configuring the same
    // domain, at which point whichever row that query happens to return would silently
    // redirect the *other* tenant's employees into the first tenant's identity provider —
    // an account-takeover-shaped bug, not merely a UX one.
    let Some((_, pool)) = setup().await else {
        return skip("an_organisation_cannot_claim_another_organisations_sso_email_domain");
    };

    let first = create_org(&pool, "sso-domain-first").await;
    let second = create_org(&pool, "sso-domain-second").await;

    let secret = b"placeholder-ciphertext";
    repo::upsert_sso_connection(
        &pool,
        first.org_id,
        "https://idp.example/first",
        "client-1",
        secret,
        "shared-domain-test.example",
    )
    .await
    .expect("first org configures the domain");

    // The second organisation must be refused before ever writing a row.
    let claimed =
        repo::sso_domain_claimed_by_another_org(&pool, second.org_id, "shared-domain-test.example")
            .await
            .expect("query");
    assert!(
        claimed,
        "CROSS-TENANT LEAK: a second organisation could claim a domain the first org \
         already owns for SSO"
    );

    // The first organisation reconfiguring its own domain must not trip its own check —
    // this is an ownership check, not a domain-is-taken check.
    let not_claimed_by_self =
        repo::sso_domain_claimed_by_another_org(&pool, first.org_id, "shared-domain-test.example")
            .await
            .expect("query");
    assert!(
        !not_claimed_by_self,
        "an organisation reconfiguring its own already-claimed domain must not be blocked"
    );

    // And the domain lookup that a real login attempt performs resolves to the org that
    // actually owns it, never the other one.
    let resolved = repo::find_sso_connection_by_domain(&pool, "shared-domain-test.example")
        .await
        .expect("query")
        .expect("connection exists");
    assert_eq!(resolved.org_id, first.org_id);

    cleanup(&pool, &first).await;
    cleanup(&pool, &second).await;
}

/// `GET /v1/models` (key auth) through the full router; the listed ids.
async fn listed_for_key(state: &aegis_gateway::AppState, key: &str) -> Vec<String> {
    use tower::ServiceExt;
    let request = axum::http::Request::builder()
        .method("GET")
        .uri("/v1/models")
        .header("authorization", format!("Bearer {key}"))
        .body(axum::body::Body::empty())
        .unwrap();
    let response = aegis_gateway::build_router(state.clone())
        .oneshot(request)
        .await
        .expect("the router always answers");
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 22)
        .await
        .unwrap();
    serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn one_organisations_provider_listing_never_narrows_another_organisations_reach() {
    // `provider_model_discovery` is org-scoped (migration 0029, CLAUDE.md rule 2): one
    // organisation's Google listing must never hide a model from another organisation
    // with its own Google key — not in the dashboard catalogue, not in `/v1/models`, not
    // in routing (fix round 2 review: nothing tested it).
    use tower::ServiceExt;
    let Some((_, pool)) = setup().await else {
        return skip(
            "one_organisations_provider_listing_never_narrows_another_organisations_reach",
        );
    };
    // A loopback Google that answers every generateContent and records the path.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let paths = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen = paths.clone();
    let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
        let seen = seen.clone();
        async move {
            seen.lock().unwrap().push(uri.path().to_string());
            axum::Json(serde_json::json!({
                "candidates": [{"content": {"role": "model", "parts": [{"text": "ok"}]},
                                "finishReason": "STOP"}],
                "usageMetadata": {"promptTokenCount": 10, "candidatesTokenCount": 5,
                                  "totalTokenCount": 15}
            }))
        }
    });
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base_url = format!("http://{address}/v1beta");

    let mut config = aegis_gateway::config::Config::for_tests();
    // The fixture organisations live in the schema's default region.
    config.region = "eu-central".to_string();
    let state = aegis_gateway::AppState {
        http: aegis_gateway::providers::build_http_client(&config).unwrap(),
        config: std::sync::Arc::new(config),
        db: Some(pool.clone()),
        ..aegis_gateway::AppState::for_tests()
    };
    let narrowed = create_org(&pool, "listing-narrowed").await;
    let untouched = create_org(&pool, "listing-untouched").await;
    let mut keys = Vec::new();
    for fixture in [&narrowed, &untouched] {
        let encrypted =
            aegis_gateway::crypto::encrypt(&state.config.master_key, b"sk-listing-test").unwrap();
        repo::create_credential(
            &pool,
            fixture.org_id,
            "google",
            &encrypted,
            Some("...test"),
            Some(&base_url),
            None,
            true,
        )
        .await
        .unwrap();
        keys.push(create_key(&pool, fixture, "listing").await.0);
    }
    // Org A's key lists no Gemini 3.8 Flash.
    repo::record_provider_model_discovery(
        &pool,
        narrowed.org_id,
        "google",
        &["gemini-3.6-flash".to_string()],
    )
    .await
    .unwrap();

    // The repository never returns one organisation's listing for another.
    assert!(repo::list_provider_model_discovery(&pool, untouched.org_id)
        .await
        .unwrap()
        .is_empty());

    // The dashboard catalogue.
    let catalogue = |fixture: &common::Fixture| {
        let (state, pool, user_id) = (state.clone(), pool.clone(), fixture.user_id);
        async move {
            let generated = aegis_gateway::crypto::generate_session_token();
            repo::create_session(
                &pool,
                user_id,
                &generated.hash,
                chrono::Utc::now() + chrono::Duration::days(1),
            )
            .await
            .unwrap();
            let mut headers = axum::http::HeaderMap::new();
            headers.insert(
                axum::http::header::COOKIE,
                format!("aegis_session={}", generated.plaintext)
                    .parse()
                    .unwrap(),
            );
            let response = aegis_gateway::routes::management::model_catalogue(
                axum::extract::State(state),
                headers,
            )
            .await;
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 22)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            body["models"]
                .as_array()
                .unwrap()
                .iter()
                .find(|m| m["model_id"] == "google/gemini-3.8-flash")
                .cloned()
                .unwrap()
        }
    };
    assert_eq!(
        catalogue(&narrowed).await["unreachable_reason"],
        "not_listed_by_provider"
    );
    let other = catalogue(&untouched).await;
    assert_eq!(other["is_reachable"], true, "CROSS-TENANT: {other}");

    // The client catalogue.
    assert!(!listed_for_key(&state, &keys[0])
        .await
        .contains(&"google/gemini-3.8-flash".to_string()));
    assert!(
        listed_for_key(&state, &keys[1])
            .await
            .contains(&"google/gemini-3.8-flash".to_string()),
        "CROSS-TENANT: another organisation's listing hid a model from /v1/models"
    );

    // Routing: org B's request for 3.8 Flash is sent to Google as 3.8 Flash.
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("authorization", format!("Bearer {}", keys[1]))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            serde_json::json!({
                "model": "google/gemini-3.8-flash",
                "messages": [{"role": "user", "content":
                    "Analyze this stack trace, diagnose the root cause, and architect a fix \
                     that prevents the same class of bug across the codebase."}]
            })
            .to_string(),
        ))
        .unwrap();
    let response = aegis_gateway::build_router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::OK);
    assert_eq!(
        response.headers()["x-aegis-model"].to_str().unwrap(),
        "google/gemini-3.8-flash",
        "CROSS-TENANT: another organisation's listing re-routed this request"
    );
    assert!(paths
        .lock()
        .unwrap()
        .iter()
        .any(|path| path.contains("gemini-3.8-flash")));

    cleanup(&pool, &narrowed).await;
    cleanup(&pool, &untouched).await;
}

#[tokio::test]
async fn explicit_routing_feedback_cannot_touch_another_organisations_request() {
    // `POST /v1/feedback` takes a request id and teaches routing v2 an ability offset for
    // the model that served it. The request id is the caller's only input, so the lookup
    // is scoped to the caller's organisation: another tenant's id must be
    // indistinguishable from one that never existed, or a competitor could both learn
    // which model served a request and move the estimate Aegis routes that org by.
    let Some((state, pool)) = setup().await else {
        return skip("explicit_routing_feedback_cannot_touch_another_organisations_request");
    };

    let owner = create_org(&pool, "feedback-owner").await;
    let other = create_org(&pool, "feedback-other").await;
    let (owner_key, _) = create_key(&pool, &owner, "feedback-owner").await;
    let (other_key, _) = create_key(&pool, &other, "feedback-other").await;

    let request_id = Uuid::new_v4();
    let event = aegis_gateway::metering::usage::UsageEvent {
        request_id,
        org_id: owner.org_id,
        api_key_id: None,
        team_id: None,
        user_id: None,
        requested_model: "auto".into(),
        served_model: "openai/gpt-4.1-mini".into(),
        provider: "openai".into(),
        input_tokens: 100,
        output_tokens: 50,
        cached_input_tokens: 0,
        cache_write_tokens: 0,
        tokens_estimated: false,
        baseline_cost_mc: 2_000,
        actual_cost_mc: 1_000,
        input_cost_mc: 0,
        output_cost_mc: 0,
        gross_savings_mc: 1_000,
        aegis_fee_mc: 0,
        routing_savings_mc: 1_000,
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
        // What routing v2 records for a scored decision: the task it routed as and the
        // served model's predicted acceptance, which is what the rating corrects.
        decision: Some(serde_json::json!({
            "task": "coding",
            "scored": true,
            "served": {"model": "openai/gpt-4.1-mini", "p_accept": 0.9},
        })),
        region: None,
        reserved_mc: 0,
        reserved_tokens: 0,
        created_at: chrono::Utc::now(),
    };
    repo::insert_usage_record(&pool, &event)
        .await
        .expect("insert");

    let rate = |key: &str| {
        let state = state.clone();
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/feedback")
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                serde_json::json!({"request_id": request_id, "rating": "down"}).to_string(),
            ))
            .unwrap();
        async move {
            use tower::ServiceExt;
            let response = aegis_gateway::build_router(state)
                .oneshot(request)
                .await
                .unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            let body: serde_json::Value =
                serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
            (status, body)
        }
    };

    let (status, body) = rate(&other_key).await;
    assert_eq!(
        status,
        axum::http::StatusCode::NOT_FOUND,
        "CROSS-TENANT: another organisation rated this request: {body}"
    );
    assert!(
        !body.to_string().contains("gpt-4.1-mini"),
        "CROSS-TENANT: the refusal named the model that served another org's request: {body}"
    );

    let (status, body) = rate(&owner_key).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["recorded"], true, "{body}");
    assert_eq!(body["model"], "openai/gpt-4.1-mini", "{body}");
    assert_eq!(body["task"], "coding", "{body}");

    // One answer, one rating: the deployment-wide estimate pools every organisation's
    // evidence, so a repeated rating must not be able to move it twice.
    let (status, body) = rate(&owner_key).await;
    assert_eq!(status, axum::http::StatusCode::OK, "{body}");
    assert_eq!(body["recorded"], false, "{body}");

    cleanup(&pool, &owner).await;
    cleanup(&pool, &other).await;
}
