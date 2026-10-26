//! Cache v2 in the request path: the policy of [`super`] over the existing storage tiers.
//!
//! The order is fixed by what each question needs to know, and it is not the legacy order:
//!
//! 1. the request is **planned** first, because admission ([`admission::serves`]) compares
//!    a stored answer's model with the model this request would be served by — a question
//!    the legacy cache answered before routing had run, and therefore not at all (A-009);
//! 2. PII redaction has already happened (LQ-023/LQ-024), so no key and no embedding is
//!    ever computed over a secret;
//! 3. [`rules::decide`] says whether this request may be cached at all, for whom, for how
//!    long, and whether a *similar* question may serve it;
//! 4. the **exact** tiers (L1 → Redis → durable Postgres) are read under
//!    [`key::exact_key`], which covers images, tool blocks and every sampling parameter,
//!    with an organisation-level epoch folded in so a purge invalidates every tier at once;
//! 5. only then, and only if the rules allow it, the **semantic** tier, restricted to the
//!    request's own [`key::context_key`] namespace, up to three candidates above
//!    [`super::SEMANTIC_THRESHOLD`], each checked by [`guard::check`] and
//!    [`admission::serves`].
//!
//! Keys live under their own `v2:` stem ([`Fingerprint::v2`]), so a legacy entry is never
//! read here and a v2 entry is never read by the legacy path.

use super::{admission, guard, key, rules, SEMANTIC_THRESHOLD};
use crate::cache::durable::DurableCache;
use crate::cache::exact::{CachedResponse, ExactCache};
use crate::cache::fingerprint::Fingerprint;
use crate::cache::semantic::SemanticEntry;
use crate::engine::routing::checks::ResponseView;
use crate::engine::routing::profile::{TaskProfile, TaskType};
use crate::middleware::auth::AuthContext;
use crate::types::{CacheOutcome, NormalizedRequest, NormalizedResponse};
use crate::AppState;
use std::time::Duration;
use uuid::Uuid;

/// How many namespace neighbours are examined before giving up. The nearest one may fail
/// the salient-token guard while the next passes it; past three, similarity is no longer
/// evidence of the same question.
const SEMANTIC_CANDIDATES: usize = 3;

/// Per-request cache control (LQ-022: the live QA had no way to ask for a fresh answer).
///
/// * `Cache-Control: no-cache` — do not read the cache, but the answer may be stored.
/// * `Cache-Control: no-store` — do not read it and do not store this answer.
/// * `x-aegis-cache: bypass` — the same as `no-store`, for clients that cannot set
///   `Cache-Control` (some SDKs own that header).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheControl {
    pub skip_lookup: bool,
    pub skip_store: bool,
}

impl CacheControl {
    /// Read the control headers. Unknown values are ignored: a cache the caller did not
    /// manage to switch off is a cost question, never a correctness one, and guessing at
    /// `Cache-Control: max-age=0` would make it one.
    pub fn from_headers(headers: &axum::http::HeaderMap) -> CacheControl {
        let mut control = CacheControl::default();
        if let Some(value) = headers
            .get(axum::http::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok())
        {
            for directive in value.split(',') {
                match directive.trim().to_ascii_lowercase().as_str() {
                    "no-cache" => control.skip_lookup = true,
                    "no-store" => {
                        control.skip_lookup = true;
                        control.skip_store = true;
                    }
                    _ => {}
                }
            }
        }
        if headers
            .get("x-aegis-cache")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("bypass"))
        {
            control.skip_lookup = true;
            control.skip_store = true;
        }
        control
    }

    /// Whether the caller asked for the cache to be skipped entirely, which is what the
    /// `x-aegis-cache: bypass` response header reports back.
    pub fn is_bypass(self) -> bool {
        self.skip_lookup && self.skip_store
    }
}

/// The epoch key for one organisation. Bumped by `POST /api/cache/purge` and by turning
/// zero retention on, which invalidates every tier at once because the epoch is part of
/// every key (audit A-033).
///
/// It is written with no TTL deliberately: an epoch that expired back to 0 would make
/// keys computed before a purge addressable again. It is still only half of a purge —
/// `purge_org` deletes the content as well, so even a Redis that lost the counter to
/// eviction cannot resurrect anything beyond another replica's in-process L1, which ages
/// out on its own minutes-long TTL.
fn epoch_key(org_id: Uuid) -> String {
    format!("aegis:cache-v2-epoch:{org_id}")
}

