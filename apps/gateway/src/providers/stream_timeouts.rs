//! Time limits on a streaming upstream call (audit A-016).
//!
//! A non-streaming call has one answer, so one whole-request timeout bounds it, and that
//! is still what [`super::Provider::chat`] takes. Streams used to get the same treatment,
//! and it was wrong: a reqwest `.timeout()` covers the response *body*, so every stream
//! that ran longer than `AEGIS_PROVIDER_TIMEOUT_SECS` (30 s) was cut off mid-answer. That
//! is a long code generation, a detailed report, anything a reasoning model writes after
//! thinking. A stream is bounded in three phases instead ([`StreamTimeouts`]):
//!
//! | Phase | Limit | Default |
//! |-------|-------|---------|
//! | Until the response headers arrive | `response`: the existing provider timeout | 30 s; 120 s for reasoning models |
//! | Any silence once the body has started, the wait for its first byte included | `idle`: `AEGIS_STREAM_IDLE_TIMEOUT_SECS` | 60 s; never less than the reasoning timeout for reasoning models |
//! | The whole exchange, however steadily it flows | `max`: `AEGIS_STREAM_MAX_SECS` | 900 s |
//!
//! A stream that hits `idle` or `max` ends with an [`AegisError::StreamTimeout`] item. It
//! never simply ends: a clean end is what tells the routes the answer is complete, so they
//! cache it and close it as finished. An error tells them it is not.
//!
//! One route-level limit sits on top of these. While a later fallback candidate exists,
//! `open_stream_with_fallback` holds a candidate's first chunk to `response` from dispatch,
//! as the old whole-exchange timeout did, so a candidate that never starts answering is
//! failed over while the next one still fits inside the request deadline. The last
//! candidate has nothing to fail over to, so its first chunk gets the full `idle` window.
//!
//! # The outer request deadline does not cover a stream's body
//!
//! `tower_http`'s `TimeoutLayer` (`AEGIS_REQUEST_DEADLINE_SECS`, 180 s, in `router.rs`)
//! races the handler's *response future* against a timer. That future resolves the moment
//! the handler returns its `Response`, which for a stream is as soon as a fallback
//! candidate has opened. hyper polls the body afterwards, outside that race. So the
//! deadline bounds opening a stream, fallback chain and first-chunk gate included, and
//! nothing after it. These limits are the only ones a stream's body has.

use crate::error::{AegisError, Result, StreamLimit};
use futures::{Stream, StreamExt};
use std::time::Duration;
use tokio::time::Instant;

/// The time limits for one streaming call. See the module docs for what each one bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamTimeouts {
    /// Until the response headers arrive: connecting, sending, and the provider starting
    /// to answer. The existing provider timeout.
    pub response: Duration,
    /// The longest silence allowed once the body has started, the wait for its first
    /// byte included. A stalled connection fails here instead of holding the client, and
    /// a billable request, open.
    pub idle: Duration,
    /// The ceiling on the whole exchange, measured from dispatch.
    pub max: Duration,
}

