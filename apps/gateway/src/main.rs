//! Aegis gateway binary.
//!
//! Startup order matters and is deliberate:
//!
//! 1. Load and **validate** configuration. A bad master key fails the process here rather
//!    than encrypting a customer credential with something unusable at 3am.
//! 2. Initialise telemetry, including a redaction self-check.
//! 3. Connect the store and the database, run migrations, ensure usage partitions exist.
//!    A missing partition would reject inserts into the billing source of truth, so this
//!    happens *before* the listener opens.
//! 4. Start background workers.
//! 5. Only then bind the port and accept traffic.

use aegis_gateway::build_router;
use aegis_gateway::cache;
use aegis_gateway::config::Config;
use aegis_gateway::engine;
use aegis_gateway::engine::bandit::RoutingBandit;
use aegis_gateway::engine::fallback::ProviderHealth;
use aegis_gateway::metering::pricing::{ModelPricing, PricingSnapshot, PricingTable};
use aegis_gateway::metrics::Metrics;
use aegis_gateway::middleware::auth::KeyCache;
use aegis_gateway::providers::pool::SharedKeyPool;
use aegis_gateway::providers::ProviderRegistry;
use aegis_gateway::store::{KvStore, MemoryStore, RedisStore};
use aegis_gateway::{db, telemetry, workers, AppState};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();

    // The container healthcheck runs this binary rather than requiring curl in the
    // runtime image. Keeping the image free of shell utilities is worth a few lines here.
    if std::env::args().any(|arg| arg == "--health-check") {
        std::process::exit(health_check().await);
    }

    if let Err(error) = run().await {
        // Startup failures print rather than log: tracing may not be initialised yet, and
        // an operator staring at a crashed container needs the reason on stderr.
        eprintln!("aegis-gateway failed to start: {error}");
        std::process::exit(1);
    }
}

