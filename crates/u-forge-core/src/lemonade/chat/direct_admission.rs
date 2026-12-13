//! Staged direct chat for one source-verified Lemonade HTTP/SSE route.

pub(in crate::lemonade) mod routing;

#[cfg(target_os = "linux")]
pub(in crate::lemonade) mod awaited_search;

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use anyhow::{Context, ensure};
use reqwest::{StatusCode, Version, header};

use super::{
    ChatRequest, ChatRunContext, ChatRunError, ChatRunHandle, LemonadeChatProvider, SseEvent,
    StreamToken, decode_sse_event, direct_event, event_boundary, read_stream_chunk,
};
use crate::{
    lemonade::{
        EmbeddedLemonade, GpuResourceManager, LemonadeRuntime, LemonadeRuntimeProfile,
        LoadedProfileKey,
        chat_run::WeakChatEventSink,
        client::LemonadeHttpClient,
        owned_native::{BackendProof, OwnedNative as OwnedChat},
        runtime::direct_admission::DirectProfile,
        serving_admission::{
            ServingAdmission,
            transport::{OnWire, OwnedTransport, PolicyDispatch, WireOutcome},
        },
    },
    queue::{CancellationToken, InferenceError, InferenceResult, TimeoutClass},
    routing_activation::{PreparedRoute, ProfileGeneration, RouteTarget},
    routing_policy::RouteClass,
};

/// Not exposed to the desktop or queue yet: they can still register competing
/// providers that evade admission. Activation-only callers and chat must be
/// given this same typed operation (not a separate load path) at cutover.
#[derive(Clone)]
pub(in crate::lemonade) struct StagedDirectChat {
    provider: LemonadeChatProvider,
    client: LemonadeHttpClient,
    runtime: Arc<LemonadeRuntime>,
    profile: Arc<DirectProfile>,
    serving: ServingAdmission,
    trust: DirectTrust,
    generation: ProfileGeneration,
}

static NEXT_DIRECT_GENERATION: AtomicU64 = AtomicU64::new(1);

impl StagedDirectChat {
    pub(in crate::lemonade) async fn new(
        provider: LemonadeChatProvider,
        runtime: Arc<LemonadeRuntime>,
        profile: &LemonadeRuntimeProfile,
        launcher: Arc<EmbeddedLemonade>,
    ) -> anyhow::Result<Self> {
        ensure!(
            Arc::ptr_eq(runtime.connection(), &launcher.connection()),
            "staged chat requires the launcher's exact connection"
        );
        // Reject unsupported routes without touching any runtime endpoints.
        let profile = DirectProfile::new(profile)?;
        let trust = DirectTrust::Owned(Arc::new(OwnedChat::attest(launcher).await?));
        Self::with_trust(provider, runtime, profile, trust)
    }

    fn with_trust(
        provider: LemonadeChatProvider,
        runtime: Arc<LemonadeRuntime>,
        profile: DirectProfile,
        trust: DirectTrust,
    ) -> anyhow::Result<Self> {
        ensure!(
            Arc::ptr_eq(provider.client.connection(), runtime.connection()),
            "staged chat provider and profile must use the same connection"
        );
        let serving = runtime.connection().serving_admission();
        let client = match &trust {
            DirectTrust::Owned(_) => {
                LemonadeHttpClient::fresh_direct_hop(runtime.connection().clone())?
            }
            #[cfg(test)]
            DirectTrust::Fixture(_) => provider.client.clone(),
            #[cfg(feature = "native-search-fixture")]
            DirectTrust::RigFixture(_) => provider.client.clone(),
        };
        Ok(Self {
            provider,
            client,
            runtime,
            profile: Arc::new(profile),
            serving,
            trust,
            generation: ProfileGeneration(NEXT_DIRECT_GENERATION.fetch_add(1, Ordering::Relaxed)),
        })
    }

    /// Retire the affected native serving tree and discharge only the fence
    /// that the exact chat exchange handed to its launcher.
    pub(in crate::lemonade) async fn teardown_and_recover(&self) -> anyhow::Result<bool> {
        match &self.trust {
            DirectTrust::Owned(owned) => {
                let recovered = owned.launcher.teardown_direct_chat().await?;
                if recovered {
                    self.runtime.set_direct_profile(None);
                }
                Ok(recovered)
            }
            #[cfg(test)]
            DirectTrust::Fixture(_) => Ok(false),
            #[cfg(feature = "native-search-fixture")]
            DirectTrust::RigFixture(_) => Ok(false),
        }
    }

