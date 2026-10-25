//! Corrective pricing migrations, run against the isolated test database.
//!
//! The migration under test is executed verbatim (`include_str!`) inside a transaction
//! that is always rolled back, against rows shaped the way the bad migration left them.

mod common;

use aegis_gateway::db::repo::PricingRow;
use common::{skip, test_pool};
use sqlx::PgPool;

const MIGRATION_0027: &str = include_str!("../migrations/0027_correct_gemini_prices.sql");
const MIGRATION_0028: &str =
    include_str!("../migrations/0028_correct_provider_prices_2026_10_25.sql");
const OFFICIAL: &str = include_str!("../../../docs/pricing/official-prices-2026-10-25.json");

/// A transaction for replaying a pricing migration, rolled back by the caller. Replays
/// rewrite the same current rows and the current-row index is unique, so two running at
/// once deadlock; the advisory key is the one `security_regressions.rs`'s replays hold.
async fn replay_tx(pool: &PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.expect("transaction");
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('pq001-migration-0028-replay'))")
        .execute(&mut *tx)
        .await
        .expect("advisory lock");
    tx
}

/// LQ-031: migration 0023 priced every `%gemini%flash%` row at $0.10/$0.40, so the live
/// deployment billed gemini-3.8-flash about 8x below Google's $0.75/$3.75. Migration 0027
/// must close the wrong row (requests already billed keep their price), open a correct one,
/// and do nothing the second time.
#[tokio::test]
async fn lq031_gemini_price_correction_versions_the_wrong_row_and_is_idempotent() {
    let Some(pool) = test_pool().await else {
        return skip("lq031_gemini_price_correction_versions_the_wrong_row_and_is_idempotent");
    };
    let mut tx = replay_tx(&pool).await;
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

/// The official sheet's entry for `id`.
fn sheet(id: &str) -> serde_json::Value {
    let sheet: serde_json::Value = serde_json::from_str(OFFICIAL).expect("sheet parses");
    sheet["models"]
        .as_array()
        .expect("models")
        .iter()
        .find(|m| m["id"] == id)
        .unwrap_or_else(|| panic!("{id} is on the official sheet"))
        .clone()
}

/// Basis points of `input` a published cache price is; no price bills at the input rate.
fn bp(price: &serde_json::Value, input: i64) -> i32 {
    price
        .as_i64()
        .map(|p| (p * 10_000 / input) as i32)
        .unwrap_or(10_000)
}

/// What a row priced from `sheet` bills: input, output, cache read and write, the
/// long-context triple, context window and tier.
type Billed = (
    i64,
    i64,
    i32,
    i32,
    Option<i64>,
    Option<i64>,
    Option<i64>,
    i64,
    String,
);

fn billed_by_sheet(model: &serde_json::Value) -> Billed {
    let input = model["input"].as_i64().unwrap();
    let long = &model["long_context"];
    (
        input,
        model["output"].as_i64().unwrap(),
        bp(&model["cached_input"], input),
        bp(&model["cache_write"], input),
        long["over_tokens"].as_i64(),
        long["input"].as_i64(),
        long["output"].as_i64(),
        model["context_window"].as_i64().unwrap(),
        model["tier"].as_str().unwrap().to_string(),
    )
}

fn billed_by_row(row: &PricingRow) -> Billed {
    (
        row.input_cost_per_mtok_mc,
        row.output_cost_per_mtok_mc,
        row.cache_read_bp,
        row.cache_write_bp,
        row.long_context_threshold_tokens,
        row.long_context_input_per_mtok_mc,
        row.long_context_output_per_mtok_mc,
        row.context_window as i64,
        row.tier.clone(),
    )
}

async fn current_row(conn: &mut sqlx::PgConnection, model_id: &str) -> PricingRow {
    sqlx::query_as::<_, PricingRow>(
        "SELECT model_id, provider, display_name, tier, input_cost_per_mtok_mc,
                output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
                supports_chat, is_active, source, cache_read_bp, cache_write_bp,
                long_context_threshold_tokens, long_context_input_per_mtok_mc,
                long_context_output_per_mtok_mc
         FROM model_pricing WHERE model_id = $1 AND effective_to IS NULL",
    )
    .bind(model_id)
    .fetch_optional(conn)
    .await
    .expect("query")
    .unwrap_or_else(|| panic!("{model_id} has a current row"))
}

/// A row as production holds it: (id, provider, input, output, tier, context window,
/// active, source).
type ProductionRow<'a> = (&'a str, &'a str, i64, i64, &'a str, i32, bool, &'a str);

/// Replace `model_id`'s current row with one shaped the way production holds it before
/// any pricing correction: 0022/0023's pattern prices or discovery's placeholders, the
/// column defaults for cache rates and the long-context band, a name that is not the
/// provider's.
async fn put_production_row(conn: &mut sqlx::PgConnection, row: ProductionRow<'_>) {
    let (model_id, provider, input, output, tier, context_window, active, source) = row;
    sqlx::query(
        "UPDATE model_pricing SET effective_to = NOW()
         WHERE model_id = $1 AND effective_to IS NULL",
    )
    .bind(model_id)
    .execute(&mut *conn)
    .await
    .expect("close the current row");
    sqlx::query(
        "INSERT INTO model_pricing (model_id, provider, display_name, tier,
             input_cost_per_mtok_mc, output_cost_per_mtok_mc, context_window, supports_tools,
             supports_vision, supports_chat, is_active, source)
         VALUES ($1, $2, $3, $4, $5, $6, $7, true, false, true, $8, $9)",
    )
    .bind(model_id)
    .bind(provider)
    .bind(format!("{} ({model_id})", provider.to_uppercase()))
    .bind(tier)
    .bind(input)
    .bind(output)
    .bind(context_window)
    .bind(active)
    .bind(source)
    .execute(&mut *conn)
    .await
    .expect("production row");
}

