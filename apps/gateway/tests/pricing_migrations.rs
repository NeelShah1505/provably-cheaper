//! Corrective pricing migrations, run against the isolated test database.
//!
//! The migration under test is executed verbatim (`include_str!`) inside a transaction
//! that is always rolled back, against rows shaped the way the bad migration left them.

mod common;

use common::{skip, test_pool};

const MIGRATION_0027: &str = include_str!("../migrations/0027_correct_gemini_prices.sql");

/// LQ-031: migration 0023 priced every `%gemini%flash%` row at $0.10/$0.40, so the live
/// deployment billed gemini-3.8-flash about 8x below Google's $0.75/$3.75. Migration 0027
/// must close the wrong row (requests already billed keep their price), open a correct one,
/// and do nothing the second time.
#[tokio::test]
async fn lq031_gemini_price_correction_versions_the_wrong_row_and_is_idempotent() {
    let Some(pool) = test_pool().await else {
        return skip("lq031_gemini_price_correction_versions_the_wrong_row_and_is_idempotent");
    };
    let mut tx = pool.begin().await.expect("transaction");
    let model = "google/gemini-3.8-flash";

    // Make the current row look exactly like 0023 left it.
    sqlx::query("UPDATE model_pricing SET effective_to = NOW() WHERE model_id = $1 AND effective_to IS NULL")
        .bind(model)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO model_pricing (model_id, provider, display_name, tier,
             input_cost_per_mtok_mc, output_cost_per_mtok_mc, context_window, supports_tools,
             supports_vision, supports_chat, is_active, source, effective_from)
         VALUES ($1, 'google', 'Gemini 3.8 Flash', 'cheap', 100000, 400000, 1048576, true,
                 true, true, true, 'as migration 0023 left it', NOW() - INTERVAL '1 day')",
    )
    .bind(model)
    .execute(&mut *tx)
    .await
    .unwrap();

    sqlx::raw_sql(MIGRATION_0027)
        .execute(&mut *tx)
        .await
        .expect("0027 runs");

    let current: (String, i64, i64, bool) = sqlx::query_as(
        "SELECT tier, input_cost_per_mtok_mc, output_cost_per_mtok_mc, is_active
         FROM model_pricing WHERE model_id = $1 AND effective_to IS NULL",
    )
    .bind(model)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(current, ("mid".to_string(), 750_000, 3_750_000, true));

    let closed: (i64, i64) = sqlx::query_as(
        "SELECT input_cost_per_mtok_mc, output_cost_per_mtok_mc FROM model_pricing
         WHERE model_id = $1 AND effective_to IS NOT NULL AND source = 'as migration 0023 left it'",
    )
    .bind(model)
    .fetch_one(&mut *tx)
    .await
    .expect("the wrong row is kept, closed, for requests already billed at it");
    assert_eq!(closed, (100_000, 400_000));

    // A second run changes nothing.
    let before = versions(&mut tx, model).await;
    sqlx::raw_sql("DROP TABLE gemini_price_fix, gemini_price_old")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(MIGRATION_0027)
        .execute(&mut *tx)
        .await
        .expect("0027 re-runs");
    assert_eq!(
        versions(&mut tx, model).await,
        before,
        "re-running opens no new version"
    );

    tx.rollback().await.unwrap();
}

async fn versions(conn: &mut sqlx::PgConnection, model: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM model_pricing WHERE model_id = $1")
        .bind(model)
        .fetch_one(conn)
        .await
        .unwrap()
}
