//! Usage events — the billing source of truth.
//!
//! Principle 2: **every request produces a usage record.** Not most requests, not
//! successful requests — every one, including the ones that 429, 402, or fail upstream,
//! because a request that cost us a provider call and produced no record is a request we
//! cannot bill for or explain.
//!
//! Stage [10] of the pipeline emits the event to a Redis stream and bumps the real-time
//! counters, then returns to the client immediately. Persisting to PostgreSQL happens in
//! [`crate::workers::usage_writer`], off the hot path, because Principle 1 forbids
//! synchronous database I/O on the request path.

use crate::error::Result;
use crate::metering::savings::SavingsBreakdown;
use crate::money::MicroCents;
use crate::store::KvStore;
use crate::types::{CacheOutcome, RoutingReason, TokenUsage};
use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Redis stream carrying usage events to the writer worker.
pub const USAGE_STREAM: &str = "aegis:usage_events";

/// Cap on the stream length. At ~1M entries the stream self-trims; the writer normally
/// runs many orders of magnitude ahead of that, so this is a backstop against a worker
/// outage silently consuming all of Redis rather than a routine limit.
pub const USAGE_STREAM_MAX_LEN: usize = 1_000_000;

/// One metered request.
///
/// Field names match `usage_records` columns so the writer's insert is a direct mapping
/// with no translation layer to drift out of sync.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageEvent {
    /// Idempotency key. The writer deduplicates on this, so a redelivered stream entry
    /// cannot double-bill.
    pub request_id: Uuid,
    pub org_id: Uuid,
    pub api_key_id: Option<Uuid>,
    pub team_id: Option<Uuid>,
    /// The person who sent this request, when the key was issued to one.
    ///
    /// Copied from the key's assignee and frozen here, never resolved through the key
    /// later: a key can be reassigned, and last month's spend must not move when it is.
    /// `None` means a shared key, which is a real answer, not missing data.
    #[serde(default)]
    pub user_id: Option<Uuid>,

    /// What the caller asked for — the savings baseline.
    pub requested_model: String,
    /// What actually served it.
    pub served_model: String,
    pub provider: String,

    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Input tokens served from the provider's own prompt cache, billed at a discount.
    ///
    /// Distinct from `cache_hit`, which means Aegis served the whole response without
    /// calling a provider at all. This is the provider's cache, inside a request we did
    /// make. Recorded so an invoice can explain why two identical-looking requests to the
    /// same model cost different amounts.
    #[serde(default)]
    pub cached_input_tokens: u64,
    /// Input tokens written into the provider's prompt cache on this request.
    #[serde(default)]
    pub cache_write_tokens: u64,
    /// True when token counts were estimated rather than reported by the provider.
    pub tokens_estimated: bool,

    pub baseline_cost_mc: i64,
    pub actual_cost_mc: i64,
    #[serde(default)]
    pub input_cost_mc: i64,
    #[serde(default)]
    pub output_cost_mc: i64,
    pub gross_savings_mc: i64,
    pub aegis_fee_mc: i64,
    /// `gross_savings_mc`, decomposed into what routing, compression, and caching each
    /// explain. See [`crate::metering::savings::SavingsComponents`] — routing is a
    /// residual by construction, so the three always sum to `gross_savings_mc` exactly.
    /// Defaults to zero on every path that predates this decomposition (a rejection, a
    /// test fixture); zero routing/compression/cache savings on a non-zero gross saving is
    /// a real, if unusual, state — it just means nothing has attributed the figure yet.
    #[serde(default)]
    pub routing_savings_mc: i64,
    #[serde(default)]
    pub compression_savings_mc: i64,
    #[serde(default)]
    pub cache_savings_mc: i64,

    pub latency_ms: u32,
    /// Our own added latency. Part 13 item 4: we display this and never game it.
    pub gateway_overhead_ms: f64,

    pub cache_hit: bool,
    pub cache_type: Option<String>,

    pub routing_reason: String,
    pub complexity_score: Option<f32>,

    pub status_code: u16,
    pub error_type: Option<String>,

    /// Tokens removed by context compression, if any.
    pub tokens_saved_by_compression: u64,
    /// Per-technique compression counts (duplicate messages removed, whitespace collapsed,
    /// JSON blocks minified, and so on) — `None` when compression did not run or changed
    /// nothing. See `routes::openai_compat::techniques_fired_json` for how this is built.
    #[serde(default)]
    pub techniques_fired: Option<serde_json::Value>,

    /// The routing decision's own explanation of itself, in the customer's terms — the
    /// same strings that go out on the `x-aegis-routing-explanation` response header of the
    /// live call. Empty on a path that builds no explanation (a rejection before routing
    /// ran, a test fixture). Persisted so a *past* request has a decision trace to show,
    /// not just the one that was live when it happened.
    #[serde(default)]
    pub explanation: Vec<String>,

    /// Routing v2's structured decision record — strategy, plan, every attempt with its
    /// check result, compression, the degraded flag. Persisted in the same `explanation`
    /// column as `{"steps": explanation, ...decision}` (`repo::insert_usage_record`), so a
    /// past request keeps its whole decision trace and `/v1/feedback` can find the task
    /// it was routed as. `None` on the legacy path, whose column stays a plain array.
    #[serde(default)]
    pub decision: Option<serde_json::Value>,

    /// Volatile spans (timestamps, UUIDs, request ids, nonces) found in the system prompt
    /// that would bust the provider's own prefix cache on every turn. Detect-only — see
    /// [`crate::engine::cache_bust`]. Zero on a cache hit, since no provider was called.
    #[serde(default)]
    pub cache_bust_hits: u32,

    /// The region that served this request.
    ///
    /// Recorded on the event rather than read from config at write time, because the
    /// usage writer may run in a different region from the gateway that served the
    /// request, and attributing spend to the writer's region would be wrong.
    #[serde(default)]
    pub region: Option<String>,

    /// How much of this request's cost the budget check already added to the spend
    /// counters, via [`crate::middleware::budget::check_and_reserve`].
    ///
    /// [`emit`] increments the spend counters by `actual_cost_mc - reserved_mc`, so a
    /// request whose projection was reserved up front is counted exactly once. Zero — the
    /// default, and the value on every path that does not reserve, such as a rejection —
    /// makes `emit` behave exactly as it did before reservations existed.
    ///
    /// Deliberately `skip`ped rather than serialised: it is an accounting detail of the
    /// in-process counter bump, and the writer's insert maps `UsageEvent` fields directly
    /// onto `usage_records` columns, where there is no column for it and should not be.
    #[serde(skip)]
    pub reserved_mc: i64,
    /// As `reserved_mc`, but for the token counters — the projected total tokens already
    /// added to any applicable token-budget counter by
    /// [`crate::middleware::budget::check_and_reserve`]. Zero on every request that touched
    /// no token-limited scope, which is every request until a customer configures one.
    #[serde(skip)]
    pub reserved_tokens: i64,

    pub created_at: DateTime<Utc>,
}