/// Enforce `timeouts.idle` between the items of `inner`, and `timeouts.max` on all of it.
///
/// `started` is when the call was dispatched, so `max` covers the wait for the response
/// headers too. When a limit fires, the stream yields one [`AegisError::StreamTimeout`]
/// and ends, dropping `inner`. That closes the upstream connection instead of leaving the
/// provider generating, and billing, into the void.
///
/// The stream also ends after the first error `inner` yields. Every stream guarded here
/// is a transport stream, where an error is terminal. And a reqwest body that has timed
/// out fails again on every later poll instead of ending, so a consumer that did not stop
/// at the first error would spin on it.
pub fn enforce<S, T>(
    inner: S,
    timeouts: StreamTimeouts,
    started: Instant,
) -> impl Stream<Item = Result<T>> + Send + 'static
where
    S: Stream<Item = Result<T>> + Send + 'static,
    T: Send + 'static,
{
    // `None` when the ceiling is too far away to represent, which is no ceiling at all;
    // the waits below are relative for the same reason, so no limit can overflow.
    let deadline = started.checked_add(timeouts.max);
    async_stream::stream! {
        let mut inner = Box::pin(inner);
        loop {
            let left = deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
            // Checked before polling: a backlog that is always ready would otherwise run
            // past the ceiling, because a zero-length wait still takes a ready item.
            if left == Some(Duration::ZERO) {
                yield Err(cut_off(StreamLimit::MaxDuration, timeouts.max));
                break;
            }
            let (wait, limit, configured) = match left {
                Some(left) if left <= timeouts.idle => {
                    (left, StreamLimit::MaxDuration, timeouts.max)
                }
                _ => (timeouts.idle, StreamLimit::Idle, timeouts.idle),
            };
            match tokio::time::timeout(wait, inner.next()).await {
                Ok(Some(Ok(item))) => yield Ok(item),
                Ok(Some(Err(e))) => {
                    yield Err(e);
                    break;
                }
                Ok(None) => break,
                Err(_elapsed) => {
                    yield Err(cut_off(limit, configured));
                    break;
                }
            }
        }
    }
}

