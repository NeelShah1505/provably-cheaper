//! Shared harness for integration tests.
//!
//! # Why these tests skip rather than fail without a database
//!
//! `AEGIS_TEST_DATABASE_URL` is set in CI and usually not locally. When it is absent the
//! tests return early instead of failing, so `cargo test` is green on a fresh clone with
//! nothing installed but Rust — the property `docs/adr/0004-runtime-checked-sql.md` exists
//! to protect.
//!
//! The obvious objection is that a skipped test proves nothing, and that is true. The
//! mitigation is that CI always provides the database, so nothing merges without these
//! having run. What is avoided is the far worse failure mode where a contributor sees red
//! tests on a clean checkout, learns the suite is unreliable, and stops reading it.

// Cargo compiles this module separately into every integration test binary, and each one
// uses a different subset of it. Without this, adding a helper that only one test file
// needs breaks the build for all the others.
#![allow(dead_code)]

use aegis_gateway::db::pool;
use aegis_gateway::store::RedisStore;
use aegis_gateway::AppState;
use sqlx::PgPool;
use uuid::Uuid;

/// Connect to the test database, or return `None` when one is not configured.
///
/// Prints a clearly marked notice so a skipped run is visible in the output rather than
/// looking like a pass.
///
/// # Why one pool per test and not one per process
///
/// A process-wide `OnceCell<PgPool>` looks like the obvious cure for connection
/// exhaustion, but it cannot work here: every `#[tokio::test]` builds its own runtime and
/// drops it when the test returns, and a `PgPool`'s sockets are registered with the I/O
/// driver of the runtime that opened them. Once that runtime is gone those connections are
/// dead while still occupying slots, so the next test to borrow one either panics ("a Tokio
/// 1.x context was found, but it is being shutdown") or waits out `acquire_timeout`
/// (`PoolTimedOut`, surfacing as 500s). That is what six DB-backed suites did here, and what
/// hung CI for 46 minutes on 2026-10-26 (commits c9f387a and 576e100).
///
/// What is shared process-wide is the *work*, not the pool: migrations and partition
/// maintenance run once ([`SCHEMA_READY`]) instead of once per test, and each pool holds at
/// most five connections and none while idle — five because
/// `a008_turning_reveal_off_during_an_in_flight_create_leaves_no_copy` and its two siblings
/// hold one connection on an INSERT queued behind a row lock while polling
/// `pg_stat_activity` on another, and time out with fewer — so a whole suite's worth of
/// concurrent tests fits well inside the ceiling of either CI's Postgres
/// (`.gitlab-ci.yml` and `.github/workflows/ci.yml` both raise it; the GitHub runner's
/// default is 100 — track R review round 1).
pub async fn test_pool() -> Option<PgPool> {
    let url = std::env::var("AEGIS_TEST_DATABASE_URL").ok()?;

    let pool = match sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .min_connections(0)
        .acquire_timeout(std::time::Duration::from_secs(60))
        .connect(&url)
        .await
    {
        Ok(pool) => pool,
        Err(e) => {
            // A configured-but-unreachable database is a real failure, not a skip.
            panic!("AEGIS_TEST_DATABASE_URL is set but unreachable: {e}");
        }
    };

    // Once per process, not once per test: the schema is the same for every test in this
    // binary, and `sqlx`'s migrator takes a lock on the whole database while it runs, so
    // doing it per test was pure contention. The cell holds a unit, never the pool, so
    // nothing outlives the runtime that created it.
    SCHEMA_READY
        .get_or_init(|| async {
            pool::migrate(&pool).await.expect("migrations must apply");
            pool::maintain_partitions(&pool)
                .await
                .expect("usage partitions must exist");
        })
        .await;

    Some(pool)
}

/// Whether this test binary has already migrated the test database ([`test_pool`]).
static SCHEMA_READY: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

