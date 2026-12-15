//! Cross-encoder reranking via Lemonade Server.

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tracing::debug;

use std::{sync::Arc, time::Instant};

use super::client::{LemonadeConnection, LemonadeHttpClient};
use super::load::ModelLoadOptions;
use super::retrieval::{RetrievalProfile, exchange, prepare_inference};
use crate::queue::{CancellationToken, InferenceResult, TimeoutClass, admission::EmbeddingOrigin};

/// A single ranked document returned by [`LemonadeRerankProvider::rerank`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RerankDocument {
    /// Original zero-based index in the input `documents` slice.
    pub index: usize,
    /// Relevance score — higher is more relevant.
    pub score: f32,
    /// The original document text, if the server echoed it back.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
}

/// Provider abstraction for document reranking.
///
/// The production implementation calls Lemonade Server, while tests can inject
/// deterministic in-memory providers through the normal [`InferenceQueue`]
/// worker path.
#[async_trait]
pub trait RerankProvider: Send + Sync {
    /// The queue needs the concrete adapter to pass the parent token through
    /// admission and every send rather than cancelling only the result future.
    #[doc(hidden)]
    fn as_lemonade(&self) -> Option<&LemonadeRerankProvider> {
        None
    }

    /// Rank `documents` by relevance to `query`.
    async fn rerank(
        &self,
        query: &str,
        documents: Vec<String>,
        top_n: Option<usize>,
    ) -> Result<Vec<RerankDocument>>;
}

/// Opt-in, content-free call measurements shared by provider clones.
#[derive(Clone, Debug, Default)]
pub struct RerankTrace(Arc<parking_lot::Mutex<Vec<RerankCall>>>);

#[derive(Debug)]
pub struct RerankCall {
    pub start: Instant,
    pub end: Instant,
    pub items: usize,
    pub text_bytes: usize,
    pub succeeded: bool,
}

impl RerankTrace {
    pub fn take(&self) -> Vec<RerankCall> {
        std::mem::take(&mut *self.0.lock())
    }
}

/// Reranker via `POST /api/v1/rerank` on Lemonade Server.
///
/// Factory profiles are activated on first use, under the same reservation
/// as the request. Construction does not warm an optional search stage.
#[derive(Debug, Clone)]
pub struct LemonadeRerankProvider {
    client: LemonadeHttpClient,
    profile: Option<RetrievalProfile>,
    trace: Option<RerankTrace>,
    /// The reranker model id (e.g. `"bge-reranker-v2-m3-GGUF"`).
    pub model: String,
}

impl LemonadeRerankProvider {
    /// Construct with an explicit base URL and model id.
    pub fn new(base_url: &str, model: &str) -> Self {
        Self {
            client: LemonadeHttpClient::new(base_url),
            trace: None,
            profile: None,
            model: model.to_string(),
        }
    }

    pub fn from_connection(connection: Arc<LemonadeConnection>, model: &str) -> Self {
        Self {
            client: LemonadeHttpClient::from_connection(connection),
            trace: None,
            profile: None,
            model: model.to_string(),
        }
    }

    /// Measure completed calls including admission, without wrapping the provider.
    pub fn with_trace(mut self, trace: RerankTrace) -> Self {
        self.trace = Some(trace);
        self
    }

    pub(super) fn with_profile(mut self, profile: RetrievalProfile) -> Self {
        self.profile = Some(profile);
        self
    }

    /// Explicitly load this model via `POST /api/v1/load` with the given options.
    ///
    /// Call this before the first [`rerank`](Self::rerank) to override server
    /// defaults — in particular `ctx_size` and batch sizes.  Without an
    /// explicit load the server may use a very small default context window
    /// (e.g. 512 tokens) that causes truncation on longer document passages.
    ///
    /// Catalog IDs are hints only. Reconcile with the live service instead.
    pub async fn load(&self, opts: &ModelLoadOptions, _already_loaded: &[String]) -> Result<()> {
        let mut profile = RetrievalProfile::inferred(&self.model, opts);
        let provider = self.clone();
        self.client
            .connection()
            .serving_admission()
            .run_owned_exclusive(&CancellationToken::new(), move |session| {
                Box::pin(async move {
                    profile
                        .activate(
                            session,
                            &provider.client,
                            &provider.model,
                            super::Capability::Reranking,
                        )
                        .await
                })
            })
            .await?;
        Ok(())
    }

    /// Rerank `documents` by relevance to `query`.
    ///
    /// # Arguments
    ///
    /// * `query`     — The search query or reference text.
    /// * `documents` — Candidate documents to score and rank.
    /// * `top_n`     — If `Some(n)`, only the top-n results are returned.
    ///   Pass `None` to return scores for every document.
    ///
    /// Results are returned **sorted by descending score** (most relevant first).
    pub async fn rerank(
        &self,
        query: &str,
        documents: Vec<String>,
        top_n: Option<usize>,
    ) -> Result<Vec<RerankDocument>> {
        Ok(self
            .rerank_cancellable(
                query,
                documents,
                top_n,
                &CancellationToken::new(),
                crate::queue::admission::SearchPolicy::UNBOUND,
            )
            .await?)
    }

