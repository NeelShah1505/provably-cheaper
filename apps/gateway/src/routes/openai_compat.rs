//! The OpenAI-compatible gateway — `MASTER_BUILD.md` Part 5, stages [1] through [12].
//!
//! This is the product. Everything else exists to make this function correct and fast.
//!
//! # Structure
//!
//! [`execute`] runs the pipeline and returns a [`PipelineOutcome`]; the axum handlers
//! ([`chat_completions`]) are thin wrappers that translate HTTP in and out. The split is
//! deliberate — the pipeline is where every rule about cost, quality, and metering lives,
//! and it can be driven end to end from a test with no HTTP server, no network, and no
//! provider account.
//!
//! # Latency budget
//!
//! Auth 0.05 + rate limit 0.1 + budget 0.1 + parse 0.5 + cache 0.1 + routing 0.5 +
//! emit 0.1 ≈ 1.45ms worst case, against a P99 target of 1ms. Every stage is measured,
//! and the total is reported on the response as `X-Aegis-Latency` — Part 13 item 4 says
//! we display our own overhead and never game it, so the number on the header is the same
//! one on the usage record.

use crate::cache::durable::DurableCache;
use crate::cache::exact::ExactCache;
use crate::cache::fingerprint;
use crate::cache::semantic::{self, SemanticCache};
use crate::engine::classifier::Classifier;
use crate::engine::compressor::{self, CompressorConfig};
use crate::engine::fallback::{self, FallbackChain};
use crate::engine::policy::RoutingPolicy;
use crate::engine::router::{Router, RoutingDecision, RoutingInputs};
use crate::enterprise::residency;
use crate::error::{AegisError, Result};
use crate::metering::savings::SavingsBreakdown;
use crate::metering::usage::{self, UsageEvent};
use crate::middleware::auth::{self, AuthContext};
use crate::middleware::{budget, rate_limit};
use crate::money::MicroCents;

use crate::providers::{Credential, Provider, StreamTimeouts};
use crate::types::{
    CacheOutcome, Complexity, NormalizedRequest, NormalizedResponse, RoutingHint, RoutingReason,
    TokenUsage,
};
use crate::AppState;
use axum::body::Body;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures::StreamExt;

use std::time::{Duration, Instant};
use uuid::Uuid;

/// Everything the pipeline produced for one request.
#[derive(Debug, Clone)]
pub struct PipelineOutcome {
    pub request_id: Uuid,
    pub response: NormalizedResponse,
    pub served_model: String,
    pub requested_model: String,
    pub provider: String,
    pub savings: SavingsBreakdown,
    /// `savings.gross_savings`, decomposed into what routing, compression, and caching each
    /// explain. See [`crate::metering::savings::SavingsComponents`].
    pub savings_components: crate::metering::savings::SavingsComponents,
    pub input_cost_mc: i64,
    pub output_cost_mc: i64,
    pub cache: CacheOutcome,
    pub routing_reason: RoutingReason,
    pub complexity_score: Option<f32>,
    pub tokens: TokenUsage,
    pub gateway_overhead_ms: f64,
    pub total_latency_ms: u32,
    pub tokens_saved_by_compression: u64,
    /// Per-technique compression counts, for `usage_records.techniques_fired`. Was only
    /// ever visible live (this response's headers, `/api/compression/preview`) — nothing
    /// wrote it onto the record, so "how much did whitespace-collapse save us last month"
    /// had no query that could answer it. `None` when compression did not run or changed
    /// nothing, matching the column's own `NULL` convention.
    pub techniques_fired: Option<serde_json::Value>,
    /// Volatile spans (timestamps, UUIDs, request ids, nonces) found in the system prompt
    /// that would invalidate the provider's own prefix cache on every turn. Detect-only —
    /// see [`crate::engine::cache_bust`]. Zero on a cache hit: no provider was called this
    /// turn, so there is nothing to attribute a prefix-cache cost to.
    pub cache_bust_hits: usize,
    /// Plain-language reasons this request was routed the way it was.
    ///
    /// Returned on `x-aegis-routing-explanation`. `routing_reason` is a six-value enum,
    /// which tells a customer that their request was downgraded "for complexity" and
    /// nothing about why — the question they actually ask support.
    pub explanation: Vec<String>,
    /// What routing v2 adds to the outcome: the strategy, its decision record, and the
    /// escalated / degraded flags. Default (all empty) on the legacy path.
    pub annotations: RoutingAnnotations,
}

/// Routing v2's additions to a [`PipelineOutcome`].
#[derive(Debug, Clone, Default)]
pub struct RoutingAnnotations {
    /// `x-aegis-routing-strategy`: `v2`, `legacy`, `shadow`, or the A/B arm.
    pub strategy: Option<String>,
    /// The structured decision record persisted with the usage record (plan, attempts,
    /// check results, compression, strategy). See `pipeline_v2::decision_record`.
    pub decision: Option<serde_json::Value>,
    /// An output check rejected an answer and a stronger model answered instead.
    pub escalated: bool,
    /// Served below the routing bar: the plan was degraded, or an outage fallback below
    /// the bar answered. Surfaced as `x-aegis-degraded` — never silent.
    pub degraded: bool,
    /// Compression's saving at the served model's input rate, in micro-cents. An estimate
    /// (chars/4 tokens), reported on its own header and never part of `gross_savings` or
    /// the savings-share fee (audit A-020).
    pub compression_estimate_mc: i64,
    /// Temporary DPDP/policy outbound inspection payload, populated only when
    /// `AEGIS_DEBUG_INSPECT_PROMPT=true` and the caller sends `X-Aegis-Inspect: live`.
    pub inspect: Option<serde_json::Value>,
}

/// Temporary testing mode requested via `X-Aegis-Inspect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InspectMode {
    None,
    DryRun,
    Live,
}

impl InspectMode {
    pub(crate) fn from_headers(headers: &HeaderMap, enabled: bool) -> Self {
        if !enabled {
            return Self::None;
        }
        let Some(raw) = headers.get("x-aegis-inspect").and_then(|v| v.to_str().ok()) else {
            return Self::None;
        };
        match raw.trim().to_ascii_lowercase().as_str() {
            "dry-run" | "dry_run" | "dryrun" => Self::DryRun,
            "live" => Self::Live,
            _ => Self::None,
        }
    }
}

/// Build the structured inspection report for `POST /api/v1/inspect` and
/// `X-Aegis-Inspect: dry-run|live`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_inspect_json(
    mode: &str,
    provider_called: bool,
    cache_status: Option<&str>,
    requested_model: &str,
    routed_model: &str,
    provider: &str,
    routing_strategy: &str,
    routing_mode: &str,
    routing_reason: &str,
    routing_explanation: &[String],
    policy_summary: serde_json::Value,
    compression_summary: serde_json::Value,
    request: &NormalizedRequest,
) -> serde_json::Value {
    let mut outbound = serde_json::json!({
        "model": routed_model,
        "messages": request.messages,
        "max_tokens": request.max_tokens,
    });
    if !request.tools.is_empty() {
        if let Some(obj) = outbound.as_object_mut() {
            obj.insert("tools".to_string(), serde_json::json!(request.tools));
        }
    }
    let mut root = serde_json::json!({
        "mode": mode,
        "provider_called": provider_called,
        "requested_model": requested_model,
        "routed_model": routed_model,
        "provider": provider,
        "routing_strategy": routing_strategy,
        "routing_mode": routing_mode,
        "routing_reason": routing_reason,
        "routing_explanation": routing_explanation,
        "policy": policy_summary,
        "compression": compression_summary,
        "outbound_query": outbound,
    });
    if let Some(cache) = cache_status {
        if let Some(obj) = root.as_object_mut() {
            obj.insert("cache".to_string(), serde_json::json!(cache));
        }
    }
    root
}

pub(crate) fn policy_inspect_json(
    policy: Option<&RoutingPolicy>,
    redact_pii_applied: bool,
    redactions_count: usize,
    context: &crate::engine::policy::PolicyContext,
) -> serde_json::Value {
    let routing_action = policy
        .and_then(|p| p.evaluate_routing(context))
        .and_then(|a| a.routing_summary());
    serde_json::json!({
        "active_policy": policy.is_some_and(|p| !p.is_empty()),
        "redact_pii_applied": redact_pii_applied,
        "redactions_count": redactions_count,
        "routing_action": routing_action,
    })
}

pub(crate) fn policy_context_for(
    complexity: Option<Complexity>,
    model_requested: &str,
    auth: &AuthContext,
    hint: RoutingHint,
    request: &NormalizedRequest,
) -> crate::engine::policy::PolicyContext {
    crate::engine::policy::PolicyContext {
        complexity,
        model_requested: model_requested.to_string(),
        team: auth.team_name.clone(),
        user: auth.user_email.clone(),
        routing_mode: Some(RoutingHint::effective_mode_str(model_requested, hint).to_string()),
        requires_tools: request.requires_tools(),
        estimated_input_tokens: request.estimated_input_tokens(),
    }
}

pub(crate) fn inspect_routing_mode(
    requested_model: &str,
    hint: RoutingHint,
    planned_mode: Option<&str>,
    reason: RoutingReason,
    policy: Option<&RoutingPolicy>,
    policy_ctx: &crate::engine::policy::PolicyContext,
) -> &'static str {
    let policy_action = policy.and_then(|p| p.evaluate_routing(policy_ctx));
    if reason == RoutingReason::UserOverride
        || (reason == RoutingReason::Policy
            && policy_action.as_ref().is_some_and(|a| {
                a.is_passthrough() || a.routing_mode_hint() == Some(RoutingHint::Passthrough)
            }))
    {
        return "passthrough";
    }
    if let Some(mode) = planned_mode {
        match mode {
            "quality" => return "quality",
            "balanced" => return "balanced",
            "economy" => return "economy",
            "speed" => return "speed",
            _ => {}
        }
    }
    if reason == RoutingReason::Policy {
        if let Some(action_hint) = policy_action.and_then(|a| a.routing_mode_hint()) {
            return action_hint.as_str();
        }
    }
    RoutingHint::effective_mode_str(requested_model, hint)
}

/// One routing explanation line as a header-safe ASCII string.
///
/// Header values must be printable ASCII. The previous sanitiser replaced every other
/// character with a space, so "task domain: language — routing prefers ..." reached clients
/// as "language   routing" (live QA, 2026-10-25) and v2's "≥ 0.945 ± 0.15" would have read
/// as gaps. Common symbols are spelled out instead and runs of spaces collapsed.
pub(crate) fn header_safe(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '—' | '–' | '−' | '‐' => out.push('-'),
            '≥' => out.push_str(">="),
            '≤' => out.push_str("<="),
            '±' => out.push_str("+/-"),
            '→' => out.push_str("->"),
            '×' => out.push('x'),
            'ε' => out.push_str("eps"),
            'σ' => out.push_str("sigma"),
            '…' => out.push_str("..."),
            '‘' | '’' => out.push('\''),
            '“' | '”' => out.push('"'),
            c if c.is_ascii() && !c.is_ascii_control() => out.push(c),
            _ => out.push(' '),
        }
    }
    let mut collapsed = String::with_capacity(out.len());
    let mut previous_space = false;
    for c in out.chars() {
        if c == ' ' {
            if !previous_space {
                collapsed.push(c);
            }
            previous_space = true;
        } else {
            collapsed.push(c);
            previous_space = false;
        }
    }
    collapsed.trim().to_string()
}

/// Build the persisted compression breakdown, or `None` when nothing fired.
///
/// `None` rather than an empty object for a no-op: it matches the column's own `NULL`
/// convention (passthrough mode, a zero-retention org, or a request compression simply
/// found nothing to do to), so a query counting "requests where compression fired" can use
/// `IS NOT NULL` directly instead of also excluding an all-zero object.
pub(crate) fn techniques_fired_json(
    compression: &compressor::CompressionResult,
) -> Option<serde_json::Value> {
    if compression.is_noop() {
        return None;
    }
    Some(serde_json::json!({
        "duplicate_system_messages_removed": compression.duplicate_system_messages_removed,
        "whitespace_chars_removed": compression.whitespace_chars_removed,
        "messages_truncated": compression.messages_truncated,
        "json_blocks_minified": compression.json_blocks_minified,
        "duplicate_blocks_referenced": compression.duplicate_blocks_referenced,
        "stale_tool_results_trimmed": compression.stale_tool_results_trimmed,
        "ansi_escapes_removed": compression.ansi_escapes_removed,
        "terminal_logs_compacted": compression.terminal_logs_compacted,
        "tools_minified": compression.tools_minified,
    }))
}

impl PipelineOutcome {
    /// The `X-Aegis-*` headers describing what happened.
    ///
    /// Every one of these is a claim we are making to the customer about their money, so
    /// they are derived from the same values written to the usage record — never
    /// recomputed, never rounded differently.
    pub fn headers(&self) -> Vec<(HeaderName, HeaderValue)> {
        let mut headers = Vec::with_capacity(16);
        let mut push = |name: &'static str, value: String| {
            if let Ok(value) = HeaderValue::from_str(&value) {
                headers.push((HeaderName::from_static(name), value));
            }
        };

        push("x-aegis-model", self.served_model.clone());
        push("x-aegis-requested-model", self.requested_model.clone());
        push("x-aegis-cost", self.savings.actual_cost.to_usd_string());
        push(
            "x-aegis-baseline-cost",
            self.savings.baseline_cost.to_usd_string(),
        );
        push(
            "x-aegis-savings",
            self.savings.gross_savings.to_usd_string(),
        );
        if !self.savings.gross_savings.is_zero() {
            push(
                "x-aegis-savings-routing",
                self.savings_components.routing_savings.to_usd_string(),
            );
            push(
                "x-aegis-savings-compression",
                self.savings_components.compression_savings.to_usd_string(),
            );
            push(
                "x-aegis-savings-cache",
                self.savings_components.cache_savings.to_usd_string(),
            );
        }
        push("x-aegis-tokens-input", self.tokens.input_tokens.to_string());
        push(
            "x-aegis-tokens-output",
            self.tokens.output_tokens.to_string(),
        );
        if self.tokens.cached_input_tokens > 0 {
            push(
                "x-aegis-tokens-cached",
                self.tokens.cached_input_tokens.to_string(),
            );
        }
        push(
            "x-aegis-cost-input",
            MicroCents(self.input_cost_mc).to_usd_string(),
        );
        push(
            "x-aegis-cost-output",
            MicroCents(self.output_cost_mc).to_usd_string(),
        );
        push("x-aegis-cache", self.cache.as_str().to_string());
        push("x-aegis-routing", self.routing_reason.as_str().to_string());
        if self.tokens_saved_by_compression > 0 {
            push(
                "x-aegis-compression-before-tokens",
                (self.tokens.input_tokens + self.tokens_saved_by_compression).to_string(),
            );
            push(
                "x-aegis-compression-after-tokens",
                self.tokens.input_tokens.to_string(),
            );
            push(
                "x-aegis-compression-tokens-saved",
                self.tokens_saved_by_compression.to_string(),
            );
            let total_before = self.tokens.input_tokens + self.tokens_saved_by_compression;
            if total_before > 0 {
                let ratio = (self.tokens_saved_by_compression as f64 / total_before as f64) * 100.0;
                push("x-aegis-compression-ratio", format!("{ratio:.1}%"));
            }
        }
        if !self.explanation.is_empty() {
            // Header values must be printable ASCII on one line, so the reasons are joined
            // with a separator and made header-safe rather than producing a header the
            // client's HTTP library will reject outright.
            push(
                "x-aegis-routing-explanation",
                header_safe(&self.explanation.join("; ")),
            );
        }
        if let Some(strategy) = &self.annotations.strategy {
            push("x-aegis-routing-strategy", strategy.clone());
        }
        if self.annotations.escalated {
            push("x-aegis-escalated", "true".to_string());
        }
        if self.annotations.degraded {
            push("x-aegis-degraded", "true".to_string());
        }
        if self.annotations.compression_estimate_mc > 0 {
            push(
                "x-aegis-compression-savings-estimate",
                MicroCents(self.annotations.compression_estimate_mc).to_usd_string(),
            );
        }
        push(
            "x-aegis-latency",
            format!(
                "{}ms (overhead: {:.3}ms)",
                self.total_latency_ms, self.gateway_overhead_ms
            ),
        );
        if self.cache_bust_hits > 0 {
            push("x-aegis-cache-bust", self.cache_bust_hits.to_string());
        }
        push("x-aegis-request-id", self.request_id.to_string());
        headers
    }

    /// The usage event for this request.
    ///
    /// `region` is the serving instance's own region, passed in rather than read from a
    /// global: the usage writer may run elsewhere, and attributing spend to the writer's
    /// region rather than the server's would silently misreport every regional budget.
    pub fn usage_event(&self, auth: &AuthContext, status_code: u16, region: &str) -> UsageEvent {
        let mut event = UsageEvent::new(
            self.request_id,
            auth.org_id,
            auth.api_key_id,
            auth.team_id,
            self.requested_model.clone(),
            self.served_model.clone(),
            self.provider.clone(),
            self.tokens,
            self.savings,
            self.total_latency_ms,
            self.gateway_overhead_ms,
            self.cache,
            self.routing_reason,
            self.complexity_score,
            status_code,
        );
        event.input_cost_mc = self.input_cost_mc;
        event.output_cost_mc = self.output_cost_mc;
        event.tokens_saved_by_compression = self.tokens_saved_by_compression;
        event.techniques_fired = self.techniques_fired.clone();
        event.routing_savings_mc = self.savings_components.routing_savings.as_i64();
        event.compression_savings_mc = self.savings_components.compression_savings.as_i64();
        event.cache_savings_mc = self.savings_components.cache_savings.as_i64();
        event.cache_bust_hits = self.cache_bust_hits as u32;
        event.region = Some(region.to_string());
        event.explanation = self.explanation.clone();
        event.decision = self.annotations.decision.clone();
        // Who sent it, when the key names a person. Set here rather than passed into
        // `UsageEvent::new` because that constructor is already at fifteen positional
        // arguments and a sixteenth silently mis-ordered would be a billing bug nobody
        // would see.
        event.user_id = auth.user_id;
        event
    }
}

/// Measures how much latency Aegis itself added.
///
/// Provider time is explicitly excluded: it is not ours, and including it would flatter
/// the number we publish. The clock is paused for the upstream call and resumed after.
#[derive(Debug)]
pub(crate) struct OverheadClock {
    started: Instant,
    provider_time: std::time::Duration,
    provider_started: Option<Instant>,
}

impl OverheadClock {
    pub(crate) fn start() -> OverheadClock {
        OverheadClock {
            started: Instant::now(),
            provider_time: std::time::Duration::ZERO,
            provider_started: None,
        }
    }

    pub(crate) fn enter_provider(&mut self) {
        self.provider_started = Some(Instant::now());
    }

    pub(crate) fn exit_provider(&mut self) {
        if let Some(started) = self.provider_started.take() {
            self.provider_time += started.elapsed();
        }
    }

    /// Total wall time so far.
    pub(crate) fn total_ms(&self) -> u32 {
        self.started.elapsed().as_millis().min(u32::MAX as u128) as u32
    }

    /// Our own overhead: total minus time spent waiting on the provider.
    pub(crate) fn overhead_ms(&self) -> f64 {
        self.started
            .elapsed()
            .saturating_sub(self.provider_time)
            .as_secs_f64()
            * 1_000.0
    }
}

/// Past this many messages, a conversation is an agent loop, not a Q&A repeat: a
/// similar-looking question is almost certainly a follow-up whose correct answer depends
/// on the turns in between. The semantic tier skips such conversations entirely — lookup
/// *and* store. Bifrost ships the same guard as `conversation_history_threshold` with a
/// default of 3 (competitive analysis §3.10); this is that value, arrived at
/// independently.
pub(crate) const SEMANTIC_MAX_CONVERSATION_MESSAGES: usize = 3;

/// Derives a deterministic affinity key for a multi-turn conversation.
///
/// Hashes org_id, system prompt text, and the first user message.
/// Because these remain invariant across all turns of a conversation, all subsequent turns
/// will produce the exact same key and map to the pinned model in Redis.
pub(crate) fn conversation_affinity_key(
    org_id: Uuid,
    request: &NormalizedRequest,
) -> Option<String> {
    use sha2::{Digest, Sha256};
    let system = request.system_text();
    let first_user = request.first_user_message();
    if system.trim().is_empty() && first_user.as_deref().unwrap_or("").trim().is_empty() {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(org_id.as_bytes());
    hasher.update(b":");
    hasher.update(system.as_bytes());
    hasher.update(b":");
    if let Some(user_msg) = first_user {
        hasher.update(user_msg.as_bytes());
    }
    let hash = format!("{:x}", hasher.finalize());
    Some(format!("aegis:affinity:{org_id}:{hash}"))
}

/// The savings attribution for a request a provider served under `decision`.
///
/// A substitution the router made only because the named model could not be served as
/// asked — its provider's circuit open, or the organisation's credentials unable to reach
/// it ([`RoutingDecision::forced_substitution`]) — claims no savings and so carries no
/// fee: the cheaper like-for-like substitute is not a cost optimisation the caller chose
/// (integration review, release 2; ASSUMPTION, for the founder). Everything else is
/// attributed against the requested model as usual. Shared by `/v1/chat/completions`
/// (both shapes) and `/v1/messages` streaming, so the endpoints cannot drift apart.
pub(crate) fn savings_for_decision(
    decision: &RoutingDecision,
    used_fallback: bool,
    baseline_cost: MicroCents,
    actual_cost: MicroCents,
    savings_share_bp: u32,
) -> SavingsBreakdown {
    savings_for(
        decision.forced_substitution
            || fallback_answered_for_a_named_model(decision, used_fallback),
        baseline_cost,
        actual_cost,
        savings_share_bp,
    )
}

/// An alternate answered for a model the caller named by its own id: a substitution nobody
/// chose, whatever the decision's own flag says.
///
/// `RoutingReason::Passthrough` is set by exactly the three branches of
/// `engine::router::route` that keep the caller's own model (`passthrough_capped` among
/// them), and each sets `forced_substitution: false` because at decision time the named
/// model *was* what the request would be served by. When its provider then fails, the
/// chain's same-tier alternates serve the request — and `alternates_for` orders them by
/// price, so the alternate can cost less than the model the caller named and the savings
/// share was invoiced on a downgrade an upstream outage forced (track R review round 5,
/// LQ-004, A-020). The v2 pipeline applies the same rule through
/// `pipeline_v2::Route::claims_no_savings`.
pub(crate) fn fallback_answered_for_a_named_model(
    decision: &RoutingDecision,
    used_fallback: bool,
) -> bool {
    used_fallback && decision.reason == RoutingReason::Passthrough
}

/// The tokens the requested model would have been sent: what actually went out, plus what
/// compression removed before it did.
///
/// Pricing the baseline on these is what makes compression a saving rather than an invisible
/// one. Audit A-020 used to price the baseline on the delivered tokens, so a request that
/// compacted 161,705 prompt tokens to 74,317 reported a saving of zero: the customer paid
/// less, and the record said nothing had been saved. The reasoning was that the removed
/// tokens are counted by us rather than reported by a provider — but the baseline is a
/// counterfactual either way. It prices the *served* model's tokens at the *requested*
/// model's rate, and that model never ran, has its own tokeniser and would have written an
/// answer of its own length. "Routing is measured, compression is estimated" is a difference
/// of degree, and routing's figure was always both shown and invoiced (D-024, founder's
/// call, 2026-10-27).
///
/// Used by every path that computes a baseline — legacy, v2 and both streams — so the fee
/// cannot depend on which pipeline served the request, which it previously did.
pub(crate) fn baseline_tokens(tokens: &TokenUsage, tokens_saved: u64) -> TokenUsage {
    TokenUsage {
        input_tokens: tokens.input_tokens.saturating_add(tokens_saved),
        ..*tokens
    }
}

/// [`savings_for_decision`] for a caller that kept only the decision's flag (a stream's
/// metering closure).
pub(crate) fn savings_for(
    forced_substitution: bool,
    baseline_cost: MicroCents,
    actual_cost: MicroCents,
    savings_share_bp: u32,
) -> SavingsBreakdown {
    if forced_substitution {
        SavingsBreakdown::passthrough(actual_cost)
    } else {
        SavingsBreakdown::compute(baseline_cost, actual_cost, savings_share_bp)
    }
}

/// The longest `model` a request may name, in bytes. Real ids are far shorter (the
/// longest, Bedrock inference-profile ARNs, are about 100 characters); the cap exists
/// because the name is tenant-chosen and flows into process-wide state every tenant
/// shares — the unpriced-model report set and the routing metrics' `served_model` label —
/// and into log lines, so a 1 MB name per request grew all three without bound
/// (integration review, release 2).
pub(crate) const MAX_MODEL_NAME_BYTES: usize = 256;

/// Refuses a request whose `model` is longer than [`MAX_MODEL_NAME_BYTES`]. Shared by
/// `/v1/chat/completions` and `/v1/messages`, as [`clamp_max_tokens`] is.
pub(crate) fn check_model_name(model: &str) -> Result<()> {
    if model.len() > MAX_MODEL_NAME_BYTES {
        return Err(AegisError::BadRequest(format!(
            "model must be at most {MAX_MODEL_NAME_BYTES} bytes; got {}",
            model.len()
        )));
    }
    Ok(())
}

/// The token circuit breaker — stage [4b].
///
/// Clamps (never raises) a request's effective `max_tokens` to `ceiling`, unconditionally.
/// A request with no `max_tokens` at all is the more dangerous case, not the safer one: it
/// defers to whatever the provider's own default happens to be, which for some models is
/// very large and for reasoning models can include a substantial "thinking" allowance the
/// caller never asked for — this injects the ceiling rather than leaving it unset.
///
/// Returns whether the request was actually changed, so the caller can decide whether to
/// surface it in the response's explanation rather than clamping silently.
pub(crate) fn clamp_max_tokens(request: &mut NormalizedRequest, ceiling: u32) -> bool {
    match request.max_tokens {
        Some(requested) if requested <= ceiling => false,
        Some(_) | None => {
            request.max_tokens = Some(ceiling);
            true
        }
    }
}

/// Build the outcome for any cache hit — hot tier, durable tier, or semantic — and record
/// its savings metric.
///
/// The three tiers share this because a hit costs nothing regardless of which one served
/// it: the entire baseline becomes the saving, priced through `baseline_of` so a cached
/// response that itself used the *provider's* own prompt cache reports the saving the
/// customer actually avoided rather than an inflated full-rate figure.
#[allow(clippy::too_many_arguments)]
pub(crate) fn cache_hit_outcome(
    state: &AppState,
    request_id: Uuid,
    requested_model: String,
    response: NormalizedResponse,
    served_model: String,
    auth: &AuthContext,
    plan_ceiling: Option<crate::types::ModelTier>,
    outcome: CacheOutcome,
    explanation: String,
    clock: &OverheadClock,
) -> PipelineOutcome {
    let pricing = state.pricing();
    // The same baseline a miss would have used, through the same helper: `baseline_of`
    // priced the requested model directly, which is $0 for a virtual name, so every cache
    // hit on an `auto`/`balanced`/`economy` request reported no saving at all — the bulk
    // of the traffic the cache is sold on (audit A-038).
    let baseline = crate::routes::pipeline_v2::baseline(
        &pricing,
        &requested_model,
        plan_ceiling,
        auth,
        &response.usage,
    );
    let savings = SavingsBreakdown::cache_hit(baseline, auth.savings_share_bp);
    let savings_components =
        crate::metering::savings::SavingsComponents::cache_hit(savings.gross_savings);

    state.metrics.record_cache(outcome.as_str());
    state.metrics.record_savings(savings.gross_savings.as_i64());

    PipelineOutcome {
        request_id,
        tokens: response.usage,
        served_model,
        requested_model,
        provider: "cache".to_string(),
        response,
        savings,
        savings_components,
        input_cost_mc: 0,
        output_cost_mc: 0,
        cache: outcome,
        routing_reason: RoutingReason::Cache,
        complexity_score: None,
        gateway_overhead_ms: clock.overhead_ms(),
        total_latency_ms: clock.total_ms(),
        tokens_saved_by_compression: 0,
        techniques_fired: None,
        cache_bust_hits: 0,
        explanation: vec![explanation],
        annotations: RoutingAnnotations::default(),
    }
}

/// Meter a cache v2 hit and replay it as SSE, in whichever wire shape the caller speaks.
///
/// One function for both endpoints, deliberately: the legacy streaming lookups carry a
/// copy of this each and had already drifted apart (one forgot to refill Redis from a
/// durable hit). A free request is still a request — it is metered before a byte is sent
/// (Principle 2) — and it carries the same `X-Aegis-*` header set a non-streaming hit does.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn replay_cache_v2_hit(
    state: &AppState,
    auth: &AuthContext,
    request_id: Uuid,
    requested_model: &str,
    plan_ceiling: Option<crate::types::ModelTier>,
    hit: crate::cache::v2::engine::Hit,
    reservation: budget::Reservation,
    strategy: Option<String>,
    decision: Option<serde_json::Value>,
    // Whether the plan this request would have been served by was degraded or
    // force-substituted. A replay must report it too — see `execute`'s note.
    degraded: bool,
    anthropic_shape: bool,
    // LQ-034: whether the client asked for OpenAI's final usage chunk. A replayed stream
    // carries usage in the live path's shape, so a client counting tokens sees the same
    // thing whether the answer came from a provider or from the cache (commit 4e04e4e).
    client_wants_usage: bool,
) -> Response {
    let clock = OverheadClock::start();
    let mut outcome = cache_hit_outcome(
        state,
        request_id,
        requested_model.to_string(),
        hit.response.clone(),
        hit.served_model.clone(),
        auth,
        plan_ceiling,
        hit.outcome,
        hit.explanation,
        &clock,
    );
    outcome.annotations.strategy = strategy;
    outcome.annotations.decision = decision;
    outcome.annotations.degraded = degraded;

    let endpoint = if anthropic_shape {
        "/v1/messages"
    } else {
        "/v1/chat/completions"
    };
    let mut event = outcome.usage_event(auth, 200, &state.config.region);
    event.reserved_tokens = reservation.reserved_tokens();
    event.reserved_mc = reservation.commit();
    match usage::emit(state.store.as_ref(), &event).await {
        Ok(_) => state.metrics.record_usage_event(),
        Err(e) => tracing::error!(
            request_id = %request_id,
            org_id = %auth.org_id,
            error = %e,
            "usage event lost: streaming cache hit served, but could not be persisted"
        ),
    }
    state.metrics.record_request(endpoint, 200);
    state
        .metrics
        .record_overhead_ms(outcome.gateway_overhead_ms);
    state
        .metrics
        .record_latency_ms(outcome.total_latency_ms as f64);

    let sse_chunks = if anthropic_shape {
        crate::cache::streaming::StreamReplayer::to_anthropic_sse_chunks(
            &hit.response,
            &request_id,
            &hit.served_model,
        )
    } else {
        crate::cache::streaming::StreamReplayer::to_sse_chunks(
            &hit.response,
            &request_id,
            &hit.served_model,
            client_wants_usage,
        )
    };
    let sse_stream = async_stream::stream! {
        for chunk in sse_chunks {
            yield Ok::<_, std::convert::Infallible>(chunk);
        }
    };
    let mut http = (StatusCode::OK, Body::from_stream(sse_stream)).into_response();
    http.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    http.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    for (name, value) in outcome.headers() {
        http.headers_mut().insert(name, value);
    }
    http
}

/// Which exact tier served a hit. Callers use it to decide follow-up actions — a durable
/// promotion is pointless for an entry that is already durable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExactTier {
    /// In-process LRU (`cache::l1`). Sub-microsecond, per-replica.
    L1,
    /// Shared Redis (`cache::exact`). Cross-replica, ~0.1ms.
    Redis,
    /// Encrypted Postgres (`cache::durable`), reached only once both hot tiers missed.
    Durable,
}

impl ExactTier {
    /// The customer-facing explanation for a hit served from this tier.
    pub fn explanation(self) -> &'static str {
        match self {
            ExactTier::L1 => {
                "served from Aegis's in-process L1 cache — an identical request \
                 was answered moments ago on this gateway instance, so neither a provider \
                 nor even a Redis lookup was needed and this request cost nothing"
            }
            ExactTier::Redis => {
                "served from Aegis's exact-match cache — an identical request \
                 was answered within the cache window, so no provider was called and this \
                 request cost nothing"
            }
            ExactTier::Durable => {
                "served from Aegis's durable cache — this exact request has \
                 been asked more than once before, so it's kept encrypted past the usual \
                 cache window, and this request cost nothing"
            }
        }
    }
}

/// Look up a request across the exact tiers — L1 (in-process), L2 (Redis), L3 (durable
/// Postgres) — promoting any lower-tier hit upward so the next repeat is served higher
/// in the stack.
///
/// The single lookup site for both the streaming and non-streaming pipelines; until this
/// helper existed, the same three-tier sequence lived twice and had already drifted
/// (the streaming copy forgot to refill Redis from a durable hit).
pub(crate) async fn tiered_exact_lookup(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    request_fingerprint: &fingerprint::Fingerprint,
) -> Option<(crate::cache::exact::CachedResponse, ExactTier)> {
    if !fingerprint::cacheability(request, auth.zero_retention).is_cacheable() {
        return None;
    }

    if let Some(hit) = state
        .l1_cache
        .get(request_fingerprint, auth.org_id, auth.zero_retention)
    {
        return Some((hit, ExactTier::L1));
    }

    let cache = ExactCache::new(state.store.as_ref(), state.config.cache_ttl);
    if let Ok(Some(hit)) = cache
        .get_by_fingerprint(request_fingerprint, auth.org_id, auth.zero_retention)
        .await
    {
        state.l1_cache.put(
            request_fingerprint,
            auth.org_id,
            auth.zero_retention,
            &hit.response,
            &hit.served_model,
        );
        return Some((hit, ExactTier::Redis));
    }

    // Durable tier: Pro/Enterprise only (by effective plan, `Config::effective_plan`), and
    // only worth a database round trip once both hot tiers have missed — a hit here means
    // the hot TTL expired on a query the hot tier already proved repeats.
    if state.config.effective_plan(&auth.plan) != "free" && !auth.zero_retention {
        if let Some(pool) = state.db.as_ref() {
            let durable = DurableCache::new(
                pool,
                state.config.master_keys(),
                state.config.durable_cache_ttl_days,
            );
            if let Ok(Some(hit)) = durable
                .get(
                    request_fingerprint.as_str(),
                    auth.org_id,
                    auth.zero_retention,
                )
                .await
            {
                // Refill both hot tiers so the next repeat never pays this database
                // round trip again.
                state.l1_cache.put(
                    request_fingerprint,
                    auth.org_id,
                    auth.zero_retention,
                    &hit.response,
                    &hit.served_model,
                );
                let _ = cache
                    .put_by_fingerprint(
                        request_fingerprint,
                        auth.org_id,
                        auth.zero_retention,
                        &hit.response,
                        &hit.served_model,
                    )
                    .await;
                return Some((hit, ExactTier::Durable));
            }
        }
    }

    None
}

/// Store a response into the hot exact tiers (L1 in-process + L2 Redis), gated on the
/// cacheability rules the Redis tier also enforces internally — L1 has no request
/// context to check, so the gate lives here.
pub(crate) async fn tiered_exact_store(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    request_fingerprint: &fingerprint::Fingerprint,
    response: &NormalizedResponse,
    served_model: &str,
) {
    if !fingerprint::cacheability(request, auth.zero_retention).is_cacheable() {
        return;
    }
    state.l1_cache.put(
        request_fingerprint,
        auth.org_id,
        auth.zero_retention,
        response,
        served_model,
    );
    let cache = ExactCache::new(state.store.as_ref(), state.config.cache_ttl);
    let _ = cache
        .put_by_fingerprint(
            request_fingerprint,
            auth.org_id,
            auth.zero_retention,
            response,
            served_model,
        )
        .await;
}

/// What the legacy cache tiers found for one request.
pub(crate) enum CacheLookup {
    Hit(Box<PipelineOutcome>),
    Miss(CacheMiss),
}

/// A miss, and what storing the eventual answer needs from the lookup.
pub(crate) struct CacheMiss {
    pub fingerprint: fingerprint::Fingerprint,
    /// Shared with routing's prompt-cache affinity: both must partition conversations the
    /// same way.
    pub affinity_key: Option<String>,
    /// Paid for during the semantic lookup and reused to populate the semantic store, so a
    /// novel question costs one embedding call, not two.
    pub embedding: Option<Vec<f32>>,
    /// What the caller asked of the cache (LQ-022). Carried from the lookup to
    /// [`cache_store`] so `no-store` suppresses the write as well as the read: the two
    /// decisions are one request's, and splitting them is how `no-store` came to be
    /// honoured on the read and ignored on the write.
    pub control: crate::cache::v2::CacheControl,
}