impl UsageEvent {
    /// Assemble an event from the pieces the pipeline has at stage [10].
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        request_id: Uuid,
        org_id: Uuid,
        api_key_id: Option<Uuid>,
        team_id: Option<Uuid>,
        requested_model: String,
        served_model: String,
        provider: String,
        tokens: TokenUsage,
        savings: SavingsBreakdown,
        latency_ms: u32,
        gateway_overhead_ms: f64,
        cache: CacheOutcome,
        routing_reason: RoutingReason,
        complexity_score: Option<f32>,
        status_code: u16,
    ) -> UsageEvent {
        UsageEvent {
            request_id,
            org_id,
            api_key_id,
            team_id,
            user_id: None,
            requested_model,
            served_model,
            provider,
            input_tokens: tokens.input_tokens,
            output_tokens: tokens.output_tokens,
            cached_input_tokens: tokens.cached_input_tokens,
            cache_write_tokens: tokens.cache_write_tokens,
            tokens_estimated: tokens.estimated,
            baseline_cost_mc: savings.baseline_cost.as_i64(),
            actual_cost_mc: savings.actual_cost.as_i64(),
            input_cost_mc: 0,
            output_cost_mc: 0,
            gross_savings_mc: savings.gross_savings.as_i64(),
            aegis_fee_mc: savings.aegis_fee.as_i64(),
            routing_savings_mc: 0,
            compression_savings_mc: 0,
            cache_savings_mc: 0,
            latency_ms,
            gateway_overhead_ms,
            cache_hit: cache.is_hit(),
            cache_type: cache.is_hit().then(|| cache.as_str().to_string()),
            routing_reason: routing_reason.as_str().to_string(),
            complexity_score,
            status_code,
            error_type: None,
            region: None,
            reserved_mc: 0,
            reserved_tokens: 0,
            tokens_saved_by_compression: 0,
            techniques_fired: None,
            cache_bust_hits: 0,
            explanation: Vec::new(),
            decision: None,
            created_at: Utc::now(),
        }
    }

    /// An event for a request that failed before or during provider execution.
    ///
    /// Still metered: it consumed our capacity and may have consumed provider quota, and
    /// Principle 2 admits no exceptions.
    ///
    /// # Baseline is correctly zero here
    ///
    /// A rejected request consumed zero tokens (it never completed a provider call), so
    /// `baseline_cost_mc` is zero by correct arithmetic — not an oversight. The formula is
    /// `baseline = requested_model_price × tokens_sent`; with zero tokens the result is
    /// zero regardless of which model was requested.
    ///
    /// If a request was partially executed (e.g. the provider returned an error after
    /// consuming input tokens), use `UsageEvent::new()` with the actual token counts and
    /// a non-zero `actual_cost_mc`. The `rejected()` constructor is only for requests
    /// rejected by the gateway itself before any provider I/O (auth failure, rate limit,
    /// policy block, malformed request).
    pub fn rejected(
        request_id: Uuid,
        org_id: Uuid,
        api_key_id: Option<Uuid>,
        requested_model: String,
        status_code: u16,
        error_type: &str,
        gateway_overhead_ms: f64,
    ) -> UsageEvent {
        UsageEvent {
            request_id,
            org_id,
            api_key_id,
            team_id: None,
            user_id: None,
            requested_model: requested_model.clone(),
            served_model: requested_model,
            provider: "none".to_string(),
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            cache_write_tokens: 0,
            tokens_estimated: false,
            // Zero tokens → zero baseline. See doc comment above.
            baseline_cost_mc: 0,
            actual_cost_mc: 0,
            input_cost_mc: 0,
            output_cost_mc: 0,
            gross_savings_mc: 0,
            aegis_fee_mc: 0,
            routing_savings_mc: 0,
            compression_savings_mc: 0,
            cache_savings_mc: 0,
            latency_ms: gateway_overhead_ms.round() as u32,
            gateway_overhead_ms,
            cache_hit: false,
            cache_type: None,
            routing_reason: RoutingReason::Passthrough.as_str().to_string(),
            complexity_score: None,
            status_code,
            error_type: Some(error_type.to_string()),
            region: None,
            reserved_mc: 0,
            reserved_tokens: 0,
            tokens_saved_by_compression: 0,
            techniques_fired: None,
            cache_bust_hits: 0,
            explanation: Vec::new(),
            decision: None,
            created_at: Utc::now(),
        }
    }

    /// Whether this request actually reached a provider and incurred cost.
    pub fn is_billable(&self) -> bool {
        self.actual_cost_mc > 0 || self.cache_hit
    }

    /// Total tokens, across every input class and output.
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens + self.cached_input_tokens + self.cache_write_tokens + self.output_tokens
    }
}

