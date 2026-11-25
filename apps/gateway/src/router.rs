//! Router assembly.
//!
//! # Why this lives in the library rather than in `main.rs`
//!
//! Which routes exist, what guards them, and what middleware wraps them is application
//! logic, not process bootstrap. While it lived in the binary no integration test could
//! reach it, which meant the one failure mode that is completely silent — a handler that
//! is written, unit-tested, and never wired — was the one thing nothing could catch. See
//! `tests/route_surface.rs`.

use crate::middleware::security_headers;
use crate::routes::{
    admin, anthropic_compat, enterprise, feedback, health, management, openai_compat,
};
use crate::AppState;
use axum::response::IntoResponse;
use axum::routing::{delete, get, patch, post, put};
use axum::Router;
use tower_http::cors::CorsLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

/// Assemble the full router.
pub fn build_router(state: AppState) -> Router {
    let max_body = state.config.max_body_bytes;
    // HSTS only, via `security_headers_layer` below — see `Environment::requires_tls`'s
    // own doc comment for why this is a narrower question than "is this a real
    // deployment": sending HSTS from a self-hosted instance with no TLS termination
    // would pin that origin to HTTPS in every visitor's browser, which is actively
    // harmful, not merely unnecessary.
    let requires_tls = state.config.environment.requires_tls();

    let public = Router::new()
        .route("/health", get(health::health))
        .route("/v1/health", get(health::health))
        .route("/ready", get(health::ready))
        .route("/metrics", get(health::metrics))
        .route("/status", get(health::public_status))
        // The same `/api/` door the provider-compatible surface below already carries
        // aliases for. The office deployment puts nginx in front of the gateway and
        // forwards only `/api/*`, so without these the operational endpoints are
        // unreachable from outside the host: `docs/runbooks/deploy.md`'s own post-deploy
        // checks (`$API/health`, `$API/ready`) answered 404, and no external monitor
        // could see the gateway at all. Found live on 2026-11-02 — the gateway stamped
        // its own request id on those 404s, so the requests reached it and it had no
        // route.
        //
        // `/metrics` is deliberately not on this door. `health::metrics` renders the
        // Prometheus registry with no authentication, and the only reason that is not
        // already public is that the container binds the port to localhost
        // (`infra/docker-compose.self-hosted.yml`). Putting it behind the public proxy
        // would publish request volumes and per-provider latencies; `route_surface.rs`
        // pins the exclusion.
        .route("/api/health", get(health::health))
        .route("/api/v1/health", get(health::health))
        .route("/api/ready", get(health::ready))
        .route("/api/v1/ready", get(health::ready))
        .route("/api/status", get(health::public_status))
        .route("/api/v1/status", get(health::public_status))
        // No-account compression demo: paste a prompt, see real token savings without signing
        // up. Growth loop — the saving is credible because it runs the real compressor.
        .route(
            "/api/compression/preview",
            post(management::compression_preview_public),
        );

    // The OpenAI- and Anthropic-compatible surfaces. These are what a customer points
    // their SDK at. Supports /v1/, non-prefixed, /v1/v1/, and /api/v1/ /api/ prefixes
    // so clients passing through reverse proxies (e.g. Nginx proxying /api/ to the gateway)
    // resolve cleanly without 404 or path truncation.
    let gateway = Router::new()
        .route(
            "/v1/chat/completions",
            post(openai_compat::chat_completions),
        )
        .route("/chat/completions", post(openai_compat::chat_completions))
        .route(
            "/v1/v1/chat/completions",
            post(openai_compat::chat_completions),
        )
        .route(
            "/api/v1/chat/completions",
            post(openai_compat::chat_completions),
        )
        .route(
            "/api/chat/completions",
            post(openai_compat::chat_completions),
        )
        .route("/v1/models", get(openai_compat::list_models))
        .route("/models", get(openai_compat::list_models))
        .route("/v1/v1/models", get(openai_compat::list_models))
        .route("/api/v1/models", get(openai_compat::list_models))
        .route("/v1/embeddings", post(openai_compat::embeddings))
        .route("/embeddings", post(openai_compat::embeddings))
        .route("/api/v1/embeddings", post(openai_compat::embeddings))
        .route("/api/embeddings", post(openai_compat::embeddings))
        .route("/v1/messages", post(anthropic_compat::messages))
        .route("/messages", post(anthropic_compat::messages))
        .route("/v1/v1/messages", post(anthropic_compat::messages))
        .route("/api/v1/messages", post(anthropic_compat::messages))
        .route("/api/messages", post(anthropic_compat::messages))
        // Explicit ratings for routing v2's feedback book (API key or session).
        .route("/v1/feedback", post(feedback::submit))
        .route("/feedback", post(feedback::submit))
        .route("/api/v1/feedback", post(feedback::submit))
        // Temporary DPDP/policy dry-run inspection (404 unless AEGIS_DEBUG_INSPECT_PROMPT=true).
        .route("/v1/inspect", post(openai_compat::inspect_chat))
        .route("/api/v1/inspect", post(openai_compat::inspect_chat))
        .route("/api/inspect", post(openai_compat::inspect_chat));

    let api = Router::new()
        .route("/api/auth/signup", post(management::signup))
        .route("/api/auth/login", post(management::login))
        .route("/api/auth/logout", post(management::logout))
        .route("/api/auth/me", get(management::me))
        .route("/api/auth/accept-invite", post(management::accept_invite))
        // TOTP two-factor. `totp_enabled` and `totp_secret_encrypted` have existed on
        // `users` since the initial schema and the RFC 6238 algorithm was always correct;
        // nothing previously read or wrote the column, and login never checked it, so
        // 2FA could not actually be turned on. Found in the enterprise readiness audit.
        .route("/api/auth/totp/enroll", post(management::totp_enroll))
        .route("/api/auth/totp/confirm", post(management::totp_confirm))
        .route("/api/auth/totp/disable", post(management::totp_disable))
        .route(
            "/api/keys",
            get(management::list_keys).post(management::create_key),
        )
        .route("/api/keys/{id}", get(management::get_key))
        .route("/api/keys/{id}", patch(management::update_key))
        .route("/api/keys/{id}", delete(management::revoke_key))
        .route("/api/keys/{id}/reveal", get(management::reveal_key))
        .route(
            "/api/key-requests",
            get(management::list_key_requests).post(management::create_key_request),
        )
        .route(
            "/api/key-requests/{id}/approve",
            post(management::approve_key_request),
        )
        .route(
            "/api/key-requests/{id}/reject",
            post(management::reject_key_request),
        )
        .route(
            "/api/org",
            get(management::get_org).patch(management::update_org),
        )
        // Clear everything this organisation has cached, in every tier (LQ-022/LQ-032).
        .route("/api/cache/purge", post(management::purge_cache))
        .route(
            "/api/org/settings/email",
            get(management::get_email_settings).post(management::save_email_settings),
        )
        .route(
            "/api/org/settings/email/test",
            post(management::test_email_settings),
        )
        .route("/api/org/members", get(management::list_members))
        .route("/api/org/members/invite", post(management::invite_member))
        .route(
            "/api/org/members/{id}",
            delete(management::remove_member).patch(management::update_member_role),
        )
        .route(
            "/api/org/teams",
            get(management::list_teams).post(management::create_team),
        )
        .route(
            "/api/org/teams/{id}",
            patch(management::update_team).delete(management::delete_team),
        )
        // A project (team) lead's or org admin's view of one project's spend — org owner
        // or admin may reach any team, a team lead only their own, everyone else 404s.
        // See `management::assert_project_access`.
        .route("/api/org/teams/{id}/usage", get(management::project_usage))
        .route(
            "/api/org/teams/{id}/members",
            get(management::list_team_members).post(management::add_team_member),
        )
        .route(
            "/api/org/teams/{id}/members/{user_id}",
            delete(management::remove_team_member),
        )
        // A member's token/money share of one project (ADR-013). PUT sets or replaces,
        // DELETE clears.
        .route(
            "/api/org/teams/{id}/members/{user_id}/allocation",
            put(management::set_member_allocation).delete(management::clear_member_allocation),
        )
        .route(
            "/api/providers",
            get(management::list_providers).post(management::create_provider),
        )
        .route("/api/providers/{id}", delete(management::delete_provider))
        .route("/api/providers/{id}/test", post(management::test_provider))
        // Reachability of every configured credential, from the periodic sweep.
        .route("/api/providers/health", get(management::provider_health))
        // Self-service SCIM token issuance. repo::create_scim_token existed and was
        // tested; nothing in the API ever called it, so a customer could not turn on SCIM
        // without a direct database write on our side. Found in the enterprise readiness
        // audit.
        .route(
            "/api/scim-tokens",
            get(management::list_scim_tokens).post(management::create_scim_token),
        )
        .route(
            "/api/scim-tokens/{id}",
            delete(management::revoke_scim_token),
        )
        .route(
            "/api/policies",
            get(management::list_policies).post(management::create_policy),
        )
        .route("/api/policies/{id}", delete(management::delete_policy))
        .route(
            "/api/budgets",
            get(management::list_budgets).post(management::create_budget),
        )
        .route("/api/budgets/{id}", delete(management::delete_budget))
        .route("/api/models", get(management::model_catalogue))
        .route("/api/usage/summary", get(management::usage_summary))
        // Day-by-day series and the per-project comparison behind the analytics view.
        .route("/api/analytics/daily", get(management::analytics_daily))
        .route(
            "/api/analytics/projects",
            get(management::analytics_projects),
        )
        // Per-person usage. Org-wide form is owner/admin only; `?team_id=` narrows to one
        // project and is open to that project's lead — see `analytics_members`.
        .route("/api/analytics/members", get(management::analytics_members))
        // A member's own attributed spend — every request made with a key issued to them.
        .route("/api/me/usage", get(management::my_usage))
        .route(
            "/api/me/onboarding-complete",
            post(management::complete_onboarding),
        )
        .route("/api/requests", get(management::list_requests))
        .route("/api/requests/{id}", get(management::get_request))
        .route(
            "/api/savings/report.csv",
            get(management::savings_report_csv),
        )
        // A customer's own audit trail. `/api/admin/audit` existed but is gated by
        // `is_admin` (platform staff), so no customer could ever reach it — the
        // compliance whitepaper's "audit log export (JSONL, SIEM-friendly)" described a
        // capability nothing in the router actually provided. Found in the enterprise
        // readiness audit.
        .route("/api/audit-log.jsonl", get(management::audit_log_export))
        .route("/api/audit-log", get(management::list_audit_log))
        .route("/api/billing/plan", get(management::billing_plan))
        .route("/api/billing/credits", get(management::list_credits))
        .route("/api/billing/referral", post(management::claim_referral))
        .route("/api/billing/checkout", post(management::create_checkout))
        // Stripe calls this directly — no session cookie, no API key. Authenticated by
        // Stripe-Signature alone, verified inside the handler itself; see its own doc
        // comment for why that is exactly as strong an authenticator as this endpoint needs.
        .route("/api/billing/webhook", post(management::stripe_webhook))
        .route("/api/usage/anomalies", get(management::spend_anomalies))
        .route("/api/usage/chargeback", get(management::chargeback_report))
        .route("/api/usage/chargeback.csv", get(management::chargeback_csv));

    // SCIM 2.0 and SSO. Separate from `api` because SCIM authenticates with its own
    // bearer-token namespace (an identity provider has no session cookie) and speaks
    // `application/scim+json`, not our own error envelope.
    let enterprise_routes = Router::new()
        .route(
            "/scim/v2/ServiceProviderConfig",
            get(enterprise::scim_service_provider_config),
        )
        .route(
            "/scim/v2/Users",
            get(enterprise::scim_list_users).post(enterprise::scim_create_user),
        )
        .route("/scim/v2/Users/{id}", get(enterprise::scim_get_user))
        .route("/scim/v2/Users/{id}", patch(enterprise::scim_patch_user))
        .route("/scim/v2/Users/{id}", put(enterprise::scim_patch_user))
        .route("/scim/v2/Users/{id}", delete(enterprise::scim_delete_user))
        // Registered at /api/auth/sso/..., matching what sso_start itself constructs as
        // the OAuth redirect_uri and what sso_connections' own doc comment always claimed.
        // Previously registered at /api/sso/start — a path nothing else in the codebase
        // referenced — so the route existed but not at the URL any client or identity
        // provider would actually reach. Compounding the callback route's total absence
        // (see sso_callback's doc comment): together, no SSO login could ever complete.
        // Found in the enterprise readiness audit.
        .route("/api/auth/sso/start", get(enterprise::sso_start))
        .route("/api/auth/sso/callback", get(enterprise::sso_callback))
        .route(
            "/api/auth/sso/connections",
            get(enterprise::sso_connections),
        )
        // Self-service SSO configuration. sso_connections (above) was always read-only —
        // there was no way, API or UI, for a customer or Aegis staff to actually create
        // the row that endpoint reads, only a direct database write. See
        // upsert_sso_connection's own doc comment.
        .route(
            "/api/auth/sso/connection",
            put(enterprise::upsert_sso_connection).delete(enterprise::disable_sso_connection),
        );

    let admin_routes = Router::new()
        .route("/api/admin/metrics", get(admin::system_metrics))
        .route("/api/admin/routing", get(admin::routing_intelligence))
        .route("/api/admin/pricing", get(admin::pricing_table))
        .route("/api/admin/pricing/reload", post(admin::reload_pricing))
        .route(
            "/api/admin/pricing/openrouter/refresh",
            post(admin::refresh_openrouter_reference),
        )
        .route("/api/admin/audit", get(admin::audit_log))
        .route(
            "/api/admin/orgs",
            get(admin::list_orgs).post(admin::create_org),
        )
        .route(
            "/api/admin/orgs/{id}",
            get(admin::org_detail).patch(admin::update_org),
        )
        .route(
            "/api/admin/providers/{provider}/reset",
            post(admin::reset_circuit),
        );

    let deadline = state.config.request_deadline;

    Router::new()
        .merge(public)
        .merge(gateway)
        .merge(api)
        .merge(enterprise_routes)
        .merge(admin_routes)
        .layer(axum::middleware::from_fn(move |request, next| {
            security_headers_layer(request, next, requires_tls)
        }))
        // An outer deadline on every request.
        //
        // Without one, the worst case is unbounded in a way that is easy to miss: each
        // fallback-chain entry can spend up to `provider_timeout` (120s for a reasoning
        // model) per try, times three tries, times however many entries the chain has. A
        // client can therefore wait minutes to be told the request failed. This bounds it
        // at one number an operator can reason about and tune, and it is deliberately the
        // outermost timing layer so it covers auth, routing, and metering too — not just
        // the provider call.
        //
        // 504 rather than 500: the caller needs to know this was a timeout, because that
        // is the difference between "retry" and "do not retry".
        //
        // What it does not bound is a stream's body. `TimeoutLayer` races the handler's
        // response future, and for a stream that future resolves as soon as a fallback
        // candidate has opened and the headers go out; hyper polls the body afterwards,
        // outside the race. So this deadline covers opening a stream, fallback chain and
        // first-chunk gate included, and nothing after it. A stream's body is bounded by
        // AEGIS_STREAM_IDLE_TIMEOUT_SECS and AEGIS_STREAM_MAX_SECS instead (see
        // `providers::stream_timeouts`, audit A-016). Both halves are pinned by the
        // `a016_*` tests in `routes::openai_compat`.
        .layer(TimeoutLayer::with_status_code(
            axum::http::StatusCode::REQUEST_TIMEOUT,
            deadline,
        ))
        .layer(axum::middleware::from_fn(move |request, next| {
            map_timeout_to_504(request, next, deadline.as_secs())
        }))
        // Part 9 item 7: a hard body cap, applied before any parsing.
        .layer(RequestBodyLimitLayer::new(max_body))
        // Correlation. `x-aegis-request-id` is echoed if the caller sent one and minted
        // otherwise, then attached to the tracing span that wraps the whole request — so
        // every log line a request produces carries the id a customer can quote, which was
        // the thing that made incident diagnosis effectively impossible before.
        .layer(axum::middleware::from_fn(correlation_layer))
        .layer(TraceLayer::new_for_http())
        // The dashboard is served from a different origin, and credentials must be
        // allowed for the session cookie to travel.
        .layer(cors_layer(
            &state.config.app_url,
            state.config.environment.requires_real_secrets(),
        ))
        .with_state(state)
}

