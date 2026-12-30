//! Shared fabric admission for trusted queue and runtime adapters.
//!
//! This is not the existing queue's dispatcher. Adapters must retain one owner
//! across replacements and route all contenders through it before relying on
//! exclusion. Keep the policy-selecting owner, turn driver and attempt outcomes
//! inside core; never hand them to application submitters.

use std::{borrow::Borrow, collections::BTreeMap, future::Future, sync::Arc, time::Duration};

use parking_lot::Mutex;
use tokio::{sync::Notify, time::Instant};

use crate::{
    config::SearchAdmission,
    lemonade::{runtime::ChatAdmission, topology::FabricClaim},
};

use super::{CancellationToken, InferenceError, InferenceResult, TimeoutClass};

#[cfg(test)]
#[path = "admission_tests.rs"]
mod tests;

/// How long a user-search stage may wait for a conflicting reservation. This
/// is a queue-wait limit, not a provider timeout or an interruption budget.
const SEARCH_WAIT: Duration = Duration::from_millis(250);
const EMBEDDING_BACKOFF: [Duration; 2] = [Duration::from_millis(100), Duration::from_millis(200)];

type Ticket = u64;

#[derive(Debug, Clone)]
enum Claims {
    Lemonade(FabricClaim),
    // Synthetic claims are only for isolated policy tests. Ordinary
    // dispatch must carry a revalidatable Lemonade binding.
    #[cfg(test)]
    Verified(std::collections::BTreeSet<crate::lemonade::topology::PhysicalFabricId>),
}

fn different_scope(left: &Claims, right: &Claims) -> bool {
    !matches!((left, right), (Claims::Lemonade(a), Claims::Lemonade(b)) if a.server() == b.server())
}

impl Claims {
    fn conflicts(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Lemonade(left), Self::Lemonade(right)) => left.conflicts_with(right),
            #[cfg(test)]
            (Self::Lemonade(exclusive), Self::Verified(pools))
            | (Self::Verified(pools), Self::Lemonade(exclusive)) => pools
                .iter()
                .any(|pool| exclusive.conflicts_with_fabric(pool)),
            #[cfg(test)]
            (Self::Verified(left), Self::Verified(right)) => !left.is_disjoint(right),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    Exclusive,
    BulkEmbedding,
    Generation,
    Search(SearchAdmission),
}

/// Only the queue view installed for this agent run can refer to its grant.
/// Jobs and tools must not keep the generation alive after the loop exits.
pub(crate) type SearchParent = std::sync::Weak<tokio::sync::Mutex<ExclusiveAttempt>>;

#[derive(Clone, Debug)]
pub(crate) struct SearchPolicy {
    pub parent: Option<SearchParent>,
    pub wait: SearchAdmission,
    pub caller: crate::search::SearchCaller,
}

impl SearchPolicy {
    pub(crate) const UNBOUND: Self = Self {
        parent: None,
        wait: SearchAdmission::Bounded,
        caller: crate::search::SearchCaller::Unbound,
    };
}