/// Fold one streamed usage report into the running total for a stream.
///
/// Providers report streaming usage cumulatively — OpenAI once, on the final chunk;
/// Anthropic split across `message_start` (input and cache counts) and `message_delta`
/// (output); Gemini on every chunk, growing — so the latest non-zero figure for each token
/// class is the stream's total.
///
/// Both streaming handlers used to copy only `input_tokens` and `output_tokens` out of each
/// report, silently dropping cache reads and cache writes: a streamed Anthropic request
/// that wrote a 10,000-token prompt cache was metered as if the cache had never been
/// touched — the 125% write premium never billed — and a streamed OpenAI request lost its
/// cached tokens from the bill altogether, because OpenAI's adapter subtracts them from
/// `input_tokens` (pricing audit PQ-005). Non-streaming requests always billed them.
pub fn merge_stream_usage(total: &mut TokenUsage, reported: &TokenUsage) {
    if reported.input_tokens > 0 {
        total.input_tokens = reported.input_tokens;
    }
    if reported.output_tokens > 0 {
        total.output_tokens = reported.output_tokens;
    }
    if reported.cached_input_tokens > 0 {
        total.cached_input_tokens = reported.cached_input_tokens;
    }
    if reported.cache_write_tokens > 0 {
        total.cache_write_tokens = reported.cache_write_tokens;
    }
    total.estimated |= reported.estimated;
}

/// What a finished stream is metered at: every token class the provider reported, with
/// each class it did not report estimated, and the record flagged as an estimate.
///
/// `reported` is the stream's merged usage ([`merge_stream_usage`]; all zeros when no
/// chunk carried any). The prompt counts as reported when any input class is non-zero —
/// a fully cached prompt can report `input_tokens: 0`, and estimating the whole prompt on
/// top of its reported cache reads would bill it twice. Output is estimated from the
/// characters streamed (four per token) when the provider reported none: a stream cut off
/// before its final usage frame, or one whose usage blocks were all zeros.
///
/// `/v1/chat/completions` used to meter whatever arrived as-is: a stream whose usage
/// blocks were all zeros was billed at $0, and one that reported its prompt but not its
/// answer was billed for the prompt alone — both recorded as exact (pricing audit PQ-006).
/// `/v1/messages` already estimated per class; both now share this.
pub fn stream_usage_or_estimate(
    reported: &TokenUsage,
    estimated_input_tokens: u64,
    output_chars: u64,
) -> TokenUsage {
    let input_reported = reported.total_input() > 0;
    let output_reported = reported.output_tokens > 0;
    TokenUsage {
        input_tokens: if input_reported {
            reported.input_tokens
        } else {
            estimated_input_tokens
        },
        output_tokens: if output_reported {
            reported.output_tokens
        } else {
            (output_chars / 4).max(1)
        },
        cached_input_tokens: reported.cached_input_tokens,
        cache_write_tokens: reported.cache_write_tokens,
        estimated: reported.estimated || !input_reported || !output_reported,
    }
}

