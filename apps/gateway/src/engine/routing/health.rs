//! Provider health for routing v2: per credential, provider-side errors only.
//!
//! Two defects in the legacy breaker (`engine::fallback::ProviderHealth`) shape this one:
//!
//! * **Cross-tenant blast radius (audit A-018).** Health was keyed by provider alone and fed
//!   by every error, including the caller's own 400s and one organisation's revoked BYOK
//!   key (401) or exhausted quota (429): five of those opened the circuit for every tenant
//!   on the replica. Here health is keyed by `(provider, credential scope)` — the
//!   deployment's pooled key and each organisation's own key are separate — and only
//!   provider-side failures (5xx, timeouts, connection errors) count. A 429 is a cooldown on
//!   that credential, honouring `Retry-After`, not a verdict on the provider.
//! * **Leaked probe slot (A-024).** A half-open provider admitted one probe and waited for
//!   its result; when the call switched credentials the result never came back and the
//!   provider stayed half-open and skipped forever. Here a probe is a lease that expires, so
//!   a lost result costs one probe interval, not the provider.
//!
//! Time is passed in, so the breaker is deterministic under test and in the offline eval.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Consecutive provider-side errors that open the circuit.
const OPEN_AFTER: u32 = 3;
const BASE_OPEN: Duration = Duration::from_secs(15);
const MAX_OPEN: Duration = Duration::from_secs(120);
/// How long a half-open probe may stay unreported before another is allowed.
const PROBE_LEASE: Duration = Duration::from_secs(20);
const DEFAULT_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(2);

/// What happened on one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallOutcome {
    Success,
    /// 5xx, timeout, connection refused or reset: the provider is unwell.
    ProviderError,
    /// 429 on this credential.
    RateLimited {
        retry_after: Option<Duration>,
    },
    /// 4xx other than 408/429: the request or the credential is wrong, not the provider.
    ClientError,
}

/// Whether a call may be attempted now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    Allowed,
    /// Half-open: this call is the probe.
    Probe,
    Rejected,
}

#[derive(Debug, Clone, Default)]
struct State {
    consecutive_errors: u32,
    opens: u32,
    open_until: Option<Instant>,
    probe_lease_until: Option<Instant>,
    /// The last-resort bypass's own ration, held by
    /// [`HealthBook::claim_last_resort_probe`] and read by nothing else.
    ///
    /// It cannot share `probe_lease_until`, because [`HealthBook::record`] must clear that
    /// one whenever the circuit (re)opens — a stale lease would otherwise hold off
    /// [`HealthBook::admit`]'s first real half-open probe for up to `PROBE_LEASE`. On the
    /// bypass path the circuit is already open and every error clears the lease, so a
    /// shared field re-armed the bypass on each failure and the ration became "one call in
    /// flight" instead of one per interval: at 100 rps that is 100 calls/s into a provider
    /// known to be down (track R review round 2).
    last_resort_until: Option<Instant>,
    cooldown_until: Option<Instant>,
}

/// Health by `(provider, credential scope)`.
#[derive(Debug, Default)]
pub struct HealthBook {
    states: Mutex<HashMap<(String, String), State>>,
}

impl HealthBook {
    pub fn new() -> HealthBook {
        HealthBook::default()
    }

    /// May a call go to `provider` on `scope` at `now`? A `Probe` answer claims the probe
    /// lease; report its outcome with [`HealthBook::record`].
    pub fn admit(&self, provider: &str, scope: &str, now: Instant) -> Admission {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = states.get_mut(&(provider.to_string(), scope.to_string())) else {
            return Admission::Allowed;
        };
        if state.cooldown_until.is_some_and(|until| now < until) {
            return Admission::Rejected;
        }
        match state.open_until {
            None => Admission::Allowed,
            Some(until) if now < until => Admission::Rejected,
            Some(_) => {
                if state.probe_lease_until.is_some_and(|lease| now < lease) {
                    Admission::Rejected
                } else {
                    state.probe_lease_until = Some(now + PROBE_LEASE);
                    Admission::Probe
                }
            }
        }
    }