/// The typed embedding producer determines policy before a worker sees inputs.
#[derive(Clone, Debug)]
pub(crate) enum EmbeddingOrigin {
    AdHoc,
    Search(SearchPolicy),
    Bulk,
    /// Optional capacity must not stall an otherwise runnable primary.
    BulkCompanion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SearchStage {
    Semantic,
    Rerank,
}

/// Actual request shape, or the measured upper envelope for one warm POST.
/// HQ, retries and cold activation are never part of this envelope.
#[derive(Clone)]
pub(crate) struct SearchShape {
    pub stage: SearchStage,
    pub profile: crate::lemonade::LoadedProfileKey,
    pub query_bytes: usize,
    pub documents: usize,
    pub document_bytes: usize,
}

impl SearchShape {
    fn fits(&self, limit: &Self) -> bool {
        self.stage == limit.stage
            && self.profile == limit.profile
            && (1..=1024).contains(&self.query_bytes)
            && self.query_bytes <= limit.query_bytes
            && self.documents <= limit.documents.min(20)
            && self.document_bytes <= limit.document_bytes.min(16 * 1024)
            && match self.stage {
                SearchStage::Semantic => self.documents == 0 && self.document_bytes == 0,
                SearchStage::Rerank => self.documents > 0 && self.document_bytes > 0,
            }
    }
}

/// Trusted calibration input, not queue configuration. The issuer must
/// invalidate on either worker changing, even at the same model/port.
#[derive(Clone)]
pub(crate) struct WarmEstimate {
    pub envelope: SearchShape,
    pub added_stall: Duration,
    pub expires: Instant,
    pub invalidated: CancellationToken,
}

impl WarmEstimate {
    fn current(&self) -> bool {
        Instant::now() < self.expires && !self.invalidated.is_cancelled()
    }
}

struct Burst {
    armed: bool,
    stream: Ticket,
    turn: Ticket,
    estimate: WarmEstimate,
}

struct Waiter {
    chat: Option<Arc<ChatAdmission>>,
    shape: Option<SearchShape>,
    claims: Claims,
    work: Work,
    bypassed: bool,
}

enum Admission {
    Waiting,
    Granted { bypass_changed: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Activity {
    Reserved,
    Running(Ticket),
    Paused,
    Fenced(Ticket),
}

struct Entry {
    // Published only after activation. Each participant keeps its own
    // reservation, wire state, tool pause and cancellation drain.
    chat: Option<(Arc<ChatAdmission>, usize)>,
    claims: Claims,
    active_on_grant: usize,
    activity: Activity,
    // A retained reservation can span many wire requests. Only an actual
    // token opens the window; neither another turn nor a pause refunds it.
    streaming_model: Option<String>,
    charged: Duration,
    estimates: Vec<WarmEstimate>,
    burst: Option<Burst>,
}

impl Entry {
    fn charge(&mut self, estimate: Duration) -> bool {
        if self.streaming_model.is_none()
            || estimate.is_zero()
            || estimate > Duration::from_millis(25)
            || self.charged + estimate > Duration::from_millis(50)
        {
            return false;
        }
        self.charged += estimate;
        true
    }
}

#[derive(Default)]
struct State {
    next_ticket: Ticket,
    waiting: BTreeMap<Ticket, Waiter>,
    active: BTreeMap<Ticket, Entry>,
}

impl State {
    fn ticket(&mut self) -> Ticket {
        let id = self.next_ticket;
        self.next_ticket = id
            .checked_add(1)
            .expect("fabric admission ticket exhausted");
        id
    }

    fn insert_reservation(&mut self, id: Ticket, claims: Claims) {
        self.active.insert(
            id,
            Entry {
                chat: None,
                claims,
                active_on_grant: self.active.len() + 1,
                activity: Activity::Reserved,
                streaming_model: None,
                charged: Duration::ZERO,
                estimates: Vec::new(),
                burst: None,
            },
        );
    }

    fn has_burst(&self, stream: Ticket) -> bool {
        self.active
            .values()
            .any(|e| e.burst.as_ref().is_some_and(|b| b.stream == stream))
    }

    fn has_fence(&self, claims: &Claims) -> bool {
        self.active.values().any(|entry| {
            matches!(entry.activity, Activity::Fenced(_)) && entry.claims.conflicts(claims)
        })
    }

    fn is_runnable(&self, id: Ticket, waiter: &Waiter) -> bool {
        let can_share = waiter.chat.as_ref().is_some_and(|requested| {
            self.active.values().all(|entry| {
                entry.chat.as_ref().is_some_and(|(profile, capacity)| {
                    self.active.len() < *capacity && profile.compatible(requested)
                })
            })
        });
        (can_share
            || !self
                .active
                .values()
                .any(|entry| entry.claims.conflicts(&waiter.claims)))
            && !self.waiting.range(..id).any(|(_, older)| {
                older.claims.conflicts(&waiter.claims)
                    && !(waiter.work == Work::Generation
                        && older.work == Work::BulkEmbedding
                        && !older.bypassed)
            })
    }

    /// Under the same lock as ordinary admission: require exactly one
    /// conflicting holder. An older bulk ticket blocked by this same stream
    /// still owns its place at the next boundary; don't consume its bypass.
    fn try_burst(&mut self, id: Ticket) -> Option<Burst> {
        let waiter = &self.waiting[&id];
        let shape = waiter.shape.as_ref()?;
        let mut conflicts = self
            .active
            .iter()
            .filter(|(_, e)| e.claims.conflicts(&waiter.claims));
        let (&stream, entry) = conflicts.next()?;
        let Activity::Running(turn) = entry.activity else {
            return None;
        };
        if conflicts.next().is_some()
            || self.has_burst(stream)
            || different_scope(&entry.claims, &waiter.claims)
            || self.waiting.range(..id).any(|(_, older)| {
                older.claims.conflicts(&waiter.claims)
                    && !(older.work == Work::BulkEmbedding && older.claims.conflicts(&entry.claims))
            })
        {
            return None;
        }
        let estimate = entry
            .estimates
            .iter()
            .find(|e| e.current() && shape.fits(&e.envelope))?
            .clone();
        self.active
            .get_mut(&stream)?
            .charge(estimate.added_stall)
            .then_some(Burst {
                armed: false,
                stream,
                turn,
                estimate,
            })
    }

    fn try_admit(&mut self, id: Ticket) -> InferenceResult<Admission> {
        let waiter = &self.waiting[&id];
        if self.has_fence(&waiter.claims) {
            return Err(InferenceError::FabricUncertain);
        }
        if !self.is_runnable(id, waiter) {
            let Some(burst) = self.try_burst(id) else {
                return Ok(Admission::Waiting);
            };
            let waiter = self.waiting.remove(&id).expect("registered waiter");
            self.insert_reservation(id, waiter.claims);
            self.active.get_mut(&id).unwrap().burst = Some(burst);
            return Ok(Admission::Granted {
                bypass_changed: false,
            });
        }
        // Give already-pending generation first choice at the next bulk
        // boundary, independent of which future wakes first. A conflicting
        // bulk waiter can be overtaken at most once; otherwise use FIFO.
        if waiter.work == Work::BulkEmbedding
            && !waiter.bypassed
            && self
                .waiting
                .range((std::ops::Bound::Excluded(id), std::ops::Bound::Unbounded))
                .any(|(&younger_id, younger)| {
                    younger.work == Work::Generation
                        && younger.claims.conflicts(&waiter.claims)
                        && self.is_runnable(younger_id, younger)
                })
        {
            return Ok(Admission::Waiting);
        }
        let waiter = self.waiting.remove(&id).expect("registered waiter");
        let mut bypass_changed = false;
        for (_, older) in self.waiting.range_mut(..id) {
            if !older.bypassed && older.claims.conflicts(&waiter.claims) {
                older.bypassed = true;
                bypass_changed = true;
            }
        }
        self.insert_reservation(id, waiter.claims);
        Ok(Admission::Granted { bypass_changed })
    }

    fn try_awaited_child(&mut self, parent_id: Ticket, claims: Claims) -> InferenceResult<Ticket> {
        let parent = self
            .active
            .get(&parent_id)
            .ok_or(InferenceError::FabricUncertain)?;
        if self.has_fence(&parent.claims) || self.has_fence(&claims) {
            return Err(InferenceError::FabricUncertain);
        }
        if parent.activity != Activity::Paused
            || self.active.iter().any(|(&id, entry)| id != parent_id && entry.claims.conflicts(&claims))
            // Don't bypass older work that could progress independently of
            // our own reservation. Never wait on a foreign holder with the
            // parent retained: two parents could otherwise deadlock.
            || self.waiting.values().any(|waiter| {
                waiter.claims.conflicts(&claims) && !waiter.claims.conflicts(&parent.claims)
            })
        {
            return Err(InferenceError::FabricBusy);
        }
        let id = self.ticket();
        self.insert_reservation(id, claims);
        Ok(id)
    }
}

#[derive(Default)]
struct Owner {
    state: Mutex<State>,
    changed: Notify,
}

/// An optional one-way ingress gate for a retiring owner. Close is ordered
/// against reservation grant and each arm, but is not wire cancellation.
#[derive(Clone, Default)]
pub(crate) struct AdmissionGate(CancellationToken);

impl AdmissionGate {
    pub(crate) fn close(&self) {
        self.0.cancel();
    }

    pub(crate) fn check_open(&self) -> InferenceResult<()> {
        self.0
            .check_cancelled()
            .map_err(|_| InferenceError::FabricUncertain)
    }

    pub(crate) async fn closed(&self) {
        self.0.cancelled().await;
    }

    pub(crate) async fn wait_for_close(gate: Option<&Self>) {
        match gate {
            Some(gate) => gate.closed().await,
            None => std::future::pending().await,
        }
    }

    /// Hold only through the synchronous state transition, never I/O.
    pub(crate) fn permit(&self) -> InferenceResult<parking_lot::MutexGuard<'_, ()>> {
        self.0
            .dispatch_permit()
            .map_err(|_| InferenceError::FabricUncertain)
    }
}

/// One owner for all potentially overlapping serving resources in the app.
/// Cloning preserves in-flight reservations, wait order, and uncertainty fences.
#[derive(Clone, Default)]
pub(crate) struct FabricAdmission(Arc<Owner>);

pub(crate) struct StreamingTurn {
    owner: FabricAdmission,
    id: Ticket,
    turn: Ticket,
}

impl StreamingTurn {
    pub(crate) fn bind_estimates(&self, estimates: Vec<WarmEstimate>) -> bool {
        let mut state = self.owner.0.state.lock();
        let Some(entry) = state.active.get_mut(&self.id) else {
            return false;
        };
        if entry.activity != Activity::Running(self.turn) || entry.streaming_model.is_none() {
            return false;
        }
        entry.estimates = estimates;
        drop(state);
        self.owner.0.changed.notify_waiters();
        true
    }
}

impl FabricAdmission {
    #[cfg(test)]
    pub(crate) fn pending_count(&self) -> usize {
        self.0.state.lock().waiting.len()
    }

