//! Budget enforcement — pipeline stage [3].
//!
//! Rejects with **402 Payment Required** when a hard limit is exceeded. Budget: 0.1ms, so
//! this is counter operations only — the authoritative figures are rebuilt from
//! `usage_records` by the reconciliation worker.
//!
//! # Reserve, then true up
//!
//! A budget check that only *reads* a counter is not enforcement. The cost of a request is
//! not known until after the provider answers, so a read-compare-then-charge-later design
//! leaves a window in which every concurrent request sees the same pre-request spend and
//! every one of them is admitted. That was measured, not theorised: 20 simultaneous
//! requests against a $1.00 hard limit with $0.05 of headroom admitted 2-5 of them, 8 runs
//! out of 8 (enterprise readiness audit, 2026-08-25).
//!
//! So the check does not read. It **reserves**:
//!
//! 1. [`check_and_reserve`] atomically adds a *projected* cost to every applicable spend
//!    counter and inspects the value that increment returned. One round trip, one atomic
//!    operation per scope — the same primitive the rate limiter's proven-atomic Lua script
//!    relies on.
//! 2. If any scope would breach its limit, every increment already applied is rolled back
//!    and the request is refused. A refused request leaves the counters exactly as it
//!    found them.
//! 3. When the request finishes, [`Reservation::commit`] hands the held projection to
//!    [`crate::metering::usage::emit`], which applies the *difference* between the real
//!    cost and the projection so the counter ends up holding the true figure. Exactly one
//!    of the two moves the counter — see [`Reservation::commit`] for why that matters.
//!
//! The reservation is therefore live for exactly the duration of the request, which is the
//! window a competing request needs to see it in.
//!
//! # Hard limits block; soft limits alert
//!
//! `budgets.hard_limit` is honoured rather than ignored. A hard limit refuses a request
//! that *would* take the org past the line — that is what "hard" has to mean, or the
//! number is advisory. A soft limit never blocks; it exists to fire the threshold alerts
//! in [`crate::workers::budget_alerts`].
//!
//! # Fail open, deliberately
//!
//! If the store is unreachable, a counter reads as zero and the request proceeds. That is
//! a considered trade: during an outage of *our* infrastructure we would rather serve
//! traffic we reconcile afterwards than reject paying customers. The exposure is bounded
//! by outage duration, and the reconciliation worker rebuilds the counters from
//! `usage_records` afterwards — which is also what recovers a reservation orphaned by a
//! process that died mid-request.
//!
//! The free tier's *request* allowance is enforced the same way, which is the one place
//! where failing open costs us real money — so free-tier overage is capped by the pooled
//! provider keys themselves as a second line of defence.

use crate::config::Config;
use crate::error::{AegisError, Result};
use crate::metering::usage;
use crate::middleware::auth::AuthContext;
use crate::money::MicroCents;
use crate::store::KvStore;
use crate::types::NormalizedRequest;
use chrono::Utc;
use uuid::Uuid;

/// A spend limit that applies to one region only (`P7.2`).
///
/// Separate from the organisation budget because they answer different questions. The org
/// budget bounds the total bill. This bounds how much of that total any single region may
/// consume, which is what a multinational on one contract actually needs: "the EU burned
/// the whole month by the 9th" is a real operational failure the org-level number cannot
/// express.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegionBudget<'a> {
    pub region: &'a str,
    pub limit_mc: i64,
}

/// The outcome of a budget check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetDecision {
    pub allowed: bool,
    pub spend: MicroCents,
    pub limit: Option<MicroCents>,
    pub scope: &'static str,
}

impl BudgetDecision {
    /// Convert a rejection into the 402 the client receives.
    pub fn into_error(self) -> AegisError {
        AegisError::BudgetExceeded {
            spend_micro_cents: self.spend.as_i64(),
            limit_micro_cents: self.limit.unwrap_or(MicroCents::ZERO).as_i64(),
            also_exceeded: Vec::new(),
        }
    }

    /// Proportion of the budget consumed, for the dashboard and alert thresholds.
    pub fn utilization_percent(&self) -> f64 {
        match self.limit {
            Some(limit) if limit.as_i64() > 0 => {
                (self.spend.as_i64() as f64 / limit.as_i64() as f64) * 100.0
            }
            _ => 0.0,
        }
    }
}

/// One budget counter this request touches, and the ceiling that applies to it.
///
/// `limit` is `None` when the counter is tracked but unconstrained. Those still take part
/// in a reservation: [`crate::metering::usage::emit`] subtracts the reserved amount from
/// every counter it bumps, so a counter that skipped the reservation would end the request
/// under-counted by exactly the projection.
#[derive(Debug, Clone)]
struct Scope {
    name: &'static str,
    key: String,
    limit: Option<i64>,
    /// Soft limits never refuse a request — they exist to fire threshold alerts.
    hard: bool,
    /// A token ceiling on the same scope, reserved and checked in the same pass as the
    /// money limit above. `None` when this scope has no token budget configured — the
    /// common case today, for every organisation that has never set one — in which case
    /// this scope's token counter is never touched at all: no extra Redis round trip, no
    /// behaviour change from before token budgets existed.
    token_key: Option<String>,
    token_limit: Option<i64>,
}

/// Every budget applying to one organisation, resolved from the database once and cached.
///
/// Before this existed, `budgets` rows were writable through the management API, listed on
/// the dashboard, and **never consulted by the request path** — every call site passed
/// `None` for the org, team, and region limits, so the only ceiling with any effect was
/// the one stored directly on the API key. Found in the enterprise readiness audit.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BudgetLimits {
    /// Organisation-wide monthly ceiling.
    pub org: Option<Limit>,
    /// Ceiling for the calling key's team.
    pub team: Option<Limit>,
    /// Ceiling for the calling key itself, from the `budgets` table.
    ///
    /// Separate from [`AuthContext::monthly_budget_mc`], which is the limit stored on the
    /// `api_keys` row. Both are enforced; the tighter one wins naturally, because whichever
    /// is breached first refuses the request.
    pub key: Option<Limit>,
    /// Ceiling for the region serving this request.
    pub region: Option<Limit>,
    /// Ceiling for the person the calling key is assigned to — "how much may this employee
    /// spend across every key issued to them," distinct from `key`, which caps one key.
    /// `None` when the key has no assignee: a shared project key has no person to cap.
    pub user: Option<Limit>,
    /// Ceiling for this person *within this project* — a `budgets` row with both team_id
    /// and user_id set (ADR-013). Sits between the key and team scopes because it is the
    /// intersection of the team and user scopes: the most specific limit an operator can
    /// aim at one caller.
    pub membership: Option<Limit>,
    /// Token ceiling on the organisation, independent of the money ceiling above. A request
    /// that is well under budget in dollars (a promotional rate, a very cheap model) can
    /// still be unbounded in tokens without one.
    pub org_tokens: Option<i64>,
    /// Token ceiling on the calling key's team.
    pub team_tokens: Option<i64>,
    /// Token ceiling on the person the calling key is assigned to.
    pub user_tokens: Option<i64>,
    /// Token ceiling on this person's allocation within this project. See [`Self::membership`].
    pub membership_tokens: Option<i64>,
}

/// A ceiling and whether breaching it refuses the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Limit {
    pub limit_mc: i64,
    pub hard: bool,
}

impl Limit {
    pub fn hard(limit_mc: i64) -> Limit {
        Limit {
            limit_mc,
            hard: true,
        }
    }
}

impl BudgetLimits {
    /// Whether any ceiling at all applies. Lets the caller skip work entirely.
    pub fn is_empty(&self) -> bool {
        self.org.is_none()
            && self.team.is_none()
            && self.key.is_none()
            && self.region.is_none()
            && self.user.is_none()
            && self.membership.is_none()
            && self.org_tokens.is_none()
            && self.team_tokens.is_none()
            && self.user_tokens.is_none()
            && self.membership_tokens.is_none()
    }

    /// Fold `budgets` rows into the scopes this request could breach.
    ///
    /// Only monthly budgets are honoured, because the counters they are checked against are
    /// monthly — enforcing a `daily` row against a month-to-date counter would refuse
    /// traffic for the rest of the month the moment one day went heavy. The management API
    /// refuses to create one; this is the second line of defence for rows that predate it.
    ///
    /// Rows scoped to a team, key, user, or region other than this request's are skipped
    /// rather than applied — the most common way a budget system goes wrong is capping the
    /// wrong caller. `user_id` is `None` for an unassigned (shared/project) key, which
    /// correctly matches no user-scoped row: a shared key has no person to cap.
    pub fn from_rows(
        rows: &[crate::db::repo::Budget],
        team_id: Option<Uuid>,
        api_key_id: Option<Uuid>,
        user_id: Option<Uuid>,
        region: Option<&str>,
    ) -> BudgetLimits {
        let mut limits = BudgetLimits::default();
        for row in rows
            .iter()
            .filter(|r| r.period.eq_ignore_ascii_case("monthly"))
        {
            let limit = Limit {
                limit_mc: row.limit_mc,
                hard: row.hard_limit,
            };
            match (
                row.team_id,
                row.api_key_id,
                row.user_id,
                row.region.as_deref(),
            ) {
                (None, None, None, None) => {
                    limits.org = Some(tighter(limits.org, limit));
                    if let Some(t) = row.limit_tokens {
                        limits.org_tokens = Some(limits.org_tokens.map_or(t, |x| x.min(t)));
                    }
                }
                // This caller's allocation inside this project (ADR-013). The arms are
                // mutually exclusive patterns, but the guards below are load-bearing:
                // a membership row must not fall through to the team arm (which would
                // cap the whole project with one member's allocation) or the user arm
                // (which would cap that person org-wide) — hence those arms now pattern
                // the columns they require to be NULL rather than wildcarding them.
                (Some(t), None, Some(u), None) if Some(t) == team_id && Some(u) == user_id => {
                    limits.membership = Some(tighter(limits.membership, limit));
                    if let Some(tok) = row.limit_tokens {
                        limits.membership_tokens =
                            Some(limits.membership_tokens.map_or(tok, |x| x.min(tok)));
                    }
                }
                (Some(t), None, None, None) if Some(t) == team_id => {
                    limits.team = Some(tighter(limits.team, limit));
                    if let Some(tok) = row.limit_tokens {
                        limits.team_tokens = Some(limits.team_tokens.map_or(tok, |x| x.min(tok)));
                    }
                }
                (_, Some(k), None, _) if Some(k) == api_key_id => {
                    limits.key = Some(tighter(limits.key, limit))
                }
                (None, None, Some(u), None) if Some(u) == user_id => {
                    limits.user = Some(tighter(limits.user, limit));
                    if let Some(tok) = row.limit_tokens {
                        limits.user_tokens = Some(limits.user_tokens.map_or(tok, |x| x.min(tok)));
                    }
                }
                (_, _, _, Some(r))
                    if region.is_some_and(|serving| serving.eq_ignore_ascii_case(r)) =>
                {
                    limits.region = Some(tighter(limits.region, limit))
                }
                // Scoped to a different team, key, user, or region than this caller's. Not ours.
                _ => {}
            }
        }
        limits
    }
}