/// Track Q's provider price correction runs as 0028, after production's Gemini-only 0027
/// (renumbered when the hotfix took 0027). On the state production is in — 0022/0023's
/// pattern prices, discovery's placeholders and dated snapshots, aggregator copies, the
/// rows 0026 deactivated — 0027 then 0028, verbatim, must leave every model the live QA
/// key used at its official price, keep the retired ones priced but inactive, leave other
/// providers' rows alone, version every change, delete nothing, take no lock stronger
/// than a row lock, and change nothing when run again.
#[tokio::test]
async fn pq001_migration_0028_after_0027_bills_every_live_model_its_official_price() {
    let Some(pool) = test_pool().await else {
        return skip("pq001_migration_0028_after_0027_bills_every_live_model_its_official_price");
    };
    let mut tx = replay_tx(&pool).await;
    let first_new_id: i64 =
        sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) + 1 FROM model_pricing")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let discovered = "Discovered via live /models endpoint 2026-10-24 — UNVERIFIED";
    let pattern = "migration 0023 reclassification";

    // (id, provider, input, output, tier, context, active, source) as production held them
    // on 2026-10-25 (docs/qa/2026-10-25-live, docs/pricing/2026-10-25-audit.md PQ-001).
    let production: &[ProductionRow] = &[
        // The models the live key requested or was served.
        (
            "anthropic/claude-sonnet-4-6",
            "anthropic",
            3_000_000,
            15_000_000,
            "premium",
            1_000_000,
            true,
            pattern,
        ),
        (
            "claude-sonnet-4-6",
            "anthropic",
            3_000_000,
            15_000_000,
            "premium",
            1_000_000,
            true,
            pattern,
        ),
        (
            "anthropic/claude-haiku-5-5",
            "anthropic",
            800_000,
            4_000_000,
            "cheap",
            200_000,
            true,
            pattern,
        ),
        (
            "anthropic/claude-opus-4-5",
            "anthropic",
            5_000_000,
            25_000_000,
            "frontier",
            1_000_000,
            true,
            pattern,
        ),
        (
            "anthropic/claude-fable-5-1",
            "anthropic",
            5_000_000,
            25_000_000,
            "frontier",
            1_000_000,
            true,
            pattern,
        ),
        (
            "google/gemini-pro-latest",
            "google",
            1_250_000,
            10_000_000,
            "premium",
            1_048_576,
            true,
            pattern,
        ),
        (
            "google/gemini-3.8-flash",
            "google",
            100_000,
            400_000,
            "cheap",
            1_048_576,
            true,
            pattern,
        ),
        (
            "google/gemini-flash-latest",
            "google",
            100_000,
            400_000,
            "cheap",
            1_048_576,
            true,
            pattern,
        ),
        (
            "openai/gpt-4.1",
            "openai",
            2_500_000,
            10_000_000,
            "premium",
            1_047_576,
            true,
            pattern,
        ),
        (
            "openai/gpt-4o-mini",
            "openai",
            150_000,
            600_000,
            "cheap",
            128_000,
            true,
            pattern,
        ),
        (
            "gpt-4o-mini",
            "openai",
            150_001,
            600_000,
            "cheap",
            128_000,
            true,
            discovered,
        ),
        (
            "openai/gpt-4.1-mini",
            "openai",
            400_000,
            1_600_000,
            "cheap",
            1_047_576,
            true,
            pattern,
        ),
        (
            "openai/gpt-6-astra",
            "openai",
            1_250_000,
            10_000_000,
            "premium",
            400_000,
            true,
            discovered,
        ),
        (
            "openai/gpt-5",
            "openai",
            1_250_000,
            10_000_000,
            "premium",
            400_000,
            true,
            discovered,
        ),
        (
            "openai/gpt-5.1",
            "openai",
            2_500_000,
            10_000_000,
            "premium",
            400_000,
            true,
            discovered,
        ),
        // Retired at the provider: inactive since 0026, or still offered.
        (
            "google/gemini-2.5-pro",
            "google",
            1_250_000,
            10_000_000,
            "premium",
            1_048_576,
            false,
            pattern,
        ),
        (
            "google/gemini-2.5-flash",
            "google",
            100_000,
            400_000,
            "cheap",
            1_048_576,
            false,
            pattern,
        ),
        (
            "google/gemini-2.5-flash-lite",
            "google",
            100_000,
            400_000,
            "cheap",
            1_048_576,
            false,
            pattern,
        ),
        (
            "openai/gpt-4-turbo",
            "openai",
            10_000_000,
            30_000_000,
            "mid",
            128_000,
            true,
            discovered,
        ),
        (
            "openai/gpt-4.1-nano",
            "openai",
            150_000,
            600_000,
            "cheap",
            1_047_576,
            true,
            discovered,
        ),
        // Dated snapshots discovery wrote, which `resolve()` matches before the dateless id.
        (
            "openai/gpt-4.1-2025-04-14",
            "openai",
            2_500_000,
            10_000_000,
            "premium",
            1_047_576,
            true,
            discovered,
        ),
        (
            "openai/gpt-4o-mini-2024-07-18",
            "openai",
            400_000,
            1_600_000,
            "cheap",
            128_000,
            true,
            discovered,
        ),
        (
            "anthropic/claude-opus-4-5-20251101",
            "anthropic",
            5_000_000,
            25_000_000,
            "frontier",
            1_000_000,
            true,
            discovered,
        ),
        // Not this migration's business: aggregator copies of direct ids, a Vertex row (0027
        // re-prices it), and a non-chat row already inactive.
        (
            "openrouter/anthropic/claude-sonnet-4-6",
            "openrouter",
            3_300_000,
            16_500_000,
            "premium",
            1_000_000,
            true,
            discovered,
        ),
        (
            "openrouter/openai/gpt-4-turbo",
            "openrouter",
            10_000_000,
            30_000_000,
            "mid",
            128_000,
            true,
            discovered,
        ),
        (
            "vertex/gemini-3.8-flash",
            "vertex",
            100_000,
            400_000,
            "cheap",
            1_048_576,
            true,
            pattern,
        ),
        (
            "google/gemini-3.6-flash-preview-tts",
            "google",
            1_500_000,
            0,
            "mid",
            32_000,
            false,
            discovered,
        ),
    ];
    for &row in production {
        put_production_row(&mut tx, row).await;
    }
    sqlx::query(
        "UPDATE model_pricing SET supports_chat = false
         WHERE model_id = 'google/gemini-3.6-flash-preview-tts' AND effective_to IS NULL",
    )
    .execute(&mut *tx)
    .await
    .expect("a TTS model is not a chat model");
    let ids_before: Vec<i64> = sqlx::query_scalar("SELECT id FROM model_pricing ORDER BY id")
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    let aggregator_ids: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM model_pricing WHERE effective_to IS NULL
         AND model_id IN ('openrouter/anthropic/claude-sonnet-4-6',
                          'openrouter/openai/gpt-4-turbo',
                          'google/gemini-3.6-flash-preview-tts')
         ORDER BY model_id",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();

    // Production's order: the hotfix's 0027 has run; 0028 runs on what it left.
    sqlx::raw_sql(MIGRATION_0027)
        .execute(&mut *tx)
        .await
        .expect("0027 runs");
    let after_0027 = current_row(&mut tx, "google/gemini-3.8-flash").await;
    assert_eq!(
        (
            after_0027.input_cost_per_mtok_mc,
            after_0027.output_cost_per_mtok_mc
        ),
        (750_000, 3_750_000)
    );
    assert!(after_0027.source.ends_with("migration 0027"));

    sqlx::raw_sql(MIGRATION_0028)
        .execute(&mut *tx)
        .await
        .expect("0028 runs after 0027");

    // No lock stronger than the row-level ones an UPDATE or INSERT takes: requests keep
    // pricing while it runs. (Locks are held to the end of the transaction, so this sees
    // every lock 0027 and 0028 took on the table.)
    let modes: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT mode FROM pg_locks
         WHERE pid = pg_backend_pid() AND relation = 'model_pricing'::regclass",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    for mode in &modes {
        assert!(
            ["AccessShareLock", "RowShareLock", "RowExclusiveLock"].contains(&mode.as_str()),
            "the migrations took {mode} on model_pricing"
        );
    }

    // Every model the live key used bills its official price, under 0028's source.
    for id in [
        "anthropic/claude-sonnet-4-6",
        "anthropic/claude-haiku-5-5",
        "anthropic/claude-opus-4-5",
        "anthropic/claude-fable-5-1",
        "google/gemini-3.8-flash",
        "openai/gpt-4.1",
        "openai/gpt-4o-mini",
        "openai/gpt-4.1-mini",
        "openai/gpt-6-astra",
        "openai/gpt-5",
        "openai/gpt-5.1",
    ] {
        let model = sheet(id);
        let row = current_row(&mut tx, id).await;
        assert_eq!(billed_by_row(&row), billed_by_sheet(&model), "{id}");
        assert_eq!(
            row.display_name,
            model["display_name"].as_str().unwrap(),
            "{id}"
        );
        assert!(row.is_active, "{id} is current at its provider");
        assert!(
            row.source.ends_with("migration 0028"),
            "{id}: {}",
            row.source
        );
    }
    // Bare-name twins bill as their model.
    for (bare, model) in [
        ("claude-sonnet-4-6", "anthropic/claude-sonnet-4-6"),
        ("gpt-4o-mini", "openai/gpt-4o-mini"),
    ] {
        let row = current_row(&mut tx, bare).await;
        assert_eq!(
            billed_by_row(&row),
            billed_by_sheet(&sheet(model)),
            "{bare}"
        );
    }
    // The floating names bill as their documented target and are never offered.
    for (alias, target) in [
        ("google/gemini-pro-latest", "google/gemini-3.1-pro-preview"),
        ("google/gemini-flash-latest", "google/gemini-3.6-flash"),
    ] {
        let row = current_row(&mut tx, alias).await;
        assert_eq!(
            billed_by_row(&row),
            billed_by_sheet(&sheet(target)),
            "{alias}"
        );
        assert!(!row.is_active, "{alias} is priced, never offered or routed");
    }
    // Dated snapshots bill as their model.
    for (snapshot, model) in [
        ("openai/gpt-4.1-2025-04-14", "openai/gpt-4.1"),
        ("openai/gpt-4o-mini-2024-07-18", "openai/gpt-4o-mini"),
        (
            "anthropic/claude-opus-4-5-20251101",
            "anthropic/claude-opus-4-5",
        ),
    ] {
        let row = current_row(&mut tx, snapshot).await;
        assert_eq!(
            billed_by_row(&row),
            billed_by_sheet(&sheet(model)),
            "{snapshot}"
        );
        assert!(row.is_active, "{snapshot}");
    }
    // Retired at the provider: inactive, and still billed at the last official price for
    // an account that can reach it or a historical record.
    for id in [
        "google/gemini-2.5-pro",
        "google/gemini-2.5-flash",
        "google/gemini-2.5-flash-lite",
        "openai/gpt-4-turbo",
        "openai/gpt-4.1-nano",
    ] {
        let row = current_row(&mut tx, id).await;
        assert!(!row.is_active, "{id} is retired");
        assert_eq!(
            billed_by_row(&row),
            billed_by_sheet(&sheet(id)),
            "{id} stays priced"
        );
        assert!(row.input_cost_per_mtok_mc > 0);
    }
    // Aggregator rows and the inactive non-chat row are the same rows as before; the
    // Vertex row keeps 0027's correction.
    let untouched: Vec<i64> = sqlx::query_scalar(
        "SELECT id FROM model_pricing WHERE effective_to IS NULL
         AND model_id IN ('openrouter/anthropic/claude-sonnet-4-6',
                          'openrouter/openai/gpt-4-turbo',
                          'google/gemini-3.6-flash-preview-tts')
         ORDER BY model_id",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(untouched, aggregator_ids);
    assert!(
        !current_row(&mut tx, "google/gemini-3.6-flash-preview-tts")
            .await
            .is_active
    );
    let vertex = current_row(&mut tx, "vertex/gemini-3.8-flash").await;
    assert_eq!(
        (
            vertex.input_cost_per_mtok_mc,
            vertex.output_cost_per_mtok_mc
        ),
        (750_000, 3_750_000)
    );
    assert!(vertex.source.ends_with("migration 0027"));

    // Versioned, never in place: gemini-3.8-flash has production's row, 0027's and 0028's,
    // the first two closed; and no row that existed before is gone.
    let history: Vec<(i64, bool)> = sqlx::query_as(
        "SELECT input_cost_per_mtok_mc, effective_to IS NULL FROM model_pricing
         WHERE model_id = 'google/gemini-3.8-flash' AND id >= $1
         ORDER BY id",
    )
    .bind(first_new_id)
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        history,
        vec![(100_000, false), (750_000, false), (750_000, true)]
    );
    let ids_after: Vec<i64> = sqlx::query_scalar("SELECT id FROM model_pricing ORDER BY id")
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    assert!(
        ids_before
            .iter()
            .all(|id| ids_after.binary_search(id).is_ok()),
        "the migrations delete nothing"
    );

    // A second run of 0028 changes nothing. (Its temp tables drop at commit; inside this
    // one transaction they are dropped by hand first.)
    sqlx::raw_sql(
        "DROP TABLE official_prices_0028, price_aliases_0028, alias_targets_0028, retired_0028,
                    price_targets_0028, superseded_0028, grok_thresholds_0028",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    let fingerprint = "SELECT COUNT(*)::TEXT || ':' || COALESCE(SUM(id), 0)::TEXT || ':' ||
                              COALESCE(SUM(CASE WHEN is_active THEN 1 ELSE 0 END), 0)::TEXT || ':' ||
                              COALESCE(SUM(CASE WHEN effective_to IS NULL THEN 1 ELSE 0 END), 0)::TEXT
                       FROM model_pricing";
    let before_rerun: String = sqlx::query_scalar(fingerprint)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(MIGRATION_0028)
        .execute(&mut *tx)
        .await
        .expect("0028 re-runs");
    let after_rerun: String = sqlx::query_scalar(fingerprint)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(before_rerun, after_rerun, "a second run of 0028 is a no-op");

    tx.rollback().await.unwrap();
}

