//! Session routing for operations already covered by shared serving admission.
//!
//! This is a policy gate, not fabric admission, a transport drain, or a model
//! loader. The admitted consumer owns this controller from startup to
//! retirement. Nothing in the legacy serving paths constructs it yet.

use std::sync::Arc;

use crate::{
    ChatDevice,
    routing_policy::{
        DeviceStatus, EligibleRoute, ManualRoutingPreference, PinStatus, RouteClass, RouteDecision,
        RoutePreferences, RoutingRole, SaverDeferral, SelectionReason, resolve_route,
    },
};
use parking_lot::Mutex;
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RoutingMode {
    #[default]
    Legacy,
    Performance,
    PowerSaver,
}

impl RoutingMode {
    fn preference(self) -> Option<ManualRoutingPreference> {
        match self {
            Self::Legacy => None,
            Self::Performance => Some(ManualRoutingPreference::Performance),
            Self::PowerSaver => Some(ManualRoutingPreference::PowerSaver),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "staged scopes for admitted serving consumers")]
pub enum RoutingOperation {
    Chat,
    StandardEmbedding,
    HqEmbeddingWrite,
    HqEmbeddingQuery,
}

impl RoutingOperation {
    fn role(self) -> RoutingRole {
        match self {
            Self::Chat => RoutingRole::Chat,
            Self::StandardEmbedding => RoutingRole::Ordinary,
            Self::HqEmbeddingWrite => RoutingRole::HqEmbeddingWrite,
            Self::HqEmbeddingQuery => RoutingRole::HqEmbeddingQuery,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteTarget {
    pub id: String,
    pub model: String,
    pub class: RouteClass,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActiveRoute {
    Available {
        target: RouteTarget,
        reason: Option<SelectionReason>,
    },
    LegacyPerDispatch,
    LegacyNoSelection,
    NoEligibleRoute,
    Deferred(SaverDeferral),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EffectiveRouting {
    pub mode: RoutingMode,
    pub route: ActiveRoute,
    pub pin: PinStatus,
    pub device: DeviceStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoutingPhase {
    Effective,
    Draining,
    Pending,
    RevalidationFailed,
    #[allow(dead_code, reason = "reported on losing a staged serving work token")]
    RecoveryRequired,
    Detached,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingStatus {
    pub operation: RoutingOperation,
    pub requested: RoutingMode,
    incumbent: Option<EffectiveRouting>,
    saved_mode: Option<RoutingMode>,
    pub phase: RoutingPhase,
    /// A rejected save leaves the saved mode unchanged. Dispatch still
    /// requires current serving evidence.
    pub save_error: Option<String>,
}

impl RoutingStatus {
    /// Last mode read or successfully saved by a persistent owner, separate
    /// from current serving evidence. `Legacy` means the opt-in is absent.
    pub fn saved_mode(&self) -> Option<RoutingMode> {
        self.saved_mode
    }

    pub fn effective(&self) -> Option<&EffectiveRouting> {
        if self.phase == RoutingPhase::Effective {
            self.incumbent.as_ref()
        } else {
            None
        }
    }

    pub fn previous(&self) -> Option<&EffectiveRouting> {
        if matches!(self.phase, RoutingPhase::Pending | RoutingPhase::Draining) {
            self.incumbent.as_ref()
        } else {
            None
        }
    }

    pub fn accepts_requests(&self) -> bool {
        !matches!(
            self.phase,
            RoutingPhase::RecoveryRequired | RoutingPhase::Detached
        )
    }
}

/// Write requests and observe status, but never settle a transition or admit work.
#[derive(Clone)]
pub struct RoutingControl(Arc<Gate>);

impl RoutingControl {
    pub fn request(&self, mode: RoutingMode) {
        let mut state = self.0.state.lock();
        let status = &state.status;
        if !status.accepts_requests()
            || (status.requested == mode && status.phase != RoutingPhase::RevalidationFailed)
        {
            return;
        }
        state.status.requested = mode;
        state.status.save_error = None;
        state.revoke_preparation();
        state.mark_pending();
        self.0.publish(&state);
    }

    pub fn status(&self) -> RoutingStatus {
        self.0.changes.borrow().clone()
    }

    /// Signals policy/status changes and dispatch availability, including a
    /// release that leaves the status value equal. Subscribe first, then
    /// `borrow_and_update` (drop the borrow), inspect/try the gate, and await
    /// `changed()` only if still blocked. Repeat on wake.
    pub fn changes(&self) -> watch::Receiver<RoutingStatus> {
        self.0.changes.subscribe()
    }
}

struct Gate {
    state: Mutex<State>,
    changes: watch::Sender<RoutingStatus>,
}

impl Gate {
    fn publish(&self, state: &State) {
        self.changes.send_replace(state.status.clone());
    }
}

enum Slot {
    Idle,
    // A unique policy claim, revoked even if a mode change coalesces back.
    Prepared(Arc<()>),
    PossiblySent,
}

struct State {
    status: RoutingStatus,
    slot: Slot,
    bulk_publications: usize,
    persisting: bool,
    profile_generation: Option<ProfileGeneration>,
    eligible: Vec<RouteTarget>,
}

impl State {
    fn revoke_preparation(&mut self) {
        if matches!(self.slot, Slot::Prepared(_)) {
            self.slot = Slot::Idle;
        }
    }

    fn holds_preparation(&self, claim: &Arc<()>) -> bool {
        matches!(&self.slot, Slot::Prepared(current) if Arc::ptr_eq(current, claim))
    }

    fn mark_pending(&mut self) {
        self.status.phase = if !self.persisting
            && self
                .status
                .saved_mode
                .is_none_or(|saved| saved == self.status.requested)
            && self.profile_generation.is_some()
            && self
                .status
                .incumbent
                .as_ref()
                .is_some_and(|r| r.mode == self.status.requested)
        {
            RoutingPhase::Effective
        } else if matches!(self.slot, Slot::PossiblySent) || self.bulk_publications != 0 {
            RoutingPhase::Draining
        } else {
            RoutingPhase::Pending
        };
    }

    fn install_evidence(&mut self, evidence: Result<BoundaryRoutes, EvidenceUnavailable>) {
        let resolution = evidence.and_then(|snapshot| {
            let selection = select(
                self.status.requested,
                self.status.operation.role(),
                &snapshot,
            )?;
            Ok((snapshot, selection))
        });
        match resolution {
            Ok((snapshot, selection)) => {
                self.profile_generation = Some(snapshot.profile_generation);
                self.eligible = snapshot.eligible;
                self.status.incumbent = Some(selection);
                self.status.phase = RoutingPhase::Effective;
            }
            Err(EvidenceUnavailable) => {
                self.profile_generation = None;
                self.eligible.clear();
                self.status.incumbent = None;
                self.status.phase = RoutingPhase::RevalidationFailed;
            }
        }
    }
}

/// Fresh evidence for this operation. Include only enabled, admitted-capable
/// targets with valid runtime/model and (where applicable) lane-space evidence.
/// IDs must be stable, unique dispatch keys for the exact profiles, not device
/// names or presentation labels. Legacy applies the same exclusions.
#[allow(dead_code, reason = "staged input for the admitted serving consumer")]
pub struct BoundaryRoutes {
    pub profile_generation: ProfileGeneration,
    pub eligible: Vec<RouteTarget>,
    pub device: Option<ChatDevice>,
    pub model_pin: Option<String>,
    pub legacy: LegacySelection,
}

/// Serving/profile evidence revision, never reused for a replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProfileGeneration(pub u64);

#[allow(dead_code, reason = "staged serving consumer contract")]
pub enum LegacySelection {
    Fixed(String),
    /// The existing dispatcher chooses the actual worker at consumption time.
    PerDispatch,
    None,
}

/// Identity from the actual admitted session, not echoed from the preparation.
#[allow(dead_code, reason = "staged serving consumer contract")]
pub struct AdmittedProfile<'a> {
    pub target_id: &'a str,
    pub generation: ProfileGeneration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "staged serving consumer contract")]
pub struct EvidenceUnavailable;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "staged serving consumer contract")]
pub enum DispatchBlocked {
    Preparing,
    InFlight,
    Switching,
    LegacyNoSelection,
    NoRoute,
    RecoveryRequired,
}

#[derive(Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "staged serving consumer contract")]
pub enum HandoffFailed<E> {
    Revoked,
    ProfileMismatch,
    NotArmed(E),
}

/// Only the admitted serving consumer constructs and drives this owner. It
/// must stop every old-policy dispatch for this scope at this gate, including
/// still-queued work. Inference is not admitted by constructing this type.
#[allow(
    dead_code,
    reason = "production serving integration is intentionally not enabled"
)]
pub struct RoutingActivation {
    gate: Arc<Gate>,
}

#[allow(
    dead_code,
    reason = "production serving integration is intentionally not enabled"
)]
impl RoutingActivation {
    pub fn for_admitted_operation(operation: RoutingOperation) -> Self {
        Self::new(operation, RoutingMode::Legacy, None)
    }

