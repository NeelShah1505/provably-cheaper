//! `POST /v1/feedback`: an explicit rating of one answer, fed to routing v2's feedback book.
//!
//! Explicit feedback is the one signal that sees every kind of failure — a plausible but
//! wrong answer passes every output check and is often not re-asked — so the feedback book
//! weighs it at full sensitivity (`FeedbackBook::record_explicit`). It learns an ability
//! offset per (organisation, model, task), so the rating is attributed to the model that
//! served the request and the task v2 routed it as, both read from the request's own usage
//! record.
//!
//! The lookup is scoped to the caller's organisation: a request id from another
//! organisation is indistinguishable from one that does not exist (404). Each request can
//! be rated once: an explicit rating moves the rating organisation's own estimate only
//! (`FeedbackBook::record_explicit`), and repeated ratings of one answer must not be able
//! to move even that. The deployment-wide estimate is fed by the one signal no tenant can
//! manufacture, an output check that ran (`FeedbackBook::record_check`); every tenant's own
//! estimate is shrunk toward it (track R review rounds 1, 4 and 5).

use crate::engine::routing::TaskType;
use crate::error::{AegisError, Result};
use crate::middleware::{auth, rate_limit};
use crate::AppState;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use std::time::Duration;
use uuid::Uuid;

/// How long a rated request stays rated: longer than any usage record is likely to be
/// rated after the fact.
const RATED_TTL: Duration = Duration::from_secs(90 * 24 * 3600);

#[derive(Debug, Deserialize)]
pub struct FeedbackRequest {
    pub request_id: Uuid,
    pub rating: String,
}

/// `POST /v1/feedback` with `{"request_id": "<uuid>", "rating": "up" | "down"}`.
pub async fn submit(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    match handle(&state, &headers, body).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn handle(
    state: &AppState,
    headers: &HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response> {
    let auth = auth::authenticate_management(state, headers).await?;
    let limit = rate_limit::check(state.store.as_ref(), &auth, &state.config).await?;
    if !limit.allowed {
        state.metrics.record_rate_limited(limit.scope);
        return Err(limit.into_error());
    }
    let feedback: FeedbackRequest = serde_json::from_slice(&body)
        .map_err(|e| AegisError::BadRequest(format!("invalid request body: {e}")))?;
    let negative = match feedback.rating.trim().to_ascii_lowercase().as_str() {
        "up" => false,
        "down" => true,
        other => {
            return Err(AegisError::BadRequest(format!(
                "rating must be \"up\" or \"down\" (got \"{other}\")"
            )))
        }
    };

    // The primary, not the analytics replica: a request rated right after it was answered
    // must be found even when the replica lags.
    let row = crate::db::repo::find_request(state.db()?, auth.org_id, feedback.request_id)
        .await?
        .ok_or_else(|| AegisError::NotFound("request not found".into()))?;

    let decision = row.decision.as_ref();
    let task = decision
        .and_then(|d| d.get("task"))
        .and_then(|t| t.as_str())
        .and_then(TaskType::parse);
    let scored = decision
        .and_then(|d| d.get("scored"))
        .and_then(|s| s.as_bool())
        .unwrap_or(false);
    let p_accept = decision
        .and_then(|d| d.pointer("/served/p_accept"))
        .and_then(|p| p.as_f64());
    let (Some(task), true, Some(p_accept)) = (task, scored, p_accept) else {
        // A legacy-routed request, a cache hit, or an exact model the planner could not
        // score: there is no prediction to correct, so the rating is acknowledged only.
        return Ok(respond(&row.served_model, None, feedback.rating, false, Some(
            "this request was not routed by routing v2, so the rating cannot be attributed to a task",
        )));
    };

    let rated_key = format!(
        "aegis:feedback:rated:{}:{}",
        auth.org_id, feedback.request_id
    );
    let ratings = state.store.incr_by(&rated_key, 1, Some(RATED_TTL)).await?;
    if ratings > 1 {
        return Ok(respond(
            &row.served_model,
            Some(task),
            feedback.rating,
            false,
            Some("this request has already been rated"),
        ));
    }

    state.routing_v2.feedback.record_explicit(
        &auth.org_id.to_string(),
        &row.served_model,
        task,
        p_accept,
        negative,
    );
    tracing::info!(
        org_id = %auth.org_id,
        request_id = %feedback.request_id,
        model = %row.served_model,
        task = task.as_str(),
        negative,
        "explicit routing feedback recorded"
    );
    Ok(respond(
        &row.served_model,
        Some(task),
        feedback.rating,
        true,
        None,
    ))
}

fn respond(
    model: &str,
    task: Option<TaskType>,
    rating: String,
    recorded: bool,
    reason: Option<&str>,
) -> Response {
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "recorded": recorded,
            "model": model,
            "task": task.map(|t| t.as_str()),
            "rating": rating.trim().to_ascii_lowercase(),
            "reason": reason,
        })),
    )
        .into_response()
}
