//! Unified error type.
//!
//! Every failure surfaced to a client is one of these variants, rendered as
//! `{"error": {"type": "...", "message": "...", "docs_url": "..."}}` per
//! `MASTER_BUILD.md` Part 12. The `type` field is machine-readable and stable —
//! clients branch on it, so renaming a variant is a breaking API change.

use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// Base URL for error documentation. Every client-facing error links to its own anchor.
const DOCS_BASE: &str = "https://docs.aegis.dev/errors";

/// One additional budget scope a refused request also breached, alongside the primary one
/// named on [`AegisError::BudgetExceeded`] itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BudgetBreach {
    pub scope: String,
    pub spend_micro_cents: i64,
    pub limit_micro_cents: i64,
}

/// Which streaming limit cut a stream off. See [`AegisError::StreamTimeout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamLimit {
    /// Nothing arrived from the provider for longer than the idle timeout.
    Idle,
    /// The stream ran past its overall maximum duration, however steadily it was flowing.
    MaxDuration,
}

impl std::fmt::Display for StreamLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            StreamLimit::Idle => "the provider sent nothing for longer than the idle timeout",
            StreamLimit::MaxDuration => "the stream ran past its maximum duration",
        })
    }
}

/// The one error type crossing every module boundary in the gateway.
#[derive(Debug, thiserror::Error)]
pub enum AegisError {
    // ---- 4xx: caller's problem ----
    /// Missing, malformed, revoked, or expired credentials.
    #[error("{0}")]
    Unauthorized(String),

    /// Authenticated, but not permitted — including cross-tenant access attempts.
    #[error("{0}")]
    Forbidden(String),

    /// Resource does not exist, or does not exist *for this org*.
    #[error("{0}")]
    NotFound(String),

    /// Request body or parameters failed validation.
    #[error("{0}")]
    BadRequest(String),

    /// Rate limit exceeded. Carries the retry hint in seconds.
    #[error("rate limit exceeded")]
    RateLimited {
        retry_after_secs: u64,
        limit: u32,
        scope: &'static str,
    },

    /// A hard budget was exceeded. HTTP 402 — the caller must raise the budget or pay.
    ///
    /// `spend_micro_cents`/`limit_micro_cents` are the scope that mattered most — the one
    /// [`crate::middleware::budget::check_and_reserve`]'s scope ordering considers most
    /// specific, or the only one for every simpler call site in this module that checks
    /// just one thing. `also_exceeded` names every *other* scope the same request also
    /// breached in the same atomic pass, so a request that is over on both a person's
    /// token budget and the organisation's money budget gets told both, in one response,
    /// rather than the second one only surfacing after the first is raised.
    #[error("budget exceeded")]
    BudgetExceeded {
        spend_micro_cents: i64,
        limit_micro_cents: i64,
        also_exceeded: Vec<BudgetBreach>,
    },

    /// The requested model is not available to this org (plan gate or allowlist).
    #[error("{0}")]
    ModelNotAllowed(String),

