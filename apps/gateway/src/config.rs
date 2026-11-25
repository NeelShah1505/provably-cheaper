//! Typed environment configuration.
//!
//! All configuration arrives through environment variables (12-factor), is parsed once at
//! startup, and is then immutable. Invalid configuration fails the process at boot rather
//! than at the first request — a gateway that starts with a bad master key is worse than
//! one that refuses to start.

use crate::billing::features::PlanTier;
use crate::error::{AegisError, Result};
use crate::middleware::client_ip::TrustedProxies;
use std::env;
use std::time::Duration;

/// Deployment environment. Controls cookie flags, log format, and safety rails — never
/// what an organisation's plan includes (see [`Config::effective_plan`]).
///
/// # `SelfHosted` is not `Prod` and is not `Dev`
///
/// It used to be neither — an unrecognised `AEGIS_ENV` string fell through `parse`'s
/// wildcard arm straight to `Dev` (unrecognised and unset values are now startup errors,
/// see [`Environment::from_env`]), which is how a real, deployed self-hosted instance
/// ended up silently running with every `Dev`-level safety rail off: a hardcoded,
/// publicly-known `AEGIS_MASTER_KEY` fallback, no requirement for `DATABASE_URL` /
/// `REDIS_URL` to even be set, and a CORS allowlist widened to any LAN-shaped origin —
/// none of which has anything to do with TLS, which is the one thing a self-hosted
/// deployment genuinely may not have (see `infra/docker-compose.self-hosted.yml`'s own
/// "No TLS termination" note: the bundled Postgres container carries no server
/// certificate, so *requiring* TLS on that connection would refuse to connect at all).
///
/// So `SelfHosted` is real secrets, real infrastructure, strict CORS — everything
/// [`Environment::requires_real_secrets`] gates — with TLS itself optional
/// ([`Environment::requires_tls`] false), which is the one relaxation this deployment
/// shape actually needs: no forced `Secure` cookie flag (a browser will not send one
/// back over plain HTTP at all), no forced database SSL mode, no HSTS header (sending
/// one from a plain-HTTP origin pins it to HTTPS in the visitor's browser, which is
/// actively harmful, not just unnecessary), and `AEGIS_BASE_URL` is allowed to be
/// `http://`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Environment {
    Dev,
    SelfHosted,
    Staging,
    Prod,
}

impl Environment {
    /// True everywhere real secrets and real infrastructure are expected: `DATABASE_URL`
    /// / `REDIS_URL` must be set, `AEGIS_MASTER_KEY` must be a real generated value (no
    /// hardcoded fallback), `AEGIS_APP_URL` must parse as a header value, and CORS is
    /// locked to exactly that configured origin — none of which assumes TLS is present,
    /// only that this is a real, running deployment rather than a laptop.
    pub fn requires_real_secrets(self) -> bool {
        matches!(
            self,
            Environment::SelfHosted | Environment::Staging | Environment::Prod
        )
    }

    /// True only where TLS is assumed to terminate at (or in front of) this process:
    /// `AEGIS_BASE_URL` must be `https://`, session cookies get the `Secure` attribute,
    /// database connections require SSL, and the HSTS header is sent. Deliberately
    /// narrower than [`Environment::requires_real_secrets`] — a self-hosted deployment
    /// with no TLS termination still needs everything that gate protects, just not this.
    pub fn requires_tls(self) -> bool {
        matches!(self, Environment::Staging | Environment::Prod)
    }

    /// Read `AEGIS_ENV`, failing closed (audit A-006).
    ///
    /// An unset or unrecognised value used to mean `Dev`, so a cloud deployment that
    /// forgot the variable — or misspelled it — came up with the publicly known
    /// development master key, no requirement for a database or Redis, and (until A-006)
    /// no plan enforcement at all. Both are now startup errors: guessing is only safe in
    /// the direction of "refuse to start", and the one value a laptop needs is in
    /// `.env.example`.
    pub fn from_env() -> Result<Environment> {
        Environment::from_setting(opt("AEGIS_ENV").as_deref())
    }

    /// [`Environment::from_env`] on an already-read value, so the unset case is testable
    /// without mutating the process environment under a parallel test runner.
    fn from_setting(raw: Option<&str>) -> Result<Environment> {
        let Some(raw) = raw else {
            return Err(AegisError::Config(
                "AEGIS_ENV is not set. Set AEGIS_ENV=dev for local development (`cp \
                 .env.example .env` does this); a real deployment sets self-hosted, staging \
                 or prod"
                    .into(),
            ));
        };
        match raw.trim().to_ascii_lowercase().as_str() {
            "dev" | "development" => Ok(Environment::Dev),
            "self-hosted" | "selfhosted" | "self_hosted" => Ok(Environment::SelfHosted),
            "staging" | "stage" => Ok(Environment::Staging),
            "prod" | "production" => Ok(Environment::Prod),
            _ => Err(AegisError::Config(format!(
                "AEGIS_ENV must be one of dev, self-hosted, staging, prod (got `{}`)",
                raw.trim()
            ))),
        }
    }
}

/// Which router serves inference traffic (`AEGIS_ROUTING_STRATEGY`).
///
/// Routing v2 and compression v2 were built and measured offline (`docs/ai-architecture.md`)
/// while production still ran the legacy pillars; live QA on 2026-10-25 then showed the
/// legacy router sending a multi-step word problem to `gpt-4o-mini`, which answered it wrong,
/// and legacy compression dropping every planted fact from a session that fit the window.
/// v2 is therefore the default, and `legacy` stays as the production kill switch: it runs
/// the pre-v2 pipeline unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingStrategy {
    /// Routing v2 plans every request and compression v2 fits it to the routed model.
    V2,
    /// The pre-v2 pipeline, exactly as it ran before v2 reached the request path.
    Legacy,
    /// Legacy serves; the v2 plan is computed (never called) and recorded next to it, so
    /// the two can be compared on live traffic at no risk.
    Shadow,
    /// v2 serves this percentage (0..=100) of conversations, chosen by a deterministic hash
    /// of the organisation and the conversation, so one conversation never flips between
    /// routers mid-session.
    Ab(u8),
}

impl RoutingStrategy {
    /// Parse `AEGIS_ROUTING_STRATEGY`. Unset is `v2`. A malformed value is a startup error,
    /// like every other setting here: a misspelled kill switch that silently meant "v2"
    /// would be the worst possible reading of it.
    pub fn parse(raw: Option<&str>) -> Result<RoutingStrategy> {
        let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty()) else {
            return Ok(RoutingStrategy::V2);
        };
        let lowered = raw.to_ascii_lowercase();
        match lowered.as_str() {
            "v2" => return Ok(RoutingStrategy::V2),
            "legacy" | "v1" => return Ok(RoutingStrategy::Legacy),
            "shadow" => return Ok(RoutingStrategy::Shadow),
            _ => {}
        }
        if let Some(share) = lowered.strip_prefix("ab:") {
            if let Ok(share) = share.trim().parse::<u8>() {
                if share <= 100 {
                    return Ok(RoutingStrategy::Ab(share));
                }
            }
        }
        Err(AegisError::Config(format!(
            "AEGIS_ROUTING_STRATEGY must be v2, legacy, shadow or ab:<0-100> (got `{raw}`)"
        )))
    }

    /// The configured value, as written in the environment.
    pub fn as_label(self) -> String {
        match self {
            RoutingStrategy::V2 => "v2".to_string(),
            RoutingStrategy::Legacy => "legacy".to_string(),
            RoutingStrategy::Shadow => "shadow".to_string(),
            RoutingStrategy::Ab(share) => format!("ab:{share}"),
        }
    }
}

