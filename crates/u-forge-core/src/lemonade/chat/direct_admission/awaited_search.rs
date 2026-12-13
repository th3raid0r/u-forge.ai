//! Single awaited graph search. Only the owned pinned transport can lend.

pub mod rig_bridge;
mod tool_call;

use super::{
    ChatTerminal, DirectTrust, StagedDirectChat, route_chat_exchange, trust::BoundBackend,
};
use crate::{
    KnowledgeGraph,
    ai::embeddings::EmbeddingProvider,
    lemonade::{
        embedding::admitted::AdmittedEmbedding,
        serving_admission::transport::{OwnedTransport, WireOutcome},
    },
    queue::{InferenceError, InferenceResult},
    search::{HybridSearchConfig, SearchResponse, execute_native_awaited},
};
use tool_call::{CompletedTurn, Turn, read_turn};

const MAX_QUERY_BYTES: usize = 1024;

impl StagedDirectChat {
    async fn framed_native_turn<T>(
        &self,
        session: &mut OwnedTransport<'_, T>,
        proof: Option<&BoundBackend>,
        body: &serde_json::Value,
        turn: Turn,
    ) -> InferenceResult<CompletedTurn> {
        let response_model = match &self.trust {
            // Without a child --alias override, b12973 tags the stream with
            // its executing checkpoint path, not the router's catalog ID.
            DirectTrust::Owned(_) => {
                self.profile.key().checkpoint.as_deref().ok_or_else(|| {
                    InferenceError::provider("missing native chat model checkpoint")
                })?
            }
            #[cfg(test)]
            DirectTrust::Fixture(_) => self.profile.model(),
            #[cfg(feature = "native-search-fixture")]
            DirectTrust::RigFixture(_) => self.profile.model(),
        };
        route_chat_exchange(
            &self.runtime,
            &self.profile,
            &self.trust,
            &self.client,
            session,
            ChatTerminal {
                proof,
                lend: turn.permits_search(),
            },
            |_| async {
                // Confirm the incumbent at the answer's first wire poll as
                // well as during read-only resume preparation. Lost proof
                // here means no POST, not an uncertain exchange to drain.
                if !turn.permits_search()
                    && let Err(error) = self.trust.check_before_output(proof)
                {
                    self.runtime.set_direct_profile(None);
                    return WireOutcome::TrustedCompletion(Err(InferenceError::provider(error)));
                }
                read_turn(&self.client, body, response_model, turn).await
            },
        )
        .await
    }

    /// The caller owns the profile lock and this exact transport throughout
    /// the chat run. Only a source-verified terminal from its last exchange
    /// makes this call possible. No caller gets a detachable priority token.
    async fn awaited_graph_search<T: Send>(
        &self,
        session: &mut OwnedTransport<'_, T>,
        graph: &KnowledgeGraph,
        standard: Option<&AdmittedEmbedding>,
        query: &str,
        config: &HybridSearchConfig,
    ) -> InferenceResult<SearchResponse> {
        if query.len() > MAX_QUERY_BYTES {
            return Err(InferenceError::provider(
                "native tool search query exceeds the byte limit",
            ));
        }
        let standard = standard
            .filter(|adapter| adapter.is_native_standard_for(self.runtime.connection()))
            .and_then(|adapter| Some((adapter, adapter.embedding_space()?)));
        let token = session.cancellation();
        let result = {
            let mut child = session.awaited_chat_search()?;
            let stage = standard.as_ref().map(|(adapter, space)| {
                (space, async move {
                    let mut transport = child.transport();
                    // Capacity is about residency, not about what a chat
                    // terminal proves. Never load a lane to make it fit.
                    transport
                        .prepare(self.profile.verify_resident(
                            &self.trust,
                            &self.client,
                            Some(adapter.model()),
                        ))
                        .await?;
                    adapter
                        .awaited_resident_query(&mut transport, query.to_owned())
                        .await
                })
            });
            execute_native_awaited(graph, query, config, token, stage).await
        };
        // Do not turn uncertainty into a successful continuation just because
        // FTS produced results. A child fence blocks the very next chat send.
        session.check_resumable()?;
        result.map_err(InferenceError::provider)
    }

