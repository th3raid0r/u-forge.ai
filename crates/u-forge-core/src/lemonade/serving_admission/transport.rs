//! Own a possibly-sent operation through completion or bounded cleanup.
//! This boundary does not infer quiescence from HTTP status, EOF, or health.

use std::{
    future::Future,
    task::Poll,
    time::{Duration, Instant},
};

use futures::future::BoxFuture;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken as DrainSignal;
use tracing::Instrument;

use super::ServingAdmission;
use crate::{
    queue::{
        CancellationToken, InferenceError, InferenceResult,
        admission::{AttemptRecovery, EmbeddingOrigin, ExclusiveAttempt},
    },
    routing_activation::{
        AdmittedProfile, HandoffFailed, PossiblySentRoute, PreparedRoute, ProfileGeneration,
    },
};

/// Bind a revocable policy claim to identity supplied by the exact adapter,
/// rather than the route the policy caller expected it to use.
pub(crate) struct PolicyDispatch {
    pub(crate) prepared: PreparedRoute,
    pub(crate) target_id: String,
    pub(crate) generation: ProfileGeneration,
}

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
        self.run_owned_exclusive(cancellation, move |session| {
            Box::pin(async move {
                let dispatch = session.prepare(async { prepare().await?.await }).await?;
                session.exchange(dispatch).await
            })
        })
        .await
    }

    /// Hold one exclusive claim through sequential prepared exchanges. The
    /// adapter may do read-only preparation between exchanges, but each
    /// possibly-sent mutation or inference needs its own `exchange` handoff.
    pub(crate) async fn run_owned_exclusive<T: Send + 'static>(
        &self,
        cancellation: &CancellationToken,
        drive: impl for<'a> FnOnce(&'a mut OwnedTransport<T>) -> BoxFuture<'a, InferenceResult<T>>
        + Send
        + 'static,
    ) -> InferenceResult<T> {
        self.run_owned_exclusive_with_policy(cancellation, None, drive)
            .await
    }

    pub(crate) async fn run_owned_exclusive_with_policy<T: Send + 'static>(
        &self,
        cancellation: &CancellationToken,
        policy: Option<PolicyDispatch>,
        drive: impl for<'a> FnOnce(&'a mut OwnedTransport<T>) -> BoxFuture<'a, InferenceResult<T>>
        + Send
        + 'static,
    ) -> InferenceResult<T> {
        self.run_owned_transport(None, cancellation, policy, drive)
            .await
    }

    /// Use the same transport lifetime and per-exchange handoff, but acquire
    /// the policy selected by the typed embedding producer.
    pub(crate) async fn run_embedding_sequence<T: Send + 'static>(
        &self,
        origin: EmbeddingOrigin,
        cancellation: &CancellationToken,
        drive: impl for<'a> FnOnce(&'a mut OwnedTransport<T>) -> BoxFuture<'a, InferenceResult<T>>
        + Send
        + 'static,
    ) -> InferenceResult<T> {
        self.run_embedding_sequence_with_policy(origin, cancellation, None, drive)
            .await
    }

    pub(crate) async fn run_embedding_sequence_with_policy<T: Send + 'static>(
        &self,
        origin: EmbeddingOrigin,
        cancellation: &CancellationToken,
        policy: Option<PolicyDispatch>,
        drive: impl for<'a> FnOnce(&'a mut OwnedTransport<T>) -> BoxFuture<'a, InferenceResult<T>>
        + Send
        + 'static,
    ) -> InferenceResult<T> {
        self.run_owned_transport(Some(origin), cancellation, policy, drive)
            .await
    }

    async fn run_owned_transport<T: Send + 'static>(
        &self,
        embedding: Option<EmbeddingOrigin>,
        cancellation: &CancellationToken,
        policy: Option<PolicyDispatch>,
        drive: impl for<'a> FnOnce(&'a mut OwnedTransport<T>) -> BoxFuture<'a, InferenceResult<T>>
        + Send
        + 'static,
    ) -> InferenceResult<T> {
        cancellation.check_cancelled()?;
        let serving = self.clone();
        let driver_token = cancellation.clone();
        let (mut finished, result) = oneshot::channel();
        // The transport task (and its claim), not the result future or worker
        // generation, owns physical execution. Receiver drop must not abort it.
        tokio::spawn(async move {
            let started = Instant::now();
            let admission = tokio::select! {
                biased;
                _ = finished.closed() => return,
                admission = async {
                    match embedding {
                        Some(origin) => serving.owner().admit_embedding(serving.claim(), origin, &driver_token).await,
                        None => serving.owner().admit_exclusive(serving.claim(), &driver_token).await,
                    }
                } => admission,
            };
            if let Some(origin) = embedding {
                tracing::debug!(?origin, fabric = "lemonade_exclusive", target = serving.claim().server().api_base(),
                    active_on_grant = u8::from(admission.is_ok()), wait_us = started.elapsed().as_micros() as u64,
                    "Lemonade embedding admission");
            }
            let attempt = match admission {
                Ok(attempt) => attempt,
                Err(error) => {
                    let _ = finished.send(Err(error));
                    return;
                }
            };
            let mut session = OwnedTransport {
                finished, cancellation: driver_token, attempt, policy, policy_claim: None,
                quiescent: true,
            };
            let outcome = drive(&mut session).await;
            // Publish once, after updating admission, if the client is still
            // here. Cancellation is reported independently by the waiter.
            drop(session.attempt);
            if session.quiescent && let Some(claim) = session.policy_claim.take() {
                claim.confirm_completion();
            }
            drop(session.policy_claim);
            let _ = session.finished.send(outcome);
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

pub(crate) struct OwnedTransport<T> {
    finished: oneshot::Sender<InferenceResult<T>>,
    cancellation: CancellationToken,
    attempt: ExclusiveAttempt,
    policy: Option<PolicyDispatch>,
    policy_claim: Option<PossiblySentRoute>,
    quiescent: bool,
}

impl<T> OwnedTransport<T> {
    pub(crate) fn awaiting_policy_handoff(&self) -> bool {
        self.policy.is_some()
    }

    pub(crate) async fn prepare<U>(
        &mut self,
        read_only: impl Future<Output = InferenceResult<U>>,
    ) -> InferenceResult<U> {
        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => Err(self.cancellation.error()),
            _ = self.finished.closed() => Err(InferenceError::Cancelled),
            ready = read_only => ready,
        }
    }

    pub(crate) async fn exchange<U, Wire>(
        &mut self,
        dispatch: impl FnOnce(OnWire) -> Wire,
    ) -> InferenceResult<U>
    where
        Wire: Future<Output = WireOutcome<U>>,
    {
        let Self {
            finished,
            cancellation,
            attempt,
            policy,
            policy_claim,
            quiescent,
        } = self;
        let (execution, recovery) = {
            // Readiness can win select while cancellation or receiver drop is
            // racing on another thread. Order cancellation against arming under
            // the token's lock; the receiver's open observation orders its drop
            // against this same handoff. Hold neither lock nor permit over I/O.
            let _permit = cancellation.dispatch_permit()?;
            if finished.is_closed() {
                return Err(InferenceError::Cancelled);
            }
            let armed = match policy.take() {
                Some(PolicyDispatch {
                    prepared,
                    target_id,
                    generation,
                }) => {
                    let admitted = AdmittedProfile {
                        target_id: &target_id,
                        generation,
                    };
                    let (claim, armed) = prepared
                        .first_handoff(admitted, || attempt.begin_dispatch())
                        .map_err(handoff_error)?;
                    *policy_claim = Some(claim);
                    armed
                }
                None => match policy_claim {
                    Some(claim) => claim
                        .next_handoff(|| attempt.begin_dispatch())
                        .map_err(handoff_error)?,
                    None => attempt.begin_dispatch()?,
                },
            };
            *quiescent = false;
            armed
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
        let result = match outcome {
            WireOutcome::TrustedCompletion(result) => {
                execution.confirm_quiescent();
                *quiescent = true;
                result
            }
            WireOutcome::Uncertain(error) => Err(error),
        };
        // Prevent a sequence from treating a drained success as permission to
        // continue after its caller has gone away.
        cancellation.check_cancelled()?;
        if finished.is_closed() {
            return Err(InferenceError::Cancelled);
        }
        result
    }
}

fn handoff_error(error: HandoffFailed<InferenceError>) -> InferenceError {
    match error {
        HandoffFailed::Revoked => InferenceError::Superseded,
        HandoffFailed::ProfileMismatch => {
            InferenceError::provider("admitted profile differs from the routing decision")
        }
        HandoffFailed::NotArmed(error) => error,
    }
}

#[cfg(test)]
#[path = "transport_tests.rs"]
mod tests;
