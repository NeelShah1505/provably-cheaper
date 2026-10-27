//! The management API — everything under `/api`.
//!
//! `MASTER_BUILD.md` Part 6. Three rules hold across every handler here:
//!
//! 1. **Org-scoped.** The organisation comes from the authenticated context, never from
//!    the request body or a path parameter. A caller cannot name someone else's org
//!    because there is nowhere to put the name.
//! 2. **Audit-logged on mutation.** Key creation, revocation, credential changes, policy
//!    edits, budget changes, and membership changes all append to `audit_logs`.
//! 3. **Write authority is role-gated.** API keys can drive the gateway but cannot
//!    administer the organisation, so a leaked key cannot raise its own budget or mint
//!    new keys.

use crate::crypto;
use crate::db::repo;
use crate::error::{AegisError, Result};
use crate::middleware::auth::{self, AuthContext};
use crate::middleware::client_ip::ClientIp;
use crate::middleware::rate_limit;
use crate::middleware::ssrf_guard;
use crate::money::{savings_share_basis_points, MicroCents};
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Authenticate and require write authority.
pub(crate) async fn require_writer(state: &AppState, headers: &HeaderMap) -> Result<AuthContext> {
    let context = auth::authenticate_management(state, headers).await?;
    if !context.can_write() {
        return Err(AegisError::Forbidden(
            "this action requires an owner or admin role. API keys cannot administer an \
             organisation."
                .into(),
        ));
    }
    Ok(context)
}

/// Authenticate and require key management authority (owner or admin only).
async fn require_key_writer(state: &AppState, headers: &HeaderMap) -> Result<AuthContext> {
    let context = auth::authenticate_management(state, headers).await?;
    let role = context.role.as_deref().unwrap_or("");
    if !matches!(role, "owner" | "admin") {
        return Err(AegisError::Forbidden(
            "this action requires an owner or admin role. Team members can request keys via the key request workflow.".into(),
        ));
    }
    Ok(context)
}

/// Authenticate and require read authority.
async fn require_reader(state: &AppState, headers: &HeaderMap) -> Result<AuthContext> {
    let context = auth::authenticate_management(state, headers).await?;
    if !context.can_read() {
        return Err(AegisError::Forbidden("insufficient permissions".into()));
    }
    Ok(context)
}

/// Require that the calling organisation's effective plan includes `feature`, on top of
/// whatever role check already ran (`require_writer`, most often — a plan restriction and a
/// role restriction are independent: a Free-plan owner is still an owner, just not on a
/// plan that includes this).
///
/// Returns `AegisError::PlanRestricted` (403, carrying an `upgrade_url`) rather than
/// silently allowing a write the dashboard would never have shown a control for. Before
/// this existed, nothing on the backend checked plan at all for any of the endpoints that
/// call this — hiding the page in the UI was the only restriction, which any direct API
/// call bypassed entirely. See `billing::features` for the plan/feature mapping.
pub(crate) async fn require_plan_feature(
    state: &AppState,
    org_id: Uuid,
    feature: crate::billing::features::Feature,
) -> Result<()> {
    let org = repo::find_org(state.db()?, org_id)
        .await?
        .ok_or_else(|| AegisError::NotFound("organisation not found".into()))?;
    // The effective plan (the stored plan raised to AEGIS_PLAN_FLOOR), never the
    // environment. This used to return Ok for every Dev and SelfHosted deployment, and an
    // unset AEGIS_ENV meant Dev — so a cloud deploy missing that one variable enforced no
    // plan at all (audit A-006). A self-hosted install unlocks features with an explicit
    // floor instead.
    if crate::billing::features::plan_includes(state.config.effective_plan(&org.plan), feature) {
        Ok(())
    } else {
        Err(AegisError::PlanRestricted {
            feature: feature.as_str().to_string(),
            required_plan: feature.min_plan().as_str().to_string(),
        })
    }
}

/// The shared guard for every project(team)-scoped endpoint.
///
/// Org owner/admin may access any team in their organisation. A team **lead**
/// (`team_memberships.role = 'lead'`) may access only the team(s) they lead. Everyone
/// else — an ordinary org member, a lead of a *different* team, a caller from another
/// organisation entirely — gets **404, not 403**: a project-scoped resource must not even
/// confirm it exists to someone with no standing to ask.
///
/// This exists as one function, called at the top of every project-scoped handler, per
/// IG-1 §1.4: a handler that hand-rolled this check inline instead is exactly the shape of
/// bug that let scope checks silently drift out of sync across endpoints before.
async fn assert_project_access(
    state: &AppState,
    context: &AuthContext,
    team_id: Uuid,
) -> Result<()> {
    let pool = state.db()?;
    if !repo::team_belongs_to_org(pool, team_id, context.org_id).await? {
        return Err(AegisError::NotFound("project not found".into()));
    }
    if context.can_write() {
        // Org owner/admin.
        return Ok(());
    }
    let Some(user_id) = context.user_id else {
        return Err(AegisError::NotFound("project not found".into()));
    };
    match repo::role_in_team(pool, team_id, user_id).await? {
        Some(_) => Ok(()),
        None => Err(AegisError::NotFound("project not found".into())),
    }
}

/// Project lead or organisation owner/admin authority. Used for actions like
/// allocating project tokens or editing member limits.
async fn assert_project_lead_or_writer(
    state: &AppState,
    context: &AuthContext,
    team_id: Uuid,
) -> Result<()> {
    let pool = state.db()?;
    if !repo::team_belongs_to_org(pool, team_id, context.org_id).await? {
        return Err(AegisError::NotFound("project not found".into()));
    }
    if context.can_write() {
        return Ok(());
    }
    let Some(user_id) = context.user_id else {
        return Err(AegisError::NotFound("project not found".into()));
    };
    match repo::role_in_team(pool, team_id, user_id).await? {
        Some(role) if role == "lead" => Ok(()),
        _ => Err(AegisError::Forbidden(
            "only a project lead or organisation admin can manage member allocations".into(),
        )),
    }
}

/// Record a mutation in the audit log.
///
/// A failure here is logged but never propagated: an audit write must not undo the action
/// it describes. A gap in the log is recoverable; a half-applied key rotation is not.
pub(crate) async fn audit(
    state: &AppState,
    context: &AuthContext,
    action: &str,
    resource_type: &str,
    resource_id: Option<Uuid>,
    metadata: Option<serde_json::Value>,
) {
    let Some(pool) = state.db.as_ref() else {
        return;
    };
    if let Err(e) = repo::write_audit_log(
        pool,
        context.org_id,
        context.user_id,
        action,
        resource_type,
        resource_id,
        metadata,
    )
    .await
    {
        tracing::error!(error = %e, action, "audit log write failed");
    }
}

/// Wrap a handler result into a response.
fn respond<T: Serialize>(status: StatusCode, body: T) -> Response {
    (status, Json(body)).into_response()
}

// ---------------------------------------------------------------------------
// Auth
// ---------------------------------------------------------------------------

/// `POST /api/auth/signup`
#[derive(Debug, Deserialize)]
pub struct SignupRequest {
    pub email: String,
    pub password: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub org_name: Option<String>,
}

/// Minimum password length.
///
/// Length is the only requirement. Composition rules (a digit, a symbol, a capital) push
/// people toward `Password1!` and are worse than a longer passphrase; NIST dropped them
/// for the same reason.
pub const MIN_PASSWORD_LENGTH: usize = 12;

/// Resolve the plan a new organisation starts on, and the paid plan (if any) the user
/// asked for but has not paid for yet.
///
/// Only the deployment default and `free` can be granted at signup. Any other requested
/// plan comes back as the intended plan, for checkout. Unknown values are ignored.
pub fn signup_plan(requested: Option<&str>, default_plan: &str) -> (String, Option<String>) {
    let requested = requested
        .map(|p| p.trim().to_ascii_lowercase())
        .filter(|p| matches!(p.as_str(), "free" | "pro" | "team" | "enterprise"));
    match requested {
        Some(p) if p == "free" || p == default_plan => (p, None),
        Some(paid) => (default_plan.to_string(), Some(paid)),
        None => (default_plan.to_string(), None),
    }
}

/// Validate an email address well enough to reject obvious junk.
///
/// Deliberately not a full RFC 5322 implementation: the only authoritative test of an
/// address is whether mail to it arrives, which the verification email already performs.
pub fn is_plausible_email(email: &str) -> bool {
    let email = email.trim();
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !email.contains(' ')
        && email.len() <= 254
}