    pub(crate) fn for_persistent_chat(initial: RoutingMode) -> Self {
        Self::new(RoutingOperation::Chat, initial, Some(initial))
    }

    fn new(
        operation: RoutingOperation,
        requested: RoutingMode,
        saved_mode: Option<RoutingMode>,
    ) -> Self {
        let status = RoutingStatus {
            operation,
            requested,
            incumbent: None,
            saved_mode,
            phase: RoutingPhase::Pending,
            save_error: None,
        };
        let (changes, _) = watch::channel(status.clone());
        Self {
            gate: Arc::new(Gate {
                state: Mutex::new(State {
                    status,
                    slot: Slot::Idle,
                    bulk_publications: 0,
                    persisting: false,
                    profile_generation: None,
                    eligible: Vec::new(),
                }),
                changes,
            }),
        }
    }

    pub fn control(&self) -> RoutingControl {
        RoutingControl(self.gate.clone())
    }

    /// Hold dispatch closed while the single writer stages a change outside
    /// the gate, even if a subsequent request returns to the incumbent mode.
    pub(crate) fn begin_persistent_change(&self) -> Option<(RoutingMode, bool)> {
        let mut state = self.gate.state.lock();
        if state.status.phase != RoutingPhase::Pending || state.persisting {
            return None;
        }
        state.persisting = true;
        let mode = state.status.requested;
        Some((mode, Some(mode) != state.status.saved_mode))
    }