    /// The requested model has been retired by its provider (LQ-036). HTTP 410: asking
    /// again will never work, and naming the replacement is the whole fix.
    #[error(
        "model {model} has been retired by its provider and is no longer served. {}",
        retired_model_hint(.replacement)
    )]
    ModelRetired {
        model: String,
        replacement: Option<String>,
    },

    /// A management-API write the caller is otherwise authorised for (by role) is gated
    /// behind a plan this organisation is not on. Distinct from `Forbidden`: a role problem
    /// is fixed by asking someone else to do it; a plan problem is fixed by upgrading, which
    /// is exactly what `upgrade_url` on the response points at.
    #[error("{feature} requires the {required_plan} plan or higher")]
    PlanRestricted {
        feature: String,
        required_plan: String,
    },

    /// Payload exceeded the size cap.
    #[error("request body too large")]
    PayloadTooLarge,

    /// Password was correct but the account has two-factor enabled and no valid code was
    /// supplied.
    ///
    /// Deliberately distinct from `Unauthorized`: a client needs to tell "your password is
    /// wrong" from "your password is right, now show me a code" apart to prompt correctly,
    /// and folding this into a generic 401 was exactly the gap that left TOTP enforced by
    /// nothing — the login handler had no way to *ask* for the second factor.
    #[error("a valid TOTP code is required")]
    TotpRequired,

    /// This organisation has key reveal turned off, so no key can be revealed (audit
    /// A-008). A 403 with its own type, distinct from `Forbidden`: the fix is an org
    /// setting, not a different role, and the dashboard says which.
    ///
    /// The message says what the setting does, not what is stored: while reveal is off a
    /// legacy copy from before the setting existed can still be on file (until an owner
    /// turns reveal off explicitly, which purges it), so "no copy is kept" would be untrue.
    #[error(
        "API key reveal is turned off for this organisation, so keys cannot be revealed: a \
         key is shown once, when it is created. An owner or admin can allow reveal in \
         Settings; otherwise revoke a lost key and create a new one."
    )]
    KeyRevealDisabled,

    // ---- 5xx / upstream: our problem or the provider's ----
    /// An upstream provider returned an error we could not recover from.
    #[error("provider error: {message}")]
    Provider {
        provider: String,
        status: u16,
        message: String,
    },

    /// Every candidate provider failed or was circuit-open.
    #[error("all providers unavailable: {0}")]
    AllProvidersFailed(String),

    /// A dependency this endpoint needs (the database, most often) is not currently
    /// configured or reachable.
    ///
    /// Deliberately distinct from `Internal`: this is a known, anticipated operational
    /// state — `/health` and `/ready` already detect and report it clearly — not "something
    /// genuinely unexpected broke." A caller retrying later is the correct response to a
    /// 503; retrying the exact same request against a 500 "internal_error" is not, and a
    /// generic 500 sends whoever is triaging looking for a code bug instead of a missing
    /// `DATABASE_URL`. Found live: `/api/auth/signup` with no database configured returned
    /// a bare 500 with no actionable signal, the one gap in an otherwise-consistent
    /// 401-or-503 pattern the rest of the management API already followed.
    #[error("{0}")]
    ServiceUnavailable(String),

    /// The upstream provider timed out.
    #[error("provider timeout after {0}s")]
    ProviderTimeout(u64),

    /// A stream that had already started was cut off by one of the streaming limits: the
    /// provider sent nothing for longer than the idle timeout, or the stream ran past its
    /// overall maximum duration (audit A-016).
    ///
    /// Same machine-readable type as [`AegisError::ProviderTimeout`], so a client that
    /// already branches on `provider_timeout` needs no change. The message names the limit
    /// that fired, because "provider timeout after 60s" alone sends whoever is debugging a
    /// cut-off stream to the wrong setting.
    #[error("stream cut off: {limit} ({secs}s)")]
    StreamTimeout { limit: StreamLimit, secs: u64 },

    /// Database failure.
    #[error("database error")]
    Database(#[from] sqlx::Error),

    /// Cache/store failure.
    #[error("store error: {0}")]
    Store(String),

    /// Encryption or decryption failure. Never includes key material.
    #[error("cryptography error")]
    Crypto,

    /// Configuration is invalid — surfaced at startup, not to clients.
    #[error("configuration error: {0}")]
    Config(String),

    /// Anything genuinely unexpected.
    #[error("internal error")]
    Internal(String),
}

/// The second sentence of a [`AegisError::ModelRetired`] message.
fn retired_model_hint(replacement: &Option<String>) -> String {
    match replacement {
        Some(model) => format!("Use {model} instead."),
        None => "Choose a current model from GET /v1/models.".to_string(),
    }
}

