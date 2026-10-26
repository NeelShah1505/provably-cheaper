//! The migration that revokes credentials published in the repository's history (D-022,
//! FA-021), run against the isolated test database.
//!
//! Like `pricing_migrations.rs`, the migration is executed verbatim (`include_str!`) inside a
//! transaction that is always rolled back, against rows shaped like a production database.

mod common;

use chrono::{DateTime, Utc};
use common::{skip, test_pool};
use sha2::{Digest, Sha256};
use sqlx::{Postgres, Transaction};
use uuid::Uuid;

const MIGRATION: &str = include_str!("../migrations/0030_revoke_published_credentials.sql");

/// Every distinct `aegis_sk_` token in `git log --all -p` on 2026-10-25 (the hash-only scan in
/// the migration's header). Pinned so a dropped or mis-pasted VALUES row fails here.
const PUBLISHED_KEY_COUNT: usize = 9;

/// The id scripts/seed.sql gives its platform admin.
const SEED_ADMIN_ID: &str = "00000000-0000-0000-0000-000000000001";

/// The hashes the migration revokes, read back out of its own SQL.
fn revoked_hashes() -> Vec<String> {
    MIGRATION
        .split("('")
        .skip(1)
        .filter_map(|s| s.split("')").next())
        .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_string)
        .collect()
}

fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

async fn insert_user(tx: &mut Transaction<'_, Postgres>, tag: &str) -> Uuid {
    let user = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, email, name, password_hash) VALUES ($1, $2, 'QA', NULL)")
        .bind(user)
        .bind(format!("cred-mig-{tag}-{user}@aegis-test.local"))
        .execute(&mut **tx)
        .await
        .unwrap();
    user
}

async fn org_and_user(tx: &mut Transaction<'_, Postgres>, tag: &str) -> (Uuid, Uuid) {
    let org = Uuid::new_v4();
    let user = insert_user(tx, tag).await;
    sqlx::query(
        "INSERT INTO organizations (id, name, slug, plan) VALUES ($1, 'Cred mig', $2, 'pro')",
    )
    .bind(org)
    .bind(format!("cred-mig-{org}"))
    .execute(&mut **tx)
    .await
    .unwrap();
    (org, user)
}

/// Make the key with `hash` exist with the given `revoked_at`, and return its id.
///
/// api_keys.key_hash is UNIQUE, and a test database that scripts/seed.sql was ever run
/// against already holds the seed key's row, so an existing row is reset rather than
/// duplicated (the transaction is rolled back either way).
async fn upsert_key(
    tx: &mut Transaction<'_, Postgres>,
    org: Uuid,
    user: Uuid,
    hash: &str,
    revoked_at: Option<DateTime<Utc>>,
) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO api_keys (id, org_id, created_by, name, key_prefix, key_hash, revoked_at)
         VALUES ($1, $2, $3, 'qa', 'aegis_sk_test', $4, $5)
         ON CONFLICT (key_hash) DO UPDATE SET revoked_at = EXCLUDED.revoked_at
         RETURNING id",
    )
    .bind(Uuid::new_v4())
    .bind(org)
    .bind(user)
    .bind(hash)
    .bind(revoked_at)
    .fetch_one(&mut **tx)
    .await
    .unwrap()
}

async fn revoked_at(tx: &mut Transaction<'_, Postgres>, id: Uuid) -> Option<DateTime<Utc>> {
    sqlx::query_scalar("SELECT revoked_at FROM api_keys WHERE id = $1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .unwrap()
}

async fn insert_live_session(tx: &mut Transaction<'_, Postgres>, user: Uuid) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO sessions (user_id, token_hash, expires_at)
         VALUES ($1, $2, NOW() + INTERVAL '7 days')
         RETURNING id",
    )
    .bind(user)
    .bind(sha256_hex(&Uuid::new_v4().to_string()))
    .fetch_one(&mut **tx)
    .await
    .unwrap()
}