/// Complete gateway configuration.
#[derive(Debug, Clone)]
pub struct Config {
    pub environment: Environment,
    /// Address the HTTP server binds, e.g. `0.0.0.0:8080`.
    pub bind_address: String,
    /// Public base URL of this gateway, used in docs links and OAuth redirects.
    pub base_url: String,
    /// Public base URL of the dashboard.
    pub app_url: String,
    /// Reverse proxies whose `X-Forwarded-For` / `CF-Connecting-IP` are believed
    /// (`AEGIS_TRUSTED_PROXIES`, comma-separated CIDRs). Empty, the default, trusts
    /// nobody: every client is its TCP peer address. An invalid entry fails startup.
    /// See `middleware::client_ip` (audit A-007).
    pub trusted_proxies: TrustedProxies,

    /// PostgreSQL connection string. `None` runs the gateway in stateless mode: the hot
    /// path still works (Redis-backed), but management endpoints that need persistence
    /// return 503. This is what makes the crate testable without a database.
    pub database_url: Option<String>,
    pub database_max_connections: u32,

    /// Redis connection string. `None` falls back to the in-process store, which is
    /// correct for a single instance and explicitly not for a cluster.
    pub redis_url: Option<String>,

    /// Qdrant REST base URL for the semantic cache (Phase 3). Still read as the fallback
    /// vector store when `qdrant_grpc_url` isn't set — see `docs/adr/0010-qdrant-grpc-client.md`.
    pub qdrant_url: Option<String>,
    /// Qdrant's gRPC endpoint (default port 6334, distinct from the REST port 6333) —
    /// deliberately a separate, explicit setting rather than derived by substituting the
    /// REST URL's port: Qdrant Cloud and some self-hosted setups front REST and gRPC on
    /// different hosts entirely, and a derived-and-wrong URL fails in a way that's much
    /// harder to notice than an unset one falling back to REST. `None` means "use REST."
    pub qdrant_grpc_url: Option<String>,

    /// 32-byte AES-256-GCM master key, base64-encoded. Encrypts BYOK provider
    /// credentials. Never logged, never stored in the database. The only key anything is
    /// ever encrypted under; read it through [`Config::master_keys`] to decrypt.
    pub master_key: [u8; 32],

    /// Decrypt-only master keys from `AEGIS_MASTER_KEY_PREVIOUS` (comma-separated base64),
    /// tried after `master_key` on every decrypt so rows written under a rotated-out key
    /// stay readable until `aegis-gateway rotate-master-key --apply` re-encrypts them
    /// (audit A-039, `docs/runbooks/master-key-rotation.md`). Empty outside a rotation.
    pub previous_master_keys: Vec<[u8; 32]>,

    /// Pooled provider keys backing the free tier's shared models, by provider id.
    ///
    /// Populated from `SHARED_<PROVIDER>_KEYS` environment variables, each a
    /// comma-separated list. These are keys **we** pay for, so they are the only real
    /// cost a free-tier user imposes; the round-robin in
    /// [`crate::providers::pool::SharedKeyPool`] spreads load so no single key hits its
    /// own provider-side rate limit.
    pub shared_provider_keys: std::collections::HashMap<String, Vec<String>>,

    /// Model names the gateway must **not** refuse as retired, however the catalogue and
    /// [`crate::metering::pricing::RETIRED_MODEL_IDS`] have them (LQ-036).
    ///
    /// The retirement refusal rests on an offline claim for most of the ~60 retired names:
    /// live QA only ever proved a 404 for four of them. One wrong entry turns a model a
    /// customer is being served into a permanent-sounding `410 model_retired`, and without
    /// this list the only way back is a code release. Populated from
    /// `AEGIS_RETIREMENT_EXEMPT`, a comma-separated list of names as a caller writes them
    /// (`openai/gpt-5-codex`) or bare (`gpt-5-codex`).
    pub retirement_exempt_models: Vec<String>,

    /// Resend API key for transactional email. `None` logs emails instead of sending.
    pub resend_api_key: Option<String>,
    pub email_from: String,

    /// SMTP configuration for transactional emails (invitations, budget alerts, weekly digests).
    pub smtp_host: Option<String>,
    pub smtp_port: u16,
    pub smtp_username: Option<String>,
    pub smtp_password: Option<String>,
    pub smtp_secure: Option<String>,

    /// Stripe secret key and webhook signing secret (Phase 4).
    pub stripe_secret_key: Option<String>,
    pub stripe_webhook_secret: Option<String>,
    /// Stripe Price ids for the two self-serve plans. `enterprise` is deliberately absent
    /// — that plan is sales-assisted, never a self-checkout, so there is no price to look
    /// up here. `None` means checkout for that plan is not configured yet; the checkout
    /// handler refuses with a clear 503 rather than calling Stripe with an empty price.
    pub stripe_price_pro: Option<String>,
    pub stripe_price_team: Option<String>,

    /// Ed25519-style HMAC secret used to sign self-hosted licenses (Phase 6).
    pub license_signing_secret: Option<String>,

    /// Region identifier for data residency (Phase 6), e.g. `eu-central`.
    pub region: String,

    /// Optional read-replica connection string for analytics queries.
    ///
    /// Dashboard aggregates scan far more rows than the request path ever does, and a
    /// finance user pulling a year of history should not be able to slow down request
    /// authentication. When unset, analytics simply use the primary — a missing replica
    /// degrades performance, never correctness.
    pub read_replica_url: Option<String>,

    /// Hard ceiling on request body size. Part 9 item 7.
    pub max_body_bytes: usize,
    /// Hard ceiling on an upstream provider call. For a streaming call, the ceiling on the
    /// wait for the response headers only; see `stream_idle_timeout` and
    /// `stream_max_duration` for what bounds the rest of a stream.
    pub provider_timeout: Duration,
    /// Longer ceiling for reasoning models.
    pub provider_timeout_reasoning: Duration,
    /// The longest silence a stream may keep, once it has started, before it is cut off
    /// with an error (audit A-016). Reasoning models get at least
    /// `provider_timeout_reasoning`, because they think silently. See
    /// `providers::stream_timeouts`.
    pub stream_idle_timeout: Duration,
    /// The ceiling on a whole stream, however steadily it flows. The only bound on a
    /// stream's body besides `stream_idle_timeout`: `request_deadline` stops at the
    /// response headers.
    pub stream_max_duration: Duration,
    /// Outer deadline on a whole request, applied at the router.
    ///
    /// Bounds the worst case that `provider_timeout` alone cannot: retries multiply it,
    /// and the fallback chain multiplies it again. Set above
    /// `provider_timeout_reasoning` or a reasoning model can never finish; the default of
    /// 180s leaves room for one 120s reasoning call plus a failover attempt.
    ///
    /// For a stream, it ends when the response headers go out, once a candidate has
    /// opened: it never cuts a stream's body (see `providers::stream_timeouts`).
    pub request_deadline: Duration,

