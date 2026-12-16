//! Batch embedding helpers.
//!
//! [`embed_all_chunks`] embeds every un-embedded text chunk in a
//! [`KnowledgeGraph`] using an [`InferenceQueue`], for both standard
//! (768-dim) and high-quality (2560-dim) targets.
//!
//! [`build_hq_embed_queue`] is a convenience constructor that builds a
//! single-worker [`InferenceQueue`] for the first high-quality embedding model
//! selected by [`ModelSelector`] from a live [`LemonadeServerCatalog`].

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
use tracing::{info, warn};

#[cfg(test)]
use crate::HIGH_QUALITY_EMBEDDING_DIMENSIONS;
use crate::KnowledgeGraph;
use crate::config::AppConfig;
use crate::graph::EmbeddingLaneAccess;
use crate::lemonade::catalog::LemonadeServerCatalog;
use crate::lemonade::provider_factory::{BuiltProvider, Capability, ProviderFactory};
use crate::lemonade::selector::ModelSelector;
use crate::queue::{CancellationToken, InferenceQueue, InferenceQueueBuilder};

/// Which embedding index to target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingTarget {
    /// Standard embeddings (`chunks_vec`).
    Standard,
    /// High-quality embeddings (`chunks_vec_hq`).
    HighQuality,
}

/// Outcome of an [`embed_all_chunks`] call.
#[derive(Debug, Default)]
pub struct EmbeddingResult {
    /// True only after an atomic full index replacement.
    pub rebuilt: bool,
    /// Chunks successfully embedded and stored.
    pub stored: usize,
    /// Chunks skipped because inference or storage failed.
    pub skipped: usize,
    /// Total chunks that were candidates for embedding.
    pub total: usize,
}

/// Aggregated outcome from an [`EmbeddingPlan`] execution.
#[derive(Debug, Default)]
pub struct EmbeddingOutcome {
    /// Chunks successfully embedded at standard quality.
    pub stored: usize,
    /// Chunks that failed to embed (logged individually).
    pub skipped: usize,
    /// Chunks successfully embedded at high quality (0 when no HQ queue).
    pub hq_stored: usize,
    /// An indexing operation could not complete; retry on a later activation.
    pub deferred: bool,
}

/// Progress event emitted by [`EmbeddingPlan::execute`].
#[derive(Debug, Clone)]
pub enum EmbeddingProgress {
    /// Rechunking plan: `done` of `total` nodes processed. `committed` is
    /// the node whose replacement transaction succeeded, if any.
    Rechunking {
        done: usize,
        total: usize,
        committed: Option<crate::types::ObjectId>,
    },
}

enum EmbeddingTask {
    Rechunk(Vec<crate::types::ObjectId>),
    EmbedAll,
}

/// Declarative description of an embedding job — either rechunking specific
/// nodes or sweeping all unembedded chunks.
///
/// Build with [`EmbeddingPlan::rechunk`] or [`EmbeddingPlan::embed_all`],
/// then call [`EmbeddingPlan::execute`].
pub struct EmbeddingPlan {
    task: EmbeddingTask,
}

impl EmbeddingPlan {
    /// Plan to rechunk and re-embed a specific set of nodes.
    pub fn rechunk(node_ids: Vec<crate::types::ObjectId>) -> Self {
        Self {
            task: EmbeddingTask::Rechunk(node_ids),
        }
    }

    /// Plan to embed all chunks that are not yet embedded (bulk sweep).
    pub fn embed_all() -> Self {
        Self {
            task: EmbeddingTask::EmbedAll,
        }
    }

    /// Short machine-readable kind string for tracing spans.
    pub fn kind(&self) -> &'static str {
        match &self.task {
            EmbeddingTask::Rechunk(_) => "rechunk",
            EmbeddingTask::EmbedAll => "embed_all",
        }
    }

    /// Human-readable initial label for the plan (for status bar display).
    pub fn label(&self) -> String {
        match &self.task {
            EmbeddingTask::Rechunk(ids) => format!("Re-embedding {} node(s)…", ids.len()),
            EmbeddingTask::EmbedAll => "Embedding…".to_string(),
        }
    }

    /// Return whether this plan has storage work to do before the UI starts it.
    ///
    /// The executor still performs its own checks because storage can change
    /// between scheduling and execution; this is only a cheap preflight to avoid
    /// flashing an embedding status when everything is already indexed.
    pub fn has_pending_work(
        &self,
        graph: &KnowledgeGraph,
        standard_enabled: bool,
        hq_enabled: bool,
    ) -> Result<bool> {
        match &self.task {
            EmbeddingTask::Rechunk(ids) => Ok(!ids.is_empty()),
            EmbeddingTask::EmbedAll => {
                let stats = graph.get_stats()?;
                let standard_complete = stats.embedded_count == stats.chunk_count;
                Ok(
                    (standard_enabled && stats.chunk_count > stats.embedded_count)
                        || (hq_enabled
                            && standard_complete
                            && stats.chunk_count > stats.embedded_hq_count),
                )
            }
        }
    }

    /// Execute the plan, emitting [`EmbeddingProgress`] events via `on_progress`
    /// as work proceeds.  Returns an [`EmbeddingOutcome`] when complete.
    ///
    /// `on_progress` is called synchronously from within the async task — keep it
    /// cheap (e.g. write to an `Arc<Mutex<_>>`).
    pub async fn execute(
        self,
        graph: &KnowledgeGraph,
        queue: &InferenceQueue,
        hq_queue: Option<&InferenceQueue>,
        on_progress: impl Fn(EmbeddingProgress) + Send,
    ) -> EmbeddingOutcome {
        self.execute_with_cancellation(
            graph,
            queue,
            hq_queue,
            CancellationToken::new(),
            on_progress,
        )
        .await
    }

    /// Execute every child embedding job under one parent token.
    pub async fn execute_with_cancellation(
        self,
        graph: &KnowledgeGraph,
        queue: &InferenceQueue,
        hq_queue: Option<&InferenceQueue>,
        cancellation: CancellationToken,
        on_progress: impl Fn(EmbeddingProgress) + Send,
    ) -> EmbeddingOutcome {
        let t0 = std::time::Instant::now();
        let inflight = Arc::new(AtomicUsize::new(0));
        let max_inflight = Arc::new(AtomicUsize::new(0));

        match self.task {
            EmbeddingTask::Rechunk(node_ids) => {
                let total = node_ids.len();
                let mut stored = 0usize;
                let mut skipped = 0usize;
                for (done, oid) in node_ids.iter().enumerate() {
                    if cancellation.is_cancelled() {
                        skipped += total.saturating_sub(done);
                        break;
                    }
                    let cur = inflight.fetch_add(1, Ordering::Relaxed) + 1;
                    max_inflight.fetch_max(cur, Ordering::Relaxed);
                    let committed = match rechunk_and_embed_with_cancellation(
                        graph,
                        queue,
                        hq_queue,
                        *oid,
                        cancellation.clone(),
                    )
                    .await
                    {
                        Ok(n) => {
                            stored += n;
                            Some(*oid)
                        }
                        Err(_) if cancellation.is_cancelled() => {
                            skipped += total.saturating_sub(done);
                            inflight.fetch_sub(1, Ordering::Relaxed);
                            break;
                        }
                        Err(e) => {
                            warn!(object_id = %oid, %e, "rechunk_and_embed failed");
                            skipped += 1;
                            None
                        }
                    };
                    inflight.fetch_sub(1, Ordering::Relaxed);
                    on_progress(EmbeddingProgress::Rechunking {
                        done: done + 1,
                        total,
                        committed,
                    });
                }
                let peak = max_inflight.load(Ordering::Relaxed);
                let duration_ms = t0.elapsed().as_millis() as u64;
                info!(
                    target: "u_forge::ingest",
                    max_inflight = peak,
                    total_jobs = total,
                    duration_ms,
                    "EmbeddingPlan::Rechunk complete"
                );
                EmbeddingOutcome {
                    stored,
                    skipped,
                    hq_stored: 0,
                    deferred: false,
                }
            }
            EmbeddingTask::EmbedAll => {
                let std_result = embed_all_chunks_with_cancellation(
                    graph,
                    queue,
                    EmbeddingTarget::Standard,
                    cancellation.clone(),
                )
                .await;
                let standard_complete = std_result.is_ok()
                    && queue.embedding_space().is_some()
                    && graph
                        .get_stats()
                        .is_ok_and(|stats| stats.embedded_count == stats.chunk_count);
                let hq_result = if let Some(hq) =
                    hq_queue.filter(|_| !cancellation.is_cancelled() && standard_complete)
                {
                    Some(
                        embed_all_chunks_with_cancellation(
                            graph,
                            hq,
                            EmbeddingTarget::HighQuality,
                            cancellation.clone(),
                        )
                        .await,
                    )
                } else {
                    if hq_queue.is_some() && !standard_complete && !cancellation.is_cancelled() {
                        warn!(
                            "HQ embedding skipped because the standard embedding lane is incomplete"
                        );
                    }
                    None
                };

                let deferred = std_result.is_err()
                    || hq_result
                        .as_ref()
                        .is_some_and(|r| !r.as_ref().is_ok_and(|r| r.skipped == 0));
                let (stored, skipped, total_chunks) = match std_result {
                    Ok(r) => (r.stored, r.skipped, r.total),
                    Err(_) if cancellation.is_cancelled() => (0, 0, 0),
                    Err(e) => {
                        warn!(%e, "embed_all_chunks (standard) failed");
                        (0, 0, 0)
                    }
                };
                let hq_stored = match hq_result {
                    Some(Ok(result)) => result.stored,
                    Some(Err(error)) => {
                        warn!(%error, "embed_all_chunks (HQ) failed");
                        0
                    }
                    None => 0,
                };

                let duration_ms = t0.elapsed().as_millis() as u64;
                info!(
                    target: "u_forge::ingest",
                    total_chunks,
                    duration_ms,
                    "EmbeddingPlan::EmbedAll complete"
                );

                EmbeddingOutcome {
                    stored,
                    skipped,
                    hq_stored,
                    deferred,
                }
            }
        }
    }
}