    /// Snapshot before collecting evidence. Never publish a late observation
    /// to a replacement turn, even at the same model and endpoint.
    pub(crate) fn streaming_turn(&self, claim: &FabricClaim, model: &str) -> Option<StreamingTurn> {
        let state = self.0.state.lock();
        let (&id, stream) = state.active.iter().find(|(_, entry)| {
            matches!(&entry.claims, Claims::Lemonade(current) if current == claim)
                && entry.streaming_model.as_deref() == Some(model)
        })?;
        let Activity::Running(turn) = stream.activity else {
            return None;
        };
        Some(StreamingTurn {
            owner: self.clone(),
            id,
            turn,
        })
    }

    async fn acquire(
        &self,
        claims: Claims,
        work: Work,
        cancellation: &CancellationToken,
        gate: Option<&AdmissionGate>,
    ) -> InferenceResult<Lease> {
        self.acquire_stage(claims, work, cancellation, gate, None, None)
            .await
    }

    async fn acquire_stage(
        &self,
        claims: Claims,
        work: Work,
        cancellation: &CancellationToken,
        gate: Option<&AdmissionGate>,
        shape: Option<SearchShape>,
        chat: Option<Arc<ChatAdmission>>,
    ) -> InferenceResult<Lease> {
        cancellation.check_cancelled()?;
        let id = {
            let _open = gate.map(AdmissionGate::permit).transpose()?;
            let mut state = self.0.state.lock();
            let id = state.ticket();
            state.waiting.insert(
                id,
                Waiter {
                    chat,
                    shape,
                    claims,
                    work,
                    bypassed: false,
                },
            );
            id
        };
        let _pending = Pending { owner: self, id };
        let deadline =
            (work == Work::Search(SearchAdmission::Bounded)).then(|| Instant::now() + SEARCH_WAIT);
        let sleep_until_deadline = async {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(sleep_until_deadline);
        loop {
            let changed = self.0.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            cancellation.check_cancelled()?;
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                return Err(InferenceError::TimedOut {
                    class: TimeoutClass::QueueWait,
                });
            }
            let admission = {
                // Ingress must remain open through the actual grant, not just
                // while waiting for the fabric to become available.
                let _open = gate.map(AdmissionGate::permit).transpose()?;
                self.0.state.lock().try_admit(id)?
            };
            if let Admission::Granted { bypass_changed } = admission {
                let lease = Lease {
                    _parent: None,
                    owner: self.clone(),
                    id,
                };
                // A grant can exhaust a bulk waiter's bypass, making another
                // generation ineligible and unblocking bulk on a disjoint claim.
                if bypass_changed {
                    self.0.changed.notify_waiters();
                }
                return Ok(lease);
            }
            // Try the same ordered, fence-aware grant once. Pending removes
            // the ticket on refusal; a granted lease has no queue deadline.
            if work == Work::Search(SearchAdmission::Immediate) {
                return Err(InferenceError::FabricBusy);
            }
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(cancellation.error()),
                _ = AdmissionGate::wait_for_close(gate) => return Err(InferenceError::FabricUncertain),
                _ = &mut sleep_until_deadline => return Err(InferenceError::TimedOut { class: TimeoutClass::QueueWait }),
                _ = &mut changed => {},
            }
        }
    }