/// Whether the session still exists and is still live (`find_user_by_session` accepts only
/// `expires_at > NOW()`). Panics if the row was deleted: the migration must expire, not delete.
async fn session_is_live(tx: &mut Transaction<'_, Postgres>, session: Uuid) -> bool {
    sqlx::query_scalar("SELECT expires_at > NOW() FROM sessions WHERE id = $1")
        .bind(session)
        .fetch_one(&mut **tx)
        .await
        .expect("the session row is kept (expired, never deleted)")
}

/// Every published key is revoked, an unrelated key is untouched, a key its owner had already
/// revoked keeps its original revocation time, and a second run changes nothing.
#[tokio::test]
async fn every_published_key_is_revoked_and_no_other_key_is_touched() {
    let Some(pool) = test_pool().await else {
        return skip("every_published_key_is_revoked_and_no_other_key_is_touched");
    };
    let hashes = revoked_hashes();
    assert_eq!(
        hashes.len(),
        PUBLISHED_KEY_COUNT,
        "the migration lists every published key hash"
    );
    let mut distinct = hashes.clone();
    distinct.sort();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        hashes.len(),
        "no published key hash is listed twice"
    );

    let mut tx = pool.begin().await.expect("transaction");
    let (org, user) = org_and_user(&mut tx, "keys").await;

    // The last published key was revoked by its owner long ago: the guard must keep that time
    // (NOW() is the transaction's start time, so only a fixed past value can prove it).
    let owner_revoked_at: DateTime<Utc> = "2026-01-01T00:00:00Z".parse().unwrap();
    let (already_revoked_hash, active_hashes) = hashes.split_last().unwrap();
    let mut active = Vec::new();
    for hash in active_hashes {
        active.push(upsert_key(&mut tx, org, user, hash, None).await);
    }
    let already_revoked = upsert_key(
        &mut tx,
        org,
        user,
        already_revoked_hash,
        Some(owner_revoked_at),
    )
    .await;
    let unrelated_hash = sha256_hex(&format!("aegis_sk_{}", Uuid::new_v4().simple()));
    let unrelated = upsert_key(&mut tx, org, user, &unrelated_hash, None).await;

    sqlx::raw_sql(MIGRATION)
        .execute(&mut *tx)
        .await
        .expect("migration runs");
    for (id, hash) in active.iter().zip(active_hashes) {
        assert!(
            revoked_at(&mut tx, *id).await.is_some(),
            "the key with published hash {hash} is revoked"
        );
    }
    assert_eq!(
        revoked_at(&mut tx, already_revoked).await,
        Some(owner_revoked_at),
        "a key its owner already revoked keeps the original revocation time"
    );
    assert_eq!(
        revoked_at(&mut tx, unrelated).await,
        None,
        "an unrelated key keeps working"
    );

    // Move the new revocations into the past so a second run that rewrote them would show.
    sqlx::query(
        "UPDATE api_keys SET revoked_at = revoked_at - INTERVAL '1 day' WHERE id = ANY($1)",
    )
    .bind(&active)
    .execute(&mut *tx)
    .await
    .unwrap();
    let mut first = Vec::new();
    for id in &active {
        first.push(revoked_at(&mut tx, *id).await);
    }
    sqlx::raw_sql(MIGRATION)
        .execute(&mut *tx)
        .await
        .expect("second run");
    let mut second = Vec::new();
    for id in &active {
        second.push(revoked_at(&mut tx, *id).await);
    }
    assert_eq!(
        first, second,
        "re-running keeps every original revocation time"
    );
    assert_eq!(
        revoked_at(&mut tx, unrelated).await,
        None,
        "still untouched after a re-run"
    );
    tx.rollback().await.unwrap();
}

