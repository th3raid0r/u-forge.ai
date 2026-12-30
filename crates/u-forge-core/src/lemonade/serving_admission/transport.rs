//! Own a possibly-sent operation through completion or bounded cleanup.
//! This boundary does not infer quiescence from HTTP status, EOF, or health.

use std::{
    future::Future,
    sync::{Arc, Weak},
    task::Poll,
    time::{Duration, Instant},
};

use futures::future::BoxFuture;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken as DrainSignal;
use tracing::Instrument;

use super::ServingAdmission;
use crate::lemonade::{
    LemonadeHttpClient,
    topology::{FabricClaim, ResidentBinding},
};
use crate::{
    queue::{
        CancellationToken, InferenceError, InferenceResult,
        admission::{
            AdmissionGate, AttemptRecovery, EmbeddingOrigin, ExclusiveAttempt, SearchShape,
        },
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
        drive: impl for<'a> FnOnce(&'a mut OwnedTransport<'_, T>) -> BoxFuture<'a, InferenceResult<T>>
        + Send
        + 'static,
    ) -> InferenceResult<T> {
        self.run_owned_exclusive_with_policy(cancellation, None, drive)
            .await
    }

    /// Run on the serving owner's executor. Keep the reply receiver with the
    /// caller so the wire task observes caller runtime loss directly. The
    /// owner's gate orders retirement against grant and every wire arm.
    pub(in crate::lemonade) async fn run_owned_exclusive_on<T: Send + 'static>(
        &self,
        executor: &tokio::runtime::Handle,
        gate: AdmissionGate,
        cancellation: &CancellationToken,
        drive: impl for<'a> FnOnce(&'a mut OwnedTransport<'_, T>) -> BoxFuture<'a, InferenceResult<T>>
        + Send
        + 'static,
    ) -> InferenceResult<T> {
        self.run_owned_transport(None, cancellation, None, drive, Some((executor, gate)))
            .await
    }

    pub(crate) async fn run_owned_exclusive_with_policy<T: Send + 'static>(
        &self,
        cancellation: &CancellationToken,
        policy: Option<PolicyDispatch>,
        drive: impl for<'a> FnOnce(&'a mut OwnedTransport<'_, T>) -> BoxFuture<'a, InferenceResult<T>>
        + Send
        + 'static,
    ) -> InferenceResult<T> {
        self.run_owned_transport(None, cancellation, policy, drive, None)
            .await
    }

    /// Use the same transport lifetime and per-exchange handoff, but acquire
    /// the policy selected by the typed embedding producer.
    pub(crate) async fn run_embedding_sequence<T: Send + 'static>(
        &self,
        origin: EmbeddingOrigin,
        cancellation: &CancellationToken,
        drive: impl for<'a> FnOnce(&'a mut OwnedTransport<'_, T>) -> BoxFuture<'a, InferenceResult<T>>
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
        drive: impl for<'a> FnOnce(&'a mut OwnedTransport<'_, T>) -> BoxFuture<'a, InferenceResult<T>>
        + Send
        + 'static,
    ) -> InferenceResult<T> {
        self.run_owned_transport(Some((origin, None)), cancellation, policy, drive, None)
            .await
    }

    pub(in crate::lemonade) async fn run_retrieval_sequence<T: Send + 'static>(
        &self,
        origin: EmbeddingOrigin,
        shape: Option<SearchShape>,
        cancellation: &CancellationToken,
        drive: impl for<'a> FnOnce(&'a mut OwnedTransport<'_, T>) -> BoxFuture<'a, InferenceResult<T>>
        + Send
        + 'static,
    ) -> InferenceResult<T> {
        self.run_owned_transport(Some((origin, shape)), cancellation, None, drive, None)
            .await
    }

    async fn run_owned_transport<T: Send + 'static>(
        &self,
        embedding: Option<(EmbeddingOrigin, Option<SearchShape>)>,
        cancellation: &CancellationToken,
        policy: Option<PolicyDispatch>,
        drive: impl for<'a> FnOnce(&'a mut OwnedTransport<'_, T>) -> BoxFuture<'a, InferenceResult<T>>
        + Send
        + 'static,
        supervised: Option<(&tokio::runtime::Handle, AdmissionGate)>,
    ) -> InferenceResult<T> {
        cancellation.check_cancelled()?;
        let (executor, gate) = match supervised {
            Some((executor, gate)) => (Some(executor), Some(gate)),
            None => (None, None),
        };
        let serving = self.clone();
        let driver_token = cancellation.clone();
        let (mut finished, result) = oneshot::channel();
        // The transport task (and its claim), not the result future or worker
        // generation, owns physical execution. Receiver drop must not abort it.
        let task = async move {
            let started = Instant::now();
            let origin = embedding.as_ref().map(|(origin, _)| origin.clone());
            let admission = tokio::select! {
                biased;
                _ = finished.closed() => return,
                admission = async {
                    match (embedding, gate.as_ref()) {
                        (Some((EmbeddingOrigin::Search(intent), Some(shape))), _) if intent.caller == crate::search::SearchCaller::User =>
                            serving.owner().admit_search_stage(serving.claim(), intent.wait, shape, &driver_token).await,
                        (Some((origin, _)), _) => serving.owner().admit_embedding(serving.claim(), origin, &driver_token).await,
                        (None, Some(gate)) => serving.owner().admit_exclusive_with_gate(serving.claim(), &driver_token, Some(gate)).await,
                        (None, None) => serving.owner().admit_exclusive(serving.claim(), &driver_token).await,
                    }
                } => admission,
            };
            if let Some(origin) = origin {
                let cost = admission.as_ref().ok().and_then(ExclusiveAttempt::burst_cost);
                let reason = match (&admission, cost) {
                    (Err(_), _) => "unavailable",
                    (_, Some(_)) => "matched_warm_stage",
                    _ => "uncontended",
                };
                let claim = serving.claim();
                let (target, pools) = match &claim {
                    FabricClaim::Resident(binding) => (binding.registration(), Some(binding.fabrics())),
                    FabricClaim::ServerExclusive { server, .. } => (server.api_base(), None),
                };
                tracing::debug!(?origin, fabric = ?claim.limitation(), target, ?pools,
                    active_on_grant = admission.as_ref().map_or(0, ExclusiveAttempt::active_on_grant),
                    wait_us = started.elapsed().as_micros() as u64, reason,
                    estimated_stall_us = cost.map(|c| c.as_micros() as u64),
                    fallback = admission.is_err(), "Lemonade retrieval admission");
            }
            let mut attempt = match admission {
                Ok(attempt) => attempt,
                Err(error) => {
                    let _ = finished.send(Err(error));
                    return;
                }
            };
            let mut control = TransportControl {
                finished, cancellation: driver_token, policy, policy_claim: None,
                gate, quiescent: true,
            };
            let outcome = drive(&mut OwnedTransport {
                control: &mut control,
                attempt: &mut attempt,
            }).await;
            // Publish once, after updating admission, if the client is still
            // here. Cancellation is reported independently by the waiter.
            drop(attempt);
            if control.quiescent && let Some(claim) = control.policy_claim.take() {
                claim.confirm_completion();
            }
            drop(control.policy_claim);
            let _ = control.finished.send(outcome);
        }.instrument(tracing::debug_span!("lemonade_transport"));
        match executor {
            Some(executor) => executor.spawn(task),
            None => tokio::spawn(task),
        };
        let outcome = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(cancellation.error()),
            outcome = result => outcome.unwrap_or(Err(InferenceError::WorkerDropped)),
        };
        cancellation.check_cancelled()?;
        outcome
    }
}