/// Redis key for an org's monthly spend counter, in micro-cents.
pub fn org_spend_key(org_id: Uuid, at: DateTime<Utc>) -> String {
    format!("aegis:org:{}:spend:{}{:02}", org_id, at.year(), at.month())
}

/// Redis key for an org's monthly request counter (free-tier allowance).
pub fn org_requests_key(org_id: Uuid, at: DateTime<Utc>) -> String {
    format!(
        "aegis:org:{}:requests:{}{:02}",
        org_id,
        at.year(),
        at.month()
    )
}

/// Redis key for a team's monthly spend counter.
pub fn team_spend_key(team_id: Uuid, at: DateTime<Utc>) -> String {
    format!(
        "aegis:team:{}:spend:{}{:02}",
        team_id,
        at.year(),
        at.month()
    )
}

/// Redis key for an API key's monthly spend counter.
pub fn key_spend_key(api_key_id: Uuid, at: DateTime<Utc>) -> String {
    format!(
        "aegis:key:{}:spend:{}{:02}",
        api_key_id,
        at.year(),
        at.month()
    )
}

/// Redis key for one person's monthly spend counter, across every key issued to them.
///
/// Distinct from [`key_spend_key`]: a person can hold more than one key, and "what did this
/// employee spend" must add them up, not report whichever key happened to be used last.
pub fn user_spend_key(user_id: Uuid, at: DateTime<Utc>) -> String {
    format!(
        "aegis:user:{}:spend:{}{:02}",
        user_id,
        at.year(),
        at.month()
    )
}

/// Redis key for one person's monthly token-usage counter (input + output + cached +
/// cache-write), for enforcing a token budget independently of a money budget.
pub fn user_tokens_key(user_id: Uuid, at: DateTime<Utc>) -> String {
    format!(
        "aegis:user:{}:tokens:{}{:02}",
        user_id,
        at.year(),
        at.month()
    )
}

/// Redis key for a team's monthly token-usage counter. See [`user_tokens_key`].
pub fn team_tokens_key(team_id: Uuid, at: DateTime<Utc>) -> String {
    format!(
        "aegis:team:{}:tokens:{}{:02}",
        team_id,
        at.year(),
        at.month()
    )
}

/// Redis key for one person's spend counter *inside one project* — the intersection of
/// [`team_spend_key`] and [`user_spend_key`], backing the membership allocations of
/// ADR-013. Written only when the event carries both a team and a user, which is exactly
/// when a membership budget can apply: a shared project key has no person to allocate to.
pub fn membership_spend_key(team_id: Uuid, user_id: Uuid, at: DateTime<Utc>) -> String {
    format!(
        "aegis:membership:{}:{}:spend:{}{:02}",
        team_id,
        user_id,
        at.year(),
        at.month()
    )
}

/// Redis key for one person's token counter inside one project. See
/// [`membership_spend_key`] and [`user_tokens_key`].
pub fn membership_tokens_key(team_id: Uuid, user_id: Uuid, at: DateTime<Utc>) -> String {
    format!(
        "aegis:membership:{}:{}:tokens:{}{:02}",
        team_id,
        user_id,
        at.year(),
        at.month()
    )
}

/// Redis key for an organisation's monthly token-usage counter. See [`user_tokens_key`].
pub fn org_tokens_key(org_id: Uuid, at: DateTime<Utc>) -> String {
    format!("aegis:org:{}:tokens:{}{:02}", org_id, at.year(), at.month())
}

/// Redis key for an org's accumulated savings, used by the dashboard's live counter.
pub fn org_savings_key(org_id: Uuid, at: DateTime<Utc>) -> String {
    format!(
        "aegis:org:{}:savings:{}{:02}",
        org_id,
        at.year(),
        at.month()
    )
}

/// TTL for monthly counters: 45 days, long enough to survive month-end reconciliation and
/// short enough that abandoned orgs do not accumulate keys forever.
const COUNTER_TTL: std::time::Duration = std::time::Duration::from_secs(45 * 24 * 3_600);

