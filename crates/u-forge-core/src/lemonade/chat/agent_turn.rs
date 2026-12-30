//! Keep Rig's serialized requests and SSE events, not a second tool loop.
use super::{
    CancellationToken, LemonadeConnection, LemonadeHttpClient, ServiceSession, StreamPublisher,
    WeakChatEventSink, stream_response,
};
use crate::lemonade::{
    ChatEventSink, LemonadeRuntime, LemonadeRuntimeProfile, runtime::ProfileMode,
};
use crate::search::ChatContext;
use anyhow::{Result, ensure};
use futures::{Stream, StreamExt, stream};
use std::sync::Arc;
use tokio::sync::{Mutex, mpsc};

/// Bound to one ordinary agent run. No raw admission or settlement authority
/// crosses the crate boundary. Only the service adapter issues requests.
#[derive(Clone)]
pub struct AgentChat {
    remote: Option<crate::lemonade::catalog::RemoteRoute>,
    client: LemonadeHttpClient,
    model: String,
    session: ServiceSession,
    profile: Option<(Arc<LemonadeRuntime>, LemonadeRuntimeProfile)>,
    cancellation: CancellationToken,
    turns: Arc<Mutex<TurnState>>,
    events: WeakChatEventSink,
}

struct TurnState {
    mode: ProfileMode,
    previous: PreviousTurn,
}

#[derive(PartialEq)]
enum PreviousTurn {
    None,
    Sent,
    Settled,
}

impl ChatEventSink {
    /// Transfer the generation grant to Rig, retaining the profile lock in
    /// the joined driver. Unprofiled clients still require generation admission.
    pub async fn agent_chat(
        &mut self,
        connection: Arc<LemonadeConnection>,
        model: &str,
    ) -> Result<AgentChat> {
        if let Some((runtime, profile)) = &self.profile {
            ensure!(
                runtime.connection().api_base() == connection.api_base()
                    && profile.model_id == model,
                "agent does not match the acquired chat profile"
            );
        }
        let session = match self.session.take() {
            Some(session) => session,
            None => {
                ServiceSession::generation(&connection.serving_admission(), &self.cancellation)
                    .await?
            }
        };
        Ok(AgentChat {
            remote: None,
            client: LemonadeHttpClient::from_connection(connection),
            model: model.into(),
            session,
            profile: self.profile.clone(),
            cancellation: self.cancellation.clone(),
            events: self.downgrade(),
            turns: Arc::new(Mutex::new(TurnState {
                mode: match self.mode {
                    ProfileMode::Assistant => {
                        ProfileMode::AssistantContinuation(self.loaded_context())
                    }
                    mode => mode,
                },
                previous: PreviousTurn::None,
            })),
        })
    }
}

impl AgentChat {
    #[cfg(test)]
    pub(crate) async fn wait_for_exchange(&self) {
        self.session.exchange_started.notified().await;
    }

    /// Bind only the tool search path of a queue clone. User queries, bulk
    /// indexing and the original queue retain independent admission.
    pub fn search_queue(
        &self,
        queue: &crate::queue::InferenceQueue,
    ) -> crate::queue::InferenceQueue {
        queue.for_agent_search(self.session.search_parent())
    }

    pub fn with_provider(mut self, provider: &super::LemonadeChatProvider) -> Self {
        self.remote = provider.remote.clone();
        self
    }