/// Header carrying the correlation id, on the way in and on the way out.
pub const REQUEST_ID_HEADER: &str = "x-aegis-request-id";

/// Attach a correlation id to the request, the tracing span, and the response.
///
/// A caller's own id is honoured when it looks sane, so a trace can be followed across a
/// customer's system and ours. Anything longer than 128 characters or containing something
/// other than ASCII alphanumerics, dashes, and underscores is replaced rather than trusted:
/// this value lands in log lines and response headers, and neither is a place to put
/// unvalidated caller input.
async fn correlation_layer(
    mut request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let inbound = request
        .headers()
        .get(REQUEST_ID_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|v| {
            !v.is_empty()
                && v.len() <= 128
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        .map(|v| v.to_string());

    let request_id = inbound.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

    // Available to handlers through the extensions, so a handler that mints its own
    // pipeline id can tie the two together.
    request
        .extensions_mut()
        .insert(RequestId(request_id.clone()));

    let method = request.method().clone();
    let path = request.uri().path().to_string();
    let span = tracing::info_span!(
        "http",
        request_id = %request_id,
        method = %method,
        path = %path,
    );

    let mut response = {
        use tracing::Instrument;
        next.run(request).instrument(span).await
    };

    // A handler that minted its own pipeline id has already put it on the response, and
    // that is the id its usage record is stored under. Overwriting it handed customers an
    // id the request log does not know: live QA could not match a single response to its
    // stored record (LQ-018).
    if !response.headers().contains_key(REQUEST_ID_HEADER) {
        if let Ok(value) = axum::http::HeaderValue::from_str(&request_id) {
            response.headers_mut().insert(
                axum::http::HeaderName::from_static(REQUEST_ID_HEADER),
                value,
            );
        }
    }
    response
}

/// The correlation id for the request currently being served.
#[derive(Debug, Clone)]
pub struct RequestId(pub String);

/// Turn `tower_http`'s timeout, which surfaces as a bare 408, into a 504 with a body.
///
/// A gateway that times out waiting on an upstream is a 504 by definition, and a client
/// deciding whether to retry needs the distinction from a 408 (which blames the caller).
async fn map_timeout_to_504(
    request: axum::extract::Request,
    next: axum::middleware::Next,
    deadline_secs: u64,
) -> axum::response::Response {
    let path = request.uri().path().to_string();
    let response = next.run(request).await;
    if response.status() != axum::http::StatusCode::REQUEST_TIMEOUT {
        return response;
    }
    tracing::warn!(path = %path, "request exceeded the gateway deadline");
    crate::error::AegisError::ProviderTimeout(deadline_secs).into_response()
}

/// Apply security headers to every response.
async fn security_headers_layer(
    request: axum::extract::Request,
    next: axum::middleware::Next,
    requires_tls: bool,
) -> axum::response::Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in security_headers::headers(requires_tls) {
        headers.insert(name, value);
    }
    response
}

/// CORS for the dashboard origin.
///
/// A specific origin rather than a wildcard: `Access-Control-Allow-Credentials` and `*`
/// are mutually exclusive, and the session cookie needs credentials.
///
/// # Why this is not `mirror_request`
///
/// This layer used to mirror the caller's own `Origin` back whenever `app_url` mentioned
/// localhost, and *also* whenever `AEGIS_APP_URL` failed to parse — logging a warning and
/// carrying on. Mirroring combined with `allow_credentials(true)` tells every origin on
/// the internet that it may make credentialed requests and read the response: any page a
/// signed-in user visits could have read that org's keys, usage, and budgets with their
/// session cookie attached. The parse-failure branch made it worse by failing *open*, so a
/// typo in one production environment variable silently removed the boundary.
///
/// Now the allowed set is always explicit. A real deployment — self-hosted included —
/// permits exactly the configured dashboard origin. Development additionally permits
/// loopback and private-LAN origins on any port — which is what makes `getApiUrl()`'s LAN
/// mode work — but never an arbitrary internet origin, and never as a consequence of
/// misconfiguration.
///
/// `strict` tracks `Environment::requires_real_secrets`, not `requires_tls` — whether
/// this deployment has TLS termination has no bearing on which origins should be allowed
/// to make credentialed requests. A self-hosted instance with no TLS still needs this
/// locked down exactly as tightly as one with it.
fn cors_layer(app_url: &str, strict: bool) -> CorsLayer {
    let configured = app_url.parse::<axum::http::HeaderValue>().ok();
    if configured.is_none() {
        // Not fatal here — `Config::validate` already refuses to start a real deployment
        // with an unparseable app_url, so reaching this outside development is not
        // possible. In development it means the dev allowlist below is the only thing
        // granting access, which is the safe direction to fail.
        tracing::warn!(
            app_url,
            "AEGIS_APP_URL is not a valid origin header; it will not be granted CORS access"
        );
    }

    let origin_config = tower_http::cors::AllowOrigin::predicate(
        move |origin: &axum::http::HeaderValue, _parts: &axum::http::request::Parts| {
            if configured.as_ref().is_some_and(|allowed| allowed == origin) {
                return true;
            }
            !strict && is_local_origin(origin)
        },
    );

    CorsLayer::new()
        .allow_origin(origin_config)
        .allow_credentials(true)
        .allow_headers([
            axum::http::header::AUTHORIZATION,
            axum::http::header::CONTENT_TYPE,
            axum::http::HeaderName::from_static("x-aegis-routing-hint"),
            axum::http::HeaderName::from_static("x-aegis-org"),
            axum::http::HeaderName::from_static("x-api-key"),
        ])
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::PATCH,
            axum::http::Method::DELETE,
            axum::http::Method::OPTIONS,
        ])
}

