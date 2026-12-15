//! [`InferenceQueue`] struct, its public API, and its [`QueueStats`] snapshot type.

use std::sync::Arc;

use anyhow::anyhow;
use tokio::sync::{Semaphore, SemaphorePermit, mpsc, oneshot};
use tracing::instrument;

use crate::ai::embeddings::EmbeddingSpace;
use crate::lemonade::{
    ChatCompletionResponse, ChatRequest, KokoroVoice, RerankDocument, StreamToken,
};

use super::embedding::EmbedDispatcher;
use super::jobs::{
    EmbedJob, GenerateJob, GenerateStreamJob, JobContext, RerankJob, SynthesizeJob, TranscribeJob,
    WorkQueue,
};
use super::lifecycle::{
    CancellationToken, InferenceError, InferenceJob, InferenceResult, JobCompletion,
    StreamingInferenceJob, submit_one_shot,
};
use super::telemetry::{QueueCounters, QueueMetrics};

/// On a 1,024-chunk Lemonade CPU fixture, throughput plateaued around 16–32
/// inputs. Use 32 to halve the request count again without doubling payloads to 64.
const BULK_BATCH_SIZE: usize = 32;

impl crate::config::BackgroundIndexing {
    fn batch_size(self) -> usize {
        match self {
            Self::Throughput => BULK_BATCH_SIZE,
            Self::Balanced => 16,
            Self::Responsive => 8,
        }
    }
}

// One independently admitted user-search stage may wait or run across all
// lanes and reranking. Contention degrades without building a predispatch queue.
pub(super) static ADMITTED_SEARCH_DEMAND: Semaphore = Semaphore::const_new(1);

// One producer window across standard/HQ and rebuilds, retained by every
// submitted job through retries. Only a proven companion can widen it to two.
// Physical admission and transport settlement remain the serving owner's job.
static BULK_EMBEDDING_DEMAND: Semaphore = Semaphore::const_new(1);

async fn acquire_bulk_embedding_demand(
    dispatcher: &EmbedDispatcher,
    cancellation: &CancellationToken,
) -> InferenceResult<SemaphorePermit<'static>> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => Err(cancellation.error()),
        _ = dispatcher.retired() => Err(InferenceError::WorkerDropped),
        permit = BULK_EMBEDDING_DEMAND.acquire() => {
            Ok(permit.expect("the bulk embedding demand semaphore is never closed"))
        }
    }
}

// ── Public queue state exposed via QueueStats ─────────────────────────────────

/// Snapshot of the queue's current pending job counts.
#[derive(Debug, Clone)]
pub struct QueueStats {
    /// Jobs waiting to be picked up by an embedding worker.
    pub pending_embeddings: usize,
    /// Jobs waiting to be picked up by a transcription worker.
    pub pending_transcriptions: usize,
    /// Jobs waiting to be picked up by a TTS worker.
    pub pending_syntheses: usize,
    /// Jobs waiting to be picked up by an LLM worker.
    pub pending_generations: usize,
    /// Streaming jobs waiting to be picked up by an LLM worker.
    pub pending_generation_streams: usize,
    /// Jobs waiting to be picked up by a reranking worker.
    pub pending_rerankings: usize,
    /// Race-safe lifecycle totals and bounded latency summaries.
    pub counters: QueueCounters,
}

// ── InferenceQueue ────────────────────────────────────────────────────────────

/// Shared, capability-based work queue for all AI inference tasks.
///
/// Construct via [`InferenceQueueBuilder`] — register your device workers there
/// and call [`build`](super::builder::InferenceQueueBuilder::build) to spawn the
/// background Tokio tasks and obtain a queue handle.
///
/// The handle is `Clone` and cheap to clone (`Arc` internals) — hand copies to
/// as many callers as needed.
#[derive(Clone)]
pub struct InferenceQueue {
    pub(super) indexing: crate::config::BackgroundIndexing,
    pub(super) retrieval: super::retrieval::RetrievalRoutes,
    pub(super) embed_dispatcher: Arc<EmbedDispatcher>,
    pub(super) transcribe_queue: Arc<WorkQueue<TranscribeJob>>,
    pub(super) synthesize_queue: Arc<WorkQueue<SynthesizeJob>>,
    pub(super) generate_queue: Arc<WorkQueue<GenerateJob>>,
    pub(super) generate_stream_queue: Arc<WorkQueue<GenerateStreamJob>>,
    pub(super) rerank_queue: Arc<WorkQueue<RerankJob>>,
    pub(super) metrics: Arc<QueueMetrics>,

    /// Stable identity proven for every embedding worker (or unknown).
    pub(super) embedding_space: Option<Arc<EmbeddingSpace>>,

    // Worker counts per capability — presence is derived as `count > 0`.
    pub(super) embedding_workers: usize,
    pub(super) transcription_workers: usize,
    pub(super) tts_workers: usize,
    pub(super) llm_workers: usize,
    pub(super) reranking_workers: usize,
}

impl InferenceQueue {
    // ── Public API ────────────────────────────────────────────────────────────

    /// Submit a text embedding request and await the result.
    ///
    /// Blocks the calling task until a capable device picks up the job and
    /// returns the embedding vector.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - No embedding-capable device is registered.
    /// - The worker task was dropped before completing the job (internal error).
    /// - The underlying embedding provider returned an error.
    #[instrument(skip(self, text), fields(text_len, pending_jobs, duration_us))]
    pub async fn embed(&self, text: impl Into<String>) -> InferenceResult<Vec<f32>> {
        self.submit_embed(text).await
    }

    /// Submit an embedding job with a new cancellation token.
    pub fn submit_embed(&self, text: impl Into<String>) -> InferenceJob<Vec<f32>> {
        self.submit_embed_with_cancellation(text, CancellationToken::new())
    }

    fn search_admission(
        &self,
        caller: crate::search::SearchCaller,
    ) -> super::admission::SearchPolicy {
        use super::admission::SearchPolicy;
        use crate::search::SearchCaller;
        match caller {
            SearchCaller::User | SearchCaller::UserHighQuality => SearchPolicy {
                wait: self.retrieval.search_admission,
                caller,
            },
            SearchCaller::Unbound => SearchPolicy::UNBOUND,
        }
    }

    pub(crate) fn submit_search_embedding(
        &self,
        query: &str,
        cancellation: CancellationToken,
        caller: crate::search::SearchCaller,
    ) -> InferenceJob<Vec<f32>> {
        #[cfg(target_os = "linux")]
        if let Some(provider) = self.embed_dispatcher.admitted_search.clone() {
            use crate::search::SearchCaller;

            return submit_one_shot(
                true,
                "embedding",
                cancellation,
                Arc::clone(&self.metrics),
                |context, response| (context, response),
                |(context, response)| {
                    let demand = match caller {
                        SearchCaller::User | SearchCaller::UserHighQuality => {
                            ADMITTED_SEARCH_DEMAND.try_acquire().ok()
                        }
                        SearchCaller::Unbound => None,
                    };
                    if let Some(demand) = demand {
                        super::workers::spawn_admitted_search(
                            provider,
                            query.to_owned(),
                            context,
                            response,
                            demand,
                        );
                    } else if let Some(reporter) = super::lifecycle::OneShotReporter::begin(
                        context,
                        response,
                        "embedding",
                        "admitted search",
                    ) {
                        reporter.finish(Err(InferenceError::FabricBusy));
                    }
                },
            );
        }
        self.submit_single(
            query.into(),
            cancellation,
            super::admission::EmbeddingOrigin::Search(self.search_admission(caller)),
        )
    }

    /// Submit an embedding job governed by an existing parent token.
    pub fn submit_embed_with_cancellation(
        &self,
        text: impl Into<String>,
        cancellation: CancellationToken,
    ) -> InferenceJob<Vec<f32>> {
        self.submit_single(
            text.into(),
            cancellation,
            super::admission::EmbeddingOrigin::AdHoc,
        )
    }

    fn submit_single(
        &self,
        text: String,
        cancellation: CancellationToken,
        origin: super::admission::EmbeddingOrigin,
    ) -> InferenceJob<Vec<f32>> {
        let span = tracing::Span::current();
        let t0 = std::time::Instant::now();
        let job = submit_one_shot(
            self.has_embedding(),
            "embedding",
            cancellation,
            Arc::clone(&self.metrics),
            |context, response| {
                span.record("text_len", text.len());
                span.record("pending_jobs", self.embed_dispatcher.pending());
                EmbedJob::Single {
                    context,
                    text,
                    origin,
                    response,
                }
            },
            |job| {
                if let Some(route) = &self.retrieval.embedding {
                    route.submit(job);
                } else {
                    self.embed_dispatcher.submit(job);
                }
            },
        );
        span.record("duration_us", t0.elapsed().as_micros() as u64);
        job
    }