    /// Default per-key rate limit, requests/minute.
    pub default_rate_limit_per_minute: u32,
    /// Exact-cache TTL.
    pub cache_ttl: Duration,
    /// L1 in-process response cache: entries per shard (32 shards), TTL, and the
    /// per-entry byte cap that keeps one large response from being a memory incident.
    /// See `cache::l1`.
    pub l1_cache_capacity_per_shard: usize,
    pub l1_cache_ttl: Duration,
    pub l1_cache_max_entry_bytes: usize,
    /// How often every BYOK credential is probed for reachability, in hours. See
    /// `workers::provider_health` for why this is a slow cadence rather than a fast one.
    pub provider_health_interval_hours: u64,
    /// Minimum cosine similarity for a semantic cache hit. Part 5 stage [5b].
    pub semantic_similarity_threshold: f32,
    /// Allow a semantic-cache lookup to pay a **remote** embedder's network latency, on
    /// requests past `Simple` complexity, when no local (ONNX) embedding model is
    /// provisioned. `false` by default: a deployment that has not asked for this keeps its
    /// exact behaviour today, where a remote embedder's `is_local() == false` skips the
    /// semantic tier entirely. See `routes::openai_compat::semantic_lookup_worth_it`.
    pub semantic_cache_allow_remote_embedding: bool,
    /// The one model a remote (non-ONNX) embedder asks for vectors —
    /// `AEGIS_EMBEDDING_MODEL`, canonical `provider/model`, default
    /// [`crate::cache::embed::DEFAULT_EMBEDDING_MODEL`]. Explicit and fixed because the
    /// semantic cache can only compare vectors from one model with each other; before
    /// audit A-036 the model was whichever non-chat model a `HashMap` yielded first, which
    /// differed between replicas and could be a text-to-speech or moderation model.
    pub embedding_model: String,
    /// How long a semantic-cache entry stays servable, sliding on every hit — the same
    /// TTL-plus-purge discipline the durable tier has (ADR-008) and the semantic tier
    /// lacked entirely until the competitive analysis flagged it (§3.1). A stale
    /// semantic hit degrades *silently*, which makes it the most sensitive tier to leave
    /// unexpired.
    pub semantic_cache_ttl: Duration,
    /// How long a query that has been asked more than once stays in the durable
    /// (Postgres, encrypted) cache tier, sliding on every further hit.
    ///
    /// Deliberately separate from `cache_ttl`: the hot Redis tier is short and cheap so a
    /// one-off prompt doesn't linger; this tier exists only for queries the hot tier has
    /// already proven repeat, so it can safely last much longer without storing anything
    /// that was only ever asked once. See `docs/adr/0008-tiered-durable-cache.md`.
    pub durable_cache_ttl_days: i64,

    /// The token circuit breaker: the hard ceiling on a single request's `max_tokens`,
    /// enforced platform-wide before routing.
    ///
    /// Budget checking (`middleware::budget`) bounds *aggregate* spend over a period; it
    /// says nothing about one request. A prompt with no `max_tokens` set, or a reasoning
    /// model given free rein, can generate far more output than the 1/3-of-input estimate
    /// `budget::project_cost` uses to reserve against — the aggregate budget eventually
    /// catches up (the reservation is trued up after the fact), but a single request can
    /// still land as a large, surprising outlier before that happens. This closes that gap
    /// independently of budget: every request's effective `max_tokens` is clamped to this
    /// ceiling, unconditionally, regardless of remaining budget headroom.
    pub max_tokens_per_request: u32,

    /// Free-tier monthly request allowance.
    pub free_tier_monthly_requests: u64,

    /// Plan new organisations start on: `free` unless `AEGIS_DEFAULT_PLAN` says otherwise
    /// (a single-company self-hosted install typically sets `enterprise`). Unlike the
    /// floor, it is written to each new organisation as its own stored plan, the one billing
    /// and every gate read. Refused above `free` in staging and prod (`validate`, audit
    /// A-057), where a paid plan comes only from billing.
    pub default_org_plan: String,

    /// The lowest plan every organisation's features and limits are evaluated at
    /// (`AEGIS_PLAN_FLOOR`); `None`, the default, is no floor. See
    /// [`Config::effective_plan`].
    ///
    /// The explicit switch a self-hosted install (one company, nothing billed) uses to give
    /// every organisation every feature, and a developer uses to unlock everything locally
    /// — replacing the old rule that `Dev` and `SelfHosted` skipped plan gates altogether
    /// (audit A-006). Never a billing input: the savings share, subscription price and
    /// Stripe always follow the stored plan. Refused above `free` in staging and prod
    /// (`validate`), where a plan comes only from billing.
    pub plan_floor: Option<PlanTier>,

    /// Evaluate semantic caching across all prompt complexities (including Simple queries).
    pub semantic_cache_evaluate_all: bool,

    /// Which router serves inference traffic. See [`RoutingStrategy`].
    ///
    /// Deployment-wide only. A per-organisation override would need the organisation's
    /// settings on the request path, and the key lookup (`repo::resolve_key`) does not
    /// load them; adding a query to every request for it is not worth it while this is
    /// an operator switch.
    pub routing_strategy: RoutingStrategy,

    /// Temporary DPDP/policy testing switch: enables `POST /api/v1/inspect` and the
    /// `X-Aegis-Inspect: dry-run|live` header to return the post-redaction, post-compression
    /// outbound query sent to the selected model. Off by default.
    pub debug_inspect_prompt: bool,
}