    /// Run one exclusive provider attempt (including any activation). The
    /// closure is not called until admitted. It must include the entire busy
    /// lifetime, not return a still-running request/stream as its result.
    pub(crate) async fn run_exclusive<T, Fut>(
        &self,
        claim: FabricClaim,
        cancellation: &CancellationToken,
        attempt: impl FnOnce(AttemptRecovery) -> Fut,
    ) -> InferenceResult<T>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        self.run(
            Claims::Lemonade(claim),
            Work::Exclusive,
            cancellation,
            attempt,
        )
        .await
    }

    /// Acquire an exclusive claim for a transport driver that owns logical
    /// cancellation and must settle physical execution separately.
    pub(crate) async fn admit_exclusive(
        &self,
        claim: FabricClaim,
        cancellation: &CancellationToken,
    ) -> InferenceResult<ExclusiveAttempt> {
        self.admit_exclusive_with_gate(claim, cancellation, None)
            .await
    }

    pub(crate) async fn admit_exclusive_with_gate(
        &self,
        claim: FabricClaim,
        cancellation: &CancellationToken,
        gate: Option<&AdmissionGate>,
    ) -> InferenceResult<ExclusiveAttempt> {
        self.acquire(Claims::Lemonade(claim), Work::Exclusive, cancellation, gate)
            .await
            .map(ExclusiveAttempt)
    }

    pub(crate) async fn admit_chat(
        &self,
        claim: FabricClaim,
        chat: Arc<ChatAdmission>,
        cancellation: &CancellationToken,
    ) -> InferenceResult<ExclusiveAttempt> {
        self.acquire_stage(
            Claims::Lemonade(claim),
            Work::Generation,
            cancellation,
            None,
            None,
            Some(chat),
        )
        .await
        .map(ExclusiveAttempt)
    }

    /// Generation has bounded bulk bypass and arms each service request separately.
    pub(crate) async fn admit_generation(
        &self,
        claim: FabricClaim,
        cancellation: &CancellationToken,
    ) -> InferenceResult<ExclusiveAttempt> {
        self.acquire(
            Claims::Lemonade(claim),
            Work::Generation,
            cancellation,
            None,
        )
        .await
        .map(ExclusiveAttempt)
    }