/// The exact tiers (L1 → Redis → durable) and the semantic tier, on a request already
/// redacted (LQ-023). Extracted from [`execute_with_headroom`] unchanged so routing v2 can
/// run the same lookup in its own slot — after planning, before compression — until cache
/// v2 replaces it there.
pub(crate) async fn cache_lookup(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    request_id: Uuid,
    requested_model: &str,
    clock: &OverheadClock,
    cache_control: crate::cache::v2::CacheControl,
) -> CacheLookup {
    // ---- [5] Per-request cache control (LQ-022, brief stage-2 item 4) ---------------
    // `Cache-Control: no-store` / `no-cache` and `x-aegis-cache: bypass` were parsed by
    // both handlers and then honoured on the v2 arm only, so a caller who asked not to be
    // served from cache still was whenever the deployment was on `legacy` — the kill
    // switch — or on the legacy share of `shadow`/`ab:N`. The header is the caller's
    // instruction about their own data, so it cannot depend on which strategy an operator
    // has selected (track R review round 4).
    if cache_control.skip_lookup {
        state.metrics.record_cache("bypass");
        return CacheLookup::Miss(CacheMiss {
            fingerprint: fingerprint::compute(request, auth.org_id),
            affinity_key: conversation_affinity_key(auth.org_id, request),
            embedding: None,
            control: cache_control,
        });
    }

    // ---- [5a] Exact cache: tiered lookup (L1 in-process → L2 Redis → L3 durable) ----
    // Semantic caching (and the durable tier's promotion) is a Pro/Enterprise feature —
    // MASTER_BUILD.md lists it under the Pro plan, and free-tier traffic already runs on
    // Aegis's own pooled provider keys, so there is no revenue case for spending extra
    // storage and embedding calls to optimise it further. Judged on the effective plan,
    // like every plan gate (`Config::effective_plan`).
    let smart_caching_enabled = state.config.effective_plan(&auth.plan) != "free";
    let request_fingerprint = fingerprint::compute(request, auth.org_id);

    if let Some((hit, tier)) = tiered_exact_lookup(state, auth, request, &request_fingerprint).await
    {
        // An L1 or Redis hit proves this fingerprint has been asked at least twice within
        // the window — promote it to the durable tier so a repeat after the hot tiers'
        // TTLs still costs nothing. Best effort: a promotion failure must never turn a
        // free cache hit into a failed request. A durable hit needs no promotion.
        if smart_caching_enabled && tier != ExactTier::Durable {
            if let Some(pool) = state.db.as_ref() {
                let _ = DurableCache::new(
                    pool,
                    state.config.master_keys(),
                    state.config.durable_cache_ttl_days,
                )
                .promote(
                    request_fingerprint.as_str(),
                    auth.org_id,
                    auth.zero_retention,
                    &hit.response,
                    &hit.served_model,
                )
                .await;
            }
        }

        return CacheLookup::Hit(Box::new(cache_hit_outcome(
            state,
            request_id,
            requested_model.to_string(),
            hit.response,
            hit.served_model,
            auth,
            plan_tier_ceiling(state.config.effective_plan(&auth.plan)),
            CacheOutcome::Exact,
            tier.explanation().to_string(),
            clock,
        )));
    }

    // ---- [5b] Semantic cache -------------------------------------------------------
    // Only reached once both exact tiers have missed. Catches a *reworded* repeat of a
    // question already answered — "how do I enable X" finding "how do I turn on X" — which
    // no hash-based fingerprint ever can. The embedding is computed at most once per
    // request: reused below to populate the semantic store on a true miss, so a novel
    // question costs one embedding call, not two.
    //
    // Classified once, up front, rather than only inside the old `is_local()`-gated branch:
    // its `complexity` now feeds `semantic_lookup_worth_it` below, and its `domain` still
    // scopes the cache lookup exactly as before — one classification serving both, not two.
    //
    // Two more guards (competitive analysis §3.9/§3.10): the stored entry must match this
    // request's model and sampling params (`SemanticContext`), and conversations longer
    // than `SEMANTIC_MAX_CONVERSATION_MESSAGES` skip the tier entirely — in a long agent
    // conversation, a similar question is a follow-up, not a repeat.
    let semantic_classification = Classifier::new().classify(request);
    // Computed once here, reused at routing — the semantic tier's same-conversation
    // suppression and routing's KV-cache affinity must partition conversations the same way.
    let affinity_key = conversation_affinity_key(auth.org_id, request);
    let mut request_embedding: Option<Vec<f32>> = None;
    let cacheable_request = fingerprint::cacheability(request, auth.zero_retention).is_cacheable();
    let conversation_ok = request.messages.len() <= SEMANTIC_MAX_CONVERSATION_MESSAGES;
    // Tool traffic is not semantically cacheable: the answer turns on the tool results, and
    // an embedding of the question cannot see them (LQ-047, A-005,
    // `semantic::carries_tool_traffic`).
    let semantically_cacheable = !semantic::carries_tool_traffic(request);
    let worth_it = state.config.semantic_cache_evaluate_all
        || semantic_lookup_worth_it(
            state.embedder.is_local(),
            state.config.semantic_cache_allow_remote_embedding,
            semantic_classification.complexity,
        );

    if smart_caching_enabled
        && !auth.zero_retention
        && cacheable_request
        && conversation_ok
        && semantically_cacheable
        && worth_it
    {
        let text = semantic::embedding_text(request);
        // Embedded on this organisation's behalf: a remote embedder may only spend a
        // credential the organisation is entitled to (A-004).
        if let Some(embedding) = state.embedder.embed(auth.org_id, &text).await {
            let domain = semantic_classification.domain;
            let semantic_cache = SemanticCache::with_domain(
                state.semantic_store.as_ref(),
                state.config.semantic_similarity_threshold,
                domain,
            );
            let semantic_context = semantic::SemanticContext::of(
                request,
                affinity_key.clone(),
                state.embedder.model_id(),
            );
            match semantic_cache
                .get(
                    &embedding,
                    auth.org_id,
                    auth.zero_retention,
                    &semantic_context,
                    state.config.semantic_cache_ttl,
                )
                .await
            {
                Ok(Some(hit)) => {
                    tracing::debug!(
                        org_id = %auth.org_id,
                        similarity = hit.similarity,
                        "semantic cache hit"
                    );
                    // Now that we know these two different wordings mean the same thing,
                    // cache *this* wording's exact fingerprint too — the next repeat of this
                    // specific phrasing skips the embedding call entirely.
                    tiered_exact_store(
                        state,
                        auth,
                        request,
                        &request_fingerprint,
                        &hit.entry.response,
                        &hit.entry.served_model,
                    )
                    .await;

                    return CacheLookup::Hit(Box::new(cache_hit_outcome(
                        state,
                        request_id,
                        requested_model.to_string(),
                        hit.entry.response,
                        hit.entry.served_model,
                        auth,
                        plan_tier_ceiling(state.config.effective_plan(&auth.plan)),
                        CacheOutcome::Semantic,
                        format!(
                            "served from Aegis's semantic cache — a differently-worded version \
                             of this request was already answered ({:.0}% similar), so no \
                             provider was called and this request cost nothing",
                            hit.similarity * 100.0
                        ),
                        clock,
                    )));
                }
                Ok(None) => {
                    tracing::debug!(
                        org_id = %auth.org_id,
                        "semantic cache miss (no entry matched above similarity threshold)"
                    );
                    request_embedding = Some(embedding);
                }
                Err(e) => {
                    tracing::debug!(
                        org_id = %auth.org_id,
                        error = %e,
                        "semantic cache lookup failed"
                    );
                    request_embedding = Some(embedding);
                }
            }
        } else {
            tracing::debug!(
                org_id = %auth.org_id,
                "semantic cache lookup skipped: embedder produced no embedding (missing credential or offline)"
            );
        }
    } else {
        tracing::debug!(
            org_id = %auth.org_id,
            smart_caching_enabled,
            zero_retention = auth.zero_retention,
            cacheable_request,
            conversation_ok,
            semantically_cacheable,
            worth_it,
            "semantic cache lookup bypassed"
        );
    }

    state.metrics.record_cache(if auth.zero_retention {
        "skipped"
    } else {
        "miss"
    });

    CacheLookup::Miss(CacheMiss {
        fingerprint: request_fingerprint,
        affinity_key,
        embedding: request_embedding,
        control: cache_control,
    })
}

/// Store an answer into the hot exact tiers and, when the lookup paid for an embedding,
/// the semantic tier — the legacy store, shared with routing v2 until cache v2 replaces it.
pub(crate) async fn cache_store(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    miss: CacheMiss,
    response: &NormalizedResponse,
    served_model: &str,
) {
    // `Cache-Control: no-store` / `x-aegis-cache: bypass`: the caller asked for this
    // answer not to be retained, and that holds on either strategy (LQ-022, track R
    // review round 4).
    if miss.control.skip_store {
        return;
    }
    // Both tiers gated on the same cacheability rules the Redis tier enforces
    // internally: L1 has no request context to check itself, and the first cut of this
    // populate called it unconditionally — storing (and later replaying)
    // temperature-0.9 responses that the Redis tier's own gate correctly refuses.
    // Found in review; regression-tested below.
    tiered_exact_store(
        state,
        auth,
        request,
        &miss.fingerprint,
        response,
        served_model,
    )
    .await;

    // Only when we already paid for an embedding while checking for a semantic hit —
    // never a second embedding call for the same request. The entry is stamped with the
    // request's model/params/conversation so every future lookup's guard has something to
    // enforce against.
    if let Some(embedding) = miss.embedding {
        let semantic_cache = SemanticCache::new(
            state.semantic_store.as_ref(),
            state.config.semantic_similarity_threshold,
        );
        // The same embedder produced `embedding`, so this names its model and files the
        // entry in that model's collection (A-036).
        let semantic_context =
            semantic::SemanticContext::of(request, miss.affinity_key, state.embedder.model_id());
        let _ = semantic_cache
            .put(
                embedding,
                auth.org_id,
                auth.zero_retention,
                &semantic_context,
                response,
                served_model,
            )
            .await;
    }
}

/// Run the full pipeline for one request.
pub async fn execute(
    state: &AppState,
    auth: &AuthContext,
    request: NormalizedRequest,
    hint: RoutingHint,
) -> Result<PipelineOutcome> {
    execute_with_headroom(
        state,
        auth,
        request,
        hint,
        None,
        crate::cache::v2::CacheControl::default(),
    )
    .await
}

/// As [`execute`], told how much budget the organisation has left.
///
/// The headroom steers routing toward cheaper models as a hard cap approaches, so a
/// customer running low degrades gracefully instead of hitting a wall of 402s. Split from
/// `execute` rather than added to it so the many call sites that have no budget context —
/// tests, the embeddings path — stay unchanged.
pub async fn execute_with_headroom(
    state: &AppState,
    auth: &AuthContext,
    request: NormalizedRequest,
    hint: RoutingHint,
    budget_headroom_mc: Option<i64>,
    cache_control: crate::cache::v2::CacheControl,
) -> Result<PipelineOutcome> {
    execute_with_headroom_inspect(
        state,
        auth,
        request,
        hint,
        budget_headroom_mc,
        cache_control,
        false,
    )
    .await
}

pub(crate) async fn execute_with_headroom_inspect(
    state: &AppState,
    auth: &AuthContext,
    mut request: NormalizedRequest,
    hint: RoutingHint,
    budget_headroom_mc: Option<i64>,
    cache_control: crate::cache::v2::CacheControl,
    include_inspect: bool,
) -> Result<PipelineOutcome> {
    // AEGIS_ROUTING_STRATEGY: v2 (the default), the legacy pipeline below, legacy with a v2
    // shadow plan, or a deterministic per-conversation A/B split.
    let choice = crate::routes::pipeline_v2::choose_strategy(&state.config, auth.org_id, &request);
    if choice.serve_v2 {
        return crate::routes::pipeline_v2::execute_with_inspect(
            state,
            auth,
            request,
            hint,
            budget_headroom_mc,
            choice,
            cache_control,
            include_inspect,
        )
        .await;
    }

    let mut clock = OverheadClock::start();
    let request_id = Uuid::new_v4();
    let requested_model = request.model.clone();

    // ---- [4b] Token circuit breaker ------------------------------------------------
    // As early as possible — before the fingerprint is computed, so a clamped value is
    // what gets cached and hashed too, rather than letting an over-the-ceiling request
    // fragment the cache key space for no benefit.
    let token_limit_enforced = clamp_max_tokens(&mut request, state.config.max_tokens_per_request);
    if token_limit_enforced {
        tracing::info!(
            org_id = %auth.org_id,
            ceiling = state.config.max_tokens_per_request,
            "token circuit breaker: clamped max_tokens for this request"
        );
    }

    // ---- [3] Free-tier allowance -------------------------------------------------
    if !budget::check_free_tier_allowance(state.store.as_ref(), auth, &state.config).await? {
        return Err(AegisError::BudgetExceeded {
            spend_micro_cents: usage::current_spend(state.store.as_ref(), auth.org_id)
                .await
                .as_i64(),
            limit_micro_cents: 0,
            also_exceeded: Vec::new(),
        });
    }

    // ---- Regret Detection & Closed-loop Feedback --------------------------------
    if let Some(user_msg) = request.last_user_message() {
        let subject =
            crate::engine::regret::RegretSubject::of(auth.org_id, auth.user_id, auth.api_key_id);
        if let Some((band, penalized_model, penalized_cost)) = state
            .regret_detector
            .check_and_consume_regret_distributed(Some(state.store.as_ref()), &subject, &user_msg)
            .await
        {
            state.bandit.record(
                band,
                &penalized_model,
                false,
                MicroCents::ZERO,
                penalized_cost,
            );
            tracing::info!(
                org_id = %auth.org_id,
                penalized_model = %penalized_model,
                band = %band.as_str(),
                "regret detected: client re-prompted after model downgrade; penalized bandit arm"
            );
        }
    }

    // ---- [5] PII redaction, before any cache tier sees the request ------------------
    let (policy, redact_pii, mut redactions_count) =
        apply_pii_policy_counted(state, auth, &mut request, hint).await;

    // ---- [5a]/[5b] Exact and semantic cache ------------------------------------------
    let CacheMiss {
        fingerprint: request_fingerprint,
        affinity_key,
        embedding: request_embedding,
        control: _,
    } = match cache_lookup(
        state,
        auth,
        &request,
        request_id,
        &requested_model,
        &clock,
        cache_control,
    )
    .await
    {
        CacheLookup::Hit(outcome) => {
            let mut outcome = *outcome;
            outcome.annotations.strategy = Some(choice.header_value());
            if include_inspect && state.config.debug_inspect_prompt {
                let policy_ctx = policy_context_for(
                    outcome.complexity_score.map(Complexity::from_score),
                    &requested_model,
                    auth,
                    hint,
                    &request,
                );
                let routing_mode = inspect_routing_mode(
                    &requested_model,
                    hint,
                    None,
                    outcome.routing_reason,
                    policy.as_ref(),
                    &policy_ctx,
                );
                outcome.annotations.inspect = Some(build_inspect_json(
                    "live_cache_hit",
                    false,
                    Some(outcome.cache.as_str()),
                    &requested_model,
                    &outcome.served_model,
                    &outcome.provider,
                    &choice.header_value(),
                    routing_mode,
                    outcome.routing_reason.as_str(),
                    &outcome.explanation,
                    policy_inspect_json(policy.as_ref(), redact_pii, redactions_count, &policy_ctx),
                    serde_json::json!({
                        "action": "none",
                        "tokens_before": request.estimated_input_tokens(),
                        "tokens_after": request.estimated_input_tokens(),
                        "tokens_saved": 0,
                    }),
                    &request,
                ));
            }
            return Ok(outcome);
        }
        CacheLookup::Miss(miss) => miss,
    };

    // ---- [6b] Prefix cache-bust detection (technique #7, detect-only) -------------
    // Scanned on the system prompt as the customer actually sent it, before compression
    // touches anything — this is evidence about the customer's own prompt engineering, not
    // about what Aegis did to the request.
    let cache_bust_report = crate::engine::cache_bust::scan(&request.system_text());
    for hit in &cache_bust_report.hits {
        state.metrics.record_cache_bust(hit.kind);
    }

    // ---- [6c] Context compression ------------------------------------------------
    // Zero-retention organisations get their prompt delivered exactly as written.
    let compressor_config = if auth.zero_retention {
        CompressorConfig::disabled()
    } else {
        CompressorConfig::default()
    };
    let compression = compressor::compress(&mut request, &compressor_config);
    if redact_pii {
        redactions_count += crate::engine::pii::redact_request_pii(&mut request);
    }
    // ---- [6] Routing with Conversation Affinity ----------------------------------
    // `affinity_key` was already computed before the semantic lookup (its
    // same-conversation guard needs the same partition) and is reused here.
    let affinity_model = if let Some(ref key) = affinity_key {
        state.store.get(key).await.ok().flatten()
    } else {
        None
    };

    // Lift the free-tier model ceiling only when the org has BYOK credentials stored in
    // the database. Shared pooled keys (config-sourced) do NOT qualify — those are Aegis
    // platform keys and the ceiling still protects platform economics on the free plan.
    // The same load carries what the org's keys can reach (engine::reachability).
    let reach = load_org_reach(state, auth.org_id, &auth.plan).await;
    let configured_providers = reach.configured_providers.clone();
    let plan_ceiling = reach.plan_ceiling;
    let inputs = RoutingInputs {
        hint,
        policy: policy.as_ref(),
        team: auth.team_name.clone(),
        user: auth.user_email.clone(),
        allowed_models: auth.allowed_models.clone(),
        plan_tier_ceiling: plan_ceiling,
        budget_headroom_mc,
        // Outcome-informed selection. The bandit has recorded every routing result since
        // it was written and was never read back, which made "outcome-trained routing" a
        // description of intent rather than behaviour. It reorders candidates the router
        // has already accepted; it can never widen the set.
        bandit: Some(state.bandit.as_ref()),
        affinity_model: affinity_model.clone(),
        configured_providers: configured_providers.clone(),
        evidence: Some(&reach.evidence),
        pooled_keys: reach.on_pooled_keys(),
    };

    let router = Router::with_classifier(Classifier::new());
    let pricing = state.pricing();
    let decision = router.route(&request, &pricing, &state.health, &inputs)?;

    // Shadow mode: what v2 would have done, computed (never called) and recorded next to
    // what legacy does, so the two can be compared on live traffic before v2 serves it.
    let shadow = if choice.shadow() {
        crate::routes::pipeline_v2::shadow_plan(
            state,
            auth,
            &request,
            hint,
            budget_headroom_mc,
            policy.clone(),
            &decision.served_model,
        )
        .await
    } else {
        None
    };

    // ---- [7] Provider execution with fallback -------------------------------------
    let requested_provider = pricing
        .get(&requested_model)
        .or_else(|| pricing.anchor_model_for(&requested_model, plan_ceiling))
        .map(|m| m.provider.clone())
        .unwrap_or_else(|| decision.provider.clone());

    let chain = FallbackChain::build_scoped(
        &decision.served_model,
        &decision.provider,
        &chain_tail(state, &decision, &requested_model, &reach),
        &requested_provider,
        &alternates_for(
            state,
            &request,
            &decision,
            configured_providers.as_ref(),
            auth.allowed_models.as_ref(),
            Some(&reach.evidence),
        ),
        auth.allowed_models.as_deref(),
    );

    clock.enter_provider();
    let attempt = execute_with_fallback(state, auth, &request, &chain, &reach).await;
    clock.exit_provider();

    let (response, served_model, provider_id, used_fallback, first_failure) = attempt?;

    // ---- [8]/[9] Usage and cost ---------------------------------------------------
    let tokens = resolve_usage(&response, &request);

    // Maintain conversation affinity in Redis (30-minute sliding window) to preserve
    // upstream KV prompt cache discounts on subsequent turns.
    // Two-phase KV cache pinning lifecycle:
    // 1. Establish pin on Turn 1 if prompt meets cache threshold (>= 1024 tokens) or cache writes occurred.
    // 2. Refresh pin on Turn 2+ only if cached_input_tokens > 0 or cache_write_tokens > 0.
    // 3. Break on Complex: if a complex turn broke the pin, update the pin to the newly served model.
    if let Some(ref key) = affinity_key {
        let should_pin = tokens.cached_input_tokens > 0
            || tokens.cache_write_tokens > 0
            || tokens.total() >= 1024
            || affinity_model.as_deref() != Some(&served_model);
        if should_pin {
            let _ = state
                .store
                .set_ex(key, &served_model, std::time::Duration::from_secs(1800))
                .await;
        }
    }

    // Zero for a model the table cannot price, but logged rather than silent (PQ-006).
    let actual_cost = pricing.metered_cost(&served_model, &tokens);

    // The baseline is what the customer would have paid without Aegis, so it includes the
    // tokens compression removed (`baseline_tokens`, D-024).
    let uncompressed_tokens = baseline_tokens(&tokens, compression.tokens_saved());

    let baseline_cost = pricing
        .anchor_model_for_scoped(
            &requested_model,
            plan_ceiling,
            auth.allowed_models.as_deref(),
        )
        .and_then(|m| pricing.cost_of(&m.model_id, &uncompressed_tokens))
        .or_else(|| pricing.cost_of(&requested_model, &uncompressed_tokens))
        .unwrap_or_else(|| {
            // Model not found in the pricing table. Falling back to actual_cost
            // silently zeros out gross_savings (baseline == actual → saved $0.00),
            // which was the original bug: real savings were hidden. Falling back to
            // ZERO instead surfaces the gap in the dashboard so the missing model is
            // visible and gets added to the pricing table.
            tracing::warn!(
                requested = %requested_model,
                "requested model not found in pricing table; baseline set to zero — \
                 add this model to pricing.rs to show accurate savings"
            );
            MicroCents::ZERO
        });

    let savings = savings_for_decision(
        &decision,
        used_fallback,
        baseline_cost,
        actual_cost,
        auth.savings_share_bp,
    );
    state.metrics.record_savings(savings.gross_savings.as_i64());

    // A routing decision that cost more than the requested model is a bug in our
    // optimization, not a charge for the customer. Surface it loudly.
    if savings.is_overspend() {
        tracing::warn!(
            requested = %requested_model,
            served = %served_model,
            overspend = %savings.overspend_amount(),
            "routing decision cost more than the requested model"
        );
    }

    // ---- [5a]/[5b] Populate the hot exact tiers and the semantic tier ---------------
    cache_store(
        state,
        auth,
        &request,
        CacheMiss {
            fingerprint: request_fingerprint,
            affinity_key: affinity_key.clone(),
            embedding: request_embedding,
            control: cache_control,
        },
        &response,
        &served_model,
    )
    .await;

    // Track for potential regret if this request was downgraded
    if served_model != requested_model {
        if let Some(user_msg) = request.last_user_message() {
            let complexity_band = decision
                .complexity_score
                .map(Complexity::from_score)
                .unwrap_or(Complexity::Medium);
            state
                .regret_detector
                .record_downgrade_distributed(
                    Some(state.store.as_ref()),
                    &crate::engine::regret::RegretSubject::of(
                        auth.org_id,
                        auth.user_id,
                        auth.api_key_id,
                    ),
                    auth.zero_retention,
                    &user_msg,
                    &requested_model,
                    &served_model,
                    complexity_band,
                    actual_cost,
                )
                .await;
        }
    }

    // ---- [7] Record the outcome for the bandit ------------------------------------
    let classification = router.classify(&request);
    state.bandit.record(
        classification.complexity,
        &served_model,
        true,
        savings.gross_savings,
        actual_cost,
    );

    let routing_reason = if used_fallback {
        RoutingReason::Fallback
    } else {
        decision.reason
    };

    let mut explanation = decision.explanation.clone();
    if used_fallback {
        explanation.clear();
        explanation.push(match &first_failure {
            Some((failed, class)) => format!(
                "{failed} failed upstream ({class}); served by failover candidate {served_model} ({provider_id})"
            ),
            None => format!(
                "{} was unavailable (circuit open or no credential); served by failover candidate {served_model} ({provider_id})",
                decision.served_model
            ),
        });
    }
    let mut annotations = RoutingAnnotations {
        strategy: Some(choice.header_value()),
        ..RoutingAnnotations::default()
    };
    if include_inspect && state.config.debug_inspect_prompt {
        let policy_ctx = policy_context_for(
            Some(classification.complexity),
            &requested_model,
            auth,
            hint,
            &request,
        );
        let routing_mode = inspect_routing_mode(
            &requested_model,
            hint,
            None,
            routing_reason,
            policy.as_ref(),
            &policy_ctx,
        );
        annotations.inspect = Some(build_inspect_json(
            "live",
            true,
            Some(if cache_control.is_bypass() {
                "bypass"
            } else {
                "miss"
            }),
            &requested_model,
            &served_model,
            &provider_id,
            &choice.header_value(),
            routing_mode,
            routing_reason.as_str(),
            &explanation,
            policy_inspect_json(policy.as_ref(), redact_pii, redactions_count, &policy_ctx),
            serde_json::json!({
                "action": if compression.tokens_saved() > 0 { "compressed" } else { "none" },
                "tokens_before": compression.tokens_before,
                "tokens_after": compression.tokens_after,
                "tokens_saved": compression.tokens_saved(),
            }),
            &request,
        ));
    }
    if let Some(shadow) = shadow {
        explanation.push(shadow.explanation());
        annotations.decision = Some(shadow.record(&choice));
    }
    if token_limit_enforced {
        explanation.push(format!(
            "max_tokens was capped at {} by Aegis's platform-wide token circuit breaker, \
             to bound this request's worst-case cost independently of budget headroom",
            state.config.max_tokens_per_request
        ));
    }

    // Recorded after failover has resolved, not at selection time. Previously this ran
    // immediately after `router.route()` and before `execute_with_fallback`, so the reason
    // label was always the *intended* one — meaning the one aggregate an SRE would alert on
    // ("how often are we falling back") could structurally never show a fallback, and the
    // model label was wrong for every request that failed over. Found in the enterprise
    // readiness audit.
    state
        .metrics
        .record_routing(routing_reason.as_str(), &served_model);

    // The split of the bill, from the row the bill itself uses (`billing_row`): a dated
    // snapshot without a row of its own showed "in $0 / out $0" beside a non-zero total
    // (integration review, release 2).
    let input_cost = state
        .pricing()
        .billing_row(&served_model)
        .map(|m| m.input_cost_of(&tokens))
        .unwrap_or(MicroCents::ZERO);
    let output_cost = state
        .pricing()
        .billing_row(&served_model)
        .map(|m| m.output_cost_of(&tokens))
        .unwrap_or(MicroCents::ZERO);

    // Savings decomposition (IG-1 §2.4): compression is priced directly at the served
    // model's input rate; caching is the served model's own provider-side cache discount.
    // Routing absorbs whatever of `gross_savings` those two do not explain — see
    // `SavingsComponents::compute`'s own doc comment for why that is the honest way to do
    // this without a second, harder-to-verify hypothetical price lookup.
    let served_pricing = state.pricing().billing_row(&served_model).cloned();
    let compression_savings_raw = served_pricing
        .as_ref()
        .map(|m| {
            let (input_rate, _) = m.rates_for(tokens.total_input());
            MicroCents::cost_for_tokens(input_rate, compression.tokens_saved())
        })
        .unwrap_or(MicroCents::ZERO);
    let cache_savings_raw = served_pricing
        .as_ref()
        .map(|m| m.cache_discount_of(&tokens))
        .unwrap_or(MicroCents::ZERO);
    let savings_components = crate::metering::savings::SavingsComponents::compute(
        savings.gross_savings,
        compression_savings_raw,
        cache_savings_raw,
    );

    Ok(PipelineOutcome {
        request_id,
        cache_bust_hits: cache_bust_report.count(),
        savings_components,
        response,
        served_model,
        requested_model,
        provider: provider_id,
        savings,
        input_cost_mc: input_cost.as_i64(),
        output_cost_mc: output_cost.as_i64(),
        // `bypass` rather than `miss` when the caller switched the cache off, so a client
        // that depends on the header can tell the two apart on either strategy (LQ-022).
        cache: if cache_control.is_bypass() {
            CacheOutcome::Bypass
        } else {
            CacheOutcome::Miss
        },
        routing_reason,
        complexity_score: decision.complexity_score.or(Some(classification.score)),
        tokens,
        gateway_overhead_ms: clock.overhead_ms(),
        total_latency_ms: clock.total_ms(),
        tokens_saved_by_compression: compression.tokens_saved(),
        techniques_fired: techniques_fired_json(&compression),
        explanation,
        annotations,
    })
}

/// What a fallback chain's first failed attempt was: the model, and why, as a status class
/// (`pipeline_v2::failure_class`). The fallback explanation names it — before, it named the
/// requested model, which for `auto` read "Primary requested model (auto) was unavailable"
/// (live QA, 2026-10-25).
pub(crate) type FirstFailure = Option<(String, String)>;

/// Try each attempt in the chain, with retries inside each attempt.
///
/// Returns the response, the model that produced it, its provider, whether a fallback was
/// needed, and the first attempt that failed.
async fn execute_with_fallback(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    chain: &FallbackChain,
    reach: &OrgReach,
) -> Result<(NormalizedResponse, String, String, bool, FirstFailure)> {
    let mut last_error = None;
    let mut first_failure: FirstFailure = None;

    for (index, attempt) in chain.attempts.iter().enumerate() {
        let Some(provider) = state.providers.for_model(&attempt.model_id) else {
            continue;
        };

        // A circuit-open provider is skipped without spending a timeout on it. The claim
        // holds a half-open circuit's probe slot for this attempt and gives it back however
        // the attempt ends, including cancellation.
        if !state.health.is_available(provider.id()) {
            continue;
        }
        let Some(_probe) = state.health.claim_probe(provider.id()) else {
            continue;
        };

        let (actual_provider, credential) = match resolve_credential(state, auth, provider.id())
            .await
        {
            Ok(credential) => (provider, credential),
            Err(e) => {
                if let Ok(openrouter_cred) = resolve_credential(state, auth, "openrouter").await {
                    if let Some(openrouter_prov) = state.providers.get("openrouter") {
                        (openrouter_prov, openrouter_cred)
                    } else {
                        last_error = Some(e);
                        continue;
                    }
                } else {
                    last_error = Some(e);
                    continue;
                }
            }
        };

        // Timed here rather than inside `call_with_retries` so the measurement covers what
        // the caller actually waited for, retries and backoff included. A provider whose
        // first attempt always fails and second always succeeds is slow *in practice*, and
        // routing should see it that way.
        let attempt_started = Instant::now();
        match call_with_retries(
            state,
            actual_provider.as_ref(),
            request,
            &attempt.model_id,
            &credential,
        )
        .await
        {
            Ok(response) => {
                let elapsed_ms = attempt_started.elapsed().as_secs_f64() * 1_000.0;
                learn_availability(
                    state,
                    reach,
                    &attempt.model_id,
                    actual_provider.id(),
                    &credential,
                    Ok(()),
                )
                .await;
                // Feeds both the graded health the router now reads and the per-provider
                // latency series the Grafana panel always promised but could not deliver.
                state
                    .health
                    .record_success_with_latency(actual_provider.id(), elapsed_ms);
                state.metrics.record_provider_latency_ms(
                    actual_provider.id(),
                    &attempt.model_id,
                    elapsed_ms,
                );
                if index > 0 {
                    state
                        .metrics
                        .record_fallback(&chain.attempts[0].provider, actual_provider.id());
                }
                return Ok((
                    response,
                    attempt.model_id.clone(),
                    actual_provider.id().to_string(),
                    index > 0,
                    first_failure,
                ));
            }
            Err(e) => {
                record_provider_failure(state, actual_provider.id(), &e);
                if first_failure.is_none() {
                    first_failure = Some((
                        attempt.model_id.clone(),
                        crate::routes::pipeline_v2::failure_class(&e),
                    ));
                }
                learn_availability(
                    state,
                    reach,
                    &attempt.model_id,
                    actual_provider.id(),
                    &credential,
                    Err(&e),
                )
                .await;

                // Client-level 400 Bad Request will fail identically everywhere; other errors
                // (e.g. 404 model not found, 401 unauthorized, 429 rate limited, 5xx) should
                // proceed down the fallback chain to alternative providers and models.
                if let AegisError::Provider { status, .. } = &e {
                    if *status == 400 {
                        return Err(e);
                    }
                }
                last_error = Some(e);
            }
        }
    }

    Err(last_error.unwrap_or_else(|| {
        AegisError::AllProvidersFailed(
            "no configured provider could serve this request".to_string(),
        )
    }))
}

/// A successfully opened upstream stream, and which attempt produced it.
pub(crate) struct StreamAttempt {
    pub upstream: crate::providers::ChunkStream,
    pub model_id: String,
    pub provider_id: String,
    pub used_fallback: bool,
    /// Time from dispatching the provider call to receiving the first byte of the response,
    /// in milliseconds. This is the latency a streaming client actually experiences as
    /// responsiveness — total_latency_ms includes the full generation time and cannot
    /// distinguish a slow start from a long answer.
    pub ttft_ms: f64,
    /// The first candidate that failed to open, and why — for the fallback explanation.
    pub first_failure: FirstFailure,
    /// Candidates the time-to-first-token gate opened and then abandoned for a refusal.
    pub abandoned: AbandonedAttempts,
}

/// The candidates a stream opened and abandoned before one served it, and what they cost.
///
/// When the TTFT gate in [`open_stream_with_fallback`] sees a refusal in a candidate's
/// first chunk it drops that stream and opens the next candidate. The provider billed the
/// refused attempt — its whole prompt, and whatever it generated — but only the attempt
/// that served was metered, so on BYOK keys the customer's provider bill ran above what
/// Aegis reported, and on the pooled keys the platform paid for the first call
/// (integration review, release 2). Each abandoned attempt is priced at its own model, on
/// the request's estimated input and the output its first chunk carried, and added to the
/// served request's usage event, flagged as an estimate.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct AbandonedAttempts {
    /// The abandoned candidates, in order.
    pub models: Vec<String>,
    pub input_cost: MicroCents,
    pub output_cost: MicroCents,
}

impl AbandonedAttempts {
    /// Price one abandoned attempt on `model`: the provider's reported usage where its
    /// first chunk carried any, otherwise `estimated_input` and the first chunk's output.
    pub fn record(
        &mut self,
        pricing: &crate::metering::pricing::PricingTable,
        model: &str,
        estimated_input: u64,
        first_chunk: &crate::types::StreamChunk,
    ) {
        let usage = usage::stream_usage_or_estimate(
            &first_chunk.usage.unwrap_or_default(),
            estimated_input,
            first_chunk.delta.chars().count() as u64,
        );
        if let Some(row) = pricing.billing_row(model) {
            self.input_cost += row.input_cost_of(&usage);
            self.output_cost += row.output_cost_of(&usage);
        }
        self.models.push(model.to_string());
    }

    /// What every abandoned attempt cost together.
    pub fn cost(&self) -> MicroCents {
        self.input_cost + self.output_cost
    }

    pub fn is_empty(&self) -> bool {
        self.models.is_empty()
    }

    /// Fold the abandoned attempts into the served request's usage event.
    pub fn add_to(&self, event: &mut UsageEvent) {
        if self.is_empty() {
            return;
        }
        event.actual_cost_mc += self.cost().as_i64();
        event.input_cost_mc += self.input_cost.as_i64();
        event.output_cost_mc += self.output_cost.as_i64();
        event.tokens_estimated = true;
        event.explanation.push(format!(
            "{} declined the request before it was served; its estimated cost ({}) is \
             included",
            self.models.join(", "),
            self.cost().to_usd_string()
        ));
    }
}

/// What an organisation's credentials can reach, loaded once per request for routing and
/// the catalogues ([`crate::engine::reachability`]).
#[derive(Debug, Clone)]
pub(crate) struct OrgReach {
    /// The providers the org may use. If it has BYOK credentials, ONLY those providers:
    /// requests must not bleed into the platform's shared keys. Only an org with none
    /// (e.g. Free plan) falls back to the pooled keys. `None` when neither exists.
    pub configured_providers: Option<std::collections::HashSet<String>>,
    /// [`plan_tier_ceiling`] of the effective plan, lifted once the org has a BYOK
    /// credential: a free org on its own keys pays for those calls, so the platform's
    /// quality cap no longer applies. Pooled keys do NOT lift it — they are Aegis's keys,
    /// and the ceiling protects platform economics on the free plan.
    pub plan_ceiling: Option<crate::types::ModelTier>,
    /// The credential scope dispatch uses: `byok:<org>` or `pool`.
    pub scope: String,
    /// Provider listings for the org's own keys and models learned unavailable under
    /// `scope`.
    pub evidence: crate::engine::reachability::Evidence,
    /// The marks under `scope` as stored (`reachability::mark_entry`), so a success can
    /// clear the one it disproves: under `pool` a mark names one pooled key, and a model
    /// is in `evidence.unavailable` only once every pooled key has been told.
    pub marks: std::collections::HashSet<String>,
    /// Whether the credentials lookup actually answered.
    ///
    /// `false` means the reach is *unknown*, not "no own keys": no database is configured,
    /// or the query failed. A check that refuses a request because the org has no key of
    /// its own must not fire on an unknown reach — that turns a brief Postgres hiccup into
    /// a permanent-sounding refusal of a request the gateway could have served (CLAUDE.md:
    /// when unsure, keep the requested model).
    pub credentials_known: bool,
}

impl Default for OrgReach {
    /// Restricts nothing: no credentials known, no ceiling, the pool's scope.
    fn default() -> OrgReach {
        OrgReach {
            configured_providers: None,
            plan_ceiling: None,
            scope: "pool".to_string(),
            evidence: Default::default(),
            marks: Default::default(),
            credentials_known: false,
        }
    }
}

impl OrgReach {
    /// Whether dispatch spends the platform's pooled keys rather than the organisation's
    /// own (`resolve_credential`).
    pub fn is_pool_scope(&self) -> bool {
        !self.scope.starts_with("byok:")
    }

    /// Whether this organisation's requests go out on keys the platform pays for: it has
    /// none of its own and the deployment pools some. The router then refuses a model the
    /// table cannot price ([`RoutingInputs::pooled_keys`]).
    pub fn on_pooled_keys(&self) -> bool {
        self.is_pool_scope() && self.configured_providers.is_some()
    }
}

/// The fingerprints of the pooled keys dispatch may spend on `provider`'s models: its own
/// pooled keys, or OpenRouter's when it has none (`execute_with_fallback` falls back to an
/// OpenRouter credential). What a model must be marked on, under the `pool` scope, to be
/// unavailable (`reachability::models_marked_on_every_key`).
fn pooled_key_fingerprints(
    config: &crate::config::Config,
    provider: &str,
) -> std::collections::HashSet<String> {
    let keys = match config.shared_keys(provider) {
        [] => config.shared_keys("openrouter"),
        keys => keys,
    };
    keys.iter()
        .map(|key| crate::engine::reachability::key_fingerprint(key))
        .collect()
}