/// Whether an `Origin` header points at this machine or the local network.
///
/// Used only outside production, to let a developer reach the gateway from
/// `http://localhost:3000`, from `http://127.0.0.1:3000`, or from the LAN address a phone
/// or a second machine on the same network would use. Deliberately parsed rather than
/// substring-matched: `https://localhost.evil.com` contains "localhost" and must not pass,
/// which a `contains()` check would have allowed.
fn is_local_origin(origin: &axum::http::HeaderValue) -> bool {
    let Ok(text) = origin.to_str() else {
        return false;
    };
    let Ok(url) = url::Url::parse(text) else {
        return false;
    };
    match url.host() {
        Some(url::Host::Domain(host)) => host == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn origin(value: &str) -> HeaderValue {
        HeaderValue::from_str(value).expect("test origin must be a valid header value")
    }

    #[tokio::test]
    async fn lq018_a_handlers_own_request_id_reaches_the_client() {
        use axum::{body::Body, http::Request, routing::get};
        use tower::ServiceExt;

        let app = axum::Router::new()
            .route(
                "/pipeline",
                get(|| async { ([(REQUEST_ID_HEADER, "stored-usage-id")], "ok") }),
            )
            .route("/plain", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(correlation_layer));

        let response = app
            .clone()
            .oneshot(Request::get("/pipeline").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(
            response.headers()[REQUEST_ID_HEADER],
            "stored-usage-id",
            "the id the usage record is stored under must be the one the client sees"
        );

        let response = app
            .oneshot(Request::get("/plain").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let minted = response.headers()[REQUEST_ID_HEADER].to_str().unwrap();
        assert!(
            uuid::Uuid::parse_str(minted).is_ok(),
            "other routes still get one"
        );
    }

    // -----------------------------------------------------------------------
    // CORS origin classification.
    //
    // These exist because the previous implementation mirrored the caller's own
    // `Origin` back while also setting `Access-Control-Allow-Credentials: true`,
    // which authorises every site on the internet to make credentialed requests
    // and read the response. The tests below are the boundary.
    // -----------------------------------------------------------------------

    #[test]
    fn loopback_and_lan_origins_are_recognised_as_local() {
        // The developer cases that must keep working, including the LAN address a
        // second device on the same network uses to reach a dev gateway.
        for value in [
            "http://localhost:3000",
            "http://localhost",
            "https://localhost:8443",
            "http://127.0.0.1:3000",
            "http://192.168.1.108:3000",
            "http://10.0.0.5:3000",
            "http://172.16.4.2:3000",
            "http://[::1]:3000",
        ] {
            assert!(
                is_local_origin(&origin(value)),
                "{value} should be treated as local"
            );
        }
    }

    #[test]
    fn a_hostname_merely_containing_localhost_is_not_local() {
        // The exact attack the old `app_url.contains("localhost")` check allowed
        // through: an attacker-controlled domain that contains the magic substring.
        for value in [
            "https://localhost.evil.com",
            "https://notlocalhost",
            "https://evil.com/?x=localhost",
            "https://127.0.0.1.evil.com",
        ] {
            assert!(
                !is_local_origin(&origin(value)),
                "{value} must NOT be treated as local"
            );
        }
    }

    #[test]
    fn public_origins_are_never_local() {
        for value in [
            "https://example.com",
            "https://8.8.8.8",
            "http://203.0.113.10:3000",
        ] {
            assert!(
                !is_local_origin(&origin(value)),
                "{value} must NOT be treated as local"
            );
        }
    }

    #[test]
    fn a_malformed_origin_is_not_local() {
        // A value that is a legal header but not a legal URL must fail closed.
        assert!(!is_local_origin(&origin("not-a-url")));
        assert!(!is_local_origin(&origin("null")));
    }

    // -----------------------------------------------------------------------
    // Configuration refuses to start production with an origin it cannot honour.
    // -----------------------------------------------------------------------

    #[test]
    fn production_refuses_an_unparseable_app_url() {
        // The fail-open path that used to exist: an invalid AEGIS_APP_URL logged a
        // warning and then mirrored every origin. Now it cannot start at all.
        let mut config = crate::config::Config::for_tests();
        config.environment = crate::config::Environment::Prod;
        config.database_url = Some("postgres://x/y".into());
        config.redis_url = Some("redis://x".into());
        config.base_url = "https://api.aegis.dev".into();
        config.app_url = "not a valid header\nvalue".into();

        let error = config
            .validate_for_tests()
            .expect_err("an unparseable app_url must refuse to start in production");
        assert!(
            format!("{error}").contains("AEGIS_APP_URL"),
            "the error must name the variable at fault: {error}"
        );
    }

    #[test]
    fn production_accepts_a_valid_app_url() {
        let mut config = crate::config::Config::for_tests();
        config.environment = crate::config::Environment::Prod;
        config.database_url = Some("postgres://x/y".into());
        config.redis_url = Some("redis://x".into());
        config.base_url = "https://api.aegis.dev".into();
        config.app_url = "https://app.aegis.dev".into();

        assert!(config.validate_for_tests().is_ok());
    }

    #[tokio::test]
    async fn router_constructs_without_route_collisions() {
        let state = AppState::for_tests();
        let _ = build_router(state);
    }
}