    /// A sequence retains one claim for activation and its dependent requests;
    /// each on-wire exchange is armed separately within that claim.
    pub(crate) async fn admit_embedding(
        &self,
        claim: FabricClaim,
        origin: EmbeddingOrigin,
        cancellation: &CancellationToken,
    ) -> InferenceResult<ExclusiveAttempt> {
        let work = match origin {
            EmbeddingOrigin::AdHoc => Work::Exclusive,
            EmbeddingOrigin::Search(SearchPolicy {
                parent: Some(parent),
                ..
            }) => {
                cancellation.check_cancelled()?;
                let parent = parent
                    .upgrade()
                    .ok_or(InferenceError::Cancelled)?
                    .try_lock_owned()
                    .map_err(|_| InferenceError::FabricBusy)?;
                if !Arc::ptr_eq(&self.0, &parent.0.owner.0) {
                    return Err(InferenceError::FabricBusy);
                }
                // Use the actual provider claim, not the parent's placement.
                // Keep the parent locked through transport cleanup. Pi can
                // await several serial stages.
                let id = self
                    .0
                    .state
                    .lock()
                    .try_awaited_child(parent.0.id, Claims::Lemonade(claim))?;
                return Ok(ExclusiveAttempt(Lease {
                    owner: self.clone(),
                    id,
                    _parent: Some(parent),
                }));
            }
            EmbeddingOrigin::Search(ref policy) => Work::Search(policy.wait),
            EmbeddingOrigin::Bulk | EmbeddingOrigin::BulkCompanion => Work::BulkEmbedding,
        };
        let grant = self.acquire(Claims::Lemonade(claim), work, cancellation, None);
        if matches!(origin, EmbeddingOrigin::BulkCompanion) {
            // Try the same ordered bulk grant once. Dropping a waiting
            // acquire unregisters its ticket; no search/burst privileges.
            use futures::FutureExt;
            grant
                .now_or_never()
                .unwrap_or(Err(InferenceError::FabricBusy))
        } else {
            grant.await
        }
        .map(ExclusiveAttempt)
    }

    pub(crate) async fn admit_search_stage(
        &self,
        claim: FabricClaim,
        policy: SearchAdmission,
        shape: SearchShape,
        cancellation: &CancellationToken,
    ) -> InferenceResult<ExclusiveAttempt> {
        self.acquire_stage(
            Claims::Lemonade(claim),
            Work::Search(policy),
            cancellation,
            None,
            Some(shape),
            None,
        )
        .await
        .map(ExclusiveAttempt)
    }

    /// Run an application-owned user-search stage, without speculative overlap.
    /// Queue wait expiry can be mapped to explicit search-stage degradation.
    pub(crate) async fn run_user_search<T, Fut>(
        &self,
        claim: FabricClaim,
        cancellation: &CancellationToken,
        attempt: impl FnOnce(AttemptRecovery) -> Fut,
    ) -> InferenceResult<T>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        self.run(
            Claims::Lemonade(claim),
            Work::Search(SearchAdmission::Bounded),
            cancellation,
            attempt,
        )
        .await
    }

    /// Run a bounded bulk-embedding job, re-admitting on each explicitly
    /// retryable, confirmed-quiescent failure. The factory is evaluated once
    /// per admitted attempt, where the adapter can revalidate route/readiness.
    pub(crate) async fn run_bulk_embedding<T, Fut>(
        &self,
        claim: FabricClaim,
        cancellation: &CancellationToken,
        attempt: impl FnMut(AttemptRecovery) -> Fut,
    ) -> InferenceResult<T>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        self.run_bulk(Claims::Lemonade(claim), cancellation, attempt)
            .await
    }

    async fn run_bulk<T, Fut>(
        &self,
        claims: Claims,
        cancellation: &CancellationToken,
        mut attempt: impl FnMut(AttemptRecovery) -> Fut,
    ) -> InferenceResult<T>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        let mut backoffs = EMBEDDING_BACKOFF.into_iter();
        loop {
            let outcome = {
                let mut lease = self
                    .acquire(claims.clone(), Work::BulkEmbedding, cancellation, None)
                    .await?;
                lease.run(cancellation, &mut attempt).await?
            }; // Release before either returning or sleeping.
            let AttemptOutcome::RetryableQuiescent(error) = outcome else {
                return outcome.into_result();
            };
            let Some(delay) = backoffs.next() else {
                return Err(error);
            };
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(cancellation.error()),
                _ = tokio::time::sleep(delay) => {},
            }
        }
    }

    /// Retain a chat reservation across confirmed and awaited turn boundaries.
    /// Acquire profile correctness separately, before this reservation.
    pub(crate) async fn reserve_generation(
        &self,
        claim: FabricClaim,
        cancellation: &CancellationToken,
    ) -> InferenceResult<GenerationReservation> {
        self.reserve(Claims::Lemonade(claim), cancellation).await
    }

    async fn reserve(
        &self,
        claims: Claims,
        cancellation: &CancellationToken,
    ) -> InferenceResult<GenerationReservation> {
        let lease = self
            .acquire(claims, Work::Generation, cancellation, None)
            .await?;
        Ok(GenerationReservation {
            lease,
            cancellation: cancellation.clone(),
        })
    }

    async fn run<T, Fut>(
        &self,
        claims: Claims,
        work: Work,
        cancellation: &CancellationToken,
        attempt: impl FnOnce(AttemptRecovery) -> Fut,
    ) -> InferenceResult<T>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        let mut lease = self.acquire(claims, work, cancellation, None).await?;
        lease.run(cancellation, attempt).await?.into_result()
    }
}