    /// Record what reached rename even if evidence or the request changed.
    /// Nothing may restore a route after detach. No save result means writing
    /// was skipped (already saved, superseded, or rejected by revalidation).
    pub(crate) fn settle_persistent_change(
        &self,
        attempted: RoutingMode,
        evidence: Result<BoundaryRoutes, EvidenceUnavailable>,
        save_result: Option<Result<(), String>>,
    ) {
        let mut state = self.gate.state.lock();
        debug_assert!(state.persisting);
        state.persisting = false;
        let saved = state.status.saved_mode.expect("persistent policy owner");
        let attached = state.status.phase == RoutingPhase::Pending;
        match save_result {
            Some(Ok(())) => state.status.saved_mode = Some(attempted),
            Some(Err(message)) if attached && state.status.requested == attempted => {
                state.status.requested = saved;
                state.status.save_error = Some(message);
            }
            _ => {}
        }
        if attached
            && (evidence.is_err() || Some(state.status.requested) == state.status.saved_mode)
        {
            state.install_evidence(evidence);
        }
        // If a newer unsaved request remains, the writer observes Pending on
        // its next pass; it cannot dispatch based on this older save.
        self.gate.publish(&state);
    }

    pub(crate) fn detach(&self) {
        let mut state = self.gate.state.lock();
        state.status.phase = RoutingPhase::Detached;
        state.status.incumbent = None;
        state.revoke_preparation();
        self.gate.publish(&state);
    }