/// Read the organisation's cache epoch, once per request.
///
/// A plain `GET`, missing key meaning epoch 0. It used to be `incr_by(.., 0, ..)`, which
/// reads *and* creates the key — a Redis **write** round trip on the hot path of every
/// request where a read would do. Only `bump_epoch` needs `INCRBY`, and that creates the
/// key on its first use anyway, so nothing is lost (track R review round 3).
///
/// An absent key is epoch 0, the pre-purge namespace, and that is correct: an
/// organisation that has never purged has never left it. A store that cannot *answer* is
/// different and yields `None`, which switches the cache off for this request
/// (`skip_epoch_unavailable`): defaulting to 0 moved the keys into the one namespace that
/// a purge was meant to leave behind, and `purge_org` explicitly tolerates failing to
/// delete the content it orphaned (it answers 207 with `failed_tiers`), so a purged answer
/// could be served after an eviction or a Redis blip. CLAUDE.md rule 4 — when unsure, skip
/// the cache — and the cost is one provider call (track R review round 3).
pub async fn read_epoch(state: &AppState, org_id: Uuid) -> Option<u64> {
    match state.store.get(&epoch_key(org_id)).await {
        Ok(Some(value)) => Some(value.trim().parse::<i64>().unwrap_or(0).max(0) as u64),
        Ok(None) => Some(0),
        Err(e) => {
            tracing::warn!(%org_id, error = %e, "cache v2 epoch unreadable; cache skipped");
            None
        }
    }
}

/// Bump the organisation's cache epoch, orphaning every entry in every tier at once.
///
/// `None` when the store could not be reached. It used to return `0` on an error, which
/// is indistinguishable from a successful first bump, so a purge that invalidated nothing
/// reported the same body as one that worked (track R review round 3).
pub async fn bump_epoch(state: &AppState, org_id: Uuid) -> Option<u64> {
    match state.store.incr_by(&epoch_key(org_id), 1, None).await {
        Ok(value) => Some(value.max(0) as u64),
        Err(e) => {
            tracing::error!(%org_id, error = %e, "cache epoch could not be bumped");
            None
        }
    }
}

/// What one purge removed, for the response body and the audit line.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct Purged {
    /// The organisation's new cache epoch: every key computed before it is unreachable.
    pub epoch: u64,
    /// Redis entries deleted (both key spaces — one prefix covers v1 and v2).
    pub redis_entries: u64,
    /// Durable Postgres rows deleted.
    pub durable_rows: u64,
    /// Whether the organisation's vector collections were dropped.
    pub vectors_dropped: bool,
    /// The tiers that could not be invalidated, if any.
    ///
    /// Every tier is best-effort so that one dependency being down cannot leave the
    /// others untouched — but "best-effort" used to mean the failure was logged and the
    /// handler answered 200 with a `cache.purged` audit row regardless. An owner who
    /// purged after a privacy complaint while Redis was down got a success, every other
    /// replica kept serving the purged answers from its own L1, and the audit trail said
    /// the purge worked. The operator has to know to retry (track R review round 3).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_tiers: Vec<&'static str>,
}

impl Purged {
    /// True when nothing at all was invalidated beyond this replica's own L1: the epoch
    /// did not move, so no other replica learned of the purge.
    pub fn nothing_invalidated(&self) -> bool {
        self.failed_tiers.contains(&"epoch")
    }
}

/// Drop everything cached for one organisation, in every tier.
///
/// The epoch bump alone makes every stored key unaddressable, which is what makes this
/// safe to call on the request path's behalf; the tier deletions are what make "purge"
/// mean the content is gone rather than merely unreachable (audit A-033). Each tier is
/// best-effort and independent: a Qdrant that is down must not leave Postgres rows behind.
pub async fn purge_org(state: &AppState, org_id: Uuid) -> Purged {
    let mut purged = Purged::default();
    match bump_epoch(state, org_id).await {
        Some(epoch) => purged.epoch = epoch,
        // Listed first and checked first: the epoch is the one step that reaches the other
        // replicas, so without it nothing outside this process was invalidated at all.
        None => purged.failed_tiers.push("epoch"),
    }

    state.l1_cache.invalidate_org(org_id);

    let redis = ExactCache::new(state.store.as_ref(), state.config.cache_ttl);
    match redis.invalidate_org(org_id).await {
        Ok(count) => purged.redis_entries = count,
        Err(e) => {
            tracing::error!(%org_id, error = %e, "cache purge: Redis tier failed");
            purged.failed_tiers.push("redis");
        }
    }

    if let Some(pool) = state.db.as_ref() {
        match crate::db::repo::delete_cache_entries_for_org(pool, org_id).await {
            Ok(rows) => purged.durable_rows = rows,
            Err(e) => {
                tracing::error!(%org_id, error = %e, "cache purge: durable tier failed");
                purged.failed_tiers.push("durable");
            }
        }
    }

    match state.semantic_store.drop_collection(org_id).await {
        Ok(()) => purged.vectors_dropped = true,
        Err(e) => {
            tracing::error!(%org_id, error = %e, "cache purge: vector tier failed");
            purged.failed_tiers.push("semantic");
        }
    }

    if purged.failed_tiers.is_empty() {
        tracing::info!(
            %org_id,
            epoch = purged.epoch,
            redis_entries = purged.redis_entries,
            durable_rows = purged.durable_rows,
            "organisation cache purged"
        );
    } else {
        tracing::error!(
            %org_id,
            epoch = purged.epoch,
            failed_tiers = ?purged.failed_tiers,
            nothing_invalidated = purged.nothing_invalidated(),
            "organisation cache purge incomplete — retry it; cached answers may still be \
             served"
        );
    }
    purged
}

