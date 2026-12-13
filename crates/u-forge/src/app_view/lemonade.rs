//! Lemonade discovery, setup management, capability activation, and model
//! selection for [`AppView`]. The root view continues to own lifecycle state
//! and every GPUI task; this module only makes that existing boundary visible.

use super::*;
use crate::setup_panel::{ComponentBackend, SetupRoles, component_backend};

mod provisioning;
use provisioning::SetupSession;
use u_forge_core::{
    EmbeddingTarget,
    lemonade::{
        ProviderSlot, SelectedModel,
        chat_selection::ChatProfile,
        selector::retrieval::{RetrievalPlan, Skip},
    },
};

#[cfg(test)]
mod startup_selection_tests;

#[derive(Clone)]
struct LemonadeMetadata {
    connection: Arc<LemonadeConnection>,
    embedded: Option<Arc<EmbeddedLemonade>>,
    catalog: LemonadeServerCatalog,
    downloads: Result<serde_json::Value, String>,
}

struct LemonadeActivation {
    queue: u_forge_core::queue::InferenceQueue,
    hq_queue: Option<u_forge_core::queue::InferenceQueue>,
    chat: LemonadeChatActivation,
    retrieval_status: Option<String>,
}

#[derive(Clone)]
struct LemonadeChatActivation {
    observed_at: Option<std::time::Instant>,
    profile: Option<ChatProfile>,
    provider: Option<LemonadeChatProvider>,
    models: Vec<AvailableModel>,
    preferred_idx: usize,
    unavailable: String,
    runtime: Arc<LemonadeRuntime>,
}