/// Refresh a single object's generated document and fill missing vectors.
/// Inference runs outside the transaction. Publication revalidates source,
/// ticket, chunks and both lanes, then retires only changed projection slots.
///
/// Returns the number of standard vectors newly stored.
///
/// # Errors
/// - Node not found.
/// - Neither the standard nor high-quality queue has an embedding worker.
/// - The standard embedding lane has no verified compatible space.
/// - Any individual embed or upsert call fails.
pub async fn rechunk_and_embed(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    hq_queue: Option<&InferenceQueue>,
    object_id: crate::types::ObjectId,
) -> Result<usize> {
    rechunk_and_embed_with_cancellation(graph, queue, hq_queue, object_id, CancellationToken::new())
        .await
}

pub async fn rechunk_and_embed_with_cancellation(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    hq_queue: Option<&InferenceQueue>,
    object_id: crate::types::ObjectId,
    cancellation: CancellationToken,
) -> Result<usize> {
    if cancellation.is_cancelled() {
        return Err(cancellation.error().into());
    }

    if !queue.has_embedding() {
        anyhow::bail!(
            "A standard embedding provider is required before high-quality embeddings can be added"
        );
    }
    let standard = verified_space(queue, EmbeddingTarget::Standard)?;
    let hq = hq_queue.and_then(|queue| queue.embedding_space().map(|space| (queue, space)));
    let access = graph
        .storage
        .prepare_rechunk(object_id, standard, hq.map(|(_, space)| space))?;

    let _mode = queue.begin_bulk_publication()?;
    let standard_vectors = queue
        .embed_bulk_with_cancellation(
            access
                .missing(EmbeddingTarget::Standard)
                .map(clone_chunk_content),
            cancellation.clone(),
        )
        .await?;
    let hq_vectors = if let Some(hq_queue) = hq_queue.filter(|_| access.has_hq_writer()) {
        match hq_queue
            .embed_bulk_with_cancellation(
                access
                    .missing(EmbeddingTarget::HighQuality)
                    .map(clone_chunk_content),
                cancellation.clone(),
            )
            .await
        {
            Ok(vectors) => Some(vectors),
            Err(error) => {
                cancellation.check_cancelled()?;
                warn!(%error, "Could not embed optional HQ vectors");
                None
            }
        }
    } else {
        None
    };
    graph.storage.replace_rechunked_node(
        &access,
        &standard_vectors,
        hq_vectors.as_deref(),
        &cancellation,
    )?;

    tracing::info!(
        object_id = %object_id,
        chunks = standard_vectors.len(),
        standard = true,
        hq = hq_vectors.is_some(),
        "Rechunked and embedded node"
    );

    Ok(standard_vectors.len())
}

fn prepare_lane(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    target: EmbeddingTarget,
) -> Result<EmbeddingLaneAccess> {
    graph
        .storage
        .prepare_embedding_lane(target, verified_space(queue, target)?)
}

fn verified_space(
    queue: &InferenceQueue,
    target: EmbeddingTarget,
) -> Result<&crate::EmbeddingSpace> {
    queue.embedding_space().ok_or_else(|| anyhow::anyhow!(
        "{target:?} embedding lane has no shared verified identity. Select a verified compatible model or use keyword search."
    ))
}

/// Captures the exact live queue and current lane before the user confirms.
/// Dropping the request is a no-op. Never used by startup or ordinary backfill.
pub struct EmbeddingRepair {
    graph: Arc<KnowledgeGraph>,
    queue: InferenceQueue,
    guard: crate::graph::RepairGuard,
}

impl EmbeddingRepair {
    pub fn prepare(
        graph: Arc<KnowledgeGraph>,
        standard: &InferenceQueue,
        hq: Option<&InferenceQueue>,
        target: EmbeddingTarget,
    ) -> Result<Self> {
        let queue = match target {
            EmbeddingTarget::Standard => standard,
            EmbeddingTarget::HighQuality => {
                hq.ok_or_else(|| anyhow::anyhow!("Verified HQ model required"))?
            }
        };
        let guard = graph.storage.repair_guard(
            target,
            verified_space(queue, target)?,
            verified_space(standard, EmbeddingTarget::Standard)?,
        )?;
        Ok(Self {
            graph,
            queue: queue.clone(),
            guard,
        })
    }

    pub async fn execute(self, cancellation: CancellationToken) -> Result<EmbeddingResult> {
        cancellation.check_cancelled()?;
        let snapshot = self.graph.storage.prepare_rebuild(self.guard)?;
        run_rebuild(&self.graph, &self.queue, snapshot, cancellation).await
    }
}

async fn run_rebuild(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    snapshot: crate::graph::Rebuild,
    cancellation: CancellationToken,
) -> Result<EmbeddingResult> {
    let total = snapshot.inputs.len();
    let _mode = queue.begin_bulk_publication()?;
    let vectors = if total == 0 {
        Vec::new()
    } else {
        queue
            .embed_bulk_with_cancellation(
                snapshot.inputs.iter().map(clone_rebuild_input),
                cancellation.clone(),
            )
            .await?
    };
    graph
        .storage
        .publish_rebuild(snapshot, vectors, &cancellation)?;
    Ok(EmbeddingResult {
        rebuilt: true,
        stored: total,
        skipped: 0,
        total,
    })
}

fn clone_rebuild_input(input: &(crate::ChunkId, String)) -> String {
    input.1.clone()
}

fn clone_chunk_content(chunk: &crate::TextChunk) -> String {
    chunk.content.clone()
}

/// Fill missing chunks, or atomically re-embed the lane if the verified space changed.
///
/// Returns `Ok(EmbeddingResult)` with `total == 0` when:
/// - the queue has no embedding worker, or
/// - all chunks are already embedded for the given `target`.
///
/// A failed incremental batch counts its candidates in `skipped`. A failed
/// full replacement returns an error and leaves the previous index intact.
pub async fn embed_all_chunks(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    target: EmbeddingTarget,
) -> Result<EmbeddingResult> {
    embed_all_chunks_with_cancellation(graph, queue, target, CancellationToken::new()).await
}

pub async fn embed_all_chunks_with_cancellation(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    target: EmbeddingTarget,
    cancellation: CancellationToken,
) -> Result<EmbeddingResult> {
    if cancellation.is_cancelled() {
        return Err(cancellation.error().into());
    }
    if !queue.has_embedding() {
        return Ok(EmbeddingResult::default());
    }
    let stats = graph.get_stats()?;
    if stats.chunk_count == 0 {
        return Ok(EmbeddingResult::default());
    }
    if target == EmbeddingTarget::HighQuality && stats.embedded_count < stats.chunk_count {
        anyhow::bail!(
            "High-quality embeddings require a complete standard embedding lane ({} of {} chunks are standard-embedded)",
            stats.embedded_count,
            stats.chunk_count
        );
    }
    if let Some(snapshot) = graph
        .storage
        .indexing_rebuild(target, verified_space(queue, target)?)?
    {
        // The last chunk may have been deleted after the stats snapshot.
        if snapshot.inputs.is_empty() {
            return Ok(EmbeddingResult::default());
        }
        return run_rebuild(graph, queue, snapshot, cancellation).await;
    }
    let access = prepare_lane(graph, queue, target)?;

    let needs_embedding = match target {
        EmbeddingTarget::Standard => stats.chunk_count > stats.embedded_count,
        EmbeddingTarget::HighQuality => stats.chunk_count > stats.embedded_hq_count,
    };

    if !needs_embedding {
        info!(
            target = ?target,
            chunks = stats.chunk_count,
            "All chunks already embedded — skipping"
        );
        return Ok(EmbeddingResult::default());
    }

    let complete_standard = (target == EmbeddingTarget::HighQuality)
        .then(|| graph.storage.prepare_standard_backfill_dependency())
        .transpose()?;
    info!(target = ?target, "Embedding chunks");

    let chunks_to_embed = match target {
        EmbeddingTarget::Standard => graph.get_unembedded_chunks()?,
        EmbeddingTarget::HighQuality => graph.get_unembedded_chunks_hq()?,
    };

    // In the isolated CPU cohort, keep routing persistence out of the
    // interval between this sweep's first dispatch and atomic publication.
    let _mode = queue.begin_bulk_publication()?;
    let total = chunks_to_embed.len();
    let texts = chunks_to_embed.iter().map(clone_chunk_content);

    match queue
        .embed_bulk_with_cancellation(texts, cancellation.clone())
        .await
    {
        Err(_) if cancellation.is_cancelled() => Err(cancellation.error().into()),
        Err(e) => {
            warn!(%e, target = ?target, "Embedding failed");
            Ok(EmbeddingResult {
                rebuilt: false,
                stored: 0,
                skipped: total,
                total,
            })
        }
        Ok(vecs) => {
            cancellation.check_cancelled()?;
            anyhow::ensure!(vecs.len() == total, "Incomplete embedding batch");
            let result = graph.storage.publish_backfill_embeddings(
                &access,
                chunks_to_embed
                    .iter()
                    .zip(&vecs)
                    .map(|(chunk, vector)| (chunk.id, vector.as_slice())),
                Some(&cancellation),
                complete_standard.as_ref(),
                &chunks_to_embed,
            );
            let (stored, skipped) = match result {
                Ok(()) => (total, 0),
                Err(_) if cancellation.is_cancelled() => return Err(cancellation.error().into()),
                Err(e) => {
                    warn!(%e, target = ?target, "Could not store embedding batch");
                    (0, total)
                }
            };
            info!(stored, skipped, total, target = ?target, "Embedding complete");
            Ok(EmbeddingResult {
                rebuilt: false,
                stored,
                skipped,
                total,
            })
        }
    }
}