/// Load [`OrgReach`] for `org_id`. One credentials query decides both which providers are
/// configured and whether the org is BYOK (the two helpers below used to run it twice);
/// the org's provider listings are read only when it has keys of its own, since a listing
/// only ever speaks for those. A failed read restricts nothing rather than everything.
pub(crate) async fn load_org_reach(state: &AppState, org_id: Uuid, plan: &str) -> OrgReach {
    let mut org_providers = std::collections::HashSet::new();
    let mut evidence = crate::engine::reachability::Evidence::default();
    // Without a database no organisation can have a credential of its own, so "none" is a
    // known answer; only a failed query leaves the reach unknown.
    let mut credentials_known = true;
    if let Some(pool) = state.db.as_ref() {
        match crate::db::repo::list_credentials(pool, org_id).await {
            Ok(creds) => org_providers.extend(creds.into_iter().map(|c| c.provider)),
            // An empty set now means "we do not know", not "the org has none": a caller
            // that refuses on the absence of an own key must not refuse on this.
            Err(e) => {
                credentials_known = false;
                tracing::warn!(
                    org_id = %org_id,
                    error = %e,
                    "credentials could not be read; the org's reach is unknown"
                );
            }
        }
        if !org_providers.is_empty() {
            match crate::db::repo::list_provider_model_discovery(pool, org_id).await {
                Ok(listings) => {
                    for (provider, ids) in listings {
                        evidence.add_listing(&provider, ids);
                    }
                }
                Err(e) => tracing::warn!(
                    org_id = %org_id,
                    error = %e,
                    "provider model listings could not be read; reachability not narrowed by them"
                ),
            }
        }
    }
    let byok = !org_providers.is_empty();
    let configured_providers = if byok {
        Some(org_providers)
    } else {
        let shared: std::collections::HashSet<String> = state
            .config
            .shared_provider_keys
            .iter()
            .filter(|(_, keys)| !keys.is_empty())
            .map(|(provider, _)| provider.clone())
            .collect();
        (!shared.is_empty()).then_some(shared)
    };
    let plan_ceiling = if byok {
        None
    } else {
        plan_tier_ceiling(state.config.effective_plan(plan))
    };
    let scope = crate::engine::reachability::credential_scope(org_id, byok);
    let marks = crate::engine::reachability::load_unavailable(state.store.as_ref(), &scope).await;
    evidence.unavailable = if byok {
        crate::engine::reachability::models_marked(&marks)
    } else {
        crate::engine::reachability::models_marked_on_every_key(&marks, |provider| {
            pooled_key_fingerprints(&state.config, provider)
        })
    };
    OrgReach {
        configured_providers,
        plan_ceiling,
        scope,
        evidence,
        marks,
        credentials_known,
    }
}

/// After a provider call for `model_id`, sent to `provider_id` on `credential`, under
/// `reach`'s scope: a "no such model" answer keeps the model out of routing for 24 h; a
/// success clears an earlier one. Never a circuit event — a 4xx is the credential's
/// business, not the provider's health (LQ-003).
///
/// Only a model the catalogue has a row for is marked. An unknown id is passed straight
/// through (the router's unknown-model path) and is never a routing candidate or listed,
/// so a mark for it achieves nothing — and since the `pool` scope is shared by every
/// organisation without keys of its own, marking whatever id a request names let any
/// tenant grow the map every pooled request reads (fix round 2 review).
///
/// The mark is the model's provider and native id (`reachability::availability_id`), so a
/// bare-name twin row of the same model is covered by it, and under `pool` it names the
/// pooled key that was told (track Q review round 3).
///
/// Only the provider's own not-found answer about the id it was sent counts
/// (`reachability::is_model_unavailable`). Under an organisation's own scope that answer
/// marks the model at once: whatever its requests make the provider say, only that
/// organisation's routing hears it. Under `pool` it does not: every organisation without
/// keys of its own shares the scope, and an answer to a tenant's request is shaped by what
/// that tenant sent. It is a reason to ask, and the gateway then asks the pooled key itself
/// ([`confirm_on_pooled_key`]); only the provider's answer to that probe marks the model
/// for every pooled organisation (track Q review round 3).
pub(crate) async fn learn_availability(
    state: &AppState,
    reach: &OrgReach,
    model_id: &str,
    provider_id: &str,
    credential: &Credential,
    outcome: std::result::Result<(), &AegisError>,
) {
    let pricing = state.pricing();
    let Some(model) = pricing.get_exact(model_id) else {
        return;
    };
    let fingerprint = reach
        .is_pool_scope()
        .then(|| crate::engine::reachability::key_fingerprint(&credential.api_key));
    let entry = crate::engine::reachability::mark_entry(
        &crate::engine::reachability::availability_id(model, &pricing),
        fingerprint.as_deref(),
    );
    // The id the adapter put in this attempt's request (LQ-001): the answer must be
    // about exactly this one.
    let sent = crate::providers::native_model_id(provider_id, model_id);
    match outcome {
        Ok(()) => {
            // A mark stored under the canonical id (before marks were named by native
            // id) is cleared by a success too.
            let legacy = (model_id != entry).then_some(model_id);
            for marked in std::iter::once(entry.as_str()).chain(legacy) {
                if reach.marks.contains(marked) {
                    crate::engine::reachability::clear_unavailable(
                        state.store.as_ref(),
                        &reach.scope,
                        marked,
                    )
                    .await;
                }
            }
        }
        Err(e) if crate::engine::reachability::is_model_unavailable(e, sent) => {
            if reach.is_pool_scope() {
                confirm_on_pooled_key(
                    state,
                    &reach.scope,
                    &entry,
                    model_id,
                    provider_id,
                    credential,
                )
                .await;
            } else {
                crate::engine::reachability::mark_unavailable(
                    state.store.as_ref(),
                    &reach.scope,
                    &entry,
                )
                .await;
            }
        }
        Err(_) => {}
    }
}

/// Ask the pooled key a request was sent on, with the gateway's own probe
/// (`reachability::confirmation_probe`), whether it can call `model_id`, after the provider
/// answered that request "no such model". Only the probe's own not-found answer places the
/// `pool` mark `entry`; a success clears it.
///
/// Why a probe, and not a second organisation's 404 or a shorter mark: a second
/// organisation is one more free sign-up, and a short mark that anyone can renew is still a
/// mark anyone can place. The probe carries nothing a tenant wrote, so the provider's reply
/// is evidence about the key and the model alone: a forged answer is never confirmed, and a
/// model the pooled key genuinely cannot call is confirmed by the provider at once and kept
/// out of routing for [`crate::engine::reachability::UNAVAILABLE_TTL`], as before.
///
/// One probe per model and pooled key per `POOL_PROBE_INTERVAL`, across replicas
/// (`reachability::claim_pool_probe`), so what a tenant can make the platform spend is a
/// one-word request per model every ten minutes. It awaits the probe, bounded by
/// `POOL_PROBE_TIMEOUT`, so the mark exists before the request moves on; it runs only
/// after a not-found answer, which ends that attempt anyway. Never a circuit event and
/// never metered: the platform asked, not the tenant.
async fn confirm_on_pooled_key(
    state: &AppState,
    scope: &str,
    entry: &str,
    model_id: &str,
    provider_id: &str,
    credential: &Credential,
) {
    use crate::engine::reachability;
    let Some(adapter) = state.providers.get(provider_id) else {
        return;
    };
    if !reachability::claim_pool_probe(state.store.as_ref(), entry).await {
        return;
    }
    let probe = reachability::confirmation_probe(model_id);
    let answer = adapter
        .chat(
            &state.http,
            &probe,
            model_id,
            credential,
            reachability::POOL_PROBE_TIMEOUT,
            None,
        )
        .await;
    match answer {
        Err(e)
            if reachability::is_model_unavailable(
                &e,
                crate::providers::native_model_id(provider_id, model_id),
            ) =>
        {
            reachability::mark_unavailable(state.store.as_ref(), scope, entry).await;
        }
        Ok(_) => {
            tracing::info!(
                model = %model_id,
                "a pooled request's not-found answer was not confirmed by the pooled key; the model stays routable"
            );
            reachability::clear_unavailable(state.store.as_ref(), scope, entry).await;
        }
        Err(_) => {}
    }
}

/// Build a fallback chain for a streaming request and open the first attempt that answers.
///
/// The entry point `/v1/messages` uses; `stream_chat` inlines the same two steps because it
/// already has the chain in hand. Sharing this is what keeps the Anthropic-compatible
/// endpoint from being the one without retries — which is what it was.
pub(crate) async fn open_stream_for(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    decision: &crate::engine::router::RoutingDecision,
    requested_model: &str,
    reach: &OrgReach,
) -> Result<StreamAttempt> {
    let configured = reach.configured_providers.clone();
    let requested_provider = state
        .pricing()
        .get(requested_model)
        .map(|m| m.provider.clone())
        .unwrap_or_else(|| decision.provider.clone());
    let chain = FallbackChain::build_scoped(
        &decision.served_model,
        &decision.provider,
        &chain_tail(state, decision, requested_model, reach),
        &requested_provider,
        &alternates_for(
            state,
            request,
            decision,
            configured.as_ref(),
            auth.allowed_models.as_ref(),
            Some(&reach.evidence),
        ),
        auth.allowed_models.as_deref(),
    );
    open_stream_with_fallback(state, auth, request, &chain, reach).await
}

/// Open an upstream stream, retrying and failing over until the first byte is sent.
///
/// The mirror of [`execute_with_fallback`] for streams. Everything here happens before any
/// content reaches the client, so a failure is invisible and failover is safe. Circuit
/// state is updated on both outcomes, which is what lets streaming traffic participate in
/// provider health at all.
///
/// # Every open counts
///
/// Each `chat_stream` call is a billable upstream request, whatever it returns. So each
/// one counts against its candidate's budget of `1 + MAX_RETRIES` opens and against the
/// request-wide [`FallbackChain::max_upstream_calls`]; a refusal or an empty stream ends
/// the candidate and moves on to the next one. Before audit A-015 both re-opened the
/// *same* candidate with a `continue` that counted nothing, so a model that refused every
/// time was called again and again, bounded only by the 180 s request deadline.
async fn open_stream_with_fallback(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    chain: &FallbackChain,
    reach: &OrgReach,
) -> Result<StreamAttempt> {
    let mut last_error = None;
    let mut first_failure: FirstFailure = None;
    let max_opens = chain.max_upstream_calls();
    let mut opens = 0usize;
    let mut abandoned = AbandonedAttempts::default();

    'candidates: for (index, attempt) in chain.attempts.iter().enumerate() {
        let Some(provider) = state.providers.for_model(&attempt.model_id) else {
            continue;
        };
        if !state.health.is_available(provider.id()) {
            continue;
        }
        let Some(_probe) = state.health.claim_probe(provider.id()) else {
            continue;
        };

        let (actual_provider, credential) = match resolve_credential(state, auth, provider.id())
            .await
        {
            Ok(credential) => (provider, credential),
            Err(e) => {
                if let Ok(openrouter_cred) = resolve_credential(state, auth, "openrouter").await {
                    if let Some(openrouter_prov) = state.providers.get("openrouter") {
                        (openrouter_prov, openrouter_cred)
                    } else {
                        last_error = Some(e);
                        continue;
                    }
                } else {
                    last_error = Some(e);
                    continue;
                }
            }
        };

        let timeouts = stream_timeouts_for(&state.config, &attempt.model_id);

        // One key per fallback-chain attempt, stable across its internal retries — the
        // same reasoning as `call_with_retries`'s idempotency key, applied to opening a
        // stream instead of a non-streaming call.
        let idempotency_key = format!("aegis-{}", uuid::Uuid::new_v4());
        // Opens of this candidate so far, whatever each returned (see the doc comment).
        let mut tries = 0;
        let opened_at = Instant::now();
        loop {
            if opens >= max_opens {
                // Unreachable while every path below either retries within the budget or
                // moves on; kept so a future change cannot quietly reintroduce A-015.
                tracing::warn!(
                    opens,
                    "upstream open budget for this request exhausted; abandoning the fallback chain"
                );
                break 'candidates;
            }
            opens += 1;
            tries += 1;
            let dispatched = tokio::time::Instant::now();

            match actual_provider
                .chat_stream(
                    &state.http,
                    request,
                    &attempt.model_id,
                    &credential,
                    timeouts,
                    Some(&idempotency_key),
                )
                .await
            {
                Ok(mut upstream) => {
                    let elapsed_ms = opened_at.elapsed().as_secs_f64() * 1_000.0;

                    // TTFT Verification Gate: buffer the first chunk to catch immediate empty streams,
                    // upstream network truncations, or model refusals before committing to the client.
                    // Only while a later candidate exists: the last one's reply, whatever it
                    // is, is the answer. Whichever way the gate rejects a candidate, it moves
                    // on to the next one — never back to the same model (A-015).
                    let final_stream: crate::providers::ChunkStream = if index + 1
                        < chain.attempts.len()
                    {
                        // Waiting here is still opening, so it stays within the provider
                        // timeout from dispatch, headers included, as it did when that
                        // timeout covered the whole exchange. The stream's idle limit alone
                        // would allow headers plus a full idle window, and for a reasoning
                        // model that outlasts the request deadline. The deadline would then
                        // answer 504 where a failover to the next candidate still fits.
                        let first = tokio::time::timeout(
                            timeouts.response.saturating_sub(dispatched.elapsed()),
                            upstream.next(),
                        )
                        .await
                        .unwrap_or_else(|_| {
                            Some(Err(AegisError::ProviderTimeout(
                                timeouts.response.as_secs(),
                            )))
                        });
                        match first {
                            Some(Ok(first_chunk)) => {
                                if looks_like_refusal(&first_chunk.delta) {
                                    tracing::info!(
                                        model = %attempt.model_id,
                                        "TTFT buffer gate detected refusal from candidate; cascading to next tier"
                                    );
                                    // The provider answered; it is the reply that was not
                                    // wanted. Recording the success also returns a
                                    // half-open circuit's probe slot, claimed above.
                                    state.health.record_success_with_latency(
                                        actual_provider.id(),
                                        elapsed_ms,
                                    );
                                    // The provider billed this attempt; it is metered with
                                    // the one that serves (`AbandonedAttempts`).
                                    abandoned.record(
                                        &state.pricing(),
                                        &attempt.model_id,
                                        request.estimated_input_tokens(),
                                        &first_chunk,
                                    );
                                    last_error = Some(AegisError::AllProvidersFailed(format!(
                                        "{} declined the request and no later fallback \
                                         candidate could serve it",
                                        attempt.model_id
                                    )));
                                    first_failure.get_or_insert_with(|| {
                                        (
                                            attempt.model_id.clone(),
                                            "refused before its first token".to_string(),
                                        )
                                    });
                                    continue 'candidates;
                                }
                                Box::pin(
                                    futures::stream::once(async move { Ok(first_chunk) })
                                        .chain(upstream),
                                )
                            }
                            Some(Err(e)) => {
                                tracing::warn!(
                                    model = %attempt.model_id,
                                    error = %e,
                                    "TTFT initial chunk error; advancing fallback chain"
                                );
                                record_provider_failure(state, actual_provider.id(), &e);
                                first_failure.get_or_insert_with(|| {
                                    (
                                        attempt.model_id.clone(),
                                        crate::routes::pipeline_v2::failure_class(&e),
                                    )
                                });
                                last_error = Some(e);
                                continue 'candidates;
                            }
                            None => {
                                tracing::warn!(
                                    model = %attempt.model_id,
                                    "upstream stream closed immediately without producing tokens; advancing fallback chain"
                                );
                                // A 200 that carries nothing is a broken response, so the
                                // circuit breaker hears about it like any other failure.
                                let e = AegisError::Provider {
                                    provider: actual_provider.id().to_string(),
                                    status: 502,
                                    message: "upstream closed the stream without sending any data"
                                        .to_string(),
                                };
                                record_provider_failure(state, actual_provider.id(), &e);
                                first_failure.get_or_insert_with(|| {
                                    (
                                        attempt.model_id.clone(),
                                        "stream closed without data".to_string(),
                                    )
                                });
                                last_error = Some(e);
                                continue 'candidates;
                            }
                        }
                    } else {
                        upstream
                    };

                    state
                        .health
                        .record_success_with_latency(actual_provider.id(), elapsed_ms);
                    learn_availability(
                        state,
                        reach,
                        &attempt.model_id,
                        actual_provider.id(),
                        &credential,
                        Ok(()),
                    )
                    .await;
                    // For a stream, time-to-open *is* time-to-first-token from the
                    // client's point of view — the number a streaming client experiences
                    // as responsiveness, which total latency cannot express because a long
                    // answer and a slow start look identical end to end.
                    state.metrics.record_ttft_ms(
                        actual_provider.id(),
                        &attempt.model_id,
                        elapsed_ms,
                    );
                    if index > 0 {
                        state
                            .metrics
                            .record_fallback(&chain.attempts[0].provider, actual_provider.id());
                    }
                    return Ok(StreamAttempt {
                        upstream: final_stream,
                        model_id: attempt.model_id.clone(),
                        provider_id: actual_provider.id().to_string(),
                        used_fallback: index > 0,
                        ttft_ms: elapsed_ms,
                        first_failure,
                        abandoned,
                    });
                }
                Err(e) => {
                    // `tries` already counts this open, so this allows `MAX_RETRIES` retries
                    // after the first try, exactly as before.
                    if tries <= fallback::MAX_RETRIES
                        && fallback::is_retryable(&e)
                        && retry_fits_deadline(&state.config, &e, timeouts.response)
                    {
                        tokio::time::sleep(fallback::retry_delay(tries)).await;
                        continue;
                    }
                    record_provider_failure(state, actual_provider.id(), &e);
                    first_failure.get_or_insert_with(|| {
                        (
                            attempt.model_id.clone(),
                            crate::routes::pipeline_v2::failure_class(&e),
                        )
                    });
                    learn_availability(
                        state,
                        reach,
                        &attempt.model_id,
                        actual_provider.id(),
                        &credential,
                        Err(&e),
                    )
                    .await;
                    // Client-level 400 Bad Request will fail identically everywhere; other errors
                    // should proceed down the fallback chain.
                    if let AegisError::Provider { status, .. } = &e {
                        if *status == 400 {
                            return Err(e);
                        }
                    }
                    last_error = Some(e);
                    break;
                }
            }
        }
    }

    if !abandoned.is_empty() {
        // Nothing served, so there is no usage event to fold these into; said, not lost
        // silently. The caller gives the reservation back.
        tracing::warn!(
            models = %abandoned.models.join(","),
            estimated_cost_mc = abandoned.cost().as_i64(),
            "a stream's every candidate failed after one declined; the declined attempts \
             were billed by their providers and are not metered"
        );
    }
    Err(last_error.unwrap_or_else(|| {
        AegisError::AllProvidersFailed(
            "no configured provider could serve this request".to_string(),
        )
    }))
}

/// Record a provider failure against its circuit breaker and the metrics.
///
/// Extracted so the streaming and non-streaming paths cannot drift: they previously did,
/// with streaming recording nothing at all.
fn record_provider_failure(state: &AppState, provider_id: &str, error: &AegisError) {
    state
        .metrics
        .record_provider_error(provider_id, error.error_type());
    // Only provider-side failures move the shared circuit (LQ-003); a 4xx is the
    // request's or the credential's problem and says nothing about the provider. Any probe
    // slot this attempt held goes back when its `ProbeClaim` drops.
    if !fallback::counts_toward_circuit(error) {
        return;
    }
    let state_after = state.health.record_failure(provider_id);
    if state_after == fallback::CircuitState::Open {
        state
            .metrics
            .record_circuit_change(provider_id, state_after.as_str());
    }
}

/// The canonical id of a model name as the caller wrote it (`gpt-4o-mini` →
/// `openai/gpt-4o-mini`), or the name unchanged when the table does not know it.
///
/// The fallback chain appends the requested model as its last resort and dedupes by id.
/// Comparing the raw name meant a bare or aliased request got the same model twice — two
/// billable calls and two circuit failures per outage — and the tail was then resolved by
/// a bare-name scan that could pick `vertex/` for a Gemini name (hotfix review).
fn canonical_model_id(state: &AppState, model: &str) -> String {
    state
        .pricing()
        .get(model)
        .map(|m| m.model_id.clone())
        .unwrap_or_else(|| model.to_string())
}

/// The model the fallback chain ends on.
///
/// Normally the caller's requested model, so a total failure of our optimisation still
/// ends on what they asked for. For an exact decision (the passthrough hint, a policy
/// passthrough or pin) it is the decided model itself: ending a pinned request on the
/// model the policy pinned it away from was the last way a pin could still be answered
/// by a different model (hotfix re-review of LQ-002).
///
/// Also the decided model when the organisation's credentials cannot serve the requested
/// one at all (`reachability::credential_gap`: no key for its provider, or the provider
/// answered "no such model" for it under this scope). The router substituted it for that
/// reason, and `build_scoped` appended it anyway as the last attempt: during an outage of
/// the substitute and its alternates the chain made one more call, to a model that 404s,
/// refreshed the 24 h mark, and gave the client that 404 instead of the real 503 (track Q
/// review round 3). The decided model is already the chain's first attempt, so
/// `build_scoped` adds nothing for it.
fn chain_tail(
    state: &AppState,
    decision: &crate::engine::router::RoutingDecision,
    requested_model: &str,
    reach: &OrgReach,
) -> String {
    if decision.exact {
        return decision.served_model.clone();
    }
    let pricing = state.pricing();
    if let Some(requested) = pricing.get(requested_model) {
        let reasons = crate::engine::reachability::reasons(
            requested,
            &pricing,
            reach.configured_providers.as_ref(),
            Some(&reach.evidence),
            None,
            crate::engine::reachability::Surface::Chat,
        );
        if crate::engine::reachability::credential_gap(reasons).is_some() {
            return decision.served_model.clone();
        }
    }
    canonical_model_id(state, requested_model)
}

/// Cross-provider substitutes for the selected model, cheapest first.
///
/// This is what makes the fallback chain a chain. `FallbackChain::build` has always
/// accepted an `alternates` list — "the same capability on a different provider, then one
/// tier down" — and its only production call site passed an empty slice, so the chain
/// collapsed to the selected model plus the requested one. For a request the router
/// refuses to downgrade (anything classified complex, or an explicit passthrough) those
/// two are the *same* model, leaving a chain of length one: the highest-value traffic in
/// the product had no provider redundancy at all. Found in the enterprise readiness audit.
///
/// Candidates are drawn from a different provider than the selection, must satisfy the
/// same capability requirements, and must sit in the same tier or better — a "fallback"
/// that quietly answers a complex request on a cheap model is a quality regression wearing
/// a resilience label. Capped at two, because a third alternate adds latency to a request
/// that is already having a bad time.
fn alternates_for(
    state: &AppState,
    request: &NormalizedRequest,
    decision: &crate::engine::router::RoutingDecision,
    configured_providers: Option<&std::collections::HashSet<String>>,
    allowed_models: Option<&Vec<String>>,
    evidence: Option<&crate::engine::reachability::Evidence>,
) -> Vec<(String, String)> {
    // A passthrough hint, a policy passthrough or a policy pin names one model and no
    // other. Answering it from another provider's model turned a provider error into a
    // different model's answer behind the caller's back — live QA saw a passthrough request
    // for `openai/gpt-4.1-mini` served by `google/gemini-pro-latest` (LQ-002). The caller
    // gets the provider's error instead and decides for itself. Requests the router merely
    // keeps on their requested model (`Passthrough`) still get same-tier redundancy.
    if decision.exact {
        return Vec::new();
    }
    let pricing = state.pricing();
    let Some(selected) = pricing.get(&decision.served_model) else {
        return Vec::new();
    };
    let requirements = crate::metering::pricing::Requirements {
        tools: request.requires_tools(),
        vision: request.requires_vision(),
        min_context: request.estimated_input_tokens().min(u32::MAX as u64) as u32,
        chat: true,
    };

    let mut candidates: Vec<&crate::metering::pricing::ModelPricing> = pricing
        .all()
        .filter(|m| m.provider != selected.provider)
        .filter(|m| m.tier >= selected.tier)
        .filter(|m| match configured_providers {
            Some(configured) => {
                configured.contains(&m.provider)
                    || (configured.contains("openrouter")
                        && (m.provider == "openrouter" || m.model_id.starts_with("openrouter/")))
            }
            None => true,
        })
        .filter(|m| match allowed_models {
            Some(allowed) => {
                crate::metering::pricing::is_model_in_allowed_list(&m.model_id, allowed)
                    || allowed.iter().any(|a| a.trim() == m.provider)
            }
            None => true,
        })
        .filter(|m| crate::metering::pricing::PricingTable::satisfies(m, requirements))
        // The same reachability the router's candidates pass (engine::reachability): an
        // alternate the org's key is not listed for, or that answered "no such model" a
        // minute ago, is a guaranteed failure spent on a request already failing over.
        // Provider configuration is the stricter filter above.
        .filter(|m| {
            crate::engine::reachability::reasons(
                m,
                &pricing,
                None,
                evidence,
                None,
                crate::engine::reachability::Surface::Chat,
            )
            .is_empty()
        })
        .collect();

    // Cheapest first, then by id: a deterministic order means the same outage produces the
    // same failover every time, which is what makes an incident reproducible.
    candidates.sort_by(|a, b| {
        a.blended_per_mtok()
            .cmp(&b.blended_per_mtok())
            .then_with(|| a.model_id.cmp(&b.model_id))
    });

    candidates
        .into_iter()
        .take(2)
        .map(|m| (m.model_id.clone(), m.provider.clone()))
        .collect()
}

/// One provider call with the retry policy from Part 5 [7].
async fn call_with_retries(
    state: &AppState,
    provider: &dyn Provider,
    request: &NormalizedRequest,
    model: &str,
    credential: &Credential,
) -> Result<NormalizedResponse> {
    let timeout = if is_reasoning_model(model) {
        state.config.provider_timeout_reasoning
    } else {
        state.config.provider_timeout
    };

    // One key for every retry of this attempt. A timeout on our side after the provider
    // actually finished processing the request would otherwise have no way to be
    // recognised as a duplicate, and the retry below bills the same logical request twice
    // against our own account — invisible to the customer, real against our own COGS.
    let idempotency_key = format!("aegis-{}", uuid::Uuid::new_v4());

    let mut attempt = 0;
    loop {
        match provider
            .chat(
                &state.http,
                request,
                model,
                credential,
                timeout,
                Some(&idempotency_key),
            )
            .await
        {
            Ok(response) => return Ok(response),
            Err(e) => {
                attempt += 1;
                if attempt > fallback::MAX_RETRIES
                    || !fallback::is_retryable(&e)
                    || !retry_fits_deadline(&state.config, &e, timeout)
                {
                    return Err(e);
                }
                tokio::time::sleep(fallback::retry_delay(attempt)).await;
            }
        }
    }
}

/// Whether retrying after `error` can still finish before the request deadline.
///
/// A timed-out call retried with the same timeout needs that much time again. With the
/// 120 s reasoning timeout a retry could never finish inside the 180 s request deadline:
/// the deadline cancelled it mid-flight, so the timeout was never recorded, the half-open
/// probe was never settled, and the chain never reached its alternates (hotfix re-review).
/// Returning the timeout instead lets the circuit hear about it and the chain move on.
fn retry_fits_deadline(
    config: &crate::config::Config,
    error: &AegisError,
    timeout: Duration,
) -> bool {
    !matches!(error, AegisError::ProviderTimeout(_))
        || timeout.saturating_mul(2) < config.request_deadline
}

/// Whether a stream's first chunk reads like the model declining to answer.
///
/// The time-to-first-token gate in [`open_stream_with_fallback`] uses this to cascade to
/// the next candidate before anything reaches the client. A prefix check on one chunk is a
/// crude signal: it misses a refusal that streams word by word, and it flags "I cannot
/// stress enough…". That is why a hit only ever moves on to the next candidate, and why the
/// last candidate's reply is never screened at all.
pub(crate) fn looks_like_refusal(first_delta: &str) -> bool {
    let text = first_delta.trim_start();
    text.starts_with("I cannot") || text.starts_with("I am unable") || text.starts_with("As an AI")
}

/// The time limits for one streaming call to `model` (audit A-016).
///
/// The headers get the same provider timeout a non-streaming call gets as its whole
/// budget. After that, a stream is bounded by silence and by its total length, never by
/// a fixed deadline on its body. A reasoning model may go quiet for as long as it is
/// allowed to take to start answering, because that silence is the thinking the longer
/// timeout exists for; a shorter idle limit would cut exactly those requests.
pub(crate) fn stream_timeouts_for(config: &crate::config::Config, model: &str) -> StreamTimeouts {
    if is_reasoning_model(model) {
        StreamTimeouts {
            response: config.provider_timeout_reasoning,
            idle: config
                .stream_idle_timeout
                .max(config.provider_timeout_reasoning),
            max: config.stream_max_duration,
        }
    } else {
        StreamTimeouts {
            response: config.provider_timeout,
            idle: config.stream_idle_timeout,
            max: config.stream_max_duration,
        }
    }
}

/// Reasoning models think for far longer, and cutting them off at 30 seconds turns a
/// slow success into a billed failure.
pub(crate) fn is_reasoning_model(model: &str) -> bool {
    let bare = model.split_once('/').map(|(_, m)| m).unwrap_or(model);
    // The model's own id, also behind a vendor path (`openrouter/google/gemini-2.5-pro`).
    let last = model.rsplit('/').next().unwrap_or(model);
    bare.starts_with('o')
        || bare.contains("reasoner")
        || bare.contains("thinking")
        // GPT-5 onward and Gemini 2.5+ think silently before the first token too. Under
        // the 30 s ceiling a long reasoning turn was cut off and retried, each attempt
        // billed (hotfix review of LQ-001).
        || crate::providers::openai::is_reasoning_model(last)
        || crate::providers::google::is_thinking_model(last)
}

/// The organisation's key that dispatch spends for `provider_id`: its first for that
/// provider in `repo::list_credentials` order (oldest first). One function, so the
/// credential test records a provider listing only for the key requests actually go out
/// on (`management::test_provider`; fix round 2 review): an org can hold several keys per
/// provider, from projects with access to different models.
pub(crate) fn dispatch_credential<'a>(
    creds: &'a [crate::db::repo::ProviderCredential],
    provider_id: &str,
) -> Option<&'a crate::db::repo::ProviderCredential> {
    creds.iter().find(|c| c.provider == provider_id)
}

/// Find a credential for a provider: the organisation's own key first, ours second.
/// If the organisation has configured BYOK provider credentials, requests are strictly
/// scoped to their configured providers: missing credentials fail with a helpful error
/// rather than silently leaking into the server's shared key pool.
pub(crate) async fn resolve_credential(
    state: &AppState,
    auth: &AuthContext,
    provider_id: &str,
) -> Result<Credential> {
    let mut has_org_credentials = false;
    let mut configured_list = Vec::new();
    if let Some(pool) = state.db.as_ref() {
        if let Ok(creds) = crate::db::repo::list_credentials(pool, auth.org_id).await {
            if !creds.is_empty() {
                has_org_credentials = true;
                for c in &creds {
                    configured_list.push(c.provider.clone());
                }
                if let Some(stored) = dispatch_credential(&creds, provider_id).cloned() {
                    // Current master key first, then any previous one, so a rotation in
                    // progress never breaks a BYOK request (audit A-039).
                    let plaintext = state
                        .config
                        .master_keys()
                        .decrypt(crate::crypto::KeyScope::Global, &stored.encrypted_key)
                        .map_err(|_| {
                            // A credential that will not decrypt means the master key changed
                            // without its predecessor in AEGIS_MASTER_KEY_PREVIOUS. Say so
                            // plainly rather than surfacing an opaque crypto error.
                            AegisError::Internal(format!(
                                "stored credential for {provider_id} could not be decrypted"
                            ))
                        })?;
                    let key = String::from_utf8(plaintext).map_err(|_| AegisError::Crypto)?;
                    return Ok(match stored.base_url {
                        Some(base_url) => Credential::with_base_url(key, base_url),
                        None => Credential::new(key),
                    });
                }
            }
        }
    }

    if has_org_credentials {
        return Err(AegisError::BadRequest(format!(
            "No API key configured for provider '{provider_id}'. Your organisation has BYOK keys configured for: [{}]. Please add a {provider_id} key under Providers or request a model from your configured providers.",
            configured_list.join(", ")
        )));
    }

    state
        .shared_pool
        .next_credential(&state.config, provider_id)
}

/// Token counts for a response, estimating when the provider did not report them.
///
/// An estimate is always marked as such on the usage record, so a customer disputing an
/// invoice can see exactly which figures came from the provider and which did not.
pub(crate) fn resolve_usage(
    response: &NormalizedResponse,
    request: &NormalizedRequest,
) -> TokenUsage {
    if !response.usage.estimated && response.usage.total() > 0 {
        return response.usage;
    }
    TokenUsage {
        input_tokens: request.estimated_input_tokens(),
        // Four characters per token, the same approximation used for input.
        output_tokens: (response.content.chars().count() as u64 / 4).max(1),
        estimated: true,
        // An estimate cannot know what the provider's cache did, and inventing a discount
        // would under-bill. Estimated requests are priced entirely at the full input rate.
        ..Default::default()
    }
}

/// Load and parse the organisation's active routing policy.
/// Load the organisation's policy and apply the PII redaction its matching rules ask for.
///
/// Runs before every cache tier. Redacting after the lookup (as the pipeline did) hashed
/// raw PII into cache keys and sent it to the embedding API, and after redaction was
/// switched on an answer cached from the unredacted request was still served — live QA
/// got a raw email back from the exact cache with redaction on (LQ-023). Only rules whose
/// conditions match this request apply (LQ-024; audit A-031 for both).
///
/// Returns whether redaction applies, so a path that compresses afterwards redacts again:
/// compression strips terminal escape codes and collapses whitespace, which can turn text
/// the first pass could not match into text it can (hotfix final review).
pub(crate) async fn apply_pii_policy(
    state: &AppState,
    auth: &AuthContext,
    request: &mut NormalizedRequest,
    hint: RoutingHint,
) -> (Option<RoutingPolicy>, bool) {
    let (policy, redact, _) = apply_pii_policy_counted(state, auth, request, hint).await;
    (policy, redact)
}

pub(crate) async fn apply_pii_policy_counted(
    state: &AppState,
    auth: &AuthContext,
    request: &mut NormalizedRequest,
    hint: RoutingHint,
) -> (Option<RoutingPolicy>, bool, usize) {
    let policy = load_policy(state, auth).await;
    let mut redact = false;
    let mut count = 0;
    if let Some(policy) = policy.as_ref() {
        let context = policy_context_for(None, &request.model, auth, hint, request);
        if policy.redacts_pii_for(&context) {
            count = crate::engine::pii::redact_request_pii(request);
            redact = true;
        }
    }
    (policy, redact, count)
}

pub(crate) async fn load_policy(state: &AppState, auth: &AuthContext) -> Option<RoutingPolicy> {
    let cache_key = format!("aegis:policy:{}", auth.org_id);

    if let Some(raw) = state.store.get(&cache_key).await.ok().flatten() {
        return Some(RoutingPolicy::from_json(&raw));
    }

    let pool = state.db.as_ref()?;
    let stored = match crate::db::repo::find_active_policy(pool, auth.org_id).await {
        Ok(Some(stored)) => stored,
        Ok(None) => {
            // Cache "no policy" too: the policy is now read before the cache lookup, so an
            // org without one would otherwise pay a database round trip on every request,
            // cache hits included. create_policy/delete_policy invalidate this key.
            let _ = state
                .store
                .set_ex(&cache_key, "[]", std::time::Duration::from_secs(300))
                .await;
            return None;
        }
        Err(_) => return None,
    };

    let json = stored.rules.to_string();
    // Five-minute TTL: long enough to keep the database out of the hot path, short
    // enough that a policy change takes effect while the operator is still watching.
    let _ = state
        .store
        .set_ex(&cache_key, &json, std::time::Duration::from_secs(300))
        .await;

    Some(RoutingPolicy::from_json(&json))
}

/// The tier ceiling a plan imposes.
///
/// Free-tier traffic runs on our own pooled keys, so it is capped at cheap models. Paid
/// plans have no ceiling. Callers pass the org's effective plan
/// (`Config::effective_plan`), never the deployment environment (audit A-006).
pub fn plan_tier_ceiling(plan: &str) -> Option<crate::types::ModelTier> {
    match plan {
        "free" => Some(crate::types::ModelTier::Cheap),
        _ => None,
    }
}

/// Whether a semantic-cache lookup is worth paying an embedder's latency for.
///
/// A **local** embedder is always worth it: no network hop, so there is no cost to weigh
/// against. A **remote** embedder is a real round trip — a hosted embedding endpoint is
/// typically 100-300ms — stacked in front of whatever provider call it might avoid, so it
/// is offered only when both are true: the operator has explicitly opted in
/// (`AEGIS_SEMANTIC_CACHE_ALLOW_REMOTE_EMBEDDING`, `false` by default — this must never
/// change behaviour for a deployment that hasn't asked for it), and the request is not
/// `Simple`. A simple request already routes to the cheapest capable model; there is little
/// left to save and no reason to add a guaranteed 100ms+ on the chance of finding out.
///
/// This is what makes semantic caching reachable at all on a deployment that has not
/// provisioned a local embedding model — before this, `is_local()` alone gated it, and the
/// only embedder this codebase can construct that satisfies `is_local()` needs an ONNX
/// model this project has never actually provisioned in any environment. The feature was
/// real, tested, and wired end to end, and had still never fired once outside a test.
pub(crate) fn semantic_lookup_worth_it(
    embedder_is_local: bool,
    allow_remote: bool,
    complexity: Complexity,
) -> bool {
    embedder_is_local || (allow_remote && complexity != Complexity::Simple)
}

// ---------------------------------------------------------------------------
// HTTP handlers
// ---------------------------------------------------------------------------

/// `POST /api/v1/inspect` — temporary DPDP/policy dry-run inspection endpoint.
///
/// Gated behind `AEGIS_DEBUG_INSPECT_PROMPT=true` (returns 404 otherwise). Runs auth,
/// validation, PII redaction, routing (for any smart-routing mode or explicit model), and
/// compression without calling an upstream provider or recording usage/billing.
pub async fn inspect_chat(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !state.config.debug_inspect_prompt {
        return AegisError::NotFound("not found".into()).into_response();
    }
    match handle_inspect(&state, &headers, body).await {
        Ok(value) => (StatusCode::OK, Json(value)).into_response(),
        Err(error) => error.into_response(),
    }
}