    /// A change to saved restrictions, eligibility, or the installed serving
    /// generation invalidates cached selection, even if the mode is unchanged.
    pub fn invalidate(&self) {
        let mut state = self.gate.state.lock();
        if state.status.accepts_requests() {
            state.profile_generation = None;
            state.revoke_preparation();
            state.mark_pending();
            self.gate.publish(&state);
        }
    }

    /// Call at the serving boundary. Revalidate once against current evidence
    /// and install the exact resulting selection under the same short gate
    /// that prohibits dispatch. The callback must be read-only, in-memory and
    /// must not reenter the gate. The consumer handles any async discovery or
    /// activation under its serving admission contract, never under this lock.
    pub fn settle(&self, revalidate: impl FnOnce() -> Result<BoundaryRoutes, EvidenceUnavailable>) {
        let mut state = self.gate.state.lock();
        if state.status.phase != RoutingPhase::Pending {
            return;
        }
        state.install_evidence(revalidate());
        self.gate.publish(&state);
    }

    /// Bind a fixed companion adapter to the same session's dispatch slot.
    /// Only the serving owner issues this after verifying the adapter; mode
    /// changes still resolve the primary route and never select a companion.
    pub(crate) fn fixed_companion(
        &self,
        target: RouteTarget,
        generation: ProfileGeneration,
    ) -> FixedCompanion {
        FixedCompanion {
            gate: self.gate.clone(),
            target,
            generation,
            session_generation: self.gate.state.lock().profile_generation,
        }
    }

    /// Prepare a revocable route at consumption time, before waiting for real
    /// admission. `legacy_worker` is the consuming worker's exact ID
    /// for this job; used only in `LegacyPerDispatch`.
    pub fn try_prepare(
        &self,
        legacy_worker: Option<&str>,
    ) -> Result<PreparedRoute, DispatchBlocked> {
        let mut state = self.gate.state.lock();
        state.check_idle()?;
        let target = match state.status.effective().map(|effective| &effective.route) {
            Some(ActiveRoute::Available { target, .. }) => target,
            Some(ActiveRoute::LegacyPerDispatch) => state
                .eligible
                .iter()
                .find(|target| Some(target.id.as_str()) == legacy_worker)
                .ok_or(DispatchBlocked::LegacyNoSelection)?,
            Some(ActiveRoute::LegacyNoSelection) => return Err(DispatchBlocked::LegacyNoSelection),
            _ => return Err(DispatchBlocked::NoRoute),
        }
        .clone();
        let generation = state.profile_generation.ok_or(DispatchBlocked::NoRoute)?;
        state.prepare(&self.gate, target, generation)
    }
}

#[derive(Clone)]
pub(crate) struct FixedCompanion {
    gate: Arc<Gate>,
    target: RouteTarget,
    generation: ProfileGeneration,
    session_generation: Option<ProfileGeneration>,
}

impl FixedCompanion {
    pub(crate) fn changes(&self) -> watch::Receiver<RoutingStatus> {
        self.gate.changes.subscribe()
    }

    /// Hold the mode through an atomic bulk publication, even between HTTP
    /// batches. A pending switch still revokes any unsent work; the deferred
    /// save can run only after this producer *and* the serving driver exit.
    pub(crate) fn begin_bulk_publication(&self) -> Result<BulkPublication, DispatchBlocked> {
        let mut state = self.gate.state.lock();
        state.check_effective()?;
        self.check_session(&state)?;
        state.bulk_publications += 1;
        Ok(BulkPublication(self.gate.clone()))
    }

    pub(crate) fn try_prepare(&self) -> Result<PreparedRoute, DispatchBlocked> {
        let mut state = self.gate.state.lock();
        state.check_idle()?;
        self.check_session(&state)?;
        state.prepare(&self.gate, self.target.clone(), self.generation)
    }

    fn check_session(&self, state: &State) -> Result<(), DispatchBlocked> {
        if self.session_generation.is_some() && state.profile_generation == self.session_generation
        {
            Ok(())
        } else {
            Err(DispatchBlocked::NoRoute)
        }
    }
}

