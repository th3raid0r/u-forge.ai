use std::{collections::HashSet, sync::Arc};

use parking_lot::{Mutex, RwLock};
use u_forge_core::{
    AppConfig, EmbeddingOutcome, EmbeddingPlan, EmbeddingProgress, KnowledgeGraph,
    lemonade::{
        EmbeddedLemonade, LemonadeConnection, LemonadeServerCatalog, chat_selection::ChatProfile,
    },
    queue::{CancellationToken, InferenceQueue},
    types::ObjectId,
};
use u_forge_graph_view::GraphSnapshot;

/// Non-render application state owned by [`super::AppView`].
///
/// All fields here are free of GPUI types — no `Entity`, no `Context`, no
/// `Subscription`. That boundary makes this struct testable in isolation and
/// keeps non-render state testable without pulling in the GPUI render layer.
pub(crate) struct AppState {
    pub(crate) graph: Arc<KnowledgeGraph>,
    pub(crate) snapshot: Arc<RwLock<GraphSnapshot>>,
    pub(crate) data_file: std::path::PathBuf,
    pub(crate) schema_dir: std::path::PathBuf,
    pub(crate) app_config: Arc<AppConfig>,
    pub(crate) tokio_rt: Arc<tokio::runtime::Runtime>,
    /// Standard embedding + reranking queue (None until Lemonade is discovered).
    pub(crate) inference_queue: Option<InferenceQueue>,
    /// High-quality embedding queue (None when HQ embedding is disabled or unavailable).
    pub(crate) hq_queue: Option<InferenceQueue>,
    /// Activation evidence for the current ordinary retrieval opt-in only.
    pub(crate) retrieval_status: Option<String>,
    /// Owned private Lemonade process; absent for explicit external servers.
    pub(crate) embedded_lemonade: Option<Arc<EmbeddedLemonade>>,
    /// Shared runtime connection used by inference and the reopenable setup flow.
    pub(crate) lemonade_connection: Option<Arc<LemonadeConnection>>,
    /// Last live catalog snapshot used to explain setup/readiness state.
    pub(crate) lemonade_catalog: Option<LemonadeServerCatalog>,
    /// Manual launch profile at catalog publication. For revocation only,
    /// never for selecting a new route or validating a Settings draft.
    pub(super) catalog_chat_profile: Option<ChatProfile>,
    /// App-level management bus. Setup can close/reopen without interrupting
    /// backend/model SSE streams owned by the root lifecycle.
    pub(crate) management_events:
        tokio::sync::broadcast::Sender<u_forge_core::lemonade::ManagementProgressEvent>,
    /// Serializes catalog mutations so automatic baseline pulls and guided
    /// setup cannot start duplicate server jobs from stale snapshots.
    pub(crate) management_lock: Arc<tokio::sync::Mutex<()>>,
    /// True when at least one non-default schema is present in the graph DB.
    pub(crate) schema_loaded: bool,
    /// Status message displayed in the status bar during/after data operations.
    pub(crate) data_status: Option<String>,
    /// Embedding progress/completion message shown in the status bar.
    pub(crate) embedding_status: Option<String>,
    /// Backend/model provisioning progress shown independently of setup UI.
    pub(crate) management_status: Option<String>,
    /// Single authority for which embedding plan may update UI progress.
    pub(crate) embedding_plan: EmbeddingPlanAuthority,
    /// A failed full refresh left the snapshot unsafe to patch from deltas.
    pub(crate) snapshot_needs_rebuild: bool,
    /// Number of broadcast receive points that observed dropped graph events.
    pub(crate) graph_event_lag_events: u64,
    /// Total graph events skipped by the bounded broadcast channel.
    pub(crate) graph_event_lagged_messages: u64,
    /// Successful correctness-preserving full refreshes after lag.
    pub(crate) graph_lag_recoveries: u64,
}

/// Optional semantic priority hints from successful inline projection.
/// SQLite tickets, never this list, own lexical recovery. A plan acknowledges
/// only its own successful vector writes, never a later save of the same node.
#[derive(Debug, Clone)]
struct RechunkWork(Arc<Mutex<HashSet<ObjectId>>>);

impl RechunkWork {
    fn ids(&self) -> Vec<ObjectId> {
        let mut ids: Vec<_> = self.0.lock().iter().copied().collect();
        ids.sort_unstable_by_key(|id| id.0);
        ids
    }

    fn acknowledge(&self, id: ObjectId) {
        self.0.lock().remove(&id);
    }
}

#[derive(Debug)]
struct ActiveEmbeddingPlan {
    repair: bool,
    cancellation: CancellationToken,
    rechunks: RechunkWork,
}

#[derive(Debug)]
pub(crate) struct StartedEmbeddingPlan {
    pub(crate) generation: u64,
    pub(crate) superseded: bool,
    cancellation: CancellationToken,
    rechunks: RechunkWork,
}