async fn handle_inspect(
    state: &AppState,
    headers: &HeaderMap,
    body: axum::body::Bytes,
) -> Result<serde_json::Value> {
    let token = auth::extract_bearer(headers).ok_or_else(|| {
        AegisError::Unauthorized(
            "missing API key. Send it as: Authorization: Bearer aegis_sk_...".into(),
        )
    })?;
    let auth_context = auth::authenticate_api_key(state, &token).await?;
    residency::enforce(&state.config.region, &auth_context.region)?;
    let limit = rate_limit::check(state.store.as_ref(), &auth_context, &state.config).await?;
    if !limit.allowed {
        return Err(limit.into_error());
    }
    if body.len() > state.config.max_body_bytes {
        return Err(AegisError::PayloadTooLarge);
    }
    let mut request: NormalizedRequest = serde_json::from_slice(&body)
        .map_err(|e| AegisError::BadRequest(format!("invalid request body: {e}")))?;
    if request.messages.is_empty() {
        return Err(AegisError::BadRequest(
            "messages must contain at least one message".into(),
        ));
    }
    check_model_name(&request.model)?;
    crate::routes::request_checks::check_request(state, &auth_context, &request, "/v1/inspect")
        .await?;
    clamp_max_tokens(&mut request, state.config.max_tokens_per_request);
    let hint = RoutingHint::resolve(
        headers
            .get("x-aegis-routing-hint")
            .and_then(|v| v.to_str().ok()),
        auth_context.default_routing_mode.as_deref(),
    );
    inspect_normalized(state, &auth_context, request, hint).await
}

pub(crate) async fn inspect_normalized(
    state: &AppState,
    auth: &AuthContext,
    mut request: NormalizedRequest,
    hint: RoutingHint,
) -> Result<serde_json::Value> {
    let choice = crate::routes::pipeline_v2::choose_strategy(&state.config, auth.org_id, &request);
    if choice.serve_v2 {
        return crate::routes::pipeline_v2::inspect(state, auth, request, hint, choice).await;
    }

    let requested_model = request.model.clone();
    let (policy, redact_pii, mut redactions_count) =
        apply_pii_policy_counted(state, auth, &mut request, hint).await;

    let compressor_config = if auth.zero_retention {
        CompressorConfig::disabled()
    } else {
        CompressorConfig::default()
    };
    let compression = compressor::compress(&mut request, &compressor_config);
    if redact_pii {
        redactions_count += crate::engine::pii::redact_request_pii(&mut request);
    }

    let reach = load_org_reach(state, auth.org_id, &auth.plan).await;
    let inputs = RoutingInputs {
        hint,
        policy: policy.as_ref(),
        team: auth.team_name.clone(),
        user: auth.user_email.clone(),
        allowed_models: auth.allowed_models.clone(),
        plan_tier_ceiling: reach.plan_ceiling,
        budget_headroom_mc: None,
        bandit: Some(state.bandit.as_ref()),
        affinity_model: None,
        configured_providers: reach.configured_providers.clone(),
        evidence: Some(&reach.evidence),
        pooled_keys: reach.on_pooled_keys(),
    };
    let router = Router::with_classifier(Classifier::new());
    let pricing = state.pricing();
    let decision = router.route(&request, &pricing, &state.health, &inputs)?;
    let classification = router.classify(&request);
    let policy_ctx = policy_context_for(
        Some(classification.complexity),
        &requested_model,
        auth,
        hint,
        &request,
    );
    let routing_mode = inspect_routing_mode(
        &requested_model,
        hint,
        None,
        decision.reason,
        policy.as_ref(),
        &policy_ctx,
    );
    Ok(build_inspect_json(
        "dry_run",
        false,
        None,
        &requested_model,
        &decision.served_model,
        &decision.provider,
        &choice.header_value(),
        routing_mode,
        decision.reason.as_str(),
        &decision.explanation,
        policy_inspect_json(policy.as_ref(), redact_pii, redactions_count, &policy_ctx),
        serde_json::json!({
            "action": if compression.tokens_saved() > 0 { "compressed" } else { "none" },
            "tokens_before": compression.tokens_before,
            "tokens_after": compression.tokens_after,
            "tokens_saved": compression.tokens_saved(),
        }),
        &request,
    ))
}

/// `POST /v1/chat/completions`
pub async fn chat_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    match handle_chat(&state, &headers, body).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

async fn handle_chat(
    state: &AppState,
    headers: &HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response> {
    // ---- [1] Authentication ------------------------------------------------------
    let token = auth::extract_bearer(headers).ok_or_else(|| {
        AegisError::Unauthorized(
            "missing API key. Send it as: Authorization: Bearer aegis_sk_...".into(),
        )
    })?;
    let auth_context = auth::authenticate_api_key(state, &token).await?;

    // ---- [1b] Data residency ------------------------------------------------------
    // An organisation pinned to a region must never be served by an instance running
    // elsewhere -- the backstop that makes a misrouted request fail loudly instead of
    // quietly processing data in the wrong jurisdiction. Checked right after identity is
    // established, before anything else touches this request.
    if let Err(e) = residency::enforce(&state.config.region, &auth_context.region) {
        record_rejection(
            state,
            &auth_context,
            "/v1/chat/completions",
            403,
            "region_mismatch",
        )
        .await;
        return Err(e);
    }

    // ---- [2] Rate limiting -------------------------------------------------------
    let limit = rate_limit::check(state.store.as_ref(), &auth_context, &state.config).await?;
    if !limit.allowed {
        state.metrics.record_rate_limited(limit.scope);
        record_rejection(
            state,
            &auth_context,
            "/v1/chat/completions",
            429,
            "rate_limit_exceeded",
        )
        .await;
        return Err(limit.into_error());
    }

    // ---- [4] Parse ---------------------------------------------------------------
    // Parsing moved ahead of the budget check, which the pipeline numbering has as [3].
    // The budget check reserves a *projected* cost rather than only reading a counter (see
    // `middleware::budget`), and a projection needs the model and the prompt — both of
    // which only exist after parsing. Parsing has no side effects and no external I/O, so
    // the only thing the swap changes is that a request too malformed to price is refused
    // for being malformed rather than for a budget it was never measured against.
    if body.len() > state.config.max_body_bytes {
        return Err(AegisError::PayloadTooLarge);
    }
    let mut request: NormalizedRequest = serde_json::from_slice(&body)
        .map_err(|e| AegisError::BadRequest(format!("invalid request body: {e}")))?;

    if request.messages.is_empty() {
        return Err(AegisError::BadRequest(
            "messages must contain at least one message".into(),
        ));
    }
    check_model_name(&request.model)?;

    // ---- [4a] Validation and retired models (LQ-040, LQ-036) -------------------------
    // The caller's mistake, refused before any budget is reserved or provider called.
    crate::routes::request_checks::check_request(
        state,
        &auth_context,
        &request,
        "/v1/chat/completions",
    )
    .await?;

    // ---- [4b] Token circuit breaker -------------------------------------------------
    // Before the budget reservation below, deliberately: the reservation projects cost
    // from `max_tokens`, so clamping first means the projection reflects the bound that
    // will actually be enforced rather than whatever the client sent (or didn't send —
    // an absent `max_tokens` is the more dangerous case, not the safer one). Also covers
    // both branches below (`stream_chat` and `execute_with_headroom`) from one call site,
    // since streaming has its own separate pipeline that never reaches the second, later
    // clamp inside `execute_with_headroom`.
    if clamp_max_tokens(&mut request, state.config.max_tokens_per_request) {
        tracing::info!(
            org_id = %auth_context.org_id,
            ceiling = state.config.max_tokens_per_request,
            "token circuit breaker: clamped max_tokens for this request"
        );
    }

    let hint = RoutingHint::resolve(
        headers
            .get("x-aegis-routing-hint")
            .and_then(|v| v.to_str().ok()),
        auth_context.default_routing_mode.as_deref(),
    );

    let inspect_mode = InspectMode::from_headers(headers, state.config.debug_inspect_prompt);
    if inspect_mode == InspectMode::DryRun {
        let inspected = inspect_normalized(state, &auth_context, request, hint).await?;
        return Ok((StatusCode::OK, Json(inspected)).into_response());
    }

    // ---- [3] Budget --------------------------------------------------------------
    let (reservation, headroom) =
        match reserve_budget(state, &auth_context, &request, "/v1/chat/completions").await? {
            Ok(granted) => granted,
            Err(error) => return Err(error),
        };

    // Per-request cache control (LQ-022): the live QA had no way to ask for a fresh
    // answer. Read here, where the headers are, and carried through the pipeline.
    let cache_control = crate::cache::v2::CacheControl::from_headers(headers);

    if request.stream {
        return stream_chat(
            state,
            &auth_context,
            request,
            hint,
            reservation,
            cache_control,
        )
        .await;
    }

    // ---- [5]-[9] Pipeline --------------------------------------------------------
    // Kept before the move so a failure can still say which model was asked for (LQ-020).
    let requested_model = request.model.clone();
    let outcome = match execute_with_headroom_inspect(
        state,
        &auth_context,
        request,
        hint,
        headroom,
        cache_control,
        inspect_mode == InspectMode::Live,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(e) => {
            // The request never produced a billable response, so give the projection back
            // rather than leaving it held against the customer's ceiling until it expires.
            reservation.release(state.store.as_ref()).await;
            // And record it. A failure inside the pipeline — every provider down, the
            // model retired, the context longer than anything available — used to
            // return here having written nothing, so the request was absent from the
            // request log and from analytics entirely: the customer saw an error their
            // dashboard said never happened (LQ-020). `UsageEvent::rejected` carries no
            // cost and is not billable, so this adds the row without touching money.
            record_rejection_for_model(
                state,
                &auth_context,
                &requested_model,
                "/v1/chat/completions",
                e.status().as_u16(),
                e.error_type(),
            )
            .await;
            return Err(e);
        }
    };

    // ---- [10] Usage emission (non-blocking) --------------------------------------
    let mut event = outcome.usage_event(&auth_context, 200, &state.config.region);
    // Hand the held projection to `emit`, which applies the correction to the real cost.
    // `reserved_mc`/`reserved_tokens` are how it knows this request's projection is already
    // in the counters. `reserved_tokens()` must be read before `commit()` consumes the
    // reservation.
    event.reserved_tokens = reservation.reserved_tokens();
    event.reserved_mc = reservation.commit();
    // Only count a request as metered when it was actually persisted. Incrementing this
    // unconditionally (the previous behaviour) meant the "metering completeness" metric
    // and dashboard panel could never detect the one failure mode they exist to catch —
    // see the identical fix and full reasoning in stream_chat, a few hundred lines below.
    match usage::emit(state.store.as_ref(), &event).await {
        Ok(_) => state.metrics.record_usage_event(),
        Err(e) => tracing::error!(
            request_id = %outcome.request_id,
            org_id = %auth_context.org_id,
            error = %e,
            "usage event lost: request was served and is billable, but could not be \
             persisted"
        ),
    }
    state.metrics.record_request("/v1/chat/completions", 200);
    state
        .metrics
        .record_overhead_ms(outcome.gateway_overhead_ms);
    state
        .metrics
        .record_latency_ms(outcome.total_latency_ms as f64);

    // ---- [11] Respond ------------------------------------------------------------
    let mut body = to_openai_response(&outcome);
    if let Some(inspect) = outcome.annotations.inspect.as_ref() {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("aegis_inspect".to_string(), inspect.clone());
        }
    }
    let mut response = (StatusCode::OK, Json(body)).into_response();
    for (name, value) in outcome.headers() {
        response.headers_mut().insert(name, value);
    }
    for (name, value) in limit.headers() {
        if let Ok(value) = HeaderValue::from_str(&value) {
            if let Ok(name) = HeaderName::from_bytes(name.as_bytes()) {
                response.headers_mut().insert(name, value);
            }
        }
    }
    Ok(response)
}

/// Streaming variant.
///
/// Chunks are forwarded to the client as they arrive; usage is captured from the final
/// chunk and metered after the stream completes. Principle 2 holds for streams too: the
/// usage event is owned by a `routes::stream_meter::StreamMeter`, not by code after the
/// stream's loop, so a client that disconnects mid-stream — which drops the body before
/// that code runs — is still billed for its prompt and for the output delivered, flagged
/// as an estimate with `error_type: client_disconnected`.
///
/// # Where failover is and is not possible
///
/// Opening the upstream stream is retried and failed over exactly like a non-streaming
/// call: until the first byte reaches the client, nothing is observable and a different
/// provider can serve the request transparently. Once bytes have been sent, the response
/// is committed — a second provider would produce a different continuation of a partly
/// delivered answer, which is worse than an honest error. So a mid-stream failure ends the
/// stream with an error event, and is recorded as a failure against the provider's circuit
/// breaker so the *next* request routes around it.
///
/// That health recording is new. Before it, neither streaming entry point called
/// `record_success` or `record_failure` at all, so a provider failing every streaming
/// request could never trip its own circuit — on the endpoint built for streaming-heavy
/// clients. Found in the enterprise readiness audit.
#[allow(clippy::too_many_arguments)]
async fn stream_chat(
    state: &AppState,
    auth_context: &AuthContext,
    request: NormalizedRequest,
    hint: RoutingHint,
    reservation: budget::Reservation,
    cache_control: crate::cache::v2::CacheControl,
) -> Result<Response> {
    // A-051: the free-tier monthly allowance holds on streams too. It was checked only in
    // `execute_with_headroom`, so a Free organisation past its allowance kept being served
    // as long as it asked for a stream.
    if let Err(e) = crate::routes::pipeline_v2::enforce_free_tier(state, auth_context).await {
        reservation.release(state.store.as_ref()).await;
        // Recorded, so a Free organisation can see in its own dashboard that it hit the
        // allowance rather than only receiving a 402 (LQ-020).
        record_rejection_for_model(
            state,
            auth_context,
            &request.model,
            "/v1/chat/completions",
            e.status().as_u16(),
            e.error_type(),
        )
        .await;
        return Err(e);
    }
    let choice =
        crate::routes::pipeline_v2::choose_strategy(&state.config, auth_context.org_id, &request);
    if choice.serve_v2 {
        return crate::routes::pipeline_v2::stream_chat(
            state,
            auth_context,
            request,
            hint,
            reservation,
            choice,
            cache_control,
        )
        .await;
    }
    legacy_stream_chat(
        state,
        auth_context,
        request,
        hint,
        reservation,
        choice,
        cache_control,
    )
    .await
}

/// What a streaming cache lookup found.
pub(crate) enum StreamLookup {
    /// Served (and metered) from cache, replayed as SSE.
    Hit(Response),
    /// Nothing usable: the reservation back, and the fingerprint to store the answer under.
    Miss {
        reservation: budget::Reservation,
        fingerprint: fingerprint::Fingerprint,
    },
}

/// The exact tiers and the semantic tier for an OpenAI-shaped stream, replayed as SSE on a
/// hit. The **legacy** streaming lookup only, reached from `legacy_stream_chat`: since
/// track R stage 2 the v2 streaming paths call `pipeline_v2::stream_cache_v2` instead,
/// which runs after planning so admission can compare the stored answer's model with the
/// planned one.
///
/// Over 80% of agent and IDE traffic is streaming; before this, streaming requests were
/// structurally excluded from every cache tier. A hit is replayed as a valid SSE stream
/// with sub-millisecond time-to-first-token — and, unlike the first cut of this path,
/// fully metered: $0 actual cost, the whole baseline as savings, and a usage record,
/// exactly like the non-streaming hit path (Principle 2).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_cache_lookup(
    state: &AppState,
    auth_context: &AuthContext,
    request: &NormalizedRequest,
    request_id: Uuid,
    requested_model: &str,
    reservation: budget::Reservation,
    affinity_key: Option<String>,
    strategy: Option<String>,
    cache_control: crate::cache::v2::CacheControl,
) -> StreamLookup {
    let request_fingerprint = fingerprint::compute(request, auth_context.org_id);
    // LQ-022 on the legacy streaming arm, as on the non-streaming one.
    if cache_control.skip_lookup {
        state.metrics.record_cache("bypass");
        return StreamLookup::Miss {
            reservation,
            fingerprint: request_fingerprint,
        };
    }
    let smart_caching_enabled = state.config.effective_plan(&auth_context.plan) != "free";
    // LQ-034: a replayed stream carries usage in the live path's shape (commit 4e04e4e).
    let client_wants_usage = request.wants_stream_usage();

    let replay = |outcome: PipelineOutcome,
                  response: NormalizedResponse,
                  served_model: String,
                  reservation: budget::Reservation| async move {
        // Meter the hit before returning: a free request is still a request (Principle
        // 2). The first cut of the streaming cache returned the SSE body with nothing
        // but two metric counters — invisible to billing, dashboards, and the savings
        // proof that is the product.
        let mut outcome = outcome;
        outcome.annotations.strategy = strategy;
        let mut event = outcome.usage_event(auth_context, 200, &state.config.region);
        event.reserved_tokens = reservation.reserved_tokens();
        event.reserved_mc = reservation.commit();
        match usage::emit(state.store.as_ref(), &event).await {
            Ok(_) => state.metrics.record_usage_event(),
            Err(e) => tracing::error!(
                request_id = %request_id,
                org_id = %auth_context.org_id,
                error = %e,
                "usage event lost: streaming cache hit served, but could not be persisted"
            ),
        }
        state.metrics.record_request("/v1/chat/completions", 200);
        state
            .metrics
            .record_overhead_ms(outcome.gateway_overhead_ms);
        state
            .metrics
            .record_latency_ms(outcome.total_latency_ms as f64);

        let sse_chunks = crate::cache::streaming::StreamReplayer::to_sse_chunks(
            &response,
            &request_id,
            &served_model,
            client_wants_usage,
        );
        let sse_stream = async_stream::stream! {
            for chunk in sse_chunks {
                yield Ok::<_, std::convert::Infallible>(chunk);
            }
        };
        let body = Body::from_stream(sse_stream);
        let mut http = (StatusCode::OK, body).into_response();
        http.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream; charset=utf-8"),
        );
        http.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        // The full X-Aegis-* header set (cache/model/cost/savings/requested-model), the
        // same one the non-streaming hit path emits — not a hand-picked subset.
        for (name, value) in outcome.headers() {
            http.headers_mut().insert(name, value);
        }
        http
    };

    // ---- [5a-Streaming] Exact cache: tiered lookup, replayed as SSE -----------------
    if let Some((hit, tier)) =
        tiered_exact_lookup(state, auth_context, request, &request_fingerprint).await
    {
        // Repeat-driven durable promotion, exactly as the non-streaming path does it:
        // an L1/Redis hit proves the fingerprint repeats, a durable hit needs nothing.
        if smart_caching_enabled && tier != ExactTier::Durable {
            if let Some(pool) = state.db.as_ref() {
                let _ = DurableCache::new(
                    pool,
                    state.config.master_keys(),
                    state.config.durable_cache_ttl_days,
                )
                .promote(
                    request_fingerprint.as_str(),
                    auth_context.org_id,
                    auth_context.zero_retention,
                    &hit.response,
                    &hit.served_model,
                )
                .await;
            }
        }

        let clock = OverheadClock::start();
        let outcome = cache_hit_outcome(
            state,
            request_id,
            requested_model.to_string(),
            hit.response.clone(),
            hit.served_model.clone(),
            auth_context,
            plan_tier_ceiling(state.config.effective_plan(&auth_context.plan)),
            CacheOutcome::Exact,
            tier.explanation().to_string(),
            &clock,
        );
        return StreamLookup::Hit(
            replay(outcome, hit.response, hit.served_model, reservation).await,
        );
    }

    // ---- [5b-Streaming] Semantic cache: lookup replayed as SSE ----------------------
    let semantic_classification = Classifier::new().classify(request);
    if smart_caching_enabled
        && !auth_context.zero_retention
        && fingerprint::cacheability(request, auth_context.zero_retention).is_cacheable()
        && request.messages.len() <= SEMANTIC_MAX_CONVERSATION_MESSAGES
        // Tool traffic is not semantically cacheable (LQ-047, A-005).
        && !semantic::carries_tool_traffic(request)
        && (state.config.semantic_cache_evaluate_all
            || semantic_lookup_worth_it(
                state.embedder.is_local(),
                state.config.semantic_cache_allow_remote_embedding,
                semantic_classification.complexity,
            ))
    {
        let text = semantic::embedding_text(request);
        if let Some(embedding) = state.embedder.embed(auth_context.org_id, &text).await {
            let domain = semantic_classification.domain;
            let semantic_cache = SemanticCache::with_domain(
                state.semantic_store.as_ref(),
                state.config.semantic_similarity_threshold,
                domain,
            );
            let semantic_context = semantic::SemanticContext::of(
                request,
                affinity_key.clone(),
                state.embedder.model_id(),
            );
            if let Ok(Some(hit)) = semantic_cache
                .get(
                    &embedding,
                    auth_context.org_id,
                    auth_context.zero_retention,
                    &semantic_context,
                    state.config.semantic_cache_ttl,
                )
                .await
            {
                tiered_exact_store(
                    state,
                    auth_context,
                    request,
                    &request_fingerprint,
                    &hit.entry.response,
                    &hit.entry.served_model,
                )
                .await;

                let clock = OverheadClock::start();
                let outcome = cache_hit_outcome(
                    state,
                    request_id,
                    requested_model.to_string(),
                    hit.entry.response.clone(),
                    hit.entry.served_model.clone(),
                    auth_context,
                    plan_tier_ceiling(state.config.effective_plan(&auth_context.plan)),
                    CacheOutcome::Semantic,
                    format!(
                        "served from Aegis's semantic cache — a differently-worded version \
                         was answered earlier (cosine similarity {:.3})",
                        hit.similarity
                    ),
                    &clock,
                );
                return StreamLookup::Hit(
                    replay(
                        outcome,
                        hit.entry.response,
                        hit.entry.served_model,
                        reservation,
                    )
                    .await,
                );
            }
        }
    }

    StreamLookup::Miss {
        reservation,
        fingerprint: request_fingerprint,
    }
}

/// How a stream's end is reported to provider health and routing feedback.
pub(crate) enum StreamFinish {
    /// The legacy per-provider breaker.
    Legacy,
    /// Routing v2's per-credential health book and per-org feedback book.
    /// Boxed: the observation carries the task profile, far larger than `Legacy`.
    V2(Box<crate::routes::pipeline_v2::StreamObservation>),
}

/// The `x-aegis-compression-*` headers a stream sends up front.
pub(crate) struct CompressionHeaders {
    pub before: u64,
    pub after: u64,
    pub saved: u64,
    pub ratio_percent: f64,
}

/// Everything the streaming body needs once an upstream stream is open. Built by the legacy
/// and v2 paths alike, so the SSE forwarding and the metering after it exist once.
pub(crate) struct StreamSetup {
    pub request_id: Uuid,
    pub started: Instant,
    pub overhead_ms: f64,
    pub requested_model: String,
    pub served_model: String,
    pub provider_id: String,
    pub ttft_ms: f64,
    /// The request as sent upstream: stored in the cache, and the source of the regret
    /// record.
    pub request: NormalizedRequest,
    /// Where the assembled answer goes when the stream finishes.
    pub store: StreamStoreTarget,
    pub complexity: Option<f32>,
    pub complexity_band: Complexity,
    pub routing_reason: RoutingReason,
    /// `x-aegis-routing`.
    pub routing_header: &'static str,
    pub explanation: Vec<String>,
    pub tokens_saved_by_compression: u64,
    pub techniques_fired: Option<serde_json::Value>,
    pub compression_headers: Option<CompressionHeaders>,
    /// The plan ceiling the savings baseline is held to (`None` on the legacy stream path,
    /// as it always was there).
    pub baseline_ceiling: Option<crate::types::ModelTier>,
    pub reservation: budget::Reservation,
    pub finish: StreamFinish,
    pub annotations: RoutingAnnotations,
    pub regret_v2: Option<crate::engine::regret::RegretV2>,
    /// A substitution nobody chose (`RoutingDecision::forced_substitution`): billed with no
    /// savings and no savings fee.
    pub forced_substitution: bool,
    /// Candidates opened and abandoned before this one served (release 2a), added to the
    /// usage event as estimated cost.
    pub abandoned: AbandonedAttempts,
}

/// Where a completed stream's answer is stored.
pub(crate) enum StreamStoreTarget {
    /// The legacy exact tiers, under this v1 fingerprint, unless the caller asked for no
    /// store (LQ-022).
    Legacy(fingerprint::Fingerprint, crate::cache::v2::CacheControl),
    /// Cache v2 ([`crate::cache::v2::engine::store_stream`]), which applies its own
    /// admission rules — including refusing an answer whose stream never reported a
    /// finish reason (A-011).
    V2(Box<crate::cache::v2::engine::StreamStore>),
}

/// The legacy streaming pipeline, unchanged in behaviour: compression first, then regret,
/// PII, the cache tiers, the legacy router and its fallback chain.
#[allow(clippy::too_many_arguments)]
async fn legacy_stream_chat(
    state: &AppState,
    auth_context: &AuthContext,
    request: NormalizedRequest,
    hint: RoutingHint,
    reservation: budget::Reservation,
    choice: crate::routes::pipeline_v2::StrategyChoice,
    cache_control: crate::cache::v2::CacheControl,
) -> Result<Response> {
    let started = Instant::now();
    let request_id = Uuid::new_v4();
    let requested_model = request.model.clone();

    // Context compression: runs identically on streaming traffic as non-streaming traffic
    let mut request = request;
    let compressor_config = if auth_context.zero_retention {
        CompressorConfig::disabled()
    } else {
        CompressorConfig::default()
    };
    let compression = compressor::compress(&mut request, &compressor_config);

    // Regret detection: check if client re-prompted after a recent downgrade
    if let Some(user_msg) = request.last_user_message() {
        let subject = crate::engine::regret::RegretSubject::of(
            auth_context.org_id,
            auth_context.user_id,
            auth_context.api_key_id,
        );
        if let Some((band, penalized_model, penalized_cost)) = state
            .regret_detector
            .check_and_consume_regret_distributed(Some(state.store.as_ref()), &subject, &user_msg)
            .await
        {
            state.bandit.record(
                band,
                &penalized_model,
                false,
                MicroCents::ZERO,
                penalized_cost,
            );
            tracing::info!(
                org_id = %auth_context.org_id,
                penalized_model = %penalized_model,
                band = %band.as_str(),
                "regret detected: streaming re-prompt; penalized bandit arm"
            );
        }
    }

    // ---- [5-Streaming] PII redaction, before any cache tier sees the request -------
    // stream_chat compresses before this point, so this single pass already sees the
    // compressed text; no second pass is needed here.
    let (policy, _) = apply_pii_policy(state, auth_context, &mut request, hint).await;

    // Conversation affinity: keep multi-turn conversations pinned to the warm model in Redis
    let affinity_key = conversation_affinity_key(auth_context.org_id, &request);

    // ---- [5a/5b-Streaming] Exact and semantic cache, replayed as SSE ----------------
    let (reservation, request_fingerprint) = match stream_cache_lookup(
        state,
        auth_context,
        &request,
        request_id,
        &requested_model,
        reservation,
        affinity_key.clone(),
        Some(choice.header_value()),
        cache_control,
    )
    .await
    {
        StreamLookup::Hit(response) => return Ok(response),
        StreamLookup::Miss {
            reservation,
            fingerprint,
        } => (reservation, fingerprint),
    };

    let affinity_model = if let Some(ref key) = affinity_key {
        state.store.get(key).await.ok().flatten()
    } else {
        None
    };

    let reach = load_org_reach(state, auth_context.org_id, &auth_context.plan).await;
    let configured_providers = reach.configured_providers.clone();
    let plan_ceiling = reach.plan_ceiling;
    let inputs = RoutingInputs {
        hint,
        policy: policy.as_ref(),
        team: auth_context.team_name.clone(),
        user: auth_context.user_email.clone(),
        allowed_models: auth_context.allowed_models.clone(),
        plan_tier_ceiling: plan_ceiling,
        budget_headroom_mc: None,
        bandit: Some(state.bandit.as_ref()),
        affinity_model,
        configured_providers: configured_providers.clone(),
        evidence: Some(&reach.evidence),
        pooled_keys: reach.on_pooled_keys(),
    };
    let router = Router::with_classifier(Classifier::new());
    let decision = match router.route(&request, &state.pricing(), &state.health, &inputs) {
        Ok(decision) => decision,
        Err(e) => {
            reservation.release(state.store.as_ref()).await;
            // A streaming request that cannot be routed at all left no row either (LQ-020).
            record_rejection_for_model(
                state,
                auth_context,
                &request.model,
                "/v1/chat/completions",
                e.status().as_u16(),
                e.error_type(),
            )
            .await;
            return Err(e);
        }
    };

    // Shadow mode: the v2 plan for the same request, computed and recorded, never called.
    let shadow = if choice.shadow() {
        crate::routes::pipeline_v2::shadow_plan(
            state,
            auth_context,
            &request,
            hint,
            None,
            policy.clone(),
            &decision.served_model,
        )
        .await
    } else {
        None
    };

    let requested_provider = state
        .pricing()
        .get(&requested_model)
        .map(|m| m.provider.clone())
        .unwrap_or_else(|| decision.provider.clone());
    let chain = FallbackChain::build_scoped(
        &decision.served_model,
        &decision.provider,
        &chain_tail(state, &decision, &requested_model, &reach),
        &requested_provider,
        &alternates_for(
            state,
            &request,
            &decision,
            configured_providers.as_ref(),
            auth_context.allowed_models.as_ref(),
            Some(&reach.evidence),
        ),
        auth_context.allowed_models.as_deref(),
    );

    let opened =
        match open_stream_with_fallback(state, auth_context, &request, &chain, &reach).await {
            Ok(opened) => opened,
            Err(e) => {
                // Nothing was streamed, so nothing is billable. Give the projection back.
                reservation.release(state.store.as_ref()).await;
                // Still record it: a stream that never opened — every provider down, the
                // model gone — produced no row, so the failure was invisible to the
                // customer's own dashboard (LQ-020).
                record_rejection_for_model(
                    state,
                    auth_context,
                    &request.model,
                    "/v1/chat/completions",
                    e.status().as_u16(),
                    e.error_type(),
                )
                .await;
                return Err(e);
            }
        };

    let overhead_ms = started.elapsed().as_secs_f64() * 1_000.0;

    let StreamAttempt {
        upstream,
        model_id: served_model,
        provider_id,
        used_fallback,
        ttft_ms,
        first_failure,
        abandoned,
    } = opened;

    // Pin or refresh the conversation affinity in Redis (30m sliding TTL)
    if let Some(ref key) = affinity_key {
        let _ = state
            .store
            .set_ex(key, &served_model, std::time::Duration::from_secs(1800))
            .await;
    }

    let classification = router.classify(&request);
    let complexity = decision.complexity_score.or(Some(classification.score));
    let mut explanation = decision.explanation.clone();
    let routing_reason = if used_fallback {
        explanation.clear();
        explanation.push(match &first_failure {
            Some((failed, class)) => format!(
                "{failed} failed upstream ({class}); served by failover candidate {served_model} ({provider_id})"
            ),
            None => format!(
                "{} was unavailable (circuit open or no credential); served by failover candidate {served_model} ({provider_id})",
                decision.served_model
            ),
        });
        RoutingReason::Fallback
    } else {
        decision.reason
    };
    // Recorded here, after failover has resolved, rather than at selection time. The
    // non-streaming path had the same bug: `record_routing` ran before the fallback chain
    // executed, so the one aggregate an SRE would alert on -- "how often are we falling
    // back" -- could structurally never show a fallback.
    state
        .metrics
        .record_routing(routing_reason.as_str(), &served_model);

    let mut annotations = RoutingAnnotations {
        strategy: Some(choice.header_value()),
        ..RoutingAnnotations::default()
    };
    if let Some(shadow) = shadow {
        explanation.push(shadow.explanation());
        annotations.decision = Some(shadow.record(&choice));
    }

    let setup = StreamSetup {
        request_id,
        started,
        overhead_ms,
        requested_model,
        served_model,
        provider_id,
        ttft_ms,
        store: StreamStoreTarget::Legacy(request_fingerprint, cache_control),
        complexity,
        complexity_band: decision
            .complexity_score
            .map(Complexity::from_score)
            .unwrap_or(Complexity::Medium),
        routing_reason,
        routing_header: decision.reason.as_str(),
        explanation,
        tokens_saved_by_compression: compression.tokens_saved(),
        techniques_fired: techniques_fired_json(&compression),
        compression_headers: (compression.tokens_saved() > 0).then(|| CompressionHeaders {
            before: compression.tokens_before,
            after: compression.tokens_after,
            saved: compression.tokens_saved(),
            ratio_percent: compression.savings_percent(),
        }),
        baseline_ceiling: None,
        reservation,
        finish: StreamFinish::Legacy,
        annotations,
        regret_v2: None,
        forced_substitution: decision.forced_substitution
            || fallback_answered_for_a_named_model(&decision, used_fallback),
        abandoned,
        request,
    };
    Ok(serve_openai_stream(state, auth_context, setup, upstream))
}