/// Build a single-worker [`InferenceQueue`] for the high-quality
/// embedding model, if the catalog advertises one and HQ embedding is
/// enabled in `app_cfg`.
///
/// Returns `None` when:
/// - HQ embedding is disabled in config
/// - No suitable HQ embedding model is downloaded
/// - The model fails to load
/// - There is no additional embedding residency slot for HQ.
/// - The model's dimensions don't match the configured HQ width
pub async fn build_hq_embed_queue(
    catalog: &LemonadeServerCatalog,
    app_cfg: &AppConfig,
) -> Option<InferenceQueue> {
    let connection =
        Arc::new(crate::lemonade::LemonadeConnection::external(&catalog.base_url).ok()?);
    build_hq_embed_queue_with_connection(catalog, app_cfg, connection).await
}

pub async fn build_hq_embed_queue_with_connection(
    catalog: &LemonadeServerCatalog,
    app_cfg: &AppConfig,
    connection: Arc<crate::lemonade::LemonadeConnection>,
) -> Option<InferenceQueue> {
    if !app_cfg.embedding.high_quality_embedding {
        return None;
    }

    let selector = ModelSelector::new(catalog, &app_cfg.models, &app_cfg.embedding);
    let hq_model = selector.hq_candidate(app_cfg).ok()?;

    // Reject an insufficient catalog limit early. Only the provider, under
    // its activation claim, can check whether a slot is still vacant before
    // a cold HQ load. Unknown catalog capacity conservatively means one.
    if catalog.capacity_for("embedding") < 2 {
        info!("HQ embedding deferred: no additional embedding residency slot");
        return None;
    }

    let hq_model_id = hq_model.model_id.clone();
    info!(model = %hq_model_id, "Loading HQ embedding model");

    let weight = if crate::lemonade::selector::is_gpu_backend(hq_model.backend.as_deref()) {
        app_cfg.embedding.gpu_weight
    } else {
        app_cfg.embedding.cpu_weight
    };
    let built: BuiltProvider = match ProviderFactory::build_with_connection(
        &hq_model,
        Capability::Embedding,
        connection,
        weight,
        &[],
    )
    .await
    {
        Err(e) => {
            warn!(%e, model = %hq_model_id, "HQ embedding model load failed");
            return None;
        }
        Ok(p) => p,
    };

    // Verify dimensions before registering.
    if let crate::lemonade::provider_factory::ProviderSlot::Embedding(ref provider) = built.provider
    {
        let dims = provider.dimensions().unwrap_or(0);
        if dims == 0
            || provider
                .embedding_space()
                .is_none_or(|space| space.dimensions != dims)
        {
            warn!(
                actual = dims,
                model = %hq_model_id,
                "HQ model space unverified or dimension mismatch — skipped"
            );
            return None;
        }
        info!(model = %hq_model_id, dims, "HQ embedding model ready");
    }

    Some(
        InferenceQueueBuilder::new()
            .with_config(app_cfg.clone())
            .with_provider(built)
            .build(),
    )
}