    async fn revalidate_chat_resume<T>(
        &self,
        session: &mut OwnedTransport<'_, T>,
        incumbent: Option<&BoundBackend>,
    ) -> InferenceResult<()> {
        let verified = session
            .prepare(async {
                self.profile
                    .verify_resident(&self.trust, &self.client, None)
                    .await?;
                self.trust
                    .confirm_backend(&self.client, self.profile.key(), incumbent)
                    .await
            })
            .await;
        if verified.is_err() {
            self.runtime.set_direct_profile(None);
        }
        verified?;
        session.check_resumable()
    }

    /// Bounded, test-only bridge, not a Rig runner: one model-emitted search
    /// call and one answer. Only this driver can see the paused reservation.
    #[cfg(test)]
    pub(super) fn start_search_proof(
        &self,
        graph: std::sync::Arc<KnowledgeGraph>,
        standard: Option<AdmittedEmbedding>,
    ) -> (
        super::ChatRunHandle,
        tokio::sync::oneshot::Receiver<SearchResponse>,
    ) {
        use super::{ChatRequest, ChatRunContext, ChatRunError};
        use crate::{
            lemonade::{ChatEvent, ChatMessage},
            queue::CancellationToken,
        };
        use tool_call::declare_search;

        let route = self.clone();
        let (report, search) = tokio::sync::oneshot::channel();
        let cancellation = CancellationToken::new();
        let token = cancellation.clone();
        let run = ChatRunContext {
            gpu: None,
            profile: None,
            cancellation,
        }
        .start(move |sink, _| async move {
            let guard = route
                .runtime
                .lock_direct_profile(&token)
                .await
                .map_err(ChatRunError::Interrupted)?;
            let (result, answer) = route
                .serving
                .clone()
                .run_owned_exclusive(&token, move |session| {
                    Box::pin(async move {
                        let _guard = guard;
                        route
                            .profile
                            .activate(&route.runtime, session, &route.trust, &route.client)
                            .await?;
                        let proof = session
                            .prepare(route.trust.bind_backend(&route.client, route.profile.key()))
                            .await?;
                        let mut body = serde_json::to_value(route.provider.stream_body(&ChatRequest {
                            model: Some(route.profile.model().to_owned()),
                            ..ChatRequest::new(vec![ChatMessage::user(
                                "Use search_hybrid with the query reef. Then answer with the location name from the tool result.",
                            )]).with_max_tokens(96).with_temperature(0.0).with_thinking(false)
                        })).map_err(InferenceError::provider)?;
                        declare_search(&mut body);
                        let CompletedTurn { call, text, .. } = route.framed_native_turn(
                            session, proof.as_ref(), &body, Turn::Search,
                        ).await?;
                        let call = call.ok_or_else(|| InferenceError::provider("missing native search tool call"))?;
                        let result = route.awaited_graph_search(
                            session, &graph, standard.as_ref(), &call.query, &call.config,
                        ).await?;
                        call.continue_with(&mut body, text, &result).map_err(InferenceError::provider)?;
                        // Revalidate the original child on this reservation
                        // and profile guard just before the new wire handoff.
                        route.revalidate_chat_resume(session, proof.as_ref()).await?;
                        let answer = route.framed_native_turn(
                            session, proof.as_ref(), &body, Turn::Answer,
                        ).await?;
                        Ok((result, answer))
                    })
                })
                .await
                .map_err(|err| ChatRunError::Provider(err.to_string()))?;
            if !answer.text.is_empty() {
                sink.send(ChatEvent::TextDelta(answer.text)).await?;
            }
            if let Some(usage) = answer.usage {
                sink.send(ChatEvent::Usage(usage)).await?;
            }
            sink.check_open()?;
            let _ = report.send(result);
            Ok(None)
        });
        (run, search)
    }
}
