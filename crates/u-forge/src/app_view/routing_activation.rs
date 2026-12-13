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
    Unavailable,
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
    pub(crate) effective: Option<EffectiveRouting>,
    pub(crate) phase: RoutingPhase,
}

impl RoutingStatus {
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
        state.mark_pending();
        self.0.publish(&state);
    }

    pub(crate) fn status(&self) -> RoutingStatus {
        self.0.changes.borrow().clone()
    }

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

struct State {
    status: RoutingStatus,
    active: bool,
    needs_refresh: bool,
}

impl State {
    fn mark_pending(&mut self) {
        self.status.phase = if !self.needs_refresh
            && self
                .status
                .effective
                .as_ref()
                .is_some_and(|r| r.mode == self.status.requested)
        {
            RoutingPhase::Effective
        } else if self.active {
            RoutingPhase::Draining
        } else {
            RoutingPhase::Pending
        };
    }
}

/// Fresh evidence for this operation. Include only enabled, admitted-capable
/// targets with valid runtime/model and (where applicable) lane-space evidence.
/// IDs must be stable, unique dispatch keys for the exact profiles, not device
/// names or presentation labels. `legacy_target` comes from existing selection
/// logic, *after* applying the same exclusions; no legacy bypass.
#[allow(dead_code, reason = "staged input for the admitted serving consumer")]
pub(crate) struct BoundaryRoutes {
    pub(crate) eligible: Vec<RouteTarget>,
    pub(crate) device: Option<ChatDevice>,
    pub(crate) model_pin: Option<String>,
    pub(crate) legacy_target: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "staged serving consumer contract")]
pub(crate) struct EvidenceUnavailable;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code, reason = "staged serving consumer contract")]
pub(crate) enum DispatchBlocked {
    InFlight,
    Switching,
    NoRoute,
    RecoveryRequired,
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
            effective: None,
            phase: RoutingPhase::Pending,
        };
        let (changes, _) = watch::channel(status.clone());
        Self {
            gate: Arc::new(Gate {
                state: Mutex::new(State {
                    status,
                    active: false,
                    needs_refresh: true,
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
            state.needs_refresh = true;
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
        let mode = state.status.requested;
        let effective =
            revalidate().and_then(|snapshot| select(mode, state.status.operation.role(), snapshot));
        state.needs_refresh = effective.is_err();
        match effective {
            Ok(effective) => {
                state.status.effective = Some(effective);
                state.status.phase = RoutingPhase::Effective;
            }
            Err(EvidenceUnavailable) => {
                state.status.effective = None;
                state.status.phase = RoutingPhase::RevalidationFailed;
            }
        }
        self.gate.publish(&state);
    }

    /// Acquire just before dispatch, not on enqueue. The consumer must use the
    /// returned exact route for this batch/stream, or send nothing. Admission,
    /// activation and live eligibility checks still apply to that exact route.
    pub(crate) fn try_start(&self) -> Result<RoutingWork, DispatchBlocked> {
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
        if state.active {
            return Err(DispatchBlocked::InFlight);
        }
        let Some(EffectiveRouting {
            route: ActiveRoute::Available { target, .. },
            ..
        }) = &state.status.effective
        else {
            return Err(DispatchBlocked::NoRoute);
        };
        let target = target.clone();
        state.active = true;
        Ok(RoutingWork {
            gate: self.gate.clone(),
            target,
            completed: false,
        })
    }
}

impl Drop for RoutingActivation {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock();
        state.status.phase = RoutingPhase::Detached;
        state.status.effective = None;
        self.gate.publish(&state);
    }
}

/// Retained by the admitted worker/stream driver, not by the logical caller.
#[must_use = "retained until the serving boundary confirms completion or no send"]
#[allow(dead_code, reason = "staged serving consumer contract")]
pub(crate) struct RoutingWork {
    gate: Arc<Gate>,
    target: RouteTarget,
    completed: bool,
}

#[allow(dead_code, reason = "staged serving consumer contract")]
impl RoutingWork {
    pub(crate) fn target(&self) -> &RouteTarget {
        &self.target
    }

    /// Only after the actual serving boundary, including cancellation drain,
    /// or if dispatch never occurred. Logical result/drop is not evidence.
    pub(crate) fn finish(mut self) {
        let mut state = self.gate.state.lock();
        self.completed = true;
        state.active = false;
        if state.status.phase == RoutingPhase::Draining {
            state.mark_pending();
            self.gate.publish(&state);
        }
    }
}

impl Drop for RoutingWork {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let mut state = self.gate.state.lock();
        if state.status.phase != RoutingPhase::Detached {
            state.status.phase = RoutingPhase::RecoveryRequired;
            state.status.effective = None;
            self.gate.publish(&state);
        }
    }
}

fn select(
    mode: RoutingMode,
    role: RoutingRole,
    snapshot: BoundaryRoutes,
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
        RouteDecision::Legacy => snapshot
            .eligible
            .iter()
            .find(|route| Some(route.id.as_str()) == snapshot.legacy_target.as_deref())
            .cloned()
            .map_or(ActiveRoute::Unavailable, |target| ActiveRoute::Available {
                target,
                reason: None,
            }),
        RouteDecision::Selected { target, reason } => ActiveRoute::Available {
            target: RouteTarget {
                id: target.target_id.into(),
                model: target.model_id.into(),
                class: target.class,
            },
            reason: Some(reason),
        },
        RouteDecision::NoEligibleRoute => ActiveRoute::Unavailable,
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