/// The seed.sql platform admin is disabled, and its live sessions expired, only while its
/// password is still the published one, whatever its email has been renamed to.
#[tokio::test]
async fn seeded_platform_admin_is_disabled_only_with_the_published_password() {
    let Some(pool) = test_pool().await else {
        return skip("seeded_platform_admin_is_disabled_only_with_the_published_password");
    };
    let published_hash = MIGRATION
        .split("password_hash = '")
        .nth(1)
        .and_then(|s| s.split('\'').next())
        .expect("published argon2 hash in the migration")
        .to_string();
    let admin = Uuid::parse_str(SEED_ADMIN_ID).unwrap();
    // A well-formed argon2id string that is not the published hash (base64 of "operator" and
    // "changed"): an operator who set a real password.
    let changed_hash = "$argon2id$v=19$m=19456,t=2,p=1$b3BlcmF0b3I$Y2hhbmdlZA".to_string();
    let renamed = format!("ops-{}@company.example", Uuid::new_v4().simple());

    let cases = [
        (
            "published password",
            published_hash.clone(),
            "dev@aegis.local".to_string(),
            true,
        ),
        (
            "renamed, published password",
            published_hash.clone(),
            renamed,
            true,
        ),
        (
            "changed password",
            changed_hash,
            "dev@aegis.local".to_string(),
            false,
        ),
    ];
    for (case, password_hash, email, expect_disabled) in cases {
        let mut tx = pool.begin().await.expect("transaction");
        sqlx::query(
            "INSERT INTO users (id, email, name, password_hash, is_admin)
             VALUES ($1, $2, 'Dev', $3, true)
             ON CONFLICT (id) DO UPDATE
                 SET email = $2, password_hash = $3, is_admin = true, disabled_at = NULL",
        )
        .bind(admin)
        .bind(&email)
        .bind(&password_hash)
        .execute(&mut *tx)
        .await
        .unwrap();
        let admin_session = insert_live_session(&mut tx, admin).await;
        let bystander = insert_user(&mut tx, "bystander").await;
        let bystander_session = insert_live_session(&mut tx, bystander).await;

        sqlx::raw_sql(MIGRATION)
            .execute(&mut *tx)
            .await
            .expect("migration runs");

        let (hash, is_admin, disabled): (Option<String>, bool, bool) = sqlx::query_as(
            "SELECT password_hash, is_admin, disabled_at IS NOT NULL FROM users WHERE id = $1",
        )
        .bind(admin)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let live_admin_sessions: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sessions WHERE user_id = $1 AND expires_at > NOW()",
        )
        .bind(admin)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let admin_session_live = session_is_live(&mut tx, admin_session).await;
        if expect_disabled {
            assert_eq!(
                (hash, is_admin, disabled),
                (None, false, true),
                "{case}: login removed"
            );
            assert!(
                !admin_session_live,
                "{case}: the signed-in session is expired"
            );
            assert_eq!(live_admin_sessions, 0, "{case}: no live session remains");
        } else {
            assert_eq!(
                (hash.as_deref(), is_admin, disabled),
                (Some(password_hash.as_str()), true, false),
                "{case}: account untouched"
            );
            assert!(admin_session_live, "{case}: the operator stays signed in");
        }
        assert!(
            session_is_live(&mut tx, bystander_session).await,
            "{case}: another user's session is never touched"
        );
        tx.rollback().await.unwrap();
    }
}

/// scripts/seed.sql, local development only (it refuses to run elsewhere).
const SEED: &str = include_str!("../../../scripts/seed.sql");

/// The seed's writes: the statements between its `BEGIN;` and `COMMIT;`, which sit behind
/// the psql-only local-dev guard and so cannot be run through sqlx with the rest.
fn seed_writes() -> &'static str {
    let start = SEED
        .find("\nBEGIN;\n")
        .expect("seed.sql opens a transaction")
        + "\nBEGIN;\n".len();
    let end = SEED.find("\nCOMMIT;\n").expect("seed.sql commits");
    &SEED[start..end]
}

