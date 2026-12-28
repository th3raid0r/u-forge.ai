//! Bounded ingress for ordinary Lemonade. A producer may hand off one bulk window,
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
    pub(super) search_admission: crate::config::SearchAdmission,
    pub(super) search_parent: Option<super::admission::SearchParent>,
    pub(super) embedding: Option<Route<LemonadeProvider>>,
    pub(super) companion: Option<Arc<crate::lemonade::SelectedModel>>,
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

type Response<T> = tokio::sync::oneshot::Sender<super::InferenceResult<T>>;

/// A runtime may drop a spawned task without ever polling it. Until the
/// first poll transfers ownership to OneShotReporter, retire it as pending.
struct Pending<T> {
    job: Option<(JobContext, Response<T>)>,
    capability: &'static str,
}

impl<T> Pending<T> {
    fn new(context: JobContext, response: Response<T>, capability: &'static str) -> Self {
        Self {
            job: Some((context, response)),
            capability,
        }
    }

    fn into_parts(mut self) -> (JobContext, Response<T>) {
        self.job.take().expect("pending job is consumed only once")
    }
}

impl<T> Drop for Pending<T> {
    fn drop(&mut self) {
        if let Some((context, response)) = self.job.take() {
            OneShotReporter::retire_pending(context, response, self.capability);
        }
    }
}

fn unavailable<T>(
    context: JobContext,
    response: Response<T>,
    capability: &'static str,
    error: InferenceError,
) {
    if let Some(reporter) = OneShotReporter::begin(context, response, capability, "Lemonade") {
        reporter.finish(Err(error));
    }
}

impl Route<LemonadeProvider> {
    /// At most one cold activation attempt per producer, only when there
    /// really is a second batch. Recheck both live claims on subsequent
    /// windows; the owner still revalidates every physical attempt.
    pub(super) async fn companion(
        &self,
        candidate: &mut Option<&crate::lemonade::SelectedModel>,
        cached: &mut Option<Self>,
        cancellation: &super::CancellationToken,
    ) -> Option<Self> {
        if let Some(route) = cached {
            let (first, second) = tokio::join!(
                self.provider.resident_claim(),
                route.provider.resident_claim()
            );
            return (!first.conflicts_with(&second)).then(|| route.clone());
        }
        let selected = candidate.take()?;
        match self
            .provider
            .activate_companion(selected, cancellation)
            .await
        {
            Ok(provider) => {
                *cached = Some(Self {
                    executor: self.executor.clone(),
                    provider: Arc::new(provider),
                });
                cached.clone()
            }
            Err(InferenceError::FabricBusy) => {
                *candidate = Some(selected);
                None
            }
            Err(error) => {
                tracing::debug!(%error, "No independent embedding companion; staying serial");
                None
            }
        }
    }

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
                    EmbeddingOrigin::Search(_) if text.len() > MAX_QUERY_BYTES => {
                        return unavailable(
                            context,
                            response,
                            "embedding",
                            InferenceError::CapabilityUnavailable {
                                capability: "bounded semantic query",
                            },
                        );
                    }
                    EmbeddingOrigin::Search(_) => &ADMITTED_SEARCH_DEMAND,
                    EmbeddingOrigin::AdHoc => &AD_HOC_DEMAND,
                    EmbeddingOrigin::Bulk | EmbeddingOrigin::BulkCompanion => {
                        unreachable!("bulk tails are batch jobs")
                    }
                };
                let Ok(permit) = demand.try_acquire() else {
                    return unavailable(context, response, "embedding", InferenceError::FabricBusy);
                };
                let pending = Pending::new(context, response, "embedding");
                self.executor.spawn(async move {
                    let (context, response) = pending.into_parts();
                    execute_service_embedding(
                        context,
                        response,
                        origin.clone(),
                        text.len(),
                        Some(permit),
                        |token| provider.single(text.clone(), origin.clone(), token),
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
                let pending = Pending::new(context, response, "embedding");
                self.executor.spawn(async move {
                    let bytes = texts.iter().map(String::len).sum();
                    let (context, response) = pending.into_parts();
                    execute_service_embedding(
                        context,
                        response,
                        EmbeddingOrigin::Bulk,
                        bytes,
                        None,
                        |token| provider.batch(texts.clone(), token),
                    )
                    .await;
                });
            }
        }
    }
}

impl Route<LemonadeRerankProvider> {
    pub(super) fn submit(&self, job: RerankJob, policy: super::admission::SearchPolicy) {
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
        let pending = Pending::new(context, response, "reranking");
        self.executor.spawn(async move {
            let (context, response) = pending.into_parts();
            let Some(mut reporter) =
                OneShotReporter::begin(context, response, "reranking", "Lemonade")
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
                    result = provider.rerank_cancellable(&query, documents, top_n, &token, policy) => result,
                }
            }
            .instrument(span)
            .await;
            drop(permit);
            reporter.finish(token.check_cancelled().and(result));
        });
    }
}