/// What may be cached for this request, and under which keys.
#[derive(Debug, Clone)]
pub struct Allowed {
    /// The exact key, as a tier key.
    pub exact: Fingerprint,
    /// The context key a semantic match must share, when the rules allow semantic matching
    /// at all.
    pub namespace: Option<String>,
    /// The last user question: embedded for the semantic tier and compared by the guard.
    pub question: String,
    /// How long an answer to this request may live, from [`rules::decide`].
    pub ttl: Duration,
}

/// Cache v2's decision for one request, before any tier is touched.
#[derive(Debug, Clone)]
pub struct Decided {
    pub epoch: u64,
    pub control: CacheControl,
    /// `None` when this request may not be cached at all.
    pub allowed: Option<Allowed>,
    /// Why not, when it may not.
    pub skipped: Option<rules::NoCache>,
    /// The embedding the semantic lookup paid for, reused by the store so a novel question
    /// costs one embedding call rather than two.
    embedding: Option<Vec<f32>>,
}

impl Decided {
    /// The `x-aegis-cache` value for a request that was never looked up.
    pub fn miss_outcome(&self) -> CacheOutcome {
        if self.control.is_bypass() {
            CacheOutcome::Bypass
        } else if self.allowed.is_none() {
            CacheOutcome::Skipped
        } else {
            CacheOutcome::Miss
        }
    }
}

/// The model a stored answer has to be good enough for: the plan's primary, and whether
/// the routing decision was exact (a passthrough, a policy pin — served only by that
/// model, LQ-002), in which case only that model's own answers may serve it.
#[derive(Debug, Clone, Copy)]
pub struct Serving<'a> {
    pub task: TaskType,
    pub model: &'a str,
    pub exact: bool,
}

/// A cached answer that may be served.
pub struct Hit {
    pub response: NormalizedResponse,
    pub served_model: String,
    pub outcome: CacheOutcome,
    pub explanation: String,
}

/// The end user a personal request is scoped to.
///
/// The organisation's own identity for the caller wins — the key's assignee or the session
/// user — and carries a prefix of its own, so a caller who sets OpenAI's `user` field by
/// hand can never name someone else's key-scoped entries (engineering rule 2). With no
/// internal identity, the caller-declared `user` is all there is, and it is theirs to
/// partition.
fn user_scope(auth: &AuthContext, request: &NormalizedRequest) -> Option<String> {
    if let Some(id) = auth.user_id {
        return Some(format!("key:{id}"));
    }
    request
        .user
        .as_deref()
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(|u| format!("declared:{u}"))
}

/// Decide whether and how this request may be cached, and compute its keys.
pub async fn decide(
    state: &AppState,
    auth: &AuthContext,
    request: &NormalizedRequest,
    task: TaskType,
    control: CacheControl,
) -> Decided {
    // A full bypass needs neither keys nor an epoch: nothing will be read and nothing
    // stored, so this saves the Redis round trip and two SHA-256 passes. `miss_outcome`
    // still reports `bypass`, because the control is what it reads first.
    if control.is_bypass() {
        return Decided {
            epoch: 0,
            control,
            allowed: None,
            skipped: None,
            embedding: None,
        };
    }
    let user = user_scope(auth, request);
    // The epoch is read *after* the rules decide, not before: it only ever goes into a
    // key, and a request the rules refuse to cache computes no keys. A zero-retention
    // organisation, or one whose traffic is mostly time-sensitive, was paying an extra
    // Redis round trip per request for an epoch nothing would read (track R review
    // round 3).
    match rules::decide(request, task, user.as_deref(), auth.zero_retention) {
        rules::Decision::Skip(reason) => Decided {
            epoch: 0,
            control,
            allowed: None,
            skipped: Some(reason),
            embedding: None,
        },
        rules::Decision::Cache {
            scope,
            semantic,
            ttl,
        } => {
            let Some(epoch) = read_epoch(state, auth.org_id).await else {
                return Decided {
                    epoch: 0,
                    control,
                    allowed: None,
                    skipped: Some(rules::NoCache::EpochUnavailable),
                    embedding: None,
                };
            };
            let exact = Fingerprint::v2(&key::exact_key(auth.org_id, epoch, &scope, request));
            // The semantic tier is a Pro/Enterprise feature, judged on the effective plan
            // as every plan gate is (`Config::effective_plan`): free-tier traffic already
            // runs on Aegis's own pooled keys, so there is no revenue case for spending
            // embedding calls on it.
            let paid = state.config.effective_plan(&auth.plan) != "free";
            let namespace =
                (semantic && paid).then(|| key::context_key(auth.org_id, epoch, &scope, request));
            Decided {
                epoch,
                control,
                allowed: Some(Allowed {
                    exact,
                    namespace,
                    question: request.last_user_message().unwrap_or_default(),
                    ttl: ttl.min(rules::MAX_AGE),
                }),
                skipped: None,
                embedding: None,
            }
        }
    }
}