    /// Poll the exchange alongside its bounded feed. Dropping Rig drops the
    /// waiter, not the on-wire HTTP future; EOF waits for both settlement and
    /// consumption of the last buffered event. No detached Rig/tool producer.
    pub fn stream(
        &self,
        body: serde_json::Value,
    ) -> impl Stream<Item = Result<Vec<u8>>> + Send + 'static {
        self.stream_fitted(body, 0, None)
    }

    /// Carry the fitted input cost out of band in case the first usable
    /// context report arrives only after a tool call.
    pub fn stream_fitted(
        &self,
        body: serde_json::Value,
        input: usize,
        context: Option<ChatContext>,
    ) -> impl Stream<Item = Result<Vec<u8>>> + Send + 'static {
        let run = self.clone();
        let (tx, rx) = mpsc::channel(1);
        let events = stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|event| (Ok(event), rx))
        });
        let terminal =
            stream::once(async move { run.turn(body, input, context, tx).await.err().map(Err) })
                .filter_map(std::future::ready);
        stream::select(events, terminal)
    }

    async fn turn(
        &self,
        mut body: serde_json::Value,
        input: usize,
        context: Option<ChatContext>,
        tx: mpsc::Sender<Vec<u8>>,
    ) -> Result<()> {
        ensure!(
            body["model"] == self.model && body["stream"] == true,
            "unexpected agent completion request"
        );
        let mut turns = self.turns.lock().await;
        self.cancellation.check_cancelled()?;
        if turns.previous == PreviousTurn::Settled {
            // A cancelled tool may still be draining its POST. Close the
            // pause before checking the live profile, not just before send.
            self.session.set_chat_paused(false).await?;
        }
        if turns.previous != PreviousTurn::None
            && let Some((runtime, profile)) = &self.profile
        {
            // Health is authoritative again after tools; never reacquire our
            // own profile or generation reservation to check it.
            let activation = runtime
                .ensure_profile(profile, &self.session, &self.cancellation, turns.mode)
                .await?;
            if let ProfileMode::AssistantContinuation(None) = turns.mode
                && let Some(tokens) = activation.loaded_context
            {
                turns.mode = ProfileMode::AssistantContinuation(Some(tokens));
            }
            // The hook may have fitted to a provisional ceiling. Keep the
            // paired history intact and reduce only the reply allowance.
            if let ProfileMode::AssistantContinuation(Some(tokens)) = turns.mode
                && input > 0
            {
                ensure!(
                    input < tokens,
                    "The continuation needs {input} input tokens but Lemonade reports {tokens}. Select a larger context in Backend Settings → Expert."
                );
                let remaining = (tokens - input) as u64;
                let limit = body["max_tokens"].as_u64().unwrap_or(remaining);
                body["max_tokens"] = (limit.min(remaining)).into();
            }
        }
        if let Some(route) = &self.remote {
            ensure!(
                self.profile.is_none(),
                "Remote chat cannot use a local lease"
            );
            let needs_tools = body.get("tools").is_some() || body.get("tool_choice").is_some();
            route.verify(&self.client, &self.model, needs_tools).await?;
            // Lemonade forwards unknown extensions and may add max_tokens
            // alongside max_completion_tokens. Send one portable budget.
            let obj = body.as_object_mut().expect("checked request object");
            if let Some(limit) = obj.remove("max_completion_tokens") {
                obj.insert("max_tokens".into(), limit);
            }
            obj.retain(|key, value| {
                !value.is_null()
                    && matches!(
                        key.as_str(),
                        "model"
                            | "messages"
                            | "stream"
                            | "stream_options"
                            | "tools"
                            | "tool_choice"
                            | "max_tokens"
                    )
            });
        } else {
            super::check_chat(
                &self.client,
                &self.model,
                self.profile.as_ref().map(|(_, profile)| profile),
                &self.cancellation,
            )
            .await?;
        }
        turns.previous = PreviousTurn::Sent;
        let client = self.client.clone();
        let local_model = self.remote.is_none().then(|| self.model.clone());
        // Stage capacity on the logical run. The arm must never wait on a
        // backpressured observer, nor may a detached drain keep it alive.
        let staged;
        let session = if let Some(context) = context {
            let slot = self.events.reserve().await.map_err(|error| match error {
                super::ChatRunError::Interrupted(error) => anyhow::Error::from(error),
                _ => anyhow::anyhow!("chat event receiver closed"),
            })?;
            staged = self.session.with_dispatch_receipt(move || {
                slot.send(super::ChatEvent::ContextUsed(context));
            });
            &staged
        } else {
            &self.session
        };
        session
            .request(&self.cancellation, &self.client, move |wire| async move {
                stream_response(
                    &client,
                    &body,
                    StreamPublisher::Agent(tx),
                    wire,
                    local_model.as_deref(),
                )
                .await
            })
            .await?;
        // Only the validated terminal and clean body end can lend this slot.
        self.session.set_chat_paused(true).await?;
        turns.previous = PreviousTurn::Settled;
        Ok(())
    }
}