#[cfg(test)]
#[derive(Clone, Copy)]
pub(in crate::lemonade) enum StopAtArm {
    Before,
    After,
}

type DispatchReceipt = parking_lot::Mutex<Option<Box<dyn FnOnce() + Send>>>;

/// A reservation retained across separately driven ordinary service exchanges.
/// The mutex belongs to this attempt, not the server. A cancelled caller can
/// leave an exchange draining, but cannot start a second one on the claim.
#[derive(Clone)]
pub(in crate::lemonade) struct ServiceSession {
    attempt: std::sync::Arc<tokio::sync::Mutex<ExclusiveAttempt>>,
    receipt: Option<Arc<DispatchReceipt>>,
    #[cfg(test)]
    pub(in crate::lemonade) stop_at_arm: Option<StopAtArm>,
    #[cfg(test)]
    pub(in crate::lemonade) exchange_started: std::sync::Arc<tokio::sync::Notify>,
    pub(in crate::lemonade) binding: Option<std::sync::Arc<ResidentBinding>>,
}

impl ServiceSession {
    pub(in crate::lemonade) fn new(attempt: ExclusiveAttempt) -> Self {
        Self {
            attempt: std::sync::Arc::new(tokio::sync::Mutex::new(attempt)),
            receipt: None,
            #[cfg(test)]
            stop_at_arm: None,
            #[cfg(test)]
            exchange_started: Default::default(),
            binding: None,
        }
    }