/// Record the lookup result once, on the v2 series and on the shared `aegis_cache_events`
/// one the dashboards already read.
fn record_lookup(state: &AppState, result: &str, shared: &str) {
    state.metrics.record_cache_v2_lookup(result);
    state.metrics.record_cache(shared);
}

/// Look for an answer to this request across the exact tiers and then, if the rules allow
/// it, the semantic tier.
///
/// Never fails: every tier error is a miss, because a cache that can break a request is
/// worse than no cache (engineering rule 4).
pub async fn lookup(
    state: &AppState,
    auth: &AuthContext,
    decided: &mut Decided,
    serving: Serving<'_>,
) -> Option<Hit> {
    if decided.control.skip_lookup {
        // No embedding is paid for, so a `no-cache` request stores its answer in the exact
        // tiers only: the semantic tier is populated from the vector the lookup computed,
        // and spending an embedding call on a request that refused the lookup would be
        // paying for a tier this caller has opted out of reading.
        record_lookup(
            state,
            if decided.control.is_bypass() {
                "bypass"
            } else {
                "skip_no_cache"
            },
            "skipped",
        );
        return None;
    }
    let pricing = state.pricing();
    let Some(allowed) = decided.allowed.clone() else {
        let reason = decided
            .skipped
            .map(skip_label)
            .unwrap_or("skip_unspecified");
        record_lookup(state, reason, "skipped");
        return None;
    };

    // ---- Exact tiers: L1 → Redis → durable Postgres -------------------------------
    if let Some((entry, tier)) = exact_lookup(state, auth, &allowed).await {
        if serves(state, &pricing, serving, &entry.served_model) {
            record_lookup(state, "exact", "exact");
            return Some(Hit {
                response: entry.response,
                served_model: entry.served_model,
                outcome: CacheOutcome::Exact,
                explanation: tier.explanation().to_string(),
            });
        }
        // A stored answer from a model this request may not be served by is not a hit.
        // The legacy cache had no such rule, so an answer economy routing produced on a
        // nano model was replayed to a caller who had asked for no downgrade (A-009).
        state.metrics.record_cache_v2_admission_rejection("ability");
    }

    // ---- Semantic tier: this request's namespace only ------------------------------
    let Some(namespace) = allowed.namespace.clone() else {
        record_lookup(state, "miss", "miss");
        return None;
    };
    // Embedded on this organisation's behalf: a remote embedder may only ever spend a
    // credential the organisation is entitled to (A-004).
    let Some(embedding) = state.embedder.embed(auth.org_id, &allowed.question).await else {
        record_lookup(state, "miss", "miss");
        return None;
    };
    let candidates = state
        .semantic_store
        .search_namespace(
            auth.org_id,
            state.embedder.model_id(),
            &embedding,
            SEMANTIC_THRESHOLD,
            &namespace,
            SEMANTIC_CANDIDATES,
        )
        .await
        .unwrap_or_else(|e| {
            tracing::debug!(org_id = %auth.org_id, error = %e, "semantic lookup failed");
            Vec::new()
        });
    // Paid for; reused by the store on a true miss.
    decided.embedding = Some(embedding);

    for candidate in candidates {
        // The stored entry's own expiry wins, never the asking request's TTL. Two
        // questions sharing a namespace can classify as different tasks with different
        // TTLs; judging the entry by the asker's would let a 1-day answer be served for 7
        // and re-extended on every hit, which is A-011's sliding life (track R review
        // round 3). The asker's TTL still caps it, so a shorter-lived task cannot be
        // served a longer-lived answer either, and an entry written before `expires_at`
        // existed falls back to the previous behaviour.
        let expires_at = hit_expires_at(
            candidate.entry.stored_at,
            candidate.entry.expires_at,
            allowed.ttl,
        );
        if expires_at < chrono::Utc::now().timestamp() {
            continue;
        }
        if let Err(mismatch) = guard::check(&allowed.question, &candidate.entry.question) {
            state
                .metrics
                .record_cache_v2_guard_rejection(mismatch_label(mismatch));
            continue;
        }
        if !serves(state, &pricing, serving, &candidate.entry.served_model) {
            state.metrics.record_cache_v2_admission_rejection("ability");
            continue;
        }
        record_lookup(state, "semantic", "semantic");
        // This wording's own exact key now points at the answer too, so the next repeat of
        // this phrasing costs no embedding call. The entry keeps the semantic entry's own
        // `stored_at` and expiry, so the back-fill cannot extend the answer's life, and
        // the matched vector is deliberately not re-upserted (audit A-011).
        write_exact_tiers(
            state,
            auth,
            &allowed,
            CachedResponse {
                response: candidate.entry.response.clone(),
                served_model: candidate.entry.served_model.clone(),
                stored_at: candidate.entry.stored_at,
                expires_at: Some(expires_at),
            },
        )
        .await;
        return Some(Hit {
            response: candidate.entry.response,
            served_model: candidate.entry.served_model,
            outcome: CacheOutcome::Semantic,
            explanation: format!(
                "served from Aegis's semantic cache — a differently-worded version of this \
                 request was already answered ({:.0}% similar) and checked for matching \
                 numbers, names and negations, so no provider was called and this request \
                 cost nothing",
                candidate.similarity * 100.0
            ),
        });
    }

    record_lookup(state, "miss", "miss");
    None
}

