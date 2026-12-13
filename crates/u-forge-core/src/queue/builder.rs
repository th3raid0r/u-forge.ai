//! [`InferenceQueueBuilder`] — register providers and spawn background tasks.

use std::sync::Arc;

use tracing::{debug, warn};

use crate::ai::embeddings::EmbeddingSpace;
use crate::ai::transcription::TranscriptionProvider;
use crate::config::AppConfig;
use crate::lemonade::provider_factory::{BuiltProvider, Capability, ProviderSlot};
use crate::lemonade::{CoordinatedChatProvider, LemonadeTtsProvider, RerankProvider};

use super::dispatch::InferenceQueue;
use super::jobs::{
    GenerateJob, GenerateStreamJob, RerankJob, SynthesizeJob, TranscribeJob, WorkQueue,
};
use super::retrieval::{RetrievalRoutes, Route};
use super::telemetry::QueueMetrics;
use super::weighted::WeightedEmbedDispatcher;
use super::workers::{
    EmbeddingWorker, run_llm_stream_worker, run_llm_worker, run_rerank_worker,
    run_transcribe_worker, run_tts_worker, spawn_embed_worker,
};

/// Collected information for a single embedding worker, deferred until the
/// dispatcher is fully built and wrapped in an `Arc`.
struct EmbedWorkerSpec {
    weight: u32,
    space: Option<EmbeddingSpace>,
    provider: EmbeddingWorker,
    service: Option<crate::LemonadeProvider>,
    name: String,
}

struct QueueSet {
    transcribe: Arc<WorkQueue<TranscribeJob>>,
    synthesize: Arc<WorkQueue<SynthesizeJob>>,
    generate: Arc<WorkQueue<GenerateJob>>,
    generate_stream: Arc<WorkQueue<GenerateStreamJob>>,
    rerank: Arc<WorkQueue<RerankJob>>,
}

impl QueueSet {
    fn new() -> Self {
        Self {
            transcribe: Arc::new(WorkQueue::new()),
            synthesize: Arc::new(WorkQueue::new()),
            generate: Arc::new(WorkQueue::new()),
            generate_stream: Arc::new(WorkQueue::new()),
            rerank: Arc::new(WorkQueue::new()),
        }
    }
}

#[derive(Default)]
struct ProviderCounts {
    embedding: usize,
    transcription: usize,
    tts: usize,
    llm: usize,
    reranking: usize,
}

struct RegistrationState {
    retrieval: RetrievalRoutes,
    embed_specs: Vec<EmbedWorkerSpec>,
    counts: ProviderCounts,
}

struct RegistrationOutput {
    retrieval: RetrievalRoutes,
    embed_dispatcher: Arc<WeightedEmbedDispatcher>,
    embedding_space: Option<Arc<EmbeddingSpace>>,
    counts: ProviderCounts,
}

impl RegistrationState {
    fn new() -> Self {
        Self {
            retrieval: RetrievalRoutes::default(),
            embed_specs: Vec::new(),
            counts: ProviderCounts::default(),
        }
    }

    fn register(&mut self, built: BuiltProvider, queues: &QueueSet, config: &AppConfig) {
        let BuiltProvider {
            name,
            capability,
            provider,
            weight,
        } = built;
        match (capability, provider) {
            (Capability::Embedding, ProviderSlot::Embedding(provider)) => {
                self.register_embedding(name, weight, EmbeddingWorker::Legacy(provider))
            }
            (Capability::Transcription, ProviderSlot::Transcription(provider)) => {
                self.register_transcription(name, provider, queues)
            }
            (Capability::TextGeneration, ProviderSlot::Chat(provider)) => {
                self.register_llm(name, provider, queues, config)
            }
            (Capability::TextToSpeech, ProviderSlot::Tts(provider)) => {
                self.register_tts(name, provider, queues)
            }
            (Capability::Reranking, ProviderSlot::Rerank(provider)) => {
                self.register_reranker(name, provider, queues)
            }
            (capability, _) => {
                warn!(?capability, "Mismatched capability/provider slot — skipped");
            }
        }
    }

    fn register_embedding(&mut self, name: String, weight: u32, provider: EmbeddingWorker) {
        let service = provider.provider().as_lemonade().cloned();
        // If a decorator exposes the direct route, only that concrete
        // adapter's own evidence can qualify it for a persisted lane.
        let actual: &dyn crate::EmbeddingProvider = match &service {
            Some(service) => service,
            None => provider.provider(),
        };
        let space = actual
            .embedding_space()
            .filter(|space| space.is_valid() && actual.dimensions().ok() == Some(space.dimensions));
        self.embed_specs.push(EmbedWorkerSpec {
            weight,
            space,
            provider,
            service,
            name,
        });
    }