    /// Whether both singleton and bulk submissions use the concrete Lemonade
    /// service instead of the embedding worker dispatcher.
    pub fn uses_lemonade_embedding_service(&self) -> bool {
        self.retrieval.embedding.is_some()
    }

    /// Whether reranking submissions use the concrete Lemonade service.
    pub fn uses_lemonade_rerank_service(&self) -> bool {
        self.retrieval.rerank.is_some()
    }

    /// Identity of the embedding function, provided every worker is verified
    /// for the same space. Provider labels and worker count do not participate.
    pub fn embedding_space(&self) -> Option<&EmbeddingSpace> {
        self.embedding_space.as_deref()
    }

    pub(crate) fn begin_bulk_publication(
        &self,
    ) -> InferenceResult<Option<crate::routing_activation::BulkPublication>> {
        #[cfg(target_os = "linux")]
        if let Some(provider) = self.embed_dispatcher.admitted_search.as_ref() {
            return provider.begin_bulk_publication();
        }
        Ok(None)
    }

    /// Embed texts in ordered provider batches under the shared bulk demand bound.
    /// Each batch, including a one-text tail, counts as one queue job.
    pub async fn embed_many(&self, texts: Vec<String>) -> InferenceResult<Vec<Vec<f32>>> {
        self.embed_many_with_cancellation(texts, CancellationToken::new())
            .await
    }

