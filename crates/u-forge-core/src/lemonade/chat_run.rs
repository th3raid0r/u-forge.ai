//! Lifecycle shared by chat producers, independent of either wire protocol.
use std::sync::Arc;

use futures::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use tokio::sync::mpsc;

use super::{AgentBudgetDiagnostics, ChatEvent, LemonadeRuntime, LemonadeRuntimeProfile};
use super::{runtime::ProfileMode, serving_admission::transport::ServiceSession};
use crate::queue::{CancellationToken, InferenceError};

#[derive(Debug, Clone)]
pub enum ChatRunError {
    ContextOverflow {
        reason: String,
        diagnostics: AgentBudgetDiagnostics,
    },
    TurnLimit {
        max_turns: usize,
    },
    RepeatStop {
        reason: String,
        diagnostics: AgentBudgetDiagnostics,
    },
    Interrupted(InferenceError),
    ReceiverClosed,
    Incomplete(&'static str),
    Runtime(String),
    Provider(String),
    Agent(String),
    DriverLost(String),
}

/// Success carries only the final turn's fallback text, never another delta.
pub type ChatRunOutcome = Result<Option<String>, ChatRunError>;
pub type ChatRunCompletion = Shared<BoxFuture<'static, ChatRunOutcome>>;

pub struct ChatRunContext {
    pub profile: Option<(Arc<LemonadeRuntime>, LemonadeRuntimeProfile)>,
    pub cancellation: CancellationToken,
}

pub struct ChatRunHandle {
    pub events: mpsc::Receiver<ChatEvent>,
    pub completion: ChatRunCompletion,
    pub cancellation: CancellationToken,
}

pub struct ChatEventSink {
    pub(super) session: Option<ServiceSession>,
    pub(super) profile: Option<(Arc<LemonadeRuntime>, LemonadeRuntimeProfile)>,
    pub(super) mode: ProfileMode,
    loaded_context: Option<usize>,
    tx: mpsc::Sender<ChatEvent>,
    pub(super) cancellation: CancellationToken,
}

// A detached wire drain must not own the logical event channel. Convert to
// this staged publisher before giving the transport task access to events.
#[allow(dead_code)]
#[derive(Clone)]
pub(super) struct WeakChatEventSink {
    tx: mpsc::WeakSender<ChatEvent>,
    cancellation: CancellationToken,
}

#[allow(dead_code)]
impl WeakChatEventSink {
    pub(super) async fn reserve(&self) -> Result<mpsc::OwnedPermit<ChatEvent>, ChatRunError> {
        let tx = self.tx.upgrade().ok_or(ChatRunError::ReceiverClosed)?;
        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => Err(ChatRunError::Interrupted(self.cancellation.error())),
            slot = tx.reserve_owned() => slot.map_err(|_| ChatRunError::ReceiverClosed),
        }
    }

    pub(super) async fn send(&self, event: ChatEvent) -> Result<(), ChatRunError> {
        let slot = self.reserve().await?;
        let _publish = self
            .cancellation
            .dispatch_permit()
            .map_err(ChatRunError::Interrupted)?;
        slot.send(event);
        Ok(())
    }
}

impl ChatEventSink {
    /// Effective per-request context at activation, when reported by a local model.
    pub fn loaded_context(&self) -> Option<usize> {
        self.loaded_context
    }

    #[allow(dead_code)]
    pub(super) fn downgrade(&self) -> WeakChatEventSink {
        WeakChatEventSink {
            tx: self.tx.downgrade(),
            cancellation: self.cancellation.clone(),
        }
    }

    pub fn check_open(&self) -> Result<(), ChatRunError> {
        self.cancellation
            .check_cancelled()
            .map_err(ChatRunError::Interrupted)?;
        if self.tx.is_closed() {
            return Err(ChatRunError::ReceiverClosed);
        }
        Ok(())
    }

    pub async fn send(&self, event: ChatEvent) -> Result<(), ChatRunError> {
        let slot = tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => return Err(ChatRunError::Interrupted(self.cancellation.error())),
            slot = self.tx.reserve() => slot.map_err(|_| ChatRunError::ReceiverClosed)?,
        };
        let _publish = self
            .cancellation
            .dispatch_permit()
            .map_err(ChatRunError::Interrupted)?;
        slot.send(event);
        Ok(())
    }
}