    /// Claim the probe lease for a call nothing else can serve, even while the circuit is
    /// open ([`routes::pipeline_v2::breaker_bypassed`]).
    ///
    /// [`HealthBook::admit`] answers `Rejected` for the whole open window, which is
    /// exactly the state a last-resort call is in: there is no other model the caller may
    /// use, so refusing before trying turns one provider's incident into an outage
    /// (CLAUDE.md rule 4, LQ-004). This admits one such call per `PROBE_LEASE` (20s) on
    /// that credential, whatever the probe's own outcome: 50 concurrent requests, and
    /// sustained load at any rate, make one upstream call and refuse the rest fast, rather
    /// than 50 x (1 + retries) calls into a provider that is already down (track R review
    /// rounds 1 and 2). Within one request it also means a second candidate on the same
    /// downed provider is refused instead of making its own call.
    ///
    /// The ration is its own field, not `admit`'s probe lease: [`HealthBook::record`]
    /// clears that lease every time the circuit reopens, which on this path is every failed
    /// probe, so sharing it meant each failure re-armed the bypass immediately.
    ///
    /// A cooldown is still honoured: it comes from the provider's own 429 `Retry-After`,
    /// which is an instruction, not a guess about the provider's health.
    pub fn claim_last_resort_probe(&self, provider: &str, scope: &str, now: Instant) -> bool {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = states.get_mut(&(provider.to_string(), scope.to_string())) else {
            return true;
        };
        if state.cooldown_until.is_some_and(|until| now < until) {
            return false;
        }
        if state.last_resort_until.is_some_and(|until| now < until) {
            return false;
        }
        if state.probe_lease_until.is_some_and(|lease| now < lease) {
            return false;
        }
        // Only its own ration. Taking `admit`'s probe lease as well held off the half-open
        // arm — and `is_available`, so planning too — for up to PROBE_LEASE *after* the
        // open window had expired, keeping a provider that had recovered out of planning
        // and pushing other requests onto the rationed bypass instead of an ordinary
        // probe. The two rations compose without that: the bypass already refuses while
        // `probe_lease_until` is held (the check just above), so a probe in flight still
        // blocks a last-resort call (track R review round 3).
        state.last_resort_until = Some(now + PROBE_LEASE);
        true
    }

    /// Would [`HealthBook::admit`] allow a call, without claiming a probe? For filtering
    /// candidates at planning time.
    pub fn is_available(&self, provider: &str, scope: &str, now: Instant) -> bool {
        let states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = states.get(&(provider.to_string(), scope.to_string())) else {
            return true;
        };
        if state.cooldown_until.is_some_and(|until| now < until) {
            return false;
        }
        match state.open_until {
            None => true,
            Some(until) if now < until => false,
            Some(_) => state.probe_lease_until.is_none_or(|lease| now >= lease),
        }
    }

    pub fn record(&self, provider: &str, scope: &str, outcome: CallOutcome, now: Instant) {
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let state = states
            .entry((provider.to_string(), scope.to_string()))
            .or_default();
        match outcome {
            CallOutcome::Success => {
                *state = State::default();
            }
            CallOutcome::ClientError => {
                // Not the provider's fault: neither a failure nor proof of health.
            }
            CallOutcome::RateLimited { retry_after } => {
                state.cooldown_until =
                    Some(now + retry_after.unwrap_or(DEFAULT_RATE_LIMIT_COOLDOWN));
            }
            CallOutcome::ProviderError => {
                state.consecutive_errors += 1;
                let half_open_probe_failed = state.open_until.is_some_and(|until| now >= until);
                if state.consecutive_errors >= OPEN_AFTER || half_open_probe_failed {
                    state.opens += 1;
                    let backoff = BASE_OPEN
                        .saturating_mul(1u32 << (state.opens - 1).min(4))
                        .min(MAX_OPEN);
                    state.open_until = Some(now + backoff);
                    state.probe_lease_until = None;
                }
            }
        }
    }
}