/// Forward an open upstream stream to an OpenAI-shaped client, then meter it.
///
/// The SSE body and the metering after it, shared by the legacy and v2 streaming paths.
pub(crate) fn serve_openai_stream(
    state: &AppState,
    auth_context: &AuthContext,
    setup: StreamSetup,
    upstream: crate::providers::ChunkStream,
) -> Response {
    let StreamSetup {
        request_id,
        started,
        overhead_ms,
        requested_model,
        served_model,
        provider_id,
        ttft_ms,
        request: request_for_stream,
        store: store_target,
        complexity,
        complexity_band: decision_complexity_band,
        routing_reason,
        routing_header,
        explanation,
        tokens_saved_by_compression,
        techniques_fired,
        compression_headers,
        baseline_ceiling,
        reservation,
        finish,
        annotations,
        regret_v2,
        forced_substitution,
        abandoned,
    } = setup;
    // The model that actually opened, which after a failover is not the router's pick.
    // The header used `decision.served_model` while the usage record used this, so the two
    // disagreed whenever a stream failed over (hotfix review).
    let served_model_header = served_model.clone();
    let state_for_stream = state.clone();
    let auth_for_stream = auth_context.clone();
    let estimated_input = request_for_stream.estimated_input_tokens();
    let strategy_header = annotations.strategy.clone();
    let explanation_header = annotations
        .decision
        .as_ref()
        .filter(|d| d.get("arm").and_then(|a| a.as_str()) == Some("v2"))
        .map(|_| header_safe(&explanation.join("; ")));
    let degraded = annotations.degraded;
    let escalated = annotations.escalated;
    // The compression component of the stored savings split. The three components were
    // never set on the streaming paths, so `usage_summary`'s `SUM(compression_savings_mc)`
    // and the dashboard's savings breakdown read $0 for every streamed request while the
    // `x-aegis-compression-*` headers reported the saving (track R review round 5). An
    // estimate, as on the non-streaming path, and clamped by `SavingsComponents::compute`
    // to the measured gross saving, so it can never inflate the fee (A-020).
    let compression_estimate_mc = annotations.compression_estimate_mc;
    let decision_record = annotations.decision;
    let requested_model_header = requested_model.clone();
    // LQ-034: whether the client asked for OpenAI's final usage chunk, and whether the
    // provider already sent it one in OpenAI's shape (so it is never sent twice).
    let client_wants_usage = request_for_stream.wants_stream_usage();
    let mut usage_chunk_sent = false;

    // Routing v2's health and feedback observation needs the assembled answer, so it runs
    // in the body once the upstream stream ends; the legacy breaker is fed by the meter.
    // A client that disconnects runs neither: a client leaving says nothing about the
    // provider (release 2a).
    let (legacy_health, v2_observation) = match finish {
        StreamFinish::Legacy => (true, None),
        StreamFinish::V2(observation) => (false, Some(observation)),
    };

    // Metered however the body ends (`routes::stream_meter`): when the stream finishes, or
    // when the client disconnects and hyper drops the body mid-stream — which used to skip
    // the metering below entirely, so the provider billed tokens Aegis never recorded and
    // the reservation leaked (integration review, release 2). A provider that dies
    // mid-stream is told apart from both: `stream_error` is set the moment the upstream
    // stream itself reports an error, so a support engineer given a request_id can tell
    // "this failed" from "this succeeded" (enterprise readiness audit).
    let state_for_cache = state_for_stream.clone();
    let auth_for_cache = auth_for_stream.clone();
    let served_model_for_meter = served_model.clone();
    let last_user_message = request_for_stream.last_user_message();
    let meter = crate::routes::stream_meter::StreamMeter::new(move |progress| async move {
        let served_model = served_model_for_meter;
        let disconnected = progress.disconnected();
        let cache_outcome = progress.cache_outcome.unwrap_or(CacheOutcome::Skipped);
        // Whatever the provider did not report is estimated and flagged — a stream whose
        // usage was all zeros used to be metered at $0 as exact (pricing audit PQ-006), and
        // a stream the client left partway usually has no usage chunk yet: it is billed
        // for its prompt and for what was delivered.
        let tokens = usage::stream_usage_or_estimate(
            &progress.usage.unwrap_or_default(),
            estimated_input,
            progress.output_chars,
        );

        let actual_cost = state_for_stream
            .pricing()
            .metered_cost(&served_model, &tokens);
        // Priced on the tokens the requested model would have been sent, compression
        // included, exactly as the non-streaming paths do (D-024). Pricing it on the
        // delivered tokens made a compacted stream report no saving at all.
        let uncompressed = baseline_tokens(&tokens, tokens_saved_by_compression);
        let baseline_cost = state_for_stream
            .pricing()
            .anchor_model_for_scoped(
                &requested_model,
                baseline_ceiling,
                auth_for_stream.allowed_models.as_deref(),
            )
            .and_then(|m| {
                state_for_stream
                    .pricing()
                    .cost_of(&m.model_id, &uncompressed)
            })
            .or_else(|| {
                state_for_stream
                    .pricing()
                    .cost_of(&requested_model, &uncompressed)
            })
            .unwrap_or_else(|| {
                tracing::warn!(
                    requested = %requested_model,
                    "requested model not found in pricing table (stream); \
                     baseline set to zero — add to pricing.rs"
                );
                MicroCents::ZERO
            });
        let savings = savings_for(
            forced_substitution,
            baseline_cost,
            actual_cost,
            auth_for_stream.savings_share_bp,
        );

        // Record downgrade in regret detector
        if served_model != requested_model {
            if let Some(user_msg) = last_user_message {
                state_for_stream
                    .regret_detector
                    .record_downgrade_distributed_with(
                        Some(state_for_stream.store.as_ref()),
                        &crate::engine::regret::RegretSubject::of(
                            auth_for_stream.org_id,
                            auth_for_stream.user_id,
                            auth_for_stream.api_key_id,
                        ),
                        auth_for_stream.zero_retention,
                        &user_msg,
                        &requested_model,
                        &served_model,
                        decision_complexity_band,
                        actual_cost,
                        regret_v2,
                    )
                    .await;
            }
        }

        let effective_latency_ms = if ttft_ms > 0.0 {
            ttft_ms.round() as u32
        } else {
            started.elapsed().as_millis().min(u32::MAX as u128) as u32
        };

        let mut full_explanation = explanation;
        if ttft_ms > 0.0 {
            full_explanation.push(format!(
                "Time to first token (TTFT): {:.0}ms (total stream generation: {:.1}s)",
                ttft_ms,
                started.elapsed().as_secs_f64()
            ));
        }

        let mut event = UsageEvent::new(
            request_id,
            auth_for_stream.org_id,
            auth_for_stream.api_key_id,
            auth_for_stream.team_id,
            requested_model.clone(),
            served_model.clone(),
            provider_id.clone(),
            tokens,
            savings,
            effective_latency_ms,
            overhead_ms,
            cache_outcome,
            routing_reason,
            complexity,
            // The HTTP status genuinely was 200 — SSE has no way to change it mid-stream,
            // and the client did receive a 200 response. `error_type` below is what
            // records that the *stream itself* failed partway, which status_code alone
            // cannot express.
            200,
        );
        if disconnected {
            full_explanation.push(
                "the client disconnected before the stream finished; billed for the prompt \
                 and the output delivered until then"
                    .to_string(),
            );
        }
        event.explanation = full_explanation;
        event.decision = decision_record;
        // A stream that died partway still failed, and the circuit breaker has to hear
        // about it or the next request routes straight back into the same provider. This
        // is the only place a mid-stream failure can be observed — by the time the error
        // chunk arrives, the stream has long since opened successfully. Routing v2 records
        // its own per-credential outcome from the body (`StreamObservation::finish`).
        if let Some(error_type) = progress.stream_error.as_deref() {
            state_for_stream
                .metrics
                .record_provider_error(&provider_id, error_type);
            if legacy_health {
                let after = state_for_stream.health.record_failure(&provider_id);
                if after == fallback::CircuitState::Open {
                    state_for_stream
                        .metrics
                        .record_circuit_change(&provider_id, after.as_str());
                }
            }
            tracing::warn!(
                request_id = %request_id,
                org_id = %auth_for_stream.org_id,
                provider = %provider_id,
                model = %served_model,
                error_type = %error_type,
                "stream failed after content was already sent; cannot fail over, \
                 recorded against the provider's circuit"
            );
        } else if !disconnected && legacy_health {
            // A client leaving says nothing about the provider's health.
            state_for_stream.health.record_success(&provider_id);
        }

        event.tokens_saved_by_compression = tokens_saved_by_compression;
        event.techniques_fired = techniques_fired;
        let mut cache_discount = MicroCents::ZERO;
        if let Some(pricing) = state_for_stream.pricing().billing_row(&served_model) {
            event.input_cost_mc = pricing.input_cost_of(&tokens).as_i64();
            event.output_cost_mc = pricing.output_cost_of(&tokens).as_i64();
            cache_discount = pricing.cache_discount_of(&tokens);
        }
        // The split the dashboard and the invoice read, exactly as
        // `PipelineOutcome::usage_event` builds it for the non-streaming paths.
        let savings_components = crate::metering::savings::SavingsComponents::compute(
            savings.gross_savings,
            MicroCents(compression_estimate_mc),
            cache_discount,
        );
        event.routing_savings_mc = savings_components.routing_savings.as_i64();
        event.compression_savings_mc = savings_components.compression_savings.as_i64();
        event.cache_savings_mc = savings_components.cache_savings.as_i64();
        event.user_id = auth_for_stream.user_id;

        event.error_type = progress.error_type();
        abandoned.add_to(&mut event);
        // Convert the held projection into the real cost, exactly as the non-streaming
        // path does. Without this the reservation would sit on the counter until it
        // expired, and every subsequent request would see inflated spend.
        event.reserved_tokens = reservation.reserved_tokens();
        event.reserved_mc = reservation.commit();

        // Metering completeness must reflect whether the event was actually durable, not
        // whether we attempted to make it durable. The prior version incremented this
        // counter unconditionally after discarding emit()'s Result, which meant the one
        // metric meant to catch "a request was served but never billed" could not detect
        // it happening in the exact failure mode it exists to catch — a Redis XADD error
        // at this line would have been invisible to both this metric and the nightly
        // reconciliation job, which compares two counters that were equally blind to the
        // drop. Found in the enterprise readiness audit.
        match usage::emit(state_for_stream.store.as_ref(), &event).await {
            Ok(_) => state_for_stream.metrics.record_usage_event(),
            Err(e) => tracing::error!(
                request_id = %request_id,
                org_id = %auth_for_stream.org_id,
                error = %e,
                "usage event lost: streaming request was served and is billable, but \
                 could not be persisted"
            ),
        }
        // 499, nginx's "client closed request", for a client that left mid-stream.
        let status = if disconnected {
            499
        } else if event.error_type.is_some() {
            502
        } else {
            200
        };
        state_for_stream
            .metrics
            .record_request("/v1/chat/completions", status);
        state_for_stream
            .metrics
            .record_savings(savings.gross_savings.as_i64());
        state_for_stream
            .metrics
            .record_latency_ms(effective_latency_ms as f64);
        state_for_stream.metrics.record_overhead_ms(overhead_ms);
    });

    let sse = async_stream::stream! {
        let mut upstream = upstream;
        let mut meter = meter;
        let mut accumulator = crate::cache::streaming::StreamAccumulator::new();
        while let Some(chunk) = upstream.next().await {
            match chunk {
                Ok(chunk) => {
                    meter.progress().output_chars += chunk.delta.chars().count() as u64;
                    accumulator.push_chunk(&chunk);
                    if let Some(usage) = chunk.usage {
                        // Every token class the provider reports, cache reads and writes
                        // included — copying only input and output dropped them from
                        // every streamed bill (pricing audit PQ-005).
                        usage::merge_stream_usage(
                            meter.progress().usage.get_or_insert(TokenUsage::default()),
                            &usage,
                        );
                        if client_wants_usage
                            && chunk.source_shape == Some(crate::types::WireShape::OpenAiCompatible)
                            && chunk.raw.is_some()
                        {
                            usage_chunk_sent = true;
                        }
                    }
                    // `raw` is the literal bytes the *serving* provider sent, in that
                    // provider's own wire format — safe to forward verbatim only when the
                    // router happened to pick a provider that already speaks the shape
                    // this caller connected with (OpenAI-compatible). The router chooses a
                    // model independently of which endpoint the caller used, so a request
                    // to this OpenAI-shaped endpoint can just as easily be served by the
                    // Anthropic adapter or Gemini — forwarding *their* raw SSE bytes here
                    // would hand an OpenAI-SDK client JSON it cannot parse. Reconstruct
                    // from the normalised fields instead whenever the shapes don't match.
                    if let Some(payload) = openai_stream_payload(
                        &request_id,
                        &served_model,
                        &chunk,
                        client_wants_usage,
                    ) {
                        yield Ok::<_, std::convert::Infallible>(
                            axum::body::Bytes::from(format!("data: {payload}\n\n"))
                        );
                    }
                }
                Err(e) => {
                    meter.progress().stream_error = Some(e.error_type().to_string());
                    // `client_message`, not `Display`: the one customer-facing formatter
                    // (it strips Aegis's own `Retry-After` bookkeeping marker and rewrites
                    // the internal variants) is what reaches the wire on the non-streaming
                    // paths too (`error.rs`, track R review round 5).
                    let payload = serde_json::json!({
                        "error": {"type": e.error_type(), "message": e.client_message()}
                    });
                    yield Ok(axum::body::Bytes::from(format!("data: {payload}\n\n")));
                    break;
                }
            }
        }

        // Everything the provider sent has been forwarded; only `[DONE]` is left. A client
        // that leaves from here on is not a disconnect mid-answer.
        meter.progress().finished = true;
        let stream_failed = meter.progress().stream_error.is_some();
        // Read before `finish` substitutes `stop` for a missing reason (A-011).
        let reported_finish_reason = accumulator.reported_finish_reason().map(str::to_string);
        let assembled = accumulator.finish(
            format!("chatcmpl-{request_id}"),
            served_model.clone(),
            estimated_input,
        );
        if let Some(observation) = &v2_observation {
            observation.finish(&state_for_cache, &request_for_stream, &assembled, stream_failed);
        }

        // Store the completed response in the hot tiers (L1 + Redis) BEFORE yielding [DONE]
        // so that even if the client disconnects immediately on [DONE], the cache entry
        // is guaranteed to be saved.
        let cache_outcome = if !stream_failed {
            match &store_target {
                StreamStoreTarget::Legacy(fingerprint, control) => {
                    if !control.skip_store
                        && fingerprint::cacheability(
                            &request_for_stream,
                            auth_for_cache.zero_retention,
                        )
                        .is_cacheable()
                    {
                        tiered_exact_store(
                            &state_for_cache,
                            &auth_for_cache,
                            &request_for_stream,
                            fingerprint,
                            &assembled,
                            &served_model,
                        )
                        .await;
                    }
                    if control.is_bypass() {
                        CacheOutcome::Bypass
                    } else {
                        CacheOutcome::Miss
                    }
                }
                StreamStoreTarget::V2(store) => {
                    crate::cache::v2::engine::store_stream(
                        &state_for_cache,
                        &auth_for_cache,
                        store,
                        &request_for_stream,
                        &assembled,
                        reported_finish_reason.as_deref(),
                        &served_model,
                    )
                    .await;
                    store.decided.miss_outcome()
                }
            }
        } else {
            CacheOutcome::Skipped
        };

        // `[DONE]` tells the client the answer is complete, so a stream that failed partway
        // ends on its error event without one. That covers an upstream error and a stream
        // cut off by the idle or maximum-duration limit (A-016). Sending it anyway made a
        // truncated answer look finished to any client that does not inspect the error
        // payload.
        meter.progress().cache_outcome = Some(cache_outcome);
        if !stream_failed {
            // LQ-034: the same figures the usage record gets, whichever provider served.
            if client_wants_usage && !usage_chunk_sent {
                let tokens = usage::stream_usage_or_estimate(
                    &meter.progress().usage.unwrap_or_default(),
                    estimated_input,
                    meter.progress().output_chars,
                );
                let usage_chunk = openai_usage_chunk(&request_id, &served_model, &tokens);
                yield Ok(axum::body::Bytes::from(format!("data: {usage_chunk}\n\n")));
            }
            yield Ok(axum::body::Bytes::from_static(b"data: [DONE]\n\n"));
        }

        // Metered in a task of its own, which a client leaving now cannot cancel.
        meter.finish().await;
    };

    let mut response = Response::new(Body::from_stream(sse));
    let response_headers = response.headers_mut();
    response_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    response_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response_headers.insert(
        HeaderName::from_static("x-aegis-model"),
        HeaderValue::from_str(&served_model_header)
            .unwrap_or_else(|_| HeaderValue::from_static("unknown")),
    );
    response_headers.insert(
        HeaderName::from_static("x-aegis-requested-model"),
        HeaderValue::from_str(&requested_model_header)
            .unwrap_or_else(|_| HeaderValue::from_static("unknown")),
    );
    response_headers.insert(
        HeaderName::from_static("x-aegis-routing"),
        HeaderValue::from_static(routing_header),
    );
    // X-Aegis-TTFT-MS: time-to-first-token in milliseconds. This is what the streaming
    // client actually experiences as responsiveness. total_latency_ms (which covers the
    // full generation) is recorded in the request log but is not visible here because
    // streaming logs are written after the body closes, long after the HTTP response has
    // been sent.
    response_headers.insert(
        HeaderName::from_static("x-aegis-ttft-ms"),
        HeaderValue::from_str(&format!("{ttft_ms:.0}"))
            .unwrap_or_else(|_| HeaderValue::from_static("0")),
    );
    if let Some(compression) = compression_headers {
        response_headers.insert(
            HeaderName::from_static("x-aegis-compression-before-tokens"),
            HeaderValue::from_str(&compression.before.to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("0")),
        );
        response_headers.insert(
            HeaderName::from_static("x-aegis-compression-after-tokens"),
            HeaderValue::from_str(&compression.after.to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("0")),
        );
        response_headers.insert(
            HeaderName::from_static("x-aegis-compression-tokens-saved"),
            HeaderValue::from_str(&compression.saved.to_string())
                .unwrap_or_else(|_| HeaderValue::from_static("0")),
        );
        response_headers.insert(
            HeaderName::from_static("x-aegis-compression-ratio"),
            HeaderValue::from_str(&format!("{:.1}%", compression.ratio_percent))
                .unwrap_or_else(|_| HeaderValue::from_static("0%")),
        );
    }
    insert_routing_headers(
        response_headers,
        strategy_header.as_deref(),
        explanation_header.as_deref(),
        degraded,
        escalated,
    );
    response_headers.insert(
        HeaderName::from_static("x-aegis-request-id"),
        HeaderValue::from_str(&request_id.to_string())
            .unwrap_or_else(|_| HeaderValue::from_static("unknown")),
    );
    response
}

/// The routing v2 headers a stream sends up front: the strategy, the plan's explanation,
/// and the degraded / escalated flags.
pub(crate) fn insert_routing_headers(
    headers: &mut HeaderMap,
    strategy: Option<&str>,
    explanation: Option<&str>,
    degraded: bool,
    escalated: bool,
) {
    if let Some(value) = strategy.and_then(|s| HeaderValue::from_str(s).ok()) {
        headers.insert(HeaderName::from_static("x-aegis-routing-strategy"), value);
    }
    if let Some(value) = explanation.and_then(|e| HeaderValue::from_str(e).ok()) {
        headers.insert(
            HeaderName::from_static("x-aegis-routing-explanation"),
            value,
        );
    }
    if degraded {
        headers.insert(
            HeaderName::from_static("x-aegis-degraded"),
            HeaderValue::from_static("true"),
        );
    }
    if escalated {
        headers.insert(
            HeaderName::from_static("x-aegis-escalated"),
            HeaderValue::from_static("true"),
        );
    }
}

/// Load this organisation's budgets and atomically reserve this request's projected cost.
///
/// Returns `Ok(Ok(reservation))` to proceed, `Ok(Err(error))` when a hard limit refuses the
/// request (already metered and counted), and `Err` only for a genuine internal failure.
///
/// Shared by `/v1/chat/completions` and `/v1/messages`, and through
/// [`reserve_projection`] by `/v1/embeddings`, so all three enforce identically — before
/// this existed each passed `None` for every limit, which meant org, team, and regional
/// budgets were configurable, listed on the dashboard, and enforced nowhere. (The doc said
/// embeddings shared it before it did; it did not call it at all — integration review,
/// release 2.)
pub(crate) async fn reserve_budget(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    path: &str,
) -> Result<std::result::Result<(budget::Reservation, Option<i64>), AegisError>> {
    let projected = budget::project_cost(request, &state.pricing());
    let projected_tokens = budget::project_tokens(request);
    reserve_projection(
        state,
        auth,
        projected,
        projected_tokens,
        &request.model,
        path,
    )
    .await
}

/// [`reserve_budget`] for a projection the caller made itself: `projected` money and
/// `projected_tokens` tokens, refusing as `model` on `path`.
pub(crate) async fn reserve_projection(
    state: &AppState,
    auth: &AuthContext,
    projected: MicroCents,
    projected_tokens: i64,
    model: &str,
    path: &str,
) -> Result<std::result::Result<(budget::Reservation, Option<i64>), AegisError>> {
    let region = Some(state.config.region.as_str());
    let limits = budget::load_limits(state.store.as_ref(), state.db.as_ref(), auth, region).await;

    match budget::check_and_reserve(
        state.store.as_ref(),
        auth,
        &limits,
        region,
        projected.as_i64(),
        projected_tokens,
    )
    .await?
    {
        budget::BudgetOutcome::Allowed(reservation) => {
            // Read after reserving, so the figure the router sees already accounts for
            // this request. `None` when no hard limit applies, which leaves routing
            // behaving exactly as it did before budgets could influence it.
            let headroom = budget::headroom_mc(state.store.as_ref(), auth, &limits, region).await;
            Ok(Ok((reservation, headroom)))
        }
        budget::BudgetOutcome::Denied(breaches) => {
            // Every breached scope gets its own counter increment and its own log field,
            // not just the primary one — `record_budget_blocked` and the trace both need
            // to reflect that a request can be over on more than one scope at once.
            for breach in &breaches {
                state.metrics.record_budget_blocked(breach.scope);
            }
            tracing::info!(
                org_id = %auth.org_id,
                scopes = ?breaches.iter().map(|b| b.scope).collect::<Vec<_>>(),
                spend_mc = breaches[0].spend.as_i64(),
                limit_mc = breaches[0].limit.unwrap_or(MicroCents::ZERO).as_i64(),
                projected_mc = projected.as_i64(),
                "request refused: hard budget would be exceeded"
            );
            record_rejection_for_model(state, auth, model, path, 402, "budget_exceeded").await;
            Ok(Err(budget::denial_to_error(&breaches)))
        }
    }
}

/// Meter a request rejected before it reached a provider.
///
/// Principle 2: every request produces a usage record, including the ones we refuse.
async fn record_rejection(
    state: &AppState,
    auth: &AuthContext,
    path: &str,
    status: u16,
    error_type: &str,
) {
    record_rejection_for_model(state, auth, "unknown", path, status, error_type).await;
}

/// As [`record_rejection`], for a rejection that happened after the model was known.
///
/// A 402 recorded against `unknown` is not much use to a customer asking which model they
/// were blocked on, and the budget check now runs after parsing, so the real name is
/// available.
pub(crate) async fn record_rejection_for_model(
    state: &AppState,
    auth: &AuthContext,
    model: &str,
    path: &str,
    status: u16,
    error_type: &str,
) {
    let event = UsageEvent::rejected(
        Uuid::new_v4(),
        auth.org_id,
        auth.api_key_id,
        model.to_string(),
        status,
        error_type,
        0.0,
    );
    // Same accounting fix as the two billable-event call sites above, applied here for
    // consistency: the metric's meaning should not depend on which code path emitted it.
    if usage::emit(state.store.as_ref(), &event).await.is_ok() {
        state.metrics.record_usage_event();
    }
    state.metrics.record_request(path, status);
}

/// Render the outcome as an OpenAI chat completion.
///
/// The provider's own body is returned verbatim when available, so a client depending on
/// a field we do not model still receives it.
pub fn to_openai_response(outcome: &PipelineOutcome) -> serde_json::Value {
    if let Some(raw) = &outcome.response.raw {
        // Only pass through raw verbatim if it is NOT a foreign provider format (e.g. Gemini candidates or Anthropic message)
        let is_foreign = raw.get("candidates").is_some()
            || (raw.get("type").and_then(|v| v.as_str()) == Some("message")
                && raw.get("choices").is_none());
        if !is_foreign {
            return raw.clone();
        }
    }
    // The response's tool calls are canonical whichever provider made them (live QA found
    // Gemini `functionCall` parts and Anthropic `tool_use` blocks here). A Gemini call
    // keeps its `extra_content`, which an OpenAI SDK sends back on the next turn and the
    // Gemini adapter needs. `content` is null on a turn that only calls tools, as OpenAI
    // sends it.
    let tool_calls = outcome
        .response
        .tool_calls
        .as_ref()
        .and_then(|calls| calls.as_array())
        .filter(|calls| !calls.is_empty());
    let mut message = serde_json::json!({
        "role": "assistant",
        "content": if outcome.response.content.is_empty() && tool_calls.is_some() {
            serde_json::Value::Null
        } else {
            serde_json::json!(outcome.response.content)
        },
    });
    let finish_reason = match tool_calls {
        Some(calls) => {
            message["tool_calls"] = serde_json::Value::Array(calls.clone());
            "tool_calls".to_string()
        }
        None => outcome
            .response
            .finish_reason
            .clone()
            .unwrap_or_else(|| "stop".into()),
    };
    serde_json::json!({
        "id": if outcome.response.id.is_empty() {
            format!("chatcmpl-{}", outcome.request_id)
        } else {
            outcome.response.id.clone()
        },
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": outcome.served_model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": finish_reason,
        }],
        "usage": openai_usage(&outcome.tokens),
    })
}

/// Token counts in OpenAI's `usage` shape. OpenAI's `prompt_tokens` includes the cached
/// part, reported again under `prompt_tokens_details.cached_tokens`.
pub(crate) fn openai_usage(tokens: &TokenUsage) -> serde_json::Value {
    let mut usage = serde_json::json!({
        "prompt_tokens": tokens.total_input(),
        "completion_tokens": tokens.output_tokens,
        "total_tokens": tokens.total(),
    });
    if tokens.cached_input_tokens > 0 {
        usage["prompt_tokens_details"] =
            serde_json::json!({"cached_tokens": tokens.cached_input_tokens});
    }
    usage
}

/// OpenAI's final usage chunk (`choices: []`), sent when the client asked for
/// `stream_options.include_usage` and the provider that served the stream did not send
/// one in OpenAI's shape (LQ-034: a Claude-served stream ended with none).
pub(crate) fn openai_usage_chunk(
    request_id: &Uuid,
    model: &str,
    tokens: &TokenUsage,
) -> serde_json::Value {
    serde_json::json!({
        "id": format!("chatcmpl-{request_id}"),
        "object": "chat.completion.chunk",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [],
        "usage": openai_usage(tokens),
    })
}

/// What one upstream chunk becomes on the OpenAI-shaped stream, if anything.
///
/// An OpenAI-shaped provider's own bytes are forwarded, except its usage when the client
/// did not ask for usage: the gateway always asks upstream for it (billing must not fall
/// back to an estimate), so forwarding it would hand that client a chunk it never
/// requested. Any other provider's chunk is rebuilt, and one with nothing to say in
/// OpenAI's shape (Anthropic's thinking and usage events) is skipped rather than sent as
/// an empty delta.
fn openai_stream_payload(
    request_id: &Uuid,
    model: &str,
    chunk: &crate::types::StreamChunk,
    client_wants_usage: bool,
) -> Option<String> {
    if chunk.source_shape == Some(crate::types::WireShape::OpenAiCompatible) {
        if let Some(raw) = &chunk.raw {
            if chunk.usage.is_none() || client_wants_usage {
                return Some(raw.clone());
            }
            let Ok(mut event) = serde_json::from_str::<serde_json::Value>(raw) else {
                return Some(raw.clone());
            };
            if let Some(map) = event.as_object_mut() {
                map.remove("usage");
            }
            let has_choices = event["choices"]
                .as_array()
                .is_some_and(|choices| !choices.is_empty());
            return has_choices.then(|| event.to_string());
        }
    }
    if chunk.delta.is_empty() && chunk.tool_call.is_none() && chunk.finish_reason.is_none() {
        return None;
    }
    Some(to_openai_stream_chunk(request_id, model, chunk).to_string())
}

/// Render a chunk in OpenAI streaming shape — when the served provider's own raw payload
/// isn't safe to forward verbatim (see the shape check at the call site), or gave us none
/// at all.
fn to_openai_stream_chunk(
    request_id: &Uuid,
    model: &str,
    chunk: &crate::types::StreamChunk,
) -> serde_json::Value {
    let mut delta = serde_json::json!({});
    if !chunk.delta.is_empty() {
        delta["content"] = serde_json::json!(chunk.delta);
    }
    if let Some(tc) = &chunk.tool_call {
        // `id`/`type`/`function.name` belong only on the fragment that opens a call — a
        // later fragment for the same call (arriving from Anthropic or Gemini, which
        // don't index tool calls the way OpenAI does, or from OpenAI's own later
        // fragments) has neither, and repeating them would tell the client a second call
        // just started. `id.is_some() || name.is_some()` is what an opening fragment
        // looks like regardless of which provider produced it — Anthropic supplies both,
        // Gemini supplies only a name, OpenAI supplies both on its own opening fragment.
        let mut entry = serde_json::json!({
            "index": tc.index,
            "function": {"arguments": tc.arguments_fragment},
        });
        if tc.id.is_some() || tc.name.is_some() {
            entry["id"] = serde_json::json!(tc
                .id
                .clone()
                .unwrap_or_else(|| format!("call_{}_{}", request_id, tc.index)));
            entry["type"] = serde_json::json!("function");
            entry["function"]["name"] = serde_json::json!(tc.name.clone().unwrap_or_default());
        }
        // A Gemini thought signature, which the client must send back with the call.
        if let Some(extra) = &tc.extra_content {
            entry["extra_content"] = extra.clone();
        }
        delta["tool_calls"] = serde_json::json!([entry]);
    }

    serde_json::json!({
        "id": format!("chatcmpl-{request_id}"),
        "object": "chat.completion.chunk",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [{
            "index": 0,
            "delta": delta,
            "finish_reason": chunk.finish_reason,
        }]
    })
}

/// `GET /v1/models` (and `GET /models`) — the models a caller's requests can be served by.
///
/// What Cline, Continue and Cursor fetch to fill their model pickers, so a model listed
/// here must work when chosen. With an API key: the models reachable for that key's
/// organisation (`engine::reachability`: priced, current, its provider configured, listed
/// for the org's own key, not learned unavailable, within the plan) that the key's
/// allow-list permits, chat models only. Without one: the public priced catalogue of current
/// chat models. `?all=true` adds the non-chat rows (embeddings, moderation) to either. It
/// used to list every active row of the table, TTS, image and legacy completion rows
/// discovery had added included, to anyone.
pub async fn list_models(
    State(state): State<AppState>,
    axum::extract::RawQuery(query): axum::extract::RawQuery,
    headers: HeaderMap,
) -> Response {
    let auth_context_opt = match auth::extract_bearer(&headers) {
        Some(token) => auth::authenticate_api_key(&state, &token).await.ok(),
        None => None,
    };
    let all = query
        .as_deref()
        .unwrap_or_default()
        .split('&')
        .any(|pair| matches!(pair, "all=true" | "all=1"));
    let surface = if all {
        crate::engine::reachability::Surface::Any
    } else {
        crate::engine::reachability::Surface::Chat
    };

    let (reach, allowlist) = match &auth_context_opt {
        Some(auth_context) => (
            Some(load_org_reach(&state, auth_context.org_id, &auth_context.plan).await),
            auth_context.allowed_models.clone(),
        ),
        None => (None, None),
    };

    let now = chrono::Utc::now().timestamp();
    let mut seen_ids = std::collections::HashSet::new();
    let mut models = catalogue_models(
        &state.pricing(),
        reach.as_ref(),
        allowlist,
        surface,
        now,
        &mut seen_ids,
    );

    // Virtual routing tier models
    let virtual_models = [
        (
            "auto",
            "Aegis Smart Auto-Routing (Complexity-Based)",
            "auto",
        ),
        (
            "economy",
            "Aegis Economy Routing (Cheapest Capable)",
            "cheap",
        ),
        ("speed", "Aegis Speed Routing (Lowest Latency)", "mid"),
        (
            "quality",
            "Aegis Quality Routing (Flagship Reasoning)",
            "frontier",
        ),
        (
            "balanced",
            "Aegis Balanced Routing (Optimized Cost & Latency)",
            "mid",
        ),
    ];

    for (id, name, tier) in virtual_models {
        if seen_ids.insert(id.to_string()) {
            models.push(serde_json::json!({
                "id": id,
                "object": "model",
                "owned_by": "aegis",
                "created": now,
                "aegis": {
                    "tier": tier,
                    "display_name": name,
                    "context_window": 1_000_000,
                    "supports_tools": true,
                    "supports_vision": true,
                    "input_cost_per_mtok_micro_cents": 0,
                    "output_cost_per_mtok_micro_cents": 0,
                }
            }));
        }
    }

    models.sort_by(|a, b| {
        a["id"]
            .as_str()
            .unwrap_or_default()
            .cmp(b["id"].as_str().unwrap_or_default())
    });

    Json(serde_json::json!({"object": "list", "data": models})).into_response()
}

/// The models of `GET /v1/models` a caller may use: reachable on `surface` for `reach`'s
/// organisation (`None`: the public catalogue, which only needs a model to be current,
/// priced and of the surface's kind) and on the key's `allowlist` (`None`: unrestricted),
/// plus any price alias the allowlist names itself. Ids it lists are added to `seen_ids`.
fn catalogue_models(
    pricing: &crate::metering::pricing::PricingTable,
    reach: Option<&OrgReach>,
    allowlist: Option<Vec<String>>,
    surface: crate::engine::reachability::Surface,
    now: i64,
    seen_ids: &mut std::collections::HashSet<String>,
) -> Vec<serde_json::Value> {
    let mut models: Vec<serde_json::Value> = Vec::new();
    // The allowlist is read exactly as the router enforces it, aliases resolved
    // (`is_allowed_model`). A literal match here listed nothing for a key allowed
    // `claude-3-5-sonnet` while its requests routed.
    let allowlist_inputs = crate::engine::router::RoutingInputs {
        allowed_models: allowlist,
        ..Default::default()
    };
    // A price alias (`gemini-flash-latest`) is never offered, but a key whose allowlist
    // names one is served it, so that key is shown it, with the prices it bills. The QA
    // member's key allows `gemini-flash-latest` and `gemini-pro-latest`; once both were
    // inactive its catalogue showed neither while its requests for them still worked
    // (2026-10-25 review).
    let named_by_allowlist = |m: &crate::metering::pricing::ModelPricing| {
        crate::metering::pricing::is_price_alias(&m.model_id)
            && allowlist_inputs
                .allowed_models
                .as_ref()
                .is_some_and(|allowed| {
                    allowed.iter().any(|a| {
                        let a = a.trim();
                        a == m.model_id || a == m.bare_name()
                    })
                })
    };

    let reachable = |m: &crate::metering::pricing::ModelPricing| {
        let reasons = crate::engine::reachability::reasons(
            m,
            pricing,
            reach.and_then(|r| r.configured_providers.as_ref()),
            reach.map(|r| &r.evidence),
            reach.and_then(|r| r.plan_ceiling),
            surface,
        );
        // A price alias is never offered (so it reads as retired), but one the allow-list
        // names is served; everything else about reaching it still has to hold.
        reasons.is_empty()
            || (named_by_allowlist(m)
                && reasons
                    .without(crate::engine::reachability::Unreachable::Retired)
                    .is_empty())
    };

    for m in pricing
        .all_including_inactive()
        .filter(|m| reachable(m))
        .filter(|m| {
            crate::engine::router::is_allowed_model(&m.model_id, &allowlist_inputs, Some(pricing))
        })
    {
        // Every price the invoice uses — cached input, cache writes, the long-context band
        // — not just the two headline rates (pricing audit PQ-007).
        let mut aegis = serde_json::Map::new();
        aegis.insert("tier".into(), m.tier.as_str().into());
        aegis.insert("display_name".into(), m.display_name.clone().into());
        aegis.insert("context_window".into(), m.context_window.into());
        aegis.insert("supports_tools".into(), m.supports_tools.into());
        aegis.insert("supports_vision".into(), m.supports_vision.into());
        aegis.extend(m.price_fields());
        let aegis = serde_json::Value::Object(aegis);

        if seen_ids.insert(m.model_id.clone()) {
            models.push(serde_json::json!({
                "id": m.model_id,
                "object": "model",
                "owned_by": m.provider,
                "created": now,
                "aegis": aegis,
            }));
        }

        // Also expose bare names (e.g. "gpt-4o", "claude-3-5-sonnet") so tools like Cline
        // that query without provider prefixes see and autocomplete them directly. Only
        // when the bare name actually resolves to this model: a bare name another row
        // owns would list one model's price under a name that bills another's.
        let bare = m.bare_name().to_string();
        if bare != m.model_id
            && pricing.resolve(&bare) == Some(m.model_id.as_str())
            && seen_ids.insert(bare.clone())
        {
            models.push(serde_json::json!({
                "id": bare,
                "object": "model",
                "owned_by": m.provider,
                "created": now,
                "aegis": aegis,
            }));
        }
    }
    models
}

/// `POST /v1/embeddings` — routed to the cheapest embedding model.
pub async fn embeddings(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let started = Instant::now();
    let token = match auth::extract_bearer(&headers) {
        Some(token) => token,
        None => return AegisError::Unauthorized("missing API key".into()).into_response(),
    };
    let auth_context = match auth::authenticate_api_key(&state, &token).await {
        Ok(context) => context,
        Err(e) => return e.into_response(),
    };

    if let Err(e) = residency::enforce(&state.config.region, &auth_context.region) {
        record_rejection(
            &state,
            &auth_context,
            "/v1/embeddings",
            403,
            "region_mismatch",
        )
        .await;
        return e.into_response();
    }

    // Rate limit, free-tier allowance and budget, as for chat completions. Embeddings
    // skipped all three: an organisation at or over its hard budget, or a free one on the
    // pooled keys, could send unlimited embedding requests, each added to spend only after
    // it was served (integration review, release 2).
    let limit = match rate_limit::check(state.store.as_ref(), &auth_context, &state.config).await {
        Ok(limit) => limit,
        Err(e) => return e.into_response(),
    };
    if !limit.allowed {
        state.metrics.record_rate_limited(limit.scope);
        record_rejection(
            &state,
            &auth_context,
            "/v1/embeddings",
            429,
            "rate_limit_exceeded",
        )
        .await;
        return limit.into_error().into_response();
    }

    if body.len() > state.config.max_body_bytes {
        return AegisError::PayloadTooLarge.into_response();
    }
    let mut request: serde_json::Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(e) => {
            return AegisError::BadRequest(format!("invalid request body: {e}")).into_response()
        }
    };

    match budget::check_free_tier_allowance(state.store.as_ref(), &auth_context, &state.config)
        .await
    {
        Ok(true) => {}
        Ok(false) => {
            record_rejection(
                &state,
                &auth_context,
                "/v1/embeddings",
                402,
                "free_tier_exhausted",
            )
            .await;
            return AegisError::BudgetExceeded {
                spend_micro_cents: usage::current_spend(state.store.as_ref(), auth_context.org_id)
                    .await
                    .as_i64(),
                limit_micro_cents: 0,
                also_exceeded: Vec::new(),
            }
            .into_response();
        }
        Err(e) => return e.into_response(),
    }

    // The organisation's PII policy covers what it embeds, as it covers what it chats:
    // embedding input went to the provider unredacted even with `redact_pii` on
    // (integration review, release 2).
    let pii_redacted = redact_embedding_pii_if_required(&state, &auth_context, &mut request).await;

    // The model the caller asked for, honoured (audit A-052). This read the caller's choice
    // only to overwrite it below with `cheapest_embedding_model()`, which filters on
    // `!supports_chat` alone — so a moderation, TTS or transcription row qualified, and
    // because it takes a `min_by_key` over a `HashMap`, a price tie resolved differently
    // per process. A caller who asked for `text-embedding-3-large` and was billed for it
    // could be served vectors from another model, or from two models across replicas, and
    // vectors from different models are not comparable.
    //
    // Nothing requested falls back to the deployment's configured embedder — the same one
    // the semantic cache is pinned to (A-036), not the cheapest row of the moment.
    let requested_model = request
        .get("model")
        .and_then(|m| m.as_str())
        .map(str::trim)
        .unwrap_or_default();
    let model = if requested_model.is_empty() {
        state.config.embedding_model.clone()
    } else {
        // Resolve through the pricing table so an alias or a dated snapshot is accepted,
        // then insist it really is an embedding model rather than silently serving
        // something else.
        let canonical = state
            .pricing()
            .get(requested_model)
            .map(|m| m.model_id.clone())
            .unwrap_or_else(|| requested_model.to_string());
        if !crate::cache::embed::is_embedding_model(&canonical) {
            record_rejection(
                &state,
                &auth_context,
                "/v1/embeddings",
                400,
                "not_an_embedding_model",
            )
            .await;
            return AegisError::BadRequest(format!(
                "`{requested_model}` is not an embedding model; \
                 request an embedding model or omit `model` to use this deployment's default"
            ))
            .into_response();
        }
        canonical
    };

    let Some(provider) = state.providers.for_model(&model) else {
        return AegisError::AllProvidersFailed("no embedding provider configured".into())
            .into_response();
    };

    let credential = match resolve_credential(&state, &auth_context, provider.id()).await {
        Ok(credential) => credential,
        Err(e) => return e.into_response(),
    };

    let base = credential
        .base_url
        .as_deref()
        .unwrap_or_else(|| provider.default_base_url());
    let url = format!("{}/embeddings", base.trim_end_matches('/'));

    let bare = model.split_once('/').map(|(_, m)| m).unwrap_or(&model);
    let mut payload = request.clone();
    if let Some(map) = payload.as_object_mut() {
        map.insert("model".into(), serde_json::json!(bare));
    }

    // Projected at the served model's price on the input's estimated tokens: embeddings
    // bill input only, and the estimate is the one the usage event falls back to.
    let projected_tokens = (embedding_input_chars(&request["input"]) / 4).max(1);
    let projected = state
        .pricing()
        .cost(&model, projected_tokens, 0)
        .unwrap_or(MicroCents::ZERO);
    let reservation = match reserve_projection(
        &state,
        &auth_context,
        projected,
        projected_tokens as i64,
        &model,
        "/v1/embeddings",
    )
    .await
    {
        Ok(Ok((reservation, _))) => reservation,
        Ok(Err(refusal)) => return refusal.into_response(),
        Err(e) => return e.into_response(),
    };

    let mut builder = state.http.post(&url).json(&payload);
    for (name, value) in provider.auth_headers(&credential) {
        builder = builder.header(name, value);
    }

    let provider_started = Instant::now();
    match builder.send().await {
        Ok(upstream) => {
            let status =
                StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let text = upstream.text().await.unwrap_or_default();
            let provider_ms = provider_started.elapsed().as_secs_f64() * 1000.0;
            match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(json) => {
                    // The provider billed this call, so it is metered like a chat
                    // completion. `/v1/embeddings` used to emit no usage event at all:
                    // every embedding was free to the customer and invisible to budgets
                    // (2026-10-25 pricing review).
                    if status.is_success() {
                        let mut event = embedding_usage_event(
                            &state,
                            &auth_context,
                            &request,
                            &json,
                            &model,
                            provider.id(),
                            started.elapsed().as_secs_f64() * 1000.0,
                            provider_ms,
                        );
                        if pii_redacted {
                            event.explanation.push(
                                "the organisation's PII policy redacted the input before the \
                                 provider received it"
                                    .to_string(),
                            );
                        }
                        // The held projection becomes the real cost, as for a chat
                        // completion.
                        event.reserved_tokens = reservation.reserved_tokens();
                        event.reserved_mc = reservation.commit();
                        match usage::emit(state.store.as_ref(), &event).await {
                            Ok(_) => state.metrics.record_usage_event(),
                            Err(e) => tracing::error!(
                                request_id = %event.request_id,
                                org_id = %auth_context.org_id,
                                error = %e,
                                "usage event lost: an embedding request was served and is \
                                 billable, but could not be persisted"
                            ),
                        }
                    } else {
                        // Refused by the provider: nothing to bill, so the projection goes
                        // back. Recorded all the same — a refused embedding used to leave
                        // no row, so the request log showed nothing happened (LQ-020).
                        reservation.release(state.store.as_ref()).await;
                        record_rejection_for_model(
                            &state,
                            &auth_context,
                            &model,
                            "/v1/embeddings",
                            status.as_u16(),
                            "provider_error",
                        )
                        .await;
                    }
                    (status, Json(json)).into_response()
                }
                Err(_) => {
                    reservation.release(state.store.as_ref()).await;
                    // Unparseable provider body. Recorded, like every other embedding
                    // failure, so the request is visible rather than absent (LQ-020).
                    record_rejection_for_model(
                        &state,
                        &auth_context,
                        &model,
                        "/v1/embeddings",
                        502,
                        "provider_error",
                    )
                    .await;
                    AegisError::Provider {
                        provider: provider.id().to_string(),
                        status: 502,
                        message: crate::providers::extract_provider_error(&text),
                    }
                    .into_response()
                }
            }
        }
        Err(e) => {
            reservation.release(state.store.as_ref()).await;
            // The provider could not be reached at all (LQ-020).
            record_rejection_for_model(
                &state,
                &auth_context,
                &model,
                "/v1/embeddings",
                502,
                "provider_error",
            )
            .await;
            AegisError::Provider {
                provider: provider.id().to_string(),
                status: 502,
                message: e.to_string(),
            }
            .into_response()
        }
    }
}

