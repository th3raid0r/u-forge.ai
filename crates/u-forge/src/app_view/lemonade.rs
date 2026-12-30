//! Lemonade discovery, setup management, capability activation, and model
//! selection for [`AppView`]. The root view continues to own lifecycle state
//! and every GPUI task; this module only makes that existing boundary visible.

use super::*;
use crate::setup_panel::{ComponentBackend, SetupRoles, component_backend};

mod live;
mod manual;
mod on_use;
mod repair;
pub(super) use on_use::Routes;
mod provisioning;
pub(super) use provisioning::AcquisitionReview;
use provisioning::{Demand, Discovery, Inventory, SetupSession};
use u_forge_core::{
    EmbeddingTarget,
    lemonade::{
        ProviderSlot, SelectedModel,
        catalog::RemoteRoute,
        chat_selection::ChatProfile,
        selector::retrieval::{RetrievalPlan, Skip},
        topology::InventoryStatus,
    },
};

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod saved_macros;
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
    routes: Routes,
    queue: u_forge_core::queue::InferenceQueue,
    hq_queue: Option<u_forge_core::queue::InferenceQueue>,
    chat: LemonadeChatActivation,
    retrieval_status: Option<String>,
}

#[derive(Clone)]
struct LemonadeChatActivation {
    observed_at: Option<std::time::Instant>,
    profile: Option<ChatProfile>,
    acquiring: Option<ChatProfile>,
    provider: Option<LemonadeChatProvider>,
    models: Vec<AvailableModel>,
    preferred_idx: usize,
    unavailable: String,
    runtime: Arc<LemonadeRuntime>,
}

impl LemonadeChatActivation {
    fn remote(&self) -> Option<&RemoteRoute> {
        self.provider.as_ref()?.remote_route()
    }

    fn expected_profile(&self) -> Option<&ChatProfile> {
        self.acquiring.as_ref().or(self.profile.as_ref())
    }

