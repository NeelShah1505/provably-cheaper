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