/// How long a resolved budget set is cached before the database is consulted again.
///
/// Sixty seconds, matching the API-key cache: long enough to keep PostgreSQL off a hot
/// path budgeted at 0.1ms, short enough that raising a limit for a blocked customer takes
/// effect while the operator is still on the call.
const LIMITS_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

/// Load every budget applying to this request, cached.
///
/// Returns an empty set — meaning "no ceiling" — when there is no database, when the query
/// fails, or when the organisation has configured nothing. Failing open here is the same
/// trade the rest of this module makes: an unavailable budget table must not stop a paying
/// customer's traffic.
pub async fn load_limits(
    store: &dyn KvStore,
    db: Option<&sqlx::PgPool>,
    auth: &AuthContext,
    region: Option<&str>,
) -> BudgetLimits {
    // Cached per key and region, not per org: two keys in the same org can sit in
    // different teams and therefore resolve to different ceilings. User is included too,
    // even though it is a function of the key, because it is cheap to include and makes the
    // cache key self-describing rather than relying on the key->user mapping never changing
    // within the TTL.
    let cache_key = format!(
        "aegis:budget_limits:{}:{}:{}:{}",
        auth.org_id,
        auth.api_key_id.map(|id| id.to_string()).unwrap_or_default(),
        auth.user_id.map(|id| id.to_string()).unwrap_or_default(),
        region.unwrap_or("-")
    );

    if let Ok(Some(raw)) = store.get(&cache_key).await {
        if let Ok(limits) = serde_json::from_str::<BudgetLimits>(&raw) {
            return limits;
        }
    }

    let Some(pool) = db else {
        return BudgetLimits::default();
    };
    let Ok(rows) = crate::db::repo::list_budgets(pool, auth.org_id).await else {
        tracing::warn!(
            org_id = %auth.org_id,
            "could not load budgets; proceeding without a ceiling for this request"
        );
        return BudgetLimits::default();
    };

    let limits =
        BudgetLimits::from_rows(&rows, auth.team_id, auth.api_key_id, auth.user_id, region);
    if let Ok(encoded) = serde_json::to_string(&limits) {
        let _ = store.set_ex(&cache_key, &encoded, LIMITS_CACHE_TTL).await;
    }
    limits
}

/// Drop every cached budget set for an organisation.
///
/// Called when a budget is created or deleted, so a change takes effect on the next
/// request rather than up to [`LIMITS_CACHE_TTL`] later. Without this, raising a limit for
/// a customer who is currently blocked appears not to work.
pub async fn invalidate_limits(store: &dyn KvStore, org_id: Uuid) {
    let _ = store
        .del_prefix(&format!("aegis:budget_limits:{org_id}:"))
        .await;
}

/// The lower of two ceilings, preferring the stricter enforcement mode on a tie.
fn tighter(existing: Option<Limit>, candidate: Limit) -> Limit {
    match existing {
        Some(current) if current.limit_mc < candidate.limit_mc => current,
        Some(current) if current.limit_mc == candidate.limit_mc => Limit {
            limit_mc: current.limit_mc,
            hard: current.hard || candidate.hard,
        },
        _ => candidate,
    }
}

/// Spend held against every applicable counter for the lifetime of one request.
///
/// Created by [`check_and_reserve`], consumed by [`Reservation::settle`] (the request ran)
/// or [`Reservation::release`] (it did not).
///
/// Dropping one without doing either **leaks the hold** (audit A-034). [`Drop`] can do no
/// async work and this struct carries no store handle, so it logs and nothing is returned.
/// Do not rely on reconciliation to clean up after it: that job's own rule is that counters
/// are "never fixed to match" (`workers::reconciliation`), and the one repair it does make
/// is narrow — the **organisation money counter only**, not the team/key/user money keys
/// nor any of `token_keys` that the same reservation holds, and only once the same drift
/// has been seen on two consecutive runs 24 h apart. So a leaked hold over-blocks the
/// customer's non-organisation scopes indefinitely, and its organisation scope for 24-48 h.
/// Settle or release on every path, including the error ones.
#[derive(Debug)]
#[must_use = "a reservation must be settled or released, or it holds budget until reconciliation"]
pub struct Reservation {
    keys: Vec<String>,
    amount_mc: i64,
    /// Token counters held alongside the money ones, and the projection held against them.
    /// Empty/zero on every request that touches no token-limited scope — which is every
    /// request today, until a customer configures one — so this adds no behaviour and no
    /// extra Redis round trips in the common case.
    token_keys: Vec<String>,
    reserved_tokens: i64,
    resolved: bool,
}

impl Reservation {
    /// The projected amount currently held.
    pub fn amount_mc(&self) -> i64 {
        self.amount_mc
    }

    /// The projected token count currently held.
    pub fn reserved_tokens(&self) -> i64 {
        self.reserved_tokens
    }

    /// Hand the held projection over to [`crate::metering::usage::emit`], which applies
    /// the correction to the real cost.
    ///
    /// Returns the amount to put on [`crate::metering::usage::UsageEvent::reserved_mc`].
    ///
    /// # Why this does no I/O
    ///
    /// The obvious design has `settle` apply `actual - projected` itself. That is wrong,
    /// and wrong in a way that is easy to miss and expensive to ship: `emit` *also*
    /// applies `actual - reserved` to the very same counters, so both running leaves each
    /// counter one full correction too high — every customer's metered spend inflated by
    /// the difference between estimate and reality, on every request. Caught by
    /// `emit_does_not_double_count_a_reserved_request`, which is the reason it exists.
    ///
    /// So exactly one place moves the counter after a reservation, and it is `emit` —
    /// which already owns the org, team, key, and region counters and knows the real cost.
    /// This method exists to make the handover explicit and to mark the reservation
    /// resolved so [`Drop`] does not report it as leaked.
    ///
    /// If `emit` then fails, the projection stays held rather than being released. That is
    /// the safe direction: the request *was* served and *is* billable, so holding budget
    /// against it is closer to the truth than giving it back. The loss is logged, counted
    /// by `aegis_usage_events_lost_total`, and repaired by the reconciliation worker.
    #[must_use = "the returned amount must be put on UsageEvent::reserved_mc, or emit will \
                  double-count this request"]
    pub fn commit(mut self) -> i64 {
        self.resolved = true;
        self.amount_mc
    }