/// Adapter's disposition of a provider attempt, independent of the logical
/// result delivered to the job. A proxy error/EOF is not in itself proof.
#[must_use]
pub(crate) enum AttemptOutcome<T> {
    /// Backend completion or quiescence is confirmed, whether success or error.
    Quiescent(InferenceResult<T>),
    /// Rejected before any possibly-sent work, including model activation.
    NotSent(InferenceError),
    /// Bulk embedding only: the adapter verified quiescence and that retry is
    /// safe. Other routes return the error without retrying.
    RetryableQuiescent(InferenceError),
    /// Work may still run remotely. Report the error, but keep a fence.
    Uncertain(InferenceError),
}

impl<T> AttemptOutcome<T> {
    fn into_result(self) -> InferenceResult<T> {
        match self {
            Self::Quiescent(result) => result,
            Self::NotSent(error) | Self::RetryableQuiescent(error) | Self::Uncertain(error) => {
                Err(error)
            }
        }
    }
}

/// Claim for an owned driver. Each sequential wire exchange has its own
/// attempt identity, but a successful exchange need not release the claim.
pub(crate) struct ExclusiveAttempt(Lease);

impl ExclusiveAttempt {
    /// Withdraw the overlap offer atomically before a load or unload. A
    /// continuation must not replace a model under another active turn.
    pub(crate) fn require_exclusive_chat(&self) -> InferenceResult<()> {
        let mut state = self.0.owner.0.state.lock();
        if state.active.len() != 1 {
            return Err(InferenceError::FabricBusy);
        }
        state.active.get_mut(&self.0.id).unwrap().chat = None;
        Ok(())
    }

    pub(crate) fn share_chat(
        &self,
        profile: Arc<ChatAdmission>,
        capacity: usize,
    ) -> InferenceResult<()> {
        let owner = &self.0.owner.0;
        let mut state = owner.state.lock();
        if state.active.len() > capacity {
            return Err(InferenceError::FabricBusy);
        }
        state.active.get_mut(&self.0.id).unwrap().chat = Some((profile, capacity));
        drop(state);
        owner.changed.notify_waiters();
        Ok(())
    }

    pub(crate) fn active_on_grant(&self) -> usize {
        self.0.owner.0.state.lock().active[&self.0.id].active_on_grant
    }

    pub(crate) fn burst_cost(&self) -> Option<Duration> {
        self.0
            .owner
            .0
            .state
            .lock()
            .active
            .get(&self.0.id)?
            .burst
            .as_ref()
            .map(|b| b.estimate.added_stall)
    }

    /// Retained generation must not resume while a search POST drains.
    pub(crate) async fn wait_for_burst(&self) -> InferenceResult<()> {
        let owner = &self.0.owner.0;
        loop {
            let changed = owner.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let state = owner.state.lock();
                let entry = state
                    .active
                    .get(&self.0.id)
                    .ok_or(InferenceError::FabricUncertain)?;
                if state.has_fence(&entry.claims) {
                    return Err(InferenceError::FabricUncertain);
                }
                if !state.has_burst(self.0.id) {
                    return Ok(());
                }
            }
            changed.await;
        }
    }

    /// Mark an exchange possibly sent. The caller must already have won
    /// dispatch eligibility against cancellation and receiver closure.
    pub(crate) fn begin_dispatch(
        &mut self,
    ) -> InferenceResult<(DispatchedExclusive<'_>, AttemptRecovery)> {
        let mut state = self.0.owner.0.state.lock();
        let entry = state
            .active
            .get(&self.0.id)
            .ok_or(InferenceError::FabricUncertain)?;
        if state.has_fence(&entry.claims) {
            return Err(InferenceError::FabricUncertain);
        }
        if let Some(burst) = &entry.burst {
            if burst.armed
                || entry.activity != Activity::Reserved
                || !burst.estimate.current()
                || !state.active.get(&burst.stream).is_some_and(|stream| {
                    stream.streaming_model.is_some()
                        && stream.activity == Activity::Running(burst.turn)
                })
            {
                return Err(InferenceError::FabricBusy);
            }
        } else if state.has_burst(self.0.id) {
            return Err(InferenceError::FabricBusy);
        }
        let (execution, recovery) = Execution::begin_locked(&self.0, &mut state);
        Ok((DispatchedExclusive(execution), recovery))
    }

    pub(crate) fn check_unfenced(&self) -> InferenceResult<()> {
        let state = self.0.owner.0.state.lock();
        let entry = state
            .active
            .get(&self.0.id)
            .ok_or(InferenceError::FabricUncertain)?;
        if state.has_fence(&entry.claims) {
            return Err(InferenceError::FabricUncertain);
        }
        Ok(())
    }

    /// The ordinary agent driver serializes model turns, including the
    /// interval from a successful wire terminal through awaited tool calls.
    pub(crate) fn set_chat_paused(&mut self, paused: bool) -> InferenceResult<()> {
        self.check_unfenced()?;
        self.0.change(if paused {
            Activity::Paused
        } else {
            Activity::Reserved
        });
        Ok(())
    }
}

