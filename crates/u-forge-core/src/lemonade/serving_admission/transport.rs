//! Own a possibly-sent operation through completion or bounded cleanup.
//! This boundary does not infer quiescence from HTTP status, EOF, or health.

use std::{
    future::{Future, poll_fn},
    time::Duration,
};

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken as DrainSignal;
use tracing::Instrument;

use super::ServingAdmission;
use crate::queue::{
    CancellationToken, InferenceError, InferenceResult,
    admission::{AttemptOutcome, AttemptRecovery},
};

// A cleanup bound, not a request deadline or an overlap allowance.
const DRAIN_LIMIT: Duration = Duration::from_secs(5);

/// Evidence supplied only by the trusted route adapter, not a queue submitter.
/// A transport must validate its own terminal protocol before claiming
/// completion, even if the service returned a result or stopped forwarding.
pub(crate) enum WireOutcome<T> {
    TrustedCompletion(InferenceResult<T>),
    Uncertain(InferenceError),
}

pub(crate) struct OnWire {
    /// Stop publishing to the client (including blocked sends) and drain the
    /// same operation. Do not use this signal to abandon the response body.
    pub(crate) discard_output: DrainSignal,
    /// Retain with the exact on-wire operation for correlated late completion
    /// or proof that its entire owned serving tree stopped. This is not a
    /// scope-wide reset; ownership flags, router PID/exit and health are not proof.
    pub(crate) recovery: AttemptRecovery,
}

impl ServingAdmission {
    /// Run one exclusive operation, such as a single activation or request.
    /// `prepare` may validate/build but must not dispatch serving work. The
    /// returned function runs one owned transport exchange, including the busy
    /// lifetime; it may not return a live stream or start replacement work
    /// during drain. All execution must be owned by its returned future.
    pub(crate) async fn run_exclusive_transport<T, Prepared, Prepare, Wire>(
        &self,
        cancellation: &CancellationToken,
        prepare: impl FnOnce() -> Prepare + Send + 'static,
    ) -> InferenceResult<T>
    where
        T: Send + 'static,
        Prepare: Future<Output = InferenceResult<Prepared>> + Send,
        Prepared: FnOnce(OnWire) -> Wire + Send,
        Wire: Future<Output = WireOutcome<T>> + Send,
    {
        cancellation.check_cancelled()?;
        let serving = self.clone();
        let driver_token = cancellation.clone();
        let (mut finished, result) = oneshot::channel();
        // The transport task (and its claim), not the result future or worker
        // generation, owns physical execution. Receiver drop must not abort it.
        tokio::spawn(async move {
            let admission = tokio::select! {
                biased;
                _ = finished.closed() => return,
                admission = serving.owner().admit_exclusive(serving.claim(), &driver_token) => admission,
            };
            let outcome = match admission {
                Ok(attempt) => attempt.run_to_disposition(&driver_token, |recovery| {
                    drive_wire(&mut finished, &driver_token, prepare, recovery)
                }).await,
                Err(error) => Err(error),
            };
            // Publish once, after updating admission, if the client is still
            // here. Cancellation is reported independently by the waiter.
            let _ = finished.send(outcome);
        }.instrument(tracing::debug_span!("lemonade_transport")));
        let outcome = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(cancellation.error()),
            outcome = result => outcome.unwrap_or(Err(InferenceError::WorkerDropped)),
        };
        cancellation.check_cancelled()?;
        outcome
    }
}

async fn drive_wire<T, Prepared, Prepare, Wire>(
    finished: &mut oneshot::Sender<InferenceResult<T>>,
    cancellation: &CancellationToken,
    prepare: impl FnOnce() -> Prepare,
    recovery: AttemptRecovery,
) -> AttemptOutcome<T>
where
    Prepare: Future<Output = InferenceResult<Prepared>>,
    Prepared: FnOnce(OnWire) -> Wire,
    Wire: Future<Output = WireOutcome<T>>,
{
    let prepared = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return AttemptOutcome::NotSent(cancellation.error()),
        _ = finished.closed() => return AttemptOutcome::NotSent(InferenceError::Cancelled),
        prepared = async { prepare().await } => match prepared {
            Ok(prepared) => prepared,
            Err(error) => return AttemptOutcome::NotSent(error),
        },
    };
    let discard_output = DrainSignal::new();
    let control = OnWire {
        discard_output: discard_output.clone(),
        recovery,
    };
    // Keep construction of the exchange lazy too. A cancellation that wins
    // before the first poll must not cause a new send in the cleanup path.
    let wire = async {
        // Recheck in case the logical token changed on another thread after
        // select polled it. Once the factory is entered, treat dispatch as possible.
        match cancellation.check_cancelled() {
            Ok(()) => disposition(prepared(control).await),
            Err(error) => AttemptOutcome::NotSent(error),
        }
    };
    tokio::pin!(wire);
    let mut started = false;
    let interrupted = tokio::select! {
        biased;
        _ = cancellation.cancelled() => cancellation.error(),
        _ = finished.closed() => InferenceError::Cancelled,
        outcome = poll_fn(|cx| {
            started = true;
            wire.as_mut().poll(cx)
        }) => return outcome,
    };
    if !started {
        return AttemptOutcome::NotSent(interrupted);
    }

    discard_output.cancel();
    match tokio::time::timeout(DRAIN_LIMIT, wire).await {
        Ok(outcome) => outcome,
        Err(_) => AttemptOutcome::Uncertain(interrupted),
    }
}

fn disposition<T>(outcome: WireOutcome<T>) -> AttemptOutcome<T> {
    match outcome {
        WireOutcome::TrustedCompletion(result) => AttemptOutcome::Quiescent(result),
        WireOutcome::Uncertain(error) => AttemptOutcome::Uncertain(error),
    }
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;
