//! Shared fabric admission for trusted queue and runtime adapters.
//!
//! This is not the existing queue's dispatcher. Adapters must retain one owner
//! across replacements and route all contenders through it before relying on
//! exclusion. No application submitter supplies a priority or physical claim.

use std::{collections::BTreeMap, future::Future, sync::Arc, time::Duration};

use parking_lot::Mutex;
use tokio::{sync::Notify, time::Instant};

use crate::lemonade::topology::FabricClaim;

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
    // No production adapter currently proves placement and cross-target
    // independence. Test the scheduler without treating inventory as proof.
    #[cfg(test)]
    Verified(std::collections::BTreeSet<crate::lemonade::topology::PhysicalFabricId>),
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
    UserSearch,
}

struct Waiter {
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
    Running,
    Paused,
    Fenced,
}

struct Entry {
    claims: Claims,
    activity: Activity,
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
                claims,
                activity: Activity::Reserved,
            },
        );
    }

    fn has_fence(&self, claims: &Claims) -> bool {
        self.active
            .values()
            .any(|entry| entry.activity == Activity::Fenced && entry.claims.conflicts(claims))
    }

    fn is_runnable(&self, id: Ticket, waiter: &Waiter) -> bool {
        !self
            .active
            .values()
            .any(|entry| entry.claims.conflicts(&waiter.claims))
            && !self.waiting.range(..id).any(|(_, older)| {
                older.claims.conflicts(&waiter.claims)
                    && !(waiter.work == Work::Generation
                        && older.work == Work::BulkEmbedding
                        && !older.bypassed)
            })
    }

    fn try_admit(&mut self, id: Ticket) -> InferenceResult<Admission> {
        let waiter = &self.waiting[&id];
        if self.has_fence(&waiter.claims) {
            return Err(InferenceError::FabricUncertain);
        }
        if !self.is_runnable(id, waiter) {
            return Ok(Admission::Waiting);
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

/// One owner for all potentially overlapping serving resources in the app.
/// Cloning preserves in-flight reservations, wait order, and uncertainty fences.
#[derive(Clone, Default)]
pub struct FabricAdmission(Arc<Owner>);

impl FabricAdmission {
    async fn acquire(
        &self,
        claims: Claims,
        work: Work,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Lease> {
        cancellation.check_cancelled()?;
        let id = {
            let mut state = self.0.state.lock();
            let id = state.ticket();
            state.waiting.insert(
                id,
                Waiter {
                    claims,
                    work,
                    bypassed: false,
                },
            );
            id
        };
        let _pending = Pending { owner: self, id };
        let deadline = (work == Work::UserSearch).then(|| Instant::now() + SEARCH_WAIT);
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
            let admission = self.0.state.lock().try_admit(id)?;
            if let Admission::Granted { bypass_changed } = admission {
                let lease = Lease {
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
            tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(cancellation.error()),
                _ = &mut sleep_until_deadline => return Err(InferenceError::TimedOut { class: TimeoutClass::QueueWait }),
                _ = &mut changed => {},
            }
        }
    }

    /// Run one exclusive provider attempt (including any activation). The
    /// closure is not called until admitted. It must include the entire busy
    /// lifetime, not return a still-running request/stream as its result.
    pub async fn run_exclusive<T, Fut>(
        &self,
        claim: FabricClaim,
        cancellation: &CancellationToken,
        attempt: impl FnOnce() -> Fut,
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

    /// Run an application-owned user-search stage, without speculative overlap.
    /// Queue wait expiry can be mapped to explicit search-stage degradation.
    pub async fn run_user_search<T, Fut>(
        &self,
        claim: FabricClaim,
        cancellation: &CancellationToken,
        attempt: impl FnOnce() -> Fut,
    ) -> InferenceResult<T>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        self.run(
            Claims::Lemonade(claim),
            Work::UserSearch,
            cancellation,
            attempt,
        )
        .await
    }

    /// Run a bounded bulk-embedding job, re-admitting on each explicitly
    /// retryable, confirmed-quiescent failure. The factory is evaluated once
    /// per admitted attempt, where the adapter can revalidate route/readiness.
    pub async fn run_bulk_embedding<T, Fut>(
        &self,
        claim: FabricClaim,
        cancellation: &CancellationToken,
        attempt: impl FnMut() -> Fut,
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
        mut attempt: impl FnMut() -> Fut,
    ) -> InferenceResult<T>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        let mut backoffs = EMBEDDING_BACKOFF.into_iter();
        loop {
            let outcome = {
                let mut lease = self
                    .acquire(claims.clone(), Work::BulkEmbedding, cancellation)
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
    pub async fn reserve_generation(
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
        let lease = self.acquire(claims, Work::Generation, cancellation).await?;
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
        attempt: impl FnOnce() -> Fut,
    ) -> InferenceResult<T>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        let mut lease = self.acquire(claims, work, cancellation).await?;
        lease.run(cancellation, attempt).await?.into_result()
    }

    /// Fence handles are tied to this owner and a single attempt, including
    /// attempts abandoned when the local execution future was dropped.
    pub fn uncertainty_fences(&self) -> Vec<UncertaintyFence> {
        self.0
            .state
            .lock()
            .active
            .iter()
            .filter(|(_, entry)| entry.activity == Activity::Fenced)
            .map(|(&id, entry)| UncertaintyFence {
                owner: self.clone(),
                id,
                claims: entry.claims.clone(),
            })
            .collect()
    }
}

/// Adapter's disposition of a provider attempt, independent of the logical
/// result delivered to the job. A proxy error/EOF is not in itself proof.
#[must_use]
pub enum AttemptOutcome<T> {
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

/// Held by the chat driver, not exposed as a priority token to submissions.
/// The mutable borrow across a turn or child prevents concurrent use or
/// resumption while the child is still in flight.
pub struct GenerationReservation {
    lease: Lease,
    cancellation: CancellationToken,
}

impl GenerationReservation {
    /// Span actual backend work (including activation and streaming). Only a
    /// confirmed quiescent turn creates the paused state needed by a child.
    pub async fn run_turn<T, Fut>(&mut self, turn: impl FnOnce() -> Fut) -> InferenceResult<T>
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
    pub async fn run_awaited_search<T, Fut>(
        &mut self,
        claim: FabricClaim,
        attempt: impl FnOnce() -> Fut,
    ) -> InferenceResult<T>
    where
        Fut: Future<Output = AttemptOutcome<T>>,
    {
        self.run_child(Claims::Lemonade(claim), attempt).await
    }

    async fn run_child<T, Fut>(
        &mut self,
        claims: Claims,
        attempt: impl FnOnce() -> Fut,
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
        let mut child = Lease { owner, id };
        child.run(&self.cancellation, attempt).await?.into_result()
    }
}

/// A specific attempt left in an uncertain state. Dropping this handle does
/// not clear the fence, and a stale handle cannot clear another attempt.
pub struct UncertaintyFence {
    owner: FabricAdmission,
    id: Ticket,
    claims: Claims,
}

impl UncertaintyFence {
    /// Affected serving scope and binding limitation, not evidence of idle.
    pub fn lemonade_claim(&self) -> Option<&FabricClaim> {
        match &self.claims {
            Claims::Lemonade(claim) => Some(claim),
            #[cfg(test)]
            Claims::Verified(_) => None,
        }
    }

    /// **Recovery adapter only**: invoke after correlated backend completion,
    /// validated idle or proven teardown of the affected serving process tree.
    /// Neither a time delay nor an uncorrelated health check qualifies.
    pub fn confirm_quiescent(self) -> bool {
        let mut state = self.owner.0.state.lock();
        if state
            .active
            .get(&self.id)
            .is_some_and(|entry| entry.activity == Activity::Fenced)
        {
            state.active.remove(&self.id);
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
}

impl Lease {
    fn change(&self, activity: Activity) {
        self.owner
            .0
            .state
            .lock()
            .active
            .get_mut(&self.id)
            .expect("live lease")
            .activity = activity;
        self.owner.0.changed.notify_waiters();
    }

    async fn run<T, Fut>(
        &mut self,
        cancellation: &CancellationToken,
        attempt: impl FnOnce() -> Fut,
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
        let mut guard = Execution {
            lease: self,
            possibly_sent: false,
        };
        let outcome = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(cancellation.error()),
            result = async {
                cancellation.check_cancelled()?;
                guard.lease.change(Activity::Running);
                // Arm before invoking even the synchronous part of an adapter.
                guard.possibly_sent = true;
                Ok::<_, InferenceError>(attempt().await)
            } => result?,
        };
        match &outcome {
            AttemptOutcome::Quiescent(_) | AttemptOutcome::RetryableQuiescent(_) => {
                guard.lease.change(Activity::Paused);
                guard.possibly_sent = false;
            }
            AttemptOutcome::NotSent(_) => {
                guard.lease.change(previous);
                guard.possibly_sent = false;
            }
            AttemptOutcome::Uncertain(_) => {}
        }
        cancellation.check_cancelled()?;
        Ok(outcome)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.owner.0.state.lock();
        if state
            .active
            .get(&self.id)
            .is_some_and(|entry| entry.activity != Activity::Fenced)
        {
            state.active.remove(&self.id);
            drop(state);
            self.owner.0.changed.notify_waiters();
        }
    }
}

struct Execution<'a> {
    lease: &'a mut Lease,
    possibly_sent: bool,
}

impl Drop for Execution<'_> {
    fn drop(&mut self) {
        if self.possibly_sent {
            // Replace the busy reservation with a fence before waking peers.
            self.lease.change(Activity::Fenced);
        }
    }
}
