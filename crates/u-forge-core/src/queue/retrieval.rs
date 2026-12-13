//! Bounded ingress for ordinary Lemonade. A producer may hand off one batch,
//! one ad-hoc request and one search stage (including rerank) process-wide.
//! These are demand bounds, not execution slots. In particular search never
//! waits on a local worker before the serving owner's queue deadline starts.

use std::sync::Arc;

use tokio::{runtime::Handle, sync::Semaphore};
use tracing::Instrument;

use super::{
    InferenceError,
    admission::EmbeddingOrigin,
    dispatch::ADMITTED_SEARCH_DEMAND,
    jobs::{EmbedJob, JobContext, RerankJob},
    lifecycle::OneShotReporter,
    workers::execute_service_embedding,
};
use crate::{LemonadeProvider, lemonade::LemonadeRerankProvider};

static AD_HOC_DEMAND: Semaphore = Semaphore::const_new(1);
// Application-side safety ceilings, not an estimate of stream interruption.
const MAX_QUERY_BYTES: usize = 64 * 1024;
const MAX_DOCUMENTS: usize = 128;
const MAX_DOCUMENT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Default)]
pub(super) struct RetrievalRoutes {
    pub(super) embedding: Option<Route<LemonadeProvider>>,
    pub(super) rerank: Option<Route<LemonadeRerankProvider>>,
}

/// Preserve the builder's executor even if a synchronous submission arrives
/// from another runtime or a thread without a Tokio context.
#[derive(Clone)]
pub(super) struct Route<T> {
    executor: Handle,
    provider: Arc<T>,
}

impl<T> Route<T> {
    pub(super) fn new(provider: T) -> Self {
        Self {
            executor: Handle::current(),
            provider: Arc::new(provider),
        }
    }
}

fn unavailable<T>(
    context: JobContext,
    response: tokio::sync::oneshot::Sender<super::InferenceResult<T>>,
    capability: &'static str,
    error: InferenceError,
) {
    if let Some(reporter) = OneShotReporter::begin(context, response, capability, "Lemonade", false)
    {
        reporter.finish(Err(error));
    }
}

impl Route<LemonadeProvider> {
    pub(super) fn submit(&self, job: EmbedJob) {
        let provider = self.provider.clone();
        match job {
            EmbedJob::Single {
                context,
                text,
                origin,
                response,
            } => {
                let demand = match origin {
                    EmbeddingOrigin::UserSearch if text.len() > MAX_QUERY_BYTES => {
                        return unavailable(
                            context,
                            response,
                            "embedding",
                            InferenceError::CapabilityUnavailable {
                                capability: "bounded semantic query",
                            },
                        );
                    }
                    EmbeddingOrigin::UserSearch => &ADMITTED_SEARCH_DEMAND,
                    EmbeddingOrigin::AdHoc => &AD_HOC_DEMAND,
                    EmbeddingOrigin::Bulk => unreachable!("bulk tails are batch jobs"),
                };
                let Ok(permit) = demand.try_acquire() else {
                    return unavailable(context, response, "embedding", InferenceError::FabricBusy);
                };
                self.executor.spawn(async move {
                    execute_service_embedding(
                        context,
                        response,
                        origin,
                        text.len(),
                        Some(permit),
                        |token| {
                            let provider = &provider;
                            let text = text.clone();
                            async move {
                                let mut vectors =
                                    provider.vectors(vec![text], origin, &token).await?;
                                Ok(vectors.pop().expect("singleton response validated"))
                            }
                        },
                    )
                    .await;
                });
            }
            EmbedJob::Batch {
                context,
                texts,
                response,
            } => {
                // JobContext already owns bulk demand, including in backoff.
                self.executor.spawn(async move {
                    let bytes = texts.iter().map(String::len).sum();
                    execute_service_embedding(
                        context,
                        response,
                        EmbeddingOrigin::Bulk,
                        bytes,
                        None,
                        |token| {
                            let provider = &provider;
                            let texts = texts.clone();
                            async move { provider.vectors(texts, EmbeddingOrigin::Bulk, &token).await }
                        },
                    ).await;
                });
            }
        }
    }
}

impl Route<LemonadeRerankProvider> {
    pub(super) fn submit(&self, job: RerankJob) {
        let RerankJob {
            context,
            response,
            query,
            documents,
            top_n,
        } = job;
        if query.len() > MAX_QUERY_BYTES
            || documents.len() > MAX_DOCUMENTS
            || documents.iter().map(String::len).sum::<usize>() > MAX_DOCUMENT_BYTES
        {
            return unavailable(
                context,
                response,
                "reranking",
                InferenceError::CapabilityUnavailable {
                    capability: "bounded reranking",
                },
            );
        }
        let Ok(permit) = ADMITTED_SEARCH_DEMAND.try_acquire() else {
            return unavailable(context, response, "reranking", InferenceError::FabricBusy);
        };
        let provider = self.provider.clone();
        self.executor.spawn(async move {
            let Some(mut reporter) =
                OneShotReporter::begin(context, response, "reranking", "Lemonade", false)
            else {
                return;
            };
            let token = reporter.cancellation().clone();
            let span = reporter.span().clone();
            let result = async {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => Err(token.error()),
                    error = reporter.receiver_closed() => Err(error),
                    result = provider.rerank_cancellable(&query, documents, top_n, &token) => result,
                }
            }
            .instrument(span)
            .await;
            drop(permit);
            reporter.finish(token.check_cancelled().and(result));
        });
    }
}