    pub(in crate::lemonade) async fn generation(
        serving: &ServingAdmission,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Self> {
        let started = Instant::now();
        let attempt = serving
            .owner()
            .admit_generation(serving.claim(), cancellation)
            .await?;
        tracing::debug!(
            fabric = ?serving.claim().limitation(),
            wait_us = started.elapsed().as_micros() as u64,
            "Lemonade generation admitted"
        );
        let mut session = Self::new(attempt);
        if let FabricClaim::Resident(binding) = serving.claim() {
            session.binding = Some(binding);
        }
        Ok(session)
    }

    pub(in crate::lemonade) async fn require_exclusive_chat(&self) -> InferenceResult<()> {
        self.attempt.lock().await.require_exclusive_chat()
    }

    pub(in crate::lemonade) async fn share_chat(
        &self,
        offer: crate::lemonade::runtime::ChatOffer,
    ) -> InferenceResult<()> {
        self.attempt.lock().await.share_chat(offer)
    }

    pub(in crate::lemonade) fn search_parent(&self) -> crate::queue::admission::SearchParent {
        std::sync::Arc::downgrade(&self.attempt)
    }

    pub(in crate::lemonade) async fn set_chat_paused(&self, paused: bool) -> InferenceResult<()> {
        self.attempt.lock().await.set_chat_paused(paused)
    }

    pub(in crate::lemonade) async fn verify_binding(
        &self,
        client: &LemonadeHttpClient,
        cancellation: &CancellationToken,
    ) -> InferenceResult<()> {
        if let Some(binding) = &self.binding {
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(cancellation.error()),
                result = binding.verify(client) => result?,
            }
        }
        Ok(())
    }

    /// Stage a one-shot, nonblocking publication for this request only.
    /// The caller owns it; the transport borrows it only while arming.
    pub(in crate::lemonade) fn with_dispatch_receipt(
        &self,
        publish: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self {
            receipt: Some(Arc::new(parking_lot::Mutex::new(Some(Box::new(publish))))),
            ..self.clone()
        }
    }

    /// The caller must consume and validate the complete service response.
    /// No HTTP status, health sample or logical stream event alone settles it.
    pub(in crate::lemonade) async fn request<T, W>(
        &self,
        cancellation: &CancellationToken,
        client: &LemonadeHttpClient,
        request: impl FnOnce(OnWire) -> W + Send + 'static,
    ) -> InferenceResult<T>
    where
        T: Send + 'static,
        W: Future<Output = anyhow::Result<T>> + Send,
    {
        self.exchange(cancellation, client, move |wire| {
            let response = request(wire);
            async move {
                match response.await {
                    Ok(response) => WireOutcome::TrustedCompletion(Ok(response)),
                    Err(error) => WireOutcome::Uncertain(InferenceError::provider(error)),
                }
            }
        })
        .await
    }

    pub(in crate::lemonade) async fn exchange<T, F, W>(
        &self,
        cancellation: &CancellationToken,
        client: &LemonadeHttpClient,
        dispatch: F,
    ) -> InferenceResult<T>
    where
        T: Send + 'static,
        F: FnOnce(OnWire) -> W + Send + 'static,
        W: Future<Output = WireOutcome<T>> + Send,
    {
        #[cfg(test)]
        self.exchange_started.notify_one();
        let mut attempt = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(cancellation.error()),
            attempt = self.attempt.clone().lock_owned() => attempt,
        };
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(cancellation.error()),
            result = attempt.wait_for_burst() => result?,
        }
        let (finished, result) = oneshot::channel();
        let mut control = TransportControl {
            finished,
            cancellation: cancellation.clone(),
            policy: None,
            policy_claim: None,
            gate: None,
            quiescent: true,
        };
        let resident = self
            .binding
            .clone()
            .map(|binding| (binding, client.clone()));
        let receipt = self.receipt.as_ref().map(Arc::downgrade);
        #[cfg(test)]
        let stop_at_arm = self.stop_at_arm;
        // Only the transport owns the on-wire future. Drop of the waiter
        // closes finished and selects the same bounded drain as staged calls.
        tokio::spawn(
            async move {
                let outcome = async {
                    let mut transport = OwnedTransport {
                        control: &mut control,
                        attempt: &mut attempt,
                    };
                    // A previous body or a borrowed burst can outlive the
                    // caller's profile check. Revalidate after both drains,
                    // in the task that arms the POST, while still unsent.
                    if let Some((binding, client)) = resident {
                        transport.prepare(binding.verify(&client)).await?;
                    }
                    #[cfg(test)]
                    let dispatch = {
                        let token = transport.control.cancellation.clone();
                        if matches!(stop_at_arm, Some(StopAtArm::Before)) {
                            token.cancel();
                        }
                        move |wire| {
                            // First instruction after the arm, before any adapter code.
                            if matches!(stop_at_arm, Some(StopAtArm::After)) {
                                token.cancel();
                            }
                            dispatch(wire)
                        }
                    };
                    transport
                        .exchange_inner(dispatch, ExchangeKind::Ordinary(receipt))
                        .await
                }
                .await;
                drop(attempt);
                let _ = control.finished.send(outcome);
            }
            .instrument(tracing::debug_span!("lemonade_service_exchange")),
        );
        let outcome = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(cancellation.error()),
            outcome = result => outcome.unwrap_or(Err(InferenceError::WorkerDropped)),
        };
        cancellation.check_cancelled()?;
        outcome
    }
}

