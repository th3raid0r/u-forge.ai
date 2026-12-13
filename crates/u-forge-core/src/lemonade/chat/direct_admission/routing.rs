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
    retirement: CancellationToken,
    // Retire notification driving when the last owner drops. The task itself
    // only borrows this owner weakly, including while waiting for a signal.
    _updates: tokio::task::AbortHandle,
}

type BeforeRename<'a> = &'a dyn Fn() -> anyhow::Result<()>;
type ModeCommit = Box<dyn FnMut(RoutingMode, BeforeRename<'_>) -> anyhow::Result<()> + Send>;

#[derive(Debug, thiserror::Error)]
enum CommitAborted {
    #[error("owned router is no longer current")]
    RouterUnavailable,
    #[error("routing request was superseded or detached")]
    NoLongerRequested,
}

impl Drop for OwnedChatRouting {
    fn drop(&mut self) {
        self.retirement.cancel();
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
                // The worker owns the single writer. Neither requesting a
                // mode nor detaching waits on its filesystem operations.
                let mut commit = commit;
                while changes.changed().await.is_ok() {
                    let Some(owner) = weak.upgrade() else { break };
                    let Ok(writer) = tokio::task::spawn_blocking(move || {
                        owner.commit_pending(commit.as_mut());
                        commit
                    })
                    .await
                    else {
                        break;
                    };
                    commit = writer;
                }
            });
            Self {
                route,
                policy,
                target,
                generation,
                retirement: CancellationToken::new(),
                _updates: updates.abort_handle(),
            }
        }))
    }

    fn current_evidence(&self) -> Result<BoundaryRoutes, EvidenceUnavailable> {
        self.route.trust.check_router().map_err(|error| {
            tracing::warn!(%error, "Could not revalidate the owned chat router");
            EvidenceUnavailable
        })?;
        Ok(evidence(&self.target, self.generation))
    }

    fn commit_pending(&self, commit: Option<&mut ModeCommit>) {
        let Some(commit) = commit else {
            if self.control().status().phase == RoutingPhase::Pending {
                let current = self.current_evidence();
                self.policy.settle(|| current);
            }
            return;
        };
        let Some((attempted, needs_save)) = self.policy.begin_persistent_change() else {
            return;
        };
        let mut current = self.current_evidence();
        let saved = if current.is_ok() && needs_save {
            let before_rename = || {
                let status = self.control().status();
                if status.phase != RoutingPhase::Pending || status.requested != attempted {
                    return Err(CommitAborted::NoLongerRequested.into());
                }
                self.current_evidence()
                    .map(|_| ())
                    .map_err(|_| CommitAborted::RouterUnavailable.into())
            };
            let result = commit(attempted, &before_rename);
            // Rename commits intent, not runtime evidence. Even a successful
            // save cannot reopen dispatch based on the pre-rename check.
            current = self.current_evidence();
            match result {
                Ok(()) => Some(Ok(())),
                Err(error) => match error.downcast_ref::<CommitAborted>() {
                    Some(CommitAborted::RouterUnavailable) => {
                        current = Err(EvidenceUnavailable);
                        None
                    }
                    Some(CommitAborted::NoLongerRequested) => None,
                    None => Some(Err(format!("Could not save routing mode: {error}"))),
                },
            }
        } else {
            None
        };
        self.policy
            .settle_persistent_change(attempted, current, saved);
    }

    pub(in crate::lemonade) fn request_mode(&self, mode: RoutingMode) {
        self.control().request(mode);
    }

    pub(in crate::lemonade) fn detach(&self) {
        self.policy.detach();
        self.retirement.cancel();
    }

    pub(in crate::lemonade) fn control(&self) -> RoutingControl {
        self.policy.control()
    }

    pub(in crate::lemonade) fn fixed_companion(
        &self,
        target: RouteTarget,
        generation: ProfileGeneration,
    ) -> crate::routing_activation::FixedCompanion {
        self.policy.fixed_companion(target, generation)
    }

    pub(in crate::lemonade) fn prepare_native_search(
        &self,
    ) -> InferenceResult<awaited_search::rig_bridge::StagedNativeSearch> {
        let prepared = self.policy.try_prepare(None).map_err(blocked)?;
        Ok(
            awaited_search::rig_bridge::StagedNativeSearch::for_active_cpu(
                self.route.clone(),
                prepared,
                self.retirement.clone(),
            ),
        )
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