/// Hold until a bulk indexing operation has finished publishing.
pub struct BulkPublication(Arc<Gate>);

impl Drop for BulkPublication {
    fn drop(&mut self) {
        let mut state = self.0.state.lock();
        state.bulk_publications -= 1;
        if state.status.phase == RoutingPhase::Draining {
            state.mark_pending();
            self.0.publish(&state);
        }
    }
}

impl State {
    fn check_effective(&self) -> Result<(), DispatchBlocked> {
        match self.status.phase {
            RoutingPhase::Effective => {}
            RoutingPhase::Pending | RoutingPhase::Draining => {
                return Err(DispatchBlocked::Switching);
            }
            RoutingPhase::RevalidationFailed => return Err(DispatchBlocked::NoRoute),
            RoutingPhase::RecoveryRequired | RoutingPhase::Detached => {
                return Err(DispatchBlocked::RecoveryRequired);
            }
        }
        Ok(())
    }

    fn check_idle(&self) -> Result<(), DispatchBlocked> {
        self.check_effective()?;
        match self.slot {
            Slot::Idle => Ok(()),
            Slot::Prepared(_) => Err(DispatchBlocked::Preparing),
            Slot::PossiblySent => Err(DispatchBlocked::InFlight),
        }
    }

    fn prepare(
        &mut self,
        gate: &Arc<Gate>,
        target: RouteTarget,
        generation: ProfileGeneration,
    ) -> Result<PreparedRoute, DispatchBlocked> {
        let session_generation = self.profile_generation.ok_or(DispatchBlocked::NoRoute)?;
        let claim = Arc::new(());
        self.slot = Slot::Prepared(claim.clone());
        Ok(PreparedRoute {
            gate: gate.clone(),
            target,
            generation,
            session_generation,
            claim,
        })
    }
}

impl Drop for RoutingActivation {
    fn drop(&mut self) {
        self.detach();
    }
}

/// Tentative route/claim. Dropping it, including on cancellation while waiting
/// for admission, releases the slot without fencing the operation.
#[must_use = "a prepared route cannot dispatch without the first handoff"]
#[allow(dead_code, reason = "staged serving consumer contract")]
pub struct PreparedRoute {
    gate: Arc<Gate>,
    target: RouteTarget,
    generation: ProfileGeneration,
    session_generation: ProfileGeneration,
    claim: Arc<()>,
}

#[allow(dead_code, reason = "staged serving consumer contract")]
impl PreparedRoute {
    pub fn target(&self) -> &RouteTarget {
        &self.target
    }

    /// In the driver, after actual admission and read-only readiness, at the
    /// first possibly-sent boundary (including activation). `arm` only arms
    /// that admitted attempt locally, or returns a definitely-not-armed error.
    /// No I/O, publication, await, or gate reentry in `arm`. Call the mutation
    /// or opaque transport factory only after this succeeds. A later policy
    /// request orders after the handoff even if that factory hasn't run yet.
    pub fn first_handoff<A, E>(
        self,
        admitted: AdmittedProfile<'_>,
        arm: impl FnOnce() -> Result<A, E>,
    ) -> Result<(PossiblySentRoute, A), HandoffFailed<E>> {
        let mut state = self.gate.state.lock();
        if !state.holds_preparation(&self.claim) || state.status.phase != RoutingPhase::Effective {
            return Err(HandoffFailed::Revoked);
        }
        if state.profile_generation != Some(self.session_generation)
            || admitted.generation != self.generation
            || admitted.target_id != self.target.id
        {
            return Err(HandoffFailed::ProfileMismatch);
        }
        let armed = arm().map_err(HandoffFailed::NotArmed)?;
        state.slot = Slot::PossiblySent;
        Ok((
            PossiblySentRoute {
                gate: self.gate.clone(),
                completed: false,
            },
            armed,
        ))
    }
}