/// Whether an answer from `cached_model` may serve this request.
fn serves(
    state: &AppState,
    pricing: &crate::metering::pricing::PricingTable,
    serving: Serving<'_>,
    cached_model: &str,
) -> bool {
    if serving.exact {
        // An exact routing decision is served by its own model and no other (LQ-002), so
        // only that model's answers may replay for it — ability is beside the point.
        return cached_model == serving.model;
    }
    admission::serves(
        &state.routing_v2.registry,
        pricing,
        serving.task,
        cached_model,
        serving.model,
    )
}

/// Which exact tier answered, for the customer-facing explanation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tier {
    L1,
    Redis,
    Durable,
}

impl Tier {
    fn explanation(self) -> &'static str {
        match self {
            Tier::L1 => {
                "served from Aegis's in-process L1 cache — an identical request was \
                 answered moments ago on this gateway instance, so neither a provider nor \
                 even a Redis lookup was needed and this request cost nothing"
            }
            Tier::Redis => {
                "served from Aegis's exact-match cache — an identical request was answered \
                 within the cache window, so no provider was called and this request cost \
                 nothing"
            }
            Tier::Durable => {
                "served from Aegis's durable cache — this exact request has been answered \
                 before and is kept encrypted past the usual cache window, so this request \
                 cost nothing"
            }
        }
    }
}

/// Is this entry still servable? Its own absolute expiry wins over any tier's TTL, so a
/// refill or a durable upsert cannot slide an answer's life forward (A-011).
fn still_fresh(entry: &CachedResponse, allowed: &Allowed) -> bool {
    !entry.is_past_absolute_expiry() && entry.age_seconds() <= allowed.ttl.as_secs() as i64
}

/// L1 → Redis → durable, refilling the tiers above a hit with the entry as it stands.
async fn exact_lookup(
    state: &AppState,
    auth: &AuthContext,
    allowed: &Allowed,
) -> Option<(CachedResponse, Tier)> {
    if let Some(entry) = state
        .l1_cache
        .get(&allowed.exact, auth.org_id, auth.zero_retention)
    {
        if still_fresh(&entry, allowed) {
            return Some((entry, Tier::L1));
        }
    }

    let redis = ExactCache::new(state.store.as_ref(), state.config.cache_ttl);
    if let Ok(Some(entry)) = redis
        .get_by_fingerprint(&allowed.exact, auth.org_id, auth.zero_retention)
        .await
    {
        if still_fresh(&entry, allowed) {
            state
                .l1_cache
                .put_entry(&allowed.exact, auth.org_id, entry.clone());
            return Some((entry, Tier::Redis));
        }
    }

    // The durable tier is Pro/Enterprise and worth a database round trip only once both
    // hot tiers have missed.
    if state.config.effective_plan(&auth.plan) == "free" || auth.zero_retention {
        return None;
    }
    let pool = state.db.as_ref()?;
    let durable = DurableCache::new(
        pool,
        state.config.master_keys(),
        state.config.durable_cache_ttl_days,
    );
    let entry = durable
        .get(allowed.exact.as_str(), auth.org_id, auth.zero_retention)
        .await
        .ok()
        .flatten()?;
    if !still_fresh(&entry, allowed) {
        return None;
    }
    // Refill both hot tiers with the entry itself, so the next repeat skips the database
    // without the answer's expiry moving.
    state
        .l1_cache
        .put_entry(&allowed.exact, auth.org_id, entry.clone());
    let _ = redis
        .put_entry_by_fingerprint(&allowed.exact, auth.org_id, &entry)
        .await;
    Some((entry, Tier::Durable))
}

