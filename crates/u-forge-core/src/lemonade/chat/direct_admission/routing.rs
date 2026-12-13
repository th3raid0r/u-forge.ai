//! Root controller for an isolated owned, exact-profile direct-chat session.
//! A caller must keep all legacy providers and management clients off the
//! launch before handing it to this controller. This is not an endpoint adapter.

use super::*;
use crate::{
    ChatDevice,
    routing_activation::{
        BoundaryRoutes, DispatchBlocked, LegacySelection, RoutingActivation, RoutingControl,
        RoutingMode, RoutingOperation,
    },
};

pub(in crate::lemonade) struct OwnedChatRouting {
    route: StagedDirectChat,
    policy: RoutingActivation,
    target: RouteTarget,
    generation: ProfileGeneration,
    // Retire notification driving when the last owner drops. The task itself
    // only borrows this owner weakly, including while waiting for a signal.
    _updates: tokio::task::AbortHandle,
}

impl Drop for OwnedChatRouting {
    fn drop(&mut self) {
        self._updates.abort();
    }
}

impl OwnedChatRouting {
    pub(in crate::lemonade) async fn activate(
        route: StagedDirectChat,
        initial: RoutingMode,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Arc<Self>> {
        let (target, generation) = route.identity();
        let policy = RoutingActivation::for_admitted_operation(RoutingOperation::Chat);
        policy.control().request(initial);
        settle(&policy, &target, generation);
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
                    owner.settle();
                }
            });
            Self {
                route,
                policy,
                target,
                generation,
                _updates: updates.abort_handle(),
            }
        }))
    }

    fn settle(&self) {
        settle(&self.policy, &self.target, self.generation);
    }

    pub(in crate::lemonade) fn control(&self) -> RoutingControl {
        self.policy.control()
    }

    pub(in crate::lemonade) fn start_run(
        &self,
        request: ChatRequest,
        cancellation: CancellationToken,
    ) -> InferenceResult<ChatRunHandle> {
        self.settle();
        let prepared = self.policy.try_prepare(None).map_err(blocked)?;
        Ok(self
            .route
            .start_routed_run(request, None, cancellation, Some(prepared)))
    }
}

fn settle(policy: &RoutingActivation, target: &RouteTarget, generation: ProfileGeneration) {
    policy.settle(|| {
        Ok(BoundaryRoutes {
            profile_generation: generation,
            device: Some(ChatDevice::Cpu),
            model_pin: Some(target.model.clone()),
            legacy: LegacySelection::Fixed(target.id.clone()),
            eligible: vec![target.clone()],
        })
    });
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