    pub(crate) async fn rerank_cancellable(
        &self,
        query: &str,
        documents: Vec<String>,
        top_n: Option<usize>,
        cancellation: &CancellationToken,
        policy: crate::queue::admission::SearchPolicy,
    ) -> InferenceResult<Vec<RerankDocument>> {
        let mut body = serde_json::json!({
            "model":     self.model,
            "query":     query,
            "documents": documents,
            "return_documents": true,
        });
        if let Some(n) = top_n {
            body["top_n"] = serde_json::json!(n);
        }

        let start = Instant::now();
        let measurement = self.trace.as_ref().map(|trace| {
            (
                trace,
                documents.len(),
                query.len() + documents.iter().map(String::len).sum::<usize>(),
            )
        });

        #[derive(Deserialize)]
        struct RerankResponseItem {
            index: usize,
            relevance_score: f32,
            #[serde(default)]
            document: Option<serde_json::Value>,
        }
        #[derive(Deserialize)]
        struct RerankResponse {
            results: Vec<RerankResponseItem>,
        }

        let mut provider = self.clone();
        let shape = provider.profile.as_ref().and_then(|profile| {
            profile.search_shape(
                crate::queue::admission::SearchStage::Rerank,
                query.len(),
                &documents,
            )
        });
        let response: InferenceResult<RerankResponse> = self
            .client
            .connection()
            .serving_admission()
            .run_retrieval_sequence(
                EmbeddingOrigin::Search(policy),
                shape,
                cancellation,
                move |session| {
                    Box::pin(async move {
                        let expected = if let Some(profile) = &mut provider.profile {
                            Some(
                                profile
                                    .activate(
                                        session,
                                        &provider.client,
                                        &provider.model,
                                        super::Capability::Reranking,
                                    )
                                    .await?,
                            )
                        } else {
                            None
                        };
                        let (_, post) = session
                            .prepare(prepare_inference(
                                &provider.client,
                                &body,
                                super::Capability::Reranking,
                                provider.profile.as_ref(),
                                expected.as_deref(),
                            ))
                            .await?;
                        exchange(session, "rerank", TimeoutClass::Provider, post).await
                    })
                },
            )
            .await;
        if let Some((trace, items, text_bytes)) = measurement {
            let end = Instant::now();
            trace.0.lock().push(RerankCall {
                start,
                end,
                items,
                text_bytes,
                succeeded: response.is_ok(),
            });
        }

        let mut results: Vec<RerankDocument> = response?
            .results
            .into_iter()
            .map(|item| {
                let document = item.document.and_then(|v| match v {
                    serde_json::Value::String(s) => Some(s),
                    serde_json::Value::Object(ref o) => {
                        o.get("text").and_then(|t| t.as_str()).map(str::to_string)
                    }
                    _ => None,
                });
                RerankDocument {
                    index: item.index,
                    score: item.relevance_score,
                    document,
                }
            })
            .collect();

        // Sort by descending relevance score.
        results.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        debug!(
            model = %self.model,
            n_docs = results.len(),
            duration_ms = start.elapsed().as_millis(),
            "Rerank complete"
        );

        Ok(results)
    }
}

#[async_trait]
impl RerankProvider for LemonadeRerankProvider {
    fn as_lemonade(&self) -> Option<&LemonadeRerankProvider> {
        Some(self)
    }

    async fn rerank(
        &self,
        query: &str,
        documents: Vec<String>,
        top_n: Option<usize>,
    ) -> Result<Vec<RerankDocument>> {
        LemonadeRerankProvider::rerank(self, query, documents, top_n).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn rerank_uses_the_canonical_endpoint() {
        let _guard = crate::lemonade::serving_admission::SHARED_OWNER_TEST
            .lock()
            .await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            use crate::lemonade::model_fixture;
            let mut socket = model_fixture::accept(&listener, |path| {
                model_fixture::direct(path, "llamacpp", "reranking")
            })
            .await;
            let mut request = Vec::new();
            let mut buffer = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut buffer).await.unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
            }
            let body = r#"{"results":[]}"#;
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            String::from_utf8(request).unwrap()
        });

        use crate::{
            lemonade::{BuiltProvider, Capability, ProviderSlot},
            queue::InferenceQueueBuilder,
        };
        let trace = RerankTrace::default();
        let provider = LemonadeRerankProvider::new(&format!("http://{address}/v1"), "reranker")
            .with_trace(trace.clone());
        let queue = InferenceQueueBuilder::new()
            .with_provider(BuiltProvider {
                name: "reranker".into(),
                capability: Capability::Reranking,
                provider: ProviderSlot::Rerank(Arc::new(provider)),
                weight: 1,
            })
            .build();
        assert!(queue.uses_lemonade_rerank_service());
        assert!(
            queue
                .rerank("query", vec!["document".into()], None)
                .await
                .is_ok()
        );
        let calls = trace.take();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].succeeded && calls[0].start <= calls[0].end);
        assert_eq!((calls[0].items, calls[0].text_bytes), (1, 13));
        assert!(trace.take().is_empty());
        let request = server.await.unwrap();
        assert!(request.starts_with("POST /v1/rerank HTTP/1.1\r\n"));
    }
}