    /// Embed texts under one parent token, with bounded bulk submissions.
    pub async fn embed_many_with_cancellation(
        &self,
        texts: Vec<String>,
        cancellation: CancellationToken,
    ) -> InferenceResult<Vec<Vec<f32>>> {
        if self.embedding_workers == 0 {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "embedding",
            });
        }

        self.embed_bulk_with_cancellation(texts.into_iter(), cancellation)
            .await
    }

    /// Submit ordered provider batches under the shared bulk demand bound.
    /// Take only the next batch from the caller's snapshot. A partial tail is
    /// still bulk work, and any failed batch discards the lane-wide result.
    pub(crate) async fn embed_bulk_with_cancellation(
        &self,
        texts: impl Iterator<Item = String>,
        cancellation: CancellationToken,
    ) -> InferenceResult<Vec<Vec<f32>>> {
        let _mode = self.begin_bulk_publication()?;
        let mut vectors = Vec::with_capacity(texts.size_hint().0);
        let mut texts = texts.peekable();
        let size = self.indexing.batch_size();
        let primary = self.retrieval.embedding.as_ref();
        let mut candidate = self.retrieval.companion.as_deref();
        let mut cached = None;
        while texts.peek().is_some() {
            let demand = Arc::new(
                acquire_bulk_embedding_demand(&self.embed_dispatcher, &cancellation).await?,
            );
            cancellation.admit_bulk_batch()?;
            let first = texts.by_ref().take(size).collect();
            let companion = if let Some(route) = primary
                && texts.peek().is_some()
                && (candidate.is_some() || cached.is_some())
            {
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => return Err(cancellation.error()),
                    route = route.companion(candidate.take(), &mut cached, &cancellation) => route,
                }
            } else {
                None
            };
            cancellation.admit_bulk_batch()?;
            let submit =
                |texts, route: Option<&super::retrieval::Route<crate::LemonadeProvider>>, token| {
                    submit_one_shot(
                        self.has_embedding(),
                        "embedding",
                        token,
                        Arc::clone(&self.metrics),
                        |context, response| EmbedJob::Batch {
                            context: context.with_bulk_embedding_demand(demand.clone()),
                            texts,
                            response,
                        },
                        |job| match route {
                            Some(route) => route.submit(job),
                            None => self.embed_dispatcher.submit(job),
                        },
                    )
                };
            if let Some(other) = companion {
                // Cancelling a failed pair must not cancel the parent (e.g.
                // optional HQ work). Physical requests which have crossed the
                // wire still drain under the serving owner's retained guards.
                let pair = CancellationToken::new();
                let left = submit(first, primary, pair.clone());
                let right = submit(
                    texts.by_ref().take(size).collect(),
                    Some(&other),
                    pair.clone(),
                );
                let result = tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => Err(cancellation.error()),
                    result = async { tokio::try_join!(left, right) } => result,
                };
                if result.is_err() {
                    pair.cancel();
                }
                let (left, right) = result?;
                vectors.extend(left);
                vectors.extend(right);
            } else {
                vectors.extend(submit(first, primary, cancellation.clone()).await?);
            }
        }
        cancellation.admit_bulk_batch()?;
        Ok(vectors)
    }

    /// Submit an audio transcription request and await the result.
    ///
    /// The job is dispatched to whichever transcription-capable device
    /// (NPU whisper or GPU ROCm whisper) becomes free first.
    ///
    /// # Arguments
    ///
    /// * `audio_bytes` — Contents of a valid audio file (WAV, MP3, OGG, …).
    /// * `filename`    — Filename hint used to infer the MIME type
    ///   (e.g. `"session.wav"`).  See [`mime_for_filename`](crate::ai::transcription::mime_for_filename).
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - No transcription-capable device is registered.
    /// - The worker task was dropped before completing the job.
    /// - The underlying provider returned an error (bad audio, server error, …).
    #[instrument(skip(self, audio_bytes), fields(filename, audio_bytes_len))]
    pub async fn transcribe(
        &self,
        audio_bytes: Vec<u8>,
        filename: impl Into<String>,
    ) -> InferenceResult<String> {
        self.submit_transcribe(audio_bytes, filename).await
    }

    pub fn submit_transcribe(
        &self,
        audio_bytes: Vec<u8>,
        filename: impl Into<String>,
    ) -> InferenceJob<String> {
        self.submit_transcribe_with_cancellation(audio_bytes, filename, CancellationToken::new())
    }

    pub fn submit_transcribe_with_cancellation(
        &self,
        audio_bytes: Vec<u8>,
        filename: impl Into<String>,
        cancellation: CancellationToken,
    ) -> InferenceJob<String> {
        submit_one_shot(
            self.transcription_workers > 0,
            "transcription",
            cancellation,
            Arc::clone(&self.metrics),
            |context, response| {
                let filename = filename.into();
                tracing::Span::current().record("filename", &filename);
                tracing::Span::current().record("audio_bytes_len", audio_bytes.len());
                TranscribeJob {
                    context,
                    audio_bytes,
                    filename,
                    response,
                }
            },
            |job| self.transcribe_queue.push(job),
        )
    }

    /// Submit a text-to-speech synthesis request and await the audio bytes.
    ///
    /// # Arguments
    ///
    /// * `text`  — Text to synthesise.
    /// * `voice` — Optional voice override.  Passes `None` to use the
    ///   provider's configured default voice.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - No TTS-capable device is registered.
    /// - The worker task was dropped before completing the job.
    /// - The underlying TTS provider returned an error.
    #[instrument(skip(self, text), fields(text_len, voice))]
    pub async fn synthesize(
        &self,
        text: impl Into<String>,
        voice: Option<KokoroVoice>,
    ) -> InferenceResult<Vec<u8>> {
        self.submit_synthesize(text, voice).await
    }

    pub fn submit_synthesize(
        &self,
        text: impl Into<String>,
        voice: Option<KokoroVoice>,
    ) -> InferenceJob<Vec<u8>> {
        self.submit_synthesize_with_cancellation(text, voice, CancellationToken::new())
    }

    pub fn submit_synthesize_with_cancellation(
        &self,
        text: impl Into<String>,
        voice: Option<KokoroVoice>,
        cancellation: CancellationToken,
    ) -> InferenceJob<Vec<u8>> {
        submit_one_shot(
            self.tts_workers > 0,
            "TTS",
            cancellation,
            Arc::clone(&self.metrics),
            |context, response| {
                let text = text.into();
                if let Some(ref voice) = voice {
                    tracing::Span::current().record("voice", voice.as_str());
                }
                tracing::Span::current().record("text_len", text.len());
                SynthesizeJob {
                    context,
                    text,
                    voice,
                    response,
                }
            },
            |job| self.synthesize_queue.push(job),
        )
    }

    /// Submit a chat-completion / LLM generation request and await the result.
    ///
    /// The job is dispatched to the first available LLM-capable device (GPU
    /// llamacpp or NPU FLM), whichever becomes free first.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - No LLM-capable device is registered.
    /// - The worker task was dropped before completing the job.
    /// - The underlying chat provider returned an error.
    #[instrument(skip(self, request), fields(model, n_messages))]
    pub async fn generate(&self, request: ChatRequest) -> InferenceResult<ChatCompletionResponse> {
        self.submit_generate(request).await
    }

    pub fn submit_generate(&self, request: ChatRequest) -> InferenceJob<ChatCompletionResponse> {
        self.submit_generate_with_cancellation(request, CancellationToken::new())
    }

    pub fn submit_generate_with_cancellation(
        &self,
        request: ChatRequest,
        cancellation: CancellationToken,
    ) -> InferenceJob<ChatCompletionResponse> {
        submit_one_shot(
            self.llm_workers > 0,
            "text-generation",
            cancellation,
            Arc::clone(&self.metrics),
            |context, response| {
                tracing::Span::current().record("n_messages", request.messages.len());
                GenerateJob {
                    context,
                    request,
                    response,
                }
            },
            |job| self.generate_queue.push(job),
        )
    }

    /// Submit a streaming LLM request; returns an mpsc receiver that yields
    /// text deltas as the model generates them.
    ///
    /// The selected worker remains occupied through stream completion or
    /// receiver cancellation.
    ///
    /// # Errors
    ///
    /// Returns an error immediately if no LLM-capable device is registered.
    /// Stream-level errors are sent as `Err(_)` items through the receiver.
    pub fn generate_stream(
        &self,
        request: ChatRequest,
    ) -> InferenceResult<mpsc::Receiver<InferenceResult<StreamToken>>> {
        Ok(self.submit_generate_stream(request)?.stream)
    }

    pub fn submit_generate_stream(
        &self,
        request: ChatRequest,
    ) -> InferenceResult<StreamingInferenceJob<StreamToken>> {
        self.submit_generate_stream_with_cancellation(request, CancellationToken::new())
    }

    pub fn submit_generate_stream_with_cancellation(
        &self,
        request: ChatRequest,
        cancellation: CancellationToken,
    ) -> InferenceResult<StreamingInferenceJob<StreamToken>> {
        if self.llm_workers == 0 {
            self.metrics.unavailable();
            return Err(InferenceError::CapabilityUnavailable {
                capability: "text-generation",
            });
        }
        let (tx, rx) = mpsc::channel(64);
        let (completion_tx, completion_rx) = oneshot::channel();
        self.generate_stream_queue.push(GenerateStreamJob {
            context: JobContext::new(cancellation.clone(), Arc::clone(&self.metrics)),
            request,
            response: tx,
            completion: completion_tx,
        });
        Ok(StreamingInferenceJob {
            completion: JobCompletion::from_terminal_receiver(
                completion_rx,
                Arc::clone(&self.metrics),
            ),
            cancellation,
            stream: rx,
        })
    }

    /// Convenience wrapper: submit a single-turn user prompt and return the
    /// assistant's reply text.
    pub async fn ask(&self, prompt: impl Into<String>) -> anyhow::Result<String> {
        use crate::lemonade::ChatMessage;
        let req = ChatRequest::new(vec![ChatMessage::user(prompt.into())]);
        let resp = self.generate(req).await?;
        resp.first_content()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("InferenceQueue: LLM response contained no choices"))
    }

    /// Submit a document reranking request and await the ranked results.
    ///
    /// # Arguments
    ///
    /// * `query`     — The search query or reference text.
    /// * `documents` — Candidate documents to score and rank.
    /// * `top_n`     — If `Some(n)`, only the top-n results are returned.
    ///
    /// Results are returned sorted by descending relevance score.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - No reranking-capable device is registered.
    /// - The worker task was dropped before completing the job.
    /// - The underlying reranker returned an error.
    #[instrument(skip(self, query, documents), fields(n_docs, top_n))]
    pub async fn rerank(
        &self,
        query: impl Into<String>,
        documents: Vec<String>,
        top_n: Option<usize>,
    ) -> InferenceResult<Vec<RerankDocument>> {
        self.submit_rerank(query, documents, top_n).await
    }

    pub fn submit_rerank(
        &self,
        query: impl Into<String>,
        documents: Vec<String>,
        top_n: Option<usize>,
    ) -> InferenceJob<Vec<RerankDocument>> {
        self.submit_rerank_with_cancellation(query, documents, top_n, CancellationToken::new())
    }

    pub fn submit_rerank_with_cancellation(
        &self,
        query: impl Into<String>,
        documents: Vec<String>,
        top_n: Option<usize>,
        cancellation: CancellationToken,
    ) -> InferenceJob<Vec<RerankDocument>> {
        self.submit_search_rerank(
            query,
            documents,
            top_n,
            cancellation,
            crate::search::SearchCaller::Unbound,
        )
    }

    pub(crate) fn submit_search_rerank(
        &self,
        query: impl Into<String>,
        documents: Vec<String>,
        top_n: Option<usize>,
        cancellation: CancellationToken,
        caller: crate::search::SearchCaller,
    ) -> InferenceJob<Vec<RerankDocument>> {
        submit_one_shot(
            self.reranking_workers > 0,
            "reranking",
            cancellation,
            Arc::clone(&self.metrics),
            |context, response| {
                let query = query.into();
                tracing::Span::current().record("n_docs", documents.len());
                if let Some(n) = top_n {
                    tracing::Span::current().record("top_n", n);
                }
                RerankJob {
                    context,
                    query,
                    documents,
                    top_n,
                    response,
                }
            },
            |job| match &self.retrieval.rerank {
                Some(route) => route.submit(job, self.search_admission(caller)),
                None => self.rerank_queue.push(job),
            },
        )
    }

    // ── Monitoring ────────────────────────────────────────────────────────────

    /// Returns the current number of pending jobs for each capability type.
    pub fn stats(&self) -> QueueStats {
        QueueStats {
            pending_embeddings: self.embed_dispatcher.pending(),
            pending_transcriptions: self.transcribe_queue.pending(),
            pending_syntheses: self.synthesize_queue.pending(),
            pending_generations: self.generate_queue.pending(),
            pending_generation_streams: self.generate_stream_queue.pending(),
            pending_rerankings: self.rerank_queue.pending(),
            counters: self.metrics.snapshot(),
        }
    }

    /// Whether any embedding-capable worker is registered.
    pub fn has_embedding(&self) -> bool {
        self.embedding_workers > 0
    }

    /// Whether any transcription-capable worker is registered.
    pub fn has_transcription(&self) -> bool {
        self.transcription_workers > 0
    }

    /// Whether any TTS-capable worker is registered.
    pub fn has_tts(&self) -> bool {
        self.tts_workers > 0
    }

    /// Whether any LLM-capable worker is registered.
    pub fn has_text_generation(&self) -> bool {
        self.llm_workers > 0
    }

    /// Whether any reranking-capable worker is registered.
    pub fn has_reranking(&self) -> bool {
        self.reranking_workers > 0
    }

    /// Number of registered embedding routes (including direct service routes).
    pub fn embedding_worker_count(&self) -> usize {
        self.embedding_workers
    }

    /// Number of background worker tasks registered for transcription.
    pub fn transcription_worker_count(&self) -> usize {
        self.transcription_workers
    }

    /// Number of background worker tasks registered for TTS.
    pub fn tts_worker_count(&self) -> usize {
        self.tts_workers
    }

    /// Number of background worker tasks registered for LLM generation.
    pub fn llm_worker_count(&self) -> usize {
        self.llm_workers
    }

    /// Number of registered reranking routes (including direct service routes).
    pub fn reranking_worker_count(&self) -> usize {
        self.reranking_workers
    }
}