/// Counts alone cannot distinguish a full, stale index from a ready one.
pub(super) fn needs_rebuild(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    hq_queue: Option<&InferenceQueue>,
) -> anyhow::Result<bool> {
    use u_forge_core::EmbeddingTarget::{HighQuality, Standard};
    for (target, space) in [
        (Standard, queue.embedding_space()),
        (
            HighQuality,
            hq_queue.and_then(InferenceQueue::embedding_space),
        ),
    ] {
        if let Some(space) = space
            && graph.needs_embedding_rebuild(target, space)?
        {
            return Ok(graph.get_stats()?.chunk_count != 0);
        }
    }
    Ok(false)
}

impl StartedEmbeddingPlan {
    pub(crate) fn rechunk_count(&self) -> usize {
        self.rechunks.0.lock().len()
    }

    pub(crate) async fn execute(
        self,
        graph: &KnowledgeGraph,
        queue: &InferenceQueue,
        hq_queue: Option<&InferenceQueue>,
        sweep: bool,
        on_progress: impl Fn(EmbeddingProgress) + Send,
    ) -> EmbeddingOutcome {
        let ids = self
            .rechunks
            .ids()
            .into_iter()
            .filter(|id| {
                if matches!(graph.get_object(*id), Ok(None)) {
                    self.rechunks.acknowledge(*id);
                    return false;
                }
                true
            })
            .collect::<Vec<_>>();
        // A stale lane rejects rechunks of protected rows until replacement.
        let replace_first =
            sweep && !ids.is_empty() && needs_rebuild(graph, queue, hq_queue).unwrap_or(false);
        let backfill = async {
            if !sweep || self.cancellation.is_cancelled() {
                return EmbeddingOutcome::default();
            }
            EmbeddingPlan::embed_all()
                .execute_with_cancellation(
                    graph,
                    queue,
                    hq_queue,
                    self.cancellation.clone(),
                    |_| {},
                )
                .await
        };
        let rechunk = async {
            if ids.is_empty() || self.cancellation.is_cancelled() {
                return EmbeddingOutcome::default();
            }
            let rechunks = self.rechunks;
            EmbeddingPlan::rechunk(ids)
                .execute_with_cancellation(
                    graph,
                    queue,
                    hq_queue,
                    self.cancellation.clone(),
                    move |progress| {
                        if let EmbeddingProgress::Rechunking {
                            committed: Some(id),
                            ..
                        } = progress
                        {
                            rechunks.acknowledge(id);
                        }
                        on_progress(progress);
                    },
                )
                .await
        };
        let (first, second) = if replace_first {
            (backfill.await, rechunk.await)
        } else {
            (rechunk.await, backfill.await)
        };
        EmbeddingOutcome {
            stored: first.stored + second.stored,
            skipped: first.skipped + second.skipped,
            hq_stored: first.hq_stored + second.hq_stored,
            deferred: first.deferred || second.deferred,
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct EmbeddingPlanAuthority {
    generation: u64,
    active: Option<ActiveEmbeddingPlan>,
    waiting_rechunks: HashSet<ObjectId>,
}

impl EmbeddingPlanAuthority {
    pub(crate) fn enqueue_rechunks(&mut self, ids: Vec<ObjectId>) {
        self.waiting_rechunks.extend(ids);
    }

    pub(crate) fn has_waiting_rechunks(&self) -> bool {
        !self.waiting_rechunks.is_empty()
    }

    pub(crate) fn drain(&self) {
        if let Some(active) = &self.active {
            if active.repair {
                // Unlike compatible backfill, a repair would change the binding.
                // Fence even its final admitted batch at durable profile Save.
                active.cancellation.supersede();
            } else {
                active.cancellation.drain_bulk();
            }
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn start_repair(&mut self) -> (u64, CancellationToken) {
        let started = self.start_plan(true);
        (started.generation, started.cancellation)
    }

    #[cfg(test)]
    pub(crate) fn start(&mut self) -> StartedEmbeddingPlan {
        self.start_plan(false)
    }

    pub(super) fn start_plan(&mut self, repair: bool) -> StartedEmbeddingPlan {
        let superseded = self.supersede();
        self.generation = self.generation.wrapping_add(1);
        let cancellation = CancellationToken::new();
        let rechunks = RechunkWork(Arc::new(Mutex::new(std::mem::take(
            &mut self.waiting_rechunks,
        ))));
        self.active = Some(ActiveEmbeddingPlan {
            repair,
            cancellation: cancellation.clone(),
            rechunks: rechunks.clone(),
        });
        StartedEmbeddingPlan {
            generation: self.generation,
            superseded,
            cancellation,
            rechunks,
        }
    }

    fn supersede(&mut self) -> bool {
        let Some(previous) = self.active.take() else {
            return false;
        };
        previous.cancellation.supersede();
        // An acknowledgment racing this transfer can at worst cause an extra
        // rechunk; it cannot clear the successor's newly saved IDs.
        self.waiting_rechunks
            .extend(previous.rechunks.0.lock().drain());
        true
    }

    pub(crate) fn is_current(&self, generation: u64) -> bool {
        self.is_active() && self.generation == generation
    }

    pub(crate) fn finish(&mut self, generation: u64) -> bool {
        if !self.is_current(generation) {
            return false;
        }
        let finished = self.active.take().expect("current embedding plan");
        self.waiting_rechunks
            .extend(finished.rechunks.0.lock().drain());
        true
    }

    pub(crate) fn cancel(&mut self) {
        if let Some(active) = self.active.take() {
            active.cancellation.cancel();
        }
        self.waiting_rechunks.clear();
    }
}

impl AppState {
    pub(crate) fn apply_inference_config(&mut self, config: Arc<AppConfig>) {
        // Order the old token against SQLite publication before the new policy
        // takes effect. Save events during activation must not use old queues.
        self.invalidate_embedding_queues();
        self.app_config = config;
    }

    pub(crate) fn replace_embedding_queues(
        &mut self,
        standard: InferenceQueue,
        hq: Option<InferenceQueue>,
    ) {
        self.invalidate_embedding_queues();
        self.inference_queue = Some(standard);
        self.hq_queue = hq;
    }

    fn invalidate_embedding_queues(&mut self) {
        self.fence_embedding_plan();
        self.inference_queue = None;
        self.hq_queue = None;
        self.retrieval_status = None;
    }

    fn fence_embedding_plan(&mut self) {
        if self.embedding_plan.supersede() {
            self.embedding_status = None;
        }
    }

    pub(crate) fn new(
        graph: Arc<KnowledgeGraph>,
        snapshot: Arc<RwLock<GraphSnapshot>>,
        data_file: std::path::PathBuf,
        schema_dir: std::path::PathBuf,
        app_config: Arc<AppConfig>,
        tokio_rt: Arc<tokio::runtime::Runtime>,
    ) -> Self {
        let schema_loaded = graph
            .get_schema_manager()
            .list_schemas()
            .map(|names| names.iter().any(|n| n != "default"))
            .unwrap_or(false);
        let (management_events, _) = tokio::sync::broadcast::channel(128);
        Self {
            graph,
            snapshot,
            data_file,
            schema_dir,
            app_config,
            tokio_rt,
            schema_loaded,
            inference_queue: None,
            hq_queue: None,
            retrieval_status: None,
            embedded_lemonade: None,
            lemonade_connection: None,
            lemonade_catalog: None,
            catalog_chat_profile: None,
            management_events,
            management_lock: Arc::new(tokio::sync::Mutex::new(())),
            data_status: None,
            embedding_status: None,
            management_status: None,
            embedding_plan: EmbeddingPlanAuthority::default(),
            snapshot_needs_rebuild: false,
            graph_event_lag_events: 0,
            graph_event_lagged_messages: 0,
            graph_lag_recoveries: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Semaphore;
    use u_forge_core::{
        EMBEDDING_DIMENSIONS, EmbeddingModelInfo, EmbeddingProvider, EmbeddingProviderType,
        EmbeddingSpace, ObjectBuilder,
        lemonade::provider_factory::{BuiltProvider, Capability, ProviderSlot},
        queue::InferenceQueueBuilder,
    };

    struct PausedEmbedding {
        space: EmbeddingSpace,
        pause_once: Mutex<Option<(Arc<Semaphore>, Arc<Semaphore>)>>,
    }

    #[async_trait::async_trait]
    impl EmbeddingProvider for PausedEmbedding {
        async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
            let pause = {
                let mut gate = self.pause_once.lock();
                // A closed provider rejects even a replacement that correctly
                // avoids the retired "Newbeacon" input, including retries.
                anyhow::ensure!(
                    !gate
                        .as_ref()
                        .is_some_and(|(_, release)| release.is_closed()),
                    "fixture provider unavailable"
                );
                if text.contains("Newbeacon") {
                    gate.take()
                } else {
                    None
                }
            };
            if let Some((started, release)) = pause {
                started.add_permits(1);
                release.acquire().await?.forget();
            }
            let value = if text.contains("Newharborlight") {
                -1.0
            } else {
                1.0
            };
            Ok(vec![value; EMBEDDING_DIMENSIONS])
        }

        async fn embed_batch(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
            let mut results = Vec::new();
            for text in texts {
                results.push(self.embed(&text).await?);
            }
            Ok(results)
        }

        fn dimensions(&self) -> anyhow::Result<usize> {
            Ok(EMBEDDING_DIMENSIONS)
        }

        fn max_tokens(&self) -> anyhow::Result<usize> {
            Ok(2048)
        }

        fn provider_type(&self) -> EmbeddingProviderType {
            EmbeddingProviderType::Lemonade
        }

        fn model_info(&self) -> Option<EmbeddingModelInfo> {
            None
        }

        fn embedding_space(&self) -> Option<EmbeddingSpace> {
            Some(self.space.clone())
        }
    }

    fn fixture_queue(pause: Option<(Arc<Semaphore>, Arc<Semaphore>)>) -> InferenceQueue {
        queue_for_space(
            EmbeddingSpace {
                model: "desktop plan fixture".into(),
                checkpoint_revision: "fixture:v1".into(),
                preprocessing: "literal:v1".into(),
                output_transform: "f32:v1".into(),
                implementation: "constant:v1".into(),
                dimensions: EMBEDDING_DIMENSIONS,
            },
            pause,
        )
    }

    fn queue_for_space(
        space: EmbeddingSpace,
        pause: Option<(Arc<Semaphore>, Arc<Semaphore>)>,
    ) -> InferenceQueue {
        InferenceQueueBuilder::new()
            .with_provider(BuiltProvider {
                name: "desktop plan fixture".into(),
                capability: Capability::Embedding,
                provider: ProviderSlot::Embedding(Arc::new(PausedEmbedding {
                    space,
                    pause_once: Mutex::new(pause),
                })),
                weight: 100,
            })
            .build()
    }

    fn save_name(graph: &KnowledgeGraph, id: ObjectId, name: &str) {
        let mut node = graph.get_object(id).unwrap().unwrap();
        node.name = name.into();
        graph.update_object(node).unwrap();
    }

    fn gemma_spaces() -> (EmbeddingSpace, EmbeddingSpace) {
        let legacy = EmbeddingSpace {
            model: "ggml-org/embeddinggemma-300M-GGUF".into(),
            checkpoint_revision: format!("gguf:sha256:{}", "a".repeat(64)),
            preprocessing:
                "lemond:openai-embedding-forward:v1;llamacpp:gguf-tokenizer-and-profile:v1".into(),
            output_transform:
                "llamacpp:gguf-pooling-and-profile;lemond:openai-embedding-forward:v1:float".into(),
            implementation: format!("owned-linux-llamacpp-cpu:v2:sha256:{}", "b".repeat(64)),
            dimensions: 768,
        };
        let standard = EmbeddingSpace {
            model: "google/embeddinggemma-300m".into(),
            checkpoint_revision: "lemonade:embed-gemma:300m+ggml-org:Q8_0:v1".into(),
            preprocessing: "embeddinggemma:literal:2048:v1".into(),
            output_transform: "embeddinggemma:default-pooling:cosine:v1".into(),
            implementation: "lemonade:openai-embeddings:standard:v1".into(),
            dimensions: 768,
        };
        (legacy, standard)
    }

    #[tokio::test]
    async fn explicit_repair_rejects_late_edit_and_profile_save_then_retries() -> anyhow::Result<()>
    {
        use u_forge_core::{ChunkType, EmbeddingTarget::Standard, ingest::EmbeddingRepair};
        for save_profile in [false, true] {
            let tmp = tempfile::tempdir()?;
            let graph = Arc::new(KnowledgeGraph::new(tmp.path())?);
            let other = KnowledgeGraph::new(tmp.path())?;
            let id = ObjectBuilder::location("Newbeacon".into()).add_to_graph(&graph)?;
            let original = fixture_queue(None);
            let old = original.embedding_space().unwrap();
            let initial = EmbeddingPlan::rechunk(vec![id])
                .execute(&graph, &original, None, |_| {})
                .await;
            assert_eq!(initial.stored, 1);
            let note =
                graph.add_text_chunk(id, "Independent prose".into(), ChunkType::UserNote)?[0];
            let mut changed = old.clone();
            changed.checkpoint_revision.push_str("-replacement");
            let started = Arc::new(Semaphore::new(0));
            let release = Arc::new(Semaphore::new(0));
            let queue = queue_for_space(changed.clone(), Some((started.clone(), release.clone())));
            let request = || EmbeddingRepair::prepare(graph.clone(), &queue, None, Standard);

            // Preflight and a declined manual refresh are read-only. A sweep,
            // unlike preflight, is authorized to replace the old index.
            assert!(needs_rebuild(&graph, &queue, None)?);
            drop(request()?);
            assert_eq!(queue.stats().counters.submitted, 0);
            other.check_embedding_space(Standard, old)?;

            let mut authority = EmbeddingPlanAuthority::default();
            let (generation, token) = authority.start_repair();
            let race = async {
                tokio::time::timeout(std::time::Duration::from_secs(5), started.acquire())
                    .await??
                    .forget();
                assert_eq!(other.search_chunks_fts("Independent", 1)?[0].0, note);
                other.check_embedding_space(Standard, old)?;
                if save_profile {
                    authority.drain();
                } else {
                    save_name(&other, id, "Newharborlight");
                    other.refresh_search_after_save()?;
                }
                release.add_permits(1);
                anyhow::Ok(())
            };
            let (result, action) = tokio::join!(request()?.execute(token), race);
            action?;
            assert!(result.is_err());
            assert!(authority.finish(generation));
            graph.check_embedding_space(Standard, old)?;
            assert!(graph.check_embedding_space(Standard, &changed).is_err());
            assert_eq!(graph.get_stats()?.embedded_count, usize::from(save_profile));
            let current = if save_profile {
                "Newbeacon"
            } else {
                "Newharborlight"
            };
            assert_eq!(graph.get_object(id)?.unwrap().name, current);
            assert_eq!(graph.search_chunks_fts(current, 1)?.len(), 1);
            assert_eq!(
                request()?.execute(CancellationToken::new()).await?.stored,
                2
            );
            other.check_embedding_space(Standard, &changed)?;
            assert_eq!(other.search_chunks_fts("Independent", 1)?[0].0, note);
            assert_eq!(other.get_object(id)?.unwrap().name, current);
            assert_eq!(other.get_stats()?.embedded_count, 2);
        }
        Ok(())
    }

    #[tokio::test]
    async fn failed_legacy_sweep_retains_saved_ids_but_drops_deleted_nodes() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let graph = KnowledgeGraph::new(tmp.path())?;
        let id = ObjectBuilder::location("Newbeacon".into()).add_to_graph(&graph)?;
        let deleted = ObjectBuilder::location("Gone".into()).add_to_graph(&graph)?;
        let (legacy, standard) = gemma_spaces();
        let initial = EmbeddingPlan::rechunk(vec![id])
            .execute(&graph, &queue_for_space(legacy, None), None, |_| {})
            .await;
        assert_eq!(initial.stored, 1);
        save_name(&graph, id, "Newharborlight");
        graph.delete_object(deleted)?;
        assert_eq!(graph.refresh_search_after_save()?, Some(vec![id]));

        // Fail the replacement batch at the provider, before publication.
        let closed = Arc::new(Semaphore::new(0));
        closed.close();
        let queue = queue_for_space(
            standard.clone(),
            Some((Arc::new(Semaphore::new(0)), closed)),
        );
        let mut authority = EmbeddingPlanAuthority::default();
        authority.enqueue_rechunks(vec![id, deleted]);
        let plan = authority.start();
        let generation = plan.generation;
        let outcome = plan.execute(&graph, &queue, None, true, |_| {}).await;
        assert_eq!(outcome.stored, 0);
        assert!(outcome.deferred);
        assert!(authority.finish(generation));
        assert_eq!(authority.waiting_rechunks, HashSet::from([id]));
        assert!(graph.needs_standard_rebuild(&standard)?);
        assert!(graph.search_chunks_fts("newbeacon", 1)?.is_empty());
        assert_eq!(graph.search_chunks_fts("newharborlight", 1)?.len(), 1);
        Ok(())
    }

    #[tokio::test]
    async fn saving_during_legacy_rebuild_projects_the_edit_in_the_successor() -> anyhow::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let graph = KnowledgeGraph::new(tmp.path())?;
        let id = ObjectBuilder::location("Port".into())
            .with_description("Newbeacon".into())
            .add_to_graph(&graph)?;
        let neighbor = ObjectBuilder::location("Island".into()).add_to_graph(&graph)?;
        let (legacy, standard) = gemma_spaces();
        let initial = EmbeddingPlan::rechunk(vec![id, neighbor])
            .execute(&graph, &queue_for_space(legacy, None), None, |_| {})
            .await;
        assert_eq!(initial.stored, 2);
        let stale = graph.search_chunks_fts("newbeacon", 1)?[0].0;
        assert!(graph.needs_standard_rebuild(&standard)?);

        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let queue = queue_for_space(standard.clone(), Some((started.clone(), release.clone())));
        let mut authority = EmbeddingPlanAuthority::default();
        let startup = authority.start();
        let old_generation = startup.generation;
        let save = async {
            tokio::time::timeout(std::time::Duration::from_secs(5), started.acquire())
                .await??
                .forget();
            let mut edit = graph.begin_patch(id)?;
            edit.node = edit.node.with_description("Newharborlight".into());
            let receipt = graph.commit_edit(&edit, &CancellationToken::new())?;
            let projected = graph.refresh_search_after_save()?.unwrap();
            assert_eq!(receipt.affected_ids, projected.iter().copied().collect());
            authority.enqueue_rechunks(projected);
            let successor = authority.start();
            let generation = successor.generation;
            assert!(successor.superseded);
            assert_eq!(successor.rechunks.ids(), [id]);
            assert!(graph.search_chunks_fts("newbeacon", 1)?.is_empty());
            let lexical = graph.search_chunks_fts("newharborlight", 1)?[0].0;
            assert_ne!(lexical, stale);
            release.add_permits(1);
            let result = successor.execute(&graph, &queue, None, true, |_| {}).await;
            // The successor embeds the two current chunks once, never the stale one.
            assert_eq!((result.stored, result.skipped), (2, 0));
            assert_eq!(graph.search_chunks_fts("newharborlight", 1)?[0].0, lexical);
            assert!(authority.finish(generation));
            anyhow::Ok(())
        };
        let (old, saved) = tokio::join!(startup.execute(&graph, &queue, None, true, |_| {}), save);
        saved?;
        assert_eq!(old.stored, 0);
        assert!(!authority.finish(old_generation));
        assert!(!authority.has_waiting_rechunks());
        assert!(graph.search_chunks_fts("newbeacon", 1)?.is_empty());
        let current = graph.search_chunks_fts("newharborlight", 1)?[0].0;
        assert_ne!(current, stale);
        let hits = graph.search_chunks_semantic(&standard, &vec![-1.0; EMBEDDING_DIMENSIONS], 5)?;
        assert_eq!((hits[0].0, hits[0].1), (current, id));
        assert!(hits.iter().any(|hit| hit.1 == neighbor));
        assert!(hits.iter().all(|hit| hit.0 != stale));
        Ok(())
    }

    #[tokio::test]
    async fn live_drain_retains_compatible_vectors_and_projects_edits_once() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let graph = KnowledgeGraph::new(tmp.path())?;
        let stable = ObjectBuilder::location("Stable".into()).add_to_graph(&graph)?;
        let edited = ObjectBuilder::location("Oldbeacon".into()).add_to_graph(&graph)?;
        let successor = fixture_queue(None);
        let initial = EmbeddingPlan::rechunk(vec![stable, edited])
            .execute(&graph, &successor, None, |_| {})
            .await;
        assert_eq!(initial.stored, 2);
        let retained = graph.get_text_chunks(stable)?[0].id;
        for n in 0..33 {
            graph.add_text_chunk(
                stable,
                format!("Newbeacon {n}"),
                u_forge_core::ChunkType::UserNote,
            )?;
        }
        let mut authority = EmbeddingPlanAuthority::default();
        let old = authority.start();
        let generation = old.generation;
        let token = old.cancellation.clone();
        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let paused = fixture_queue(Some((started.clone(), release.clone())));
        let switch = async {
            tokio::time::timeout(std::time::Duration::from_secs(2), started.acquire())
                .await
                .unwrap()
                .unwrap()
                .forget();
            authority.drain();
            save_name(&graph, edited, "Newharborlight");
            authority.enqueue_rechunks(vec![edited, edited]);
            assert!(authority.is_active());
            assert!(!token.is_cancelled());
            release.add_permits(1);
        };
        let (outcome, ()) = tokio::join!(old.execute(&graph, &paused, None, true, |_| {}), switch);
        assert_eq!(paused.stats().counters.submitted, 1);
        assert_eq!(outcome.stored, 0); // no partial lane publication
        assert!(authority.finish(generation));
        assert_eq!(graph.get_stats()?.embedded_count, 2);
        let next = authority.start();
        assert_eq!(next.rechunks.ids(), [edited]);
        let generation = next.generation;
        let result = next.execute(&graph, &successor, None, true, |_| {}).await;
        assert_eq!(result.stored, 34);
        assert!(authority.finish(generation));
        assert!(!authority.has_waiting_rechunks());
        assert!(
            graph
                .get_text_chunks(stable)?
                .iter()
                .any(|chunk| chunk.id == retained)
        );
        assert_eq!(graph.search_chunks_fts("Newharborlight", 5)?.len(), 1);
        assert_eq!(graph.get_stats()?.embedded_count, 35);
        Ok(())
    }

    #[tokio::test]
    async fn saving_a_different_node_carries_forward_only_uncommitted_rechunks() {
        let tmp = tempfile::tempdir().unwrap();
        let graph = KnowledgeGraph::new(tmp.path()).unwrap();
        let queue = fixture_queue(None);
        let mut ids = ["Firstold", "Secondold", "Thirdold"].map(|name| {
            ObjectBuilder::location(name.into())
                .add_to_graph(&graph)
                .unwrap()
        });
        ids.sort_unstable_by_key(|id| id.0);
        let [first, interrupted, later] = ids;
        let initial = EmbeddingPlan::rechunk(ids.to_vec())
            .execute(&graph, &queue, None, |_| {})
            .await;
        assert_eq!(initial.stored, 3);
        let old_interrupted = graph.get_text_chunks(interrupted).unwrap()[0].clone();
        save_name(&graph, first, "Newharbor");
        save_name(&graph, interrupted, "Newbeacon");

        let mut authority = EmbeddingPlanAuthority::default();
        authority.enqueue_rechunks(vec![first, interrupted]);
        let old_plan = authority.start();
        let old_generation = old_plan.generation;
        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let paused_queue = fixture_queue(Some((started.clone(), release.clone())));
        let next_plan = async {
            tokio::time::timeout(std::time::Duration::from_secs(2), started.acquire())
                .await
                .unwrap()
                .unwrap()
                .forget();
            let committed = graph.search_chunks_fts("newharbor", 5).unwrap()[0].0;
            assert_eq!(
                graph.get_text_chunks(interrupted).unwrap()[0].id,
                old_interrupted.id
            );
            assert!(
                !EmbeddingPlan::embed_all()
                    .has_pending_work(&graph, true, false)
                    .unwrap()
            );
            save_name(&graph, later, "Newcitadel");
            authority.enqueue_rechunks(vec![later]);
            let successor = authority.start();
            let generation = successor.generation;
            assert!(successor.superseded);
            assert_eq!(successor.rechunks.ids(), [interrupted, later]);
            release.add_permits(1);
            let result = successor.execute(&graph, &queue, None, false, |_| {}).await;
            assert_eq!((result.stored, result.skipped), (2, 0));
            assert!(authority.finish(generation));
            assert_eq!(graph.get_text_chunks(first).unwrap()[0].id, committed);
        };
        let (old, ()) = tokio::join!(
            old_plan.execute(&graph, &paused_queue, None, false, |_| {}),
            next_plan
        );
        assert_eq!(old.stored, 1);
        assert!(!authority.finish(old_generation));
        assert!(!authority.has_waiting_rechunks());
        for (id, term) in [(interrupted, "newbeacon"), (later, "newcitadel")] {
            let chunk = graph.search_chunks_fts(term, 5).unwrap()[0].0;
            let hits = graph
                .search_chunks_semantic(
                    queue.embedding_space().unwrap(),
                    &vec![1.0; EMBEDDING_DIMENSIONS],
                    5,
                )
                .unwrap();
            assert!(hits.iter().any(|hit| (hit.0, hit.1) == (chunk, id)));
        }
        assert!(
            graph
                .search_chunks_fts(
                    old_interrupted.content.split_whitespace().nth(1).unwrap(),
                    5
                )
                .unwrap()
                .is_empty()
        );
    }

    #[gpui::test]
    fn live_setup_retains_in_flight_standard_rechunk_until_queue_handoff(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::{
            AppView, UiTheme, setup_panel::SetupRequested, startup::StartupTimeline,
            startup_tests::FakeLemonade,
        };
        use gpui::AppContext;
        use std::time::Duration;
        use u_forge_core::{ChatDevice, LlamaCppDevice};

        cx.update(UiTheme::init);
        let tmp = tempfile::tempdir().unwrap();
        let server = FakeLemonade::configured();
        let baseline = AppConfig::load(&tmp.path().join("config.toml")).unwrap();
        let mut config = baseline.clone();
        config.storage.db_path = tmp.path().join("db");
        config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Cpu;
        baseline.persist_settings(&config).unwrap();
        let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
        let id = ObjectBuilder::location("Oldbeacon".into())
            .add_to_graph(&graph)
            .unwrap();
        let rt = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap(),
        );
        let view = cx.new(|cx| {
            AppView::new_profiled(
                u_forge_graph_view::build_snapshot(&graph).unwrap(),
                graph.clone(),
                graph.get_schema_manager(),
                config.data.import_file.clone(),
                config.data.schema_dir.clone(),
                Arc::new(config),
                rt.clone(),
                StartupTimeline::default(),
                Some(server.management_connection()),
                cx,
            )
        });
        cx.run_until_parked();

        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let queue = rt.block_on(async {
            let queue = fixture_queue(Some((started.clone(), release.clone())));
            let initial = EmbeddingPlan::rechunk(vec![id])
                .execute(&graph, &queue, None, |_| {})
                .await;
            assert_eq!(initial.stored, 1);
            queue
        });
        save_name(&graph, id, "Newbeacon");
        let old = view.update(cx, |view, _| {
            view.state.schema_loaded = true;
            view.state.replace_embedding_queues(queue.clone(), None);
            view.state.embedding_plan.enqueue_rechunks(vec![id]);
            view.state.embedding_plan.start()
        });
        let old_generation = old.generation;
        let old_token = old.cancellation.clone();
        let worker_graph = graph.clone();
        let worker_queue = queue.clone();
        let worker = rt.spawn(async move {
            old.execute(&worker_graph, &worker_queue, None, false, |_| {})
                .await
        });
        rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), started.acquire())
                .await
                .unwrap()
                .unwrap()
                .forget();
        });

        view.update(cx, |view, cx| {
            view.do_provision_lemonade(
                SetupRequested {
                    chat_model: crate::setup_panel::SetupChatTarget {
                        id: "Gemma-4-E4B-it-GGUF".into(),
                        artifacts: Default::default(),
                        origin: Default::default(),
                        recipe: "llamacpp".into(),
                        checkpoint: "Gemma-4-E4B-it-GGUF".into(),
                    },
                    chat_pin: None,
                    high_quality_embedding: true,
                    preferred_device: ChatDevice::Cpu,
                    reasoning_control: Default::default(),
                    confirmed_external: true,
                },
                cx,
            );
            assert!(view.state.embedding_plan.is_current(old_generation));
            assert!(
                view.saved_config
                    .as_ref()
                    .unwrap()
                    .embedding
                    .high_quality_embedding
            );
            assert!(!view.state.app_config.embedding.high_quality_embedding);
        });
        assert!(!old_token.is_cancelled());
        release.add_permits(1);
        let old_outcome = rt.block_on(worker).unwrap();
        assert_eq!(old_outcome.stored, 1);
        assert!(graph.search_chunks_fts("oldbeacon", 5).unwrap().is_empty());
        assert_eq!(graph.search_chunks_fts("newbeacon", 5).unwrap().len(), 1);

        cx.run_until_parked();
        view.update(cx, |view, cx| {
            assert!(view.profile_pending);
            assert!(view.state.embedding_plan.finish(old_generation));
            assert_eq!(
                server.request_count("/v1/pull"),
                0,
                "external HQ is deferred"
            );
            let retained = view.state.inference_queue.as_ref().expect("standard queue");
            assert!(std::ptr::eq(
                retained.embedding_space().unwrap(),
                queue.embedding_space().unwrap()
            ));
            assert!(view.state.hq_queue.is_none());
            assert!(!view.state.embedding_plan.has_waiting_rechunks());
            view.advance_live_profile(cx);
        });
        cx.run_until_parked();
        view.update(cx, |view, _| {
            assert!(!view.profile_pending);
            assert!(view.state.app_config.embedding.high_quality_embedding);
            assert_eq!(view.state.app_config.chat.preferred_device, ChatDevice::Cpu);
        });
        assert!(graph.search_chunks_fts("oldbeacon", 5).unwrap().is_empty());
        let chunk = graph.search_chunks_fts("newbeacon", 5).unwrap()[0].0;
        let hits = graph
            .search_chunks_semantic(
                queue.embedding_space().unwrap(),
                &vec![1.0; EMBEDDING_DIMENSIONS],
                5,
            )
            .unwrap();
        assert!(hits.iter().any(|hit| (hit.0, hit.1) == (chunk, id)));
        assert_eq!(graph.get_stats().unwrap().embedded_hq_count, 0);
    }

    #[test]
    fn changing_settings_fences_a_paused_backfill_without_a_successor() {
        let tmp = tempfile::tempdir().unwrap();
        let graph = Arc::new(KnowledgeGraph::new(tmp.path()).unwrap());
        let id = ObjectBuilder::location("Beacon".into())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .add_text_chunk(id, "Newbeacon".into(), u_forge_core::ChunkType::Description)
            .unwrap();
        let snapshot = Arc::new(RwLock::new(
            u_forge_graph_view::build_snapshot(&graph).unwrap(),
        ));
        let rt = Arc::new(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        );
        let mut state = AppState::new(
            graph.clone(),
            snapshot,
            Default::default(),
            Default::default(),
            Arc::new(AppConfig::default()),
            rt.clone(),
        );
        rt.block_on(async {
            let started = Arc::new(Semaphore::new(0));
            let release = Arc::new(Semaphore::new(0));
            let queue = fixture_queue(Some((started.clone(), release.clone())));
            state.replace_embedding_queues(queue.clone(), None);
            let old = state.embedding_plan.start();
            let generation = old.generation;
            let token = old.cancellation.clone();
            let apply_settings = async {
                tokio::time::timeout(std::time::Duration::from_secs(2), started.acquire())
                    .await
                    .unwrap()
                    .unwrap()
                    .forget();
                let mut next = (*state.app_config).clone();
                next.embedding.standard.npu_enabled = false;
                next.embedding.standard.llamacpp_device = u_forge_core::LlamaCppDevice::Disabled;
                next.embedding.high_quality_embedding = false;
                state.apply_inference_config(Arc::new(next));
                // No new activation has finished or started a successor.
                release.add_permits(1);
            };
            let (outcome, ()) = tokio::join!(
                old.execute(&graph, &queue, None, true, |_| {}),
                apply_settings
            );
            assert_eq!(outcome.stored, 0);
            assert_eq!(graph.get_stats().unwrap().embedded_count, 0);
            assert!(state.inference_queue.is_none());
            assert!(token.is_cancelled());
            assert!(!state.embedding_plan.finish(generation));
            let mut next_space = queue.embedding_space().unwrap().clone();
            next_space.checkpoint_revision = "new profile".into();
            graph
                .check_embedding_space(u_forge_core::EmbeddingTarget::Standard, &next_space)
                .unwrap();
        });
    }

    #[test]
    fn late_acknowledgment_cannot_drop_a_resaved_id() {
        let id = ObjectId::new_v4();
        let mut authority = EmbeddingPlanAuthority::default();
        authority.enqueue_rechunks(vec![id]);
        let first = authority.start();
        authority.enqueue_rechunks(vec![id]);
        let second = authority.start();
        first.rechunks.acknowledge(id);
        assert_eq!(second.rechunks.ids(), [id]);
    }

    #[test]
    fn embedding_plan_authority_rejects_superseded_updates() {
        let mut authority = EmbeddingPlanAuthority::default();
        let first = authority.start();
        assert!(!first.superseded);
        assert!(authority.is_current(first.generation));

        let second = authority.start();
        assert!(second.superseded);
        assert!(first.cancellation.is_cancelled());
        assert!(!authority.is_current(first.generation));
        assert!(authority.is_current(second.generation));
        assert!(!authority.finish(first.generation));
        assert!(authority.finish(second.generation));
        assert!(!authority.is_current(second.generation));
    }
}