    /// Candidate for picker/startup/root provider activation. No generation is
    /// sent and warming this profile does not reserve a later stream.
    pub(in crate::lemonade) async fn activate(
        &self,
        token: &CancellationToken,
    ) -> InferenceResult<bool> {
        self.run(token, None, None, None).await
    }

    pub(in crate::lemonade) fn start_run(
        &self,
        request: ChatRequest,
        gpu: Option<Arc<GpuResourceManager>>,
        cancellation: CancellationToken,
    ) -> ChatRunHandle {
        self.start_routed_run(request, gpu, cancellation, None)
    }

    async fn activate_routed(
        &self,
        token: &CancellationToken,
        policy: PreparedRoute,
    ) -> InferenceResult<bool> {
        self.run(token, None, None, Some(policy)).await
    }

    fn identity(&self) -> (RouteTarget, ProfileGeneration) {
        (
            RouteTarget {
                id: self.profile.model().to_owned(),
                model: self.profile.model().to_owned(),
                class: RouteClass::Cpu,
            },
            self.generation,
        )
    }

    pub(in crate::lemonade) fn start_routed_run(
        &self,
        request: ChatRequest,
        gpu: Option<Arc<GpuResourceManager>>,
        cancellation: CancellationToken,
        policy: Option<PreparedRoute>,
    ) -> ChatRunHandle {
        let route = self.clone();
        let token = cancellation.clone();
        // The joined caller driver handles event closure and exactly one
        // terminal. The actual profile guard is moved into the transport task.
        ChatRunContext {
            gpu,
            profile: None,
            cancellation,
        }
        .start(move |sink, gpu| async move {
            route
                .run(&token, gpu, Some((request, sink.downgrade())), policy)
                .await
                .map_err(|e| ChatRunError::Provider(e.to_string()))?;
            Ok(None)
        })
    }

    async fn run(
        &self,
        token: &CancellationToken,
        gpu: Option<Arc<GpuResourceManager>>,
        stream: Option<(ChatRequest, WeakChatEventSink)>,
        policy: Option<PreparedRoute>,
    ) -> InferenceResult<bool> {
        let body = stream
            .map(|(mut request, sink)| {
                if request
                    .model
                    .as_deref()
                    .is_some_and(|model| model != self.profile.model())
                {
                    return Err(InferenceError::provider(
                        "chat request does not match the leased profile",
                    ));
                }
                request.model = Some(self.profile.model().to_owned());
                let body = serde_json::to_value(self.provider.stream_body(&request))
                    .map_err(InferenceError::provider)?;
                Ok((body, sink))
            })
            .transpose()?;
        let guard = self.runtime.lock_direct_profile(token).await?;
        let gpu = tokio::select! {
            biased;
            _ = token.cancelled() => return Err(token.error()),
            guard = async { match gpu { Some(gpu) => Some(gpu.begin_llm().await), None => None } } => guard,
        };
        let runtime = self.runtime.clone();
        let profile = self.profile.clone();
        let trust = self.trust.clone();
        let client = self.client.clone();
        let waiting = Instant::now();
        let policy = policy.map(|prepared| PolicyDispatch {
            prepared,
            target_id: self.profile.model().to_owned(),
            generation: self.generation,
        });
        self.serving
            .run_owned_exclusive_with_policy(token, policy, move |session| {
                Box::pin(async move {
                    let (_profile, _gpu) = (guard, gpu);
                    tracing::debug!(
                        role = "direct_chat",
                        policy = "server_exclusive",
                        active_count = 1,
                        elapsed_us = waiting.elapsed().as_micros() as u64,
                        "Lemonade admission granted"
                    );
                    let loaded = profile.activate(&runtime, session, &trust, &client).await?;
                    let proof = session
                        .prepare(trust.bind_backend(&client, profile.key()))
                        .await;
                    if !session.awaiting_policy_handoff() {
                        runtime
                            .set_direct_profile(proof.as_ref().ok().map(|_| profile.key().clone()));
                    }
                    let proof = proof?;
                    if !session.awaiting_policy_handoff() {
                        runtime.set_direct_model(Some(profile.model()));
                    }
                    if let Some((body, sink)) = body {
                        route_turn(
                            &runtime,
                            &profile,
                            &trust,
                            &client,
                            session,
                            proof.as_ref(),
                            body,
                            sink,
                        )
                        .await?;
                    }
                    Ok(loaded)
                })
            })
            .await
    }
}