/// Apply the organisation's PII policy to an embeddings request's `input`, in place: a
/// string, an array of strings, or anything nested — token-id arrays are numbers and pass
/// untouched. True when the policy required redaction for this request.
async fn redact_embedding_pii_if_required(
    state: &AppState,
    auth: &AuthContext,
    request: &mut serde_json::Value,
) -> bool {
    let Some(policy) = load_policy(state, auth).await else {
        return false;
    };
    let context = crate::engine::policy::PolicyContext {
        complexity: None,
        model_requested: request["model"].as_str().unwrap_or_default().to_string(),
        team: auth.team_name.clone(),
        user: auth.user_email.clone(),
        routing_mode: None,
        requires_tools: false,
        estimated_input_tokens: embedding_input_chars(&request["input"]) / 4,
    };
    if !policy.redacts_pii_for(&context) {
        return false;
    }
    if let Some(input) = request.get_mut("input") {
        redact_embedding_input(input);
    }
    true
}

/// Redact every string in an embeddings `input`; returns how many changed.
fn redact_embedding_input(input: &mut serde_json::Value) -> usize {
    match input {
        serde_json::Value::String(text) => usize::from(crate::engine::pii::redact_in_place(text)),
        serde_json::Value::Array(items) => items.iter_mut().map(redact_embedding_input).sum(),
        _ => 0,
    }
}

/// The usage event for one served embedding request.
///
/// Tokens are the provider's `usage.prompt_tokens` (OpenAI's and Mistral's shape). A
/// response without them is billed as an estimate from the input text, flagged as one,
/// exactly as a chat completion without usage is: never $0. Embeddings bill input only.
///
/// The endpoint serves the cheapest embedding model whatever the caller named, so the
/// savings baseline is the served model's own cost: claiming the difference as savings,
/// and a fee on it, for a substitution the caller never chose would bill them for it
/// (ASSUMPTION, recorded for the lead).
#[allow(clippy::too_many_arguments)]
fn embedding_usage_event(
    state: &AppState,
    auth: &AuthContext,
    request: &serde_json::Value,
    response: &serde_json::Value,
    served_model: &str,
    provider: &str,
    total_ms: f64,
    provider_ms: f64,
) -> UsageEvent {
    let reported = response
        .pointer("/usage/prompt_tokens")
        .or_else(|| response.pointer("/usage/total_tokens"))
        .and_then(|v| v.as_u64())
        .filter(|&tokens| tokens > 0);
    let tokens = TokenUsage {
        input_tokens: reported
            .unwrap_or_else(|| embedding_input_chars(&request["input"]) / 4)
            .max(1),
        estimated: reported.is_none(),
        ..Default::default()
    };
    let cost = state.pricing().metered_cost(served_model, &tokens);
    let requested_model = request["model"]
        .as_str()
        .unwrap_or(served_model)
        .to_string();
    let mut event = UsageEvent::new(
        Uuid::new_v4(),
        auth.org_id,
        auth.api_key_id,
        auth.team_id,
        requested_model,
        served_model.to_string(),
        provider.to_string(),
        tokens,
        SavingsBreakdown::passthrough(cost),
        total_ms.round() as u32,
        (total_ms - provider_ms).max(0.0),
        CacheOutcome::Skipped,
        RoutingReason::Passthrough,
        None,
        200,
    );
    event.input_cost_mc = cost.as_i64();
    event.region = Some(state.config.region.clone());
    event.user_id = auth.user_id;
    event
}