/// Delay before retry `attempt` (0-based): exponential with full jitter, capped, and never
/// shorter than a provider's `Retry-After`. `jitter` is a uniform draw in [0, 1) supplied by
/// the caller, so the schedule is testable and the offline eval stays deterministic.
pub fn retry_delay(attempt: u32, retry_after: Option<Duration>, jitter: f64) -> Duration {
    let base_ms = 100u64.saturating_mul(1u64 << attempt.min(6));
    let capped = base_ms.min(2_000);
    let delay = Duration::from_millis((capped as f64 * jitter.clamp(0.0, 1.0)) as u64);
    match retry_after {
        Some(after) if after > delay => after,
        _ => delay,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_errors_open_the_circuit_for_that_credential_only() {
        let book = HealthBook::new();
        let t = Instant::now();
        for _ in 0..OPEN_AFTER {
            book.record("openai", "org-a", CallOutcome::ProviderError, t);
        }
        assert_eq!(book.admit("openai", "org-a", t), Admission::Rejected);
        assert_eq!(book.admit("openai", "pool", t), Admission::Allowed);
        assert_eq!(book.admit("openai", "org-b", t), Admission::Allowed);
    }

    #[test]
    fn a_last_resort_claim_does_not_hold_off_the_half_open_probe_once_the_window_passes() {
        // Track R review round 3: the claim also took `admit`'s probe lease, so a provider
        // whose open window had expired stayed unavailable — to `admit` and to planning —
        // for the rest of that 20s lease, and other requests took the rationed bypass path
        // rather than probing normally.
        let book = HealthBook::new();
        let t = Instant::now();
        for _ in 0..OPEN_AFTER {
            book.record("openai", "pool", CallOutcome::ProviderError, t);
        }
        // Claimed late in the open window (BASE_OPEN is 15s), so the lease would have
        // outlived it by 19s.
        let claimed_at = t + Duration::from_secs(14);
        assert!(book.claim_last_resort_probe("openai", "pool", claimed_at));
        assert!(!book.is_available("openai", "pool", claimed_at));

        // One second later the window has passed: this is a half-open probe's moment.
        let after_window = t + BASE_OPEN + Duration::from_millis(1);
        assert!(book.is_available("openai", "pool", after_window));
        assert_eq!(book.admit("openai", "pool", after_window), Admission::Probe);
        // And that probe now holds the lease, so a second last-resort call is refused.
        assert!(!book.claim_last_resort_probe("openai", "pool", after_window));
    }

    #[test]
    fn client_errors_never_open_the_circuit() {
        // Audit A-018: one tenant's bad requests or revoked key took the provider down for all.
        let book = HealthBook::new();
        let t = Instant::now();
        for _ in 0..50 {
            book.record("openai", "pool", CallOutcome::ClientError, t);
        }
        assert_eq!(book.admit("openai", "pool", t), Admission::Allowed);
    }

    #[test]
    fn rate_limits_cool_down_without_opening() {
        let book = HealthBook::new();
        let t = Instant::now();
        book.record(
            "anthropic",
            "org-a",
            CallOutcome::RateLimited {
                retry_after: Some(Duration::from_secs(5)),
            },
            t,
        );
        assert_eq!(
            book.admit("anthropic", "org-a", t + Duration::from_secs(1)),
            Admission::Rejected
        );
        assert_eq!(
            book.admit("anthropic", "org-a", t + Duration::from_secs(6)),
            Admission::Allowed
        );
    }

    #[test]
    fn half_open_admits_one_probe_and_a_lost_probe_lease_expires() {
        // Audit A-024: a probe whose result never came back stranded the provider forever.
        let book = HealthBook::new();
        let t = Instant::now();
        for _ in 0..OPEN_AFTER {
            book.record("google", "pool", CallOutcome::ProviderError, t);
        }
        let after_open = t + BASE_OPEN + Duration::from_millis(1);
        assert_eq!(book.admit("google", "pool", after_open), Admission::Probe);
        assert_eq!(
            book.admit("google", "pool", after_open),
            Admission::Rejected
        );
        // The probe's result is lost. After the lease, another probe is allowed.
        let later = after_open + PROBE_LEASE + Duration::from_millis(1);
        assert_eq!(book.admit("google", "pool", later), Admission::Probe);
        book.record("google", "pool", CallOutcome::Success, later);
        assert_eq!(book.admit("google", "pool", later), Admission::Allowed);
    }

    #[test]
    fn a_failed_probe_reopens_for_longer() {
        let book = HealthBook::new();
        let t = Instant::now();
        for _ in 0..OPEN_AFTER {
            book.record("google", "pool", CallOutcome::ProviderError, t);
        }
        let probe_at = t + BASE_OPEN + Duration::from_millis(1);
        assert_eq!(book.admit("google", "pool", probe_at), Admission::Probe);
        book.record("google", "pool", CallOutcome::ProviderError, probe_at);
        assert!(!book.is_available("google", "pool", probe_at + BASE_OPEN));
        assert!(book.is_available(
            "google",
            "pool",
            probe_at + BASE_OPEN * 2 + Duration::from_millis(1)
        ));
    }

    #[test]
    fn a_last_resort_call_takes_the_probe_lease_while_the_circuit_is_open() {
        // Track R review: the bypass used to skip the health book entirely, so every
        // concurrent request was dispatched to a provider whose circuit was open.
        let book = HealthBook::new();
        let t = Instant::now();
        for _ in 0..OPEN_AFTER {
            book.record("google", "pool", CallOutcome::ProviderError, t);
        }
        let during_open = t + Duration::from_secs(1);
        assert_eq!(
            book.admit("google", "pool", during_open),
            Admission::Rejected
        );
        assert!(book.claim_last_resort_probe("google", "pool", during_open));
        assert!(
            !book.claim_last_resort_probe("google", "pool", during_open),
            "a second concurrent last-resort call is refused"
        );
        let after_lease = during_open + PROBE_LEASE + Duration::from_millis(1);
        assert!(book.claim_last_resort_probe("google", "pool", after_lease));
    }

    #[test]
    fn a_last_resort_probe_that_fails_does_not_re_arm_the_bypass_until_its_lease_expires() {
        // Track R review round 2: `record`'s ProviderError arm clears `probe_lease_until`
        // whenever the circuit reopens, which on this path is every failed probe. While the
        // bypass shared that field, each failure re-armed it, so sustained load made one
        // upstream call per request into a provider already known to be down.
        let book = HealthBook::new();
        let t = Instant::now();
        for _ in 0..OPEN_AFTER {
            book.record("openai", "pool", CallOutcome::ProviderError, t);
        }
        let during_open = t + Duration::from_secs(1);
        assert!(book.claim_last_resort_probe("openai", "pool", during_open));
        book.record("openai", "pool", CallOutcome::ProviderError, during_open);
        assert!(
            !book.claim_last_resort_probe("openai", "pool", during_open + Duration::from_millis(1)),
            "the next request must be refused, not sent to the provider that just failed"
        );
        let after_lease = during_open + PROBE_LEASE + Duration::from_millis(1);
        assert!(
            book.claim_last_resort_probe("openai", "pool", after_lease),
            "one probe per lease interval is still allowed"
        );
    }

    #[test]
    fn a_recovered_provider_releases_the_last_resort_ration() {
        let book = HealthBook::new();
        let t = Instant::now();
        for _ in 0..OPEN_AFTER {
            book.record("groq", "pool", CallOutcome::ProviderError, t);
        }
        let during_open = t + Duration::from_secs(1);
        assert!(book.claim_last_resort_probe("groq", "pool", during_open));
        book.record("groq", "pool", CallOutcome::Success, during_open);
        assert!(
            book.claim_last_resort_probe("groq", "pool", during_open + Duration::from_millis(1)),
            "a success clears the circuit, so nothing is being rationed any more"
        );
    }

    #[test]
    fn a_last_resort_call_still_honours_a_retry_after_cooldown() {
        let book = HealthBook::new();
        let t = Instant::now();
        book.record(
            "openai",
            "pool",
            CallOutcome::RateLimited {
                retry_after: Some(Duration::from_secs(60)),
            },
            t,
        );
        assert!(!book.claim_last_resort_probe("openai", "pool", t + Duration::from_secs(5)));
        assert!(book.claim_last_resort_probe("openai", "pool", t + Duration::from_secs(61)));
    }

    #[test]
    fn retry_delays_grow_jitter_and_honour_retry_after() {
        assert_eq!(retry_delay(0, None, 0.0), Duration::ZERO);
        assert_eq!(retry_delay(0, None, 0.999), Duration::from_millis(99));
        assert_eq!(retry_delay(3, None, 0.5), Duration::from_millis(400));
        assert_eq!(retry_delay(10, None, 0.999), Duration::from_millis(1_998));
        assert_eq!(
            retry_delay(0, Some(Duration::from_secs(3)), 0.5),
            Duration::from_secs(3)
        );
    }
}
