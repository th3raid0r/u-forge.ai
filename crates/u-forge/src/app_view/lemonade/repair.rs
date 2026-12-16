//! Settings-only activation. A blocked lane must not acquire a search or
//! backfill queue simply because a replacement provider can be verified.
use super::*;
use anyhow::{Context as _, Result};
use u_forge_core::{ingest::EmbeddingRepair, queue::InferenceQueue};

struct Probe {
    graph: Arc<KnowledgeGraph>,
    config: Arc<AppConfig>,
    connection: Arc<LemonadeConnection>,
    catalog: LemonadeServerCatalog,
    standard: Option<InferenceQueue>,
    hq: Option<InferenceQueue>,
}

impl Probe {
    async fn prepare(self, target: EmbeddingTarget) -> Result<(EmbeddingRepair, String)> {
        let plan = RetrievalPlan::for_repair(&self.catalog, &self.config, &self.graph, target)
            .context("Ordinary retrieval is unavailable")?;
        let selected = match target {
            EmbeddingTarget::Standard => &plan.standard,
            EmbeddingTarget::HighQuality => &plan.hq,
        }
        .as_ref()
        .map_err(|skip| anyhow::anyhow!("{}", skip.label()))?;
        let (standard, hq) = match target {
            EmbeddingTarget::Standard => {
                let queue = match self.standard.filter(InferenceQueue::has_embedding) {
                    Some(queue) => queue,
                    None => {
                        let provider = ProviderFactory::build_with_connection(
                            selected,
                            Capability::Embedding,
                            self.connection,
                            1,
                            &[],
                        )
                        .await?;
                        InferenceQueueBuilder::new()
                            .with_config((*self.config).clone())
                            .with_provider(provider)
                            .build()
                    }
                };
                (queue, None)
            }
            EmbeddingTarget::HighQuality => {
                let standard = self.standard.context("Restore the standard index first")?;
                plan.confirm_embedding(
                    &self.graph,
                    EmbeddingTarget::Standard,
                    standard.embedding_space(),
                )
                .map_err(|_| anyhow::anyhow!("Restore the standard index first"))?;
                let hq = match self.hq {
                    Some(queue) => queue,
                    None => {
                        let mut config = (*self.config).clone();
                        config
                            .models
                            .embedding_model_preferences
                            .insert(0, selected.model_id.clone());
                        build_hq_embed_queue_with_connection(
                            &self.catalog,
                            &config,
                            self.connection,
                        )
                        .await
                        .context("Check HQ availability and embedding capacity")?
                    }
                };
                (standard, Some(hq))
            }
        };
        let space = hq
            .as_ref()
            .unwrap_or(&standard)
            .embedding_space()
            .context("No verified embedding identity")?;
        plan.confirm_repair_target(target, Some(space))
            .map_err(|skip| anyhow::anyhow!("{}", skip.label()))?;
        let repair = EmbeddingRepair::prepare(self.graph, &standard, hq.as_ref(), target)?;
        Ok((
            repair,
            format!(
                "{} ({} dimensions, {})",
                space.model, space.dimensions, space.checkpoint_revision
            ),
        ))
    }
}

#[cfg(test)]
#[tokio::test]
async fn activation_can_index_a_new_width_without_manual_repair_or_restart() -> Result<()> {
    use u_forge_core::{ChunkType, EmbeddingSpace, LlamaCppDevice, ObjectBuilder};
    let dir = tempfile::tempdir()?;
    let mut config = AppConfig::default();
    config.storage.db_path = dir.path().into();
    config.storage.embedding_dimensions = 2;
    config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
    let original = KnowledgeGraph::with_storage_config(&config.storage)?;
    let node = ObjectBuilder::location("Terminus".into()).add_to_graph(&original)?;
    let note = original.add_text_chunk(node, "Independent prose".into(), ChunkType::UserNote)?[0];
    let old = EmbeddingSpace {
        model: "retired".into(),
        checkpoint_revision: "original".into(),
        preprocessing: "literal".into(),
        output_transform: "cosine".into(),
        implementation: "fixture".into(),
        dimensions: 2,
    };
    original.upsert_chunk_embedding(&old, note, &[1., 0.])?;
    config.storage.embedding_dimensions = 768;
    let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage)?);
    let config = Arc::new(config);
    let server = crate::startup_tests::FakeLemonade::configured();
    super::startup_selection_tests::embedding_probe(&server, "ggml-org/embeddinggemma-300M-GGUF");
    let connection = server.connection();
    let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone()).await?;
    let activate = || {
        activate_lemonade_capabilities(
            prepare_lemonade_chat(connection.clone(), &catalog, &config),
            catalog.clone(),
            config.clone(),
            &graph,
            StartupTimeline::default(),
        )
    };
    let startup = activate().await?;
    let space = startup
        .queue
        .embedding_space()
        .context("verified startup queue")?;
    assert_eq!(space.dimensions, 768);
    assert_eq!(server.request_count("/v1/embeddings"), 1);
    original.check_embedding_space(EmbeddingTarget::Standard, &old)?;
    assert!(
        graph
            .check_embedding_space(EmbeddingTarget::Standard, space)
            .is_err()
    );
    assert!(super::super::state::needs_rebuild(
        &graph,
        &startup.queue,
        None
    )?);
    let result = u_forge_core::EmbeddingPlan::embed_all()
        .execute(&graph, &startup.queue, None, |_| {})
        .await;
    assert_eq!(result.stored, 1);
    assert!(!super::super::state::needs_rebuild(
        &graph,
        &startup.queue,
        None
    )?);
    assert_eq!(
        graph.search_chunks_semantic(space, &[0.5; 768], 1)?[0].0,
        note
    );
    // A manual refresh is still available, but probing it alone is read-only.
    let probe = Probe {
        graph: graph.clone(),
        config: config.clone(),
        connection: connection.clone(),
        catalog: catalog.clone(),
        standard: Some(startup.queue),
        hq: None,
    };
    let (_, label) = probe.prepare(EmbeddingTarget::Standard).await?;
    assert!(label.contains("768 dimensions"));
    let resumed = activate().await?;
    let space = resumed
        .queue
        .embedding_space()
        .context("missing repaired queue")?;
    let reopened = KnowledgeGraph::with_storage_config(&config.storage)?;
    assert_eq!(
        reopened.search_chunks_semantic(space, &[0.5; 768], 1)?[0].0,
        note
    );
    assert_eq!(reopened.search_chunks_fts("Independent", 1)?[0].0, note);
    Ok(())
}