/// Emit a usage event: append to the stream, then bump the real-time counters.
///
/// Both steps are Redis-only and take well under the 0.1ms budgeted for stage [10].
/// Counter updates are best-effort — a failed counter bump must never fail a request that
/// the customer has already been served, because the authoritative figures are rebuilt
/// from `usage_records` by the reconciliation job.
///
/// # Reservations
///
/// Spend counters are bumped by `actual_cost_mc - reserved_mc`, not by the full cost.
/// When [`crate::middleware::budget::check_and_reserve`] has already added a projection to
/// these same counters, this applies only the correction, so the counter ends at the true
/// figure rather than projection-plus-actual. `reserved_mc` defaults to zero, so every
/// path that does not reserve — cache hits, rejections, tests — behaves exactly as it did
/// before reservations existed.
pub async fn emit(store: &dyn KvStore, event: &UsageEvent) -> Result<String> {
    let payload = serde_json::to_string(event)
        .map_err(|e| crate::error::AegisError::Internal(format!("usage serialization: {e}")))?;

    let id = store
        .stream_append(USAGE_STREAM, &payload, USAGE_STREAM_MAX_LEN)
        .await?;

    let at = event.created_at;
    let spend_delta = event.actual_cost_mc - event.reserved_mc;

    // Spend and request counters gate budget enforcement and the free-tier allowance at
    // stage [3], so they must reflect this request before the next one arrives.
    if spend_delta != 0 {
        let _ = store
            .incr_by(
                &org_spend_key(event.org_id, at),
                spend_delta,
                Some(COUNTER_TTL),
            )
            .await;
    }
    let _ = store
        .incr_by(&org_requests_key(event.org_id, at), 1, Some(COUNTER_TTL))
        .await;
    let _ = store
        .incr_by(
            &org_savings_key(event.org_id, at),
            event.gross_savings_mc,
            Some(COUNTER_TTL),
        )
        .await;

    if spend_delta != 0 {
        if let Some(team_id) = event.team_id {
            let _ = store
                .incr_by(&team_spend_key(team_id, at), spend_delta, Some(COUNTER_TTL))
                .await;
        }
        // This person's spend inside this project (ADR-013). Not team spend, not the
        // person's org-wide spend — the intersection, which is what a membership budget
        // is checked against. Always written when both ids are present, same trade as the
        // regional counter: a customer who allocates mid-month must not start from zero.
        if let (Some(team_id), Some(user_id)) = (event.team_id, event.user_id) {
            let _ = store
                .incr_by(
                    &membership_spend_key(team_id, user_id, at),
                    spend_delta,
                    Some(COUNTER_TTL),
                )
                .await;
        }
        if let Some(key_id) = event.api_key_id {
            let _ = store
                .incr_by(&key_spend_key(key_id, at), spend_delta, Some(COUNTER_TTL))
                .await;
        }
        // Regional counter. Always written, even for single-region organisations: the cost
        // is one INCR, and without it a customer who adds a regional budget later would
        // start from an empty counter and get a month of free overspend.
        if let Some(region) = event.region.as_deref() {
            let _ = store
                .incr_by(
                    &org_region_spend_key(event.org_id, region, at),
                    spend_delta,
                    Some(COUNTER_TTL),
                )
                .await;
        }
    }

    // Token counters, corrected by the same reserve-then-true-up shape as money above:
    // `check_and_reserve` may already have added the *projected* token count to a scope
    // with a token budget configured (`reserved_tokens` is zero when it did not, so
    // `token_delta` is then simply the full total). These are always written, exactly like
    // the regional spend counter above and for the identical reason: a customer who adds a
    // token budget mid-month must not start from an empty counter and get the rest of the
    // month free. The cost is one extra INCR per request, same trade already accepted for
    // the regional counter.
    let token_delta = event.total_tokens() as i64 - event.reserved_tokens;
    if token_delta != 0 {
        let _ = store
            .incr_by(
                &org_tokens_key(event.org_id, at),
                token_delta,
                Some(COUNTER_TTL),
            )
            .await;
        if let Some(team_id) = event.team_id {
            let _ = store
                .incr_by(
                    &team_tokens_key(team_id, at),
                    token_delta,
                    Some(COUNTER_TTL),
                )
                .await;
        }
        // Token counterpart of the membership spend counter above — the same always-write
        // reasoning, and the counter a member's token allocation is enforced against.
        if let (Some(team_id), Some(user_id)) = (event.team_id, event.user_id) {
            let _ = store
                .incr_by(
                    &membership_tokens_key(team_id, user_id, at),
                    token_delta,
                    Some(COUNTER_TTL),
                )
                .await;
        }
        if let Some(user_id) = event.user_id {
            let _ = store
                .incr_by(
                    &user_tokens_key(user_id, at),
                    token_delta,
                    Some(COUNTER_TTL),
                )
                .await;
        }
    }

    Ok(id)
}

/// Per-region spend counter key.
///
/// Scoped by organisation as well as region, exactly like every other counter here. A
/// key of the form `region:eu-central` would aggregate every tenant in the region into
/// one number, which is both useless to a customer and a cross-tenant leak.
pub fn org_region_spend_key(org_id: Uuid, region: &str, at: DateTime<Utc>) -> String {
    format!(
        "aegis:spend:org:{org_id}:region:{}:{}",
        region.to_ascii_lowercase(),
        at.format("%Y-%m")
    )
}

