//! Data access.
//!
//! # The rule this module exists to enforce
//!
//! **Every tenant-scoped query takes an `org_id` and filters on it.** Not "usually", not
//! "when the caller remembers" — the function signatures make it impossible to ask for a
//! resource without also saying which organisation is asking. A lookup by id alone does
//! not exist here, so no caller can accidentally read across tenants.
//!
//! The consequence is that a mistyped or malicious id returns `NotFound` rather than
//! somebody else's data, and the integration tests in `tests/` assert exactly that.
//!
//! # Runtime-checked queries
//!
//! Queries use `sqlx::query_as` rather than the compile-time `query_as!` macro. See
//! `docs/adr/0004-runtime-checked-sql.md` — the short version is that the macro requires
//! a live database at build time, which would mean nobody can compile or test this
//! repository without first standing up PostgreSQL. Column mapping is covered by the
//! integration tests instead.

use crate::crypto::{KeyScope, MasterKeys};
use crate::error::{AegisError, Result};
use crate::money::MicroCents;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Row types
// ---------------------------------------------------------------------------

/// A user account.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct User {
    pub id: Uuid,
    pub email: String,
    pub email_verified_at: Option<DateTime<Utc>>,
    /// Never serialized to a client.
    #[serde(skip)]
    pub password_hash: Option<String>,
    pub name: Option<String>,
    pub avatar_url: Option<String>,
    pub is_admin: bool,
    pub totp_enabled: bool,
    pub disabled_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// When this person finished (or skipped) the dashboard onboarding tour. `None` means
    /// never — the frontend uses this, not local storage, to decide whether to show it, so
    /// it follows the person across devices. `#[sqlx(default)]` so the many `User`-returning
    /// queries that predate this column, or simply don't need it, keep compiling unchanged;
    /// only `find_user_by_id` (backing `GET /api/auth/me`) selects it today.
    #[sqlx(default)]
    pub onboarding_completed_at: Option<DateTime<Utc>>,
}

impl User {
    /// True when the account may sign in.
    pub fn is_active(&self) -> bool {
        self.disabled_at.is_none()
    }
}

/// An organisation — the tenancy root.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Organization {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub plan: String,
    pub savings_share_bp: i32,
    pub billing_email: Option<String>,
    pub zero_retention: bool,
    pub content_capture: bool,
    pub region: String,
    pub stripe_customer_id: Option<String>,
    pub created_at: DateTime<Utc>,
    /// Organisation-wide default routing mode — the last rung before `auto` in the
    /// key -> project -> org resolution chain.
    #[sqlx(default)]
    #[serde(default)]
    pub default_routing_mode: Option<String>,
    #[sqlx(default)]
    #[serde(default)]
    pub default_rate_limit_per_minute: Option<i32>,
    #[sqlx(default)]
    #[serde(default)]
    pub default_key_budget_mc: Option<i64>,
    /// Whether new API keys keep an encrypted copy so they can be revealed later (audit
    /// A-008; off by default). `None` when the query that built this row did not select
    /// the column, and then left out of the JSON rather than reported as `false` —
    /// decisions read [`key_reveal_allowed`], never this field's absence.
    #[sqlx(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_key_reveal: Option<bool>,
}

impl Organization {
    /// Savings-share rate in basis points.
    pub fn savings_share_basis_points(&self) -> u32 {
        self.savings_share_bp.max(0) as u32
    }

    /// Whether responses may be cached for this organisation.
    pub fn caching_allowed(&self) -> bool {
        !self.zero_retention
    }
}

/// An API key, without the key itself.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ApiKey {
    pub id: Uuid,
    pub org_id: Uuid,
    pub team_id: Option<Uuid>,
    /// The person this key was issued to. `None` for a shared project or service key.
    #[sqlx(default)]
    #[serde(default)]
    pub assigned_to_user_id: Option<Uuid>,
    pub name: String,
    pub key_prefix: String,
    #[serde(skip)]
    pub key_hash: String,
    pub rate_limit_per_minute: i32,
    pub monthly_budget_mc: Option<i64>,
    pub allowed_models: Option<serde_json::Value>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub expires_at: Option<DateTime<Utc>>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// Mode this key uses when the caller sends no `X-Aegis-Routing-Hint` header. `None`
    /// falls through to the team's default, then the org's, then `auto`.
    #[sqlx(default)]
    #[serde(default)]
    pub default_routing_mode: Option<String>,
    #[sqlx(default)]
    #[serde(skip)]
    pub encrypted_key: Option<Vec<u8>>,
    /// Whether *the caller* may reveal this key.
    ///
    /// The queries here only know whether a stored copy exists; who may open it depends on
    /// the organisation's `allow_key_reveal` setting and on the caller (audit A-008), so the
    /// management handlers narrow this with `routes::management::reveal_permitted` before
    /// it reaches a client.
    #[sqlx(default)]
    #[serde(default)]
    pub can_reveal: bool,
}

impl ApiKey {
    /// True when the key may authenticate a request right now.
    pub fn is_usable(&self) -> bool {
        self.revoked_at.is_none() && self.expires_at.is_none_or(|e| e > Utc::now())
    }

    /// The model allowlist, if one is set.
    pub fn allowed_model_list(&self) -> Option<Vec<String>> {
        self.allowed_models.as_ref().and_then(|value| {
            value.as_array().map(|models| {
                models
                    .iter()
                    .filter_map(|m| m.as_str().map(|s| s.to_string()))
                    .collect()
            })
        })
    }
}

/// A BYOK provider credential, without the key.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ProviderCredential {
    pub id: Uuid,
    pub org_id: Uuid,
    pub provider: String,
    /// Ciphertext. Never serialized; the `skip` is what keeps it out of API responses.
    #[serde(skip)]
    pub encrypted_key: Vec<u8>,
    pub key_hint: Option<String>,
    pub base_url: Option<String>,
    pub label: Option<String>,
    pub is_default: bool,
    pub last_tested_at: Option<DateTime<Utc>>,
    pub last_test_ok: Option<bool>,
    pub created_at: DateTime<Utc>,
}

/// A member request for an API key.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct KeyRequest {
    pub id: Uuid,
    pub org_id: Uuid,
    pub user_id: Uuid,
    pub team_id: Option<Uuid>,
    pub name: String,
    pub reason: Option<String>,
    pub monthly_budget_mc: Option<i64>,
    pub status: String,
    pub api_key_id: Option<Uuid>,
    pub reviewed_by: Option<Uuid>,
    pub reviewed_at: Option<DateTime<Utc>>,
    pub rejection_reason: Option<String>,
    pub created_at: DateTime<Utc>,
    #[sqlx(default)]
    #[serde(default)]
    pub requester_email: Option<String>,
    #[sqlx(default)]
    #[serde(default)]
    pub team_name: Option<String>,
}

/// A team.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Team {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub monthly_budget_mc: Option<i64>,
    pub created_at: DateTime<Utc>,
    /// Mode this project's keys use by default, when the key itself sets none.
    #[sqlx(default)]
    #[serde(default)]
    pub default_routing_mode: Option<String>,
}

/// A stored routing policy.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct StoredPolicy {
    pub id: Uuid,
    pub org_id: Uuid,
    pub name: String,
    pub rules: serde_json::Value,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
}

/// A budget.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Budget {
    pub id: Uuid,
    pub org_id: Uuid,
    pub team_id: Option<Uuid>,
    pub api_key_id: Option<Uuid>,
    /// The person this budget caps — "how much may this employee spend," summed across
    /// every key issued to them. `#[sqlx(default)]` so this struct still binds against a
    /// database that has not run migration 0011 yet.
    #[sqlx(default)]
    pub user_id: Option<Uuid>,
    /// Region this budget caps, lower-cased. `None` for a budget that is not
    /// region-scoped. Exactly one of `team_id`, `api_key_id`, `user_id`, `region` may be
    /// set; a row with none of them is the organisation-wide budget.
    pub region: Option<String>,
    pub period: String,
    pub limit_mc: i64,
    /// An additional token ceiling on the same scope as this row, enforced independently
    /// of `limit_mc`. `None` means this row caps money only, which is every row created
    /// before migration 0011.
    #[sqlx(default)]
    pub limit_tokens: Option<i64>,
    pub hard_limit: bool,
    pub created_at: DateTime<Utc>,
}

/// A membership row joined with the user.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Member {
    pub user_id: Uuid,
    pub email: String,
    pub name: Option<String>,
    pub role: String,
    pub joined_at: DateTime<Utc>,
}

/// Aggregated usage for a period.
#[derive(Debug, Clone, Default, FromRow, Serialize)]
pub struct UsageSummary {
    pub requests: i64,
    pub cache_hits: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub baseline_cost_mc: i64,
    pub actual_cost_mc: i64,
    pub gross_savings_mc: i64,
    pub aegis_fee_mc: i64,
    /// `gross_savings_mc`, summed by which lever explains it. See
    /// `crate::metering::savings::SavingsComponents`. `#[sqlx(default)]` so this struct
    /// still binds against a database that has not run migration 0010 yet.
    #[sqlx(default)]
    pub routing_savings_mc: i64,
    #[sqlx(default)]
    pub compression_savings_mc: i64,
    #[sqlx(default)]
    pub cache_savings_mc: i64,
    #[sqlx(default)]
    pub passthrough_requests: i64,
    #[sqlx(default)]
    pub policy_requests: i64,
}

/// One row of the request metadata log. Deliberately carries no prompt or response
/// content — Principle 4.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct RequestLogRow {
    pub request_id: Uuid,
    pub requested_model: String,
    pub served_model: String,
    pub provider: String,
    pub input_tokens: i32,
    pub output_tokens: i32,
    #[sqlx(default)]
    pub cached_input_tokens: i64,
    /// Input tokens written *into* the provider's prompt cache on this request.
    ///
    /// Billed, and until now invisible: the Tokens column showed `input_tokens` alone, so a
    /// request that wrote 4,370 tokens to cache against 83 fresh ones displayed "83 / 16"
    /// beside a cost and a saving that no 99-token request could possibly produce. The
    /// figures were right; the row simply did not show what they were charged for.
    #[sqlx(default)]
    pub cache_write_tokens: i64,
    pub baseline_cost_mc: i64,
    pub actual_cost_mc: i64,
    #[sqlx(default)]
    pub input_cost_mc: i64,
    #[sqlx(default)]
    pub output_cost_mc: i64,
    pub gross_savings_mc: i64,
    pub latency_ms: i32,
    pub cache_hit: bool,
    pub cache_type: Option<String>,
    pub routing_reason: String,
    #[sqlx(default)]
    pub complexity_score_milli: Option<i16>,
    #[sqlx(default)]
    pub tokens_saved_by_compression: i32,
    pub status_code: i32,
    pub created_at: DateTime<Utc>,
    /// The project this request was attributed to, if the key that made it belongs to one.
    /// `#[sqlx(default)]` so a database that predates this column still binds.
    #[sqlx(default)]
    pub team_id: Option<Uuid>,
    /// The person this request is attributed to — the key's assignee. `None` is a shared
    /// project key: a legitimate case, not missing data.
    #[sqlx(default)]
    pub user_id: Option<Uuid>,
    /// The assignee's display identity, resolved at read time. A LEFT JOIN rather than
    /// anything enforced: `usage_records.user_id` deliberately carries no FK, so deleting
    /// a user leaves their historical requests in place with `user_name` NULL.
    #[sqlx(default)]
    pub user_name: Option<String>,
    /// The routing decision's own explanation, persisted since migration 0014. `None` on
    /// every request that predates it, or on a path that built no explanation. Always an
    /// array of steps once read (see [`RequestLogRow::split_decision`]).
    #[sqlx(default)]
    pub explanation: Option<serde_json::Value>,
    /// Routing v2's structured decision record (strategy, plan, attempts, checks,
    /// compression), when v2 served or shadowed the request.
    #[sqlx(skip)]
    pub decision: Option<serde_json::Value>,
}

impl RequestLogRow {
    /// Routing v2 stores its decision record in the `explanation` column with the steps
    /// under `"steps"`; the dashboard reads `explanation` as an array of steps. Split the
    /// stored object back into the two.
    pub fn split_decision(mut self) -> RequestLogRow {
        match self.explanation.take() {
            Some(serde_json::Value::Object(mut stored)) => {
                let steps = stored
                    .remove("steps")
                    .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
                self.explanation = Some(steps);
                self.decision = Some(serde_json::Value::Object(stored));
            }
            other => self.explanation = other,
        }
        self
    }
}

/// Everything the hot path needs about a key, resolved in one query.
#[derive(Debug, Clone, FromRow, Serialize, Deserialize)]
pub struct KeyContext {
    pub api_key_id: Uuid,
    pub org_id: Uuid,
    pub team_id: Option<Uuid>,
    /// The person this key was issued to, when it was issued to one.
    ///
    /// Carried on the hot path so every usage record can be attributed to a human without
    /// a second query. `None` is a shared key — a project or service key — which is a
    /// legitimate case, not missing data.
    #[sqlx(default)]
    #[serde(default)]
    pub assigned_to_user_id: Option<Uuid>,
    pub rate_limit_per_minute: i32,
    pub monthly_budget_mc: Option<i64>,
    pub allowed_models: Option<serde_json::Value>,
    pub plan: String,
    pub savings_share_bp: i32,
    pub zero_retention: bool,
    pub org_region: String,
    /// The team's own name, for team-scoped policy rules (`Condition::team`).
    ///
    /// Resolved here, in the same query, rather than the router doing a second lookup by
    /// `team_id`: a policy condition is matched by the name an admin typed into a text box,
    /// not the UUID nobody would write by hand, and the hot path has no budget for an extra
    /// round trip just to find out what a team is called.
    #[sqlx(default)]
    #[serde(default)]
    pub team_name: Option<String>,
    /// The assigned user's email, for person-scoped policy rules (`Condition::user`).
    /// `None` for a shared/unassigned key, same as `assigned_to_user_id`.
    #[sqlx(default)]
    #[serde(default)]
    pub user_email: Option<String>,
    /// This key's own default routing mode, before falling through to the team's or the
    /// org's. `None` means this key sets no preference at its own level.
    #[sqlx(default)]
    #[serde(default)]
    pub key_default_routing_mode: Option<String>,
    #[sqlx(default)]
    #[serde(default)]
    pub team_default_routing_mode: Option<String>,
    #[sqlx(default)]
    #[serde(default)]
    pub org_default_routing_mode: Option<String>,
}