fn cut_off(limit: StreamLimit, configured: Duration) -> AegisError {
    AegisError::StreamTimeout {
        limit,
        secs: configured.as_secs(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Paused time throughout: the runtime jumps straight to the next timer whenever every
    // task is waiting, so minutes of simulated streaming take microseconds and every
    // boundary is exact.

    fn limits(idle_secs: u64, max_secs: u64) -> StreamTimeouts {
        StreamTimeouts {
            response: Duration::from_secs(30),
            idle: Duration::from_secs(idle_secs),
            max: Duration::from_secs(max_secs),
        }
    }

    /// `count` items, the first after `gap` and each later one `gap` after the last.
    fn paced(count: u32, gap: Duration) -> impl Stream<Item = Result<u32>> + Send + 'static {
        futures::stream::iter(0..count).then(move |i| async move {
            tokio::time::sleep(gap).await;
            Ok(i)
        })
    }

    /// Run a guarded stream to its end, keeping the items and when the error came.
    async fn run(
        stream: impl Stream<Item = Result<u32>> + Send + 'static,
    ) -> (Vec<u32>, Option<(AegisError, Duration)>) {
        let started = Instant::now();
        let mut stream = Box::pin(stream);
        let mut items = Vec::new();
        let mut error = None;
        while let Some(item) = stream.next().await {
            match item {
                Ok(i) => items.push(i),
                Err(e) => {
                    assert!(error.is_none(), "at most one error, then the stream ends");
                    error = Some((e, started.elapsed()));
                }
            }
        }
        (items, error)
    }

    fn limit_of(error: &AegisError) -> StreamLimit {
        match error {
            AegisError::StreamTimeout { limit, .. } => *limit,
            other => panic!("expected a stream timeout, got {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a016_a_steady_stream_is_never_cut_however_long_it_runs_within_the_ceiling() {
        // Ten minutes of output, one item every ten seconds: far past any provider
        // timeout, never idle for long, inside the fifteen-minute ceiling.
        let started = Instant::now();
        let (items, error) = run(enforce(
            paced(60, Duration::from_secs(10)),
            limits(60, 900),
            started,
        ))
        .await;
        assert!(error.is_none(), "{error:?}");
        assert_eq!(items.len(), 60);
    }

    #[tokio::test(start_paused = true)]
    async fn a016_a_stream_that_goes_quiet_ends_with_an_idle_timeout_error() {
        let started = Instant::now();
        let stalled = paced(2, Duration::from_secs(1)).chain(futures::stream::pending());
        let (items, error) = run(enforce(stalled, limits(60, 900), started)).await;

        assert_eq!(
            items,
            vec![0, 1],
            "everything before the stall is delivered"
        );
        let (error, at) = error.expect("a stall must end in an error, never a clean end");
        assert_eq!(limit_of(&error), StreamLimit::Idle);
        assert_eq!(
            at,
            Duration::from_secs(2 + 60),
            "cut exactly one idle window after the last item"
        );
        assert!(error.to_string().contains("60s"), "{error}");
    }

    #[tokio::test(start_paused = true)]
    async fn a016_the_wait_for_the_first_item_is_bounded_too() {
        let started = Instant::now();
        let silent = futures::stream::pending::<Result<u32>>();
        let (items, error) = run(enforce(silent, limits(60, 900), started)).await;
        assert!(items.is_empty());
        let (error, at) = error.expect("error");
        assert_eq!(limit_of(&error), StreamLimit::Idle);
        assert_eq!(at, Duration::from_secs(60));
    }

    #[tokio::test(start_paused = true)]
    async fn a016_a_stream_past_its_ceiling_is_cut_even_while_data_flows() {
        // An item every seven seconds, forever: never idle, so only the ceiling can end
        // it. (Seven, so that no item lands exactly on the 900 s boundary.)
        let started = Instant::now();
        let endless = paced(u32::MAX, Duration::from_secs(7));
        let (items, error) = run(enforce(endless, limits(60, 900), started)).await;

        let (error, at) = error.expect("the ceiling must end an endless stream");
        assert_eq!(limit_of(&error), StreamLimit::MaxDuration);
        assert_eq!(at, Duration::from_secs(900));
        assert_eq!(
            items.len(),
            900 / 7,
            "every item that arrived inside the ceiling"
        );
        assert!(error.to_string().contains("900s"), "{error}");
    }

    #[tokio::test(start_paused = true)]
    async fn a016_the_ceiling_counts_from_dispatch_not_from_the_first_item() {
        // The call was dispatched 890 s ago (time spent waiting for headers counts), so
        // only 10 s of the ceiling remain.
        let started = Instant::now();
        tokio::time::advance(Duration::from_secs(890)).await;
        let (_, error) = run(enforce(
            paced(u32::MAX, Duration::from_secs(1)),
            limits(60, 900),
            started,
        ))
        .await;
        let (error, at) = error.expect("error");
        assert_eq!(limit_of(&error), StreamLimit::MaxDuration);
        assert_eq!(at, Duration::from_secs(10));
    }

    #[tokio::test(start_paused = true)]
    async fn a016_an_always_ready_backlog_cannot_run_past_the_ceiling() {
        let started = Instant::now();
        tokio::time::advance(Duration::from_secs(900)).await;
        let backlog = futures::stream::iter((0..1_000).map(Ok));
        let (items, error) = run(enforce(backlog, limits(60, 900), started)).await;
        assert!(
            items.is_empty(),
            "nothing is delivered once the ceiling has passed"
        );
        assert_eq!(limit_of(&error.expect("error").0), StreamLimit::MaxDuration);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_that_ends_cleanly_is_passed_through_untouched() {
        let started = Instant::now();
        let (items, error) = run(enforce(
            futures::stream::iter((0..5).map(Ok)),
            limits(60, 900),
            started,
        ))
        .await;
        assert_eq!(items, vec![0, 1, 2, 3, 4]);
        assert!(error.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn the_stream_ends_after_the_first_upstream_error() {
        // A timed-out reqwest body fails on every poll and never ends by itself.
        let started = Instant::now();
        let failing = futures::stream::iter(vec![Ok(1), Err(AegisError::Internal("x".into()))])
            .chain(futures::stream::repeat_with(|| {
                Err(AegisError::Internal("again".into()))
            }));
        let (items, error) = run(enforce(failing, limits(60, 900), started)).await;
        assert_eq!(items, vec![1]);
        assert!(matches!(error, Some((AegisError::Internal(ref m), _)) if m == "x"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_ceiling_too_large_to_represent_is_no_ceiling_rather_than_a_panic() {
        let started = Instant::now();
        let mut huge = limits(60, 0);
        huge.max = Duration::MAX;
        let (items, error) = run(enforce(paced(3, Duration::from_secs(1)), huge, started)).await;
        assert_eq!(items, vec![0, 1, 2]);
        assert!(error.is_none());
    }
}
