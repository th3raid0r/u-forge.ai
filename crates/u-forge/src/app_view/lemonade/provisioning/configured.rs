//! Provision one eligible registration per configured route. This phase never
//! manufactures readiness: activation consumes the last real discovery.
use super::*;
use tokio::sync::oneshot;
use u_forge_core::{
    LlamaCppDevice,
    config::{AutoChat, ExactSelection},
    lemonade::{CatalogModel, selector::retrieval::configured_registration, topology::DeviceKind},
    routing_policy::RouteClass,
};

pub(in crate::app_view::lemonade) struct Inventory {
    pub catalog: LemonadeServerCatalog,
    pub issues: Vec<String>,
    pub changed: bool,
}

// Freeze identity, not eligibility. Only the fresh discovery may establish
// that a proposed route is still usable after a drain or another download.
#[derive(Default, PartialEq)]
pub(in crate::app_view) struct AcquisitionReview {
    base_url: String,
    chat: Option<(ChatProfile, SetupChatTarget)>,
    retrieval: Vec<ReviewedLane>,
}

#[derive(PartialEq)]
struct ReviewedLane {
    lane: Option<EmbeddingTarget>,
    selection: ExactSelection,
    backend: String,
    artifact: SetupChatTarget,
}

impl AcquisitionReview {
    pub(in crate::app_view::lemonade) fn capture(
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
    ) -> Self {
        let chat = ChatProfiles::acquisition_target(catalog, config).and_then(|profile| {
            let artifact = SetupChatTarget::capture(catalog, &profile.model).ok()?;
            Some((profile, artifact))
        });
        let retrieval = [
            Some(EmbeddingTarget::Standard),
            Some(EmbeddingTarget::HighQuality),
            None,
        ]
        .into_iter()
        .filter_map(|lane| {
            let (selection, backend) = configured_registration(catalog, config, lane)?;
            let artifact = SetupChatTarget::capture(catalog, &selection.model).ok()?;
            Some(ReviewedLane {
                lane,
                selection,
                backend: backend.backend,
                artifact,
            })
        })
        .collect();
        Self {
            base_url: catalog.base_url.clone(),
            chat,
            retrieval,
        }
    }
}

#[derive(Clone)]
pub(in crate::app_view::lemonade) struct Demand {
    pub reviewed: Option<Arc<AcquisitionReview>>,
    pub connection: Arc<LemonadeConnection>,
    pub events: tokio::sync::broadcast::Sender<ManagementProgressEvent>,
    pub lock: Arc<tokio::sync::Mutex<()>>,
    pub cancellation: CancellationToken,
}

impl Demand {
    pub async fn reconcile(self, config: &AppConfig) -> Result<Inventory> {
        self.reconcile_with_standard(config, None).await
    }

    /// Optionally report the first successful managed Standard acquisition's
    /// inventory before later jobs. This does not activate an embedding provider.
    pub async fn reconcile_with_standard(
        self,
        config: &AppConfig,
        standard: Option<oneshot::Sender<LemonadeServerCatalog>>,
    ) -> Result<Inventory> {
        if self.connection.ownership() != LemonadeOwnership::Embedded {
            return Ok(Inventory {
                catalog: read_inventory(self.connection, true).await?,
                issues: vec![],
                changed: false,
            });
        }
        let token = self.cancellation.clone();
        tokio::select! {
            biased;
            _ = token.cancelled() => bail!("Profile superseded"),
            result = self.acquire(config, standard) => result,
        }
    }

