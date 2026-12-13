//! Owned, sequential embedding exchanges under one admission grant. A load,
//! probe, batch and its fallback singles must not acquire nested claims.

use std::{
    future::Future,
    task::Poll,
    time::{Duration, Instant},
};

use super::transport::WireOutcome;
use crate::lemonade::serving_admission::ServingAdmission;
use crate::queue::{
    CancellationToken, InferenceError, InferenceResult,
    admission::{AttemptRecovery, EmbeddingOrigin, EmbeddingReservation},
};

// Same bounded cleanup policy as the single-exchange driver. This sequence
// has no streaming sink. Reconcile the drivers at combined cutover (#145).
const DRAIN_LIMIT: Duration = Duration::from_secs(5);

pub(crate) struct EmbeddingSequence {
    attempt: EmbeddingReservation,
    cancellation: CancellationToken,
    receiver: CancellationToken,
}

struct ReceiverLifetime(CancellationToken);

impl Drop for ReceiverLifetime {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl ServingAdmission {
    pub(crate) async fn run_embedding_sequence<T, F>(
        &self,
        origin: EmbeddingOrigin,
        cancellation: &CancellationToken,
        run: impl FnOnce(EmbeddingSequence) -> F + Send + 'static,
    ) -> InferenceResult<T>
    where
        T: Send + 'static,
        F: Future<Output = InferenceResult<T>> + Send,
    {
        cancellation.check_cancelled()?;
        let serving = self.clone();
        let cancellation = cancellation.clone();
        // This local gate orders receiver drop with dispatch, without
        // cancelling the upstream bulk producer's shared parent token.
        let receiver = ReceiverLifetime(CancellationToken::new());
        let driver_receiver = receiver.0.clone();
        let driver_token = cancellation.clone();
        let (sender, result) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let started = Instant::now();
            let admission = tokio::select! {
                biased;
                _ = driver_receiver.cancelled() => return,
                admission = serving.owner().admit_embedding(serving.claim(), origin, &driver_token) => admission,
            };
            tracing::debug!(
                ?origin,
                fabric = "lemonade_exclusive",
                target = serving.claim().server().api_base(),
                active_on_grant = u8::from(admission.is_ok()),
                wait_us = started.elapsed().as_micros() as u64,
                "Lemonade embedding admission"
            );
            let outcome = match admission {
                Ok(attempt) => {
                    run(EmbeddingSequence {
                        attempt,
                        cancellation: driver_token,
                        receiver: driver_receiver,
                    })
                    .await
                }
                Err(error) => Err(error),
            };
            let _ = sender.send(outcome);
        });
        let outcome = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(cancellation.error()),
            outcome = result => outcome.unwrap_or(Err(InferenceError::WorkerDropped)),
        };
        cancellation.check_cancelled()?;
        outcome
    }
}

impl EmbeddingSequence {
    pub(crate) async fn prepare<T>(
        &self,
        f: impl Future<Output = InferenceResult<T>>,
    ) -> InferenceResult<T> {
        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => Err(self.cancellation.error()),
            _ = self.receiver.cancelled() => Err(InferenceError::Cancelled),
            result = f => result,
        }
    }

    /// The caller supplies an already-built request. The dispatch factory
    /// starts the only operation that cleanup is permitted to keep polling.
    /// On success the claim stays held, but this exact exchange is disarmed.
    pub(crate) async fn exchange<T, F>(
        &mut self,
        dispatch: impl FnOnce(AttemptRecovery) -> F,
    ) -> InferenceResult<T>
    where
        F: Future<Output = WireOutcome<T>>,
    {
        let (execution, recovery) = {
            let _parent = self.cancellation.dispatch_permit()?;
            let _receiver = self.receiver.dispatch_permit()?;
            self.attempt.begin_exchange()?
        };
        let wire = dispatch(recovery);
        let outcome = {
            tokio::pin!(wire);
            // Eligibility was committed above; cleanup never starts a new
            // exchange or publishes any response to the logical caller.
            match futures::poll!(wire.as_mut()) {
                Poll::Ready(outcome) => outcome,
                Poll::Pending => {
                    let stop = tokio::select! {
                        biased;
                        _ = self.cancellation.cancelled() => Err(self.cancellation.error()),
                        _ = self.receiver.cancelled() => Err(InferenceError::Cancelled),
                        result = wire.as_mut() => Ok(result),
                    };
                    match stop {
                        Ok(outcome) => outcome,
                        Err(error) => tokio::time::timeout(DRAIN_LIMIT, wire)
                            .await
                            .unwrap_or(WireOutcome::Uncertain(error)),
                    }
                }
            }
        };
        match outcome {
            WireOutcome::TrustedCompletion(result) => {
                execution.confirm_quiescent();
                // Return the trusted result to adapter bookkeeping. The next
                // prepare/dispatch (if any) still observes cancel/drop first.
                result
            }
            WireOutcome::Uncertain(error) => Err(error),
        }
    }
}