/// Probe the local readiness endpoint. Returns a process exit code.
///
/// Deliberately checks `/ready`, not `/health`: an instance whose store is unreachable
/// should be drained by the load balancer, and the orchestrator should not restart a
/// process that is itself perfectly healthy.
async fn health_check() -> i32 {
    let bind = std::env::var("AEGIS_BIND").unwrap_or_else(|_| "0.0.0.0:8080".to_string());
    let port = bind.rsplit(':').next().unwrap_or("8080");
    let url = format!("http://127.0.0.1:{port}/ready");

    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
    {
        Ok(client) => client,
        Err(_) => return 1,
    };

    match client.get(&url).send().await {
        Ok(response) if response.status().is_success() => 0,
        Ok(response) => {
            eprintln!("health check: {url} returned {}", response.status());
            1
        }
        Err(e) => {
            eprintln!("health check: {url} unreachable: {e}");
            1
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = Arc::new(Config::from_env()?);
    telemetry::init(&config);

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        environment = ?config.environment,
        region = %config.region,
        // Which peers may name the client (audit A-007). `none` behind a reverse proxy
        // means every client shares the proxy's throttle bucket.
        trusted_proxies = %config.trusted_proxies,
        "starting aegis gateway"
    );

    // ---- Store -----------------------------------------------------------------
    let store: Arc<dyn KvStore> = match &config.redis_url {
        Some(url) => {
            let store = RedisStore::connect(url).await?;
            store.ping().await?;
            tracing::info!("connected to redis");
            Arc::new(store)
        }
        None => {
            // `Config::validate` has already refused this combination outside
            // development, so reaching here means a deliberate local run.
            tracing::warn!(
                "REDIS_URL not set — using the in-process store. Rate limits and budgets \
                 will not hold across replicas."
            );
            Arc::new(MemoryStore::new())
        }
    };

    // ---- Database --------------------------------------------------------------
    let (db, db_replica, pricing) = match config.database_url.as_ref() {
        Some(_) => {
            let pool = db::pool::connect(&config).await?;
            db::pool::migrate(&pool).await?;

            // Before any traffic: a missing partition rejects usage inserts.
            let partitions = db::pool::maintain_partitions(&pool).await?;
            tracing::info!(?partitions, "usage partitions ready");

            // Database pricing is authoritative; seed data is only a bootstrap for an
            // empty table. A background worker (workers::pricing_refresh) re-reads this
            // same table on an interval, so a price update made after this point does not
            // require a restart to take effect — see docs/runbooks/pricing-update.md.
            let rows = db::repo::load_pricing(&pool).await?;
            let table = if rows.is_empty() {
                tracing::warn!(
                    "model_pricing is empty — falling back to seed data. Run \
                     scripts/seed.sql and verify prices before billing anyone."
                );
                PricingSnapshot::seed()
            } else {
                let seed_table = PricingTable::with_seed_data();
                let mut models: Vec<ModelPricing> = rows.into_iter().map(Into::into).collect();
                let existing_ids: std::collections::HashSet<String> =
                    models.iter().map(|m| m.model_id.clone()).collect();
                for seed_model in seed_table.all() {
                    if !existing_ids.contains(&seed_model.model_id) {
                        models.push(seed_model.clone());
                    }
                }
                tracing::info!(
                    db_models = existing_ids.len(),
                    total_models = models.len(),
                    "loaded pricing from database (with seed model union)"
                );
                PricingSnapshot::from_table(PricingTable::from_models(models))
            };

            // Analytics replica, if one is configured. Reported explicitly at startup
            // so a deployment that meant to have one but typed the variable wrong is
            // visible in the first ten lines of the log rather than in a latency graph
            // three weeks later.
            let replica = db::pool::connect_replica(&config).await?;
            match &replica {
                Some(_) => tracing::info!("read replica connected — analytics will use it"),
                None => tracing::info!("no read replica configured — analytics use the primary"),
            }

            (Some(pool), replica, table)
        }
        None => {
            tracing::warn!(
                "DATABASE_URL not set — management endpoints will return an error and \
                 usage will not be persisted."
            );
            (None, None, PricingSnapshot::seed())
        }
    };

    // `ProviderEmbedder` wants a plain, owned table rather than the swappable cell — it
    // only uses this to pick the cheapest embedding model, a choice cheap enough to be
    // wrong for a few minutes that it is not worth threading the refresh mechanism
    // through a second consumer. Grabbed before `pricing` is wrapped below.
    let initial_pricing_table = Arc::clone(&pricing.table);
    let pricing = Arc::new(std::sync::RwLock::new(pricing));
    let providers = Arc::new(ProviderRegistry::with_builtins());
    let shared_pool = Arc::new(SharedKeyPool::new());
    let http = build_http_client(&config)?;

    // ---- Semantic cache vector store ---------------------------------------------
    // gRPC preferred when configured (binary protocol, no JSON parse cost on either side
    // — see docs/adr/0010-qdrant-grpc-client.md); REST as a fallback that needs no
    // separate port opened; in-memory only as a last resort with no Qdrant configured at
    // all. `QDRANT_GRPC_URL` is deliberately a *separate* setting from `QDRANT_URL` rather
    // than derived by swapping the port — see `Config::qdrant_grpc_url`'s own doc comment.
    let semantic_store: Arc<dyn cache::semantic::VectorStore> =
        match (&config.qdrant_grpc_url, &config.qdrant_url) {
            (Some(grpc_url), _) => {
                tracing::info!("semantic cache backed by qdrant (gRPC)");
                Arc::new(cache::qdrant_grpc::QdrantGrpcVectorStore::connect(
                    grpc_url,
                )?)
            }
            (None, Some(rest_url)) => {
                tracing::info!(
                "semantic cache backed by qdrant (REST) — set QDRANT_GRPC_URL for lower overhead"
            );
                Arc::new(cache::semantic::QdrantVectorStore::new(
                    rest_url.clone(),
                    reqwest::Client::new(),
                ))
            }
            (None, None) => {
                tracing::warn!(
                    "QDRANT_URL/QDRANT_GRPC_URL not set — semantic cache runs in-process only, \
                     per replica, and does not survive a restart"
                );
                Arc::new(cache::semantic::MemoryVectorStore::new())
            }
        };

    #[cfg(feature = "local-embeddings")]
    let embedder: Arc<dyn cache::embed::Embedder> = {
        let model_path = std::env::var("AEGIS_ONNX_MODEL_PATH")
            .unwrap_or_else(|_| "models/bge-small-en-v1.5/model.onnx".to_string());
        let tokenizer_path = std::env::var("AEGIS_ONNX_TOKENIZER_PATH")
            .unwrap_or_else(|_| "models/bge-small-en-v1.5/tokenizer.json".to_string());

        if std::path::Path::new(&model_path).exists()
            && std::path::Path::new(&tokenizer_path).exists()
        {
            match cache::onnx_embed::OnnxEmbedder::load(
                &model_path,
                &tokenizer_path,
                2,
                cache::onnx_embed::BGE_SMALL_MAX_SEQUENCE_LENGTH,
            ) {
                Ok(onnx) => {
                    tracing::info!(
                        model = %model_path,
                        "semantic cache powered by in-process local ONNX embedder (bge-small-en-v1.5, 384-dim)"
                    );
                    Arc::new(onnx)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "failed to load ONNX model, falling back to provider embedder");
                    Arc::new(cache::embed::ProviderEmbedder::new(
                        Arc::clone(&initial_pricing_table),
                        Arc::clone(&providers),
                        Arc::clone(&shared_pool),
                        Arc::clone(&config),
                        http.clone(),
                        db.clone(),
                    ))
                }
            }
        } else {
            tracing::warn!(
                model_path = %model_path,
                tokenizer_path = %tokenizer_path,
                "local ONNX model files not found, falling back to provider embedder"
            );
            Arc::new(cache::embed::ProviderEmbedder::new(
                Arc::clone(&initial_pricing_table),
                Arc::clone(&providers),
                Arc::clone(&shared_pool),
                Arc::clone(&config),
                http.clone(),
                db.clone(),
            ))
        }
    };

    #[cfg(not(feature = "local-embeddings"))]
    let embedder: Arc<dyn cache::embed::Embedder> = Arc::new(cache::embed::ProviderEmbedder::new(
        Arc::clone(&initial_pricing_table),
        Arc::clone(&providers),
        Arc::clone(&shared_pool),
        Arc::clone(&config),
        http.clone(),
        db.clone(),
    ));

    let state = AppState {
        config: Arc::clone(&config),
        store: Arc::clone(&store),
        metrics: Arc::new(Metrics::new()),
        db,
        db_replica,
        pricing,
        providers,
        key_cache: Arc::new(KeyCache::default()),
        health: Arc::new(ProviderHealth::new()),
        bandit: Arc::new(RoutingBandit::new()),
        shared_pool,
        http,
        semantic_store,
        embedder,
        l1_cache: Arc::new(cache::l1::L1MemoryCache::with_limits(
            config.l1_cache_capacity_per_shard,
            config.l1_cache_ttl,
            config.l1_cache_max_entry_bytes,
        )),
        regret_detector: Arc::new(engine::regret::RegretDetector::default()),
        started_at: Instant::now(),
    };

    // ---- Background workers -----------------------------------------------------
    if state.db.is_some() {
        tokio::spawn(workers::usage_writer::run(state.clone()));
        tokio::spawn(workers::usage_writer::run_partition_maintenance(
            state.clone(),
        ));
        // Periodic jobs with external side effects. Safe to start on every replica: the
        // scheduler claims each run in the shared store, so exactly one replica acts.
        tokio::spawn(workers::scheduler::run(state.clone()));
        // Billing reconciliation. This worker was implemented, unit-tested, and never
        // spawned — the one job that watches for silent billing loss was not running, on a
        // product whose entire pitch is that its metering is checkable. Found in the
        // enterprise readiness audit.
        tokio::spawn(workers::reconciliation::run(state.clone()));
        // Budget threshold alerts. Same story: detection, rendering, and delivery all
        // existed and were tested; nothing called them, so a customer approaching their
        // limit was never told.
        tokio::spawn(workers::budget_alerts::run(state.clone()));
        // Dependency reachability, published as a metric so an alert can fire on Redis
        // being down without anything having to poll /health and parse JSON.
        tokio::spawn(workers::health_probe::run(state.clone()));
        // Re-reads model_pricing on an interval so a price a human just verified and
        // committed reaches this replica within minutes, not at the next deploy — see
        // docs/runbooks/pricing-update.md. A manual POST /api/admin/pricing/reload exists
        // for "I don't want to wait".
        tokio::spawn(workers::pricing_refresh::run(state.clone()));
        // Reachability of the customer's own BYOK credentials, on a slow cadence and with
        // a zero-cost probe -- see the module docs for why this cannot be the same probe
        // the manual "Test" button uses.
        tokio::spawn(workers::provider_health::run(state.clone()));
        tracing::info!(
            workers = "usage_writer, partitions, scheduler, reconciliation, budget_alerts, \
                       health_probe, pricing_refresh, provider_health",
            "background workers started"
        );
    } else {
        tracing::warn!("workers not started: no database configured");
    }

    // ---- HTTP -------------------------------------------------------------------
    let app = build_router(state.clone());
    let listener = tokio::net::TcpListener::bind(&config.bind_address).await?;
    tracing::info!(address = %config.bind_address, "listening");

    // Connect info carries each connection's TCP peer address to `ClientIp`, the one
    // address a caller cannot forge (audit A-007). Without it every client would share
    // one throttle bucket.
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    tracing::info!("shutdown complete");
    Ok(())
}

/// Build the shared HTTP client.
///
/// One client for the whole process, so connections to each provider are pooled across
/// requests. A fresh client per request would add a TLS handshake to every upstream call
/// and blow the latency budget entirely.
fn build_http_client(config: &Config) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .pool_max_idle_per_host(32)
        .pool_idle_timeout(Duration::from_secs(90))
        .timeout(config.provider_timeout_reasoning)
        .connect_timeout(Duration::from_secs(10))
        .user_agent(concat!("aegis-gateway/", env!("CARGO_PKG_VERSION")))
        .build()
}

/// Wait for SIGINT or SIGTERM.
///
/// Graceful shutdown lets in-flight requests finish and, importantly, lets the usage
/// writer drain — killing it mid-batch would leave metered requests unpersisted until the
/// next start.
async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => tracing::info!("received interrupt"),
        _ = terminate => tracing::info!("received terminate"),
    }
}