impl KeyContext {
    /// The model allowlist, if one is set.
    pub fn allowed_model_list(&self) -> Option<Vec<String>> {
        self.allowed_models.as_ref().and_then(|value| {
            value.as_array().map(|models| {
                models
                    .iter()
                    .filter_map(|m| m.as_str().map(|s| s.to_string()))
                    .collect()
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Users & auth
// ---------------------------------------------------------------------------

/// Create a user.
pub async fn create_user(
    pool: &PgPool,
    email: &str,
    password_hash: Option<&str>,
    name: Option<&str>,
) -> Result<User> {
    sqlx::query_as::<_, User>(
        "INSERT INTO users (email, password_hash, name)
         VALUES (LOWER($1), $2, $3)
         RETURNING id, email, email_verified_at, password_hash, name, avatar_url,
                   is_admin, totp_enabled, disabled_at, created_at",
    )
    .bind(email)
    .bind(password_hash)
    .bind(name)
    .fetch_one(pool)
    .await
    .map_err(map_unique_violation(
        "an account with this email already exists",
    ))
}

/// Find a user by email.
pub async fn find_user_by_email(pool: &PgPool, email: &str) -> Result<Option<User>> {
    sqlx::query_as::<_, User>(
        "SELECT id, email, email_verified_at, password_hash, name, avatar_url,
                is_admin, totp_enabled, disabled_at, created_at
         FROM users WHERE LOWER(email) = LOWER($1) AND deleted_at IS NULL",
    )
    .bind(email)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Find a user by id.
pub async fn find_user_by_id(pool: &PgPool, user_id: Uuid) -> Result<Option<User>> {
    sqlx::query_as::<_, User>(
        "SELECT id, email, email_verified_at, password_hash, name, avatar_url,
                is_admin, totp_enabled, disabled_at, created_at, onboarding_completed_at
         FROM users WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Record that this person has finished (or explicitly skipped) the onboarding tour, so it
/// does not show again automatically. Replaying it from Settings is a purely client-side
/// re-open of the same component — it does not call this a second time.
pub async fn mark_onboarding_complete(pool: &PgPool, user_id: Uuid) -> Result<()> {
    sqlx::query("UPDATE users SET onboarding_completed_at = NOW() WHERE id = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// TOTP two-factor authentication
//
// `totp_secret_encrypted` and `totp_enabled` have existed on `users` since the initial
// schema, and the RFC 6238 algorithm in `enterprise::totp` was correct from the start.
// Nothing in between them existed: no function here read or wrote the secret column, no
// enrollment endpoint, no login-time check. Found in the enterprise readiness audit.
// ---------------------------------------------------------------------------

/// Read a user's encrypted TOTP secret, if one has ever been set.
///
/// Returns the ciphertext regardless of whether `totp_enabled` is true — the enrollment
/// flow needs to read a secret back to verify the confirmation code *before* turning
/// enforcement on, which is exactly the state where a secret exists and enabled does not.
pub async fn get_totp_secret(pool: &PgPool, user_id: Uuid) -> Result<Option<Vec<u8>>> {
    let row: Option<(Option<Vec<u8>>,)> =
        sqlx::query_as("SELECT totp_secret_encrypted FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_optional(pool)
            .await
            .map_err(AegisError::Database)?;
    Ok(row.and_then(|(secret,)| secret))
}

/// Store a newly generated TOTP secret. Does **not** enable enforcement — that only
/// happens once the user proves they can generate a matching code, in
/// [`enable_totp`]. Storing and enabling in one step would let a bare enrollment call
/// (no proof of possessing the authenticator app) lock the account's own owner out.
pub async fn set_totp_secret(pool: &PgPool, user_id: Uuid, encrypted_secret: &[u8]) -> Result<()> {
    sqlx::query("UPDATE users SET totp_secret_encrypted = $1, updated_at = NOW() WHERE id = $2")
        .bind(encrypted_secret)
        .bind(user_id)
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(())
}

/// Turn on TOTP enforcement for a user who has already stored and confirmed a secret.
pub async fn enable_totp(pool: &PgPool, user_id: Uuid) -> Result<()> {
    sqlx::query("UPDATE users SET totp_enabled = true, updated_at = NOW() WHERE id = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(())
}

/// Turn off TOTP and forget the secret entirely.
///
/// Clearing the secret, not just the flag, matters: leaving it in place would mean
/// re-enabling 2FA silently reactivates an old, possibly-compromised secret rather than
/// starting a fresh enrollment.
pub async fn disable_totp(pool: &PgPool, user_id: Uuid) -> Result<()> {
    sqlx::query(
        "UPDATE users SET totp_enabled = false, totp_secret_encrypted = NULL, \
         updated_at = NOW() WHERE id = $1",
    )
    .bind(user_id)
    .execute(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(())
}

/// Store a session.
pub async fn create_session(
    pool: &PgPool,
    user_id: Uuid,
    token_hash: &str,
    expires_at: DateTime<Utc>,
) -> Result<Uuid> {
    let row: (Uuid,) = sqlx::query_as(
        "INSERT INTO sessions (user_id, token_hash, expires_at) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(user_id)
    .bind(token_hash)
    .bind(expires_at)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(row.0)
}

/// Resolve a session token hash to its user, if the session is live.
pub async fn find_user_by_session(pool: &PgPool, token_hash: &str) -> Result<Option<User>> {
    sqlx::query_as::<_, User>(
        "SELECT u.id, u.email, u.email_verified_at, u.password_hash, u.name, u.avatar_url,
                u.is_admin, u.totp_enabled, u.disabled_at, u.created_at
         FROM sessions s
         JOIN users u ON u.id = s.user_id
         WHERE s.token_hash = $1
           AND s.expires_at > NOW()
           AND u.deleted_at IS NULL
           AND u.disabled_at IS NULL",
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Delete a session (logout).
pub async fn delete_session(pool: &PgPool, token_hash: &str) -> Result<bool> {
    let result = sqlx::query("DELETE FROM sessions WHERE token_hash = $1")
        .bind(token_hash)
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// Remove expired sessions. Called periodically.
pub async fn purge_expired_sessions(pool: &PgPool) -> Result<u64> {
    let result = sqlx::query("DELETE FROM sessions WHERE expires_at < NOW()")
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(result.rows_affected())
}

/// Mark an email verified.
pub async fn mark_email_verified(pool: &PgPool, user_id: Uuid) -> Result<()> {
    sqlx::query("UPDATE users SET email_verified_at = NOW(), updated_at = NOW() WHERE id = $1")
        .bind(user_id)
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(AegisError::Database)
}

/// Store a single-use auth token.
pub async fn create_auth_token(
    pool: &PgPool,
    user_id: Uuid,
    token_hash: &str,
    purpose: &str,
    expires_at: DateTime<Utc>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO auth_tokens (user_id, token_hash, purpose, expires_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(user_id)
    .bind(token_hash)
    .bind(purpose)
    .bind(expires_at)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(AegisError::Database)
}

/// Consume a single-use auth token, returning its user.
///
/// The `consumed_at IS NULL` predicate is inside the UPDATE, so consumption is atomic: two
/// concurrent redemptions of the same reset link cannot both succeed.
pub async fn consume_auth_token(
    pool: &PgPool,
    token_hash: &str,
    purpose: &str,
) -> Result<Option<Uuid>> {
    let row: Option<(Uuid,)> = sqlx::query_as(
        "UPDATE auth_tokens SET consumed_at = NOW()
         WHERE token_hash = $1 AND purpose = $2 AND consumed_at IS NULL AND expires_at > NOW()
         RETURNING user_id",
    )
    .bind(token_hash)
    .bind(purpose)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(row.map(|(user_id,)| user_id))
}

/// Update a user's password hash.
pub async fn update_password(pool: &PgPool, user_id: Uuid, password_hash: &str) -> Result<()> {
    sqlx::query("UPDATE users SET password_hash = $2, updated_at = NOW() WHERE id = $1")
        .bind(user_id)
        .bind(password_hash)
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(AegisError::Database)
}

// ---------------------------------------------------------------------------
// Organizations
// ---------------------------------------------------------------------------

/// Create an organisation and make `owner_id` its owner, atomically.
///
/// One transaction: an organisation with no owner is unreachable through the UI and would
/// need manual repair.
pub async fn create_org_with_owner(
    pool: &PgPool,
    name: &str,
    slug: &str,
    plan: &str,
    owner_id: Uuid,
) -> Result<Organization> {
    let mut tx = pool.begin().await.map_err(AegisError::Database)?;

    // The savings-share rate always follows the plan (`money::savings_share_basis_points`).
    // It was hardcoded to 0 here, so no self-serve org ever paid the share the business
    // model is built on, whatever its plan (audit A-002).
    let org = sqlx::query_as::<_, Organization>(
        "INSERT INTO organizations (name, slug, plan, savings_share_bp)
         VALUES ($1, $2, $3, $4)
         RETURNING id, name, slug, plan, savings_share_bp, billing_email, zero_retention,
                   content_capture, region, stripe_customer_id, created_at",
    )
    .bind(name)
    .bind(slug)
    .bind(plan)
    .bind(crate::money::savings_share_basis_points(plan) as i32)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_unique_violation("that organisation slug is taken"))?;

    sqlx::query("INSERT INTO org_memberships (org_id, user_id, role) VALUES ($1, $2, 'owner')")
        .bind(org.id)
        .bind(owner_id)
        .execute(&mut *tx)
        .await
        .map_err(AegisError::Database)?;

    tx.commit().await.map_err(AegisError::Database)?;
    Ok(org)
}

/// Create an organisation with no owner yet — staff-provisioned, deliberately different
/// from `create_org_with_owner`: there is no membership row to insert atomically with it,
/// because there is no user to attach it to. The caller (an admin console) is expected to
/// immediately generate an owner invite for it; an org left in this state with no invite
/// ever sent is unreachable, same as one `create_org_with_owner` failed to give an owner.
///
/// `plan` sets `savings_share_bp` to the documented rate for that plan
/// (`money::savings_share_basis_points`) rather than always `0` — a tenant provisioned
/// directly onto Team or Enterprise should not silently bill at the Free rate.
pub async fn create_org_admin(
    pool: &PgPool,
    name: &str,
    slug: &str,
    plan: &str,
) -> Result<Organization> {
    sqlx::query_as::<_, Organization>(
        "INSERT INTO organizations (name, slug, plan, savings_share_bp)
         VALUES ($1, $2, $3, $4)
         RETURNING id, name, slug, plan, savings_share_bp, billing_email, zero_retention,
                   content_capture, region, stripe_customer_id, created_at",
    )
    .bind(name)
    .bind(slug)
    .bind(plan)
    .bind(crate::money::savings_share_basis_points(plan) as i32)
    .fetch_one(pool)
    .await
    .map_err(map_unique_violation("that organisation slug is taken"))
}

/// One row of the admin console's tenant list — every `Organization` field the list view
/// needs, plus a lightweight month-to-date rollup so a platform operator can eyeball spend
/// without opening each org individually.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct AdminOrgSummary {
    pub id: Uuid,
    pub name: String,
    pub slug: String,
    pub plan: String,
    pub savings_share_bp: i32,
    pub created_at: DateTime<Utc>,
    pub month_to_date_spend_mc: i64,
    pub month_to_date_requests: i64,
}

/// Every organisation, for the admin console — staff only. One query, not N+1: the
/// month-to-date aggregate is a single `LEFT JOIN` + `GROUP BY` across every org at once,
/// the same discipline `usage_summary_for_team` already follows for a single one.
pub async fn list_orgs_with_usage_rollup(
    pool: &PgPool,
    month_start: DateTime<Utc>,
) -> Result<Vec<AdminOrgSummary>> {
    sqlx::query_as::<_, AdminOrgSummary>(
        "SELECT o.id, o.name, o.slug, o.plan, o.savings_share_bp, o.created_at,
                COALESCE(u.spend_mc, 0)::BIGINT AS month_to_date_spend_mc,
                COALESCE(u.requests, 0)::BIGINT AS month_to_date_requests
         FROM organizations o
         LEFT JOIN (
             SELECT org_id, SUM(actual_cost_mc)::BIGINT AS spend_mc, COUNT(*)::BIGINT AS requests
             FROM usage_records
             WHERE created_at >= $1
             GROUP BY org_id
         ) u ON u.org_id = o.id
         ORDER BY o.created_at DESC",
    )
    .bind(month_start)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Fetch an organisation the user belongs to.
///
/// Membership is part of the query, not a separate check a caller could forget.
pub async fn find_org_for_user(
    pool: &PgPool,
    org_id: Uuid,
    user_id: Uuid,
) -> Result<Option<Organization>> {
    sqlx::query_as::<_, Organization>(
        "SELECT o.id, o.name, o.slug, o.plan, o.savings_share_bp, o.billing_email,
                o.zero_retention, o.content_capture, o.region, o.stripe_customer_id, o.created_at
         FROM organizations o
         JOIN org_memberships m ON m.org_id = o.id
         WHERE o.id = $1 AND m.user_id = $2",
    )
    .bind(org_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Fetch an organisation by id, without a membership check.
///
/// For the gateway hot path, where authentication already established the org from an API
/// key, and for admin tooling. Never reachable from a user-facing route.
pub async fn find_org(pool: &PgPool, org_id: Uuid) -> Result<Option<Organization>> {
    sqlx::query_as::<_, Organization>(
        "SELECT id, name, slug, plan, savings_share_bp, billing_email, zero_retention,
                content_capture, region, stripe_customer_id, created_at,
                default_routing_mode, default_rate_limit_per_minute, default_key_budget_mc,
                allow_key_reveal
         FROM organizations WHERE id = $1",
    )
    .bind(org_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

// ---------------------------------------------------------------------------
// Organisation email settings (audit A-056)
//
// An organisation can send its invitations and alerts through its own SMTP server or
// Resend account. The credentials live inside the `organizations.settings` JSON document,
// not in a column of their own, and until A-056 they sat there in plaintext: outside the
// master key, outside the rotation tool, readable from any database dump. They are now
// sealed under the organisation's HKDF tenant key.
//
// Unlike every other encrypted value in this file, these two are sealed and opened here
// rather than by the caller. They are fields of a JSON document, so the place that
// document is (de)serialized is the one place a secret could slip back out in plaintext,
// and the lazy upgrade of a legacy plaintext value has to compare-and-swap against the
// exact document the read found.
// ---------------------------------------------------------------------------

/// The one sealing scheme so far: see [`StoredEmailSecret`].
pub const EMAIL_SECRET_SCHEME: u8 = 1;

/// One SMTP password or Resend API key, as `organizations.settings -> 'email'` stores it.
///
/// The JSON type tells the forms apart, so a value is only ever one of them:
///
/// * `{"v": 1, "ciphertext": "<base64>"}`: sealed. AES-256-GCM under the organisation's
///   HKDF tenant key ([`KeyScope::Tenant`]), `base64(nonce || ciphertext || tag)`.
/// * `"…"`: the secret itself, as every gateway before A-056 wrote it. Read so it keeps
///   working and gets sealed, and never written: serializing one is an error, so no code
///   path can put plaintext back.
/// * anything else: a value this build cannot interpret. Never decrypted, never rewritten
///   unless an admin replaces it; the rotation tool lists it as unreadable.
#[derive(Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum StoredEmailSecret {
    Sealed { v: u8, ciphertext: String },
    Plaintext(String),
    Unrecognised(serde_json::Value),
}

impl StoredEmailSecret {
    /// Seal `secret` for organisation `org_id` (its UUID string) under the current
    /// master key.
    pub fn seal(keys: MasterKeys<'_>, org_id: &str, secret: &[u8]) -> Result<StoredEmailSecret> {
        let blob = keys.encrypt(KeyScope::Tenant(org_id), secret)?;
        Ok(StoredEmailSecret::Sealed {
            v: EMAIL_SECRET_SCHEME,
            ciphertext: base64::engine::general_purpose::STANDARD.encode(blob),
        })
    }

    /// The `nonce || ciphertext || tag` of a value sealed in a scheme this build knows.
    /// `None` for plaintext, an unknown scheme or malformed base64.
    pub fn sealed_blob(&self) -> Option<Vec<u8>> {
        match self {
            StoredEmailSecret::Sealed {
                v: EMAIL_SECRET_SCHEME,
                ciphertext,
            } => base64::engine::general_purpose::STANDARD
                .decode(ciphertext)
                .ok(),
            _ => None,
        }
    }

    /// The secret of a value a pre-A-056 gateway stored in plaintext.
    pub fn plaintext(&self) -> Option<&str> {
        match self {
            StoredEmailSecret::Plaintext(secret) => Some(secret),
            _ => None,
        }
    }

    /// The secret, when it can be read: a plaintext value as it is, a sealed one
    /// decrypted with any configured master key. `None` for anything else, including a
    /// value that is not UTF-8 (no writer produces one).
    pub fn open(&self, keys: MasterKeys<'_>, org_id: &str) -> Option<String> {
        if let Some(secret) = self.plaintext() {
            return Some(secret.to_string());
        }
        let opened = keys
            .decrypt(KeyScope::Tenant(org_id), &self.sealed_blob()?)
            .ok()?;
        String::from_utf8(opened).ok()
    }

    /// Parse one value from the JSON text of `settings -> 'email' -> <field>`, which is
    /// what the rotation walk reads ([`encrypted_values_after`]).
    pub fn from_json(bytes: &[u8]) -> Option<StoredEmailSecret> {
        serde_json::from_slice(bytes).ok()
    }

    /// The JSON text to store, the inverse of [`StoredEmailSecret::from_json`]. Fails for
    /// a plaintext value.
    pub fn to_json(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(self)
            .map_err(|e| AegisError::Internal(format!("email secret encode: {e}")))
    }
}

impl Serialize for StoredEmailSecret {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::{Error as _, SerializeStruct as _};
        match self {
            StoredEmailSecret::Sealed { v, ciphertext } => {
                let mut sealed = serializer.serialize_struct("StoredEmailSecret", 2)?;
                sealed.serialize_field("v", v)?;
                sealed.serialize_field("ciphertext", ciphertext)?;
                sealed.end()
            }
            StoredEmailSecret::Unrecognised(value) => value.serialize(serializer),
            // Fail safe (A-056): a write that would put a secret back in plaintext fails
            // loudly instead. Every writer seals plaintext before it gets here.
            StoredEmailSecret::Plaintext(_) => Err(S::Error::custom(
                "an email secret must be sealed before it is stored (audit A-056)",
            )),
        }
    }
}

impl std::fmt::Debug for StoredEmailSecret {
    /// No secret and no ciphertext ever reaches a log line through a stray `{:?}`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoredEmailSecret::Sealed { v, .. } => f
                .debug_struct("Sealed")
                .field("v", v)
                .finish_non_exhaustive(),
            StoredEmailSecret::Plaintext(_) => f.write_str("Plaintext(<redacted>)"),
            StoredEmailSecret::Unrecognised(_) => f.write_str("Unrecognised(..)"),
        }
    }
}

/// `organizations.settings -> 'email'`, exactly as stored.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct StoredEmailSettings {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    smtp_host: Option<String>,
    #[serde(default)]
    smtp_port: Option<u16>,
    #[serde(default)]
    smtp_username: Option<String>,
    #[serde(default)]
    smtp_password: Option<StoredEmailSecret>,
    #[serde(default)]
    smtp_secure: Option<String>,
    #[serde(default)]
    from_email: Option<String>,
    #[serde(default)]
    resend_api_key: Option<StoredEmailSecret>,
}

impl StoredEmailSettings {
    fn holds_plaintext(&self) -> bool {
        [&self.smtp_password, &self.resend_api_key]
            .into_iter()
            .any(|secret| matches!(secret, Some(StoredEmailSecret::Plaintext(_))))
    }

    /// The same document with every plaintext secret sealed.
    fn sealed(mut self, keys: MasterKeys<'_>, org_id: &str) -> Result<StoredEmailSettings> {
        for secret in [&mut self.smtp_password, &mut self.resend_api_key] {
            if let Some(StoredEmailSecret::Plaintext(plaintext)) = secret {
                let sealed = StoredEmailSecret::seal(keys, org_id, plaintext.as_bytes())?;
                *secret = Some(sealed);
            }
        }
        Ok(self)
    }

    /// The settings with every secret opened. One that cannot be opened reads as not
    /// configured, with a warning naming the organisation and the field, never the value:
    /// mail then falls back to the deployment's own provider instead of failing, the
    /// dashboard asks for the secret again, and the rotation tool lists the row.
    fn opened(&self, keys: MasterKeys<'_>, org_id: Uuid) -> OrgEmailSettings {
        let org = org_id.to_string();
        let open = |field: &'static str, secret: &Option<StoredEmailSecret>| {
            let opened = secret.as_ref()?.open(keys, &org);
            if opened.is_none() {
                tracing::warn!(
                    %org_id,
                    field,
                    "organisation email secret could not be decrypted; treating it as not configured"
                );
            }
            opened
        };
        OrgEmailSettings {
            provider: self.provider.clone(),
            smtp_host: self.smtp_host.clone(),
            smtp_port: self.smtp_port,
            smtp_username: self.smtp_username.clone(),
            smtp_password: open("smtp_password", &self.smtp_password),
            smtp_secure: self.smtp_secure.clone(),
            from_email: self.from_email.clone(),
            resend_api_key: open("resend_api_key", &self.resend_api_key),
        }
    }
}

/// An organisation's email-delivery settings with the secrets opened: what sending mail
/// needs, and nothing a client may ever see.
///
/// Neither `Serialize` nor `Deserialize`, on purpose (A-056): a decrypted SMTP password or
/// Resend key cannot be written into an API response or back into the database by
/// accident. The dashboard is told only whether each secret is configured.
#[derive(Clone, Default)]
pub struct OrgEmailSettings {
    pub provider: Option<String>,
    pub smtp_host: Option<String>,
    pub smtp_port: Option<u16>,
    pub smtp_username: Option<String>,
    pub smtp_password: Option<String>,
    pub smtp_secure: Option<String>,
    pub from_email: Option<String>,
    pub resend_api_key: Option<String>,
}

impl std::fmt::Debug for OrgEmailSettings {
    /// The secrets are reported as present or absent, never printed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrgEmailSettings")
            .field("provider", &self.provider)
            .field("smtp_host", &self.smtp_host)
            .field("smtp_port", &self.smtp_port)
            .field("smtp_username", &self.smtp_username)
            .field("smtp_password_set", &self.smtp_password.is_some())
            .field("smtp_secure", &self.smtp_secure)
            .field("from_email", &self.from_email)
            .field("resend_api_key_set", &self.resend_api_key.is_some())
            .finish()
    }
}

/// An organisation's email settings, secrets decrypted, or `None` when it has saved none.
///
/// A secret still in plaintext (stored before A-056) is used as it is and sealed in place
/// on the way through: a compare-and-swap against the exact document read, so a save that
/// lands in between is never overwritten. That write is best effort. If it fails the
/// settings are still returned and the next read tries again, and
/// `aegis-gateway rotate-master-key --apply` seals any that remain.
pub async fn get_org_email_settings(
    pool: &PgPool,
    keys: MasterKeys<'_>,
    org_id: Uuid,
) -> Result<Option<OrgEmailSettings>> {
    // `Option` inside the tuple: an organisation that never saved email settings has no
    // `email` key at all, which is SQL NULL here. Decoding that into a bare JSON value
    // failed, so the owner's Settings and Team pages got a 500 on the live deployment
    // (LQ-017), and with it the dashboard's first save.
    let row: Option<(Option<serde_json::Value>,)> =
        sqlx::query_as("SELECT settings->'email' FROM organizations WHERE id = $1")
            .bind(org_id)
            .fetch_optional(pool)
            .await
            .map_err(AegisError::Database)?;
    let Some(document) = row
        .and_then(|(document,)| document)
        .filter(|d| !d.is_null())
    else {
        return Ok(None);
    };

    let stored: StoredEmailSettings = serde_json::from_value(document.clone())
        .map_err(|e| AegisError::Internal(format!("failed to parse email settings: {e}")))?;
    let settings = stored.opened(keys, org_id);

    if stored.holds_plaintext() {
        if let Err(error) =
            seal_plaintext_email_settings(pool, keys, org_id, &document, stored).await
        {
            tracing::warn!(
                %org_id,
                error = %error,
                "could not seal a plaintext organisation email secret; the next read retries"
            );
        }
    }
    Ok(Some(settings))
}

/// Re-store `stored` (as read in `document`) with its plaintext secrets sealed, only while
/// the organisation still holds exactly `document`.
async fn seal_plaintext_email_settings(
    pool: &PgPool,
    keys: MasterKeys<'_>,
    org_id: Uuid,
    document: &serde_json::Value,
    stored: StoredEmailSettings,
) -> Result<()> {
    let sealed = stored.sealed(keys, &org_id.to_string())?;
    let sealed = serde_json::to_value(&sealed)
        .map_err(|e| AegisError::Internal(format!("email settings encode: {e}")))?;
    sqlx::query(
        "UPDATE organizations
         SET settings = jsonb_set(settings, '{email}', $3::jsonb, true), updated_at = NOW()
         WHERE id = $1 AND settings->'email' = $2::jsonb",
    )
    .bind(org_id)
    .bind(document)
    .bind(sealed)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(AegisError::Database)
}

/// Save an organisation's email settings, every secret sealed under its HKDF tenant key.
///
/// `smtp_password` and `resend_api_key` replace the stored secret when `Some`. When `None`
/// they keep whatever is stored exactly as it is, because the dashboard is never sent a
/// secret and so has none to send back. The one exception is a plaintext value left by a
/// pre-A-056 gateway, which is sealed on the way through. Nothing in this function can
/// store a secret in plaintext ([`StoredEmailSecret`]'s `Serialize` refuses).
///
/// The read and the write share one transaction with the row locked, so two saves cannot
/// interleave and drop a secret the other has just set.
pub async fn save_org_email_settings(
    pool: &PgPool,
    keys: MasterKeys<'_>,
    org_id: Uuid,
    settings: &OrgEmailSettings,
) -> Result<()> {
    let org = org_id.to_string();
    let mut tx = pool.begin().await.map_err(AegisError::Database)?;

    let row: Option<(Option<serde_json::Value>,)> =
        sqlx::query_as("SELECT settings->'email' FROM organizations WHERE id = $1 FOR UPDATE")
            .bind(org_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AegisError::Database)?;
    let Some((existing,)) = row else {
        return Err(AegisError::NotFound("organisation not found".into()));
    };
    // A document this build cannot parse is replaced rather than blocking every save: the
    // admin is setting the values explicitly.
    let existing: StoredEmailSettings = match existing.filter(|d| !d.is_null()) {
        Some(document) => serde_json::from_value(document).unwrap_or_else(|error| {
            tracing::warn!(%org_id, error = %error, "replacing unparseable email settings");
            StoredEmailSettings::default()
        }),
        None => StoredEmailSettings::default(),
    };

    let merge = |replacement: &Option<String>, current: Option<StoredEmailSecret>| match replacement
    {
        Some(secret) => StoredEmailSecret::seal(keys, &org, secret.as_bytes()).map(Some),
        None => Ok(current),
    };
    let stored = StoredEmailSettings {
        provider: settings.provider.clone(),
        smtp_host: settings.smtp_host.clone(),
        smtp_port: settings.smtp_port,
        smtp_username: settings.smtp_username.clone(),
        smtp_password: merge(&settings.smtp_password, existing.smtp_password)?,
        smtp_secure: settings.smtp_secure.clone(),
        from_email: settings.from_email.clone(),
        resend_api_key: merge(&settings.resend_api_key, existing.resend_api_key)?,
    }
    .sealed(keys, &org)?;
    let document = serde_json::to_value(&stored)
        .map_err(|e| AegisError::Internal(format!("email settings encode: {e}")))?;

    sqlx::query(
        "UPDATE organizations
         SET settings = jsonb_set(COALESCE(settings, '{}'::jsonb), '{email}', $1::jsonb, true),
             updated_at = NOW()
         WHERE id = $2",
    )
    .bind(document)
    .bind(org_id)
    .execute(&mut *tx)
    .await
    .map_err(AegisError::Database)?;

    tx.commit().await.map_err(AegisError::Database)
}

/// Every organisation id, nothing else.
///
/// For maintenance jobs that iterate tenants (the semantic-cache purge). Ids only: the
/// nightly window has no use for org data, and a lighter query keeps it cheap at any
/// tenant count.
pub async fn list_org_ids(pool: &PgPool) -> Result<Vec<Uuid>> {
    sqlx::query_scalar("SELECT id FROM organizations ORDER BY id")
        .fetch_all(pool)
        .await
        .map_err(AegisError::Database)
}

/// Every organisation a user belongs to.
pub async fn list_orgs_for_user(pool: &PgPool, user_id: Uuid) -> Result<Vec<Organization>> {
    sqlx::query_as::<_, Organization>(
        "SELECT o.id, o.name, o.slug, o.plan, o.savings_share_bp, o.billing_email,
                o.zero_retention, o.content_capture, o.region, o.stripe_customer_id, o.created_at
         FROM organizations o
         JOIN org_memberships m ON m.org_id = o.id
         WHERE m.user_id = $1
         ORDER BY o.created_at",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// A user's role in an organisation, if they are a member.
pub async fn role_in_org(pool: &PgPool, org_id: Uuid, user_id: Uuid) -> Result<Option<String>> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT role FROM org_memberships WHERE org_id = $1 AND user_id = $2")
            .bind(org_id)
            .bind(user_id)
            .fetch_optional(pool)
            .await
            .map_err(AegisError::Database)?;
    Ok(row.map(|(role,)| role))
}

/// A user's role within one team ("project"), if they are a member of it at all.
///
/// Distinct from [`role_in_org`]: an org-wide role governs the organisation; this governs
/// exactly one team, and answers "may this person manage this team's keys and budget
/// without full org admin" — `Some("lead")` — versus "member of the team, no more."
pub async fn role_in_team(pool: &PgPool, team_id: Uuid, user_id: Uuid) -> Result<Option<String>> {
    let row: Option<(String,)> =
        sqlx::query_as("SELECT role FROM team_memberships WHERE team_id = $1 AND user_id = $2")
            .bind(team_id)
            .bind(user_id)
            .fetch_optional(pool)
            .await
            .map_err(AegisError::Database)?;
    Ok(row.map(|(role,)| role))
}

/// True when a team belongs to the given organisation.
///
/// The guard every project-scoped handler runs before trusting a `team_id` path
/// parameter: without it, a valid session in org A could probe or act on org B's team by
/// id, since a bare team lookup carries no tenant boundary of its own.
pub async fn team_belongs_to_org(pool: &PgPool, team_id: Uuid, org_id: Uuid) -> Result<bool> {
    let row: Option<(Uuid,)> = sqlx::query_as("SELECT id FROM teams WHERE id = $1 AND org_id = $2")
        .bind(team_id)
        .bind(org_id)
        .fetch_optional(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(row.is_some())
}

/// Update organisation settings.
#[allow(clippy::too_many_arguments)]
pub async fn update_org_settings(
    pool: &PgPool,
    org_id: Uuid,
    name: Option<&str>,
    billing_email: Option<&str>,
    zero_retention: Option<bool>,
    content_capture: Option<bool>,
    default_routing_mode: Option<&str>,
    default_rate_limit_per_minute: Option<i32>,
    default_key_budget_mc: Option<i64>,
) -> Result<Organization> {
    sqlx::query_as::<_, Organization>(
        "UPDATE organizations SET
            name = COALESCE($2, name),
            billing_email = COALESCE($3, billing_email),
            zero_retention = COALESCE($4, zero_retention),
            -- Zero retention wins: enabling it must force capture off in the same
            -- statement, or the CHECK constraint would reject an otherwise valid update.
            content_capture = CASE
                WHEN COALESCE($4, zero_retention) THEN false
                ELSE COALESCE($5, content_capture)
            END,
            default_routing_mode = COALESCE($6, default_routing_mode),
            default_rate_limit_per_minute = COALESCE($7, default_rate_limit_per_minute),
            default_key_budget_mc = COALESCE($8, default_key_budget_mc),
            updated_at = NOW()
         WHERE id = $1
         RETURNING id, name, slug, plan, savings_share_bp, billing_email, zero_retention,
                   content_capture, region, stripe_customer_id, created_at,
                   default_routing_mode, default_rate_limit_per_minute, default_key_budget_mc,
                   allow_key_reveal",
    )
    .bind(org_id)
    .bind(name)
    .bind(billing_email)
    .bind(zero_retention)
    .bind(content_capture)
    .bind(default_routing_mode)
    .bind(default_rate_limit_per_minute)
    .bind(default_key_budget_mc)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)
}

/// Change an organisation's plan and savings-share rate together.
pub async fn update_org_plan(
    pool: &PgPool,
    org_id: Uuid,
    plan: &str,
    savings_share_bp: i32,
) -> Result<()> {
    sqlx::query(
        "UPDATE organizations SET plan = $2, savings_share_bp = $3, updated_at = NOW()
         WHERE id = $1",
    )
    .bind(org_id)
    .bind(plan)
    .bind(savings_share_bp)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(AegisError::Database)
}

/// Record the Stripe customer created for this organisation, the first time it checks out.
/// A no-op on every later checkout for the same org — `checkout_or_create_stripe_customer`
/// checks first, so this only ever runs once per organisation.
pub async fn set_stripe_customer_id(
    pool: &PgPool,
    org_id: Uuid,
    stripe_customer_id: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE organizations SET stripe_customer_id = $2, updated_at = NOW() WHERE id = $1",
    )
    .bind(org_id)
    .bind(stripe_customer_id)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(AegisError::Database)
}

/// Find the organisation a Stripe customer id belongs to.
///
/// The webhook handler prefers `WebhookEvent::org_reference()` (the `client_reference_id`/
/// `metadata.aegis_org_id` set at checkout) — this is the fallback for the rarer event that
/// carries a customer id but not the metadata, so a webhook is never silently dropped just
/// because one of the two paths back to an organisation happened to be absent.
pub async fn find_org_by_stripe_customer_id(
    pool: &PgPool,
    stripe_customer_id: &str,
) -> Result<Option<Organization>> {
    sqlx::query_as::<_, Organization>(
        "SELECT id, name, slug, plan, savings_share_bp, billing_email, zero_retention,
                content_capture, region, stripe_customer_id, created_at, default_routing_mode,
                default_rate_limit_per_minute, default_key_budget_mc
         FROM organizations WHERE stripe_customer_id = $1",
    )
    .bind(stripe_customer_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// List members of an organisation.
pub async fn list_members(pool: &PgPool, org_id: Uuid) -> Result<Vec<Member>> {
    sqlx::query_as::<_, Member>(
        "SELECT m.user_id, u.email, u.name, m.role, m.joined_at
         FROM org_memberships m
         JOIN users u ON u.id = m.user_id
         WHERE m.org_id = $1
         ORDER BY m.joined_at",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Add a member.
pub async fn add_member(
    pool: &PgPool,
    org_id: Uuid,
    user_id: Uuid,
    role: &str,
    invited_by: Option<Uuid>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO org_memberships (org_id, user_id, role, invited_by)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (org_id, user_id) DO UPDATE SET role = EXCLUDED.role",
    )
    .bind(org_id)
    .bind(user_id)
    .bind(role)
    .bind(invited_by)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(AegisError::Database)
}

/// Remove a member.
///
/// Refuses to remove the last owner: an organisation with no owner cannot be
/// administered, and recovering one is a manual database operation.
pub async fn remove_member(pool: &PgPool, org_id: Uuid, user_id: Uuid) -> Result<bool> {
    let mut tx = pool.begin().await.map_err(AegisError::Database)?;

    let owners: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM org_memberships WHERE org_id = $1 AND role = 'owner'")
            .bind(org_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AegisError::Database)?;

    let target_role: Option<(String,)> =
        sqlx::query_as("SELECT role FROM org_memberships WHERE org_id = $1 AND user_id = $2")
            .bind(org_id)
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AegisError::Database)?;

    if let Some((role,)) = &target_role {
        if role == "owner" && owners.0 <= 1 {
            return Err(AegisError::BadRequest(
                "cannot remove the last owner of an organisation".into(),
            ));
        }
    }

    let result = sqlx::query("DELETE FROM org_memberships WHERE org_id = $1 AND user_id = $2")
        .bind(org_id)
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .map_err(AegisError::Database)?;

    tx.commit().await.map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

// ---------------------------------------------------------------------------
// API keys
// ---------------------------------------------------------------------------

/// Create an API key. The plaintext is never passed in or stored — only its hash.
///
/// `encrypted_key` is the one exception, and only for an organisation that allows key
/// reveal (audit A-008): a copy the caller has already encrypted under the organisation's
/// HKDF-derived key, recorded as [`KeyCopyScheme::Tenant`]. `None` stores no copy at all.
///
/// The copy is kept only if the organisation *still* allows reveal when the row is
/// written, not merely when the caller looked. The handler reads the setting first (to
/// know whether to encrypt at all), so without this an owner turning reveal off between
/// that read and this insert would purge every copy, and then this one would land after
/// the purge and survive — "off" would no longer mean nothing recoverable is kept. Reading
/// the setting here `FOR SHARE` queues the insert behind [`set_allow_key_reveal`]'s
/// row lock: it either commits before the purge (which then removes it) or re-reads the
/// committed `false` and stores no copy. A caller that reports whether a copy was kept
/// (the warning, the audit line) therefore reads it from the returned row, never from what
/// it passed in.
///
/// Takes any executor, so the insert can also run inside a caller's transaction.
#[allow(clippy::too_many_arguments)]
pub async fn create_api_key<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    org_id: Uuid,
    created_by: Option<Uuid>,
    name: &str,
    key_prefix: &str,
    key_hash: &str,
    team_id: Option<Uuid>,
    rate_limit_per_minute: i32,
    monthly_budget_mc: Option<i64>,
    allowed_models: Option<serde_json::Value>,
    expires_at: Option<DateTime<Utc>>,
    assigned_to_user_id: Option<Uuid>,
    encrypted_key: Option<&[u8]>,
) -> Result<ApiKey> {
    sqlx::query_as::<_, ApiKey>(
        "INSERT INTO api_keys
            (org_id, team_id, created_by, name, key_prefix, key_hash,
             rate_limit_per_minute, monthly_budget_mc, allowed_models, expires_at,
             assigned_to_user_id, encrypted_key, encrypted_key_version)
         SELECT o.id, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11,
                CASE WHEN o.allow_key_reveal THEN $12 END,
                CASE WHEN o.allow_key_reveal THEN $13 END
         FROM organizations o
         WHERE o.id = $1
         FOR SHARE OF o
         RETURNING id, org_id, team_id, assigned_to_user_id, name, key_prefix, key_hash,
                   rate_limit_per_minute, monthly_budget_mc, allowed_models, last_used_at,
                   expires_at, revoked_at, created_at, default_routing_mode, encrypted_key,
                   (encrypted_key IS NOT NULL) AS can_reveal",
    )
    .bind(org_id)
    .bind(team_id)
    .bind(created_by)
    .bind(name)
    .bind(key_prefix)
    .bind(key_hash)
    .bind(rate_limit_per_minute)
    .bind(monthly_budget_mc)
    .bind(allowed_models)
    .bind(expires_at)
    .bind(assigned_to_user_id)
    .bind(encrypted_key)
    // Bound explicitly, NULL without a copy: the column's default (1, legacy) exists only
    // for gateways still running pre-0025 code during a rolling deploy.
    .bind(encrypted_key.map(|_| KeyCopyScheme::Tenant.as_i16()))
    .fetch_one(executor)
    .await
    .map_err(AegisError::Database)
}

/// How `api_keys.encrypted_key` was produced — `api_keys.encrypted_key_version`
/// (migration 0025, audit A-008).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyCopyScheme {
    /// AES-256-GCM under the global master key: every copy migration 0018 wrote.
    LegacyGlobal,
    /// AES-256-GCM under `crypto::derive_tenant_key(master key, org_id)`.
    Tenant,
}

impl KeyCopyScheme {
    /// The stored value.
    pub fn as_i16(self) -> i16 {
        match self {
            KeyCopyScheme::LegacyGlobal => 1,
            KeyCopyScheme::Tenant => 2,
        }
    }

    /// `None` for anything this build does not know how to read.
    pub fn from_i16(value: i16) -> Option<KeyCopyScheme> {
        match value {
            1 => Some(KeyCopyScheme::LegacyGlobal),
            2 => Some(KeyCopyScheme::Tenant),
            _ => None,
        }
    }
}

/// The stored, encrypted copy of one API key.
#[derive(Debug, Clone, FromRow)]
pub struct ApiKeyCopy {
    pub ciphertext: Vec<u8>,
    /// Raw `encrypted_key_version`; see [`KeyCopyScheme::from_i16`].
    pub scheme: Option<i16>,
}

/// Fetch a key's stored copy **within an organisation**, if it has one.
///
/// Separate from [`find_api_key`] on purpose: only the reveal handler ever needs the
/// ciphertext together with its scheme, so nothing else can decrypt by accident.
pub async fn get_api_key_copy(
    pool: &PgPool,
    org_id: Uuid,
    key_id: Uuid,
) -> Result<Option<ApiKeyCopy>> {
    sqlx::query_as::<_, ApiKeyCopy>(
        "SELECT encrypted_key AS ciphertext, encrypted_key_version AS scheme
         FROM api_keys
         WHERE id = $1 AND org_id = $2 AND encrypted_key IS NOT NULL",
    )
    .bind(key_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Whether an organisation keeps reversible copies of its API keys (audit A-008).
///
/// `false` for an organisation that does not exist: the safe answer, and the one every
/// caller wants.
pub async fn key_reveal_allowed(pool: &PgPool, org_id: Uuid) -> Result<bool> {
    let row: Option<(bool,)> =
        sqlx::query_as("SELECT allow_key_reveal FROM organizations WHERE id = $1")
            .bind(org_id)
            .fetch_optional(pool)
            .await
            .map_err(AegisError::Database)?;
    Ok(row.is_some_and(|(allowed,)| allowed))
}

/// How many of an organisation's keys still have a stored copy — what turning reveal off
/// would delete.
pub async fn count_api_key_copies(pool: &PgPool, org_id: Uuid) -> Result<i64> {
    let row: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM api_keys WHERE org_id = $1 AND encrypted_key IS NOT NULL",
    )
    .bind(org_id)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(row.0)
}

/// Turn key reveal on or off for an organisation (audit A-008).
///
/// Turning it off also deletes every stored copy the organisation has, legacy ones
/// included, in the same transaction, and returns how many: "off" has to mean nothing
/// recoverable is kept, not merely that the button is hidden. That is irreversible by
/// design — the plaintext exists nowhere else, so turning reveal back on only affects keys
/// created afterwards. Turning it on deletes nothing and returns 0.
///
/// The organisation row is updated *before* the purge on purpose: its row lock, held to
/// commit, is what [`create_api_key`] queues behind, so no key minted concurrently can slip
/// a copy in after the purge has run.
///
/// The change is audited in the same transaction (`org.key_reveal_enabled` /
/// `org.key_reveal_disabled`, by `actor`), not afterwards on a best-effort basis: if the
/// audit row cannot be written, the setting does not change. Turning reveal on decides
/// whether any key in the organisation can be read back, so it must never go unrecorded.
pub async fn set_allow_key_reveal(
    pool: &PgPool,
    org_id: Uuid,
    allow: bool,
    actor: Option<Uuid>,
) -> Result<u64> {
    let mut tx = pool.begin().await.map_err(AegisError::Database)?;

    sqlx::query("UPDATE organizations SET allow_key_reveal = $2, updated_at = NOW() WHERE id = $1")
        .bind(org_id)
        .bind(allow)
        .execute(&mut *tx)
        .await
        .map_err(AegisError::Database)?;

    let purged = if allow {
        0
    } else {
        sqlx::query(
            "UPDATE api_keys SET encrypted_key = NULL, encrypted_key_version = NULL
             WHERE org_id = $1 AND encrypted_key IS NOT NULL",
        )
        .bind(org_id)
        .execute(&mut *tx)
        .await
        .map_err(AegisError::Database)?
        .rows_affected()
    };

    write_audit_log(
        &mut *tx,
        org_id,
        actor,
        if allow {
            "org.key_reveal_enabled"
        } else {
            "org.key_reveal_disabled"
        },
        "organization",
        Some(org_id),
        Some(serde_json::json!({
            "allow_key_reveal": allow,
            "purged_key_copies": purged,
        })),
    )
    .await?;

    tx.commit().await.map_err(AegisError::Database)?;
    Ok(purged)
}

/// Resolve a key hash to everything the hot path needs, in one round trip.
///
/// Only ever reached on a cache miss; the result is cached in Redis for 60 seconds.
pub async fn resolve_key(pool: &PgPool, key_hash: &str) -> Result<Option<KeyContext>> {
    // LEFT JOIN teams/users, not JOIN: a key can be org-wide (`team_id IS NULL`) or shared
    // (`assigned_to_user_id IS NULL`), and both are legitimate, common cases that must not
    // make the key itself unresolvable.
    sqlx::query_as::<_, KeyContext>(
        "SELECT k.id AS api_key_id, k.org_id, k.team_id, k.assigned_to_user_id,
                k.rate_limit_per_minute,
                k.monthly_budget_mc, k.allowed_models,
                o.plan, o.savings_share_bp, o.zero_retention, o.region AS org_region,
                t.name AS team_name, u.email AS user_email,
                k.default_routing_mode AS key_default_routing_mode,
                t.default_routing_mode AS team_default_routing_mode,
                o.default_routing_mode AS org_default_routing_mode
         FROM api_keys k
         JOIN organizations o ON o.id = k.org_id
         LEFT JOIN teams t ON t.id = k.team_id
         LEFT JOIN users u ON u.id = k.assigned_to_user_id
         WHERE k.key_hash = $1
           AND k.revoked_at IS NULL
           AND (k.expires_at IS NULL OR k.expires_at > NOW())",
    )
    .bind(key_hash)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// List an organisation's keys.
pub async fn list_api_keys(pool: &PgPool, org_id: Uuid) -> Result<Vec<ApiKey>> {
    sqlx::query_as::<_, ApiKey>(
        "SELECT id, org_id, team_id, assigned_to_user_id, name, key_prefix, key_hash,
                rate_limit_per_minute, monthly_budget_mc, allowed_models, last_used_at,
                expires_at, revoked_at, created_at, default_routing_mode, encrypted_key,
                (encrypted_key IS NOT NULL) AS can_reveal
         FROM api_keys WHERE org_id = $1 ORDER BY created_at DESC",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// List only the keys issued to one person.
///
/// The list an ordinary member is entitled to see. Before per-person assignment existed
/// every reader saw every key in the organisation, which was defensible when a key
/// belonged only to an org — and stops being defensible the moment keys are issued to
/// named individuals, because "whose key is this and what is its budget" becomes personal
/// information about a colleague.
///
/// Shared (unassigned) keys are excluded too, deliberately: commit `7e56b24` ("member key
/// isolation") narrowed this from own + created + team + shared keys to own keys only, on
/// least privilege. Owners and admins see every key through [`list_api_keys`] (audit
/// A-043).
pub async fn list_api_keys_for_member(
    pool: &PgPool,
    org_id: Uuid,
    user_id: Uuid,
) -> Result<Vec<ApiKey>> {
    sqlx::query_as::<_, ApiKey>(
        "SELECT id, org_id, team_id, assigned_to_user_id, name, key_prefix, key_hash,
                rate_limit_per_minute, monthly_budget_mc, allowed_models, last_used_at,
                expires_at, revoked_at, created_at, default_routing_mode, encrypted_key,
                (encrypted_key IS NOT NULL AND assigned_to_user_id = $2) AS can_reveal
         FROM api_keys
         WHERE org_id = $1
           AND assigned_to_user_id = $2
         ORDER BY created_at DESC",
    )
    .bind(org_id)
    .bind(user_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Fetch one key **within an organisation**.
///
/// Note the two-part predicate: passing another org's key id returns `None`, not the key.
pub async fn find_api_key(pool: &PgPool, org_id: Uuid, key_id: Uuid) -> Result<Option<ApiKey>> {
    sqlx::query_as::<_, ApiKey>(
        "SELECT id, org_id, team_id, assigned_to_user_id, name, key_prefix, key_hash,
                rate_limit_per_minute, monthly_budget_mc, allowed_models, last_used_at,
                expires_at, revoked_at, created_at, default_routing_mode, encrypted_key,
                (encrypted_key IS NOT NULL) AS can_reveal
         FROM api_keys WHERE id = $1 AND org_id = $2",
    )
    .bind(key_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Update mutable key settings.
#[allow(clippy::too_many_arguments)]
/// Update a key's mutable fields.
///
/// `clear_allowed_models` bypasses the ordinary `COALESCE`-based partial update for that one
/// column: when true, `allowed_models` is set to SQL `NULL` (unrestricted) regardless of
/// what `allowed_models` itself carries. This is deliberately a separate `CASE`, not folded
/// into the `COALESCE`, because `COALESCE($6, allowed_models)` alone has no way to express
/// "set this nullable column back to NULL" — a bound SQL `NULL` for `$6` already means
/// "field omitted, leave the column alone" for every other field on this row, and reusing
/// that same signal for "clear" would make omission and clearing indistinguishable.
pub async fn update_api_key(
    pool: &PgPool,
    org_id: Uuid,
    key_id: Uuid,
    name: Option<&str>,
    rate_limit_per_minute: Option<i32>,
    monthly_budget_mc: Option<i64>,
    allowed_models: Option<serde_json::Value>,
    clear_allowed_models: bool,
    default_routing_mode: Option<&str>,
) -> Result<Option<ApiKey>> {
    sqlx::query_as::<_, ApiKey>(
        "UPDATE api_keys SET
            name = COALESCE($3, name),
            rate_limit_per_minute = COALESCE($4, rate_limit_per_minute),
            monthly_budget_mc = COALESCE($5, monthly_budget_mc),
            allowed_models = CASE WHEN $8 THEN NULL ELSE COALESCE($6, allowed_models) END,
            default_routing_mode = COALESCE($7, default_routing_mode)
         WHERE id = $1 AND org_id = $2
         RETURNING id, org_id, team_id, assigned_to_user_id, name, key_prefix, key_hash,
                   rate_limit_per_minute, monthly_budget_mc, allowed_models, last_used_at,
                   expires_at, revoked_at, created_at, default_routing_mode, encrypted_key,
                   (encrypted_key IS NOT NULL) AS can_reveal",
    )
    .bind(key_id)
    .bind(org_id)
    .bind(name)
    .bind(rate_limit_per_minute)
    .bind(monthly_budget_mc)
    .bind(allowed_models)
    .bind(default_routing_mode)
    .bind(clear_allowed_models)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Revoke a key.
///
/// A soft revoke: the row stays so usage records keep referring to something real, and so
/// an audit can show when the key stopped working.
pub async fn revoke_api_key(pool: &PgPool, org_id: Uuid, key_id: Uuid) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE api_keys SET revoked_at = NOW()
         WHERE id = $1 AND org_id = $2 AND revoked_at IS NULL",
    )
    .bind(key_id)
    .bind(org_id)
    .execute(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// Permanently delete an API key row from the database.
pub async fn delete_api_key(pool: &PgPool, org_id: Uuid, key_id: Uuid) -> Result<bool> {
    let result = sqlx::query("DELETE FROM api_keys WHERE id = $1 AND org_id = $2")
        .bind(key_id)
        .bind(org_id)
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// Record that a key was used. Best-effort and off the hot path.
pub async fn touch_api_key(pool: &PgPool, key_id: Uuid) -> Result<()> {
    sqlx::query("UPDATE api_keys SET last_used_at = NOW() WHERE id = $1")
        .bind(key_id)
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(AegisError::Database)
}

/// Create a member request for an API key.
#[allow(clippy::too_many_arguments)]
pub async fn create_key_request(
    pool: &PgPool,
    org_id: Uuid,
    user_id: Uuid,
    team_id: Option<Uuid>,
    name: &str,
    reason: Option<&str>,
    monthly_budget_mc: Option<i64>,
    api_key_id: Option<Uuid>,
) -> Result<KeyRequest> {
    sqlx::query_as::<_, KeyRequest>(
        "INSERT INTO key_requests
            (org_id, user_id, team_id, name, reason, monthly_budget_mc, api_key_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING id, org_id, user_id, team_id, name, reason, monthly_budget_mc,
                   status, api_key_id, reviewed_by, reviewed_at, rejection_reason, created_at,
                   NULL::TEXT AS requester_email, NULL::TEXT AS team_name",
    )
    .bind(org_id)
    .bind(user_id)
    .bind(team_id)
    .bind(name)
    .bind(reason)
    .bind(monthly_budget_mc)
    .bind(api_key_id)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)
}

/// List key requests for an organisation.
/// If `user_id` is provided, filters to requests made by that user.
pub async fn list_key_requests(
    pool: &PgPool,
    org_id: Uuid,
    user_id: Option<Uuid>,
) -> Result<Vec<KeyRequest>> {
    let query = match user_id {
        Some(_) => {
            "SELECT kr.id, kr.org_id, kr.user_id, kr.team_id, kr.name, kr.reason,
                    kr.monthly_budget_mc, kr.status, kr.api_key_id, kr.reviewed_by,
                    kr.reviewed_at, kr.rejection_reason, kr.created_at,
                    u.email AS requester_email, t.name AS team_name
             FROM key_requests kr
             LEFT JOIN users u ON u.id = kr.user_id
             LEFT JOIN teams t ON t.id = kr.team_id
             WHERE kr.org_id = $1 AND kr.user_id = $2
             ORDER BY kr.created_at DESC"
        }
        None => {
            "SELECT kr.id, kr.org_id, kr.user_id, kr.team_id, kr.name, kr.reason,
                    kr.monthly_budget_mc, kr.status, kr.api_key_id, kr.reviewed_by,
                    kr.reviewed_at, kr.rejection_reason, kr.created_at,
                    u.email AS requester_email, t.name AS team_name
             FROM key_requests kr
             LEFT JOIN users u ON u.id = kr.user_id
             LEFT JOIN teams t ON t.id = kr.team_id
             WHERE kr.org_id = $1
             ORDER BY kr.created_at DESC"
        }
    };

    let mut q = sqlx::query_as::<_, KeyRequest>(query).bind(org_id);
    if let Some(uid) = user_id {
        q = q.bind(uid);
    }
    q.fetch_all(pool).await.map_err(AegisError::Database)
}

/// Fetch a key request by ID within an org.
pub async fn find_key_request(
    pool: &PgPool,
    org_id: Uuid,
    request_id: Uuid,
) -> Result<Option<KeyRequest>> {
    sqlx::query_as::<_, KeyRequest>(
        "SELECT kr.id, kr.org_id, kr.user_id, kr.team_id, kr.name, kr.reason,
                kr.monthly_budget_mc, kr.status, kr.api_key_id, kr.reviewed_by,
                kr.reviewed_at, kr.rejection_reason, kr.created_at,
                u.email AS requester_email, t.name AS team_name
         FROM key_requests kr
         LEFT JOIN users u ON u.id = kr.user_id
         LEFT JOIN teams t ON t.id = kr.team_id
         WHERE kr.id = $1 AND kr.org_id = $2",
    )
    .bind(request_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Update key request status upon approval or rejection.
pub async fn update_key_request_status(
    pool: &PgPool,
    org_id: Uuid,
    request_id: Uuid,
    status: &str,
    api_key_id: Option<Uuid>,
    reviewed_by: Option<Uuid>,
    rejection_reason: Option<&str>,
) -> Result<Option<KeyRequest>> {
    sqlx::query_as::<_, KeyRequest>(
        "UPDATE key_requests SET
            status = $3,
            api_key_id = COALESCE($4, api_key_id),
            reviewed_by = $5,
            reviewed_at = NOW(),
            rejection_reason = $6
         WHERE id = $1 AND org_id = $2
         RETURNING id, org_id, user_id, team_id, name, reason, monthly_budget_mc,
                   status, api_key_id, reviewed_by, reviewed_at, rejection_reason, created_at,
                   NULL::TEXT AS requester_email, NULL::TEXT AS team_name",
    )
    .bind(request_id)
    .bind(org_id)
    .bind(status)
    .bind(api_key_id)
    .bind(reviewed_by)
    .bind(rejection_reason)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

// ---------------------------------------------------------------------------
// Provider credentials
// ---------------------------------------------------------------------------

/// Store an encrypted BYOK credential.
#[allow(clippy::too_many_arguments)]
pub async fn create_credential(
    pool: &PgPool,
    org_id: Uuid,
    provider: &str,
    encrypted_key: &[u8],
    key_hint: Option<&str>,
    base_url: Option<&str>,
    label: Option<&str>,
    is_default: bool,
) -> Result<ProviderCredential> {
    let mut tx = pool.begin().await.map_err(AegisError::Database)?;

    if is_default {
        // A partial unique index enforces one default per provider; clear the old one
        // first so setting a new default is not a constraint violation.
        sqlx::query(
            "UPDATE provider_credentials SET is_default = false
             WHERE org_id = $1 AND provider = $2 AND is_default",
        )
        .bind(org_id)
        .bind(provider)
        .execute(&mut *tx)
        .await
        .map_err(AegisError::Database)?;
    }

    let credential = sqlx::query_as::<_, ProviderCredential>(
        "INSERT INTO provider_credentials
            (org_id, provider, encrypted_key, key_hint, base_url, label, is_default)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING id, org_id, provider, encrypted_key, key_hint, base_url, label,
                   is_default, last_tested_at, last_test_ok, created_at",
    )
    .bind(org_id)
    .bind(provider)
    .bind(encrypted_key)
    .bind(key_hint)
    .bind(base_url)
    .bind(label)
    .bind(is_default)
    .fetch_one(&mut *tx)
    .await
    .map_err(AegisError::Database)?;

    // A provider listing speaks for the key it came from; a new key may reach other models
    // (engine::reachability). The next credential test records the new key's listing.
    sqlx::query("DELETE FROM provider_model_discovery WHERE org_id = $1 AND provider = $2")
        .bind(org_id)
        .bind(provider)
        .execute(&mut *tx)
        .await
        .map_err(AegisError::Database)?;

    tx.commit().await.map_err(AegisError::Database)?;
    Ok(credential)
}

/// List an organisation's credentials. Ciphertext is present but never serialized.
///
/// Oldest first within a provider, `id` breaking a tie: dispatch spends the first
/// (`openai_compat::dispatch_credential`), and the provider-health sweep and
/// [`refresh_dispatch_key_listing`] must agree with it on which key that is.
pub async fn list_credentials(pool: &PgPool, org_id: Uuid) -> Result<Vec<ProviderCredential>> {
    sqlx::query_as::<_, ProviderCredential>(
        "SELECT id, org_id, provider, encrypted_key, key_hint, base_url, label,
                is_default, last_tested_at, last_test_ok, created_at
         FROM provider_credentials WHERE org_id = $1 ORDER BY provider, created_at, id",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// The default credential for a provider within an organisation (else its oldest).
///
/// The semantic cache's embedder spends this when the deployment has no pooled key for the
/// provider (`cache::embed`, audit A-004). The unscoped query it replaced picked the first
/// credential for the provider across every tenant, so one organisation's prompts were
/// embedded on another's key. Every row here is an org-level credential — there are no
/// per-user provider keys — and a credential is revoked by deleting its row.
pub async fn find_default_credential(
    pool: &PgPool,
    org_id: Uuid,
    provider: &str,
) -> Result<Option<ProviderCredential>> {
    sqlx::query_as::<_, ProviderCredential>(
        "SELECT id, org_id, provider, encrypted_key, key_hint, base_url, label,
                is_default, last_tested_at, last_test_ok, created_at
         FROM provider_credentials
         WHERE org_id = $1 AND provider = $2
         ORDER BY is_default DESC, created_at
         LIMIT 1",
    )
    .bind(org_id)
    .bind(provider)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Fetch one credential within an organisation.
pub async fn find_credential(
    pool: &PgPool,
    org_id: Uuid,
    credential_id: Uuid,
) -> Result<Option<ProviderCredential>> {
    sqlx::query_as::<_, ProviderCredential>(
        "SELECT id, org_id, provider, encrypted_key, key_hint, base_url, label,
                is_default, last_tested_at, last_test_ok, created_at
         FROM provider_credentials WHERE id = $1 AND org_id = $2",
    )
    .bind(credential_id)
    .bind(org_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Delete a credential, and the provider listing recorded for its provider: the listing
/// spoke for a key that is gone (engine::reachability).
pub async fn delete_credential(pool: &PgPool, org_id: Uuid, credential_id: Uuid) -> Result<bool> {
    let mut tx = pool.begin().await.map_err(AegisError::Database)?;
    let provider: Option<String> = sqlx::query_scalar(
        "DELETE FROM provider_credentials WHERE id = $1 AND org_id = $2 RETURNING provider",
    )
    .bind(credential_id)
    .bind(org_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AegisError::Database)?;
    if let Some(provider) = &provider {
        sqlx::query("DELETE FROM provider_model_discovery WHERE org_id = $1 AND provider = $2")
            .bind(org_id)
            .bind(provider)
            .execute(&mut *tx)
            .await
            .map_err(AegisError::Database)?;
    }
    tx.commit().await.map_err(AegisError::Database)?;
    Ok(provider.is_some())
}

/// Every provider credential in the system, for the periodic health sweep.
///
/// **The one query in this file that is deliberately not org-scoped.** The rule in
/// `CLAUDE.md` exists to stop a *request handler* reading across tenants; a platform
/// background worker that has to check every tenant's credentials cannot be org-scoped by
/// definition, the same exception `list_budget_alert_rules` already relies on. Nothing
/// derived from this ever reaches a customer response — the sweep writes each result back
/// against that credential's own row, and the read path
/// ([`provider_health_summary`]) *is* org-scoped.
///
/// In [`list_credentials`]'s order within each organisation, so the first row for an
/// (organisation, provider) is the key dispatch spends, whose listing the sweep refreshes.
pub async fn list_credentials_for_health_sweep(pool: &PgPool) -> Result<Vec<ProviderCredential>> {
    sqlx::query_as::<_, ProviderCredential>(
        "SELECT id, org_id, provider, encrypted_key, key_hint, base_url, label,
                is_default, last_tested_at, last_test_ok, created_at
         FROM provider_credentials
         ORDER BY org_id, provider, created_at, id",
    )
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// One provider's reachability, as the dashboard's system check displays it.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ProviderHealthRow {
    pub provider: String,
    /// Credentials configured for this provider in this organisation.
    pub credentials: i64,
    /// Of those, how many the last sweep could reach.
    pub reachable: i64,
    /// How many failed their last check — a wrong key, a revoked key, or an outage.
    pub unreachable: i64,
    /// How many have never been checked at all. Distinct from "unreachable": an unchecked
    /// credential is unknown, not broken, and the UI must not colour it red.
    pub unchecked: i64,
    /// The most recent check across this provider's credentials, if any.
    pub last_checked_at: Option<DateTime<Utc>>,
}

/// One organisation's provider reachability, one row per provider.
pub async fn provider_health_summary(
    pool: &PgPool,
    org_id: Uuid,
) -> Result<Vec<ProviderHealthRow>> {
    sqlx::query_as::<_, ProviderHealthRow>(
        "SELECT provider,
                COUNT(*)::BIGINT AS credentials,
                COALESCE(SUM(CASE WHEN last_test_ok THEN 1 ELSE 0 END), 0)::BIGINT AS reachable,
                COALESCE(SUM(CASE WHEN last_test_ok = false THEN 1 ELSE 0 END), 0)::BIGINT
                    AS unreachable,
                COALESCE(SUM(CASE WHEN last_tested_at IS NULL THEN 1 ELSE 0 END), 0)::BIGINT
                    AS unchecked,
                MAX(last_tested_at) AS last_checked_at
         FROM provider_credentials
         WHERE org_id = $1
         GROUP BY provider
         ORDER BY provider",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Record the outcome of a credential test.
pub async fn record_credential_test(
    pool: &PgPool,
    org_id: Uuid,
    credential_id: Uuid,
    ok: bool,
) -> Result<()> {
    sqlx::query(
        "UPDATE provider_credentials SET last_tested_at = NOW(), last_test_ok = $3
         WHERE id = $1 AND org_id = $2",
    )
    .bind(credential_id)
    .bind(org_id)
    .bind(ok)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(AegisError::Database)
}

/// If base_url was not explicitly set, update it when a working endpoint is discovered.
pub async fn update_credential_base_url(
    pool: &PgPool,
    org_id: Uuid,
    credential_id: Uuid,
    base_url: &str,
) -> Result<()> {
    sqlx::query(
        "UPDATE provider_credentials SET base_url = $3
         WHERE id = $1 AND org_id = $2 AND (base_url IS NULL OR base_url = '')",
    )
    .bind(credential_id)
    .bind(org_id)
    .bind(base_url)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(AegisError::Database)
}

// ---------------------------------------------------------------------------
// Teams, policies, budgets
// ---------------------------------------------------------------------------

/// Create a team.
pub async fn create_team(
    pool: &PgPool,
    org_id: Uuid,
    name: &str,
    monthly_budget_mc: Option<i64>,
    default_routing_mode: Option<&str>,
) -> Result<Team> {
    sqlx::query_as::<_, Team>(
        "INSERT INTO teams (org_id, name, monthly_budget_mc, default_routing_mode)
         VALUES ($1, $2, $3, $4)
         RETURNING id, org_id, name, monthly_budget_mc, created_at, default_routing_mode",
    )
    .bind(org_id)
    .bind(name)
    .bind(monthly_budget_mc)
    .bind(default_routing_mode)
    .fetch_one(pool)
    .await
    .map_err(map_unique_violation("a team with that name already exists"))
}

/// List teams.
pub async fn list_teams(pool: &PgPool, org_id: Uuid) -> Result<Vec<Team>> {
    sqlx::query_as::<_, Team>(
        "SELECT id, org_id, name, monthly_budget_mc, created_at, default_routing_mode
         FROM teams WHERE org_id = $1 ORDER BY name",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Look up a single team by id.
pub async fn find_team(pool: &PgPool, team_id: Uuid) -> Result<Option<Team>> {
    sqlx::query_as::<_, Team>(
        "SELECT id, org_id, name, monthly_budget_mc, created_at, default_routing_mode
         FROM teams WHERE id = $1",
    )
    .bind(team_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Rename a project (team). Org-scoped in the `WHERE` clause itself, not checked
/// afterward: a team belonging to a different organisation matches nothing and this
/// returns `Ok(None)`, indistinguishable from "no such team" — the same 404-not-403
/// treatment every other project-scoped lookup in this module gives a caller with no
/// standing to even learn the resource exists.
pub async fn update_team(
    pool: &PgPool,
    org_id: Uuid,
    team_id: Uuid,
    name: &str,
) -> Result<Option<Team>> {
    sqlx::query_as::<_, Team>(
        "UPDATE teams SET name = $3
         WHERE id = $1 AND org_id = $2
         RETURNING id, org_id, name, monthly_budget_mc, created_at, default_routing_mode",
    )
    .bind(team_id)
    .bind(org_id)
    .bind(name)
    .fetch_optional(pool)
    .await
    .map_err(map_unique_violation(
        "a project with that name already exists",
    ))
}

/// Delete a team.
pub async fn delete_team(pool: &PgPool, org_id: Uuid, team_id: Uuid) -> Result<bool> {
    let result = sqlx::query("DELETE FROM teams WHERE id = $1 AND org_id = $2")
        .bind(team_id)
        .bind(org_id)
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// A team membership row, joined with the member's identity — what a project's own
/// members list actually needs to render.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TeamMember {
    pub user_id: Uuid,
    pub email: String,
    pub name: Option<String>,
    pub role: String,
}

/// Add a person to a team, or change their role in it if they are already a member.
///
/// The `team_memberships` table existed since the first migration but had no write path
/// anywhere in the application — a team could be created, and nobody could ever actually be
/// added to it. This is that write path.
pub async fn add_team_member(
    pool: &PgPool,
    team_id: Uuid,
    user_id: Uuid,
    role: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO team_memberships (team_id, user_id, role) VALUES ($1, $2, $3)
         ON CONFLICT (team_id, user_id) DO UPDATE SET role = EXCLUDED.role",
    )
    .bind(team_id)
    .bind(user_id)
    .bind(role)
    .execute(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(())
}

/// Remove a person from a team.
pub async fn remove_team_member(pool: &PgPool, team_id: Uuid, user_id: Uuid) -> Result<bool> {
    let result = sqlx::query("DELETE FROM team_memberships WHERE team_id = $1 AND user_id = $2")
        .bind(team_id)
        .bind(user_id)
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// List a team's members, for the project view.
pub async fn list_team_members(pool: &PgPool, team_id: Uuid) -> Result<Vec<TeamMember>> {
    sqlx::query_as::<_, TeamMember>(
        "SELECT u.id AS user_id, u.email, u.name, tm.role
         FROM team_memberships tm
         JOIN users u ON u.id = tm.user_id
         WHERE tm.team_id = $1
         ORDER BY tm.role, u.email",
    )
    .bind(team_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// A roster row: who is in the project, what they were allocated, and what they have
/// used of it this month — everything the allocation meters on the project page render.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TeamMemberUsage {
    pub user_id: Uuid,
    pub email: String,
    pub name: Option<String>,
    pub role: String,
    /// This member's token allocation in this project, from the (team_id, user_id)
    /// budgets row. `None` when no allocation has been set.
    #[sqlx(default)]
    pub allocation_tokens: Option<i64>,
    /// This member's money allocation in this project. [`UNCAPPED_MC`] when the
    /// allocation caps tokens only.
    #[sqlx(default)]
    pub allocation_mc: Option<i64>,
    /// Whether breaching the allocation refuses requests. Nullable because the LEFT
    /// JOIN finds no row for an unallocated member.
    #[sqlx(default)]
    pub hard_limit: Option<bool>,
    /// Month-to-date tokens this member has spent in this project — input + cached +
    /// cache-write + output, the same total the enforcement counter tracks.
    pub used_tokens: i64,
    /// Month-to-date cost this member has spent in this project.
    pub used_mc: i64,
}

/// The project roster with allocations and month-to-date consumption, in one query.
///
/// This is what the redesigned People & Teams page renders per project: identity and
/// role from the membership join, the allocation from the membership's `budgets` row
/// (ADR-013), and `used_*` from `usage_records` aggregated month-to-date. The usage
/// aggregate is deliberately the database, not the Redis counters: the roster is a
/// rendering concern and may lag a request behind, while the counters exist for
/// enforcement and are corrected by the reconciliation worker rather than guaranteed
/// exact at read time.
pub async fn list_team_members_with_usage(
    pool: &PgPool,
    org_id: Uuid,
    team_id: Uuid,
) -> Result<Vec<TeamMemberUsage>> {
    sqlx::query_as::<_, TeamMemberUsage>(
        "SELECT tm.user_id, u.email, u.name, tm.role,
                b.limit_tokens AS allocation_tokens,
                b.limit_mc     AS allocation_mc,
                b.hard_limit,
                COALESCE(us.used_tokens, 0)::BIGINT AS used_tokens,
                COALESCE(us.used_mc, 0)::BIGINT     AS used_mc
         FROM team_memberships tm
         JOIN users u ON u.id = tm.user_id
         LEFT JOIN budgets b
               ON b.team_id = tm.team_id AND b.user_id = tm.user_id
              AND b.period = 'monthly'
              AND b.api_key_id IS NULL AND b.region IS NULL
         LEFT JOIN (
             SELECT user_id,
                    SUM(input_tokens + cached_input_tokens
                        + cache_write_tokens + output_tokens)::BIGINT AS used_tokens,
                    SUM(actual_cost_mc)::BIGINT AS used_mc
             FROM usage_records
             WHERE org_id = $1 AND team_id = $2
               AND created_at >= DATE_TRUNC('month', NOW())
               AND user_id IS NOT NULL
             GROUP BY user_id
         ) us ON us.user_id = tm.user_id
         WHERE tm.team_id = $2
         ORDER BY tm.role, u.email",
    )
    .bind(org_id)
    .bind(team_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// The active routing policy for an organisation.
pub async fn find_active_policy(pool: &PgPool, org_id: Uuid) -> Result<Option<StoredPolicy>> {
    sqlx::query_as::<_, StoredPolicy>(
        "SELECT id, org_id, name, rules, is_active, created_at
         FROM routing_policies WHERE org_id = $1 AND is_active
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(org_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// List policies.
pub async fn list_policies(pool: &PgPool, org_id: Uuid) -> Result<Vec<StoredPolicy>> {
    sqlx::query_as::<_, StoredPolicy>(
        "SELECT id, org_id, name, rules, is_active, created_at
         FROM routing_policies WHERE org_id = $1 ORDER BY created_at DESC",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Create a policy.
pub async fn create_policy(
    pool: &PgPool,
    org_id: Uuid,
    name: &str,
    rules: &serde_json::Value,
) -> Result<StoredPolicy> {
    sqlx::query_as::<_, StoredPolicy>(
        "INSERT INTO routing_policies (org_id, name, rules) VALUES ($1, $2, $3)
         RETURNING id, org_id, name, rules, is_active, created_at",
    )
    .bind(org_id)
    .bind(name)
    .bind(rules)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)
}

/// Delete a policy.
pub async fn delete_policy(pool: &PgPool, org_id: Uuid, policy_id: Uuid) -> Result<bool> {
    let result = sqlx::query("DELETE FROM routing_policies WHERE id = $1 AND org_id = $2")
        .bind(policy_id)
        .bind(org_id)
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// List budgets.
pub async fn list_budgets(pool: &PgPool, org_id: Uuid) -> Result<Vec<Budget>> {
    sqlx::query_as::<_, Budget>(concat!(
        "SELECT id, org_id, team_id, api_key_id, user_id, region, period, limit_mc, ",
        "limit_tokens, hard_limit, created_at FROM budgets WHERE org_id = $1 ",
        "ORDER BY created_at",
    ))
    .bind(org_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// The fields of a new budget.
///
/// A struct rather than eight positional parameters: `create_budget(pool, org, None, None,
/// None, "monthly", 1000, true)` is a line nobody can read, and the two `Option<Uuid>`s
/// next to each other are exactly the shape that silently swaps a team budget for a key
/// budget.
#[derive(Debug, Clone)]
pub struct NewBudget<'a> {
    pub org_id: Uuid,
    pub team_id: Option<Uuid>,
    pub api_key_id: Option<Uuid>,
    /// The person this budget caps. Exactly one of `team_id`, `api_key_id`, `user_id`, and
    /// region (set separately, below) may be set — see `budgets_have_one_scope`.
    pub user_id: Option<Uuid>,
    pub region: Option<&'a str>,
    pub period: &'a str,
    pub limit_mc: i64,
    /// An additional ceiling in tokens, enforced independently of `limit_mc`. `None` means
    /// this budget caps money only.
    pub limit_tokens: Option<i64>,
    pub hard_limit: bool,
}

/// Create a budget.
pub async fn create_budget(pool: &PgPool, budget: NewBudget<'_>) -> Result<Budget> {
    // Lower-cased here rather than trusted from the caller: the database CHECK constraint
    // rejects a mixed-case region, and the request path compares this against the
    // gateway's own configured region without normalising on every lookup.
    let region = budget.region.map(|r| r.trim().to_ascii_lowercase());
    sqlx::query_as::<_, Budget>(concat!(
        "INSERT INTO budgets ",
        "(org_id, team_id, api_key_id, user_id, region, period, limit_mc, limit_tokens, ",
        "hard_limit) ",
        "VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9) ",
        "RETURNING id, org_id, team_id, api_key_id, user_id, region, period, limit_mc, ",
        "limit_tokens, hard_limit, created_at",
    ))
    .bind(budget.org_id)
    .bind(budget.team_id)
    .bind(budget.api_key_id)
    .bind(budget.user_id)
    .bind(region)
    .bind(budget.period)
    .bind(budget.limit_mc)
    .bind(budget.limit_tokens)
    .bind(budget.hard_limit)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)
}

/// A configured budget alert, joined with the budget it watches.
#[derive(Debug, Clone, FromRow)]
pub struct BudgetAlertRule {
    pub id: Uuid,
    pub org_id: Uuid,
    pub org_name: String,
    pub team_id: Option<Uuid>,
    pub api_key_id: Option<Uuid>,
    pub user_id: Option<Uuid>,
    pub region: Option<String>,
    pub limit_mc: i64,
    pub hard_limit: bool,
    pub threshold_pct: i32,
    pub channel: String,
    pub destination: Option<String>,
    pub last_triggered_at: Option<DateTime<Utc>>,
}

impl BudgetAlertRule {
    /// Which counter this rule's budget caps. Mirrors `middleware::budget::scopes`.
    pub fn scope(&self) -> &'static str {
        match (
            self.team_id,
            self.api_key_id,
            self.user_id,
            self.region.as_deref(),
        ) {
            // A membership allocation (ADR-013) — this person's share of this project.
            // Matched ahead of the team and user arms for the same reason the arms in
            // `BudgetLimits::from_rows` are ordered the way they are: reported against
            // the wrong scope, a threshold alert sends an operator to raise the wrong
            // number.
            (Some(_), None, Some(_), None) => "membership",
            (Some(_), None, None, None) => "team",
            (_, Some(_), None, _) => "key",
            (None, None, Some(_), None) => "user",
            (_, _, _, Some(_)) => "region",
            _ => "organization",
        }
    }
}

/// Every alert rule whose budget is still live.
///
/// Joined rather than fetched per budget: an alert sweep touching every organisation
/// should be one query, not one per row. `org_name` comes along because the rendered alert
/// names the organisation and a second lookup per alert would be wasteful.
pub async fn list_budget_alert_rules(pool: &PgPool) -> Result<Vec<BudgetAlertRule>> {
    sqlx::query_as::<_, BudgetAlertRule>(concat!(
        "SELECT a.id, b.org_id, o.name AS org_name, b.team_id, b.api_key_id, b.user_id, ",
        "       b.region, b.limit_mc, b.hard_limit, a.threshold_pct, a.channel, ",
        "       a.destination, ",
        "       a.last_triggered_at ",
        "FROM budget_alerts a ",
        "JOIN budgets b ON b.id = a.budget_id ",
        "JOIN organizations o ON o.id = b.org_id ",
        "WHERE b.period = 'monthly'",
    ))
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Stamp an alert as fired, so the same threshold does not re-fire every sweep.
pub async fn mark_alert_triggered(pool: &PgPool, alert_id: Uuid) -> Result<()> {
    sqlx::query("UPDATE budget_alerts SET last_triggered_at = NOW() WHERE id = $1")
        .bind(alert_id)
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(())
}

/// Every organisation that has served a request this month.
///
/// Scoped to organisations with recent activity rather than every row in the table: the
/// reconciliation worker compares month-to-date counters against month-to-date records,
/// and an organisation that has sent nothing this month has nothing to reconcile. On a
/// large tenant base that is the difference between a job that finishes and one that does
/// not.
///
/// Not tenant-scoped, and deliberately so — this is a platform-operations query, not a
/// customer-facing one, and it returns identifiers only. It is called from the
/// reconciliation worker, never from a request handler.
pub async fn list_active_org_ids(pool: &PgPool) -> Result<Vec<Uuid>> {
    let rows: Vec<(Uuid,)> = sqlx::query_as(
        "SELECT DISTINCT org_id FROM usage_records
         WHERE created_at >= DATE_TRUNC('month', NOW())",
    )
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(rows.into_iter().map(|(id,)| id).collect())
}

/// Delete a budget.
pub async fn delete_budget(pool: &PgPool, org_id: Uuid, budget_id: Uuid) -> Result<bool> {
    let result = sqlx::query("DELETE FROM budgets WHERE id = $1 AND org_id = $2")
        .bind(budget_id)
        .bind(org_id)
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// The value stored in `budgets.limit_mc` for an allocation that caps tokens only.
///
/// `limit_mc` is NOT NULL, so a token-only allocation cannot express "no money limit"
/// as NULL. `i64::MAX` micro-cents is ~9.2 trillion dollars — beyond any real month,
/// and the arithmetic in `check_and_reserve` cannot overflow it short of a similar
/// absurdity elsewhere. The dashboard renders it as "—".
pub const UNCAPPED_MC: i64 = i64::MAX;

/// Set or replace one member's allocation in one project (ADR-013).
///
/// An upsert against the partial unique index on (team_id, user_id): setting an
/// allocation twice must update the existing row, not fail on the index or leave two
/// rows for `from_rows` to fold. Always monthly, because that is the only period the
/// enforcement path honours.
pub async fn upsert_membership_budget(
    pool: &PgPool,
    org_id: Uuid,
    team_id: Uuid,
    user_id: Uuid,
    limit_mc: i64,
    limit_tokens: Option<i64>,
    hard_limit: bool,
) -> Result<Budget> {
    sqlx::query_as::<_, Budget>(concat!(
        "INSERT INTO budgets ",
        "(org_id, team_id, user_id, period, limit_mc, limit_tokens, hard_limit) ",
        "VALUES ($1, $2, $3, 'monthly', $4, $5, $6) ",
        "ON CONFLICT (team_id, user_id) WHERE team_id IS NOT NULL AND user_id IS NOT NULL ",
        "DO UPDATE SET period = 'monthly', limit_mc = EXCLUDED.limit_mc, ",
        "limit_tokens = EXCLUDED.limit_tokens, hard_limit = EXCLUDED.hard_limit ",
        "RETURNING id, org_id, team_id, api_key_id, user_id, region, period, limit_mc, ",
        "limit_tokens, hard_limit, created_at",
    ))
    .bind(org_id)
    .bind(team_id)
    .bind(user_id)
    .bind(limit_mc)
    .bind(limit_tokens)
    .bind(hard_limit)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)
}

/// Clear one member's allocation in one project. Returns false when there was none.
pub async fn delete_membership_budget(
    pool: &PgPool,
    org_id: Uuid,
    team_id: Uuid,
    user_id: Uuid,
) -> Result<bool> {
    let result =
        sqlx::query("DELETE FROM budgets WHERE org_id = $1 AND team_id = $2 AND user_id = $3")
            .bind(org_id)
            .bind(team_id)
            .bind(user_id)
            .execute(pool)
            .await
            .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// The project's own enforced monthly budget — the pure team-scoped row, if any.
///
/// For the manage panel and the Budgets page: "what cap does this project run under."
/// Monthly only, matching what enforcement honours; newest first defensively, since
/// nothing structurally forbids two monthly team rows having been created before the
/// allocation work consolidated writes onto this lookup.
pub async fn find_team_budget(
    pool: &PgPool,
    org_id: Uuid,
    team_id: Uuid,
) -> Result<Option<Budget>> {
    sqlx::query_as::<_, Budget>(concat!(
        "SELECT id, org_id, team_id, api_key_id, user_id, region, period, limit_mc, ",
        "limit_tokens, hard_limit, created_at FROM budgets ",
        "WHERE org_id = $1 AND team_id = $2 AND api_key_id IS NULL AND user_id IS NULL ",
        "AND region IS NULL AND period = 'monthly' ",
        "ORDER BY limit_mc ASC LIMIT 1",
    ))
    .bind(org_id)
    .bind(team_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Change a budget's limits in place — the edit path for a project's own budget.
///
/// Scope columns are deliberately not updatable here: moving a budget between scopes is
/// a different act from tightening a number, and conflating them is how a team budget
/// silently becomes an org budget.
pub async fn update_budget_limits(
    pool: &PgPool,
    org_id: Uuid,
    budget_id: Uuid,
    limit_mc: i64,
    limit_tokens: Option<i64>,
    hard_limit: bool,
) -> Result<bool> {
    let result = sqlx::query(concat!(
        "UPDATE budgets SET limit_mc = $3, limit_tokens = $4, hard_limit = $5 ",
        "WHERE id = $1 AND org_id = $2",
    ))
    .bind(budget_id)
    .bind(org_id)
    .bind(limit_mc)
    .bind(limit_tokens)
    .bind(hard_limit)
    .execute(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

// ---------------------------------------------------------------------------
// Usage
// ---------------------------------------------------------------------------

/// Insert a usage record idempotently.
///
/// `ON CONFLICT DO NOTHING` against the unique index on `(request_id, created_at)` is what
/// makes stream redelivery safe. Returns true when a row was actually written, so the
/// worker can distinguish new records from duplicates.
#[allow(clippy::too_many_arguments)]
pub async fn insert_usage_record(
    pool: &PgPool,
    event: &crate::metering::usage::UsageEvent,
) -> Result<bool> {
    let result = sqlx::query(
        "INSERT INTO usage_records
            (request_id, org_id, api_key_id, team_id, requested_model, served_model, provider,
             input_tokens, output_tokens, tokens_estimated, baseline_cost_mc, actual_cost_mc,
             gross_savings_mc, aegis_fee_mc, latency_ms, gateway_overhead_us, cache_hit,
             cache_type, routing_reason, complexity_score_milli, tokens_saved_by_compression,
             status_code, error_type, created_at, cached_input_tokens, cache_write_tokens,
             input_cost_mc, output_cost_mc, user_id, routing_savings_mc,
             compression_savings_mc, cache_savings_mc, cache_bust_hits, techniques_fired,
             explanation)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16,
                 $17, $18, $19, $20, $21, $22, $23, $24, $25, $26, $27, $28, $29, $30,
                 $31, $32, $33, $34, $35)
         ON CONFLICT (request_id, created_at) DO NOTHING",
    )
    .bind(event.request_id)
    .bind(event.org_id)
    .bind(event.api_key_id)
    .bind(event.team_id)
    .bind(&event.requested_model)
    .bind(&event.served_model)
    .bind(&event.provider)
    .bind(event.input_tokens as i32)
    .bind(event.output_tokens as i32)
    .bind(event.tokens_estimated)
    .bind(event.baseline_cost_mc)
    .bind(event.actual_cost_mc)
    .bind(event.gross_savings_mc)
    .bind(event.aegis_fee_mc)
    .bind(event.latency_ms as i32)
    .bind(microseconds(event.gateway_overhead_ms))
    .bind(event.cache_hit)
    .bind(event.cache_type.as_deref())
    .bind(&event.routing_reason)
    .bind(event.complexity_score.map(thousandths))
    .bind(event.tokens_saved_by_compression as i32)
    .bind(event.status_code as i32)
    .bind(event.error_type.as_deref())
    .bind(event.created_at)
    .bind(event.cached_input_tokens as i64)
    .bind(event.cache_write_tokens as i64)
    .bind(event.input_cost_mc)
    .bind(event.output_cost_mc)
    .bind(event.user_id)
    .bind(event.routing_savings_mc)
    .bind(event.compression_savings_mc)
    .bind(event.cache_savings_mc)
    .bind(event.cache_bust_hits as i32)
    .bind(&event.techniques_fired)
    .bind(stored_explanation(event))
    .execute(pool)
    .await
    .map_err(AegisError::Database)?;

    Ok(result.rows_affected() > 0)
}

/// The `explanation` column's value for a usage event: the plain array of steps on the
/// legacy path (unchanged since migration 0014), or routing v2's decision record with the
/// steps under `"steps"`. [`RequestLogRow::split_decision`] turns the second shape back
/// into the array the dashboard reads, plus a `decision` object.
fn stored_explanation(event: &crate::metering::usage::UsageEvent) -> Option<serde_json::Value> {
    match &event.decision {
        Some(serde_json::Value::Object(decision)) => {
            let mut stored = decision.clone();
            stored.insert(
                "steps".to_string(),
                serde_json::to_value(&event.explanation).unwrap_or_default(),
            );
            Some(serde_json::Value::Object(stored))
        }
        _ => serde_json::to_value(&event.explanation).ok(),
    }
}

/// Aggregated usage for an organisation over a period.
pub async fn usage_summary(
    pool: &PgPool,
    org_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<UsageSummary> {
    sqlx::query_as::<_, UsageSummary>(
        "SELECT
            COUNT(*)::BIGINT AS requests,
            COALESCE(SUM(CASE WHEN cache_hit THEN 1 ELSE 0 END), 0)::BIGINT AS cache_hits,
            COALESCE(SUM(input_tokens), 0)::BIGINT AS input_tokens,
            COALESCE(SUM(output_tokens), 0)::BIGINT AS output_tokens,
            COALESCE(SUM(baseline_cost_mc), 0)::BIGINT AS baseline_cost_mc,
            COALESCE(SUM(actual_cost_mc), 0)::BIGINT AS actual_cost_mc,
            COALESCE(SUM(gross_savings_mc), 0)::BIGINT AS gross_savings_mc,
            COALESCE(SUM(aegis_fee_mc), 0)::BIGINT AS aegis_fee_mc,
            COALESCE(SUM(routing_savings_mc), 0)::BIGINT AS routing_savings_mc,
            COALESCE(SUM(compression_savings_mc), 0)::BIGINT AS compression_savings_mc,
            COALESCE(SUM(cache_savings_mc), 0)::BIGINT AS cache_savings_mc,
            COALESCE(SUM(CASE WHEN NOT cache_hit AND routing_reason = 'passthrough' THEN 1 ELSE 0 END), 0)::BIGINT AS passthrough_requests,
            COALESCE(SUM(CASE WHEN routing_reason = 'policy' THEN 1 ELSE 0 END), 0)::BIGINT AS policy_requests
         FROM usage_records
         WHERE org_id = $1 AND created_at >= $2 AND created_at < $3",
    )
    .bind(org_id)
    .bind(from)
    .bind(to)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)
}

/// Aggregated usage for one team ("project") within an organisation.
///
/// Org-scoped like every query in this file — `team_id` alone is never trusted as the
/// tenant boundary, `org_id` is, so a team id from another organisation matches nothing
/// rather than leaking that org's figures.
pub async fn usage_summary_for_team(
    pool: &PgPool,
    org_id: Uuid,
    team_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<UsageSummary> {
    sqlx::query_as::<_, UsageSummary>(
        "SELECT
            COUNT(*)::BIGINT AS requests,
            COALESCE(SUM(CASE WHEN cache_hit THEN 1 ELSE 0 END), 0)::BIGINT AS cache_hits,
            COALESCE(SUM(input_tokens), 0)::BIGINT AS input_tokens,
            COALESCE(SUM(output_tokens), 0)::BIGINT AS output_tokens,
            COALESCE(SUM(baseline_cost_mc), 0)::BIGINT AS baseline_cost_mc,
            COALESCE(SUM(actual_cost_mc), 0)::BIGINT AS actual_cost_mc,
            COALESCE(SUM(gross_savings_mc), 0)::BIGINT AS gross_savings_mc,
            COALESCE(SUM(aegis_fee_mc), 0)::BIGINT AS aegis_fee_mc,
            COALESCE(SUM(routing_savings_mc), 0)::BIGINT AS routing_savings_mc,
            COALESCE(SUM(compression_savings_mc), 0)::BIGINT AS compression_savings_mc,
            COALESCE(SUM(cache_savings_mc), 0)::BIGINT AS cache_savings_mc,
            COALESCE(SUM(CASE WHEN NOT cache_hit AND routing_reason = 'passthrough' THEN 1 ELSE 0 END), 0)::BIGINT AS passthrough_requests,
            COALESCE(SUM(CASE WHEN routing_reason = 'policy' THEN 1 ELSE 0 END), 0)::BIGINT AS policy_requests
         FROM usage_records
         WHERE org_id = $1 AND team_id = $2 AND created_at >= $3 AND created_at < $4",
    )
    .bind(org_id)
    .bind(team_id)
    .bind(from)
    .bind(to)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)
}

/// Aggregated usage for one person within an organisation — "what did this employee
/// spend," across every key ever issued to them, org-scoped the same way as
/// [`usage_summary_for_team`].
pub async fn usage_summary_for_user(
    pool: &PgPool,
    org_id: Uuid,
    user_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<UsageSummary> {
    sqlx::query_as::<_, UsageSummary>(
        "SELECT
            COUNT(*)::BIGINT AS requests,
            COALESCE(SUM(CASE WHEN cache_hit THEN 1 ELSE 0 END), 0)::BIGINT AS cache_hits,
            COALESCE(SUM(input_tokens), 0)::BIGINT AS input_tokens,
            COALESCE(SUM(output_tokens), 0)::BIGINT AS output_tokens,
            COALESCE(SUM(baseline_cost_mc), 0)::BIGINT AS baseline_cost_mc,
            COALESCE(SUM(actual_cost_mc), 0)::BIGINT AS actual_cost_mc,
            COALESCE(SUM(gross_savings_mc), 0)::BIGINT AS gross_savings_mc,
            COALESCE(SUM(aegis_fee_mc), 0)::BIGINT AS aegis_fee_mc,
            COALESCE(SUM(routing_savings_mc), 0)::BIGINT AS routing_savings_mc,
            COALESCE(SUM(compression_savings_mc), 0)::BIGINT AS compression_savings_mc,
            COALESCE(SUM(cache_savings_mc), 0)::BIGINT AS cache_savings_mc,
            COALESCE(SUM(CASE WHEN NOT cache_hit AND routing_reason = 'passthrough' THEN 1 ELSE 0 END), 0)::BIGINT AS passthrough_requests,
            COALESCE(SUM(CASE WHEN routing_reason = 'policy' THEN 1 ELSE 0 END), 0)::BIGINT AS policy_requests
         FROM usage_records
         WHERE org_id = $1 AND user_id = $2 AND created_at >= $3 AND created_at < $4",
    )
    .bind(org_id)
    .bind(user_id)
    .bind(from)
    .bind(to)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)
}

/// One day's usage, for a time series.
///
/// Carries the same figures as [`UsageSummary`] plus the day they belong to, so a chart can
/// plot them. `day` is a `DATE` in Postgres, widened to a timestamp here because the
/// dashboard's own formatting helpers all take timestamps.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct DailyUsageRow {
    pub day: chrono::NaiveDate,
    pub requests: i64,
    pub cache_hits: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub baseline_cost_mc: i64,
    pub actual_cost_mc: i64,
    pub gross_savings_mc: i64,
}

/// Daily usage for an organisation, oldest first, optionally narrowed to one project.
///
/// Unlike [`daily_spend_history`] — which drops the date because the anomaly detector only
/// needs the shape of the series — this keeps the day, because a chart cannot plot a bare
/// list of numbers without knowing which day each belongs to.
///
/// Days with no traffic are **absent**, not zero: filling gaps is the caller's job, since
/// only the caller knows whether the gap should read as "nothing happened" (a chart) or
/// "no data" (an export).
pub async fn daily_usage_series(
    pool: &PgPool,
    org_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    team_id: Option<Uuid>,
) -> Result<Vec<DailyUsageRow>> {
    sqlx::query_as::<_, DailyUsageRow>(
        "SELECT
            DATE(created_at) AS day,
            COUNT(*)::BIGINT AS requests,
            COALESCE(SUM(CASE WHEN cache_hit THEN 1 ELSE 0 END), 0)::BIGINT AS cache_hits,
            COALESCE(SUM(input_tokens), 0)::BIGINT AS input_tokens,
            COALESCE(SUM(output_tokens), 0)::BIGINT AS output_tokens,
            COALESCE(SUM(baseline_cost_mc), 0)::BIGINT AS baseline_cost_mc,
            COALESCE(SUM(actual_cost_mc), 0)::BIGINT AS actual_cost_mc,
            COALESCE(SUM(gross_savings_mc), 0)::BIGINT AS gross_savings_mc
         FROM usage_records
         WHERE org_id = $1 AND created_at >= $2 AND created_at < $3
           AND ($4::uuid IS NULL OR team_id = $4)
         GROUP BY DATE(created_at)
         ORDER BY DATE(created_at)",
    )
    .bind(org_id)
    .bind(from)
    .bind(to)
    .bind(team_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// One project's usage rollup, for the per-project comparison table.
///
/// `team_id`/`team_name` are `None` for spend that was never attributed to a project —
/// reported as its own row rather than silently spread across the others or dropped, the
/// same choice [`spend_by_cost_center`] already makes.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TeamUsageRow {
    pub team_id: Option<Uuid>,
    pub team_name: Option<String>,
    pub requests: i64,
    pub cache_hits: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub baseline_cost_mc: i64,
    pub actual_cost_mc: i64,
    pub gross_savings_mc: i64,
}

/// Usage grouped by project, highest spend first.
///
/// Distinct from [`spend_by_cost_center`], which keys on the team *name* for a chargeback
/// export and so cannot tell two identically-named teams apart or link a row back to the
/// project it came from. This keeps `team_id`, which the dashboard needs to make each row
/// a link, and adds the token and cache-hit columns a chargeback report has no use for.
pub async fn usage_by_team(
    pool: &PgPool,
    org_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<TeamUsageRow>> {
    sqlx::query_as::<_, TeamUsageRow>(
        "SELECT
            u.team_id AS team_id,
            t.name AS team_name,
            COUNT(*)::BIGINT AS requests,
            COALESCE(SUM(CASE WHEN u.cache_hit THEN 1 ELSE 0 END), 0)::BIGINT AS cache_hits,
            COALESCE(SUM(u.input_tokens), 0)::BIGINT AS input_tokens,
            COALESCE(SUM(u.output_tokens), 0)::BIGINT AS output_tokens,
            COALESCE(SUM(u.baseline_cost_mc), 0)::BIGINT AS baseline_cost_mc,
            COALESCE(SUM(u.actual_cost_mc), 0)::BIGINT AS actual_cost_mc,
            COALESCE(SUM(u.gross_savings_mc), 0)::BIGINT AS gross_savings_mc
         FROM usage_records u
         LEFT JOIN teams t ON t.id = u.team_id AND t.org_id = u.org_id
         WHERE u.org_id = $1 AND u.created_at >= $2 AND u.created_at < $3
         GROUP BY u.team_id, t.name
         ORDER BY COALESCE(SUM(u.actual_cost_mc), 0) DESC",
    )
    .bind(org_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Usage grouped by the person it is attributed to.
///
/// The member-level analogue of [`TeamUsageRow`]. `user_id` is `None` for traffic from a
/// shared project key with no assignee — that is real spend and must appear in the table
/// rather than being filtered away, or the rows stop summing to the organisation total
/// and every figure on the page becomes unreconcilable.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct MemberUsageRow {
    pub user_id: Option<Uuid>,
    pub user_name: Option<String>,
    pub user_email: Option<String>,
    pub requests: i64,
    pub cache_hits: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    /// Provider-side cache reads. Billed at a discount but still input the model saw, so
    /// a member's "what did you actually send" figure is `input_tokens + cached`.
    pub cached_input_tokens: i64,
    pub baseline_cost_mc: i64,
    pub actual_cost_mc: i64,
    pub gross_savings_mc: i64,
    #[sqlx(default)]
    pub passthrough_requests: i64,
    #[sqlx(default)]
    pub policy_requests: i64,
}

/// Usage grouped by member, highest spend first, optionally narrowed to one project.
///
/// `team_id = Some(..)` answers "who spent what *inside this project*" — the question a
/// project lead is entitled to ask about their own project — using the same
/// `$n::uuid IS NULL OR ...` single-statement shape as [`list_requests`].
///
/// The name comes from a LEFT JOIN for the same reason the request log's does:
/// `usage_records.user_id` carries no foreign key, so a departed user's spend stays in the
/// totals (unnamed) instead of vanishing from a month that has already been invoiced.
pub async fn usage_by_member(
    pool: &PgPool,
    org_id: Uuid,
    team_id: Option<Uuid>,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<MemberUsageRow>> {
    sqlx::query_as::<_, MemberUsageRow>(
        "SELECT
            u.user_id AS user_id,
            usr.name AS user_name,
            usr.email AS user_email,
            COUNT(*)::BIGINT AS requests,
            COALESCE(SUM(CASE WHEN u.cache_hit THEN 1 ELSE 0 END), 0)::BIGINT AS cache_hits,
            COALESCE(SUM(u.input_tokens), 0)::BIGINT AS input_tokens,
            COALESCE(SUM(u.output_tokens), 0)::BIGINT AS output_tokens,
            COALESCE(SUM(u.cached_input_tokens), 0)::BIGINT AS cached_input_tokens,
            COALESCE(SUM(u.baseline_cost_mc), 0)::BIGINT AS baseline_cost_mc,
            COALESCE(SUM(u.actual_cost_mc), 0)::BIGINT AS actual_cost_mc,
            COALESCE(SUM(u.gross_savings_mc), 0)::BIGINT AS gross_savings_mc,
            COALESCE(SUM(CASE WHEN NOT u.cache_hit AND u.routing_reason = 'passthrough' THEN 1 ELSE 0 END), 0)::BIGINT AS passthrough_requests,
            COALESCE(SUM(CASE WHEN u.routing_reason = 'policy' THEN 1 ELSE 0 END), 0)::BIGINT AS policy_requests
         FROM usage_records u
         LEFT JOIN users usr ON usr.id = u.user_id
         WHERE u.org_id = $1
           AND u.created_at >= $2 AND u.created_at < $3
           AND ($4::uuid IS NULL OR u.team_id = $4)
         GROUP BY u.user_id, usr.name, usr.email
         ORDER BY COALESCE(SUM(u.actual_cost_mc), 0) DESC",
    )
    .bind(org_id)
    .bind(from)
    .bind(to)
    .bind(team_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Paginated request metadata log. Never returns prompt or response content.
///
/// `team_id`/`user_id`, when given, narrow the log to one project / one person — `None`
/// returns the whole org, same as before either filter existed. The `$6::uuid IS NULL OR
/// team_id = $6` shape (rather than building two different query strings) keeps this one
/// prepared statement instead of two, at the cost of Postgres not being able to use a
/// partial index on the filtered case; worth it here since this table's `org_id`/
/// `created_at` index already bounds the scan.
///
/// Joins `users` for the member's name: a LEFT JOIN because `usage_records.user_id`
/// carries no FK — a deleted user's historical requests must survive, unnamed, rather
/// than vanish from the customer's own log.
#[allow(clippy::too_many_arguments)]
pub async fn list_requests(
    pool: &PgPool,
    org_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
    offset: i64,
    team_id: Option<Uuid>,
    user_id: Option<Uuid>,
) -> Result<Vec<RequestLogRow>> {
    sqlx::query_as::<_, RequestLogRow>(
        "SELECT r.request_id, r.requested_model, r.served_model, r.provider, r.input_tokens,
                r.output_tokens, COALESCE(r.cached_input_tokens, 0) AS cached_input_tokens,
                COALESCE(r.cache_write_tokens, 0) AS cache_write_tokens,
                r.baseline_cost_mc, r.actual_cost_mc, COALESCE(r.input_cost_mc, 0) AS input_cost_mc,
                COALESCE(r.output_cost_mc, 0) AS output_cost_mc, r.gross_savings_mc,
                r.latency_ms, r.cache_hit, r.cache_type, r.routing_reason,
                r.complexity_score_milli,
                COALESCE(r.tokens_saved_by_compression, 0) AS tokens_saved_by_compression,
                r.status_code, r.created_at, r.team_id, r.user_id, u.name AS user_name,
                r.explanation
         FROM usage_records r
         LEFT JOIN users u ON u.id = r.user_id
         WHERE r.org_id = $1 AND r.created_at >= $2 AND r.created_at < $3
               AND ($6::uuid IS NULL OR r.team_id = $6)
               AND ($7::uuid IS NULL OR r.user_id = $7)
         ORDER BY r.created_at DESC
         LIMIT $4 OFFSET $5",
    )
    .bind(org_id)
    .bind(from)
    .bind(to)
    .bind(limit.clamp(1, 1_000))
    .bind(offset.max(0))
    .bind(team_id)
    .bind(user_id)
    .fetch_all(pool)
    .await
    .map(|rows| {
        rows.into_iter()
            .map(RequestLogRow::split_decision)
            .collect()
    })
    .map_err(AegisError::Database)
}

/// One request's full detail, org-scoped — the drill-down `list_requests` never offered
/// (that endpoint is deliberately list-only, no way to ask for one row by id).
/// Org-scoped in the `WHERE` clause itself, same tenant-isolation discipline as everything
/// else here: a request belonging to a different organisation matches nothing and this
/// returns `Ok(None)`, indistinguishable from "no such request."
pub async fn find_request(
    pool: &PgPool,
    org_id: Uuid,
    request_id: Uuid,
) -> Result<Option<RequestLogRow>> {
    sqlx::query_as::<_, RequestLogRow>(
        "SELECT r.request_id, r.requested_model, r.served_model, r.provider, r.input_tokens,
                r.output_tokens, COALESCE(r.cached_input_tokens, 0) AS cached_input_tokens,
                COALESCE(r.cache_write_tokens, 0) AS cache_write_tokens,
                r.baseline_cost_mc, r.actual_cost_mc, COALESCE(r.input_cost_mc, 0) AS input_cost_mc,
                COALESCE(r.output_cost_mc, 0) AS output_cost_mc, r.gross_savings_mc,
                r.latency_ms, r.cache_hit, r.cache_type, r.routing_reason,
                r.complexity_score_milli,
                COALESCE(r.tokens_saved_by_compression, 0) AS tokens_saved_by_compression,
                r.status_code, r.created_at, r.team_id, r.user_id, u.name AS user_name,
                r.explanation
         FROM usage_records r
         LEFT JOIN users u ON u.id = r.user_id
         WHERE r.org_id = $1 AND r.request_id = $2
         LIMIT 1",
    )
    .bind(org_id)
    .bind(request_id)
    .fetch_optional(pool)
    .await
    .map(|row| row.map(RequestLogRow::split_decision))
    .map_err(AegisError::Database)
}

/// Fold a usage record into the daily rollup.
pub async fn upsert_daily_aggregate(
    pool: &PgPool,
    event: &crate::metering::usage::UsageEvent,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO daily_aggregates
            (org_id, day, served_model, team_id, requests, cache_hits, input_tokens,
             output_tokens, baseline_cost_mc, actual_cost_mc, gross_savings_mc, aegis_fee_mc)
         VALUES ($1, $2::DATE, $3, COALESCE($4, '00000000-0000-0000-0000-000000000000'::UUID),
                 1, $5, $6, $7, $8, $9, $10, $11)
         ON CONFLICT (org_id, day, served_model, team_id) DO UPDATE SET
            requests = daily_aggregates.requests + 1,
            cache_hits = daily_aggregates.cache_hits + EXCLUDED.cache_hits,
            input_tokens = daily_aggregates.input_tokens + EXCLUDED.input_tokens,
            output_tokens = daily_aggregates.output_tokens + EXCLUDED.output_tokens,
            baseline_cost_mc = daily_aggregates.baseline_cost_mc + EXCLUDED.baseline_cost_mc,
            actual_cost_mc = daily_aggregates.actual_cost_mc + EXCLUDED.actual_cost_mc,
            gross_savings_mc = daily_aggregates.gross_savings_mc + EXCLUDED.gross_savings_mc,
            aegis_fee_mc = daily_aggregates.aegis_fee_mc + EXCLUDED.aegis_fee_mc,
            updated_at = NOW()",
    )
    .bind(event.org_id)
    .bind(event.created_at)
    .bind(&event.served_model)
    .bind(event.team_id)
    .bind(if event.cache_hit { 1i64 } else { 0i64 })
    .bind(event.input_tokens as i64)
    .bind(event.output_tokens as i64)
    .bind(event.baseline_cost_mc)
    .bind(event.actual_cost_mc)
    .bind(event.gross_savings_mc)
    .bind(event.aegis_fee_mc)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(AegisError::Database)
}

// ---------------------------------------------------------------------------
// Audit log
// ---------------------------------------------------------------------------

/// Append an audit entry.
///
/// Failures are returned but callers generally log and continue: an audit write must not
/// undo the action it describes, and a gap is recoverable while a rolled-back key
/// rotation is not.
///
/// Takes any executor, so a change that must never go unrecorded can write its audit row
/// inside its own transaction (`set_allow_key_reveal`): both commit, or neither does.
pub async fn write_audit_log<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    org_id: Uuid,
    user_id: Option<Uuid>,
    action: &str,
    resource_type: &str,
    resource_id: Option<Uuid>,
    metadata: Option<serde_json::Value>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO audit_logs
            (org_id, user_id, action, resource_type, resource_id, metadata)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(org_id)
    .bind(user_id)
    .bind(action)
    .bind(resource_type)
    .bind(resource_id)
    .bind(metadata)
    .execute(executor)
    .await
    .map(|_| ())
    .map_err(AegisError::Database)
}

/// An audit log entry.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct AuditEntry {
    pub id: i64,
    pub org_id: Uuid,
    pub user_id: Option<Uuid>,
    pub actor_name: Option<String>,
    pub actor_email: Option<String>,
    pub action: String,
    pub resource_type: String,
    pub resource_id: Option<Uuid>,
    pub metadata: Option<serde_json::Value>,
    pub created_at: DateTime<Utc>,
}

/// Read the audit log for an organisation.
pub async fn list_audit_logs(
    pool: &PgPool,
    org_id: Uuid,
    limit: i64,
    offset: i64,
) -> Result<Vec<AuditEntry>> {
    sqlx::query_as::<_, AuditEntry>(
        "SELECT a.id, a.org_id, a.user_id, u.name AS actor_name, u.email AS actor_email,
                a.action, a.resource_type, a.resource_id, a.metadata, a.created_at
         FROM audit_logs a
         LEFT JOIN users u ON a.user_id = u.id
         WHERE a.org_id = $1
         ORDER BY a.created_at DESC LIMIT $2 OFFSET $3",
    )
    .bind(org_id)
    .bind(limit.clamp(1, 10_000))
    .bind(offset.max(0))
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Read the audit log across every organisation — staff only, never reachable from a
/// customer-facing route. A separate function rather than making `org_id` optional on
/// `list_audit_logs`, so that function's one real caller (a customer's own scoped export)
/// keeps a compile-time guarantee it can never accidentally see another org's entries.
pub async fn list_audit_logs_all_orgs(
    pool: &PgPool,
    limit: i64,
    offset: i64,
) -> Result<Vec<AuditEntry>> {
    sqlx::query_as::<_, AuditEntry>(
        "SELECT a.id, a.org_id, a.user_id, u.name AS actor_name, u.email AS actor_email,
                a.action, a.resource_type, a.resource_id, a.metadata, a.created_at
         FROM audit_logs a
         LEFT JOIN users u ON a.user_id = u.id
         ORDER BY a.created_at DESC LIMIT $1 OFFSET $2",
    )
    .bind(limit.clamp(1, 10_000))
    .bind(offset.max(0))
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

// ---------------------------------------------------------------------------
// Pricing
// ---------------------------------------------------------------------------

/// A pricing row as stored.
#[derive(Debug, Clone, FromRow)]
pub struct PricingRow {
    pub model_id: String,
    pub provider: String,
    pub display_name: String,
    pub tier: String,
    pub input_cost_per_mtok_mc: i64,
    pub output_cost_per_mtok_mc: i64,
    pub context_window: i32,
    pub supports_tools: bool,
    pub supports_vision: bool,
    /// Whether the model can serve a chat completion. False for embedding models.
    #[sqlx(default)]
    pub supports_chat: bool,
    pub is_active: bool,
    pub source: String,
    /// Cache-read rate in basis points of the input rate. 10,000 = no discount.
    #[sqlx(default)]
    pub cache_read_bp: i32,
    /// Cache-write rate in basis points of the input rate. 10,000 = no premium.
    #[sqlx(default)]
    pub cache_write_bp: i32,
    /// Prompt size at which the long-context rates below take over, if any.
    #[sqlx(default)]
    pub long_context_threshold_tokens: Option<i64>,
    #[sqlx(default)]
    pub long_context_input_per_mtok_mc: Option<i64>,
    #[sqlx(default)]
    pub long_context_output_per_mtok_mc: Option<i64>,
}

impl Default for PricingRow {
    fn default() -> PricingRow {
        PricingRow {
            model_id: String::new(),
            provider: String::new(),
            display_name: String::new(),
            tier: "mid".to_string(),
            input_cost_per_mtok_mc: 0,
            output_cost_per_mtok_mc: 0,
            context_window: 0,
            supports_tools: false,
            supports_vision: false,
            supports_chat: true,
            is_active: true,
            source: String::new(),
            // 10,000 bp is 100% of the input rate: no discount, no premium. The
            // conservative default, matching the column defaults in migration 0003.
            cache_read_bp: 10_000,
            cache_write_bp: 10_000,
            long_context_threshold_tokens: None,
            long_context_input_per_mtok_mc: None,
            long_context_output_per_mtok_mc: None,
        }
    }
}

/// Load the current pricing table: every model's current row, **inactive ones included**.
///
/// An inactive model must stay *priced*. Inactive rows used to be filtered out here; a
/// deactivated model then had no price at all, the router passes an unpriced model
/// straight through, and an explicit request for one the provider still answers was
/// served and metered at $0 (pricing audit PQ-003, audit A-029), while the seed union
/// revived it. The in-memory table keeps inactive models out of every routing candidate
/// set and out of the catalogue ([`crate::metering::pricing::PricingTable::all`] skips
/// them); it only needs them to price.
///
/// A "discovered, unpriced" row is not a price at all
/// ([`crate::engine::reachability::DISCOVERED_UNPRICED`]): it records that a provider
/// listed an id nobody has priced, for the admin console. Loading it would make that id
/// billable at $0 and look known to the router, so it is skipped here and the id behaves
/// like any other unknown model until a verified price supersedes the row.
pub async fn load_pricing(pool: &PgPool) -> Result<Vec<PricingRow>> {
    sqlx::query_as::<_, PricingRow>(concat!(
        "SELECT model_id, provider, display_name, tier, input_cost_per_mtok_mc, ",
        "       output_cost_per_mtok_mc, context_window, supports_tools, supports_vision, ",
        "       supports_chat, is_active, source, cache_read_bp, cache_write_bp, ",
        "       long_context_threshold_tokens, long_context_input_per_mtok_mc, ",
        "       long_context_output_per_mtok_mc ",
        "FROM model_pricing ",
        "WHERE effective_to IS NULL AND source NOT LIKE $1 ",
        "ORDER BY model_id",
    ))
    .bind(format!(
        "{}%",
        crate::engine::reachability::DISCOVERED_UNPRICED
    ))
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Supersede a model's price with a new one, closing the previous row.
///
/// Two statements in one transaction so there is never a moment with two current prices
/// for a model, nor a moment with none.
pub async fn upsert_pricing(pool: &PgPool, row: &PricingRow) -> Result<()> {
    let mut tx = pool.begin().await.map_err(AegisError::Database)?;

    sqlx::query(
        "UPDATE model_pricing SET effective_to = NOW()
         WHERE model_id = $1 AND effective_to IS NULL",
    )
    .bind(&row.model_id)
    .execute(&mut *tx)
    .await
    .map_err(AegisError::Database)?;

    sqlx::query(
        "INSERT INTO model_pricing
            (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
             output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
             supports_chat, is_active, source)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(&row.model_id)
    .bind(&row.provider)
    .bind(&row.display_name)
    .bind(&row.tier)
    .bind(row.input_cost_per_mtok_mc)
    .bind(row.output_cost_per_mtok_mc)
    .bind(row.context_window)
    .bind(row.supports_tools)
    .bind(row.supports_vision)
    .bind(row.supports_chat)
    .bind(row.is_active)
    .bind(&row.source)
    .execute(&mut *tx)
    .await
    .map_err(AegisError::Database)?;

    tx.commit().await.map_err(AegisError::Database)
}

/// Insert the models a credential test discovered; returns how many rows were new.
///
/// A model that already has a current row is left exactly as it is. On conflict this used
/// to set `is_active = true` and overwrite the capability flags with
/// `management::infer_model_pricing_row`'s guesses from the model's name, so every
/// credential test re-activated rows a migration had retired (0026's Gemini 2.5, 0028's
/// shut-down OpenAI models) and undid verified flags — vision off on GPT-4.1, Claude Haiku
/// 5.5 and Fable 5.1, tools off on GPT-5 nano — after which vision and tool requests could
/// no longer route to those models (pricing audit PQ-015). An existing row records a
/// decision a migration, an operator or a price sheet made; a model's name is not better
/// information.
///
/// Every pricing column is written, cache rates and the long-context band included: a new
/// row for a dated snapshot carries its model's verified rates
/// (`management::discovered_model_row`), and an `INSERT` naming fewer columns would reset
/// them to "no discount, no band".
pub async fn batch_upsert_discovered_models(pool: &PgPool, models: &[PricingRow]) -> Result<usize> {
    if models.is_empty() {
        return Ok(0);
    }
    let mut inserted = 0;
    for row in models {
        let res = sqlx::query(
            "INSERT INTO model_pricing
                (model_id, provider, display_name, tier, input_cost_per_mtok_mc,
                 output_cost_per_mtok_mc, context_window, supports_tools, supports_vision,
                 supports_chat, is_active, source, cache_read_bp, cache_write_bp,
                 long_context_threshold_tokens, long_context_input_per_mtok_mc,
                 long_context_output_per_mtok_mc)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
             ON CONFLICT (model_id) WHERE effective_to IS NULL DO NOTHING",
        )
        .bind(&row.model_id)
        .bind(&row.provider)
        .bind(&row.display_name)
        .bind(&row.tier)
        .bind(row.input_cost_per_mtok_mc)
        .bind(row.output_cost_per_mtok_mc)
        .bind(row.context_window)
        .bind(row.supports_tools)
        .bind(row.supports_vision)
        .bind(row.supports_chat)
        .bind(row.is_active)
        .bind(&row.source)
        .bind(row.cache_read_bp)
        .bind(row.cache_write_bp)
        .bind(row.long_context_threshold_tokens)
        .bind(row.long_context_input_per_mtok_mc)
        .bind(row.long_context_output_per_mtok_mc)
        .execute(pool)
        .await;

        match res {
            Ok(done) => inserted += done.rows_affected() as usize,
            // One bad row (a CHECK constraint, an over-long id) must not stop the others.
            Err(e) => tracing::warn!(
                model = %row.model_id,
                error = %e,
                "a discovered model could not be recorded in model_pricing"
            ),
        }
    }
    Ok(inserted)
}

/// A model a provider listed that has no price, as `GET /api/admin/pricing` shows it.
#[derive(Debug, Clone, sqlx::FromRow, Serialize)]
pub struct DiscoveredUnpricedModel {
    pub model_id: String,
    pub provider: String,
    pub display_name: String,
    pub supports_chat: bool,
    pub discovered_at: DateTime<Utc>,
}

/// Current "discovered, unpriced" rows: ids a provider listed that the catalogue has no
/// official price for, for an operator to price (`docs/runbooks/pricing-update.md`). At
/// most `limit` rows from `offset`, by provider and id; [`count_discovered_unpriced_models`]
/// gives the total. The listing used to return every row in one response, and a tenant's
/// listings can add them (integration review, release 2).
///
/// Not tenant-scoped: `model_pricing` is the platform's price list, holding no
/// organisation data, and these rows name only a provider's model ids.
pub async fn list_discovered_unpriced_models(
    pool: &PgPool,
    limit: i64,
    offset: i64,
) -> Result<Vec<DiscoveredUnpricedModel>> {
    sqlx::query_as::<_, DiscoveredUnpricedModel>(
        "SELECT model_id, provider, display_name, supports_chat,
                effective_from AS discovered_at
         FROM model_pricing
         WHERE effective_to IS NULL AND source LIKE $1
         ORDER BY provider, model_id
         LIMIT $2 OFFSET $3",
    )
    .bind(format!(
        "{}%",
        crate::engine::reachability::DISCOVERED_UNPRICED
    ))
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// How many current "discovered, unpriced" rows there are — for one provider, or all of
/// them with `None`.
pub async fn count_discovered_unpriced_models(
    pool: &PgPool,
    provider: Option<&str>,
) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM model_pricing
         WHERE effective_to IS NULL AND source LIKE $1
           AND ($2::TEXT IS NULL OR provider = $2)",
    )
    .bind(format!(
        "{}%",
        crate::engine::reachability::DISCOVERED_UNPRICED
    ))
    .bind(provider)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)
}

/// Record what `provider`'s `/models` listed for this organisation's key, replacing the
/// previous listing (`provider_model_discovery`, migration 0029).
pub async fn record_provider_model_discovery(
    pool: &PgPool,
    org_id: Uuid,
    provider: &str,
    model_ids: &[String],
) -> Result<()> {
    sqlx::query(
        "INSERT INTO provider_model_discovery (org_id, provider, model_ids, discovered_at)
         VALUES ($1, $2, $3, NOW())
         ON CONFLICT (org_id, provider) DO UPDATE
             SET model_ids = EXCLUDED.model_ids, discovered_at = EXCLUDED.discovered_at",
    )
    .bind(org_id)
    .bind(provider)
    .bind(model_ids)
    .execute(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(())
}

/// Refresh the listing a credential test recorded for `provider` with what its `/models`
/// lists now for the key `credential_id`, but only while that key is still the one
/// requests for the provider go out on (the oldest, [`list_credentials`]' order). For the
/// provider-health sweep, which reads every credential first and lists them over minutes:
/// a key deleted or superseded meanwhile must not leave its listing speaking for another
/// key. It never creates a listing: an organisation that never ran a credential test is
/// not narrowed by one, as before the sweep refreshed them. Returns whether it refreshed.
pub async fn refresh_dispatch_key_listing(
    pool: &PgPool,
    org_id: Uuid,
    credential_id: Uuid,
    provider: &str,
    model_ids: &[String],
) -> Result<bool> {
    let refreshed = sqlx::query(
        "UPDATE provider_model_discovery SET model_ids = $3, discovered_at = NOW()
         WHERE org_id = $1 AND provider = $2
           AND $4 = (SELECT id FROM provider_credentials
                     WHERE org_id = $1 AND provider = $2
                     ORDER BY created_at, id LIMIT 1)",
    )
    .bind(org_id)
    .bind(provider)
    .bind(model_ids)
    .bind(credential_id)
    .execute(pool)
    .await
    .map_err(AegisError::Database)?
    .rows_affected();
    Ok(refreshed > 0)
}

/// Whether this organisation has a listing recorded for `provider`, of any age: exactly
/// the rows [`refresh_dispatch_key_listing`] can refresh. The provider-health sweep asks
/// for a key's `/models` body only when there is one.
pub async fn has_provider_model_discovery(
    pool: &PgPool,
    org_id: Uuid,
    provider: &str,
) -> Result<bool> {
    sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS (SELECT 1 FROM provider_model_discovery
                        WHERE org_id = $1 AND provider = $2)",
    )
    .bind(org_id)
    .bind(provider)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)
}

/// Every provider listing recorded for this organisation in the last
/// [`crate::engine::reachability::LISTING_MAX_AGE_DAYS`]: (provider, native ids). An older
/// one is no evidence of what the key can call now, so it restricts nothing.
pub async fn list_provider_model_discovery(
    pool: &PgPool,
    org_id: Uuid,
) -> Result<Vec<(String, Vec<String>)>> {
    sqlx::query_as::<_, (String, Vec<String>)>(
        "SELECT provider, model_ids FROM provider_model_discovery
         WHERE org_id = $1 AND discovered_at > NOW() - make_interval(days => $2)",
    )
    .bind(org_id)
    .bind(crate::engine::reachability::LISTING_MAX_AGE_DAYS)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Replace the entire `openrouter_pricing_reference` snapshot with `rows`.
///
/// Not tenant-scoped: this table holds no organisation data, only a public third-party
/// reference dataset every org would see the same copy of regardless.
///
/// A full snapshot, not an incremental upsert-and-leave-the-rest: OpenRouter can retire a
/// model, and if this only ever inserted/updated it would keep a stale reference to a
/// model that no longer exists forever. Deleting everything and re-inserting inside one
/// transaction means a reader never sees a half-replaced table, and a model OpenRouter
/// dropped disappears from here too rather than silently going stale.
pub async fn replace_openrouter_pricing_reference(
    pool: &PgPool,
    rows: &[crate::metering::openrouter_reference::OpenRouterPricingRow],
) -> Result<()> {
    let mut tx = pool.begin().await.map_err(AegisError::Database)?;

    sqlx::query("DELETE FROM openrouter_pricing_reference")
        .execute(&mut *tx)
        .await
        .map_err(AegisError::Database)?;

    for row in rows {
        sqlx::query(
            "INSERT INTO openrouter_pricing_reference
                (model_id, display_name, context_length, input_per_mtok_mc,
                 output_per_mtok_mc, cache_read_per_mtok_mc, cache_write_per_mtok_mc, raw)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(&row.model_id)
        .bind(&row.display_name)
        .bind(row.context_length)
        .bind(row.input_per_mtok_mc)
        .bind(row.output_per_mtok_mc)
        .bind(row.cache_read_per_mtok_mc)
        .bind(row.cache_write_per_mtok_mc)
        .bind(&row.raw)
        .execute(&mut *tx)
        .await
        .map_err(AegisError::Database)?;
    }

    tx.commit().await.map_err(AegisError::Database)
}

/// Organisations that made at least one request in the last `days` days.
///
/// The weekly digest iterates this rather than every organisation, so a dormant account
/// never receives an email saying it saved nothing. A weekly "you saved $0.00" teaches
/// the recipient that Aegis mail is noise, and the budget alert that actually matters
/// gets filtered along with it.
pub async fn orgs_with_recent_usage(pool: &PgPool, days: i64) -> Result<Vec<Organization>> {
    sqlx::query_as::<_, Organization>(
        "SELECT o.id, o.name, o.slug, o.plan, o.savings_share_bp, o.billing_email,
                o.zero_retention, o.content_capture, o.region, o.stripe_customer_id,
                o.created_at
         FROM organizations o
         WHERE EXISTS (
             SELECT 1 FROM usage_records u
             WHERE u.org_id = o.id
               AND u.created_at >= NOW() - ($1 || ' days')::INTERVAL
         )
         ORDER BY o.created_at",
    )
    .bind(days.to_string())
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Find an organisation by slug. Used to resolve a referral code.
pub async fn find_org_by_slug(pool: &PgPool, slug: &str) -> Result<Option<Organization>> {
    sqlx::query_as::<_, Organization>(
        "SELECT id, name, slug, plan, savings_share_bp, billing_email, zero_retention,
                content_capture, region, stripe_customer_id, created_at,
                default_routing_mode, default_rate_limit_per_minute, default_key_budget_mc
         FROM organizations WHERE LOWER(slug) = LOWER($1)",
    )
    .bind(slug)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Whether an organisation has already claimed a referral.
///
/// One claim per organisation, ever. Without this check an org can re-claim on every
/// login and mint unlimited credit.
pub async fn has_claimed_referral(pool: &PgPool, org_id: Uuid) -> Result<bool> {
    let row: (i64,) = sqlx::query_as(
        "SELECT COUNT(*) FROM referral_credits WHERE org_id = $1 AND reason = 'referred_signup'",
    )
    .bind(org_id)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(row.0 > 0)
}

// ---------------------------------------------------------------------------
// Enterprise: SCIM and SSO
// ---------------------------------------------------------------------------

/// A configured SSO connection, without its client secret.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct SsoConnectionRow {
    pub id: Uuid,
    pub org_id: Uuid,
    pub protocol: String,
    pub issuer: String,
    pub client_id: Option<String>,
    /// Ciphertext. Never serialized — same reason as a provider credential.
    #[serde(skip)]
    pub client_secret_encrypted: Option<Vec<u8>>,
    pub email_domain: Option<String>,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
}

/// Resolve a SCIM bearer token hash to the organisation it provisions.
///
/// A SCIM token can deprovision every member of an organisation, so it is looked up in
/// its own table and never treated as an ordinary API key.
pub async fn find_org_by_scim_token(pool: &PgPool, token_hash: &str) -> Result<Option<Uuid>> {
    let row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT org_id FROM scim_tokens WHERE token_hash = $1 AND revoked_at IS NULL",
    )
    .bind(token_hash)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(row.map(|(org_id,)| org_id))
}

/// Issue a SCIM token for an organisation. Returns the plaintext, shown once.
pub async fn create_scim_token(pool: &PgPool, org_id: Uuid, token_hash: &str) -> Result<Uuid> {
    let row: (Uuid,) =
        sqlx::query_as("INSERT INTO scim_tokens (org_id, token_hash) VALUES ($1, $2) RETURNING id")
            .bind(org_id)
            .bind(token_hash)
            .fetch_one(pool)
            .await
            .map_err(AegisError::Database)?;
    Ok(row.0)
}

/// A SCIM token's metadata, without the hash. Never enough to authenticate as it.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ScimTokenSummary {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
}

/// List an organisation's SCIM tokens, most recent first.
///
/// Metadata only — creation and revocation time, never the hash, exactly like an API key
/// listing never returns the key material. An organisation cannot know from this response
/// which token is "the right one" beyond its creation date; that is by design, the same
/// reason a bank statement shows a card's last four digits and nothing more.
pub async fn list_scim_tokens(pool: &PgPool, org_id: Uuid) -> Result<Vec<ScimTokenSummary>> {
    sqlx::query_as::<_, ScimTokenSummary>(
        "SELECT id, created_at, revoked_at FROM scim_tokens \
         WHERE org_id = $1 ORDER BY created_at DESC",
    )
    .bind(org_id)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)
}

/// Revoke a SCIM token. Returns true when a matching, not-already-revoked row existed.
///
/// Scoped by `org_id` like every tenant-scoped query — an organisation must not be able to
/// revoke another organisation's provisioning token even by guessing its id.
pub async fn revoke_scim_token(pool: &PgPool, org_id: Uuid, token_id: Uuid) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE scim_tokens SET revoked_at = NOW() \
         WHERE id = $1 AND org_id = $2 AND revoked_at IS NULL",
    )
    .bind(token_id)
    .bind(org_id)
    .execute(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// Revoke every API key a user created within an organisation.
///
/// Called on deprovisioning. Removing the membership alone would leave any key that user
/// minted still working — which is precisely the access a terminated employee should lose
/// first.
pub async fn revoke_keys_for_user(pool: &PgPool, org_id: Uuid, user_id: Uuid) -> Result<u64> {
    let result = sqlx::query(
        "UPDATE api_keys SET revoked_at = NOW()
         WHERE org_id = $1 AND created_by = $2 AND revoked_at IS NULL",
    )
    .bind(org_id)
    .bind(user_id)
    .execute(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(result.rows_affected())
}

/// The SSO connection for an organisation.
pub async fn find_sso_connection(pool: &PgPool, org_id: Uuid) -> Result<Option<SsoConnectionRow>> {
    sqlx::query_as::<_, SsoConnectionRow>(
        "SELECT id, org_id, protocol, issuer, client_id, client_secret_encrypted,
                email_domain, is_active, created_at
         FROM sso_connections WHERE org_id = $1 AND is_active
         ORDER BY created_at DESC LIMIT 1",
    )
    .bind(org_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Find an SSO connection by email domain.
///
/// This is what makes "Sign in with SSO" work from an email address alone, without the
/// user needing to know their organisation id.
pub async fn find_sso_connection_by_domain(
    pool: &PgPool,
    domain: &str,
) -> Result<Option<SsoConnectionRow>> {
    sqlx::query_as::<_, SsoConnectionRow>(
        "SELECT id, org_id, protocol, issuer, client_id, client_secret_encrypted,
                email_domain, is_active, created_at
         FROM sso_connections
         WHERE LOWER(email_domain) = LOWER($1) AND is_active
         LIMIT 1",
    )
    .bind(domain)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Whether an *other* organisation already claims this email domain for SSO.
///
/// `find_sso_connection_by_domain` resolves "sign in with SSO" from an email address
/// alone, with no `org_id` in its `WHERE` clause — so if two tenants both configured
/// `acme.com`, whichever row that query happens to return would silently redirect the
/// *other* tenant's employees into the first tenant's identity provider. There is no
/// database constraint preventing this (only `UNIQUE (org_id, protocol)` exists), so the
/// write path must enforce it before ever accepting a domain.
pub async fn sso_domain_claimed_by_another_org(
    pool: &PgPool,
    org_id: Uuid,
    domain: &str,
) -> Result<bool> {
    let row: Option<(Uuid,)> = sqlx::query_as(
        "SELECT org_id FROM sso_connections \
         WHERE LOWER(email_domain) = LOWER($1) AND is_active AND org_id != $2 \
         LIMIT 1",
    )
    .bind(domain)
    .bind(org_id)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(row.is_some())
}

/// Create or replace an organisation's OIDC connection.
///
/// One connection per `(org_id, protocol)` — `ON CONFLICT` on that exact constraint, so
/// reconfiguring (a new client secret after rotation, a corrected issuer URL) is the same
/// call as the first setup, not a separate "update" path a caller could forget to use.
/// SAML is schema-ready (`protocol`, `metadata_xml`, `certificate` all already exist on
/// the table) but has no write path here — `sso_callback`'s own doc comment already
/// states SAML is out of scope for this codebase's OIDC implementation, and this would
/// just be a second, untested way to half-build it.
#[allow(clippy::too_many_arguments)]
pub async fn upsert_sso_connection(
    pool: &PgPool,
    org_id: Uuid,
    issuer: &str,
    client_id: &str,
    client_secret_encrypted: &[u8],
    email_domain: &str,
) -> Result<SsoConnectionRow> {
    sqlx::query_as::<_, SsoConnectionRow>(
        "INSERT INTO sso_connections
            (org_id, protocol, issuer, client_id, client_secret_encrypted, email_domain, is_active)
         VALUES ($1, 'oidc', $2, $3, $4, $5, true)
         ON CONFLICT (org_id, protocol) DO UPDATE SET
            issuer = EXCLUDED.issuer,
            client_id = EXCLUDED.client_id,
            client_secret_encrypted = EXCLUDED.client_secret_encrypted,
            email_domain = EXCLUDED.email_domain,
            is_active = true
         RETURNING id, org_id, protocol, issuer, client_id, client_secret_encrypted,
                   email_domain, is_active, created_at",
    )
    .bind(org_id)
    .bind(issuer)
    .bind(client_id)
    .bind(client_secret_encrypted)
    .bind(email_domain)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)
}

/// Disable an organisation's OIDC connection. Deliberately a soft disable
/// (`is_active = false`), not a delete: `sso_start` and `sso_callback` both gate on
/// `is_active`, so this immediately stops new logins without destroying the configured
/// issuer/client id an admin would otherwise have to type back in to reconnect. Returns
/// `false` when there was nothing active to disable, so the caller can tell "already off"
/// from "just turned off."
pub async fn disable_sso_connection(pool: &PgPool, org_id: Uuid) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE sso_connections SET is_active = false \
         WHERE org_id = $1 AND protocol = 'oidc' AND is_active",
    )
    .bind(org_id)
    .execute(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// Daily spend totals for an organisation, most recent last.
///
/// Feeds the spend anomaly detector, which needs a baseline of the org against itself
/// rather than an absolute threshold.
pub async fn daily_spend_history(
    pool: &PgPool,
    org_id: Uuid,
    days: i64,
) -> Result<Vec<MicroCents>> {
    let rows: Vec<(i64,)> = sqlx::query_as(
        "SELECT COALESCE(SUM(actual_cost_mc), 0)::BIGINT
         FROM usage_records
         WHERE org_id = $1 AND created_at >= NOW() - ($2 || ' days')::INTERVAL
         GROUP BY DATE(created_at)
         ORDER BY DATE(created_at)",
    )
    .bind(org_id)
    .bind(days.to_string())
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)?;

    Ok(rows.into_iter().map(|(total,)| MicroCents(total)).collect())
}

/// Spend grouped by cost center, for the chargeback report.
///
/// The cost center is read from the team name, which is where organisations naturally put
/// it. Spend with no team is returned with a `None` key so it can be reported as
/// unattributed rather than silently spread across the others.
pub async fn spend_by_cost_center(
    pool: &PgPool,
    org_id: Uuid,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<Vec<(Option<String>, i64, MicroCents, MicroCents, MicroCents)>> {
    let rows: Vec<(Option<String>, i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT t.name,
                COUNT(*)::BIGINT,
                COALESCE(SUM(u.actual_cost_mc), 0)::BIGINT,
                COALESCE(SUM(u.gross_savings_mc), 0)::BIGINT,
                COALESCE(SUM(u.aegis_fee_mc), 0)::BIGINT
         FROM usage_records u
         LEFT JOIN teams t ON t.id = u.team_id AND t.org_id = u.org_id
         WHERE u.org_id = $1 AND u.created_at >= $2 AND u.created_at < $3
         GROUP BY t.name",
    )
    .bind(org_id)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(AegisError::Database)?;

    Ok(rows
        .into_iter()
        .map(|(center, requests, spend, savings, fee)| {
            (
                center,
                requests,
                MicroCents(spend),
                MicroCents(savings),
                MicroCents(fee),
            )
        })
        .collect())
}

/// Grant a referral credit.
pub async fn create_referral_credit(
    pool: &PgPool,
    org_id: Uuid,
    referred_org_id: Option<Uuid>,
    amount: MicroCents,
    reason: &str,
) -> Result<Uuid> {
    let row: (Uuid,) = sqlx::query_as(
        "INSERT INTO referral_credits (org_id, referred_org_id, amount_mc, reason)
         VALUES ($1, $2, $3, $4) RETURNING id",
    )
    .bind(org_id)
    .bind(referred_org_id)
    .bind(amount.as_i64())
    .bind(reason)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(row.0)
}

/// Unconsumed credit balance for an organisation.
pub async fn credit_balance(pool: &PgPool, org_id: Uuid) -> Result<MicroCents> {
    let row: (i64,) = sqlx::query_as(
        "SELECT COALESCE(SUM(amount_mc), 0)::BIGINT
         FROM referral_credits WHERE org_id = $1 AND consumed_at IS NULL",
    )
    .bind(org_id)
    .fetch_one(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(MicroCents(row.0))
}

/// Consume up to `amount` of an organisation credit balance, returning what was applied.
///
/// Runs in one transaction and consumes oldest-first, so a partially applied credit
/// cannot be double-spent by two concurrent invoice runs.
pub async fn consume_credits(
    pool: &PgPool,
    org_id: Uuid,
    amount: MicroCents,
) -> Result<MicroCents> {
    if amount.as_i64() <= 0 {
        return Ok(MicroCents::ZERO);
    }

    let mut tx = pool.begin().await.map_err(AegisError::Database)?;

    let available: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT id, amount_mc FROM referral_credits
         WHERE org_id = $1 AND consumed_at IS NULL
         ORDER BY created_at
         FOR UPDATE",
    )
    .bind(org_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(AegisError::Database)?;

    let mut applied = 0i64;
    for (credit_id, credit_amount) in available {
        if applied >= amount.as_i64() {
            break;
        }
        sqlx::query("UPDATE referral_credits SET consumed_at = NOW() WHERE id = $1")
            .bind(credit_id)
            .execute(&mut *tx)
            .await
            .map_err(AegisError::Database)?;
        applied = applied.saturating_add(credit_amount);
    }

    tx.commit().await.map_err(AegisError::Database)?;

    // Never report applying more than was asked for, even if the last credit overshot.
    Ok(MicroCents(applied.min(amount.as_i64())))
}

// ---------------------------------------------------------------------------
// Durable cache (tiered exact-match cache, Part 5's warm tier)
// ---------------------------------------------------------------------------

/// One encrypted, promoted cache entry. `encrypted_response` is opaque here — only
/// `cache::durable` holds the key to decrypt it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DurableCacheRow {
    pub encrypted_response: Vec<u8>,
    pub hit_count: i32,
}

/// Fetch a promoted entry, if one exists and has not expired.
///
/// An expired row is treated exactly like a miss rather than returned with a "please
/// delete this" flag — the purge job (`workers::scheduler`) is what actually removes it,
/// so a read never needs write access.
pub async fn get_cache_entry(
    pool: &PgPool,
    org_id: Uuid,
    fingerprint: &str,
) -> Result<Option<DurableCacheRow>> {
    sqlx::query_as::<_, DurableCacheRow>(
        "SELECT encrypted_response, hit_count
         FROM cache_entries
         WHERE org_id = $1 AND fingerprint = $2 AND expires_at > NOW()",
    )
    .bind(org_id)
    .bind(fingerprint)
    .fetch_optional(pool)
    .await
    .map_err(AegisError::Database)
}

/// Promote a fingerprint into the durable tier, or refresh it if already there.
///
/// `ON CONFLICT` rather than a read-then-write: two replicas promoting the same
/// fingerprint at once is a real possibility (two requests for the same repeated query,
/// microseconds apart), and a read-then-write would race exactly like the budget check
/// used to. The upsert makes "arrived twice" collapse into "one row, hit_count bumped
/// once more" instead of a duplicate-key error or a lost update.
pub async fn upsert_cache_entry(
    pool: &PgPool,
    org_id: Uuid,
    fingerprint: &str,
    encrypted_response: &[u8],
    ttl_days: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO cache_entries (org_id, fingerprint, encrypted_response, expires_at)
         VALUES ($1, $2, $3, NOW() + ($4 || ' days')::interval)
         ON CONFLICT (org_id, fingerprint) DO UPDATE SET
             hit_count   = cache_entries.hit_count + 1,
             last_hit_at = NOW(),
             expires_at  = NOW() + ($4 || ' days')::interval",
    )
    .bind(org_id)
    .bind(fingerprint)
    .bind(encrypted_response)
    .bind(ttl_days)
    .execute(pool)
    .await
    .map_err(AegisError::Database)?;
    Ok(())
}

/// Delete every expired durable-cache row. Returns how many were removed.
///
/// Expiry alone (the `WHERE expires_at > NOW()` in `get_cache_entry`) already keeps a
/// stale row from ever being served — this exists so the table doesn't grow forever, not
/// because a stale row is otherwise dangerous. Not org-scoped: unlike every other function
/// in this file, deleting rows nobody can read anymore is not a tenant-isolation concern.
pub async fn purge_expired_cache_entries(pool: &PgPool) -> Result<u64> {
    let result = sqlx::query("DELETE FROM cache_entries WHERE expires_at <= NOW()")
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(result.rows_affected())
}

/// Delete every durable-cache row belonging to one organisation. Returns how many went.
///
/// `POST /api/cache/purge` and turning zero retention on both come here: an epoch bump
/// already makes the rows unreachable, but "purge" has to mean the content is gone, not
/// merely unaddressable (audit A-033).
pub async fn delete_cache_entries_for_org(pool: &PgPool, org_id: Uuid) -> Result<u64> {
    let result = sqlx::query("DELETE FROM cache_entries WHERE org_id = $1")
        .bind(org_id)
        .execute(pool)
        .await
        .map_err(AegisError::Database)?;
    Ok(result.rows_affected())
}

// ---------------------------------------------------------------------------
// Master-key rotation (audit A-039)
//
// The walk `key_rotation` makes over every stored ciphertext. Cross-tenant by design, like
// `purge_expired_cache_entries`: it is a platform maintenance command run by an operator
// (`aegis-gateway rotate-master-key`), never reachable from a route, and it reads nothing
// out — every row is decrypted and re-encrypted in place. Each write is still keyed by the
// row's own org_id where the table has one.
// ---------------------------------------------------------------------------

/// A column holding ciphertext under the master key or a key derived from it.
///
/// [`EncryptedColumn::ALL`] is the complete list a rotation walks. A new encrypted column
/// anywhere in the schema has to be added here, or rotating the master key silently leaves
/// it readable only by the old key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncryptedColumn {
    /// `provider_credentials.encrypted_key` — global master key.
    ProviderCredentialKey,
    /// `api_keys.encrypted_key` — global (legacy) or per-tenant, by `encrypted_key_version`.
    ApiKeyCopy,
    /// `sso_connections.client_secret_encrypted` — global master key.
    SsoClientSecret,
    /// `users.totp_secret_encrypted` — per-user HKDF key.
    TotpSecret,
    /// `cache_entries.encrypted_response` — per-tenant HKDF key.
    DurableCacheResponse,
    /// `captured_content.prompt_encrypted` — per-tenant HKDF key (schema comment, 0001).
    CapturedPrompt,
    /// `captured_content.response_encrypted` — per-tenant HKDF key (schema comment, 0001).
    CapturedResponse,
    /// `organizations.settings -> 'email' -> 'smtp_password'` — per-tenant HKDF key, or
    /// plaintext from before audit A-056. A JSON value; see [`StoredEmailSecret`].
    OrgSmtpPassword,
    /// `organizations.settings -> 'email' -> 'resend_api_key'` — likewise.
    OrgResendApiKey,
}

impl EncryptedColumn {
    /// Every encrypted column, in the order a rotation walks them.
    pub const ALL: [EncryptedColumn; 9] = [
        EncryptedColumn::ProviderCredentialKey,
        EncryptedColumn::ApiKeyCopy,
        EncryptedColumn::SsoClientSecret,
        EncryptedColumn::TotpSecret,
        EncryptedColumn::DurableCacheResponse,
        EncryptedColumn::CapturedPrompt,
        EncryptedColumn::CapturedResponse,
        EncryptedColumn::OrgSmtpPassword,
        EncryptedColumn::OrgResendApiKey,
    ];

    /// `table.column`, for reports.
    pub fn name(self) -> &'static str {
        match self {
            EncryptedColumn::ProviderCredentialKey => "provider_credentials.encrypted_key",
            EncryptedColumn::ApiKeyCopy => "api_keys.encrypted_key",
            EncryptedColumn::SsoClientSecret => "sso_connections.client_secret_encrypted",
            EncryptedColumn::TotpSecret => "users.totp_secret_encrypted",
            EncryptedColumn::DurableCacheResponse => "cache_entries.encrypted_response",
            EncryptedColumn::CapturedPrompt => "captured_content.prompt_encrypted",
            EncryptedColumn::CapturedResponse => "captured_content.response_encrypted",
            EncryptedColumn::OrgSmtpPassword => "organizations.settings.email.smtp_password",
            EncryptedColumn::OrgResendApiKey => "organizations.settings.email.resend_api_key",
        }
    }

    /// True for a secret stored as a JSON value inside `organizations.settings` rather than
    /// as `bytea`: [`EncryptedValue::ciphertext`] is then that value's JSON text, a
    /// [`StoredEmailSecret`], not raw ciphertext.
    pub fn holds_email_secret(self) -> bool {
        matches!(
            self,
            EncryptedColumn::OrgSmtpPassword | EncryptedColumn::OrgResendApiKey
        )
    }
}

/// One stored ciphertext, as the rotation walk sees it.
#[derive(Clone, FromRow)]
pub struct EncryptedValue {
    pub id: Uuid,
    /// What the column's derived key is derived from: the row's org_id, or the user's own
    /// id for a TOTP secret. Unused for the global-key columns.
    pub owner_id: Uuid,
    /// The stored bytes. For an organisation email secret
    /// ([`EncryptedColumn::holds_email_secret`]) the JSON text of the stored value, which
    /// can still be a plaintext secret from before audit A-056.
    pub ciphertext: Vec<u8>,
    /// `api_keys.encrypted_key_version`; NULL for every other column.
    pub scheme: Option<i16>,
}

impl std::fmt::Debug for EncryptedValue {
    /// Ids and a length only: `ciphertext` can hold a legacy plaintext email secret, and
    /// the rotation tool never prints a ciphertext either.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncryptedValue")
            .field("id", &self.id)
            .field("owner_id", &self.owner_id)
            .field("ciphertext_len", &self.ciphertext.len())
            .field("scheme", &self.scheme)
            .finish()
    }
}

/// The next batch of non-NULL ciphertexts in `column`, in primary-key order after `after`
/// (`None` starts from the beginning) — keyset pagination, so a run interrupted halfway
/// resumes cleanly and a concurrent insert never shifts the batches.
pub async fn encrypted_values_after(
    conn: &mut sqlx::PgConnection,
    column: EncryptedColumn,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<EncryptedValue>> {
    let sql = match column {
        EncryptedColumn::ProviderCredentialKey => {
            "SELECT id, org_id AS owner_id, encrypted_key AS ciphertext, NULL::smallint AS scheme
             FROM provider_credentials
             WHERE ($1::uuid IS NULL OR id > $1)
             ORDER BY id LIMIT $2"
        }
        EncryptedColumn::ApiKeyCopy => {
            "SELECT id, org_id AS owner_id, encrypted_key AS ciphertext,
                    encrypted_key_version AS scheme
             FROM api_keys
             WHERE encrypted_key IS NOT NULL AND ($1::uuid IS NULL OR id > $1)
             ORDER BY id LIMIT $2"
        }
        EncryptedColumn::SsoClientSecret => {
            "SELECT id, org_id AS owner_id, client_secret_encrypted AS ciphertext,
                    NULL::smallint AS scheme
             FROM sso_connections
             WHERE client_secret_encrypted IS NOT NULL AND ($1::uuid IS NULL OR id > $1)
             ORDER BY id LIMIT $2"
        }
        EncryptedColumn::TotpSecret => {
            "SELECT id, id AS owner_id, totp_secret_encrypted AS ciphertext,
                    NULL::smallint AS scheme
             FROM users
             WHERE totp_secret_encrypted IS NOT NULL AND ($1::uuid IS NULL OR id > $1)
             ORDER BY id LIMIT $2"
        }
        EncryptedColumn::DurableCacheResponse => {
            "SELECT id, org_id AS owner_id, encrypted_response AS ciphertext,
                    NULL::smallint AS scheme
             FROM cache_entries
             WHERE ($1::uuid IS NULL OR id > $1)
             ORDER BY id LIMIT $2"
        }
        EncryptedColumn::CapturedPrompt => {
            "SELECT id, org_id AS owner_id, prompt_encrypted AS ciphertext,
                    NULL::smallint AS scheme
             FROM captured_content
             WHERE prompt_encrypted IS NOT NULL AND ($1::uuid IS NULL OR id > $1)
             ORDER BY id LIMIT $2"
        }
        EncryptedColumn::CapturedResponse => {
            "SELECT id, org_id AS owner_id, response_encrypted AS ciphertext,
                    NULL::smallint AS scheme
             FROM captured_content
             WHERE response_encrypted IS NOT NULL AND ($1::uuid IS NULL OR id > $1)
             ORDER BY id LIMIT $2"
        }
        // The JSON text of the value, whatever its form: sealed, plaintext (A-056), or
        // something unrecognised that the walk must report rather than skip.
        EncryptedColumn::OrgSmtpPassword => {
            "SELECT id, id AS owner_id,
                    convert_to((settings->'email'->'smtp_password')::text, 'UTF8') AS ciphertext,
                    NULL::smallint AS scheme
             FROM organizations
             WHERE settings->'email'->'smtp_password' IS NOT NULL
               AND settings->'email'->'smtp_password' <> 'null'::jsonb
               AND ($1::uuid IS NULL OR id > $1)
             ORDER BY id LIMIT $2"
        }
        EncryptedColumn::OrgResendApiKey => {
            "SELECT id, id AS owner_id,
                    convert_to((settings->'email'->'resend_api_key')::text, 'UTF8') AS ciphertext,
                    NULL::smallint AS scheme
             FROM organizations
             WHERE settings->'email'->'resend_api_key' IS NOT NULL
               AND settings->'email'->'resend_api_key' <> 'null'::jsonb
               AND ($1::uuid IS NULL OR id > $1)
             ORDER BY id LIMIT $2"
        }
    };
    sqlx::query_as::<_, EncryptedValue>(sql)
        .bind(after)
        .bind(limit)
        .fetch_all(&mut *conn)
        .await
        .map_err(AegisError::Database)
}

/// Replace one stored ciphertext — compare-and-swap: only while the row still holds the
/// exact ciphertext that was read, so a value the live gateway rewrote mid-rotation is
/// never clobbered. `false` means it changed underneath (or is gone); a re-run sees it.
///
/// For an organisation email secret both `value.ciphertext` and `ciphertext` are JSON
/// text ([`StoredEmailSecret`]), compared as `jsonb` so the swap matches exactly the value
/// the walk read, plaintext or sealed.
pub async fn replace_encrypted_value(
    conn: &mut sqlx::PgConnection,
    column: EncryptedColumn,
    value: &EncryptedValue,
    ciphertext: &[u8],
) -> Result<bool> {
    let sql = match column {
        EncryptedColumn::ProviderCredentialKey => {
            "UPDATE provider_credentials SET encrypted_key = $4
             WHERE id = $1 AND org_id = $2 AND encrypted_key = $3"
        }
        EncryptedColumn::ApiKeyCopy => {
            "UPDATE api_keys SET encrypted_key = $4
             WHERE id = $1 AND org_id = $2 AND encrypted_key = $3"
        }
        EncryptedColumn::SsoClientSecret => {
            "UPDATE sso_connections SET client_secret_encrypted = $4
             WHERE id = $1 AND org_id = $2 AND client_secret_encrypted = $3"
        }
        // `owner_id` is the user's own id for this column.
        EncryptedColumn::TotpSecret => {
            "UPDATE users SET totp_secret_encrypted = $4, updated_at = NOW()
             WHERE id = $1 AND id = $2 AND totp_secret_encrypted = $3"
        }
        EncryptedColumn::DurableCacheResponse => {
            "UPDATE cache_entries SET encrypted_response = $4
             WHERE id = $1 AND org_id = $2 AND encrypted_response = $3"
        }
        EncryptedColumn::CapturedPrompt => {
            "UPDATE captured_content SET prompt_encrypted = $4
             WHERE id = $1 AND org_id = $2 AND prompt_encrypted = $3"
        }
        EncryptedColumn::CapturedResponse => {
            "UPDATE captured_content SET response_encrypted = $4
             WHERE id = $1 AND org_id = $2 AND response_encrypted = $3"
        }
        // `owner_id` is the organisation's own id for these two.
        EncryptedColumn::OrgSmtpPassword => {
            "UPDATE organizations
             SET settings = jsonb_set(settings, '{email,smtp_password}',
                                      convert_from($4, 'UTF8')::jsonb)
             WHERE id = $1 AND id = $2
               AND settings->'email'->'smtp_password' = convert_from($3, 'UTF8')::jsonb"
        }
        EncryptedColumn::OrgResendApiKey => {
            "UPDATE organizations
             SET settings = jsonb_set(settings, '{email,resend_api_key}',
                                      convert_from($4, 'UTF8')::jsonb)
             WHERE id = $1 AND id = $2
               AND settings->'email'->'resend_api_key' = convert_from($3, 'UTF8')::jsonb"
        }
    };
    let result = sqlx::query(sql)
        .bind(value.id)
        .bind(value.owner_id)
        .bind(&value.ciphertext)
        .bind(ciphertext)
        .execute(&mut *conn)
        .await
        .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

/// Delete one durable-cache row, compare-and-swap like [`replace_encrypted_value`].
///
/// What a rotation does with cache rows instead of re-encrypting them: they are
/// regenerable (a deleted entry costs one upstream call the next time the question
/// repeats), and cached customer prompts and answers sealed under a key being retired —
/// usually because it leaked — are data worth shedding, not carrying forward.
pub async fn delete_cache_entry_if_unchanged(
    conn: &mut sqlx::PgConnection,
    value: &EncryptedValue,
) -> Result<bool> {
    let result = sqlx::query(
        "DELETE FROM cache_entries WHERE id = $1 AND org_id = $2 AND encrypted_response = $3",
    )
    .bind(value.id)
    .bind(value.owner_id)
    .bind(&value.ciphertext)
    .execute(&mut *conn)
    .await
    .map_err(AegisError::Database)?;
    Ok(result.rows_affected() > 0)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Milliseconds to microseconds, saturating and NaN-safe.
///
/// The gateway overhead column is a scaled integer, so the float never reaches the
/// database. A non-finite reading — which would mean the clock misbehaved — is recorded as
/// zero rather than rejecting a usage record and losing the billing row entirely.
fn microseconds(millis: f64) -> i32 {
    if !millis.is_finite() || millis <= 0.0 {
        return 0;
    }
    (millis * 1_000.0).round().min(i32::MAX as f64) as i32
}

/// A 0.0..=1.0 score to thousandths, clamped.
fn thousandths(score: f32) -> i16 {
    if !score.is_finite() {
        return 0;
    }
    (score.clamp(0.0, 1.0) * 1_000.0).round() as i16
}

/// Turn a unique-constraint violation into a readable 400 rather than a 500.
fn map_unique_violation(message: &'static str) -> impl Fn(sqlx::Error) -> AegisError {
    move |error| match &error {
        sqlx::Error::Database(db) if db.code().as_deref() == Some("23505") => {
            AegisError::BadRequest(message.to_string())
        }
        _ => AegisError::Database(error),
    }
}

/// Money helper: read a micro-cent column as [`MicroCents`].
pub fn micro_cents(value: i64) -> MicroCents {
    MicroCents(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_usability_covers_revocation_and_expiry() {
        let base = ApiKey {
            id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            team_id: None,
            assigned_to_user_id: None,
            name: "test".into(),
            key_prefix: "aegis_sk_abcdefg".into(),
            key_hash: "hash".into(),
            rate_limit_per_minute: 60,
            monthly_budget_mc: None,
            allowed_models: None,
            last_used_at: None,
            expires_at: None,
            revoked_at: None,
            created_at: Utc::now(),
            default_routing_mode: None,
            encrypted_key: None,
            can_reveal: false,
        };
        assert!(base.is_usable());

        let revoked = ApiKey {
            revoked_at: Some(Utc::now()),
            ..base.clone()
        };
        assert!(!revoked.is_usable());

        let expired = ApiKey {
            expires_at: Some(Utc::now() - chrono::Duration::hours(1)),
            ..base.clone()
        };
        assert!(!expired.is_usable());

        let future = ApiKey {
            expires_at: Some(Utc::now() + chrono::Duration::hours(1)),
            ..base
        };
        assert!(future.is_usable());
    }

    #[test]
    fn allowlists_parse_from_jsonb() {
        let key = ApiKey {
            id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            team_id: None,
            assigned_to_user_id: None,
            name: "k".into(),
            key_prefix: "p".into(),
            key_hash: "h".into(),
            rate_limit_per_minute: 60,
            monthly_budget_mc: None,
            allowed_models: Some(serde_json::json!(["gpt-4o", "gpt-4o-mini"])),
            last_used_at: None,
            expires_at: None,
            revoked_at: None,
            created_at: Utc::now(),
            default_routing_mode: None,
            encrypted_key: None,
            can_reveal: false,
        };
        assert_eq!(
            key.allowed_model_list(),
            Some(vec!["gpt-4o".to_string(), "gpt-4o-mini".to_string()])
        );

        let unrestricted = ApiKey {
            allowed_models: None,
            ..key.clone()
        };
        assert_eq!(unrestricted.allowed_model_list(), None);

        // A malformed value must not be read as "allow nothing", which would break every
        // request for that key.
        let malformed = ApiKey {
            allowed_models: Some(serde_json::json!("oops")),
            ..key
        };
        assert_eq!(malformed.allowed_model_list(), None);
    }

    #[test]
    fn credentials_never_serialize_their_ciphertext() {
        // The `#[serde(skip)]` that keeps encrypted keys out of API responses.
        let credential = ProviderCredential {
            id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            provider: "openai".into(),
            encrypted_key: b"super secret ciphertext".to_vec(),
            key_hint: Some("...abcd".into()),
            base_url: None,
            label: Some("prod".into()),
            is_default: true,
            last_tested_at: None,
            last_test_ok: None,
            created_at: Utc::now(),
        };
        let json = serde_json::to_string(&credential).unwrap();
        assert!(!json.contains("ciphertext"), "{json}");
        assert!(!json.contains("encrypted_key"), "{json}");
        assert!(json.contains("...abcd"), "the display hint should survive");
    }

    #[test]
    fn users_never_serialize_their_password_hash() {
        let user = User {
            id: Uuid::new_v4(),
            email: "a@b.com".into(),
            email_verified_at: None,
            password_hash: Some("$argon2id$v=19$m=19456,t=2,p=1$abc$def".into()),
            name: None,
            avatar_url: None,
            is_admin: false,
            totp_enabled: false,
            disabled_at: None,
            created_at: Utc::now(),
            onboarding_completed_at: None,
        };
        let json = serde_json::to_string(&user).unwrap();
        assert!(!json.contains("argon2"), "{json}");
        assert!(!json.contains("password"), "{json}");
    }

    #[test]
    fn org_savings_rate_is_never_negative() {
        let org = Organization {
            id: Uuid::new_v4(),
            name: "n".into(),
            slug: "s".into(),
            plan: "pro".into(),
            savings_share_bp: -100,
            billing_email: None,
            zero_retention: false,
            content_capture: false,
            region: "eu-central".into(),
            stripe_customer_id: None,
            created_at: Utc::now(),
            default_routing_mode: None,
            default_rate_limit_per_minute: None,
            default_key_budget_mc: None,
            allow_key_reveal: None,
        };
        assert_eq!(org.savings_share_basis_points(), 0);
        assert!(org.caching_allowed());
    }

    #[test]
    fn zero_retention_orgs_disallow_caching() {
        let org = Organization {
            id: Uuid::new_v4(),
            name: "n".into(),
            slug: "s".into(),
            plan: "enterprise".into(),
            savings_share_bp: 1000,
            billing_email: None,
            zero_retention: true,
            content_capture: false,
            region: "eu-central".into(),
            stripe_customer_id: None,
            created_at: Utc::now(),
            default_routing_mode: None,
            default_rate_limit_per_minute: None,
            default_key_budget_mc: None,
            allow_key_reveal: Some(false),
        };
        assert!(!org.caching_allowed());
    }

    #[test]
    fn an_unloaded_reveal_setting_is_omitted_not_reported_as_off() {
        // Most organisation queries do not select allow_key_reveal; a response built from
        // one of them must not tell the dashboard "reveal is off" when it simply does not
        // know (audit A-008).
        let mut org = Organization {
            id: Uuid::new_v4(),
            name: "n".into(),
            slug: "s".into(),
            plan: "team".into(),
            savings_share_bp: 1500,
            billing_email: None,
            zero_retention: false,
            content_capture: false,
            region: "eu-central".into(),
            stripe_customer_id: None,
            created_at: Utc::now(),
            default_routing_mode: None,
            default_rate_limit_per_minute: None,
            default_key_budget_mc: None,
            allow_key_reveal: None,
        };
        let json = serde_json::to_value(&org).unwrap();
        assert!(json.get("allow_key_reveal").is_none(), "{json}");

        org.allow_key_reveal = Some(true);
        let json = serde_json::to_value(&org).unwrap();
        assert_eq!(json["allow_key_reveal"], true);
    }

    #[test]
    fn key_copy_schemes_round_trip_and_reject_unknown_values() {
        for scheme in [KeyCopyScheme::LegacyGlobal, KeyCopyScheme::Tenant] {
            assert_eq!(KeyCopyScheme::from_i16(scheme.as_i16()), Some(scheme));
        }
        // The values migration 0025 documents and its CHECK constraint admits.
        assert_eq!(KeyCopyScheme::LegacyGlobal.as_i16(), 1);
        assert_eq!(KeyCopyScheme::Tenant.as_i16(), 2);
        assert_eq!(KeyCopyScheme::from_i16(0), None);
        assert_eq!(KeyCopyScheme::from_i16(3), None);
    }

    #[test]
    fn every_encrypted_column_is_walked_once_with_a_distinct_name() {
        let names: std::collections::HashSet<&str> =
            EncryptedColumn::ALL.iter().map(|c| c.name()).collect();
        assert_eq!(names.len(), EncryptedColumn::ALL.len());
        // The columns the schema declares encrypted (migrations 0001, 0004, 0018), and the
        // two organisation email secrets inside `organizations.settings` (audit A-056).
        for expected in [
            "provider_credentials.encrypted_key",
            "api_keys.encrypted_key",
            "sso_connections.client_secret_encrypted",
            "users.totp_secret_encrypted",
            "cache_entries.encrypted_response",
            "captured_content.prompt_encrypted",
            "captured_content.response_encrypted",
            "organizations.settings.email.smtp_password",
            "organizations.settings.email.resend_api_key",
        ] {
            assert!(names.contains(expected), "{expected} is not rotated");
        }
        // Only the two JSON-embedded secrets are walked as JSON text.
        let json: Vec<_> = EncryptedColumn::ALL
            .iter()
            .filter(|c| c.holds_email_secret())
            .collect();
        assert_eq!(
            json,
            [
                &EncryptedColumn::OrgSmtpPassword,
                &EncryptedColumn::OrgResendApiKey
            ]
        );
    }

    // -----------------------------------------------------------------------
    // A-056: organisation email secrets are sealed under the tenant key
    // -----------------------------------------------------------------------

    const ORG: &str = "11111111-1111-1111-1111-111111111111";

    #[test]
    fn a056_a_sealed_email_secret_opens_only_under_its_tenant_key_and_never_shows_the_secret() {
        let master = [7u8; 32];
        let keys = MasterKeys::single(&master);
        let secret = "smtp-app-password-a056";
        let sealed = StoredEmailSecret::seal(keys, ORG, secret.as_bytes()).unwrap();

        let stored = String::from_utf8(sealed.to_json().unwrap()).unwrap();
        assert!(!stored.contains(secret), "{stored}");
        assert!(stored.contains("\"v\":1"), "{stored}");

        // Round trip through the stored text, the way the database hands it back.
        let parsed = StoredEmailSecret::from_json(stored.as_bytes()).unwrap();
        assert_eq!(parsed.open(keys, ORG).as_deref(), Some(secret));
        assert_eq!(parsed.plaintext(), None);

        // Under the tenant key: not the raw master key, not another organisation's key.
        let blob = parsed.sealed_blob().unwrap();
        assert_eq!(
            crate::crypto::decrypt(&crate::crypto::derive_tenant_key(&master, ORG), &blob).unwrap(),
            secret.as_bytes()
        );
        assert!(crate::crypto::decrypt(&master, &blob).is_err());
        assert_eq!(
            parsed.open(keys, "22222222-2222-2222-2222-222222222222"),
            None
        );
        assert_eq!(parsed.open(MasterKeys::single(&[8u8; 32]), ORG), None);
    }

    #[test]
    fn a056_a_legacy_plaintext_email_secret_is_read_but_can_never_be_written_back() {
        let keys_master = [7u8; 32];
        let keys = MasterKeys::single(&keys_master);
        // Exactly what a pre-A-056 gateway stored: the secret as a JSON string.
        let legacy = StoredEmailSecret::from_json(b"\"re_legacy_plaintext_key\"").unwrap();
        assert_eq!(legacy.plaintext(), Some("re_legacy_plaintext_key"));
        assert_eq!(
            legacy.open(keys, ORG).as_deref(),
            Some("re_legacy_plaintext_key")
        );
        assert!(legacy.sealed_blob().is_none());
        assert!(
            legacy.to_json().is_err(),
            "serializing a plaintext secret must fail, so no path can store one"
        );
    }

    #[test]
    fn a056_an_unknown_email_secret_form_is_unreadable_and_kept_as_it_is() {
        let keys_master = [7u8; 32];
        let keys = MasterKeys::single(&keys_master);
        for stored in [
            &br#"{"v": 2, "ciphertext": "AAAA"}"#[..],
            br#"{"v": 1, "ciphertext": "not base64!"}"#,
            br#"{"something": "else"}"#,
            b"42",
        ] {
            let secret = StoredEmailSecret::from_json(stored).unwrap();
            assert_eq!(
                secret.open(keys, ORG),
                None,
                "{}",
                String::from_utf8_lossy(stored)
            );
            assert_eq!(secret.plaintext(), None);
        }
        // Kept byte for byte (as JSON) when a save leaves it alone.
        let unknown = StoredEmailSecret::from_json(br#"{"v": 2, "ciphertext": "AAAA"}"#).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&unknown.to_json().unwrap()).unwrap(),
            serde_json::json!({"v": 2, "ciphertext": "AAAA"})
        );
    }

    #[test]
    fn a056_stored_email_settings_parse_every_legacy_shape_and_seal_their_plaintext() {
        let keys_master = [7u8; 32];
        let keys = MasterKeys::single(&keys_master);
        // A pre-A-056 document, `null` for the unused secret exactly as that code wrote it.
        let legacy: StoredEmailSettings = serde_json::from_value(serde_json::json!({
            "provider": "smtp",
            "smtp_host": "smtp.example.test",
            "smtp_port": 587,
            "smtp_username": "mailer",
            "smtp_password": "legacy-smtp-password",
            "smtp_secure": "starttls",
            "from_email": "Aegis <noreply@example.test>",
            "resend_api_key": null,
        }))
        .unwrap();
        assert!(legacy.holds_plaintext());
        assert!(legacy.resend_api_key.is_none());

        let sealed = legacy.clone().sealed(keys, ORG).unwrap();
        assert!(!sealed.holds_plaintext());
        let document = serde_json::to_string(&sealed).unwrap();
        assert!(!document.contains("legacy-smtp-password"), "{document}");

        let org: Uuid = ORG.parse().unwrap();
        let opened = sealed.opened(keys, org);
        assert_eq!(
            opened.smtp_password.as_deref(),
            Some("legacy-smtp-password")
        );
        assert_eq!(opened.smtp_host.as_deref(), Some("smtp.example.test"));
        assert_eq!(opened.resend_api_key, None);

        // A document still holding plaintext refuses to serialize at all.
        assert!(serde_json::to_value(&legacy).is_err());
    }

    #[test]
    fn a056_decrypted_email_settings_never_print_their_secrets() {
        let settings = OrgEmailSettings {
            provider: Some("resend".into()),
            smtp_password: Some("smtp-secret-a056".into()),
            resend_api_key: Some("re_secret_a056".into()),
            ..OrgEmailSettings::default()
        };
        let printed = format!("{settings:?}");
        assert!(!printed.contains("smtp-secret-a056"), "{printed}");
        assert!(!printed.contains("re_secret_a056"), "{printed}");
        assert!(printed.contains("resend_api_key_set: true"), "{printed}");

        let legacy = StoredEmailSecret::Plaintext("plain-a056".into());
        assert!(!format!("{legacy:?}").contains("plain-a056"));
        let value = EncryptedValue {
            id: Uuid::nil(),
            owner_id: Uuid::nil(),
            ciphertext: b"\"plain-a056\"".to_vec(),
            scheme: None,
        };
        assert!(!format!("{value:?}").contains("plain-a056"));
    }

    /// Every string literal of 20 characters or more in `body` — in this file, the SQL.
    ///
    /// Checking the whole function body instead is meaningless: it contains `org_id: Uuid`
    /// in the signature and `.bind(org_id)` below it, so a test asking whether the *body*
    /// mentions `org_id` passes for every function whether its SQL constrains by tenant or
    /// not. An earlier version of this test did exactly that, and passed when a
    /// deliberately leaky `SELECT id FROM api_keys WHERE revoked_at IS NULL` was injected
    /// to check it.
    fn sql_literals(body: &str) -> String {
        let mut out = String::new();
        let mut chars = body.chars();
        while let Some(c) = chars.next() {
            if c != '"' {
                continue;
            }
            let mut literal = String::new();
            let mut escaped = false;
            for c in chars.by_ref() {
                if escaped {
                    literal.push(c);
                    escaped = false;
                    continue;
                }
                match c {
                    '\\' => escaped = true,
                    '"' => break,
                    _ => literal.push(c),
                }
            }
            if literal.len() >= 20 {
                out.push(' ');
                out.push_str(&literal);
            }
        }
        out
    }

    #[test]
    fn every_tenant_scoped_query_names_org_id() {
        // A structural check on this file: any function handed an `org_id` must bind it and
        // its SQL must constrain by tenant. Catches the "forgot the WHERE clause" class of
        // bug at the point where it would otherwise become a cross-tenant leak.
        //
        // The list is *derived from the source*. It used to be 24 names written out here,
        // so a newly added tenant-scoped function went unchecked until somebody remembered
        // to add it — while `docs/compliance/security-whitepaper.md` told readers this test
        // "reads the repository's own source and fails if a tenant query is added without
        // an `org_id` predicate" and that "convention is not relied on; the build enforces
        // it". Deriving the list makes that claim true and raises coverage from 24
        // functions to every one that takes an `org_id`.
        let source = include_str!("repo.rs");

        // Queries handed an `org_id` that deliberately do not constrain by it, with the
        // reason. Anything not named here must, or this test fails.
        const DELIBERATELY_UNCONSTRAINED: &[&str] = &[
            // Looks an organisation up by its own primary key: the same boundary, one
            // column over.
            "find_org",
            // Staff-only by design — the platform audit log spans organisations, and
            // reaching it requires `is_admin`, enforced at the route.
            "list_audit_logs_all_orgs",
        ];

        let mut checked = Vec::new();
        for (at, _) in source.match_indices("pub async fn ") {
            let after = &source[at..];
            let Some(sig_end) = after.find('{') else {
                continue;
            };
            let signature = &after[..sig_end];
            if !signature.contains("org_id: Uuid") {
                continue;
            }
            let name = signature["pub async fn ".len()..]
                .split('(')
                .next()
                .unwrap_or_default()
                .trim();
            if DELIBERATELY_UNCONSTRAINED.contains(&name) {
                continue;
            }
            let body = &after[..after.find("\n}").unwrap_or(after.len())];

            // The value must reach the statement at all.
            assert!(
                body.contains(".bind(org_id)") || body.contains(".bind(&org_id)"),
                "{name} takes an org_id but never binds it into its statement"
            );

            // And the statement itself must constrain by tenant: a `WHERE org_id = $n`
            // filter, an INSERT whose column list carries `org_id` (so the row is written
            // into the tenant and the uniqueness constraint is per tenant), a membership
            // join on the user, or a query against `organizations` keyed by that table's
            // own primary key — which *is* the org id (`update_org_plan`,
            // `get_org_email_settings`, `key_reveal_allowed` and three others).
            let sql = sql_literals(body);
            let constrains = sql.contains("org_id = $")
                || sql.contains("(org_id,")
                || sql.contains("org_id,")
                || sql.contains(" org_id ")
                || sql.contains("org_id)")
                || sql.contains("m.user_id = $")
                || (sql.contains("organizations") && sql.contains("WHERE id = $1"));
            assert!(
                constrains,
                "{name} binds an org_id but its SQL never constrains by tenant — possible \
                 cross-tenant read or write. If that is deliberate, add it to \
                 DELIBERATELY_UNCONSTRAINED with the reason. SQL seen:{sql}"
            );
            checked.push(name.to_string());
        }

        // The derivation must find things: a matcher that silently found nothing would make
        // this test pass while checking nothing. 24 is what the old hardcoded list covered,
        // so coverage can never quietly fall below it.
        assert!(
            checked.len() >= 24,
            "only {} tenant-scoped functions were discovered, fewer than the 24 the old \
             hardcoded list covered — the derivation is broken: {:?}",
            checked.len(),
            checked
        );
    }

    #[test]
    fn overhead_is_stored_as_microseconds() {
        assert_eq!(microseconds(0.371), 371);
        assert_eq!(microseconds(1.0), 1_000);
        assert_eq!(microseconds(0.0), 0);
        // A misbehaving clock must not cost us the billing row: non-finite and negative
        // readings record as zero rather than failing the insert.
        assert_eq!(microseconds(-1.0), 0);
        assert_eq!(microseconds(f64::NAN), 0);
        assert_eq!(microseconds(f64::INFINITY), 0);
        // A finite but absurd reading saturates instead of wrapping negative.
        assert_eq!(microseconds(1e30), i32::MAX);
    }

    #[test]
    fn complexity_is_stored_as_thousandths() {
        assert_eq!(thousandths(0.0), 0);
        assert_eq!(thousandths(0.371), 371);
        assert_eq!(thousandths(1.0), 1_000);
        // Out-of-range scores are clamped, never stored as a constraint violation.
        assert_eq!(thousandths(1.5), 1_000);
        assert_eq!(thousandths(-0.5), 0);
        assert_eq!(thousandths(f32::NAN), 0);
    }
}
