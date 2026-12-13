//! Native CPU seam for a single awaited graph search. Not hooked to Rig or
//! desktop: only the direct pinned transport can mark a terminal today.

use super::{StagedDirectChat, trust::BoundBackend};
use crate::{
    KnowledgeGraph,
    ai::embeddings::EmbeddingProvider,
    lemonade::{
        embedding::admitted::AdmittedEmbedding, serving_admission::transport::OwnedTransport,
    },
    queue::{InferenceError, InferenceResult},
    search::{SearchResponse, execute_native_awaited},
};

const MAX_QUERY_BYTES: usize = 1024;

impl StagedDirectChat {
    /// The caller owns the profile lock and this exact transport throughout
    /// the chat run. Only a source-verified terminal from its last exchange
    /// makes this call possible. No caller gets a detachable priority token.
    pub(super) async fn awaited_graph_search<T: Send>(
        &self,
        session: &mut OwnedTransport<'_, T>,
        incumbent: Option<&BoundBackend>,
        graph: &KnowledgeGraph,
        standard: Option<&AdmittedEmbedding>,
        query: &str,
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
            execute_native_awaited(graph, query, token, stage).await
        };
        // Do not turn uncertainty into a successful continuation just because
        // FTS produced results. A child fence blocks the very next chat send.
        session.check_resumable()?;
        let response = result.map_err(InferenceError::provider)?;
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
        session.check_resumable()?;
        Ok(response)
    }

    /// Stand-in for the missing Rig orchestration, used by both the actual
    /// pinned transport proof and the deterministic loopback barriers.
    #[cfg(test)]
    pub(super) fn start_search_proof(
        &self,
        graph: std::sync::Arc<KnowledgeGraph>,
        standard: Option<AdmittedEmbedding>,
    ) -> (
        super::ChatRunHandle,
        tokio::sync::oneshot::Receiver<SearchResponse>,
    ) {
        use super::{ChatRequest, ChatRunContext, ChatRunError, route_turn};
        use crate::{lemonade::ChatMessage, queue::CancellationToken};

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
            let publisher = sink.downgrade();
            let guard = route
                .runtime
                .lock_direct_profile(&token)
                .await
                .map_err(ChatRunError::Interrupted)?;
            route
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
                        let body = |input: &str| {
                            serde_json::to_value(
                                route.provider.stream_body(&ChatRequest {
                                    model: Some(route.profile.model().to_owned()),
                                    ..ChatRequest::new(vec![ChatMessage::user(input)])
                                        .with_max_tokens(24)
                                        .with_thinking(false)
                                }),
                            )
                            .unwrap()
                        };
                        route_turn(
                            &route.runtime,
                            &route.profile,
                            &route.trust,
                            &route.client,
                            session,
                            proof.as_ref(),
                            body("Name two animals."),
                            publisher.clone(),
                        )
                        .await?;
                        let result = route
                            .awaited_graph_search(
                                session,
                                proof.as_ref(),
                                &graph,
                                standard.as_ref(),
                                "reef",
                            )
                            .await?;
                        let name = result
                            .results
                            .first()
                            .map(|hit| hit.node.name.clone())
                            .unwrap_or_default();
                        let _ = report.send(result);
                        route_turn(
                            &route.runtime,
                            &route.profile,
                            &route.trust,
                            &route.client,
                            session,
                            proof.as_ref(),
                            body(&name),
                            publisher,
                        )
                        .await?;
                        Ok(None)
                    })
                })
                .await
                .map_err(|err| ChatRunError::Provider(err.to_string()))
        });
        (run, search)
    }
}