/// Derive an organisation slug from an email address.
/// Shared sanitisation for both `slug_from_email` and `slug_from_name`: lowercase
/// alphanumeric, everything else collapsed to a dash, trimmed, `"org"` if nothing usable
/// survives.
fn sanitize_slug_part(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-');
    if trimmed.is_empty() {
        "org".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn slug_from_email(email: &str, suffix: &str) -> String {
    let local = email.split('@').next().unwrap_or("org");
    format!("{}-{suffix}", sanitize_slug_part(local))
}

/// Same idea, for an admin-chosen tenant name rather than an email's local part — used by
/// `admin::create_org`, where there is no email to derive a slug from until (or unless) an
/// owner is invited.
pub(crate) fn slug_from_name(name: &str, suffix: &str) -> String {
    format!("{}-{suffix}", sanitize_slug_part(name))
}

/// `POST /api/auth/signup`
pub async fn signup(
    State(state): State<AppState>,
    client_ip: ClientIp,
    Json(request): Json<SignupRequest>,
) -> Response {
    match do_signup(&state, client_ip, request).await {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

async fn do_signup(
    state: &AppState,
    client_ip: ClientIp,
    request: SignupRequest,
) -> Result<Response> {
    // Unauthenticated endpoints are IP-limited: Cloudflare stops volumetric abuse, this
    // stops the slow grind that stays under a WAF threshold. Keyed on the address
    // `ClientIp` verified, never on a header the caller can rewrite per attempt (audit
    // A-007).
    let limit = rate_limit::check_ip(state.store.as_ref(), &client_ip.rate_limit_key(), 10).await?;
    if !limit.allowed {
        return Err(limit.into_error());
    }

    if !is_plausible_email(&request.email) {
        return Err(AegisError::BadRequest("enter a valid email address".into()));
    }
    if request.password.chars().count() < MIN_PASSWORD_LENGTH {
        return Err(AegisError::BadRequest(format!(
            "password must be at least {MIN_PASSWORD_LENGTH} characters"
        )));
    }

    let pool = state.db()?;
    let password_hash = crypto::hash_password(&request.password)?;
    let user = repo::create_user(
        pool,
        &request.email,
        Some(&password_hash),
        request.name.as_deref(),
    )
    .await?;

    // Every signup gets a personal organisation, so a new user has somewhere to put keys
    // immediately rather than being asked to make a decision before seeing the product.
    let slug = slug_from_email(&request.email, &user.id.simple().to_string()[..8]);
    let org_name = request
        .org_name
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| request.name.clone().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| {
            request
                .email
                .split('@')
                .next()
                .unwrap_or("Personal")
                .to_string()
        });
    // The plan a signup *asks for* is only an intention. A paid plan is granted by billing
    // (a completed checkout) or by a platform admin — never by a field in an
    // unauthenticated request body. Accepting it verbatim, with an `enterprise` default,
    // made every self-serve signup a free Enterprise org (audit A-002). New orgs start on
    // the deployment's configured default (`free` unless an operator sets
    // `AEGIS_DEFAULT_PLAN`, e.g. a single-company self-hosted install), and the response
    // tells the dashboard which paid plan to send the user to checkout for.
    let (plan, intended_plan) =
        signup_plan(request.plan.as_deref(), &state.config.default_org_plan);

    let org = repo::create_org_with_owner(pool, &org_name, &slug, &plan, user.id).await?;

    let session = crypto::generate_session_token();
    repo::create_session(
        pool,
        user.id,
        &session.hash,
        Utc::now() + Duration::seconds(auth::SESSION_DURATION.as_secs() as i64),
    )
    .await?;

    let _ = repo::write_audit_log(
        pool,
        org.id,
        Some(user.id),
        "user.signup",
        "user",
        Some(user.id),
        None,
    )
    .await;

    let mut response = respond(
        StatusCode::CREATED,
        serde_json::json!({
            "user": user,
            "organization": org,
            // Present only when the user picked a paid plan the org does not have yet:
            // the dashboard sends them to checkout for it.
            "intended_plan": intended_plan,
        }),
    );
    if let Ok(cookie) = auth::session_cookie(&session.plaintext, &state.config).parse() {
        response
            .headers_mut()
            .insert(axum::http::header::SET_COOKIE, cookie);
    }
    Ok(response)
}

/// `POST /api/auth/login`
#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub email: String,
    pub password: String,
    /// Required when the account has TOTP enabled. Absent for every account that does
    /// not, which is most of them — this field does not change the shape of an ordinary
    /// login.
    #[serde(default)]
    pub totp_code: Option<String>,
}

/// `POST /api/auth/login`
pub async fn login(
    State(state): State<AppState>,
    client_ip: ClientIp,
    Json(request): Json<LoginRequest>,
) -> Response {
    match do_login(&state, client_ip, request).await {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

async fn do_login(
    state: &AppState,
    client_ip: ClientIp,
    request: LoginRequest,
) -> Result<Response> {
    // Same reasoning as signup's limit. A caller that could name its own address here
    // could guess passwords without ever meeting this limit (audit A-007).
    let limit = rate_limit::check_ip(state.store.as_ref(), &client_ip.rate_limit_key(), 20).await?;
    if !limit.allowed {
        return Err(limit.into_error());
    }

    let pool = state.db()?;
    let user = repo::find_user_by_email(pool, &request.email).await?;

    // One message for every failure mode. Distinguishing "no such account" from "wrong
    // password" turns the login form into an account-enumeration oracle.
    let invalid = || AegisError::Unauthorized("invalid email or password".into());

    let Some(user) = user else {
        // Hash anyway, so a missing account and a wrong password take the same time.
        let _ = crypto::hash_password(&request.password);
        return Err(invalid());
    };

    let Some(stored_hash) = &user.password_hash else {
        return Err(invalid());
    };
    if !crypto::verify_password(&request.password, stored_hash) {
        return Err(invalid());
    }
    if !user.is_active() {
        return Err(AegisError::Forbidden(
            "this account has been disabled".into(),
        ));
    }

    // Two-factor. The algorithm (`enterprise::totp`), the schema columns, and this exact
    // check were all previously unconnected: `totp_enabled` was read onto `User` but
    // nothing in the login path looked at it, so a stolen password was fully sufficient
    // regardless of whether the account owner believed 2FA protected them. Found in the
    // enterprise readiness audit.
    if user.totp_enabled {
        let encrypted_secret = repo::get_totp_secret(pool, user.id).await?.ok_or_else(|| {
            // totp_enabled with no secret is a data inconsistency, not a normal
            // "no code supplied" case — enable_totp is only ever called right after a
            // secret is confirmed. Fail closed rather than silently skip the check.
            tracing::error!(user_id = %user.id, "totp_enabled but no secret is stored");
            AegisError::Internal("account's two-factor configuration is inconsistent".into())
        })?;
        // The user key re-derived from every configured master key (audit A-039), so a
        // rotation in progress never locks a 2FA account out.
        let secret = state
            .config
            .master_keys()
            .decrypt(
                crypto::KeyScope::User(&user.id.to_string()),
                &encrypted_secret,
            )
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or_else(|| AegisError::Internal("could not decrypt TOTP secret".into()))?;

        let code = request.totp_code.as_deref().unwrap_or_default();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if !crate::enterprise::totp::verify_code(&secret, code, now) {
            // Same status as a wrong password (see AegisError::TotpRequired's own doc
            // comment) — the client distinguishes the two by error.type, not by whether a
            // guessed password alone gets a different response than a right one.
            return Err(AegisError::TotpRequired);
        }
    }

    let session = crypto::generate_session_token();
    repo::create_session(
        pool,
        user.id,
        &session.hash,
        Utc::now() + Duration::seconds(auth::SESSION_DURATION.as_secs() as i64),
    )
    .await?;

    let organizations = repo::list_orgs_for_user(pool, user.id).await?;

    let mut response = respond(
        StatusCode::OK,
        serde_json::json!({"user": user, "organizations": organizations}),
    );
    if let Ok(cookie) = auth::session_cookie(&session.plaintext, &state.config).parse() {
        response
            .headers_mut()
            .insert(axum::http::header::SET_COOKIE, cookie);
    }
    Ok(response)
}

/// `POST /api/auth/logout`
pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let (Some(token), Some(pool)) = (auth::extract_session_cookie(&headers), state.db.as_ref()) {
        let _ = repo::delete_session(pool, &crypto::hash_token(&token)).await;
    }

    let mut response = respond(StatusCode::OK, serde_json::json!({"ok": true}));
    if let Ok(cookie) = auth::clear_session_cookie(&state.config).parse() {
        response
            .headers_mut()
            .insert(axum::http::header::SET_COOKIE, cookie);
    }
    response
}

// ---------------------------------------------------------------------------
// Two-factor authentication (TOTP)
//
// Self-service on the caller's *own* account, deliberately not gated by organisation
// role: a member and an owner both have exactly the same reason to protect their own
// login, and there is no tenant-scoping question here at all — nothing here reads or
// writes another account's row.
// ---------------------------------------------------------------------------

/// Require a session (not an API key) and return the authenticated context.
///
/// TOTP protects an *account's login*, which an API key was never involved in issuing —
/// accepting one here would let a leaked API key, a strictly lower-privilege credential by
/// design, manage the very control meant to protect against a leaked credential.
async fn require_session(state: &AppState, headers: &HeaderMap) -> Result<AuthContext> {
    let context = auth::authenticate_management(state, headers).await?;
    if context.user_id.is_none() {
        return Err(AegisError::Forbidden(
            "two-factor settings require a dashboard session, not an API key".into(),
        ));
    }
    Ok(context)
}

/// `POST /api/auth/totp/enroll`
///
/// Generates a new secret and returns the provisioning URI and the raw secret (for manual
/// entry, the same one-time-reveal pattern as an API key). Enrollment does **not** turn
/// enforcement on — [`totp_confirm`] does, once the caller proves they can actually
/// generate a matching code. Storing and enabling in the same step would let a bare call
/// to this endpoint — no proof the caller has the authenticator app running — lock the
/// account's own owner out immediately.
pub async fn totp_enroll(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_session(&state, &headers).await?;
        let user_id = context.user_id.expect("checked by require_session");
        let pool = state.db()?;
        let user = repo::find_user_by_id(pool, user_id)
            .await?
            .ok_or_else(|| AegisError::Unauthorized("session user no longer exists".into()))?;

        let secret = crate::enterprise::totp::generate_secret();
        let user_key = crypto::derive_user_key(&state.config.master_key, &user_id.to_string());
        let encrypted = crypto::encrypt(&user_key, secret.as_bytes())?;
        repo::set_totp_secret(pool, user_id, &encrypted).await?;

        let uri = crate::enterprise::totp::provisioning_uri(&secret, &user.email, "Aegis");
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "secret": secret,
                "provisioning_uri": uri,
                "note": "scan provisioning_uri with an authenticator app, then POST the \
                         code it shows to /api/auth/totp/confirm to finish enabling \
                         two-factor. Enrolling again before confirming replaces this secret.",
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct TotpConfirmRequest {
    pub code: String,
}

/// `POST /api/auth/totp/confirm`
///
/// Proves the caller actually has the enrolled secret before enforcement turns on.
pub async fn totp_confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<TotpConfirmRequest>,
) -> Response {
    match async {
        let context = require_session(&state, &headers).await?;
        let user_id = context.user_id.expect("checked by require_session");
        let pool = state.db()?;

        let encrypted = repo::get_totp_secret(pool, user_id).await?.ok_or_else(|| {
            AegisError::BadRequest(
                "no TOTP secret is pending; call /api/auth/totp/enroll first".into(),
            )
        })?;
        let secret = state
            .config
            .master_keys()
            .decrypt(crypto::KeyScope::User(&user_id.to_string()), &encrypted)
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .ok_or_else(|| AegisError::Internal("could not decrypt TOTP secret".into()))?;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if !crate::enterprise::totp::verify_code(&secret, &request.code, now) {
            return Err(AegisError::Unauthorized(
                "that code does not match — check the time on your device and try again".into(),
            ));
        }

        repo::enable_totp(pool, user_id).await?;
        audit(
            &state,
            &context,
            "totp.enabled",
            "user",
            Some(user_id),
            None,
        )
        .await;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"totp_enabled": true}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct TotpDisableRequest {
    pub password: String,
}

/// `POST /api/auth/totp/disable`
///
/// Requires the account password again, not just an active session — a session already
/// past a TOTP-protected login is exactly the credential an attacker who stole it would
/// use to turn the protection back off, so disabling it demands proof independent of the
/// session itself.
pub async fn totp_disable(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<TotpDisableRequest>,
) -> Response {
    match async {
        let context = require_session(&state, &headers).await?;
        let user_id = context.user_id.expect("checked by require_session");
        let pool = state.db()?;
        let user = repo::find_user_by_id(pool, user_id)
            .await?
            .ok_or_else(|| AegisError::Unauthorized("session user no longer exists".into()))?;

        let invalid = || AegisError::Unauthorized("incorrect password".into());
        let stored_hash = user.password_hash.as_ref().ok_or_else(invalid)?;
        if !crypto::verify_password(&request.password, stored_hash) {
            return Err(invalid());
        }

        repo::disable_totp(pool, user_id).await?;
        audit(
            &state,
            &context,
            "totp.disabled",
            "user",
            Some(user_id),
            None,
        )
        .await;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"totp_enabled": false}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/auth/me`
pub async fn me(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match do_me(&state, &headers).await {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

async fn do_me(state: &AppState, headers: &HeaderMap) -> Result<Response> {
    let context = require_reader(state, headers).await?;
    let pool = state.db()?;

    let user = match context.user_id {
        Some(user_id) => repo::find_user_by_id(pool, user_id).await?,
        None => None,
    };
    let org = repo::find_org(pool, context.org_id).await?;

    Ok(respond(
        StatusCode::OK,
        serde_json::json!({
            "user": user,
            "organization": org,
            "role": context.role,
            "is_admin": context.is_admin,
        }),
    ))
}

// ---------------------------------------------------------------------------
// API keys
// ---------------------------------------------------------------------------

/// `POST /api/keys`
#[derive(Debug, Deserialize)]
pub struct CreateKeyRequest {
    pub name: String,
    #[serde(default)]
    pub team_id: Option<Uuid>,
    #[serde(default)]
    pub rate_limit_per_minute: Option<i32>,
    #[serde(default)]
    pub monthly_budget_mc: Option<i64>,
    #[serde(default)]
    pub allowed_models: Option<Vec<String>>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    /// Issue this key to a named person, so their spend can be attributed to them.
    ///
    /// Omit for a shared project or service key. Only an owner or admin may set it — a
    /// member cannot mint a key in someone else's name.
    #[serde(default)]
    pub assigned_to_user_id: Option<Uuid>,
}

/// `GET /api/keys`
///
/// An owner or admin sees every key in the organisation. Anyone else sees only the keys
/// issued to them — not a colleague's, and not the org's shared, unassigned keys either.
///
/// The narrower view exists because keys now carry an assignee: once a key names a person
/// and carries their personal budget, "list every key" hands one colleague another
/// colleague's spending limit. Shared keys are left out too, deliberately (commit
/// `7e56b24`, "member key isolation"): least privilege — a member mints keys of their own,
/// or an admin issues one to them (audit A-043).
pub async fn list_keys(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let pool = state.db()?;

        // `can_write` is the owner/admin test the rest of the management API uses, and it
        // is false for API-key callers by construction — so a leaked key cannot enumerate
        // the organisation's people through this route either.
        let mut keys = if context.can_write() {
            repo::list_api_keys(pool, context.org_id).await?
        } else {
            match context.user_id {
                Some(user_id) => {
                    repo::list_api_keys_for_member(pool, context.org_id, user_id).await?
                }
                // A caller with no user identity and no admin rights — a shared API key
                // acting on its own behalf. No person stands behind it, so it sees no keys.
                None => repo::list_api_keys_for_member(pool, context.org_id, Uuid::nil()).await?,
            }
        };

        let reveal_enabled = repo::key_reveal_allowed(pool, context.org_id).await?;
        for key in &mut keys {
            mark_revealable(&context, reveal_enabled, key);
        }

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"keys": keys, "reveal_enabled": reveal_enabled}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/keys`
pub async fn create_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateKeyRequest>,
) -> Response {
    match do_create_key(&state, &headers, request).await {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

async fn do_create_key(
    state: &AppState,
    headers: &HeaderMap,
    request: CreateKeyRequest,
) -> Result<Response> {
    let context = require_key_writer(state, headers).await?;
    let pool = state.db()?;

    if request.name.trim().is_empty() {
        return Err(AegisError::BadRequest("a key name is required".into()));
    }

    // Assigning a key to someone else is an administrative act: the assignee's spend will
    // be attributed to them and their personal budget enforced against them, so a member
    // must not be able to mint a key in a colleague's name. Assigning a key to *yourself*
    // is always allowed.
    let assignee = match request.assigned_to_user_id {
        None => {
            if !context.can_write() {
                context.user_id
            } else {
                None
            }
        }
        Some(target) => {
            if !context.can_write() && context.user_id != Some(target) {
                return Err(AegisError::Forbidden(
                    "only an owner or admin can issue a key in another person's name".into(),
                ));
            }
            // The assignee must actually belong to this organisation. Without this an
            // administrator could attribute spend to a user id from another tenant, which
            // would put one org's identifier on another org's billing record.
            if repo::role_in_org(pool, context.org_id, target)
                .await?
                .is_none()
            {
                return Err(AegisError::BadRequest(
                    "the assignee is not a member of this organisation".into(),
                ));
            }
            Some(target)
        }
    };

    // A key naming a project must name one of *this* organisation's projects. Without
    // this, `team_id` was inserted verbatim with no ownership check — any org member
    // could mint a key carrying another tenant's project id, and every request that key
    // later authenticated would resolve `team_name`/project-scoped policy against a
    // project it has no business touching. Found while wiring the dashboard's "create a
    // key for this project" flow, which is what made this reachable through the UI
    // rather than only by hand-crafting the request body.
    if let Some(team_id) = request.team_id {
        if !repo::team_belongs_to_org(pool, team_id, context.org_id).await? {
            return Err(AegisError::BadRequest(
                "that project does not belong to your organisation".into(),
            ));
        }
    }

    let org = repo::find_org(pool, context.org_id).await?;
    let default_rl = org
        .as_ref()
        .and_then(|o| o.default_rate_limit_per_minute)
        .unwrap_or(state.config.default_rate_limit_per_minute as i32);
    let default_budget = org.as_ref().and_then(|o| o.default_key_budget_mc);
    let reveal_enabled = org
        .as_ref()
        .and_then(|o| o.allow_key_reveal)
        .unwrap_or(false);

    let generated = crypto::generate_api_key();
    let stored_copy = recoverable_copy(state, context.org_id, reveal_enabled, &generated)?;

    let mut key = repo::create_api_key(
        pool,
        context.org_id,
        context.user_id,
        request.name.trim(),
        &generated.prefix,
        &generated.hash,
        request.team_id,
        request.rate_limit_per_minute.unwrap_or(default_rl),
        request.monthly_budget_mc.or(default_budget),
        request.allowed_models.map(|m| serde_json::json!(m)),
        request.expires_at,
        assignee,
        stored_copy.as_deref(),
    )
    .await?;
    mark_revealable(&context, reveal_enabled, &mut key);
    // What was actually stored, not what was offered: `create_api_key` re-reads the setting
    // under the organisation's row lock and drops the copy if reveal was turned off after
    // the read above (audit A-008). The warning and the audit line must say what is true.
    let recoverable = key.encrypted_key.is_some();

    audit(
        state,
        &context,
        "key.created",
        "api_key",
        Some(key.id),
        Some(serde_json::json!({
            "name": key.name,
            "prefix": key.key_prefix,
            // Who the key was issued to, so the audit trail explains whose spend this key
            // will produce — not just that a key appeared.
            "assigned_to_user_id": assignee,
            // Whether anything recoverable was kept (audit A-008).
            "recoverable_copy": recoverable,
        })),
    )
    .await;

    // The plaintext appears in this response and is never logged. Unless the organisation
    // opted in to key reveal it is not stored either, and then a lost key is replaced,
    // never retrieved.
    Ok(respond(
        StatusCode::CREATED,
        serde_json::json!({
            "key": generated.plaintext,
            "metadata": key,
            "warning": new_key_warning(recoverable),
        }),
    ))
}

/// The reversible copy of a new key, when — and only when — the organisation allows key
/// reveal (audit A-008), encrypted under its HKDF-derived tenant key and the current
/// master key. Never under the global key: a copy is one tenant's secret, and deriving per
/// tenant means one org's derived key opens nothing of another's.
fn recoverable_copy(
    state: &AppState,
    org_id: Uuid,
    reveal_enabled: bool,
    generated: &crypto::GeneratedKey,
) -> Result<Option<Vec<u8>>> {
    if !reveal_enabled {
        return Ok(None);
    }
    state
        .config
        .master_keys()
        .encrypt(
            crypto::KeyScope::Tenant(&org_id.to_string()),
            generated.plaintext.as_bytes(),
        )
        .map(Some)
}

/// What the dashboard tells the person holding a freshly minted plaintext key.
fn new_key_warning(recoverable: bool) -> &'static str {
    if recoverable {
        "Store this key now. Your organisation allows key reveal, so it can be revealed again \
         later — by its assignee, or for a shared key by an owner or admin — and every reveal \
         is recorded in the audit log."
    } else {
        "This key is shown once and cannot be retrieved later. Store it now."
    }
}

/// Whether this caller may reveal this key's stored copy, the organisation setting aside
/// (audit A-008).
///
/// * Only a person signed in to the dashboard. An API key resolves to its assignee for
///   attribution (`AuthContext::from_key`), but it is a credential, not that person: a
///   leaked key must not be able to read out its owner's other keys.
/// * A key issued to someone is theirs alone. Not even an owner or admin may reveal it —
///   the old rule let any admin take a member's key and act as that member.
/// * A shared (unassigned) key belongs to the organisation, so its owners and admins may.
pub(crate) fn reveal_permitted(context: &AuthContext, key: &repo::ApiKey) -> bool {
    if context.api_key_id.is_some() {
        return false;
    }
    let Some(caller) = context.user_id else {
        return false;
    };
    match key.assigned_to_user_id {
        Some(assignee) => assignee == caller,
        None => context.can_write(),
    }
}

/// Set `can_reveal` on a key about to be returned, so the dashboard offers Reveal exactly
/// where [`reveal_key`] would answer: a copy exists, the organisation allows reveal, and
/// [`reveal_permitted`] says this caller may.
fn mark_revealable(context: &AuthContext, reveal_enabled: bool, key: &mut repo::ApiKey) {
    key.can_reveal =
        reveal_enabled && key.encrypted_key.is_some() && reveal_permitted(context, key);
}

/// `GET /api/keys/:id`
pub async fn get_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key_id): Path<Uuid>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let pool = state.db()?;
        let mut key = repo::find_api_key(pool, context.org_id, key_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("key not found".into()))?;
        let reveal_enabled = repo::key_reveal_allowed(pool, context.org_id).await?;
        mark_revealable(&context, reveal_enabled, &mut key);
        Ok::<_, AegisError>(respond(StatusCode::OK, key))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/keys/:id/reveal`
///
/// Decrypt and return a key's stored copy (audit A-008). Every condition below must hold,
/// checked before anything is decrypted:
///
/// 1. The organisation allows key reveal — off by default; when off, new keys keep no copy
///    and the answer is `key_reveal_disabled`, whatever copies older rows may still hold
///    (legacy ones survive until an owner turns reveal off explicitly, which purges them).
/// 2. The caller passes [`reveal_permitted`]: signed in, and the key's assignee — or, for
///    a shared key, an owner or admin.
/// 3. A copy exists.
///
/// The reveal is written to the audit log *before* the key is returned, and a failed
/// audit write fails the reveal: a secret read must never go unrecorded, which is the
/// opposite of the best-effort [`audit`] that mutations use.
pub async fn reveal_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key_id): Path<Uuid>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let pool = state.db()?;
        let key = repo::find_api_key(pool, context.org_id, key_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("key not found".into()))?;

        if !repo::key_reveal_allowed(pool, context.org_id).await? {
            return Err(AegisError::KeyRevealDisabled);
        }
        if !reveal_permitted(&context, &key) {
            return Err(AegisError::Forbidden(if context.api_key_id.is_some() {
                "revealing a key requires a dashboard session; an API key cannot reveal keys".into()
            } else if key.assigned_to_user_id.is_some() {
                "only the person this key is assigned to can reveal it".into()
            } else {
                "only an owner or admin can reveal a shared key".into()
            }));
        }

        let copy = repo::get_api_key_copy(pool, context.org_id, key.id)
            .await?
            .ok_or_else(|| {
                AegisError::BadRequest(
                    "no recoverable copy of this key is stored: it was created while key \
                     reveal was off, or its copy was deleted when reveal was turned off. \
                     Revoke it and create a new key if it is lost."
                        .into(),
                )
            })?;
        let org = context.org_id.to_string();
        let scope = match copy.scheme.and_then(repo::KeyCopyScheme::from_i16) {
            Some(repo::KeyCopyScheme::LegacyGlobal) => crypto::KeyScope::Global,
            Some(repo::KeyCopyScheme::Tenant) => crypto::KeyScope::Tenant(&org),
            None => {
                return Err(AegisError::Internal(
                    "stored key copy has an unknown encryption scheme".into(),
                ))
            }
        };
        let decrypted = state
            .config
            .master_keys()
            .decrypt(scope, &copy.ciphertext)?;
        let plaintext = String::from_utf8(decrypted)
            .map_err(|_| AegisError::Internal("corrupt key data".into()))?;

        // Who revealed which key — never the key itself.
        repo::write_audit_log(
            pool,
            context.org_id,
            context.user_id,
            "key.revealed",
            "api_key",
            Some(key.id),
            Some(serde_json::json!({
                "name": key.name,
                "prefix": key.key_prefix,
                "assigned_to_user_id": key.assigned_to_user_id,
            })),
        )
        .await?;

        let mut response = respond(
            StatusCode::OK,
            serde_json::json!({
                "id": key.id,
                "name": key.name,
                "api_key": plaintext,
            }),
        );
        // A plaintext key must not be kept by any cache between here and the person who
        // asked for it — this is a GET, which browsers and proxies may otherwise store.
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("no-store"),
        );
        Ok::<_, AegisError>(response)
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `PATCH /api/keys/:id`
#[derive(Debug, Deserialize)]
pub struct UpdateKeyRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub rate_limit_per_minute: Option<i32>,
    #[serde(default)]
    pub monthly_budget_mc: Option<i64>,
    #[serde(default)]
    pub allowed_models: Option<Vec<String>>,
    /// Explicitly return this key to "all configured providers."
    ///
    /// Distinct from simply omitting `allowed_models`, which leaves whatever scope is
    /// already set untouched (the same partial-update convention every field on this
    /// request follows) — and distinct from sending `allowed_models: []`, which cannot
    /// mean "no restriction" because `engine::router::is_allowed` treats an empty but
    /// *present* allowlist as "matches nothing," i.e. a total lockout, not an open one.
    /// If both this and `allowed_models` are sent, clearing wins.
    #[serde(default)]
    pub clear_allowed_models: bool,
    /// Mode this key falls back to when the caller sends no `X-Aegis-Routing-Hint` header.
    /// One of `passthrough`/`quality`/`balanced`/`economy`/`auto` — `auto` is also how an
    /// operator clears a previously-set default, since it resolves identically to unset.
    #[serde(default)]
    pub default_routing_mode: Option<String>,
}

/// The five routing-mode strings the ladder recognises.
const VALID_ROUTING_MODES: [&str; 5] = ["passthrough", "quality", "balanced", "economy", "auto"];

/// Validate a stored default-routing-mode value and return its canonical lowercase form.
///
/// `RoutingHint::parse` (what reads this value back at request time) is case-insensitive
/// on purpose — a customer's own request header must not fail on a case typo. But the
/// database's `CHECK` constraint (migration 0012) only admits the exact lowercase strings,
/// so an admin saving `"Balanced"` here would otherwise hit an opaque constraint-violation
/// 500 instead of the same forgiving behaviour the header gets. Normalising here closes
/// that gap with a clean 400 for anything genuinely unrecognised, and silent lowercasing
/// for anything that's merely differently cased.
pub(crate) fn validate_routing_mode(mode: &str) -> Result<String> {
    let normalized = mode.trim().to_ascii_lowercase();
    if VALID_ROUTING_MODES.contains(&normalized.as_str()) {
        Ok(normalized)
    } else {
        Err(AegisError::BadRequest(format!(
            "default_routing_mode must be one of {VALID_ROUTING_MODES:?}, got {mode:?}"
        )))
    }
}

/// `PATCH /api/keys/:id`
pub async fn update_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key_id): Path<Uuid>,
    Json(request): Json<UpdateKeyRequest>,
) -> Response {
    match async {
        let context = require_key_writer(&state, &headers).await?;
        let pool = state.db()?;

        let default_routing_mode = request
            .default_routing_mode
            .as_deref()
            .map(validate_routing_mode)
            .transpose()?;

        let mut key = repo::update_api_key(
            pool,
            context.org_id,
            key_id,
            request.name.as_deref(),
            request.rate_limit_per_minute,
            request.monthly_budget_mc,
            request.allowed_models.map(|m| serde_json::json!(m)),
            request.clear_allowed_models,
            default_routing_mode.as_deref(),
        )
        .await?
        .ok_or_else(|| AegisError::NotFound("key not found".into()))?;
        // The dashboard swaps this response into its table row, Reveal button included.
        let reveal_enabled = repo::key_reveal_allowed(pool, context.org_id).await?;
        mark_revealable(&context, reveal_enabled, &mut key);

        // The cached context still carries the old limits, so it must go now rather than
        // in up to 60 seconds.
        auth::invalidate_key(state.store.as_ref(), &state.key_cache, &key.key_hash).await?;

        audit(
            &state,
            &context,
            "key.updated",
            "api_key",
            Some(key.id),
            None,
        )
        .await;
        Ok::<_, AegisError>(respond(StatusCode::OK, key))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `DELETE /api/keys/:id`
pub async fn revoke_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(key_id): Path<Uuid>,
    Query(query): Query<std::collections::HashMap<String, String>>,
) -> Response {
    match async {
        let context = require_key_writer(&state, &headers).await?;
        let pool = state.db()?;

        // Read before revoking/deleting: the hash is needed to invalidate the caches.
        let key = repo::find_api_key(pool, context.org_id, key_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("key not found".into()))?;

        let permanent = query.get("permanent").map(|v| v == "true").unwrap_or(false);

        // If the key is already revoked or caller explicitly requested permanent deletion:
        if key.revoked_at.is_some() || permanent {
            repo::delete_api_key(pool, context.org_id, key_id).await?;
            auth::invalidate_key(state.store.as_ref(), &state.key_cache, &key.key_hash).await?;

            audit(
                &state,
                &context,
                "key.deleted",
                "api_key",
                Some(key_id),
                Some(serde_json::json!({"prefix": key.key_prefix})),
            )
            .await;

            return Ok::<_, AegisError>(respond(
                StatusCode::OK,
                serde_json::json!({"deleted": true}),
            ));
        }

        let revoked = repo::revoke_api_key(pool, context.org_id, key_id).await?;
        if !revoked {
            return Err(AegisError::NotFound(
                "key not found or already revoked".into(),
            ));
        }

        // Without this the key keeps authenticating for up to the cache TTL.
        auth::invalidate_key(state.store.as_ref(), &state.key_cache, &key.key_hash).await?;

        audit(
            &state,
            &context,
            "key.revoked",
            "api_key",
            Some(key_id),
            Some(serde_json::json!({"prefix": key.key_prefix})),
        )
        .await;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"revoked": true}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

// ---------------------------------------------------------------------------
// Organisation
// ---------------------------------------------------------------------------

/// `GET /api/org`
pub async fn get_org(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let pool = state.db()?;
        let org = repo::find_org(pool, context.org_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("organisation not found".into()))?;
        // What turning key reveal off would delete — the number the settings page warns
        // with (audit A-008). Includes legacy copies kept from before the setting existed.
        let stored_key_copies = repo::count_api_key_copies(pool, context.org_id).await?;

        let spend =
            crate::metering::usage::current_spend(state.store.as_ref(), context.org_id).await;
        let savings =
            crate::metering::usage::current_savings(state.store.as_ref(), context.org_id).await;
        let requests =
            crate::metering::usage::current_requests(state.store.as_ref(), context.org_id).await;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "organization": org,
                "usage": {
                    "month_to_date_spend_mc": spend.as_i64(),
                    "month_to_date_savings_mc": savings.as_i64(),
                    "month_to_date_requests": requests,
                },
                "stored_key_copies": stored_key_copies,
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `PATCH /api/org`
#[derive(Debug, Deserialize)]
pub struct UpdateOrgRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub billing_email: Option<String>,
    #[serde(default)]
    pub zero_retention: Option<bool>,
    #[serde(default)]
    pub content_capture: Option<bool>,
    /// Organisation-wide default routing mode — the last rung before `auto`. See
    /// [`UpdateKeyRequest::default_routing_mode`].
    #[serde(default)]
    pub default_routing_mode: Option<String>,
    #[serde(default)]
    pub default_rate_limit_per_minute: Option<i32>,
    #[serde(default)]
    pub default_key_budget_mc: Option<i64>,
    /// Keep a recoverable copy of new API keys so they can be revealed later (audit A-008).
    /// `false` also deletes every copy already stored, irreversibly — sent even while the
    /// setting is already off, it clears copies kept from before the setting existed.
    #[serde(default)]
    pub allow_key_reveal: Option<bool>,
}

/// `PATCH /api/org`
/// `POST /api/cache/purge` — drop everything this organisation has cached.
///
/// Owner/admin only, like the rest of this route. There was no way to do this at all: a
/// customer who had just corrected the document behind an answer had to wait out the TTL
/// (LQ-032's neighbour in the live QA). It bumps the organisation's cache epoch, which
/// orphans every key in every tier at once, and then deletes the content itself.
pub async fn purge_cache(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let purged = crate::cache::v2::engine::purge_org(&state, context.org_id).await;

        // A purge is exactly the change an auditor asks about after a complaint that a
        // stale answer was served.
        audit(
            &state,
            &context,
            "cache.purged",
            "organization",
            Some(context.org_id),
            Some(serde_json::json!({
                "epoch": purged.epoch,
                "redis_entries": purged.redis_entries,
                "durable_rows": purged.durable_rows,
                "vectors_dropped": purged.vectors_dropped,
                // The record has to match what actually happened: a purge that
                // invalidated nothing must not leave an audit row saying it succeeded
                // (track R review round 3).
                "failed_tiers": purged.failed_tiers,
                "complete": purged.failed_tiers.is_empty(),
            })),
        )
        .await;

        // 200 only when every tier was actually invalidated. 500 when the epoch did not
        // move, because then nothing outside this replica was invalidated at all and the
        // operator must retry; 207 when the epoch moved but a tier's content survived, so
        // the answers are unaddressable but still stored.
        let status = if purged.failed_tiers.is_empty() {
            StatusCode::OK
        } else if purged.nothing_invalidated() {
            StatusCode::INTERNAL_SERVER_ERROR
        } else {
            StatusCode::MULTI_STATUS
        };
        Ok::<_, AegisError>(respond(status, purged))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

pub async fn update_org(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<UpdateOrgRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;

        let default_routing_mode = request
            .default_routing_mode
            .as_deref()
            .map(validate_routing_mode)
            .transpose()?;

        let mut org = repo::update_org_settings(
            pool,
            context.org_id,
            request.name.as_deref(),
            request.billing_email.as_deref(),
            request.zero_retention,
            request.content_capture,
            default_routing_mode.as_deref(),
            request.default_rate_limit_per_minute,
            request.default_key_budget_mc,
        )
        .await?;

        // Owner/admin only, like everything on this route (`require_writer`), and recorded
        // on its own audit line: it decides whether any API key in the organisation can
        // ever be read back (audit A-008). The repository writes that line in the same
        // transaction as the change, so the change never lands unrecorded.
        if let Some(allow) = request.allow_key_reveal {
            repo::set_allow_key_reveal(pool, context.org_id, allow, context.user_id).await?;
            org.allow_key_reveal = Some(allow);
        }

        // Enabling zero retention must not leave previously cached responses readable —
        // in any tier. This used to clear Redis alone, so L1, the encrypted durable rows
        // and the organisation's vectors survived the switch (audit A-033).
        //
        // The purge runs *after* the audit line below, because the setting is already
        // committed by this point and the partial-purge branch returns 503 from inside the
        // handler: writing the line afterwards meant the one change an auditor always asks
        // about landed with no record of who turned it on or when, in exactly the incident
        // where the record matters most (track R review round 5).
        let mut failed_tiers: Vec<&'static str> = Vec::new();
        if request.zero_retention == Some(true) {
            failed_tiers = crate::cache::v2::engine::purge_org(&state, context.org_id)
                .await
                .failed_tiers;
        }

        // Retention toggles are exactly the changes an auditor asks about.
        audit(
            &state,
            &context,
            "org.settings_updated",
            "organization",
            Some(org.id),
            Some(serde_json::json!({
                "zero_retention": org.zero_retention,
                "content_capture": org.content_capture,
                // Empty unless the zero-retention purge below left content behind.
                "purge_failed_tiers": failed_tiers,
            })),
        )
        .await;

        // Enabling zero retention on an organisation whose cached answers could not be
        // dropped must not report success: the setting would be on while the content it
        // exists to remove is still there. Surfaced rather than swallowed (track R review
        // round 3).
        if !failed_tiers.is_empty() {
            // The setting itself is already committed and deliberately left on: it is the
            // safe direction, since nothing further will be cached either way. What failed
            // is removing what was cached *before*, so the message says exactly that
            // rather than claiming nothing changed.
            return Err(AegisError::ServiceUnavailable(format!(
                "Zero retention is now on, but this organisation's previously cached \
                 responses could not be removed from {}. They may still be served \
                 until this succeeds — retry POST /api/cache/purge.",
                failed_tiers.join(", ")
            )));
        }

        Ok::<_, AegisError>(respond(StatusCode::OK, org))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/org/settings/email`
///
/// Never returns a secret (audit A-056): `has_password` and `has_api_key` say whether the
/// SMTP password and the Resend key are configured and readable, nothing more. The
/// dashboard shows a placeholder for a stored secret and sends a new one only when it is
/// retyped.
pub async fn get_email_settings(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;
        let db_settings =
            repo::get_org_email_settings(pool, state.config.master_keys(), context.org_id).await?;

        let (
            configured,
            provider,
            host,
            port,
            username,
            secure,
            from_email,
            has_password,
            has_api_key,
            source,
        ) = if let Some(ref db) = db_settings {
            let p = db.provider.as_deref().unwrap_or("none");
            if p == "smtp" && db.smtp_host.is_some() {
                (
                    true,
                    "smtp".to_string(),
                    db.smtp_host.clone(),
                    db.smtp_port.unwrap_or(587),
                    db.smtp_username.clone(),
                    db.smtp_secure.clone().or_else(|| Some("starttls".into())),
                    db.from_email.clone(),
                    db.smtp_password
                        .as_ref()
                        .map(|s| !s.is_empty())
                        .unwrap_or(false),
                    false,
                    "database".to_string(),
                )
            } else if p == "resend" && db.resend_api_key.is_some() {
                (
                    true,
                    "resend".to_string(),
                    None,
                    587,
                    None,
                    Some("tls".to_string()),
                    db.from_email.clone(),
                    false,
                    db.resend_api_key
                        .as_ref()
                        .map(|s| !s.is_empty())
                        .unwrap_or(false),
                    "database".to_string(),
                )
            } else {
                check_system_email_config(&state.config)
            }
        } else {
            check_system_email_config(&state.config)
        };

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "configured": configured,
                "provider": provider,
                "smtp_host": host,
                "smtp_port": port,
                "smtp_username": username,
                "smtp_secure": secure,
                "from_email": from_email,
                "has_password": has_password,
                "has_api_key": has_api_key,
                "source": source,
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

// The fields mirror `Config`'s SMTP knobs one-for-one; a named struct would repeat
// those names a second time for no gain.
#[allow(clippy::type_complexity)]
fn check_system_email_config(
    config: &crate::config::Config,
) -> (
    bool,
    String,
    Option<String>,
    u16,
    Option<String>,
    Option<String>,
    Option<String>,
    bool,
    bool,
    String,
) {
    if let Some(ref host) = config.smtp_host {
        (
            true,
            "smtp".into(),
            Some(host.clone()),
            config.smtp_port,
            config.smtp_username.clone(),
            config
                .smtp_secure
                .clone()
                .or_else(|| Some("starttls".into())),
            Some(config.email_from.clone()),
            config.smtp_password.is_some(),
            false,
            "environment".into(),
        )
    } else if let Some(ref _key) = config.resend_api_key {
        (
            true,
            "resend".into(),
            None,
            587,
            None,
            Some("tls".into()),
            Some(config.email_from.clone()),
            false,
            true,
            "environment".into(),
        )
    } else {
        (
            false,
            "none".into(),
            None,
            587,
            None,
            Some("starttls".into()),
            Some(config.email_from.clone()),
            false,
            false,
            "none".into(),
        )
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdateEmailSettingsRequest {
    pub provider: String,
    #[serde(default)]
    pub smtp_host: Option<String>,
    #[serde(default)]
    pub smtp_port: Option<u16>,
    #[serde(default)]
    pub smtp_username: Option<String>,
    #[serde(default)]
    pub smtp_password: Option<String>,
    #[serde(default)]
    pub smtp_secure: Option<String>,
    #[serde(default)]
    pub from_email: Option<String>,
    #[serde(default)]
    pub resend_api_key: Option<String>,
}

/// A secret field from the email settings form: `Some` only when a new value was typed.
/// Empty, or the masked placeholder the dashboard shows for a stored secret, means "keep
/// what is stored": the form never holds the stored value, because it is never sent one.
fn replacement_secret(submitted: Option<String>) -> Option<String> {
    submitted
        .map(|secret| secret.trim().to_string())
        .filter(|secret| !secret.is_empty() && !secret.contains('•'))
}

/// `POST /api/org/settings/email`
///
/// The SMTP password and Resend key are sealed under the organisation's tenant key before
/// they are stored, and a secret not retyped keeps its stored value (audit A-056).
pub async fn save_email_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<UpdateEmailSettingsRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;

        if !matches!(request.provider.as_str(), "smtp" | "resend" | "none") {
            return Err(AegisError::BadRequest(
                "provider must be 'smtp', 'resend', or 'none'".into(),
            ));
        }

        let settings = repo::OrgEmailSettings {
            provider: Some(request.provider.clone()),
            smtp_host: request.smtp_host.filter(|s| !s.trim().is_empty()),
            smtp_port: request.smtp_port,
            smtp_username: request.smtp_username.filter(|s| !s.trim().is_empty()),
            smtp_password: replacement_secret(request.smtp_password),
            smtp_secure: request.smtp_secure.filter(|s| !s.trim().is_empty()),
            from_email: request.from_email.filter(|s| !s.trim().is_empty()),
            resend_api_key: replacement_secret(request.resend_api_key),
        };

        repo::save_org_email_settings(pool, state.config.master_keys(), context.org_id, &settings)
            .await?;

        audit(
            &state,
            &context,
            "org.email_settings_updated",
            "organization",
            Some(context.org_id),
            Some(serde_json::json!({
                "provider": request.provider,
                "smtp_host": settings.smtp_host,
                "smtp_port": settings.smtp_port,
                "smtp_username": settings.smtp_username,
                "from_email": settings.from_email,
                // Which credential changed, never what it is.
                "smtp_password_replaced": settings.smtp_password.is_some(),
                "resend_api_key_replaced": settings.resend_api_key.is_some(),
            })),
        )
        .await;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "saved": true,
                "provider": request.provider,
                "message": "Email settings saved successfully",
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct TestEmailRequest {
    #[serde(default)]
    pub to: Option<String>,
}

/// `POST /api/org/settings/email/test`
pub async fn test_email_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<TestEmailRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;

        let recipient = match request.to {
            Some(ref to) if !to.trim().is_empty() => to.trim().to_string(),
            _ => {
                if let Some(uid) = context.user_id {
                    let user = repo::find_user_by_id(pool, uid)
                        .await?
                        .ok_or_else(|| AegisError::NotFound("current user not found".into()))?;
                    user.email
                } else {
                    let org = repo::find_org(pool, context.org_id).await?;
                    org.and_then(|o| o.billing_email)
                        .unwrap_or_else(|| "admin@aegis.dev".into())
                }
            }
        };

        if !is_plausible_email(&recipient) {
            return Err(AegisError::BadRequest("invalid recipient email address".into()));
        }

        let org = repo::find_org(pool, context.org_id).await?;
        let org_name = org.as_ref().map(|o| o.name.as_str()).unwrap_or("Aegis");

        let subject = format!("Aegis Email Delivery Test ({org_name})");
        let text = format!(
            "Hello,\n\nThis is a test message sent from your Aegis instance to verify that your transactional email delivery configuration is working.\n\n\
             Organisation: {org_name}\n\
             Timestamp: {}\n\n\
             If you received this message, your email provider is configured properly and invitation emails will be delivered automatically!",
            Utc::now().to_rfc3339()
        );
        let html = format!(
            r#"<!DOCTYPE html>
<html>
<body style="font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif; background: #0f172a; color: #f8fafc; padding: 40px 20px;">
  <div style="max-width: 520px; margin: 0 auto; background: #1e293b; border-radius: 16px; border: 1px solid #334155; padding: 32px; box-shadow: 0 4px 6px -1px rgba(0,0,0,0.1);">
    <div style="font-size: 20px; font-weight: 700; color: #10b981; margin-bottom: 8px;">Aegis &bull; Connection Verified</div>
    <h1 style="font-size: 22px; font-weight: 700; color: #f8fafc; margin: 0 0 16px;">Email Delivery Works!</h1>
    <p style="font-size: 15px; color: #94a3b8; line-height: 1.6; margin: 0 0 24px;">
      This test message confirms that your transactional email settings for <strong style="color: #f8fafc;">{org_name}</strong> are working properly. Invitation emails and alerts will now be delivered automatically.
    </p>
    <div style="font-size: 12px; color: #64748b; border-top: 1px solid #334155; padding-top: 16px;">
      Delivered to: <span style="color: #38bdf8;">{recipient}</span><br>
      Timestamp: {}
    </div>
  </div>
</body>
</html>"#,
            Utc::now().to_rfc3339()
        );

        let delivery = crate::workers::budget_alerts::send_email_for_org(
            &state,
            Some(context.org_id),
            &recipient,
            &subject,
            &text,
            Some(&html),
        )
        .await;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "sent": delivery.sent,
                "provider": delivery.provider,
                "error": delivery.error,
                "recipient": recipient,
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/org/members`
pub async fn list_members(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let members = repo::list_members(state.db()?, context.org_id).await?;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"members": members}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/org/members/invite`
#[derive(Debug, Deserialize)]
pub struct InviteRequest {
    pub email: String,
    #[serde(default = "default_role")]
    pub role: String,
    #[serde(default)]
    pub name: Option<String>,
}

fn default_role() -> String {
    "member".to_string()
}

/// `POST /api/org/members/invite`
pub async fn invite_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<InviteRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        require_plan_feature(
            &state,
            context.org_id,
            crate::billing::features::Feature::TeamManagement,
        )
        .await?;
        let pool = state.db()?;

        if !matches!(
            request.role.as_str(),
            "owner" | "admin" | "member" | "viewer"
        ) {
            return Err(AegisError::BadRequest(
                "role must be one of: owner, admin, member, viewer".into(),
            ));
        }
        if !is_plausible_email(&request.email) {
            return Err(AegisError::BadRequest("enter a valid email address".into()));
        }

        let org = repo::find_org(pool, context.org_id).await?;
        let org_name = org.as_ref().map(|o| o.name.as_str()).unwrap_or("Aegis");

        let (user_id, invite_url, delivery_status) = add_member_and_send_invite(
            &state,
            &headers,
            context.org_id,
            org_name,
            &request.email,
            &request.role,
            context.user_id,
        )
        .await?;

        if let Some(ref name) = request.name {
            if !name.trim().is_empty() {
                let _ = sqlx::query("UPDATE users SET name = $1, updated_at = NOW() WHERE id = $2")
                    .bind(name.trim())
                    .bind(user_id)
                    .execute(pool)
                    .await;
            }
        }

        audit(
            &state,
            &context,
            "member.invited",
            "user",
            Some(user_id),
            Some(serde_json::json!({"role": request.role, "name": request.name})),
        )
        .await;

        Ok::<_, AegisError>(respond(
            StatusCode::CREATED,
            serde_json::json!({
                "invited": request.email,
                "role": request.role,
                "user_id": user_id,
                "name": request.name,
                "invite_url": invite_url,
                "email_sent": delivery_status.sent,
                "email_provider": delivery_status.provider,
                "email_error": delivery_status.error,
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// Add `email` to `org_id` with `role`, generating a single-use 7-day invite token and
/// sending the same email `invite_member` has always sent — shared so a brand-new
/// admin-provisioned tenant's first owner (see `admin::create_org`) gets byte-identical
/// treatment to an existing org inviting a peer, rather than a second copy of this email
/// template drifting from the first.
///
/// An invited address that has no account yet gets a placeholder user with no password, so
/// the membership exists before they sign up — they set a password through this same link,
/// which is also the email-verification step. Returns the new/found user's id, the invite
/// URL, and whether the email actually sent (Resend unconfigured just logs it — see
/// `budget_alerts::send_email_full` — so a caller must not treat `false` as failure).
pub(crate) async fn add_member_and_send_invite(
    state: &AppState,
    headers: &HeaderMap,
    org_id: Uuid,
    org_name: &str,
    email: &str,
    role: &str,
    invited_by: Option<Uuid>,
) -> Result<(
    Uuid,
    String,
    crate::workers::budget_alerts::EmailDeliveryStatus,
)> {
    let pool = state.db()?;

    let user = match repo::find_user_by_email(pool, email).await? {
        Some(user) => user,
        None => repo::create_user(pool, email, None, None).await?,
    };

    repo::add_member(pool, org_id, user.id, role, invited_by).await?;

    let token = crypto::generate_session_token();
    let expires_at = Utc::now() + Duration::days(7);
    repo::create_auth_token(pool, user.id, &token.hash, "invite", expires_at).await?;

    let encoded_email = url::form_urlencoded::byte_serialize(email.as_bytes()).collect::<String>();
    let base_url = headers
        .get("origin")
        .and_then(|h| h.to_str().ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(state.config.app_url.as_str());
    let invite_url = format!(
        "{}/join?token={}&email={}",
        base_url, token.plaintext, encoded_email
    );

    let subject = format!("You've been invited to join {org_name} on Aegis");
    let text = format!(
        "You have been invited to join {org_name} on Aegis with the role of {role}.\n\n\
         Click the link below to set your password and access your account:\n\
         {invite_url}\n\n\
         This link expires in 7 days.",
    );
    let html = format!(
        r#"<!DOCTYPE html>
<html>
<body style="font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif; background: #0f172a; color: #f8fafc; padding: 40px 20px;">
  <div style="max-width: 520px; margin: 0 auto; background: #1e293b; border-radius: 16px; border: 1px solid #334155; padding: 32px; box-shadow: 0 4px 6px -1px rgba(0,0,0,0.1);">
    <div style="font-size: 20px; font-weight: 700; color: #38bdf8; margin-bottom: 8px;">Aegis</div>
    <h1 style="font-size: 22px; font-weight: 700; color: #f8fafc; margin: 0 0 16px;">Join {org_name} on Aegis</h1>
    <p style="font-size: 15px; color: #94a3b8; line-height: 1.6; margin: 0 0 24px;">
      You have been invited to collaborate with the role of <strong style="color: #f8fafc;">{role}</strong>. Set your password to activate your account and access the dashboard.
    </p>
    <div style="margin: 28px 0;">
      <a href="{invite_url}" style="display: inline-block; background: #0284c7; color: #ffffff; padding: 12px 24px; border-radius: 10px; font-size: 14px; font-weight: 600; text-decoration: none;">
        Accept Invitation &amp; Set Password &rarr;
      </a>
    </div>
    <p style="font-size: 13px; color: #64748b; margin-top: 28px; border-top: 1px solid #334155; padding-top: 20px;">
      Or copy this URL into your browser:<br>
      <a href="{invite_url}" style="color: #38bdf8; word-break: break-all;">{invite_url}</a>
    </p>
    <p style="font-size: 12px; color: #475569; margin-top: 12px;">This invitation link will expire in 7 days.</p>
  </div>
</body>
</html>"#
    );

    let delivery_status = crate::workers::budget_alerts::send_email_for_org(
        state,
        Some(org_id),
        email,
        &subject,
        &text,
        Some(&html),
    )
    .await;

    Ok((user.id, invite_url, delivery_status))
}

/// `POST /api/auth/accept-invite`
#[derive(Debug, Deserialize)]
pub struct AcceptInviteRequest {
    pub token: String,
    pub password: String,
    #[serde(default)]
    pub name: Option<String>,
}

pub async fn accept_invite(
    State(state): State<AppState>,
    Json(request): Json<AcceptInviteRequest>,
) -> Response {
    match do_accept_invite(&state, request).await {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

async fn do_accept_invite(state: &AppState, request: AcceptInviteRequest) -> Result<Response> {
    if request.password.len() < MIN_PASSWORD_LENGTH {
        return Err(AegisError::BadRequest(format!(
            "password must be at least {MIN_PASSWORD_LENGTH} characters"
        )));
    }

    let pool = state.db()?;
    let token_hash = crypto::hash_token(&request.token);
    let user_id = repo::consume_auth_token(pool, &token_hash, "invite")
        .await?
        .ok_or_else(|| {
            AegisError::BadRequest(
                "invalid or expired invitation link. Please request a new invite.".into(),
            )
        })?;

    let hash = crypto::hash_password(&request.password)?;
    repo::update_password(pool, user_id, &hash).await?;

    // Mark email as verified and update name if supplied
    sqlx::query(
        "UPDATE users SET email_verified_at = NOW(), name = COALESCE($2, name), updated_at = NOW() WHERE id = $1",
    )
    .bind(user_id)
    .bind(&request.name)
    .execute(pool)
    .await
    .map_err(AegisError::Database)?;

    let user = repo::find_user_by_id(pool, user_id)
        .await?
        .ok_or_else(|| AegisError::NotFound("user not found".into()))?;

    let session = crypto::generate_session_token();
    repo::create_session(
        pool,
        user.id,
        &session.hash,
        Utc::now() + Duration::seconds(auth::SESSION_DURATION.as_secs() as i64),
    )
    .await?;

    let organizations = repo::list_orgs_for_user(pool, user.id).await?;

    let mut response = respond(
        StatusCode::OK,
        serde_json::json!({
            "user": user,
            "organizations": organizations,
            "message": "Account activated successfully"
        }),
    );

    if let Ok(cookie) = auth::session_cookie(&session.plaintext, &state.config).parse() {
        response
            .headers_mut()
            .insert(axum::http::header::SET_COOKIE, cookie);
    }

    Ok(response)
}

/// `DELETE /api/org/members/:userId`
pub async fn remove_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<Uuid>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let removed = repo::remove_member(state.db()?, context.org_id, user_id).await?;
        if !removed {
            return Err(AegisError::NotFound("member not found".into()));
        }
        audit(
            &state,
            &context,
            "member.removed",
            "user",
            Some(user_id),
            None,
        )
        .await;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"removed": true}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// Request to update a member's role or profile.
#[derive(Debug, Deserialize)]
pub struct UpdateMemberRoleRequest {
    pub role: Option<String>,
    pub name: Option<String>,
}

/// `PATCH /api/org/members/:userId`
pub async fn update_member_role(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(user_id): Path<Uuid>,
    Json(request): Json<UpdateMemberRoleRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;

        if request.role.is_none() && request.name.is_none() {
            return Err(AegisError::BadRequest(
                "at least one of role or name must be provided".into(),
            ));
        }

        if let Some(ref role) = request.role {
            if !matches!(role.as_str(), "owner" | "admin" | "member" | "viewer") {
                return Err(AegisError::BadRequest(
                    "role must be one of: owner, admin, member, viewer".into(),
                ));
            }

            repo::add_member(pool, context.org_id, user_id, role, context.user_id).await?;

            audit(
                &state,
                &context,
                "member.role_updated",
                "user",
                Some(user_id),
                Some(serde_json::json!({"role": role})),
            )
            .await;
        }

        if let Some(ref name) = request.name {
            sqlx::query("UPDATE users SET name = $1, updated_at = NOW() WHERE id = $2")
                .bind(name.trim())
                .bind(user_id)
                .execute(pool)
                .await
                .map_err(AegisError::Database)?;

            audit(
                &state,
                &context,
                "member.name_updated",
                "user",
                Some(user_id),
                Some(serde_json::json!({"name": name.trim()})),
            )
            .await;
        }

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "updated": true,
                "role": request.role,
                "name": request.name,
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

// ---------------------------------------------------------------------------
// Provider credentials (BYOK)
// ---------------------------------------------------------------------------

/// `POST /api/providers`
#[derive(Debug, Deserialize)]
pub struct CreateCredentialRequest {
    pub provider: String,
    pub api_key: String,
    #[serde(default)]
    pub base_url: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub is_default: Option<bool>,
}

/// `GET /api/providers`
///
/// Never returns key material — [`repo::ProviderCredential`] marks the ciphertext
/// `#[serde(skip)]`, so only the hint and label are visible.
pub async fn list_providers(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let credentials = repo::list_credentials(state.db()?, context.org_id).await?;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"providers": credentials}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/providers/health` — the system check: which of this organisation's provider
/// credentials the last sweep could reach.
///
/// Reader-gated but writer-filtered for the same reason [`list_providers`] is: a viewer who
/// cannot see that credentials exist should not learn how many there are from their health
/// summary either.
///
/// The figures come from whatever `workers::provider_health` last recorded, so the response
/// carries `checked_at` — a summary with no timestamp invites reading a stale "all good" as
/// a live one.
pub async fn provider_health(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        if !context.can_write() {
            return Ok::<_, AegisError>(respond(
                StatusCode::OK,
                serde_json::json!({"providers": [], "totals": null, "checked_at": null}),
            ));
        }

        let rows = repo::provider_health_summary(state.db()?, context.org_id).await?;

        let credentials: i64 = rows.iter().map(|r| r.credentials).sum();
        let reachable: i64 = rows.iter().map(|r| r.reachable).sum();
        let unreachable: i64 = rows.iter().map(|r| r.unreachable).sum();
        let unchecked: i64 = rows.iter().map(|r| r.unchecked).sum();
        let checked_at = rows.iter().filter_map(|r| r.last_checked_at).max();

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "providers": rows,
                "totals": {
                    "providers": rows.len(),
                    "credentials": credentials,
                    "reachable": reachable,
                    "unreachable": unreachable,
                    "unchecked": unchecked,
                },
                "checked_at": checked_at,
                "interval_hours": state.config.provider_health_interval_hours,
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

// ---------------------------------------------------------------------------
// SCIM token self-service
//
// `repo::create_scim_token` existed and was tested; nothing in the management API ever
// called it, so an organisation wanting SCIM provisioning had no way to get a token
// without us running a direct database write on their behalf. Found in the enterprise
// readiness audit.
//
// Enterprise only, on the effective plan (audit A-050). `billing::features` puts SCIM
// under Enterprise and the dashboard hides this section below it, but these three
// handlers checked role and never plan — so a Free org's owner could mint a token with a
// direct API call and provision users through `/scim/v2`. Same two guards as SSO and the
// audit log (`require_writer`/`require_reader`, then `require_plan_feature`); the
// protocol endpoints refuse a token whose organisation has since dropped below Enterprise
// (`routes::enterprise::authenticate_scim`), so a token issued here never outlives the
// plan that pays for it.
// ---------------------------------------------------------------------------

/// `POST /api/scim-tokens`
///
/// Requires owner or admin, the same bar as every other action that changes how the
/// organisation can be administered — a SCIM token can deprovision every member, which is
/// a strictly more powerful action than most things `require_writer` already gates.
pub async fn create_scim_token(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        require_plan_feature(
            &state,
            context.org_id,
            crate::billing::features::Feature::Enterprise,
        )
        .await?;
        let pool = state.db()?;

        let generated = crypto::generate_scim_token();
        let token_id = repo::create_scim_token(pool, context.org_id, &generated.hash).await?;
        audit(
            &state,
            &context,
            "scim_token.created",
            "scim_token",
            Some(token_id),
            None,
        )
        .await;

        Ok::<_, AegisError>(respond(
            StatusCode::CREATED,
            serde_json::json!({
                "id": token_id,
                "token": generated.plaintext,
                "note": "shown once — store it now. Configure it as the bearer token in \
                         your identity provider's SCIM connector.",
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/scim-tokens`
pub async fn list_scim_tokens(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        require_plan_feature(
            &state,
            context.org_id,
            crate::billing::features::Feature::Enterprise,
        )
        .await?;
        let pool = state.db()?;
        let tokens = repo::list_scim_tokens(pool, context.org_id).await?;
        Ok::<_, AegisError>(respond(StatusCode::OK, tokens))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `DELETE /api/scim-tokens/:id`
///
/// Plan-gated like issuing and listing, and like disabling SSO. Below Enterprise a token
/// cannot be revoked here, but it cannot be used either: `/scim/v2` refuses it until the
/// organisation is back on a plan that includes SCIM, and it can be revoked then.
pub async fn revoke_scim_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(token_id): Path<Uuid>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        require_plan_feature(
            &state,
            context.org_id,
            crate::billing::features::Feature::Enterprise,
        )
        .await?;
        let pool = state.db()?;

        let revoked = repo::revoke_scim_token(pool, context.org_id, token_id).await?;
        if !revoked {
            return Err(AegisError::NotFound(
                "SCIM token not found or already revoked".into(),
            ));
        }
        audit(
            &state,
            &context,
            "scim_token.revoked",
            "scim_token",
            Some(token_id),
            None,
        )
        .await;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"revoked": true}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/providers`
pub async fn create_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateCredentialRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        require_plan_feature(
            &state,
            context.org_id,
            crate::billing::features::Feature::Byok,
        )
        .await?;
        let pool = state.db()?;

        // Free plan allows up to 2 BYOK provider keys; Pro and higher have unlimited keys.
        // Judged on the effective plan like every other plan limit — it used to be skipped
        // for every self-hosted deployment, whatever the org's plan (audit A-006).
        let org = repo::find_org(pool, context.org_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("organisation not found".into()))?;
        if state.config.effective_plan(&org.plan) == "free" {
            let existing = repo::list_credentials(pool, context.org_id).await?;
            let updating_existing = existing.iter().any(|c| c.provider == request.provider);
            if !updating_existing && existing.len() >= 2 {
                return Err(AegisError::PlanRestricted {
                    feature: "free tier allows up to 2 BYOK provider keys. Upgrade to Pro for unlimited keys".into(),
                    required_plan: "pro".to_string(),
                });
            }
        }

        if state.providers.get(&request.provider).is_none() {
            return Err(AegisError::BadRequest(format!(
                "unknown provider {:?}. Supported: {}",
                request.provider,
                state.providers.ids().join(", ")
            )));
        }
        if request.api_key.trim().is_empty() {
            return Err(AegisError::BadRequest("an API key is required".into()));
        }
        if request.provider == "custom" && request.base_url.is_none() {
            return Err(AegisError::BadRequest(
                "a custom provider requires a base_url".into(),
            ));
        }
        // Every adapter honours base_url as a literal override, which makes it a
        // server-side-request-forgery vector against the gateway's own infrastructure —
        // cloud metadata services, internal admin panels, anything reachable from where
        // this process runs — for any org that can write a credential, which today means
        // any organisation at all, free tier included. See middleware/ssrf_guard.rs.
        if let Some(base_url) = request.base_url.as_deref() {
            ssrf_guard::validate_base_url(base_url).await?;
        }

        let key = request.api_key.trim();
        let encrypted = crypto::encrypt(&state.config.master_key, key.as_bytes())?;
        // Last four characters only — enough for a human to tell two keys apart, useless
        // to anyone who obtains it.
        let hint: String = key
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();

        let credential = repo::create_credential(
            pool,
            context.org_id,
            &request.provider,
            &encrypted,
            Some(&format!("...{hint}")),
            request.base_url.as_deref(),
            request.label.as_deref(),
            request.is_default.unwrap_or(true),
        )
        .await?;
        // What the provider told the org's previous key ("no such model") is no evidence
        // about this one; only a success used to clear it (fix round 2 review).
        crate::engine::reachability::clear_provider_unavailable(
            state.store.as_ref(),
            &crate::engine::reachability::credential_scope(context.org_id, true),
            &request.provider,
        )
        .await;

        audit(
            &state,
            &context,
            "credential.added",
            "provider_credential",
            Some(credential.id),
            // The provider name is safe to log; the key is not, and is not here.
            Some(serde_json::json!({"provider": request.provider})),
        )
        .await;

        Ok::<_, AegisError>(respond(StatusCode::CREATED, credential))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `DELETE /api/providers/:id`
pub async fn delete_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(credential_id): Path<Uuid>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;
        let provider = repo::find_credential(pool, context.org_id, credential_id)
            .await?
            .map(|credential| credential.provider);
        let deleted = repo::delete_credential(pool, context.org_id, credential_id).await?;
        if !deleted {
            return Err(AegisError::NotFound("credential not found".into()));
        }
        // The deleted key's "no such model" answers say nothing about whichever key (or
        // none) now serves the provider (fix round 2 review).
        if let Some(provider) = provider {
            crate::engine::reachability::clear_provider_unavailable(
                state.store.as_ref(),
                &crate::engine::reachability::credential_scope(context.org_id, true),
                &provider,
            )
            .await;
        }
        audit(
            &state,
            &context,
            "credential.deleted",
            "provider_credential",
            Some(credential_id),
            None,
        )
        .await;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"deleted": true}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// The row model discovery records for an id a provider's `/models` listed that the
/// catalogue has no verified price for: inactive, $0, sourced
/// [`crate::engine::reachability::DISCOVERED_UNPRICED`].
///
/// **No price is guessed any more.** This used to price such an id at a placeholder
/// ($2.50/$10 for "frontier", $0.15/$0.60 for anything named flash or mini) and, for most
/// providers, write it active — which is how TTS, image, music and legacy completion
/// models, and dated snapshots, came to be offered, routed and billed at made-up prices
/// (pricing audit PQ-015, the founder's reachability request). A placeholder is no
/// ceiling either: GPT-6 Astra is $10/$50. The row is never loaded into the pricing table
/// (`repo::load_pricing` skips it), so routing and billing treat the id as unknown;
/// `GET /api/admin/pricing` lists it for an operator to price.
///
/// The tier and capability flags are the name heuristics' reading, kept as hints for
/// whoever prices the row; nothing reads them until a verified row supersedes this one.
pub fn discovered_unpriced_row(provider: &str, raw_id: &str) -> repo::PricingRow {
    let canonical_id = if raw_id.starts_with(&format!("{provider}/")) {
        raw_id.to_string()
    } else {
        format!("{provider}/{raw_id}")
    };
    let bare_id = raw_id
        .strip_prefix(&format!("{provider}/"))
        .unwrap_or(raw_id);
    let lowered = bare_id.to_ascii_lowercase();

    let is_embedding = lowered.contains("embed") || lowered.contains("bge-");
    let is_moderation = lowered.contains("moderation");
    let is_legacy = lowered.contains("babbage") || lowered.contains("davinci");
    let is_audio_stt = lowered.contains("whisper") || lowered.contains("transcribe");
    let is_audio_tts =
        lowered.contains("tts") || lowered.contains("speech") || lowered.contains("lyria");
    let is_image = lowered.contains("dall-e")
        || lowered.contains("image")
        || lowered.contains("imagen")
        || lowered.contains("flux");
    let is_video = lowered.contains("sora") || lowered.contains("veo") || lowered.contains("video");
    let is_non_chat = is_embedding
        || is_moderation
        || is_legacy
        || is_audio_stt
        || is_audio_tts
        || is_image
        || is_video;

    let supports_chat = !is_non_chat;
    let supports_tools =
        supports_chat && !lowered.contains("instruct") && !lowered.contains("nano");
    let supports_vision = lowered.contains("vision")
        || lowered.contains("4v")
        || lowered.contains("vl")
        || lowered.contains("omni")
        || lowered.contains("image")
        || lowered.contains("4o")
        || lowered.contains("gemini")
        || lowered.contains("sonnet")
        || lowered.contains("opus")
        || lowered.contains("gpt-5")
        || lowered.contains("gpt-6");

    let is_cheap = is_embedding
        || is_moderation
        || is_legacy
        || lowered.contains("nano")
        || lowered.contains("flash")
        || lowered.contains("haiku")
        || lowered.contains("small")
        || lowered.contains("instant")
        || lowered.contains("air")
        || lowered.contains("gpt-3.5")
        || lowered.contains("4o-mini")
        || lowered.contains("lite")
        || lowered.contains("turbo-1106")
        || lowered.contains("turbo-0125")
        || lowered.contains("turbo-16k")
        || lowered.contains("ft:gpt-3.5")
        || lowered.contains("ft:gpt-4o-mini")
        || lowered.contains("ft:babbage")
        || lowered.contains("ft:davinci");

    let is_flagship = lowered.contains("opus")
        || lowered.contains("fable")
        || (lowered.contains("o1") && !lowered.contains("mini"))
        || (lowered.contains("o3") && !lowered.contains("mini"))
        || lowered.contains("deep-research")
        || lowered.contains("argon")
        || lowered.contains("kimi-k3")
        || lowered.contains("qwen-max")
        || (lowered.contains("glm-5") && !lowered.contains("flash"))
        || (lowered.contains("gpt-5")
            && !lowered.contains("mini")
            && !lowered.contains("nano")
            && !lowered.contains("image")
            && !lowered.contains("audio")
            && !lowered.contains("realtime"))
        || (lowered.contains("gpt-6") && !lowered.contains("mini") && !lowered.contains("nano"));

    let is_premium = lowered.contains("sonnet")
        || (lowered.contains("gemini")
            && lowered.contains("pro")
            && !lowered.contains("image")
            && !lowered.contains("tts"))
        || (lowered.contains("gpt-4o")
            && !lowered.contains("mini")
            && !lowered.contains("transcribe"))
        || (lowered.contains("gpt-4.1") && !lowered.contains("mini") && !lowered.contains("nano"))
        || lowered.contains("large");

    let tier = if is_cheap {
        "cheap"
    } else if is_video || is_flagship {
        "frontier"
    } else if is_premium {
        "premium"
    } else {
        // Workhorse Mid tier (minis, flashes, audio, transcribe, codestral, gemma, ft:gpt-4o, etc.)
        "mid"
    };

    let context_window =
        if lowered.contains("long") || lowered.contains("1m") || lowered.contains("glm-5.3") {
            1_000_000
        } else if lowered.contains("128k") || lowered.contains("glm-4") || lowered.contains("glm-5")
        {
            128_000
        } else if is_embedding {
            8_192
        } else {
            131_072
        };

    repo::PricingRow {
        model_id: canonical_id,
        provider: provider.to_string(),
        display_name: format!("{} ({bare_id})", provider.to_uppercase()),
        tier: tier.to_string(),
        input_cost_per_mtok_mc: 0,
        output_cost_per_mtok_mc: 0,
        context_window,
        supports_tools,
        supports_vision,
        supports_chat,
        is_active: false,
        source: format!(
            "{} — listed by the live {provider} /models endpoint {}; no official price, add \
             one with docs/runbooks/pricing-update.md (name suggests the {tier} tier)",
            crate::engine::reachability::DISCOVERED_UNPRICED,
            Utc::now().format("%Y-%m-%d"),
        ),
        cache_read_bp: 10_000,
        cache_write_bp: 10_000,
        long_context_threshold_tokens: None,
        long_context_input_per_mtok_mc: None,
        long_context_output_per_mtok_mc: None,
    }
}

/// The `model_pricing` row model discovery writes for an id a provider's `/models` listed,
/// if any.
///
/// * None for an id the table already prices from a verified source and the same provider
///   — the id itself, an alias the gateway serves as it, or a dated snapshot of it
///   (`gpt-5.4-mini-2026-03-17`, `claude-haiku-4-5-20251001`). Billing already prices a
///   snapshot with no row of its own as its model (`PricingTable::cost_of`). Discovery used
///   to write a copy of the model's price under the snapshot's id, and because `resolve()`
///   matches an exact row before the dateless model, the next price change to the model
///   left every copied snapshot billing the old price — invisible to the nightly drift
///   check, which compares a row with itself (fix round 2 review). Before that it wrote a
///   guessed placeholder (GPT-5.4 mini at $0.40/$1.60 against $0.75/$4.50, PQ-015).
/// * None for an OpenAI fine-tune (`ft:…:<org-name>:…`): it is the organisation's own,
///   and `model_pricing` is the platform's one price list, read for every tenant. The
///   organisation's own listing still records it (`provider_model_discovery`).
/// * Otherwise, for every provider, [`discovered_unpriced_row`]: inactive, unpriced, never
///   loaded, routed or listed, shown to an operator to price. Providers other than OpenAI,
///   Anthropic and Google used to get an active placeholder-priced row (an ASSUMPTION of
///   the first pricing review); the reachability work removed that guessed-price path for
///   all of them.
fn discovered_model_row(
    pricing: &crate::metering::pricing::PricingTable,
    provider: &str,
    raw_id: &str,
) -> Option<repo::PricingRow> {
    use crate::metering::pricing::{snapshot_base, UNVERIFIED};

    let row = discovered_unpriced_row(provider, raw_id);
    let bare = crate::providers::native_model_id(provider, &row.model_id);
    if bare.starts_with("ft:") {
        return None;
    }
    let verified = |m: &&crate::metering::pricing::ModelPricing| {
        m.provider == provider
            && !m.source.contains(UNVERIFIED)
            && !m.source.contains("Discovered")
            && !crate::engine::reachability::is_unpriced(m)
    };
    // `get` already follows aliases and `-YYYY-MM-DD` snapshots; Anthropic's
    // `-YYYYMMDD` snapshots need `snapshot_base`.
    let known = pricing.get(&row.model_id).filter(verified).or_else(|| {
        snapshot_base(&row.model_id)
            .and_then(|base| pricing.get(base))
            .filter(verified)
    });
    known.is_none().then_some(row)
}

/// The most "discovered, unpriced" rows one credential test adds to the platform's shared
/// price list. A listing may hold [`crate::engine::reachability::MAX_LISTED_IDS`] ids, and
/// each new one was a row, one `INSERT` at a time, on every test call (integration review,
/// release 2).
pub(crate) const MAX_DISCOVERED_ROWS_PER_TEST: usize = 200;

/// The most current "discovered, unpriced" rows the shared price list holds for one
/// provider; a credential test past it adds none, so repeated tests with fresh listings
/// cannot grow the table without bound.
pub(crate) const MAX_DISCOVERED_ROWS_PER_PROVIDER: i64 = 1_000;

/// Whether a credential reaches the provider's own API — its default base URL (or, for
/// Z.ai, one of the platform-known endpoints the adapter falls back through) — rather than
/// a base URL the organisation chose. Only the provider's own listing is evidence about
/// the provider's catalogue: a custom base URL is a server the tenant controls, whose ids
/// can be anything, including names private to that tenant, and they would land in the
/// platform-wide price list every operator reads (integration review, release 2).
fn is_platform_endpoint(provider_id: &str, default_base_url: &str, base_url: Option<&str>) -> bool {
    let Some(base_url) = base_url else {
        return true;
    };
    let base_url = base_url.trim().trim_end_matches('/');
    base_url == default_base_url.trim_end_matches('/')
        || (provider_id == "zai"
            && crate::providers::zai::FALLBACK_BASE_URLS
                .iter()
                .any(|known| known.trim_end_matches('/') == base_url))
}

/// The "discovered, unpriced" rows a credential test records for `candidates`: none from
/// a custom endpoint, none once `provider` already holds
/// [`MAX_DISCOVERED_ROWS_PER_PROVIDER`], and at most [`MAX_DISCOVERED_ROWS_PER_TEST`].
fn discovered_rows_to_record(
    pricing: &crate::metering::pricing::PricingTable,
    provider: &str,
    candidates: &[String],
    platform_endpoint: bool,
    already_recorded: i64,
) -> Vec<repo::PricingRow> {
    if !platform_endpoint {
        return Vec::new();
    }
    let room = (MAX_DISCOVERED_ROWS_PER_PROVIDER - already_recorded).max(0) as usize;
    let mut seen = std::collections::HashSet::new();
    candidates
        .iter()
        .filter_map(|id| discovered_model_row(pricing, provider, id))
        .filter(|row| seen.insert(row.model_id.clone()))
        .take(room.min(MAX_DISCOVERED_ROWS_PER_TEST))
        .collect()
}

/// `POST /api/providers/:id/test`
///
/// Sends a one-token completion to confirm the stored key actually works. Customers
/// mistype keys constantly, and finding out during a production request is worse than
/// finding out on the settings page.
pub async fn test_provider(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(credential_id): Path<Uuid>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;

        let credential = repo::find_credential(pool, context.org_id, credential_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("credential not found".into()))?;

        let provider = state
            .providers
            .get(&credential.provider)
            .ok_or_else(|| AegisError::BadRequest("unknown provider".into()))?;

        let plaintext = state
            .config
            .master_keys()
            .decrypt(crypto::KeyScope::Global, &credential.encrypted_key)?;
        let key = String::from_utf8(plaintext).map_err(|_| AegisError::Crypto)?;
        let live = match &credential.base_url {
            Some(base_url) => crate::providers::Credential::with_base_url(key, base_url.clone()),
            None => crate::providers::Credential::new(key),
        };

        let mut candidates: Vec<String> = Vec::new();

        // 1. Try querying the provider's live /models endpoint to discover the account's accessible active models
        let base_url = credential
            .base_url
            .as_deref()
            .unwrap_or_else(|| provider.default_base_url());
        // Anthropic pages its list at 20 and Google at 50 by default; ask for the most a
        // page may hold (1000 for both), so a listing is complete in one call. A listing
        // that still says it has more is not recorded (see `listing_is_complete`).
        let page_size =
            crate::engine::reachability::listing_page_query(credential.provider.as_str());
        let models_url = format!("{}/models{page_size}", base_url.trim_end_matches('/'));
        let send_models_query = |target_url: &str| {
            let mut req = state
                .http
                .get(target_url)
                .timeout(std::time::Duration::from_secs(8));
            for (k, v) in provider.auth_headers(&live) {
                req = req.header(k, v);
            }
            req
        };

        let mut models_res = send_models_query(&models_url).send().await.ok();
        let mut detected_base_url: Option<String> = None;

        // If a ZAI key was tested without an explicit base_url, find which of its
        // endpoints the key actually authenticates against. A GLM Coding Plan key is
        // rejected by the general endpoint but valid on /api/coding/paas/v4, so the
        // chain probed here must match the one the adapter serves traffic through
        // (`zai::FALLBACK_BASE_URLS`) — anything shorter reports a working key as
        // unreachable. The first base that accepts the key is persisted as the
        // credential's base_url so later requests skip the dead endpoints.
        if credential.provider == "zai" && credential.base_url.is_none() {
            if models_res.as_ref().map(|r| r.status().is_success()) == Some(true) {
                detected_base_url = Some(crate::providers::zai::INTERNATIONAL_BASE_URL.to_string());
            } else {
                for base in crate::providers::zai::FALLBACK_BASE_URLS.iter().skip(1) {
                    let candidate = format!("{}/models", base.trim_end_matches('/'));
                    if let Ok(m_res) = send_models_query(&candidate).send().await {
                        if m_res.status().is_success() {
                            models_res = Some(m_res);
                            detected_base_url = Some(base.to_string());
                            break;
                        }
                    }
                }
            }
        }

        if let Some(w_url) = detected_base_url {
            let _ =
                repo::update_credential_base_url(pool, context.org_id, credential_id, &w_url).await;
        }

        // Every id the provider listed, as its API names it, and whether the list was
        // complete. Only a complete list is recorded as the key's reach.
        //
        // Read up to `MAX_LISTING_BYTES` and kept only up to `MAX_LISTED_IDS`: a custom
        // endpoint's base URL is a server the tenant controls, and every id listed becomes
        // a probe candidate, a discovery row and part of a listing read on every request
        // (track Q review round 3). A longer listing is ignored whole, as an unreadable one
        // is: the adapter's own model list is probed instead.
        let mut listed: Vec<String> = Vec::new();
        let mut listing_complete = false;
        if let Some(res) = models_res {
            if res.status().is_success() {
                if let Some(json) = crate::engine::reachability::read_listing(res).await {
                    listed = crate::engine::reachability::listed_model_ids(&json);
                    listing_complete = crate::engine::reachability::listing_is_complete(&json);
                }
            }
        }
        if listed.len() > crate::engine::reachability::MAX_LISTED_IDS {
            tracing::warn!(
                provider = %credential.provider,
                listed = listed.len(),
                "the provider's model listing is longer than any real one; ignored"
            );
            listed.clear();
            listing_complete = false;
        }
        // Chat candidates to probe and to record prices for; the listing itself keeps
        // every id.
        for id in &listed {
            if !id.contains("embed")
                && !id.contains("whisper")
                && !id.contains("tts")
                && !id.contains("guard")
                && !id.contains("moderation")
                && !id.contains("dall-e")
                && !id.contains("aqa")
                && !id.contains("imagen")
            {
                candidates.push(id.clone());
            }
        }

        // Availability, never a price (engine::reachability): what this key's provider
        // serves it, so the catalogue and the router stop offering what it cannot call.
        //
        // Recorded only for the key requests for this provider actually go out on
        // (`openai_compat::dispatch_credential`). The listing is kept per organisation and
        // provider, and an org may hold several keys for one provider, from projects with
        // access to different models: testing a second key recorded *its* reach while
        // requests kept going out on the first (fix round 2 review).
        let is_dispatch_key = crate::routes::openai_compat::dispatch_credential(
            &repo::list_credentials(pool, context.org_id).await?,
            &credential.provider,
        )
        .is_some_and(|dispatched| dispatched.id == credential_id);
        if !listed.is_empty() && listing_complete && !is_dispatch_key {
            tracing::info!(
                provider = %credential.provider,
                "tested key is not the one requests for this provider use; its model listing is not recorded"
            );
        } else if !listed.is_empty() && listing_complete {
            if let Err(e) = repo::record_provider_model_discovery(
                pool,
                context.org_id,
                &credential.provider,
                &listed,
            )
            .await
            {
                tracing::warn!(
                    provider = %credential.provider,
                    error = %e,
                    "the provider's model listing could not be recorded"
                );
            }
        } else if !listed.is_empty() {
            tracing::warn!(
                provider = %credential.provider,
                listed = listed.len(),
                "the provider's model listing has more pages; not recorded, so it narrows nothing"
            );
        }

        // 2. Fall back to static supported models if /models was not supported or returned none
        if candidates.is_empty() {
            for m in provider.supported_models() {
                if !m.contains("embed") {
                    candidates.push(m.to_string());
                }
            }
        }

        // 3. Record the discovered ids the catalogue has no price for in model_pricing, as
        // "discovered, unpriced": nothing routes, lists or bills them; an operator prices
        // them. A model the table already prices (a dated snapshot of one included) needs
        // no row, and an org's own fine-tune gets none (`discovered_model_row`). Existing
        // rows are never touched (pricing audit PQ-015). The static fallback list is the
        // adapter's own, not the provider's, so it records nothing.
        //
        // Only from the provider's own endpoint, and bounded: see `is_platform_endpoint` and
        // `discovered_rows_to_record`.
        if !listed.is_empty() {
            let platform_endpoint = is_platform_endpoint(
                &credential.provider,
                provider.default_base_url(),
                credential.base_url.as_deref(),
            );
            let already_recorded = if platform_endpoint {
                repo::count_discovered_unpriced_models(pool, Some(&credential.provider))
                    .await
                    .unwrap_or(MAX_DISCOVERED_ROWS_PER_PROVIDER)
            } else {
                tracing::info!(
                    provider = %credential.provider,
                    "listing came from a custom base URL; its ids are not added to the shared price list"
                );
                0
            };
            let pricing = state.pricing();
            let rows = discovered_rows_to_record(
                &pricing,
                &credential.provider,
                &candidates,
                platform_endpoint,
                already_recorded,
            );
            if !rows.is_empty() {
                let _ = repo::batch_upsert_discovered_models(pool, &rows).await;
                let _ = crate::workers::pricing_refresh::refresh_once(&state).await;
            }
        }

        let mut ok = false;
        let mut last_err = None;

        for model in &candidates {
            let probe = crate::types::NormalizedRequest {
                max_tokens: Some(10),
                ..crate::types::NormalizedRequest::simple(model, "ping")
            };

            let result = provider
                .chat(
                    &state.http,
                    &probe,
                    model,
                    &live,
                    std::time::Duration::from_secs(10),
                    None,
                )
                .await;

            tracing::info!(
                provider = %credential.provider,
                model = %model,
                ok = result.is_ok(),
                "credential test probe attempt"
            );

            match result {
                Ok(_) => {
                    ok = true;
                    last_err = None;
                    break;
                }
                Err(e) => {
                    tracing::warn!(
                        provider = %credential.provider,
                        model = %model,
                        error = %e,
                        "credential test probe model failed"
                    );
                    last_err = Some(e);
                }
            }
        }

        let _ = repo::record_credential_test(pool, context.org_id, credential_id, ok).await;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "ok": ok,
                "provider": credential.provider,
                "discovered_models": candidates,
                "model_count": candidates.len(),
                "error": last_err.map(|e| e.to_string()),
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

// ---------------------------------------------------------------------------
// Policies, teams, budgets
// ---------------------------------------------------------------------------

/// `GET /api/policies`
pub async fn list_policies(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let policies = repo::list_policies(state.db()?, context.org_id).await?;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"policies": policies}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/policies`
#[derive(Debug, Deserialize)]
pub struct CreatePolicyRequest {
    pub name: String,
    pub rules: serde_json::Value,
}

/// `POST /api/policies`
pub async fn create_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreatePolicyRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        require_plan_feature(
            &state,
            context.org_id,
            crate::billing::features::Feature::Policies,
        )
        .await?;
        let pool = state.db()?;

        // Validate before storing. A policy that fails to parse degrades silently to
        // default routing, so the moment to catch it is now, while a human is looking.
        let parsed = crate::engine::policy::RoutingPolicy::from_json(&request.rules.to_string());
        if parsed.is_empty()
            && !request
                .rules
                .as_array()
                .map(|a| a.is_empty())
                .unwrap_or(false)
        {
            return Err(AegisError::BadRequest(
                "rules must be an array of {\"when\": {...}, \"then\": {...}} objects".into(),
            ));
        }

        let policy =
            repo::create_policy(pool, context.org_id, &request.name, &request.rules).await?;

        // Policies are cached for five minutes; drop it so the change applies now.
        let _ = state
            .store
            .del(&format!("aegis:policy:{}", context.org_id))
            .await;

        audit(
            &state,
            &context,
            "policy.created",
            "routing_policy",
            Some(policy.id),
            Some(serde_json::json!({"name": policy.name})),
        )
        .await;

        Ok::<_, AegisError>(respond(StatusCode::CREATED, policy))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `DELETE /api/policies/:id`
pub async fn delete_policy(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(policy_id): Path<Uuid>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let deleted = repo::delete_policy(state.db()?, context.org_id, policy_id).await?;
        if !deleted {
            return Err(AegisError::NotFound("policy not found".into()));
        }
        let _ = state
            .store
            .del(&format!("aegis:policy:{}", context.org_id))
            .await;
        audit(
            &state,
            &context,
            "policy.deleted",
            "routing_policy",
            Some(policy_id),
            None,
        )
        .await;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"deleted": true}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/org/teams`
pub async fn list_teams(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let teams = repo::list_teams(state.db()?, context.org_id).await?;
        Ok::<_, AegisError>(respond(StatusCode::OK, serde_json::json!({"teams": teams})))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/org/teams`
#[derive(Debug, Deserialize)]
pub struct CreateTeamRequest {
    pub name: String,
    #[serde(default)]
    pub monthly_budget_mc: Option<i64>,
    /// This project's default routing mode, for keys that set none of their own. See
    /// [`UpdateKeyRequest::default_routing_mode`].
    #[serde(default)]
    pub default_routing_mode: Option<String>,
}

/// `POST /api/org/teams`
pub async fn create_team(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateTeamRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        require_plan_feature(
            &state,
            context.org_id,
            crate::billing::features::Feature::TeamManagement,
        )
        .await?;
        let default_routing_mode = request
            .default_routing_mode
            .as_deref()
            .map(validate_routing_mode)
            .transpose()?;
        let team = repo::create_team(
            state.db()?,
            context.org_id,
            &request.name,
            request.monthly_budget_mc,
            default_routing_mode.as_deref(),
        )
        .await?;
        // The create form's budget figure used to land only in teams.monthly_budget_mc —
        // a column the enforcement path never read, so the number capped nothing
        // (migration 0015 backfills existing teams; this is where new ones get their
        // enforced row). No separate plan gate: Budgets and TeamManagement both floor at
        // the Team plan, so a caller allowed to create the project is on a plan allowed
        // to cap it.
        if let Some(monthly_budget_mc) = request.monthly_budget_mc.filter(|mc| *mc > 0) {
            repo::create_budget(
                state.db()?,
                repo::NewBudget {
                    org_id: context.org_id,
                    team_id: Some(team.id),
                    api_key_id: None,
                    user_id: None,
                    region: None,
                    period: "monthly",
                    limit_mc: monthly_budget_mc,
                    limit_tokens: None,
                    hard_limit: true,
                },
            )
            .await?;
            crate::middleware::budget::invalidate_limits(state.store.as_ref(), context.org_id)
                .await;
        }
        audit(
            &state,
            &context,
            "team.created",
            "team",
            Some(team.id),
            None,
        )
        .await;
        // Wrapped rather than bare: the dashboard reads `response.team.id` to route
        // straight into the new project's manage panel, and a bare row leaves no room
        // to add fields to this response later without another shape break.
        Ok::<_, AegisError>(respond(
            StatusCode::CREATED,
            serde_json::json!({"team": team}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdateTeamRequest {
    pub name: String,
}

/// `PATCH /api/org/teams/:id` — rename a project. This is the only field a project's
/// identity has that changes independently of its usage: `usage_summary_for_team` and
/// `project_usage` are both keyed by `team_id`, never by name, so a rename touches zero
/// rows in `usage_records` — the dashboard's analytics for this project keep working under
/// the new label the instant it re-fetches the team list.
pub async fn update_team(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team_id): Path<Uuid>,
    Json(request): Json<UpdateTeamRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let name = request.name.trim();
        if name.is_empty() {
            return Err(AegisError::BadRequest(
                "a project name must not be empty".into(),
            ));
        }
        let team = repo::update_team(state.db()?, context.org_id, team_id, name)
            .await?
            .ok_or_else(|| AegisError::NotFound("team not found".into()))?;
        audit(
            &state,
            &context,
            "team.renamed",
            "team",
            Some(team.id),
            Some(serde_json::json!({"name": team.name})),
        )
        .await;
        Ok::<_, AegisError>(respond(StatusCode::OK, team))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `DELETE /api/org/teams/:id`
pub async fn delete_team(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team_id): Path<Uuid>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let deleted = repo::delete_team(state.db()?, context.org_id, team_id).await?;
        if !deleted {
            return Err(AegisError::NotFound("team not found".into()));
        }
        audit(
            &state,
            &context,
            "team.deleted",
            "team",
            Some(team_id),
            None,
        )
        .await;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"deleted": true}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/org/teams/{id}/members` — a project's roster, with each member's allocation
/// and month-to-date consumption of it (ADR-013). Reachable by anyone with project
/// access (org admin, or the team's own lead) — see [`assert_project_access`].
///
/// Wrapped as `{"members": [...]}`: the dashboard expects an envelope, and a bare array
/// cannot grow a field later without a second shape break.
pub async fn list_team_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team_id): Path<Uuid>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        assert_project_access(&state, &context, team_id).await?;
        let members =
            repo::list_team_members_with_usage(state.db()?, context.org_id, team_id).await?;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"members": members}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/org/teams/{id}/members` — add a person to a project, or change their role in
/// it. Org owner/admin only: per the RBAC matrix (IG-1 §1.6), *who* leads a project is an
/// organisation-level decision, not something a lead can grant to someone else or to
/// themselves.
pub async fn add_team_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team_id): Path<Uuid>,
    Json(request): Json<AddTeamMemberRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;
        if !repo::team_belongs_to_org(pool, team_id, context.org_id).await? {
            return Err(AegisError::NotFound("team not found".into()));
        }
        if !matches!(request.role.as_str(), "lead" | "member") {
            return Err(AegisError::BadRequest(
                "role must be 'lead' or 'member'".into(),
            ));
        }
        // The person being added must actually belong to this organisation — otherwise
        // this would be a way to grant a stranger visibility into the project's usage.
        if repo::role_in_org(pool, context.org_id, request.user_id)
            .await?
            .is_none()
        {
            return Err(AegisError::BadRequest(
                "user_id is not a member of this organisation".into(),
            ));
        }
        repo::add_team_member(pool, team_id, request.user_id, &request.role).await?;
        audit(
            &state,
            &context,
            "team.member_added",
            "team",
            Some(team_id),
            Some(serde_json::json!({"user_id": request.user_id, "role": request.role})),
        )
        .await;

        // Notify member of project assignment
        if let Ok(Some(target_user)) = repo::find_user_by_id(pool, request.user_id).await {
            let team_name = repo::find_team(pool, team_id)
                .await
                .ok()
                .flatten()
                .map(|t| t.name)
                .unwrap_or_else(|| "project".into());
            let org_name = repo::find_org(pool, context.org_id)
                .await
                .ok()
                .flatten()
                .map(|o| o.name)
                .unwrap_or_else(|| "Aegis".into());

            let role_label = match request.role.as_str() {
                "lead" => "Project Lead",
                _ => "Project Member",
            };
            let subject = format!("You've been added to project {team_name} in {org_name}");
            let text = format!(
                "Hello,\n\nYou have been added to the project '{team_name}' in {org_name} on Aegis with the standing of {role_label}.\n\n\
                 Log in to your Aegis dashboard to access project resources and view allocations:\n\
                 {}/team/{team_id}",
                state.config.app_url
            );
            let html = format!(
                r#"<!DOCTYPE html>
<html>
<body style="font-family: -apple-system, BlinkMacSystemFont, 'Segoe UI', Roboto, sans-serif; background: #0f172a; color: #f8fafc; padding: 40px 20px;">
  <div style="max-width: 520px; margin: 0 auto; background: #1e293b; border-radius: 16px; border: 1px solid #334155; padding: 32px;">
    <div style="font-size: 20px; font-weight: 700; color: #38bdf8; margin-bottom: 8px;">Aegis</div>
    <h1 style="font-size: 22px; font-weight: 700; color: #f8fafc; margin: 0 0 16px;">Added to {team_name}</h1>
    <p style="font-size: 15px; color: #94a3b8; line-height: 1.6; margin: 0 0 24px;">
      You have been added to project <strong style="color: #f8fafc;">{team_name}</strong> in {org_name} as a <strong style="color: #f8fafc;">{role_label}</strong>.
    </p>
    <div style="margin: 28px 0;">
      <a href="{}/team/{team_id}" style="display: inline-block; background: #0284c7; color: #ffffff; padding: 12px 24px; border-radius: 10px; font-size: 14px; font-weight: 600; text-decoration: none;">
        View Project &rarr;
      </a>
    </div>
  </div>
</body>
</html>"#,
                state.config.app_url
            );
            crate::workers::budget_alerts::send_email_for_org(
                &state,
                Some(context.org_id),
                &target_user.email,
                &subject,
                &text,
                Some(&html),
            )
            .await;
        }

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"team_id": team_id, "user_id": request.user_id, "role": request.role}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `DELETE /api/org/teams/{id}/members/{user_id}` — remove a person from a project.
/// Org owner/admin only, same reasoning as [`add_team_member`].
pub async fn remove_team_member(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((team_id, user_id)): Path<(Uuid, Uuid)>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;
        if !repo::team_belongs_to_org(pool, team_id, context.org_id).await? {
            return Err(AegisError::NotFound("team not found".into()));
        }
        let removed = repo::remove_team_member(pool, team_id, user_id).await?;
        if !removed {
            return Err(AegisError::NotFound("membership not found".into()));
        }
        // An allocation must not outlive the membership it belongs to: an orphaned
        // (team, user) budget row would silently re-cap this person the moment they are
        // re-added, with a number nobody has looked at since they left.
        repo::delete_membership_budget(pool, context.org_id, team_id, user_id).await?;
        crate::middleware::budget::invalidate_limits(state.store.as_ref(), context.org_id).await;
        audit(
            &state,
            &context,
            "team.member_removed",
            "team",
            Some(team_id),
            Some(serde_json::json!({"user_id": user_id})),
        )
        .await;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"removed": true}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// Body for [`add_team_member`].
#[derive(Debug, Deserialize)]
pub struct AddTeamMemberRequest {
    pub user_id: Uuid,
    /// `"lead"` or `"member"`.
    pub role: String,
}

/// Body for [`set_member_allocation`] — one member's share of one project (ADR-013).
#[derive(Debug, Deserialize)]
pub struct SetAllocationRequest {
    /// This member's monthly token ceiling inside this project.
    #[serde(default)]
    pub limit_tokens: Option<i64>,
    /// Optional money ceiling in micro-cents. When omitted, the row stores
    /// [`repo::UNCAPPED_MC`] — `limit_mc` is NOT NULL — and the allocation caps tokens
    /// only.
    #[serde(default)]
    pub limit_mc: Option<i64>,
    #[serde(default = "default_true")]
    pub hard_limit: bool,
}

/// `PUT /api/org/teams/{id}/members/{user_id}/allocation` — set or replace one member's
/// allocation inside one project: a `budgets` row scoped to (team_id, user_id), enforced
/// by the same reserve-then-true-up machinery as every other budget.
///
/// Standing matches the roster read ([`assert_project_access`]: org writers, or this
/// project's lead) on plans that include budgets. A lead allocating their project's
/// tokens is the workflow the feature exists for; who *leads* remains an org-level
/// decision ([`add_team_member`]).
pub async fn set_member_allocation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((team_id, user_id)): Path<(Uuid, Uuid)>,
    Json(request): Json<SetAllocationRequest>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        assert_project_lead_or_writer(&state, &context, team_id).await?;
        require_plan_feature(
            &state,
            context.org_id,
            crate::billing::features::Feature::Budgets,
        )
        .await?;
        let pool = state.db()?;
        // An allocation for someone not on this roster would cap nobody, and would be a
        // surprising row to find in the budgets table later.
        if repo::role_in_team(pool, team_id, user_id).await?.is_none() {
            return Err(AegisError::BadRequest(
                "user_id is not a member of this project".into(),
            ));
        }
        if let Some(tokens) = request.limit_tokens {
            if tokens < 0 {
                return Err(AegisError::BadRequest(
                    "limit_tokens must not be negative".into(),
                ));
            }
        }
        if let Some(mc) = request.limit_mc {
            if mc < 0 {
                return Err(AegisError::BadRequest(
                    "limit_mc must not be negative".into(),
                ));
            }
        }
        if request.limit_tokens.is_none() && request.limit_mc.is_none() {
            return Err(AegisError::BadRequest(
                "an allocation must set limit_tokens, limit_mc, or both — an allocation \
                 that caps nothing is a row with no meaning"
                    .into(),
            ));
        }
        let limit_mc = request.limit_mc.unwrap_or(repo::UNCAPPED_MC);
        let budget = repo::upsert_membership_budget(
            pool,
            context.org_id,
            team_id,
            user_id,
            limit_mc,
            request.limit_tokens,
            request.hard_limit,
        )
        .await?;
        // Non-negotiable after any budget write: without this, a raised quota takes up
        // to a minute to reach the enforcement path — which reads as "it didn't work"
        // to the operator still watching the page.
        crate::middleware::budget::invalidate_limits(state.store.as_ref(), context.org_id).await;
        audit(
            &state,
            &context,
            "team.allocation_set",
            "team",
            Some(team_id),
            Some(serde_json::json!({
                "user_id": user_id,
                "limit_tokens": request.limit_tokens,
                "hard_limit": request.hard_limit,
            })),
        )
        .await;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"allocation": budget}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `DELETE /api/org/teams/{id}/members/{user_id}/allocation` — clear one member's
/// allocation. Their spend inside the project goes back to being bounded by the
/// project's own budget and the org ceiling only.
pub async fn clear_member_allocation(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((team_id, user_id)): Path<(Uuid, Uuid)>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        assert_project_lead_or_writer(&state, &context, team_id).await?;
        require_plan_feature(
            &state,
            context.org_id,
            crate::billing::features::Feature::Budgets,
        )
        .await?;
        let cleared =
            repo::delete_membership_budget(state.db()?, context.org_id, team_id, user_id).await?;
        if !cleared {
            return Err(AegisError::NotFound(
                "no allocation set for this member".into(),
            ));
        }
        crate::middleware::budget::invalidate_limits(state.store.as_ref(), context.org_id).await;
        audit(
            &state,
            &context,
            "team.allocation_cleared",
            "team",
            Some(team_id),
            Some(serde_json::json!({"user_id": user_id})),
        )
        .await;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"cleared": true}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/budgets`
pub async fn list_budgets(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let budgets = repo::list_budgets(state.db()?, context.org_id).await?;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"budgets": budgets}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/budgets`
#[derive(Debug, Deserialize)]
pub struct CreateBudgetRequest {
    #[serde(default)]
    pub team_id: Option<Uuid>,
    #[serde(default)]
    pub api_key_id: Option<Uuid>,
    /// Cap one person's spend, summed across every key issued to them — "how much may this
    /// employee spend." Alone: org-wide for that person. Together with `team_id`: a
    /// membership allocation, this person's share of that one project (ADR-013). Combines
    /// with nothing else.
    #[serde(default)]
    pub user_id: Option<Uuid>,
    /// Cap one region's share of the organisation's spend, e.g. `eu-central`.
    ///
    /// Mutually exclusive with `team_id`, `api_key_id`, and `user_id` — a budget caps one
    /// counter, and a row naming several scopes would be ambiguous about which.
    #[serde(default)]
    pub region: Option<String>,
    #[serde(default = "default_period")]
    pub period: String,
    pub limit_mc: i64,
    /// An additional ceiling in tokens on the same scope, enforced independently of
    /// `limit_mc` — a request that is cheap in dollars can still be unbounded in tokens
    /// without one. Optional: omitting it caps money only, as every budget did before this
    /// field existed.
    #[serde(default)]
    pub limit_tokens: Option<i64>,
    #[serde(default = "default_true")]
    pub hard_limit: bool,
}

fn default_period() -> String {
    "monthly".to_string()
}

fn default_true() -> bool {
    true
}

/// `POST /api/budgets`
pub async fn create_budget(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateBudgetRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        require_plan_feature(
            &state,
            context.org_id,
            crate::billing::features::Feature::Budgets,
        )
        .await?;
        if request.limit_mc < 0 {
            return Err(AegisError::BadRequest("limit must not be negative".into()));
        }
        // The scope rule (ADR-013): team, api_key, and region are mutually exclusive, and
        // user_id combines only with team_id — "this person's share of this project." The
        // database CHECK enforces the same shape; a 400 naming the problem is a better
        // answer than a constraint violation surfacing as a 500.
        let names_team = request.team_id.is_some();
        let names_key = request.api_key_id.is_some();
        let names_region = request.region.is_some();
        if usize::from(names_team) + usize::from(names_key) + usize::from(names_region) > 1 {
            return Err(AegisError::BadRequest(
                "a budget caps one counter: set at most one of team_id, api_key_id, or \
                 region (user_id may additionally be combined with team_id)"
                    .into(),
            ));
        }
        if request.user_id.is_some() && (names_key || names_region) {
            return Err(AegisError::BadRequest(
                "user_id combines only with team_id — a member's allocation inside a \
                 project — not with api_key_id or region"
                    .into(),
            ));
        }
        if let Some(limit_tokens) = request.limit_tokens {
            if limit_tokens < 0 {
                return Err(AegisError::BadRequest(
                    "limit_tokens must not be negative".into(),
                ));
            }
        }
        // A budget scoped to a person must actually name someone in this organisation —
        // otherwise it silently caps nobody, which reads as "it isn't working" to whoever
        // configured it.
        if let Some(user_id) = request.user_id {
            if crate::db::repo::role_in_org(state.db()?, context.org_id, user_id)
                .await?
                .is_none()
            {
                return Err(AegisError::BadRequest(
                    "user_id is not a member of this organisation".into(),
                ));
            }
        }
        // And a membership allocation must name someone actually on that project's
        // roster, for the same reason plus one more: an allocation row for a
        // non-member is exactly what [`remove_team_member`] exists to clean up.
        if let (Some(team_id), Some(user_id)) = (request.team_id, request.user_id) {
            if repo::role_in_team(state.db()?, team_id, user_id)
                .await?
                .is_none()
            {
                return Err(AegisError::BadRequest(
                    "a membership allocation requires user_id to be a member of the \
                     team_id project"
                        .into(),
                ));
            }
        }
        if !["monthly", "daily"].contains(&request.period.as_str()) {
            return Err(AegisError::BadRequest(
                "period must be 'monthly' or 'daily'".into(),
            ));
        }
        // Enforcement reads month-to-date counters, so a daily row would refuse traffic for
        // the rest of the month after one heavy day. Say so rather than accepting a budget
        // that would behave nothing like its name.
        if request.period == "daily" {
            return Err(AegisError::BadRequest(
                "daily budgets are not enforced yet — the spend counters they would be \
                 checked against are monthly. Use 'monthly'."
                    .into(),
            ));
        }
        let budget = repo::create_budget(
            state.db()?,
            repo::NewBudget {
                org_id: context.org_id,
                team_id: request.team_id,
                api_key_id: request.api_key_id,
                user_id: request.user_id,
                region: request.region.as_deref(),
                period: &request.period,
                limit_mc: request.limit_mc,
                limit_tokens: request.limit_tokens,
                hard_limit: request.hard_limit,
            },
        )
        .await?;
        // A budget nobody can see take effect is worse than no budget. Drop the cached
        // limit set now rather than letting an operator watch a blocked customer stay
        // blocked for up to a minute after they raised the ceiling.
        crate::middleware::budget::invalidate_limits(state.store.as_ref(), context.org_id).await;
        audit(
            &state,
            &context,
            "budget.created",
            "budget",
            Some(budget.id),
            None,
        )
        .await;
        Ok::<_, AegisError>(respond(StatusCode::CREATED, budget))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `DELETE /api/budgets/:id`
pub async fn delete_budget(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(budget_id): Path<Uuid>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let deleted = repo::delete_budget(state.db()?, context.org_id, budget_id).await?;
        if !deleted {
            return Err(AegisError::NotFound("budget not found".into()));
        }
        crate::middleware::budget::invalidate_limits(state.store.as_ref(), context.org_id).await;
        audit(
            &state,
            &context,
            "budget.deleted",
            "budget",
            Some(budget_id),
            None,
        )
        .await;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"deleted": true}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

// ---------------------------------------------------------------------------
// Usage, savings, requests
// ---------------------------------------------------------------------------

/// Date range query parameters.
#[derive(Debug, Deserialize)]
pub struct RangeQuery {
    #[serde(default)]
    pub start: Option<DateTime<Utc>>,
    #[serde(default)]
    pub end: Option<DateTime<Utc>>,
    #[serde(default)]
    pub limit: Option<i64>,
    #[serde(default)]
    pub offset: Option<i64>,
    /// Narrow to one project. Only `list_requests`/`savings_report_csv` read this today;
    /// every other `RangeQuery` consumer simply ignores it, same as they already ignore
    /// `limit`/`offset` when it doesn't apply to them.
    #[serde(default)]
    pub team_id: Option<Uuid>,
    /// Narrow to one member. Read by the same two consumers as `team_id`; no extra
    /// access check on top of `require_reader`, because readers already see the whole
    /// org log and narrowing reveals strictly less.
    #[serde(default)]
    pub user_id: Option<Uuid>,
}

impl RangeQuery {
    /// Resolve to a concrete range, defaulting to the last 30 days.
    pub fn resolve(&self) -> (DateTime<Utc>, DateTime<Utc>) {
        let end = self.end.unwrap_or_else(Utc::now);
        let start = self.start.unwrap_or(end - Duration::days(30));
        (start, end)
    }
}

/// `GET /api/usage/summary`
pub async fn usage_summary(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(range): Query<RangeQuery>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let (start, end) = range.resolve();
        let summary =
            repo::usage_summary(state.analytics_db()?, context.org_id, start, end).await?;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "period": {"start": start, "end": end},
                "summary": summary,
                "derived": derived_usage_metrics(&summary),
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// The percentages and rollups every usage view derives the same way from a
/// [`repo::UsageSummary`], so the dashboard's org, project, and "my usage" views never
/// silently disagree about how a rate is computed.
fn derived_usage_metrics(summary: &repo::UsageSummary) -> serde_json::Value {
    let savings_percent = if summary.baseline_cost_mc > 0 {
        (summary.gross_savings_mc as f64 / summary.baseline_cost_mc as f64) * 100.0
    } else {
        0.0
    };
    let cache_hit_rate = if summary.requests > 0 {
        (summary.cache_hits as f64 / summary.requests as f64) * 100.0
    } else {
        0.0
    };
    serde_json::json!({
        "savings_percent": savings_percent,
        "cache_hit_rate": cache_hit_rate,
        "customer_net_mc": summary.gross_savings_mc - summary.aegis_fee_mc,
        "total_tokens": summary.input_tokens + summary.output_tokens,
        "passthrough_requests": summary.passthrough_requests,
        "policy_requests": summary.policy_requests,
        "savings_breakdown_mc": {
            "routing": summary.routing_savings_mc,
            "compression": summary.compression_savings_mc,
            "cache": summary.cache_savings_mc,
        },
    })
}

/// `GET /api/projects/{id}/usage` — a project (team) lead's or org admin's view of one
/// project's spend. See [`assert_project_access`] for who may reach this and why a caller
/// with no standing gets 404 rather than 403.
pub async fn project_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(team_id): Path<Uuid>,
    Query(range): Query<RangeQuery>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        assert_project_access(&state, &context, team_id).await?;
        let (start, end) = range.resolve();
        let summary = repo::usage_summary_for_team(
            state.analytics_db()?,
            context.org_id,
            team_id,
            start,
            end,
        )
        .await?;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "team_id": team_id,
                "period": {"start": start, "end": end},
                "summary": summary,
                "derived": derived_usage_metrics(&summary),
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/me/usage` — a member's own attributed spend: every request made with a key
/// issued to them, in this organisation, summed. Available to anyone authenticated —
/// a member views only ever their own figures, never anyone else's, so there is no
/// escalation to guard against.
pub async fn my_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(range): Query<RangeQuery>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let Some(user_id) = context.user_id else {
            // A bare API key with no assignee has no "me" to report on — an org-wide
            // service key was never issued to a person.
            return Err(AegisError::BadRequest(
                "this credential is not assigned to a person; there is no per-person usage \
                 to report"
                    .into(),
            ));
        };
        let (start, end) = range.resolve();
        let summary = repo::usage_summary_for_user(
            state.analytics_db()?,
            context.org_id,
            user_id,
            start,
            end,
        )
        .await?;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "user_id": user_id,
                "period": {"start": start, "end": end},
                "summary": summary,
                "derived": derived_usage_metrics(&summary),
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/analytics/daily` — a day-by-day usage series for charting.
///
/// `team_id`, when given, narrows to one project and is access-checked exactly as
/// [`project_usage`] is, so this cannot become a side door into a project the caller has no
/// standing in. Without it, the caller sees their whole organisation — the same scope
/// `usage_summary` already grants any reader.
pub async fn analytics_daily(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(range): Query<RangeQuery>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        if let Some(team_id) = range.team_id {
            assert_project_access(&state, &context, team_id).await?;
        }
        let (start, end) = range.resolve();
        let series = repo::daily_usage_series(
            state.analytics_db()?,
            context.org_id,
            start,
            end,
            range.team_id,
        )
        .await?;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "period": {"start": start, "end": end},
                "team_id": range.team_id,
                "days": series,
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/analytics/projects` — every project's usage side by side, for the comparison
/// table.
///
/// Org-wide by construction, so this is gated on `require_writer` rather than
/// `require_reader`: a project lead who may only see their own project's figures
/// (`project_usage`) must not read every other project's spend through this instead.
pub async fn analytics_projects(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(range): Query<RangeQuery>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let (start, end) = range.resolve();
        let projects =
            repo::usage_by_team(state.analytics_db()?, context.org_id, start, end).await?;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "period": {"start": start, "end": end},
                "projects": projects,
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/analytics/members` — usage per person: requests, input and output tokens,
/// cost, and savings.
///
/// # Why the access rule differs by argument
///
/// This endpoint answers "who spent what", which is a different disclosure depending on
/// how it is scoped, so the guard is chosen per call rather than fixed:
///
/// * **`?team_id=` given** — "who spent what inside *this project*". A project lead is
///   entitled to that about their own project, so this takes `require_reader` plus
///   [`assert_project_access`], the identical standing that already governs the roster and
///   the per-project usage endpoint. A caller with no standing gets 404, not 403.
/// * **No `team_id`** — every person in the organisation, across every project. That is an
///   organisation-wide disclosure of individual spend, so it takes `require_writer`
///   (owner/admin), the same reasoning `analytics_projects` documents for itself: a lead
///   who may only see their own project must not read everyone through the unscoped form.
///
/// An ordinary member reads their own figures from `GET /api/me/usage`, which needs no
/// standing over anyone else.
pub async fn analytics_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(range): Query<RangeQuery>,
) -> Response {
    match async {
        let context = match range.team_id {
            Some(team_id) => {
                let context = require_reader(&state, &headers).await?;
                assert_project_access(&state, &context, team_id).await?;
                context
            }
            None => require_writer(&state, &headers).await?,
        };
        let (start, end) = range.resolve();
        let members = repo::usage_by_member(
            state.analytics_db()?,
            context.org_id,
            range.team_id,
            start,
            end,
        )
        .await?;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "period": {"start": start, "end": end},
                "team_id": range.team_id,
                "members": members,
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/me/onboarding-complete` — marks the calling person's dashboard onboarding
/// tour as seen, so `GET /api/auth/me`'s `onboarding_completed_at` stops being `null` and
/// the tour does not auto-show again. Self-scoped only: any authenticated person may mark
/// their own record, and there is no path to mark anyone else's — same reasoning as
/// `my_usage` just above.
pub async fn complete_onboarding(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let Some(user_id) = context.user_id else {
            return Err(AegisError::BadRequest(
                "this credential is not assigned to a person".into(),
            ));
        };
        repo::mark_onboarding_complete(state.db()?, user_id).await?;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"onboarding_completed": true}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/requests` — the metadata log. Never includes prompt or response content.
pub async fn list_requests(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(range): Query<RangeQuery>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let (start, end) = range.resolve();
        let rows = repo::list_requests(
            state.analytics_db()?,
            context.org_id,
            start,
            end,
            range.limit.unwrap_or(100),
            range.offset.unwrap_or(0),
            range.team_id,
            range.user_id,
        )
        .await?;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"requests": rows}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/requests/{id}` — one request's full detail, including its decision trace.
/// `/api/requests` itself is deliberately list-only; this is the drill-down a click on a
/// row opens.
pub async fn get_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(request_id): Path<Uuid>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let row = repo::find_request(state.analytics_db()?, context.org_id, request_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("request not found".into()))?;
        Ok::<_, AegisError>(respond(StatusCode::OK, row))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/savings/report.csv` — finance-grade export.
pub async fn savings_report_csv(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(range): Query<RangeQuery>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let (start, end) = range.resolve();
        let rows = repo::list_requests(
            state.analytics_db()?,
            context.org_id,
            start,
            end,
            10_000,
            0,
            range.team_id,
            range.user_id,
        )
        .await?;

        let mut csv = String::from(
            "request_id,timestamp,requested_model,served_model,provider,input_tokens,\
             output_tokens,baseline_cost_usd,actual_cost_usd,gross_savings_usd,cache,\
             routing_reason,status\n",
        );
        for row in &rows {
            csv.push_str(&format!(
                "{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
                row.request_id,
                row.created_at.to_rfc3339(),
                row.requested_model,
                row.served_model,
                row.provider,
                row.input_tokens,
                row.output_tokens,
                usd(row.baseline_cost_mc),
                usd(row.actual_cost_mc),
                usd(row.gross_savings_mc),
                row.cache_type.as_deref().unwrap_or("miss"),
                row.routing_reason,
                row.status_code,
            ));
        }

        Ok::<_, AegisError>(
            (
                StatusCode::OK,
                [
                    (axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                    (
                        axum::http::header::CONTENT_DISPOSITION,
                        "attachment; filename=\"aegis-savings.csv\"",
                    ),
                ],
                csv,
            )
                .into_response(),
        )
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/audit-log.jsonl`
///
/// A customer's own audit trail, one JSON object per line — the shape a SIEM ingests
/// directly, no client-side parsing of a wrapping array required.
///
/// This did not exist before this session. `/api/admin/audit` existed, but it is gated by
/// `is_admin` — a platform-staff flag, not an organisation role — so no customer could
/// ever reach it, and the compliance whitepaper's "audit log export (JSONL, SIEM-friendly)"
/// described a capability nothing in the router actually provided. Found in the enterprise
/// readiness audit, alongside the related finding that the *admin* endpoint was also
/// scoped to the wrong organisation for its own stated purpose.
///
/// Plan-gated on `Feature::Enterprise` as of the enterprise-administration pass: the
/// pricing table (`MASTER_BUILD.md` Part 2) lists "audit logs" as an Enterprise bullet
/// alongside SSO/SCIM/data residency, but this handler had no `require_plan_feature` call
/// at all — every plan, Free included, could export the full audit trail. `require_reader`
/// alone checks *role* (may this person read anything in the org), never *plan* (does the
/// org's subscription include this at all); the two are independent, exactly like the
/// module doc comment on `billing::features` warns.
pub async fn audit_log_export(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuditLogQuery>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        require_plan_feature(
            &state,
            context.org_id,
            crate::billing::features::Feature::Enterprise,
        )
        .await?;
        let entries = repo::list_audit_logs(
            state.analytics_db()?,
            context.org_id,
            query.limit.unwrap_or(1_000),
            query.offset.unwrap_or(0),
        )
        .await?;

        let mut jsonl = String::new();
        for entry in &entries {
            if let Ok(line) = serde_json::to_string(entry) {
                jsonl.push_str(&line);
                jsonl.push('\n');
            }
        }

        Ok::<_, AegisError>(
            (
                StatusCode::OK,
                [
                    (
                        axum::http::header::CONTENT_TYPE,
                        "application/x-ndjson; charset=utf-8",
                    ),
                    (
                        axum::http::header::CONTENT_DISPOSITION,
                        "attachment; filename=\"aegis-audit-log.jsonl\"",
                    ),
                ],
                jsonl,
            )
                .into_response(),
        )
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct AuditLogQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// `GET /api/audit-log` — a customer's own audit trail, paginated JSON.
///
/// The in-dashboard counterpart to `audit_log_export`'s JSONL download: same query, same
/// two-guard gate, same 1,000-row default page — but a normal JSON array a page can render
/// as a table, rather than a file a browser would just try to save. Kept as a genuinely
/// separate handler rather than a `format=json` flag on the export route, so the
/// `Content-Disposition: attachment` header — correct for one, wrong for the other — never
/// has to become conditional.
pub async fn list_audit_log(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AuditLogQuery>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        require_plan_feature(
            &state,
            context.org_id,
            crate::billing::features::Feature::Enterprise,
        )
        .await?;
        let limit = query.limit.unwrap_or(50);
        let offset = query.offset.unwrap_or(0);
        let entries =
            repo::list_audit_logs(state.analytics_db()?, context.org_id, limit, offset).await?;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "entries": entries,
                "limit": limit,
                "offset": offset,
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// Format micro-cents as a plain decimal for CSV, without a currency symbol.
///
/// Spreadsheets treat `$0.0075` as text and `0.007500` as a number, and a finance team
/// needs to sum the column.
fn usd(micro_cents: i64) -> String {
    format!("{:.6}", micro_cents as f64 / 1_000_000.0)
}

/// `GET /api/billing/plan`
pub async fn billing_plan(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let org = repo::find_org(state.db()?, context.org_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("organisation not found".into()))?;

        // Features and limits follow the effective plan — the stored plan raised to
        // AEGIS_PLAN_FLOOR — which is exactly what every server-side gate enforces.
        // Everything billed (`plan`, the savings share, the subscription price) is the
        // stored plan: a floor unlocks features, it never changes what an organisation is
        // billed for. This used to report a free org as `enterprise` whenever the
        // deployment was Dev or SelfHosted (audit A-006).
        let effective_plan = state.config.effective_plan(&org.plan);

        // Every dashboard nav item and gated page reads this, not a hardcoded plan string
        // of its own — see `billing::features` for the mapping and the write-endpoint
        // guards (`require_plan_feature`) that enforce the same thing server-side.
        let features: std::collections::HashMap<&'static str, bool> =
            crate::billing::features::Feature::ALL
                .into_iter()
                .map(|f| {
                    (
                        f.as_str(),
                        crate::billing::features::plan_includes(effective_plan, f),
                    )
                })
                .collect();

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "plan": org.plan,
                "effective_plan": effective_plan,
                "savings_share_bp": org.savings_share_bp,
                "savings_share_percent": org.savings_share_bp as f64 / 100.0,
                "subscription_mc": crate::billing::invoice::subscription_price(&org.plan).as_i64(),
                "limits": {
                    // The window the limiter enforces: never below the stored plan's own
                    // (an `api` org under a Pro or Team floor keeps its 10,000).
                    "requests_per_minute": rate_limit::effective_org_limit(&state.config, &org.plan),
                    "monthly_request_allowance": if effective_plan == "free" {
                        Some(state.config.free_tier_monthly_requests)
                    } else {
                        None
                    },
                    "byok": features[crate::billing::features::Feature::Byok.as_str()],
                },
                "features": features,
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/models`
///
/// The model catalogue as the dashboard needs to see it: every model Aegis can route to,
/// what it costs, and — the part that matters — what the cheapest equivalent in its tier
/// costs, so a human can see the substitution the router would make and judge it.
///
/// This exists separately from `/v1/models` (bearer-authenticated, OpenAI-shaped) and
/// `/api/admin/pricing` (admin-only, raw table) because the dashboard has a session
/// cookie and a reader role, and neither of those routes accepts that combination.
pub async fn model_catalogue(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        // The ceiling `openai_compat::dispatch` actually enforces on every real request:
        // from the effective plan (`Config::effective_plan`), never the environment (audit
        // A-006), and none at all once the organisation has a provider key of its own, as
        // every request path lifts it for a BYOK org (ST5 review). Without it a Free-plan
        // org saw every frontier model reachable while a real request to one is served by
        // the best model the ceiling allows instead. `load_org_reach` is the same load the
        // request paths use, so this cannot drift from them; `plan` in the response stays
        // the stored plan.
        let reach =
            crate::routes::openai_compat::load_org_reach(&state, context.org_id, &context.plan)
                .await;
        let configured_providers = reach.configured_providers.clone();
        let plan_ceiling = reach.plan_ceiling;

        let pricing = state.pricing();
        // Inactive rows too, each with the reason it is not reachable: the Models page
        // hides them unless "show retired" is on, and says why when it is.
        //
        // Except a placeholder-priced row this organisation's own key never listed.
        // `model_pricing` is the platform's one price list, and model discovery used to
        // write into it every id any organisation's key listed — OpenAI's `/models`
        // includes an org's own fine-tunes, `ft:…:<org-name>:…` — so listing those rows
        // here showed every tenant ids another tenant's key had discovered (CLAUDE.md
        // rule 2; fix round 2 review). A placeholder row is never reachable anyway; the
        // operator sees all of them in `GET /api/admin/pricing`.
        let all: Vec<_> = pricing
            .all_including_inactive()
            .filter(|m| {
                !crate::engine::reachability::is_unpriced(m)
                    || reach.evidence.names(
                        &m.provider,
                        crate::engine::reachability::native_id(m, &pricing),
                    )
            })
            .collect();

        // Cheapest blended price within each tier — this is the number the router is
        // actually comparing against when it considers a downgrade.
        let mut cheapest_in_tier: std::collections::HashMap<&str, i64> =
            std::collections::HashMap::new();
        for m in &all {
            if !m.is_active {
                continue;
            }
            let blended = m.blended_per_mtok().as_i64();
            cheapest_in_tier
                .entry(m.tier.as_str())
                .and_modify(|current| {
                    if blended < *current {
                        *current = blended;
                    }
                })
                .or_insert(blended);
        }

        let mut models: Vec<serde_json::Value> = all
            .iter()
            .map(|m| {
                let blended = m.blended_per_mtok().as_i64();
                let floor = cheapest_in_tier
                    .get(m.tier.as_str())
                    .copied()
                    .unwrap_or(blended);

                // Percentage saved by taking the cheapest model in this tier instead of
                // this one. Zero for the cheapest model itself, which is correct.
                let potential_saving_pct = if blended > 0 && floor < blended {
                    ((blended - floor) as f64 / blended as f64 * 100.0).round() as i64
                } else {
                    0
                };

                // Whether a request can actually be served by this model, and if not, why
                // (`engine::reachability`, the decision routing and `/v1/models` make too).
                // It used to be "some credential reaches the provider", so a model the org's
                // key cannot call — Gemini 2.5 for a new Google project, a TTS row discovery
                // had added — was shown ready to route.
                let reasons = crate::engine::reachability::reasons(
                    m,
                    &pricing,
                    configured_providers.as_ref(),
                    Some(&reach.evidence),
                    plan_ceiling,
                    crate::engine::reachability::Surface::Chat,
                );
                let is_reachable = reasons.is_empty();
                // Kept for the dashboard's "Above your plan" badge: independent of the
                // other reasons, as before.
                let within_plan_tier = plan_ceiling.is_none_or(|ceiling| m.tier <= ceiling);

                let prices = m.price_fields();
                serde_json::json!({
                    "model_id": m.model_id,
                    "display_name": m.display_name,
                    "provider": m.provider,
                    "tier": m.tier.as_str(),
                    "input_per_mtok_mc": m.input_per_mtok.as_i64(),
                    "output_per_mtok_mc": m.output_per_mtok.as_i64(),
                    // What a cache read and a cache write actually bill at, and the
                    // long-context band — all billed before, none shown (PQ-007).
                    "cached_input_per_mtok_mc": m.cached_input_per_mtok().as_i64(),
                    "cache_write_per_mtok_mc": m.cache_write_per_mtok().as_i64(),
                    "long_context": prices["long_context"],
                    "blended_per_mtok_mc": blended,
                    "cheapest_in_tier_mc": floor,
                    "potential_saving_pct": potential_saving_pct,
                    "context_window": m.context_window,
                    "supports_vision": m.supports_vision,
                    "supports_tools": m.supports_tools,
                    "supports_chat": m.supports_chat,
                    "is_active": m.is_active,
                    "is_reachable": is_reachable,
                    "unreachable_reason": reasons.first().map(|r| r.as_str()),
                    "within_plan_tier": within_plan_tier,
                    // Provenance travels with the price. A number nobody can trace is a
                    // number nobody should bill against.
                    "source": m.source,
                })
            })
            .collect();

        // Cheapest first within tier, tiers in escalating order — the order a human reads
        // when asking "what could I use instead".
        models.sort_by(|a, b| {
            let tier_rank = |v: &serde_json::Value| match v["tier"].as_str().unwrap_or("") {
                "economy" => 0,
                "standard" => 1,
                "premium" => 2,
                _ => 3,
            };
            tier_rank(a).cmp(&tier_rank(b)).then(
                a["blended_per_mtok_mc"]
                    .as_i64()
                    .cmp(&b["blended_per_mtok_mc"].as_i64()),
            )
        });

        let active = models.iter().filter(|m| m["is_active"] == true).count();
        let configured_list: Vec<String> = configured_providers
            .map(|set| {
                let mut v: Vec<String> = set.into_iter().collect();
                v.sort();
                v
            })
            .unwrap_or_default();

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "models": models,
                "count": models.len(),
                "active_count": active,
                "configured_providers": configured_list,
                "plan": context.plan,
                "plan_tier_ceiling": plan_ceiling.map(|t| t.as_str()),
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

// ---------------------------------------------------------------------------
// Governance: anomalies, chargeback, credits
// ---------------------------------------------------------------------------

/// `GET /api/usage/anomalies`
///
/// Judges today against the organisation own recent history. Budgets catch spend above a
/// line; this catches spend that is within budget but wildly unlike normal — the runaway
/// agent loop that burns a month of budget in an afternoon and is invisible until the
/// invoice arrives.
pub async fn spend_anomalies(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let pool = state.analytics_db()?;

        // Thirty days of history, judged against today.
        let history = repo::daily_spend_history(pool, context.org_id, 30).await?;
        let today =
            crate::metering::usage::current_spend(state.store.as_ref(), context.org_id).await;

        // The most recent day in the history *is* today, so exclude it from its own
        // baseline — otherwise a spike partially masks itself.
        let baseline = if history.is_empty() {
            Vec::new()
        } else {
            history[..history.len().saturating_sub(1)].to_vec()
        };

        let report =
            crate::engine::governance::detect_spend_anomaly(context.org_id, today, &baseline);

        Ok::<_, AegisError>(respond(StatusCode::OK, report))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/usage/chargeback.csv`
///
/// Spend attributed to cost centers, for a finance system. Cost centers come from team
/// names, which is where organisations naturally put them.
pub async fn chargeback_csv(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(range): Query<RangeQuery>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let (start, end) = range.resolve();

        let entries =
            repo::spend_by_cost_center(state.analytics_db()?, context.org_id, start, end).await?;
        let report = crate::engine::governance::ChargebackReport::build(
            context.org_id,
            &start.format("%Y-%m-%d").to_string(),
            &end.format("%Y-%m-%d").to_string(),
            entries,
        );

        Ok::<_, AegisError>(
            (
                StatusCode::OK,
                [
                    (axum::http::header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                    (
                        axum::http::header::CONTENT_DISPOSITION,
                        "attachment; filename=\"aegis-chargeback.csv\"",
                    ),
                ],
                report.to_csv(),
            )
                .into_response(),
        )
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/usage/chargeback`
pub async fn chargeback_report(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(range): Query<RangeQuery>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let (start, end) = range.resolve();

        let entries =
            repo::spend_by_cost_center(state.analytics_db()?, context.org_id, start, end).await?;
        let report = crate::engine::governance::ChargebackReport::build(
            context.org_id,
            &start.format("%Y-%m-%d").to_string(),
            &end.format("%Y-%m-%d").to_string(),
            entries,
        );

        Ok::<_, AegisError>(respond(StatusCode::OK, report))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// Value of a referral credit, to each side. $10, per `MASTER_BUILD.md` P5.6.
pub const REFERRAL_CREDIT: MicroCents = MicroCents(10_000_000);

/// `GET /api/billing/credits`
pub async fn list_credits(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let pool = state.db()?;

        let balance = repo::credit_balance(pool, context.org_id).await?;
        let org = repo::find_org(pool, context.org_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("organisation not found".into()))?;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "balance_mc": balance.as_i64(),
                // The referral code is the org slug: stable, already unique, and readable
                // enough to say out loud. A random code would need its own table and
                // collision handling for no benefit.
                "referral_code": org.slug,
                "referral_url": format!("{}/signup?ref={}", state.config.app_url, org.slug),
                "credit_per_referral_mc": REFERRAL_CREDIT.as_i64(),
                "terms": "Both organisations receive credit once the referred org makes its first paid request.",
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/billing/referral` — claim a referral.
#[derive(Debug, Deserialize)]
pub struct ClaimReferralRequest {
    /// The referring organisation slug.
    pub code: String,
}

/// `POST /api/billing/referral`
pub async fn claim_referral(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ClaimReferralRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;

        let referrer = repo::find_org_by_slug(pool, request.code.trim())
            .await?
            .ok_or_else(|| {
                AegisError::NotFound("no organisation with that referral code".into())
            })?;

        // Self-referral would be free money for nothing.
        if referrer.id == context.org_id {
            return Err(AegisError::BadRequest(
                "you cannot refer your own organisation".into(),
            ));
        }

        // One claim per organisation, ever. Without this, an org can re-claim on every
        // login and mint unlimited credit.
        if repo::has_claimed_referral(pool, context.org_id).await? {
            return Err(AegisError::BadRequest(
                "this organisation has already claimed a referral".into(),
            ));
        }

        // Both sides are credited, which is what makes anyone bother sharing a code.
        repo::create_referral_credit(
            pool,
            context.org_id,
            Some(referrer.id),
            REFERRAL_CREDIT,
            "referred_signup",
        )
        .await?;
        repo::create_referral_credit(
            pool,
            referrer.id,
            Some(context.org_id),
            REFERRAL_CREDIT,
            "referral_reward",
        )
        .await?;

        audit(
            &state,
            &context,
            "referral.claimed",
            "organization",
            Some(referrer.id),
            Some(serde_json::json!({"code": request.code})),
        )
        .await;

        Ok(respond(
            StatusCode::CREATED,
            serde_json::json!({
                "credited_mc": REFERRAL_CREDIT.as_i64(),
                "message": format!(
                    "{} credit applied to both organisations.",
                    REFERRAL_CREDIT.to_usd_string()
                ),
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/billing/checkout`
#[derive(Debug, Deserialize)]
pub struct CreateCheckoutRequest {
    /// One of the self-serve plans. `enterprise` is sales-assisted, not sold here.
    pub plan: String,
}

/// The two plans a checkout session can actually be started for. `enterprise` is
/// deliberately excluded — see `Config::stripe_price_pro`/`stripe_price_team`'s own doc
/// comment for why.
fn stripe_price_for_plan<'a>(config: &'a crate::config::Config, plan: &str) -> Option<&'a str> {
    match plan {
        "pro" => config.stripe_price_pro.as_deref(),
        "team" => config.stripe_price_team.as_deref(),
        _ => None,
    }
}

/// `POST /api/billing/checkout` — start a Stripe Checkout session and hand back its hosted
/// URL for the dashboard to redirect the browser to.
///
/// The organisation's Stripe customer is created here, exactly once: the first checkout for
/// an org that has never had one mints a customer and stores its id, and every later
/// checkout (a plan change, a lapsed subscription resumed) reuses it, so an organisation
/// never accumulates more than one Stripe customer no matter how many times it checks out.
pub async fn create_checkout(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateCheckoutRequest>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;

        let Some(secret_key) = state.config.stripe_secret_key.as_deref() else {
            return Err(AegisError::ServiceUnavailable(
                "billing is not configured on this deployment yet (STRIPE_SECRET_KEY unset)".into(),
            ));
        };
        let Some(price_id) = stripe_price_for_plan(&state.config, &request.plan) else {
            return Err(AegisError::ServiceUnavailable(format!(
                "no Stripe price is configured for the \"{}\" plan yet",
                request.plan
            )));
        };

        let org = repo::find_org(pool, context.org_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("organisation not found".into()))?;

        // Reuse the existing Stripe customer if this organisation already checked out once;
        // otherwise mint one and remember it, so it is never created twice.
        let customer_id = match &org.stripe_customer_id {
            Some(id) => id.clone(),
            None => {
                let created = crate::billing::stripe::create_customer(
                    &state.http,
                    secret_key,
                    org.id,
                    &org.name,
                    org.billing_email.as_deref(),
                )
                .await?;
                repo::set_stripe_customer_id(pool, org.id, &created).await?;
                created
            }
        };

        let success_url = format!("{}/billing?checkout=success", state.config.app_url);
        let cancel_url = format!("{}/billing?checkout=cancelled", state.config.app_url);
        let mut body = crate::billing::stripe::checkout_session_body(
            org.id,
            &request.plan,
            price_id,
            &success_url,
            &cancel_url,
        );
        body.push(("customer".to_string(), customer_id));

        let checkout_url =
            crate::billing::stripe::create_checkout_session(&state.http, secret_key, body).await?;

        audit(
            &state,
            &context,
            "billing.checkout_started",
            "organization",
            Some(org.id),
            Some(serde_json::json!({"plan": request.plan})),
        )
        .await;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({"checkout_url": checkout_url}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/billing/webhook` — receives events Stripe sends, never a call the dashboard
/// or an SDK makes. Authenticated by `Stripe-Signature` alone, never a session or API key:
/// Stripe cannot present either, and the signature is exactly as strong an authenticator as
/// this deliberately public endpoint needs. See `billing::stripe`'s own module doc for why
/// verification runs against the **raw** body — `axum::body::Bytes` here, never `Json<T>`,
/// which would parse (and silently reformat) the body before the signature could be checked
/// against the exact bytes Stripe signed.
pub async fn stripe_webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    match async {
        let Some(webhook_secret) = state.config.stripe_webhook_secret.as_deref() else {
            // Fails closed, same as `verify_signature` itself: an unconfigured secret must
            // never be read as "accept everything Stripe-shaped".
            return Err(AegisError::ServiceUnavailable(
                "Stripe webhooks are not configured on this deployment (STRIPE_WEBHOOK_SECRET unset)"
                    .into(),
            ));
        };
        let signature = headers
            .get("stripe-signature")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| AegisError::Unauthorized("missing Stripe-Signature header".into()))?;

        let event = crate::billing::stripe::parse_webhook(
            &body,
            signature,
            Some(webhook_secret),
            Utc::now().timestamp(),
        )?;

        if !event.is_handled() {
            // A real, verified event we simply don't act on (Stripe sends dozens of event
            // types). 200 tells Stripe not to retry; there is nothing to retry into.
            return Ok::<_, AegisError>(respond(
                StatusCode::OK,
                serde_json::json!({"handled": false}),
            ));
        }

        let pool = state.db()?;

        // `org_reference()` is set at checkout and propagates onto the subscription, so it
        // covers every handled event type; the customer-id lookup is a fallback for the
        // rarer shape that carries one but not the other, so a webhook is never silently
        // dropped just because one of the two paths back to an organisation was absent.
        let org = match event.org_reference() {
            Some(org_id) => repo::find_org(pool, org_id).await?,
            None => match event.customer_id() {
                Some(customer_id) => {
                    repo::find_org_by_stripe_customer_id(pool, &customer_id).await?
                }
                None => None,
            },
        };
        let Some(org) = org else {
            // A verified event this deployment has no organisation for — most likely a
            // customer created directly in the Stripe dashboard rather than through
            // checkout. Acknowledge it so Stripe stops retrying; there is nothing to apply
            // it to.
            return Ok(respond(
                StatusCode::OK,
                serde_json::json!({"handled": false, "reason": "no matching organisation"}),
            ));
        };

        let change = crate::billing::stripe::plan_change_for(&event);
        match &change {
            crate::billing::stripe::PlanChange::Upgrade { plan } => {
                repo::update_org_plan(pool, org.id, plan, savings_share_basis_points(plan) as i32)
                    .await?;
            }
            crate::billing::stripe::PlanChange::Downgrade => {
                repo::update_org_plan(
                    pool,
                    org.id,
                    "free",
                    savings_share_basis_points("free") as i32,
                )
                .await?;
            }
            // Stripe retries a failed payment for days; cutting the organisation off on the
            // first failure (often just an expired card) is worse than carrying it through
            // the retry window. Recorded in the audit log below so it is visible, not acted
            // on automatically.
            crate::billing::stripe::PlanChange::PaymentFailed
            | crate::billing::stripe::PlanChange::None => {}
        }

        repo::write_audit_log(
            pool,
            org.id,
            None,
            "billing.webhook_processed",
            "organization",
            Some(org.id),
            Some(serde_json::json!({
                "event_type": event.event_type,
                "event_id": event.id,
                "change": format!("{change:?}"),
            })),
        )
        .await
        .ok();

        Ok(respond(
            StatusCode::OK,
            serde_json::json!({"handled": true, "event_type": event.event_type}),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// Expected savings-share rate for a plan, for the pricing calculator.
pub fn expected_rate(plan: &str) -> u32 {
    savings_share_basis_points(plan)
}

/// Convert micro-cents for display.
pub fn to_display(amount: MicroCents) -> String {
    amount.to_usd_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn routing_mode_validation_accepts_the_five_ladder_values_and_nothing_else() {
        for mode in ["passthrough", "quality", "balanced", "economy", "auto"] {
            assert_eq!(validate_routing_mode(mode).unwrap(), mode);
        }
        // `cheap` was the legacy header spelling of `economy`, but a stored default is a
        // deliberate admin choice, not a customer's request header — the forgiving
        // synonym does not extend here, unlike case, which is normalised below.
        for bogus in ["cheap", "", "not-a-mode"] {
            assert!(
                validate_routing_mode(bogus).is_err(),
                "{bogus:?} should be rejected, not silently coerced"
            );
        }
    }

    #[test]
    fn routing_mode_validation_normalises_case_and_whitespace_rather_than_rejecting() {
        // The database CHECK constraint only admits exact lowercase strings, but
        // `RoutingHint::parse` reading this value back at request time is case-insensitive
        // — an admin typing "Balanced" must get the same forgiving treatment a customer's
        // header gets, not an opaque constraint-violation 500.
        assert_eq!(validate_routing_mode("Balanced").unwrap(), "balanced");
        assert_eq!(validate_routing_mode("  ECONOMY  ").unwrap(), "economy");
    }

    #[test]
    fn discovered_rows_come_only_from_the_providers_own_endpoint_and_are_bounded() {
        // Integration review (release 2): one credential test could write up to 5000 rows
        // from a tenant's own server into the platform's shared price list, and repeat it.
        let pricing = crate::metering::pricing::PricingTable::with_seed_data();
        let listing: Vec<String> = (0..5_000).map(|i| format!("gpt-unlisted-{i}")).collect();

        assert!(is_platform_endpoint(
            "openai",
            "https://api.openai.com/v1",
            None
        ));
        assert!(is_platform_endpoint(
            "openai",
            "https://api.openai.com/v1",
            Some("https://api.openai.com/v1/")
        ));
        assert!(is_platform_endpoint(
            "zai",
            crate::providers::zai::INTERNATIONAL_BASE_URL,
            Some(crate::providers::zai::FALLBACK_BASE_URLS[1])
        ));
        assert!(!is_platform_endpoint(
            "openai",
            "https://api.openai.com/v1",
            Some("https://llm.tenant.example/v1")
        ));

        assert!(
            discovered_rows_to_record(&pricing, "openai", &listing, false, 0).is_empty(),
            "a custom endpoint's listing adds nothing to the shared table"
        );
        let rows = discovered_rows_to_record(&pricing, "openai", &listing, true, 0);
        assert_eq!(rows.len(), MAX_DISCOVERED_ROWS_PER_TEST);
        let rows = discovered_rows_to_record(
            &pricing,
            "openai",
            &listing,
            true,
            MAX_DISCOVERED_ROWS_PER_PROVIDER - 10,
        );
        assert_eq!(rows.len(), 10, "only up to the provider's cap");
        assert!(discovered_rows_to_record(
            &pricing,
            "openai",
            &listing,
            true,
            MAX_DISCOVERED_ROWS_PER_PROVIDER
        )
        .is_empty());
        // A listing that repeats an id records it once.
        let repeated = vec!["gpt-dup".to_string(), "gpt-dup".to_string()];
        assert_eq!(
            discovered_rows_to_record(&pricing, "openai", &repeated, true, 0).len(),
            1
        );
    }

    #[test]
    fn a_discovered_unpriced_row_carries_no_price_and_the_marker_the_loader_skips() {
        // `repo::load_pricing` skips, and `repo::list_discovered_unpriced_models` lists,
        // rows whose source *starts with* the marker (SQL `LIKE 'discovered, unpriced%'`).
        // This asserts that same predicate, not a paraphrase: a row that merely mentioned
        // the words would be loaded and billed at $0.
        let row = discovered_unpriced_row("zai", "glm-4.6-flash");
        assert!(
            row.source
                .starts_with(crate::engine::reachability::DISCOVERED_UNPRICED),
            "{}",
            row.source
        );
        assert_eq!(
            (row.input_cost_per_mtok_mc, row.output_cost_per_mtok_mc),
            (0, 0),
            "no guessed price"
        );
        assert!(!row.is_active);
        // Part 13 #8: every row owes a dated source, and says whose list it came from.
        assert!(
            row.source.contains(" /models endpoint 20"),
            "{}",
            row.source
        );
        assert!(row.source.contains("zai"), "{}", row.source);
    }

    #[test]
    fn discovered_models_segregate_accurately_into_tiers_and_capabilities() {
        let cheap_flash = discovered_unpriced_row("zai", "glm-4.6-flash");
        let cheap_mini = discovered_unpriced_row("openai", "gpt-4o-mini");
        let embedding = discovered_unpriced_row("openai", "text-embedding-3-small");
        let flagship = discovered_unpriced_row("openai", "gpt-6-pro-max");
        let audio_tts = discovered_unpriced_row("openai", "tts-1-hd");

        assert_eq!(cheap_flash.tier, "cheap");
        assert_eq!(cheap_mini.tier, "cheap");
        assert_eq!(embedding.tier, "cheap");
        assert!(!embedding.supports_chat);
        assert!(!embedding.supports_tools);

        assert_eq!(audio_tts.tier, "mid");
        assert!(!audio_tts.supports_chat);

        assert_eq!(flagship.tier, "frontier");
        assert!(flagship.supports_chat);
    }

    fn runtime_pricing() -> crate::metering::pricing::PricingTable {
        crate::metering::pricing::PricingTable::from_models(
            crate::metering::pricing::merge_with_seed(Vec::new()),
        )
    }

    #[test]
    fn pq015_a_discovered_snapshot_of_a_verified_model_writes_no_row_and_bills_as_its_model() {
        // Discovery wrote `openai/gpt-5.4-mini-2026-03-17` at the $0.60/$2.40 placeholder
        // (0023 later made it $0.40/$1.60); the model bills $0.75/$4.50. Round 1 copied the
        // model's price under the snapshot's id instead, which the next price change to the
        // model would have left stale, unseen by the drift check (fix round 2 review). No
        // row at all: billing prices a snapshot as its model.
        let pricing = runtime_pricing();
        let usage = crate::types::TokenUsage {
            input_tokens: 1_000_000,
            output_tokens: 1_000_000,
            ..Default::default()
        };
        for (provider, snapshot, model) in [
            ("openai", "gpt-5.4-mini-2026-03-17", "openai/gpt-5.4-mini"),
            (
                "anthropic",
                "claude-haiku-4-5-20251001",
                "anthropic/claude-haiku-4-5",
            ),
            ("openai", "gpt-6-astra-2026-09-30", "openai/gpt-6-astra"),
            ("openai", "gpt-4o-mini", "openai/gpt-4o-mini"),
        ] {
            assert!(
                discovered_model_row(&pricing, provider, snapshot).is_none(),
                "{snapshot} is priced already"
            );
            assert_eq!(
                pricing.cost_of(&format!("{provider}/{snapshot}"), &usage),
                pricing.cost_of(model, &usage),
                "{snapshot} bills as {model}"
            );
        }
        // GPT-5.4 mini: $0.75 + $4.50 for a million tokens each way.
        assert_eq!(
            pricing
                .cost_of("openai/gpt-5.4-mini-2026-03-17", &usage)
                .map(|c| c.as_i64()),
            Some(5_250_000)
        );
    }

    #[test]
    fn pq015_an_unknown_model_from_a_verified_provider_is_recorded_inactive() {
        // No verified price exists: recorded as discovered and unpriced, never loaded,
        // offered, routed or billed at a guess.
        let pricing = runtime_pricing();
        let row = discovered_model_row(&pricing, "openai", "gpt-7-preview").expect("recorded");
        assert!(!row.is_active);
        assert!(row
            .source
            .starts_with(crate::engine::reachability::DISCOVERED_UNPRICED));
        assert_eq!(row.input_cost_per_mtok_mc, 0);

        // A model shut down at its provider is priced already (retired, never routed,
        // A-029): discovery writes nothing for it, snapshot or not.
        for (provider, id) in [
            ("openai", "o4-mini-2025-04-16"),
            ("openai", "gpt-4-turbo"),
            ("google", "gemini-2.5-flash"),
            ("anthropic", "claude-3-5-haiku-20241022"),
        ] {
            assert!(
                discovered_model_row(&pricing, provider, id).is_none(),
                "{provider}/{id}"
            );
        }

        // Every provider now: discovery no longer guesses a price for anyone (reachability
        // work). The earlier ASSUMPTION kept other providers' unknown ids active at a
        // placeholder so clients could autocomplete them; a model offered at a made-up price
        // is what the founder asked to stop.
        let zai = discovered_model_row(&pricing, "zai", "glm-9-preview").expect("recorded");
        assert!(!zai.is_active);
        assert!(zai
            .source
            .starts_with(crate::engine::reachability::DISCOVERED_UNPRICED));
    }

    #[test]
    fn an_organisations_own_fine_tune_is_never_written_to_the_shared_price_list() {
        // `model_pricing` is read for every tenant; OpenAI's `/models` lists an org's own
        // fine-tunes under its organisation's name (fix round 2 review, CLAUDE.md rule 2).
        let pricing = runtime_pricing();
        assert!(
            discovered_model_row(&pricing, "openai", "ft:gpt-4o-mini:acme:secret:abc123").is_none()
        );
    }

    #[tokio::test]
    async fn signup_without_a_database_returns_503_not_a_bare_500() {
        // Found live: testing the actual dashboard against a gateway with no
        // DATABASE_URL configured, signup returned a generic 500 "internal_error" with no
        // actionable signal — the one gap in an otherwise-consistent 401-or-503 pattern
        // the rest of the management API already followed for a missing dependency.
        // `AppState::for_tests()` has `db: None` by construction, so this needs no real
        // database absent to reproduce — it's the default test state.
        let state = AppState::for_tests();
        let response = signup(
            State(state),
            ClientIp::unknown(),
            Json(SignupRequest {
                email: "new-user@example.com".into(),
                password: "a-perfectly-fine-password".into(),
                name: None,
                plan: None,
                org_name: None,
            }),
        )
        .await;

        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "a missing database must read as 'temporarily unavailable, retry', not a bare \
             500 that sends an on-call engineer looking for a code bug"
        );
    }

    #[test]
    fn email_validation_accepts_real_addresses() {
        for email in [
            "user@example.com",
            "first.last@sub.example.co.uk",
            "user+tag@example.com",
            "u@e.io",
        ] {
            assert!(is_plausible_email(email), "rejected valid address: {email}");
        }
    }

    #[test]
    fn email_validation_rejects_junk() {
        for email in [
            "",
            "no-at-sign",
            "@example.com",
            "user@",
            "user@nodot",
            "user@.example.com",
            "user@example.",
            "user name@example.com",
        ] {
            assert!(
                !is_plausible_email(email),
                "accepted invalid address: {email}"
            );
        }
    }

    #[test]
    fn email_validation_rejects_absurd_lengths() {
        let long = format!("{}@example.com", "a".repeat(300));
        assert!(!is_plausible_email(&long));
    }

    #[test]
    fn org_slugs_are_derived_safely_from_email() {
        assert_eq!(
            slug_from_email("jane.doe@example.com", "abc12345"),
            "jane-doe-abc12345"
        );
        assert_eq!(slug_from_email("UPPER@example.com", "xyz"), "upper-xyz");
        // Characters that would break a URL are replaced.
        assert_eq!(slug_from_email("a+b@example.com", "1"), "a-b-1");
    }

    #[test]
    fn a_degenerate_email_still_produces_a_usable_slug() {
        // Never emit an empty or leading-hyphen slug — both break routes.
        let slug = slug_from_email("+++@example.com", "id1");
        assert!(!slug.starts_with('-'), "{slug}");
        assert!(
            slug.starts_with("org-") || slug.chars().next().unwrap().is_alphanumeric(),
            "{slug}"
        );
    }

    #[test]
    fn slugs_are_unique_per_user_even_for_the_same_local_part() {
        // Two people can both be `admin@`; their orgs must not collide.
        let first = slug_from_email("admin@a.com", "aaaa1111");
        let second = slug_from_email("admin@b.com", "bbbb2222");
        assert_ne!(first, second);
    }

    #[test]
    fn password_policy_requires_length_not_composition() {
        // NIST guidance: length beats composition rules, which push people to Password1!.
        assert_eq!(MIN_PASSWORD_LENGTH, 12);
        assert!("correct horse battery staple".chars().count() >= MIN_PASSWORD_LENGTH);
        assert!("Sh0rt!".chars().count() < MIN_PASSWORD_LENGTH);
    }

    #[test]
    fn signup_never_grants_a_paid_plan_it_was_merely_asked_for() {
        // Cloud default: everything starts free; a paid choice becomes the checkout target.
        assert_eq!(
            signup_plan(Some("enterprise"), "free"),
            ("free".into(), Some("enterprise".into()))
        );
        assert_eq!(
            signup_plan(Some("team"), "free"),
            ("free".into(), Some("team".into()))
        );
        assert_eq!(
            signup_plan(Some("pro"), "free"),
            ("free".into(), Some("pro".into()))
        );
        assert_eq!(signup_plan(Some("free"), "free"), ("free".into(), None));
        assert_eq!(signup_plan(None, "free"), ("free".into(), None));
        // Unknown or hostile values are ignored, not echoed back as a checkout target.
        assert_eq!(signup_plan(Some("platinum"), "free"), ("free".into(), None));
        assert_eq!(
            signup_plan(Some(" TEAM "), "free"),
            ("free".into(), Some("team".into()))
        );
    }

    #[test]
    fn a_self_hosted_default_plan_is_granted_but_nothing_above_it() {
        // An operator who set AEGIS_DEFAULT_PLAN=enterprise grants that to every signup.
        assert_eq!(
            signup_plan(Some("enterprise"), "enterprise"),
            ("enterprise".into(), None)
        );
        assert_eq!(signup_plan(None, "enterprise"), ("enterprise".into(), None));
        // A team-default deployment still cannot be talked into enterprise by a request.
        assert_eq!(
            signup_plan(Some("enterprise"), "team"),
            ("team".into(), Some("enterprise".into()))
        );
        // Asking for less than the default is honoured: free is always grantable.
        assert_eq!(signup_plan(Some("free"), "team"), ("free".into(), None));
    }

    // These three used to assert the old, spoofable behaviour: the Cloudflare header from
    // anyone, and the leftmost forwarded hop. The full rules and their tests now live in
    // `middleware::client_ip` (audit A-007); these pin what the auth handlers receive.
    #[test]
    fn client_ip_ignores_forwarding_headers_from_an_untrusted_peer() {
        use crate::middleware::client_ip::TrustedProxies;
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.9, 10.0.0.1, 10.0.0.2"),
        );
        headers.insert("cf-connecting-ip", HeaderValue::from_static("203.0.113.5"));
        let peer = "198.51.100.20:40000".parse().expect("peer");
        assert_eq!(
            ClientIp::from_request(Some(peer), &headers, &TrustedProxies::none()).to_string(),
            "198.51.100.20"
        );
    }

    #[test]
    fn client_ip_takes_the_rightmost_untrusted_hop_behind_a_trusted_proxy() {
        use crate::middleware::client_ip::TrustedProxies;
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.9, 198.51.100.7, 10.0.0.2"),
        );
        headers.insert("cf-connecting-ip", HeaderValue::from_static("203.0.113.5"));
        let peer = "10.0.0.3:40000".parse().expect("peer");
        let proxies = TrustedProxies::parse("10.0.0.0/8").expect("ranges");
        assert_eq!(
            ClientIp::from_request(Some(peer), &headers, &proxies).to_string(),
            "198.51.100.7"
        );
    }

    #[test]
    fn client_ip_falls_back_rather_than_failing() {
        use crate::middleware::client_ip::TrustedProxies;
        assert_eq!(
            ClientIp::from_request(None, &HeaderMap::new(), &TrustedProxies::none()).to_string(),
            "unknown"
        );
    }

    #[test]
    fn csv_amounts_are_numeric_so_a_spreadsheet_can_sum_them() {
        // A currency symbol would make the column text.
        assert_eq!(usd(7_500), "0.007500");
        assert_eq!(usd(1_000_000), "1.000000");
        assert_eq!(usd(0), "0.000000");
        assert!(!usd(7_500).contains('$'));
    }

    #[test]
    fn range_defaults_to_the_last_thirty_days() {
        let range = RangeQuery {
            start: None,
            end: None,
            limit: None,
            offset: None,
            team_id: None,
            user_id: None,
        };
        let (start, end) = range.resolve();
        let span = end - start;
        assert_eq!(span.num_days(), 30);
    }

    #[test]
    fn an_explicit_range_is_respected() {
        let start = Utc::now() - Duration::days(7);
        let end = Utc::now();
        let range = RangeQuery {
            start: Some(start),
            end: Some(end),
            limit: None,
            offset: None,
            team_id: None,
            user_id: None,
        };
        let (resolved_start, resolved_end) = range.resolve();
        assert_eq!(resolved_start, start);
        assert_eq!(resolved_end, end);
    }

    #[test]
    fn plan_rates_match_the_business_model() {
        assert_eq!(expected_rate("pro"), 2_000);
        assert_eq!(expected_rate("team"), 1_500);
        assert_eq!(expected_rate("enterprise"), 1_000);
        assert_eq!(expected_rate("free"), 0);
    }

    #[tokio::test]
    async fn management_endpoints_reject_unauthenticated_callers() {
        let state = AppState::for_tests();
        let response = list_keys(State(state.clone()), HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn logout_clears_the_cookie_even_without_a_session() {
        let state = AppState::for_tests();
        let response = logout(State(state), HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::OK);

        let cookie = response
            .headers()
            .get(axum::http::header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(cookie.contains("Max-Age=0"));
    }

    // ---- Key reveal rules (audit A-008) ---------------------------------------------

    fn session_as(role: &str, user_id: Uuid) -> AuthContext {
        AuthContext {
            org_id: Uuid::nil(),
            api_key_id: None,
            team_id: None,
            user_id: Some(user_id),
            plan: "team".into(),
            savings_share_bp: 1_500,
            zero_retention: false,
            rate_limit_per_minute: 600,
            monthly_budget_mc: None,
            allowed_models: None,
            region: "eu-central".into(),
            role: Some(role.into()),
            is_admin: false,
            team_name: None,
            user_email: None,
            default_routing_mode: None,
        }
    }

    fn stored_key(assigned_to: Option<Uuid>) -> repo::ApiKey {
        repo::ApiKey {
            id: Uuid::new_v4(),
            org_id: Uuid::nil(),
            team_id: None,
            assigned_to_user_id: assigned_to,
            name: "k".into(),
            key_prefix: "aegis_sk_abcdefg".into(),
            key_hash: "h".into(),
            rate_limit_per_minute: 60,
            monthly_budget_mc: None,
            allowed_models: None,
            last_used_at: None,
            expires_at: None,
            revoked_at: None,
            created_at: Utc::now(),
            default_routing_mode: None,
            encrypted_key: Some(b"ciphertext".to_vec()),
            // What the queries report: "a copy exists". The handlers narrow it.
            can_reveal: true,
        }
    }

    #[test]
    fn an_assigned_key_is_revealable_by_its_assignee_alone() {
        let member = Uuid::new_v4();
        let key = stored_key(Some(member));

        assert!(reveal_permitted(&session_as("member", member), &key));
        // The old rule let any owner or admin take a member's key and act as them.
        for role in ["owner", "admin"] {
            assert!(
                !reveal_permitted(&session_as(role, Uuid::new_v4()), &key),
                "an {role} must not reveal a key assigned to someone else"
            );
        }
        assert!(!reveal_permitted(
            &session_as("member", Uuid::new_v4()),
            &key
        ));
        // An owner who is the assignee is the assignee.
        assert!(reveal_permitted(&session_as("owner", member), &key));
    }

    #[test]
    fn a_shared_key_is_revealable_by_owners_and_admins_only() {
        let key = stored_key(None);
        assert!(reveal_permitted(&session_as("owner", Uuid::new_v4()), &key));
        assert!(reveal_permitted(&session_as("admin", Uuid::new_v4()), &key));
        assert!(!reveal_permitted(
            &session_as("member", Uuid::new_v4()),
            &key
        ));
        assert!(!reveal_permitted(
            &session_as("viewer", Uuid::new_v4()),
            &key
        ));
    }

    #[test]
    fn an_api_key_can_never_reveal_a_key_even_its_own_assignees() {
        // `AuthContext::from_key` sets user_id to the key's assignee, so the old
        // `user_id == assigned_to_user_id` test let a leaked key read out every other key
        // issued to the same person.
        let member = Uuid::new_v4();
        let mut via_key = session_as("member", member);
        via_key.api_key_id = Some(Uuid::new_v4());
        via_key.role = None;
        assert!(!reveal_permitted(&via_key, &stored_key(Some(member))));
        assert!(!reveal_permitted(&via_key, &stored_key(None)));
    }

    #[test]
    fn the_reveal_button_needs_the_setting_a_copy_and_the_right_caller() {
        let member = Uuid::new_v4();
        let assignee = session_as("member", member);

        let mut key = stored_key(Some(member));
        mark_revealable(&assignee, true, &mut key);
        assert!(key.can_reveal);

        // The organisation keeps no copies (the default).
        let mut key = stored_key(Some(member));
        mark_revealable(&assignee, false, &mut key);
        assert!(!key.can_reveal);

        // No copy stored, whatever the query's flag said.
        let mut key = stored_key(Some(member));
        key.encrypted_key = None;
        mark_revealable(&assignee, true, &mut key);
        assert!(!key.can_reveal);

        // An admin looking at a member's key.
        let mut key = stored_key(Some(member));
        mark_revealable(&session_as("admin", Uuid::new_v4()), true, &mut key);
        assert!(!key.can_reveal);
    }

    #[test]
    fn the_new_key_warning_only_promises_recovery_when_a_copy_exists() {
        assert!(new_key_warning(false).contains("cannot be retrieved later"));
        let recoverable = new_key_warning(true);
        assert!(!recoverable.contains("cannot be retrieved"));
        assert!(recoverable.contains("audit log"));
    }

    #[test]
    fn no_copy_is_made_while_reveal_is_off_and_a_tenant_copy_when_on() {
        let state = AppState::for_tests();
        let org = Uuid::new_v4();
        let generated = crypto::generate_api_key();

        assert!(recoverable_copy(&state, org, false, &generated)
            .unwrap()
            .is_none());

        let copy = recoverable_copy(&state, org, true, &generated)
            .unwrap()
            .expect("a copy when reveal is on");
        let tenant_key = crypto::derive_tenant_key(&state.config.master_key, &org.to_string());
        assert_eq!(
            crypto::decrypt(&tenant_key, &copy).unwrap(),
            generated.plaintext.as_bytes()
        );
        // Never the global key: that was the A-008 flaw.
        assert!(crypto::decrypt(&state.config.master_key, &copy).is_err());
    }
}

#[cfg(test)]
mod analytics_pool_tests {
    use super::{compression_preview_body, CompressionPreviewRequest};

    /// Handler source, with the test modules cut off.
    ///
    /// Without this, the last handler in the file "extends" into these tests and picks
    /// up every identifier they mention — which made the first version of this test fail
    /// on a handler that was perfectly correct.
    fn handlers() -> &'static str {
        let source = include_str!("management.rs");
        match source.find(
            "
#[cfg(test)]",
        ) {
            Some(offset) => &source[..offset],
            None => source,
        }
    }

    /// The body of one handler, from its signature to the start of the next.
    fn body_of(handler: &str) -> &'static str {
        let source = handlers();
        let needle = format!("pub async fn {handler}(");
        let start = source
            .find(&needle)
            .unwrap_or_else(|| panic!("handler {handler} no longer exists — update this list"));

        let end = source[start + 1..]
            .find(
                "
pub async fn ",
            )
            .map(|offset| start + 1 + offset)
            .unwrap_or(source.len());

        &source[start..end]
    }

    /// Reporting handlers must read from the analytics pool, not the primary.
    ///
    /// # Why this reads its own source
    ///
    /// The difference between `state.db()?` and `state.analytics_db()?` is invisible in
    /// every environment without a replica configured — which is all of them, until
    /// production. There is no runtime behaviour to assert against. What can be asserted
    /// is the source text, and that is exactly where the mistake gets made: someone
    /// copies an existing reporting handler, keeps `state.db()?`, and a query that scans
    /// a year of usage lands on the pool serving request authentication.
    ///
    /// The same technique guards tenant isolation in `db::repo`.
    #[test]
    fn reporting_handlers_read_from_the_analytics_pool() {
        for handler in [
            "usage_summary",
            "list_requests",
            "savings_report_csv",
            "spend_anomalies",
            "chargeback_csv",
            "chargeback_report",
        ] {
            let body = body_of(handler);

            assert!(
                !body.contains("state.db()?"),
                "{handler} is a reporting handler but reads from the primary pool via                  state.db()?. Use state.analytics_db()? so the query lands on the read                  replica when one is configured."
            );
            assert!(
                body.contains("state.analytics_db()?"),
                "{handler} should read through state.analytics_db()?"
            );
        }
    }

    /// The converse: handlers whose result feeds a write must stay on the primary.
    #[test]
    fn mutating_handlers_do_not_read_from_a_replica() {
        for handler in [
            "create_key",
            "revoke_key",
            "create_provider",
            "create_policy",
            "create_budget",
            "claim_referral",
            "invite_member",
        ] {
            assert!(
                !body_of(handler).contains("analytics_db"),
                "{handler} performs a write. Reading from a replica first can return                  pre-replication state, so a uniqueness or existence check made against                  it is not a check at all."
            );
        }
    }

    /// The compression preview must run the engine that serves live traffic.
    ///
    /// # Why this reads its own source
    ///
    /// Both compressors expose a `compress` function and both return a report with a token
    /// count, so calling the wrong one produces a preview that looks entirely healthy — a
    /// plausible before, a plausible after, a large percentage. That is exactly how LQ-051
    /// shipped: the preview kept calling `engine::compressor` after routing v2 moved every
    /// served request to `engine::compression`, and the page then advertised 74.98% while
    /// dropping four of six facts the conversation depended on. There is no response field
    /// that distinguishes them, so the assertion has to be on the call itself.
    #[test]
    fn the_compression_preview_runs_the_v2_engine_not_the_legacy_one() {
        // The whole file, not `handlers()`: that helper stops at the first `#[cfg(test)]`,
        // and the preview is defined after this module.
        let source = include_str!("management.rs");
        // Anchored on the definition at column zero: searching for the bare name finds this
        // test's own string literal first, since this module is earlier in the file.
        let start = source
            .find("\nfn compression_preview_body(")
            .expect("compression_preview_body no longer exists — update this test");
        let body = &source[start..];
        let end = body
            .find("\npub async fn ")
            .map(|offset| &body[..offset])
            .unwrap_or(body);

        assert!(
            end.contains("compression::compress("),
            "the preview must call engine::compression (v2), the engine the request path uses"
        );
        assert!(
            !end.contains("engine::compressor"),
            "the preview must not call engine::compressor (legacy): it rewrites every prompt \
             unconditionally and drops facts, so the page would overstate the saving (LQ-051)"
        );
        // Both stages are reported apart, because a conversation that fits is compacted by
        // nothing and a preview that blurs the two cannot say so.
        for field in ["\"lossless\"", "\"compaction\"", "\"fits_window\""] {
            assert!(
                end.contains(field),
                "the preview must report {field}: a saving the customer cannot attribute to a \
                 stage is a number they have to take on trust"
            );
        }
    }

    /// A conversation that fits its model's window is compacted by nothing.
    ///
    /// This is the property the legacy compressor did not have, and the reason the page it
    /// fed overstated itself: it rewrote every prompt, so a short chat still reported a
    /// large saving. The preview must now report `fits_window`, leave `compaction.applied`
    /// false, and attribute whatever it did save to the lossless pass alone.
    #[test]
    fn a_conversation_that_fits_reports_no_compaction() {
        let state = crate::AppState::for_tests();
        let request = CompressionPreviewRequest {
            messages: vec![
                crate::types::Message::text(crate::types::Role::User, "What is 2 + 2?"),
                crate::types::Message::text(crate::types::Role::Assistant, "Four."),
            ],
            model: Some("openai/gpt-4o-mini".to_string()),
            max_tokens: Some(256),
        };

        let body = compression_preview_body(&state, &request);

        assert_eq!(
            body["fits_window"], true,
            "a two-message chat fits every model's window: {body}"
        );
        assert_eq!(
            body["stages"]["compaction"]["applied"], false,
            "nothing may be compacted when the conversation fits: {body}"
        );
        assert_eq!(body["stages"]["compaction"]["turns_compacted"], 0);
        assert_eq!(
            body["stages"]["compaction"]["tokens_saved"], 0,
            "a saving attributed to compaction that did not run is the LQ-051 bug: {body}"
        );
        assert_eq!(
            body["tokens_saved"], body["stages"]["lossless"]["tokens_saved"],
            "with no compaction the whole saving is the lossless one: {body}"
        );
    }

    /// A conversation past the window is compacted, and says by how much and into what.
    #[test]
    fn a_conversation_past_the_window_is_compacted_and_says_so() {
        let state = crate::AppState::for_tests();
        // gpt-4o-mini's window is 128k. Each message below is ~1k tokens, so 90 turns
        // (180 messages) clears it with room to spare — 60 turns came to 120,165, under
        // the budget, and the engine correctly did nothing. Each turn carries an identifier
        // the state block should quote.
        let filler =
            "Diagnostics for the overnight run, with timings and queue depths. ".repeat(60);
        let mut messages = vec![crate::types::Message::text(
            crate::types::Role::System,
            "You are a support engineer. Always cite ticket numbers.",
        )];
        for turn in 0..90 {
            messages.push(crate::types::Message::text(
                crate::types::Role::User,
                format!(
                    "Round {turn} on TKT-{} must not regress. {filler}",
                    4400 + turn
                ),
            ));
            messages.push(crate::types::Message::text(
                crate::types::Role::Assistant,
                format!("Noted on TKT-{}. {filler}", 4400 + turn),
            ));
        }
        let request = CompressionPreviewRequest {
            messages,
            model: Some("openai/gpt-4o-mini".to_string()),
            max_tokens: Some(1_024),
        };

        let body = compression_preview_body(&state, &request);

        assert_eq!(
            body["fits_window"], false,
            "this conversation is well past 128k tokens: {}",
            body["tokens_before"]
        );
        assert_eq!(
            body["stages"]["compaction"]["applied"], true,
            "compaction must run when the conversation does not fit"
        );
        assert!(
            body["stages"]["compaction"]["turns_compacted"]
                .as_u64()
                .is_some_and(|turns| turns > 0),
            "compaction that applied must say how many turns it replaced"
        );
        assert!(
            body["stages"]["compaction"]["state_lines"]
                .as_u64()
                .is_some_and(|lines| lines > 0),
            "removed turns must leave a state block behind, or facts are simply gone"
        );
        let before = body["tokens_before"].as_u64().expect("tokens_before");
        let after = body["tokens_after"].as_u64().expect("tokens_after");
        assert!(after < before, "compaction must reduce the prompt");
        assert_eq!(
            body["tokens_saved"].as_u64(),
            Some(before - after),
            "the saving must be the difference it reports, not a separate number"
        );
        // The stages must add up to the total, or the attribution is decorative.
        let lossless = body["stages"]["lossless"]["tokens_saved"]
            .as_u64()
            .expect("lossless saving");
        let compaction = body["stages"]["compaction"]["tokens_saved"]
            .as_u64()
            .expect("compaction saving");
        assert_eq!(
            lossless + compaction,
            before - after,
            "lossless + compaction must equal the total saving: {body}"
        );
    }

    /// The scan must actually find handlers, or both tests above pass vacuously.
    #[test]
    fn the_source_scan_finds_real_handler_bodies() {
        let body = body_of("usage_summary");
        assert!(body.len() > 100, "handler body looks truncated: {body:?}");
        assert!(!handlers().contains("mod analytics_pool_tests"));
    }
}

/// Everything the compression preview reports, shared by the authenticated and the public
/// handler so the two can never drift apart.
///
/// Runs the **same** compressor the live request path runs: `engine::compression`, the v2
/// engine. It used to run `engine::compressor`, the legacy one, which no served request has
/// touched since routing v2 shipped. Legacy rewrote every prompt unconditionally, so this
/// page advertised a large saving and then dropped the facts the conversation depended on —
/// measured on 2026-10-27: 74.98% "saved" and four of six planted ticket numbers gone
/// (LQ-051). A preview that does not run the shipping engine is worse than no preview.
///
/// Two passes run, because the stages answer different questions and a customer is entitled
/// to see them apart:
///
/// * **Lossless** (`Mode::Lossless`) runs on every request Aegis serves, fit or not. It is
///   byte-stable per message, so the provider's own prefix cache still matches.
/// * **Compaction** (`Mode::Fit`) runs *only* when the conversation does not fit the window.
///   Its saving is the difference between the two passes.
///
/// When the conversation fits, `compaction.applied` is false and the lossless saving is the
/// whole saving. That is the honest answer and the page says so rather than inventing a
/// number: staying out of the way of traffic that fits is the engine's second principle, and
/// for that traffic the cheapest thing available is the provider's prompt cache.
fn compression_preview_body(
    state: &AppState,
    request: &CompressionPreviewRequest,
) -> serde_json::Value {
    use crate::engine::compression;

    let model = request
        .model
        .clone()
        .unwrap_or_else(|| "openai/gpt-4o".to_string());

    let normalized = crate::types::NormalizedRequest {
        messages: request.messages.clone(),
        max_tokens: request.max_tokens,
        ..crate::types::NormalizedRequest::simple(&model, "")
    };

    // Scanned before compression, on the prompt as the caller actually sent it —
    // detect-only, see `crate::engine::cache_bust`.
    let cache_bust_report = crate::engine::cache_bust::scan(&normalized.system_text());

    let pricing = state.pricing();
    let priced = pricing.get(&model);
    // The window the saving is computed against is the real one for this model, exactly as
    // the request path would use it. Without a pricing row there is no window on file, and
    // `u64::MAX` is the honest stand-in: everything fits, so only the lossless pass runs.
    let context_window = priced.map(|m| u64::from(m.context_window));
    let window = context_window.unwrap_or(u64::MAX);
    let input_budget = compression::input_budget(window, normalized.max_tokens);

    let before_text = normalized.all_text();

    // Pass 1: lossless only — what every request gets.
    let lossless_config = compression::Config {
        mode: compression::Mode::Lossless,
        ..compression::Config::default()
    };
    let (_, lossless_report) = compression::compress(&normalized, window, &lossless_config);

    // Pass 2: the default — lossless, plus compaction if and only if it does not fit.
    let (compacted, report) =
        compression::compress(&normalized, window, &compression::Config::default());
    let after_text = compacted.all_text();

    let tokens_before = report.tokens_before;
    let tokens_after = report.tokens_after;
    let tokens_saved = tokens_before.saturating_sub(tokens_after);
    let lossless_saved = lossless_report
        .tokens_before
        .saturating_sub(lossless_report.tokens_after);
    // Compaction's own contribution: what the full pass saved beyond the lossless pass.
    let compaction_saved = tokens_saved.saturating_sub(lossless_saved);
    let compaction_applied = report.turns_compacted > 0;
    let fits_window = input_budget.is_some_and(|budget| lossless_report.tokens_after <= budget);

    let savings_percent = if tokens_before == 0 {
        0.0
    } else {
        (tokens_saved as f64 / tokens_before as f64) * 100.0
    };

    // Priced at the input rate: compression only ever removes prompt tokens, never output
    // ones, so charging the saving at the output rate would overstate it.
    let (input_rate_mc, cost_saved_mc) = match priced {
        Some(m) => (
            m.input_per_mtok.as_i64(),
            (m.input_per_mtok
                .as_i64()
                .saturating_mul(tokens_saved as i64))
                / 1_000_000,
        ),
        None => (0, 0),
    };

    serde_json::json!({
        "model": model,
        "context_window": context_window,
        // The input tokens this model can actually take once the output allowance and the
        // engine's safety margin are set aside: the number compaction is decided against.
        "input_budget_tokens": input_budget,
        "tokens_before": tokens_before,
        "tokens_after": tokens_after,
        "tokens_saved": tokens_saved,
        "savings_percent": (savings_percent * 100.0).round() / 100.0,
        // Did the conversation fit before compaction? When true, nothing was compacted and
        // the whole saving is lossless — the page must not imply otherwise.
        "fits_window": fits_window,
        "stages": {
            "lossless": {
                "applied": lossless_saved > 0,
                "tokens_saved": lossless_saved,
                "tool_outputs_cleaned": lossless_report.lossless_rewrites,
            },
            "compaction": {
                "applied": compaction_applied,
                "tokens_saved": compaction_saved,
                "turns_compacted": report.turns_compacted,
                "state_lines": report.state_lines,
                // Even the minimal request (system, first turn, state block, latest turn)
                // does not fit: compaction refused rather than mangle it, and the request
                // path would route to a larger window instead.
                "does_not_fit": report.does_not_fit,
            },
        },
        // Micro-cents, and the dollar figure alongside it so a demo does not have to do
        // arithmetic on a projector.
        "input_rate_per_mtok_mc": input_rate_mc,
        "cost_saved_mc": cost_saved_mc,
        "cost_saved_usd": format!("{:.6}", cost_saved_mc as f64 / 1_000_000.0),
        // The prompt as the provider would have received it, before and after. Returned so a
        // demo can show the actual diff rather than asking the audience to trust a number.
        "prompt_before": before_text,
        "prompt_after": after_text,
        "messages_after": compacted.messages,
        // Detect-only: does this system prompt carry a timestamp, UUID, request id or nonce
        // that would bust the provider's own prefix cache on every single turn?
        "cache_bust": {
            "detected": cache_bust_report.detected(),
            "occurrences": cache_bust_report.count(),
            "kinds": cache_bust_report.hits.iter().map(|h| h.kind).collect::<Vec<_>>(),
        },
    })
}

/// `POST /api/compression/preview`
///
/// Run the compressor over a prompt and report exactly what it would save — without calling
/// a provider, spending anything, or recording usage.
///
/// This exists for demonstration and for tuning. "We compress your context" is an assertion;
/// a before/after token count with the money attached is evidence, and the only honest way to
/// show it is to run the real compressor on the caller's own prompt. See
/// [`compression_preview_body`] for what that means in practice.
pub async fn compression_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CompressionPreviewRequest>,
) -> Response {
    match require_reader(&state, &headers).await {
        Ok(_) => (
            StatusCode::OK,
            Json(compression_preview_body(&state, &request)),
        )
            .into_response(),
        Err(e) => e.into_response(),
    }
}

/// Body for [`compression_preview`] and [`compression_preview_public`].
#[derive(Debug, Deserialize)]
pub struct CompressionPreviewRequest {
    pub messages: Vec<crate::types::Message>,
    /// Model whose window decides compaction and whose input rate prices the saving.
    /// Defaults to `openai/gpt-4o`.
    #[serde(default)]
    pub model: Option<String>,
    /// Output allowance to reserve, as a request would send it. It is subtracted from the
    /// window before compaction is decided, so passing it makes the preview match what that
    /// request would actually get.
    #[serde(default)]
    pub max_tokens: Option<u32>,
}

/// `POST /api/compression/preview` — **public, no authentication required.**
///
/// Identical to [`compression_preview`] but callable without an API key or session cookie.
/// This is the growth-loop entry point: anyone can paste a conversation and see real token
/// savings before signing up. No provider call is made, nothing is billed, no usage record
/// is written.
pub async fn compression_preview_public(
    State(state): State<AppState>,
    Json(request): Json<CompressionPreviewRequest>,
) -> Response {
    (
        StatusCode::OK,
        Json(compression_preview_body(&state, &request)),
    )
        .into_response()
}

// ---------------------------------------------------------------------------
// Member Key Requests
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct CreateKeyRequestBody {
    pub name: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub team_id: Option<Uuid>,
    #[serde(default)]
    pub monthly_budget_mc: Option<i64>,
    #[serde(default)]
    pub api_key_id: Option<Uuid>,
}

/// `POST /api/key-requests`
///
/// Any organisation member can submit a request for an API key.
pub async fn create_key_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateKeyRequestBody>,
) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let user_id = context.user_id.ok_or_else(|| {
            AegisError::BadRequest("API key request requires an authenticated user session".into())
        })?;

        let pool = state.db()?;
        if let Some(team_id) = request.team_id {
            if !repo::team_belongs_to_org(pool, team_id, context.org_id).await? {
                return Err(AegisError::BadRequest(
                    "that project does not belong to your organisation".into(),
                ));
            }
        }

        if request.name.trim().is_empty() {
            return Err(AegisError::BadRequest("a key name is required".into()));
        }

        // If this is a top-up request for an existing key:
        // A member must ONLY be able to request a budget top-up for their own assigned key!
        if let Some(target_key_id) = request.api_key_id {
            let target_key = repo::find_api_key(pool, context.org_id, target_key_id)
                .await?
                .ok_or_else(|| AegisError::NotFound("API key not found".into()))?;

            if target_key.revoked_at.is_some() {
                return Err(AegisError::BadRequest(
                    "cannot request a budget top-up for a revoked key".into(),
                ));
            }

            if !context.can_write() && target_key.assigned_to_user_id != Some(user_id) {
                return Err(AegisError::Forbidden(
                    "you may only request a budget top-up for your own assigned key".into(),
                ));
            }
        }

        let created = repo::create_key_request(
            pool,
            context.org_id,
            user_id,
            request.team_id,
            request.name.trim(),
            request.reason.as_deref().map(str::trim),
            request.monthly_budget_mc,
            request.api_key_id,
        )
        .await?;

        audit(
            &state,
            &context,
            "key_request.created",
            "key_request",
            Some(created.id),
            Some(serde_json::json!({
                "name": created.name,
                "team_id": created.team_id,
            })),
        )
        .await;

        Ok::<_, AegisError>(respond(
            StatusCode::CREATED,
            serde_json::json!({ "request": created }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/key-requests`
///
/// Returns key requests. Admins see all requests in the organisation; members see their own requests.
pub async fn list_key_requests(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        let context = require_reader(&state, &headers).await?;
        let pool = state.db()?;
        let user_filter = if context.can_write() {
            None
        } else {
            context.user_id
        };
        let requests = repo::list_key_requests(pool, context.org_id, user_filter).await?;
        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({ "requests": requests }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/key-requests/:id/approve`
///
/// Org admin approves a request, minting the key assigned to the member.
///
/// The approver sees the new key's plaintext only when no recoverable copy was stored
/// (key reveal off), because then this response is the only place it will ever appear and
/// someone has to hand it over. When a copy was stored, `api_key` is `null`: the key is the
/// requester's, they reveal it from their own Keys page, and handing it to the approver as
/// well would let an owner or admin act as that member, the harm A-008 closed.
pub async fn approve_key_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(request_id): Path<Uuid>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;
        let req = repo::find_key_request(pool, context.org_id, request_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("key request not found".into()))?;

        if req.status != "pending" {
            return Err(AegisError::BadRequest(format!(
                "key request has already been {}",
                req.status
            )));
        }

        let org = repo::find_org(pool, context.org_id).await?;
        let default_rl = org
            .as_ref()
            .and_then(|o| o.default_rate_limit_per_minute)
            .unwrap_or(state.config.default_rate_limit_per_minute as i32);
        let default_budget = org.as_ref().and_then(|o| o.default_key_budget_mc);
        let reveal_enabled = org
            .as_ref()
            .and_then(|o| o.allow_key_reveal)
            .unwrap_or(false);

        let (mut key, plaintext) = if let Some(target_key_id) = req.api_key_id {
            let existing_key = repo::find_api_key(pool, context.org_id, target_key_id)
                .await?
                .ok_or_else(|| AegisError::NotFound("targeted API key not found".into()))?;

            let original_budget = existing_key.monthly_budget_mc.unwrap_or(0);
            let topup_amount = req.monthly_budget_mc.unwrap_or(0);
            let new_budget = original_budget + topup_amount;
            let updated = repo::update_api_key(
                pool,
                context.org_id,
                target_key_id,
                None,
                None,
                Some(new_budget),
                None,
                false,
                None,
            )
            .await?
            .ok_or_else(|| AegisError::NotFound("API key not found during top-up update".into()))?;

            auth::invalidate_key(
                state.store.as_ref(),
                &state.key_cache,
                &existing_key.key_hash,
            )
            .await?;
            (updated, None)
        } else {
            let generated = crypto::generate_api_key();
            // A copy only if the organisation allows reveal, exactly as `create_key`
            // (audit A-008). Without one the approving admin's response below is the only
            // place this key ever appears, so the dashboard shows it to them to hand over;
            // with one, only the requester can read it back.
            let stored_copy = recoverable_copy(&state, context.org_id, reveal_enabled, &generated)?;

            let created_key = repo::create_api_key(
                pool,
                context.org_id,
                context.user_id,
                &req.name,
                &generated.prefix,
                &generated.hash,
                req.team_id,
                default_rl,
                req.monthly_budget_mc.or(default_budget),
                None,
                None,
                Some(req.user_id),
                stored_copy.as_deref(),
            )
            .await?;
            (created_key, Some(generated.plaintext))
        };
        mark_revealable(&context, reveal_enabled, &mut key);

        let updated = repo::update_key_request_status(
            pool,
            context.org_id,
            request_id,
            "approved",
            Some(key.id),
            context.user_id,
            None,
        )
        .await?
        .ok_or_else(|| AegisError::NotFound("key request not found".into()))?;

        audit(
            &state,
            &context,
            "key_request.approved",
            "key_request",
            Some(req.id),
            Some(serde_json::json!({
                "key_id": key.id,
                "name": key.name,
                "assigned_to": req.user_id,
                "is_topup": req.api_key_id.is_some(),
                "budget_mc": key.monthly_budget_mc,
                // Whether anything recoverable is kept for this key (audit A-008).
                "recoverable_copy": key.encrypted_key.is_some(),
            })),
        )
        .await;

        // Read from the stored row, never from what was offered: `create_api_key` drops the
        // copy if reveal was turned off between the read above and the insert. A new key
        // with a copy is the requester's to reveal, so its plaintext stops here.
        let (api_key, warning) = match plaintext {
            None => (None, None),
            Some(_) if key.encrypted_key.is_some() => (
                None,
                Some(
                    "Approved. The key was issued to the person who requested it, and they \
                     reveal it from their own Keys page; it is not shown to you. Every reveal \
                     is recorded in the audit log.",
                ),
            ),
            Some(plaintext) => (
                Some(plaintext),
                Some(
                    "This key is shown once and cannot be retrieved later. Give it to the \
                     person who requested it now, over a secure channel.",
                ),
            ),
        };

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({
                "request": updated,
                "key": key,
                "api_key": api_key,
                "warning": warning,
            }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct RejectKeyRequestBody {
    #[serde(default)]
    pub reason: Option<String>,
}

/// `POST /api/key-requests/:id/reject`
///
/// Org admin rejects a key request with an optional reason.
pub async fn reject_key_request(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(request_id): Path<Uuid>,
    body: Option<Json<RejectKeyRequestBody>>,
) -> Response {
    match async {
        let context = require_writer(&state, &headers).await?;
        let pool = state.db()?;
        let req = repo::find_key_request(pool, context.org_id, request_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("key request not found".into()))?;

        if req.status != "pending" {
            return Err(AegisError::BadRequest(format!(
                "key request has already been {}",
                req.status
            )));
        }

        let reason = body.and_then(|b| b.reason.clone());
        let updated = repo::update_key_request_status(
            pool,
            context.org_id,
            request_id,
            "rejected",
            None,
            context.user_id,
            reason.as_deref(),
        )
        .await?
        .ok_or_else(|| AegisError::NotFound("key request not found".into()))?;

        audit(
            &state,
            &context,
            "key_request.rejected",
            "key_request",
            Some(req.id),
            Some(serde_json::json!({
                "reason": reason,
            })),
        )
        .await;

        Ok::<_, AegisError>(respond(
            StatusCode::OK,
            serde_json::json!({ "request": updated }),
        ))
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}