    fn register_transcription(
        &mut self,
        name: String,
        provider: Arc<dyn TranscriptionProvider>,
        queues: &QueueSet,
    ) {
        let queue = Arc::clone(&queues.transcribe);
        debug!(%name, "Spawning transcription worker");
        tokio::spawn(async move { run_transcribe_worker(queue, provider, name).await });
        self.counts.transcription += 1;
    }

    fn register_llm(
        &mut self,
        name: String,
        provider: Box<CoordinatedChatProvider>,
        queues: &QueueSet,
        config: &AppConfig,
    ) {
        let mut provider = *provider;
        provider.profile.reasoning_control = config.chat.reasoning_control;
        let stream_provider = provider.clone();
        let stream_name = name.clone();
        let queue = Arc::clone(&queues.generate);
        let stream_queue = Arc::clone(&queues.generate_stream);
        debug!(%name, model = %provider.provider.model, "Spawning LLM worker");
        tokio::spawn(async move { run_llm_worker(queue, provider, name).await });
        tokio::spawn(async move {
            run_llm_stream_worker(stream_queue, stream_provider, stream_name).await;
        });
        self.counts.llm += 1;
    }

    fn register_tts(
        &mut self,
        name: String,
        provider: Box<LemonadeTtsProvider>,
        queues: &QueueSet,
    ) {
        let queue = Arc::clone(&queues.synthesize);
        debug!(%name, "Spawning TTS worker");
        tokio::spawn(async move { run_tts_worker(queue, *provider, name).await });
        self.counts.tts += 1;
    }

    fn register_reranker(
        &mut self,
        name: String,
        provider: Arc<dyn RerankProvider>,
        queues: &QueueSet,
    ) {
        if let Some(service) = provider.as_lemonade() {
            if self.retrieval.rerank.is_none() {
                self.retrieval.rerank = Some(Route::new(service.clone()));
                self.counts.reranking += 1;
            }
            return;
        }
        let queue = Arc::clone(&queues.rerank);
        debug!(%name, "Spawning reranker worker");
        tokio::spawn(async move { run_rerank_worker(queue, provider, name).await });
        self.counts.reranking += 1;
    }

    fn finish(mut self) -> RegistrationOutput {
        // Without proof, workers remain usable for ad-hoc inference only. If
        // we have one evidenced space, exclude every unidentified worker from
        // its worker/steal set rather than jeopardize semantic retrieval.
        // Distinct proven spaces do not elect a winner here: the lane is
        // unavailable until a compatible cohort is selected.
        let embedding_space = self
            .embed_specs
            .iter()
            .find_map(|spec| spec.space.as_ref())
            .filter(|first| {
                self.embed_specs
                    .iter()
                    .filter_map(|spec| spec.space.as_ref())
                    .all(|space| space == *first)
            })
            .cloned()
            .map(Arc::new);
        if embedding_space.is_some() {
            self.embed_specs.retain(|spec| {
                if spec.space.is_none() {
                    warn!(worker = %spec.name, "Excluding worker without proof from the verified embedding cohort");
                }
                spec.space.is_some()
            });
        }
        // Resolve identity over the *whole* cohort before selecting a route.
        // No ordinary registrations prove independent capacity: take the
        // first eligible service in selector order, never enqueue to a
        // weighted worker or let a different profile steal the submission.
        if let Some(service) = self
            .embed_specs
            .iter_mut()
            .find_map(|spec| spec.service.take())
        {
            self.retrieval.embedding = Some(Route::new(service));
            self.embed_specs.clear();
        }
        self.counts.embedding =
            self.embed_specs.len() + usize::from(self.retrieval.embedding.is_some());
        let mut embed_dispatcher = WeightedEmbedDispatcher::new();
        #[cfg(target_os = "linux")]
        if let [
            EmbedWorkerSpec {
                provider: EmbeddingWorker::Admitted(provider),
                ..
            },
        ] = self.embed_specs.as_slice()
        {
            embed_dispatcher.admitted_search = Some(provider.clone());
        }
        let workers = self
            .embed_specs
            .into_iter()
            .map(|spec| {
                let (queue, ewma_us) = embed_dispatcher.add_worker(spec.weight, &spec.name);
                (spec, queue, ewma_us)
            })
            .collect::<Vec<_>>();
        let embed_dispatcher = Arc::new(embed_dispatcher);
        for (spec, queue, ewma_us) in workers {
            let dispatcher = Arc::clone(&embed_dispatcher);
            debug!(name = %spec.name, "Spawning embed worker");
            spawn_embed_worker(queue, spec.provider, spec.name, ewma_us, dispatcher);
        }

        RegistrationOutput {
            retrieval: self.retrieval,
            embed_dispatcher,
            embedding_space,
            counts: self.counts,
        }
    }
}

// ── InferenceQueueBuilder ─────────────────────────────────────────────────────

