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
    /// gateway still running pre-0027 code during a rolling deploy.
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
            "a pre-0027 writer's copy is labelled legacy by the column default"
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

        // On: a tenant-key copy the member — and only the member — can reveal.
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
        assert_eq!(
            approved["key"]["can_reveal"], false,
            "not for the approving owner"
        );
        assert_eq!(stored_copy(&pool, on_id).await.1, Some(2));
        let (status, body) = reveal(&state, &member, on_id).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["api_key"], approved["api_key"]);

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
        repo::set_allow_key_reveal(&pool, org.org_id, true)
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
}

// ---------------------------------------------------------------------------
// A-039: the master key is rotatable — previous keys keep decrypting, and
// `rotate-master-key` re-encrypts every stored column, idempotently, and touches nothing
// it cannot read.
// ---------------------------------------------------------------------------

mod a039_master_key_rotation {
    use super::*;
    use crate::common::{cleanup, create_org, Fixture};
    use aegis_gateway::cache::durable::DurableCache;
    use aegis_gateway::crypto::{self, KeyScope, MasterKeys};
    use aegis_gateway::db::repo::EncryptedColumn;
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

    /// One row in every encrypted column, all sealed under one key.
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
        repo::set_allow_key_reveal(pool, org.org_id, true)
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
                    axum::http::HeaderMap::new(),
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