// ── Tests ──────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    mod projection;

    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use async_trait::async_trait;
    use tempfile::TempDir;
    use tokio::sync::Semaphore;

    use crate::ai::embeddings::{EmbeddingModelInfo, EmbeddingProvider, EmbeddingProviderType};
    use crate::lemonade::{BuiltProvider, Capability, ProviderSlot};
    use crate::queue::InferenceQueueBuilder;
    use crate::types::{ChunkId, ChunkType};
    use crate::{EMBEDDING_DIMENSIONS, KnowledgeGraph, ObjectBuilder};

    use super::*;

    // ── Mock embedding provider ───────────────────────────────────────────────

    struct MockEmbeddingProvider {
        dimensions: usize,
    }

    struct LateEmbeddingProvider {
        dimensions: usize,
        started: Arc<Semaphore>,
        release: Arc<Semaphore>,
        cancellation: Option<CancellationToken>,
    }

    impl LateEmbeddingProvider {
        async fn wait_for_release(&self) {
            self.started.add_permits(1);
            self.release.acquire().await.unwrap().forget();
            if let Some(token) = &self.cancellation {
                token.supersede();
            }
        }
    }

    struct CountingEmbeddingProvider {
        dimensions: usize,
        batch_sizes: parking_lot::Mutex<Vec<usize>>,
        singles: AtomicUsize,
        truncate_tail: bool,
    }

    impl CountingEmbeddingProvider {
        fn new(dimensions: usize, truncate_tail: bool) -> Arc<Self> {
            Arc::new(Self {
                dimensions,
                batch_sizes: Default::default(),
                singles: AtomicUsize::new(0),
                truncate_tail,
            })
        }

        fn vector(&self, text: &str) -> Vec<f32> {
            let index: u32 = text
                .strip_prefix("Fixture chunk ")
                .unwrap()
                .parse()
                .unwrap();
            let mut vector = vec![0.0; self.dimensions];
            vector[0] = 1.0;
            vector[1] = index as f32 / 1024.0;
            vector
        }
    }

    #[async_trait]
    impl EmbeddingProvider for CountingEmbeddingProvider {
        async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
            self.singles.fetch_add(1, Ordering::SeqCst);
            Ok(self.vector(text))
        }

        async fn embed_batch(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
            self.batch_sizes.lock().push(texts.len());
            let drop_last = self.truncate_tail && texts.len() == 3;
            let count = texts.len() - usize::from(drop_last);
            Ok(texts
                .iter()
                .take(count)
                .map(|text| self.vector(text))
                .collect())
        }

        fn dimensions(&self) -> anyhow::Result<usize> {
            Ok(self.dimensions)
        }

        fn max_tokens(&self) -> anyhow::Result<usize> {
            Ok(512)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn embedding_space(&self) -> Option<crate::EmbeddingSpace> {
            Some(crate::EmbeddingSpace::fixture(
                "CountingEmbeddingProvider",
                self.dimensions().unwrap(),
            ))
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    #[async_trait]
    impl EmbeddingProvider for LateEmbeddingProvider {
        async fn embed(&self, _text: &str) -> anyhow::Result<Vec<f32>> {
            assert!(
                self.cancellation.is_none(),
                "backfill must use the batch endpoint"
            );
            self.wait_for_release().await;
            Ok(vec![1.0; self.dimensions])
        }

        async fn embed_batch(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
            self.wait_for_release().await;
            Ok(vec![vec![1.0; self.dimensions]; texts.len()])
        }

        fn dimensions(&self) -> anyhow::Result<usize> {
            Ok(self.dimensions)
        }

        fn max_tokens(&self) -> anyhow::Result<usize> {
            Ok(512)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn embedding_space(&self) -> Option<crate::EmbeddingSpace> {
            Some(crate::EmbeddingSpace::fixture(
                "LateEmbeddingProvider",
                self.dimensions().unwrap(),
            ))
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    #[async_trait]
    impl EmbeddingProvider for MockEmbeddingProvider {
        async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
            let seed = text.len() as f32 + text.chars().next().unwrap_or('a') as u32 as f32;
            Ok((0..self.dimensions)
                .map(|i| ((seed + i as f32) % 1000.0) / 1000.0)
                .collect())
        }

        async fn embed_batch(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
            let mut out = Vec::new();
            for t in &texts {
                out.push(self.embed(t).await?);
            }
            Ok(out)
        }

        fn dimensions(&self) -> anyhow::Result<usize> {
            Ok(self.dimensions)
        }
        fn max_tokens(&self) -> anyhow::Result<usize> {
            Ok(512)
        }
        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }
        fn embedding_space(&self) -> Option<crate::EmbeddingSpace> {
            Some(crate::EmbeddingSpace::fixture(
                "MockEmbeddingProvider",
                self.dimensions().unwrap(),
            ))
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }
    }

    fn make_embed_queue_with_dimensions(dimensions: usize) -> crate::queue::InferenceQueue {
        let built = BuiltProvider {
            name: "mock-embed".to_string(),
            capability: Capability::Embedding,
            provider: ProviderSlot::Embedding(Arc::new(MockEmbeddingProvider { dimensions })),
            weight: 100,
        };
        InferenceQueueBuilder::new().with_provider(built).build()
    }

    fn make_embed_queue() -> crate::queue::InferenceQueue {
        make_embed_queue_with_dimensions(crate::EMBEDDING_DIMENSIONS)
    }

    fn make_graph() -> (KnowledgeGraph, TempDir) {
        let tmp = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(tmp.path()).unwrap();
        (graph, tmp)
    }

    // Deletion tests must exercise a genuinely owned previous projection,
    // not misclassify a public Description as disposable. Seed both lanes
    // before restoring current metadata: a pending edit fences vector writes.
    fn previous_projection(
        graph: &KnowledgeGraph,
        node: crate::ObjectId,
        old_name: &str,
    ) -> (crate::ChunkId, crate::ObjectMetadata) {
        let current = graph.get_object(node).unwrap().unwrap();
        let mut previous = current.clone();
        previous.name = old_name.into();
        graph.storage.upsert_nodes(&[previous]).unwrap();
        assert_eq!(
            graph
                .storage
                .project_page(&[node], &CancellationToken::new())
                .unwrap(),
            1
        );
        (graph.get_text_chunks(node).unwrap()[0].id, current)
    }

    fn counting_queue(provider: &Arc<CountingEmbeddingProvider>) -> InferenceQueue {
        counting_builder(provider).build()
    }

    fn counting_builder(provider: &Arc<CountingEmbeddingProvider>) -> InferenceQueueBuilder {
        InferenceQueueBuilder::new().with_providers(
            ["primary", "compatible alternative"]
                .into_iter()
                .map(|name| BuiltProvider {
                    name: name.into(),
                    capability: Capability::Embedding,
                    provider: ProviderSlot::Embedding(provider.clone()),
                    weight: 100,
                })
                .collect(),
        )
    }

    fn add_fixture_chunks(graph: &KnowledgeGraph, range: std::ops::Range<usize>) -> Vec<ChunkId> {
        let object_id = ObjectBuilder::character("Batch fixture".into())
            .add_to_graph(graph)
            .unwrap();
        graph
            .add_text_chunks(
                range
                    .map(|i| {
                        (
                            object_id,
                            format!("Fixture chunk {i}"),
                            ChunkType::Description,
                        )
                    })
                    .collect(),
            )
            .unwrap()
    }

    #[tokio::test]
    async fn empty_sweeps_never_bind_or_infer_at_a_new_width() -> Result<()> {
        let (graph, _dir) = make_graph();
        for target in [EmbeddingTarget::Standard, EmbeddingTarget::HighQuality] {
            let queue = make_embed_queue_with_dimensions(4096);
            let result = embed_all_chunks(&graph, &queue, target).await?;
            assert!(!result.rebuilt);
            assert_eq!(result.total, 0);
            assert_eq!(queue.stats().counters.submitted, 0);
            assert!(graph.storage.stored_embedding_space(target)?.is_none());
        }
        Ok(())
    }

    #[tokio::test]
    async fn sweep_replaces_full_indexes_at_native_width_without_reopening() -> Result<()> {
        let (graph, tmp) = make_graph();
        let ids = add_fixture_chunks(&graph, 0..3);
        let standard = make_embed_queue();
        let base = EmbeddingTarget::Standard;
        let hq = EmbeddingTarget::HighQuality;
        embed_all_chunks(&graph, &standard, base).await?;
        let peer = KnowledgeGraph::new(tmp.path())?;
        for width in [4096, 2560, 4096] {
            let queue = make_embed_queue_with_dimensions(width);
            let space = queue.embedding_space().unwrap();
            assert_eq!(
                embed_all_chunks(&graph, &queue, hq).await?.stored,
                ids.len()
            );
            for reader in [&graph, &peer, &KnowledgeGraph::new(tmp.path())?] {
                reader.check_embedding_space(hq, space)?;
                assert_eq!(
                    reader
                        .storage
                        .search_chunks_semantic_hq(space, &vec![1.; width], 3)?
                        .len(),
                    3
                );
            }
            assert_eq!(embed_all_chunks(&graph, &queue, hq).await?.total, 0);
            assert_eq!(embed_all_chunks(&graph, &standard, base).await?.total, 0);
        }
        // Same width, different verified checkpoint. A failed batch must not
        // damage either lane, and the next activation can retry.
        let broken = counting_queue(&CountingEmbeddingProvider::new(EMBEDDING_DIMENSIONS, true));
        assert!(embed_all_chunks(&graph, &broken, base).await.is_err());
        graph.check_embedding_space(base, standard.embedding_space().unwrap())?;
        let changed = counting_queue(&CountingEmbeddingProvider::new(EMBEDDING_DIMENSIONS, false));
        assert_eq!(embed_all_chunks(&graph, &changed, base).await?.stored, 3);
        graph.check_embedding_space(base, changed.embedding_space().unwrap())?;
        assert!(
            graph
                .check_embedding_space(base, standard.embedding_space().unwrap())
                .is_err()
        );
        assert_eq!(graph.get_stats()?.embedded_hq_count, 3);
        Ok(())
    }

    #[tokio::test]
    async fn backfill_batches_each_lane_and_preserves_chunk_identity() {
        let (graph, tmp) = make_graph();
        let ids = add_fixture_chunks(&graph, 0..1024);
        let standard = CountingEmbeddingProvider::new(EMBEDDING_DIMENSIONS, false);
        let hq = CountingEmbeddingProvider::new(HIGH_QUALITY_EMBEDDING_DIMENSIONS, false);
        let queue = counting_queue(&standard);
        let hq_queue = counting_queue(&hq);
        let sweep = || EmbeddingPlan::embed_all().execute(&graph, &queue, Some(&hq_queue), |_| {});

        let result = sweep().await;
        assert_eq!(
            (result.stored, result.hq_stored, result.skipped),
            (1024, 1024, 0)
        );
        for provider in [&standard, &hq] {
            assert_eq!(*provider.batch_sizes.lock(), vec![32; 32]);
            assert_eq!(provider.singles.load(Ordering::SeqCst), 0);
        }

        let empty = sweep().await;
        assert_eq!((empty.stored, empty.hq_stored, empty.skipped), (0, 0, 0));
        for queue in [&queue, &hq_queue] {
            let counters = queue.stats().counters;
            assert_eq!(counters.submitted, 32);
            assert_eq!(counters.succeeded, 32);
        }

        let partial = add_fixture_chunks(&graph, 1024..1059);
        let result = sweep().await;
        assert_eq!(
            (result.stored, result.hq_stored, result.skipped),
            (35, 35, 0)
        );
        let conn = rusqlite::Connection::open_with_flags(
            tmp.path().join("knowledge.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        for (provider, table) in [(&standard, "chunks_vec"), (&hq, "chunks_vec_hq")] {
            assert_eq!(&provider.batch_sizes.lock()[32..], &[32, 3]);
            assert_eq!(provider.singles.load(Ordering::SeqCst), 0);
            let mut query = conn
                .prepare(&format!("SELECT v.embedding FROM {table} v JOIN chunks c ON c.rowid = v.rowid WHERE c.id = ?1"))
                .unwrap();
            for (i, id) in ids.iter().chain(&partial).enumerate() {
                let stored: Vec<u8> = query.query_row([id.to_string()], |row| row.get(0)).unwrap();
                let expected: Vec<_> = provider
                    .vector(&format!("Fixture chunk {i}"))
                    .into_iter()
                    .flat_map(f32::to_le_bytes)
                    .collect();
                assert!(stored == expected, "wrong vector for chunk {id} in {table}");
            }
        }
    }

    #[tokio::test]
    async fn indexing_plan_bounds_both_lanes_and_keeps_singleton_tails_bulk() {
        use crate::config::BackgroundIndexing::{Balanced, Responsive, Throughput};
        for (policy, expected) in [
            (Throughput, vec![32, 1]),
            (Balanced, vec![16, 16, 1]),
            (Responsive, vec![8, 8, 8, 8, 1]),
        ] {
            let (graph, _tmp) = make_graph();
            add_fixture_chunks(&graph, 0..33);
            let mut config = crate::AppConfig::default();
            config.workload.indexing = policy;
            let standard = CountingEmbeddingProvider::new(EMBEDDING_DIMENSIONS, false);
            let hq = CountingEmbeddingProvider::new(HIGH_QUALITY_EMBEDDING_DIMENSIONS, false);
            let build = |provider| {
                counting_builder(provider)
                    .with_config(config.clone())
                    .build()
            };
            let result = EmbeddingPlan::embed_all()
                .execute(&graph, &build(&standard), Some(&build(&hq)), |_| {})
                .await;
            assert_eq!((result.stored, result.hq_stored), (33, 33));
            for provider in [&standard, &hq] {
                assert_eq!(*provider.batch_sizes.lock(), expected);
                assert_eq!(provider.singles.load(Ordering::SeqCst), 0);
            }
        }
    }

    #[tokio::test]
    async fn unusable_batch_retries_then_skips_the_sweep_and_blocks_hq() {
        let (graph, _tmp) = make_graph();
        add_fixture_chunks(&graph, 0..35);
        let standard = CountingEmbeddingProvider::new(EMBEDDING_DIMENSIONS, true);
        let hq = CountingEmbeddingProvider::new(HIGH_QUALITY_EMBEDDING_DIMENSIONS, false);
        let queue = counting_queue(&standard);
        let hq_queue = counting_queue(&hq);
        let cancellation = CancellationToken::new();
        let result = EmbeddingPlan::embed_all()
            .execute_with_cancellation(
                &graph,
                &queue,
                Some(&hq_queue),
                cancellation.clone(),
                |_| {},
            )
            .await;
        assert_eq!(
            (result.stored, result.hq_stored, result.skipped),
            (0, 0, 35)
        );
        assert!(!cancellation.is_cancelled());
        assert_eq!(*standard.batch_sizes.lock(), [32, 3, 3, 3]);
        assert!(hq.batch_sizes.lock().is_empty());
        assert_eq!(hq.singles.load(Ordering::SeqCst), 0);
        let counters = queue.stats().counters;
        assert_eq!(counters.succeeded, 1);
        assert_eq!(counters.provider_failed, 1);
        assert_eq!(counters.retries, 2);
        let stats = graph.get_stats().unwrap();
        assert_eq!((stats.embedded_count, stats.embedded_hq_count), (0, 0));
    }

    /// Verify that `embed_all_chunks` is incremental: after an initial full
    /// embedding pass, only newly added chunks are embedded on the next call.
    #[tokio::test]
    async fn test_embed_all_chunks_is_incremental() {
        let (graph, _tmp) = make_graph();
        let queue = make_embed_queue();

        // Add 10 objects, each with one text chunk.
        for i in 0..10 {
            let oid = ObjectBuilder::character(format!("Character {i}"))
                .add_to_graph(&graph)
                .unwrap();
            graph
                .add_text_chunk(
                    oid,
                    format!("Description for character number {i}."),
                    ChunkType::Description,
                )
                .unwrap();
        }

        let stats = graph.get_stats().unwrap();
        assert_eq!(
            stats.chunk_count, 10,
            "Expected 10 chunks after initial inserts"
        );
        assert_eq!(stats.embedded_count, 0, "No chunks embedded yet");

        // First pass: embed all 10.
        let result = embed_all_chunks(&graph, &queue, EmbeddingTarget::Standard)
            .await
            .unwrap();

        assert_eq!(result.total, 10);
        assert_eq!(result.stored, 10);
        assert_eq!(result.skipped, 0);

        let stats = graph.get_stats().unwrap();
        assert_eq!(
            stats.embedded_count, 10,
            "All 10 chunks should now be embedded"
        );

        // Add 2 more objects with chunks.
        for i in 10..12 {
            let oid = ObjectBuilder::character(format!("Character {i}"))
                .add_to_graph(&graph)
                .unwrap();
            graph
                .add_text_chunk(
                    oid,
                    format!("Description for character number {i}."),
                    ChunkType::Description,
                )
                .unwrap();
        }

        let stats = graph.get_stats().unwrap();
        assert_eq!(stats.chunk_count, 12);
        assert_eq!(
            stats.embedded_count, 10,
            "The 2 new chunks should be unembedded"
        );

        // Second pass: only the 2 new chunks should be processed.
        let result = embed_all_chunks(&graph, &queue, EmbeddingTarget::Standard)
            .await
            .unwrap();

        assert_eq!(
            result.total, 2,
            "Only 2 unembedded chunks should be processed"
        );
        assert_eq!(result.stored, 2);
        assert_eq!(result.skipped, 0);

        let stats = graph.get_stats().unwrap();
        assert_eq!(
            stats.embedded_count, 12,
            "All 12 chunks should now be embedded"
        );
    }

    #[tokio::test]
    async fn cancelled_embedding_batch_performs_no_vector_writes() {
        let (graph, _tmp) = make_graph();
        let graph = Arc::new(graph);
        let object_id = ObjectBuilder::character("Cancelled character".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .add_text_chunk(
                object_id,
                "This embedding must never be stored.".to_string(),
                ChunkType::Description,
            )
            .unwrap();
        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let cancellation = CancellationToken::new();
        let queue = InferenceQueueBuilder::new()
            .with_provider(BuiltProvider {
                name: "late-embed".to_string(),
                capability: Capability::Embedding,
                provider: ProviderSlot::Embedding(Arc::new(LateEmbeddingProvider {
                    dimensions: EMBEDDING_DIMENSIONS,
                    started: started.clone(),
                    release: release.clone(),
                    cancellation: Some(cancellation.clone()),
                })),
                weight: 100,
            })
            .build();
        let task = tokio::spawn({
            let graph = graph.clone();
            let queue = queue.clone();
            let cancellation = cancellation.clone();
            async move {
                embed_all_chunks_with_cancellation(
                    &graph,
                    &queue,
                    EmbeddingTarget::Standard,
                    cancellation,
                )
                .await
            }
        });
        tokio::time::timeout(std::time::Duration::from_secs(1), started.acquire())
            .await
            .expect("provider batch must start")
            .unwrap()
            .forget();
        release.add_permits(1);
        let error = task.await.unwrap().unwrap_err();
        assert!(matches!(
            error.downcast_ref::<crate::queue::InferenceError>(),
            Some(crate::queue::InferenceError::Superseded)
        ));
        let counters = queue.stats().counters;
        assert_eq!(
            (counters.submitted, counters.succeeded, counters.superseded),
            (1, 0, 1)
        );
        assert_eq!(graph.get_stats().unwrap().embedded_count, 0);
    }

    #[tokio::test]
    async fn rechunk_batches_the_hq_tail_without_publishing_standard_on_supersession() {
        let (graph, _tmp) = make_graph();
        let node = ObjectBuilder::location("New harbor".into())
            .add_to_graph(&graph)
            .unwrap();
        let old = graph
            .add_text_chunk(node, "Original reef".into(), ChunkType::Description)
            .unwrap()[0];
        let standard = make_embed_queue();
        let old_vector = vec![1.0; EMBEDDING_DIMENSIONS];
        graph
            .upsert_chunk_embedding(standard.embedding_space().unwrap(), old, &old_vector)
            .unwrap();
        let cancellation = CancellationToken::new();
        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let hq = InferenceQueueBuilder::new()
            .with_provider(BuiltProvider {
                name: "delayed HQ batch".into(),
                capability: Capability::Embedding,
                provider: ProviderSlot::Embedding(Arc::new(LateEmbeddingProvider {
                    dimensions: HIGH_QUALITY_EMBEDDING_DIMENSIONS,
                    started: started.clone(),
                    release: release.clone(),
                    cancellation: Some(cancellation.clone()),
                })),
                weight: 100,
            })
            .build();
        let observe_hq = async {
            tokio::time::timeout(std::time::Duration::from_secs(2), started.acquire())
                .await
                .expect("HQ tail must enter the batch endpoint")
                .unwrap()
                .forget();
            assert_eq!(standard.stats().counters.succeeded, 1);
            assert_eq!(graph.get_text_chunks(node).unwrap()[0].id, old);
            assert_eq!(graph.get_stats().unwrap().embedded_hq_count, 0);
            release.add_permits(1); // The fixture supersedes before returning a vector.
        };
        let (outcome, ()) = tokio::join!(
            rechunk_and_embed_with_cancellation(&graph, &standard, Some(&hq), node, cancellation),
            observe_hq,
        );
        assert!(matches!(
            outcome
                .unwrap_err()
                .downcast_ref::<crate::queue::InferenceError>(),
            Some(crate::queue::InferenceError::Superseded)
        ));
        assert_eq!(graph.search_chunks_fts("reef", 5).unwrap()[0].0, old);
        let stats = graph.get_stats().unwrap();
        assert_eq!((stats.embedded_count, stats.embedded_hq_count), (1, 0));
        assert_eq!(hq.stats().counters.superseded, 1);
    }

    #[tokio::test]
    async fn lane_change_during_backfill_and_search_preserves_the_new_space_and_fts() {
        use crate::{HybridSearchConfig, SearchStageStatus, search_hybrid_response};

        let (graph, _tmp) = make_graph();
        let node = ObjectBuilder::location("Harbor".into())
            .add_to_graph(&graph)
            .unwrap();
        let old_chunk = graph
            .add_text_chunk(node, "Harbor beside a reef".into(), ChunkType::Description)
            .unwrap()[0];
        graph
            .add_text_chunk(node, "Harbor logs".into(), ChunkType::UserNote)
            .unwrap();
        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let queue = || {
            InferenceQueueBuilder::new()
                .with_provider(BuiltProvider {
                    name: "delayed fixture".into(),
                    capability: Capability::Embedding,
                    provider: ProviderSlot::Embedding(Arc::new(LateEmbeddingProvider {
                        dimensions: EMBEDDING_DIMENSIONS,
                        started: started.clone(),
                        release: release.clone(),
                        cancellation: None,
                    })),
                    weight: 10,
                })
                .build()
        };
        let (search_queue, ingest_queue) = (queue(), queue());
        let space = search_queue.embedding_space().unwrap();
        let changed = crate::EmbeddingSpace {
            checkpoint_revision: "replacement".into(),
            ..space.clone()
        };
        let mut vector = vec![0.0; EMBEDDING_DIMENSIONS];
        vector[0] = 1.0;
        graph
            .upsert_chunk_embedding(space, old_chunk, &vector)
            .unwrap();
        let config = HybridSearchConfig {
            rerank: false,
            ..Default::default()
        };
        let change_index = async {
            tokio::time::timeout(std::time::Duration::from_secs(2), started.acquire_many(2))
                .await
                .unwrap()
                .unwrap()
                .forget();
            graph
                .reset_embedding_space(EmbeddingTarget::Standard, &changed)
                .unwrap();
            graph
                .upsert_chunk_embedding(&changed, old_chunk, &vector)
                .unwrap();
            release.add_permits(2);
        };
        let (search, backfill, ()) = tokio::join!(
            search_hybrid_response(&graph, &search_queue, None, "reef", &config),
            embed_all_chunks(&graph, &ingest_queue, EmbeddingTarget::Standard),
            change_index,
        );
        let search = search.unwrap();
        assert_eq!(search.outcomes.fts.status, SearchStageStatus::Applied);
        assert_eq!(
            search.outcomes.standard_semantic.status,
            SearchStageStatus::Unavailable
        );
        assert!(!search.results.is_empty());
        let backfill = backfill.unwrap();
        assert_eq!((backfill.stored, backfill.skipped), (0, 1));
        let results = graph.search_chunks_semantic(&changed, &vector, 5).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].0, old_chunk);
        assert!(results[0].3.abs() < 1e-6);
    }

    #[tokio::test]
    async fn successful_rechunk_preserves_authored_text_after_cancel_and_reopen() -> Result<()> {
        let (graph, tmp) = make_graph();
        let node = ObjectBuilder::location("Oldtown".into()).add_to_graph(&graph)?;
        for (kind, text) in [
            (ChunkType::UserNote, "Handwritten\n  note"),
            (ChunkType::Description, "Independently authored"),
            (ChunkType::Imported, "Manuscript"),
        ] {
            graph.add_text_chunk(node, text.into(), kind)?;
        }
        let original = graph.get_text_chunks(node)?;
        let mut updated = graph.get_object(node)?.unwrap();
        updated.name = "Summergate".into();
        graph.update_object(updated)?;
        let queue = make_embed_queue();
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(
            rechunk_and_embed_with_cancellation(&graph, &queue, None, node, cancelled)
                .await
                .is_err()
        );
        drop(graph);
        let graph = KnowledgeGraph::new(tmp.path())?;
        assert_eq!(rechunk_and_embed(&graph, &queue, None, node).await?, 1);
        assert_eq!(graph.search_chunks_fts("Summergate", 5)?.len(), 1);
        let after = graph.get_text_chunks(node)?;
        for chunk in original {
            let preserved = after.iter().find(|c| c.id == chunk.id);
            assert_eq!(serde_json::json!(preserved), serde_json::json!(chunk));
        }
        Ok(())
    }

    #[tokio::test]
    async fn rechunk_rejects_an_hq_only_embedding_lane_without_deleting_source_chunks() {
        let (graph, _tmp) = make_graph();
        let standard_queue = InferenceQueueBuilder::new().build();
        let hq_queue = make_embed_queue_with_dimensions(HIGH_QUALITY_EMBEDDING_DIMENSIONS);
        let object_id = ObjectBuilder::character("HQ-only character".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .add_text_chunk(
                object_id,
                "Existing searchable text".to_string(),
                ChunkType::Description,
            )
            .unwrap();

        let error = rechunk_and_embed(&graph, &standard_queue, Some(&hq_queue), object_id)
            .await
            .unwrap_err();

        assert!(error.to_string().contains("standard embedding provider"));
        let stats = graph.get_stats().unwrap();
        assert_eq!(stats.chunk_count, 1);
        assert_eq!(stats.embedded_count, 0);
        assert_eq!(stats.embedded_hq_count, 0);
        assert!(
            !EmbeddingPlan::embed_all()
                .has_pending_work(&graph, false, true)
                .unwrap(),
            "HQ work must wait until the standard lane can be populated"
        );
        assert!(
            EmbeddingPlan::embed_all()
                .has_pending_work(&graph, true, true)
                .unwrap(),
            "the same graph still needs work when a standard lane is active"
        );
    }

    #[tokio::test]
    async fn rechunk_with_incompatible_or_missing_hq_preserves_both_vectors_but_graph_delete_works()
    {
        let (graph, _tmp) = make_graph();
        let node = ObjectBuilder::location("Current harbor".into())
            .add_to_graph(&graph)
            .unwrap();
        let chunk = graph
            .add_text_chunk(node, "Original reef".into(), ChunkType::Description)
            .unwrap()[0];
        let queue = make_embed_queue();
        let hq = make_embed_queue_with_dimensions(HIGH_QUALITY_EMBEDDING_DIMENSIONS);
        let standard_space = queue.embedding_space().unwrap();
        let hq_space =
            crate::EmbeddingSpace::fixture("different HQ space", HIGH_QUALITY_EMBEDDING_DIMENSIONS);
        let std_vector = vec![1.0; EMBEDDING_DIMENSIONS];
        let hq_vector = vec![1.0; HIGH_QUALITY_EMBEDDING_DIMENSIONS];
        graph
            .upsert_chunk_embedding(standard_space, chunk, &std_vector)
            .unwrap();
        graph
            .storage
            .upsert_chunk_embedding_hq(&hq_space, chunk, &hq_vector)
            .unwrap();

        for hq in [Some(&hq), None] {
            assert!(rechunk_and_embed(&graph, &queue, hq, node).await.is_err());
            assert_eq!(graph.get_text_chunks(node).unwrap()[0].id, chunk);
            assert_eq!(graph.search_chunks_fts("reef", 5).unwrap()[0].0, chunk);
            for hits in [
                graph
                    .search_chunks_semantic(standard_space, &std_vector, 5)
                    .unwrap(),
                graph
                    .storage
                    .search_chunks_semantic_hq(&hq_space, &hq_vector, 5)
                    .unwrap(),
            ] {
                assert_eq!(hits[0].0, chunk);
                assert!(hits[0].3.abs() < 1e-6);
            }
        }
        graph.delete_object(node).unwrap();
        let stats = graph.get_stats().unwrap();
        assert_eq!(
            (
                stats.chunk_count,
                stats.embedded_count,
                stats.embedded_hq_count
            ),
            (0, 0, 0)
        );
    }

    #[tokio::test]
    async fn quarantined_hq_allows_standard_rechunk_only_on_nodes_without_hq_rows() {
        for legacy in [false, true] {
            let (graph, tmp) = make_graph();
            let protected = ObjectBuilder::location("Protected".into())
                .add_to_graph(&graph)
                .unwrap();
            let unrelated = ObjectBuilder::location("Newbeacon".into())
                .add_to_graph(&graph)
                .unwrap();
            let protected_chunk = graph
                .add_text_chunk(protected, "Originalreef".into(), ChunkType::Description)
                .unwrap()[0];
            let (unrelated_chunk, current) = previous_projection(&graph, unrelated, "Oldcairn");
            let queue = make_embed_queue();
            let hq = make_embed_queue_with_dimensions(HIGH_QUALITY_EMBEDDING_DIMENSIONS);
            let standard_space = queue.embedding_space().unwrap();
            let old_hq =
                crate::EmbeddingSpace::fixture("previous HQ", HIGH_QUALITY_EMBEDDING_DIMENSIONS);
            let standard_vector = vec![1.0; EMBEDDING_DIMENSIONS];
            let hq_vector = vec![1.0; HIGH_QUALITY_EMBEDDING_DIMENSIONS];
            for id in [protected_chunk, unrelated_chunk] {
                graph
                    .upsert_chunk_embedding(standard_space, id, &standard_vector)
                    .unwrap();
            }
            graph
                .storage
                .upsert_chunk_embedding_hq(&old_hq, protected_chunk, &hq_vector)
                .unwrap();
            graph.storage.upsert_node(current).unwrap();
            if legacy {
                rusqlite::Connection::open(tmp.path().join("knowledge.db"))
                    .unwrap()
                    .execute(
                        "DELETE FROM schema_metadata WHERE key = 'chunks_vec_hq_space_v1'",
                        [],
                    )
                    .unwrap();
                assert!(
                    graph
                        .check_embedding_space(EmbeddingTarget::HighQuality, &old_hq)
                        .unwrap_err()
                        .is::<crate::error::UnidentifiedEmbeddingSpace>()
                );
            }

            rechunk_and_embed(&graph, &queue, Some(&hq), unrelated)
                .await
                .unwrap();
            let new = graph.get_text_chunks(unrelated).unwrap()[0].id;
            assert_ne!(new, unrelated_chunk);
            assert!(graph.search_chunks_fts("oldcairn", 5).unwrap().is_empty());
            assert_eq!(graph.search_chunks_fts("newbeacon", 5).unwrap()[0].0, new);
            assert!(
                graph
                    .search_chunks_semantic(standard_space, &standard_vector, 5)
                    .unwrap()
                    .iter()
                    .any(|hit| hit.0 == new)
            );
            assert!(
                rechunk_and_embed(&graph, &queue, Some(&hq), protected)
                    .await
                    .is_err()
            );
            assert_eq!(
                graph.search_chunks_fts("originalreef", 5).unwrap()[0].0,
                protected_chunk
            );
            assert_eq!(graph.get_stats().unwrap().embedded_hq_count, 1);
            assert_eq!(hq.stats().counters.submitted, 0);
            if !legacy {
                assert_eq!(
                    graph
                        .storage
                        .search_chunks_semantic_hq(&old_hq, &hq_vector, 5)
                        .unwrap()[0]
                        .0,
                    protected_chunk
                );
            }
        }
    }

    #[tokio::test]
    async fn stale_rechunk_cannot_replace_changed_source_or_chunks() {
        for change in ["node", "edge", "endpoint", "chunks", "node and chunks"] {
            let (graph, tmp) = make_graph();
            let other = KnowledgeGraph::new(tmp.path()).unwrap();
            let node = ObjectBuilder::location("Oldcairn".into())
                .add_to_graph(&graph)
                .unwrap();
            let neighbor = ObjectBuilder::location("Oldtower".into())
                .add_to_graph(&graph)
                .unwrap();
            graph
                .connect_objects_str(neighbor, node, "overlooks")
                .unwrap();
            let (old, current) = previous_projection(&graph, node, "Original reef");
            let started = Arc::new(Semaphore::new(0));
            let release = Arc::new(Semaphore::new(0));
            let make_queue = |started, release| {
                InferenceQueueBuilder::new()
                    .with_provider(BuiltProvider {
                        name: "same-space fixture".into(),
                        capability: Capability::Embedding,
                        provider: ProviderSlot::Embedding(Arc::new(LateEmbeddingProvider {
                            dimensions: EMBEDDING_DIMENSIONS,
                            started,
                            release,
                            cancellation: None,
                        })),
                        weight: 100,
                    })
                    .build()
            };
            let queue = make_queue(started.clone(), release.clone());
            let space = queue.embedding_space().unwrap();
            let vector = vec![1.0; EMBEDDING_DIMENSIONS];
            graph.upsert_chunk_embedding(space, old, &vector).unwrap();
            graph.storage.upsert_node(current).unwrap();

            let change_source = async {
                tokio::time::timeout(std::time::Duration::from_secs(2), started.acquire())
                    .await
                    .unwrap()
                    .unwrap()
                    .forget();
                if matches!(change, "node" | "node and chunks" | "endpoint") {
                    let id = if change == "endpoint" { neighbor } else { node };
                    let mut metadata = other.get_object(id).unwrap().unwrap();
                    metadata.name = "Newbeacon".into();
                    other.update_object(metadata).unwrap();
                }
                if change == "edge" {
                    other.delete_edge(neighbor, node, "overlooks").unwrap();
                    other
                        .connect_objects_str(node, neighbor, "surrounds")
                        .unwrap();
                }
                let expected = if matches!(change, "chunks" | "node and chunks") {
                    // An independent SQLite writer with precomputed fixture vectors can
                    // publish while inference is paused, without inventing another pool.
                    let access = other.storage.prepare_rechunk(node, space, None).unwrap();
                    let vectors =
                        vec![vector.clone(); access.missing(EmbeddingTarget::Standard).count()];
                    other
                        .storage
                        .replace_rechunked_node(&access, &vectors, None, &CancellationToken::new())
                        .unwrap();
                    let new = other.get_text_chunks(node).unwrap()[0].id;
                    assert_ne!(new, old);
                    new
                } else {
                    old
                };
                release.add_permits(1);
                expected
            };
            let (result, expected) =
                tokio::join!(rechunk_and_embed(&graph, &queue, None, node), change_source);
            assert!(
                result.is_err(),
                "stale rechunk published after changing {change}"
            );
            assert_eq!(graph.get_text_chunks(node).unwrap()[0].id, expected);
            let term = match change {
                "node and chunks" => "newbeacon",
                "chunks" => "oldcairn",
                _ => "reef",
            };
            assert_eq!(graph.search_chunks_fts(term, 5).unwrap()[0].0, expected);
            assert_eq!(
                graph.search_chunks_semantic(space, &vector, 5).unwrap()[0].0,
                expected
            );
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum RechunkRace {
        SameSpaceStandardReset,
        CompetingStandardClaim,
        HqReset,
        HqClaimWithoutProvider,
        HqFillWithQuarantinedProvider,
    }

    #[tokio::test]
    async fn rechunk_rechecks_both_lanes_before_deleting_any_old_chunks() {
        for race in [
            RechunkRace::SameSpaceStandardReset,
            RechunkRace::CompetingStandardClaim,
            RechunkRace::HqReset,
            RechunkRace::HqClaimWithoutProvider,
            RechunkRace::HqFillWithQuarantinedProvider,
        ] {
            let (graph, tmp) = make_graph();
            let other = KnowledgeGraph::new(tmp.path()).unwrap();
            let node = ObjectBuilder::location("Current harbor".into())
                .add_to_graph(&graph)
                .unwrap();
            let chunk = graph
                .add_text_chunk(node, "Original reef".into(), ChunkType::Description)
                .unwrap()[0];
            let started = Arc::new(Semaphore::new(0));
            let release = Arc::new(Semaphore::new(0));
            let queue = InferenceQueueBuilder::new()
                .with_provider(BuiltProvider {
                    name: "paused-standard".into(),
                    capability: Capability::Embedding,
                    provider: ProviderSlot::Embedding(Arc::new(LateEmbeddingProvider {
                        dimensions: EMBEDDING_DIMENSIONS,
                        started: started.clone(),
                        release: release.clone(),
                        cancellation: None,
                    })),
                    weight: 100,
                })
                .build();
            let standard = queue.embedding_space().unwrap();
            let std_vector = vec![1.0; EMBEDDING_DIMENSIONS];
            let other_vector = (0..EMBEDDING_DIMENSIONS)
                .map(|i| if i == 0 { 1.0 } else { 0.0 })
                .collect::<Vec<_>>();
            let hq = make_embed_queue_with_dimensions(HIGH_QUALITY_EMBEDDING_DIMENSIONS);
            let hq_vector = vec![1.0; HIGH_QUALITY_EMBEDDING_DIMENSIONS];
            if !matches!(race, RechunkRace::CompetingStandardClaim) {
                graph
                    .upsert_chunk_embedding(standard, chunk, &std_vector)
                    .unwrap();
            }
            let replacement_standard =
                crate::EmbeddingSpace::fixture("replacement standard", EMBEDDING_DIMENSIONS);
            let replacement_hq =
                crate::EmbeddingSpace::fixture("replacement HQ", HIGH_QUALITY_EMBEDDING_DIMENSIONS);
            if matches!(race, RechunkRace::HqFillWithQuarantinedProvider) {
                let neighbor = ObjectBuilder::location("Independent node".into())
                    .add_to_graph(&graph)
                    .unwrap();
                let neighbor_chunk = graph
                    .add_text_chunk(neighbor, "Independent chunk".into(), ChunkType::Description)
                    .unwrap()[0];
                graph
                    .upsert_chunk_embedding(standard, neighbor_chunk, &std_vector)
                    .unwrap();
                graph
                    .storage
                    .upsert_chunk_embedding_hq(&replacement_hq, neighbor_chunk, &hq_vector)
                    .unwrap();
            }
            let mutate_database = async {
                tokio::time::timeout(std::time::Duration::from_secs(2), started.acquire())
                    .await
                    .unwrap()
                    .unwrap()
                    .forget();
                // While inference is in flight, old text is still visible and
                // another connection is free to publish/reset either lane.
                let old_ids = other
                    .get_text_chunks(node)
                    .unwrap()
                    .into_iter()
                    .map(|c| c.id)
                    .collect::<Vec<_>>();
                assert_eq!(old_ids, [chunk], "{race:?}");
                match race {
                    RechunkRace::SameSpaceStandardReset => {
                        other
                            .reset_embedding_space(EmbeddingTarget::Standard, standard)
                            .unwrap();
                        other
                            .upsert_chunk_embedding(standard, chunk, &other_vector)
                            .unwrap();
                    }
                    RechunkRace::CompetingStandardClaim => {
                        other
                            .upsert_chunk_embedding(&replacement_standard, chunk, &other_vector)
                            .unwrap();
                    }
                    RechunkRace::HqReset
                    | RechunkRace::HqClaimWithoutProvider
                    | RechunkRace::HqFillWithQuarantinedProvider => {
                        if matches!(race, RechunkRace::HqReset) {
                            other
                                .reset_embedding_space(
                                    EmbeddingTarget::HighQuality,
                                    &replacement_hq,
                                )
                                .unwrap();
                        }
                        other
                            .storage
                            .upsert_chunk_embedding_hq(&replacement_hq, chunk, &hq_vector)
                            .unwrap();
                    }
                }
                release.add_permits(1);
            };
            let hq_queue = (!matches!(race, RechunkRace::HqClaimWithoutProvider)).then_some(&hq);
            let (result, ()) = tokio::join!(
                rechunk_and_embed(&graph, &queue, hq_queue, node),
                mutate_database
            );
            assert!(result.is_err(), "{race:?}");
            assert_eq!(graph.get_text_chunks(node).unwrap()[0].id, chunk);
            assert_eq!(graph.search_chunks_fts("reef", 5).unwrap()[0].0, chunk);
            let (standard, vector) = match race {
                RechunkRace::SameSpaceStandardReset => (standard, &other_vector),
                RechunkRace::CompetingStandardClaim => (&replacement_standard, &other_vector),
                _ => (standard, &std_vector),
            };
            let hits = graph.search_chunks_semantic(standard, vector, 5).unwrap();
            assert!(hits.iter().any(|hit| hit.0 == chunk && hit.3.abs() < 1e-6));
            if matches!(
                race,
                RechunkRace::HqReset
                    | RechunkRace::HqClaimWithoutProvider
                    | RechunkRace::HqFillWithQuarantinedProvider
            ) {
                let hits = graph
                    .storage
                    .search_chunks_semantic_hq(&replacement_hq, &hq_vector, 5)
                    .unwrap();
                assert!(hits.iter().any(|hit| hit.0 == chunk && hit.3.abs() < 1e-6));
            }
        }
    }

    #[tokio::test]
    async fn rechunk_can_replace_both_verified_lanes_without_graph_wide_standard_coverage() {
        let (graph, _tmp) = make_graph();
        add_fixture_chunks(&graph, 0..1);
        let node = ObjectBuilder::location("Current harbor".into())
            .add_to_graph(&graph)
            .unwrap();
        let (old, current) = previous_projection(&graph, node, "Original reef");
        let queue = make_embed_queue();
        let hq = make_embed_queue_with_dimensions(HIGH_QUALITY_EMBEDDING_DIMENSIONS);
        graph
            .upsert_chunk_embedding(
                queue.embedding_space().unwrap(),
                old,
                &vec![1.0; EMBEDDING_DIMENSIONS],
            )
            .unwrap();
        graph
            .storage
            .upsert_chunk_embedding_hq(
                hq.embedding_space().unwrap(),
                old,
                &vec![1.0; HIGH_QUALITY_EMBEDDING_DIMENSIONS],
            )
            .unwrap();
        graph.storage.upsert_node(current).unwrap();
        assert_eq!(
            rechunk_and_embed(&graph, &queue, Some(&hq), node)
                .await
                .unwrap(),
            1
        );
        assert!(graph.search_chunks_fts("reef", 5).unwrap().is_empty());
        let replacement = graph.get_text_chunks(node).unwrap().pop().unwrap();
        assert_ne!(replacement.id, old);
        assert!(replacement.content.contains("Current harbor"));
        let stats = graph.get_stats().unwrap();
        assert_eq!(
            (
                stats.chunk_count,
                stats.embedded_count,
                stats.embedded_hq_count
            ),
            (2, 1, 1)
        );
    }

    #[derive(Debug, Clone, Copy)]
    enum StandardChange {
        PartialReset,
        FullyRestoredReset,
        NewUnindexedChunk,
    }

    #[tokio::test]
    async fn hq_sweep_rechecks_standard_generation_and_graph_wide_coverage_at_commit() {
        for change in [
            StandardChange::PartialReset,
            StandardChange::FullyRestoredReset,
            StandardChange::NewUnindexedChunk,
        ] {
            let (graph, tmp) = make_graph();
            let other = KnowledgeGraph::new(tmp.path()).unwrap();
            let ids = add_fixture_chunks(&graph, 0..2);
            let standard = crate::EmbeddingSpace::fixture("standard", EMBEDDING_DIMENSIONS);
            let vector = vec![1.0; EMBEDDING_DIMENSIONS];
            for &id in &ids {
                graph
                    .upsert_chunk_embedding(&standard, id, &vector)
                    .unwrap();
            }
            let started = Arc::new(Semaphore::new(0));
            let release = Arc::new(Semaphore::new(0));
            let queue = InferenceQueueBuilder::new()
                .with_provider(BuiltProvider {
                    name: "paused-hq".into(),
                    capability: Capability::Embedding,
                    provider: ProviderSlot::Embedding(Arc::new(LateEmbeddingProvider {
                        dimensions: HIGH_QUALITY_EMBEDDING_DIMENSIONS,
                        started: started.clone(),
                        release: release.clone(),
                        cancellation: None,
                    })),
                    weight: 100,
                })
                .build();
            let hq = queue.embedding_space().unwrap();
            let hq_vector = vec![1.0; HIGH_QUALITY_EMBEDDING_DIMENSIONS];
            // Only the second chunk is a candidate; the existing HQ vector
            // must survive even when standard is reset underneath it.
            graph
                .storage
                .upsert_chunk_embedding_hq(hq, ids[0], &hq_vector)
                .unwrap();
            let change_standard = async {
                tokio::time::timeout(std::time::Duration::from_secs(2), started.acquire())
                    .await
                    .unwrap()
                    .unwrap()
                    .forget();
                match change {
                    StandardChange::PartialReset | StandardChange::FullyRestoredReset => {
                        other
                            .reset_embedding_space(EmbeddingTarget::Standard, &standard)
                            .unwrap();
                        other
                            .upsert_chunk_embedding(&standard, ids[1], &vector)
                            .unwrap();
                        if matches!(change, StandardChange::FullyRestoredReset) {
                            other
                                .upsert_chunk_embedding(&standard, ids[0], &vector)
                                .unwrap();
                        }
                    }
                    StandardChange::NewUnindexedChunk => {
                        add_fixture_chunks(&other, 2..3);
                    }
                }
                release.add_permits(1);
            };
            let (outcome, ()) = tokio::join!(
                embed_all_chunks(&graph, &queue, EmbeddingTarget::HighQuality),
                change_standard
            );
            let outcome = outcome.unwrap();
            assert_eq!(
                (outcome.stored, outcome.skipped, outcome.total),
                (0, 1, 1),
                "{change:?}"
            );
            if matches!(change, StandardChange::PartialReset) {
                // HQ survives, but cannot stand in for a missing standard row.
                assert!(
                    other
                        .storage
                        .search_chunks_semantic_hq(hq, &hq_vector, 5)
                        .unwrap()
                        .is_empty()
                );
                other
                    .upsert_chunk_embedding(&standard, ids[0], &vector)
                    .unwrap();
            }
            let hits = other
                .storage
                .search_chunks_semantic_hq(hq, &hq_vector, 5)
                .unwrap();
            assert_eq!(hits.iter().map(|hit| hit.0).collect::<Vec<_>>(), [ids[0]]);
            // A per-chunk write deliberately does not depend on a pre-inference
            // snapshot or on full graph coverage; its own standard row exists.
            other
                .storage
                .upsert_chunk_embedding_hq(hq, ids[1], &hq_vector)
                .unwrap();
        }
    }

    #[tokio::test]
    async fn direct_hq_sweep_requires_standard_embeddings_for_every_chunk() {
        let (graph, _tmp) = make_graph();
        let hq_queue = make_embed_queue_with_dimensions(HIGH_QUALITY_EMBEDDING_DIMENSIONS);
        let object_id = ObjectBuilder::character("Unembedded character".to_string())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .add_text_chunk(
                object_id,
                "Standard must be written first".to_string(),
                ChunkType::Description,
            )
            .unwrap();

        let error = embed_all_chunks(&graph, &hq_queue, EmbeddingTarget::HighQuality)
            .await
            .unwrap_err();

        assert!(
            error
                .to_string()
                .contains("complete standard embedding lane")
        );
        let stats = graph.get_stats().unwrap();
        assert_eq!(stats.embedded_count, 0);
        assert_eq!(stats.embedded_hq_count, 0);
    }
}