impl LemonadeChatActivation {
    // Only a newer observation can revoke the launch selection. Never
    // redirect an already queued turn to a different model or checkpoint.
    fn superseded(&self, state: &AppState) -> bool {
        let Some(catalog) = &state.lemonade_catalog else {
            return false;
        };
        state.app_config.chat.routing_preference.is_some()
            && (catalog.base_url != self.runtime.connection().api_base()
                || (catalog.topology().snapshot_started_at() > self.observed_at
                    && state.catalog_chat_profile != self.profile))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LemonadeInitState {
    Offline,
    Discovering,
    CapabilitiesLoading,
    Ready,
    Degraded,
    Failed,
}

async fn discover_lemonade_metadata(
    existing_connection: Option<Arc<LemonadeConnection>>,
    existing_embedded: Option<Arc<EmbeddedLemonade>>,
    max_loaded_models: usize,
    startup: StartupTimeline,
) -> anyhow::Result<LemonadeMetadata> {
    let (connection, embedded) = {
        let _phase = startup.phase("lemonade_connection_resolve");
        match existing_connection {
            Some(connection) => (connection, existing_embedded),
            None => resolve_runtime_connection().await?,
        }
    };
    tracing::debug!(url = %connection.api_base(), "Lemonade server reachable");

    if connection.ownership() == LemonadeOwnership::Embedded {
        let changed = LemonadeManagement::new(connection.clone())
            .set_max_loaded_models(max_loaded_models, false)
            .await
            .map_err(|error| {
                anyhow::anyhow!(
                    "could not configure embedded Lemonade max_loaded_models={max_loaded_models}: {error}"
                )
            })?;
        tracing::debug!(
            max_loaded_models,
            changed,
            "Embedded Lemonade residency limit is configured"
        );
    }

    let catalog_connection = connection.clone();
    let downloads_connection = connection.clone();
    let catalog_timeline = startup.clone();
    let downloads_timeline = startup.clone();
    let (catalog, downloads) = tokio::join!(
        async move {
            let _phase = catalog_timeline.phase("lemonade_catalog_discovery");
            LemonadeServerCatalog::discover_with_connection(catalog_connection).await
        },
        async move {
            let _phase = downloads_timeline.phase("lemonade_downloads_query");
            LemonadeManagement::new(downloads_connection)
                .downloads()
                .await
                .map_err(|error| error.to_string())
        }
    );
    let catalog = catalog?;
    tracing::debug!(
        loaded = catalog.loaded.len(),
        models = catalog.models.len(),
        "Lemonade metadata fetched"
    );
    Ok(LemonadeMetadata {
        connection,
        embedded,
        catalog,
        downloads,
    })
}

async fn forward_management_events(
    mut receiver: u_forge_core::lemonade::ManagementProgressReceiver,
    events: &tokio::sync::broadcast::Sender<ManagementProgressEvent>,
) -> anyhow::Result<()> {
    let mut latest: Option<ManagementProgressEvent> = None;
    while let Some(event) = receiver.recv().await {
        let event = match event {
            Ok(event) => event,
            Err(error) => {
                if let Some(mut failed_event) = latest {
                    failed_event.kind = ManagementEventKind::Failed;
                    failed_event.message = Some(error.to_string());
                    let _ = events.send(failed_event);
                }
                return Err(error);
            }
        };
        let terminal = event.is_terminal();
        let failed = event.kind == u_forge_core::lemonade::ManagementEventKind::Failed;
        let message = event.message.clone();
        latest = Some(event.clone());
        let _ = events.send(event);
        if failed {
            anyhow::bail!(message.unwrap_or_else(|| "Lemonade management operation failed".into()));
        }
        if terminal {
            return Ok(());
        }
    }
    anyhow::bail!("Lemonade management stream closed without completion")
}

/// Ensure the small CPU retrieval baseline for the runtime owned by u-forge,
/// unless the standard llama.cpp embedding lane is disabled. Optional
/// accelerators and chat models remain explicit setup choices.
async fn provision_managed_baseline(
    connection: Arc<LemonadeConnection>,
    standard_device: u_forge_core::LlamaCppDevice,
    events: tokio::sync::broadcast::Sender<ManagementProgressEvent>,
    management_lock: Arc<tokio::sync::Mutex<()>>,
) -> anyhow::Result<bool> {
    if connection.ownership() != LemonadeOwnership::Embedded
        || standard_device == u_forge_core::LlamaCppDevice::Disabled
    {
        return Ok(false);
    }
    let mut session = SetupSession::start(connection, events, management_lock, true).await?;
    let mut changed = session
        .ensure_backend("llamacpp", &["cpu".into()], false)
        .await?;
    for component in initial_setup_components()
        .into_iter()
        .filter(|c| c.role == SetupRole::StandardEmbedding)
    {
        changed |= session.pull_component(&component, false).await?;
    }
    Ok(changed)
}

/// Build chat-facing catalog/profile state without loading a model. This is
/// deliberately synchronous so the Assistant chrome is usable as soon as
/// metadata arrives, while embedding and reranking providers continue loading.
fn prepare_lemonade_chat(
    connection: Arc<LemonadeConnection>,
    catalog: &LemonadeServerCatalog,
    app_config: &AppConfig,
    gpu_manager: Arc<GpuResourceManager>,
) -> LemonadeChatActivation {
    let selector = ModelSelector::new(catalog, &app_config.models, &app_config.embedding);
    let mut profile = None;
    let (all_llm, preferred_idx, selection_diagnostic) =
        if let Some(mode) = app_config.chat.routing_preference {
            // Bind one complete profile for both direct chat and Rig. In particular
            // don't let an unrestricted picker bypass a deferred Saver decision.
            let profiles = ChatProfiles::from_catalog(catalog, app_config);
            let selection = profiles.resolve(mode, &app_config.chat);
            profile = selection.profile.cloned();
            let selected = selection
                .profile
                .and_then(|profile| profile.selected_model(&selector));
            let diagnostic = if selection.profile.is_some() && selected.is_none() {
                "Chat profile changed. Reconnect to refresh the catalog."
            } else {
                selection.reason
            };
            (
                selected.into_iter().collect(),
                0,
                Some(format!("{}: {diagnostic}", mode.label())),
            )
        } else {
            let models = selector.chat_picker_models(&app_config.chat.preferred_device);
            let (index, diagnostic) = preferred_chat(&models, catalog, &app_config.chat);
            (models, index, diagnostic)
        };
    let models = all_llm
        .iter()
        .enumerate()
        .map(|(index, selected)| {
            let device_config = chat_device_config_for_model(&app_config.chat, selected).clone();
            let configured_generation = device_config
                .max_tokens
                .map(|value| value as usize)
                .unwrap_or(app_config.chat.response_reserve);
            let mut effective_limits = selected
                .reconcile_chat_limits(configured_generation, configured_generation)
                .map_err(|error| tracing::warn!(%error, "chat context is unusable"))
                .ok();
            let context = effective_limits
                .as_ref()
                .map_or(usize::MAX, |limits| limits.context);
            let (agent_budget, invalid_agent_budget) = match app_config
                .chat
                .agent
                .reconcile(context, app_config.chat.max_tool_turns)
            {
                Ok(budget) => (budget, None),
                Err(error) => {
                    tracing::warn!(%error, "agent budget configuration is unusable");
                    let fallback = u_forge_core::AgentBudgetConfig::default()
                        .reconcile(context, app_config.chat.max_tool_turns)
                        .expect("safe fallback agent budget reconciles");
                    (
                        fallback,
                        Some(format!(
                            "invalid agent budget configuration ({error}); safe defaults applied"
                        )),
                    )
                }
            };
            if let Some(limits) = &mut effective_limits {
                limits.diagnostics.extend(agent_budget.diagnostics.clone());
                limits.diagnostics.extend(invalid_agent_budget);
            }
            if index == preferred_idx
                && let (Some(limits), Some(diagnostic)) =
                    (&mut effective_limits, &selection_diagnostic)
            {
                limits.diagnostics.push(diagnostic.clone());
            }
            AvailableModel::from(selected).with_chat_profile(
                device_config,
                effective_limits,
                app_config.chat.max_tool_turns,
                agent_budget,
            )
        })
        .collect::<Vec<_>>();
    let provider = picker_provider(&connection, all_llm.get(preferred_idx), gpu_manager);
    LemonadeChatActivation {
        observed_at: catalog.topology().snapshot_started_at(),
        profile,
        provider,
        models,
        preferred_idx,
        unavailable: selection_diagnostic
            .unwrap_or_else(|| "No downloaded LLM models available".into()),
        runtime: Arc::new(LemonadeRuntime::from_connection(connection)),
    }
}

// Carry the exact metadata-ready picker and shared GPU manager across provider
// awaits. A slow load must not turn one launch into a second, expired selection.
async fn activate_lemonade_capabilities(
    chat: LemonadeChatActivation,
    catalog: LemonadeServerCatalog,
    app_config: Arc<AppConfig>,
    graph: &KnowledgeGraph,
    startup: StartupTimeline,
) -> anyhow::Result<LemonadeActivation> {
    let connection = chat.runtime.connection().clone();
    let plan = {
        let _phase = startup.phase("lemonade_model_selection");
        RetrievalPlan::for_startup(&catalog, &app_config, graph)
    };
    let mut build_specs = Vec::new();
    let mut already_loaded = Vec::new();
    if let Some(plan) = &plan {
        // No speculative alternatives. A catalog-loaded ID is not a live
        // profile, and legacy weights are not placement evidence.
        if let Ok(model) = &plan.standard {
            build_specs.push((model.clone(), Capability::Embedding, 1));
        }
        if let Ok(model) = &plan.rerank {
            build_specs.push((model.clone(), Capability::Reranking, 1));
        }
    } else {
        let selector = ModelSelector::new(&catalog, &app_config.models, &app_config.embedding);
        let models = selector.select_embedding_models();
        already_loaded.extend(catalog.loaded.iter().map(|model| model.model_name.clone()));
        for selected in standard_embedding_models(&models) {
            let weight = match selected.recipe.as_str() {
                "flm" => app_config.embedding.npu_weight,
                "llamacpp"
                    if u_forge_core::lemonade::selector::is_gpu_backend(
                        selected.backend.as_deref(),
                    ) =>
                {
                    app_config.embedding.gpu_weight
                }
                _ => app_config.embedding.cpu_weight,
            };
            build_specs.push((selected.clone(), Capability::Embedding, weight));
        }
        if let Some(selected) = selector.select_reranker(app_config.reranking.llamacpp_device) {
            build_specs.push((selected, Capability::Reranking, 100));
        }
    }

    let gpu_manager = chat
        .provider
        .as_ref()
        .and_then(|p| p.gpu.clone())
        .unwrap_or_else(GpuResourceManager::new);
    let mut providers = Vec::new();
    // Standard is the baseline. HQ remains additive and can only follow it.
    let mut standard_failure = None;
    for (selected, capability, weight) in build_specs {
        let result = {
            let _phase = startup.phase(format!(
                "provider_build.{capability:?}.{}",
                selected.model_id
            ));
            ProviderFactory::build_with_connection(
                &selected,
                capability,
                connection.clone(),
                weight,
                Some(gpu_manager.clone()),
                &already_loaded,
            )
            .await
        };
        match result {
            Ok(provider) => {
                if let Some(plan) = &plan
                    && let ProviderSlot::Embedding(embedding) = &provider.provider
                    && let Err(reason) = plan.confirm_embedding(
                        graph,
                        EmbeddingTarget::Standard,
                        embedding.embedding_space().as_ref(),
                    )
                {
                    standard_failure = Some(reason);
                    continue;
                }
                providers.push(provider);
            }
            Err(error) => {
                tracing::warn!(%error, "Lemonade capability provider unavailable");
            }
        }
    }

    let queue = {
        let _phase = startup.phase("standard_inference_queue_build");
        InferenceQueueBuilder::new()
            .with_providers(providers)
            .with_config((*app_config).clone())
            .build()
    };
    tracing::debug!(
        embedding_workers = queue.embedding_worker_count(),
        "Standard inference queue ready"
    );

    let mut hq_failure = None;
    let hq_queue = if queue.has_embedding() && plan.as_ref().is_none_or(|p| p.hq.is_ok()) {
        let _phase = startup.phase("hq_inference_queue_build");
        // Keep the existing HQ builder (including its capacity checks). It
        // selects the first configured HQ registration. Project that one ID
        // into a temporary preference order; never change the saved profile.
        let mut hq_config;
        let config = if let Some(model) = plan.as_ref().and_then(|p| p.hq.as_ref().ok()) {
            hq_config = (*app_config).clone();
            hq_config
                .models
                .embedding_model_preferences
                .insert(0, model.model_id.clone());
            &hq_config
        } else {
            &app_config
        };
        build_hq_embed_queue_with_connection(&catalog, config, connection)
            .await
            .filter(|queue| {
                if let Some(plan) = &plan {
                    hq_failure = plan
                        .confirm_embedding(
                            graph,
                            EmbeddingTarget::HighQuality,
                            queue.embedding_space(),
                        )
                        .err();
                }
                hq_failure.is_none()
            })
    } else {
        None
    };
    let retrieval_status = plan.map(|plan| {
        let standard = route_status(&plan.standard, queue.has_embedding(), standard_failure);
        let hq = if !queue.has_embedding() && plan.hq.is_ok() {
            "waiting for compatible standard indexing".to_string()
        } else {
            route_status(&plan.hq, hq_queue.is_some(), hq_failure)
        };
        let rerank = route_status(&plan.rerank, queue.has_reranking(), None);
        let mut status = format!("{} · Standard: {standard}. HQ indexing and search: {hq}. Reranking: {rerank}.", plan.mode.label());
        if matches!(plan.hq, Err(Skip::DeferredGpu)) && let Ok(stats) = graph.get_stats() {
            status.push_str(&format!(" At activation: {}/{} chunks with HQ vectors. Missing HQ work waits; no rebuild needed.", stats.embedded_hq_count, stats.chunk_count));
        }
        if !queue.has_embedding() {
            status.push_str(" Keyword search remains available.");
        }
        status
    });

    tracing::debug!(
        llm_count = chat.models.len(),
        preferred_idx = chat.preferred_idx,
        "Lemonade capability activation complete"
    );
    Ok(LemonadeActivation {
        queue,
        hq_queue,
        chat,
        retrieval_status,
    })
}

fn route_status(
    model: &Result<SelectedModel, Skip>,
    registered: bool,
    failed: Option<Skip>,
) -> String {
    match model {
        Err(reason) => reason.label().into(),
        Ok(model) if registered => format!(
            "{} on {}",
            model.model_id,
            model.backend.as_deref().unwrap_or(&model.recipe)
        ),
        Ok(_) => failed
            .map_or(
                "not activated (check availability and capacity)",
                Skip::label,
            )
            .into(),
    }
}

// The picker may switch devices after discovery. Keep the shared manager
// available regardless of the preferred model; select the guard per run.
fn picker_provider(
    connection: &Arc<LemonadeConnection>,
    preferred: Option<&u_forge_core::lemonade::SelectedModel>,
    gpu: Arc<GpuResourceManager>,
) -> Option<LemonadeChatProvider> {
    preferred.map(|model| {
        LemonadeChatProvider::from_connection(connection.clone(), &model.model_id, Some(gpu))
    })
}

fn standard_embedding_models(
    models: &[u_forge_core::lemonade::SelectedModel],
) -> impl Iterator<Item = &u_forge_core::lemonade::SelectedModel> {
    models
        .iter()
        .filter(|selected| selected.quality_tier == QualityTier::Standard)
}

impl AppView {
    /// Asynchronously discover Lemonade Server and build the InferenceQueue + ChatProvider.
    /// FTS5 search works immediately even if this fails.
    pub(crate) fn do_refresh_lemonade_setup(
        &mut self,
        activate_if_complete: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = self.state.lemonade_connection.clone() else {
            self.setup_panel.update(cx, |panel, cx| {
                panel.set_busy(
                    false,
                    "Lemonade is not connected; retry the connection first.",
                );
                cx.notify();
            });
            return;
        };
        let tokio_rt = self.state.tokio_rt.clone();
        self.setup_panel.update(cx, |panel, cx| {
            panel.set_busy(true, "Refreshing catalog and durable downloads…");
            cx.notify();
        });
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    tokio_rt.block_on(async move {
                        let catalog =
                            LemonadeServerCatalog::discover_with_connection(connection.clone())
                                .await?;
                        let downloads = LemonadeManagement::new(connection).downloads().await;
                        Ok::<_, anyhow::Error>((catalog, downloads))
                    })
                })
                .await;
            this.update(cx, |view, cx| match result {
                Ok((catalog, downloads)) => {
                    let catalog = view.publish_catalog(catalog, cx);
                    let mut complete = false;
                    view.setup_panel.update(cx, |panel, cx| {
                        panel.refresh_catalog(&catalog);
                        complete = panel.is_complete();
                        let status = match downloads {
                            Ok(value) => {
                                panel.set_downloads(&value);
                                if let Some(error) = &catalog.diagnostics.system_info {
                                    format!("Cannot recheck backend prerequisites: {error}")
                                } else if complete {
                                    "Setup is complete.".to_owned()
                                } else {
                                    "Rechecked. Review the current backend and model states."
                                        .to_owned()
                                }
                            }
                            Err(error) => format!(
                                "Catalog refreshed, but durable downloads are unavailable: {error}"
                            ),
                        };
                        panel.set_busy(false, status);
                        cx.notify();
                    });
                    if activate_if_complete && complete {
                        view.do_init_lemonade(cx);
                    }
                }
                Err(error) => view.setup_panel.update(cx, |panel, cx| {
                    panel.set_busy(false, format!("Setup refresh failed: {error}"));
                    cx.notify();
                }),
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn do_install_lemonade_backend(
        &mut self,
        request: SetupBackendInstallRequested,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = self.state.lemonade_connection.clone() else {
            self.setup_panel.update(cx, |panel, cx| {
                panel.set_busy(
                    false,
                    "Lemonade is not connected; retry the connection first.",
                );
                cx.notify();
            });
            return;
        };
        let tokio_rt = self.state.tokio_rt.clone();
        let events = self.state.management_events.clone();
        let management_lock = self.state.management_lock.clone();
        let label = format!("{}:{}", request.recipe, request.backend);
        self.setup_panel.update(cx, |panel, cx| {
            panel.set_busy(true, format!("Installing backend {label}…"));
            cx.notify();
        });
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    tokio_rt.block_on(async move {
                        let mut session = SetupSession::start(connection, events, management_lock, request.confirmed_external).await?;
                        session.ensure_backend(&request.recipe, &[request.backend], false).await?;
                        let downloads = session.manager.downloads().await;
                        let catalog = session.catalog;
                        Ok::<_, anyhow::Error>((catalog, downloads))
                    })
                })
                .await;
            this.update(cx, |view, cx| {
                let result = result.map(|(catalog, downloads)| (view.publish_catalog(catalog, cx), downloads));
                view.setup_panel.update(cx, |panel, cx| {
                    match result {
                        Ok((catalog, downloads)) => {
                            panel.refresh_catalog(&catalog);
                            if let Ok(downloads) = downloads {
                                panel.set_downloads(&downloads);
                            }
                            panel.set_busy(
                                false,
                                format!(
                                    "Backend {label} is installed. Review its refreshed state below."
                                ),
                            );
                        }
                        Err(error) => panel.set_busy(
                            false,
                            format!("Backend {label} installation failed: {error}"),
                        ),
                    }
                    cx.notify();
                });
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn do_control_lemonade_download(
        &mut self,
        request: SetupDownloadRequested,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = self.state.lemonade_connection.clone() else {
            return;
        };
        let tokio_rt = self.state.tokio_rt.clone();
        let events = self.state.management_events.clone();
        let management_lock = self.state.management_lock.clone();
        self.setup_panel.update(cx, |panel, cx| {
            panel.set_busy(
                true,
                format!("Applying {:?} to download…", request.operation),
            );
            cx.notify();
        });
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    tokio_rt.block_on(async move {
                        let manager = LemonadeManagement::new(connection.clone());
                        match request.operation {
                            SetupDownloadOperation::Control(action) => {
                                manager
                                    .control_download(
                                        &request.job_id,
                                        action,
                                        request.confirmed_external,
                                    )
                                    .await?;
                            }
                            SetupDownloadOperation::Retry => {
                                let mut session = SetupSession::start(
                                    connection,
                                    events,
                                    management_lock,
                                    request.confirmed_external,
                                )
                                .await?;
                                session.retry(&request.job_id).await?;
                            }
                        }
                        manager.downloads().await
                    })
                })
                .await;
            this.update(cx, |view, cx| {
                view.setup_panel.update(cx, |panel, cx| {
                    match result {
                        Ok(downloads) => {
                            panel.set_downloads(&downloads);
                            panel.set_busy(false, "Download action accepted by Lemonade.");
                        }
                        Err(error) => {
                            panel.set_busy(false, format!("Download action failed: {error}"));
                        }
                    }
                    cx.notify();
                });
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn do_provision_lemonade(
        &mut self,
        request: SetupRequested,
        cx: &mut Context<Self>,
    ) {
        if self.saved_for_restart.is_some() || self.chat_panel.read(cx).has_active_run() {
            let message = if self.saved_for_restart.is_some() {
                "Restart to apply saved settings before changing Setup."
            } else {
                "Wait for the active chat to finish before saving Setup."
            };
            self.setup_panel.update(cx, |panel, cx| {
                panel.set_busy(false, message);
                cx.notify();
            });
            return;
        }
        let (Some(connection), Some(catalog)) = (
            self.state.lemonade_connection.clone(),
            self.state.lemonade_catalog.clone(),
        ) else {
            self.setup_panel.update(cx, |panel, cx| {
                panel.set_busy(
                    false,
                    "A live Lemonade catalog is required before provisioning.",
                );
                cx.notify();
            });
            return;
        };

        if connection.ownership() == LemonadeOwnership::External && !request.confirmed_external {
            self.setup_panel.update(cx, |panel, cx| {
                panel.set_busy(false, "External provisioning was not confirmed.");
                cx.notify();
            });
            return;
        }
        let continue_to_world_setup = !self.state.schema_loaded;
        let next_config = self.state.app_config.clone();
        if let Err(message) = SetupRoles::from_config(&next_config, connection.ownership())
            .validate_hq_request(request.high_quality_embedding)
        {
            self.setup_panel.update(cx, |panel, cx| {
                panel.set_busy(false, message);
                cx.notify();
            });
            return;
        }
        let manual = next_config.chat.routing_preference.is_some();
        let save = (|| -> anyhow::Result<()> {
            anyhow::ensure!(
                !manual || self.settings_view.is_none(),
                "Close Settings before saving Setup."
            );
            let selected = self
                .setup_panel
                .read(cx)
                .validate_choice(&catalog)
                .map_err(anyhow::Error::msg)?;
            anyhow::ensure!(
                selected == request.chat_model && connection.api_base() == catalog.base_url,
                "Chat selection changed. Recheck Setup."
            );
            // Both modes edit only Setup fields and compare against the launch
            // profile under the same lock, before starting any management jobs.
            next_config.persist_lemonade_setup(
                request.high_quality_embedding,
                request.preferred_device.clone(),
                request.chat_pin.as_deref(),
                request.reasoning_control,
            )?;
            if manual {
                // Never hot-apply the draft from either provisioning callback.
                let mut draft = (*next_config).clone();
                draft.embedding.high_quality_embedding = request.high_quality_embedding;
                draft.chat.preferred_device = request.preferred_device.clone();
                draft.chat.reasoning_control = request.reasoning_control;
                if let Some(pin) = &request.chat_pin {
                    draft.chat.active_device_config_mut().model = Some(pin.clone());
                }
                self.saved_for_restart = Some(draft);
            }
            Ok(())
        })();
        if let Err(error) = save {
            self.setup_panel.update(cx, |panel, cx| {
                panel.set_busy(false, format!("Could not save setup choices: {error}"));
                cx.notify();
            });
            return;
        }
        if !manual
            && self.state.apply_lemonade_setup_choices(
                request.high_quality_embedding,
                request.preferred_device.clone(),
                request.chat_pin.as_deref(),
                request.reasoning_control,
            )
        {
            self.invalidate_lemonade_initialization();
            self.sync_world_setup_readiness(cx);
            // Provisioning may never signal readiness. Pending standard-only
            // rechunks need not wait for an optional HQ download to finish.
            if self.state.inference_queue.is_some()
                && self.state.embedding_plan.has_waiting_rechunks()
            {
                self.run_embedding_plan(false, cx);
            }
        }

        let next_config = self.saved_settings().clone();
        let tokio_rt = self.state.tokio_rt.clone();
        let events = self.state.management_events.clone();
        let management_lock = self.state.management_lock.clone();
        let (embedding_ready_tx, embedding_ready_rx) = tokio::sync::oneshot::channel();
        self.setup_panel.update(cx, |panel, cx| {
            panel.set_busy(true, "Starting server-owned provisioning jobs…");
            cx.notify();
        });
        self.setup_open = false;
        if continue_to_world_setup {
            self.open_world_setup(cx);
        }
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    tokio_rt.block_on(provision_lemonade(
                        connection,
                        next_config,
                        request,
                        events,
                        management_lock,
                        embedding_ready_tx,
                    ))
                })
                .await;
            this.update(cx, |view, cx| {
                let result = result.map(|(catalog, downloads, message)| {
                    (view.publish_catalog(catalog, cx), downloads, message)
                });
                let succeeded = result.is_ok();
                view.setup_panel.update(cx, |panel, cx| {
                    match &result {
                        Ok((catalog, downloads, message)) => {
                            panel.refresh_catalog(catalog);
                            panel.set_downloads(downloads);
                            panel.set_busy(false, message.clone());
                        }
                        Err(error) => {
                            panel.set_busy(false, format!("Provisioning failed: {error}"));
                        }
                    }
                    cx.notify();
                });
                if succeeded && view.saved_for_restart.is_some() {
                    view.state.management_status =
                        Some("Provisioning complete. Restart to apply settings.".into());
                } else if succeeded {
                    view.state.management_status = Some("Provisioning complete".to_string());
                    view.reconfigure_lemonade(cx);
                } else if let Err(error) = result {
                    view.state.management_status = Some(format!("Provisioning failed: {error}"));
                }
            })
            .ok();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            if embedding_ready_rx.await.is_err() {
                return;
            }
            this.update(cx, |view, cx| {
                if view.saved_for_restart.is_some() {
                    return;
                }
                view.state.management_status =
                    Some("Embedding prerequisites downloaded; activating…".to_string());
                view.activate_world_embedding_prerequisites(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn do_init_lemonade(&mut self, cx: &mut Context<Self>) {
        if self.uses_cpu_routing() {
            self.start_cpu_routing(cx);
            return;
        }
        if matches!(
            self.lemonade_init_state,
            LemonadeInitState::Discovering | LemonadeInitState::CapabilitiesLoading
        ) {
            tracing::debug!("Lemonade initialization is already in flight");
            return;
        }
        self.lemonade_init_generation = self.lemonade_init_generation.wrapping_add(1);
        let generation = self.lemonade_init_generation;
        self.lemonade_init_state = LemonadeInitState::Discovering;
        self.lemonade_init_started = std::time::Instant::now();
        self.sync_chat_catalog(cx);
        self.chat_panel.update(cx, |panel, cx| {
            panel.begin_rediscovery();
            cx.notify();
        });
        cx.notify();

        let app_config = self.state.app_config.clone();
        let max_loaded_models = app_config.lemonade.max_loaded_models;
        let graph = self.state.graph.clone();
        let tokio_rt = self.state.tokio_rt.clone();
        let existing_connection = self.state.lemonade_connection.clone();
        let existing_embedded = self.state.embedded_lemonade.clone();
        let startup = self.startup.clone();

        cx.spawn(async move |this, cx| {
            let metadata_timeline = startup.clone();
            let metadata_runtime = tokio_rt.clone();
            let metadata_result = cx
                .background_executor()
                .spawn(
                    async move {
                        metadata_runtime.block_on(discover_lemonade_metadata(
                            existing_connection,
                            existing_embedded,
                            max_loaded_models,
                            metadata_timeline,
                        ))
                    }
                    .instrument(tracing::info_span!("lemonade_metadata_init")),
                )
                .await;
            let mut metadata = match metadata_result {
                Ok(metadata) => metadata,
                Err(error) => {
                    this.update(cx, |view: &mut AppView, cx| {
                        if view.lemonade_init_generation != generation {
                            return;
                        }
                        eprintln!("Lemonade init skipped: {error}");
                        view.lemonade_init_state = LemonadeInitState::Failed;
                        view.chat_panel.update(cx, |panel, cx| {
                            panel.set_connect_failed(&format!("{error}. Use Connect to retry."));
                            cx.notify();
                        });
                        if !view.state.schema_loaded {
                            view.open_world_setup(cx);
                        }
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };

            // A Settings refresh or Setup recheck may have observed a newer
            // catalog while the downloads request was still pending. Use it
            // for both early chat and final activation, not just the UI.
            let Ok(Some((catalog, app_config, pending))) = this.update(cx, |view, cx| {
                if view.lemonade_init_generation != generation {
                    return None;
                }
                view.state.lemonade_connection = Some(metadata.connection.clone());
                Some((
                    view.publish_catalog(metadata.catalog, cx),
                    view.state.app_config.clone(),
                    view.saved_for_restart.is_some(),
                ))
            }) else {
                return;
            };
            metadata.catalog = catalog;
            let mut effective_config = (*app_config).clone();
            let profile_changed = effective_config.initialize_hardware_profile(&metadata.catalog);
            // A late reconnect may initialize live defaults, never overwrite a
            // newer saved draft. The next launch will initialize it independently.
            if profile_changed && !pending {
                if let Err(error) = app_config.persist_settings(&effective_config) {
                    tracing::warn!(%error, "Detected hardware profile could not be persisted");
                } else {
                    tracing::info!(
                        npu = effective_config.embedding.standard.npu_enabled,
                        hq_device = ?effective_config.embedding.high_quality.llamacpp_device,
                        gpu_runtime = ?effective_config.models.default_gpu_runtime,
                        "Initialized hardware-aware defaults"
                    );
                }
            }
            let effective_config = Arc::new(effective_config);
            let metadata_for_ui = metadata.clone();
            let config_for_ui = effective_config.clone();
            let Ok(Some(chat)) = this.update(cx, move |view: &mut AppView, cx| {
                if view.lemonade_init_generation != generation {
                    return None;
                }
                if profile_changed {
                    view.state.apply_inference_config(config_for_ui.clone());
                    if !pending && let Some(settings) = &view.settings_view {
                        settings.update(cx, |settings, cx| {
                            settings.sync_hardware_profile(
                                &config_for_ui.chat,
                                &metadata_for_ui.catalog,
                                cx,
                            )
                        });
                    }
                } else {
                    view.state.app_config = config_for_ui.clone();
                }
                view.search_panel
                    .update(cx, |panel, _cx| panel.set_app_config(config_for_ui.clone()));
                let chat = view.apply_lemonade_metadata(metadata_for_ui, cx);
                view.lemonade_init_state = LemonadeInitState::CapabilitiesLoading;
                Some(chat)
            }) else {
                return;
            };
            if startup.should_exit_after(StartupMilestone::LemonadeMetadataReady) {
                return;
            }

            let activation_runtime = tokio_rt;
            let activation_config = effective_config;
            let activation_timeline = startup.clone();
            let activation_catalog = metadata.catalog;
            let activation_result = cx
                .background_executor()
                .spawn(
                    async move {
                        activation_runtime.block_on(activate_lemonade_capabilities(
                            chat,
                            activation_catalog,
                            activation_config,
                            &graph,
                            activation_timeline,
                        ))
                    }
                    .instrument(tracing::info_span!("lemonade_capability_activation")),
                )
                .await;

            this.update(cx, move |view: &mut AppView, cx| {
                if view.lemonade_init_generation != generation {
                    return;
                }
                match activation_result {
                    Ok(activation) => {
                        view.apply_lemonade_activation(activation, cx);
                        view.lemonade_init_state = LemonadeInitState::Ready;
                    }
                    Err(error) => {
                        eprintln!("Lemonade capability activation failed: {error}");
                        view.lemonade_init_state = LemonadeInitState::Degraded;
                        view.state.embedding_status = Some(format!(
                            "Assistant connected; retrieval AI is unavailable: {error}"
                        ));
                        view.chat_panel.update(cx, |panel, cx| {
                            panel.finish_capability_initialization(cx);
                        });
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Supersede any activation based on old settings and immediately discover
    /// capabilities again with the newly persisted configuration.
    pub(super) fn reconfigure_lemonade(&mut self, cx: &mut Context<Self>) {
        if self.uses_cpu_routing() || self.saved_for_restart.is_some() {
            return; // Profile change/removal takes effect on a fresh startup only.
        }
        self.invalidate_lemonade_initialization();
        self.do_init_lemonade(cx);
    }

    fn invalidate_lemonade_initialization(&mut self) {
        self.lemonade_init_generation = self.lemonade_init_generation.wrapping_add(1);
        self.lemonade_init_state = LemonadeInitState::Offline;
    }

    /// Activate newly downloaded embedding models without reopening setup while
    /// lower-priority chat and reranking provisioning continues.
    fn activate_world_embedding_prerequisites(&mut self, cx: &mut Context<Self>) {
        let Some(connection) = self.state.lemonade_connection.clone() else {
            return;
        };
        let app_config = self.state.app_config.clone();
        let tokio_rt = self.state.tokio_rt.clone();
        let startup = self.startup.clone();
        let graph = self.state.graph.clone();
        let generation = self.lemonade_init_generation;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    tokio_rt.block_on(async {
                        let catalog =
                            LemonadeServerCatalog::discover_with_connection(connection.clone())
                                .await?;
                        let chat = prepare_lemonade_chat(
                            connection,
                            &catalog,
                            &app_config,
                            GpuResourceManager::new(),
                        );
                        activate_lemonade_capabilities(chat, catalog, app_config, &graph, startup)
                            .await
                    })
                })
                .await;
            this.update(cx, |view, cx| {
                if view.lemonade_init_generation != generation || view.saved_for_restart.is_some() {
                    return;
                }
                match result {
                    Ok(activation) => view.apply_lemonade_activation(activation, cx),
                    Err(error) => {
                        view.state.management_status =
                            Some(format!("Embedding activation failed: {error}"));
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn start_managed_baseline_provisioning(
        &mut self,
        connection: Arc<LemonadeConnection>,
        cx: &mut Context<Self>,
    ) {
        if connection.ownership() != LemonadeOwnership::Embedded
            || !SetupRoles::from_config(&self.state.app_config, connection.ownership())
                .includes(SetupRole::StandardEmbedding, false)
        {
            return;
        }
        let standard_device = self.state.app_config.embedding.standard.llamacpp_device;
        let tokio_rt = self.state.tokio_rt.clone();
        let events = self.state.management_events.clone();
        let management_lock = self.state.management_lock.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    tokio_rt.block_on(provision_managed_baseline(
                        connection,
                        standard_device,
                        events,
                        management_lock,
                    ))
                })
                .await;
            this.update(cx, |view: &mut AppView, cx| match result {
                Ok(true) => {
                    view.state.management_status =
                        Some("Standard embedding model downloaded".to_string());
                    cx.notify();
                }
                Ok(false) => {}
                Err(error) => {
                    view.state.embedding_status = Some(format!(
                        "Default retrieval model provisioning failed: {error}"
                    ));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    fn apply_lemonade_metadata(
        &mut self,
        metadata: LemonadeMetadata,
        cx: &mut Context<Self>,
    ) -> LemonadeChatActivation {
        let _phase = self.startup.phase("lemonade_metadata_ui_apply");
        self.state.embedded_lemonade = metadata.embedded;
        if self.state.embedded_lemonade.is_some() {
            self.watch_for_interrupt(cx);
        }
        let chat = prepare_lemonade_chat(
            metadata.connection.clone(),
            &metadata.catalog,
            &self.state.app_config,
            GpuResourceManager::new(),
        );
        if let Some(provider) = chat.provider.clone() {
            self.chat_panel.update(cx, |panel, cx| {
                panel.set_provider(
                    provider,
                    chat.models.clone(),
                    chat.preferred_idx,
                    chat.runtime.clone(),
                    self.state.app_config.chat.reasoning_control,
                );
                panel.begin_capability_initialization();
                cx.notify();
            });
        } else {
            self.chat_panel.update(cx, |panel, cx| {
                panel.set_connect_failed(&chat.unavailable);
                cx.notify();
            });
        }
        let mut setup = SetupPanel::new(
            metadata.connection.ownership(),
            &metadata.catalog,
            &self.state.app_config,
        )
        .with_schema_loaded(self.state.schema_loaded)
        .with_startup_timeline(self.startup.clone());
        match metadata.downloads {
            Ok(downloads) => {
                setup.set_downloads(&downloads);
                let degraded = [
                    metadata.catalog.diagnostics.health.as_deref(),
                    metadata.catalog.diagnostics.system_info.as_deref(),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>();
                if !degraded.is_empty() {
                    setup.set_busy(
                        false,
                        format!("Discovery is degraded: {}", degraded.join("; ")),
                    );
                }
            }
            Err(error) => setup.set_busy(
                false,
                format!("Inference is available, but managed downloads are unavailable: {error}"),
            ),
        }
        let setup_incomplete = !setup.is_complete();
        self.setup_panel.update(cx, |panel, cx| {
            *panel = setup;
            cx.notify();
        });
        self.setup_open |= setup_incomplete;
        if !setup_incomplete && !self.state.schema_loaded {
            self.open_world_setup(cx);
        }
        self.start_managed_baseline_provisioning(metadata.connection.clone(), cx);
        eprintln!("{LEMONADE_METADATA_READY_MESSAGE}");
        self.startup
            .milestone(StartupMilestone::LemonadeMetadataReady);
        cx.notify();
        if self
            .startup
            .should_exit_after(StartupMilestone::LemonadeMetadataReady)
        {
            cx.quit();
        }
        chat
    }

    fn apply_lemonade_activation(
        &mut self,
        activation: LemonadeActivation,
        cx: &mut Context<Self>,
    ) {
        let _phase = self.startup.phase("lemonade_activation_ui_apply");
        let LemonadeActivation {
            queue,
            hq_queue,
            mut chat,
            retrieval_status,
        } = activation;
        if chat.superseded(&self.state) {
            chat.provider = None;
            chat.unavailable = "Chat selection changed. Reconnect to refresh the catalog.".into();
        }
        let has_embedding =
            queue.has_embedding() || hq_queue.as_ref().is_some_and(|queue| queue.has_embedding());
        self.state
            .replace_embedding_queues(queue.clone(), hq_queue.clone());
        self.state.retrieval_status = retrieval_status;
        if let Some(settings) = &self.settings_view {
            settings.update(cx, |view, cx| {
                view.set_retrieval_status(self.state.retrieval_status.clone(), cx);
            });
        }
        let hq_arc = hq_queue.clone().map(Arc::new);
        self.search_panel.update(cx, |panel, _cx| {
            panel.set_queues(Some(queue.clone()), hq_queue);
        });

        if let Some(provider) = chat.provider {
            match GraphAgent::new_with_connection(
                chat.runtime.connection().clone(),
                self.state.graph.clone(),
                Arc::new(queue),
                hq_arc,
                self.state.app_config.chat.system_prompt.clone(),
            ) {
                Ok(agent) => self
                    .chat_panel
                    .update(cx, |panel, _cx| panel.set_agent(agent)),
                Err(error) => eprintln!("GraphAgent init failed: {error}"),
            }
            self.chat_panel.update(cx, |panel, _cx| {
                panel.set_provider(
                    provider,
                    chat.models,
                    chat.preferred_idx,
                    chat.runtime,
                    self.state.app_config.chat.reasoning_control,
                );
            });
        } else {
            self.chat_panel.update(cx, |panel, _cx| {
                // A late availability failure must also retire the early picker.
                panel.begin_rediscovery();
                panel.set_connect_failed(&chat.unavailable);
            });
        }
        self.chat_panel.update(cx, |panel, cx| {
            panel.finish_capability_initialization(cx);
        });
        if has_embedding {
            self.run_embedding_plan(true, cx);
        }
        self.sync_world_setup_readiness(cx);
        self.startup.milestone(StartupMilestone::StartupReady);
        cx.notify();
        if self
            .startup
            .should_exit_after(StartupMilestone::StartupReady)
        {
            cx.quit();
        }
    }
}

fn preferred_chat(
    models: &[u_forge_core::lemonade::SelectedModel],
    catalog: &LemonadeServerCatalog,
    chat: &u_forge_core::ChatConfig,
) -> (usize, Option<String>) {
    use u_forge_core::lemonade::chat_selection::{ChatPhase, recommend_chat};
    let pin = chat.active_device_config().model.as_deref();
    let recommendation =
        recommend_chat(catalog, ChatPhase::Activation, &chat.preferred_device, pin);
    let (index, fallback) = select_preferred_llm_index(
        models,
        chat.preferred_device.clone(),
        pin.or(recommendation.model),
    );
    (index, recommendation.diagnostic.or(fallback))
}

fn select_preferred_llm_index(
    models: &[u_forge_core::lemonade::SelectedModel],
    preferred_device: u_forge_core::ChatDevice,
    explicit_model: Option<&str>,
) -> (usize, Option<String>) {
    let requested = match preferred_device {
        u_forge_core::ChatDevice::Auto => None,
        u_forge_core::ChatDevice::Gpu => Some("gpu"),
        u_forge_core::ChatDevice::Npu => Some("npu"),
        u_forge_core::ChatDevice::Cpu => Some("cpu"),
    };
    let first_on_device = |device| {
        models
            .iter()
            .enumerate()
            .filter(|(_, model)| selected_model_device(model) == device)
            .min_by_key(|(_, model)| matches!(model.recipe.as_str(), "loom" | "gufo"))
            .map(|(index, _)| index)
    };
    if let Some(pin) = explicit_model
        && let Some(index) = models.iter().position(|model| model.model_id == pin)
    {
        let actual = selected_model_device(&models[index]);
        if let Some(device) = requested.filter(|&device| device != actual) {
            // Keep the saved pin intact. Prefer a runnable profile on the
            // requested device; use the pin there only if its device matches.
            let fallback = first_on_device(device).unwrap_or(index);
            let model = &models[fallback];
            return (
                fallback,
                Some(format!(
                    "configured model {pin} runs on {actual}, not the preferred device {device}; using {} on {}",
                    model.model_id,
                    selected_model_device(model)
                )),
            );
        }
        return (index, None);
    }
    let index = requested
        .and_then(first_on_device)
        .or_else(|| ["gpu", "npu", "cpu"].into_iter().find_map(first_on_device))
        .unwrap_or(0);
    let selected_device = models.get(index).map(selected_model_device);
    let diagnostic = if let Some(explicit) = explicit_model {
        Some(format!(
            "configured model {explicit} is unavailable; rebuilt the complete profile for {}",
            selected_device.unwrap_or("the available device")
        ))
    } else if let (Some(requested), Some(selected)) = (requested, selected_device) {
        (requested != selected).then(|| {
            format!(
                "preferred device {requested} is unavailable; rebuilt the complete profile for {selected}"
            )
        })
    } else {
        None
    };
    (index, diagnostic)
}

fn selected_model_device(model: &u_forge_core::lemonade::SelectedModel) -> &'static str {
    u_forge_core::lemonade::selector::chat_device_slot(&model.recipe, model.backend.as_deref())
        .unwrap_or("cpu")
}

fn chat_device_config_for_model<'a>(
    chat: &'a u_forge_core::ChatConfig,
    model: &u_forge_core::lemonade::SelectedModel,
) -> &'a u_forge_core::ChatDeviceConfig {
    match selected_model_device(model) {
        "gpu" => &chat.gpu,
        "npu" => &chat.npu,
        _ => &chat.cpu,
    }
}

async fn provision_lemonade(
    connection: Arc<u_forge_core::lemonade::LemonadeConnection>,
    config: AppConfig,
    request: SetupRequested,
    events: tokio::sync::broadcast::Sender<ManagementProgressEvent>,
    management_lock: Arc<tokio::sync::Mutex<()>>,
    embedding_ready: tokio::sync::oneshot::Sender<()>,
) -> anyhow::Result<(LemonadeServerCatalog, serde_json::Value, String)> {
    let roles = SetupRoles::from_config(&config, connection.ownership());
    let mut session = SetupSession::start(
        connection,
        events,
        management_lock,
        request.confirmed_external,
    )
    .await?;
    // A stale choice (including a newly blocked container backend) should
    // not start unrelated jobs before the operator sees the prerequisite.
    session.chat_backend(&request.chat_model, &request.preferred_device, &config)?;
    roles
        .validate_hq_request(request.high_quality_embedding)
        .map_err(anyhow::Error::msg)?;
    let mut jobs_started = 0usize;
    let mut components = initial_setup_components()
        .into_iter()
        .filter(|component| roles.includes(component.role, request.high_quality_embedding))
        .collect::<Vec<_>>();
    components.sort_by_key(|component| match component.role {
        SetupRole::StandardEmbedding => 0,
        SetupRole::HighQualityEmbedding => 1,
        SetupRole::NpuEmbedding => 2,
        SetupRole::Reranking => 3,
        SetupRole::Chat => 4,
    });
    let readiness_index = components
        .iter()
        .rposition(|component| component.is_embedding());
    let mut embedding_ready = Some(embedding_ready);
    let mut skipped_reranker = false;
    for (index, component) in components.iter().enumerate() {
        let backend = component_backend(component, &config, &session.catalog);
        if matches!(backend, ComponentBackend::UnavailableGpu) {
            skipped_reranker = true;
            continue;
        }
        let state = component_state(&session.catalog, component);
        if let u_forge_core::lemonade::SetupComponentState::Conflict(message) = &state {
            anyhow::bail!(message.clone());
        }
        let installed = match backend {
            ComponentBackend::Gpu(choice) => session.install_choice(choice, false).await?,
            ComponentBackend::Recipe(Some(recipe)) if !recipe.is_empty() => {
                let recipe = recipe.to_owned();
                let lane_device = match component.role {
                    SetupRole::StandardEmbedding => Some(config.embedding.standard.llamacpp_device),
                    SetupRole::HighQualityEmbedding => {
                        Some(config.embedding.high_quality.llamacpp_device)
                    }
                    SetupRole::Reranking => Some(config.reranking.llamacpp_device),
                    SetupRole::NpuEmbedding | SetupRole::Chat => None,
                };
                let preference = match lane_device {
                    Some(u_forge_core::LlamaCppDevice::Cpu) => vec!["cpu".to_string()],
                    Some(u_forge_core::LlamaCppDevice::Gpu) => {
                        let mut preference = config.models.gpu_backend_preference(&session.catalog);
                        if config.chat.retrieval_preference().is_none() {
                            preference.push("cpu".to_string());
                        }
                        preference
                    }
                    Some(u_forge_core::LlamaCppDevice::Disabled) => Vec::new(),
                    None => Vec::new(),
                };
                session.ensure_backend(&recipe, &preference, false).await?
            }
            _ => false,
        };
        if installed {
            request.chat_model.validate(&session.catalog)?;
        }
        if session.pull_component(component, false).await? {
            request.chat_model.validate(&session.catalog)?;
            jobs_started += 1;
        }
        if Some(index) == readiness_index
            && let Some(sender) = embedding_ready.take()
        {
            let _ = sender.send(());
        }
    }

    if session
        .prepare_chat(&request.chat_model, &request.preferred_device, &config)
        .await?
    {
        jobs_started += 1;
    }
    let downloads = session.manager.downloads().await?;
    let refreshed = session.catalog;
    let message = if skipped_reranker {
        format!("Completed {jobs_started} model download(s). GPU reranking unavailable; skipped.")
    } else if jobs_started == 0 {
        "Selections saved; all selected models are already downloaded.".to_string()
    } else {
        format!("Completed {jobs_started} model download(s). The setup catalog is current.")
    };
    Ok((refreshed, downloads, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected(
        id: &str,
        recipe: &str,
        backend: Option<&str>,
    ) -> u_forge_core::lemonade::SelectedModel {
        u_forge_core::lemonade::SelectedModel {
            model_id: id.to_string(),
            recipe: recipe.to_string(),
            backend: backend.map(ToString::to_string),
            load_opts: u_forge_core::ModelLoadOptions::default(),
            quality_tier: u_forge_core::lemonade::QualityTier::NotApplicable,
            checkpoint: id.to_string(),
            max_context_window: None,
            tool_capable: true,
            reasoning_capable: false,
            diagnostics: Vec::new(),
        }
    }

    #[test]
    fn activation_uses_only_runnable_amd_chat_models_with_gpu_sampling() {
        use u_forge_core::lemonade::{CatalogModel, InstalledBackend, system_info::AmdDevices};
        let mut config = AppConfig::default();
        config.chat.gpu.temperature = Some(0.25);
        config.chat.cpu.temperature = Some(0.8);
        let mut catalog = LemonadeServerCatalog {
            amd_devices: AmdDevices::from_system_info(&serde_json::json!({"devices":{
                "amd_npu":{"available":true,"family":"XDNA2"},
                "amd_gpu":[{"available":true,"family":"gfx1151"}]
            }})),
            ..Default::default()
        };
        for (recipe, backend, id) in [
            ("llamacpp", "cpu", "old-pin"),
            ("loom", "hrx", "gemma-4-E4B-it-Loom"),
            ("gufo", "rocm", "Qwen4-35B-A3B-Gufo"),
        ] {
            catalog.models.push(CatalogModel {
                id: id.into(),
                recipe: recipe.into(),
                downloaded: true,
                labels: ["chat".into()].into_iter().collect(),
                ..Default::default()
            });
            catalog.backends.push(InstalledBackend {
                recipe: recipe.into(),
                backend: backend.into(),
                state: "installed".into(),
                ..Default::default()
            });
        }
        let activation = |catalog: &LemonadeServerCatalog, config: &AppConfig| {
            let connection =
                Arc::new(LemonadeConnection::external("http://127.0.0.1:1/v1").unwrap());
            let chat =
                prepare_lemonade_chat(connection, catalog, config, GpuResourceManager::new());
            chat.models[chat.preferred_idx].clone()
        };
        // Installed AMD software is not evidence of usable AMD hardware.
        for (devices, backend, temperature) in [
            (
                serde_json::json!({"nvidia_gpu":[{"available":true}]}),
                "cuda",
                0.25,
            ),
            (
                serde_json::json!({"amd_gpu":[{"available":true}]}),
                "cpu",
                0.8,
            ),
            (serde_json::json!({"cpu":{"available":true}}), "cpu", 0.8),
        ] {
            let mut other = catalog.clone();
            other.amd_devices =
                AmdDevices::from_system_info(&serde_json::json!({"devices":devices}));
            other.backends[0].backend = backend.into();
            let profile = activation(&other, &config);
            assert_eq!(profile.recipe, "llamacpp");
            assert_eq!(profile.backend.as_deref(), Some(backend));
            assert_eq!(profile.sampling.temperature, Some(temperature));
        }
        config.lemonade.hardware_profile_initialized = false;
        catalog.backends[1].state = "action_required".into();
        catalog.backends[2].state = "action_required".into();
        assert!(config.initialize_hardware_profile(&catalog));
        assert_eq!(activation(&catalog, &config).model_id, "old-pin");
        catalog.backends[1].state = "installed".into();
        catalog.backends[2].state = "installed".into();
        let selected = activation(&catalog, &config);
        assert_eq!(selected.model_id, "Qwen4-35B-A3B-Gufo");
        assert_eq!(selected.recipe, "gufo");
        assert_eq!(selected.backend, None);
        assert_eq!(selected.sampling.temperature, Some(0.25));
        catalog.models[2].downloaded = false;
        let selected = activation(&catalog, &config);
        assert_eq!(selected.recipe, "loom");
        assert_eq!(selected.sampling.temperature, Some(0.25));
        assert!(
            selected
                .effective_limits
                .unwrap()
                .diagnostics
                .iter()
                .any(|d| d.contains("not downloaded"))
        );
        catalog.backends[1].state = "installable".into();
        assert_eq!(activation(&catalog, &config).model_id, "old-pin");
        catalog.models[2].downloaded = true;
        config.chat.gpu.model = Some("old-pin".into());
        assert_eq!(activation(&catalog, &config).model_id, "old-pin");
        config.chat.preferred_device = u_forge_core::ChatDevice::Cpu;
        let selected = activation(&catalog, &config);
        assert_eq!(selected.model_id, "old-pin");
        assert_eq!(selected.sampling.temperature, Some(0.8));

        // A legacy conflicting pin must not silently move CPU chat to GPU.
        config.chat.cpu.model = Some("Qwen4-35B-A3B-Gufo".into());
        for cpu_available in [true, false] {
            catalog.models[0].downloaded = cpu_available;
            let profile = activation(&catalog, &config);
            let (id, temp) = if cpu_available {
                ("old-pin", 0.8)
            } else {
                ("Qwen4-35B-A3B-Gufo", 0.25)
            };
            assert_eq!(profile.model_id, id);
            assert_eq!(profile.sampling.temperature, Some(temp));
            assert!(
                profile
                    .effective_limits
                    .unwrap()
                    .diagnostics
                    .iter()
                    .any(|d| d
                        .contains("Qwen4-35B-A3B-Gufo runs on gpu, not the preferred device cpu")
                        && d.contains(&format!("using {id} on ")))
            );
        }
    }

    #[test]
    fn preferred_npu_keeps_shared_device_available_for_gpu_selection() {
        let connection = Arc::new(LemonadeConnection::external("http://127.0.0.1:1/v1").unwrap());
        let manager = GpuResourceManager::new();
        let npu = selected("npu", "flm", None);
        let picker = picker_provider(&connection, Some(&npu), manager.clone()).unwrap();
        assert!(Arc::ptr_eq(&manager, picker.gpu.as_ref().unwrap()));
    }

    #[test]
    fn preferred_device_selects_a_coherent_profile_and_reports_fallback() {
        let models = vec![
            selected("gpu", "llamacpp", Some("vulkan")),
            selected("npu", "flm", None),
            selected("cpu", "llamacpp", Some("cpu")),
        ];
        assert_eq!(
            select_preferred_llm_index(&models, u_forge_core::ChatDevice::Npu, None).0,
            1
        );
        let (index, diagnostic) =
            select_preferred_llm_index(&models[..1], u_forge_core::ChatDevice::Npu, None);
        assert_eq!(index, 0);
        assert!(diagnostic.unwrap().contains("rebuilt the complete profile"));
    }

    #[test]
    fn model_picker_profiles_use_their_own_device_sampling() {
        let mut chat = u_forge_core::ChatConfig::default();
        chat.gpu.temperature = Some(0.1);
        chat.npu.temperature = Some(0.2);
        chat.cpu.temperature = Some(0.3);
        assert_eq!(
            chat_device_config_for_model(&chat, &selected("gpu", "llamacpp", Some("vulkan")))
                .temperature,
            Some(0.1)
        );
        assert_eq!(
            chat_device_config_for_model(&chat, &selected("npu", "flm", None)).temperature,
            Some(0.2)
        );
        assert_eq!(
            chat_device_config_for_model(&chat, &selected("cpu", "llamacpp", Some("cpu")))
                .temperature,
            Some(0.3)
        );
    }

    #[test]
    fn hq_selection_never_suppresses_the_standard_embedding_provider() {
        let mut standard = selected("standard", "llamacpp", Some("vulkan"));
        standard.quality_tier = QualityTier::Standard;
        let mut hq = selected("hq", "llamacpp", Some("vulkan"));
        hq.quality_tier = QualityTier::High;

        let models = [hq, standard];
        let selected = standard_embedding_models(&models)
            .map(|model| model.model_id.as_str())
            .collect::<Vec<_>>();

        assert_eq!(selected, ["standard"]);
    }
}