/// Read an organisation's current monthly spend within one region.
pub async fn current_region_spend(store: &dyn KvStore, org_id: Uuid, region: &str) -> MicroCents {
    read_counter(store, &org_region_spend_key(org_id, region, Utc::now())).await
}

/// Read an org's current monthly spend from the counters.
pub async fn current_spend(store: &dyn KvStore, org_id: Uuid) -> MicroCents {
    read_counter(store, &org_spend_key(org_id, Utc::now())).await
}

/// Read an org's current monthly request count.
pub async fn current_requests(store: &dyn KvStore, org_id: Uuid) -> u64 {
    read_counter(store, &org_requests_key(org_id, Utc::now()))
        .await
        .as_i64()
        .max(0) as u64
}

/// Read a team's current monthly spend.
pub async fn current_team_spend(store: &dyn KvStore, team_id: Uuid) -> MicroCents {
    read_counter(store, &team_spend_key(team_id, Utc::now())).await
}

/// Read one person's current monthly spend inside one project (ADR-013).
pub async fn current_membership_spend(
    store: &dyn KvStore,
    team_id: Uuid,
    user_id: Uuid,
) -> MicroCents {
    read_counter(store, &membership_spend_key(team_id, user_id, Utc::now())).await
}

/// Read one person's current monthly spend across every key issued to them, org-wide.
///
/// Used by the budget-alerts worker for user-scoped rules — which previously read the
/// *organisation* counter for them, reporting tenant-wide spend as one person's.
pub async fn current_user_spend(store: &dyn KvStore, user_id: Uuid) -> MicroCents {
    read_counter(store, &user_spend_key(user_id, Utc::now())).await
}

/// Read an API key's current monthly spend.
pub async fn current_key_spend(store: &dyn KvStore, api_key_id: Uuid) -> MicroCents {
    read_counter(store, &key_spend_key(api_key_id, Utc::now())).await
}

/// Read an org's accumulated savings this month.
pub async fn current_savings(store: &dyn KvStore, org_id: Uuid) -> MicroCents {
    read_counter(store, &org_savings_key(org_id, Utc::now())).await
}