impl Config {
    /// Load configuration from the process environment.
    ///
    /// Fails when a required value is missing or malformed — `AEGIS_ENV` included, which
    /// has no default (see [`Environment::from_env`]). In dev, a development master key is
    /// used so a fresh clone runs with nothing but `AEGIS_ENV=dev` (which `.env.example`
    /// sets); everywhere else a real `AEGIS_MASTER_KEY` is mandatory.
    pub fn from_env() -> Result<Config> {
        let environment = Environment::from_env()?;

        let master_key = load_master_key(environment)?;
        let previous_master_keys = parse_previous_master_keys(
            &opt("AEGIS_MASTER_KEY_PREVIOUS").unwrap_or_default(),
            &master_key,
        )?;

        // `free` unless an operator explicitly says otherwise. A single-company self-hosted
        // install that should give everyone every feature sets AEGIS_DEFAULT_PLAN=enterprise
        // in its env file; the old implicit `enterprise` default gave every cloud signup a
        // free Enterprise org (audit A-002).
        let default_org_plan = opt("AEGIS_DEFAULT_PLAN")
            .or_else(|| opt("AEGIS_DEFAULT_ORG_PLAN"))
            .map(|p| p.trim().to_ascii_lowercase())
            .unwrap_or_else(|| "free".to_string());
        if !matches!(
            default_org_plan.as_str(),
            "free" | "pro" | "team" | "enterprise"
        ) {
            return Err(AegisError::Config(format!(
                "AEGIS_DEFAULT_PLAN must be one of free, pro, team, enterprise (got `{default_org_plan}`)"
            )));
        }
        let plan_floor = parse_plan_floor(opt("AEGIS_PLAN_FLOOR").as_deref())?;

        let config = Config {
            environment,
            default_org_plan,
            plan_floor,
            bind_address: opt("AEGIS_BIND").unwrap_or_else(|| "0.0.0.0:8080".to_string()),
            base_url: opt("AEGIS_BASE_URL").unwrap_or_else(|| "http://localhost:8080".to_string()),
            app_url: opt("AEGIS_APP_URL").unwrap_or_else(|| "http://localhost:3000".to_string()),
            trusted_proxies: TrustedProxies::parse(
                &opt("AEGIS_TRUSTED_PROXIES").unwrap_or_default(),
            )?,

            database_url: opt("DATABASE_URL"),
            database_max_connections: num("DATABASE_MAX_CONNECTIONS", 20)?,

            redis_url: opt("REDIS_URL"),
            qdrant_url: opt("QDRANT_URL"),
            qdrant_grpc_url: opt("QDRANT_GRPC_URL"),

            master_key,
            previous_master_keys,

            shared_provider_keys: load_shared_keys(),
            retirement_exempt_models: list("AEGIS_RETIREMENT_EXEMPT"),

            resend_api_key: opt("RESEND_API_KEY"),
            email_from: opt("AEGIS_EMAIL_FROM")
                .or_else(|| opt("SMTP_FROM"))
                .unwrap_or_else(|| "Aegis <onboarding@resend.dev>".into()),

            smtp_host: opt("SMTP_HOST").or_else(|| opt("AEGIS_SMTP_HOST")),
            smtp_port: num("SMTP_PORT", num("AEGIS_SMTP_PORT", 587)?)?,
            smtp_username: opt("SMTP_USERNAME")
                .or_else(|| opt("SMTP_USER"))
                .or_else(|| opt("AEGIS_SMTP_USER")),
            smtp_password: opt("SMTP_PASSWORD")
                .or_else(|| opt("SMTP_PASS"))
                .or_else(|| opt("AEGIS_SMTP_PASS")),
            smtp_secure: opt("SMTP_SECURE").or_else(|| opt("AEGIS_SMTP_SECURE")),

            stripe_secret_key: opt("STRIPE_SECRET_KEY"),
            stripe_webhook_secret: opt("STRIPE_WEBHOOK_SECRET"),
            stripe_price_pro: opt("STRIPE_PRICE_PRO"),
            stripe_price_team: opt("STRIPE_PRICE_TEAM"),

            license_signing_secret: opt("AEGIS_LICENSE_SIGNING_SECRET"),

            region: opt("AEGIS_REGION").unwrap_or_else(|| "eu-central".to_string()),
            read_replica_url: opt("DATABASE_REPLICA_URL"),

            max_body_bytes: num::<usize>("AEGIS_MAX_BODY_BYTES", 10 * 1024 * 1024)?,
            provider_timeout: Duration::from_secs(num("AEGIS_PROVIDER_TIMEOUT_SECS", 30)?),
            provider_timeout_reasoning: Duration::from_secs(num(
                "AEGIS_PROVIDER_TIMEOUT_REASONING_SECS",
                120,
            )?),
            stream_idle_timeout: Duration::from_secs(num("AEGIS_STREAM_IDLE_TIMEOUT_SECS", 60)?),
            stream_max_duration: Duration::from_secs(num("AEGIS_STREAM_MAX_SECS", 900)?),
            request_deadline: Duration::from_secs(num("AEGIS_REQUEST_DEADLINE_SECS", 180)?),

            default_rate_limit_per_minute: num("AEGIS_DEFAULT_RATE_LIMIT", 60)?,
            cache_ttl: Duration::from_secs(num("AEGIS_CACHE_TTL_SECS", 86_400)?),
            l1_cache_capacity_per_shard: num("AEGIS_L1_CACHE_CAPACITY_PER_SHARD", 512)?,
            l1_cache_ttl: Duration::from_secs(num("AEGIS_L1_CACHE_TTL_SECS", 300)?),
            l1_cache_max_entry_bytes: num("AEGIS_L1_CACHE_MAX_ENTRY_BYTES", 256 * 1024)?,
            provider_health_interval_hours: num(
                "AEGIS_PROVIDER_HEALTH_INTERVAL_HOURS",
                crate::workers::provider_health::DEFAULT_SWEEP_INTERVAL_HOURS,
            )?,
            semantic_similarity_threshold: fnum("AEGIS_SEMANTIC_THRESHOLD", 0.80)?,
            // `false`, as the field's own documentation, every runbook, `.env.example` and
            // the `semantic_lookup_worth_it` comment have all said throughout: a deployment
            // that has not asked to send prompt text to a remote embedder keeps the
            // behaviour it has today. The code said `true` (audit A-053). The office
            // deployment, which relies on this for its semantic cache, now sets it
            // explicitly in `.gitlab-ci.yml` rather than inheriting it by accident.
            semantic_cache_allow_remote_embedding: flag(
                "AEGIS_SEMANTIC_CACHE_ALLOW_REMOTE_EMBEDDING",
                false,
            )?,
            embedding_model: opt("AEGIS_EMBEDDING_MODEL")
                .map(|v| v.trim().to_string())
                .unwrap_or_else(|| crate::cache::embed::DEFAULT_EMBEDDING_MODEL.to_string()),
            semantic_cache_ttl: Duration::from_secs(num(
                "AEGIS_SEMANTIC_CACHE_TTL_SECS",
                7 * 24 * 3600,
            )?),
            durable_cache_ttl_days: num("AEGIS_DURABLE_CACHE_TTL_DAYS", 30)?,
            max_tokens_per_request: num("AEGIS_MAX_TOKENS_PER_REQUEST", 16_384)?,

            free_tier_monthly_requests: num("AEGIS_FREE_TIER_MONTHLY_REQUESTS", 10_000)?,
            semantic_cache_evaluate_all: opt("AEGIS_SEMANTIC_CACHE_EVALUATE_ALL")
                .map(|v| v.eq_ignore_ascii_case("true") || v == "1")
                .unwrap_or(false),
            routing_strategy: RoutingStrategy::parse(opt("AEGIS_ROUTING_STRATEGY").as_deref())?,
            debug_inspect_prompt: flag("AEGIS_DEBUG_INSPECT_PROMPT", false)?,
        };

        config.validate()?;
        Ok(config)
    }

    /// Configuration for tests: no external dependencies, deterministic key.
    pub fn for_tests() -> Config {
        Config {
            environment: Environment::Dev,
            bind_address: "127.0.0.1:0".to_string(),
            base_url: "http://localhost:8080".to_string(),
            app_url: "http://localhost:3000".to_string(),
            trusted_proxies: TrustedProxies::none(),
            database_url: None,
            database_max_connections: 5,
            redis_url: None,
            qdrant_url: None,
            qdrant_grpc_url: None,
            master_key: [7u8; 32],
            previous_master_keys: Vec::new(),
            shared_provider_keys: std::collections::HashMap::new(),
            retirement_exempt_models: Vec::new(),
            resend_api_key: None,
            email_from: "Aegis <noreply@aegis.dev>".to_string(),
            smtp_host: None,
            smtp_port: 587,
            smtp_username: None,
            smtp_password: None,
            smtp_secure: None,
            stripe_secret_key: None,
            stripe_webhook_secret: None,
            stripe_price_pro: None,
            stripe_price_team: None,
            license_signing_secret: Some("test-license-secret".to_string()),
            region: "test".to_string(),
            read_replica_url: None,
            max_body_bytes: 10 * 1024 * 1024,
            provider_timeout: Duration::from_secs(30),
            provider_timeout_reasoning: Duration::from_secs(120),
            stream_idle_timeout: Duration::from_secs(60),
            stream_max_duration: Duration::from_secs(900),
            request_deadline: Duration::from_secs(180),
            default_rate_limit_per_minute: 60,
            cache_ttl: Duration::from_secs(86_400),
            l1_cache_capacity_per_shard: 512,
            l1_cache_ttl: Duration::from_secs(300),
            l1_cache_max_entry_bytes: 256 * 1024,
            provider_health_interval_hours: 6,
            semantic_similarity_threshold: 0.95,
            semantic_cache_allow_remote_embedding: false,
            embedding_model: crate::cache::embed::DEFAULT_EMBEDDING_MODEL.to_string(),
            semantic_cache_ttl: Duration::from_secs(7 * 24 * 3600),
            durable_cache_ttl_days: 30,
            max_tokens_per_request: 16_384,
            free_tier_monthly_requests: 10_000,
            default_org_plan: "free".to_string(),
            plan_floor: None,
            semantic_cache_evaluate_all: false,
            // The production default, so the suite exercises what production runs. Tests
            // that characterise the legacy pipeline set `RoutingStrategy::Legacy`.
            routing_strategy: RoutingStrategy::V2,
            debug_inspect_prompt: false,
        }
    }

