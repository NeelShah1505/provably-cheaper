//! The migration that revokes credentials published in the repository's history, run against
//! the isolated test database.
//!
//! Like `pricing_migrations.rs`, the migration is executed verbatim (`include_str!`) inside a
//! transaction that is always rolled back, against rows shaped like a production database.

mod common;

use common::{skip, test_pool};
use sha2::{Digest, Sha256};

const MIGRATION: &str = include_str!("../migrations/0028_revoke_published_credentials.sql");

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

async fn org_and_user(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, tag: &str) -> (uuid::Uuid, uuid::Uuid) {
    let org = uuid::Uuid::new_v4();
    let user = uuid::Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, email, name, password_hash) VALUES ($1, $2, 'QA', NULL)")
        .bind(user)
        .bind(format!("cred-mig-{tag}-{user}@aegis-test.local"))
        .execute(&mut **tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO organizations (id, name, slug, plan) VALUES ($1, 'Cred mig', $2, 'pro')")
        .bind(org)
        .bind(format!("cred-mig-{org}"))
        .execute(&mut **tx)
        .await
        .unwrap();
    (org, user)
}

async fn insert_key(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, org: uuid::Uuid, user: uuid::Uuid, hash: &str) -> uuid::Uuid {
    let id = uuid::Uuid::new_v4();
    sqlx::query(
        "INSERT INTO api_keys (id, org_id, created_by, name, key_prefix, key_hash)
         VALUES ($1, $2, $3, 'qa', 'aegis_sk_test', $4)",
    )
    .bind(id)
    .bind(org)
    .bind(user)
    .bind(hash)
    .execute(&mut **tx)
    .await
    .unwrap();
    id
}

async fn revoked(tx: &mut sqlx::Transaction<'_, sqlx::Postgres>, id: uuid::Uuid) -> bool {
    sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>("SELECT revoked_at FROM api_keys WHERE id = $1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .unwrap()
        .is_some()
}

/// Published keys are revoked, every other key is untouched, and a second run changes nothing.
#[tokio::test]
async fn published_keys_are_revoked_and_no_other_key_is_touched() {
    let Some(pool) = test_pool().await else {
        return skip("published_keys_are_revoked_and_no_other_key_is_touched");
    };
    let hashes = revoked_hashes();
    assert!(hashes.len() >= 5, "the migration lists the published key hashes ({} found)", hashes.len());

    let mut tx = pool.begin().await.expect("transaction");
    // The seed.sql dev key row may already exist in the test database (fixed id); revoke checks
    // below use rows this test creates.
    let (org, user) = org_and_user(&mut tx, "keys").await;
    let published = insert_key(&mut tx, org, user, &hashes[0]).await;
    let other = insert_key(&mut tx, org, user, &sha256_hex(&format!("aegis_sk_{}", uuid::Uuid::new_v4().simple()))).await;

    sqlx::raw_sql(MIGRATION).execute(&mut *tx).await.expect("migration runs");
    assert!(revoked(&mut tx, published).await, "a key whose plaintext was published is revoked");
    assert!(!revoked(&mut tx, other).await, "an unrelated key keeps working");

    let first: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT revoked_at FROM api_keys WHERE id = $1")
        .bind(published)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(MIGRATION).execute(&mut *tx).await.expect("second run");
    let second: chrono::DateTime<chrono::Utc> = sqlx::query_scalar("SELECT revoked_at FROM api_keys WHERE id = $1")
        .bind(published)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(first, second, "re-running keeps the original revocation time");
    tx.rollback().await.unwrap();
}

/// The seed.sql platform admin is disabled only while its password is still the published one.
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
    let admin = uuid::Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap();

    for (password_hash, expect_disabled) in [(published_hash.clone(), true), ("$argon2id$v=19$m=19456,t=2,p=1$b3BlcmF0b3I$Y2hhbmdlZA".to_string(), false)] {
        let mut tx = pool.begin().await.expect("transaction");
        sqlx::query("DELETE FROM sessions WHERE user_id = $1").bind(admin).execute(&mut *tx).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, email, name, password_hash, is_admin)
             VALUES ($1, 'dev@aegis.local', 'Dev', $2, true)
             ON CONFLICT (id) DO UPDATE SET email = 'dev@aegis.local', password_hash = $2, is_admin = true, disabled_at = NULL",
        )
        .bind(admin)
        .bind(&password_hash)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::raw_sql(MIGRATION).execute(&mut *tx).await.expect("migration runs");
        let (hash, is_admin, disabled): (Option<String>, bool, bool) = sqlx::query_as(
            "SELECT password_hash, is_admin, disabled_at IS NOT NULL FROM users WHERE id = $1",
        )
        .bind(admin)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        if expect_disabled {
            assert_eq!((hash, is_admin, disabled), (None, false, true), "published password: login removed");
        } else {
            assert_eq!((hash.as_deref(), is_admin, disabled), (Some(password_hash.as_str()), true, false), "changed password: untouched");
        }
        tx.rollback().await.unwrap();
    }
}
