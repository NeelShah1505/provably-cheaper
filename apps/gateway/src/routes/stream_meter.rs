//! Metering a streamed response however its body ends.
//!
//! A streamed answer used to be metered by the code after the upstream loop inside the
//! `async_stream::stream!` generator that is the response body. A client that disconnects
//! mid-stream makes hyper drop the body, which drops the generator at whatever `.await` it
//! was parked on, so the code after the loop never ran: the provider billed the tokens,
//! Aegis recorded nothing, and the budget reservation leaked until reconciliation — which
//! rebuilds counters from usage records and so never saw the request either. Cancelling
//! an answer partway is ordinary for IDE and agent clients, and on the pooled keys it was
//! free usage the platform paid for (integration review, release 2).
//!
//! [`StreamMeter`] owns the metering instead. The generator records what it delivered in
//! [`StreamMeter::progress`] as it goes and calls [`StreamMeter::finish`] when the stream
//! ends; if the body is dropped first, `Drop` spawns the same metering with what was
//! delivered so far, flagged as a disconnect. Metering itself runs in a task of its own
//! either way, so a client that leaves while it is running — right after `[DONE]`, say —
//! cannot cancel it halfway.

use crate::types::{CacheOutcome, TokenUsage};
use std::future::Future;
use std::pin::Pin;

/// The `error_type` a usage event carries when the client left before the stream ended.
pub const CLIENT_DISCONNECTED: &str = "client_disconnected";

/// What a streamed response has delivered so far.
#[derive(Debug, Default)]
pub struct StreamProgress {
    /// Every token class the provider has reported, merged (`usage::merge_stream_usage`).
    pub usage: Option<TokenUsage>,
    /// Characters of output forwarded to the client, for estimating unreported output.
    pub output_chars: u64,
    /// Set when the upstream stream itself reported an error.
    pub stream_error: Option<String>,
    /// The cache outcome, known once the stream finished.
    pub cache_outcome: Option<CacheOutcome>,
    /// The upstream stream ended (cleanly or with an error) and everything was sent.
    pub finished: bool,
}

impl StreamProgress {
    /// The client left before the stream ended, rather than the stream failing or
    /// completing.
    pub fn disconnected(&self) -> bool {
        !self.finished && self.stream_error.is_none()
    }

    /// The usage event's `error_type`: the upstream error, the disconnect, or none.
    pub fn error_type(&self) -> Option<String> {
        self.stream_error
            .clone()
            .or_else(|| self.disconnected().then(|| CLIENT_DISCONNECTED.to_string()))
    }
}

type MeterFn = Box<dyn FnOnce(StreamProgress) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send>;

/// Meters a streamed response exactly once: at [`StreamMeter::finish`], or when dropped.
pub struct StreamMeter {
    progress: StreamProgress,
    meter: Option<MeterFn>,
}

impl StreamMeter {
    /// `meter` emits the usage event and commits the budget reservation for whatever
    /// [`StreamProgress`] it is handed.
    pub fn new<F, Fut>(meter: F) -> StreamMeter
    where
        F: FnOnce(StreamProgress) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        StreamMeter {
            progress: StreamProgress::default(),
            meter: Some(Box::new(move |progress| Box::pin(meter(progress)))),
        }
    }

    /// What has been delivered so far, for the generator to update as it goes.
    pub fn progress(&mut self) -> &mut StreamProgress {
        &mut self.progress
    }

    /// Meter the finished stream, and wait for it. The metering runs in its own task, so
    /// dropping the body while this waits — the client leaving after `[DONE]` — does not
    /// cancel it.
    pub async fn finish(mut self) {
        self.progress.finished = true;
        if let Some(meter) = self.meter.take() {
            let progress = std::mem::take(&mut self.progress);
            if let Err(e) = tokio::spawn(meter(progress)).await {
                tracing::error!(error = %e, "streamed response metering task failed");
            }
        }
    }
}

impl Drop for StreamMeter {
    fn drop(&mut self) {
        let Some(meter) = self.meter.take() else {
            return;
        };
        let progress = std::mem::take(&mut self.progress);
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(meter(progress));
            }
            // Hyper drops a response body on the runtime that served it, so this is not
            // expected; if it ever happens, it is said rather than lost silently.
            Err(_) => tracing::error!(
                "usage event lost: a streamed response's body was dropped outside a runtime"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn recorder() -> (Arc<Mutex<Vec<StreamProgress>>>, StreamMeter) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let meter = StreamMeter::new(move |progress| async move {
            sink.lock().unwrap().push(progress);
        });
        (seen, meter)
    }

    #[tokio::test]
    async fn a_finished_stream_is_metered_once_as_finished() {
        let (seen, mut meter) = recorder();
        meter.progress().output_chars = 12;
        meter.finish().await;
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert!(seen[0].finished);
        assert_eq!(seen[0].error_type(), None);
        assert_eq!(seen[0].output_chars, 12);
    }

    #[tokio::test]
    async fn a_body_dropped_mid_stream_is_still_metered_as_a_disconnect() {
        let (seen, mut meter) = recorder();
        meter.progress().output_chars = 5;
        drop(meter);
        for _ in 0..50 {
            if !seen.lock().unwrap().is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "metered exactly once");
        assert!(seen[0].disconnected());
        assert_eq!(seen[0].error_type().as_deref(), Some(CLIENT_DISCONNECTED));
        assert_eq!(seen[0].output_chars, 5);
    }

    #[test]
    fn an_upstream_error_is_not_a_disconnect() {
        let progress = StreamProgress {
            stream_error: Some("upstream_error".into()),
            ..StreamProgress::default()
        };
        assert!(!progress.disconnected());
        assert_eq!(progress.error_type().as_deref(), Some("upstream_error"));
    }
}