// Logical output is not the handoff. The pinned wire exchange and same-child
// confirmation together can acknowledge a turn.
#[allow(clippy::too_many_arguments)]
async fn route_turn<T>(
    runtime: &LemonadeRuntime,
    profile: &DirectProfile,
    trust: &DirectTrust,
    client: &LemonadeHttpClient,
    session: &mut OwnedTransport<'_, T>,
    proof: Option<&trust::BoundBackend>,
    body: serde_json::Value,
    sink: WeakChatEventSink,
) -> InferenceResult<()> {
    route_chat_exchange(
        runtime,
        profile,
        trust,
        client,
        session,
        ChatTerminal { proof, lend: false },
        |discard_output| {
            stream_exchange(client, body, sink, discard_output, || {
                trust.check_before_output(proof)
            })
        },
    )
    .await
}

struct ChatTerminal<'a> {
    proof: Option<&'a trust::BoundBackend>,
    lend: bool,
}

async fn route_chat_exchange<T, U, F>(
    runtime: &LemonadeRuntime,
    profile: &DirectProfile,
    trust: &DirectTrust,
    client: &LemonadeHttpClient,
    session: &mut OwnedTransport<'_, T>,
    terminal: ChatTerminal<'_>,
    exchange: impl FnOnce(tokio_util::sync::CancellationToken) -> F,
) -> InferenceResult<U>
where
    F: std::future::Future<Output = WireOutcome<U>>,
{
    let service = Instant::now();
    let dispatch = |wire| async {
        let OnWire {
            discard_output,
            recovery,
        } = wire;
        if let Err(error) = trust.check_router() {
            // The request has not been constructed or sent. This error does
            // not create a pause that can be borrowed as a completed turn.
            return WireOutcome::TrustedCompletion(Err(InferenceError::provider(error)));
        }
        runtime.set_direct_model(Some(profile.model()));
        runtime.set_direct_profile(Some(profile.key().clone()));
        trust.retain_recovery(recovery);
        let outcome = exchange(discard_output).await;
        if matches!(outcome, WireOutcome::TrustedCompletion(_)) {
            // The SSE protocol is only terminal for this same route. A
            // crash/reload or differing child is not evidence after SSE.
            if let Err(error) = trust
                .confirm_backend(client, profile.key(), terminal.proof)
                .await
            {
                runtime.set_direct_profile(None);
                return WireOutcome::Uncertain(error);
            }
        }
        outcome
    };
    let result = if terminal.lend {
        session.exchange_chat_turn(dispatch).await
    } else {
        session.exchange(dispatch).await
    };
    tracing::debug!(
        role = "direct_chat",
        elapsed_us = service.elapsed().as_micros() as u64,
        "Lemonade stream service ended"
    );
    result
}

const CANONICAL_DONE: &[u8] = b"data: [DONE]\n\n";

async fn open_chat_stream(
    client: &LemonadeHttpClient,
    body: &serde_json::Value,
    deadline: tokio::time::Instant,
) -> anyhow::Result<reqwest::Response> {
    let response = tokio::time::timeout_at(deadline, client.post_stream("/chat/completions", body))
        .await
        .context("Lemonade first token timeout waiting for headers")??;
    let headers = response.headers();
    let transfer_encodings = headers.get_all(header::TRANSFER_ENCODING);
    let mut encodings = transfer_encodings.iter();
    // Checking only the first field can disagree with the HTTP decoder
    // and mistake close-delimited EOF for a complete chunked response.
    ensure!(
        response.status() == StatusCode::OK
            && response.version() == Version::HTTP_11
            && encodings.next().is_some_and(|value| value == "chunked")
            && encodings.next().is_none()
            && !headers.contains_key(header::CONTENT_LENGTH)
            && headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.split(';').next() == Some("text/event-stream")),
        "unverified Lemonade chat response framing"
    );
    Ok(response)
}