    /// The plan an organisation's features and limits are evaluated against: its stored
    /// plan, raised to [`Config::plan_floor`] when the floor ranks higher.
    ///
    /// The one place this is computed (audit A-006). Every plan gate and ceiling goes
    /// through it — the feature gates (`require_plan_feature`), the free plan's BYOK key
    /// limit, the model-tier ceiling, the semantic and durable cache gates, the per-plan
    /// request limit and monthly allowance — and none of them looks at `AEGIS_ENV`, which
    /// used to switch every gate off in `Dev` and `SelfHosted`. Billing never calls it: the
    /// savings share, the subscription price and Stripe checkout follow the plan the
    /// organisation is billed on, whatever the floor.
    ///
    /// `api`, sold outside the dashboard ladder, ranks as `free` here exactly as it does for
    /// features ([`PlanTier::parse`]), so a floor raises it like any plan below the floor.
    pub fn effective_plan<'a>(&self, stored_plan: &'a str) -> &'a str {
        match self.plan_floor {
            Some(floor) if PlanTier::parse(stored_plan) < floor => floor.as_str(),
            _ => stored_plan,
        }
    }

    /// Reject configurations that are individually valid but collectively unsafe.
    /// Run [`Config::validate`] from another module's tests.
    ///
    /// `validate` is deliberately private — it runs exactly once, inside `from_env` — but
    /// the CORS boundary it now enforces is asserted from `router`'s tests, which need a
    /// way in that does not widen the real API.
    #[cfg(test)]
    pub fn validate_for_tests(&self) -> Result<()> {
        self.validate()
    }

    fn validate(&self) -> Result<()> {
        if !(0.0..=1.0).contains(&self.semantic_similarity_threshold) {
            return Err(AegisError::Config(
                "AEGIS_SEMANTIC_THRESHOLD must be between 0.0 and 1.0".into(),
            ));
        }
        // A-036: `provider/model`, so the provider is never guessed, and an embedding
        // model, so a text-to-speech or moderation model is never asked for vectors.
        let canonical = self
            .embedding_model
            .split_once('/')
            .is_some_and(|(provider, model)| !provider.is_empty() && !model.is_empty());
        if !canonical || !crate::cache::embed::is_embedding_model(&self.embedding_model) {
            return Err(AegisError::Config(format!(
                "AEGIS_EMBEDDING_MODEL must name an embedding model as provider/model, e.g. {}",
                crate::cache::embed::DEFAULT_EMBEDDING_MODEL
            )));
        }
        if self.durable_cache_ttl_days < 1 {
            return Err(AegisError::Config(
                "AEGIS_DURABLE_CACHE_TTL_DAYS must be at least 1".into(),
            ));
        }
        if self.max_tokens_per_request == 0 {
            return Err(AegisError::Config(
                "AEGIS_MAX_TOKENS_PER_REQUEST must be at least 1".into(),
            ));
        }
        // Plans are raised by configuration only where nothing bills for them. In the cloud
        // product a plan comes from billing (Stripe) or a platform admin, and a floor there
        // would hand every tenant paid features for free — A-002's self-granted signup plans
        // by another route — so the process refuses to start rather than run that way
        // (audit A-006). `free` is accepted: it raises nothing.
        if matches!(self.environment, Environment::Staging | Environment::Prod)
            && self.plan_floor.is_some_and(|floor| floor > PlanTier::Free)
        {
            return Err(AegisError::Config(
                "AEGIS_PLAN_FLOOR above free is not allowed when AEGIS_ENV is staging or prod: \
                 in the cloud product an organisation's plan comes only from billing. Remove \
                 it or set AEGIS_PLAN_FLOOR=free (a self-hosted install sets \
                 AEGIS_ENV=self-hosted)"
                    .into(),
            ));
        }
        // The same rule for the plan every signup starts on (audit A-057). Worse than a
        // floor, if anything: a floor is evaluated per request and disappears with the
        // setting, while the default is written to each new organisation as its stored plan.
        // A cloud deploy that inherited a self-hosted env file would create every self-serve
        // signup on a paid plan nobody paid for, and keep them there after the setting was
        // fixed — A-002 again, by configuration rather than by request body. Anything but
        // `free` is refused, so a value that somehow skipped `from_env`'s parsing fails
        // closed too.
        if matches!(self.environment, Environment::Staging | Environment::Prod)
            && self.default_org_plan != "free"
        {
            return Err(AegisError::Config(
                "AEGIS_DEFAULT_PLAN (or AEGIS_DEFAULT_ORG_PLAN) above free is not allowed when \
                 AEGIS_ENV is staging or prod: every signup would start on a paid plan nobody \
                 paid for. Remove it or set AEGIS_DEFAULT_PLAN=free (a self-hosted install \
                 sets AEGIS_ENV=self-hosted)"
                    .into(),
            ));
        }
        // Zero would cut every stream off before its first byte.
        if self.stream_idle_timeout.is_zero() {
            return Err(AegisError::Config(
                "AEGIS_STREAM_IDLE_TIMEOUT_SECS must be at least 1".into(),
            ));
        }
        if self.stream_max_duration.is_zero() {
            return Err(AegisError::Config(
                "AEGIS_STREAM_MAX_SECS must be at least 1".into(),
            ));
        }
        if self.environment.requires_real_secrets() {
            if self.database_url.is_none() {
                return Err(AegisError::Config(
                    "DATABASE_URL is required outside development".into(),
                ));
            }
            if self.redis_url.is_none() {
                // Without Redis, rate limits and budgets are per-instance only, which
                // silently breaks enforcement the moment we run two replicas.
                return Err(AegisError::Config(
                    "REDIS_URL is required outside development: the in-process store \
                     cannot enforce limits across replicas"
                        .into(),
                ));
            }
            // CORS grants credentialed access to exactly this origin and nothing else
            // (see `router::cors_layer`). An origin that cannot be turned into a header
            // value would leave the dashboard unable to reach the API at all, and the
            // previous behaviour — warn, then mirror whatever origin asked — turned a
            // typo here into "every site on the internet may make credentialed requests".
            // Refusing to start is the only safe reading of a malformed value.
            if self.app_url.parse::<axum::http::HeaderValue>().is_err() {
                return Err(AegisError::Config(
                    "AEGIS_APP_URL must be a valid origin (it is the only origin granted \
                     credentialed CORS access outside development)"
                        .into(),
                ));
            }
        }
        // Separate from the block above: TLS is not assumed just because this is a real
        // deployment — a self-hosted instance behind no reverse proxy legitimately has
        // none. See `Environment::requires_tls`'s own doc comment.
        if self.environment.requires_tls() && !self.base_url.starts_with("https://") {
            return Err(AegisError::Config(
                "AEGIS_BASE_URL must be https outside development".into(),
            ));
        }
        Ok(())
    }

    /// Every master key this process may decrypt with, current first. Encrypting through
    /// it always uses the current key (audit A-039).
    pub fn master_keys(&self) -> crate::crypto::MasterKeys<'_> {
        crate::crypto::MasterKeys::new(&self.master_key, &self.previous_master_keys)
    }

    /// Pooled keys for a provider, if any.
    pub fn shared_keys(&self, provider: &str) -> &[String] {
        self.shared_provider_keys
            .get(provider)
            .map(|keys| keys.as_slice())
            .unwrap_or(&[])
    }

    /// Whether session cookies get the `Secure` attribute.
    pub fn secure_cookies(&self) -> bool {
        self.environment.requires_tls()
    }
}