struct TransportControl<T> {
    finished: oneshot::Sender<InferenceResult<T>>,
    cancellation: CancellationToken,
    policy: Option<PolicyDispatch>,
    policy_claim: Option<PossiblySentRoute>,
    gate: Option<AdmissionGate>,
    quiescent: bool,
}

pub(crate) struct OwnedTransport<'a, T> {
    control: &'a mut TransportControl<T>,
    attempt: &'a mut ExclusiveAttempt,
}

enum ExchangeKind {
    Ordinary(Option<Weak<DispatchReceipt>>),
    Staged,
}

impl<T> OwnedTransport<'_, T> {
    pub(in crate::lemonade) fn warm_only(&self) -> bool {
        self.attempt.burst_cost().is_some()
    }

    pub(crate) fn awaiting_policy_handoff(&self) -> bool {
        self.control.policy.is_some()
    }

    pub(crate) async fn prepare<U>(
        &mut self,
        read_only: impl Future<Output = InferenceResult<U>>,
    ) -> InferenceResult<U> {
        tokio::select! {
            biased;
            _ = self.control.cancellation.cancelled() => Err(self.control.cancellation.error()),
            _ = self.control.finished.closed() => Err(InferenceError::Cancelled),
            _ = AdmissionGate::wait_for_close(self.control.gate.as_ref()) => Err(InferenceError::FabricUncertain),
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
        self.exchange_inner(dispatch, ExchangeKind::Staged).await
    }

    /// Keep the reservation through the local exchange and any bounded drain.
    /// On failure, the next request asks Lemonade, not a stale local fence.
    pub(in crate::lemonade) async fn ordinary_exchange<U, Wire>(
        &mut self,
        dispatch: impl FnOnce(OnWire) -> Wire,
    ) -> InferenceResult<U>
    where
        Wire: Future<Output = WireOutcome<U>>,
    {
        self.exchange_inner(dispatch, ExchangeKind::Ordinary(None))
            .await
    }

    async fn exchange_inner<U, Wire>(
        &mut self,
        dispatch: impl FnOnce(OnWire) -> Wire,
        kind: ExchangeKind,
    ) -> InferenceResult<U>
    where
        Wire: Future<Output = WireOutcome<U>>,
    {
        let attempt = &mut self.attempt;
        let TransportControl {
            finished,
            cancellation,
            policy,
            policy_claim,
            gate,
            quiescent,
        } = &mut *self.control;
        let (mut execution, recovery) = {
            // Readiness can win select while cancellation or receiver drop is
            // racing on another thread. Order cancellation against arming under
            // the token's lock; the receiver's open observation orders its drop
            // against this same handoff. Hold neither lock nor permit over I/O.
            let _permit = cancellation.dispatch_permit()?;
            if finished.is_closed() {
                return Err(InferenceError::Cancelled);
            }
            // Retirement may close ingress on another thread, even after
            // readiness returned. Order close against this exact POST arm.
            let _open = gate.as_ref().map(AdmissionGate::permit).transpose()?;
            // Take the staged publication while cancellation is excluded.
            // A dropped waiter cannot leave a receipt-less POST behind.
            let publish = match &kind {
                ExchangeKind::Ordinary(Some(receipt)) => {
                    let receipt = receipt.upgrade().ok_or(InferenceError::Cancelled)?;
                    Some(receipt.lock().take().ok_or(InferenceError::Cancelled)?)
                }
                _ => None,
            };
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
            if let Some(publish) = publish {
                publish();
            }
            armed
        };
        if matches!(kind, ExchangeKind::Ordinary(_)) {
            execution.release_on_uncertainty();
        }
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
                            execution.stop_streaming();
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