async fn stream_exchange(
    client: &LemonadeHttpClient,
    body: serde_json::Value,
    sink: WeakChatEventSink,
    discard_output: tokio_util::sync::CancellationToken,
    check_before_output: impl FnOnce() -> anyhow::Result<()>,
) -> WireOutcome<()> {
    let result = async {
        let timeouts = client.connection().timeouts();
        let deadline = tokio::time::Instant::now() + timeouts.first_token;
        let response = open_chat_stream(client, &body, deadline).await?;
        let mut buffer = Vec::new();
        let mut bytes = response.bytes_stream();
        let mut semantic_seen = false;
        let mut check_before_output = Some(check_before_output);
        let mut finished = false;
        let mut usage_seen = false;
        let mut terminal = None;
        let mut publish = true;
        while let Some(chunk) =
            read_stream_chunk(&mut bytes, &timeouts, deadline, semantic_seen).await?
        {
            buffer.extend_from_slice(&chunk);
            let mut consumed = 0;
            while terminal.is_none()
                && let Some((length, delimiter)) = event_boundary(&buffer[consumed..])
            {
                let start = consumed;
                let end = start + length;
                consumed = end + delimiter;
                match decode_sse_event(&buffer[start..end])? {
                    SseEvent::Done => {
                        ensure!(finished, "Lemonade sent [DONE] without one final choice");
                        terminal = Some(&buffer[start..consumed] == CANONICAL_DONE);
                    }
                    SseEvent::Tokens { tokens, .. } => {
                        if !tokens.is_empty() {
                            // The pinned router can retry before it sends any
                            // output. Recheck the original process before
                            // publishing a newly observed answer.
                            if let Some(check) = check_before_output.take() {
                                check()?;
                            }
                            semantic_seen = true;
                        }
                        for token in tokens {
                            match &token {
                                StreamToken::FinishReason(reason) => {
                                    ensure!(
                                        !finished && matches!(reason.as_str(), "stop" | "length"),
                                        "unsupported Lemonade final choice"
                                    );
                                    finished = true;
                                }
                                StreamToken::Content(_) | StreamToken::Thinking(_) => {
                                    ensure!(
                                        !finished,
                                        "Lemonade sent another delta after its final choice"
                                    );
                                }
                                StreamToken::Usage(_) => {
                                    ensure!(
                                        finished && !usage_seen,
                                        "unexpected Lemonade usage event"
                                    );
                                    usage_seen = true;
                                }
                            }
                            if publish && let Some(event) = direct_event(token) {
                                publish = tokio::select! {
                                    biased;
                                    _ = discard_output.cancelled() => false,
                                    sent = sink.send(event) => sent.is_ok(),
                                };
                            }
                        }
                    }
                }
            }
            buffer.drain(..consumed);
            if let Some(canonical) = terminal {
                // The pinned proxy detects [DONE] per upstream write callback.
                // A split marker is forwarded intact but can cause it to append
                // exactly one more canonical marker on a clean transfer.
                ensure!(
                    buffer.is_empty() || (canonical && CANONICAL_DONE.starts_with(&buffer)),
                    "Lemonade sent unexpected bytes after [DONE]"
                );
            }
        }
        // HTTP framing is explicit, so clean body completion is distinct from
        // a socket close. Even the proxy's final chunk is not sufficient alone:
        // the pinned router can end framing for errors and append [DONE].
        ensure!(
            terminal.is_some() && (buffer.is_empty() || buffer == CANONICAL_DONE),
            "Lemonade chat ended without a complete acknowledged terminal"
        );
        Ok::<_, anyhow::Error>(())
    }
    .await;
    match result {
        Ok(()) => WireOutcome::TrustedCompletion(Ok(())),
        Err(error) => WireOutcome::Uncertain(InferenceError::classify_timeout(
            error,
            TimeoutClass::Provider,
        )),
    }
}

mod trust;
pub(in crate::lemonade) use trust::DirectTrust;

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;
