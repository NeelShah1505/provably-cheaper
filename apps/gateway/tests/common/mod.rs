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
use tokio::sync::OnceCell;
use uuid::Uuid;

/// Connect to the test database, or return `None` when one is not configured.
///
/// Prints a clearly marked notice so a skipped run is visible in the output rather than
/// looking like a pass.
/// Each test builds its own small pool on purpose. A `static` pool shared between tests
/// deadlocks: every `#[tokio::test]` runs on a runtime of its own, and a `PgPool` keeps its
/// connections and reaper on the runtime that created it, so the first test to finish takes
/// that runtime down and every later acquire waits forever on I/O that can no longer
/// complete (CI hung here for 46 minutes on 2026-10-26, commits c9f387a and 576e100).
///
/// What a shared pool was trying to solve — running out of connections — is handled without
/// sharing one: a pool of two connections that keeps none idle, and the migrations run once
/// per process rather than once per test. `cargo test` runs one test binary at a time and
/// parallelises tests inside it up to the core count, so the ceiling is a few cores' worth of
/// pools, well inside Postgres's default 100 (the CI Postgres allows 500 anyway). Five is the
/// floor, not a guess: `a008_a_new_key_reports_the_copy_it_stored_not_the_one_it_offered` and
/// its two siblings hold one connection on an INSERT queued behind a row lock while polling
/// `pg_stat_activity` on another, and time out with fewer.
pub async fn test_pool() -> Option<PgPool> {
    let url = std::env::var("AEGIS_TEST_DATABASE_URL").ok()?;

    let pool = match sqlx::postgres::PgPoolOptions::new()
        .max_connections(5)
        .min_connections(0)
        .connect(&url)
        .await
    {
        Ok(pool) => pool,
        Err(e) => {
            // A configured-but-unreachable database is a real failure, not a skip.
            panic!("AEGIS_TEST_DATABASE_URL is set but unreachable: {e}");
        }
    };

    // Once per process, not once per test: the schema is the same for all of them, and
    // sqlx serialises concurrent migrations behind an advisory lock anyway. The cell holds
    // a unit, never the pool, so nothing outlives the runtime that created it.
    static MIGRATED: OnceCell<()> = OnceCell::const_new();
    MIGRATED
        .get_or_init(|| async {
            pool::migrate(&pool).await.expect("migrations must apply");
            pool::maintain_partitions(&pool)
                .await
                .expect("usage partitions must exist");
        })
        .await;

    Some(pool)
}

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