/// Load and decode the AES-256-GCM master key.
fn load_master_key(environment: Environment) -> Result<[u8; 32]> {
    use base64::Engine;

    match env::var("AEGIS_MASTER_KEY") {
        Ok(encoded) if !encoded.trim().is_empty() => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded.trim())
                .map_err(|_| AegisError::Config("AEGIS_MASTER_KEY must be valid base64".into()))?;
            let len = bytes.len();
            <[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| {
                AegisError::Config(format!(
                    "AEGIS_MASTER_KEY must decode to exactly 32 bytes, got {len}"
                ))
            })
        }
        _ if environment.requires_real_secrets() => Err(AegisError::Config(
            "AEGIS_MASTER_KEY is required outside development. Generate one with: \
             openssl rand -base64 32"
                .into(),
        )),
        // Development only: a fixed, obviously-fake key so a fresh clone runs immediately.
        // Anything encrypted with it is worthless, which is the point.
        _ => Ok(*b"aegis-development-key-do-not-use"),
    }
}

/// Parse `AEGIS_MASTER_KEY_PREVIOUS`: comma-separated base64 keys, each exactly 32 bytes.
///
/// Errors name the entry by position, never by value — this runs before anything else and
/// its message goes straight to stderr. A previous key equal to the current one is refused
/// rather than ignored: it means the new key was never actually put in `AEGIS_MASTER_KEY`,
/// and a rotation run against that configuration would report success while the old key
/// stayed in charge of everything.
fn parse_previous_master_keys(raw: &str, current: &[u8; 32]) -> Result<Vec<[u8; 32]>> {
    use base64::Engine;

    let mut keys: Vec<[u8; 32]> = Vec::new();
    for (index, entry) in raw.split(',').map(str::trim).enumerate() {
        if entry.is_empty() {
            continue;
        }
        let position = index + 1;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(entry)
            .map_err(|_| {
                AegisError::Config(format!(
                    "AEGIS_MASTER_KEY_PREVIOUS entry {position} is not valid base64"
                ))
            })?;
        let len = bytes.len();
        let key = <[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| {
            AegisError::Config(format!(
                "AEGIS_MASTER_KEY_PREVIOUS entry {position} must decode to exactly 32 bytes, \
                 got {len}"
            ))
        })?;
        if &key == current {
            return Err(AegisError::Config(format!(
                "AEGIS_MASTER_KEY_PREVIOUS entry {position} is the current AEGIS_MASTER_KEY. \
                 Put the NEW key in AEGIS_MASTER_KEY and the old one here \
                 (docs/runbooks/master-key-rotation.md)"
            )));
        }
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    Ok(keys)
}

/// Collect `SHARED_<PROVIDER>_KEYS` for every provider we ship an adapter for.
fn load_shared_keys() -> std::collections::HashMap<String, Vec<String>> {
    let providers = [
        "openai",
        "anthropic",
        "google",
        "openrouter",
        "moonshot",
        "deepseek",
        "mistral",
        "groq",
        "zai",
        "nvidia",
        "bedrock",
        "minimax",
        "grok",
        "qwen",
        "custom",
    ];
    providers
        .iter()
        .filter_map(|provider| {
            let keys = list(&format!("SHARED_{}_KEYS", provider.to_uppercase()));
            (!keys.is_empty()).then(|| (provider.to_string(), keys))
        })
        .collect()
}

/// Parse `AEGIS_PLAN_FLOOR`; unset is no floor.
///
/// Strict, unlike [`PlanTier::parse`]: that one reads a plan already stored on an
/// organisation and treats an unknown name as `free`, the conservative reading of data. A
/// misspelled floor is an operator mistake, and it stops the process instead of quietly
/// configuring something other than what was asked for.
fn parse_plan_floor(raw: Option<&str>) -> Result<Option<PlanTier>> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "free" => Ok(Some(PlanTier::Free)),
        "pro" => Ok(Some(PlanTier::Pro)),
        "team" => Ok(Some(PlanTier::Team)),
        "enterprise" => Ok(Some(PlanTier::Enterprise)),
        _ => Err(AegisError::Config(format!(
            "AEGIS_PLAN_FLOOR must be one of free, pro, team, enterprise, or unset (got `{}`)",
            raw.trim()
        ))),
    }
}

fn opt(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.trim().is_empty())
}

/// A boolean setting, parsed strictly.
///
/// An unrecognised value is a configuration error rather than a silent default.
/// `AEGIS_SEMANTIC_CACHE_ALLOW_REMOTE_EMBEDDING` used to read *anything* that was not
/// `false` or `0` as **enabled**, so `no`, `off`, `disabled` or a typo switched a privacy
/// control on while the operator believed they had switched it off (audit A-053). Failing
/// the boot is the honest outcome: the alternative is a deployment that silently does the
/// opposite of what its env file says.
fn flag(key: &str, default: bool) -> Result<bool> {
    match opt(key) {
        None => Ok(default),
        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Ok(true),
            "false" | "0" | "no" | "off" => Ok(false),
            other => Err(AegisError::Config(format!(
                "{key} must be a boolean (true/false), got {other:?}"
            ))),
        },
    }
}