    async fn acquire(
        self,
        config: &AppConfig,
        mut standard: Option<oneshot::Sender<LemonadeServerCatalog>>,
    ) -> Result<Inventory> {
        let mut session = SetupSession::start(
            self.connection,
            self.events,
            self.lock,
            false,
            Discovery::Backend,
        )
        .await?;
        session.cancellation = Some(self.cancellation);
        let reviewed = self
            .reviewed
            .unwrap_or_else(|| Arc::new(AcquisitionReview::capture(&session.catalog, config)));
        let mut changed = false;
        let mut issues = Vec::new();
        let roles = SetupRoles::from_config(config, LemonadeOwnership::Embedded);
        let mut components = initial_setup_components();
        // Performance prefers a configured GPU to NPU, both modes prefer NPU
        // to CPU. Only try the other enabled standard route on failure.
        if config.embedding.standard.llamacpp_device == LlamaCppDevice::Cpu
            || (config.embedding.standard.llamacpp_device == LlamaCppDevice::Auto
                && crate::setup_panel::prefer_npu(&components, config, &session.catalog))
        {
            components.sort_by_key(|c| c.role != SetupRole::NpuEmbedding);
        }
        let mut standard_ready = false;
        let mut registrations = Vec::new();
        for component in components {
            session.check_current()?;
            let role = component.role;
            let baseline = matches!(role, SetupRole::NpuEmbedding | SetupRole::StandardEmbedding);
            if baseline && standard_ready {
                continue;
            }
            let selected = match role {
                SetupRole::StandardEmbedding | SetupRole::NpuEmbedding
                    if config.logical_standard.is_some()
                        || config.selections.standard.is_some() =>
                {
                    // Resolve both recipes together, exactly once. Never fall
                    // through to the default component on a missing pin.
                    if role == SetupRole::NpuEmbedding {
                        continue;
                    }
                    Some(Some(EmbeddingTarget::Standard))
                }
                SetupRole::HighQualityEmbedding
                    if config.embedding.high_quality_embedding
                        && (config.logical_high_quality.is_some()
                            || config.selections.high_quality.is_some()) =>
                {
                    Some(Some(EmbeddingTarget::HighQuality))
                }
                SetupRole::Reranking
                    if config.chat.rerank
                        && (config.logical_reranking.is_some()
                            || config.selections.reranking.is_some()) =>
                {
                    Some(None)
                }
                _ => None,
            };
            let result = if let Some(lane) = selected {
                let Some((selection, _)) = configured_registration(&session.catalog, config, lane)
                else {
                    issues.push(format!("{role:?}: Selected registration or device unavailable; check Backend Settings"));
                    continue;
                };
                if let Some(row) = session
                    .catalog
                    .models
                    .iter()
                    .find(|m| m.id == selection.model)
                {
                    registrations.push(row.clone());
                }
                session
                    .exact_component(config, lane, &selection, &reviewed)
                    .await
            } else if roles.includes(role, config.embedding.high_quality_embedding) {
                session.configured_component(&component, config).await
            } else {
                continue;
            };
            match result {
                Ok(updated) => {
                    changed |= updated;
                    if baseline {
                        standard_ready = true;
                        if let Some(sender) = standard.take() {
                            let catalog = session.catalog.clone();
                            session.check_current()?;
                            let _ = sender.send(catalog);
                        }
                    }
                }
                Err(reason) => issues.push(format!("{role:?}: {reason}")),
            }
        }
        session.check_current()?;
        match session.configured_chat(config, &reviewed).await {
            Ok(updated) => changed |= updated,
            Err(reason) => issues.push(format!("Chat: {reason}")),
        }
        session.check_current()?;
        // Even a failed observer can have installed an engine or completed a
        // job. Never activate an inventory that predates the last mutation.
        if !issues.is_empty() || session.catalog.topology_observation.is_stale() {
            session.catalog = session.discovery.read(&session.connection).await?;
        }
        // Later jobs can refresh the entire inventory. Do not publish a
        // replacement under the same ID, even if the pull itself failed.
        for row in registrations {
            if session.catalog.models.iter().any(|m| m.id == row.id) {
                session.same_registration(&row)?;
            }
        }
        Ok(Inventory {
            catalog: session.catalog,
            issues,
            changed,
        })
    }
}