    /// Give the projection back untouched, for a request that never reached a provider.
    pub async fn release(mut self, store: &dyn KvStore) {
        self.resolved = true;
        if self.amount_mc != 0 {
            for key in &self.keys {
                let _ = store.incr_by(key, -self.amount_mc, Some(COUNTER_TTL)).await;
            }
        }
        if self.reserved_tokens != 0 {
            for key in &self.token_keys {
                let _ = store
                    .incr_by(key, -self.reserved_tokens, Some(COUNTER_TTL))
                    .await;
            }
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if !self.resolved && (self.amount_mc != 0 || self.reserved_tokens != 0) {
            // Cannot do async work here, and this struct holds no store handle, so this
            // is a report and nothing more. It does NOT self-correct: see the struct's own
            // documentation for what reconciliation actually repairs (the organisation
            // money counter, confirmed twice, 24 h apart) and what it leaves held (audit
            // A-034, still open).
            tracing::warn!(
                amount_mc = self.amount_mc,
                reserved_tokens = self.reserved_tokens,
                scopes = self.keys.len(),
                "budget reservation dropped without settle or release; the counter holds \
                 this amount until reconciliation rebuilds it from usage_records"
            );
        }
    }
}

/// Either a granted reservation or the decision that refused it.
#[derive(Debug)]
pub enum BudgetOutcome {
    /// The request may proceed; the projection is held until settled.
    Allowed(Reservation),
    /// The request is refused. Nothing was left held.
    ///
    /// Every scope this request breached in the same atomic pass, innermost/most-specific
    /// first — never empty. Before this carried more than one, a request that breached two
    /// scopes at once (a person's token budget and the organisation's money budget, say)
    /// only ever learned about whichever one the loop happened to reach first; raising that
    /// one and retrying just surfaced the second breach as a brand new 402.
    Denied(Vec<BudgetDecision>),
}

/// Render every scope a refused request breached into the 402 the client receives — the
/// most specific scope (`scopes()` orders innermost first) as the primary figure, every
/// other breach alongside it in `also_exceeded` rather than silently dropped.
pub fn denial_to_error(breaches: &[BudgetDecision]) -> AegisError {
    let Some((primary, rest)) = breaches.split_first() else {
        // Defensive only: `check_and_reserve` never returns `Denied` with an empty list.
        return AegisError::BudgetExceeded {
            spend_micro_cents: 0,
            limit_micro_cents: 0,
            also_exceeded: Vec::new(),
        };
    };
    AegisError::BudgetExceeded {
        spend_micro_cents: primary.spend.as_i64(),
        limit_micro_cents: primary.limit.unwrap_or(MicroCents::ZERO).as_i64(),
        also_exceeded: rest
            .iter()
            .map(|b| crate::error::BudgetBreach {
                scope: b.scope.to_string(),
                spend_micro_cents: b.spend.as_i64(),
                limit_micro_cents: b.limit.unwrap_or(MicroCents::ZERO).as_i64(),
            })
            .collect(),
    }
}

/// Read-only budget check. Reports where an organisation stands without reserving.
///
/// This is what the dashboard and a pre-flight estimate want. **It is not enforcement** —
/// a request path that uses it admits concurrent requests past the limit, which is exactly
/// the bug that motivated [`check_and_reserve`]. The request path must use that instead.
pub async fn check(
    store: &dyn KvStore,
    auth: &AuthContext,
    org_budget_mc: Option<i64>,
    team_budget_mc: Option<i64>,
    region_budget: Option<RegionBudget<'_>>,
) -> Result<BudgetDecision> {
    let limits = BudgetLimits {
        org: org_budget_mc.map(Limit::hard),
        team: team_budget_mc.map(Limit::hard),
        key: None,
        region: region_budget.map(|r| Limit::hard(r.limit_mc)),
        ..BudgetLimits::default()
    };
    let region_name = region_budget.map(|r| r.region);

    for scope in scopes(auth, &limits, region_name) {
        let Some(limit) = scope.limit else { continue };
        let spend = read_counter(store, &scope.key).await;
        if spend >= limit {
            return Ok(BudgetDecision {
                allowed: false,
                spend: MicroCents(spend),
                limit: Some(MicroCents(limit)),
                scope: scope.name,
            });
        }
    }

    let org_spend = usage::current_spend(store, auth.org_id).await;
    Ok(BudgetDecision {
        allowed: true,
        spend: org_spend,
        limit: org_budget_mc.map(MicroCents),
        scope: "organization",
    })
}

/// Atomically reserve `projected_mc` against every budget this request touches.
///
/// The increment *is* the check: `incr_by` returns the post-increment total, so a scope's
/// ceiling is evaluated against a figure that already includes this request and every other
/// request currently in flight. Two callers racing at the same headroom get two different
/// totals back, and at most one of them fits.
///
/// On refusal, every increment already applied is rolled back before returning, so a
/// rejected request leaves the counters exactly as it found them.
pub async fn check_and_reserve(
    store: &dyn KvStore,
    auth: &AuthContext,
    limits: &BudgetLimits,
    region: Option<&str>,
    projected_mc: i64,
    projected_tokens: i64,
) -> Result<BudgetOutcome> {
    let projected_mc = projected_mc.max(0);
    let projected_tokens = projected_tokens.max(0);
    let scopes = scopes(auth, limits, region);

    let mut held: Vec<String> = Vec::with_capacity(scopes.len());
    let mut held_tokens: Vec<String> = Vec::new();
    let mut breaches: Vec<BudgetDecision> = Vec::new();

    // Deliberately does not stop at the first breach: a request over budget on two scopes
    // at once (a person's token ceiling *and* the organisation's money ceiling, say) must
    // be told about both in this one response, not just whichever scope happened to be
    // checked first — see `BudgetOutcome::Denied`. Every scope is still reserved into
    // (never merely read) even after a breach is already known, because that is the only
    // way to learn whether a *later* scope is also over without reintroducing the
    // read-then-act race this whole module exists to close.
    for scope in &scopes {
        // Fail open on a store error: an unreachable counter must not reject a paying
        // customer. The scope is skipped rather than reserved, so nothing is left held.
        let Ok(total) = store
            .incr_by(&scope.key, projected_mc, Some(COUNTER_TTL))
            .await
        else {
            continue;
        };
        held.push(scope.key.clone());

        if let Some(limit) = scope.limit {
            // Two ways to be over. `total > limit` catches the request that would cross
            // the line — the case a hard limit exists to prevent. `committed >= limit`
            // catches an organisation already at or past it, including when the projection
            // is zero because the model has no price.
            let committed = total - projected_mc;
            if scope.hard && (total > limit || committed >= limit) {
                breaches.push(BudgetDecision {
                    allowed: false,
                    spend: MicroCents(committed.max(0)),
                    limit: Some(MicroCents(limit)),
                    scope: scope.name,
                });
            }
        }

        // Token ceiling on the same scope, reserved atomically alongside the money one.
        // `None` — every scope, on every request, until a customer configures a token
        // budget — means this branch never runs and never touches Redis.
        if let Some(token_key) = &scope.token_key {
            let Ok(token_total) = store
                .incr_by(token_key, projected_tokens, Some(COUNTER_TTL))
                .await
            else {
                continue;
            };
            held_tokens.push(token_key.clone());

            if let Some(token_limit) = scope.token_limit {
                let committed_tokens = token_total - projected_tokens;
                if token_total > token_limit || committed_tokens >= token_limit {
                    // Token limits are always hard — there is no soft/alert-only mode for
                    // them yet, matching "when in doubt, be conservative."
                    breaches.push(BudgetDecision {
                        allowed: false,
                        spend: MicroCents(committed_tokens.max(0)),
                        limit: Some(MicroCents(token_limit)),
                        scope: scope.name,
                    });
                }
            }
        }
    }

    if !breaches.is_empty() {
        // Roll back everything, including every scope that tripped: a refused request must
        // not consume budget — money or tokens — it was never allowed to spend.
        if projected_mc != 0 {
            for key in &held {
                let _ = store.incr_by(key, -projected_mc, Some(COUNTER_TTL)).await;
            }
        }
        if projected_tokens != 0 {
            for key in &held_tokens {
                let _ = store
                    .incr_by(key, -projected_tokens, Some(COUNTER_TTL))
                    .await;
            }
        }
        return Ok(BudgetOutcome::Denied(breaches));
    }

    // `reserved_tokens` reflects what was actually held, not the raw projection: when no
    // scope in play has a token budget configured, `held_tokens` is empty and this must be
    // zero, or `emit`'s correction would compute `actual - projected` against a counter
    // that was never touched.
    let reserved_tokens = if held_tokens.is_empty() {
        0
    } else {
        projected_tokens
    };

    Ok(BudgetOutcome::Allowed(Reservation {
        keys: held,
        amount_mc: projected_mc,
        token_keys: held_tokens,
        reserved_tokens,
        resolved: false,
    }))
}

/// How much of the tightest hard ceiling is left, in micro-cents.
///
/// Fed to the router so an organisation approaching its cap is steered toward cheaper
/// capable models before the budget check starts refusing requests outright. `None` when no
/// hard limit applies, which is the common case and means routing behaves exactly as it did.
///
/// Reads counters rather than reserving: this runs *after* the reservation, so the figures
/// already include this request, and a second reservation would double-count it.
pub async fn headroom_mc(
    store: &dyn KvStore,
    auth: &AuthContext,
    limits: &BudgetLimits,
    region: Option<&str>,
) -> Option<i64> {
    let mut tightest: Option<i64> = None;
    for scope in scopes(auth, limits, region) {
        let (Some(limit), true) = (scope.limit, scope.hard) else {
            continue;
        };
        let spent = read_counter(store, &scope.key).await;
        let remaining = (limit - spent).max(0);
        tightest = Some(tightest.map_or(remaining, |current: i64| current.min(remaining)));
    }
    tightest
}

/// Every counter this request touches, innermost scope first.
///
/// Order matters for the error message: a rejection should name the most specific limit
/// that was actually hit, because that is the one the customer can act on.
fn scopes(auth: &AuthContext, limits: &BudgetLimits, region: Option<&str>) -> Vec<Scope> {
    let at = Utc::now();
    let mut scopes = Vec::with_capacity(6);

    if let Some(api_key_id) = auth.api_key_id {
        // The key can be capped in two places: on the `api_keys` row and by a `budgets`
        // row. Both point at the same counter, so take the tighter of the two.
        let from_key_row = auth.monthly_budget_mc.map(Limit::hard);
        let limit = match (from_key_row, limits.key) {
            (Some(a), Some(b)) => Some(tighter(Some(a), b)),
            (a, b) => a.or(b),
        };
        scopes.push(Scope {
            name: "key",
            key: usage::key_spend_key(api_key_id, at),
            limit: limit.map(|l| l.limit_mc),
            hard: limit.is_none_or(|l| l.hard),
            token_key: None,
            token_limit: None,
        });
    }

    // This person's allocation inside this project — the (team_id, user_id) budget rows
    // of ADR-013. Innermost after the key itself: the most specific limit an operator
    // can aim at a caller, so a rejection names it rather than the team or the person
    // org-wide. Requires both a project key and an assignee; a shared project key has
    // no person to allocate to.
    if let (Some(team_id), Some(user_id)) = (auth.team_id, auth.user_id) {
        scopes.push(Scope {
            name: "membership",
            key: usage::membership_spend_key(team_id, user_id, at),
            limit: limits.membership.map(|l| l.limit_mc),
            hard: limits.membership.is_none_or(|l| l.hard),
            token_key: limits
                .membership_tokens
                .map(|_| usage::membership_tokens_key(team_id, user_id, at)),
            token_limit: limits.membership_tokens,
        });
    }

    if let Some(team_id) = auth.team_id {
        scopes.push(Scope {
            name: "team",
            key: usage::team_spend_key(team_id, at),
            limit: limits.team.map(|l| l.limit_mc),
            hard: limits.team.is_none_or(|l| l.hard),
            token_key: limits
                .team_tokens
                .map(|_| usage::team_tokens_key(team_id, at)),
            token_limit: limits.team_tokens,
        });
    }

    // The person this key is assigned to, if any — "how much may this employee spend,"
    // summed across every key issued to them. A shared/project key has no assignee and
    // contributes no scope here at all, same as a key with no team.
    if let Some(user_id) = auth.user_id {
        scopes.push(Scope {
            name: "user",
            key: usage::user_spend_key(user_id, at),
            limit: limits.user.map(|l| l.limit_mc),
            hard: limits.user.is_none_or(|l| l.hard),
            token_key: limits
                .user_tokens
                .map(|_| usage::user_tokens_key(user_id, at)),
            token_limit: limits.user_tokens,
        });
    }

    // Regional limit. An organisation running in several regions has one spend figure but
    // several exposures: the org budget stops the total and does nothing to stop one
    // region consuming the whole allowance before the others wake up.
    if let Some(region) = region {
        scopes.push(Scope {
            name: "region",
            key: usage::org_region_spend_key(auth.org_id, region, at),
            limit: limits.region.map(|l| l.limit_mc),
            hard: limits.region.is_none_or(|l| l.hard),
            token_key: None,
            token_limit: None,
        });
    }

    scopes.push(Scope {
        name: "organization",
        key: usage::org_spend_key(auth.org_id, at),
        limit: limits.org.map(|l| l.limit_mc),
        hard: limits.org.is_none_or(|l| l.hard),
        token_key: limits
            .org_tokens
            .map(|_| usage::org_tokens_key(auth.org_id, at)),
        token_limit: limits.org_tokens,
    });

    scopes
}

/// Read one counter, treating an unreadable one as zero. See "fail open" above.
async fn read_counter(store: &dyn KvStore, key: &str) -> i64 {
    store
        .get(key)
        .await
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0)
}

/// TTL applied to a counter created by a reservation.
///
/// Matches [`crate::metering::usage`]'s own counter TTL so a counter first touched by a
/// reservation expires on the same schedule as one first touched by an emit.
const COUNTER_TTL: std::time::Duration = std::time::Duration::from_secs(45 * 24 * 3_600);

