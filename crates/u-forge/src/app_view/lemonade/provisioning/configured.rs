//! Provision one eligible registration per configured route. This phase never
//! manufactures readiness: activation consumes the last real discovery.
use super::*;
use u_forge_core::{
    LlamaCppDevice,
    lemonade::{CatalogModel, topology::DeviceKind},
    routing_policy::RouteClass,
};

pub(in crate::app_view::lemonade) struct Inventory {
    pub catalog: LemonadeServerCatalog,
    pub issues: Vec<String>,
    pub changed: bool,
}

#[derive(Clone)]
pub(in crate::app_view::lemonade) struct Demand {
    pub connection: Arc<LemonadeConnection>,
    pub events: tokio::sync::broadcast::Sender<ManagementProgressEvent>,
    pub lock: Arc<tokio::sync::Mutex<()>>,
    pub cancellation: CancellationToken,
}

impl Demand {
    pub async fn reconcile(self, config: &AppConfig) -> Result<Inventory> {
        if self.connection.ownership() != LemonadeOwnership::Embedded {
            return Ok(Inventory {
                catalog: LemonadeServerCatalog::discover_with_connection(self.connection).await?,
                issues: vec![],
                changed: false,
            });
        }
        let token = self.cancellation.clone();
        tokio::select! {
            biased;
            _ = token.cancelled() => bail!("Profile superseded"),
            result = self.acquire(config) => result,
        }
    }

    async fn acquire(self, config: &AppConfig) -> Result<Inventory> {
        let mut session =
            SetupSession::start(self.connection, self.events, self.lock, false).await?;
        session.cancellation = Some(self.cancellation);
        let mut changed = false;
        let mut issues = Vec::new();
        let roles = SetupRoles::from_config(config, LemonadeOwnership::Embedded);
        let mut components = initial_setup_components();
        // Performance prefers a configured GPU to NPU, both modes prefer NPU
        // to CPU. Only try the other enabled standard route on failure.
        if config.embedding.standard.llamacpp_device == LlamaCppDevice::Cpu {
            components.sort_by_key(|c| c.role != SetupRole::NpuEmbedding);
        }
        let mut standard = false;
        for component in components {
            session.check_current()?;
            let role = component.role;
            let baseline = matches!(role, SetupRole::NpuEmbedding | SetupRole::StandardEmbedding);
            if baseline && standard {
                continue;
            }
            let enabled = if role == SetupRole::HighQualityEmbedding {
                // Acquisition is not the activation probe: GPU HQ can require
                // a pull before an attested serving profile is possible.
                config.embedding.high_quality_embedding
                    && roles.validate_hq_request(true).is_ok()
                    && (roles.includes(SetupRole::StandardEmbedding, false)
                        || roles.includes(SetupRole::NpuEmbedding, false))
                    && !(config.chat.mode().defers_gpu()
                        && config.embedding.high_quality.llamacpp_device == LlamaCppDevice::Gpu)
            } else {
                roles.includes(role, false)
            };
            if !enabled {
                continue;
            }
            match session.configured_component(&component, config).await {
                Ok(updated) => {
                    changed |= updated;
                    standard |= baseline;
                }
                Err(reason) => issues.push(format!("{role:?}: {reason}")),
            }
        }
        session.check_current()?;
        match session.configured_chat(config).await {
            Ok(updated) => changed |= updated,
            Err(reason) => issues.push(format!("Chat: {reason}")),
        }
        session.check_current()?;
        // Even a failed observer can have installed an engine or completed a
        // job. Never activate an inventory that predates the last mutation.
        if !issues.is_empty() || session.catalog.topology_observation.is_stale() {
            session.catalog = SetupSession::discover(&session.connection).await?;
        }
        Ok(Inventory {
            catalog: session.catalog,
            issues,
            changed,
        })
    }
}

impl SetupSession {
    async fn configured_chat(&mut self, config: &AppConfig) -> Result<bool> {
        let Some(profile) = ChatProfiles::acquisition_target(&self.catalog, config) else {
            ensure!(
                config.chat.active_device_config().model.is_none(),
                "Pinned model unavailable on this device; check Backend Settings"
            );
            return Ok(false);
        };
        let model = self
            .catalog
            .models
            .iter()
            .find(|m| m.id == profile.model)
            .unwrap();
        let target = SetupChatTarget {
            id: model.id.clone(),
            recipe: model.recipe.clone(),
            checkpoint: model.checkpoint.clone(),
        };
        let device = profile.device();
        let mut exact = config.clone();
        // Bind Setup's preflight to this single recommendation without
        // persisting it or changing the user's preferred device.
        exact.chat.preferred_device = device.clone();
        exact.chat.active_device_config_mut().model = Some(profile.model.clone());
        let backend = self.chat_backend(&target, &device, &exact)?;
        ensure!(
            backend.backend == profile.backend(),
            "Selected backend changed; recheck inventory"
        );
        let installed = backend.needs_install();
        Ok(self.prepare_chat(&target, &device, &exact).await? || installed)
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
                            || models.high_quality_embedding_models.contains(&m.id)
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
            ensure!(
                self.catalog
                    .topology()
                    .assess(&model.id, capability, &choice.backend)
                    .can_provision(class),
                "No compatible device for {id}"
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
                && model.labels == expected.labels,
            "Registration changed during provisioning"
        );
        Ok(model)
    }
}
