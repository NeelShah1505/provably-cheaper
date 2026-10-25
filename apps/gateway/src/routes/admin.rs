//! Internal admin console — `/api/admin/*`.
//!
//! Every handler here requires `users.is_admin`. That flag is set directly in the
//! database, never through the API: an endpoint that can grant admin is an endpoint that
//! can be tricked into granting admin.
//!
//! Part 9 item 12 also requires TOTP on admin accounts; see [`crate::enterprise::totp`].

use crate::db::repo;
use crate::error::{AegisError, Result};
use crate::middleware::auth::{self, AuthContext};
use crate::routes::management;
use crate::workers::reconciliation;
use crate::AppState;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{Datelike, TimeZone, Utc};
use serde::Deserialize;
use uuid::Uuid;

/// Authenticate and require staff privileges.
async fn require_admin(state: &AppState, headers: &HeaderMap) -> Result<AuthContext> {
    let context = auth::authenticate_management(state, headers).await?;
    if !context.is_admin {
        // Deliberately 404, not 403: an internal admin surface should not confirm its own
        // existence to a caller who cannot use it.
        return Err(AegisError::NotFound("not found".into()));
    }
    Ok(context)
}

/// Write an audit entry scoped to `target_org_id` — the tenant an admin action is *about*,
/// not the admin's own org (which is usually a different one, or none at all for a
/// pure-staff account). `management::audit` hardcodes the caller's own org and can't be
/// reused here for that reason; this calls the same `repo::write_audit_log` it wraps.
/// Fire-and-forget, same as `management::audit`: an audit-log write failing must never
/// fail the action it is recording.
async fn admin_audit(
    state: &AppState,
    admin_user_id: Option<Uuid>,
    target_org_id: Uuid,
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
        target_org_id,
        admin_user_id,
        action,
        resource_type,
        resource_id,
        metadata,
    )
    .await
    {
        tracing::error!(error = %e, action, "admin audit log write failed");
    }
}