/// Check the free tier's monthly request allowance (`config.free_tier_monthly_requests`).
///
/// Free-tier traffic runs on our own pooled provider keys, so this is the only limit that
/// directly protects our margin rather than a customer's. Whether an org is on the free
/// tier is its effective plan (`Config::effective_plan`), like every other plan limit: an
/// org a plan floor raises above free is not held to free's allowance (audit A-006).
pub async fn check_free_tier_allowance(
    store: &dyn KvStore,
    auth: &AuthContext,
    config: &Config,
) -> Result<bool> {
    if config.effective_plan(&auth.plan) != "free" {
        return Ok(true);
    }
    Ok(usage::current_requests(store, auth.org_id).await < config.free_tier_monthly_requests)
}

/// Project what this request will cost, before it runs.
///
/// Input tokens are known; output tokens are not, so this assumes an output roughly a
/// third the size of the input — the ratio typical of chat traffic. It is an estimate used
/// only to decide whether a request would clearly breach a budget, never for billing.
pub fn project_cost(
    request: &NormalizedRequest,
    pricing: &crate::metering::pricing::PricingTable,
) -> MicroCents {
    let (input_tokens, projected_output) = projected_token_counts(request);
    if let Some(cost) = pricing.cost(&request.model, input_tokens, projected_output) {
        return cost;
    }
    // A virtual name (`auto`, `balanced`, `quality`, `economy`, `speed`, `cheap`) has no
    // price row of its own, so `cost` returned `None` and this reserved $0: a hard *money*
    // budget never held an `auto` request, and concurrent ones were every one admitted
    // past the limit, bounded only by concurrency (audit A-019). Exactly the defect
    // `a_dated_snapshot_projects_at_its_models_price_as_it_is_billed` fixed for dated
    // snapshots, one model-name shape further along.
    //
    // Project it at the same anchor the savings baseline uses — the model the request
    // would have gone to had the caller not asked us to choose. Over-reserving is the safe
    // direction (rule 4: a budget that holds too hard denies a request, one that holds too
    // softly spends money the customer capped) and it corrects the moment real usage
    // lands. `anchor_model_for` caps its last resort at the Premium tier, so this cannot
    // reserve a frontier model's price for every routed request.
    //
    // An unknown *concrete* model still projects zero, because `anchor_model_for` resolves
    // virtual names only: see `an_unpriced_model_projects_zero_rather_than_guessing`.
    pricing
        .anchor_model_for(&request.model, None)
        .map(|m| m.cost(input_tokens, projected_output))
        .unwrap_or(MicroCents::ZERO)
}

/// Estimated total tokens (input + output) this request will consume, for reserving a
/// token budget the same way [`project_cost`] reserves a money one. Shares the exact
/// projection [`project_cost`] uses, so a token limit and a money limit are judged against
/// the same pre-flight estimate rather than two different guesses about the same request.
pub fn project_tokens(request: &NormalizedRequest) -> i64 {
    let (input_tokens, projected_output) = projected_token_counts(request);
    (input_tokens + projected_output) as i64
}