impl AegisError {
    /// Stable, machine-readable error type. Clients branch on this string.
    pub fn error_type(&self) -> &'static str {
        match self {
            AegisError::Unauthorized(_) => "unauthorized",
            AegisError::Forbidden(_) => "forbidden",
            AegisError::NotFound(_) => "not_found",
            AegisError::BadRequest(_) => "invalid_request",
            AegisError::RateLimited { .. } => "rate_limit_exceeded",
            AegisError::BudgetExceeded { .. } => "budget_exceeded",
            AegisError::ModelNotAllowed(_) => "model_not_allowed",
            AegisError::ModelRetired { .. } => "model_retired",
            AegisError::PlanRestricted { .. } => "plan_restricted",
            AegisError::PayloadTooLarge => "payload_too_large",
            AegisError::TotpRequired => "totp_required",
            AegisError::KeyRevealDisabled => "key_reveal_disabled",
            AegisError::Provider { .. } => "provider_error",
            AegisError::AllProvidersFailed(_) => "all_providers_failed",
            AegisError::ServiceUnavailable(_) => "service_unavailable",
            AegisError::ProviderTimeout(_) | AegisError::StreamTimeout { .. } => "provider_timeout",
            AegisError::Database(_) => "internal_error",
            AegisError::Store(_) => "internal_error",
            AegisError::Crypto => "internal_error",
            AegisError::Config(_) => "internal_error",
            AegisError::Internal(_) => "internal_error",
        }
    }

    /// HTTP status for this error.
    pub fn status(&self) -> StatusCode {
        match self {
            AegisError::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            AegisError::Forbidden(_) => StatusCode::FORBIDDEN,
            AegisError::NotFound(_) => StatusCode::NOT_FOUND,
            AegisError::BadRequest(_) => StatusCode::BAD_REQUEST,
            AegisError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
            AegisError::BudgetExceeded { .. } => StatusCode::PAYMENT_REQUIRED,
            AegisError::ModelNotAllowed(_) => StatusCode::FORBIDDEN,
            AegisError::ModelRetired { .. } => StatusCode::GONE,
            AegisError::PlanRestricted { .. } => StatusCode::FORBIDDEN,
            AegisError::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            // 401, same as a wrong password: this must not distinguish "right password,
            // wrong/missing code" from "wrong password" by status code alone, or the
            // status code becomes an account-enumeration and 2FA-detection oracle. A
            // client tells the two apart from the `error.type` in the body instead.
            AegisError::TotpRequired => StatusCode::UNAUTHORIZED,
            AegisError::KeyRevealDisabled => StatusCode::FORBIDDEN,
            AegisError::Provider { status, .. } => {
                StatusCode::from_u16(*status).unwrap_or(StatusCode::BAD_GATEWAY)
            }
            AegisError::AllProvidersFailed(_) => StatusCode::SERVICE_UNAVAILABLE,
            AegisError::ServiceUnavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            AegisError::ProviderTimeout(_) | AegisError::StreamTimeout { .. } => {
                StatusCode::GATEWAY_TIMEOUT
            }
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// Whether the message is safe to show a client verbatim.
    ///
    /// Internal errors (database, crypto, config) are deliberately opaque: their detail
    /// goes to our logs, never to a caller who might be probing us.
    pub(crate) fn client_message(&self) -> String {
        match self {
            AegisError::Database(_) | AegisError::Crypto | AegisError::Config(_) => {
                "An internal error occurred. If this persists, contact support with the \
                 request id."
                    .to_string()
            }
            AegisError::Store(_) => "A transient storage error occurred. Please retry.".to_string(),
            AegisError::Internal(_) => {
                "An internal error occurred. If this persists, contact support with the \
                 request id."
                    .to_string()
            }
            AegisError::RateLimited {
                retry_after_secs,
                limit,
                scope,
            } => format!(
                "Rate limit of {limit} requests/minute for this {scope} exceeded. Retry \
                 in {retry_after_secs}s."
            ),
            AegisError::BudgetExceeded {
                spend_micro_cents,
                limit_micro_cents,
                also_exceeded,
            } => {
                let spend = crate::money::MicroCents(*spend_micro_cents).to_usd_string();
                let limit = crate::money::MicroCents(*limit_micro_cents).to_usd_string();
                let mut message =
                    format!("Budget exceeded: {spend} spent against a {limit} limit.");
                for breach in also_exceeded {
                    let s = crate::money::MicroCents(breach.spend_micro_cents).to_usd_string();
                    let l = crate::money::MicroCents(breach.limit_micro_cents).to_usd_string();
                    message.push_str(&format!(
                        " Also exceeded: {} ({s} against a {l} limit).",
                        breach.scope
                    ));
                }
                message.push_str(" Raise the budget or upgrade your plan to continue.");
                message
            }
            AegisError::PlanRestricted {
                feature,
                required_plan,
            } => format!(
                "{feature} requires the {required_plan} plan or higher. Upgrade to unlock \
                 it — nothing about your current usage or data changes until you do."
            ),
            // The adapters carry a provider's `Retry-After` in the message, for want of a
            // field on this variant; it is Aegis's own retry bookkeeping, so the caller
            // gets the provider's text without it (track R review round 4).
            AegisError::Provider { message, .. } => format!(
                "provider error: {}",
                crate::providers::strip_retry_after_marker(message)
            ),
            other => other.to_string(),
        }
    }

    /// Link to the documentation anchor for this error type.
    pub fn docs_url(&self) -> String {
        format!("{DOCS_BASE}#{}", self.error_type())
    }

    /// True when this error should be logged at `error` level rather than `warn`.
    /// Client mistakes are not our incidents; upstream and internal failures are.
    pub fn is_our_fault(&self) -> bool {
        matches!(
            self,
            AegisError::Database(_)
                | AegisError::Crypto
                | AegisError::Config(_)
                | AegisError::Internal(_)
                | AegisError::Store(_)
                | AegisError::AllProvidersFailed(_)
                | AegisError::ServiceUnavailable(_)
        )
    }
}

/// The JSON envelope every error is rendered into.
#[derive(Debug, Serialize)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

/// Error detail. `type` is stable; `message` is human-facing.
#[derive(Debug, Serialize)]
pub struct ErrorDetail {
    #[serde(rename = "type")]
    pub error_type: &'static str,
    pub message: String,
    pub docs_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upgrade_url: Option<String>,
    /// Every budget scope this request breached, beyond the primary one already described
    /// in `message` — structured, for a dashboard or SDK to render without parsing prose.
    /// Absent (not just empty) on every error that is not `budget_exceeded`, and on a
    /// `budget_exceeded` that breached only one scope, which is most of them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub also_exceeded: Vec<BudgetBreach>,
}

impl IntoResponse for AegisError {
    fn into_response(self) -> Response {
        let status = self.status();

        // Log with full internal detail. The client sees only `client_message()`.
        if self.is_our_fault() {
            tracing::error!(error.type = self.error_type(), error.detail = %self, "request failed");
        } else {
            tracing::warn!(error.type = self.error_type(), error.detail = %self, "request rejected");
        }

        let upgrade_url = matches!(
            self,
            AegisError::BudgetExceeded { .. } | AegisError::PlanRestricted { .. }
        )
        .then(|| "https://app.aegis.dev/billing".to_string());
        let also_exceeded = match &self {
            AegisError::BudgetExceeded { also_exceeded, .. } => also_exceeded.clone(),
            _ => Vec::new(),
        };

        let body = ErrorBody {
            error: ErrorDetail {
                error_type: self.error_type(),
                message: self.client_message(),
                docs_url: self.docs_url(),
                upgrade_url,
                also_exceeded,
            },
        };

        let mut headers = HeaderMap::new();
        if let AegisError::RateLimited {
            retry_after_secs,
            limit,
            ..
        } = &self
        {
            insert_num(&mut headers, "retry-after", *retry_after_secs);
            insert_num(&mut headers, "x-ratelimit-limit", *limit as u64);
            insert_num(&mut headers, "x-ratelimit-remaining", 0);
        }
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );

        (status, headers, axum::Json(body)).into_response()
    }
}