/// `GET /api/admin/metrics` — system health.
pub async fn system_metrics(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        require_admin(&state, &headers).await?;

        let (pool_size, pool_idle) = state
            .db
            .as_ref()
            .map(crate::db::pool::pool_stats)
            .unwrap_or((0, 0));

        Ok::<_, AegisError>(
            Json(serde_json::json!({
                "uptime_seconds": state.started_at.elapsed().as_secs(),
                "region": state.config.region,
                "requests_total": state.metrics.total_requests(),
                "usage_events_total": state.metrics.total_usage_events(),
                "gateway_overhead_p50_ms": state.metrics.overhead_p50_ms(),
                "gateway_overhead_p99_ms": state.metrics.overhead_p99_ms(),
                "metering_gap": reconciliation::check_metering_completeness(&state),
                "key_cache_entries": state.key_cache.len(),
                "database_pool": {"size": pool_size, "idle": pool_idle},
                "store_backend": state.store.backend_name(),
                "degraded_providers": state
                    .health
                    .degraded_providers()
                    .into_iter()
                    .map(|(provider, circuit)| serde_json::json!({
                        "provider": provider,
                        "state": circuit.as_str(),
                    }))
                    .collect::<Vec<_>>(),
                "shared_key_providers":
                    crate::providers::pool::SharedKeyPool::available_providers(&state.config),
            }))
            .into_response(),
        )
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/admin/routing` — what the bandit has learned.
///
/// The compounding asset of Part 7, made inspectable: which model actually performs, per
/// complexity band, on our own traffic.
pub async fn routing_intelligence(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        require_admin(&state, &headers).await?;

        let arms: Vec<serde_json::Value> = state
            .bandit
            .snapshot()
            .into_iter()
            .map(|(band, model, stats)| {
                serde_json::json!({
                    "complexity_band": band,
                    "model": model,
                    "pulls": stats.pulls,
                    "successes": stats.successes,
                    "success_rate": stats.success_rate(),
                    "mean_reward": stats.mean_reward(),
                    "total_savings_mc": stats.total_savings_mc,
                    "total_cost_mc": stats.total_cost_mc,
                    "established": stats.is_established(),
                })
            })
            .collect();

        Ok::<_, AegisError>(Json(serde_json::json!({"arms": arms})).into_response())
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/admin/pricing` — the live pricing table with provenance.
///
/// Exposed so Part 13 item 8 (every price traceable to a dated source) can be audited
/// without a database session. Also the staleness banner's data source: `loaded_at` is
/// when *this table* was last read into memory (from the database, or — if
/// `source: "seed_fallback"` — the hardcoded development bootstrap in `pricing.rs`), and
/// `unverified_count` is how many *active* rows still carry the `UNVERIFIED` marker
/// `docs/runbooks/pricing-update.md` looks for. Neither of those is "how old is this
/// price relative to what the provider actually charges" — nothing can answer that
/// without a human reading the provider's page, which is the whole point of the runbook.
///
/// Inactive rows are listed too, flagged `is_active: false`. They are never offered or
/// routed, but a request that names one explicitly is billed at its price (audit PQ-003),
/// so the console has to show that price; it used to list active rows only.
///
/// `discovered_unpriced` lists the ids a provider's `/models` returned that have no
/// official price (`engine::reachability::DISCOVERED_UNPRICED`). They are not in the
/// table at all — discovery no longer guesses a price for them — so this is where an
/// operator finds what to price.
///
/// The discovered list is paged: at most [`DISCOVERED_PAGE_SIZE`] rows, from
/// `?discovered_offset=N`; `discovered_unpriced_count` is the total and
/// `discovered_unpriced_next_offset` the next page's offset, or null on the last page.
pub async fn pricing_table(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(page): Query<DiscoveredPage>,
) -> Response {
    match require_admin(&state, &headers).await {
        Ok(_) => {
            let mut body = pricing_table_json(&state.pricing_snapshot());
            let offset = page.discovered_offset.unwrap_or(0).max(0);
            let (discovered, total) = match state.db.as_ref() {
                Some(pool) => {
                    let listed =
                        repo::list_discovered_unpriced_models(pool, DISCOVERED_PAGE_SIZE, offset)
                            .await;
                    let total = repo::count_discovered_unpriced_models(pool, None).await;
                    match (listed, total) {
                        (Ok(listed), Ok(total)) => (listed, total),
                        (Err(e), _) | (_, Err(e)) => {
                            tracing::warn!(error = %e, "discovered, unpriced models could not be listed");
                            (Vec::new(), 0)
                        }
                    }
                }
                None => (Vec::new(), 0),
            };
            let next = offset + discovered.len() as i64;
            body["discovered_unpriced_count"] = total.into();
            body["discovered_unpriced_next_offset"] = if next < total {
                next.into()
            } else {
                serde_json::Value::Null
            };
            body["discovered_unpriced"] = serde_json::json!(discovered);
            Json(body).into_response()
        }
        Err(e) => e.into_response(),
    }
}

/// Rows of the discovered-unpriced list one `GET /api/admin/pricing` returns.
pub const DISCOVERED_PAGE_SIZE: i64 = 500;

/// `GET /api/admin/pricing`'s paging of the discovered-unpriced list.
#[derive(Debug, Default, serde::Deserialize)]
pub struct DiscoveredPage {
    pub discovered_offset: Option<i64>,
}

/// The body of [`pricing_table`]: every row the table can bill, sorted by id.
fn pricing_table_json(snapshot: &crate::metering::pricing::PricingSnapshot) -> serde_json::Value {
    let mut models: Vec<serde_json::Value> = snapshot
        .table
        .all_including_inactive()
        .map(|m| {
            serde_json::json!({
                "model_id": m.model_id,
                "display_name": m.display_name,
                "provider": m.provider,
                "is_active": m.is_active,
                "tier": m.tier.as_str(),
                "input_per_mtok_mc": m.input_per_mtok.as_i64(),
                "output_per_mtok_mc": m.output_per_mtok.as_i64(),
                // The audit surface shows every rate that bills, not two of them
                // (pricing audit PQ-007).
                "cached_input_per_mtok_mc": m.cached_input_per_mtok().as_i64(),
                "cache_write_per_mtok_mc": m.cache_write_per_mtok().as_i64(),
                "long_context": m.price_fields()["long_context"],
                "blended_per_mtok_mc": m.blended_per_mtok().as_i64(),
                "context_window": m.context_window,
                "source": m.source,
                "unverified": m.source.contains(crate::metering::pricing::UNVERIFIED),
            })
        })
        .collect();
    models.sort_by(|a, b| {
        a["model_id"]
            .as_str()
            .unwrap_or_default()
            .cmp(b["model_id"].as_str().unwrap_or_default())
    });

    // What matters for billing is an unverified price the router can choose; an inactive
    // unverified row is listed, but not counted here.
    let unverified_count = models
        .iter()
        .filter(|m| m["unverified"].as_bool().unwrap_or(false))
        .filter(|m| m["is_active"].as_bool().unwrap_or(false))
        .count();
    let active_count = models
        .iter()
        .filter(|m| m["is_active"].as_bool().unwrap_or(false))
        .count();
    let count = models.len();
    serde_json::json!({
        "models": models,
        "count": count,
        "active_count": active_count,
        "unverified_count": unverified_count,
        "loaded_at": snapshot.loaded_at.to_rfc3339(),
        "loaded_from": snapshot.source.as_str(),
    })
}

/// `POST /api/admin/pricing/reload` — re-read `model_pricing` from the database now,
/// instead of waiting for [`crate::workers::pricing_refresh`]'s next tick.
///
/// For right after running `docs/runbooks/pricing-update.md`: commit the new price, hit
/// this once, and every replica behind the same load balancer serves it — call it once
/// per replica, or put it behind a fan-out if there is more than one. Without a database
/// there is nothing to reload from, so this is a 503 in that configuration rather than a
/// silent no-op; a caller who just ran the runbook and gets `200 {"models": 0}` back would
/// reasonably conclude the reload itself is broken, when the real answer is "this
/// deployment never had a database to reload from".
pub async fn reload_pricing(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        require_admin(&state, &headers).await?;

        match crate::workers::pricing_refresh::refresh_once(&state).await? {
            Some(count) => {
                tracing::warn!(
                    models = count,
                    "pricing table manually reloaded via admin API"
                );
                Ok::<_, AegisError>(
                    Json(serde_json::json!({"reloaded": true, "models": count})).into_response(),
                )
            }
            None if state.db.is_none() => Err(AegisError::ServiceUnavailable(
                "No database is configured, so there is nothing to reload pricing from — \
                 this replica is serving the hardcoded seed table."
                    .into(),
            )),
            None => {
                // A configured, reachable database returned zero pricing rows.
                // refresh_once already logged the warning and deliberately left the
                // previous table in place; the caller just needs to know nothing changed.
                Ok(Json(serde_json::json!({"reloaded": false, "models": 0})).into_response())
            }
        }
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/admin/pricing/openrouter/refresh` — fetch OpenRouter's public model list
/// and replace the `openrouter_pricing_reference` snapshot with it.
///
/// This is a **reference/cross-check dataset, not a pricing source**. It never touches
/// `model_pricing`, the table Aegis actually bills from — see
/// `metering::openrouter_reference`'s module doc for why: OpenRouter is a reseller, and
/// nothing confirms their number equals what Aegis's own direct provider account is
/// billed. This exists so that comparison can eventually be built against real,
/// structured data instead of nothing.
pub async fn refresh_openrouter_reference(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Response {
    match async {
        require_admin(&state, &headers).await?;

        let rows = crate::metering::openrouter_reference::fetch(&state.http).await?;
        let fetched = rows.len();
        repo::replace_openrouter_pricing_reference(state.db()?, &rows).await?;

        tracing::info!(models = fetched, "openrouter pricing reference refreshed");
        Ok::<_, AegisError>(
            Json(serde_json::json!({"fetched": fetched, "stored": fetched})).into_response(),
        )
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `GET /api/admin/audit` — the audit log for the acting organisation.
#[derive(Debug, Deserialize)]
pub struct AdminAuditQuery {
    /// Which organisation to inspect. Defaults to the calling admin's own — which is
    /// almost never the org a support investigation actually needs, since staff accounts
    /// are not usually members of the customer organisation they are helping.
    pub org_id: Option<uuid::Uuid>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// `GET /api/admin/audit?org_id=...`
///
/// Before `org_id` existed as a parameter here, this endpoint could only ever show the
/// calling admin's *own* organisation's audit log — useless for the purpose the endpoint
/// exists for, which is a staff member investigating a *customer's* issue. A platform
/// admin's own org membership has nothing to do with which customer they are looking at.
/// Found in the enterprise readiness audit.
///
/// `org_id` is now genuinely optional: omit it for every organisation's entries at once
/// (the console's "All tenants" view), or name one to scope down — completing the same
/// argument that added the parameter in the first place, since a bare admin visit to this
/// endpoint defaulting back to "your own org" would still not be the useful case.
///
/// Scoping is enforced by `is_admin` alone, deliberately: this is the one place in the
/// codebase where reading *any* organisation's data on request is the correct behaviour,
/// not a tenant-isolation violation — the same trust boundary every other staff-only admin
/// endpoint in this file already sits behind.
pub async fn audit_log(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminAuditQuery>,
) -> Response {
    match async {
        require_admin(&state, &headers).await?;
        let pool = state.db()?;
        let limit = query.limit.unwrap_or(500);
        let offset = query.offset.unwrap_or(0);
        let entries = match query.org_id {
            Some(org_id) => repo::list_audit_logs(pool, org_id, limit, offset).await?,
            None => repo::list_audit_logs_all_orgs(pool, limit, offset).await?,
        };
        Ok::<_, AegisError>(
            Json(serde_json::json!({"org_id": query.org_id, "entries": entries})).into_response(),
        )
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

/// `POST /api/admin/providers/:id/reset` — force a circuit breaker closed.
///
/// For when a provider has recovered but the breaker has not yet probed, and waiting out
/// the window is worse than trying.
pub async fn reset_circuit(
    State(state): State<AppState>,
    headers: HeaderMap,
    axum::extract::Path(provider): axum::extract::Path<String>,
) -> Response {
    match async {
        require_admin(&state, &headers).await?;
        state.health.reset(&provider);
        tracing::warn!(provider = %provider, "circuit breaker manually reset");
        Ok::<_, AegisError>(
            (StatusCode::OK, Json(serde_json::json!({"reset": provider}))).into_response(),
        )
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

// ---------------------------------------------------------------------------
// Tenants — create, list, inspect, and edit any organisation.
//
// The one thing `is_admin` never had a real UI for: everywhere else in this codebase, an
// org's own settings/plan/budgets/policies are reachable only by that org's own session
// (`context.org_id`). These four endpoints are the deliberate exception — staff acting on
// behalf of a customer, the same trust boundary `audit_log` above already sits behind.
// ---------------------------------------------------------------------------

/// The first day of the UTC month containing `now` — used to bound the admin org list's
/// month-to-date rollup the same way every other "this month" figure in this codebase is
/// bounded.
fn month_start(now: chrono::DateTime<Utc>) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
        .single()
        .unwrap_or(now)
}

/// `GET /api/admin/orgs` — every tenant, with a month-to-date spend/requests rollup.
pub async fn list_orgs(State(state): State<AppState>, headers: HeaderMap) -> Response {
    match async {
        require_admin(&state, &headers).await?;
        let orgs = repo::list_orgs_with_usage_rollup(state.db()?, month_start(Utc::now())).await?;
        Ok::<_, AegisError>(Json(serde_json::json!({"organizations": orgs})).into_response())
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct CreateOrgRequest {
    pub name: String,
    /// Defaults to `"free"` — an admin provisioning a tenant straight onto a paid plan
    /// (a sales-assisted Enterprise deal, most often) can say so directly rather than
    /// creating it free and immediately changing it.
    #[serde(default)]
    pub plan: Option<String>,
    /// When given, immediately invites this address as the tenant's first owner — the
    /// exact same invite email and token mechanism `POST /api/org/members/invite` sends
    /// today, see `management::add_member_and_send_invite`. Omit to provision the org
    /// itself now and invite an owner later.
    #[serde(default)]
    pub owner_email: Option<String>,
}

/// `POST /api/admin/orgs` — provision a tenant.
pub async fn create_org(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<CreateOrgRequest>,
) -> Response {
    match async {
        let context = require_admin(&state, &headers).await?;
        let pool = state.db()?;

        let name = request.name.trim();
        if name.is_empty() {
            return Err(AegisError::BadRequest(
                "a tenant name must not be empty".into(),
            ));
        }
        let plan = request.plan.as_deref().unwrap_or("free");
        if !crate::billing::stripe::is_valid_plan(plan) {
            return Err(AegisError::BadRequest(format!("unknown plan {plan:?}")));
        }

        let suffix = Uuid::new_v4().simple().to_string()[..8].to_string();
        let slug = management::slug_from_name(name, &suffix);
        let org = repo::create_org_admin(pool, name, &slug, plan).await?;

        admin_audit(
            &state,
            context.user_id,
            org.id,
            "org.created",
            "organization",
            Some(org.id),
            Some(serde_json::json!({"plan": plan, "created_by_admin": true})),
        )
        .await;

        let mut invite_url = None;
        let mut email_sent = None;
        if let Some(email) = request
            .owner_email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !management::is_plausible_email(email) {
                return Err(AegisError::BadRequest(
                    "enter a valid owner email address".into(),
                ));
            }
            let (_user_id, url, delivery_status) = management::add_member_and_send_invite(
                &state,
                &headers,
                org.id,
                &org.name,
                email,
                "owner",
                context.user_id,
            )
            .await?;
            admin_audit(
                &state,
                context.user_id,
                org.id,
                "org.owner_invited",
                "user",
                None,
                Some(serde_json::json!({"email": email})),
            )
            .await;
            invite_url = Some(url);
            email_sent = Some(delivery_status.sent);
        }

        Ok::<_, AegisError>(
            (
                StatusCode::CREATED,
                Json(serde_json::json!({
                    "organization": org,
                    "invite_url": invite_url,
                    "email_sent": email_sent,
                })),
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

/// `GET /api/admin/orgs/{id}` — one tenant's full detail: settings, budgets, policies, and
/// projects in one screen, assembled from resources that already exist per-org — the
/// direct answer to "everything about this tenant," today scattered across four pages a
/// self-service org's own session would visit separately.
pub async fn org_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<Uuid>,
) -> Response {
    match async {
        require_admin(&state, &headers).await?;
        let pool = state.db()?;

        let organization = repo::find_org(pool, org_id)
            .await?
            .ok_or_else(|| AegisError::NotFound("tenant not found".into()))?;
        let budgets = repo::list_budgets(pool, org_id).await?;
        let policies = repo::list_policies(pool, org_id).await?;
        let teams = repo::list_teams(pool, org_id).await?;
        let members = repo::list_members(pool, org_id).await?;
        // Every key in the tenant, including its `team_id`/`rate_limit_per_minute`/
        // `default_routing_mode` — the fields staff actually need to answer "which
        // project is this key scoped to, and what's its limit," which the org's own
        // `/keys` page narrows away for anyone who isn't an owner or admin.
        let mut keys = repo::list_api_keys(pool, org_id).await?;
        // `list_api_keys` sets `can_reveal` wherever a copy is stored: a fact about the
        // row, not a permission. Staff can never reveal a customer's key (reveal belongs
        // to the key's assignee, or the organisation's own owners and admins for a shared
        // key, audit A-008), so the console is never told otherwise.
        for key in &mut keys {
            key.can_reveal = false;
        }

        Ok::<_, AegisError>(
            Json(serde_json::json!({
                "organization": organization,
                "budgets": budgets,
                "policies": policies,
                "teams": teams,
                "members": members,
                "keys": keys,
            }))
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
pub struct AdminUpdateOrgRequest {
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub billing_email: Option<String>,
    #[serde(default)]
    pub zero_retention: Option<bool>,
    #[serde(default)]
    pub content_capture: Option<bool>,
    #[serde(default)]
    pub default_routing_mode: Option<String>,
    #[serde(default)]
    pub default_rate_limit_per_minute: Option<i32>,
    #[serde(default)]
    pub default_key_budget_mc: Option<i64>,
}

/// `PATCH /api/admin/orgs/{id}` — change a tenant's plan and/or settings as staff.
///
/// The one capability this project's own history flagged as missing: `repo::update_org_plan`
/// existed and was called from the Stripe webhook, but nothing let a human call it —
/// support could not comp a plan, fix a mis-billed tenant, or hand-provision Enterprise
/// without a direct database write. `repo::update_org_settings` has the same gap one level
/// down: reachable only via the org's own `PATCH /api/org`, never as staff acting for them.
pub async fn update_org(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(org_id): Path<Uuid>,
    Json(request): Json<AdminUpdateOrgRequest>,
) -> Response {
    match async {
        let context = require_admin(&state, &headers).await?;
        let pool = state.db()?;

        if let Some(plan) = request.plan.as_deref() {
            if !crate::billing::stripe::is_valid_plan(plan) {
                return Err(AegisError::BadRequest(format!("unknown plan {plan:?}")));
            }
            let savings_share_bp = crate::money::savings_share_basis_points(plan) as i32;
            repo::update_org_plan(pool, org_id, plan, savings_share_bp).await?;
            admin_audit(
                &state,
                context.user_id,
                org_id,
                "org.plan_changed",
                "organization",
                Some(org_id),
                Some(serde_json::json!({"plan": plan})),
            )
            .await;
        }

        let default_routing_mode = request
            .default_routing_mode
            .as_deref()
            .map(management::validate_routing_mode)
            .transpose()?;

        let has_settings_change = request.name.is_some()
            || request.billing_email.is_some()
            || request.zero_retention.is_some()
            || request.content_capture.is_some()
            || default_routing_mode.is_some()
            || request.default_rate_limit_per_minute.is_some()
            || request.default_key_budget_mc.is_some();

        let organization = if has_settings_change {
            let updated = repo::update_org_settings(
                pool,
                org_id,
                request.name.as_deref(),
                request.billing_email.as_deref(),
                request.zero_retention,
                request.content_capture,
                default_routing_mode.as_deref(),
                request.default_rate_limit_per_minute,
                request.default_key_budget_mc,
            )
            .await?;
            admin_audit(
                &state,
                context.user_id,
                org_id,
                "org.settings_changed_by_admin",
                "organization",
                Some(org_id),
                Some(serde_json::json!({
                    "zero_retention": updated.zero_retention,
                    "content_capture": updated.content_capture,
                })),
            )
            .await;
            updated
        } else {
            repo::find_org(pool, org_id)
                .await?
                .ok_or_else(|| AegisError::NotFound("tenant not found".into()))?
        };

        Ok::<_, AegisError>(Json(organization).into_response())
    }
    .await
    {
        Ok(response) => response,
        Err(e) => e.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq003_the_admin_pricing_table_shows_inactive_rows_at_the_price_they_bill() {
        // An inactive model is never routed, but a request naming it is billed at its
        // price; the console listed active rows only, so an admin could not see that price.
        let body = pricing_table_json(&crate::metering::pricing::PricingSnapshot::seed());
        let models = body["models"].as_array().unwrap();
        let row = |id: &str| models.iter().find(|m| m["model_id"] == id).cloned();
        let turbo = row("openai/gpt-4-turbo").expect("a retired model is listed");
        assert_eq!(turbo["is_active"], false);
        assert_eq!(turbo["input_per_mtok_mc"], 10_000_000);
        assert_eq!(turbo["output_per_mtok_mc"], 30_000_000);
        let alias = row("google/gemini-pro-latest").expect("a price alias is listed");
        assert_eq!(alias["is_active"], false);
        assert_eq!(alias["input_per_mtok_mc"], 2_000_000);
        assert_eq!(row("openai/gpt-6-astra").unwrap()["is_active"], true);
        assert_eq!(body["count"].as_u64().unwrap() as usize, models.len());
        let active = models.iter().filter(|m| m["is_active"] == true).count();
        assert_eq!(body["active_count"].as_u64().unwrap() as usize, active);
        assert!(active < models.len());
    }

    #[tokio::test]
    async fn admin_endpoints_reject_unauthenticated_callers() {
        let state = AppState::for_tests();
        let response = system_metrics(State(state), HeaderMap::new()).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn the_admin_guard_hides_the_surface_from_non_staff() {
        // A 403 would confirm the endpoint exists. For an internal surface, that is
        // information worth withholding.
        let state = AppState::for_tests();
        let err = require_admin(&state, &HeaderMap::new()).await.unwrap_err();
        assert!(
            matches!(err, AegisError::Unauthorized(_) | AegisError::NotFound(_)),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn every_admin_route_is_guarded() {
        // A new admin route added without the guard is a real risk; this enumerates them.
        let state = AppState::for_tests();
        let headers = HeaderMap::new();

        for response in [
            system_metrics(State(state.clone()), headers.clone()).await,
            routing_intelligence(State(state.clone()), headers.clone()).await,
            pricing_table(
                State(state.clone()),
                headers.clone(),
                Query(DiscoveredPage::default()),
            )
            .await,
            reload_pricing(State(state.clone()), headers.clone()).await,
            refresh_openrouter_reference(State(state.clone()), headers.clone()).await,
            audit_log(
                State(state.clone()),
                headers.clone(),
                Query(AdminAuditQuery {
                    org_id: None,
                    limit: None,
                    offset: None,
                }),
            )
            .await,
            list_orgs(State(state.clone()), headers.clone()).await,
            create_org(
                State(state.clone()),
                headers.clone(),
                Json(CreateOrgRequest {
                    name: "unused".into(),
                    plan: None,
                    owner_email: None,
                }),
            )
            .await,
            org_detail(State(state.clone()), headers.clone(), Path(Uuid::nil())).await,
            update_org(
                State(state.clone()),
                headers.clone(),
                Path(Uuid::nil()),
                Json(AdminUpdateOrgRequest {
                    plan: None,
                    name: None,
                    billing_email: None,
                    zero_retention: None,
                    content_capture: None,
                    default_routing_mode: None,
                    default_rate_limit_per_minute: None,
                    default_key_budget_mc: None,
                }),
            )
            .await,
        ] {
            assert!(
                response.status() == StatusCode::UNAUTHORIZED
                    || response.status() == StatusCode::NOT_FOUND,
                "an admin route answered {} without credentials",
                response.status()
            );
        }
    }

    #[test]
    fn month_start_finds_the_first_of_the_month_at_midnight_utc() {
        let mid_month = Utc.with_ymd_and_hms(2026, 3, 17, 14, 32, 9).unwrap();
        assert_eq!(
            month_start(mid_month),
            Utc.with_ymd_and_hms(2026, 3, 1, 0, 0, 0).unwrap()
        );
    }

    #[test]
    fn month_start_on_the_first_itself_stays_put() {
        let already_first = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(month_start(already_first), already_first);
    }
}