/// Store an answer, if [`admission::admit`] lets it in.
///
/// Nothing here is allowed to slow a served request down: the hot tiers are a lock and a
/// Redis `SET`, and the durable write — the only Postgres statement in sight — is spawned
/// (audit A-023).
#[allow(clippy::too_many_arguments)]
pub async fn store(
    state: &AppState,
    auth: &AuthContext,
    decided: &Decided,
    request: &NormalizedRequest,
    profile: &TaskProfile,
    response: &NormalizedResponse,
    served_model: &str,
    via_fallback: bool,
) {
    admit_and_write(
        state,
        auth,
        decided,
        request,
        profile,
        response,
        response.finish_reason.as_deref(),
        served_model,
        via_fallback,
    )
    .await
}

/// What a streamed answer needs in order to be stored once the stream finishes.
pub struct StreamStore {
    pub decided: Decided,
    pub profile: TaskProfile,
    /// Whether the model that opened the stream was a fallback or below the quality bar:
    /// admission stores neither (audit A-011).
    pub via_fallback: bool,
}

/// Store a streamed answer.
///
/// `reported_finish_reason` is what the provider actually sent, not the `stop` that
/// [`crate::cache::streaming::StreamAccumulator::finish`] substitutes for a missing one:
/// a stream that never reported a reason may have been cut off, and the legacy cache
/// stored exactly those as complete answers (audit A-011).
pub async fn store_stream(
    state: &AppState,
    auth: &AuthContext,
    store: &StreamStore,
    request: &NormalizedRequest,
    response: &NormalizedResponse,
    reported_finish_reason: Option<&str>,
    served_model: &str,
) {
    admit_and_write(
        state,
        auth,
        &store.decided,
        request,
        &store.profile,
        response,
        reported_finish_reason,
        served_model,
        store.via_fallback,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn admit_and_write(
    state: &AppState,
    auth: &AuthContext,
    decided: &Decided,
    request: &NormalizedRequest,
    profile: &TaskProfile,
    response: &NormalizedResponse,
    finish_reason: Option<&str>,
    served_model: &str,
    via_fallback: bool,
) {
    if decided.control.skip_store {
        return;
    }
    let Some(allowed) = decided.allowed.as_ref() else {
        return;
    };
    let view = ResponseView {
        content: &response.content,
        finish_reason,
        tool_calls: response.tool_calls.as_ref(),
    };
    if let Err(reject) = admission::admit(request, profile, &view, via_fallback) {
        state
            .metrics
            .record_cache_v2_admission_rejection(reject_label(reject));
        return;
    }

    let now = chrono::Utc::now().timestamp();
    let entry = CachedResponse {
        response: response.clone(),
        served_model: served_model.to_string(),
        stored_at: now,
        expires_at: Some(now + allowed.ttl.as_secs() as i64),
    };
    write_exact_tiers(state, auth, allowed, entry).await;

    // The semantic tier, only when the rules allowed it and the lookup already paid for
    // the embedding — never a second embedding call for one request.
    if let (Some(namespace), Some(embedding)) = (&allowed.namespace, &decided.embedding) {
        let entry = SemanticEntry {
            id: Uuid::new_v4(),
            response: response.clone(),
            served_model: served_model.to_string(),
            stored_at: now,
            requested_model: request.model.clone(),
            params_digest: crate::cache::semantic::params_digest(request),
            conversation: None,
            embedding_model: state.embedder.model_id().to_string(),
            namespace: namespace.clone(),
            question: allowed.question.clone(),
            // The entry's own life, so a later hit from a differently-classified question
            // in the same namespace cannot extend it (A-011).
            expires_at: now + allowed.ttl.as_secs() as i64,
        };
        if let Err(e) = state
            .semantic_store
            .upsert(auth.org_id, embedding.clone(), entry)
            .await
        {
            tracing::debug!(org_id = %auth.org_id, error = %e, "semantic cache store failed");
        }
    }
}

/// L1 and Redis synchronously, durable Postgres spawned (A-023).
async fn write_exact_tiers(
    state: &AppState,
    auth: &AuthContext,
    allowed: &Allowed,
    entry: CachedResponse,
) {
    if auth.zero_retention {
        return;
    }
    state
        .l1_cache
        .put_entry(&allowed.exact, auth.org_id, entry.clone());
    let redis = ExactCache::new(state.store.as_ref(), state.config.cache_ttl);
    let _ = redis
        .put_entry_by_fingerprint(&allowed.exact, auth.org_id, &entry)
        .await;

    if state.config.effective_plan(&auth.plan) == "free" {
        return;
    }
    let Some(pool) = state.db.clone() else {
        return;
    };
    // Spawned, not awaited: a durable write must never be in a customer's latency path,
    // and losing one costs at most one later provider call.
    let config = state.config.clone();
    let fingerprint = allowed.exact.as_str().to_string();
    let org_id = auth.org_id;
    // The row's lifetime is the *answer's* remaining life, not the asking request's TTL.
    // On a semantic hit the back-fill writes the stored entry (its own, shorter absolute
    // `expires_at`) under the asker's key, so a 1-day FactualQa answer matched by a 7-day
    // Coding question used to sit encrypted in `cache_entries` for seven days. Reads were
    // always correct — `is_past_absolute_expiry` refuses it — so this is retention, which
    // is what a DSAR or a retention question is answered against (track R review
    // round 3).
    let ttl_days = ttl_days_of(&entry, allowed.ttl);
    tokio::spawn(async move {
        let durable = DurableCache::new(&pool, config.master_keys(), config.durable_cache_ttl_days);
        if let Err(e) = durable
            .store_entry(&fingerprint, org_id, false, &entry, ttl_days)
            .await
        {
            tracing::debug!(%org_id, error = %e, "durable cache store failed");
        }
    });
}

/// The durable row's lifetime for `entry`: whatever is left of its own absolute expiry
/// when it carries one (a back-filled semantic answer), and otherwise the decided TTL
/// (`admit_and_write`, where `expires_at == now + ttl` anyway).
fn ttl_days_of(entry: &CachedResponse, ttl: Duration) -> i64 {
    match entry.expires_at {
        Some(expires_at) => {
            let left = expires_at.saturating_sub(chrono::Utc::now().timestamp());
            ttl_days_for(Duration::from_secs(left.max(0) as u64))
        }
        None => ttl_days_for(ttl),
    }
}

/// The decided TTL as whole days, at least one: the durable row's own lifetime, so the
/// sliding `expires_at` of an upsert can never outlive the answer.
fn ttl_days_for(ttl: Duration) -> i64 {
    let days = (ttl.as_secs() as i64 + 86_399) / 86_400;
    days.max(1)
}

/// The `skip_<reason>` label for the lookups metric.
fn skip_label(reason: rules::NoCache) -> &'static str {
    match reason {
        rules::NoCache::ZeroRetention => "skip_zero_retention",
        rules::NoCache::NonDeterministic => "skip_non_deterministic",
        rules::NoCache::Creative => "skip_creative",
        rules::NoCache::TimeSensitive => "skip_time_sensitive",
        rules::NoCache::PersonalWithoutUser => "skip_personal_without_user",
        rules::NoCache::EpochUnavailable => "skip_epoch_unavailable",
    }
}

fn mismatch_label(mismatch: guard::Mismatch) -> &'static str {
    match mismatch {
        guard::Mismatch::Numbers => "numbers",
        guard::Mismatch::Negation => "negation",
        guard::Mismatch::Opposites => "opposites",
        guard::Mismatch::Entities => "entities",
        guard::Mismatch::Substitution => "substitution",
    }
}