impl SetupSession {
    async fn configured_chat(
        &mut self,
        config: &AppConfig,
        reviewed: &AcquisitionReview,
    ) -> Result<bool> {
        // Ready only still predicts a serving choice. Never enter the
        // management path for it, even if inventory changes during a job.
        if config.workload.auto_chat.effective(&config.chat) == AutoChat::ReadyOnly {
            return Ok(false);
        }
        let Some(profile) = ChatProfiles::acquisition_target(&self.catalog, config) else {
            ensure!(
                config.chat.active_device_config().model.is_none()
                    && config.chat.logical_model.is_none(),
                "Pinned model unavailable on this device; check Backend Settings"
            );
            return Ok(false);
        };
        let target = SetupChatTarget::capture(&self.catalog, &profile.model)?;
        let backend = self.choose_backend(&target.recipe, &[profile.backend().to_owned()])?;
        let installing = backend.needs_install();
        if installing
            || self
                .catalog
                .models
                .iter()
                .any(|m| m.id == target.id && !m.downloaded)
        {
            ensure!(
                reviewed.base_url == self.catalog.base_url
                    && reviewed
                        .chat
                        .as_ref()
                        .is_some_and(|(route, artifact)| route == &profile && artifact == &target),
                "Chat download or engine changed. Review Backend Settings before acquisition."
            );
        }
        let installed = self.install_choice(backend, false).await?;
        if installing && config.chat.unpinned_auto() {
            // Installing (or joining an install) can make a downloaded
            // favorite runnable. Skip the old pull only when fresh demand
            // and activation agree on the full replacement profile.
            let refreshed = ChatProfiles::from_catalog(&self.catalog, config);
            if let Some(winner) = refreshed.configured_target()
                && winner != &profile
                && refreshed.resolve(config.chat.mode(), &config.chat).profile == Some(winner)
            {
                target.validate(&self.catalog)?;
                return Ok(installed);
            }
        }
        let verify = |session: &Self| {
            ensure!(
                ChatProfiles::acquisition_target(&session.catalog, config).as_ref()
                    == Some(&profile)
                    && session
                        .catalog
                        .has_ready_backend(&target.recipe, profile.backend()),
                "Selected chat backend changed; recheck inventory"
            );
            Ok(())
        };
        verify(self)?;
        let pulled = self.cache_chat(&target, verify).await?;
        verify(self)?;
        Ok(installed || pulled)
    }

    async fn exact_component(
        &mut self,
        config: &AppConfig,
        lane: Option<EmbeddingTarget>,
        selection: &ExactSelection,
        reviewed: &AcquisitionReview,
    ) -> Result<bool> {
        let (_, backend) =
            configured_registration(&self.catalog, config, lane).ok_or_else(|| {
                anyhow!("Selected registration or device unavailable; check Backend Settings")
            })?;
        let id = &selection.model;
        let expected = self
            .catalog
            .models
            .iter()
            .find(|m| &m.id == id)
            .cloned()
            .ok_or_else(|| anyhow!("Unknown registration"))?;
        if !expected.downloaded || backend.needs_install() {
            ensure!(
                reviewed.base_url == self.catalog.base_url
                    && reviewed.retrieval.iter().any(|old| old.lane == lane
                        && &old.selection == selection
                        && old.backend == backend.backend
                        && SetupChatTarget::capture(&self.catalog, id)
                            .is_ok_and(|artifact| artifact == old.artifact)),
                "Selected retrieval artifact or backend changed. Recheck inventory."
            );
        }
        let installed = self.install_choice(backend.clone(), false).await?;
        let verify = |session: &Self| -> Result<bool> {
            session.check_current()?;
            ensure!(
                configured_registration(&session.catalog, config, lane).is_some_and(
                    |(choice, current)| &choice == selection
                        && current.backend == backend.backend
                        && !current.needs_install()
                ),
                "Selected backend changed; recheck inventory"
            );
            Ok(session.same_registration(&expected)?.downloaded)
        };
        if verify(self)? {
            return Ok(installed);
        }
        // Exact means the catalog ID, never a fixed component's alias or
        // registration payload. Revalidate after any management job wait.
        let start = self.prepare_job(&format!("model:{id}"), false).await?;
        self.catalog = self.discovery.read(&self.connection).await?;
        if verify(self)? {
            return Ok(true);
        }
        ensure!(start, "Recovered weights unavailable; recheck Downloads");
        self.start_pull(id, None, None, None).await?;
        ensure!(verify(self)?, "Weights unavailable after pull");
        Ok(true)
    }