impl ChatRunContext {
    /// The outer select interrupts *all* waits, including a backpressured send,
    /// a tool future, and profile activation. Joining the driver witnesses
    /// destruction of its futures and guards, not just a protocol finish tag.
    pub fn start<F, Fut>(self, drive: F) -> ChatRunHandle
    where
        F: FnOnce(ChatEventSink) -> Fut + Send + 'static,
        Fut: Future<Output = ChatRunOutcome> + Send + 'static,
    {
        self.start_after(async { Ok(()) }, move |(), sink| drive(sink))
    }

    /// Run retrieval under the same Stop and completion as the answer, but
    /// before reserving generation. Keep direct-sized profiles for Chat.
    pub fn start_after<T, F, Fut>(
        self,
        prepare: impl Future<Output = Result<T, ChatRunError>> + Send + 'static,
        drive: F,
    ) -> ChatRunHandle
    where
        T: Send + 'static,
        F: FnOnce(T, ChatEventSink) -> Fut + Send + 'static,
        Fut: Future<Output = ChatRunOutcome> + Send + 'static,
    {
        self.start_with_mode(ProfileMode::Default, prepare, drive)
    }

    /// Opt ordinary Assistant runs into live Lemonade context sizing.
    /// Unprofiled runs (including remote chat) have no local model to size.
    pub fn start_assistant<F, Fut>(self, drive: F) -> ChatRunHandle
    where
        F: FnOnce(ChatEventSink) -> Fut + Send + 'static,
        Fut: Future<Output = ChatRunOutcome> + Send + 'static,
    {
        self.start_with_mode(ProfileMode::Assistant, async { Ok(()) }, move |(), sink| {
            drive(sink)
        })
    }

    fn start_with_mode<T, F, Fut>(
        self,
        mode: ProfileMode,
        prepare: impl Future<Output = Result<T, ChatRunError>> + Send + 'static,
        drive: F,
    ) -> ChatRunHandle
    where
        T: Send + 'static,
        F: FnOnce(T, ChatEventSink) -> Fut + Send + 'static,
        Fut: Future<Output = ChatRunOutcome> + Send + 'static,
    {
        let (tx, events) = mpsc::channel(64);
        let cancellation = self.cancellation;
        let parent = cancellation.clone();
        let driver = tokio::spawn(async move {
            let operation = async {
                let prepared = prepare.await?;
                parent
                    .check_cancelled()
                    .map_err(ChatRunError::Interrupted)?;
                let (_profile_guard, session, loaded_context) = match &self.profile {
                    Some((runtime, profile)) => {
                        let lease = runtime
                            .acquire_for_run(profile, &parent, mode)
                            .await
                            .map_err(|e| ChatRunError::Runtime(format!("{e:#}")))?;
                        (
                            lease.profile_guard,
                            Some(lease.session),
                            lease.loaded_context,
                        )
                    }
                    None => (None, None, None),
                };
                drive(
                    prepared,
                    ChatEventSink {
                        session,
                        profile: self.profile,
                        mode,
                        loaded_context,
                        tx: tx.clone(),
                        cancellation: parent.clone(),
                    },
                )
                .await
            };
            let outcome = tokio::select! {
                biased;
                _ = parent.cancelled() => Err(ChatRunError::Interrupted(parent.error())),
                _ = tx.closed() => Err(ChatRunError::ReceiverClosed),
                result = operation => result,
            };
            // A send or profile wait can itself notice interruption in the
            // same poll. Classify the cause here, not as a wire error.
            if parent.is_cancelled() {
                Err(ChatRunError::Interrupted(parent.error()))
            } else if tx.is_closed() {
                // Child queue jobs can outlive a dropped tool future.
                parent.cancel();
                Err(ChatRunError::ReceiverClosed)
            } else {
                outcome
            }
        });
        let completion = async move {
            driver
                .await
                .unwrap_or_else(|e| Err(ChatRunError::DriverLost(e.to_string())))
        }
        .boxed()
        .shared();
        ChatRunHandle {
            events,
            completion,
            cancellation,
        }
    }
}