    // Only a newer observation can revoke the launch selection. Never
    // redirect an already queued turn to a different model or checkpoint.
    fn superseded(&self, state: &AppState) -> bool {
        let Some(catalog) = &state.lemonade_catalog else {
            return false;
        };
        catalog.base_url != self.runtime.connection().api_base()
            || (catalog.topology().snapshot_started_at() > self.observed_at
                && (state.catalog_chat_profile != self.profile
                    || self
                        .remote()
                        .is_some_and(|r| !catalog.remote_chats.contains(r))))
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

/// Retry only the read, never the surrounding provisioning or turn. A
/// healthy service can legitimately have no models on first connection.
pub(super) async fn read_inventory(
    connection: Arc<LemonadeConnection>,
    expect_models: bool,
) -> anyhow::Result<LemonadeServerCatalog> {
    let first = LemonadeServerCatalog::discover_with_connection(connection.clone()).await;
    if first.as_ref().is_ok_and(|catalog| {
        catalog.diagnostics.system_info.is_none()
            && !(catalog.backends.is_empty()
                && catalog.topology().inventory_status() == InventoryStatus::Missing)
            && (!expect_models || !catalog.models.is_empty())
    }) {
        return first;
    }
    tracing::debug!("Confirming incomplete Lemonade inventory");
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    LemonadeServerCatalog::discover_with_connection(connection).await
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
            read_inventory(catalog_connection, false).await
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

pub(crate) fn enable_hq_device(config: &mut AppConfig, catalog: Option<&LemonadeServerCatalog>) {
    use u_forge_core::LlamaCppDevice;
    if config.embedding.high_quality.llamacpp_device != LlamaCppDevice::Disabled {
        return;
    }
    let gpu = catalog.is_some_and(|catalog| {
        select_setup_backend(
            catalog,
            "llamacpp",
            &config.models.gpu_backend_preference(catalog),
        )
        .is_some()
    });
    config.embedding.high_quality.llamacpp_device = if gpu && !config.chat.mode().defers_gpu() {
        LlamaCppDevice::Gpu
    } else {
        LlamaCppDevice::Cpu
    };
}

/// Activation waits for this registration even if another route is runnable.
/// The Assistant picker must not offer that fallback as a no-download pin.
fn pending_chat_download<'a>(
    connection: &LemonadeConnection,
    catalog: &LemonadeServerCatalog,
    profiles: &'a ChatProfiles,
) -> Option<&'a ChatProfile> {
    profiles.configured_target().filter(|target| {
        connection.ownership() == LemonadeOwnership::Embedded
            && catalog
                .models
                .iter()
                .any(|m| m.id == target.model && !m.downloaded)
    })
}

/// Build chat-facing catalog/profile state without loading a model. This is
/// deliberately synchronous so the Assistant chrome is usable as soon as
/// metadata arrives, while embedding and reranking providers continue loading.
fn prepare_lemonade_chat(
    connection: Arc<LemonadeConnection>,
    catalog: &LemonadeServerCatalog,
    app_config: &AppConfig,
) -> LemonadeChatActivation {
    let selector = ModelSelector::new(catalog, &app_config.models, &app_config.embedding);
    let mode = app_config.chat.mode();
    let profiles = ChatProfiles::from_catalog(catalog, app_config);
    let selection = profiles.resolve(mode, &app_config.chat);
    // Do not bind a queued cold turn to a downloaded fallback when its
    // preferred registration is eligible and about to be pulled.
    let acquiring = pending_chat_download(&connection, catalog, &profiles).cloned();
    let profile = selection.profile.filter(|_| acquiring.is_none()).cloned();
    let remote = catalog.remote_route(&app_config.chat);
    let selected = remote.map(RemoteRoute::selected_model).or_else(|| {
        profile
            .as_ref()
            .and_then(|profile| profile.selected_model(&selector))
    });
    let diagnostic = if remote.is_some() {
        "Remote via Lemonade. Messages and tool results may leave the server."
    } else if acquiring.is_some() {
        "Configured chat weights unavailable. Check Downloads or send to retry."
    } else if profile.is_some() && selected.is_none() {
        "Chat profile changed. Reconnect to refresh the catalog."
    } else {
        selection.reason
    };
    let selection_diagnostic = format!("{}: {diagnostic}", mode.label());
    let models = selected
        .iter()
        .filter_map(|selected| {
            let device_config = if remote.is_some() {
                Default::default()
            } else {
                chat_device_config_for_model(&app_config.chat, selected).clone()
            };
            let configured_generation = device_config
                .max_tokens
                .map(|value| value as usize)
                .unwrap_or(app_config.chat.response_reserve);
            let mut effective_limits = selected
                .reconcile_chat_limits(configured_generation, configured_generation)
                .map_err(|error| tracing::warn!(%error, "chat context is unusable"))
                .ok()?;
            let agent_budget = app_config
                .chat
                .agent
                .reconcile(effective_limits.context)
                .ok()?;
            effective_limits
                .diagnostics
                .push(selection_diagnostic.clone());
            let mut model = AvailableModel::from(selected);
            if remote.is_none() {
                model.logical = profile.as_ref().map(|p| p.logical.clone());
            }
            model.base_name = profile
                .as_ref()
                .and_then(|p| {
                    catalog.logical_model(
                        u_forge_core::lemonade::Capability::TextGeneration,
                        p.logical.as_str(),
                    )
                })
                .map(|choice| choice.display_name.to_owned());
            Some(model.with_chat_profile(
                device_config,
                Some(effective_limits),
                app_config.chat.max_tool_turns,
                agent_budget,
            ))
        })
        .collect::<Vec<_>>();
    let provider = if models.is_empty() {
        None
    } else if app_config.chat.remote_chat.is_some() {
        LemonadeChatProvider::remote(connection.clone(), catalog, &app_config.chat)
    } else {
        picker_provider(&connection, selected.as_ref())
    };
    LemonadeChatActivation {
        observed_at: catalog.topology().snapshot_started_at(),
        profile,
        acquiring,
        provider,
        models,
        preferred_idx: 0,
        unavailable: selection_diagnostic,
        runtime: Arc::new(LemonadeRuntime::from_connection(connection)),
    }
}

// Carry the exact metadata-ready picker across provider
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
        RetrievalPlan::for_indexing(&catalog, &app_config, graph)
            .ok_or_else(|| anyhow::anyhow!("No compatible retrieval plan"))?
    };
    let mut build_specs = Vec::new();
    // No speculative alternatives. A catalog-loaded ID is not a live
    // profile, and legacy weights are not placement evidence.
    if let Ok(model) = &plan.standard {
        build_specs.push((model.clone(), Capability::Embedding, 1));
    }
    if let Ok(model) = &plan.rerank {
        build_specs.push((model.clone(), Capability::Reranking, 1));
    }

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
                &[],
            )
            .await
        };
        match result {
            Ok(provider) => {
                if let ProviderSlot::Embedding(embedding) = &provider.provider
                    && let Err(reason) = plan.confirm_repair_target(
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
            .with_standard_companion(plan.standard_companion.clone())
            .with_config((*app_config).clone())
            .build()
    };
    tracing::debug!(
        embedding_workers = queue.embedding_worker_count(),
        "Standard inference queue ready"
    );

    let mut hq_failure = None;
    let hq_queue = if let Ok(model) = &plan.hq
        && queue.has_embedding()
    {
        let _phase = startup.phase("hq_inference_queue_build");
        // Keep the existing HQ builder (including its capacity checks). It
        // selects the first configured HQ registration. Project that one ID
        // into a temporary preference order; never change the saved profile.
        let mut hq_config = (*app_config).clone();
        hq_config
            .models
            .embedding_model_preferences
            .insert(0, model.model_id.clone());
        build_hq_embed_queue_with_connection(&catalog, &hq_config, connection)
            .await
            .filter(|queue| {
                hq_failure = plan
                    .confirm_repair_target(EmbeddingTarget::HighQuality, queue.embedding_space())
                    .err();
                hq_failure.is_none()
            })
    } else {
        None
    };
    let retrieval_status = Some({
        let standard = route_status(&plan.standard, queue.has_embedding(), standard_failure);
        let hq = if app_config.embedding.high_quality_embedding
            && catalog.capacity_for("embedding") < 2
            && !matches!(plan.hq, Err(Skip::Disabled | Skip::DeferredGpu))
        {
            "needs max_loaded_models ≥ 2; save a higher managed limit or update the external server"
                .to_string()
        } else if !queue.has_embedding() && plan.hq.is_ok() {
            "waiting for compatible standard indexing".to_string()
        } else {
            route_status(&plan.hq, hq_queue.is_some(), hq_failure)
        };
        let rerank = route_status(&plan.rerank, queue.has_reranking(), None);
        let mut status = format!(
            "{} · Standard: {standard}. HQ indexing and search: {hq}. Reranking: {rerank}.",
            plan.mode.label()
        );
        if matches!(plan.hq, Err(Skip::DeferredGpu))
            && let Ok(stats) = graph.get_stats()
        {
            status.push_str(&format!(" At activation: {}/{} chunks with HQ vectors. HQ indexing will resume when the model is available.", stats.embedded_hq_count, stats.chunk_count));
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
    let mut routes = Routes::new(&chat, &plan);
    routes.retain_active(
        queue.has_embedding(),
        hq_queue.is_some(),
        queue.has_reranking(),
    );
    Ok(LemonadeActivation {
        routes,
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

fn picker_provider(
    connection: &Arc<LemonadeConnection>,
    preferred: Option<&u_forge_core::lemonade::SelectedModel>,
) -> Option<LemonadeChatProvider> {
    preferred
        .map(|model| LemonadeChatProvider::from_connection(connection.clone(), &model.model_id))
}

impl AppView {
    // Recover a disconnected observer without replacing drafts or blocking navigation.
    pub(crate) fn refresh_downloads_on_open(&self, cx: &mut Context<Self>) {
        let Some(connection) = self.state.lemonade_connection.clone() else {
            return;
        };
        let generation = self.lemonade_init_generation;
        let revision = self
            .setup_panel
            .update(cx, |panel, _| panel.begin_download_refresh());
        let rt = self.state.tokio_rt.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    rt.block_on(async { LemonadeManagement::new(connection).downloads().await })
                })
                .await;
            this.update(cx, |view, cx| {
                if generation == view.lemonade_init_generation {
                    view.setup_panel.update(cx, |panel, cx| {
                        panel.finish_download_refresh(revision, result);
                        cx.notify();
                    });
                }
            })
            .ok();
        })
        .detach();
    }

    /// Read-only: a recheck cannot switch the running generation.
    pub(crate) fn do_refresh_lemonade_setup(&mut self, cx: &mut Context<Self>) {
        let Some(connection) = self.state.lemonade_connection.clone() else {
            self.setup_panel.update(cx, |panel, cx| {
                panel.set_busy(false, "Offline. Use Connect in Assistant to retry.");
                cx.notify();
            });
            return;
        };
        let generation = self.lemonade_init_generation;
        let had_models = self.had_models();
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
                        let catalog = read_inventory(connection.clone(), had_models).await?;
                        let downloads = LemonadeManagement::new(connection).downloads().await;
                        Ok::<_, anyhow::Error>((catalog, downloads))
                    })
                })
                .await;
            this.update(cx, |view, cx| match result {
                _ if generation!=view.lemonade_init_generation => {},
                Ok((catalog, downloads)) => {
                    let catalog = view.publish_catalog(catalog, cx);

                    view.setup_panel.update(cx, |panel, cx| {
                        panel.refresh_catalog(&catalog);
                        let complete = panel.is_complete();
                        let status = match downloads {
                            Ok(value) => {
                                panel.set_downloads(&value);
                                if let Some(error) = &catalog.diagnostics.system_info {
                                    format!("Cannot recheck backend prerequisites: {error}")
                                } else if catalog.diagnostics.health.is_some() {
                                    "Inventory refreshed. Health unavailable; check the service and retry.".to_owned()
                                } else if complete {
                                    "Required components available. Loading is checked on use.".to_owned()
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
        if self.profile_pending {
            self.setup_panel.update(cx, |panel, cx| {
                panel.set_busy(
                    false,
                    "Wait for the saved profile before installing an engine.",
                );
                cx.notify();
            });
            return;
        }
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
        self.setup_installing = true;
        self.setup_panel.update(cx, |panel, cx| {
            panel.set_busy(true, format!("Installing backend {label}…"));
            cx.notify();
        });
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    tokio_rt.block_on(async move {
                        let mut session = SetupSession::start(connection, events, management_lock, request.confirmed_external, Discovery::Backend).await?;
                        session.ensure_backend(&request.recipe, &[request.backend], false).await?;
                        let downloads = session.manager.downloads().await;
                        let catalog = session.catalog;
                        Ok::<_, anyhow::Error>((catalog, downloads))
                    })
                })
                .await;
            this.update(cx, |view, cx| {
                let result = result.map(|(catalog, downloads)| (view.publish_catalog(catalog, cx), downloads));
                view.finish_install(result.is_ok(), cx);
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
        let generation = self.lemonade_init_generation;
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
                        let catalog = match request.operation {
                            SetupDownloadOperation::Control(action) => {
                                // Pause/cancel must be able to interrupt an SSE stream.
                                // Serialize removal with new local jobs.
                                let _guard =
                                    if action == u_forge_core::lemonade::DownloadAction::Remove {
                                        Some(management_lock.lock_owned().await)
                                    } else {
                                        None
                                    };
                                let jobs = crate::setup_panel::parse_download_jobs(
                                    &manager.downloads().await?,
                                )?;
                                anyhow::ensure!(
                                    jobs.iter()
                                        .any(|job| job.id == request.job_id && job.allows(action)),
                                    "Job changed; recheck Downloads"
                                );
                                manager
                                    .control_download(
                                        &request.job_id,
                                        action,
                                        request.confirmed_external,
                                    )
                                    .await?;
                                None
                            }
                            SetupDownloadOperation::Retry => {
                                let mut session = SetupSession::start(
                                    connection,
                                    events,
                                    management_lock,
                                    request.confirmed_external,
                                    Discovery::Backend,
                                )
                                .await?;
                                session.retry(&request.job_id).await?;
                                Some(session.catalog)
                            }
                        };
                        Ok::<_, anyhow::Error>((catalog, manager.downloads().await?))
                    })
                })
                .await;
            this.update(cx, |view, cx| {
                if generation != view.lemonade_init_generation {
                    return;
                }
                let recheck = matches!(result, Ok((Some(_), _)));
                let result = result.map(|(catalog, downloads)| {
                    (
                        catalog.map(|catalog| view.publish_catalog(catalog, cx)),
                        downloads,
                    )
                });
                view.setup_panel.update(cx, |panel, cx| {
                    match result {
                        Ok((catalog, downloads)) => {
                            if let Some(catalog) = catalog {
                                panel.refresh_catalog(&catalog);
                            }
                            panel.set_downloads(&downloads);
                            panel.set_busy(false, "Download action accepted by Lemonade.");
                        }
                        Err(error) => {
                            panel.set_busy(false, format!("Download action failed: {error}"));
                        }
                    }
                    cx.notify();
                });
                if recheck {
                    view.check_demand(Some(true), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Release any Save waiting on installation, including external discovery
    /// which doesn't take the management lock. Otherwise refresh the live
    /// profile without authorizing a second acquisition.
    fn finish_install(&mut self, rediscover: bool, cx: &mut Context<Self>) {
        self.setup_installing = false;
        if rediscover && !self.profile_pending {
            self.profile_discovery_only = true;
            self.restart_live_profile(cx);
        }
        self.advance_live_profile(cx);
    }

    pub(crate) fn do_provision_lemonade(
        &mut self,
        request: SetupRequested,
        cx: &mut Context<Self>,
    ) {
        if self.profile_pending {
            self.setup_panel.update(cx, |panel, cx| {
                panel.set_busy(false, "Wait for the saved profile before provisioning.");
                cx.notify();
            });
            return;
        }
        if self.chat_panel.read(cx).has_active_run() {
            let message = "Wait for the active chat to finish before saving Setup.";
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
        let backend_editor = self
            .settings_view
            .as_ref()
            .filter(|settings| settings.read(cx).backend)
            .cloned();
        let mut next_config = backend_editor.as_ref().map_or_else(
            || self.saved_settings().clone(),
            |settings| settings.read(cx).candidate(self.saved_settings(), true),
        );
        if let Err(message) = SetupRoles::from_config(&next_config, connection.ownership())
            .validate_hq_request(request.high_quality_embedding)
        {
            self.setup_panel.update(cx, |panel, cx| {
                panel.set_busy(false, message);
                cx.notify();
            });
            return;
        }
        let save = (|| -> anyhow::Result<()> {
            let selected = self
                .setup_panel
                .read(cx)
                .validate_choice(&catalog)
                .map_err(anyhow::Error::msg)?;
            anyhow::ensure!(
                selected == request.chat_model && connection.api_base() == catalog.base_url,
                "Chat selection changed. Recheck Setup."
            );
            // Remote consent changes must pass through ordinary Backend Save.
            let saved = &self.saved_settings().chat;
            anyhow::ensure!(
                next_config.chat.remote_chat.is_none()
                    && saved.remote_chat.is_none()
                    && next_config.chat.local_models_only == saved.local_models_only,
                "Save chat policy changes and choose Auto or a local model in Backend Settings before provisioning."
            );
            next_config.embedding.high_quality_embedding = request.high_quality_embedding;
            next_config.chat.preferred_device = request.preferred_device.clone();
            next_config.chat.reasoning_control = request.reasoning_control;
            if let Some(pin) = &request.chat_pin {
                next_config.chat.active_device_config_mut().model = Some(pin.clone());
            }
            // A profile edited in this tab is a single save. An unchanged
            // profile only needs Setup's narrow, locked provisioning write.
            if backend_editor
                .as_ref()
                .is_some_and(|s| s.read(cx).is_dirty())
            {
                if let Some(settings) = &backend_editor {
                    settings
                        .read(cx)
                        .validate_setup_draft(self.saved_settings(), &catalog)
                        .map_err(anyhow::Error::msg)?;
                }
                next_config = self
                    .saved_settings()
                    .persist_backend_profiles(&next_config.backend_profiles())?;
            } else {
                self.saved_settings().persist_lemonade_setup(
                    request.high_quality_embedding,
                    request.preferred_device.clone(),
                    request.chat_pin.as_deref(),
                    request.reasoning_control,
                )?;
            }
            self.saved_config = Some(next_config.clone());
            self.setup_installing = true;
            if let Some(settings) = backend_editor {
                settings.update(cx, |settings, cx| {
                    settings.mark_saved(next_config.clone(), "Settings saved.".into(), cx);
                });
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

        let tokio_rt = self.state.tokio_rt.clone();
        let events = self.state.management_events.clone();
        let management_lock = self.state.management_lock.clone();

        self.setup_panel.update(cx, |panel, cx| {
            panel.set_busy(true, "Starting server-owned provisioning jobs…");
            cx.notify();
        });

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
                if succeeded {
                    view.state.management_status = Some("Provisioning complete.".into());
                } else if let Err(error) = result {
                    view.state.management_status = Some(format!("Provisioning failed: {error}"));
                }
                // The profile was saved even if installation failed partway.
                view.finish_install(true, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn do_init_lemonade(&mut self, cx: &mut Context<Self>) {
        // Also guard manual reconnects, not just the initial discovery.
        #[cfg(any(test, feature = "ui-driver"))]
        if cx.has_global::<crate::GraphOnlyDriver>() {
            if !self.state.schema_loaded {
                self.open_world_setup(cx);
            }
            return;
        }
        if self.profile_pending {
            return;
        }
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
                        if view.profile_pending {
                            view.advance_live_profile(cx);
                            return;
                        }
                        view.setup_panel.update(cx, |panel, cx| {
                            panel.set_busy(
                                false,
                                "Discovery failed. Check Lemonade, then use Connect in Assistant.",
                            );
                            cx.notify();
                        });
                        let reason = format!("{error}. Use Connect to retry.");
                        if view.managed_bootstrap()
                            && onboarding::needs_starter_defaults(&view.state.app_config)
                        {
                            // A search or unsent turn may have requested this
                            // discovery. Release them just like any failed demand.
                            view.fail_demand(&reason, cx);
                            view.lemonade_init_state = LemonadeInitState::Failed;
                        } else {
                            view.chat_panel.update(cx, |panel, cx| {
                                panel.set_connect_failed(&reason);
                                cx.notify();
                            });
                        }
                        if !view.state.schema_loaded && !view.first_run {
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
            let Ok(Some((catalog, app_config, pending, onboarding, queued_hq))) =
                this.update(cx, |view, cx| {
                    if view.lemonade_init_generation != generation {
                        return None;
                    }
                    view.state.lemonade_connection = Some(metadata.connection.clone());
                    Some((
                        view.publish_catalog(metadata.catalog, cx),
                        view.state.app_config.clone(),
                        view.saved_config.is_some(),
                        // World creation and first successful hardware discovery
                        // can be separated by a reconnect or an app restart.
                        view.first_run
                            || onboarding::needs_starter_defaults(&view.state.app_config),
                        view.bootstrap.hq_after_discovery,
                    ))
                })
            else {
                return;
            };
            metadata.catalog = catalog;
            let mut effective_config = (*app_config).clone();
            let profile_changed = effective_config.initialize_hardware_profile(&metadata.catalog);
            if onboarding
                && profile_changed
                && !pending
                && metadata.connection.ownership() == LemonadeOwnership::Embedded
                && onboarding::needs_starter_defaults(&app_config)
            {
                // Hardware support for HQ is not a request for the extra pass.
                effective_config.embedding.high_quality_embedding =
                    app_config.embedding.high_quality_embedding || queued_hq;
                // Resolve a deferred opt-in in the same activation. A second
                // profile switch would retire the search that triggered recovery.
                if queued_hq {
                    enable_hq_device(&mut effective_config, Some(&metadata.catalog));
                }
                onboarding::select_starter_chat(&metadata.catalog, &mut effective_config);
            }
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
            let mut config_for_ui = effective_config.clone();
            let Ok(Some(chat)) = this.update(cx, move |view: &mut AppView, cx| {
                if view.lemonade_init_generation != generation {
                    return None;
                }
                // A request-only Save does not supersede discovery. Rebase its
                // settings over this earlier metadata snapshot before publishing.
                if !Arc::ptr_eq(&app_config, &view.state.app_config) {
                    let active = &view.state.app_config;
                    let next = Arc::make_mut(&mut config_for_ui);
                    crate::settings_view::copy_chat_request_options(&mut next.chat, &active.chat);
                    crate::settings_view::copy_assistant_settings(&mut next.chat, &active.chat);
                    if active.inactive_backend.is_some() {
                        next.custom_hardware_profile = active.custom_hardware_profile;
                        next.inactive_backend.clone_from(&active.inactive_backend);
                        next.chat.routing_preference = active.chat.routing_preference;
                    }
                }
                if profile_changed {
                    view.bootstrap.hq_after_discovery = false;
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
                view.sync_document_search_config(cx);
                let chat = view.apply_lemonade_metadata(metadata_for_ui, cx);
                view.lemonade_init_state = LemonadeInitState::CapabilitiesLoading;
                Some(chat)
            }) else {
                return;
            };
            if startup.should_exit_after(StartupMilestone::LemonadeMetadataReady) {
                return;
            }

            let mut chat = chat;
            if metadata.connection.ownership() == LemonadeOwnership::Embedded {
                let Ok(Some(demand)) = this.update(cx, |view, cx| {
                    if view.retire_startup_for_save(cx) {
                        return None;
                    }
                    // Seed once from startup policy. Reconnects and subsequent
                    // discovery must never approve a rejected replacement.
                    // Degraded first discovery has no starter target to freeze yet.
                    if view.profile_review.is_none()
                        && !onboarding::needs_starter_defaults(&effective_config)
                    {
                        view.profile_review = Some(Arc::new(AcquisitionReview::capture(
                            &metadata.catalog,
                            &effective_config,
                        )));
                    }
                    Some(view.demand(metadata.connection.clone()))
                }) else {
                    return;
                };
                let config = effective_config.clone();
                let rt = tokio_rt.clone();
                let (send, receive) = tokio::sync::oneshot::channel();
                let signal = onboarding.then_some(send);
                let acquisition = cx.background_executor().spawn(async move {
                    rt.block_on(demand.reconcile_with_standard(&config, signal))
                });
                // Keep the acquisition running while Standard indexes the new
                // graph. A completed acquisition can use the final activation.
                if onboarding
                    && let Ok(catalog) = receive.await
                    && !acquisition.is_ready()
                {
                    let ready = this.update(cx, |view, cx| {
                        if view.lemonade_init_generation != generation || view.profile_pending {
                            return None;
                        }
                        let current = view.publish_catalog(catalog, cx);
                        view.setup_panel.update(cx, |panel, cx| {
                            panel.refresh_catalog(&current);
                            cx.notify();
                        });
                        cx.notify();
                        Some(current)
                    });
                    if let Ok(Some(catalog)) = ready {
                        let mut config = (*effective_config).clone();
                        config.embedding.high_quality_embedding = false;
                        config.chat.rerank = false;
                        let rt = tokio_rt.clone();
                        let graph = graph.clone();
                        let early_chat = chat.clone();
                        let early = cx
                            .background_executor()
                            .spawn(async move {
                                rt.block_on(activate_lemonade_capabilities(
                                    early_chat,
                                    catalog,
                                    Arc::new(config),
                                    &graph,
                                    StartupTimeline::default(),
                                ))
                            })
                            .await;
                        if let Ok(early) = early
                            && early.queue.has_embedding()
                        {
                            this.update(cx, |view, cx| {
                                if view.lemonade_init_generation == generation
                                    && !view.profile_pending
                                {
                                    view.bootstrap.standard =
                                        early.routes.standard_model().map(str::to_owned);
                                    view.state.replace_embedding_queues(early.queue, None);
                                    if view.state.schema_loaded {
                                        view.dispatch_embedding_plan(true, cx);
                                    }
                                    cx.notify();
                                }
                            })
                            .ok();
                        }
                    }
                }
                let result = acquisition.await;
                let Ok(Some(catalog)) = this.update(cx, |view, cx| {
                    if view.lemonade_init_generation != generation {
                        return None;
                    }
                    if view.retire_startup_for_save(cx) {
                        return None;
                    }
                    match result {
                        Ok(inventory) => Some(view.publish_inventory(inventory, cx)),
                        Err(_) => {
                            view.acquisition_issues = vec![
                                "Acquisition failed; check Backend Settings and retry.".into(),
                            ];
                            Some(metadata.catalog.clone())
                        }
                    }
                }) else {
                    return;
                };
                metadata.catalog = catalog;
                chat = prepare_lemonade_chat(
                    metadata.connection.clone(),
                    &metadata.catalog,
                    &effective_config,
                );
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
                if !view.chat_panel.read(cx).has_active_run() && view.retire_startup_for_save(cx) {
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
                        view.resume_demand(cx);
                        cx.notify();
                    }
                }
                view.apply_queued_hq(cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn apply_queued_hq(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.bootstrap.hq_changed) {
            return;
        }
        if let Some(catalog) = self.chat_catalog() {
            let review = AcquisitionReview::capture(catalog, self.saved_settings());
            self.request_live_profile(review, cx);
            // If the first attempt failed, the HQ request may be the first
            // acquisition to deliver Standard. Keep its early indexing signal.
            if self.saved_settings().embedding.high_quality_embedding
                && !self
                    .state
                    .inference_queue
                    .as_ref()
                    .is_some_and(|q| q.has_embedding())
            {
                self.bootstrap.recover_standard_at = Some(self.profile_revision);
            }
            self.advance_live_profile(cx);
        }
    }

    fn retire_startup_for_save(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.profile_pending {
            return false;
        }
        self.lemonade_init_state = LemonadeInitState::Offline;
        self.chat_panel
            .update(cx, |panel, cx| panel.finish_capability_initialization(cx));
        self.advance_live_profile(cx);
        true
    }

    fn demand(&self, connection: Arc<LemonadeConnection>) -> Demand {
        Demand {
            reviewed: Some(self.profile_review.clone().unwrap_or_default()),
            connection,
            events: self.state.management_events.clone(),
            lock: self.state.management_lock.clone(),
            cancellation: self.demand_token.clone(),
        }
    }

    fn publish_inventory(
        &mut self,
        inventory: Inventory,
        cx: &mut Context<Self>,
    ) -> LemonadeServerCatalog {
        self.acquisition_issues = inventory.issues;
        let catalog = self.publish_catalog(inventory.catalog, cx);
        self.setup_panel.update(cx, |panel, cx| {
            panel.refresh_catalog(&catalog);
            if !self.acquisition_issues.is_empty() {
                panel.set_busy(false, self.acquisition_issues.join(". "));
            }
            cx.notify();
        });
        if inventory.changed || !self.acquisition_issues.is_empty() {
            self.refresh_downloads_on_open(cx);
        }
        catalog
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
        );
        let owned = metadata.connection.ownership() == LemonadeOwnership::Embedded;
        self.chat_panel.update(cx, |panel, _| {
            panel.set_request_config(self.state.app_config.clone());
            panel.managed_demand = owned;
            panel.demand_target = chat.expected_profile().cloned();
        });
        self.search_panel.update(cx, |panel, _| {
            panel.managed_demand = owned && !self.profile_pending
        });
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
                if owned {
                    panel.begin_capability_initialization();
                }
                cx.notify();
            });
        }
        let profile = self.settings_view.as_ref().map_or_else(
            || self.saved_settings().clone(),
            |s| s.read(cx).candidate(self.saved_settings(), true),
        );
        let mut setup =
            SetupPanel::new(metadata.connection.ownership(), &metadata.catalog, &profile)
                .with_managed_server(self.state.embedded_lemonade.as_ref())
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
        // Automatic navigation would unzoom the selected world's restored docks.
        if setup_incomplete && !self.backend_tab && !self.first_run && !self.reopened {
            self.select_preferences(true, cx);
        }
        if !setup_incomplete && !self.state.schema_loaded && !self.first_run {
            self.open_world_setup(cx);
        }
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
            routes,
            queue,
            hq_queue,
            mut chat,
            retrieval_status,
        } = activation;
        let owned = chat.runtime.connection().ownership() == LemonadeOwnership::Embedded;
        self.chat_panel.update(cx, |panel, _| {
            panel.demand_target = chat.expected_profile().cloned();
        });
        if chat.superseded(&self.state) {
            chat.provider = None;
            chat.unavailable = "Chat selection changed. Reconnect to refresh the catalog.".into();
        }
        let has_embedding =
            queue.has_embedding() || hq_queue.as_ref().is_some_and(|queue| queue.has_embedding());
        // An accepted startup turn still needs its original agent and tools.
        // Never reopen search/index admission for that retiring generation.
        if !self.profile_pending {
            self.bootstrap.standard = routes.standard_model().map(str::to_owned);
            self.active_routes = Some(routes);
            self.state
                .replace_embedding_queues(queue.clone(), hq_queue.clone());
            self.set_library_queues(Some(queue.clone()), hq_queue.clone(), cx);
            self.state.retrieval_status = retrieval_status.map(|mut status| {
                for issue in &self.acquisition_issues {
                    status.push(' ');
                    status.push_str(issue);
                }
                status
            });
            if let Some(settings) = &self.settings_view {
                settings.update(cx, |view, cx| {
                    view.set_retrieval_status(self.state.retrieval_status.clone(), cx);
                });
            }
            self.search_panel.update(cx, |panel, cx| {
                panel.managed_demand = owned;
                panel.set_queues(Some(queue.clone()), hq_queue.clone());
                cx.notify();
            });
        }
        let hq_arc = hq_queue.map(Arc::new);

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
        if has_embedding {
            self.pending_sweep = Some(true);
        }
        self.resume_demand(cx);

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

fn chat_device_config_for_model<'a>(
    chat: &'a u_forge_core::ChatConfig,
    model: &u_forge_core::lemonade::SelectedModel,
) -> &'a u_forge_core::ChatDeviceConfig {
    crate::chat_panel::device_generation(
        chat,
        u_forge_core::lemonade::selector::chat_device_slot(&model.recipe, model.backend.as_deref()),
    )
}

async fn provision_lemonade(
    connection: Arc<u_forge_core::lemonade::LemonadeConnection>,
    config: AppConfig,
    request: SetupRequested,
    events: tokio::sync::broadcast::Sender<ManagementProgressEvent>,
    management_lock: Arc<tokio::sync::Mutex<()>>,
) -> anyhow::Result<(LemonadeServerCatalog, serde_json::Value, String)> {
    let roles = SetupRoles::from_config(&config, connection.ownership());
    let mut session = SetupSession::start(
        connection,
        events,
        management_lock,
        request.confirmed_external,
        Discovery::Backend,
    )
    .await?;
    // A stale choice (including a newly blocked container backend) should
    // not start unrelated jobs before the operator sees the prerequisite.
    session.chat_backend(&request.chat_model, &request.preferred_device, &config)?;
    roles
        .validate_hq_request(request.high_quality_embedding)
        .map_err(anyhow::Error::msg)?;
    let mut jobs_started = 0usize;
    let mut components =
        roles.default_components(&config, &session.catalog, request.high_quality_embedding);
    components.sort_by_key(|component| match component.role {
        SetupRole::StandardEmbedding => 0,
        SetupRole::HighQualityEmbedding => 1,
        SetupRole::NpuEmbedding => 2,
        SetupRole::Reranking => 3,
        SetupRole::Chat => 4,
    });

    let mut skipped_reranker = false;
    for component in &components {
        let choice = match component_backend(component, &config, &session.catalog) {
            ComponentBackend::Selected(choice) => choice,
            ComponentBackend::Unavailable(reason) => anyhow::bail!(reason),
            ComponentBackend::SkipGpuReranker => {
                skipped_reranker = true;
                continue;
            }
        };
        let state = component_state(&session.catalog, component);
        if let u_forge_core::lemonade::SetupComponentState::Conflict(message) = &state {
            anyhow::bail!(message.clone());
        }
        let installed = session.install_choice(choice, false).await?;
        if installed {
            request.chat_model.validate(&session.catalog)?;
        }
        if session.pull_component(component, false).await? {
            request.chat_model.validate(&session.catalog)?;
            jobs_started += 1;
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
        "Selections saved; no model downloads started.".to_string()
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
    fn activation_uses_only_runnable_amd_chat_models_with_catalog_identity() {
        use u_forge_core::lemonade::{CatalogModel, InstalledBackend, system_info::AmdDevices};
        let mut config = AppConfig::default();
        let mut catalog = LemonadeServerCatalog {
            amd_devices: AmdDevices::from_system_info(&serde_json::json!({"devices":{
                "amd_npu":{"available":true,"family":"XDNA2"},
                "amd_gpu":[{"available":true,"family":"gfx1151"}]
            }})),
            ..Default::default()
        };
        catalog.set_devices_for_test(serde_json::json!({"cpu":{"available":true},"amd_npu":{"available":true,"family":"XDNA2"},"amd_gpu":[{"available":true,"family":"gfx1151"}]}));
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
                devices: vec![if backend == "cpu" { "cpu" } else { "amd_gpu" }.into()],
                ..Default::default()
            });
        }
        let activation = |catalog: &LemonadeServerCatalog, config: &AppConfig| {
            let connection =
                Arc::new(LemonadeConnection::external("http://127.0.0.1:1/v1").unwrap());
            let chat = prepare_lemonade_chat(connection, catalog, config);
            chat.models[chat.preferred_idx].clone()
        };
        // Installed AMD software is not evidence of usable AMD hardware.
        for (devices, backend) in [
            (
                serde_json::json!({"nvidia_gpu":[{"available":true}]}),
                "cuda",
            ),
            (serde_json::json!({"amd_gpu":[{"available":true}]}), "cpu"),
            (serde_json::json!({"cpu":{"available":true}}), "cpu"),
        ] {
            let mut other = catalog.clone();
            let mut devices = devices;
            devices["cpu"] = serde_json::json!({"available":true});
            other.set_devices_for_test(devices);
            other.backends[0].backend = backend.into();
            other.backends[0].devices = vec![
                if backend == "cuda" {
                    "nvidia_gpu"
                } else {
                    "cpu"
                }
                .into(),
            ];
            let profile = activation(&other, &config);
            assert_eq!(profile.recipe, "llamacpp");
            assert_eq!(profile.backend.as_deref(), Some(backend));
            assert_eq!(profile.logical.unwrap().as_str(), "registration:old-pin");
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
        assert_eq!(selected.logical.unwrap().as_str(), "Qwen4-35B-A3B");
        catalog.models[2].downloaded = false;
        let selected = activation(&catalog, &config);
        assert_eq!(selected.recipe, "loom");
        assert_eq!(selected.logical.unwrap().as_str(), "gemma-4-E4B-it");
        assert!(
            selected
                .effective_limits
                .unwrap()
                .diagnostics
                .iter()
                .any(|d| d.contains("Performance"))
        );
        catalog.backends[1].state = "installable".into();
        assert_eq!(activation(&catalog, &config).model_id, "old-pin");
        catalog.models[2].downloaded = true;
        config.chat.gpu.model = Some("old-pin".into());
        assert_eq!(activation(&catalog, &config).model_id, "old-pin");
        config.chat.preferred_device = u_forge_core::ChatDevice::Cpu;
        let selected = activation(&catalog, &config);
        assert_eq!(selected.model_id, "old-pin");
        assert_eq!(selected.logical.unwrap().as_str(), "registration:old-pin");

        // A legacy conflicting pin must not silently move CPU chat to GPU.
        config.chat.cpu.model = Some("Qwen4-35B-A3B-Gufo".into());
        for cpu_available in [true, false] {
            catalog.models[0].downloaded = cpu_available;
            let connection =
                Arc::new(LemonadeConnection::external("http://127.0.0.1:1/v1").unwrap());
            let chat = prepare_lemonade_chat(connection, &catalog, &config);
            assert!(chat.models.is_empty() && chat.provider.is_none());
            assert!(chat.unavailable.contains("Pinned model unavailable"));
        }
    }

    #[test]
    fn picker_uses_preferred_npu_model() {
        let connection = Arc::new(LemonadeConnection::external("http://127.0.0.1:1/v1").unwrap());
        let npu = selected("npu", "flm", None);
        let picker = picker_provider(&connection, Some(&npu)).unwrap();
        assert_eq!(picker.model, npu.model_id);
    }

    #[test]
    fn model_picker_profiles_use_their_own_device_generation_limits() {
        let mut chat = u_forge_core::ChatConfig::default();
        chat.gpu.max_tokens = Some(1000);
        chat.npu.max_tokens = Some(2000);
        chat.cpu.max_tokens = Some(3000);
        assert_eq!(
            chat_device_config_for_model(&chat, &selected("gpu", "llamacpp", Some("vulkan")))
                .max_tokens,
            Some(1000)
        );
        assert_eq!(
            chat_device_config_for_model(&chat, &selected("npu", "flm", None)).max_tokens,
            Some(2000)
        );
        assert_eq!(
            chat_device_config_for_model(&chat, &selected("cpu", "llamacpp", Some("cpu")))
                .max_tokens,
            Some(3000)
        );
    }
}