    async fn configured_component(
        &mut self,
        component: &SetupComponent,
        config: &AppConfig,
    ) -> Result<bool> {
        let choice = match component_backend(component, config, &self.catalog) {
            ComponentBackend::Selected(choice) => choice,
            ComponentBackend::Unavailable(reason) => bail!(reason),
            ComponentBackend::SkipGpuReranker => {
                bail!("GPU reranking registration or backend unavailable")
            }
        };
        let class = match choice.backend.as_str() {
            "npu" => RouteClass::Npu,
            "cpu" => RouteClass::Cpu,
            _ => RouteClass::Gpu,
        };
        let capability = if component.is_embedding() {
            Capability::Embedding
        } else {
            Capability::Reranking
        };
        let models = &config.models;
        let preferences = match component.role {
            SetupRole::Reranking => &models.reranker_model_preferences,
            SetupRole::HighQualityEmbedding => &models.high_quality_embedding_models,
            _ => &models.embedding_model_preferences,
        };
        let relevant = |id: &str| {
            component.matches_model_id(id)
                || self.catalog.models.iter().any(|m| {
                    m.id == id
                        && m.recipe == choice.recipe
                        && m.labels.contains(component.required_label.unwrap())
                        && (!component.is_embedding()
                            || models.is_high_quality_embedding(&m.id)
                                == (component.role == SetupRole::HighQualityEmbedding))
                })
        };
        let id = preferences
            .iter()
            .find(|id| relevant(id))
            .map(String::as_str)
            .unwrap_or(component.model_id);
        ensure!(
            component.role != SetupRole::HighQualityEmbedding
                || preferences.iter().any(|p| p == id),
            "No configured HQ registration"
        );
        let fixed = component.matches_model_id(id);
        let matches =
            |m: &&CatalogModel| m.id == id || (fixed && component.matches_model_id(&m.id));
        let mut rows = self.catalog.models.iter().filter(matches);
        let row = rows.next().cloned();
        ensure!(rows.next().is_none(), "Ambiguous registration for {id}");
        if let Some(model) = &row {
            ensure!(
                model.recipe == choice.recipe
                    && !model.checkpoint.trim().is_empty()
                    && !self
                        .catalog
                        .diagnostics
                        .blocked_acquisitions
                        .contains(&model.id),
                "Unsupported local registration for {id}"
            );
            if component.is_embedding() {
                let target = if component.role == SetupRole::HighQualityEmbedding {
                    EmbeddingTarget::HighQuality
                } else {
                    EmbeddingTarget::Standard
                };
                ensure!(
                    ModelSelector::new(&self.catalog, models, &config.embedding)
                        .supports_embedding_registration(model, &choice.backend, target),
                    "Unsupported embedding registration for {id}"
                );
            }
            ensure!(
                ModelSelector::new(&self.catalog, models, &config.embedding)
                    .can_provision_retrieval(model, capability, &choice.backend, class),
                "No compatible device with sufficient estimated memory for {id}"
            );
        } else {
            ensure!(
                fixed
                    && self
                        .catalog
                        .topology()
                        .devices()
                        .iter()
                        .any(|d| match class {
                            RouteClass::Cpu => d.kind == DeviceKind::Cpu,
                            RouteClass::Npu => d.kind == DeviceKind::XdnaNpu,
                            _ => matches!(
                                d.kind,
                                DeviceKind::AmdGpu | DeviceKind::NvidiaGpu | DeviceKind::MetalGpu
                            ),
                        }),
                "No compatible device for {id}"
            );
        }
        if fixed
            && let SetupComponentState::Conflict(reason) = component_state(&self.catalog, component)
        {
            bail!(reason);
        }
        let installed = self.install_choice(choice, false).await?;
        self.check_current()?;
        if let Some(model) = &row {
            self.same_registration(model)?;
        }
        let pulled = if fixed {
            self.pull_component(component, false).await?
        } else {
            let model = row.as_ref().ok_or_else(|| anyhow!("Unknown model {id}"))?;
            let missing = !self.same_registration(model)?.downloaded;
            if missing {
                self.pull(id, None, None, None, false).await?;
            }
            missing
        };
        if let Some(model) = &row {
            ensure!(
                self.same_registration(model)?.downloaded,
                "Weights for {id} unavailable after pull"
            );
        }
        Ok(installed || pulled)
    }

    fn same_registration(&self, expected: &CatalogModel) -> Result<&CatalogModel> {
        let mut rows = self.catalog.models.iter().filter(|m| m.id == expected.id);
        let model = rows
            .next()
            .ok_or_else(|| anyhow!("Registration disappeared"))?;
        ensure!(
            rows.next().is_none()
                && model.recipe == expected.recipe
                && model.checkpoint == expected.checkpoint
                && model.labels == expected.labels
                && model.checkpoints == expected.checkpoints
                && model.source == expected.source
                && model.registry_source == expected.registry_source,
            "Registration changed during provisioning"
        );
        Ok(model)
    }
}