async fn read_counter(store: &dyn KvStore, key: &str) -> MicroCents {
    // A store failure here must not block a request: treating an unreadable counter as
    // zero fails open on budget enforcement, which is the right trade for an outage —
    // we would rather serve traffic we later reconcile than reject paying customers.
    store
        .get(key)
        .await
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .map(MicroCents)
        .unwrap_or(MicroCents::ZERO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::MemoryStore;
    use crate::types::TokenUsage;

    fn sample_event(org_id: Uuid) -> UsageEvent {
        UsageEvent::new(
            Uuid::new_v4(),
            org_id,
            Some(Uuid::new_v4()),
            None,
            "gpt-4o".to_string(),
            "gpt-4o-mini".to_string(),
            "openai".to_string(),
            TokenUsage {
                input_tokens: 1_000,
                output_tokens: 500,
                estimated: false,
                ..Default::default()
            },
            SavingsBreakdown::compute(MicroCents(7_500), MicroCents(450), 2_000),
            842,
            0.37,
            CacheOutcome::Miss,
            RoutingReason::Complexity,
            Some(0.21),
            200,
        )
    }

    #[test]
    fn pq005_a_streamed_anthropic_usage_split_across_events_keeps_its_cache_counts() {
        // message_start carries the input and cache counts (and an output of 1);
        // message_delta carries the final output count.
        let mut total = TokenUsage::default();
        merge_stream_usage(
            &mut total,
            &TokenUsage {
                input_tokens: 50,
                cached_input_tokens: 8_000,
                cache_write_tokens: 1_200,
                output_tokens: 1,
                estimated: false,
            },
        );
        merge_stream_usage(
            &mut total,
            &TokenUsage {
                output_tokens: 500,
                ..Default::default()
            },
        );
        assert_eq!(
            total,
            TokenUsage {
                input_tokens: 50,
                cached_input_tokens: 8_000,
                cache_write_tokens: 1_200,
                output_tokens: 500,
                estimated: false,
            }
        );
    }

    #[test]
    fn pq005_a_streamed_openai_final_usage_keeps_its_cached_tokens() {
        let mut total = TokenUsage::default();
        // Content chunks carry no usage; the final chunk carries all of it.
        merge_stream_usage(
            &mut total,
            &TokenUsage {
                input_tokens: 1_000,
                cached_input_tokens: 1_000,
                output_tokens: 1_500,
                ..Default::default()
            },
        );
        assert_eq!(total.cached_input_tokens, 1_000);
        assert_eq!(total.total_input(), 2_000);
        assert!(!total.estimated);
    }

    #[test]
    fn pq006_a_stream_whose_usage_is_all_zeros_is_metered_as_a_flagged_estimate() {
        // Usage chunks arrived but every count was zero: metered at $0, as exact, before.
        let metered = stream_usage_or_estimate(&TokenUsage::default(), 120, 400);
        assert_eq!(
            metered,
            TokenUsage {
                input_tokens: 120,
                output_tokens: 100,
                estimated: true,
                ..Default::default()
            }
        );
    }

    #[test]
    fn pq006_a_stream_that_reports_only_its_prompt_estimates_the_answer() {
        // The prompt arrived on the first frame; the stream ended before the frame with
        // the output count. Billing the prompt alone under-bills the whole answer.
        let reported = TokenUsage {
            input_tokens: 2_000,
            cached_input_tokens: 500,
            ..Default::default()
        };
        let metered = stream_usage_or_estimate(&reported, 9_999, 80);
        assert_eq!(metered.input_tokens, 2_000, "the reported prompt is kept");
        assert_eq!(metered.cached_input_tokens, 500);
        assert_eq!(metered.output_tokens, 20);
        assert!(metered.estimated);
    }

    #[test]
    fn pq006_a_fully_reported_stream_is_metered_exactly_as_reported() {
        // A fully cached prompt can report zero uncached input; that is still a reported
        // prompt and must not be estimated on top of its cache reads.
        let reported = TokenUsage {
            input_tokens: 0,
            cached_input_tokens: 8_000,
            cache_write_tokens: 0,
            output_tokens: 300,
            estimated: false,
        };
        assert_eq!(stream_usage_or_estimate(&reported, 9_999, 4), reported);
    }

    #[test]
    fn event_carries_the_full_savings_attribution() {
        let event = sample_event(Uuid::new_v4());
        assert_eq!(event.baseline_cost_mc, 7_500);
        assert_eq!(event.actual_cost_mc, 450);
        assert_eq!(event.gross_savings_mc, 7_050);
        assert_eq!(event.aegis_fee_mc, 1_410);
        assert_eq!(event.total_tokens(), 1_500);
        assert!(!event.cache_hit);
        assert_eq!(event.cache_type, None);
    }

    #[test]
    fn cache_hits_record_their_type() {
        let mut event = sample_event(Uuid::new_v4());
        event.cache_hit = true;
        event.cache_type = Some(CacheOutcome::Exact.as_str().to_string());
        assert_eq!(event.cache_type.as_deref(), Some("exact"));
        assert!(
            event.is_billable(),
            "a cache hit still produces a savings-share fee"
        );
    }

    #[test]
    fn rejected_requests_are_still_metered() {
        // Principle 2 admits no exceptions: a 429 produces a record too.
        let event = UsageEvent::rejected(
            Uuid::new_v4(),
            Uuid::new_v4(),
            None,
            "gpt-4o".to_string(),
            429,
            "rate_limit_exceeded",
            0.08,
        );
        assert_eq!(event.status_code, 429);
        assert_eq!(event.error_type.as_deref(), Some("rate_limit_exceeded"));
        assert_eq!(event.actual_cost_mc, 0);
        assert!(!event.is_billable());
    }

    #[test]
    fn events_round_trip_through_json() {
        // The stream carries JSON; a field that fails to survive would silently lose
        // billing data.
        let event = sample_event(Uuid::new_v4());
        let json = serde_json::to_string(&event).unwrap();
        let restored: UsageEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(event, restored);
    }

    #[test]
    fn counter_keys_are_org_scoped_and_month_scoped() {
        let org_a = Uuid::new_v4();
        let org_b = Uuid::new_v4();
        let now = Utc::now();
        assert_ne!(org_spend_key(org_a, now), org_spend_key(org_b, now));
        assert!(org_spend_key(org_a, now).contains(&org_a.to_string()));

        let january = DateTime::parse_from_rfc3339("2026-01-15T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let february = DateTime::parse_from_rfc3339("2026-02-15T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_ne!(
            org_spend_key(org_a, january),
            org_spend_key(org_a, february)
        );
        assert!(org_spend_key(org_a, january).ends_with("202601"));
        assert!(org_spend_key(org_a, february).ends_with("202602"));
    }

    #[tokio::test]
    async fn emitting_appends_to_the_stream_and_updates_counters() {
        let store = MemoryStore::new();
        let org_id = Uuid::new_v4();
        let event = sample_event(org_id);

        let id = emit(&store, &event).await.unwrap();
        assert!(!id.is_empty());

        let entries = store.stream_read(USAGE_STREAM, "0", 10).await.unwrap();
        assert_eq!(entries.len(), 1);
        let decoded: UsageEvent = serde_json::from_str(&entries[0].payload).unwrap();
        assert_eq!(decoded.request_id, event.request_id);

        assert_eq!(current_spend(&store, org_id).await, MicroCents(450));
        assert_eq!(current_requests(&store, org_id).await, 1);
        assert_eq!(current_savings(&store, org_id).await, MicroCents(7_050));
    }

    #[tokio::test]
    async fn counters_accumulate_across_requests() {
        let store = MemoryStore::new();
        let org_id = Uuid::new_v4();
        for _ in 0..10 {
            emit(&store, &sample_event(org_id)).await.unwrap();
        }
        assert_eq!(current_spend(&store, org_id).await, MicroCents(4_500));
        assert_eq!(current_requests(&store, org_id).await, 10);
        assert_eq!(current_savings(&store, org_id).await, MicroCents(70_500));
    }

    #[tokio::test]
    async fn counters_are_isolated_between_organisations() {
        // Tenant isolation reaches all the way into the counters: one org's spend must
        // never appear in another's budget check.
        let store = MemoryStore::new();
        let org_a = Uuid::new_v4();
        let org_b = Uuid::new_v4();

        emit(&store, &sample_event(org_a)).await.unwrap();
        emit(&store, &sample_event(org_a)).await.unwrap();
        emit(&store, &sample_event(org_b)).await.unwrap();

        assert_eq!(current_spend(&store, org_a).await, MicroCents(900));
        assert_eq!(current_spend(&store, org_b).await, MicroCents(450));
    }

    #[tokio::test]
    async fn team_and_key_counters_track_separately() {
        let store = MemoryStore::new();
        let org_id = Uuid::new_v4();
        let team_id = Uuid::new_v4();
        let key_id = Uuid::new_v4();

        let mut event = sample_event(org_id);
        event.team_id = Some(team_id);
        event.api_key_id = Some(key_id);
        emit(&store, &event).await.unwrap();

        assert_eq!(current_team_spend(&store, team_id).await, MicroCents(450));
        assert_eq!(current_key_spend(&store, key_id).await, MicroCents(450));
    }

    #[tokio::test]
    async fn membership_counters_track_this_person_in_this_project() {
        // The intersection counter of ADR-013: one request, several figures — the
        // project's, the person's org-wide, and this person's share of this project.
        // The third must exist independently of the first two or a member's allocation
        // is enforced against the wrong number.
        let store = MemoryStore::new();
        let org_id = Uuid::new_v4();
        let team_id = Uuid::new_v4();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();

        let mut event = sample_event(org_id);
        event.team_id = Some(team_id);
        event.user_id = Some(alice);
        emit(&store, &event).await.unwrap();

        assert_eq!(
            current_membership_spend(&store, team_id, alice).await,
            MicroCents(450)
        );
        assert_eq!(
            current_membership_spend(&store, team_id, bob).await,
            MicroCents::ZERO,
            "another member's counter must not move"
        );
        assert_eq!(current_team_spend(&store, team_id).await, MicroCents(450));

        // Token counter on the same intersection, totalling like `total_tokens()`.
        let tokens = store
            .get(&membership_tokens_key(team_id, alice, Utc::now()))
            .await
            .unwrap()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        assert_eq!(
            tokens, 1_500,
            "input + output tokens on the membership counter"
        );
    }

    #[tokio::test]
    async fn a_shared_project_key_touches_no_membership_counter() {
        // A key with no assignee has no person to attribute inside the project. The
        // membership counters must stay absent for that request — not merely read zero
        // against some other member's id — while the project's own counter still moves.
        let store = MemoryStore::new();
        let org_id = Uuid::new_v4();
        let team_id = Uuid::new_v4();

        let mut event = sample_event(org_id);
        event.team_id = Some(team_id);
        event.user_id = None;
        emit(&store, &event).await.unwrap();

        assert_eq!(current_team_spend(&store, team_id).await, MicroCents(450));
        assert_eq!(
            current_membership_spend(&store, team_id, Uuid::new_v4()).await,
            MicroCents::ZERO,
            "no user on the event means no membership figure anywhere"
        );
    }

    #[tokio::test]
    async fn unread_counters_report_zero_rather_than_failing() {
        let store = MemoryStore::new();
        assert_eq!(
            current_spend(&store, Uuid::new_v4()).await,
            MicroCents::ZERO
        );
        assert_eq!(current_requests(&store, Uuid::new_v4()).await, 0);
    }

    #[tokio::test]
    async fn every_emitted_event_is_recoverable_from_the_stream() {
        // The durability property the usage worker depends on: nothing is dropped between
        // emission and persistence.
        let store = MemoryStore::new();
        let org_id = Uuid::new_v4();
        let mut ids = Vec::new();
        for _ in 0..250 {
            let event = sample_event(org_id);
            ids.push(event.request_id);
            emit(&store, &event).await.unwrap();
        }
        let entries = store.stream_read(USAGE_STREAM, "0", 1_000).await.unwrap();
        assert_eq!(entries.len(), 250);
        let recovered: Vec<Uuid> = entries
            .iter()
            .map(|e| {
                serde_json::from_str::<UsageEvent>(&e.payload)
                    .unwrap()
                    .request_id
            })
            .collect();
        assert_eq!(recovered, ids);
    }
}