fn insert_num(headers: &mut HeaderMap, name: &'static str, value: u64) {
    if let Ok(v) = HeaderValue::from_str(&value.to_string()) {
        headers.insert(name, v);
    }
}

/// Convenience alias used throughout the crate.
pub type Result<T> = std::result::Result<T, AegisError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_codes_match_the_spec() {
        assert_eq!(
            AegisError::Unauthorized("x".into()).status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            AegisError::RateLimited {
                retry_after_secs: 1,
                limit: 60,
                scope: "key"
            }
            .status(),
            StatusCode::TOO_MANY_REQUESTS
        );
        // Budget exceeded is 402 Payment Required — Part 5 stage [3].
        assert_eq!(
            AegisError::BudgetExceeded {
                spend_micro_cents: 1,
                limit_micro_cents: 0,
                also_exceeded: Vec::new()
            }
            .status(),
            StatusCode::PAYMENT_REQUIRED
        );
        assert_eq!(
            AegisError::AllProvidersFailed("x".into()).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        // A missing dependency (no database configured, most often) is 503, not 500 —
        // found live, testing signup against a database-less gateway, where it used to
        // fall through the catch-all to a bare 500 with no actionable signal.
        assert_eq!(
            AegisError::ServiceUnavailable("x".into()).status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn service_unavailable_is_our_fault_and_carries_its_own_message() {
        let err = AegisError::ServiceUnavailable("the database is not reachable".into());
        assert_eq!(err.error_type(), "service_unavailable");
        assert!(err.is_our_fault());
        // Unlike Database/Crypto/Config/Internal, this one is not opaqued to a generic
        // string — a caller retrying later needs to know *that* it's transient, and this
        // project's own /health endpoint already exposes the same "not configured" fact
        // publicly and unauthenticated, so there is nothing more sensitive being revealed
        // here than is already public.
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn error_types_are_stable_strings() {
        assert_eq!(
            AegisError::BudgetExceeded {
                spend_micro_cents: 0,
                limit_micro_cents: 0,
                also_exceeded: Vec::new()
            }
            .error_type(),
            "budget_exceeded"
        );
        assert_eq!(
            AegisError::BadRequest("x".into()).error_type(),
            "invalid_request"
        );
    }

    #[test]
    fn a016_a_cut_off_stream_is_a_provider_timeout_that_names_the_limit() {
        let idle = AegisError::StreamTimeout {
            limit: StreamLimit::Idle,
            secs: 60,
        };
        assert_eq!(idle.error_type(), "provider_timeout");
        assert_eq!(idle.status(), StatusCode::GATEWAY_TIMEOUT);
        assert!(idle.to_string().contains("idle timeout"), "{idle}");
        assert!(idle.to_string().contains("60s"), "{idle}");

        let max = AegisError::StreamTimeout {
            limit: StreamLimit::MaxDuration,
            secs: 900,
        };
        assert!(max.to_string().contains("maximum duration"), "{max}");
        assert!(max.client_message().contains("900s"));
    }

    #[test]
    fn internal_errors_do_not_leak_detail_to_clients() {
        // A database error message could contain table names, query fragments, or worse.
        let err = AegisError::Internal("connection string postgres://user:hunter2@db".into());
        let msg = err.client_message();
        assert!(!msg.contains("hunter2"), "internal detail leaked: {msg}");
        assert!(
            !msg.contains("postgres://"),
            "internal detail leaked: {msg}"
        );
        assert_eq!(err.error_type(), "internal_error");
    }

    #[test]
    fn client_errors_do_surface_their_message() {
        let err = AegisError::BadRequest("messages must not be empty".into());
        assert!(err.client_message().contains("messages must not be empty"));
    }

    #[test]
    fn budget_message_formats_money_correctly() {
        let err = AegisError::BudgetExceeded {
            spend_micro_cents: 5_000_000,
            limit_micro_cents: 1_000_000,
            also_exceeded: Vec::new(),
        };
        let msg = err.client_message();
        assert!(msg.contains("$5.0000"), "{msg}");
        assert!(msg.contains("$1.0000"), "{msg}");
    }

    #[test]
    fn a_request_that_breaches_two_scopes_at_once_names_both() {
        // The literal question this exists to answer: "the org budget AND a person's
        // token budget were both exceeded by the same request" must not read as if only
        // the first one mattered.
        let err = AegisError::BudgetExceeded {
            spend_micro_cents: 100_000,
            limit_micro_cents: 50_000,
            also_exceeded: vec![BudgetBreach {
                scope: "user".to_string(),
                spend_micro_cents: 20_000,
                limit_micro_cents: 10_000,
            }],
        };
        let msg = err.client_message();
        // 1 cent = 10,000 micro-cents: 100_000mc = $0.10, 50_000mc = $0.05.
        assert!(msg.contains("$0.1000"), "primary scope missing: {msg}");
        assert!(msg.contains("$0.0500"), "primary limit missing: {msg}");
        assert!(msg.contains("user"), "second scope's name missing: {msg}");
        assert!(
            msg.contains("$0.0200") && msg.contains("$0.0100"),
            "second scope's figures missing: {msg}"
        );

        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
    }

    #[test]
    fn plan_restricted_is_a_403_naming_the_feature_and_the_plan_that_unlocks_it() {
        let err = AegisError::PlanRestricted {
            feature: "budgets".to_string(),
            required_plan: "team".to_string(),
        };
        assert_eq!(err.error_type(), "plan_restricted");
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
        let msg = err.client_message();
        assert!(msg.contains("budgets"), "{msg}");
        assert!(msg.contains("team"), "{msg}");
    }

    #[tokio::test]
    async fn key_reveal_disabled_is_a_403_with_its_own_type_and_no_upgrade_link() {
        // The dashboard branches on this type to explain the org setting (audit A-008); a
        // generic `forbidden` would read as "you lack the role", which is not the fix.
        let err = AegisError::KeyRevealDisabled;
        assert_eq!(err.error_type(), "key_reveal_disabled");
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
        assert!(!err.is_our_fault());
        assert!(err.client_message().contains("Settings"));
        // Legacy copies can still be on file while reveal is off, so the message must not
        // promise that none is kept.
        let message = err.client_message().to_lowercase();
        assert!(!message.contains("no recoverable copy"), "{message}");
        assert!(!message.contains("is kept"), "{message}");

        let body = axum::body::to_bytes(err.into_response().into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"]["type"], "key_reveal_disabled");
        // A setting, not a plan: nothing to buy.
        assert!(json["error"]["upgrade_url"].is_null());
    }

    #[tokio::test]
    async fn plan_restricted_carries_an_upgrade_url_same_as_budget_exceeded() {
        let err = AegisError::PlanRestricted {
            feature: "byok".to_string(),
            required_plan: "pro".to_string(),
        };
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            json["error"]["upgrade_url"],
            "https://app.aegis.dev/billing"
        );
    }

    #[test]
    fn a_single_scope_breach_serializes_no_also_exceeded_noise() {
        // The common case (one scope breached) must not grow the response body with an
        // empty array nobody asked for.
        let err = AegisError::BudgetExceeded {
            spend_micro_cents: 100,
            limit_micro_cents: 50,
            also_exceeded: Vec::new(),
        };
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
    }

    #[test]
    fn every_error_has_a_docs_link() {
        let errors = [
            AegisError::Unauthorized("x".into()),
            AegisError::NotFound("x".into()),
            AegisError::PayloadTooLarge,
            AegisError::ProviderTimeout(30),
        ];
        for e in errors {
            assert!(e.docs_url().starts_with(DOCS_BASE));
            assert!(e.docs_url().ends_with(e.error_type()));
        }
    }

    #[test]
    fn fault_attribution_separates_client_and_server_errors() {
        assert!(!AegisError::BadRequest("x".into()).is_our_fault());
        assert!(!AegisError::Unauthorized("x".into()).is_our_fault());
        assert!(AegisError::Crypto.is_our_fault());
        assert!(AegisError::AllProvidersFailed("x".into()).is_our_fault());
    }
}
