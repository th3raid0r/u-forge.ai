//! Session routing for one operation already covered by shared serving admission.
//!
//! This is a policy gate, not fabric admission, a transport drain, or a model
//! loader. The admitted consumer owns this controller from startup to
//! retirement. Nothing in the legacy serving paths constructs it yet.

use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::watch;
use u_forge_core::{
    ChatDevice,
    routing_policy::{
        DeviceStatus, EligibleRoute, ManualRoutingPreference, PinStatus, RouteClass, RouteDecision,
        RoutePreferences, RoutingRole, SaverDeferral, SelectionReason, resolve_route,
    },
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RoutingMode {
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
pub(crate) enum RoutingOperation {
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
pub(crate) struct RouteTarget {
    pub(crate) id: String,
    pub(crate) model: String,
    pub(crate) class: RouteClass,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ActiveRoute {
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
pub(crate) struct EffectiveRouting {
    pub(crate) mode: RoutingMode,
    pub(crate) route: ActiveRoute,
    pub(crate) pin: PinStatus,
    pub(crate) device: DeviceStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoutingPhase {
    Effective,
    Draining,
    Pending,
    RevalidationFailed,
    #[allow(dead_code, reason = "reported on losing a staged serving work token")]
    RecoveryRequired,
    Detached,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RoutingStatus {
    pub(crate) operation: RoutingOperation,
    pub(crate) requested: RoutingMode,
    incumbent: Option<EffectiveRouting>,
    pub(crate) phase: RoutingPhase,
}

impl RoutingStatus {
    pub(crate) fn effective(&self) -> Option<&EffectiveRouting> {
        if self.phase == RoutingPhase::Effective {
            self.incumbent.as_ref()
        } else {
            None
        }
    }

    pub(crate) fn previous(&self) -> Option<&EffectiveRouting> {
        if matches!(self.phase, RoutingPhase::Pending | RoutingPhase::Draining) {
            self.incumbent.as_ref()
        } else {
            None
        }
    }

    pub(crate) fn accepts_requests(&self) -> bool {
        !matches!(
            self.phase,
            RoutingPhase::RecoveryRequired | RoutingPhase::Detached
        )
    }
}

/// Write requests and observe status, but never settle a transition or admit work.
#[derive(Clone)]
pub(crate) struct RoutingControl(Arc<Gate>);

impl RoutingControl {
    pub(crate) fn request(&self, mode: RoutingMode) {
        let mut state = self.0.state.lock();
        let status = &state.status;
        if !status.accepts_requests()
            || (status.requested == mode && status.phase != RoutingPhase::RevalidationFailed)
        {
            return;
        }
        state.status.requested = mode;
        state.revoke_preparation();
        state.mark_pending();
        self.0.publish(&state);
    }

    pub(crate) fn status(&self) -> RoutingStatus {
        self.0.changes.borrow().clone()
    }

    /// Signals policy/status changes and dispatch availability, including a
    /// release that leaves the status value equal. Subscribe first, then
    /// `borrow_and_update` (drop the borrow), inspect/try the gate, and await
    /// `changed()` only if still blocked. Repeat on wake.
    pub(crate) fn changes(&self) -> watch::Receiver<RoutingStatus> {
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
        self.status.phase = if self.profile_generation.is_some()
            && self
                .status
                .incumbent
                .as_ref()
                .is_some_and(|r| r.mode == self.status.requested)
        {
            RoutingPhase::Effective
        } else if matches!(self.slot, Slot::PossiblySent) {
            RoutingPhase::Draining
        } else {
            RoutingPhase::Pending
        };
    }
}

/// Fresh evidence for this operation. Include only enabled, admitted-capable
/// targets with valid runtime/model and (where applicable) lane-space evidence.
/// IDs must be stable, unique dispatch keys for the exact profiles, not device
/// names or presentation labels. Legacy applies the same exclusions.
#[allow(dead_code, reason = "staged input for the admitted serving consumer")]
pub(crate) struct BoundaryRoutes {
    pub(crate) profile_generation: ProfileGeneration,
    pub(crate) eligible: Vec<RouteTarget>,
    pub(crate) device: Option<ChatDevice>,
    pub(crate) model_pin: Option<String>,
    pub(crate) legacy: LegacySelection,
}

/// Serving/profile evidence revision, never reused for a replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProfileGeneration(pub(crate) u64);

#[allow(dead_code, reason = "staged serving consumer contract")]
pub(crate) enum LegacySelection {
    Fixed(String),
    /// The existing dispatcher chooses the actual worker at consumption time.
    PerDispatch,
    None,
}

/// Identity from the actual admitted session, not echoed from the preparation.
#[allow(dead_code, reason = "staged serving consumer contract")]
pub(crate) struct AdmittedProfile<'a> {
    pub(crate) target_id: &'a str,
    pub(crate) generation: ProfileGeneration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "staged serving consumer contract")]
pub(crate) struct EvidenceUnavailable;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "staged serving consumer contract")]
pub(crate) enum DispatchBlocked {
    Preparing,
    InFlight,
    Switching,
    LegacyNoSelection,
    NoRoute,
    RecoveryRequired,
}

#[derive(Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "staged serving consumer contract")]
pub(crate) enum HandoffFailed<E> {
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
pub(crate) struct RoutingActivation {
    gate: Arc<Gate>,
}

#[allow(
    dead_code,
    reason = "production serving integration is intentionally not enabled"
)]
impl RoutingActivation {
    pub(crate) fn for_admitted_operation(operation: RoutingOperation) -> Self {
        let status = RoutingStatus {
            operation,
            requested: RoutingMode::Legacy,
            incumbent: None,
            phase: RoutingPhase::Pending,
        };
        let (changes, _) = watch::channel(status.clone());
        Self {
            gate: Arc::new(Gate {
                state: Mutex::new(State {
                    status,
                    slot: Slot::Idle,
                    profile_generation: None,
                    eligible: Vec::new(),
                }),
                changes,
            }),
        }
    }

    pub(crate) fn control(&self) -> RoutingControl {
        RoutingControl(self.gate.clone())
    }

    /// A change to saved restrictions, eligibility, or the installed serving
    /// generation invalidates cached selection, even if the mode is unchanged.
    pub(crate) fn invalidate(&self) {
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
    pub(crate) fn settle(
        &self,
        revalidate: impl FnOnce() -> Result<BoundaryRoutes, EvidenceUnavailable>,
    ) {
        let mut state = self.gate.state.lock();
        if state.status.phase != RoutingPhase::Pending {
            return;
        }
        let resolution = revalidate().and_then(|snapshot| {
            let selection = select(
                state.status.requested,
                state.status.operation.role(),
                &snapshot,
            )?;
            Ok((snapshot, selection))
        });
        match resolution {
            Ok((snapshot, selection)) => {
                state.profile_generation = Some(snapshot.profile_generation);
                state.eligible = snapshot.eligible;
                state.status.incumbent = Some(selection);
                state.status.phase = RoutingPhase::Effective;
            }
            Err(EvidenceUnavailable) => {
                state.profile_generation = None;
                state.eligible.clear();
                state.status.incumbent = None;
                state.status.phase = RoutingPhase::RevalidationFailed;
            }
        }
        self.gate.publish(&state);
    }

    /// Prepare a revocable route at consumption time, before waiting for real
    /// admission. `legacy_worker` is the existing dispatcher's exact choice for
    /// this job (after weighting/stealing); used only in `LegacyPerDispatch`.
    pub(crate) fn try_prepare(
        &self,
        legacy_worker: Option<&str>,
    ) -> Result<PreparedRoute, DispatchBlocked> {
        let mut state = self.gate.state.lock();
        match state.status.phase {
            RoutingPhase::Effective => {}
            RoutingPhase::Pending | RoutingPhase::Draining => {
                return Err(DispatchBlocked::Switching);
            }
            RoutingPhase::RevalidationFailed => return Err(DispatchBlocked::NoRoute),
            RoutingPhase::RecoveryRequired | RoutingPhase::Detached => {
                return Err(DispatchBlocked::RecoveryRequired);
            }
        }
        match state.slot {
            Slot::Idle => {}
            Slot::Prepared(_) => return Err(DispatchBlocked::Preparing),
            Slot::PossiblySent => return Err(DispatchBlocked::InFlight),
        }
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
        let claim = Arc::new(());
        state.slot = Slot::Prepared(claim.clone());
        Ok(PreparedRoute {
            gate: self.gate.clone(),
            target,
            generation,
            claim,
        })
    }
}

impl Drop for RoutingActivation {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock();
        state.status.phase = RoutingPhase::Detached;
        state.status.incumbent = None;
        state.revoke_preparation();
        self.gate.publish(&state);
    }
}

/// Tentative route/claim. Dropping it, including on cancellation while waiting
/// for admission, releases the slot without fencing the operation.
#[must_use = "a prepared route cannot dispatch without the first handoff"]
#[allow(dead_code, reason = "staged serving consumer contract")]
pub(crate) struct PreparedRoute {
    gate: Arc<Gate>,
    target: RouteTarget,
    generation: ProfileGeneration,
    claim: Arc<()>,
}

#[allow(dead_code, reason = "staged serving consumer contract")]
impl PreparedRoute {
    pub(crate) fn target(&self) -> &RouteTarget {
        &self.target
    }

    /// In the driver, after actual admission and read-only readiness, at the
    /// first possibly-sent boundary (including activation). `arm` only arms
    /// that admitted attempt locally, or returns a definitely-not-armed error.
    /// No I/O, publication, await, or gate reentry in `arm`. Call the mutation
    /// or opaque transport factory only after this succeeds. A later policy
    /// request orders after the handoff even if that factory hasn't run yet.
    pub(crate) fn first_handoff<A, E>(
        self,
        admitted: AdmittedProfile<'_>,
        arm: impl FnOnce() -> Result<A, E>,
    ) -> Result<(PossiblySentRoute, A), HandoffFailed<E>> {
        let mut state = self.gate.state.lock();
        if !state.holds_preparation(&self.claim) || state.status.phase != RoutingPhase::Effective {
            return Err(HandoffFailed::Revoked);
        }
        if state.profile_generation != Some(self.generation)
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
pub(crate) struct PossiblySentRoute {
    gate: Arc<Gate>,
    completed: bool,
}

#[allow(dead_code, reason = "staged serving consumer contract")]
impl PossiblySentRoute {
    /// Only after trusted completion of the whole operation (including any
    /// drain). Logical cancellation, an HTTP error, and caller drop aren't proof.
    pub(crate) fn confirm_completion(mut self) {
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
