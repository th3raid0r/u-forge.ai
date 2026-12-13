//! Own a possibly-sent operation through completion or bounded cleanup.
//! This boundary does not infer quiescence from HTTP status, EOF, or health.

use std::{future::Future, task::Poll, time::Duration};

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken as DrainSignal;
use tracing::Instrument;

use super::ServingAdmission;
use crate::queue::{
    CancellationToken, InferenceError, InferenceResult,
    admission::{AttemptRecovery, ExclusiveAttempt},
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
    /// `prepare` and its returned readiness future hold the reservation, but
    /// must not dispatch. Put any wait for a *known local* first-send barrier
    /// in readiness, not in the dispatch factory or its future. Readiness
    /// yields the factory only when the exchange becomes eligible to dispatch.
    /// An opaque transport is possibly sent from handoff, including its
    /// synchronous factory. Its future must own the entire busy lifetime,
    /// never returning a live stream or starting replacement work in drain.
    pub(crate) async fn run_exclusive_transport<T, Prepare, Ready, Dispatch, Wire>(
        &self,
        cancellation: &CancellationToken,
        prepare: impl FnOnce() -> Prepare + Send + 'static,
    ) -> InferenceResult<T>
    where
        T: Send + 'static,
        Prepare: Future<Output = InferenceResult<Ready>> + Send,
        Ready: Future<Output = InferenceResult<Dispatch>> + Send,
        Dispatch: FnOnce(OnWire) -> Wire + Send,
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
                Ok(attempt) => drive_wire(&mut finished, &driver_token, prepare, attempt).await,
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

async fn drive_wire<T, Prepare, Ready, Dispatch, Wire>(
    finished: &mut oneshot::Sender<InferenceResult<T>>,
    cancellation: &CancellationToken,
    prepare: impl FnOnce() -> Prepare,
    attempt: ExclusiveAttempt,
) -> InferenceResult<T>
where
    Prepare: Future<Output = InferenceResult<Ready>>,
    Ready: Future<Output = InferenceResult<Dispatch>>,
    Dispatch: FnOnce(OnWire) -> Wire,
    Wire: Future<Output = WireOutcome<T>>,
{
    let dispatch = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return Err(cancellation.error()),
        _ = finished.closed() => return Err(InferenceError::Cancelled),
        ready = async { prepare().await?.await } => ready?,
    };
    let (execution, recovery) = {
        // Readiness can win select while cancellation or receiver drop is
        // racing on another thread. Order cancellation against arming under
        // the token's lock; the receiver's open observation orders its drop
        // against this same handoff. Hold neither lock nor permit over I/O.
        let _permit = cancellation.dispatch_permit()?;
        if finished.is_closed() {
            return Err(InferenceError::Cancelled);
        }
        attempt.begin_dispatch()
    };
    let discard_output = DrainSignal::new();
    let outcome = {
        let wire = dispatch(OnWire {
            discard_output: discard_output.clone(),
            recovery,
        });
        tokio::pin!(wire);
        // Hand off now that eligibility is committed. Never first poll the
        // opaque exchange in cleanup; only further polls belong to drain.
        match futures::poll!(wire.as_mut()) {
            Poll::Ready(outcome) => outcome,
            Poll::Pending => {
                let interrupted = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => Err(cancellation.error()),
                    _ = finished.closed() => Err(InferenceError::Cancelled),
                    outcome = &mut wire => Ok(outcome),
                };
                match interrupted {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        discard_output.cancel();
                        match tokio::time::timeout(DRAIN_LIMIT, wire).await {
                            Ok(outcome) => outcome,
                            Err(_) => WireOutcome::Uncertain(error),
                        }
                    }
                }
            }
        }
    }; // Tear down the local exchange before settling (or fencing) execution.
    match outcome {
        WireOutcome::TrustedCompletion(result) => {
            execution.confirm_quiescent();
            result
        }
        WireOutcome::Uncertain(error) => Err(error),
    }
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;