impl AppView {
    pub(in crate::app_view) fn request_rebuild_embedding_index(
        &mut self,
        target: EmbeddingTarget,
        cx: &mut Context<Self>,
    ) {
        if self.uses_cpu_routing() {
            return;
        }
        let (Some(catalog), Some(connection)) = (
            self.chat_catalog().cloned(),
            self.state.lemonade_connection.clone(),
        ) else {
            self.state.embedding_status = Some("Connect to Lemonade before rebuilding.".into());
            cx.notify();
            return;
        };
        if self.profile_pending
            || self.lemonade_init_state != LemonadeInitState::Ready
            || self.state.embedding_plan.is_active()
        {
            self.state.embedding_status =
                Some("Wait for activation and indexing to finish before rebuilding.".into());
            cx.notify();
            return;
        }
        let probe = Probe {
            graph: self.state.graph.clone(),
            config: self.state.app_config.clone(),
            connection,
            catalog,
            standard: self.state.inference_queue.clone(),
            hq: self.state.hq_queue.clone(),
        };
        let observed = probe.catalog.topology().snapshot_started_at();
        let revision = self.profile_revision;
        let runtime = self.state.tokio_rt.clone();
        let (generation, _) = self.state.embedding_plan.start_repair();
        self.state.embedding_status = Some("Verifying the replacement model…".into());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { runtime.block_on(probe.prepare(target)) })
                .await;
            this.update(cx, |view, cx| {
                if !view.state.embedding_plan.finish(generation) {
                    return;
                }
                view.state.embedding_status = None;
                if view.profile_pending {
                    view.advance_live_profile(cx);
                } else if view.settings_view.is_some() && view.confirmation.is_none() {
                    match result {
                        Ok((repair, model)) => {
                            view.confirm_repair(target, repair, model, revision, observed, cx)
                        }
                        Err(error) => {
                            view.state.embedding_status = Some(format!("Cannot rebuild: {error:#}"))
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn confirm_repair(
        &mut self,
        target: EmbeddingTarget,
        repair: EmbeddingRepair,
        model: String,
        revision: u64,
        observed: Option<std::time::Instant>,
        cx: &mut Context<Self>,
    ) {
        let Some(settings) = &self.settings_view else {
            return;
        };
        let focus = settings.read(cx).focus_handle(cx);
        let lane = match target {
            EmbeddingTarget::Standard => "standard",
            EmbeddingTarget::HighQuality => "high-quality",
        };
        let modal = cx.new(|_| ConfirmationModal::new(
            "Rebuild semantic index?".into(),
            format!("Replace the {lane} index with {model}? The old vectors remain until the complete replacement is ready. Nodes, chunks and keyword search are preserved."),
            "Rebuild Index".into(), focus,
        ).non_destructive());
        let mut request = Some(repair);
        let accepted = cx.subscribe(&modal, move |view, _, _: &ConfirmationAccepted, cx| {
            view.confirmation = None;
            view._confirmation_subs.clear();
            if view.profile_pending
                || view.profile_revision != revision
                || view.uses_cpu_routing()
                || view.lemonade_init_state != LemonadeInitState::Ready
                || view
                    .chat_catalog()
                    .is_none_or(|catalog| catalog.topology().snapshot_started_at() != observed)
                || view.state.embedding_plan.is_active()
            {
                view.state.embedding_status =
                    Some("Profile or indexing changed. Confirm the rebuild again.".into());
            } else if let Some(repair) = request.take() {
                view.run_repair(repair, cx);
            }
            cx.notify();
        });
        let cancelled = cx.subscribe(&modal, |view, _, _: &ConfirmationCancelled, cx| {
            view.confirmation = None;
            view._confirmation_subs.clear();
            cx.notify();
        });
        self.confirmation = Some(modal);
        self._confirmation_subs = vec![accepted, cancelled];
    }

    fn run_repair(&mut self, repair: EmbeddingRepair, cx: &mut Context<Self>) {
        let (generation, token) = self.state.embedding_plan.start_repair();
        let runtime = self.state.tokio_rt.clone();
        self.state.embedding_status = Some("Rebuilding the semantic index…".into());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { runtime.block_on(repair.execute(token)) })
                .await;
            this.update(cx, |view, cx| {
                if !view.state.embedding_plan.finish(generation) {
                    return;
                }
                if view.profile_pending {
                    view.state.embedding_status = None;
                    view.advance_live_profile(cx);
                } else {
                    match result {
                        Ok(outcome) => {
                            view.state.embedding_status =
                                Some(format!("Rebuilt {} vectors.", outcome.stored));
                            // Activate through ordinary discovery, never by promoting the probe.
                            view.restart_live_profile(cx);
                            view.advance_live_profile(cx);
                        }
                        Err(error) => {
                            view.state.embedding_status =
                                Some(format!("Rebuild stopped; retry from Settings: {error:#}"))
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