fn projected_token_counts(request: &NormalizedRequest) -> (u64, u64) {
    let input_tokens = request.estimated_input_tokens();
    let mut projected_output = request
        .max_tokens
        .map(u64::from)
        .unwrap_or_else(|| (input_tokens / 3).max(256));
    // A model that thinks gets the reasoning allowance on top of `max_tokens` (LQ-026), so
    // the reservation covers it too; otherwise a hard cap could be overshot by up to the
    // allowance at the model's output price on every in-flight request. Claude 5 thinks
    // by default too (LQ-035), unless a `/v1/messages` client configured thinking itself.
    let bare = request.model.rsplit('/').next().unwrap_or(&request.model);
    if crate::providers::google::thinks_by_default(bare)
        || crate::providers::openai::reasons_by_default_for(
            bare,
            request.extra.get("reasoning_effort"),
        )
        || (crate::providers::anthropic::thinks_by_default(bare)
            // A client that configured thinking sized `max_tokens` for it — unless the
            // operator's `max_tokens_per_request` clamp has since cut `max_tokens` below
            // the client's budget, in which case the adapter drops `thinking` and adds
            // the allowance on top instead (round-2 review). Reserving the client's
            // figure then under-reserves by the whole allowance on every in-flight
            // request, so the same condition decides both.
            && (!request.configures_thinking()
                || !crate::providers::anthropic::client_thinking_budget_fits(request)))
    {
        projected_output = projected_output
            .saturating_add(u64::from(crate::providers::REASONING_ALLOWANCE_TOKENS));
    }
    (input_tokens, projected_output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::repo::KeyContext;
    use crate::metering::pricing::PricingTable;
    use crate::metering::savings::SavingsBreakdown;
    use crate::metering::usage::{self, UsageEvent};
    use crate::store::MemoryStore;
    use crate::types::{CacheOutcome, RoutingReason, TokenUsage};
    use uuid::Uuid;

    #[test]
    fn a_thinking_models_projection_covers_its_reasoning_allowance() {
        let thinking = NormalizedRequest {
            max_tokens: Some(400),
            ..NormalizedRequest::simple("google/gemini-3.8-flash", "hi")
        };
        assert_eq!(
            projected_token_counts(&thinking).1,
            400 + u64::from(crate::providers::REASONING_ALLOWANCE_TOKENS)
        );
        let plain = NormalizedRequest {
            max_tokens: Some(400),
            ..NormalizedRequest::simple("openai/gpt-4.1", "hi")
        };
        assert_eq!(projected_token_counts(&plain).1, 400);
        let off_by_default = NormalizedRequest {
            max_tokens: Some(400),
            ..NormalizedRequest::simple("openai/gpt-5.1", "hi")
        };
        assert_eq!(projected_token_counts(&off_by_default).1, 400);
        // LQ-035: Claude 5 thinks by default; Claude 4.6 does not.
        let claude = NormalizedRequest {
            max_tokens: Some(300),
            ..NormalizedRequest::simple("anthropic/claude-haiku-5-5", "hi")
        };
        assert_eq!(
            projected_token_counts(&claude).1,
            300 + u64::from(crate::providers::REASONING_ALLOWANCE_TOKENS)
        );
        let older_claude = NormalizedRequest {
            max_tokens: Some(300),
            ..NormalizedRequest::simple("anthropic/claude-sonnet-4-6", "hi")
        };
        assert_eq!(projected_token_counts(&older_claude).1, 300);
        // A /v1/messages client that configured thinking sized max_tokens for it.
        let configured = NormalizedRequest {
            max_tokens: Some(300),
            anthropic: Some(Box::new(crate::types::AnthropicOriginal {
                params: [(
                    "thinking".to_string(),
                    serde_json::json!({"type": "adaptive"}),
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            })),
            ..NormalizedRequest::simple("anthropic/claude-haiku-5-5", "hi")
        };
        assert_eq!(projected_token_counts(&configured).1, 300);
    }

    /// ...unless the operator's `max_tokens_per_request` clamp has since cut `max_tokens`
    /// below that budget. The Anthropic adapter then drops `thinking` and adds
    /// `REASONING_ALLOWANCE_TOKENS` on top, so a reservation of the client's figure alone
    /// under-reserves by the whole allowance on every in-flight request (round-2 review).
    #[test]
    fn lq035_a_thinking_budget_the_clamp_broke_is_reserved_with_the_allowance() {
        let configured = |max_tokens: u32, budget: u32| NormalizedRequest {
            max_tokens: Some(max_tokens),
            anthropic: Some(Box::new(crate::types::AnthropicOriginal {
                params: [(
                    "thinking".to_string(),
                    serde_json::json!({"type": "enabled", "budget_tokens": budget}),
                )]
                .into_iter()
                .collect(),
                ..Default::default()
            })),
            ..NormalizedRequest::simple("anthropic/claude-sonnet-5-5", "hi")
        };
        // The client's own budget still fits: it sized `max_tokens` for the thinking.
        assert_eq!(
            projected_token_counts(&configured(32_000, 24_000)).1,
            32_000
        );
        // Clamped to 1500: no budget over Anthropic's 1024 floor fits, so the adapter
        // sends 1500 + the allowance and the reservation has to cover the same.
        assert_eq!(
            projected_token_counts(&configured(1_500, 24_000)).1,
            1_500 + u64::from(crate::providers::REASONING_ALLOWANCE_TOKENS)
        );
    }

    fn auth(plan: &str) -> AuthContext {
        AuthContext::from_key(KeyContext {
            api_key_id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            team_id: None,
            assigned_to_user_id: None,
            rate_limit_per_minute: 60,
            monthly_budget_mc: None,
            allowed_models: None,
            plan: plan.to_string(),
            savings_share_bp: 2_000,
            zero_retention: false,
            org_region: "eu-central".into(),
            team_name: None,
            user_email: None,
            key_default_routing_mode: None,
            team_default_routing_mode: None,
            org_default_routing_mode: None,
        })
    }

    /// A billable usage event for `cost` micro-cents, without emitting it.
    fn billed_event(auth: &AuthContext, cost: i64) -> UsageEvent {
        let mut event = UsageEvent::new(
            Uuid::new_v4(),
            auth.org_id,
            auth.api_key_id,
            auth.team_id,
            "gpt-4o".into(),
            "gpt-4o".into(),
            "openai".into(),
            TokenUsage {
                input_tokens: 10,
                output_tokens: 10,
                estimated: false,
                ..Default::default()
            },
            SavingsBreakdown::compute(MicroCents(cost), MicroCents(cost), 2_000),
            10,
            0.1,
            CacheOutcome::Miss,
            RoutingReason::Passthrough,
            None,
            200,
        );
        event.actual_cost_mc = cost;
        event
    }

    /// Record `cost` micro-cents of spend for this caller.
    async fn spend(store: &MemoryStore, auth: &AuthContext, cost: i64) {
        let event = UsageEvent {
            team_id: auth.team_id,
            ..UsageEvent::new(
                Uuid::new_v4(),
                auth.org_id,
                auth.api_key_id,
                auth.team_id,
                "gpt-4o".into(),
                "gpt-4o".into(),
                "openai".into(),
                TokenUsage {
                    input_tokens: 10,
                    output_tokens: 10,
                    estimated: false,
                    ..Default::default()
                },
                SavingsBreakdown::compute(MicroCents(cost), MicroCents(cost), 2_000),
                10,
                0.1,
                CacheOutcome::Miss,
                RoutingReason::Passthrough,
                None,
                200,
            )
        };
        let mut event = event;
        event.actual_cost_mc = cost;
        usage::emit(store, &event).await.unwrap();
    }

    #[tokio::test]
    async fn requests_under_budget_are_allowed() {
        let store = MemoryStore::new();
        let context = auth("pro");
        let decision = check(&store, &context, Some(1_000_000), None, None)
            .await
            .unwrap();
        assert!(decision.allowed);
        assert_eq!(decision.spend, MicroCents::ZERO);
    }

    #[tokio::test]
    async fn an_org_over_its_budget_is_rejected_with_402() {
        let store = MemoryStore::new();
        let context = auth("pro");
        spend(&store, &context, 1_500_000).await;

        let decision = check(&store, &context, Some(1_000_000), None, None)
            .await
            .unwrap();
        assert!(!decision.allowed);
        assert_eq!(decision.scope, "organization");

        let error = decision.into_error();
        assert_eq!(error.status().as_u16(), 402);
        assert_eq!(error.error_type(), "budget_exceeded");
    }

    #[tokio::test]
    async fn the_most_specific_budget_is_the_one_reported() {
        // A key over its own limit should be told about the key, not the organisation.
        let store = MemoryStore::new();
        let mut context = auth("pro");
        context.monthly_budget_mc = Some(500_000);
        spend(&store, &context, 600_000).await;

        let decision = check(&store, &context, Some(10_000_000), None, None)
            .await
            .unwrap();
        assert!(!decision.allowed);
        assert_eq!(decision.scope, "key");
        assert_eq!(decision.limit, Some(MicroCents(500_000)));
    }

    #[tokio::test]
    async fn team_budgets_are_enforced() {
        let store = MemoryStore::new();
        let mut context = auth("team");
        context.team_id = Some(Uuid::new_v4());
        spend(&store, &context, 2_000_000).await;

        let decision = check(&store, &context, None, Some(1_000_000), None)
            .await
            .unwrap();
        assert!(!decision.allowed);
        assert_eq!(decision.scope, "team");
    }

    #[tokio::test]
    async fn no_configured_budget_means_no_limit() {
        let store = MemoryStore::new();
        let context = auth("enterprise");
        spend(&store, &context, 999_999_999).await;

        let decision = check(&store, &context, None, None, None).await.unwrap();
        assert!(
            decision.allowed,
            "an org with no budget must not be blocked"
        );
    }

    #[tokio::test]
    async fn spending_exactly_the_limit_blocks_the_next_request() {
        // The boundary matters: a customer who sets a $10 cap should not be able to spend
        // $10.05 because the comparison was strict.
        let store = MemoryStore::new();
        let context = auth("pro");
        spend(&store, &context, 1_000_000).await;

        let decision = check(&store, &context, Some(1_000_000), None, None)
            .await
            .unwrap();
        assert!(!decision.allowed);
    }

    #[tokio::test]
    async fn budgets_are_isolated_between_organisations() {
        let store = MemoryStore::new();
        let heavy = auth("pro");
        let light = auth("pro");
        spend(&store, &heavy, 5_000_000).await;

        assert!(
            !check(&store, &heavy, Some(1_000_000), None, None)
                .await
                .unwrap()
                .allowed
        );
        assert!(
            check(&store, &light, Some(1_000_000), None, None)
                .await
                .unwrap()
                .allowed
        );
    }

    /// Test configuration with a free-tier allowance small enough to exhaust in a loop.
    fn allowance_of(requests: u64) -> Config {
        let mut config = Config::for_tests();
        config.free_tier_monthly_requests = requests;
        config
    }

    #[tokio::test]
    async fn free_tier_request_allowance_is_enforced() {
        let store = MemoryStore::new();
        let context = auth("free");
        let config = allowance_of(3);

        assert!(check_free_tier_allowance(&store, &context, &config)
            .await
            .unwrap());
        for _ in 0..3 {
            spend(&store, &context, 0).await;
        }
        assert!(
            !check_free_tier_allowance(&store, &context, &config)
                .await
                .unwrap(),
            "the free allowance must stop at the cap"
        );
    }

    #[tokio::test]
    async fn paid_plans_have_no_request_allowance() {
        let store = MemoryStore::new();
        let context = auth("pro");
        for _ in 0..100 {
            spend(&store, &context, 0).await;
        }
        assert!(
            check_free_tier_allowance(&store, &context, &allowance_of(3))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_free_org_raised_by_a_plan_floor_has_no_free_tier_allowance() {
        // The allowance follows the effective plan like every other plan limit (audit
        // A-006): a floor that unlocks a free org's features also lifts free's cap.
        let store = MemoryStore::new();
        let context = auth("free");
        for _ in 0..5 {
            spend(&store, &context, 0).await;
        }
        let mut config = allowance_of(3);
        assert!(!check_free_tier_allowance(&store, &context, &config)
            .await
            .unwrap());

        config.plan_floor = Some(crate::billing::features::PlanTier::Pro);
        assert!(check_free_tier_allowance(&store, &context, &config)
            .await
            .unwrap());
    }

    #[test]
    fn utilization_is_reported_for_alert_thresholds() {
        let decision = BudgetDecision {
            allowed: true,
            spend: MicroCents(800_000),
            limit: Some(MicroCents(1_000_000)),
            scope: "organization",
        };
        assert!((decision.utilization_percent() - 80.0).abs() < 0.001);
    }

    #[test]
    fn utilization_with_no_limit_is_zero_not_nan() {
        let decision = BudgetDecision {
            allowed: true,
            spend: MicroCents(100),
            limit: None,
            scope: "organization",
        };
        assert_eq!(decision.utilization_percent(), 0.0);

        let zero_limit = BudgetDecision {
            limit: Some(MicroCents::ZERO),
            ..decision
        };
        assert_eq!(zero_limit.utilization_percent(), 0.0);
    }

    #[test]
    fn cost_projection_scales_with_the_request() {
        let pricing = PricingTable::with_seed_data();
        let small = NormalizedRequest::simple("gpt-4o", "hi");
        let large = NormalizedRequest::simple("gpt-4o", &"word ".repeat(5_000));

        assert!(project_cost(&large, &pricing) > project_cost(&small, &pricing));
        assert!(project_cost(&small, &pricing) > MicroCents::ZERO);
    }

    #[test]
    fn cost_projection_uses_max_tokens_when_supplied() {
        let pricing = PricingTable::with_seed_data();
        let base = NormalizedRequest::simple("gpt-4o", "hi");
        let capped = NormalizedRequest {
            max_tokens: Some(10),
            ..base.clone()
        };
        let generous = NormalizedRequest {
            max_tokens: Some(4_000),
            ..base
        };

        assert!(project_cost(&generous, &pricing) > project_cost(&capped, &pricing));
    }

    #[test]
    fn a_dated_snapshot_projects_at_its_models_price_as_it_is_billed() {
        // Integration review (release 2): the bill priced a dated snapshot without a row of
        // its own as its model (`billing_row`), but the projection read `get` and reserved
        // $0, so a hard budget never held the request.
        let pricing = crate::metering::pricing::PricingTable::from_models(
            crate::metering::pricing::merge_with_seed(Vec::new()),
        );
        let snapshot = "anthropic/claude-fable-5-1-20261001";
        assert!(pricing.get(snapshot).is_none());
        let base = NormalizedRequest::simple("anthropic/claude-fable-5-1", "hi there");
        let dated = NormalizedRequest::simple(snapshot, "hi there");
        assert!(project_cost(&dated, &pricing) > MicroCents::ZERO);
        assert_eq!(
            project_cost(&dated, &pricing),
            project_cost(&base, &pricing)
        );
    }

    #[test]
    fn a019_a_virtual_model_projects_at_its_anchor_not_zero() {
        // Audit A-019. `auto` has no price row, so `PricingTable::cost` returns `None` and
        // the projection used to be $0 — a hard money budget could not hold a routed
        // request, and concurrent ones were all admitted past the limit.
        let pricing = PricingTable::with_seed_data();
        let anchor = pricing
            .anchor_model_for("auto", None)
            .expect("the seed table resolves an anchor for a virtual name");

        for name in crate::types::VIRTUAL_MODEL_NAMES {
            let request = NormalizedRequest::simple(name, "hi there");
            let projected = project_cost(&request, &pricing);
            assert!(
                projected > MicroCents::ZERO,
                "{name} projected {projected:?}: a hard money budget cannot hold it"
            );
        }

        // And it is the anchor's price, not a guess: the same baseline the savings share is
        // measured against, so a reservation and a saving describe the same counterfactual.
        let auto = NormalizedRequest::simple("auto", "hi there");
        let (input_tokens, projected_output) = projected_token_counts(&auto);
        assert_eq!(
            project_cost(&auto, &pricing),
            anchor.cost(input_tokens, projected_output)
        );

        // Case and whitespace are not a way around it.
        assert_eq!(
            project_cost(&NormalizedRequest::simple("  AUTO ", "hi there"), &pricing),
            project_cost(&auto, &pricing)
        );
    }

    #[test]
    fn an_unpriced_model_projects_zero_rather_than_guessing() {
        let pricing = PricingTable::with_seed_data();
        let request = NormalizedRequest::simple("unknown-private-model", "hi");
        assert_eq!(project_cost(&request, &pricing), MicroCents::ZERO);
    }

    /// Record `cost` micro-cents of spend attributed to a region.
    ///
    /// Goes through the real `usage::emit` rather than writing the counter directly, so
    /// the test fails if the regional counter is ever dropped from the emit path — which
    /// is the failure that would silently disable every regional budget.
    async fn spend_in_region(store: &MemoryStore, auth: &AuthContext, region: &str, cost: i64) {
        let mut event = UsageEvent::new(
            Uuid::new_v4(),
            auth.org_id,
            auth.api_key_id,
            auth.team_id,
            "gpt-4o".into(),
            "gpt-4o".into(),
            "openai".into(),
            TokenUsage {
                input_tokens: 10,
                output_tokens: 10,
                estimated: false,
                ..Default::default()
            },
            SavingsBreakdown::compute(MicroCents(cost), MicroCents(cost), 2_000),
            10,
            0.1,
            CacheOutcome::Miss,
            RoutingReason::Passthrough,
            None,
            200,
        );
        event.actual_cost_mc = cost;
        event.region = Some(region.to_string());
        usage::emit(store, &event).await.unwrap();
    }

    #[tokio::test]
    async fn a_regional_limit_blocks_only_the_region_that_breached_it() {
        let store = MemoryStore::new();
        let context = auth("pro");

        spend_in_region(&store, &context, "eu-central", 2_000_000).await;

        let breached = RegionBudget {
            region: "eu-central",
            limit_mc: 1_000_000,
        };
        let decision = check(&store, &context, None, None, Some(breached))
            .await
            .unwrap();
        assert!(!decision.allowed);
        assert_eq!(decision.scope, "region");

        // The other region is untouched. That is the whole point: one region running hot
        // must not take the rest of the organisation offline.
        let other = RegionBudget {
            region: "us-east",
            limit_mc: 1_000_000,
        };
        let decision = check(&store, &context, None, None, Some(other))
            .await
            .unwrap();
        assert!(decision.allowed);
    }

    #[tokio::test]
    async fn regional_spend_does_not_leak_between_organisations() {
        // A counter keyed by region alone would aggregate every tenant in the region into
        // one number — useless to a customer, and a cross-tenant leak.
        let store = MemoryStore::new();
        let noisy = auth("pro");
        let quiet = auth("pro");

        spend_in_region(&store, &noisy, "eu-central", 9_000_000).await;

        let limit = RegionBudget {
            region: "eu-central",
            limit_mc: 1_000_000,
        };

        assert!(
            !check(&store, &noisy, None, None, Some(limit))
                .await
                .unwrap()
                .allowed
        );
        assert!(
            check(&store, &quiet, None, None, Some(limit))
                .await
                .unwrap()
                .allowed,
            "one organisation's regional spend must not block another's"
        );
    }

    #[tokio::test]
    async fn regions_are_matched_case_insensitively() {
        // The region reaches the counter from config on one side and from a budget row on
        // the other. Those two are typed by different people at different times.
        let store = MemoryStore::new();
        let context = auth("pro");

        spend_in_region(&store, &context, "EU-Central", 2_000_000).await;

        let limit = RegionBudget {
            region: "eu-central",
            limit_mc: 1_000_000,
        };
        assert!(
            !check(&store, &context, None, None, Some(limit))
                .await
                .unwrap()
                .allowed
        );
    }

    #[tokio::test]
    async fn no_regional_budget_means_no_regional_check() {
        let store = MemoryStore::new();
        let context = auth("pro");

        spend_in_region(&store, &context, "eu-central", 500_000_000).await;

        // Enormous regional spend, no regional limit configured: the request proceeds.
        // Adding a scope must never start rejecting traffic for customers who did not
        // opt in to it.
        let decision = check(&store, &context, None, None, None).await.unwrap();
        assert!(decision.allowed);
    }

    // -----------------------------------------------------------------------------
    // Adversarial: is budget enforcement actually race-safe under concurrency?
    //
    // The rate limiter (store.rs) is proven atomic — 50 racing callers against a limit
    // of 10 admits exactly 10, via a single atomic Redis Lua script. Budget::check reads
    // the current spend and compares it to the limit, but the spend counter itself is
    // only incremented later, asynchronously, when usage::emit() runs after each
    // request's own provider call finishes. That is a classic check-then-act gap: if
    // many requests arrive while spend is just under the limit, every one of them can
    // read "allowed" before any of them has recorded its own cost.
    // -----------------------------------------------------------------------------

    // `flavor = "multi_thread"` matters here, not just as a style choice: the default
    // single-threaded `#[tokio::test]` runtime schedules spawned tasks cooperatively on
    // one OS thread, and this test's own first attempt under that default did not
    // reproduce the race even once in several runs — not because the check-then-act gap
    // was not real (it plainly was, reading the function), but because cooperative
    // single-threaded scheduling happened to let each task's check-then-spend sequence
    // complete before the next task got a turn. Real production concurrency runs on
    // genuinely parallel OS threads, so the test needs to as well or it is proving a
    // weaker property than the one that actually matters.
    //
    // History, because it is the point of this test: written during the enterprise
    // readiness audit (2026-08-25) to *demonstrate* a bypass, and it did — 2-5 of 20
    // concurrent requests admitted past a hard budget with $0.05 of headroom, final spend
    // $1.15-$1.45 against a $1.00 limit, 8 runs out of 8. It was committed `#[ignore]`d so
    // the proof stayed runnable without permanently reddening CI. `check_and_reserve` then
    // replaced read-compare with an atomic reserve-and-check, and this test is what proves
    // it worked: same barrier, same headroom, same concurrency, now passing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn concurrent_requests_cannot_overshoot_a_hard_budget() {
        let store = std::sync::Arc::new(MemoryStore::new());
        let context = auth("pro");
        let limit = 1_000_000; // $1.00 hard budget
        let cost_per_request = 100_000; // $0.10 per request
        let limits = BudgetLimits {
            org: Some(Limit::hard(limit)),
            ..BudgetLimits::default()
        };

        // Prime spend to $0.95 — five cents of headroom, half a request's worth.
        spend(&store, &context, 950_000).await;

        // A barrier forces all 20 tasks to reserve at effectively the same instant, rather
        // than relying on tokio::spawn's scheduling to happen to overlap them — the whole
        // point is to remove luck from whether the race window is hit.
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(20));

        // Each task follows the real pipeline's order exactly: reserve a projection before
        // the (here, simulated) provider call, then settle the real cost afterwards.
        let mut handles = Vec::new();
        for _ in 0..20 {
            let store = std::sync::Arc::clone(&store);
            let context = context.clone();
            let limits = limits.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                let outcome =
                    check_and_reserve(store.as_ref(), &context, &limits, None, cost_per_request, 0)
                        .await
                        .unwrap();
                match outcome {
                    BudgetOutcome::Allowed(reservation) => {
                        // The request runs and costs exactly what was projected, so the
                        // correction `emit` would apply is zero and the held amount is
                        // already the right figure.
                        let _ = reservation.commit();
                        true
                    }
                    BudgetOutcome::Denied(_) => false,
                }
            }));
        }

        let mut admitted = 0;
        for handle in handles {
            if handle.await.unwrap() {
                admitted += 1;
            }
        }

        let final_spend = usage::current_spend(store.as_ref(), context.org_id).await;
        println!(
            "admitted: {admitted}, final spend: {} micro-cents (limit was {limit})",
            final_spend.as_i64()
        );

        // A hard limit means the line is not crossed. With $0.05 of headroom and requests
        // costing $0.10, no request fits, so spend must not move at all.
        assert!(
            final_spend.as_i64() <= limit,
            "budget bypassed: {admitted} of 20 concurrent requests were admitted with only \
             $0.05 of headroom against a $1.00 hard limit. Final spend {} micro-cents, \
             {} over.",
            final_spend.as_i64(),
            final_spend.as_i64() - limit
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn concurrent_requests_fill_a_budget_exactly_to_the_line() {
        // The complement of the test above, and the one that proves the fix is not simply
        // "refuse everything": with room for exactly four requests, exactly four are
        // admitted — not three (too strict, revenue left on the table) and not five.
        let store = std::sync::Arc::new(MemoryStore::new());
        let context = auth("pro");
        let limit = 1_000_000;
        let cost_per_request = 250_000; // $0.25 — exactly four fit
        let limits = BudgetLimits {
            org: Some(Limit::hard(limit)),
            ..BudgetLimits::default()
        };

        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(20));
        let mut handles = Vec::new();
        for _ in 0..20 {
            let store = std::sync::Arc::clone(&store);
            let context = context.clone();
            let limits = limits.clone();
            let barrier = std::sync::Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                match check_and_reserve(
                    store.as_ref(),
                    &context,
                    &limits,
                    None,
                    cost_per_request,
                    0,
                )
                .await
                .unwrap()
                {
                    BudgetOutcome::Allowed(reservation) => {
                        let _ = reservation.commit();
                        true
                    }
                    BudgetOutcome::Denied(_) => false,
                }
            }));
        }

        let mut admitted = 0;
        for handle in handles {
            if handle.await.unwrap() {
                admitted += 1;
            }
        }

        assert_eq!(
            admitted, 4,
            "exactly four requests fit a $1.00 budget at $0.25 each"
        );
        assert_eq!(
            usage::current_spend(store.as_ref(), context.org_id)
                .await
                .as_i64(),
            limit
        );
    }

    #[tokio::test]
    async fn a_refused_request_leaves_the_counter_untouched() {
        // The rollback path. Without it, every refused request would still consume its own
        // projection, so a customer sitting at their limit would watch their spend keep
        // climbing from requests that were never served.
        let store = MemoryStore::new();
        let context = auth("pro");
        let limits = BudgetLimits {
            org: Some(Limit::hard(1_000_000)),
            ..BudgetLimits::default()
        };
        spend(&store, &context, 1_000_000).await;

        for _ in 0..5 {
            let outcome = check_and_reserve(&store, &context, &limits, None, 100_000, 0)
                .await
                .unwrap();
            assert!(matches!(outcome, BudgetOutcome::Denied(_)));
        }

        assert_eq!(
            usage::current_spend(&store, context.org_id).await.as_i64(),
            1_000_000,
            "refused requests must not accumulate spend"
        );
    }

    #[tokio::test]
    async fn a_request_that_breaches_two_scopes_is_denied_with_both_named() {
        // A projected cost that alone exceeds both a person's individual budget and the
        // organisation's, in the same atomic pass. Before this, `Denied` carried exactly
        // one scope — whichever the loop reached first — so the second breach only ever
        // surfaced as a brand new 402 after the first was raised and the request retried.
        let store = MemoryStore::new();
        let context = AuthContext {
            user_id: Some(Uuid::new_v4()),
            ..auth("pro")
        };
        let limits = BudgetLimits {
            org: Some(Limit::hard(100)),
            user: Some(Limit::hard(50)),
            ..BudgetLimits::default()
        };

        let outcome = check_and_reserve(&store, &context, &limits, None, 200, 0)
            .await
            .unwrap();

        let BudgetOutcome::Denied(breaches) = outcome else {
            panic!("expected both the user and organization scopes to be denied");
        };
        let scopes: Vec<&str> = breaches.iter().map(|b| b.scope).collect();
        assert!(scopes.contains(&"user"), "{scopes:?}");
        assert!(scopes.contains(&"organization"), "{scopes:?}");
        assert_eq!(scopes.len(), 2, "exactly the two breached scopes, no more");

        // The rollback still covers every scope that was reserved into, not just the one
        // that tripped first.
        assert_eq!(
            usage::current_spend(&store, context.org_id).await.as_i64(),
            0,
            "a fully refused request must leave every counter untouched"
        );

        // And the error a client actually receives names both, not just one — the
        // message-formatting side of this is covered directly in `error.rs`'s own tests.
        let AegisError::BudgetExceeded { also_exceeded, .. } = denial_to_error(&breaches) else {
            panic!("expected a BudgetExceeded error");
        };
        assert_eq!(also_exceeded.len(), 1, "one primary breach, one additional");
        // `scopes()` orders user ahead of organization, so "user" is the primary figure
        // and "organization" is what would otherwise have been silently dropped.
        assert_eq!(also_exceeded[0].scope, "organization");
    }

    #[tokio::test]
    async fn committing_replaces_the_projection_with_the_real_cost() {
        // The projection is an estimate. If the true-up were additive rather than a
        // difference, every request would be billed twice against its own budget.
        let store = MemoryStore::new();
        let context = auth("pro");
        let limits = BudgetLimits::default();

        let BudgetOutcome::Allowed(reservation) =
            check_and_reserve(&store, &context, &limits, None, 500_000, 0)
                .await
                .unwrap()
        else {
            panic!("no limit configured, so nothing should refuse this");
        };
        assert_eq!(
            usage::current_spend(&store, context.org_id).await.as_i64(),
            500_000,
            "the projection is held while the request runs"
        );

        // The request turned out cheaper than projected. `commit` hands the projection
        // over; `emit` is what applies the correction, so the counter only moves there.
        let reserved = reservation.commit();
        assert_eq!(reserved, 500_000);

        let mut event = billed_event(&context, 120_000);
        event.reserved_mc = reserved;
        usage::emit(&store, &event).await.unwrap();

        assert_eq!(
            usage::current_spend(&store, context.org_id).await.as_i64(),
            120_000,
            "the counter ends at the real cost, not projection plus cost"
        );
    }

    #[tokio::test]
    async fn releasing_gives_the_whole_projection_back() {
        let store = MemoryStore::new();
        let context = auth("pro");
        let limits = BudgetLimits::default();

        let BudgetOutcome::Allowed(reservation) =
            check_and_reserve(&store, &context, &limits, None, 500_000, 0)
                .await
                .unwrap()
        else {
            panic!("no limit configured");
        };
        reservation.release(&store).await;

        assert_eq!(
            usage::current_spend(&store, context.org_id).await.as_i64(),
            0,
            "a request that never ran must cost nothing"
        );
    }

    #[tokio::test]
    async fn emit_does_not_double_count_a_reserved_request() {
        // The two halves have to agree: `check_and_reserve` adds the projection, `emit`
        // adds only the difference. This is the seam where a mistake would silently
        // double every customer's metered spend.
        let store = MemoryStore::new();
        let context = auth("pro");
        let limits = BudgetLimits::default();

        let BudgetOutcome::Allowed(reservation) =
            check_and_reserve(&store, &context, &limits, None, 300_000, 0)
                .await
                .unwrap()
        else {
            panic!("no limit configured");
        };
        let reserved = reservation.commit();

        let mut event = UsageEvent::new(
            Uuid::new_v4(),
            context.org_id,
            context.api_key_id,
            None,
            "gpt-4o".into(),
            "gpt-4o".into(),
            "openai".into(),
            TokenUsage {
                input_tokens: 10,
                output_tokens: 10,
                estimated: false,
                ..Default::default()
            },
            SavingsBreakdown::compute(MicroCents(400_000), MicroCents(400_000), 2_000),
            10,
            0.1,
            CacheOutcome::Miss,
            RoutingReason::Passthrough,
            None,
            200,
        );
        event.actual_cost_mc = 400_000;
        event.reserved_mc = reserved;
        usage::emit(&store, &event).await.unwrap();

        assert_eq!(
            usage::current_spend(&store, context.org_id).await.as_i64(),
            400_000,
            "a reserved-then-settled-then-emitted request must count exactly once"
        );
    }

    #[tokio::test]
    async fn a_soft_limit_never_refuses() {
        // `hard_limit = false` exists in the schema and was previously ignored entirely.
        // A soft limit is for alerting; blocking on one would be a surprise a customer
        // explicitly opted out of.
        let store = MemoryStore::new();
        let context = auth("pro");
        let limits = BudgetLimits {
            org: Some(Limit {
                limit_mc: 1_000,
                hard: false,
            }),
            ..BudgetLimits::default()
        };
        spend(&store, &context, 900_000).await;

        let outcome = check_and_reserve(&store, &context, &limits, None, 100_000, 0)
            .await
            .unwrap();
        assert!(
            matches!(outcome, BudgetOutcome::Allowed(_)),
            "a soft limit must not block"
        );
        if let BudgetOutcome::Allowed(r) = outcome {
            r.release(&store).await;
        }
    }

    #[tokio::test]
    async fn a_token_budget_refuses_a_request_that_would_exceed_it_even_though_money_is_fine() {
        // The whole point of a separate token ceiling: a request can be cheap in dollars
        // (a heavily discounted or very cheap model) and still be unbounded in tokens
        // without one. No money limit is configured here at all.
        let store = MemoryStore::new();
        let context = auth("pro");
        let limits = BudgetLimits {
            org_tokens: Some(1_000),
            ..BudgetLimits::default()
        };

        let outcome = check_and_reserve(&store, &context, &limits, None, 1, 1_500)
            .await
            .unwrap();
        assert!(
            matches!(outcome, BudgetOutcome::Denied(_)),
            "a token-only ceiling must still refuse a request that would cross it"
        );
    }

    #[tokio::test]
    async fn a_refused_token_reservation_rolls_back_the_money_reservation_too() {
        // Money and tokens are reserved in the same pass specifically so a breach in
        // either dimension rolls back both — a refused request must not leave a dangling
        // money reservation just because it was the token ceiling that tripped.
        let store = MemoryStore::new();
        let context = auth("pro");
        let limits = BudgetLimits {
            org: Some(Limit::hard(1_000_000)),
            org_tokens: Some(100),
            ..BudgetLimits::default()
        };

        let outcome = check_and_reserve(&store, &context, &limits, None, 50_000, 500)
            .await
            .unwrap();
        assert!(matches!(outcome, BudgetOutcome::Denied(_)));
        assert_eq!(
            usage::current_spend(&store, context.org_id).await.as_i64(),
            0,
            "the money side of a token-refused request must not stay held"
        );
    }

    #[tokio::test]
    async fn a_request_within_both_ceilings_reserves_both_atomically() {
        let store = MemoryStore::new();
        let context = auth("pro");
        let limits = BudgetLimits {
            org: Some(Limit::hard(1_000_000)),
            org_tokens: Some(10_000),
            ..BudgetLimits::default()
        };

        let BudgetOutcome::Allowed(reservation) =
            check_and_reserve(&store, &context, &limits, None, 50_000, 2_000)
                .await
                .unwrap()
        else {
            panic!("within both ceilings, so this must be allowed");
        };
        assert_eq!(reservation.amount_mc(), 50_000);
        assert_eq!(reservation.reserved_tokens(), 2_000);
        reservation.release(&store).await;
    }

    #[tokio::test]
    async fn a_request_with_no_token_limit_configured_never_touches_the_token_counter() {
        // The additive-only guarantee: for every organisation that has never configured a
        // token budget — which today is every organisation — this feature must be
        // behaviourally invisible, not just "usually zero."
        let store = MemoryStore::new();
        let context = auth("pro");
        let limits = BudgetLimits::default();

        let BudgetOutcome::Allowed(reservation) =
            check_and_reserve(&store, &context, &limits, None, 10_000, 5_000)
                .await
                .unwrap()
        else {
            panic!("no limits configured at all");
        };
        // A projection was passed in, but with no scope configuring a token_key, nothing
        // was actually held against a token counter.
        assert_eq!(reservation.reserved_tokens(), 0);
        reservation.release(&store).await;
    }

    #[tokio::test]
    async fn emit_corrects_the_token_counter_from_projected_to_actual() {
        // The token-side counterpart of `emit_does_not_double_count_a_reserved_request`:
        // the same reserve-then-true-up shape must hold for tokens, not just money.
        let store = MemoryStore::new();
        let context = auth("pro");
        let limits = BudgetLimits {
            org_tokens: Some(1_000_000),
            ..BudgetLimits::default()
        };

        let BudgetOutcome::Allowed(reservation) =
            check_and_reserve(&store, &context, &limits, None, 0, 500)
                .await
                .unwrap()
        else {
            panic!("within the ceiling");
        };
        let reserved_tokens = reservation.reserved_tokens();
        let reserved_mc = reservation.commit();

        let mut event = billed_event(&context, 0);
        event.reserved_mc = reserved_mc;
        event.reserved_tokens = reserved_tokens;
        event.input_tokens = 600;
        event.output_tokens = 50;
        usage::emit(&store, &event).await.unwrap();

        let token_total = store
            .get(&usage::org_tokens_key(context.org_id, chrono::Utc::now()))
            .await
            .unwrap()
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0);
        assert_eq!(
            token_total, 650,
            "the counter must end at the real token total (600 + 50), not \
             projection-plus-actual"
        );
    }

    #[test]
    fn budget_rows_resolve_onto_the_scope_they_name() {
        let team = Uuid::new_v4();
        let key = Uuid::new_v4();
        let user = Uuid::new_v4();
        let other_team = Uuid::new_v4();

        let rows = vec![
            budget_row(None, None, None, 10_000, true),
            budget_row(Some(team), None, None, 5_000, true),
            budget_row(None, Some(key), None, 2_000, true),
            budget_row(None, None, Some("eu-central"), 7_000, true),
            budget_row_for_user(user, 4_000, true),
            budget_row_for_membership(team, user, 1_500, true),
            // Belongs to someone else. Applying it would cap the wrong caller, which is
            // the single most damaging way a budget system can be wrong.
            budget_row(Some(other_team), None, None, 1, true),
            // Wrong region for this request.
            budget_row(None, None, Some("us-east"), 1, true),
        ];

        let limits =
            BudgetLimits::from_rows(&rows, Some(team), Some(key), Some(user), Some("eu-central"));
        assert_eq!(limits.org.unwrap().limit_mc, 10_000);
        assert_eq!(limits.team.unwrap().limit_mc, 5_000);
        assert_eq!(limits.key.unwrap().limit_mc, 2_000);
        assert_eq!(limits.region.unwrap().limit_mc, 7_000);
        assert_eq!(limits.user.unwrap().limit_mc, 4_000);
        assert_eq!(limits.membership.unwrap().limit_mc, 1_500);
    }

    // -------------------------------------------------------------------------
    // Membership allocations (ADR-013): a `budgets` row scoped to (team_id, user_id)
    // together, capping one person's spend *inside one project*. The hazards here are
    // all mis-attribution — the row falling into the wrong scope's limit — so the tests
    // pin exactly that, from every direction.
    // -------------------------------------------------------------------------

    #[test]
    fn a_membership_row_caps_the_membership_scope_only() {
        // The arm-ordering hazard, pinned: before the from_rows arms were tightened, a
        // (team, user) row fell into the team arm and capped the whole project with one
        // member's allocation — and silently, since the number looked plausible.
        let team = Uuid::new_v4();
        let user = Uuid::new_v4();
        let rows = vec![budget_row_for_membership(team, user, 5_000, true)];
        let limits = BudgetLimits::from_rows(&rows, Some(team), None, Some(user), None);

        assert_eq!(limits.membership.unwrap().limit_mc, 5_000);
        assert!(
            limits.team.is_none(),
            "a membership row must not also cap the whole project"
        );
        assert!(
            limits.user.is_none(),
            "a membership row must not also cap the person org-wide"
        );
    }

    #[test]
    fn another_members_allocation_caps_no_one() {
        let team = Uuid::new_v4();
        let caller = Uuid::new_v4();
        let teammate = Uuid::new_v4();
        let rows = vec![budget_row_for_membership(team, teammate, 1, true)];
        let limits = BudgetLimits::from_rows(&rows, Some(team), None, Some(caller), None);

        assert!(limits.membership.is_none());
        assert!(limits.team.is_none());
        assert!(limits.user.is_none());
    }

    #[test]
    fn a_membership_row_for_another_team_does_not_cap_this_caller() {
        // The same person in two projects, with a tiny allocation in the other one:
        // must not cap them here, and must not cap them org-wide either.
        let caller_team = Uuid::new_v4();
        let other_team = Uuid::new_v4();
        let user = Uuid::new_v4();
        let rows = vec![budget_row_for_membership(other_team, user, 1, true)];
        let limits = BudgetLimits::from_rows(&rows, Some(caller_team), None, Some(user), None);

        assert!(limits.membership.is_none());
        assert!(limits.team.is_none());
        assert!(
            limits.user.is_none(),
            "someone's allocation in another project must not cap them org-wide"
        );
    }

    #[test]
    fn a_membership_token_limit_folds_onto_the_membership_scope() {
        let team = Uuid::new_v4();
        let user = Uuid::new_v4();
        let mut row = budget_row_for_membership(team, user, crate::db::repo::UNCAPPED_MC, true);
        row.limit_tokens = Some(500_000);
        let limits = BudgetLimits::from_rows(&[row], Some(team), None, Some(user), None);

        assert_eq!(limits.membership_tokens, Some(500_000));
        assert_eq!(limits.team_tokens, None);
        assert_eq!(limits.user_tokens, None);
    }

    #[tokio::test]
    async fn a_membership_token_allocation_denies_naming_the_membership_scope() {
        let store = MemoryStore::new();
        let team = Uuid::new_v4();
        let user = Uuid::new_v4();
        let context = AuthContext {
            team_id: Some(team),
            user_id: Some(user),
            ..auth("pro")
        };
        let limits = BudgetLimits {
            membership_tokens: Some(1_000),
            ..BudgetLimits::default()
        };

        let outcome = check_and_reserve(&store, &context, &limits, None, 1, 1_500)
            .await
            .unwrap();
        let BudgetOutcome::Denied(breaches) = outcome else {
            panic!("a member's token allocation must refuse a request that would cross it");
        };
        let scopes: Vec<&str> = breaches.iter().map(|b| b.scope).collect();
        assert!(
            scopes.contains(&"membership"),
            "the denial must name the membership scope, got {scopes:?}"
        );
        // Refused means nothing stayed held — in either dimension.
        assert_eq!(
            usage::current_membership_spend(&store, team, user)
                .await
                .as_i64(),
            0
        );
    }

    #[tokio::test]
    async fn a_breach_names_the_membership_scope_ahead_of_the_team_scope() {
        // `scopes()` orders innermost first so the 402 names the number the customer
        // can actually act on: this person's allocation, not the project's ceiling.
        let store = MemoryStore::new();
        let team = Uuid::new_v4();
        let user = Uuid::new_v4();
        let context = AuthContext {
            team_id: Some(team),
            user_id: Some(user),
            ..auth("pro")
        };
        let limits = BudgetLimits {
            membership: Some(Limit::hard(100)),
            team: Some(Limit::hard(100)),
            ..BudgetLimits::default()
        };

        let outcome = check_and_reserve(&store, &context, &limits, None, 200, 0)
            .await
            .unwrap();
        let BudgetOutcome::Denied(breaches) = outcome else {
            panic!("both ceilings are breached, so this must be denied");
        };
        assert_eq!(breaches[0].scope, "membership");
        assert_eq!(breaches[1].scope, "team");

        // And the rollback covered both counters, not just the one that tripped first.
        assert_eq!(
            usage::current_membership_spend(&store, team, user)
                .await
                .as_i64(),
            0
        );
        assert_eq!(
            usage::current_team_spend(&store, team).await.as_i64(),
            0,
            "a refused request must leave the project's counter untouched too"
        );
    }

    #[tokio::test]
    async fn a_membership_money_allocation_reserves_settles_and_tracks_its_own_counter() {
        // The full reserve-then-true-up cycle on the new scope: project the cost, run
        // the request, settle at the real figure — the membership counter ends at the
        // truth, alongside the team counter it must not collide with.
        let store = MemoryStore::new();
        let team = Uuid::new_v4();
        let user = Uuid::new_v4();
        let context = AuthContext {
            team_id: Some(team),
            user_id: Some(user),
            ..auth("pro")
        };
        let limits = BudgetLimits {
            membership: Some(Limit::hard(1_000_000)),
            ..BudgetLimits::default()
        };

        let BudgetOutcome::Allowed(reservation) =
            check_and_reserve(&store, &context, &limits, None, 300_000, 0)
                .await
                .unwrap()
        else {
            panic!("well inside the allocation");
        };
        assert_eq!(
            usage::current_membership_spend(&store, team, user)
                .await
                .as_i64(),
            300_000,
            "the projection is held while the request runs"
        );

        let reserved = reservation.commit();
        let mut event = billed_event(&context, 250_000);
        event.user_id = Some(user);
        event.reserved_mc = reserved;
        usage::emit(&store, &event).await.unwrap();

        assert_eq!(
            usage::current_membership_spend(&store, team, user)
                .await
                .as_i64(),
            250_000,
            "the counter ends at the real cost, not projection plus cost"
        );
        assert_eq!(
            usage::current_team_spend(&store, team).await.as_i64(),
            250_000,
            "the same request still counts once against the project"
        );
    }

    #[test]
    fn a_user_scoped_budget_does_not_apply_to_a_different_person() {
        let user_a = Uuid::new_v4();
        let user_b = Uuid::new_v4();
        let rows = vec![budget_row_for_user(user_a, 4_000, true)];
        let limits = BudgetLimits::from_rows(&rows, None, None, Some(user_b), None);
        assert!(
            limits.user.is_none(),
            "a budget scoped to user_a must not cap user_b"
        );
    }

    #[test]
    fn a_shared_key_with_no_assignee_gets_no_user_scoped_budget() {
        // `user_id: None` on the request side means "this key has no assignee" — it must
        // not accidentally match a row that is *also* unscoped in some other dimension.
        let rows = vec![budget_row_for_user(Uuid::new_v4(), 4_000, true)];
        let limits = BudgetLimits::from_rows(&rows, None, None, None, None);
        assert!(limits.user.is_none());
    }

    #[test]
    fn a_daily_budget_is_ignored_rather_than_misapplied() {
        // The counters are month-to-date. Enforcing a daily figure against them would
        // refuse traffic for the rest of the month after one heavy day — worse than not
        // enforcing it, because it looks like it works.
        let mut row = budget_row(None, None, None, 10_000, true);
        row.period = "daily".to_string();
        let limits = BudgetLimits::from_rows(&[row], None, None, None, None);
        assert!(limits.is_empty());
    }

    #[test]
    fn the_tighter_of_two_budgets_on_one_scope_wins() {
        let rows = vec![
            budget_row(None, None, None, 10_000, true),
            budget_row(None, None, None, 3_000, true),
        ];
        let limits = BudgetLimits::from_rows(&rows, None, None, None, None);
        assert_eq!(limits.org.unwrap().limit_mc, 3_000);
    }

    #[test]
    fn a_token_limit_folds_onto_the_matching_scope_alongside_the_money_limit() {
        let mut row = budget_row(None, None, None, 10_000, true);
        row.limit_tokens = Some(500_000);
        let limits = BudgetLimits::from_rows(&[row], None, None, None, None);
        assert_eq!(limits.org.unwrap().limit_mc, 10_000);
        assert_eq!(limits.org_tokens, Some(500_000));
    }

    #[test]
    fn the_tighter_of_two_token_limits_on_one_scope_wins() {
        let mut a = budget_row(None, None, None, 10_000, true);
        a.limit_tokens = Some(500_000);
        let mut b = budget_row(None, None, None, 10_000, true);
        b.limit_tokens = Some(200_000);
        let limits = BudgetLimits::from_rows(&[a, b], None, None, None, None);
        assert_eq!(limits.org_tokens, Some(200_000));
    }

    #[test]
    fn a_hard_and_soft_budget_at_the_same_figure_resolve_to_hard() {
        let rows = vec![
            budget_row(None, None, None, 5_000, false),
            budget_row(None, None, None, 5_000, true),
        ];
        let limits = BudgetLimits::from_rows(&rows, None, None, None, None);
        assert!(limits.org.unwrap().hard, "the stricter mode must win a tie");
    }

    fn budget_row(
        team_id: Option<Uuid>,
        api_key_id: Option<Uuid>,
        region: Option<&str>,
        limit_mc: i64,
        hard_limit: bool,
    ) -> crate::db::repo::Budget {
        crate::db::repo::Budget {
            id: Uuid::new_v4(),
            org_id: Uuid::new_v4(),
            team_id,
            api_key_id,
            user_id: None,
            region: region.map(|r| r.to_string()),
            period: "monthly".to_string(),
            limit_mc,
            limit_tokens: None,
            hard_limit,
            created_at: Utc::now(),
        }
    }

    fn budget_row_for_user(
        user_id: Uuid,
        limit_mc: i64,
        hard_limit: bool,
    ) -> crate::db::repo::Budget {
        let mut row = budget_row(None, None, None, limit_mc, hard_limit);
        row.user_id = Some(user_id);
        row
    }

    fn budget_row_for_membership(
        team_id: Uuid,
        user_id: Uuid,
        limit_mc: i64,
        hard_limit: bool,
    ) -> crate::db::repo::Budget {
        let mut row = budget_row(Some(team_id), None, None, limit_mc, hard_limit);
        row.user_id = Some(user_id);
        row
    }
}