/// Builder for [`InferenceQueue`].
///
/// Register providers with [`with_provider`] or [`with_providers`], then call
/// [`build`] to spawn the background Tokio tasks and get a queue handle.
///
/// Providers are created by [`ProviderFactory::build`] and carry a [`Capability`]
/// tag that routes them to the correct internal channel.
///
/// # Example
///
/// ```no_run
/// # use u_forge_core::queue::InferenceQueueBuilder;
/// # use u_forge_core::lemonade::{LemonadeServerCatalog, LemonadeRerankProvider};
/// # use u_forge_core::lemonade::provider_factory::{ProviderFactory, Capability};
/// # async fn run() -> anyhow::Result<()> {
/// # let built_providers = vec![];
/// let queue = InferenceQueueBuilder::new()
///     .with_providers(built_providers)
///     .build();
/// # Ok(()) }
/// ```
///
/// [`with_provider`]: InferenceQueueBuilder::with_provider
/// [`with_providers`]: InferenceQueueBuilder::with_providers
/// [`build`]: InferenceQueueBuilder::build
/// [`ProviderFactory::build`]: crate::lemonade::provider_factory::ProviderFactory::build
pub struct InferenceQueueBuilder {
    pub(super) providers: Vec<BuiltProvider>,
    config: AppConfig,
}

impl InferenceQueueBuilder {
    /// Create an empty builder with no providers registered.
    pub fn new() -> Self {
        Self {
            providers: Vec::new(),
            config: AppConfig::default(),
        }
    }

    /// Register a single provider.
    ///
    /// The provider's [`Capability`] tag determines which internal channel it
    /// is routed to. Weight affects only custom worker cohorts, never
    /// ordinary Lemonade service admission.
    pub fn with_provider(mut self, provider: BuiltProvider) -> Self {
        self.providers.push(provider);
        self
    }

    /// Register all providers from a `Vec`.
    ///
    /// Convenience form of calling [`with_provider`] in a loop.
    ///
    /// [`with_provider`]: InferenceQueueBuilder::with_provider
    pub fn with_providers(mut self, providers: Vec<BuiltProvider>) -> Self {
        self.providers.extend(providers);
        self
    }

    /// Override the application configuration used to control which backends
    /// are enabled, their dispatch weights, and model context limits.
    ///
    /// Defaults to [`AppConfig::default()`] (all backends enabled, standard
    /// weights) if this method is not called.
    pub fn with_config(mut self, config: AppConfig) -> Self {
        self.config = config;
        self
    }

    /// Spawn background worker Tokio tasks and return an [`InferenceQueue`]
    /// handle.
    ///
    /// # Panics
    ///
    /// Must be called from within a Tokio runtime (required by
    /// `tokio::spawn`).  Will panic if called outside an async context.
    pub fn build(self) -> InferenceQueue {
        self.build_with_registration(RegistrationState::new())
    }

    /// A staged lane contains only its explicitly activated, claim-aware
    /// adapter. Never mix legacy workers into its work-steal cohort.
    #[cfg(target_os = "linux")]
    #[allow(dead_code, reason = "staged for combined embedding/chat cutover")]
    pub(crate) fn admitted_embedding_lane(
        name: String,
        weight: u32,
        provider: crate::lemonade::embedding::admitted::AdmittedEmbedding,
    ) -> InferenceQueue {
        let mut registration = RegistrationState::new();
        registration.register_embedding(
            name,
            weight,
            EmbeddingWorker::Admitted(Arc::new(provider)),
        );
        Self::new().build_with_registration(registration)
    }

    fn build_with_registration(self, mut registration: RegistrationState) -> InferenceQueue {
        let queues = QueueSet::new();
        let metrics = Arc::new(QueueMetrics::default());

        // Embedding registration is deliberately two-phase: all slots must be
        // present before the shared dispatcher can be wrapped and workers spawn.
        for provider in self.providers {
            registration.register(provider, &queues, &self.config);
        }
        let registration = registration.finish();
        let counts = registration.counts;

        if counts.embedding == 0 {
            warn!("InferenceQueue built with no embedding workers");
        }
        if counts.transcription == 0 {
            warn!("InferenceQueue built with no transcription workers");
        }
        if counts.tts == 0 {
            warn!("InferenceQueue built with no TTS workers");
        }
        if counts.llm == 0 {
            warn!("InferenceQueue built with no LLM workers");
        }

        InferenceQueue {
            retrieval: registration.retrieval,
            embed_dispatcher: registration.embed_dispatcher,
            transcribe_queue: queues.transcribe,
            synthesize_queue: queues.synthesize,
            generate_queue: queues.generate,
            generate_stream_queue: queues.generate_stream,
            rerank_queue: queues.rerank,
            metrics,
            embedding_space: registration.embedding_space,
            embedding_workers: counts.embedding,
            transcription_workers: counts.transcription,
            tts_workers: counts.tts,
            llm_workers: counts.llm,
            reranking_workers: counts.reranking,
        }
    }
}

impl Default for InferenceQueueBuilder {
    fn default() -> Self {
        Self::new()
    }
}