const MIGRATION_0031: &str = include_str!("../migrations/0031_seed_only_model_prices.sql");

/// The ids migration 0031 writes, read back out of its own VALUES list.
fn ids_0031() -> Vec<String> {
    MIGRATION_0031
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("('"))
        .filter_map(|rest| rest.split('\'').next())
        .map(str::to_string)
        .collect()
}

/// The table the gateway serves from, built from these stored rows exactly as
/// `workers::pricing_refresh` builds it.
fn runtime_table(stored: &[PricingRow]) -> aegis_gateway::metering::pricing::PricingTable {
    use aegis_gateway::metering::pricing::{merge_with_seed, ModelPricing, PricingTable};
    PricingTable::from_models(merge_with_seed(
        stored.iter().cloned().map(ModelPricing::from).collect(),
    ))
}

/// Integration review (release 2): 29 active models lived only in the code seed, so the
/// nightly drift check reported each as "present in the pricing table but missing from the
/// database" every night, burying any real drift. After every migration, nothing the
/// gateway serves is missing from the database, and every row 0031 wrote is exactly the
/// model the gateway already billed from its seed.
#[tokio::test]
async fn a_freshly_migrated_database_reports_no_pricing_drift() {
    let Some(pool) = test_pool().await else {
        return skip("a_freshly_migrated_database_reports_no_pricing_drift");
    };
    let mut tx = replay_tx(&pool).await;
    let stored: Vec<PricingRow> = sqlx::query_as(
        "SELECT model_id, provider, display_name, tier, input_cost_per_mtok_mc,
                output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
                supports_chat, is_active, source, cache_read_bp, cache_write_bp,
                long_context_threshold_tokens, long_context_input_per_mtok_mc,
                long_context_output_per_mtok_mc
         FROM model_pricing
         WHERE effective_to IS NULL AND source NOT LIKE 'discovered, unpriced%'
         ORDER BY model_id",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    let table = runtime_table(&stored);
    let missing: Vec<String> = aegis_gateway::workers::scheduler::diff_pricing(&table, &stored)
        .into_iter()
        .filter(|line| line.contains("missing from the database"))
        .collect();
    assert!(
        missing.is_empty(),
        "{} undrifted gaps: {missing:#?}",
        missing.len()
    );

    let ids = ids_0031();
    assert_eq!(ids.len(), 29, "{ids:?}");
    let seed = runtime_table(&[]);
    for id in &ids {
        let row = stored
            .iter()
            .find(|row| &row.model_id == id)
            .unwrap_or_else(|| panic!("{id} has a row"));
        assert_eq!(
            &aegis_gateway::metering::pricing::ModelPricing::from(row.clone()),
            seed.get_exact(id).unwrap(),
            "{id}'s row is the model the gateway billed from its seed"
        );
    }
    tx.rollback().await.unwrap();
}

/// 0031 against production-shaped rows: a guessed price the first discovery wrote is
/// superseded (history kept), a "discovered, unpriced" row is superseded and takes the
/// seed's flag, a guessed row an operator deactivated stays inactive, a price an operator
/// entered is left alone, and a second run changes nothing.
#[tokio::test]
async fn migration_0031_supersedes_only_placeholder_rows_and_is_idempotent() {
    let Some(pool) = test_pool().await else {
        return skip("migration_0031_supersedes_only_placeholder_rows_and_is_idempotent");
    };
    let mut tx = replay_tx(&pool).await;
    let shaped = [
        (
            "zai/glm-4.6",
            "Discovered via live zai /models endpoint",
            true,
        ),
        (
            "moonshot/kimi-k3",
            "Discovered via live moonshot /models endpoint",
            false,
        ),
        (
            "deepseek/deepseek-v4-pro",
            "discovered, unpriced — listed by the provider",
            false,
        ),
        (
            "grok/grok-4.6",
            "entered by an operator from x.ai/api pricing, 2026-10-20",
            true,
        ),
    ];
    for (id, source, active) in shaped {
        sqlx::query(
            "UPDATE model_pricing SET effective_to = NOW() - INTERVAL '2 days'
             WHERE model_id = $1 AND effective_to IS NULL",
        )
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO model_pricing (model_id, provider, display_name, tier,
                 input_cost_per_mtok_mc, output_cost_per_mtok_mc, context_window,
                 supports_tools, supports_vision, supports_chat, is_active, source,
                 effective_from)
             VALUES ($1, split_part($1, '/', 1), $1, 'mid', 1250000, 10000000, 128000,
                     true, false, true, $2, $3, NOW() - INTERVAL '1 day')",
        )
        .bind(id)
        .bind(active)
        .bind(source)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    let before: Vec<i64> = {
        let mut counts = Vec::new();
        for (id, _, _) in shaped {
            counts.push(versions(&mut tx, id).await);
        }
        counts
    };

    sqlx::raw_sql(MIGRATION_0031)
        .execute(&mut *tx)
        .await
        .expect("0031 runs");

    let seed = runtime_table(&[]);
    let current =
        |row: &PricingRow| aegis_gateway::metering::pricing::ModelPricing::from(row.clone());
    let glm = current_row(&mut tx, "zai/glm-4.6").await;
    assert_eq!(&current(&glm), seed.get_exact("zai/glm-4.6").unwrap());
    let kimi = current_row(&mut tx, "moonshot/kimi-k3").await;
    assert_eq!(
        kimi.input_cost_per_mtok_mc,
        seed.get_exact("moonshot/kimi-k3")
            .unwrap()
            .input_per_mtok
            .as_i64()
    );
    assert!(!kimi.is_active, "an operator's deactivation holds");
    let deepseek = current_row(&mut tx, "deepseek/deepseek-v4-pro").await;
    assert_eq!(
        &current(&deepseek),
        seed.get_exact("deepseek/deepseek-v4-pro").unwrap()
    );
    let grok = current_row(&mut tx, "grok/grok-4.6").await;
    assert_eq!(
        (grok.input_cost_per_mtok_mc, grok.source.as_str()),
        (
            1_250_000,
            "entered by an operator from x.ai/api pricing, 2026-10-20"
        ),
        "a price someone entered is not overwritten"
    );
    for ((id, _, _), before) in shaped.iter().zip(&before) {
        let expected = if *id == "grok/grok-4.6" {
            *before
        } else {
            before + 1
        };
        assert_eq!(
            versions(&mut tx, id).await,
            expected,
            "{id}: superseded, never edited"
        );
    }

    let after_first: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_pricing")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    // Its temp tables drop at commit; inside this transaction they are dropped by hand.
    sqlx::raw_sql("DROP TABLE seed_prices_0031, superseded_0031")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(MIGRATION_0031)
        .execute(&mut *tx)
        .await
        .expect("0031 re-runs");
    let after_second: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_pricing")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(after_first, after_second, "a second run of 0031 is a no-op");
    tx.rollback().await.unwrap();
}