/// Connect to a real Redis instance, or return `None` when one is not configured.
///
/// The counterpart to [`test_pool`] for exactly the gap the enterprise readiness audit
/// found: CI has provisioned a real Redis service container and set
/// `AEGIS_TEST_REDIS_URL` since this project's CI was written, and until this helper
/// existed, no test anywhere read that variable — every "atomic under concurrency" proof
/// (the rate limiter, the scheduler's distributed claim, the budget reservation) had only
/// ever run against `MemoryStore`, whose atomicity comes from a single in-process mutex
/// and says nothing about whether the equivalent Lua scripts and `INCRBY` calls are
/// genuinely atomic against a real Redis server.
pub async fn test_redis_store() -> Option<RedisStore> {
    let url = std::env::var("AEGIS_TEST_REDIS_URL").ok()?;
    match RedisStore::connect(&url).await {
        Ok(store) => Some(store),
        // A configured-but-unreachable Redis is a real failure, not a skip — mirrors
        // test_pool's identical reasoning for AEGIS_TEST_DATABASE_URL.
        Err(e) => panic!("AEGIS_TEST_REDIS_URL is set but unreachable: {e}"),
    }
}

/// Announce a Redis-specific skip.
pub fn skip_redis(test_name: &str) {
    eprintln!(
        "SKIPPED {test_name}: set AEGIS_TEST_REDIS_URL to run this test against real Redis \
         (CI always does)"
    );
}

/// Announce a skip so it is visible in test output.
pub fn skip(test_name: &str) {
    eprintln!(
        "SKIPPED {test_name}: set AEGIS_TEST_DATABASE_URL to run integration tests \
         (CI always does)"
    );
}

/// Build application state backed by a real database.
pub fn state_with(pool: PgPool) -> AppState {
    AppState {
        db: Some(pool),
        ..AppState::for_tests()
    }
}

/// A test organisation with an owner, created fresh.
pub struct Fixture {
    pub org_id: Uuid,
    pub user_id: Uuid,
    pub email: String,
}

/// Create an isolated organisation and owner on the Free plan — what a real signup gets.
///
/// Every fixture gets a unique email and slug so tests can run concurrently and repeatedly
/// against the same database without colliding or needing a truncate between runs.
///
/// Free, not Enterprise: every fixture used to be created on `enterprise` (commit
/// `2f66682`), so no test exercised Free/Pro/Team gating unless it remembered to downgrade
/// first (audit A-044). A test that genuinely needs a paid plan asks for one with
/// [`create_org_on_plan`].
pub async fn create_org(pool: &PgPool, label: &str) -> Fixture {
    create_org_on_plan(pool, label, "free").await
}

/// [`create_org`] on a named plan. The savings share follows the plan exactly as it does
/// for a real organisation (`repo::create_org_with_owner`).
pub async fn create_org_on_plan(pool: &PgPool, label: &str, plan: &str) -> Fixture {
    use aegis_gateway::db::repo;

    let unique = Uuid::new_v4().simple().to_string();
    let email = format!("{label}-{}@test.invalid", &unique[..12]);

    let user = repo::create_user(pool, &email, Some("$argon2id$fake"), Some(label))
        .await
        .expect("user creation");

    let org = repo::create_org_with_owner(
        pool,
        &format!("{label} org"),
        &format!("{label}-{}", &unique[..12]),
        plan,
        user.id,
    )
    .await
    .expect("org creation");

    Fixture {
        org_id: org.id,
        user_id: user.id,
        email,
    }
}

/// The savings-share rate a real organisation on `plan` is billed at, as the `i32`
/// `repo::update_org_plan` takes. A test that changes a plan mid-test uses this rather than
/// typing a rate: three once passed a price (29_900) here, which the database's
/// 0..=10_000 CHECK rejected (audit A-021).
pub fn savings_share_bp(plan: &str) -> i32 {
    aegis_gateway::money::savings_share_basis_points(plan) as i32
}

/// Create a shared (unassigned) API key for an organisation, returning the plaintext and
/// its id.
pub async fn create_key(pool: &PgPool, fixture: &Fixture, name: &str) -> (String, Uuid) {
    create_key_assigned(pool, fixture, name, None).await
}