impl Drop for PreparedRoute {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock();
        if state.holds_preparation(&self.claim) {
            state.slot = Slot::Idle;
            self.gate.publish(&state);
        }
    }
}

/// Retained with the actual busy lifetime by the admitted driver, not by the
/// logical caller. Losing it without quiescence fences this policy gate.
#[must_use = "retained until the serving boundary confirms quiescence"]
#[allow(dead_code, reason = "staged serving consumer contract")]
pub struct PossiblySentRoute {
    gate: Arc<Gate>,
    completed: bool,
}

#[allow(dead_code, reason = "staged serving consumer contract")]
impl PossiblySentRoute {
    /// The active operation may finish its bounded sequence while a mode
    /// change drains, but retirement forbids additional exchanges in it.
    pub(crate) fn next_handoff<A, E>(
        &self,
        arm: impl FnOnce() -> Result<A, E>,
    ) -> Result<A, HandoffFailed<E>> {
        let state = self.gate.state.lock();
        if matches!(
            state.status.phase,
            RoutingPhase::Detached | RoutingPhase::RecoveryRequired
        ) {
            return Err(HandoffFailed::Revoked);
        }
        arm().map_err(HandoffFailed::NotArmed)
    }

    /// Only after trusted completion of the whole operation (including any
    /// drain). Logical cancellation, an HTTP error, and caller drop aren't proof.
    pub fn confirm_completion(mut self) {
        let mut state = self.gate.state.lock();
        self.completed = true;
        state.slot = Slot::Idle;
        if state.status.phase == RoutingPhase::Draining {
            state.mark_pending();
        }
        self.gate.publish(&state);
    }
}

impl Drop for PossiblySentRoute {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let mut state = self.gate.state.lock();
        if state.status.phase != RoutingPhase::Detached {
            state.status.phase = RoutingPhase::RecoveryRequired;
            state.status.incumbent = None;
            self.gate.publish(&state);
        }
    }
}

fn select(
    mode: RoutingMode,
    role: RoutingRole,
    snapshot: &BoundaryRoutes,
) -> Result<EffectiveRouting, EvidenceUnavailable> {
    let mut ids = std::collections::HashSet::new();
    if snapshot
        .eligible
        .iter()
        .any(|route| route.id.is_empty() || !ids.insert(&route.id))
    {
        return Err(EvidenceUnavailable);
    }
    let eligible: Vec<_> = snapshot
        .eligible
        .iter()
        .map(|route| EligibleRoute {
            target_id: &route.id,
            model_id: &route.model,
            class: route.class,
        })
        .collect();
    let resolution = resolve_route(
        mode.preference(),
        role,
        RoutePreferences {
            device: snapshot.device.as_ref(),
            model_pin: snapshot.model_pin.as_deref(),
        },
        &eligible,
    );
    let route = match resolution.decision {
        RouteDecision::Legacy if snapshot.eligible.is_empty() => ActiveRoute::NoEligibleRoute,
        RouteDecision::Legacy => match &snapshot.legacy {
            LegacySelection::Fixed(id) => snapshot
                .eligible
                .iter()
                .find(|route| route.id == *id)
                .cloned()
                .map_or(ActiveRoute::LegacyNoSelection, |target| {
                    ActiveRoute::Available {
                        target,
                        reason: None,
                    }
                }),
            LegacySelection::PerDispatch => ActiveRoute::LegacyPerDispatch,
            LegacySelection::None => ActiveRoute::LegacyNoSelection,
        },
        RouteDecision::Selected { target, reason } => ActiveRoute::Available {
            target: RouteTarget {
                id: target.target_id.into(),
                model: target.model_id.into(),
                class: target.class,
            },
            reason: Some(reason),
        },
        RouteDecision::NoEligibleRoute => ActiveRoute::NoEligibleRoute,
        RouteDecision::Deferred { reason, .. } => ActiveRoute::Deferred(reason),
    };
    Ok(EffectiveRouting {
        mode,
        route,
        pin: resolution.pin,
        device: resolution.device,
    })
}

#[cfg(test)]
mod tests;