impl std::fmt::Debug for InferenceQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InferenceQueue")
            .field("embedding_workers", &self.embedding_workers)
            .field("transcription_workers", &self.transcription_workers)
            .field("tts_workers", &self.tts_workers)
            .field("llm_workers", &self.llm_workers)
            .field("reranking_workers", &self.reranking_workers)
            .finish()
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use anyhow::Result;
    use tokio::sync::Semaphore;

    use crate::ai::embeddings::{EmbeddingModelInfo, EmbeddingProvider, EmbeddingProviderType};
    use crate::ai::transcription::TranscriptionProvider;
    use crate::test_helpers::require_integration_url;

    use super::super::builder::InferenceQueueBuilder;
    use super::super::embedding::EmbedDispatcher;
    use super::super::jobs::{TranscribeJob, WorkQueue};
    use super::super::workers::{EmbeddingWorker, run_transcribe_worker, spawn_embed_worker};
    use super::*;

    use crate::ai::transcription::tests::make_silence_wav;
    use crate::test_helpers::{live_speech::has_speech_samples, speech::Speech};

    // ── Mock embedding provider ───────────────────────────────────────────────

    const MOCK_DIMS: usize = 8;

    struct MockEmbeddingProvider(Option<EmbeddingSpace>);

    #[async_trait::async_trait]
    impl EmbeddingProvider for MockEmbeddingProvider {
        async fn embed(&self, text: &str) -> Result<Vec<f32>> {
            Ok((0..MOCK_DIMS)
                .map(|i| (text.len() as f32 + i as f32) / 1000.0)
                .collect())
        }

        async fn embed_batch(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>> {
            let mut out = Vec::new();
            for t in &texts {
                out.push(self.embed(t).await?);
            }
            Ok(out)
        }

        fn dimensions(&self) -> Result<usize> {
            Ok(MOCK_DIMS)
        }

        fn max_tokens(&self) -> Result<usize> {
            Ok(512)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn embedding_space(&self) -> Option<EmbeddingSpace> {
            self.0.clone()
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    struct BlockingEmbeddingProvider {
        calls: Arc<AtomicUsize>,
        started: Arc<Semaphore>,
        release: Arc<Semaphore>,
    }

    impl BlockingEmbeddingProvider {
        async fn wait_for_release(&self) {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.started.add_permits(1);
            self.release.acquire().await.unwrap().forget();
        }
    }

    #[async_trait::async_trait]
    impl EmbeddingProvider for BlockingEmbeddingProvider {
        async fn embed(&self, _text: &str) -> Result<Vec<f32>> {
            self.wait_for_release().await;
            Ok(vec![0.0; MOCK_DIMS])
        }

        async fn embed_batch(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>> {
            self.wait_for_release().await;
            Ok(vec![vec![0.0; MOCK_DIMS]; texts.len()])
        }

        fn dimensions(&self) -> Result<usize> {
            Ok(MOCK_DIMS)
        }

        fn max_tokens(&self) -> Result<usize> {
            Ok(512)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    #[derive(Default)]
    struct PanickingEmbeddingProvider {
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    #[async_trait::async_trait]
    impl EmbeddingProvider for PanickingEmbeddingProvider {
        async fn embed(&self, _text: &str) -> Result<Vec<f32>> {
            self.started.notify_one();
            self.release.notified().await;
            panic!("deterministic embedding worker panic");
        }

        async fn embed_batch(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>> {
            self.embed(&texts[0]).await.map(|v| vec![v; texts.len()])
        }

        fn dimensions(&self) -> Result<usize> {
            Ok(MOCK_DIMS)
        }

        fn max_tokens(&self) -> Result<usize> {
            Ok(512)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    struct FailingEmbeddingProvider {
        calls: Arc<AtomicUsize>,
        started: Arc<Semaphore>,
    }

    #[async_trait::async_trait]
    impl EmbeddingProvider for FailingEmbeddingProvider {
        async fn embed(&self, _text: &str) -> Result<Vec<f32>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.started.add_permits(1);
            anyhow::bail!("deterministic transient failure")
        }

        async fn embed_batch(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>> {
            self.embed(&texts[0]).await.map(|v| vec![v; texts.len()])
        }

        fn dimensions(&self) -> Result<usize> {
            Ok(MOCK_DIMS)
        }

        fn max_tokens(&self) -> Result<usize> {
            Ok(512)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    fn build_embedding_queue(provider: Arc<dyn EmbeddingProvider>) -> InferenceQueue {
        InferenceQueueBuilder::new()
            .with_provider(crate::lemonade::BuiltProvider {
                name: "deterministic/mock".to_string(),
                capability: crate::lemonade::Capability::Embedding,
                provider: crate::lemonade::ProviderSlot::Embedding(provider),
                weight: 100,
            })
            .build()
    }

    // ── Mock transcription provider ───────────────────────────────────────────

    struct MockTranscriptionProvider {
        response: String,
    }

    #[async_trait::async_trait]
    impl TranscriptionProvider for MockTranscriptionProvider {
        async fn transcribe(&self, _audio_bytes: Vec<u8>, _filename: &str) -> Result<String> {
            Ok(self.response.clone())
        }

        fn model_name(&self) -> &str {
            "mock-whisper"
        }
    }

    // ── Helper: build a queue wired to mock providers ─────────────────────────

    fn build_mock_queue() -> InferenceQueue {
        let embed_dispatcher = Arc::new(EmbedDispatcher::new(1));
        let transcribe_queue = Arc::new(WorkQueue::<TranscribeJob>::new());
        let synthesize_queue = Arc::new(WorkQueue::new());

        let provider: Arc<dyn EmbeddingProvider> = Arc::new(MockEmbeddingProvider(None));
        spawn_embed_worker(
            EmbeddingWorker::Generic(provider),
            "mock-npu".to_string(),
            Arc::clone(&embed_dispatcher),
        );

        // Spawn two mock transcription workers (simulates NPU + GPU competition)
        for label in ["mock-npu-stt", "mock-gpu-stt"] {
            let q = Arc::clone(&transcribe_queue);
            let provider: Arc<dyn TranscriptionProvider> = Arc::new(MockTranscriptionProvider {
                response: format!("[transcribed by {label}]"),
            });
            let name = label.to_string();
            tokio::spawn(async move {
                run_transcribe_worker(q, provider, name).await;
            });
        }

        InferenceQueue {
            indexing: Default::default(),
            retrieval: Default::default(),
            embed_dispatcher,
            transcribe_queue,
            synthesize_queue,
            generate_queue: Arc::new(WorkQueue::new()),
            generate_stream_queue: Arc::new(WorkQueue::new()),
            rerank_queue: Arc::new(WorkQueue::new()),
            metrics: Arc::new(QueueMetrics::default()),
            embedding_space: None,
            embedding_workers: 1,
            transcription_workers: 2,
            tts_workers: 0,
            llm_workers: 0,
            reranking_workers: 0,
        }
    }

    // ── Unit tests (no server required) ──────────────────────────────────────

    #[test]
    fn test_builder_default_has_no_capabilities() {
        // We cannot call build() outside a runtime, but we can inspect the
        // builder state directly.
        let builder = InferenceQueueBuilder::new();
        assert!(
            builder.providers.is_empty(),
            "New builder should have no providers registered"
        );
    }

    #[tokio::test]
    async fn builder_derives_embedding_registration_output() {
        let queue = build_embedding_queue(Arc::new(MockEmbeddingProvider(None)));

        assert_eq!(queue.embedding_worker_count(), 1);
        assert_eq!(
            queue.embedding_space(),
            None,
            "worker names do not establish a space"
        );
    }

    #[tokio::test]
    async fn embedding_space_is_independent_of_worker_count_and_names() {
        let space = EmbeddingSpace::fixture("same checkpoint", MOCK_DIMS);
        let mut other = space.clone();
        other.checkpoint_revision = "different quantization".into();
        let build = |workers: Vec<(&str, Option<EmbeddingSpace>)>| {
            InferenceQueueBuilder::new()
                .with_providers(
                    workers
                        .into_iter()
                        .map(|(name, identity)| crate::lemonade::BuiltProvider {
                            name: name.into(),
                            capability: crate::lemonade::Capability::Embedding,
                            provider: crate::lemonade::ProviderSlot::Embedding(Arc::new(
                                MockEmbeddingProvider(identity),
                            )),
                            weight: 10,
                        })
                        .collect(),
                )
                .build()
        };

        let one = build(vec![("CPU", Some(space.clone()))]);
        let two = build(vec![
            ("different worker", Some(space.clone())),
            ("CPU", Some(space.clone())),
        ]);
        assert_eq!(one.embedding_space(), Some(&space));
        assert_eq!(two.embedding_space(), one.embedding_space());
        let mixed = build(vec![
            ("same name", Some(space.clone())),
            ("same name", Some(other)),
        ]);
        assert!(mixed.embedding_space().is_none());
        let fallback = build(vec![
            ("unverified preferred target", None),
            ("verified", Some(space)),
        ]);
        assert_eq!(fallback.embedding_worker_count(), 1);
        assert_eq!(fallback.embedding_space(), one.embedding_space());
    }

    #[tokio::test]
    async fn builder_skips_mismatched_capability_slots() {
        let queue = InferenceQueueBuilder::new()
            .with_provider(crate::lemonade::BuiltProvider {
                name: "mismatched/mock".into(),
                capability: crate::lemonade::Capability::Transcription,
                provider: crate::lemonade::ProviderSlot::Embedding(Arc::new(
                    MockEmbeddingProvider(None),
                )),
                weight: 100,
            })
            .build();

        assert_eq!(queue.embedding_worker_count(), 0);
        assert_eq!(queue.transcription_worker_count(), 0);
        assert_eq!(queue.embedding_space(), None);
    }

    #[tokio::test]
    async fn test_embed_returns_vector() {
        let queue = build_mock_queue();
        let vec = queue.embed("Hello, world!").await;
        assert!(vec.is_ok(), "embed() failed: {:?}", vec.err());
        let vec = vec.unwrap();
        assert_eq!(
            vec.len(),
            MOCK_DIMS,
            "Expected {MOCK_DIMS} dimensions, got {}",
            vec.len()
        );
    }

    #[tokio::test]
    async fn test_embed_is_deterministic() {
        let queue = build_mock_queue();
        let v1 = queue.embed("same text").await.unwrap();
        let v2 = queue.embed("same text").await.unwrap();
        assert_eq!(v1, v2, "Same input must produce the same embedding");
    }

    #[tokio::test]
    async fn test_embed_many_returns_all_results() {
        let queue = build_mock_queue();
        let texts = vec!["one".to_string(), "two".to_string(), "three".to_string()];
        let results = queue.embed_many(texts.clone()).await;
        assert!(results.is_ok(), "embed_many failed: {:?}", results.err());
        let results = results.unwrap();
        assert_eq!(
            results.len(),
            texts.len(),
            "embed_many must return one vector per input"
        );
        for v in &results {
            assert_eq!(v.len(), MOCK_DIMS);
        }
    }

    #[tokio::test]
    async fn embed_many_counts_batches_and_preserves_order() {
        let queue = build_mock_queue();
        let texts = (0..33).map(|i| "x".repeat(i)).collect();
        let vectors = queue.embed_many(texts).await.unwrap();
        assert_eq!(vectors.len(), 33);
        for (i, vector) in vectors.iter().enumerate() {
            assert_eq!(vector[0], i as f32 / 1000.0);
        }
        let counters = queue.stats().counters;
        assert_eq!(counters.submitted, 2);
        assert_eq!(counters.succeeded, 2);
        assert_eq!(counters.service_time.samples, 2);
        assert_eq!(counters.retries, 0);
    }

    #[tokio::test]
    async fn embed_many_checks_capability_and_cancellation_even_for_empty_input() {
        let empty = InferenceQueueBuilder::new().build();
        for texts in [vec![], vec!["one".into()]] {
            assert!(matches!(
                empty.embed_many(texts).await,
                Err(InferenceError::CapabilityUnavailable {
                    capability: "embedding"
                })
            ));
        }
        let queue = build_mock_queue();
        assert!(queue.embed_many(vec![]).await.unwrap().is_empty());
        let token = CancellationToken::new();
        token.supersede();
        assert!(matches!(
            queue.embed_many_with_cancellation(vec![], token).await,
            Err(InferenceError::Superseded)
        ));
        assert_eq!(queue.stats().counters.submitted, 0);
    }

    #[tokio::test]
    async fn cancelled_pending_job_never_invokes_provider() {
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let queue = build_embedding_queue(Arc::new(BlockingEmbeddingProvider {
            calls: calls.clone(),
            started: started.clone(),
            release: release.clone(),
        }));

        let first = queue.submit_embed("active");
        started.acquire().await.unwrap().forget();
        let second = queue.submit_embed("pending");
        second.cancel();
        assert!(matches!(second.await, Err(InferenceError::Cancelled)));
        release.add_permits(1);
        first.await.unwrap();
        tokio::task::yield_now().await;

        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let counters = queue.stats().counters;
        assert_eq!(counters.succeeded, 1);
        assert_eq!(counters.cancelled_pending, 1);
    }

    #[tokio::test]
    async fn cancellation_interrupts_retry_backoff() {
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Semaphore::new(0));
        let queue = build_embedding_queue(Arc::new(FailingEmbeddingProvider {
            calls: calls.clone(),
            started: started.clone(),
        }));

        let job = queue.submit_embed("retrying");
        started.acquire().await.unwrap().forget();
        job.cancel();
        let result = tokio::time::timeout(std::time::Duration::from_millis(50), job)
            .await
            .expect("retry backoff did not react to cancellation");
        assert!(matches!(result, Err(InferenceError::Cancelled)));
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(queue.stats().counters.retries, 1);
    }

    #[tokio::test]
    async fn cancellation_interrupts_active_provider_future() {
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Semaphore::new(0));
        let queue = build_embedding_queue(Arc::new(BlockingEmbeddingProvider {
            calls: calls.clone(),
            started: started.clone(),
            release: Arc::new(Semaphore::new(0)),
        }));

        let job = queue.submit_embed("active");
        started.acquire().await.unwrap().forget();
        job.cancel();
        assert!(matches!(job.await, Err(InferenceError::Cancelled)));
        tokio::task::yield_now().await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(queue.stats().counters.cancelled_active, 1);
    }

    #[tokio::test]
    async fn drain_finishes_the_admitted_batch_but_never_submits_the_tail() {
        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let queue = build_embedding_queue(Arc::new(BlockingEmbeddingProvider {
            calls: calls.clone(),
            started: started.clone(),
            release: release.clone(),
        }));
        let token = CancellationToken::new();
        let work = queue.embed_bulk_with_cancellation(
            std::iter::repeat_n("fixture".to_owned(), BULK_BATCH_SIZE + 1),
            token.clone(),
        );
        tokio::pin!(work);
        tokio::select! {
            permit = started.acquire() => permit.unwrap().forget(),
            _ = &mut work => panic!("batch did not block"),
        }
        token.drain_bulk();
        assert!(futures::poll!(&mut work).is_pending());
        assert!(!token.is_cancelled());
        release.add_permits(2);
        assert!(matches!(work.await, Err(InferenceError::Superseded)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(queue.stats().counters.submitted, 1);
    }

    #[tokio::test]
    async fn failed_backfill_never_submits_the_next_batch_or_cancels_the_parent() {
        let queue = build_embedding_queue(Arc::new(FailingEmbeddingProvider {
            calls: Arc::new(AtomicUsize::new(0)),
            started: Arc::new(Semaphore::new(0)),
        }));
        let cancellation = CancellationToken::new();
        let result = queue
            .embed_bulk_with_cancellation(
                std::iter::repeat_n("fixture".to_owned(), BULK_BATCH_SIZE * 5),
                cancellation.clone(),
            )
            .await;
        assert!(matches!(result, Err(InferenceError::ProviderFailed { .. })));
        let counters = queue.stats().counters;
        assert_eq!(counters.submitted, 1);
        assert_eq!(counters.provider_failed, 1);
        assert_eq!(counters.retries, 2);
        assert!(!cancellation.is_cancelled());
    }

    #[tokio::test]
    async fn bulk_demand_is_shared_by_all_workers_and_queue_handles_until_job_retires() {
        // Both lane queues and the rebuilt queue target the same simulated
        // pool. The names and four registrations do not prove extra capacity.
        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = Arc::new(BlockingEmbeddingProvider {
            calls: calls.clone(),
            started: started.clone(),
            release: release.clone(),
        });
        let standard = InferenceQueueBuilder::new()
            .with_providers(
                ["flm/npu", "llamacpp/cpu"]
                    .into_iter()
                    .map(|name| crate::lemonade::BuiltProvider {
                        name: name.into(),
                        capability: crate::lemonade::Capability::Embedding,
                        provider: crate::lemonade::ProviderSlot::Embedding(provider.clone()),
                        weight: 100,
                    })
                    .collect(),
            )
            .build();
        let hq = build_embedding_queue(provider.clone());
        let rebuilt = build_embedding_queue(provider);
        let parent = CancellationToken::new();
        let prepared = AtomicUsize::new(0);
        let mut sweeper = Box::pin(standard.embed_bulk_with_cancellation(
            (0..100).map(|n| {
                prepared.fetch_add(1, Ordering::SeqCst);
                n.to_string()
            }),
            parent.clone(),
        ));
        let next_entry = || async {
            tokio::time::timeout(std::time::Duration::from_secs(2), started.acquire())
                .await
                .expect("bulk demand did not progress")
                .unwrap()
                .forget();
        };
        assert!(futures::poll!(&mut sweeper).is_pending());
        next_entry().await;
        assert_eq!(standard.stats().counters.submitted, 1);
        assert_eq!(standard.stats().pending_embeddings, 0);
        assert_eq!(prepared.load(Ordering::SeqCst), 32);

        let cancelled = CancellationToken::new();
        let hq_tail =
            hq.embed_bulk_with_cancellation(std::iter::once("HQ tail".into()), cancelled.clone());
        let waiting = rebuilt.embed_many(vec!["singleton bulk".into()]);
        tokio::pin!(hq_tail, waiting);
        assert!(futures::poll!(&mut hq_tail).is_pending());
        assert!(futures::poll!(&mut waiting).is_pending());
        assert_eq!(hq.stats().counters.submitted, 0);
        assert_eq!(rebuilt.stats().counters.submitted, 0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        cancelled.supersede();
        assert!(matches!(hq_tail.await, Err(InferenceError::Superseded)));
        assert_eq!(hq.stats().counters.submitted, 0);

        // Dropping the producer abandons its active work without cancelling
        // the parent. The job still owns demand until the worker observes it.
        drop(sweeper);
        assert!(futures::poll!(&mut waiting).is_pending());
        assert_eq!(rebuilt.stats().counters.submitted, 0);
        let (vectors, ()) = tokio::join!(waiting, async {
            next_entry().await;
            assert_eq!(standard.stats().counters.cancelled_active, 1);
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            release.add_permits(1);
        });
        assert_eq!(vectors.unwrap().len(), 1);
        assert!(!parent.is_cancelled());
        assert_eq!(rebuilt.stats().counters.succeeded, 1);
    }

    // Drive the real bulk producer until it transfers the process-wide permit
    // to a pending job. Other tests may hold the slot briefly in parallel.
    async fn enqueue_pending_bulk<T>(
        queue: &InferenceQueue,
        mut producer: std::pin::Pin<&mut impl Future<Output = InferenceResult<T>>>,
    ) {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            std::future::poll_fn(|cx| {
                assert!(producer.as_mut().poll(cx).is_pending());
                if queue.stats().pending_embeddings == 1 {
                    std::task::Poll::Ready(())
                } else {
                    std::task::Poll::Pending
                }
            }),
        )
        .await
        .expect("bulk producer did not submit a pending job");
    }

    #[test]
    fn retired_dispatcher_drains_before_worker_is_first_polled() {
        let old_runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let driver = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let old = {
            let _entered = old_runtime.enter();
            build_embedding_queue(Arc::new(MockEmbeddingProvider(None)))
        };
        let parent = CancellationToken::new();
        let mut bulk =
            Box::pin(old.embed_many_with_cancellation(vec!["pending".into()], parent.clone()));
        driver.block_on(enqueue_pending_bulk(&old, bulk.as_mut()));
        drop(bulk);
        let live = old.submit_embed("live receiver");
        let superseded = old.submit_embed("superseded");
        superseded.supersede();
        let abandoned = old.submit_embed("closed receiver");
        let abandoned_token = abandoned.cancellation.clone();
        drop(abandoned);
        assert_eq!(old.stats().pending_embeddings, 4);
        assert_eq!(old.stats().counters.started, 0);

        // The old runtime was never driven, and its queue handle stays alive.
        drop(old_runtime);
        let stats = old.stats();
        assert_eq!(stats.pending_embeddings, 0);
        assert_eq!(stats.counters.submitted, 4);
        assert_eq!(stats.counters.started, 0);
        assert_eq!(stats.counters.worker_dropped, 1);
        assert_eq!(stats.counters.cancelled_pending, 3);
        assert_eq!(stats.counters.superseded, 1);
        assert_eq!(stats.counters.queue_wait.samples, 0);
        assert_eq!(stats.counters.service_time.samples, 0);
        assert!(!parent.is_cancelled());
        assert!(abandoned_token.is_cancelled());

        driver.block_on(async {
            assert!(matches!(live.await, Err(InferenceError::WorkerDropped)));
            assert!(matches!(superseded.await, Err(InferenceError::Superseded)));
            assert!(matches!(
                old.embed("too late").await,
                Err(InferenceError::WorkerDropped)
            ));
            assert_eq!(old.stats().counters.worker_dropped, 2);
            let fresh = build_embedding_queue(Arc::new(MockEmbeddingProvider(None)));
            let vectors = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                fresh.embed_many(vec!["new queue".into()]),
            )
            .await
            .expect("retained old queue stranded bulk demand")
            .unwrap();
            assert_eq!(vectors.len(), 1);
            assert_eq!(old.stats().pending_embeddings, 0);
        });
    }

    #[tokio::test]
    async fn retired_dispatcher_drains_pending_batch_when_last_provider_panics() {
        let provider = Arc::new(PanickingEmbeddingProvider::default());
        let old = build_embedding_queue(provider.clone());
        let active = old.submit_embed("panic in provider");
        provider.started.notified().await;
        let parent = CancellationToken::new();
        let batch =
            old.embed_bulk_with_cancellation(std::iter::once("batch tail".into()), parent.clone());
        let waiting = old.embed_many(vec!["awaiting demand".into()]);
        tokio::pin!(batch, waiting);
        enqueue_pending_bulk(&old, batch.as_mut()).await;
        assert!(futures::poll!(&mut waiting).is_pending());
        assert_eq!(old.stats().counters.submitted, 2);

        provider.release.notify_one();
        assert!(matches!(active.await, Err(InferenceError::WorkerDropped)));
        let stats = old.stats();
        assert_eq!(stats.pending_embeddings, 0);
        assert_eq!(stats.counters.started, 1);
        assert_eq!(stats.counters.worker_dropped, 2);
        assert_eq!(stats.counters.queue_wait.samples, 1);
        assert_eq!(stats.counters.service_time.samples, 1);
        assert!(matches!(batch.await, Err(InferenceError::WorkerDropped)));
        assert!(!parent.is_cancelled());

        assert!(matches!(
            futures::poll!(&mut waiting),
            std::task::Poll::Ready(Err(InferenceError::WorkerDropped))
        ));
        let fresh = build_embedding_queue(Arc::new(MockEmbeddingProvider(None)));
        // Admission on the old handle must fail even behind another holder.
        let demand = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            acquire_bulk_embedding_demand(&fresh.embed_dispatcher, &CancellationToken::new()),
        )
        .await
        .expect("provider panic stranded bulk demand")
        .unwrap();
        let late_batch = old.embed_bulk_with_cancellation(
            std::iter::once("late batch".into()),
            CancellationToken::new(),
        );
        tokio::pin!(late_batch);
        assert!(matches!(
            futures::poll!(&mut late_batch),
            std::task::Poll::Ready(Err(InferenceError::WorkerDropped))
        ));
        drop(demand);
        assert_eq!(
            fresh
                .embed_many(vec!["healthy".into()])
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(old.stats().pending_embeddings, 0);
        assert_eq!(old.stats().counters.submitted, 2);
    }

    #[tokio::test]
    async fn surviving_worker_drains_shared_fifo_after_peer_panics() {
        use crate::lemonade::{BuiltProvider, Capability, ProviderSlot};

        let panicking = Arc::new(PanickingEmbeddingProvider::default());
        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let survivor = Arc::new(BlockingEmbeddingProvider {
            calls: Arc::new(AtomicUsize::new(0)),
            started: started.clone(),
            release: release.clone(),
        });
        let queue = InferenceQueueBuilder::new()
            .with_provider(BuiltProvider {
                name: "panicking".into(),
                capability: Capability::Embedding,
                provider: ProviderSlot::Embedding(panicking.clone()),
                weight: 100,
            })
            .with_provider(BuiltProvider {
                name: "surviving".into(),
                capability: Capability::Embedding,
                provider: ProviderSlot::Embedding(survivor),
                weight: 50,
            })
            .build();
        assert_eq!(queue.embed_dispatcher.worker_count(), 2);
        // Either worker can take the first job. Block both before queuing the batch.
        let first = queue.submit_embed("first");
        let second = queue.submit_embed("second");
        panicking.started.notified().await;
        started.acquire().await.unwrap().forget();
        let batch = queue.embed_bulk_with_cancellation(
            ["first".into(), "second".into()].into_iter(),
            CancellationToken::new(),
        );
        tokio::pin!(batch);
        enqueue_pending_bulk(&queue, batch.as_mut()).await;
        panicking.release.notify_one();
        let (result, survivor_job) = match futures::future::select(first, second).await {
            futures::future::Either::Left(pair) | futures::future::Either::Right(pair) => pair,
        };
        assert!(matches!(result, Err(InferenceError::WorkerDropped)));
        assert_eq!(queue.stats().pending_embeddings, 1);
        assert!(futures::poll!(&mut batch).is_pending());
        let fresh = build_embedding_queue(Arc::new(MockEmbeddingProvider(None)));
        let next_bulk = fresh.embed_many(vec!["another queue".into()]);
        tokio::pin!(next_bulk);
        assert!(futures::poll!(&mut next_bulk).is_pending());
        assert_eq!(fresh.stats().counters.submitted, 0);

        // A later singleton cannot pass the batch. With two permits only
        // the in-flight singleton and the batch can complete.
        let mut tail = queue.submit_embed("new work after peer exit");
        release.add_permits(2);
        survivor_job.await.unwrap();
        let vectors = tokio::time::timeout(std::time::Duration::from_secs(5), batch)
            .await
            .expect("surviving worker did not drain shared FIFO")
            .unwrap();
        assert_eq!(vectors.len(), 2);
        let counters = queue.stats().counters;
        assert_eq!(
            (
                counters.submitted,
                counters.succeeded,
                counters.worker_dropped
            ),
            (4, 2, 1)
        );
        assert!(futures::poll!(&mut tail).is_pending());
        tokio::time::timeout(std::time::Duration::from_secs(5), next_bulk)
            .await
            .expect("surviving worker did not free the bulk permit")
            .unwrap();
        release.add_permits(1);
        tail.await.unwrap();
        assert_eq!(queue.stats().counters.succeeded, 3);
    }

    #[tokio::test]
    async fn parent_cancellation_stops_embed_many_before_the_tail() {
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Semaphore::new(0));
        let cancellation = CancellationToken::new();
        let queue = build_embedding_queue(Arc::new(BlockingEmbeddingProvider {
            calls: calls.clone(),
            started: started.clone(),
            release: Arc::new(Semaphore::new(0)),
        }));
        let task = tokio::spawn({
            let queue = queue.clone();
            let cancellation = cancellation.clone();
            async move {
                queue
                    .embed_many_with_cancellation(
                        vec!["fixture".into(); BULK_BATCH_SIZE + 1],
                        cancellation,
                    )
                    .await
            }
        });
        started.acquire().await.unwrap().forget();
        cancellation.cancel();
        assert!(matches!(
            task.await.unwrap(),
            Err(InferenceError::Cancelled)
        ));
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while queue.stats().counters.cancelled_active == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("worker did not retire the cancelled batch");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let counters = queue.stats().counters;
        assert_eq!(counters.submitted, 1);
        assert_eq!(counters.succeeded, 0);
        assert_eq!(counters.retries, 0);
    }

    #[tokio::test]
    async fn stats_remain_consistent_during_concurrent_completion_and_cancellation() {
        let queue = build_mock_queue();
        let mut jobs = Vec::new();
        for index in 0..200 {
            let job = queue.submit_embed(format!("job-{index}"));
            if index % 3 == 0 {
                job.cancel();
            }
            jobs.push(job);
        }
        futures::future::join_all(jobs).await;

        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                let counters = queue.stats().counters;
                if counters.started + counters.cancelled_pending == counters.submitted {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        let counters = queue.stats().counters;
        assert_eq!(counters.submitted, 200);
        assert_eq!(
            counters.started,
            counters.succeeded + counters.provider_failed + counters.cancelled_active
        );
        assert_eq!(counters.queue_wait.samples, counters.started);
        assert_eq!(counters.service_time.samples, counters.started);
        assert_eq!(
            counters.submitted,
            counters.started + counters.cancelled_pending
        );
    }

    #[tokio::test]
    async fn test_transcribe_returns_string() {
        let queue = build_mock_queue();
        let wav = vec![0u8; 64]; // dummy audio
        let result = queue.transcribe(wav, "test.wav").await;
        assert!(result.is_ok(), "transcribe() failed: {:?}", result.err());
        let text = result.unwrap();
        assert!(
            !text.is_empty(),
            "Expected non-empty transcription, got empty string"
        );
        // One of the two mock workers should have handled it
        assert!(
            text.contains("[transcribed by"),
            "Expected mock transcription text, got: {text}"
        );
    }

    #[tokio::test]
    async fn test_transcribe_multiple_concurrent_jobs_all_complete() {
        let queue = build_mock_queue();

        // Fire 10 concurrent transcription jobs and check all complete.
        let handles: Vec<_> = (0..10)
            .map(|i| {
                let q = queue.clone();
                tokio::spawn(async move { q.transcribe(vec![0u8; 8], format!("f{i}.wav")).await })
            })
            .collect();

        for h in handles {
            let result = h.await.expect("task panicked");
            assert!(
                result.is_ok(),
                "Concurrent transcription job failed: {:?}",
                result.err()
            );
        }
    }

    #[tokio::test]
    async fn unavailable_stream_submission_is_accounted_once() {
        let queue = build_mock_queue();
        let request = ChatRequest::new(vec![crate::lemonade::ChatMessage::user("test")]);

        assert!(matches!(
            queue.submit_generate_stream(request),
            Err(InferenceError::CapabilityUnavailable {
                capability: "text-generation"
            })
        ));
        let counters = queue.stats().counters;
        assert_eq!(counters.submitted, 1);
        assert_eq!(counters.unavailable, 1);
        assert_eq!(counters.started, 0);
    }

    #[tokio::test]
    async fn test_synthesize_errors_when_no_tts_device() {
        let queue = build_mock_queue(); // no TTS workers
        let result = queue.synthesize("Hello!", None).await;
        assert!(
            result.is_err(),
            "Expected error when no TTS device registered"
        );
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("TTS"),
            "Error message should mention TTS: {msg}"
        );
    }

    #[tokio::test]
    async fn test_embed_errors_when_no_embedding_device() {
        // Build a queue with no embedding workers
        let q = InferenceQueue {
            indexing: Default::default(),
            retrieval: Default::default(),
            embed_dispatcher: Arc::new(EmbedDispatcher::new(0)),
            transcribe_queue: Arc::new(WorkQueue::new()),
            synthesize_queue: Arc::new(WorkQueue::new()),
            generate_queue: Arc::new(WorkQueue::new()),
            generate_stream_queue: Arc::new(WorkQueue::new()),
            rerank_queue: Arc::new(WorkQueue::new()),
            metrics: Arc::new(QueueMetrics::default()),
            embedding_space: None,
            embedding_workers: 0,
            transcription_workers: 0,
            tts_workers: 0,
            llm_workers: 0,
            reranking_workers: 0,
        };
        let result = q.embed("test").await;
        assert!(result.is_err(), "Expected error with no embedding device");
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("embedding"),
            "Error should mention embedding: {msg}"
        );
    }

    #[tokio::test]
    async fn test_transcribe_errors_when_no_transcription_device() {
        let q = InferenceQueue {
            indexing: Default::default(),
            retrieval: Default::default(),
            embed_dispatcher: Arc::new(EmbedDispatcher::new(0)),
            transcribe_queue: Arc::new(WorkQueue::new()),
            synthesize_queue: Arc::new(WorkQueue::new()),
            generate_queue: Arc::new(WorkQueue::new()),
            generate_stream_queue: Arc::new(WorkQueue::new()),
            rerank_queue: Arc::new(WorkQueue::new()),
            metrics: Arc::new(QueueMetrics::default()),
            embedding_space: None,
            embedding_workers: 0,
            transcription_workers: 0,
            tts_workers: 0,
            llm_workers: 0,
            reranking_workers: 0,
        };
        let result = q.transcribe(vec![], "test.wav").await;
        assert!(result.is_err());
        let msg = result.unwrap_err().to_string();
        assert!(
            msg.contains("transcription"),
            "Error should mention transcription: {msg}"
        );
    }

    #[tokio::test]
    async fn test_stats_reflect_pending_jobs() {
        // Use a very slow mock provider so jobs pile up in the queue.
        struct SlowProvider;
        #[async_trait::async_trait]
        impl EmbeddingProvider for SlowProvider {
            async fn embed(&self, _text: &str) -> Result<Vec<f32>> {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                Ok(vec![0.0; MOCK_DIMS])
            }
            async fn embed_batch(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>> {
                Ok(vec![vec![0.0; MOCK_DIMS]; texts.len()])
            }
            fn dimensions(&self) -> Result<usize> {
                Ok(MOCK_DIMS)
            }
            fn max_tokens(&self) -> Result<usize> {
                Ok(512)
            }
            fn provider_type(&self) -> EmbeddingProviderType {
                EmbeddingProviderType::Lemonade
            }
            fn model_info(&self) -> Option<EmbeddingModelInfo> {
                None
            }
        }

        let embed_dispatcher = Arc::new(EmbedDispatcher::new(1));
        let provider: Arc<dyn EmbeddingProvider> = Arc::new(SlowProvider);
        spawn_embed_worker(
            EmbeddingWorker::Generic(provider),
            "slow-npu".to_string(),
            Arc::clone(&embed_dispatcher),
        );

        let queue = InferenceQueue {
            indexing: Default::default(),
            retrieval: Default::default(),
            embed_dispatcher,
            transcribe_queue: Arc::new(WorkQueue::new()),
            synthesize_queue: Arc::new(WorkQueue::new()),
            generate_queue: Arc::new(WorkQueue::new()),
            generate_stream_queue: Arc::new(WorkQueue::new()),
            rerank_queue: Arc::new(WorkQueue::new()),
            metrics: Arc::new(QueueMetrics::default()),
            embedding_space: None,
            embedding_workers: 1,
            transcription_workers: 0,
            tts_workers: 0,
            llm_workers: 0,
            reranking_workers: 0,
        };

        // Push several jobs quickly.
        let futures: Vec<_> = (0..5).map(|i| queue.embed(format!("text {i}"))).collect();

        // At least 0 pending (the worker may have grabbed the first one already).
        let stats = queue.stats();
        assert!(
            stats.pending_embeddings <= 5,
            "Pending should be <= 5, got {}",
            stats.pending_embeddings
        );

        // Wait for all to finish.
        let mut all_ok = true;
        for f in futures {
            if f.await.is_err() {
                all_ok = false;
            }
        }
        assert!(all_ok, "All embed jobs should succeed");

        // Queue should be drained now.
        let stats = queue.stats();
        assert_eq!(
            stats.pending_embeddings, 0,
            "Queue should be empty after all jobs complete"
        );
    }

    #[test]
    fn test_queue_debug_format() {
        let q = InferenceQueue {
            indexing: Default::default(),
            retrieval: Default::default(),
            embed_dispatcher: Arc::new(EmbedDispatcher::new(0)),
            transcribe_queue: Arc::new(WorkQueue::new()),
            synthesize_queue: Arc::new(WorkQueue::new()),
            generate_queue: Arc::new(WorkQueue::new()),
            generate_stream_queue: Arc::new(WorkQueue::new()),
            rerank_queue: Arc::new(WorkQueue::new()),
            metrics: Arc::new(QueueMetrics::default()),
            embedding_space: None,
            embedding_workers: 1,
            transcription_workers: 2,
            tts_workers: 0,
            llm_workers: 0,
            reranking_workers: 0,
        };
        let debug = format!("{q:?}");
        assert!(
            debug.contains("InferenceQueue"),
            "Debug must include struct name"
        );
        assert!(
            debug.contains("embedding_workers: 1"),
            "Debug must show embedding worker count"
        );
        assert!(
            debug.contains("transcription_workers: 2"),
            "Debug must show worker counts"
        );
    }

    #[test]
    fn test_worker_count_accessors() {
        let q = InferenceQueue {
            indexing: Default::default(),
            retrieval: Default::default(),
            embed_dispatcher: Arc::new(EmbedDispatcher::new(0)),
            transcribe_queue: Arc::new(WorkQueue::new()),
            synthesize_queue: Arc::new(WorkQueue::new()),
            generate_queue: Arc::new(WorkQueue::new()),
            generate_stream_queue: Arc::new(WorkQueue::new()),
            rerank_queue: Arc::new(WorkQueue::new()),
            metrics: Arc::new(QueueMetrics::default()),
            embedding_space: None,
            embedding_workers: 1,
            transcription_workers: 2,
            tts_workers: 1,
            llm_workers: 0,
            reranking_workers: 0,
        };
        assert_eq!(q.embedding_worker_count(), 1);
        assert_eq!(q.transcription_worker_count(), 2);
        assert_eq!(q.tts_worker_count(), 1);
    }

    #[test]
    fn test_capability_flags() {
        let q = InferenceQueue {
            indexing: Default::default(),
            retrieval: Default::default(),
            embed_dispatcher: Arc::new(EmbedDispatcher::new(0)),
            transcribe_queue: Arc::new(WorkQueue::new()),
            synthesize_queue: Arc::new(WorkQueue::new()),
            generate_queue: Arc::new(WorkQueue::new()),
            generate_stream_queue: Arc::new(WorkQueue::new()),
            rerank_queue: Arc::new(WorkQueue::new()),
            metrics: Arc::new(QueueMetrics::default()),
            embedding_space: None,
            embedding_workers: 1,
            transcription_workers: 0,
            tts_workers: 1,
            llm_workers: 0,
            reranking_workers: 0,
        };
        assert!(q.has_embedding());
        assert!(!q.has_transcription());
        assert!(q.has_tts());
    }

    // ── Integration tests (require a running Lemonade Server) ─────────────────

    #[tokio::test]
    async fn test_queue_embed_via_provider_factory() {
        let url = require_integration_url!();

        let connection = Arc::new(crate::lemonade::LemonadeConnection::external(&url).unwrap());
        let catalog =
            crate::lemonade::LemonadeServerCatalog::discover_with_connection(connection.clone())
                .await
                .unwrap();
        let Some(selected) = crate::test_helpers::queue_embedding_model(&catalog) else {
            eprintln!(
                "SKIP: no enabled downloaded standard embedding registration (HQ alone is insufficient)"
            );
            return;
        };
        crate::test_helpers::exercise_embedding_queue(connection, &selected).await;
    }

    async fn build_live_speech_queue(
        url: &str,
        fixture: Speech,
        workers: usize,
    ) -> Option<InferenceQueue> {
        use crate::lemonade::Capability;
        let (catalog, selected) = fixture.live(url).await?;
        let capability = if fixture == Speech::Kokoro {
            Capability::TextToSpeech
        } else {
            Capability::Transcription
        };
        let already_loaded: Vec<String> = catalog
            .loaded
            .iter()
            .map(|m| m.model_name.clone())
            .collect();

        let mut builder = InferenceQueueBuilder::new();
        for index in 0..workers {
            let built = crate::lemonade::ProviderFactory::build(
                &selected,
                capability,
                url,
                100,
                &already_loaded,
            )
            .await
            .unwrap_or_else(|err| {
                panic!(
                    "Failed to build speech provider {index} for '{}': {err}",
                    selected.model_id
                )
            });
            builder = builder.with_provider(built);
        }

        Some(builder.build())
    }

    #[tokio::test]
    async fn test_queue_transcribe_via_provider_factory_flm() {
        let url = require_integration_url!();
        let Some(queue) = build_live_speech_queue(&url, Speech::Flm, 1).await else {
            return;
        };

        let wav = make_silence_wav(1.0);
        let result = queue.transcribe(wav, "silence.wav").await;
        assert!(
            result.is_ok(),
            "FLM transcribe() failed: {:?}",
            result.err()
        );
        eprintln!("FLM speech: 1 worker, 1/1 synthetic requests succeeded");
    }

    #[test]
    fn reject_llamacpp_chat_as_standalone_transcription() {
        let model = crate::lemonade::CatalogModel {
            recipe: "llamacpp".into(),
            labels: ["chat", "audio", "chat-transcription", "transcription"]
                .map(String::from)
                .into(),
            downloaded: true,
            ..Default::default()
        };
        assert!(!model.supports_transcription());
    }

    #[tokio::test]
    async fn test_queue_synthesize_via_provider_factory() {
        let url = require_integration_url!();
        let Some(queue) = build_live_speech_queue(&url, Speech::Kokoro, 1).await else {
            return;
        };
        let audio = queue
            .synthesize("Hello, adventurer!", None)
            .await
            .expect("Kokoro synthesis failed");
        assert!(
            has_speech_samples(&audio),
            "Kokoro returned no decodable speech samples"
        );
        eprintln!("kokoro-v1: factory synthesis decoded");
    }

    #[tokio::test]
    async fn test_queue_transcribe_via_provider_factory_whispercpp() {
        let url = require_integration_url!();
        let Some(queue) = build_live_speech_queue(&url, Speech::Tiny, 1).await else {
            return;
        };

        queue
            .transcribe(make_silence_wav(1.0), "silence.wav")
            .await
            .expect("whispercpp transcribe() failed");
        eprintln!("Whisper-Tiny: factory transcription succeeded");
    }

    #[tokio::test]
    async fn test_queue_two_transcription_workers_compete() {
        let url = require_integration_url!();
        let Some(queue) = build_live_speech_queue(&url, Speech::Flm, 2).await else {
            return;
        };

        assert_eq!(
            queue.transcription_worker_count(),
            2,
            "Expected 2 transcription workers"
        );

        let wav = make_silence_wav(0.5);

        let (r1, r2) = tokio::join!(
            queue.transcribe(wav.clone(), "a.wav"),
            queue.transcribe(wav.clone(), "b.wav"),
        );
        assert!(r1.is_ok(), "Job 1 failed: {:?}", r1.err());
        assert!(r2.is_ok(), "Job 2 failed: {:?}", r2.err());
        eprintln!("FLM speech: 2 workers, 2/2 synthetic requests succeeded");
    }
}