/// The seeded owner's (password hash, is platform admin, is disabled) and whether the
/// development key is revoked.
async fn seed_state(
    tx: &mut Transaction<'_, Postgres>,
    admin: Uuid,
    dev_key_hash: &str,
) -> ((Option<String>, bool, bool), bool) {
    let user: (Option<String>, bool, bool) = sqlx::query_as(
        "SELECT password_hash, is_admin, disabled_at IS NOT NULL FROM users WHERE id = $1",
    )
    .bind(admin)
    .fetch_one(&mut **tx)
    .await
    .unwrap();
    let key_revoked: bool =
        sqlx::query_scalar("SELECT revoked_at IS NOT NULL FROM api_keys WHERE key_hash = $1")
            .bind(dev_key_hash)
            .fetch_one(&mut **tx)
            .await
            .unwrap();
    (user, key_revoked)
}

/// Integration review (release 2): on a local database seeded before 0030 ran, 0030 disables
/// the seeded owner and revokes the development key, and re-running seed.sql did nothing
/// (`ON CONFLICT DO NOTHING`) while still printing that both existed. Re-running it restores
/// them, and only what 0030 took away: a local password the developer set is kept.
#[tokio::test]
async fn re_running_the_local_seed_after_0030_restores_the_development_login_and_key() {
    let Some(pool) = test_pool().await else {
        return skip("re_running_the_local_seed_after_0030_restores_the_development_login_and_key");
    };
    let admin = Uuid::parse_str(SEED_ADMIN_ID).unwrap();
    let dev_key_hash = sha256_hex("aegis_sk_devdevdevdevdevdevdevdevdevdevdevdevdev");
    assert!(
        revoked_hashes().contains(&dev_key_hash),
        "0030 revokes the seed's development key"
    );
    let mut tx = pool.begin().await.expect("transaction");
    // Start from the state a fresh local seed leaves, whatever this database held before.
    sqlx::query("UPDATE api_keys SET revoked_at = NULL WHERE key_hash = $1")
        .bind(&dev_key_hash)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE users SET disabled_at = NULL, password_hash = NULL WHERE id = $1")
        .bind(admin)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(seed_writes())
        .execute(&mut *tx)
        .await
        .expect("seed writes run");
    let ((hash, is_admin, disabled), key_revoked) = seed_state(&mut tx, admin, &dev_key_hash).await;
    assert!(
        hash.is_some() && is_admin && !disabled && !key_revoked,
        "seeded"
    );

    sqlx::raw_sql(MIGRATION)
        .execute(&mut *tx)
        .await
        .expect("0030 runs");
    let ((hash, is_admin, disabled), key_revoked) = seed_state(&mut tx, admin, &dev_key_hash).await;
    assert!(
        hash.is_none() && !is_admin && disabled && key_revoked,
        "0030 disables the published login and key"
    );

    sqlx::raw_sql(seed_writes())
        .execute(&mut *tx)
        .await
        .expect("seed writes re-run");
    let ((hash, is_admin, disabled), key_revoked) = seed_state(&mut tx, admin, &dev_key_hash).await;
    assert!(hash.is_some(), "the development password is back");
    assert!(
        is_admin && !disabled,
        "the development owner can log in again"
    );
    assert!(!key_revoked, "the development key authenticates again");

    // A password the developer set themselves is not overwritten by a re-run.
    let own_hash = "$argon2id$v=19$m=19456,t=2,p=1$b3BlcmF0b3I$Y2hhbmdlZA";
    sqlx::query("UPDATE users SET password_hash = $2 WHERE id = $1")
        .bind(admin)
        .bind(own_hash)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(seed_writes())
        .execute(&mut *tx)
        .await
        .expect("seed writes re-run");
    let ((hash, _, _), _) = seed_state(&mut tx, admin, &dev_key_hash).await;
    assert_eq!(hash.as_deref(), Some(own_hash));
    tx.rollback().await.unwrap();
}