/// Characters of text in an embeddings `input`: a string or an array of strings. A token-id
/// array counts four characters, so one estimated token, per id.
fn embedding_input_chars(input: &serde_json::Value) -> u64 {
    match input {
        serde_json::Value::String(text) => text.chars().count() as u64,
        serde_json::Value::Array(items) => items.iter().map(embedding_input_chars).sum(),
        serde_json::Value::Number(_) => 4,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {

    /// Compression's removed tokens reach the billable saving, not just a header.
    ///
    /// Until D-024 the baseline was priced on the tokens the provider actually received, so
    /// a request compacted from 161,705 prompt tokens to 74,317 recorded `gross_savings` of
    /// zero: the customer paid less and the record said nothing was saved, which also meant
    /// no savings share was ever invoiced on compression. The numbers below are that live
    /// request (`e3272383`, 2026-10-27, gpt-4o-mini at $0.15/Mtok input).
    #[test]
    fn d024_compression_tokens_are_priced_into_the_baseline() {
        let delivered = crate::types::TokenUsage {
            input_tokens: 74_317,
            output_tokens: 36,
            ..Default::default()
        };
        let removed = 87_388u64;

        let baseline = baseline_tokens(&delivered, removed);
        assert_eq!(
            baseline.input_tokens, 161_705,
            "the requested model would have been sent the uncompressed prompt"
        );
        assert_eq!(
            baseline.output_tokens, delivered.output_tokens,
            "compression never touches the answer, only the prompt"
        );

        // Nothing removed: the baseline is the delivered usage, untouched.
        let unchanged = baseline_tokens(&delivered, 0);
        assert_eq!(unchanged.input_tokens, delivered.input_tokens);

        // And the saving that falls out of it is non-zero even when the requested model is
        // the served one — a passthrough request, where routing explains nothing at all.
        let rate_per_mtok = MicroCents::new(150_000); // $0.15 per million tokens
        let cost = |t: &crate::types::TokenUsage| {
            MicroCents::cost_for_tokens(rate_per_mtok, t.input_tokens)
        };
        let savings = savings_for(false, cost(&baseline), cost(&delivered), 0);
        assert!(
            savings.gross_savings.as_i64() > 0,
            "a compacted passthrough request must record a saving; got {}",
            savings.gross_savings.as_i64()
        );
    }
    use super::*;
    use crate::db::repo::KeyContext;
    use crate::providers::mock::{MockBehavior, MockProvider};
    use crate::providers::ProviderRegistry;
    use crate::types::{Message, ModelTier, Role, ToolCallDelta};
    use std::sync::Arc;

    #[test]
    fn to_openai_stream_chunk_renders_a_tool_call_delta() {
        // The outbound half of the fix: whatever provider actually produced this chunk
        // (Anthropic, Gemini, or an OpenAI-shaped one whose raw bytes weren't safe to
        // forward verbatim — see the shape check at the streaming loop's call site), a
        // normalised ToolCallDelta must render as real OpenAI delta.tool_calls shape.
        let request_id = Uuid::new_v4();
        let chunk = crate::types::StreamChunk {
            tool_call: Some(ToolCallDelta {
                index: 0,
                id: Some("call_1".to_string()),
                name: Some("get_weather".to_string()),
                arguments_fragment: "{\"city\":".to_string(),
                extra_content: None,
            }),
            ..Default::default()
        };

        let rendered = to_openai_stream_chunk(&request_id, "gpt-4o", &chunk);
        let delta = &rendered["choices"][0]["delta"];
        assert_eq!(delta["tool_calls"][0]["index"], 0);
        assert_eq!(delta["tool_calls"][0]["id"], "call_1");
        assert_eq!(delta["tool_calls"][0]["type"], "function");
        assert_eq!(delta["tool_calls"][0]["function"]["name"], "get_weather");
        assert_eq!(
            delta["tool_calls"][0]["function"]["arguments"],
            "{\"city\":"
        );
        assert!(
            delta.get("content").is_none(),
            "no text on a tool-only chunk"
        );
    }

    #[test]
    fn a_continuing_tool_call_fragment_omits_id_and_name() {
        // Repeating id/name on every fragment would tell an OpenAI SDK a new call started
        // each time — only the opening fragment gets them.
        let request_id = Uuid::new_v4();
        let chunk = crate::types::StreamChunk {
            tool_call: Some(ToolCallDelta {
                index: 0,
                id: None,
                name: None,
                arguments_fragment: "\"Paris\"}".to_string(),
                extra_content: None,
            }),
            ..Default::default()
        };

        let rendered = to_openai_stream_chunk(&request_id, "gpt-4o", &chunk);
        let entry = &rendered["choices"][0]["delta"]["tool_calls"][0];
        assert!(entry.get("id").is_none());
        assert!(entry.get("type").is_none());
        assert_eq!(entry["function"]["arguments"], "\"Paris\"}");
    }

    #[test]
    fn a_text_only_chunk_carries_no_tool_calls_field_at_all() {
        // The field must be genuinely absent, not present-and-empty — an SDK checking
        // `if delta.tool_calls` would otherwise see a truthy empty array.
        let request_id = Uuid::new_v4();
        let chunk = crate::types::StreamChunk {
            delta: "Hello".to_string(),
            ..Default::default()
        };
        let rendered = to_openai_stream_chunk(&request_id, "gpt-4o", &chunk);
        assert!(rendered["choices"][0]["delta"].get("tool_calls").is_none());
        assert_eq!(rendered["choices"][0]["delta"]["content"], "Hello");
    }

    /// State wired to a mock provider, with pooled credentials so the pipeline can run
    /// end to end without a database, a network, or an API key.
    fn test_state(mock: Arc<MockProvider>) -> AppState {
        let mut registry = ProviderRegistry::with_builtins();
        registry.register(mock);

        let mut config = crate::config::Config::for_tests();
        config
            .shared_provider_keys
            .insert("mock".into(), vec!["pooled-test-key".into()]);
        config
            .shared_provider_keys
            .insert("openai".into(), vec!["pooled-test-key".into()]);

        // A pricing table containing ONLY mock models.
        //
        // Seeding the real table here would be a subtle trap: the router would correctly
        // find that a real provider offers a cheaper capable model, and the test would
        // make live API calls to OpenAI. Restricting the table keeps routing inside the
        // mock provider, so these tests are hermetic and fast.
        let mut pricing = crate::metering::pricing::PricingTable::new();
        pricing.insert(crate::metering::pricing::ModelPricing {
            model_id: "mock/mock-premium".into(),
            provider: "mock".into(),
            display_name: "Mock Premium".into(),
            tier: ModelTier::Premium,
            input_per_mtok: MicroCents::from_usd_per_mtok(10.0),
            output_per_mtok: MicroCents::from_usd_per_mtok(30.0),
            context_window: 128_000,
            supports_tools: true,
            supports_vision: true,
            supports_chat: true,
            is_active: true,
            source: "test".into(),
            cache: Default::default(),
            long_context: None,
        });
        pricing.insert(crate::metering::pricing::ModelPricing {
            model_id: "mock/mock-cheap".into(),
            provider: "mock".into(),
            display_name: "Mock Cheap".into(),
            tier: ModelTier::Cheap,
            input_per_mtok: MicroCents::from_usd_per_mtok(0.10),
            output_per_mtok: MicroCents::from_usd_per_mtok(0.40),
            context_window: 128_000,
            supports_tools: true,
            supports_vision: true,
            supports_chat: true,
            is_active: true,
            source: "test".into(),
            cache: Default::default(),
            long_context: None,
        });

        AppState {
            config: Arc::new(config),
            pricing: Arc::new(std::sync::RwLock::new(
                crate::metering::pricing::PricingSnapshot::from_table(pricing),
            )),
            providers: Arc::new(registry),
            ..AppState::for_tests()
        }
    }

    /// [`test_state`] on the legacy pipeline (`AEGIS_ROUTING_STRATEGY=legacy`), for the
    /// tests that characterise it: the kill switch must keep behaving exactly as before.
    fn legacy_state(mock: Arc<MockProvider>) -> AppState {
        with_strategy(test_state(mock), crate::config::RoutingStrategy::Legacy)
    }

    fn with_strategy(state: AppState, strategy: crate::config::RoutingStrategy) -> AppState {
        let mut config = (*state.config).clone();
        config.routing_strategy = strategy;
        AppState {
            config: Arc::new(config),
            ..state
        }
    }

    fn auth_context(plan: &str) -> AuthContext {
        AuthContext::from_key(KeyContext {
            api_key_id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            team_id: None,
            assigned_to_user_id: None,
            rate_limit_per_minute: 1_000,
            monthly_budget_mc: None,
            allowed_models: None,
            plan: plan.to_string(),
            savings_share_bp: 2_000,
            zero_retention: false,
            org_region: "test".into(),
            team_name: None,
            user_email: None,
            key_default_routing_mode: None,
            team_default_routing_mode: None,
            org_default_routing_mode: None,
        })
    }

    #[tokio::test]
    async fn a_simple_request_routes_to_the_cheaper_model_and_saves_money() {
        // The end-to-end commercial claim, measured. On legacy, a named premium model is
        // downgraded by tier; routing v2 keeps a named model within its ability tolerance
        // (the mock models are unprofiled, so their tier defaults are 0.24 apart) and is
        // covered by `routing_v2_routes_a_simple_auto_request_cheaply_and_saves_money`.
        let mock = Arc::new(MockProvider::returning("Paris"));
        let state = legacy_state(Arc::clone(&mock));
        let auth = auth_context("pro");

        let request =
            NormalizedRequest::simple("mock/mock-premium", "What is the capital of France?");
        let outcome = execute(&state, &auth, request, RoutingHint::Auto)
            .await
            .unwrap();

        assert_eq!(outcome.served_model, "mock/mock-cheap");
        assert_eq!(outcome.requested_model, "mock/mock-premium");
        assert_eq!(outcome.routing_reason, RoutingReason::Complexity);
        assert!(outcome.savings.gross_savings > MicroCents::ZERO);
        assert!(outcome.savings.aegis_fee > MicroCents::ZERO);
        assert_eq!(
            outcome.savings.aegis_fee + outcome.savings.customer_net,
            outcome.savings.gross_savings
        );
        assert_eq!(mock.last_model().as_deref(), Some("mock/mock-cheap"));
    }

    #[tokio::test]
    async fn a_complex_request_is_served_by_the_requested_model() {
        let mock = Arc::new(MockProvider::returning("detailed analysis"));
        let state = test_state(Arc::clone(&mock));
        let auth = auth_context("pro");

        let request = NormalizedRequest::simple(
            "mock/mock-premium",
            "Analyze this stack trace, diagnose the root cause, and architect a fix that \
             prevents the same class of bug.",
        );
        let outcome = execute(&state, &auth, request, RoutingHint::Auto)
            .await
            .unwrap();

        assert_eq!(outcome.served_model, "mock/mock-premium");
        assert_eq!(outcome.savings.gross_savings, MicroCents::ZERO);
        assert_eq!(outcome.savings.aegis_fee, MicroCents::ZERO);
    }

    #[tokio::test]
    async fn the_passthrough_hint_forces_the_requested_model() {
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = test_state(Arc::clone(&mock));
        let auth = auth_context("pro");

        let request = NormalizedRequest::simple("mock/mock-premium", "What is 2+2?");
        let outcome = execute(&state, &auth, request, RoutingHint::Passthrough)
            .await
            .unwrap();

        assert_eq!(outcome.served_model, "mock/mock-premium");
        assert_eq!(outcome.routing_reason, RoutingReason::UserOverride);
    }

    #[tokio::test]
    async fn on_pooled_keys_an_unpriced_model_is_refused_rather_than_served_at_no_cost() {
        // This state's organisation has no key of its own, so it is served on the pooled
        // keys. An unpriced model used to pass through here, metered at $0 on a key the
        // platform pays for (this test asserted exactly that); it is refused before any
        // provider call now (track Q review round 3). An organisation on its own keys
        // still gets the passthrough without an invented cost:
        // `security_regressions::pq015_a_discovered_unpriced_id_is_recorded_but_never_billed_listed_or_routed`
        // and `router::tests::on_pooled_keys_a_model_the_table_cannot_price_is_refused`.
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = test_state(Arc::clone(&mock));
        for (plan, model) in [("free", "mock/mock-unpriced"), ("pro", "mock-model")] {
            let auth = auth_context(plan);
            let request = NormalizedRequest::simple(model, "hello");
            match execute(&state, &auth, request, RoutingHint::Auto).await {
                Err(AegisError::ModelNotAllowed(message)) => {
                    assert!(message.contains("no price on this platform"), "{message}")
                }
                Err(other) => panic!("{model}: refused for the wrong reason: {other:?}"),
                Ok(outcome) => panic!("{model}: served on {}", outcome.served_model),
            }
        }
        assert_eq!(mock.call_count(), 0);
    }

    #[tokio::test]
    async fn a_stream_the_router_refuses_gives_its_budget_reservation_back() {
        // Track Q review round 3: `stream_chat` returned a routing error with `?`, so a
        // refused stream (here an unpriced model on the pooled keys) kept its projection
        // reserved until reconciliation, and each refusal shrank the scope's headroom.
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = test_state(Arc::clone(&mock));
        let auth = auth_context("free");
        let budget::BudgetOutcome::Allowed(reservation) = budget::check_and_reserve(
            state.store.as_ref(),
            &auth,
            &budget::BudgetLimits::default(),
            None,
            250_000,
            0,
        )
        .await
        .unwrap() else {
            panic!("no limit is configured");
        };
        let spend = || async {
            crate::metering::usage::current_spend(state.store.as_ref(), auth.org_id)
                .await
                .as_i64()
        };
        assert_eq!(spend().await, 250_000);

        let request = NormalizedRequest {
            stream: true,
            ..NormalizedRequest::simple("mock/mock-unpriced", "hello")
        };
        match stream_chat(
            &state,
            &auth,
            request,
            RoutingHint::Auto,
            reservation,
            crate::cache::v2::CacheControl::default(),
        )
        .await
        {
            Err(AegisError::ModelNotAllowed(_)) => {}
            Err(other) => panic!("refused for the wrong reason: {other:?}"),
            Ok(_) => panic!("the stream was opened"),
        }
        assert_eq!(spend().await, 0, "the projection is given back");
        assert_eq!(mock.call_count(), 0);
    }

    /// [`test_state`] with two pooled keys for the mock provider, so the gateway's
    /// confirmation probe goes to the in-process mock and never leaves the process.
    fn two_pooled_mock_keys(mock: Arc<MockProvider>) -> AppState {
        let mut config = crate::config::Config::for_tests();
        config.shared_provider_keys.insert(
            "mock".into(),
            vec!["sk-pool-one".into(), "sk-pool-two".into()],
        );
        AppState {
            config: Arc::new(config),
            ..test_state(mock)
        }
    }

    fn mock_not_found(status: u16) -> AegisError {
        AegisError::Provider {
            provider: "mock".into(),
            status,
            message: "The model `mock-premium` does not exist or you do not have access to it."
                .into(),
        }
    }

    #[tokio::test]
    async fn one_pooled_keys_404_does_not_take_a_model_away_while_another_pooled_key_serves_it() {
        // Track Q review round 3: pooled keys are handed out round-robin and may come from
        // projects with different model access. A model is unavailable on the pool once
        // every pooled key for its provider has said it does not exist — each to the
        // gateway's own probe.
        let mock = Arc::new(MockProvider::failing(
            404,
            "The model `mock-premium` does not exist or you do not have access to it.",
        ));
        let state = two_pooled_mock_keys(Arc::clone(&mock));
        let org = Uuid::new_v4();
        let unavailable = || async { load_org_reach(&state, org, "free").await };
        let reach = unavailable().await;
        assert!(reach.is_pool_scope() && reach.on_pooled_keys());

        let key_one = Credential::new("sk-pool-one");
        let key_two = Credential::new("sk-pool-two");
        let not_found = mock_not_found(404);
        learn_availability(
            &state,
            &reach,
            "mock/mock-premium",
            "mock",
            &key_one,
            Err(&not_found),
        )
        .await;
        // The request's 404 was only a reason to ask: the mark comes from the probe.
        assert_eq!(mock.call_count(), 1, "one confirmation probe");
        assert_eq!(mock.calls()[0].sent_text, "ping");
        let reach = unavailable().await;
        assert_eq!(reach.marks.len(), 1, "{:?}", reach.marks);
        assert!(
            !reach.evidence.unavailable.contains("mock/mock-premium"),
            "the second pooled key may serve it"
        );
        assert!(reach.marks.iter().all(|mark| !mark.contains("sk-pool")));

        learn_availability(
            &state,
            &reach,
            "mock/mock-premium",
            "mock",
            &key_two,
            Err(&not_found),
        )
        .await;
        let reach = unavailable().await;
        assert!(reach.evidence.unavailable.contains("mock/mock-premium"));

        // Access granted to the first key's project: its success clears its own mark.
        learn_availability(
            &state,
            &reach,
            "mock/mock-premium",
            "mock",
            &key_one,
            Ok(()),
        )
        .await;
        let reach = unavailable().await;
        assert!(!reach.evidence.unavailable.contains("mock/mock-premium"));
        assert_eq!(
            reach.marks.len(),
            1,
            "key two's mark stands: {:?}",
            reach.marks
        );
    }

    #[tokio::test]
    async fn on_the_pool_a_not_found_answer_the_pooled_key_does_not_confirm_marks_nothing() {
        // Track Q review round 3: an answer to a tenant's request is shaped by what that
        // tenant sent, and under `pool` a mark takes the model away from every pooled
        // organisation. The pooled key still serves the model, so the probe succeeds and
        // nothing is marked; a repeat inside the probe interval does not probe again.
        let mock = Arc::new(MockProvider::returning("pong"));
        let state = two_pooled_mock_keys(Arc::clone(&mock));
        let org = Uuid::new_v4();
        let reach = load_org_reach(&state, org, "free").await;
        let key_one = Credential::new("sk-pool-one");
        for _ in 0..3 {
            learn_availability(
                &state,
                &reach,
                "mock/mock-premium",
                "mock",
                &key_one,
                Err(&mock_not_found(404)),
            )
            .await;
        }
        assert_eq!(
            mock.call_count(),
            1,
            "one probe per model and key per interval"
        );
        let reach = load_org_reach(&state, org, "free").await;
        assert!(reach.marks.is_empty(), "{:?}", reach.marks);

        // A 400 that merely contains a not-found sentence is not even a reason to ask.
        learn_availability(
            &state,
            &reach,
            "mock/mock-cheap",
            "mock",
            &key_one,
            Err(&AegisError::Provider {
                provider: "mock".into(),
                status: 400,
                message: "Unrecognized request argument supplied: model_not_found_mock-cheap"
                    .into(),
            }),
        )
        .await;
        assert_eq!(mock.call_count(), 1);
        assert!(load_org_reach(&state, org, "free").await.marks.is_empty());
    }

    #[tokio::test]
    async fn on_an_organisations_own_keys_the_providers_not_found_answer_marks_at_once() {
        // Only the organisation's own routing hears what its requests made the provider
        // say, so no probe is spent confirming it.
        let mock = Arc::new(MockProvider::returning("pong"));
        let state = two_pooled_mock_keys(Arc::clone(&mock));
        let org = Uuid::new_v4();
        let reach = OrgReach {
            scope: crate::engine::reachability::credential_scope(org, true),
            ..OrgReach::default()
        };
        learn_availability(
            &state,
            &reach,
            "mock/mock-premium",
            "mock",
            &Credential::new("sk-own"),
            Err(&mock_not_found(404)),
        )
        .await;
        assert_eq!(mock.call_count(), 0);
        let marks =
            crate::engine::reachability::load_unavailable(state.store.as_ref(), &reach.scope).await;
        assert_eq!(
            marks,
            ["mock/mock-premium".to_string()].into_iter().collect()
        );
        assert!(
            crate::engine::reachability::load_unavailable(state.store.as_ref(), "pool")
                .await
                .is_empty()
        );
    }

    #[test]
    fn a_forced_substitution_claims_no_savings_and_charges_no_fee() {
        // Integration review (release 2): a credential gap or an outage served by a
        // cheaper like-for-like model was attributed savings against the named model, and
        // the savings share charged on them.
        let baseline = MicroCents(10_000);
        let actual = MicroCents(1_000);
        let forced = savings_for(true, baseline, actual, 2_000);
        assert_eq!(forced, SavingsBreakdown::passthrough(actual));
        assert_eq!(forced.aegis_fee, MicroCents::ZERO);
        assert_eq!(forced.gross_savings, MicroCents::ZERO);
        // Every other decision keeps the usual attribution.
        let chosen = savings_for(false, baseline, actual, 2_000);
        assert_eq!(chosen, SavingsBreakdown::compute(baseline, actual, 2_000));
        assert!(chosen.aegis_fee > MicroCents::ZERO);
        let decision = |forced_substitution| crate::engine::router::RoutingDecision {
            exact: false,
            forced_substitution,
            served_model: "openai/gpt-5.1".into(),
            provider: "openai".into(),
            reason: RoutingReason::Policy,
            complexity_score: None,
            candidates_considered: 1,
            explanation: Vec::new(),
        };
        assert_eq!(
            savings_for_decision(&decision(true), false, baseline, actual, 2_000),
            forced
        );
        assert_eq!(
            savings_for_decision(&decision(false), false, baseline, actual, 2_000),
            chosen
        );

        // Track R review round 5: an alternate that answered for a model the caller named
        // is a substitution nobody chose too. `passthrough_capped` sets
        // `forced_substitution: false` (at decision time the named model *was* the answer),
        // and the chain's alternates are ordered by price, so without this the savings
        // share was invoiced whenever a named model's provider failed over to a cheaper
        // same-tier alternate — on the kill switch as well as on v2.
        let named = |reason| crate::engine::router::RoutingDecision {
            reason,
            ..decision(false)
        };
        assert_eq!(
            savings_for_decision(
                &named(RoutingReason::Passthrough),
                true,
                baseline,
                actual,
                2_000
            ),
            forced,
            "a fallback answered for the model the caller named"
        );
        assert_eq!(
            savings_for_decision(
                &named(RoutingReason::Passthrough),
                false,
                baseline,
                actual,
                2_000
            ),
            chosen,
            "the named model itself answering is still a passthrough with its own price"
        );
        assert_eq!(
            savings_for_decision(
                &named(RoutingReason::Complexity),
                true,
                baseline,
                actual,
                2_000
            ),
            chosen,
            "a planned route's own fallbacks are part of the routing decision"
        );
    }

    #[test]
    fn the_fallback_chain_never_ends_on_a_named_model_the_credentials_cannot_serve() {
        // Track Q review round 3: a named model substituted because the org's credentials
        // cannot serve it was appended as the chain's last attempt anyway, so an outage of
        // the substitute ended on a guaranteed 404 that refreshed the mark and replaced
        // the real error.
        let state = AppState::for_tests();
        let decision = crate::engine::router::RoutingDecision {
            exact: false,
            forced_substitution: false,
            served_model: "openai/gpt-5.1".into(),
            provider: "openai".into(),
            reason: RoutingReason::Policy,
            complexity_score: None,
            candidates_considered: 1,
            explanation: Vec::new(),
        };
        let openai_byok = || OrgReach {
            configured_providers: Some(["openai".to_string()].into_iter().collect()),
            scope: crate::engine::reachability::credential_scope(Uuid::new_v4(), true),
            ..OrgReach::default()
        };
        let tail = |reach: &OrgReach| chain_tail(&state, &decision, "openai/gpt-4.1", reach);

        // Reachable: a total failure still ends on what the caller asked for.
        assert_eq!(tail(&openai_byok()), "openai/gpt-4.1");
        // A listing that lacks it is not enough to drop it (CLAUDE.md rule 4).
        let mut listed = openai_byok();
        listed
            .evidence
            .add_listing("openai", ["gpt-5.1".to_string()]);
        assert_eq!(tail(&listed), "openai/gpt-4.1");

        // OpenAI said it has no such model for this key, or there is no OpenAI key.
        let mut marked = openai_byok();
        marked
            .evidence
            .unavailable
            .insert("openai/gpt-4.1".to_string());
        let no_key = OrgReach {
            configured_providers: Some(["google".to_string()].into_iter().collect()),
            ..openai_byok()
        };
        for reach in [marked, no_key] {
            assert_eq!(tail(&reach), "openai/gpt-5.1");
            let chain = FallbackChain::build_scoped(
                &decision.served_model,
                &decision.provider,
                &tail(&reach),
                "openai",
                &[],
                None,
            );
            assert!(chain
                .attempts
                .iter()
                .all(|attempt| attempt.model_id != "openai/gpt-4.1"));
        }
    }

    #[test]
    fn lq002_a_passthrough_request_gets_no_cross_provider_alternates() {
        // A table where another provider offers a same-tier substitute, so the only thing
        // standing between a passthrough request and that substitute is the hint.
        let state = test_state(Arc::new(MockProvider::returning("answer")));
        let mut pricing = (*state.pricing()).clone();
        let mut substitute = pricing.get("mock/mock-premium").unwrap().clone();
        substitute.model_id = "openai/gpt-4o".into();
        substitute.provider = "openai".into();
        pricing.insert(substitute);
        let state = AppState {
            pricing: Arc::new(std::sync::RwLock::new(
                crate::metering::pricing::PricingSnapshot::from_table(pricing),
            )),
            ..state
        };
        let request = NormalizedRequest::simple("mock/mock-premium", "What is 2+2?");
        let decision = |reason, exact| crate::engine::router::RoutingDecision {
            exact,
            forced_substitution: false,
            served_model: "mock/mock-premium".into(),
            provider: "mock".into(),
            reason,
            complexity_score: None,
            candidates_considered: 0,
            explanation: Vec::new(),
        };

        let kept = alternates_for(
            &state,
            &request,
            &decision(RoutingReason::Passthrough, false),
            None,
            None,
            None,
        );
        assert_eq!(
            kept,
            vec![("openai/gpt-4o".to_string(), "openai".to_string())],
            "a request the router keeps on its model still gets same-tier redundancy"
        );

        for (reason, what) in [
            (RoutingReason::UserOverride, "an explicit passthrough"),
            (RoutingReason::Policy, "a policy pin or policy passthrough"),
        ] {
            let forced =
                alternates_for(&state, &request, &decision(reason, true), None, None, None);
            assert!(
                forced.is_empty(),
                "{what} must never be answered by a different model"
            );
        }
    }

    #[test]
    fn lq003_a_4xx_on_the_half_open_probe_gives_the_probe_slot_back() {
        // Hotfix review: with 4xx no longer counting toward the circuit, nothing cleared
        // `probing` after a 4xx probe, so the provider stayed half-open and skipped by
        // every caller until a restart.
        let state = test_state(Arc::new(MockProvider::returning("x")));
        state.health.force_half_open("mock");
        let probe = state
            .health
            .claim_probe("mock")
            .expect("the first caller probes");
        assert!(probe.is_probe());
        assert!(
            state.health.claim_probe("mock").is_none(),
            "and holds the only slot"
        );

        let not_found = AegisError::Provider {
            provider: "mock".into(),
            status: 404,
            message: "model not found".into(),
        };
        record_provider_failure(&state, "mock", &not_found);
        drop(probe); // the attempt ends, as the chain loop's iteration does

        assert_eq!(
            state.health.state("mock"),
            fallback::CircuitState::HalfOpen,
            "a 4xx says nothing about the provider, so the circuit does not re-open"
        );
        let next = state.health.claim_probe("mock");
        assert!(
            next.is_some(),
            "the slot is free again, so the next request can probe"
        );

        // A provider-side failure on the probe still re-opens the circuit as before.
        let unavailable = AegisError::Provider {
            provider: "mock".into(),
            status: 503,
            message: "overloaded".into(),
        };
        record_provider_failure(&state, "mock", &unavailable);
        drop(next);
        assert_eq!(state.health.state("mock"), fallback::CircuitState::Open);
    }

    #[test]
    fn a_timeout_retry_is_skipped_when_it_cannot_finish_before_the_deadline() {
        let config = crate::config::Config::for_tests();
        let timed_out = AegisError::ProviderTimeout(120);
        assert!(retry_fits_deadline(
            &config,
            &timed_out,
            config.provider_timeout
        ));
        assert!(
            !retry_fits_deadline(&config, &timed_out, config.provider_timeout_reasoning),
            "two 120 s calls cannot fit a 180 s deadline; the deadline would cancel the retry"
        );
        let unavailable = AegisError::Provider {
            provider: "openai".into(),
            status: 503,
            message: String::new(),
        };
        assert!(retry_fits_deadline(
            &config,
            &unavailable,
            config.provider_timeout_reasoning
        ));
    }

    #[test]
    fn thinking_models_get_the_reasoning_timeout() {
        for model in [
            "openai/gpt-5",
            "gpt-5.1",
            "openai/gpt-6-astra",
            "openai/o3-mini",
            "google/gemini-2.5-pro",
            "google/gemini-3.8-flash",
            "google/gemini-flash-latest",
            "deepseek/deepseek-reasoner",
        ] {
            assert!(is_reasoning_model(model), "{model}");
        }
        for model in [
            "openai/gpt-4.1",
            "openai/gpt-4o-mini",
            "google/gemini-2.0-flash",
            "anthropic/claude-haiku-5-5",
        ] {
            assert!(!is_reasoning_model(model), "{model}");
        }
    }

    #[tokio::test]
    async fn lq002_a_pinned_request_whose_pin_fails_never_reaches_the_requested_model() {
        // Re-review: alternates were gone, but the chain still ended on the caller's
        // requested model, so a failing pin was answered by the model the policy pinned away
        // from.
        let mock = Arc::new(MockProvider::failing(404, "model not found"));
        let state = test_state(Arc::clone(&mock));
        let auth = auth_context("pro");
        set_policy(
            &state,
            &auth,
            r#"[{"when": {}, "then": {"pin_model": "mock/mock-cheap"}}]"#,
        )
        .await;

        let request = NormalizedRequest::simple("mock/mock-premium", "What is 2+2?");
        let result = execute(&state, &auth, request, RoutingHint::Auto).await;

        assert!(result.is_err(), "the pin's error surfaces");
        let models: Vec<String> = mock.calls().into_iter().map(|c| c.model).collect();
        assert!(!models.is_empty());
        assert!(
            models.iter().all(|m| m == "mock/mock-cheap"),
            "only the pinned model may be called: {models:?}"
        );
    }

    #[tokio::test]
    async fn a_redaction_only_policy_leaves_smart_routing_on() {
        // The dashboard's PII template matched every request and, naming no routing field,
        // sent every request down the policy passthrough: PII protection turned smart
        // routing off for the whole organisation (re-review). Both strategies: legacy
        // downgrades the named model, v2 routes `auto` (it keeps a named model within its
        // tolerance whatever the policy says).
        for (strategy, model) in [
            (crate::config::RoutingStrategy::Legacy, "mock/mock-premium"),
            (crate::config::RoutingStrategy::V2, "auto"),
        ] {
            let mock = Arc::new(MockProvider::returning("4"));
            let state = with_strategy(test_state(Arc::clone(&mock)), strategy);
            let auth = auth_context("pro");
            set_policy(
                &state,
                &auth,
                r#"[{"when": {}, "then": {"redact_pii": true}}]"#,
            )
            .await;

            let request = NormalizedRequest::simple(model, "What is the capital of France?");
            let outcome = execute(&state, &auth, request, RoutingHint::Auto)
                .await
                .unwrap();

            assert_eq!(
                outcome.served_model, "mock/mock-cheap",
                "{strategy:?}: still routed to the cheaper model"
            );
            assert_eq!(
                outcome.routing_reason,
                RoutingReason::Complexity,
                "{strategy:?}"
            );
        }
    }

    #[test]
    fn lq002_the_router_marks_hint_pin_and_policy_passthrough_decisions_exact() {
        let pricing = crate::metering::pricing::PricingTable::with_seed_data();
        let health = fallback::ProviderHealth::new();
        let router = Router::with_classifier(Classifier::new());
        let request = NormalizedRequest::simple("openai/gpt-4o", "What is 2+2?");

        let hint = RoutingInputs {
            hint: RoutingHint::Passthrough,
            ..Default::default()
        };
        assert!(
            router
                .route(&request, &pricing, &health, &hint)
                .unwrap()
                .exact
        );

        let pin = RoutingPolicy::from_json(
            r#"[{"when": {}, "then": {"pin_model": "anthropic/claude-sonnet-4-5"}}]"#,
        );
        let pinned = RoutingInputs {
            policy: Some(&pin),
            ..Default::default()
        };
        let decision = router.route(&request, &pricing, &health, &pinned).unwrap();
        assert_eq!(decision.served_model, "anthropic/claude-sonnet-4-5");
        assert!(decision.exact, "a pinned decision must not be substituted");

        let routed = router
            .route(&request, &pricing, &health, &RoutingInputs::default())
            .unwrap();
        assert!(
            !routed.exact,
            "a model the router chose itself may fail over"
        );
    }

    /// Put a policy where `load_policy` reads it first, the per-org policy cache.
    async fn set_policy(state: &AppState, auth: &AuthContext, rules: &str) {
        state
            .store
            .set_ex(
                &format!("aegis:policy:{}", auth.org_id),
                rules,
                std::time::Duration::from_secs(300),
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn lq023_redaction_happens_before_the_cache_and_the_provider() {
        let mock = Arc::new(MockProvider::returning("noted"));
        let state = test_state(Arc::clone(&mock));
        let mut auth = auth_context("pro");
        // "My email is …" is a personal request, and cache v2 caches one only when there
        // is an identity to scope the entry to (`NoCache::PersonalWithoutUser`). The
        // caller here is a key with an assignee, as the live QA's was.
        auth.user_id = Some(Uuid::new_v4());
        let request = NormalizedRequest::simple(
            "mock/mock-premium",
            "My email is priya.kulkarni@fernwood.example, please confirm.",
        );

        // Seeded before any policy exists: the provider sees the raw email and the
        // answer is cached under the unredacted request.
        execute(&state, &auth, request.clone(), RoutingHint::Passthrough)
            .await
            .unwrap();
        assert!(mock.calls()[0]
            .sent_text
            .contains("priya.kulkarni@fernwood.example"));

        // Redaction switched on: the same request must neither hit the entry cached from
        // the raw text (live QA got the raw email back from the exact cache, LQ-023) nor
        // send the email upstream.
        set_policy(
            &state,
            &auth,
            r#"[{"when": {}, "then": {"redact_pii": true}}]"#,
        )
        .await;
        let redacted = execute(&state, &auth, request.clone(), RoutingHint::Passthrough)
            .await
            .unwrap();
        assert_eq!(
            redacted.cache,
            CacheOutcome::Miss,
            "no pre-redaction cache hit"
        );
        assert_eq!(mock.call_count(), 2);
        let sent = &mock.calls()[1].sent_text;
        assert!(
            !sent.contains("priya.kulkarni@fernwood.example"),
            "sent: {sent}"
        );

        // A rule written for someone else leaves this caller's request alone (LQ-024).
        set_policy(
            &state,
            &auth,
            r#"[{"when": {"user": "someone-else@example.com"}, "then": {"redact_pii": true}}]"#,
        )
        .await;
        let unscoped = execute(&state, &auth, request, RoutingHint::Passthrough)
            .await
            .unwrap();
        assert_eq!(
            unscoped.cache,
            CacheOutcome::Exact,
            "unredacted again, so it matches the entry cached from the raw request"
        );
    }

    #[tokio::test]
    async fn redaction_catches_pii_in_parts_colour_codes_and_doubled_spaces() {
        // Hotfix final review: redacting before compression let PII through in array
        // content, in terminal-coloured tool output and with doubled spaces.
        let mock = Arc::new(MockProvider::returning("ok"));
        let state = test_state(Arc::clone(&mock));
        let auth = auth_context("pro");
        set_policy(
            &state,
            &auth,
            r#"[{"when": {}, "then": {"redact_pii": true}}]"#,
        )
        .await;

        let parts = Message {
            role: Role::User,
            content: Some(crate::types::Content::Parts(vec![serde_json::json!({
                "type": "text",
                "text": "My email is priya.kulkarni@fernwood.example  please confirm."
            })])),
            name: None,
            tool_calls: None,
            tool_call_id: None,
        };
        let coloured = Message::text(
            Role::User,
            "env: \u{1b}[1mAKIAABCDEFGHIJKLMNOP\u{1b}[0m set",
        );
        let spaced = Message::text(
            Role::User,
            "card 4111  2222  3333  4444 and ssn 123  45  6789",
        );
        for (label, message, secrets) in [
            ("parts", parts, vec!["priya.kulkarni@fernwood.example"]),
            ("ansi", coloured, vec!["AKIAABCDEFGHIJKLMNOP"]),
            ("spaces", spaced, vec!["4111", "6789"]),
        ] {
            mock.reset();
            let request = NormalizedRequest {
                messages: vec![message],
                ..NormalizedRequest::simple("mock/mock-premium", "")
            };
            execute(&state, &auth, request, RoutingHint::Passthrough)
                .await
                .unwrap();
            let sent = &mock.calls()[0].sent_text;
            for secret in secrets {
                assert!(
                    !sent.contains(secret),
                    "{label}: {secret} reached the provider: {sent}"
                );
            }
        }
    }

    #[tokio::test]
    async fn a_repeated_request_is_served_from_cache_at_zero_cost() {
        let mock = Arc::new(MockProvider::returning("cached answer"));
        let state = test_state(Arc::clone(&mock));
        let auth = auth_context("pro");
        let request = NormalizedRequest::simple("mock/mock-premium", "What is 2+2?");

        let first = execute(&state, &auth, request.clone(), RoutingHint::Auto)
            .await
            .unwrap();
        assert_eq!(first.cache, CacheOutcome::Miss);
        assert_eq!(mock.call_count(), 1);

        let second = execute(&state, &auth, request, RoutingHint::Auto)
            .await
            .unwrap();
        assert_eq!(second.cache, CacheOutcome::Exact);
        assert_eq!(second.routing_reason, RoutingReason::Cache);
        assert_eq!(second.savings.actual_cost, MicroCents::ZERO);
        assert!(second.savings.gross_savings > MicroCents::ZERO);
        assert_eq!(
            mock.call_count(),
            1,
            "a cache hit must not reach the provider"
        );
    }

    #[tokio::test]
    async fn a_differently_worded_repeat_hits_the_semantic_cache() {
        use crate::cache::embed::ConstantEmbedder;

        let mock = Arc::new(MockProvider::returning("Paris"));
        let state = AppState {
            embedder: Arc::new(ConstantEmbedder(vec![1.0, 0.0, 0.0])),
            ..test_state(Arc::clone(&mock))
        };
        let auth = auth_context("pro");

        let first = execute(
            &state,
            &auth,
            NormalizedRequest::simple("mock/mock-premium", "What is the capital of France?"),
            RoutingHint::Auto,
        )
        .await
        .unwrap();
        assert_eq!(first.cache, CacheOutcome::Miss);
        assert_eq!(mock.call_count(), 1);

        // A completely different wording of the same request. The exact-match cache
        // cannot catch this — different fingerprint entirely — only the semantic one can.
        let second = execute(
            &state,
            &auth,
            NormalizedRequest::simple(
                "mock/mock-premium",
                "Which city is the capital city of the country France?",
            ),
            RoutingHint::Auto,
        )
        .await
        .unwrap();
        assert_eq!(second.cache, CacheOutcome::Semantic);
        assert_eq!(second.savings.actual_cost, MicroCents::ZERO);
        assert!(second.savings.gross_savings > MicroCents::ZERO);
        assert_eq!(
            mock.call_count(),
            1,
            "a semantic hit must not reach the provider"
        );

        // A third repeat of the *second* wording, word for word, should now hit the exact
        // cache directly — the semantic hit above is supposed to have promoted it.
        let third = execute(
            &state,
            &auth,
            NormalizedRequest::simple(
                "mock/mock-premium",
                "Which city is the capital city of the country France?",
            ),
            RoutingHint::Auto,
        )
        .await
        .unwrap();
        assert_eq!(
            third.cache,
            CacheOutcome::Exact,
            "a semantic hit's own wording should be exact-cached for next time"
        );
    }

    #[tokio::test]
    async fn free_tier_never_gets_semantic_caching() {
        use crate::cache::embed::ConstantEmbedder;

        // Same constant embedder as the test above — if the plan gate is doing its job,
        // it never even gets called, so a "hit" here would prove the gate is missing.
        let mock = Arc::new(MockProvider::returning("Paris"));
        let state = AppState {
            embedder: Arc::new(ConstantEmbedder(vec![1.0, 0.0, 0.0])),
            ..test_state(Arc::clone(&mock))
        };
        let auth = auth_context("free");

        execute(
            &state,
            &auth,
            NormalizedRequest::simple("mock/mock-premium", "What is the capital of France?"),
            RoutingHint::Auto,
        )
        .await
        .unwrap();

        let second = execute(
            &state,
            &auth,
            NormalizedRequest::simple(
                "mock/mock-premium",
                "Which city is the capital city of the country France?",
            ),
            RoutingHint::Auto,
        )
        .await
        .unwrap();
        assert_eq!(
            second.cache,
            CacheOutcome::Miss,
            "free-tier traffic must not get semantic caching"
        );
        assert_eq!(mock.call_count(), 2);
    }

    #[tokio::test]
    async fn a_zero_retention_org_never_gets_a_semantic_hit_even_with_an_embedder_configured() {
        use crate::cache::embed::ConstantEmbedder;

        let mock = Arc::new(MockProvider::returning("Paris"));
        let state = AppState {
            embedder: Arc::new(ConstantEmbedder(vec![1.0, 0.0, 0.0])),
            ..test_state(Arc::clone(&mock))
        };
        let mut auth = auth_context("pro");
        auth.zero_retention = true;

        execute(
            &state,
            &auth,
            NormalizedRequest::simple("mock/mock-premium", "What is the capital of France?"),
            RoutingHint::Auto,
        )
        .await
        .unwrap();

        let second = execute(
            &state,
            &auth,
            NormalizedRequest::simple(
                "mock/mock-premium",
                "Which city is the capital city of the country France?",
            ),
            RoutingHint::Auto,
        )
        .await
        .unwrap();
        // `skipped`, not `miss`: cache v2 reports zero retention as the refusal it is
        // rather than as a lookup that found nothing.
        assert_eq!(second.cache, CacheOutcome::Skipped);
    }

    #[tokio::test]
    async fn a_genuinely_novel_request_never_semantic_hits_an_unrelated_one() {
        use crate::cache::embed::DeterministicEmbedder;

        // Unlike the constant-vector tests above, this uses a real per-text embedder —
        // two unrelated questions must not collide.
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = AppState {
            embedder: Arc::new(DeterministicEmbedder),
            ..test_state(Arc::clone(&mock))
        };
        let auth = auth_context("pro");

        execute(
            &state,
            &auth,
            NormalizedRequest::simple("mock/mock-premium", "What is the capital of France?"),
            RoutingHint::Auto,
        )
        .await
        .unwrap();

        let second = execute(
            &state,
            &auth,
            // Another factual question, not a creative one: cache v2 never caches a
            // request for variety at all (`rules::NoCache::Creative`), which would make
            // this a skip rather than the miss the test is about.
            NormalizedRequest::simple("mock/mock-premium", "How many moons does Mars have?"),
            RoutingHint::Auto,
        )
        .await
        .unwrap();
        assert_eq!(second.cache, CacheOutcome::Miss);
        assert_eq!(mock.call_count(), 2);
    }

    #[tokio::test]
    async fn a036_a_semantic_hit_never_crosses_embedding_models() {
        /// The same vector for every text, under a model name of its own: two of these are
        /// two embedding models of equal dimension whose outputs look identical — the case
        /// where a cross-model comparison raises no error and scores a perfect match.
        struct ConstantUnder(&'static str);

        #[async_trait::async_trait]
        impl crate::cache::embed::Embedder for ConstantUnder {
            async fn embed(&self, _org_id: Uuid, text: &str) -> Option<Vec<f32>> {
                (!text.trim().is_empty()).then(|| vec![1.0, 0.0, 0.0])
            }
            fn model_id(&self) -> &str {
                self.0
            }
            fn is_local(&self) -> bool {
                true
            }
        }

        let mock = Arc::new(MockProvider::returning("Paris"));
        let replica_a = AppState {
            embedder: Arc::new(ConstantUnder("test/model-a")),
            ..test_state(Arc::clone(&mock))
        };
        // Another replica — or the same one after a restart — embedding with a different
        // model, against the same vector store. Before A-036 the remote model was a
        // HashMap pick, so this was an ordinary deployment, not a contrived one.
        let replica_b = AppState {
            embedder: Arc::new(ConstantUnder("test/model-b")),
            ..replica_a.clone()
        };
        let auth = auth_context("pro");

        execute(
            &replica_a,
            &auth,
            NormalizedRequest::simple("mock/mock-premium", "What is the capital of France?"),
            RoutingHint::Auto,
        )
        .await
        .unwrap();

        let across_models = execute(
            &replica_b,
            &auth,
            NormalizedRequest::simple(
                "mock/mock-premium",
                "Which city is the capital city of the country France?",
            ),
            RoutingHint::Auto,
        )
        .await
        .unwrap();
        assert_eq!(
            across_models.cache,
            CacheOutcome::Miss,
            "a vector from another embedding model must never be compared, let alone served"
        );
        assert_eq!(mock.call_count(), 2);

        // Back on the first model, a reworded repeat still hits: the miss above was the
        // vector-space boundary, not a broken semantic tier.
        let same_model = execute(
            &replica_a,
            &auth,
            NormalizedRequest::simple(
                "mock/mock-premium",
                "Tell me which city is the capital of France.",
            ),
            RoutingHint::Auto,
        )
        .await
        .unwrap();
        assert_eq!(same_model.cache, CacheOutcome::Semantic);
        assert_eq!(mock.call_count(), 2);
    }

    #[tokio::test]
    async fn one_orgs_cache_never_serves_another() {
        let mock = Arc::new(MockProvider::returning("secret"));
        let state = test_state(Arc::clone(&mock));
        let request = NormalizedRequest::simple("mock/mock-premium", "confidential question");

        let first_org = auth_context("pro");
        execute(&state, &first_org, request.clone(), RoutingHint::Auto)
            .await
            .unwrap();

        let second_org = auth_context("pro");
        let outcome = execute(&state, &second_org, request, RoutingHint::Auto)
            .await
            .unwrap();

        assert_eq!(outcome.cache, CacheOutcome::Miss, "cross-tenant cache hit");
        assert_eq!(mock.call_count(), 2);
    }

    #[tokio::test]
    async fn zero_retention_orgs_are_never_cached() {
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = test_state(Arc::clone(&mock));
        let mut auth = auth_context("enterprise");
        auth.zero_retention = true;
        let request = NormalizedRequest::simple("mock/mock-premium", "What is 2+2?");

        execute(&state, &auth, request.clone(), RoutingHint::Auto)
            .await
            .unwrap();
        let second = execute(&state, &auth, request, RoutingHint::Auto)
            .await
            .unwrap();

        assert_eq!(second.cache, CacheOutcome::Skipped);
        assert_eq!(
            mock.call_count(),
            2,
            "a zero-retention org must never be cached"
        );
    }

    #[tokio::test]
    async fn a_transient_provider_failure_is_retried() {
        let mock = Arc::new(MockProvider::failing_then_succeeding(2));
        let state = test_state(Arc::clone(&mock));
        let auth = auth_context("pro");

        let request = NormalizedRequest::simple("mock/mock-premium", "What is 2+2?");
        let outcome = execute(&state, &auth, request, RoutingHint::Auto)
            .await
            .unwrap();

        assert_eq!(outcome.response.content, "recovered");
        assert_eq!(mock.call_count(), 3, "expected two failures then a success");
    }

    #[tokio::test]
    async fn a_client_error_from_the_provider_is_not_retried() {
        // Retrying a 400 burns quota to receive the same answer.
        let mock = Arc::new(MockProvider::failing(400, "invalid parameter"));
        let state = test_state(Arc::clone(&mock));
        let auth = auth_context("pro");

        let request = NormalizedRequest::simple("mock/mock-premium", "What is 2+2?");
        let err = execute(&state, &auth, request, RoutingHint::Auto)
            .await
            .unwrap_err();

        assert_eq!(err.status().as_u16(), 400);
        assert_eq!(mock.call_count(), 1, "a 4xx must not be retried");
    }

    #[tokio::test]
    async fn the_free_tier_allowance_is_enforced() {
        let mock = Arc::new(MockProvider::returning("answer"));
        let mut state = test_state(Arc::clone(&mock));
        let mut config = (*state.config).clone();
        config.free_tier_monthly_requests = 2;
        state.config = Arc::new(config);

        let auth = auth_context("free");

        for i in 0..2 {
            let request = NormalizedRequest::simple("mock/mock-cheap", &format!("question {i}"));
            let outcome = execute(&state, &auth, request, RoutingHint::Auto)
                .await
                .unwrap();
            let event = outcome.usage_event(&auth, 200, "test");
            usage::emit(state.store.as_ref(), &event).await.unwrap();
        }

        let request = NormalizedRequest::simple("mock/mock-cheap", "one too many");
        let err = execute(&state, &auth, request, RoutingHint::Auto)
            .await
            .unwrap_err();
        assert_eq!(err.status().as_u16(), 402);
    }

    #[tokio::test]
    async fn free_tier_requests_are_capped_at_cheap_models() {
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = test_state(Arc::clone(&mock));
        let auth = auth_context("free");

        // Even a complex request cannot reach a premium model on the free plan.
        let request = NormalizedRequest::simple(
            "mock/mock-premium",
            "Analyze and diagnose the root cause, then architect a fix.",
        );
        let outcome = execute(&state, &auth, request, RoutingHint::Auto)
            .await
            .unwrap();
        assert_eq!(outcome.served_model, "mock/mock-cheap");
    }

    #[tokio::test]
    async fn gateway_overhead_excludes_provider_time_and_is_reported() {
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = test_state(Arc::clone(&mock));
        let auth = auth_context("pro");

        let request = NormalizedRequest::simple("mock/mock-premium", "What is 2+2?");
        let outcome = execute(&state, &auth, request, RoutingHint::Auto)
            .await
            .unwrap();

        assert!(outcome.gateway_overhead_ms >= 0.0);
        assert!(outcome.gateway_overhead_ms.is_finite());
        assert!(
            outcome.gateway_overhead_ms <= outcome.total_latency_ms as f64 + 1.0,
            "overhead {} exceeded total {}",
            outcome.gateway_overhead_ms,
            outcome.total_latency_ms
        );

        let headers = outcome.headers();
        let names: Vec<String> = headers
            .iter()
            .map(|(name, _)| name.as_str().to_string())
            .collect();
        for required in [
            "x-aegis-model",
            "x-aegis-requested-model",
            "x-aegis-cost",
            "x-aegis-baseline-cost",
            "x-aegis-savings",
            "x-aegis-cache",
            "x-aegis-routing",
            "x-aegis-latency",
            "x-aegis-request-id",
        ] {
            assert!(names.contains(&required.to_string()), "missing {required}");
        }
    }

    #[tokio::test]
    async fn every_request_produces_a_usage_event() {
        // Principle 2, asserted directly.
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = test_state(Arc::clone(&mock));
        let auth = auth_context("pro");

        for i in 0..5 {
            let request = NormalizedRequest::simple("mock/mock-premium", &format!("question {i}"));
            let outcome = execute(&state, &auth, request, RoutingHint::Auto)
                .await
                .unwrap();
            let event = outcome.usage_event(&auth, 200, "test");
            usage::emit(state.store.as_ref(), &event).await.unwrap();
        }

        let entries = state
            .store
            .stream_read(usage::USAGE_STREAM, "0", 100)
            .await
            .unwrap();
        assert_eq!(entries.len(), 5);
    }

    #[tokio::test]
    async fn routing_v2_routes_a_simple_auto_request_cheaply_and_saves_money() {
        let mock = Arc::new(MockProvider::returning("Paris"));
        let state = test_state(Arc::clone(&mock));
        let auth = auth_context("pro");

        let request = NormalizedRequest::simple("auto", "What is the capital of France?");
        let outcome = execute(&state, &auth, request, RoutingHint::Auto)
            .await
            .unwrap();

        assert_eq!(outcome.served_model, "mock/mock-cheap");
        assert_eq!(outcome.requested_model, "auto");
        assert_eq!(outcome.routing_reason, RoutingReason::Complexity);
        assert_eq!(outcome.annotations.strategy.as_deref(), Some("v2"));
        // The baseline for `auto` is the anchor model, as on legacy.
        assert!(outcome.savings.gross_savings > MicroCents::ZERO);
        assert_eq!(
            outcome.savings.aegis_fee + outcome.savings.customer_net,
            outcome.savings.gross_savings
        );
        let decision = outcome
            .annotations
            .decision
            .as_ref()
            .expect("decision record");
        assert_eq!(decision["arm"], "v2");
        assert_eq!(decision["served"]["model"], "mock/mock-cheap");
        assert_eq!(decision["attempts"][0]["result"], "ok");
    }

    #[tokio::test]
    async fn usage_events_carry_the_full_attribution() {
        // Legacy: the named model is downgraded, so the event shows both models.
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = legacy_state(Arc::clone(&mock));
        let auth = auth_context("pro");

        let request = NormalizedRequest::simple("mock/mock-premium", "What is 2+2?");
        let outcome = execute(&state, &auth, request, RoutingHint::Auto)
            .await
            .unwrap();
        let event = outcome.usage_event(&auth, 200, "test");

        assert_eq!(event.org_id, auth.org_id);
        assert_eq!(event.api_key_id, auth.api_key_id);
        assert_eq!(event.requested_model, "mock/mock-premium");
        assert_eq!(event.served_model, "mock/mock-cheap");
        assert_eq!(
            event.baseline_cost_mc,
            outcome.savings.baseline_cost.as_i64()
        );
        assert_eq!(
            event.gross_savings_mc,
            outcome.savings.gross_savings.as_i64()
        );
        assert_eq!(event.aegis_fee_mc, outcome.savings.aegis_fee.as_i64());
        assert!(event.gross_savings_mc >= event.aegis_fee_mc);
    }

    #[tokio::test]
    async fn compression_is_recorded_and_disabled_for_zero_retention() {
        // The legacy compressor's techniques (duplicate system messages). Compression v2
        // leaves a request that fits alone; see `routing_v2_compression_*` below.
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = legacy_state(Arc::clone(&mock));

        let mut request = NormalizedRequest::simple("mock/mock-premium", "hi");
        request.messages = vec![
            crate::types::Message::text(crate::types::Role::System, "long prompt ".repeat(40)),
            crate::types::Message::text(crate::types::Role::User, "hi"),
            crate::types::Message::text(crate::types::Role::System, "long prompt ".repeat(40)),
        ];

        let normal = auth_context("pro");
        let outcome = execute(&state, &normal, request.clone(), RoutingHint::Auto)
            .await
            .unwrap();
        assert!(outcome.tokens_saved_by_compression > 0);

        // The per-technique breakdown must reach both the live outcome and the usage
        // record — before this it was only ever visible in the response and the
        // /api/compression/preview demo endpoint, never persisted onto the record itself.
        let breakdown = outcome
            .techniques_fired
            .as_ref()
            .expect("duplicate system messages should have fired the dedupe technique");
        assert!(
            breakdown["duplicate_system_messages_removed"]
                .as_u64()
                .unwrap()
                >= 1,
            "{breakdown:?}"
        );
        let event = outcome.usage_event(&normal, 200, "us-east");
        assert_eq!(
            event.techniques_fired, outcome.techniques_fired,
            "the usage record must carry the same breakdown the response reported"
        );

        let mut private = auth_context("enterprise");
        private.zero_retention = true;
        let untouched = execute(&state, &private, request, RoutingHint::Auto)
            .await
            .unwrap();
        assert_eq!(
            untouched.tokens_saved_by_compression, 0,
            "a zero-retention prompt must be delivered exactly as written"
        );
        assert_eq!(
            untouched.techniques_fired, None,
            "nothing fired, so there is nothing to record"
        );
    }

    #[test]
    fn reasoning_models_get_the_longer_timeout() {
        assert!(is_reasoning_model("o3"));
        assert!(is_reasoning_model("openai/o4-mini"));
        assert!(is_reasoning_model("deepseek/deepseek-reasoner"));
        assert!(!is_reasoning_model("gpt-4o"));
        assert!(!is_reasoning_model("anthropic/claude-sonnet-4-5"));
    }

    #[test]
    fn the_refusal_screen_matches_the_declining_prefixes_only() {
        assert!(looks_like_refusal("I cannot help with that."));
        assert!(looks_like_refusal("  I am unable to do that"));
        assert!(looks_like_refusal("As an AI, I"));
        assert!(!looks_like_refusal("Paris is the capital of France."));
        assert!(
            !looks_like_refusal("I"),
            "a first chunk of one word is never screened"
        );
        assert!(!looks_like_refusal(""));
    }

    #[test]
    fn plan_ceilings_match_the_business_model() {
        assert_eq!(plan_tier_ceiling("free"), Some(ModelTier::Cheap));
        assert_eq!(plan_tier_ceiling("pro"), None);
        assert_eq!(plan_tier_ceiling("team"), None);
        assert_eq!(plan_tier_ceiling("enterprise"), None);
    }

    #[test]
    fn usage_resolution_prefers_reported_tokens() {
        let request = NormalizedRequest::simple("gpt-4o", "hello there");
        let reported = NormalizedResponse {
            id: "x".into(),
            model: "m".into(),
            content: "hi".into(),
            finish_reason: None,
            tool_calls: None,
            usage: TokenUsage {
                input_tokens: 42,
                output_tokens: 7,
                estimated: false,
                ..Default::default()
            },
            raw: None,
        };
        let resolved = resolve_usage(&reported, &request);
        assert_eq!(resolved.input_tokens, 42);
        assert!(!resolved.estimated);
    }

    #[test]
    fn usage_resolution_estimates_and_marks_it() {
        // An estimate must never masquerade as a reported figure on an invoice.
        let request = NormalizedRequest::simple("gpt-4o", "hello there");
        let unreported = NormalizedResponse {
            id: "x".into(),
            model: "m".into(),
            content: "a fairly long response body".into(),
            finish_reason: None,
            tool_calls: None,
            usage: TokenUsage {
                input_tokens: 0,
                output_tokens: 0,
                estimated: true,
                ..Default::default()
            },
            raw: None,
        };
        let resolved = resolve_usage(&unreported, &request);
        assert!(resolved.estimated);
        assert!(resolved.input_tokens > 0);
        assert!(resolved.output_tokens > 0);
    }

    #[test]
    fn openai_response_rendering_is_well_formed() {
        let outcome = PipelineOutcome {
            request_id: Uuid::new_v4(),
            response: NormalizedResponse {
                id: String::new(),
                model: "mock/mock-cheap".into(),
                content: "4".into(),
                finish_reason: Some("stop".into()),
                tool_calls: None,
                usage: TokenUsage {
                    input_tokens: 10,
                    output_tokens: 1,
                    estimated: false,
                    ..Default::default()
                },
                raw: None,
            },
            served_model: "mock/mock-cheap".into(),
            requested_model: "mock/mock-premium".into(),
            provider: "mock".into(),
            savings: SavingsBreakdown::compute(MicroCents(1_000), MicroCents(100), 2_000),
            savings_components: crate::metering::savings::SavingsComponents::compute(
                MicroCents(900),
                MicroCents::ZERO,
                MicroCents::ZERO,
            ),
            input_cost_mc: 0,
            output_cost_mc: 0,
            cache: CacheOutcome::Miss,
            routing_reason: RoutingReason::Complexity,
            complexity_score: Some(0.1),
            tokens: TokenUsage {
                input_tokens: 10,
                output_tokens: 1,
                estimated: false,
                ..Default::default()
            },
            gateway_overhead_ms: 0.4,
            total_latency_ms: 120,
            tokens_saved_by_compression: 0,
            techniques_fired: None,
            cache_bust_hits: 0,
            explanation: Vec::new(),
            annotations: RoutingAnnotations::default(),
        };

        let body = to_openai_response(&outcome);
        assert_eq!(body["object"], "chat.completion");
        assert_eq!(body["choices"][0]["message"]["content"], "4");
        assert_eq!(body["usage"]["total_tokens"], 11);
        assert!(body["id"].as_str().unwrap().starts_with("chatcmpl-"));

        // A turn that only calls tools: content null, canonical calls (a Gemini call keeps
        // its signature for the client to send back), finish_reason tool_calls whatever
        // the provider said.
        let mut tools_only = outcome.clone();
        tools_only.response.content = String::new();
        tools_only.response.raw = Some(serde_json::json!({"candidates": []}));
        tools_only.response.tool_calls = Some(serde_json::json!([{
            "id": "call_1", "type": "function",
            "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"},
            "extra_content": {"google": {"thought_signature": "EpYC"}}
        }]));
        let body = to_openai_response(&tools_only);
        let choice = &body["choices"][0];
        assert_eq!(choice["message"]["content"], serde_json::Value::Null);
        assert_eq!(choice["finish_reason"], "tool_calls");
        assert_eq!(
            choice["message"]["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            "EpYC"
        );
        assert!(body.get("candidates").is_none());

        // OpenAI's prompt_tokens includes cached tokens, reported again under details.
        let mut cached = outcome.clone();
        cached.tokens.cached_input_tokens = 90;
        let usage = &to_openai_response(&cached)["usage"];
        assert_eq!(usage["prompt_tokens"], 100);
        assert_eq!(usage["prompt_tokens_details"]["cached_tokens"], 90);
        assert_eq!(usage["total_tokens"], 101);
    }

    #[test]
    fn lq034_an_openai_shaped_usage_chunk_reaches_only_a_client_that_asked() {
        let request_id = Uuid::new_v4();
        let usage_only = crate::types::StreamChunk {
            usage: Some(TokenUsage {
                input_tokens: 5,
                output_tokens: 2,
                ..Default::default()
            }),
            raw: Some(r#"{"choices":[],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#.into()),
            source_shape: Some(crate::types::WireShape::OpenAiCompatible),
            ..Default::default()
        };
        assert!(openai_stream_payload(&request_id, "m", &usage_only, true).is_some());
        assert!(openai_stream_payload(&request_id, "m", &usage_only, false).is_none());

        // A provider that puts usage on its finishing chunk: the finish survives, the
        // usage goes.
        let finishing = crate::types::StreamChunk {
            raw: Some(
                r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":5}}"#
                    .into(),
            ),
            finish_reason: Some("stop".into()),
            ..usage_only.clone()
        };
        let payload = openai_stream_payload(&request_id, "m", &finishing, false).unwrap();
        assert!(
            payload.contains("\"finish_reason\":\"stop\"") && !payload.contains("usage"),
            "{payload}"
        );

        // Another provider's usage or thinking event has nothing to say in OpenAI's shape.
        let anthropic_usage = crate::types::StreamChunk {
            source_shape: Some(crate::types::WireShape::Anthropic),
            raw: Some("{}".into()),
            ..usage_only
        };
        assert!(openai_stream_payload(&request_id, "m", &anthropic_usage, true).is_none());

        let chunk = openai_usage_chunk(
            &request_id,
            "anthropic/claude-haiku-5-5",
            &TokenUsage {
                input_tokens: 10,
                cached_input_tokens: 30,
                output_tokens: 7,
                ..Default::default()
            },
        );
        assert_eq!(chunk["choices"], serde_json::json!([]));
        assert_eq!(chunk["usage"]["prompt_tokens"], 40);
        assert_eq!(chunk["usage"]["completion_tokens"], 7);
        assert_eq!(chunk["usage"]["total_tokens"], 47);
        assert_eq!(chunk["usage"]["prompt_tokens_details"]["cached_tokens"], 30);
    }

    #[test]
    fn a_raw_provider_body_is_returned_verbatim() {
        // Clients depending on fields we do not model must still receive them.
        let mut outcome = PipelineOutcome {
            request_id: Uuid::new_v4(),
            response: NormalizedResponse {
                id: "resp".into(),
                model: "m".into(),
                content: "hi".into(),
                finish_reason: None,
                tool_calls: None,
                usage: TokenUsage::default(),
                raw: None,
            },
            served_model: "m".into(),
            requested_model: "m".into(),
            provider: "mock".into(),
            savings: SavingsBreakdown::passthrough(MicroCents(10)),
            savings_components: crate::metering::savings::SavingsComponents::default(),
            input_cost_mc: 0,
            output_cost_mc: 0,
            cache: CacheOutcome::Miss,
            routing_reason: RoutingReason::Passthrough,
            complexity_score: None,
            tokens: TokenUsage::default(),
            gateway_overhead_ms: 0.1,
            total_latency_ms: 5,
            tokens_saved_by_compression: 0,
            techniques_fired: None,
            cache_bust_hits: 0,
            explanation: Vec::new(),
            annotations: RoutingAnnotations::default(),
        };
        outcome.response.raw = Some(serde_json::json!({"system_fingerprint": "fp_x"}));
        assert_eq!(to_openai_response(&outcome)["system_fingerprint"], "fp_x");
    }

    // -----------------------------------------------------------------------------
    // Data residency enforcement
    //
    // Every other test in this module calls `execute()` directly, which starts at
    // pipeline stage [3] and never passes through HTTP-layer auth — so none of them
    // would notice if residency enforcement were removed from `handle_chat` or
    // `embeddings` entirely. These two go through the real handlers instead, proving
    // the wiring itself rather than `residency::enforce`'s own logic (already covered
    // in `enterprise::residency`'s tests).
    // -----------------------------------------------------------------------------

    /// Seed a resolvable API key in the test state's cache and return the bearer token
    /// that resolves to it, so a handler test can authenticate without a database.
    fn seed_key(state: &AppState, org_region: &str) -> String {
        let token = format!("aegis_sk_{}", "a".repeat(crate::crypto::API_KEY_RANDOM_LEN));
        let context = crate::db::repo::KeyContext {
            api_key_id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            team_id: None,
            assigned_to_user_id: None,
            rate_limit_per_minute: 1_000,
            monthly_budget_mc: None,
            allowed_models: None,
            plan: "pro".to_string(),
            savings_share_bp: 2_000,
            zero_retention: false,
            org_region: org_region.to_string(),
            team_name: None,
            user_email: None,
            key_default_routing_mode: None,
            team_default_routing_mode: None,
            org_default_routing_mode: None,
        };
        state
            .key_cache
            .put(&crate::crypto::hash_token(&token), context);
        token
    }

    fn bearer_headers(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        headers.insert(
            axum::http::header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        headers
    }

    #[tokio::test]
    async fn chat_completions_refuses_a_request_from_the_wrong_region() {
        let mock = Arc::new(MockProvider::returning("answer"));
        let mut state = test_state(Arc::clone(&mock));
        // The instance is pinned to eu-central; the organisation is pinned elsewhere.
        let mut config = (*state.config).clone();
        config.region = "eu-central".to_string();
        state.config = std::sync::Arc::new(config);

        let token = seed_key(&state, "us-east");
        let headers = bearer_headers(&token);
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "messages": [{"role": "user", "content": "hi"}]
            })
            .to_string(),
        );

        let err = handle_chat(&state, &headers, body).await.unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            mock.call_count(),
            0,
            "a misrouted request must never reach a provider"
        );
    }

    #[tokio::test]
    async fn chat_completions_allows_a_request_from_the_matching_region() {
        let mock = Arc::new(MockProvider::returning("answer"));
        let mut state = test_state(Arc::clone(&mock));
        let mut config = (*state.config).clone();
        config.region = "eu-central".to_string();
        state.config = std::sync::Arc::new(config);

        let token = seed_key(&state, "eu-central");
        let headers = bearer_headers(&token);
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "messages": [{"role": "user", "content": "hi"}]
            })
            .to_string(),
        );

        let response = handle_chat(&state, &headers, body).await;
        assert!(
            response.is_ok(),
            "a matching region must be served: {response:?}"
        );
    }

    // ---- Model name length -----------------------------------------------------------

    #[test]
    fn a_model_name_longer_than_the_cap_is_refused_before_it_reaches_shared_state() {
        // Integration review (release 2): a tenant-chosen 1 MB model name per request grew
        // the process-wide unpriced-model report set and the routing metrics label.
        assert!(check_model_name("openai/gpt-4o").is_ok());
        assert!(check_model_name(
            "bedrock/arn:aws:bedrock:us-east-1:123456789012:inference-profile/\
             us.anthropic.claude-sonnet-4-6-20260101-v1:0"
        )
        .is_ok());
        assert!(check_model_name(&"m".repeat(MAX_MODEL_NAME_BYTES)).is_ok());
        match check_model_name(&"m".repeat(MAX_MODEL_NAME_BYTES + 1)) {
            Err(AegisError::BadRequest(message)) => {
                assert!(message.contains("at most 256 bytes"), "{message}")
            }
            other => panic!("{other:?}"),
        }
    }

    // ---- Token circuit breaker -----------------------------------------------------

    #[test]
    fn clamp_max_tokens_injects_the_ceiling_when_absent() {
        let mut request = NormalizedRequest::simple("mock/mock-premium", "hi");
        assert_eq!(request.max_tokens, None);
        assert!(clamp_max_tokens(&mut request, 1_000));
        assert_eq!(request.max_tokens, Some(1_000));
    }

    #[test]
    fn clamp_max_tokens_lowers_a_request_above_the_ceiling() {
        let mut request = NormalizedRequest::simple("mock/mock-premium", "hi");
        request.max_tokens = Some(50_000);
        assert!(clamp_max_tokens(&mut request, 1_000));
        assert_eq!(request.max_tokens, Some(1_000));
    }

    #[test]
    fn clamp_max_tokens_leaves_a_request_already_under_the_ceiling_alone() {
        let mut request = NormalizedRequest::simple("mock/mock-premium", "hi");
        request.max_tokens = Some(200);
        assert!(!clamp_max_tokens(&mut request, 1_000));
        assert_eq!(request.max_tokens, Some(200));
    }

    #[test]
    fn clamp_max_tokens_leaves_a_request_exactly_at_the_ceiling_alone() {
        let mut request = NormalizedRequest::simple("mock/mock-premium", "hi");
        request.max_tokens = Some(1_000);
        assert!(!clamp_max_tokens(&mut request, 1_000));
    }

    // ---- Semantic cache reachability -------------------------------------------------

    #[test]
    fn a_local_embedder_is_always_worth_it_regardless_of_the_remote_flag_or_complexity() {
        assert!(semantic_lookup_worth_it(true, false, Complexity::Simple));
        assert!(semantic_lookup_worth_it(true, false, Complexity::Complex));
        assert!(semantic_lookup_worth_it(true, true, Complexity::Simple));
    }

    #[test]
    fn a_remote_embedder_is_never_worth_it_when_the_operator_has_not_opted_in() {
        assert!(!semantic_lookup_worth_it(false, false, Complexity::Simple));
        assert!(!semantic_lookup_worth_it(false, false, Complexity::Medium));
        assert!(!semantic_lookup_worth_it(false, false, Complexity::Complex));
    }

    #[test]
    fn a_remote_embedder_skips_simple_requests_even_when_opted_in() {
        assert!(!semantic_lookup_worth_it(false, true, Complexity::Simple));
    }

    #[test]
    fn a_remote_embedder_is_worth_it_for_medium_or_complex_requests_when_opted_in() {
        assert!(semantic_lookup_worth_it(false, true, Complexity::Medium));
        assert!(semantic_lookup_worth_it(false, true, Complexity::Complex));
    }

    fn state_with_low_token_ceiling(mock: Arc<MockProvider>) -> AppState {
        let state = test_state(mock);
        let mut config = (*state.config).clone();
        config.max_tokens_per_request = 500;
        AppState {
            config: std::sync::Arc::new(config),
            ..state
        }
    }

    #[tokio::test]
    async fn a_request_with_no_max_tokens_reaches_the_provider_with_the_ceiling_injected() {
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = state_with_low_token_ceiling(Arc::clone(&mock));
        let token = seed_key(&state, "test");
        let headers = bearer_headers(&token);
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "messages": [{"role": "user", "content": "hi"}]
            })
            .to_string(),
        );

        let response = handle_chat(&state, &headers, body).await;
        assert!(response.is_ok(), "request should succeed: {response:?}");
        assert_eq!(mock.calls().last().unwrap().max_tokens, Some(500));
    }

    #[tokio::test]
    async fn a_request_asking_for_more_than_the_ceiling_is_clamped_before_reaching_the_provider() {
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = state_with_low_token_ceiling(Arc::clone(&mock));
        let token = seed_key(&state, "test");
        let headers = bearer_headers(&token);
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "messages": [{"role": "user", "content": "hi"}],
                "max_tokens": 1_000_000
            })
            .to_string(),
        );

        let response = handle_chat(&state, &headers, body).await;
        assert!(response.is_ok(), "request should succeed: {response:?}");
        assert_eq!(
            mock.calls().last().unwrap().max_tokens,
            Some(500),
            "the platform ceiling must win over a client-requested value above it"
        );
    }

    #[tokio::test]
    async fn a_request_already_under_the_ceiling_is_sent_unchanged() {
        let mock = Arc::new(MockProvider::returning("answer"));
        let state = state_with_low_token_ceiling(Arc::clone(&mock));
        let token = seed_key(&state, "test");
        let headers = bearer_headers(&token);
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "messages": [{"role": "user", "content": "hi"}],
                "max_tokens": 100
            })
            .to_string(),
        );

        let response = handle_chat(&state, &headers, body).await;
        assert!(response.is_ok(), "request should succeed: {response:?}");
        assert_eq!(
            mock.calls().last().unwrap().max_tokens,
            Some(100),
            "a client-requested value already under the ceiling must be honoured exactly"
        );
    }

    #[tokio::test]
    async fn the_token_circuit_breaker_also_protects_streaming_requests() {
        // The safety property this whole feature exists for would have a hole here if it
        // didn't: `stream_chat` runs a completely separate pipeline from
        // `execute_with_headroom` and never reaches its clamp.
        let mock = Arc::new(MockProvider::returning("streamed answer"));
        let state = state_with_low_token_ceiling(Arc::clone(&mock));
        let token = seed_key(&state, "test");
        let headers = bearer_headers(&token);
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "messages": [{"role": "user", "content": "hi"}],
                "stream": true
            })
            .to_string(),
        );

        let response = handle_chat(&state, &headers, body).await;
        assert!(response.is_ok(), "request should succeed: {response:?}");
        assert_eq!(mock.calls().last().unwrap().max_tokens, Some(500));
    }

    #[tokio::test]
    async fn embeddings_also_refuses_a_request_from_the_wrong_region() {
        let mock = Arc::new(MockProvider::returning("unused"));
        let mut state = test_state(Arc::clone(&mock));
        let mut config = (*state.config).clone();
        config.region = "eu-central".to_string();
        state.config = std::sync::Arc::new(config);

        let token = seed_key(&state, "ap-southeast");
        let headers = bearer_headers(&token);
        let body = axum::body::Bytes::from(
            serde_json::json!({"model": "mock/mock-cheap", "input": "hi"}).to_string(),
        );

        let response = embeddings(State(state), headers, body).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn l1_cache_serves_repeated_non_streaming_request() {
        let mock = Arc::new(MockProvider::returning("l1-cached answer"));
        let state = test_state(Arc::clone(&mock));
        let token = seed_key(&state, "test");
        let headers = bearer_headers(&token);
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "messages": [{"role": "user", "content": "repeatable non-streaming query"}],
                "temperature": 0.0
            })
            .to_string(),
        );

        let res1 = handle_chat(&state, &headers, body.clone()).await;
        assert!(res1.is_ok());
        assert_eq!(mock.calls().len(), 1);

        // Second call hits L1 cache (<50ns) without reaching the upstream provider
        let res2 = handle_chat(&state, &headers, body).await;
        assert!(res2.is_ok());
        assert_eq!(
            mock.calls().len(),
            1,
            "second identical request must be served from L1 cache"
        );
    }

    #[tokio::test]
    async fn streaming_cache_populates_and_serves_sse_chunks() {
        use axum::body::to_bytes;

        let mock = Arc::new(MockProvider::returning("streamed answer"));
        let state = test_state(Arc::clone(&mock));
        let token = seed_key(&state, "test");
        let headers = bearer_headers(&token);
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "messages": [{"role": "user", "content": "repeatable streaming query"}],
                "stream": true,
                "temperature": 0.0
            })
            .to_string(),
        );

        let res1 = handle_chat(&state, &headers, body.clone()).await;
        assert!(res1.is_ok());
        let response1 = res1.unwrap();
        // Consume the stream so the background task/accumulator finishes
        let bytes1 = to_bytes(response1.into_body(), usize::MAX).await.unwrap();
        let sse_str1 = String::from_utf8_lossy(&bytes1);
        assert!(sse_str1.contains("streamed") && sse_str1.contains("answer"));
        assert_eq!(mock.calls().len(), 1);

        // Second streaming call should hit the multi-tier cache and re-emit SSE chunks
        let res2 = handle_chat(&state, &headers, body).await;
        assert!(res2.is_ok());
        let response2 = res2.unwrap();
        let bytes2 = to_bytes(response2.into_body(), usize::MAX).await.unwrap();
        let sse_str2 = String::from_utf8_lossy(&bytes2);
        assert!(sse_str2.contains("streamed answer"));
        assert!(sse_str2.contains("[DONE]"));
        assert_eq!(
            mock.calls().len(),
            1,
            "second streaming call must be served directly from streaming cache"
        );
    }

    #[tokio::test]
    async fn requests_with_tools_are_cached_deterministically() {
        let mock = Arc::new(MockProvider::returning("tool-aware answer"));
        let state = test_state(Arc::clone(&mock));
        let token = seed_key(&state, "test");
        let headers = bearer_headers(&token);
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                // Not "what is the weather?": that asks about *now*, which cache v2
                // never caches whatever the temperature is (`NoCache::TimeSensitive`).
                "messages": [{"role": "user", "content": "What is 19 times 23?"}],
                "tools": [{
                    "type": "function",
                    "function": {
                        "name": "calculate",
                        "description": "Evaluate an arithmetic expression",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "expression": {"type": "string"}
                            }
                        }
                    }
                }],
                "temperature": 0.0
            })
            .to_string(),
        );

        let res1 = handle_chat(&state, &headers, body.clone()).await;
        assert!(res1.is_ok());
        assert_eq!(mock.calls().len(), 1);

        // Exact tool request should hit cache
        let res2 = handle_chat(&state, &headers, body).await;
        assert!(res2.is_ok());
        assert_eq!(
            mock.calls().len(),
            1,
            "deterministic tool requests must be served from cache"
        );
    }

    #[tokio::test]
    async fn high_temperature_responses_are_never_served_from_any_cache() {
        // Regression: the first cut of the L1 populate called l1_cache.put
        // unconditionally — no cacheability gate — so temperature-0.9 responses were
        // stored in (and later replayed from) L1 while the Redis tier's own gate
        // correctly refused them. A nondeterministic request must never be replayed.
        let mock = Arc::new(MockProvider::returning("a fresh poem every time"));
        let state = test_state(Arc::clone(&mock));
        let token = seed_key(&state, "test");
        let headers = bearer_headers(&token);
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "messages": [{"role": "user", "content": "write me a poem"}],
                "temperature": 0.9
            })
            .to_string(),
        );

        let res1 = handle_chat(&state, &headers, body.clone()).await;
        assert!(res1.is_ok());
        let res2 = handle_chat(&state, &headers, body).await;
        assert!(res2.is_ok());

        assert_eq!(
            mock.calls().len(),
            2,
            "a temperature-0.9 request asked twice must reach the provider twice — \
             nondeterministic responses must never be replayed from any tier"
        );
    }

    #[tokio::test]
    async fn a_streaming_cache_hit_is_metered_not_just_served() {
        // Regression: the first cut of the streaming cache returned the SSE body with
        // two metric counters and no usage event — a served request invisible to
        // billing, dashboards, and the savings proof. A hit is free, and "meter
        // everything" means free requests get a usage record too (Principle 2).
        use axum::body::to_bytes;

        let mock = Arc::new(MockProvider::returning("metered stream"));
        let state = test_state(Arc::clone(&mock));
        let token = seed_key(&state, "test");
        let headers = bearer_headers(&token);
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "messages": [{"role": "user", "content": "meter this streaming repeat"}],
                "stream": true,
                "temperature": 0.0
            })
            .to_string(),
        );

        // First call populates the cache; second hits it.
        let response1 = handle_chat(&state, &headers, body.clone()).await.unwrap();
        let _ = to_bytes(response1.into_body(), usize::MAX).await.unwrap();
        let response2 = handle_chat(&state, &headers, body).await.unwrap();
        let bytes2 = to_bytes(response2.into_body(), usize::MAX).await.unwrap();
        let sse = String::from_utf8_lossy(&bytes2);
        assert!(sse.contains("metered stream") && sse.contains("[DONE]"));
        assert_eq!(mock.calls().len(), 1, "second call served from cache");

        // Both requests must be metered: one live event, one zero-cost cache-hit event.
        let events = state
            .store
            .as_ref()
            .stream_read(crate::metering::usage::USAGE_STREAM, "0", 10)
            .await
            .unwrap();
        assert_eq!(events.len(), 2, "both requests must produce usage events");
        let hit_event: serde_json::Value = serde_json::from_str(&events[1].payload).unwrap();
        assert_eq!(
            hit_event["cache_hit"],
            serde_json::Value::Bool(true),
            "the cached streaming request must be recorded as a cache hit"
        );
    }

    // -----------------------------------------------------------------------------
    // A-015: opening a stream is bounded
    //
    // The time-to-first-token gate in `open_stream_with_fallback` answered a refusal or
    // an empty stream with a `continue` inside the retry loop, which re-opened the *same*
    // candidate without counting an attempt. Every re-open is a billable upstream call,
    // and nothing but the 180 s request deadline stopped them.
    // -----------------------------------------------------------------------------

    /// Generous for a correct run, which never waits on these paths; there only so the
    /// pre-fix runaway fails the test instead of hanging it.
    const RUNAWAY_GUARD: std::time::Duration = std::time::Duration::from_secs(5);

    /// A chain of exactly these models, in this order, all served by the mock provider.
    fn mock_chain(models: &[&str]) -> FallbackChain {
        FallbackChain {
            attempts: models
                .iter()
                .enumerate()
                .map(|(index, model)| fallback::FallbackAttempt {
                    model_id: model.to_string(),
                    provider: "mock".to_string(),
                    is_fallback: index > 0,
                })
                .collect(),
        }
    }

    /// The bound the fix promises, stated independently of the implementation.
    fn opens_allowed(chain: &FallbackChain) -> usize {
        chain.len() * (1 + fallback::MAX_RETRIES as usize)
    }

    /// Every model the mock was asked to serve, in call order.
    fn opened_models(mock: &MockProvider) -> Vec<String> {
        mock.calls().into_iter().map(|call| call.model).collect()
    }

    fn refusal() -> MockBehavior {
        MockBehavior::Refuse {
            message: "I cannot help with that request.".to_string(),
        }
    }

    fn streaming_request() -> NormalizedRequest {
        let mut request = NormalizedRequest::simple("mock/mock-premium", "hi");
        request.stream = true;
        request
    }

    #[tokio::test]
    async fn a015_a_refusing_candidate_is_opened_once_and_the_chain_moves_on() {
        let mock = Arc::new(MockProvider::new());
        mock.set_behavior(refusal());
        let state = test_state(Arc::clone(&mock));
        let chain = mock_chain(&["mock/mock-cheap", "mock/mock-model", "mock/mock-premium"]);

        let opened = tokio::time::timeout(
            RUNAWAY_GUARD,
            open_stream_with_fallback(
                &state,
                &auth_context("pro"),
                &streaming_request(),
                &chain,
                &OrgReach::default(),
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "a refusing candidate must not be re-opened until the deadline: {} upstream \
                 calls in {RUNAWAY_GUARD:?}",
                mock.call_count()
            )
        })
        .expect("the last candidate answers");

        assert_eq!(
            opened_models(&mock),
            ["mock/mock-cheap", "mock/mock-model", "mock/mock-premium"],
            "every candidate is opened exactly once, in chain order"
        );
        assert_eq!(opened.model_id, "mock/mock-premium");
        assert!(opened.used_fallback);

        // The last candidate has nothing to cascade to, so its reply is the answer: the
        // gateway never turns the requested model's own response into an error.
        let mut upstream = opened.upstream;
        let first = upstream
            .next()
            .await
            .expect("a chunk")
            .expect("not an error");
        assert!(first.delta.starts_with("I cannot"), "{first:?}");
    }

    #[tokio::test]
    async fn a_refused_candidate_the_gate_abandons_is_billed_with_the_one_that_serves() {
        // Integration review (release 2): the provider billed each refused attempt — its
        // prompt and its first chunk — but only the attempt that served was metered.
        let mock = Arc::new(MockProvider::new());
        mock.set_behavior(refusal());
        let state = test_state(Arc::clone(&mock));
        let chain = mock_chain(&["mock/mock-cheap", "mock/mock-model", "mock/mock-premium"]);
        let request = streaming_request();

        let opened = open_stream_with_fallback(
            &state,
            &auth_context("pro"),
            &request,
            &chain,
            &OrgReach::default(),
        )
        .await
        .expect("the last candidate answers");
        assert_eq!(opened.model_id, "mock/mock-premium");
        let abandoned = opened.abandoned;
        assert_eq!(abandoned.models, ["mock/mock-cheap", "mock/mock-model"]);

        // Each priced at its own model, on the prompt and the refusal it sent.
        let pricing = state.pricing();
        let refusal_chars = "I cannot help with that request.".chars().count() as u64;
        let expected: i64 = ["mock/mock-cheap", "mock/mock-model"]
            .iter()
            .map(|model| {
                let usage = usage::stream_usage_or_estimate(
                    &TokenUsage::default(),
                    request.estimated_input_tokens(),
                    refusal_chars,
                );
                pricing.metered_cost(model, &usage).as_i64()
            })
            .sum();
        assert!(expected > 0);
        assert_eq!(abandoned.cost().as_i64(), expected);

        // Folded into the served request's event: cost, its split, and an estimate flag.
        let mut event = UsageEvent::new(
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            None,
            None,
            "mock/mock-premium".to_string(),
            "mock/mock-premium".to_string(),
            "mock".to_string(),
            TokenUsage::default(),
            SavingsBreakdown::compute(MicroCents::ZERO, MicroCents::ZERO, 0),
            0,
            0.0,
            CacheOutcome::Miss,
            RoutingReason::Fallback,
            None,
            200,
        );
        let before = event.actual_cost_mc;
        abandoned.add_to(&mut event);
        assert_eq!(event.actual_cost_mc - before, expected);
        assert_eq!(event.input_cost_mc + event.output_cost_mc, expected);
        assert!(event.tokens_estimated);
        assert!(event
            .explanation
            .iter()
            .any(|line| line.contains("mock/mock-cheap, mock/mock-model declined")));
    }

    #[tokio::test]
    async fn a015_a_provider_that_always_refuses_costs_one_open_per_candidate_then_a_clean_error() {
        let mock = Arc::new(MockProvider::new());
        mock.set_behavior(refusal());
        let state = test_state(Arc::clone(&mock));
        // The last candidate has no provider at all, so both candidates that can be
        // opened are followed by another one and go through the gate.
        let chain = mock_chain(&[
            "mock/mock-cheap",
            "mock/mock-premium",
            "nonexistent/model-x",
        ]);

        let result = tokio::time::timeout(
            RUNAWAY_GUARD,
            open_stream_with_fallback(
                &state,
                &auth_context("pro"),
                &streaming_request(),
                &chain,
                &OrgReach::default(),
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "a provider that refuses every time must not be re-opened until the deadline: \
                 {} upstream calls in {RUNAWAY_GUARD:?}",
                mock.call_count()
            )
        });

        let Err(error) = result else {
            panic!("no candidate could serve this request, so it must fail");
        };
        assert!(
            matches!(error, AegisError::AllProvidersFailed(_)),
            "a clean all-providers-failed error, not a deadline: {error:?}"
        );
        assert_eq!(
            opened_models(&mock),
            ["mock/mock-cheap", "mock/mock-premium"]
        );
        assert!(mock.call_count() as usize <= opens_allowed(&chain));
    }

    #[tokio::test]
    async fn a015_an_empty_stream_moves_to_the_next_candidate_instead_of_reopening() {
        let mock = Arc::new(MockProvider::new());
        mock.set_behavior(MockBehavior::EmptyStream);
        let state = test_state(Arc::clone(&mock));
        let chain = mock_chain(&[
            "mock/mock-cheap",
            "mock/mock-premium",
            "nonexistent/model-x",
        ]);

        let result = tokio::time::timeout(
            RUNAWAY_GUARD,
            open_stream_with_fallback(
                &state,
                &auth_context("pro"),
                &streaming_request(),
                &chain,
                &OrgReach::default(),
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "an empty stream must not be re-opened until the deadline: {} upstream calls \
                 in {RUNAWAY_GUARD:?}",
                mock.call_count()
            )
        });

        let Err(error) = result else {
            panic!("no candidate produced anything, so the request must fail");
        };
        assert_eq!(error.status(), StatusCode::BAD_GATEWAY, "{error:?}");
        assert_eq!(
            opened_models(&mock),
            ["mock/mock-cheap", "mock/mock-premium"]
        );
        assert_eq!(
            state.health.consecutive_failures("mock"),
            2,
            "a 200 that carries nothing is an upstream failure the circuit breaker must hear about"
        );
    }

    #[tokio::test]
    async fn a015_a_refusal_after_a_retry_moves_on_rather_than_reopening_the_same_model() {
        // Every open counts against the candidate's budget, whatever it returned: a
        // retried 503 and then a refusal send the request on to the next candidate, never
        // back to the one that just refused.
        let mock = Arc::new(MockProvider::new());
        mock.set_behavior(MockBehavior::Sequence(vec![
            MockBehavior::Fail {
                status: 503,
                message: "overloaded".to_string(),
            },
            refusal(),
            MockBehavior::Succeed {
                content: "a real answer".to_string(),
                input_tokens: 10,
                output_tokens: 5,
            },
        ]));
        let state = test_state(Arc::clone(&mock));
        let chain = mock_chain(&["mock/mock-cheap", "mock/mock-premium"]);

        let opened = tokio::time::timeout(
            RUNAWAY_GUARD,
            open_stream_with_fallback(
                &state,
                &auth_context("pro"),
                &streaming_request(),
                &chain,
                &OrgReach::default(),
            ),
        )
        .await
        .expect("bounded")
        .expect("the second candidate answers");

        assert_eq!(
            opened_models(&mock),
            ["mock/mock-cheap", "mock/mock-cheap", "mock/mock-premium"]
        );
        assert_eq!(opened.model_id, "mock/mock-premium");
    }

    #[tokio::test(start_paused = true)]
    async fn a015_a_failing_chain_is_opened_at_most_chain_length_times_one_plus_retries() {
        let mock = Arc::new(MockProvider::failing(503, "overloaded"));
        let state = test_state(Arc::clone(&mock));
        let chain = mock_chain(&["mock/mock-cheap", "mock/mock-model", "mock/mock-premium"]);

        let Err(error) = open_stream_with_fallback(
            &state,
            &auth_context("pro"),
            &streaming_request(),
            &chain,
            &OrgReach::default(),
        )
        .await
        else {
            panic!("every candidate fails");
        };

        assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(mock.call_count() as usize, opens_allowed(&chain));
    }

    #[tokio::test(start_paused = true)]
    async fn a015_the_non_streaming_chain_is_bounded_the_same_way() {
        // Checked for the same pattern and found sound — every call increments the retry
        // count and there is no refusal gate — so this pins it rather than fixing it.
        let mock = Arc::new(MockProvider::failing(503, "overloaded"));
        let state = test_state(Arc::clone(&mock));
        let chain = mock_chain(&["mock/mock-cheap", "mock/mock-model", "mock/mock-premium"]);

        let error = execute_with_fallback(
            &state,
            &auth_context("pro"),
            &NormalizedRequest::simple("mock/mock-premium", "hi"),
            &chain,
            &OrgReach::default(),
        )
        .await
        .unwrap_err();

        assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(mock.call_count() as usize, opens_allowed(&chain));
    }

    #[tokio::test]
    async fn a015_the_streaming_endpoints_answer_a_refusing_model_without_a_runaway() {
        use axum::body::to_bytes;

        // Through the real handlers, on both wire formats: `/v1/messages` opens its stream
        // through the same shared chain, so it had the same runaway.
        let mock = Arc::new(MockProvider::new());
        mock.set_behavior(refusal());
        // The legacy chain (cheap first, then the requested model); routing v2's bounded
        // opens are pinned by `routing_v2_*` tests on the live catalogue.
        let state = legacy_state(Arc::clone(&mock));
        let token = seed_key(&state, "test");

        let openai_body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "messages": [{"role": "user", "content": "What is the capital of France?"}],
                "stream": true
            })
            .to_string(),
        );
        let response = tokio::time::timeout(
            RUNAWAY_GUARD,
            chat_completions(State(state.clone()), bearer_headers(&token), openai_body),
        )
        .await
        .unwrap_or_else(|_| panic!("runaway: {} upstream calls", mock.call_count()));
        assert_eq!(response.status(), StatusCode::OK);
        let sse = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(String::from_utf8_lossy(&sse).contains("I cannot help"));
        assert_eq!(
            opened_models(&mock),
            ["mock/mock-cheap", "mock/mock-premium"],
            "the cheap model refused, so the request cascaded once to the requested model"
        );

        mock.reset();
        let anthropic_body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "max_tokens": 100,
                "messages": [{"role": "user", "content": "What is the capital of Spain?"}],
                "stream": true
            })
            .to_string(),
        );
        let response = tokio::time::timeout(
            RUNAWAY_GUARD,
            crate::routes::anthropic_compat::messages(
                State(state.clone()),
                bearer_headers(&token),
                anthropic_body,
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("runaway: {} upstream calls", mock.call_count()));
        assert_eq!(response.status(), StatusCode::OK);
        let sse = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(String::from_utf8_lossy(&sse).contains("I cannot help"));
        assert_eq!(
            opened_models(&mock),
            ["mock/mock-cheap", "mock/mock-premium"]
        );
    }

    // -----------------------------------------------------------------------------
    // A-016: a stream is bounded by silence and by length, never by the provider timeout
    //
    // These run on paused time: the runtime jumps to the next timer whenever every task
    // is waiting, so minutes of streaming take microseconds. The mock enforces the same
    // limits a real adapter does (`providers::stream_timeouts::enforce`), so what the
    // routes do with a cut-off stream here is what they do in production.
    // -----------------------------------------------------------------------------

    fn stalled() -> MockBehavior {
        MockBehavior::Stall {
            preamble: "the first half of an answer ".to_string(),
        }
    }

    fn complete_answer() -> MockBehavior {
        MockBehavior::Succeed {
            content: "the complete answer".to_string(),
            input_tokens: 10,
            output_tokens: 4,
        }
    }

    /// A deterministic (so cacheable) streaming request on the OpenAI-compatible surface.
    fn openai_stream_body(question: &str) -> axum::body::Bytes {
        axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "messages": [{"role": "user", "content": question}],
                "stream": true,
                "temperature": 0.0
            })
            .to_string(),
        )
    }

    async fn body_text(response: Response) -> String {
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[test]
    fn a016_streaming_calls_get_the_provider_timeout_for_headers_and_the_stream_limits_after() {
        let config = crate::config::Config::for_tests();
        assert_eq!(
            stream_timeouts_for(&config, "openai/gpt-4o"),
            StreamTimeouts {
                response: config.provider_timeout,
                idle: config.stream_idle_timeout,
                max: config.stream_max_duration,
            }
        );
        // A reasoning model may stay silent as long as it may take to start answering.
        let reasoning = stream_timeouts_for(&config, "openai/o3-mini");
        assert_eq!(reasoning.response, config.provider_timeout_reasoning);
        assert_eq!(reasoning.idle, config.provider_timeout_reasoning);
        assert_eq!(reasoning.max, config.stream_max_duration);
    }

    #[tokio::test(start_paused = true)]
    async fn a016_a_stalled_stream_reaches_the_client_as_an_error_and_is_never_cached() {
        let mock = Arc::new(MockProvider::new());
        mock.set_behavior(stalled());
        let state = test_state(Arc::clone(&mock));
        let token = seed_key(&state, "test");
        let body = openai_stream_body("explain the borrow checker");

        let response =
            chat_completions(State(state.clone()), bearer_headers(&token), body.clone()).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "headers went out before the stall"
        );
        let sse = body_text(response).await;
        // One word per chunk, so the words arrive separately.
        assert!(
            sse.contains("\"half \""),
            "everything before the stall is delivered: {sse}"
        );
        assert!(
            sse.contains("\"provider_timeout\"") && sse.contains("idle timeout"),
            "the cut must arrive as an error event naming the limit: {sse}"
        );
        assert!(
            !sse.contains("[DONE]"),
            "a cut-off stream must not end with the completion sentinel: {sse}"
        );

        let events = state
            .store
            .stream_read(crate::metering::usage::USAGE_STREAM, "0", 10)
            .await
            .unwrap();
        let event: serde_json::Value = serde_json::from_str(&events[0].payload).unwrap();
        assert_eq!(event["error_type"], "provider_timeout");

        // The same request again reaches the provider: the half answer was not cached.
        mock.set_behavior(complete_answer());
        let response = chat_completions(State(state.clone()), bearer_headers(&token), body).await;
        let sse = body_text(response).await;
        assert!(
            sse.contains("\"complete \"") && sse.contains("[DONE]"),
            "{sse}"
        );
        assert_eq!(
            mock.call_count(),
            2,
            "a truncated stream must never be served from cache"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a016_a_stalled_anthropic_stream_ends_on_its_error_event_and_is_never_cached() {
        let mock = Arc::new(MockProvider::new());
        mock.set_behavior(stalled());
        let state = test_state(Arc::clone(&mock));
        let token = seed_key(&state, "test");
        let body = axum::body::Bytes::from(
            serde_json::json!({
                "model": "mock/mock-premium",
                "max_tokens": 100,
                "messages": [{"role": "user", "content": "explain lifetimes"}],
                "stream": true,
                "temperature": 0.0
            })
            .to_string(),
        );

        let response = crate::routes::anthropic_compat::messages(
            State(state.clone()),
            bearer_headers(&token),
            body.clone(),
        )
        .await;
        let sse = body_text(response).await;
        assert!(
            sse.contains("\"half \""),
            "everything before the stall is delivered: {sse}"
        );
        assert!(sse.contains("event: error"), "{sse}");
        assert!(
            !sse.contains("message_stop") && !sse.contains("end_turn"),
            "a cut-off stream must not claim a clean end: {sse}"
        );

        mock.set_behavior(complete_answer());
        let response = crate::routes::anthropic_compat::messages(
            State(state.clone()),
            bearer_headers(&token),
            body,
        )
        .await;
        let sse = body_text(response).await;
        assert!(
            sse.contains("\"complete \"") && sse.contains("message_stop"),
            "{sse}"
        );
        assert_eq!(
            mock.call_count(),
            2,
            "a truncated stream must never be served from cache"
        );
    }

    /// The full router, so the outer `TimeoutLayer` is in the path, with one streaming
    /// request sent through it.
    async fn through_the_router(state: AppState, token: &str, body: axum::body::Bytes) -> Response {
        use tower::ServiceExt;
        let request = axum::http::Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .expect("request builds");
        crate::router::build_router(state)
            .oneshot(request)
            .await
            .expect("the router always answers")
    }

    #[tokio::test(start_paused = true)]
    async fn a016_a_stream_longer_than_the_provider_timeout_and_the_request_deadline_completes() {
        // Forty words ten seconds apart: 400 s of steady output, past the 30 s provider
        // timeout and the 180 s request deadline. The deadline is a `TimeoutLayer`, which
        // only races the handler's response future: once the headers are out, the body
        // is beyond it, so it never cuts a stream that is still flowing.
        let mock = Arc::new(MockProvider::new());
        let words: Vec<String> = (0..40).map(|i| format!("w{i}")).collect();
        mock.set_behavior(MockBehavior::Trickle {
            content: words.join(" "),
            interval: std::time::Duration::from_secs(10),
        });
        let state = test_state(Arc::clone(&mock));
        assert!(state.config.request_deadline < std::time::Duration::from_secs(400));
        let token = seed_key(&state, "test");

        let started = tokio::time::Instant::now();
        let response =
            through_the_router(state, &token, openai_stream_body("write an essay")).await;
        assert_eq!(response.status(), StatusCode::OK);
        let sse = body_text(response).await;
        assert!(sse.contains("w39") && sse.contains("[DONE]"), "{sse}");
        assert!(!sse.contains("\"error\""), "{sse}");
        assert!(started.elapsed() >= std::time::Duration::from_secs(400));
    }

    #[tokio::test(start_paused = true)]
    async fn a016_the_request_deadline_still_bounds_opening_a_stream() {
        // The other half of the same layer: until a candidate has opened, which includes
        // the first-chunk gate, the deadline does apply. Here the first chunk never comes,
        // and the provider timeout and idle limit both outlast the deadline, so the
        // deadline is what fires.
        let mock = Arc::new(MockProvider::new());
        mock.set_behavior(MockBehavior::Stall {
            preamble: String::new(),
        });
        // The legacy chain's first-chunk gate (cheap, then the requested model). On v2 a
        // named model keeps a single candidate, which is never gated.
        let mut state = legacy_state(Arc::clone(&mock));
        let mut config = (*state.config).clone();
        config.provider_timeout = std::time::Duration::from_secs(1_000);
        config.stream_idle_timeout = std::time::Duration::from_secs(1_000);
        state.config = Arc::new(config);
        let token = seed_key(&state, "test");

        let started = tokio::time::Instant::now();
        let response =
            through_the_router(state, &token, openai_stream_body("what is two plus two")).await;
        assert_eq!(response.status(), StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(started.elapsed(), std::time::Duration::from_secs(180));
    }

    #[tokio::test(start_paused = true)]
    async fn a016_a_gated_candidate_that_never_starts_is_failed_over_at_the_provider_timeout() {
        // Opening still ends at the provider timeout, first chunk included, as it did when
        // that timeout covered the whole exchange. So a candidate that never starts
        // answering is failed over in time for the next one to fit inside the request
        // deadline, not after a full idle window on top of it.
        let mock = Arc::new(MockProvider::new());
        mock.set_behavior(MockBehavior::Sequence(vec![
            MockBehavior::Stall {
                preamble: String::new(),
            },
            complete_answer(),
        ]));
        let state = test_state(Arc::clone(&mock));
        assert!(state.config.provider_timeout < state.config.stream_idle_timeout);
        let chain = mock_chain(&["mock/mock-cheap", "mock/mock-premium"]);

        let started = tokio::time::Instant::now();
        let opened = open_stream_with_fallback(
            &state,
            &auth_context("pro"),
            &streaming_request(),
            &chain,
            &OrgReach::default(),
        )
        .await
        .expect("the second candidate answers");

        assert_eq!(started.elapsed(), state.config.provider_timeout);
        assert_eq!(opened.model_id, "mock/mock-premium");
        assert_eq!(
            opened_models(&mock),
            ["mock/mock-cheap", "mock/mock-premium"]
        );
    }

    // ---------------------------------------------------------------------------------
    // The model catalogue (pricing audit, 2026-10-25, review findings).
    // ---------------------------------------------------------------------------------

    fn runtime_pricing() -> crate::metering::pricing::PricingTable {
        crate::metering::pricing::PricingTable::from_models(
            crate::metering::pricing::merge_with_seed(Vec::new()),
        )
    }

    fn catalogue_ids(
        pricing: &crate::metering::pricing::PricingTable,
        allowlist: Option<Vec<String>>,
    ) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        catalogue_models(
            pricing,
            None,
            allowlist,
            crate::engine::reachability::Surface::Chat,
            0,
            &mut seen,
        )
        .into_iter()
        .map(|m| m["id"].as_str().unwrap().to_string())
        .collect()
    }

    #[test]
    fn pq002_an_aggregator_row_never_relists_a_model_its_provider_retired() {
        // Model discovery writes `openrouter/openai/gpt-4-turbo` for every id OpenRouter
        // lists. Its part after the first `/` is OpenAI's own canonical id, and with the
        // direct row retired it used to take that id over: the retired model was listed
        // again and an explicit request for it went through OpenRouter at a placeholder.
        let seed = runtime_pricing();
        let direct = seed.get_exact("openai/gpt-4-turbo").unwrap().clone();
        assert!(!direct.is_active, "retired by the pricing audit");
        let aggregator = crate::metering::pricing::ModelPricing {
            model_id: "openrouter/openai/gpt-4-turbo".into(),
            provider: "openrouter".into(),
            display_name: "OPENROUTER (openai/gpt-4-turbo)".into(),
            input_per_mtok: MicroCents(2_500_000),
            output_per_mtok: MicroCents(10_000_000),
            is_active: true,
            ..direct.clone()
        };
        for rows in [
            vec![direct.clone(), aggregator.clone()],
            vec![aggregator.clone(), direct.clone()],
        ] {
            let table = crate::metering::pricing::PricingTable::from_models(rows);
            assert_eq!(
                table.resolve("openai/gpt-4-turbo"),
                Some("openai/gpt-4-turbo"),
                "a canonical id always resolves to its own row"
            );
            assert_eq!(
                table.cost("openai/gpt-4-turbo", 1_000, 1_000),
                Some(MicroCents(40_000)),
                "and bills its own price: $10/$30, not the aggregator's placeholder"
            );
            let ids = catalogue_ids(&table, None);
            assert!(!ids.contains(&"openai/gpt-4-turbo".to_string()), "{ids:?}");
            assert!(!ids.contains(&"gpt-4-turbo".to_string()), "{ids:?}");
            assert!(ids.contains(&"openrouter/openai/gpt-4-turbo".to_string()));
        }
    }

    #[test]
    fn pq004_a_key_allowed_a_price_alias_is_shown_that_name_at_the_price_it_bills() {
        // The live QA key allows `gemini-flash-latest` and `gemini-pro-latest`. Both are
        // inactive price aliases now; the catalogue matched only active rows, so the key
        // was shown neither while its requests for them still routed.
        let pricing = runtime_pricing();
        let mut seen = std::collections::HashSet::new();
        let entries = catalogue_models(
            &pricing,
            None,
            Some(vec![
                "gemini-flash-latest".into(),
                "google/gemini-pro-latest".into(),
                "gpt-4-turbo".into(),
                "claude-haiku-5-5".into(),
            ]),
            crate::engine::reachability::Surface::Chat,
            0,
            &mut seen,
        );
        let ids: Vec<&str> = entries.iter().map(|m| m["id"].as_str().unwrap()).collect();
        for listed in [
            "google/gemini-flash-latest",
            "gemini-flash-latest",
            "google/gemini-pro-latest",
            "gemini-pro-latest",
            "anthropic/claude-haiku-5-5",
            "claude-haiku-5-5",
        ] {
            assert!(ids.contains(&listed), "{listed} missing: {ids:?}");
        }
        // Shown with the price that name bills: Gemini 3.6 Flash's.
        let flash = entries
            .iter()
            .find(|m| m["id"] == "gemini-flash-latest")
            .unwrap();
        assert_eq!(flash["aegis"]["input_cost_per_mtok_micro_cents"], 750_000);
        assert_eq!(
            flash["aegis"]["output_cost_per_mtok_micro_cents"],
            3_750_000
        );
        // Retired, or a model the key was not allowed (3.6 Flash is what the name is priced
        // as, not what it is dispatched as).
        for unlisted in [
            "openai/gpt-4-turbo",
            "gpt-4-turbo",
            "google/gemini-3.6-flash",
            "gemini-3.6-flash",
            "vertex/gemini-3.6-flash",
        ] {
            assert!(!ids.contains(&unlisted), "{unlisted} listed: {ids:?}");
        }
        assert_eq!(ids.len(), 6, "nothing outside the allowlist: {ids:?}");

        // A key without an allowlist is offered no price alias: they are never offered.
        let ids = catalogue_ids(&pricing, None);
        assert!(!ids.iter().any(|id| id.contains("-latest")), "{ids:?}");
    }
}