fn reject_label(reject: admission::Reject) -> &'static str {
    match reject {
        admission::Reject::Unfinished => "unfinished",
        admission::Reject::Failed => "failed",
        admission::Reject::Fallback => "fallback",
    }
}

/// The expiry a semantic hit is judged by, and back-filled into the exact tiers with: the
/// stored entry's **own** life, capped by the asking request's TTL.
///
/// Never the asker's TTL alone. Two questions can share a `context_key` namespace and
/// still classify as different tasks — "How do I reset my password?" is FactualQa and
/// lives a day, "Write the curl command to reset my password" is Coding and lives a week.
/// Judging the stored answer by the asker's TTL let the day-old answer pass a seven-day
/// freshness check and then wrote that longer expiry into the exact tiers, re-extended by
/// every hit up to `rules::MAX_AGE`. That is the sliding life A-011 is about, and the
/// brief forbids it: the TTL comes from `decide()` and is never extended on a hit.
///
/// `entry_expires_at == 0` means an entry written before the field existed; it falls back
/// to the previous behaviour rather than being treated as expired at the epoch.
fn hit_expires_at(entry_stored_at: i64, entry_expires_at: i64, asker_ttl: Duration) -> i64 {
    let by_asker = entry_stored_at + asker_ttl.as_secs() as i64;
    if entry_expires_at > 0 {
        entry_expires_at.min(by_asker)
    } else {
        by_asker
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderMap;

    #[test]
    fn the_control_headers_say_what_they_mean() {
        let control = |name: &'static str, value: &'static str| {
            let mut headers = HeaderMap::new();
            headers.insert(name, value.parse().unwrap());
            CacheControl::from_headers(&headers)
        };
        assert!(!CacheControl::from_headers(&HeaderMap::new()).skip_lookup);
        let no_cache = control("cache-control", "no-cache");
        assert!(no_cache.skip_lookup && !no_cache.skip_store && !no_cache.is_bypass());
        let no_store = control("cache-control", "no-store");
        assert!(no_store.skip_lookup && no_store.skip_store && no_store.is_bypass());
        // Directive lists and case are both the caller's choice, not ours.
        let listed = control("cache-control", "max-age=0, No-Store");
        assert!(listed.is_bypass());
        assert!(control("x-aegis-cache", "bypass").is_bypass());
        assert!(control("x-aegis-cache", " BYPASS ").is_bypass());
        // An unrecognised directive leaves the cache alone rather than guessing.
        assert_eq!(
            control("cache-control", "max-age=60"),
            CacheControl::default()
        );
        assert_eq!(control("x-aegis-cache", "exact"), CacheControl::default());
    }

    #[test]
    fn a_purge_that_failed_says_which_tiers_and_whether_anything_moved() {
        // Track R review round 3: every tier failure was logged and the handler answered
        // 200 with a `cache.purged` audit row regardless, so an owner purging after a
        // privacy complaint while Redis was down got a success and every other replica
        // kept serving the purged answers.
        let complete = Purged::default();
        assert!(complete.failed_tiers.is_empty() && !complete.nothing_invalidated());

        // The epoch moved but a tier's content survived: unaddressable, still stored.
        let partial = Purged {
            epoch: 4,
            failed_tiers: vec!["semantic"],
            ..Purged::default()
        };
        assert!(!partial.nothing_invalidated());

        // The epoch did not move, so no other replica learned of the purge at all.
        let nothing = Purged {
            failed_tiers: vec!["epoch", "redis"],
            ..Purged::default()
        };
        assert!(nothing.nothing_invalidated());

        // And the failure reaches the response body and the audit payload.
        let body = serde_json::to_value(&nothing).expect("serializes");
        assert_eq!(body["failed_tiers"], serde_json::json!(["epoch", "redis"]));
        // Absent, not an empty list, on the overwhelmingly common success.
        assert!(serde_json::to_value(&complete)
            .unwrap()
            .get("failed_tiers")
            .is_none());
    }

    #[test]
    fn a_semantic_hit_never_extends_the_stored_answers_own_life() {
        // Track R review round 3, the A-011 class. The numbers are the review's scenario:
        // a FactualQa answer stored with a 1-day life, matched three days later by a
        // Coding question in the same namespace whose own TTL is 7 days.
        let day = 86_400i64;
        let stored_at = 1_000_000i64;
        let one_day = stored_at + day;
        let seven_days = Duration::from_secs(7 * 86_400);

        // The stored entry's own expiry wins: still one day, not seven.
        assert_eq!(hit_expires_at(stored_at, one_day, seven_days), one_day);
        // ... so three days later it is expired, and the candidate is skipped.
        assert!(hit_expires_at(stored_at, one_day, seven_days) < stored_at + 3 * day);

        // And the reverse: a long-lived answer is not served past a short-lived asker's
        // TTL either, so the cap holds in both directions.
        let week_old_entry = stored_at + 7 * day;
        assert_eq!(
            hit_expires_at(stored_at, week_old_entry, Duration::from_secs(86_400)),
            one_day
        );

        // A legacy entry with no expiry of its own behaves exactly as before.
        assert_eq!(
            hit_expires_at(stored_at, 0, seven_days),
            stored_at + 7 * day
        );
    }

    #[test]
    fn a_decided_ttl_becomes_at_least_one_whole_durable_day() {
        assert_eq!(ttl_days_for(Duration::from_secs(3600)), 1);
        assert_eq!(ttl_days_for(Duration::from_secs(86_400)), 1);
        assert_eq!(ttl_days_for(Duration::from_secs(86_401)), 2);
        assert_eq!(ttl_days_for(Duration::from_secs(7 * 86_400)), 7);
    }

    #[test]
    fn a_back_filled_answer_keeps_its_own_remaining_life_in_the_durable_tier() {
        // Track R review round 3: the back-fill on a semantic hit wrote the *asker's* TTL,
        // so a 1-day answer matched by a 7-day question was retained for seven days.
        let now = chrono::Utc::now().timestamp();
        let seven_days = Duration::from_secs(7 * 86_400);
        let one_day_left = CachedResponse {
            response: crate::types::NormalizedResponse {
                id: "r".into(),
                model: "openai/gpt-4o-mini".into(),
                content: "an answer".into(),
                finish_reason: Some("stop".into()),
                tool_calls: None,
                usage: crate::types::TokenUsage::default(),
                raw: None,
            },
            served_model: "m".into(),
            stored_at: now,
            expires_at: Some(now + 86_400),
        };
        assert_eq!(ttl_days_of(&one_day_left, seven_days), 1);

        // An entry with no absolute expiry of its own still uses the decided TTL, which is
        // what `admit_and_write` passes (there the two agree by construction).
        let no_expiry = CachedResponse {
            expires_at: None,
            ..one_day_left.clone()
        };
        assert_eq!(ttl_days_of(&no_expiry, seven_days), 7);

        // An answer already past its expiry is floored at one day, never zero or negative.
        let expired = CachedResponse {
            expires_at: Some(now - 10),
            ..one_day_left
        };
        assert_eq!(ttl_days_of(&expired, seven_days), 1);
    }
}