/// A lost exchange invalidates the reservation. Supervised adapters can
/// retain a fence until their correlated recovery evidence arrives.
pub(crate) struct DispatchedExclusive<'a>(Execution<&'a Lease>);

impl DispatchedExclusive<'_> {
    /// Ordinary service requests have no late recovery authority. Invalidate
    /// this session on loss, without blocking independent future requests.
    pub(crate) fn release_on_uncertainty(&mut self) {
        self.0.on_drop = OnDrop::Release;
    }

    pub(crate) fn stop_streaming(&self) {
        let lease = self.0.lease;
        let mut state = lease.owner.0.state.lock();
        let entry = state.active.get_mut(&lease.id).expect("live lease");
        entry.streaming_model = None;
        entry.estimates.clear();
    }

    pub(crate) fn confirm_quiescent(mut self) {
        self.0.settle(Activity::Reserved);
    }
}

/// Held by the chat driver, not exposed as a priority token to submissions.
/// The mutable borrow across a turn or child prevents concurrent use or
/// resumption while the child is still in flight.
pub(crate) struct GenerationReservation {
    lease: Lease,
    cancellation: CancellationToken,
}

impl GenerationReservation {
    /// Span actual backend work (including activation and streaming). Only a
    /// confirmed quiescent turn creates the paused state needed by a child.
    pub(crate) async fn run_turn<T, Fut>(
        &mut self,
        turn: impl FnOnce(AttemptRecovery) -> Fut,
    ) -> InferenceResult<T>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        self.lease
            .run(&self.cancellation, turn)
            .await?
            .into_result()
    }

    /// Try one awaited embedding/rerank stage during a confirmed pause.
    /// The adapter must revalidate residency under admission and degrade
    /// rather than load a model that could disrupt the retained chat profile.
    /// No interruption allowance is granted or spent for the paused turn.
    pub(crate) async fn run_awaited_search<T, Fut>(
        &mut self,
        claim: FabricClaim,
        attempt: impl FnOnce(AttemptRecovery) -> Fut,
    ) -> InferenceResult<T>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        self.run_child(Claims::Lemonade(claim), attempt).await
    }

    async fn run_child<T, Fut>(
        &mut self,
        claims: Claims,
        attempt: impl FnOnce(AttemptRecovery) -> Fut,
    ) -> InferenceResult<T>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        self.cancellation.check_cancelled()?;
        let owner = self.lease.owner.clone();
        let id = owner
            .0
            .state
            .lock()
            .try_awaited_child(self.lease.id, claims)?;
        let mut child = Lease {
            owner,
            id,
            _parent: None,
        };
        child.run(&self.cancellation, attempt).await?.into_result()
    }
}

/// Recovery authority for one provider attempt, not for a serving scope.
/// The adapter receives it before dispatch and must retain it alongside that
/// attempt's transport identity. Dropping the handle does not clear a fence.
pub(crate) struct AttemptRecovery {
    owner: FabricAdmission,
    lease_id: Ticket,
    attempt_id: Ticket,
}

impl AttemptRecovery {
    /// A semantic event is evidence of streaming, never of quiescence.
    /// A late event cannot reopen a settled or replacement exchange.
    pub(crate) fn streaming(&self, model: Option<&str>) {
        let mut state = self.owner.0.state.lock();
        if let Some(entry) = state.active.get_mut(&self.lease_id)
            && entry.activity == Activity::Running(self.attempt_id)
            && entry.streaming_model.as_deref() != model
        {
            entry.streaming_model = model.map(str::to_owned);
            entry.estimates.clear();
            drop(state);
            self.owner.0.changed.notify_waiters();
        }
    }

    pub(crate) fn is_fenced(&self) -> bool {
        self.owner
            .0
            .state
            .lock()
            .active
            .get(&self.lease_id)
            .is_some_and(|entry| entry.activity == Activity::Fenced(self.attempt_id))
    }

