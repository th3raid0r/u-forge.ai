//! Root controller for an isolated owned, exact-profile direct-chat session.
//! A caller must keep all legacy providers and management clients off the
//! launch before handing it to this controller. This is not an endpoint adapter.

use super::*;
use crate::{
    ChatDevice,
    routing_activation::{
        BoundaryRoutes, DispatchBlocked, EvidenceUnavailable, LegacySelection, RoutingActivation,
        RoutingControl, RoutingMode, RoutingOperation, RoutingPhase,
    },
};

pub(in crate::lemonade) struct OwnedChatRouting {
    route: StagedDirectChat,
    policy: RoutingActivation,
    target: RouteTarget,
    generation: ProfileGeneration,
    // Serializes mode requests, retirement and persistence, not first sends.
    commit: parking_lot::Mutex<Option<ModeCommit>>,
    // Retire notification driving when the last owner drops. The task itself
    // only borrows this owner weakly, including while waiting for a signal.
    _updates: tokio::task::AbortHandle,
}

type ModeCommit = Box<dyn FnMut(RoutingMode) -> anyhow::Result<()> + Send>;

impl Drop for OwnedChatRouting {
    fn drop(&mut self) {
        self._updates.abort();
    }
}

impl OwnedChatRouting {
    #[cfg(test)]
    pub(super) async fn activate(
        route: StagedDirectChat,
        initial: RoutingMode,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Arc<Self>> {
        Self::activate_with_commit(route, initial, cancellation, None).await
    }

    pub(in crate::lemonade) async fn activate_with_commit(
        route: StagedDirectChat,
        initial: RoutingMode,
        cancellation: &CancellationToken,
        commit: Option<ModeCommit>,
    ) -> InferenceResult<Arc<Self>> {
        let (target, generation) = route.identity();
        let policy = if commit.is_some() {
            RoutingActivation::for_persistent_chat(initial)
        } else {
            let policy = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
            policy.control().request(initial);
            policy
        };
        policy.settle(|| Ok(evidence(&target, generation)));
        route
            .activate_routed(cancellation, policy.try_prepare(None).map_err(blocked)?)
            .await?;
        // A Settings control is only constructed for callers after the owned
        // activation/binding has succeeded. Nothing retries outside this gate.
        let mut changes = policy.control().changes();
        Ok(Arc::new_cyclic(move |weak: &std::sync::Weak<Self>| {
            let weak = weak.clone();
            let updates = tokio::spawn(async move {
                while changes.changed().await.is_ok() {
                    let Some(owner) = weak.upgrade() else { break };
                    // Pending is reached only with no possibly-sent work.
                    // Disk I/O is not inside the policy/transport lock.
                    tokio::task::spawn_blocking(move || owner.commit_pending())
                        .await
                        .ok();
                }
            });
            Self {
                route,
                policy,
                target,
                generation,
                commit: parking_lot::Mutex::new(commit),
                _updates: updates.abort_handle(),
            }
        }))
    }

    fn commit_pending(&self) {
        let mut commit = self.commit.lock();
        let status = self.control().status();
        if status.phase != RoutingPhase::Pending {
            return;
        }
        let router_is_current = || match self.route.trust.check_router() {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(%error, "Could not revalidate the owned chat router");
                self.policy.settle(|| Err(EvidenceUnavailable));
                false
            }
        };
        if !router_is_current() {
            return;
        }
        let current = evidence(&self.target, self.generation);
        if let Some(commit) = commit.as_mut() {
            let save = commit(status.requested)
                .map_err(|error| format!("Could not save routing mode: {error}"));
            // A failed save may have waited on another profile writer. Only
            // restore dispatch after confirming evidence is still current.
            if save.is_ok() || router_is_current() {
                self.policy
                    .settle_persistent_change(status.requested, current, save);
            }
        } else {
            self.policy.settle(|| Ok(current));
        }
    }

    pub(in crate::lemonade) fn request_mode(&self, mode: RoutingMode) {
        let _commit = self.commit.lock();
        self.control().request(mode);
    }

    pub(in crate::lemonade) fn detach(&self) {
        let _commit = self.commit.lock();
        self.policy.detach();
    }

    pub(in crate::lemonade) fn control(&self) -> RoutingControl {
        self.policy.control()
    }

    pub(in crate::lemonade) fn start_run(
        &self,
        request: ChatRequest,
        cancellation: CancellationToken,
    ) -> InferenceResult<ChatRunHandle> {
        let prepared = self.policy.try_prepare(None).map_err(blocked)?;
        Ok(self
            .route
            .start_routed_run(request, None, cancellation, Some(prepared)))
    }
}

fn evidence(target: &RouteTarget, generation: ProfileGeneration) -> BoundaryRoutes {
    BoundaryRoutes {
        profile_generation: generation,
        device: Some(ChatDevice::Cpu),
        model_pin: Some(target.model.clone()),
        legacy: LegacySelection::Fixed(target.id.clone()),
        eligible: vec![target.clone()],
    }
}

fn blocked(reason: DispatchBlocked) -> InferenceError {
    match reason {
        DispatchBlocked::RecoveryRequired => InferenceError::FabricUncertain,
        DispatchBlocked::Preparing | DispatchBlocked::InFlight | DispatchBlocked::Switching => {
            InferenceError::FabricBusy
        }
        DispatchBlocked::LegacyNoSelection | DispatchBlocked::NoRoute => {
            InferenceError::CapabilityUnavailable {
                capability: "admitted owned chat",
            }
        }
    }
}