/// Create an API key issued to a specific person, so its traffic attributes to them.
pub async fn create_key_assigned(
    pool: &PgPool,
    fixture: &Fixture,
    name: &str,
    assigned_to: Option<Uuid>,
) -> (String, Uuid) {
    use aegis_gateway::crypto;
    use aegis_gateway::db::repo;

    let generated = crypto::generate_api_key();
    let key = repo::create_api_key(
        pool,
        fixture.org_id,
        Some(fixture.user_id),
        name,
        &generated.prefix,
        &generated.hash,
        None,
        60,
        None,
        None,
        None,
        assigned_to,
        None,
    )
    .await
    .expect("key creation");

    (generated.plaintext, key.id)
}

/// Remove a fixture organisation and everything cascading from it.
pub async fn cleanup(pool: &PgPool, fixture: &Fixture) {
    let _ = sqlx::query("DELETE FROM organizations WHERE id = $1")
        .bind(fixture.org_id)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(fixture.user_id)
        .execute(pool)
        .await;
}

/// Shorthand for state plus a pool in one call.
pub async fn setup() -> Option<(AppState, PgPool)> {
    let pool = test_pool().await?;
    Some((state_with(pool.clone()), pool))
}

/// Re-export so tests need only one import.
///
/// Not every integration test binary that pulls in `common` uses this one — `#![allow(
/// dead_code)]` above covers unused functions, but not an unused `pub use`, so it needs
/// its own allow rather than tripping `-D warnings` in whichever binary happens not to
/// touch `repo` directly.
#[allow(unused_imports)]
pub use aegis_gateway::db::repo;

/// A semantic store whose `drop_collection` always fails, and which otherwise behaves like
/// the in-memory one.
///
/// Qdrant refusing a drop (auth, or a locked collection) is the one part of the purge
/// contract a caller can act on: `POST /api/cache/purge` answers 207 with
/// `failed_tiers == ["semantic"]`, so the operator knows the answers are unaddressable but
/// still stored. The unit path was covered and the route-level shape was not, which is how
/// a regression in it would have shipped silently (A-033, track R review round 4).
pub struct UndroppableVectorStore {
    inner: aegis_gateway::cache::semantic::MemoryVectorStore,
}

impl UndroppableVectorStore {
    pub fn new() -> UndroppableVectorStore {
        UndroppableVectorStore {
            inner: aegis_gateway::cache::semantic::MemoryVectorStore::new(),
        }
    }
}

impl Default for UndroppableVectorStore {
    fn default() -> UndroppableVectorStore {
        UndroppableVectorStore::new()
    }
}

#[async_trait::async_trait]
impl aegis_gateway::cache::semantic::VectorStore for UndroppableVectorStore {
    async fn search(
        &self,
        org_id: Uuid,
        embedding_model: &str,
        embedding: &[f32],
        threshold: f32,
    ) -> aegis_gateway::error::Result<Option<aegis_gateway::cache::semantic::SemanticHit>> {
        self.inner
            .search(org_id, embedding_model, embedding, threshold)
            .await
    }

    async fn search_namespace(
        &self,
        org_id: Uuid,
        embedding_model: &str,
        embedding: &[f32],
        threshold: f32,
        namespace: &str,
        limit: usize,
    ) -> aegis_gateway::error::Result<Vec<aegis_gateway::cache::semantic::SemanticHit>> {
        self.inner
            .search_namespace(
                org_id,
                embedding_model,
                embedding,
                threshold,
                namespace,
                limit,
            )
            .await
    }

    async fn upsert(
        &self,
        org_id: Uuid,
        embedding: aegis_gateway::cache::semantic::Embedding,
        entry: aegis_gateway::cache::semantic::SemanticEntry,
    ) -> aegis_gateway::error::Result<()> {
        self.inner.upsert(org_id, embedding, entry).await
    }

    async fn drop_collection(&self, _org_id: Uuid) -> aegis_gateway::error::Result<()> {
        Err(aegis_gateway::error::AegisError::Internal(
            "qdrant refused the drop".into(),
        ))
    }

    async fn count(&self, org_id: Uuid) -> aegis_gateway::error::Result<usize> {
        self.inner.count(org_id).await
    }

    async fn purge_expired_sweep(
        &self,
        cutoff_unix: i64,
        own_orgs: &std::collections::HashSet<Uuid>,
    ) -> aegis_gateway::error::Result<u64> {
        self.inner.purge_expired_sweep(cutoff_unix, own_orgs).await
    }
}