fn list(key: &str) -> Vec<String> {
    opt(key)
        .map(|v| {
            v.split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn num<T: std::str::FromStr>(key: &str, default: T) -> Result<T> {
    match opt(key) {
        None => Ok(default),
        Some(raw) => raw
            .parse()
            .map_err(|_| AegisError::Config(format!("{key} must be a number, got {raw:?}"))),
    }
}

fn fnum(key: &str, default: f32) -> Result<f32> {
    num(key, default)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment(raw: &str) -> Environment {
        Environment::from_setting(Some(raw)).expect("a documented AEGIS_ENV value")
    }

    #[test]
    fn environment_parsing_accepts_each_documented_name() {
        assert_eq!(environment("dev"), Environment::Dev);
        assert_eq!(environment("development"), Environment::Dev);
        assert_eq!(environment("self-hosted"), Environment::SelfHosted);
        assert_eq!(environment("selfhosted"), Environment::SelfHosted);
        assert_eq!(environment("self_hosted"), Environment::SelfHosted);
        assert_eq!(environment("staging"), Environment::Staging);
        assert_eq!(environment("stage"), Environment::Staging);
        assert_eq!(environment("production"), Environment::Prod);
        assert_eq!(environment("PROD"), Environment::Prod);
        assert_eq!(environment(" prod "), Environment::Prod);
    }

    #[test]
    fn an_unset_aegis_env_is_a_startup_error_not_dev() {
        // Unset used to mean Dev: a cloud deploy missing this one variable ran with the
        // development master key and no plan enforcement (audit A-006).
        let err = Environment::from_setting(None).unwrap_err().to_string();
        assert!(
            err.contains("AEGIS_ENV=dev"),
            "the error must say how to fix it: {err}"
        );
    }

    #[test]
    fn an_unrecognised_aegis_env_is_a_startup_error_listing_the_accepted_values() {
        for raw in ["anything-else", "prdo", "", "test"] {
            let err = Environment::from_setting(Some(raw))
                .expect_err("an unrecognised AEGIS_ENV must not fall back to Dev")
                .to_string();
            assert!(
                err.contains("dev, self-hosted, staging, prod"),
                "{raw:?}: {err}"
            );
        }
    }

    #[test]
    fn a_plan_floor_must_name_a_real_plan() {
        assert_eq!(parse_plan_floor(None).unwrap(), None);
        assert_eq!(
            parse_plan_floor(Some("free")).unwrap(),
            Some(PlanTier::Free)
        );
        assert_eq!(parse_plan_floor(Some("pro")).unwrap(), Some(PlanTier::Pro));
        assert_eq!(
            parse_plan_floor(Some("team")).unwrap(),
            Some(PlanTier::Team)
        );
        assert_eq!(
            parse_plan_floor(Some(" Enterprise ")).unwrap(),
            Some(PlanTier::Enterprise)
        );
        // A typo must stop the process, not quietly configure no floor at all.
        for raw in ["enterprize", "api", "unlimited"] {
            let err = parse_plan_floor(Some(raw)).unwrap_err().to_string();
            assert!(err.contains("AEGIS_PLAN_FLOOR"), "{raw:?}: {err}");
        }
    }

    /// A configuration that passes every other check in `env`, so a failure can only come
    /// from the plan floor.
    fn deployable(env: Environment, floor: Option<PlanTier>) -> Config {
        let mut config = Config::for_tests();
        config.environment = env;
        config.database_url = Some("postgres://localhost/aegis".into());
        config.redis_url = Some("redis://localhost".into());
        config.base_url = "https://api.aegis.dev".into();
        config.plan_floor = floor;
        config
    }

    #[test]
    fn a_plan_floor_above_free_is_refused_in_staging_and_prod() {
        for env in [Environment::Staging, Environment::Prod] {
            for floor in [PlanTier::Pro, PlanTier::Team, PlanTier::Enterprise] {
                let err = deployable(env, Some(floor))
                    .validate()
                    .expect_err("the cloud must never unlock plans by configuration");
                assert!(format!("{err}").contains("AEGIS_PLAN_FLOOR"), "{err}");
            }
            // No floor, or one that raises nothing, is fine.
            assert!(deployable(env, None).validate().is_ok());
            assert!(deployable(env, Some(PlanTier::Free)).validate().is_ok());
        }
    }

    #[test]
    fn a_plan_floor_is_accepted_in_dev_and_self_hosted() {
        for env in [Environment::Dev, Environment::SelfHosted] {
            assert!(deployable(env, Some(PlanTier::Enterprise))
                .validate()
                .is_ok());
        }
    }

    /// [`deployable`] with `AEGIS_DEFAULT_PLAN` set, and no floor, so a failure can only
    /// come from the default plan.
    fn deployable_with_default_plan(env: Environment, plan: &str) -> Config {
        let mut config = deployable(env, None);
        config.default_org_plan = plan.to_string();
        config
    }

    #[test]
    fn a057_a_default_plan_above_free_is_refused_in_staging_and_prod() {
        // A cloud deploy that inherited a self-hosted env file (AEGIS_DEFAULT_PLAN=
        // enterprise) used to start, and every self-serve signup became a free Enterprise
        // org — stored on the org, so it outlives fixing the setting.
        for env in [Environment::Staging, Environment::Prod] {
            for plan in ["pro", "team", "enterprise"] {
                let err = deployable_with_default_plan(env, plan)
                    .validate()
                    .expect_err("the cloud must never give signups a paid plan by configuration");
                assert!(
                    err.to_string().contains("AEGIS_DEFAULT_PLAN"),
                    "{env:?} {plan}: {err}"
                );
            }
            assert!(deployable_with_default_plan(env, "free").validate().is_ok());
            // A value `from_env` would never produce still fails closed rather than slipping
            // past a comparison against the plans it knows.
            for odd in ["api", "Enterprise", ""] {
                assert!(
                    deployable_with_default_plan(env, odd).validate().is_err(),
                    "{env:?} {odd:?}"
                );
            }
        }
    }

    #[test]
    fn a057_a_default_plan_above_free_is_accepted_in_dev_and_self_hosted() {
        // A single-company self-hosted install starts everyone on Enterprise; nothing there
        // is billed. Dev may do the same to try paid features locally.
        for env in [Environment::Dev, Environment::SelfHosted] {
            for plan in ["free", "pro", "team", "enterprise"] {
                assert!(
                    deployable_with_default_plan(env, plan).validate().is_ok(),
                    "{env:?} {plan}"
                );
            }
        }
    }

    #[test]
    fn the_effective_plan_is_the_stored_plan_without_a_floor_in_every_environment() {
        // Dev and SelfHosted used to evaluate every org as if it were Enterprise. The
        // environment no longer has any say in what a plan includes (audit A-006).
        for env in [
            Environment::Dev,
            Environment::SelfHosted,
            Environment::Staging,
            Environment::Prod,
        ] {
            let config = deployable(env, None);
            for plan in ["free", "pro", "team", "enterprise", "api"] {
                assert_eq!(config.effective_plan(plan), plan, "{env:?}");
            }
        }
    }

    #[test]
    fn the_effective_plan_is_the_stored_plan_raised_to_the_floor() {
        let mut config = Config::for_tests();
        config.plan_floor = Some(PlanTier::Team);
        assert_eq!(config.effective_plan("free"), "team");
        assert_eq!(config.effective_plan("pro"), "team");
        assert_eq!(config.effective_plan("team"), "team");
        // A floor raises; it never lowers a plan that is already above it.
        assert_eq!(config.effective_plan("enterprise"), "enterprise");
        // `api` ranks as free on the ladder, as it does for features.
        assert_eq!(config.effective_plan("api"), "team");

        // A free floor changes nothing — not even `api`.
        config.plan_floor = Some(PlanTier::Free);
        for plan in ["free", "pro", "team", "enterprise", "api"] {
            assert_eq!(config.effective_plan(plan), plan);
        }
    }

    #[test]
    fn production_requires_real_infrastructure() {
        let mut config = Config::for_tests();
        config.environment = Environment::Prod;
        config.base_url = "https://api.aegis.dev".into();

        // No database.
        assert!(config.validate().is_err());

        config.database_url = Some("postgres://localhost/aegis".into());
        // Still no Redis — limits would not hold across replicas.
        let err = config.validate().unwrap_err();
        assert!(format!("{err}").contains("REDIS_URL"), "{err}");

        config.redis_url = Some("redis://localhost".into());
        assert!(config.validate().is_ok());
    }

    #[test]
    fn production_rejects_plaintext_base_url() {
        let mut config = Config::for_tests();
        config.environment = Environment::Prod;
        config.database_url = Some("postgres://localhost/aegis".into());
        config.redis_url = Some("redis://localhost".into());
        config.base_url = "http://api.aegis.dev".into();
        let err = config.validate().unwrap_err();
        assert!(format!("{err}").contains("https"), "{err}");
    }

    #[test]
    fn dev_runs_with_no_configuration_at_all() {
        let config = Config::for_tests();
        assert!(config.validate().is_ok());
        assert!(config.database_url.is_none());
        assert!(!config.secure_cookies());
    }

    #[test]
    fn similarity_threshold_is_bounded() {
        let mut config = Config::for_tests();
        config.semantic_similarity_threshold = 1.5;
        assert!(config.validate().is_err());
        config.semantic_similarity_threshold = -0.1;
        assert!(config.validate().is_err());
        config.semantic_similarity_threshold = 0.95;
        assert!(config.validate().is_ok());
    }

    #[test]
    fn a036_the_embedding_model_must_be_an_explicit_embedding_model() {
        let mut config = Config::for_tests();
        assert_eq!(
            config.embedding_model,
            crate::cache::embed::DEFAULT_EMBEDDING_MODEL
        );
        assert!(config.validate().is_ok());

        for accepted in ["mistral/mistral-embed", "google/gemini-embedding-001"] {
            config.embedding_model = accepted.to_string();
            assert!(config.validate().is_ok(), "{accepted}");
        }
        // Speech, transcription, moderation and chat models are all `supports_chat: false`
        // or chat-only — none of them produces a vector. A bare name leaves the provider
        // to a HashMap scan, which is the nondeterminism A-036 removes.
        for refused in [
            "openai/tts-1",
            "openai/whisper-1",
            "openai/omni-moderation-latest",
            "openai/gpt-4o-mini",
            "text-embedding-3-small",
            "/text-embedding-3-small",
            "openai/",
            "",
        ] {
            config.embedding_model = refused.to_string();
            let err = config.validate().expect_err(refused);
            assert!(err.to_string().contains("AEGIS_EMBEDDING_MODEL"), "{err}");
        }
    }

    #[test]
    fn a016_stream_limits_default_to_a_minute_idle_and_fifteen_minutes_overall() {
        let config = Config::for_tests();
        assert_eq!(config.stream_idle_timeout, Duration::from_secs(60));
        assert_eq!(config.stream_max_duration, Duration::from_secs(900));
        assert!(
            config.stream_max_duration > config.request_deadline,
            "a stream may outlive the request deadline, which ends at the response headers"
        );
    }

    #[test]
    fn a016_a_zero_stream_limit_is_rejected() {
        let mut config = Config::for_tests();
        config.stream_idle_timeout = Duration::ZERO;
        let err = config.validate().unwrap_err();
        assert!(
            format!("{err}").contains("AEGIS_STREAM_IDLE_TIMEOUT_SECS"),
            "{err}"
        );

        let mut config = Config::for_tests();
        config.stream_max_duration = Duration::ZERO;
        let err = config.validate().unwrap_err();
        assert!(format!("{err}").contains("AEGIS_STREAM_MAX_SECS"), "{err}");
    }

    #[test]
    fn dev_master_key_is_exactly_32_bytes() {
        let key = load_master_key(Environment::Dev).expect("dev key");
        assert_eq!(key.len(), 32);
    }

    fn b64(key: &[u8; 32]) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(key)
    }

    #[test]
    fn previous_master_keys_are_optional_and_comma_separated() {
        let current = [1u8; 32];
        assert!(parse_previous_master_keys("", &current).unwrap().is_empty());
        assert!(parse_previous_master_keys(" , ", &current)
            .unwrap()
            .is_empty());

        let raw = format!(
            " {} ,{},, {} ",
            b64(&[2u8; 32]),
            b64(&[3u8; 32]),
            b64(&[2u8; 32])
        );
        let keys = parse_previous_master_keys(&raw, &current).unwrap();
        // Order kept (it is the order they are tried in), duplicates dropped.
        assert_eq!(keys, vec![[2u8; 32], [3u8; 32]]);
    }

    #[test]
    fn malformed_previous_master_keys_fail_without_echoing_the_value() {
        let current = [1u8; 32];
        let not_base64 = "this-is-not-base64!";
        let err =
            parse_previous_master_keys(&format!("{},{not_base64}", b64(&[2u8; 32])), &current)
                .unwrap_err()
                .to_string();
        assert!(err.contains("entry 2"), "{err}");
        assert!(
            !err.contains(not_base64),
            "the value must never be echoed: {err}"
        );

        use base64::Engine;
        let short = base64::engine::general_purpose::STANDARD.encode([9u8; 16]);
        let err = parse_previous_master_keys(&short, &current)
            .unwrap_err()
            .to_string();
        assert!(err.contains("32 bytes"), "{err}");
        assert!(!err.contains(&short), "{err}");
    }

    #[test]
    fn the_current_master_key_cannot_also_be_a_previous_one() {
        // The new key was never put in AEGIS_MASTER_KEY: a "rotation" against this would
        // report success while the old (possibly leaked) key kept encrypting everything.
        let current = [1u8; 32];
        let err = parse_previous_master_keys(&b64(&current), &current)
            .unwrap_err()
            .to_string();
        assert!(err.contains("current AEGIS_MASTER_KEY"), "{err}");
    }

    #[test]
    fn master_keys_put_the_current_key_first() {
        let mut config = Config::for_tests();
        config.previous_master_keys = vec![[2u8; 32]];
        let keys = config.master_keys();
        assert_eq!(keys.previous_count(), 1);

        let fresh = keys
            .encrypt(crate::crypto::KeyScope::Global, b"secret")
            .unwrap();
        assert_eq!(
            crate::crypto::decrypt(&config.master_key, &fresh).unwrap(),
            b"secret"
        );
    }

    #[test]
    fn production_refuses_the_development_master_key() {
        // With no AEGIS_MASTER_KEY set, production must fail rather than silently
        // encrypting every customer credential with a key published in this repository.
        let result = load_master_key(Environment::Prod);
        // The test process may or may not have the variable set; assert the contract for
        // the unset case only.
        if env::var("AEGIS_MASTER_KEY").is_err() {
            assert!(result.is_err());
        }
    }

    #[test]
    fn the_routing_strategy_defaults_to_v2_and_parses_every_documented_value() {
        assert_eq!(RoutingStrategy::parse(None).unwrap(), RoutingStrategy::V2);
        assert_eq!(
            RoutingStrategy::parse(Some("  ")).unwrap(),
            RoutingStrategy::V2
        );
        assert_eq!(
            RoutingStrategy::parse(Some("v2")).unwrap(),
            RoutingStrategy::V2
        );
        assert_eq!(
            RoutingStrategy::parse(Some("LEGACY")).unwrap(),
            RoutingStrategy::Legacy
        );
        assert_eq!(
            RoutingStrategy::parse(Some("shadow")).unwrap(),
            RoutingStrategy::Shadow
        );
        assert_eq!(
            RoutingStrategy::parse(Some("ab:25")).unwrap(),
            RoutingStrategy::Ab(25)
        );
        assert_eq!(
            RoutingStrategy::parse(Some("ab:0")).unwrap(),
            RoutingStrategy::Ab(0)
        );
        assert_eq!(
            RoutingStrategy::parse(Some("ab:100")).unwrap(),
            RoutingStrategy::Ab(100)
        );
        assert_eq!(RoutingStrategy::Ab(25).as_label(), "ab:25");
    }

    #[test]
    fn a_malformed_routing_strategy_refuses_to_start() {
        // A misspelled kill switch must not quietly mean "v2".
        for raw in ["legcy", "ab:", "ab:101", "ab:-1", "ab:fifty", "v3"] {
            let err = RoutingStrategy::parse(Some(raw)).expect_err(raw);
            assert!(format!("{err}").contains("AEGIS_ROUTING_STRATEGY"), "{err}");
        }
    }

    #[test]
    fn a053_a_boolean_setting_never_guesses() {
        // `AEGIS_SEMANTIC_CACHE_ALLOW_REMOTE_EMBEDDING` read anything that was not `false`
        // or `0` as **enabled**, so an operator who wrote `no` or `off` turned a privacy
        // control on while believing they had turned it off (audit A-053).
        const KEY: &str = "AEGIS_TEST_A053_FLAG";
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                unsafe { env::remove_var(KEY) };
            }
        }
        let _guard = Guard;

        // Unset means the default, whichever way it is declared.
        unsafe { env::remove_var(KEY) };
        assert!(!flag(KEY, false).expect("unset is the default"));
        assert!(flag(KEY, true).expect("unset is the default"));

        for raw in ["true", "TRUE", " 1 ", "yes", "on"] {
            unsafe { env::set_var(KEY, raw) };
            assert!(flag(KEY, false).expect(raw), "{raw:?} should enable");
        }
        for raw in ["false", "FALSE", "0", "no", "off"] {
            unsafe { env::set_var(KEY, raw) };
            assert!(!flag(KEY, true).expect(raw), "{raw:?} should disable");
        }

        // The whole point: an unrecognised value fails the boot rather than silently
        // meaning the opposite of what it looks like.
        for raw in ["disabled", "nope", "tru", "2", "-1", "off!"] {
            unsafe { env::set_var(KEY, raw) };
            let err = flag(KEY, false).expect_err(raw);
            assert!(format!("{err}").contains(KEY), "{err}");
        }
    }
}