    /// Clear only this attempt's installed fence, after correlated backend
    /// completion, validated idle or proven teardown of its serving tree.
    /// A call before fencing (or after the fence is gone) has no effect.
    /// Recovery racing local termination must retain the evidence and this
    /// handle until the attempt has finished or its execution was dropped.
    pub(crate) fn confirm_quiescent(&self) -> bool {
        let mut state = self.owner.0.state.lock();
        if state
            .active
            .get(&self.lease_id)
            .is_some_and(|entry| entry.activity == Activity::Fenced(self.attempt_id))
        {
            state.active.remove(&self.lease_id);
            drop(state);
            self.owner.0.changed.notify_waiters();
            true
        } else {
            false
        }
    }
}

struct Pending<'a> {
    owner: &'a FabricAdmission,
    id: Ticket,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        let removed = self.owner.0.state.lock().waiting.remove(&self.id).is_some();
        if removed {
            self.owner.0.changed.notify_waiters();
        }
    }
}

struct Lease {
    owner: FabricAdmission,
    id: Ticket,
    _parent: Option<tokio::sync::OwnedMutexGuard<ExclusiveAttempt>>,
}

impl Lease {
    fn change(&self, activity: Activity) {
        let mut state = self.owner.0.state.lock();
        let entry = state.active.get_mut(&self.id).expect("live lease");
        entry.activity = activity;
        entry.streaming_model = None;
        entry.estimates.clear();
    }

    async fn run<T, Fut>(
        &mut self,
        cancellation: &CancellationToken,
        attempt: impl FnOnce(AttemptRecovery) -> Fut,
    ) -> InferenceResult<AttemptOutcome<T>>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        let outcome = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(cancellation.error()),
            result = self.run_to_disposition(cancellation, attempt) => result?,
        };
        cancellation.check_cancelled()?;
        Ok(outcome)
    }

    async fn run_to_disposition<T, Fut>(
        &mut self,
        cancellation: &CancellationToken,
        attempt: impl FnOnce(AttemptRecovery) -> Fut,
    ) -> InferenceResult<AttemptOutcome<T>>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        cancellation.check_cancelled()?;
        let previous = {
            let state = self.owner.0.state.lock();
            let entry = state
                .active
                .get(&self.id)
                .ok_or(InferenceError::FabricUncertain)?;
            if state.has_fence(&entry.claims) {
                return Err(InferenceError::FabricUncertain);
            }
            entry.activity
        };
        cancellation.check_cancelled()?;
        // This opaque adapter may dispatch even in its synchronous factory.
        let (mut guard, recovery) = Execution::begin(&*self);
        let outcome = attempt(recovery).await;
        match &outcome {
            AttemptOutcome::Quiescent(_) | AttemptOutcome::RetryableQuiescent(_) => {
                guard.settle(Activity::Paused);
            }
            AttemptOutcome::NotSent(_) => guard.settle(previous),
            AttemptOutcome::Uncertain(_) => {}
        }
        Ok(outcome)
    }

    fn release(&self) {
        let mut state = self.owner.0.state.lock();
        if state
            .active
            .get(&self.id)
            .is_some_and(|entry| !matches!(entry.activity, Activity::Fenced(_)))
        {
            state.active.remove(&self.id);
            drop(state);
            self.owner.0.changed.notify_waiters();
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.release();
    }
}

enum OnDrop {
    Settled,
    Release,
    Fence(Ticket),
}

struct Execution<L: Borrow<Lease>> {
    lease: L,
    on_drop: OnDrop,
}

impl<L: Borrow<Lease>> Execution<L> {
    fn begin(lease: L) -> (Self, AttemptRecovery) {
        let owner = lease.borrow().owner.clone();
        Self::begin_locked(lease, &mut owner.0.state.lock())
    }

    fn begin_locked(lease: L, state: &mut State) -> (Self, AttemptRecovery) {
        let owner = lease.borrow().owner.clone();
        let lease_id = lease.borrow().id;
        let attempt_id = state.ticket();
        let entry = state.active.get_mut(&lease_id).expect("live lease");
        entry.activity = Activity::Running(attempt_id);
        if let Some(burst) = &mut entry.burst {
            burst.armed = true;
        }
        (
            Self {
                lease,
                on_drop: OnDrop::Fence(attempt_id),
            },
            AttemptRecovery {
                owner,
                lease_id,
                attempt_id,
            },
        )
    }

    fn settle(&mut self, activity: Activity) {
        // Retain the claim. Waiter eligibility changes only when the lease
        // is removed or fenced, not when execution is settled in place.
        self.lease.borrow().change(activity);
        self.on_drop = OnDrop::Settled;
    }
}

impl<L: Borrow<Lease>> Drop for Execution<L> {
    fn drop(&mut self) {
        let lease = self.lease.borrow();
        match self.on_drop {
            OnDrop::Settled => {}
            OnDrop::Release => lease.release(),
            OnDrop::Fence(attempt_id) => {
                lease.change(Activity::Fenced(attempt_id));
                lease.owner.0.changed.notify_waiters();
            }
        }
    }
}
