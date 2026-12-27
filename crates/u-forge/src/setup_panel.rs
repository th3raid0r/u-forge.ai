//! Service state and management intents. Only SettingsView renders the editor.
mod controls;
mod management;

use std::collections::BTreeMap;

use gpui::{Context, EventEmitter};
use u_forge_core::{
    AppConfig, ChatDevice, EmbeddingTarget, LlamaCppDevice, ReasoningControl,
    lemonade::{
        BackendState, DownloadAction, LemonadeOwnership, LemonadeServerCatalog,
        ManagementEventKind, ManagementProgressEvent, SetupBackendChoice, SetupComponent,
        SetupComponentState, SetupRole, component_state, initial_setup_components,
        select_setup_backend, selector::retrieval::configured_embedding_eligibility,
        setup_chat_models,
    },
};

use crate::startup::StartupTimeline;
#[cfg(test)]
use crate::ui::theme::UiTheme;

/// A runnable fallback is not consent to download a different registration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SetupChatTarget {
    pub(crate) id: String,
    pub(crate) recipe: String,
    pub(crate) checkpoint: String,
    pub(crate) artifacts: std::collections::BTreeMap<String, String>,
    pub(crate) origin: (Option<String>, Option<String>),
}

impl SetupChatTarget {
    pub(crate) fn capture(catalog: &LemonadeServerCatalog, id: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !catalog.topology_observation.is_stale(),
            "Chat choices expired. Recheck before saving Setup."
        );
        Self::listed(catalog, id)
    }

    /// A file's identity doesn't expire with the device probe. The cache job
    /// checks this exact identity against fresh discovery before any pull.
    pub(crate) fn listed(catalog: &LemonadeServerCatalog, id: &str) -> anyhow::Result<Self> {
        let mut models = catalog.models.iter().filter(|model| model.id == id);
        let Some(model) = models.next() else {
            anyhow::bail!("Selected chat model {id} is no longer listed. Recheck Setup.");
        };
        anyhow::ensure!(
            models.next().is_none() && !id.trim().is_empty(),
            "Ambiguous chat registration. Recheck Setup."
        );
        Ok(Self {
            id: model.id.clone(),
            recipe: model.recipe.clone(),
            checkpoint: model.checkpoint.clone(),
            artifacts: model.checkpoints.clone().into_iter().collect(),
            origin: (model.source.clone(), model.registry_source.clone()),
        })
    }

    pub(crate) fn description(&self) -> String {
        let mut text = format!("{} · {} · {}", self.id, self.recipe, self.checkpoint);
        for (name, artifact) in &self.artifacts {
            if artifact != &self.checkpoint {
                text.push_str(&format!(" · {name}: {artifact}"));
            }
        }
        text
    }

    pub(crate) fn validate(&self, catalog: &LemonadeServerCatalog) -> anyhow::Result<()> {
        anyhow::ensure!(
            &Self::capture(catalog, &self.id)? == self,
            "Selected chat registration changed. Recheck Setup."
        );
        if let SetupComponentState::Conflict(reason) =
            u_forge_core::lemonade::chat_component_state(catalog, &self.id)
        {
            anyhow::bail!(reason);
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SetupRequested {
    pub(crate) chat_model: SetupChatTarget,
    pub(crate) chat_pin: Option<String>,
    pub(crate) high_quality_embedding: bool,
    pub(crate) preferred_device: ChatDevice,
    pub(crate) reasoning_control: ReasoningControl,
    pub(crate) confirmed_external: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct SetupDownloadRequested {
    pub(crate) job_id: String,
    pub(crate) operation: SetupDownloadOperation,
    pub(crate) confirmed_external: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct SetupBackendInstallRequested {
    pub(crate) recipe: String,
    pub(crate) backend: String,
    pub(crate) confirmed_external: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SetupDownloadOperation {
    Control(DownloadAction),
    Retry,
}

pub(crate) enum SetupClosed {
    ContinueOffline,
}
pub(crate) struct SetupRecheck;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CacheTarget {
    Chat(SetupChatTarget),
    Registration(SetupChatTarget, std::collections::HashSet<String>),
    Component(SetupComponent, Option<SetupChatTarget>),
}

impl CacheTarget {
    fn description(&self) -> String {
        match self {
            Self::Chat(t) | Self::Registration(t, _) | Self::Component(_, Some(t)) => {
                t.description()
            }
            Self::Component(component, None) => format!(
                "{} · {} · {}",
                component.model_id,
                component.recipe.unwrap_or("llamacpp"),
                component.pull_spec().checkpoint.unwrap_or("built-in")
            ),
        }
    }

    pub(crate) fn name(&self) -> &str {
        match self {
            Self::Chat(model) | Self::Registration(model, _) => &model.id,
            Self::Component(component, _) => component.pull_spec().model_name,
        }
    }
}

#[derive(Clone)]
pub(crate) struct CacheRequested {
    pub(crate) target: CacheTarget,
    pub(crate) retry: bool,
    pub(crate) confirmed_external: bool,
}
impl EventEmitter<CacheRequested> for SetupPanel {}

#[derive(Debug, PartialEq, Eq)]
enum ExternalAction {
    Provision(SetupChatTarget),
    Cache(CacheTarget, bool),
    Install(String, String),
    Download(String, SetupDownloadOperation),
}

#[derive(Debug, Clone)]
struct BackendRow {
    recipe: String,
    backend: String,
    state: String,
    message: String,
    description: String,
    tags: Vec<BackendTag>,
    relevant: bool,
    container: bool,
}

impl BackendRow {
    fn lifecycle_state(&self) -> BackendState {
        BackendState::from_reported(&self.state)
    }

    fn operator_steps(&self, ownership: LemonadeOwnership) -> Option<&'static str> {
        if self.lifecycle_state() != BackendState::ActionRequired {
            return None;
        }
        Some(match ownership {
            LemonadeOwnership::External => {
                "Ask the Lemonade server operator to resolve the reported prerequisite on the server host, then choose Recheck. Do not change this workstation."
            }
            LemonadeOwnership::Embedded if self.container => {
                "For the account running u-forge: install Podman and crun with your distribution's package manager. Run `podman info` as that user and verify rootless mode and the crun OCI runtime. Run `id -nG` to check effective render group membership. If missing, ask the administrator to grant this account render access, then log out, log back in, and restart u-forge. Choose Recheck before installing."
            }
            LemonadeOwnership::Embedded => {
                "Resolve the reported prerequisite for the account running u-forge, then choose Recheck. No host changes are made by u-forge."
            }
        })
    }

    fn can_install(&self) -> bool {
        self.lifecycle_state().needs_provisioning()
    }

    fn control_label(&self) -> &'static str {
        match self.lifecycle_state() {
            BackendState::Installable => "Install",
            BackendState::UpdateRequired => "Update",
            BackendState::Installed | BackendState::UpdateAvailable => "Installed",
            BackendState::ActionRequired => "Setup required",
            _ => "Unavailable",
        }
    }
}

#[derive(Debug, Clone)]
struct BackendGroup {
    title: String,
    summary: String,
    relevant: bool,
    rows: Vec<BackendRow>,
}

#[derive(Debug, Clone, Copy)]
enum BackendTagTone {
    Success,
    Info,
    Warning,
    Neutral,
}

#[derive(Debug, Clone)]
struct BackendTag {
    label: String,
    tone: BackendTagTone,
}

#[derive(Debug, Clone)]
struct ComponentRow {
    role: SetupRole,
    pull_id: String,
    target: Option<SetupBackendChoice>,
    label: String,
    state: SetupComponentState,
    status: String,
    backend_ready: bool,
    skipped: bool,
}

impl ComponentRow {
    fn ready(&self) -> bool {
        self.state == SetupComponentState::Ready && self.backend_ready
    }
}

#[derive(Debug, Clone)]
struct ChatChoice {
    id: String,
    recipe: String,
    downloaded: bool,
    tools: bool,
    reasoning: bool,
}

impl ChatChoice {
    fn from_catalog(catalog: &LemonadeServerCatalog, device: &ChatDevice) -> Vec<Self> {
        setup_chat_models(catalog)
            .into_iter()
            .filter(|model| {
                u_forge_core::lemonade::chat_selection::recipe_supports_device(
                    &model.recipe,
                    device,
                )
            })
            .map(|model| Self {
                id: model.id.clone(),
                recipe: model.recipe.clone(),
                downloaded: model.downloaded,
                tools: model.supports_tool_calling(),
                reasoning: model.supports_reasoning(),
            })
            .collect()
    }

    fn is_recommended(&self) -> bool {
        self.tools && self.reasoning
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DownloadJob {
    pub(crate) id: String,
    running: Option<bool>,
    label: String,
    status: String,
    progress: Option<f64>,
    file: Option<String>,
    bytes_downloaded: Option<u64>,
    bytes_total: Option<u64>,
    error: Option<String>,
}

/// Profile eligibility shared by Setup's readiness rows and provisioning.
/// Catalog state is intentionally not part of this policy: enabled roles
/// must remain visible and provisionable when their components are missing.
#[derive(Clone, Copy)]
pub(crate) struct SetupRoles {
    configured_standard: bool,
    configured_hq: bool,
    standard_llamacpp: bool,
    standard_npu: bool,
    hq_llamacpp: bool,
    reranking: bool,
}

impl SetupRoles {
    pub(crate) fn from_config(config: &AppConfig, ownership: LemonadeOwnership) -> Self {
        let standard = &config.embedding.standard;
        let hq = &config.embedding.high_quality;
        let mode = config.chat.mode();
        let standard_targets =
            configured_embedding_eligibility(config, EmbeddingTarget::Standard, Some(ownership));
        let hq_targets =
            configured_embedding_eligibility(config, EmbeddingTarget::HighQuality, Some(ownership));
        let standard_llamacpp = standard_targets.llamacpp.is_ok();
        // Configured lanes survive deferral; only admitted roles require downloads.
        Self {
            configured_standard: standard.npu_enabled
                || standard.llamacpp_device != LlamaCppDevice::Disabled,
            configured_hq: hq.llamacpp_device != LlamaCppDevice::Disabled,
            standard_llamacpp,
            standard_npu: standard_targets.npu,
            hq_llamacpp: (standard_llamacpp || standard_targets.npu) && hq_targets.llamacpp.is_ok(),
            reranking: config.chat.rerank
                && config.reranking.llamacpp_device != LlamaCppDevice::Disabled
                && (config.selections.reranking.is_some()
                    || !mode.defers_gpu()
                    || config.reranking.llamacpp_device != LlamaCppDevice::Gpu),
        }
    }

    pub(crate) fn includes(self, role: SetupRole, high_quality_embedding: bool) -> bool {
        match role {
            SetupRole::StandardEmbedding => self.standard_llamacpp,
            SetupRole::NpuEmbedding => self.standard_npu,
            SetupRole::HighQualityEmbedding => high_quality_embedding && self.hq_llamacpp,
            SetupRole::Reranking => self.reranking,
            SetupRole::Chat => false, // The selected chat model is handled separately.
        }
    }

    /// Manual setup and its preview should request only the preferred
    /// standard implementation, not every recipe Auto could run.
    pub(crate) fn default_components(
        self,
        config: &AppConfig,
        catalog: &LemonadeServerCatalog,
        hq: bool,
    ) -> Vec<SetupComponent> {
        let mut components: Vec<_> = initial_setup_components()
            .into_iter()
            .filter(|c| self.includes_default(config, c.role, hq))
            .collect();
        if config.embedding.standard.llamacpp_device == LlamaCppDevice::Auto {
            let npu = prefer_npu(&components, config, catalog);
            components.retain(|c| match c.role {
                SetupRole::NpuEmbedding => npu,
                SetupRole::StandardEmbedding => !npu,
                _ => true,
            });
        }
        components
    }

    // Manual Setup installs the bootstrap components only for Auto lanes.
    // Exact retrieval choices have independent row actions and managed
    // acquisition; installing an unrelated default is never a substitute.
    pub(crate) fn includes_default(self, config: &AppConfig, role: SetupRole, hq: bool) -> bool {
        self.includes(role, hq)
            && match role {
                SetupRole::StandardEmbedding | SetupRole::NpuEmbedding => {
                    config.selections.standard.is_none() && config.logical_standard.is_none()
                }
                SetupRole::HighQualityEmbedding => {
                    config.selections.high_quality.is_none()
                        && config.logical_high_quality.is_none()
                }
                SetupRole::Reranking => {
                    config.selections.reranking.is_none() && config.logical_reranking.is_none()
                }
                SetupRole::Chat => false,
            }
    }

    pub(crate) fn validate_hq_request(self, requested: bool) -> Result<(), &'static str> {
        if requested && !self.configured_hq {
            return Err(
                "The high-quality embedding device is disabled. Turn off high-quality embedding in Setup or enable its device in Settings.",
            );
        }
        if requested && !self.configured_standard {
            return Err(
                "High-quality embedding requires a standard embedding lane. Enable standard llama.cpp or NPU embedding in Settings, or turn off high-quality embedding in Setup.",
            );
        }
        Ok(())
    }
}

pub(crate) enum ComponentBackend {
    Selected(SetupBackendChoice),
    Unavailable(String),
    SkipGpuReranker,
}

/// Use the same exact backend for the row and the management recheck.
/// A downloaded GGUF can be present without its requested runtime.
pub(crate) fn prefer_npu(
    components: &[SetupComponent],
    config: &AppConfig,
    catalog: &LemonadeServerCatalog,
) -> bool {
    let selected = |role| {
        components.iter().find(|c| c.role == role).and_then(|c| {
            match component_backend(c, config, catalog) {
                ComponentBackend::Selected(choice) => Some(choice),
                _ => None,
            }
        })
    };
    selected(SetupRole::NpuEmbedding).is_some()
        && selected(SetupRole::StandardEmbedding).is_none_or(|b| b.backend == "cpu")
}

pub(crate) fn component_backend(
    component: &SetupComponent,
    config: &AppConfig,
    catalog: &LemonadeServerCatalog,
) -> ComponentBackend {
    let device = match component.role {
        SetupRole::StandardEmbedding => Some(config.embedding.standard.llamacpp_device),
        SetupRole::HighQualityEmbedding => {
            Some(match config.embedding.high_quality.llamacpp_device {
                LlamaCppDevice::Auto => LlamaCppDevice::Gpu,
                explicit => explicit,
            })
        }
        SetupRole::Reranking => Some(config.reranking.llamacpp_device),
        SetupRole::NpuEmbedding => None,
        SetupRole::Chat => unreachable!("chat uses the profile resolver"),
    };
    let registration = catalog
        .models
        .iter()
        .find(|m| component.matches_model_id(&m.id));
    let npu = component.role == SetupRole::NpuEmbedding;
    let recipe = if npu { "flm" } else { "llamacpp" };
    if registration.is_some_and(|model| model.recipe != recipe) {
        return ComponentBackend::Unavailable(format!(
            "Expected {recipe} registration; recheck Setup"
        ));
    }
    if device == Some(LlamaCppDevice::Auto)
        || (npu && config.embedding.standard.llamacpp_device == LlamaCppDevice::Auto)
    {
        use u_forge_core::lemonade::{Capability, selector::retrieval::automatic_backend};
        let capability = if component.is_embedding() {
            Capability::Embedding
        } else {
            Capability::Reranking
        };
        if let Some(row) = registration {
            return match automatic_backend(catalog, config, capability, row) {
                Some(choice) => ComponentBackend::Selected(choice),
                None => ComponentBackend::Unavailable("No eligible retrieval backend".into()),
            };
        }
        // Only the standard CPU component has a known bootstrap payload.
        if component.role != SetupRole::StandardEmbedding {
            return ComponentBackend::Unavailable("No eligible registration".into());
        }
    }
    let preference = match device {
        Some(LlamaCppDevice::Gpu) => config.models.gpu_backend_preference(catalog),
        Some(LlamaCppDevice::Cpu | LlamaCppDevice::Auto) => vec!["cpu".into()],
        Some(LlamaCppDevice::Disabled) => {
            return ComponentBackend::Unavailable("Device disabled".into());
        }
        None => vec!["npu".into()],
    };
    // GPU reranking is optional. Without a registration there is no
    // catalog evidence for installing a GPU runtime on its behalf.
    let gpu_reranker =
        component.role == SetupRole::Reranking && device == Some(LlamaCppDevice::Gpu);
    if gpu_reranker && registration.is_none() {
        return ComponentBackend::SkipGpuReranker;
    }
    if let Some(choice) = select_setup_backend(catalog, recipe, &preference) {
        ComponentBackend::Selected(choice)
    } else if gpu_reranker {
        ComponentBackend::SkipGpuReranker
    } else {
        ComponentBackend::Unavailable(format!(
            "{recipe} backend unavailable: {}",
            preference.join(" or ")
        ))
    }
}

/// Candidate backends for an explicit choice, not authorization to activate it.
/// A resolved or pinned backend still takes precedence at provisioning time.
pub(crate) fn chat_backend_preference(
    catalog: &LemonadeServerCatalog,
    config: &AppConfig,
    recipe: &str,
    device: &ChatDevice,
) -> Vec<String> {
    let exact_gpu = config
        .backend_profiles()
        .get(config.chat.mode())
        .chat
        .selection()
        .is_some_and(|choice| choice.target == u_forge_core::config::ExecutionTarget::Gpu);
    let defer_gpu = config.chat.mode().defers_gpu() && !exact_gpu;
    match recipe {
        "flm" => vec!["npu".into()],
        "llamacpp" if device == &ChatDevice::Cpu || defer_gpu => {
            vec!["cpu".into()]
        }
        _ if defer_gpu => Vec::new(),
        "gufo" => vec!["rocm".into()],
        "loom" => vec!["hrx".into()],
        "llamacpp" => {
            let mut preference = config.models.gpu_backend_preference(catalog);
            if !exact_gpu {
                preference.push("cpu".into());
            }
            preference
        }
        _ => Vec::new(),
    }
}

/// Use the same evidence for provisioning as for startup. A model that
/// isn't runnable yet can only be provisioned by explicit pin, never as a
/// speculative automatic fallback. This returns a backend, not a load.
pub(crate) fn manual_setup_backend(
    config: &AppConfig,
    catalog: &LemonadeServerCatalog,
    model: &str,
) -> anyhow::Result<Option<String>> {
    use u_forge_core::{
        lemonade::chat_selection::ChatProfiles, routing_policy::ManualRoutingPreference,
    };
    let chat = &config.chat;
    let mode = chat.mode();
    anyhow::ensure!(
        catalog.topology().inventory_status()
            == u_forge_core::lemonade::topology::InventoryStatus::Reported,
        "Chat choices changed or expired. Recheck before saving Setup."
    );
    anyhow::ensure!(
        !catalog.models.iter().any(|entry| entry.id == model
            && !entry.downloaded
            && entry.checkpoint.trim().is_empty()),
        "No checkpoint was reported for this download. Recheck before saving Setup."
    );
    if let Some(exact) = config.backend_profiles().get(mode).chat.selection() {
        anyhow::ensure!(
            exact.model == model,
            "Selected chat registration changed. Recheck Setup."
        );
        SetupChatTarget::capture(catalog, model)?.validate(catalog)?;
        let target = ChatProfiles::acquisition_target(catalog, config)
            .filter(|target| {
                target.model == model && target.class.execution_target() == exact.target
            })
            .ok_or_else(|| {
                anyhow::anyhow!("Selected chat target is unavailable. Recheck Setup.")
            })?;
        return Ok(Some(target.backend().to_owned()));
    }
    let profiles = ChatProfiles::from_catalog(catalog, config);
    if chat.logical_model.is_some() {
        let selected = profiles
            .configured_target()
            .filter(|p| p.model == model)
            .ok_or_else(|| {
                anyhow::anyhow!("Selected base model or backend changed. Recheck Setup.")
            })?;
        return Ok(Some(selected.backend().to_owned()));
    }
    if let Some(profile) = profiles
        .resolve(mode, chat)
        .profile
        .filter(|p| p.model == model)
    {
        return Ok(Some(profile.backend().to_owned()));
    }
    anyhow::ensure!(
        chat.active_device_config().model.as_deref() == Some(model),
        "Automatic chat choice changed. Recheck before provisioning."
    );
    if mode == ManualRoutingPreference::PowerSaver {
        // Consent to download a missing pinned GGUF is not consent to
        // install a GPU backend. FLM has its own NPU backend.
        let recipe = catalog
            .models
            .iter()
            .find(|m| m.id == model)
            .map(|m| m.recipe.as_str());
        return match recipe {
            Some("llamacpp") => Ok(Some("cpu".into())),
            Some("flm") => Ok(Some("npu".into())),
            _ => anyhow::bail!("This model has no Power saver route. Choose a CPU or NPU model."),
        };
    }
    Ok(None)
}

pub(crate) struct SetupPanel {
    ownership: LemonadeOwnership,
    managed: std::sync::Weak<u_forge_core::lemonade::EmbeddedLemonade>,
    catalog: LemonadeServerCatalog,
    backend_groups: Vec<BackendGroup>,
    show_all_backends: bool,
    component_rows: Vec<ComponentRow>,
    chat_models: Vec<ChatChoice>,
    selected_chat: Option<usize>,
    resolved_chat: Option<u_forge_core::lemonade::chat_selection::ChatProfile>,
    config: AppConfig,
    chat_diagnostic: Option<String>,
    high_quality_embedding: bool,
    roles: SetupRoles,
    downloads: Vec<DownloadJob>,
    download_error: Option<String>,
    download_revision: u64,
    status: String,
    busy: bool,
    manual_target: Option<String>,
    failed_target: Option<String>,
    progress: BTreeMap<String, String>,
    has_schema: bool,
    pending_confirmation: Option<ExternalAction>,
    startup: Option<StartupTimeline>,
}

impl EventEmitter<SetupRequested> for SetupPanel {}
impl EventEmitter<SetupBackendInstallRequested> for SetupPanel {}
impl EventEmitter<SetupDownloadRequested> for SetupPanel {}
impl EventEmitter<SetupRecheck> for SetupPanel {}
impl EventEmitter<SetupClosed> for SetupPanel {}

impl SetupPanel {
    pub(crate) fn new(
        ownership: LemonadeOwnership,
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
    ) -> Self {
        let roles = SetupRoles::from_config(config, ownership);
        // A permitted HQ device is not an opt-in, even before the profile is saved.
        let high_quality_embedding = config.embedding.high_quality_embedding;
        let component_rows = component_rows(catalog, config, roles, high_quality_embedding);
        let mut panel = Self {
            ownership,
            managed: Default::default(),
            catalog: catalog.clone(),
            backend_groups: Vec::new(),
            show_all_backends: false,
            component_rows,
            chat_models: Vec::new(),
            selected_chat: None,
            resolved_chat: None,
            config: config.clone(),
            chat_diagnostic: None,
            high_quality_embedding,
            roles,
            downloads: Vec::new(),
            download_error: None,
            download_revision: 0,
            status: String::new(),
            busy: false,
            manual_target: None,
            failed_target: None,
            progress: BTreeMap::new(),
            has_schema: false,
            pending_confirmation: None,
            startup: None,
        };
        panel.refresh_chat_choice();
        panel
    }

    pub(crate) fn with_startup_timeline(mut self, startup: StartupTimeline) -> Self {
        self.startup = Some(startup);
        self
    }

    pub(crate) fn with_schema_loaded(mut self, has_schema: bool) -> Self {
        self.has_schema = has_schema;
        self
    }

    pub(crate) fn set_schema_loaded(&mut self, has_schema: bool) {
        self.has_schema = has_schema;
    }

    pub(crate) fn is_complete(&self) -> bool {
        let chat_ready = {
            // A runnable automatic fallback need not be provisionable on the
            // unavailable preferred device. A missing explicit pin still needs review.
            self.resolved_chat.as_ref().is_some_and(|profile| {
                self.config
                    .chat
                    .active_device_config()
                    .model
                    .as_ref()
                    .is_none_or(|pin| pin == &profile.model)
            })
        };
        chat_ready
            && self
                .roles
                .validate_hq_request(self.high_quality_embedding)
                .is_ok()
            && self
                .component_rows
                .iter()
                .all(|row| row.skipped || row.ready())
    }

    pub(crate) fn bootstrap_models(
        &self,
        busy: bool,
        standard: Option<&str>,
        active: impl Fn(SetupRole) -> bool,
    ) -> Vec<(String, String)> {
        let state = |id: &str, ready, downloaded, skipped| {
            if ready {
                "Ready".to_owned()
            } else if skipped || !busy {
                "Unavailable".to_owned()
            } else if let Some(progress) = self.progress.get(id) {
                format!("Downloading{progress}")
            } else if downloaded {
                "Downloaded".to_owned()
            } else {
                "Queued".to_owned()
            }
        };
        // Startup can try both CPU and NPU. Once activated, show the
        // serving registration, not every candidate sharing the queue.
        let mut rows = Vec::new();
        if let Some(model) = standard {
            rows.push((format!("Standard embedding: {model}"), "Ready".into()));
        }
        for row in &self.component_rows {
            if standard.is_some()
                && matches!(
                    row.role,
                    SetupRole::StandardEmbedding | SetupRole::NpuEmbedding
                )
            {
                continue;
            }
            let role = match row.role {
                SetupRole::StandardEmbedding | SetupRole::NpuEmbedding => "Standard embedding",
                SetupRole::HighQualityEmbedding => "HQ embedding",
                SetupRole::Reranking => "Reranking",
                SetupRole::Chat => "Chat",
            };
            let id = row
                .label
                .split_once(": ")
                .map_or(row.label.as_str(), |(_, id)| id);
            rows.push((
                format!("{role}: {id}"),
                state(&row.pull_id, active(row.role), row.ready(), row.skipped),
            ));
        }
        if let Some(model) = self.selected_model() {
            let ready = active(SetupRole::Chat)
                && self
                    .resolved_chat
                    .as_ref()
                    .is_some_and(|p| p.model == model.id);
            rows.push((
                format!("Chat: {}", model.id),
                state(&model.id, ready, model.downloaded, false),
            ));
        } else {
            rows.push(("Chat".into(), "Unavailable".into()));
        }
        rows
    }

    fn selected_model(&self) -> Option<&ChatChoice> {
        self.selected_chat.and_then(|i| self.chat_models.get(i))
    }

    pub(crate) fn set_profile(&mut self, config: AppConfig) {
        self.roles = SetupRoles::from_config(&config, self.ownership);
        self.high_quality_embedding = config.embedding.high_quality_embedding;
        self.config = config;
        self.pending_confirmation = None;
        self.refresh_projection();
    }

    pub(crate) fn refresh_catalog(&mut self, catalog: &LemonadeServerCatalog) {
        self.catalog = catalog.clone();
        self.pending_confirmation = None;
        self.refresh_projection();
    }

    fn refresh_projection(&mut self) {
        self.component_rows = component_rows(
            &self.catalog,
            &self.config,
            self.roles,
            self.high_quality_embedding,
        );
        self.refresh_chat_choice();
    }

    // A legacy Auto model-only constraint may have a fallback. Never
    // describe a different model or device as an exact selection's route.
    fn matches_chat_target(
        &self,
        profile: &u_forge_core::lemonade::chat_selection::ChatProfile,
    ) -> bool {
        let chat = &self.config.chat;
        chat.preferred_device == ChatDevice::Auto
            || chat
                .active_device_config()
                .model
                .as_ref()
                .is_none_or(|model| {
                    *model == profile.model && profile.device() == chat.preferred_device
                })
    }

    fn refresh_chat_choice(&mut self) {
        use u_forge_core::lemonade::chat_selection::ChatProfiles;
        let chat = &self.config.chat;
        let pin = chat.active_device_config().model.as_deref();
        self.chat_models = ChatChoice::from_catalog(&self.catalog, &chat.preferred_device);
        let mode = chat.mode();
        let profiles = ChatProfiles::from_catalog(&self.catalog, &self.config);
        let selection = profiles.resolve(mode, chat);
        let eligible = selection.profile.filter(|p| self.matches_chat_target(p));
        self.resolved_chat = eligible.cloned();
        // A different available fallback can run without changing the
        // profile. Never turn it into consent to provision over a pin.
        let target = if chat.logical_model.is_some() {
            profiles.configured_target().map(|p| p.model.as_str())
        } else {
            pin.or_else(|| eligible.map(|profile| profile.model.as_str()))
        };
        self.selected_chat = self
            .chat_models
            .iter()
            .position(|m| Some(m.id.as_str()) == target);
        let mut diagnostic = match eligible {
            Some(profile) => format!(
                "{} · catalog choice: {} on {}. {}",
                mode.label(),
                self.catalog
                    .logical_model(
                        u_forge_core::lemonade::Capability::TextGeneration,
                        profile.logical.as_str()
                    )
                    .map_or(profile.model.as_str(), |m| m.display_name),
                if profile.class == u_forge_core::routing_policy::RouteClass::GpuWithXdna {
                    "GPU + XDNA NPU"
                } else {
                    device_text(&profile.device())
                },
                selection.reason
            ),
            None => format!("{} · {}", mode.label(), selection.reason),
        };
        if let Some(pin) = pin.filter(|_| self.selected_chat.is_none()) {
            diagnostic.push_str(&format!(
                " Saved pin unavailable for {}: {pin}. Recheck or explicitly choose a replacement.",
                device_text(&chat.preferred_device)
            ));
        } else if self.selected_chat.is_none() {
            diagnostic.push_str(" Select a model or change modes.");
        }
        if let Some(id) = chat.logical_model.as_ref()
            && eligible.is_none()
        {
            let name = self
                .catalog
                .logical_model(
                    u_forge_core::lemonade::Capability::TextGeneration,
                    id.as_str(),
                )
                .map_or(id.as_str(), |m| m.display_name);
            diagnostic.push_str(&format!(" Profile choice: {name}."));
        }
        self.chat_diagnostic = Some(diagnostic);
        self.backend_groups = backend_groups(
            &self.catalog,
            &self.config,
            &self.chat_models,
            &self.component_rows,
        );
    }

    pub(crate) fn recommended(&self, id: &str) -> bool {
        self.chat_models
            .iter()
            .any(|model| model.id == id && model.is_recommended())
    }

    pub(crate) fn set_downloads(&mut self, value: &serde_json::Value) {
        self.download_revision += 1;
        self.download_error = None;
        self.downloads = parse_download_jobs(value).unwrap_or_else(|error| {
            self.download_error = Some(error.to_string());
            Vec::new()
        });
    }

    pub(crate) fn begin_download_refresh(&mut self) -> u64 {
        self.download_revision += 1;
        self.download_revision
    }

    pub(crate) fn finish_download_refresh(
        &mut self,
        revision: u64,
        result: anyhow::Result<serde_json::Value>,
    ) {
        if revision != self.download_revision {
            return;
        }
        match result {
            Ok(value) => self.set_downloads(&value),
            Err(_) => {
                self.downloads.clear();
                self.download_error = Some("Downloads unavailable; recheck Lemonade.".into());
            }
        }
    }

    pub(crate) fn set_busy(&mut self, busy: bool, status: impl Into<String>) {
        self.download_revision += 1;
        self.busy = busy;
        self.status = status.into();
    }

    pub(crate) fn apply_management_progress(&mut self, event: &ManagementProgressEvent) {
        let progress = event
            .progress_percent
            .map(|percent| format!(" {percent:.0}%"))
            .unwrap_or_default();
        let detail = event
            .message
            .as_deref()
            .map(|message| format!(": {message}"))
            .unwrap_or_default();
        if event.is_terminal() {
            self.progress.remove(&event.target);
        } else {
            self.progress.insert(event.target.clone(), progress.clone());
        }
        self.busy = !event.is_terminal();
        self.status = match event.kind {
            ManagementEventKind::Progress => {
                format!("Preparing {}{progress}{detail}", event.target)
            }
            ManagementEventKind::Complete => format!("{} finished{detail}", event.target),
            ManagementEventKind::Failed => format!("{} failed{detail}", event.target),
        };
    }

    #[cfg(test)]
    fn cycle_device(&mut self) {
        self.config.chat.preferred_device = match self.config.chat.preferred_device {
            ChatDevice::Auto => ChatDevice::Gpu,
            ChatDevice::Gpu => ChatDevice::Npu,
            ChatDevice::Npu => ChatDevice::Cpu,
            ChatDevice::Cpu => ChatDevice::Auto,
        };
        self.refresh_chat_choice();
        self.pending_confirmation = None;
    }

    #[cfg(test)]
    fn choose_model(&mut self, index: usize) {
        self.config.chat.active_device_config_mut().model =
            Some(self.chat_models[index].id.clone());
        self.refresh_chat_choice();
        self.pending_confirmation = None;
    }

    fn confirm_action(&mut self, action: ExternalAction) -> bool {
        if self.ownership == LemonadeOwnership::Embedded
            || self.pending_confirmation.take().as_ref() == Some(&action)
        {
            return true;
        }
        self.pending_confirmation = Some(action);
        false
    }

    pub(crate) fn validate_choice(
        &self,
        catalog: &LemonadeServerCatalog,
    ) -> Result<SetupChatTarget, String> {
        let id = &self
            .selected_model()
            .ok_or_else(|| {
                self.chat_diagnostic.clone().unwrap_or_else(|| {
                    "No compatible chat models were reported by Lemonade.".into()
                })
            })?
            .id;
        let target = SetupChatTarget::capture(&self.catalog, id).map_err(|e| e.to_string())?;
        target.validate(catalog).map_err(|e| e.to_string())?;
        if self.catalog.base_url != catalog.base_url {
            return Err("Lemonade server changed. Recheck Setup.".into());
        }
        {
            let mode = self.config.chat.mode();
            let current = u_forge_core::lemonade::chat_selection::ChatProfiles::from_catalog(
                catalog,
                &self.config,
            );
            if self.catalog.topology().inventory_status()
                != u_forge_core::lemonade::topology::InventoryStatus::Reported
                || current
                    .resolve(mode, &self.config.chat)
                    .profile
                    .filter(|p| self.matches_chat_target(p))
                    != self.resolved_chat.as_ref()
            {
                return Err("Chat choices changed or expired. Recheck before saving Setup.".into());
            }
        }
        manual_setup_backend(&self.config, catalog, id).map_err(|e| e.to_string())?;
        Ok(target)
    }

    pub(crate) fn setup_request(&mut self) -> Result<SetupRequested, String> {
        let model = self.validate_choice(&self.catalog)?;
        if !self.confirm_action(ExternalAction::Provision(model.clone())) {
            return Err(format!(
                "External management will install backends and download models including {}. Click again to confirm this action.",
                CacheTarget::Chat(model).description()
            ));
        }
        Ok(SetupRequested {
            chat_model: model,
            chat_pin: self.config.chat.active_device_config().model.clone(),
            high_quality_embedding: self.high_quality_embedding,
            preferred_device: self.config.chat.preferred_device.clone(),
            reasoning_control: self.config.chat.reasoning_control,
            confirmed_external: true,
        })
    }

    pub(crate) fn finish_cache(&mut self, failed: bool, status: String) {
        self.failed_target = self.manual_target.take().filter(|_| failed);
        self.set_busy(false, status);
    }

    fn request_cache(&mut self, target: CacheTarget, retry: bool, cx: &mut Context<Self>) {
        if self.manual_target.is_some() || self.busy {
            return;
        }
        if !self.confirm_action(ExternalAction::Cache(target.clone(), retry)) {
            self.status = format!(
                "Download {} on the external server? Click again to confirm.",
                target.description()
            );
            cx.notify();
            return;
        }
        self.failed_target = None;
        self.manual_target = Some(target.name().to_owned());
        self.set_busy(true, format!("Checking {}…", target.name()));
        cx.emit(CacheRequested {
            target,
            retry,
            confirmed_external: self.ownership == LemonadeOwnership::External,
        });
        cx.notify();
    }

    fn request_setup(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        match self.setup_request() {
            Ok(request) => cx.emit(request),
            Err(message) => {
                self.status = message;
                cx.notify();
            }
        }
    }

    fn request_backend_install(&mut self, row: BackendRow, cx: &mut Context<Self>) {
        if self.busy || !row.can_install() {
            return;
        }
        if !self.confirm_action(ExternalAction::Install(
            row.recipe.clone(),
            row.backend.clone(),
        )) {
            self.status = format!(
                "Changing {}:{} modifies an external Lemonade server. Click {} again to confirm.",
                row.recipe,
                row.backend,
                row.control_label()
            );
            cx.notify();
            return;
        }
        cx.emit(SetupBackendInstallRequested {
            recipe: row.recipe,
            backend: row.backend,
            confirmed_external: true,
        });
    }

    fn request_download_operation(
        &mut self,
        job_id: String,
        operation: SetupDownloadOperation,
        cx: &mut Context<Self>,
    ) {
        if !self.confirm_action(ExternalAction::Download(job_id.clone(), operation)) {
            self.status = format!(
                "This will apply {operation:?} to a job on an external server. Click the control again to confirm."
            );
            cx.notify();
            return;
        }
        cx.emit(SetupDownloadRequested {
            job_id,
            operation,
            confirmed_external: true,
        });
    }
}

fn backend_rows(catalog: &LemonadeServerCatalog) -> Vec<BackendRow> {
    let mut rows: Vec<_> = catalog
        .backends
        .iter()
        .filter(|backend| backend.state != "unsupported")
        .map(|backend| BackendRow {
            recipe: backend.recipe.clone(),
            backend: backend.backend.clone(),
            state: backend.state.clone(),
            message: backend.message.clone(),
            description: backend.description.clone(),
            relevant: false,
            tags: backend_tags(
                backend,
                catalog
                    .recipes
                    .get(&backend.recipe)
                    .and_then(|r| r.default_backend.as_ref())
                    == Some(&backend.backend),
            ),
            container: backend.format == "container",
        })
        .collect();
    rows.sort_by(|left, right| {
        left.recipe
            .cmp(&right.recipe)
            .then_with(|| left.backend.cmp(&right.backend))
    });
    rows
}

/// Reported modes describe the server. Only typed chat choices and admitted
/// component targets determine which recipes are relevant to this profile.
fn backend_groups(
    catalog: &LemonadeServerCatalog,
    config: &AppConfig,
    chat: &[ChatChoice],
    components: &[ComponentRow],
) -> Vec<BackendGroup> {
    let mut by_recipe = BTreeMap::<String, Vec<BackendRow>>::new();
    for row in backend_rows(catalog) {
        by_recipe.entry(row.recipe.clone()).or_default().push(row);
    }
    let mut groups = Vec::new();
    for (recipe, mut rows) in by_recipe {
        let metadata = catalog.recipes.get(&recipe);
        let title = metadata
            .map(|m| m.display_name.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&recipe)
            .to_owned();
        let mut details = Vec::new();
        if let Some(report) = metadata {
            if !report.modality.is_empty() {
                details.push(report.modality.clone());
            }
            if !report.supported_modes.is_empty() {
                details.push(format!(
                    "Server modes: {}",
                    report.supported_modes.join(", ")
                ));
            }
        }
        let choices = chat.iter().filter(|m| m.recipe == recipe);
        let total = choices.clone().count();
        if total > 0 {
            let downloaded = choices.filter(|m| m.downloaded).count();
            details.push(format!("{downloaded}/{total} chat models downloaded"));
        }
        let preference =
            chat_backend_preference(catalog, config, &recipe, &config.chat.preferred_device);
        let mut retrieval = false;
        for row in &mut rows {
            let component = components
                .iter()
                .filter_map(|c| c.target.as_ref())
                .any(|t| t.recipe == recipe && t.backend == row.backend);
            retrieval |= component;
            row.relevant = component || (total > 0 && preference.contains(&row.backend));
        }
        if retrieval {
            details.push("Retrieval".to_owned());
        }
        let order = metadata.and_then(|m| m.order).unwrap_or(u64::MAX);
        groups.push((
            order,
            BackendGroup {
                title,
                summary: details.join(" · "),
                relevant: rows.iter().any(|row| row.relevant),
                rows,
            },
        ));
    }
    // Stable sort keeps recipe ID order on ties and for legacy servers.
    groups.sort_by_key(|(order, _)| *order);
    groups.into_iter().map(|(_, group)| group).collect()
}

fn friendly_device(device: &str) -> String {
    match device {
        "amd_igpu" => "AMD iGPU".to_string(),
        "amd_gpu" | "amd_dgpu" => "AMD GPU".to_string(),
        "amd_npu" => "AMD NPU".to_string(),
        "nvidia_gpu" => "NVIDIA GPU".to_string(),
        "apple_gpu" => "Apple GPU".to_string(),
        "cpu" => "CPU".to_string(),
        device => device.replace('_', " "),
    }
}

fn backend_display_name(backend: &str) -> String {
    match backend {
        "rocm" => "ROCm".to_string(),
        "vulkan" => "Vulkan".to_string(),
        "cuda" => "CUDA".to_string(),
        "metal" => "Metal".to_string(),
        "npu" => "NPU".to_string(),
        "cpu" => "CPU".to_string(),
        backend => backend.to_string(),
    }
}

fn backend_tags(
    backend: &u_forge_core::lemonade::InstalledBackend,
    preferred: bool,
) -> Vec<BackendTag> {
    let mut tags = vec![BackendTag {
        label: match backend.lifecycle_state() {
            BackendState::Installed => "Installed".to_string(),
            BackendState::Installable => "Available".to_string(),
            BackendState::UpdateAvailable => "Update available".to_string(),
            BackendState::UpdateRequired => "Update required".to_string(),
            _ if backend.state.is_empty() => "State unavailable".to_string(),
            _ => backend.state.replace('_', " "),
        },
        tone: match backend.lifecycle_state() {
            BackendState::Installed => BackendTagTone::Success,
            BackendState::UpdateRequired => BackendTagTone::Warning,
            BackendState::Installable | BackendState::UpdateAvailable => BackendTagTone::Info,
            _ => BackendTagTone::Neutral,
        },
    }];
    if preferred {
        tags.push(BackendTag {
            label: "Server default".into(),
            tone: BackendTagTone::Neutral,
        });
    }
    for device in &backend.devices {
        let label = friendly_device(device);
        if !tags.iter().any(|tag| tag.label == label) {
            tags.push(BackendTag {
                label,
                tone: BackendTagTone::Neutral,
            });
        }
    }
    if let Some(version) = &backend.version {
        tags.push(BackendTag {
            label: version.clone(),
            tone: BackendTagTone::Neutral,
        });
    }
    tags
}

fn component_rows(
    catalog: &LemonadeServerCatalog,
    config: &AppConfig,
    roles: SetupRoles,
    high_quality_embedding: bool,
) -> Vec<ComponentRow> {
    let mut rows: Vec<_> = roles
        .default_components(config, catalog, high_quality_embedding)
        .into_iter()
        .map(|component| {
            let state = component_state(catalog, &component);
            let backend = component_backend(&component, config, catalog);
            let requirement = match &backend {
                ComponentBackend::SkipGpuReranker => {
                    Some("GPU reranking unavailable · skipped".into())
                }
                ComponentBackend::Unavailable(message) => Some(message.clone()),
                ComponentBackend::Selected(choice) if choice.needs_install() => {
                    let action = if BackendState::from_reported(&choice.state)
                        == BackendState::UpdateRequired
                    {
                        "update"
                    } else {
                        "install"
                    };
                    Some(format!("{} backend {action} required", choice.recipe))
                }
                ComponentBackend::Selected(_) => None,
            };
            let backend_ready = requirement.is_none();
            let status = requirement.unwrap_or_else(|| state_text(&state));
            ComponentRow {
                role: component.role,
                pull_id: component.pull_spec().model_name.to_owned(),
                label: format!("{:?}: {}", component.role, component.model_id),
                state,
                status,
                backend_ready,
                skipped: matches!(backend, ComponentBackend::SkipGpuReranker),
                target: match backend {
                    ComponentBackend::Selected(choice) => Some(choice),
                    _ => None,
                },
            }
        })
        .collect();
    // Selected lanes do not bootstrap components, but still participate in
    // Setup readiness and engine relevance. A deferred/disabled lane does not.
    for (label, enabled, lane, logical) in [
        (
            "Standard",
            roles.standard_llamacpp || roles.standard_npu,
            Some(EmbeddingTarget::Standard),
            config.logical_standard.as_ref(),
        ),
        (
            "HQ",
            high_quality_embedding && roles.hq_llamacpp,
            Some(EmbeddingTarget::HighQuality),
            config.logical_high_quality.as_ref(),
        ),
        (
            "Reranking",
            roles.reranking,
            None,
            config.logical_reranking.as_ref(),
        ),
    ] {
        let Some(id) = logical.filter(|_| enabled) else {
            continue;
        };
        let proposal = u_forge_core::lemonade::selector::retrieval::configured_registration(
            catalog, config, lane,
        );
        let state = match &proposal {
            None => SetupComponentState::Missing,
            Some((choice, _))
                if catalog
                    .models
                    .iter()
                    .any(|m| m.id == choice.model && m.downloaded) =>
            {
                SetupComponentState::Ready
            }
            _ => SetupComponentState::NeedsDownload,
        };
        let backend_ready = proposal.as_ref().is_some_and(|(_, b)| !b.needs_install());
        let capability = if lane.is_some() {
            u_forge_core::lemonade::Capability::Embedding
        } else {
            u_forge_core::lemonade::Capability::Reranking
        };
        let name = catalog
            .logical_model(capability, id.as_str())
            .map_or(id.as_str(), |m| m.display_name);
        rows.push(ComponentRow {
            role: match lane {
                Some(EmbeddingTarget::Standard) => SetupRole::StandardEmbedding,
                Some(EmbeddingTarget::HighQuality) => SetupRole::HighQualityEmbedding,
                None => SetupRole::Reranking,
            },
            pull_id: proposal
                .as_ref()
                .map(|(selection, _)| selection.model.clone())
                .unwrap_or_default(),
            label: format!("{label}: {name}"),
            status: state_text(&state),
            state,
            backend_ready,
            target: proposal.map(|(_, backend)| backend),
            skipped: false,
        });
    }
    rows
}

impl DownloadJob {
    fn operation(&self) -> Option<SetupDownloadOperation> {
        match (self.running, self.status.as_str()) {
            (Some(true), "downloading" | "active") => {
                Some(SetupDownloadOperation::Control(DownloadAction::Pause))
            }
            (Some(false), "completed") => {
                Some(SetupDownloadOperation::Control(DownloadAction::Remove))
            }
            _ if self.retryable() => Some(SetupDownloadOperation::Retry),
            _ => None,
        }
    }

    pub(crate) fn allows(&self, action: DownloadAction) -> bool {
        let primary = if action == DownloadAction::Cancel {
            DownloadAction::Pause
        } else {
            action
        };
        self.operation() == Some(SetupDownloadOperation::Control(primary))
    }

    pub(crate) fn retryable(&self) -> bool {
        self.running == Some(false)
            && matches!(
                self.status.as_str(),
                "error" | "failed" | "paused" | "cancelled"
            )
    }
}

pub(crate) fn parse_download_jobs(value: &serde_json::Value) -> anyhow::Result<Vec<DownloadJob>> {
    let mut seen = std::collections::HashSet::new();
    let entries = value
        .as_array()
        .or_else(|| value.get("downloads").and_then(serde_json::Value::as_array))
        .or_else(|| value.get("jobs").and_then(serde_json::Value::as_array));
    entries
        .ok_or_else(|| anyhow::anyhow!("Unrecognized Lemonade downloads response"))?
        .iter()
        .map(|entry| {
            let id = ["id", "job_id", "download_id"]
                .iter()
                .find_map(|key| entry.get(*key).and_then(serde_json::Value::as_str))
                .filter(|id| !id.trim().is_empty())
                .ok_or_else(|| anyhow::anyhow!("Missing download ID; recheck Downloads"))?;
            anyhow::ensure!(seen.insert(id), "Duplicate download ID; recheck Downloads");
            let id = id.to_string();
            let label = ["model_name", "model", "name", "file"]
                .iter()
                .find_map(|key| entry.get(*key).and_then(serde_json::Value::as_str))
                .unwrap_or(&id)
                .to_string();
            let status = ["status", "state"]
                .iter()
                .find_map(|key| entry.get(*key).and_then(serde_json::Value::as_str))
                .unwrap_or("unknown")
                .to_string();
            let progress = entry
                .get("percent")
                .or_else(|| entry.get("progress"))
                .and_then(serde_json::Value::as_f64);
            let file = entry
                .get("file")
                .and_then(serde_json::Value::as_str)
                .filter(|file| !file.is_empty())
                .map(ToString::to_string);
            let bytes_downloaded = entry
                .get("bytes_downloaded")
                .and_then(serde_json::Value::as_u64);
            let bytes_total = entry.get("bytes_total").and_then(serde_json::Value::as_u64);
            let error = entry
                .get("error")
                .and_then(serde_json::Value::as_str)
                .map(ToString::to_string);
            Ok(DownloadJob {
                id,
                running: entry["running"].as_bool(),
                label,
                status,
                progress,
                file,
                bytes_downloaded,
                bytes_total,
                error,
            })
        })
        .collect()
}

fn state_text(state: &SetupComponentState) -> String {
    match state {
        SetupComponentState::Ready => "downloaded".to_string(),
        SetupComponentState::Missing => "model registration required".to_string(),
        SetupComponentState::NeedsDownload => "download required".to_string(),
        SetupComponentState::Conflict(message) => format!("blocked: {message}"),
    }
}

fn device_text(device: &ChatDevice) -> &'static str {
    match device {
        ChatDevice::Auto => "Auto",
        ChatDevice::Gpu => "GPU",
        ChatDevice::Npu => "NPU",
        ChatDevice::Cpu => "CPU",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat_model(
        id: &str,
        labels: &[&str],
        downloaded: bool,
    ) -> u_forge_core::lemonade::CatalogModel {
        let mut labels = labels
            .iter()
            .map(|label| (*label).to_string())
            .collect::<std::collections::HashSet<_>>();
        labels.insert("chat".to_string());
        u_forge_core::lemonade::CatalogModel {
            id: id.to_string(),
            recipe: "llamacpp".to_string(),
            labels,
            downloaded,
            ..Default::default()
        }
    }

    #[gpui::test]
    fn conflicting_setup_saves_do_not_provision_or_change_the_running_profile(
        cx: &mut gpui::TestAppContext,
    ) {
        use u_forge_core::routing_policy::ManualRoutingPreference::PowerSaver;
        cx.update(UiTheme::init);
        let server = crate::startup_tests::FakeLemonade::configured();
        server.respond(
            "/v1/system-info",
            Some(serde_json::json!({
                "devices": {"cpu": {"available": true}, "nvidia_gpu": [{"available": true}]},
                "recipes": {"llamacpp": {"backends": {
                    "cpu": {"state": "installed", "devices": ["cpu"]},
                    "cuda": {"state": "installed", "devices": ["nvidia_gpu"]}
                }}}
            })),
        );
        for manual in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("u-forge.toml");
            let mode = if manual {
                "routing_preference = 'performance'"
            } else {
                ""
            };
            let initial =
                format!("[chat]\n{mode}\n[embedding.standard]\nllamacpp_device = 'cpu'\n");
            std::fs::write(&path, &initial).unwrap();
            let view = server.desktop(&path, cx);
            let panel = view.update(cx, |view, _| view.setup_panel.clone());
            panel.update(cx, |panel, _| panel.cycle_device()); // Auto -> GPU
            let original = AppConfig::load(&path).unwrap();
            let mut other = original.clone();
            if manual {
                other.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
            } else {
                other.chat.routing_preference = Some(PowerSaver);
            }
            original.persist_settings(&other).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            let discoveries = server.request_count("/v1/models?show_all=true");
            let save = |cx: &mut gpui::TestAppContext| {
                // A real external request requires the second click.
                panel.update(cx, |panel, cx| {
                    panel.request_setup(cx);
                    panel.request_setup(cx);
                });
                cx.run_until_parked();
            };
            save(cx);
            assert!(panel.read_with(cx, |p, _| p.status.contains("changed on disk")));
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
            assert_eq!(
                server.request_count("/v1/models?show_all=true"),
                discoveries
            );
            if manual {
                // Restoring the baseline allows a narrow save, not a full
                // settings rewrite. The saved profile must also become live.
                std::fs::write(&path, format!("{initial}\n[ui]\nfont_size = 19.0\n")).unwrap();
                save(cx);
                let saved = AppConfig::load(&path).unwrap();
                assert_eq!(saved.chat.preferred_device, ChatDevice::Gpu);
                assert_eq!(saved.ui.font_size, 19.);
                assert!(!std::fs::read_to_string(&path).unwrap().contains("[models]"));
                view.update(cx, |view, _| {
                    assert_eq!(view.state.app_config.chat.preferred_device, ChatDevice::Gpu);
                    assert_eq!(
                        view.state.management_status.as_deref(),
                        Some("Provisioning complete.")
                    );
                });
            }
        }
    }

    #[tokio::test]
    async fn manual_setup_binds_missing_weights_even_when_the_fallback_does_not_change() {
        use u_forge_core::routing_policy::ManualRoutingPreference::Performance;
        let server = crate::startup_tests::FakeLemonade::configured();
        let mut config = AppConfig::default();
        config.chat.routing_preference = Some(Performance);
        for fallback in [false, true] {
            let mut catalog = LemonadeServerCatalog::discover_with_connection(server.connection())
                .await
                .unwrap();
            if !fallback {
                catalog.models.clear();
            }
            let mut target = chat_model("B", &["tool-calling"], false);
            target.checkpoint = "original".into();
            catalog.models.push(target);
            let mut panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config);
            panel.choose_model(panel.chat_models.iter().position(|m| m.id == "B").unwrap());
            assert_eq!(panel.resolved_chat.is_some(), fallback);
            assert_eq!(
                panel.setup_request().unwrap().chat_pin.as_deref(),
                Some("B")
            );
            let mut unidentified = catalog.clone();
            unidentified.models.last_mut().unwrap().checkpoint.clear();
            let mut unknown = SetupPanel::new(LemonadeOwnership::Embedded, &unidentified, &config);
            unknown.choose_model(
                unknown
                    .chat_models
                    .iter()
                    .position(|m| m.id == "B")
                    .unwrap(),
            );
            assert!(unknown.setup_request().unwrap_err().contains("checkpoint"));
            for change in 0..4 {
                let mut changed = catalog.clone();
                match change {
                    0 => changed.models.last_mut().unwrap().checkpoint = "substitute".into(),
                    1 => changed.models.last_mut().unwrap().recipe = "flm".into(),
                    2 => {
                        changed.models.pop();
                    }
                    _ => changed.models.push(changed.models.last().unwrap().clone()),
                }
                assert!(
                    panel.validate_choice(&changed).is_err(),
                    "fallback={fallback}, change={change}"
                );
            }
            let mut expired = catalog.clone();
            expired.topology_observation.expire_for_test();
            assert!(
                panel
                    .validate_choice(&expired)
                    .unwrap_err()
                    .contains("expired")
            );
            panel.catalog = expired;
            assert!(panel.setup_request().unwrap_err().contains("expired"));
            assert!(panel.validate_choice(&catalog).is_err());
        }
    }

    #[tokio::test]
    async fn manual_setup_follows_downloaded_routes_without_pinning_fallbacks() {
        use u_forge_core::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
        let server = crate::startup_tests::FakeLemonade::configured();
        server.respond(
            "/v1/system-info",
            Some(serde_json::json!({
                "devices": {"cpu": {"available": true}, "nvidia_gpu": [{"available": true}]},
                "recipes": {"llamacpp": {"backends": {
                    "cpu": {"state": "installed", "devices": ["cpu"]},
                    "cuda": {"state": "installed", "devices": ["nvidia_gpu"]}
                }}}
            })),
        );
        let catalog = LemonadeServerCatalog::discover_with_connection(server.connection())
            .await
            .unwrap();
        let mut config = AppConfig::default();
        config.initialize_hardware_profile(&catalog);
        for (mode, backend) in [(Performance, "cuda"), (PowerSaver, "cpu")] {
            config.chat.routing_preference = Some(mode);
            let mut panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config);
            let request = panel.setup_request().unwrap();
            assert_eq!(request.chat_model.id, "Gemma-4-E4B-it-GGUF");
            assert_eq!(request.preferred_device, ChatDevice::Auto);
            assert_eq!(request.chat_pin, None);
            assert_eq!(
                manual_setup_backend(&config, &catalog, &request.chat_model.id)
                    .unwrap()
                    .as_deref(),
                Some(backend)
            );
            let mut changed = catalog.clone();
            changed
                .models
                .iter_mut()
                .find(|m| m.id == request.chat_model.id)
                .unwrap()
                .checkpoint
                .push_str("-new");
            assert!(panel.validate_choice(&changed).is_err());
        }

        config.chat.gpu.model = Some("not-in-catalog".into());
        let mut panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config);
        assert!(
            panel
                .setup_request()
                .unwrap_err()
                .contains("pin unavailable")
        );
        panel.choose_model(0);
        let request = panel.setup_request().unwrap();
        assert_eq!(request.chat_pin.as_deref(), Some("Gemma-4-E4B-it-GGUF"));
        panel.cycle_device(); // The model and GPU together are exact.
        let request = panel.setup_request().unwrap();
        assert_eq!(request.preferred_device, ChatDevice::Gpu);
        assert_eq!(request.chat_pin.as_deref(), Some("Gemma-4-E4B-it-GGUF"));
        assert_eq!(
            manual_setup_backend(&panel.config, &catalog, &request.chat_model.id)
                .unwrap()
                .as_deref(),
            Some("cuda")
        );
        let mut cpu_only = catalog.clone();
        cpu_only.backends.retain(|b| b.backend != "cuda");
        assert!(panel.validate_choice(&cpu_only).is_err());
        assert!(manual_setup_backend(&panel.config, &cpu_only, &request.chat_model.id).is_err());
    }

    #[test]
    fn recommendation_requires_tools_and_thinking_without_hiding_other_models() {
        let catalog = LemonadeServerCatalog {
            models: vec![
                chat_model("plain", &[], true),
                chat_model("tools-only", &["tool-calling"], true),
                chat_model("recommended", &["tool-calling", "reasoning"], false),
            ],
            ..Default::default()
        };

        let panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &AppConfig::default());

        assert!(panel.selected_model().is_none());
        assert_eq!(
            panel
                .chat_models
                .iter()
                .find(|m| m.is_recommended())
                .unwrap()
                .id,
            "recommended"
        );
        assert!(panel.recommended("recommended"));
        assert!(!panel.recommended("tools-only"));
        assert_eq!(panel.chat_models.len(), 3);
    }

    #[test]
    fn save_requires_an_explicit_replacement_for_an_unavailable_pin() {
        let mut config = AppConfig::default();
        config.chat.gpu.model = Some("guest".into());
        config.chat.npu.model = Some("another-pin".into());
        let mut catalog = LemonadeServerCatalog {
            models: vec![chat_model("fallback", &["reasoning", "tool-calling"], true)],
            ..Default::default()
        };
        catalog.set_devices_for_test(serde_json::json!({"cpu":{"available":true}}));
        catalog
            .backends
            .push(u_forge_core::lemonade::InstalledBackend {
                recipe: "llamacpp".into(),
                backend: "cpu".into(),
                devices: vec!["cpu".into()],
                state: "installed".into(),
                ..Default::default()
            });
        let mut panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config);
        assert!(!panel.is_complete());
        assert!(panel.setup_request().unwrap_err().contains("guest"));
        panel.cycle_device(); // Auto and GPU share a model preference.
        assert!(panel.setup_request().unwrap_err().contains("guest"));
        panel.cycle_device();
        assert!(panel.setup_request().unwrap_err().contains("another-pin"));
        panel.cycle_device(); // CPU is unpinned.
        assert!(panel.setup_request().unwrap().chat_pin.is_none());
        panel.cycle_device();
        catalog.models.push(chat_model("guest", &[], true));
        panel.refresh_catalog(&catalog);
        assert_eq!(panel.setup_request().unwrap().chat_model.id, "guest");
        catalog.models.pop();
        panel.refresh_catalog(&catalog);
        assert!(panel.setup_request().is_err());
        panel.choose_model(0);
        let replacement = panel.setup_request().unwrap();
        assert_eq!(replacement.chat_model.id, "fallback");
        assert_eq!(replacement.chat_pin.as_deref(), Some("fallback"));
    }

    #[test]
    fn setup_keeps_exact_flm_unavailable_until_chat_weights_are_ready() {
        use u_forge_core::lemonade::InstalledBackend;
        let mut flm = chat_model("gemma4-it-e4b-FLM", &[], false);
        flm.recipe = "flm".into();
        let mut catalog = LemonadeServerCatalog {
            models: vec![chat_model("cpu-chat", &[], true), flm],
            ..Default::default()
        };
        catalog.set_devices_for_test(serde_json::json!({
            "cpu": {"available": true}, "amd_npu": {"available": true, "family": "XDNA2"}
        }));
        for (recipe, backend, device) in [("llamacpp", "cpu", "cpu"), ("flm", "npu", "amd_npu")] {
            catalog.backends.push(InstalledBackend {
                recipe: recipe.into(),
                backend: backend.into(),
                devices: vec![device.into()],
                state: "installed".into(),
                ..Default::default()
            });
        }
        let mut config = AppConfig::default();
        config.chat.preferred_device = ChatDevice::Npu;
        config.chat.npu.model = Some("gemma4-it-e4b-FLM".into());
        config.chat.rerank = false;
        config.embedding.high_quality_embedding = false;
        config.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
        config.embedding.standard.npu_enabled = false;
        let mut panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config);
        assert!(!panel.is_complete());
        assert!(panel.resolved_chat.is_none());
        assert_eq!(panel.selected_model().unwrap().id, "gemma4-it-e4b-FLM");
        assert!(
            panel
                .chat_diagnostic
                .as_deref()
                .unwrap()
                .contains("Download the model on this server")
        );
        catalog.models[0].downloaded = false;
        panel.refresh_catalog(&catalog);
        assert!(panel.resolved_chat.is_none());
        assert!(
            panel
                .chat_diagnostic
                .as_deref()
                .unwrap()
                .contains("Download the model on this server")
        );
        catalog.models[1].downloaded = true;
        panel.refresh_catalog(&catalog);
        assert_eq!(
            panel.resolved_chat.as_ref().unwrap().device(),
            ChatDevice::Npu
        );
        assert!(panel.is_complete());

        catalog.backends.pop();
        panel.refresh_catalog(&catalog);
        assert!(
            panel
                .chat_diagnostic
                .as_deref()
                .unwrap()
                .contains("FLM backend not reported")
        );
        catalog.models.pop();
        panel.refresh_catalog(&catalog);
        assert!(
            panel
                .chat_diagnostic
                .as_deref()
                .unwrap()
                .contains("No eligible FLM chat model")
        );
        catalog.diagnostics.system_info = Some("private endpoint".into());
        panel.refresh_catalog(&catalog);
        let reason = panel.chat_diagnostic.as_deref().unwrap();
        assert!(reason.contains("system-info failed"), "{reason}");
        assert!(!reason.contains("private endpoint"));
        assert!(!panel.is_complete());
    }

    #[test]
    fn setup_prefers_runnable_profiles_until_explicit_install_and_respects_pins() {
        use u_forge_core::lemonade::{InstalledBackend, system_info::AmdDevices};
        let mut catalog = LemonadeServerCatalog {
            models: vec![chat_model("existing", &[], true)],
            amd_devices: AmdDevices::from_system_info(&serde_json::json!({"devices":{
                "amd_gpu":[{"available":true,"family":"gfx1151"}],
                "amd_npu":{"available":true,"family":"XDNA2"}
            }})),
            ..Default::default()
        };
        for (recipe, backend, id) in [
            ("loom", "hrx", "gemma-4-E4B-it-Loom"),
            ("gufo", "rocm", "Qwen4-35B-A3B-Gufo"),
        ] {
            catalog.backends.push(InstalledBackend {
                recipe: recipe.into(),
                backend: backend.into(),
                devices: vec!["amd_gpu".into()],
                state: "installable".into(),
                ..Default::default()
            });
            let mut model = chat_model(id, &["reasoning", "tool-calling"], false);
            model.recipe = recipe.into();
            catalog.models.push(model);
        }
        // A blocked first-run snapshot must not become a saved CPU/NPU preference.
        let mut config = u_forge_core::AppConfig::default();
        config.lemonade.hardware_profile_initialized = false;
        for b in &mut catalog.backends {
            b.state = "action_required".into();
        }
        catalog.set_devices_for_test(serde_json::json!({"cpu":{"available":true},"amd_gpu":[{"available":true,"family":"gfx1151"}],"amd_npu":{"available":true,"family":"XDNA2"}}));
        catalog.backends.push(InstalledBackend {
            recipe: "llamacpp".into(),
            backend: "cpu".into(),
            devices: vec!["cpu".into()],
            state: "installed".into(),
            ..Default::default()
        });
        assert!(config.initialize_hardware_profile(&catalog));
        let panel = |pin: Option<&str>| {
            let mut config = config.clone();
            config.chat.gpu.model = pin.map(str::to_owned);
            SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config)
        };
        let id = |p: &SetupPanel| p.selected_model().unwrap().id.clone();
        let mut auto = panel(None);
        let mut pinned = panel(Some("existing"));
        assert_eq!(id(&auto), "existing");
        for b in &mut catalog.backends[..2] {
            b.state = "installable".into();
        }
        auto.refresh_catalog(&catalog);
        pinned.refresh_catalog(&catalog);
        assert_eq!(id(&auto), "existing");
        assert!(auto.setup_request().unwrap().chat_pin.is_none());
        for b in &mut catalog.backends[..2] {
            b.state = "installed".into();
        }
        for m in &mut catalog.models {
            m.downloaded = true;
        }
        auto.refresh_catalog(&catalog);
        assert_eq!(id(&auto), "Qwen4-35B-A3B-Gufo");
        assert_eq!(id(&pinned), "existing");
        assert!(!pinned.recommended(&id(&pinned)));
        auto.cycle_device(); // GPU
        assert_eq!(id(&auto), "Qwen4-35B-A3B-Gufo");
        auto.cycle_device(); // NPU, no FLM in this catalog
        assert!(auto.chat_models.is_empty());
        assert!(auto.setup_request().is_err());
        auto.cycle_device(); // CPU
        assert_eq!(auto.chat_models.len(), 1);
        assert_eq!(auto.setup_request().unwrap().chat_model.id, "existing");
        auto.config.chat.cpu.model = Some("gemma-4-E4B-it-Loom".into());
        auto.refresh_catalog(&catalog);
        assert!(
            auto.setup_request()
                .unwrap_err()
                .contains("unavailable for CPU")
        );
        auto.cycle_device(); // Auto
        catalog.models.pop(); // Guests are hidden until installed.
        auto.refresh_catalog(&catalog);
        pinned.refresh_catalog(&catalog);
        assert_eq!(id(&auto), "gemma-4-E4B-it-Loom");
        assert!(
            auto.chat_diagnostic
                .as_ref()
                .unwrap()
                .contains("catalog choice")
        );
        assert_eq!(id(&pinned), "existing");
        catalog.amd_devices.npu = None;
        auto.refresh_catalog(&catalog);
        assert_eq!(id(&auto), "gemma-4-E4B-it-Loom");
        assert!(
            auto.chat_diagnostic
                .as_ref()
                .unwrap()
                .contains("Performance")
        );
        catalog.backends[0].state = "unsupported".into();
        auto.refresh_catalog(&catalog);
        assert_eq!(id(&auto), "existing");
        assert!(auto.chat_diagnostic.as_ref().unwrap().contains("existing"));
        catalog.backends[0].state = "installed".into();
        for devices in [
            serde_json::json!({"nvidia_gpu":[{"available":true,"family":"gfx1151"}]}),
            serde_json::json!({"cpu":{"available":true,"name":"Ryzen AI"}}),
            serde_json::json!({"amd_gpu":[{"family":"gfx1151"}]}),
            serde_json::json!({"amd_gpu":[{"available":true}]}),
            serde_json::json!({"amd_gpu":[{"available":true,"family":"gfx1200","vram_gb":16.0}]}),
            serde_json::json!({"amd_gpu":[{"available":true,"family":"gfx1201","vram_gb":8.0}]}),
        ] {
            catalog.amd_devices =
                AmdDevices::from_system_info(&serde_json::json!({"devices":devices}));
            auto.refresh_catalog(&catalog);
            assert_eq!(id(&auto), "existing");
        }
        catalog.amd_devices = AmdDevices::from_system_info(&serde_json::json!({"devices":{
            "amd_gpu":[{"available":true,"family":"gfx1201","vram_gb":16.0}]
        }}));
        auto.refresh_catalog(&catalog);
        assert_eq!(id(&auto), "gemma-4-E4B-it-Loom");
    }

    #[test]
    fn setup_distinguishes_optional_and_required_updates_for_downloaded_loom() {
        use u_forge_core::lemonade::{CatalogModel, InstalledBackend, system_info::AmdDevices};

        let mut loom = chat_model("gemma-4-E4B-it-Loom", &[], true);
        loom.recipe = "loom".into();
        let mut catalog = LemonadeServerCatalog {
            amd_devices: AmdDevices::from_system_info(&serde_json::json!({"devices":{
                "amd_gpu":[{"available":true,"family":"gfx1151"}]
            }})),
            backends: vec![
                InstalledBackend {
                    recipe: "loom".into(),
                    backend: "hrx".into(),
                    devices: vec!["amd_gpu".into()],
                    state: "update_available".into(),
                    ..Default::default()
                },
                InstalledBackend {
                    recipe: "llamacpp".into(),
                    backend: "cpu".into(),
                    devices: vec!["cpu".into()],
                    state: "update_available".into(),
                    ..Default::default()
                },
            ],
            models: vec![loom],
            ..Default::default()
        };
        catalog.set_devices_for_test(
            serde_json::json!({"amd_gpu":[{"available":true,"family":"gfx1151"}]}),
        );
        catalog.models.extend(
            initial_setup_components()
                .into_iter()
                .filter(|component| component.required)
                .map(|component| CatalogModel {
                    id: component.model_id.into(),
                    recipe: "llamacpp".into(),
                    checkpoint: component.checkpoint.unwrap_or_default().into(),
                    labels: component
                        .required_label
                        .into_iter()
                        .map(str::to_owned)
                        .collect(),
                    downloaded: true,
                    ..Default::default()
                }),
        );
        let mut config = AppConfig::default();
        let mut panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config);
        let request = panel.setup_request().unwrap();
        assert_eq!(request.chat_model.id, "gemma-4-E4B-it-Loom");
        assert!(!request.high_quality_embedding);
        assert!(panel.is_complete());

        // Same downloaded baseline, but the optional HQ model is absent.
        config.embedding.high_quality_embedding = true;
        let mut with_hq = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config);
        assert!(with_hq.setup_request().unwrap().high_quality_embedding);
        assert!(!with_hq.is_complete());

        let row = panel
            .backend_groups
            .iter()
            .flat_map(|group| &group.rows)
            .find(|row| row.recipe == "loom")
            .unwrap();
        assert_eq!(row.tags[0].label, "Update available");
        assert_eq!(row.control_label(), "Installed");
        assert!(!row.can_install());

        catalog.backends[0].state = "update_required".into();
        panel.refresh_catalog(&catalog);
        assert!(panel.setup_request().is_err());
        panel.choose_model(0);
        assert_eq!(
            panel.setup_request().unwrap().chat_model.id,
            "gemma-4-E4B-it-Loom"
        );
        assert!(!panel.is_complete());
        let row = panel
            .backend_groups
            .iter()
            .flat_map(|group| &group.rows)
            .find(|row| row.recipe == "loom")
            .unwrap();
        assert_eq!(row.tags[0].label, "Update required");
        assert_eq!(row.control_label(), "Update");
        assert!(row.can_install());

        catalog.backends[1].state = "update_required".into();
        panel.refresh_catalog(&catalog);
        assert!(
            panel
                .component_rows
                .iter()
                .all(|row| !row.backend_ready && row.status == "llamacpp backend update required")
        );
    }

    #[test]
    fn model_picker_retains_plain_choices_without_recommendations() {
        let catalog = LemonadeServerCatalog {
            models: vec![chat_model("plain", &[], true)],
            ..Default::default()
        };
        let panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &AppConfig::default());

        assert!(!panel.recommended("plain"));
        assert!(panel.selected_model().is_none());
        assert_eq!(panel.chat_models[0].id, "plain");
    }

    #[test]
    fn downloads_require_unique_ids_and_worker_release() {
        use serde_json::json;
        for running in [Some(true), None, Some(false)] {
            let jobs = parse_download_jobs(&json!([{
                "id":"model:a", "job_id":"legacy", "status":"error", "running":running
            }]))
            .unwrap();
            assert_eq!(jobs[0].id, "model:a");
            assert_eq!(jobs[0].retryable(), running == Some(false));
        }
        assert!(parse_download_jobs(&json!([{"id":"a"},{"download_id":"a"}])).is_err());
        assert!(parse_download_jobs(&json!([{"model_name":"a"}])).is_err());
    }

    #[test]
    fn reopen_recovers_server_status_without_overwriting_newer_jobs() {
        use serde_json::json;
        let mut panel = SetupPanel::new(
            LemonadeOwnership::External,
            &Default::default(),
            &AppConfig::default(),
        );
        let old = panel.begin_download_refresh();
        let latest = panel.begin_download_refresh();
        panel.finish_download_refresh(
            latest,
            Ok(json!([
                {"id":"model:a","status":"completed","running":true},
                {"id":"model:b","status":"error","running":true},
                {"id":"model:c","status":"downloading","running":true}
            ])),
        );
        panel.finish_download_refresh(old, Ok(json!([])));
        assert_eq!(panel.downloads[0].operation(), None);
        assert_eq!(panel.downloads[1].operation(), None);
        assert!(panel.downloads[2].allows(DownloadAction::Cancel));
        assert!(!panel.downloads[2].allows(DownloadAction::Remove));
        panel.set_downloads(&json!([
            {"id":"model:a","status":"completed","running":false},
            {"id":"model:b","status":"error","running":false}
        ]));
        assert!(panel.downloads[0].allows(DownloadAction::Remove));
        assert!(!panel.downloads[0].retryable());
        assert_eq!(
            panel.downloads[1].operation(),
            Some(SetupDownloadOperation::Retry)
        );
        let revision = panel.begin_download_refresh();
        panel.finish_download_refresh(revision, Err(anyhow::anyhow!("disconnected")));
        assert!(panel.downloads.is_empty());
        assert!(panel.download_error.is_some());
    }

    #[test]
    fn parses_current_and_legacy_download_collections() {
        let jobs = parse_download_jobs(&serde_json::json!({
            "downloads": [{
                "job_id": "job-1",
                "model_name": "model-a",
                "status": "downloading",
                "percent": 25.0
            }]
        }))
        .unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].id, "job-1");
        assert_eq!(jobs[0].progress, Some(25.0));
    }

    #[test]
    fn setup_does_not_require_deferred_downloads_or_clear_hq() {
        use u_forge_core::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
        let mut config = AppConfig::default();
        config.chat.routing_preference = Some(PowerSaver);
        config.embedding.standard.npu_enabled = true;
        config.embedding.high_quality_embedding = true;
        config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Gpu;
        config.reranking.llamacpp_device = LlamaCppDevice::Gpu;
        let roles = |cfg: &AppConfig| SetupRoles::from_config(cfg, LemonadeOwnership::Embedded);

        let saver = roles(&config);
        assert!(saver.includes(SetupRole::StandardEmbedding, true));
        assert!(saver.includes(SetupRole::NpuEmbedding, true));
        for role in [SetupRole::HighQualityEmbedding, SetupRole::Reranking] {
            assert!(!saver.includes(role, true));
        }
        assert!(saver.validate_hq_request(true).is_ok());
        let panel = SetupPanel::new(LemonadeOwnership::External, &Default::default(), &config);
        assert!(panel.high_quality_embedding);
        assert_eq!(panel.component_rows.len(), 2);
        assert!(
            panel
                .component_rows
                .iter()
                .all(|row| row.label.starts_with("StandardEmbedding:")
                    || row.label.starts_with("NpuEmbedding:"))
        );
        config.chat.routing_preference = Some(Performance);
        assert!(roles(&config).includes(SetupRole::Reranking, true));
        config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Cpu;
        assert_eq!(
            roles(&config).includes(SetupRole::HighQualityEmbedding, true),
            cfg!(target_os = "linux")
        );
    }

    #[test]
    fn saver_exact_roles_do_not_bootstrap_defaults_or_enable_disabled_lanes() {
        use u_forge_core::config::{ExactSelection, ExecutionTarget};
        let mut config = AppConfig::default();
        config.chat.routing_preference =
            Some(u_forge_core::routing_policy::ManualRoutingPreference::PowerSaver);
        config.embedding.standard.npu_enabled = true;
        config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
        config.embedding.high_quality_embedding = true;
        config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Gpu;
        config.reranking.llamacpp_device = LlamaCppDevice::Gpu;
        let gpu = |model: &str| {
            Some(ExactSelection {
                model: model.into(),
                target: ExecutionTarget::Gpu,
            })
        };
        config.selections.standard = gpu("Standard");
        config.selections.high_quality = gpu("HQ");
        config.selections.reranking = gpu("Rank");
        let roles = SetupRoles::from_config(&config, LemonadeOwnership::Embedded);
        assert!(!roles.includes(SetupRole::NpuEmbedding, true));
        for role in [
            SetupRole::StandardEmbedding,
            SetupRole::HighQualityEmbedding,
            SetupRole::Reranking,
        ] {
            assert!(roles.includes(role, true));
            assert!(!roles.includes_default(&config, role, true));
        }
        config.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
        config.reranking.llamacpp_device = LlamaCppDevice::Disabled;
        let roles = SetupRoles::from_config(&config, LemonadeOwnership::Embedded);
        for role in [
            SetupRole::StandardEmbedding,
            SetupRole::NpuEmbedding,
            SetupRole::HighQualityEmbedding,
            SetupRole::Reranking,
        ] {
            assert!(!roles.includes(role, true));
        }
    }

    #[test]
    fn npu_permission_does_not_enable_disabled_or_deferred_llama_or_external_hq() {
        let mut config = AppConfig::default();
        config.chat.routing_preference =
            Some(u_forge_core::routing_policy::ManualRoutingPreference::PowerSaver);
        config.embedding.standard.npu_enabled = true;
        config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Cpu;
        config.embedding.high_quality_embedding = true;
        config.chat.rerank = false;
        config.chat.preferred_device = ChatDevice::Npu;
        let mut catalog = LemonadeServerCatalog::default();
        for (recipe, backend) in [("llamacpp", "cpu"), ("llamacpp", "vulkan"), ("flm", "npu")] {
            catalog
                .backends
                .push(u_forge_core::lemonade::InstalledBackend {
                    recipe: recipe.into(),
                    backend: backend.into(),
                    state: "installable".into(),
                    ..Default::default()
                });
        }
        for device in [LlamaCppDevice::Disabled, LlamaCppDevice::Gpu] {
            config.embedding.standard.llamacpp_device = device;
            let panel = SetupPanel::new(LemonadeOwnership::External, &catalog, &config);
            let relevant = panel
                .backend_groups
                .iter()
                .flat_map(|g| &g.rows)
                .filter(|r| r.relevant)
                .map(|r| r.backend.as_str())
                .collect::<Vec<_>>();
            assert_eq!(relevant, ["npu"]);
            assert_eq!(panel.component_rows.len(), 1);
            let row = &panel.component_rows[0];
            assert!(row.label.starts_with("NpuEmbedding:"));
            assert_eq!(row.state, SetupComponentState::Missing);
            assert!(!row.ready());
        }
    }

    #[test]
    fn onboarding_tracks_the_standard_pull_then_shows_only_the_serving_route() {
        let mut config = AppConfig::default();
        config.embedding.standard.npu_enabled = true;
        let mut panel = SetupPanel::new(LemonadeOwnership::Embedded, &Default::default(), &config);
        let standard = initial_setup_components()
            .into_iter()
            .find(|component| component.role == SetupRole::StandardEmbedding)
            .unwrap();
        let registration = standard.pull_spec().model_name;
        panel
            .progress
            .insert(registration.to_owned(), " 42%".into());
        let pending = panel.bootstrap_models(true, None, |_| false);
        assert!(
            pending
                .iter()
                .any(|(name, status)| name.ends_with(standard.model_id)
                    && status == "Downloading 42%")
        );
        let ready = panel.bootstrap_models(false, Some(registration), |_| false);
        let standard_rows: Vec<_> = ready
            .iter()
            .filter(|(name, _)| name.starts_with("Standard embedding:"))
            .collect();
        assert_eq!(standard_rows.len(), 1);
        assert!(standard_rows[0].0.ends_with(registration));
        assert_eq!(standard_rows[0].1, "Ready");
    }

    #[test]
    fn enabled_roles_stay_visible_when_their_models_are_missing() {
        let catalog = LemonadeServerCatalog {
            models: vec![chat_model("chat", &[], true)],
            backends: vec![u_forge_core::lemonade::InstalledBackend {
                recipe: "llamacpp".into(),
                backend: "cpu".into(),
                state: "installed".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut config = AppConfig::default();
        config.embedding.standard.npu_enabled = true;
        config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Cpu;
        config.embedding.high_quality_embedding = true;
        let panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config);
        assert_eq!(
            panel.component_rows.len(),
            if cfg!(target_os = "linux") { 4 } else { 3 }
        );
        assert!(
            panel
                .component_rows
                .iter()
                .all(|row| row.state == SetupComponentState::Missing)
        );
        assert!(!panel.is_complete());

        // Disabling rerank in chat settings is enough even when a device is configured.
        config.chat.rerank = false;
        config.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
        let mut panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config);
        assert!(
            panel
                .component_rows
                .iter()
                .any(|row| row.label.starts_with("NpuEmbedding:"))
        );
        assert!(
            !panel
                .component_rows
                .iter()
                .any(|row| row.label.starts_with("StandardEmbedding:"))
        );
        config.embedding.standard.npu_enabled = false;
        panel.set_profile(config);
        panel.high_quality_embedding = false;
        panel.refresh_catalog(&catalog);
        assert!(panel.component_rows.is_empty());
        assert!(!panel.is_complete());
    }

    #[tokio::test]
    async fn automatic_setup_requests_one_supported_standard_recipe() {
        use u_forge_core::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
        let server = crate::startup_tests::FakeLemonade::configured();
        server.respond(
            "/v1/system-info",
            Some(serde_json::json!({
                "devices": {
                    "cpu":{"available":true},
                    "amd_gpu":[{"available":true,"family":"gfx1151"}],
                    "amd_npu":{"available":true,"family":"XDNA2"}
                },
                "recipes": {
                    "llamacpp":{"backends":{
                        "cpu":{"state":"installed","devices":["cpu"]},
                        "vulkan":{"state":"installed","devices":["amd_gpu"]}
                    }},
                    "flm":{"backends":{"npu":{"state":"installed","devices":["amd_npu"]}}}
                }
            })),
        );
        let models: Vec<_> = initial_setup_components()
            .into_iter()
            .filter(|c| {
                matches!(
                    c.role,
                    SetupRole::StandardEmbedding | SetupRole::NpuEmbedding
                )
            })
            .map(|c| {
                serde_json::json!({"id":c.model_id,"recipe":c.recipe,"checkpoint":c.checkpoint,
                "labels":["embeddings"],"downloaded":false})
            })
            .collect();
        server.respond("/v1/models", Some(serde_json::json!({"data":models})));
        let catalog = LemonadeServerCatalog::discover_with_connection(server.connection())
            .await
            .unwrap();
        let mut config = AppConfig::default();
        config.embedding.standard.llamacpp_device = LlamaCppDevice::Auto;
        config.chat.rerank = false;
        for (mode, npu, expected) in [
            (Performance, true, "vulkan"),
            (PowerSaver, true, "npu"),
            (PowerSaver, false, "cpu"),
        ] {
            config.chat.routing_preference = Some(mode);
            config.embedding.standard.npu_enabled = npu;
            let roles = SetupRoles::from_config(&config, LemonadeOwnership::External);
            let rows = component_rows(&catalog, &config, roles, false);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].target.as_ref().unwrap().backend, expected);
        }
    }

    #[test]
    fn downloaded_gguf_does_not_satisfy_a_different_backend() {
        let component = initial_setup_components()
            .into_iter()
            .find(|c| c.role == SetupRole::StandardEmbedding)
            .unwrap();
        let mut catalog = LemonadeServerCatalog {
            backends: vec![u_forge_core::lemonade::InstalledBackend {
                recipe: "llamacpp".into(),
                backend: "cpu".into(),
                state: "installed".into(),
                ..Default::default()
            }],
            models: vec![u_forge_core::lemonade::CatalogModel {
                id: component.model_id.into(),
                recipe: "llamacpp".into(),
                checkpoint: component.checkpoint.unwrap().into(),
                labels: ["embeddings".into()].into(),
                downloaded: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut config = AppConfig::default();
        config.chat.rerank = false;
        config.embedding.standard.llamacpp_device = LlamaCppDevice::Gpu;
        let mut panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config);
        assert_eq!(panel.component_rows[0].state, SetupComponentState::Ready);
        assert!(!panel.component_rows[0].ready());
        catalog.backends[0].backend = "vulkan".into();
        panel.refresh_catalog(&catalog);
        assert!(panel.component_rows[0].ready());
        assert_eq!(panel.component_rows[0].status, "downloaded");
        config.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
        panel.set_profile(config);
        assert!(!panel.component_rows[0].ready());
    }

    #[test]
    fn missing_model_reports_backend_prerequisite_before_registration() {
        let mut catalog = LemonadeServerCatalog {
            backends: vec![u_forge_core::lemonade::InstalledBackend {
                recipe: "flm".to_string(),
                backend: "npu".to_string(),
                state: "installable".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut config = AppConfig::default();
        config.embedding.standard.npu_enabled = true;
        let roles = SetupRoles::from_config(&config, LemonadeOwnership::Embedded);
        let rows = component_rows(&catalog, &config, roles, false);
        let flm = rows
            .iter()
            .find(|row| row.label.contains("embed-gemma-300m-FLM"))
            .unwrap();
        assert_eq!(flm.status, "flm backend install required");
        assert!(!flm.backend_ready);

        catalog.backends[0].state = "installed".to_string();
        let rows = component_rows(&catalog, &config, roles, false);
        let flm = rows
            .iter()
            .find(|row| row.label.contains("embed-gemma-300m-FLM"))
            .unwrap();
        assert_eq!(flm.status, "model registration required");
        assert!(flm.backend_ready);
    }

    #[test]
    fn backend_page_excludes_unsupported_options() {
        let catalog = LemonadeServerCatalog {
            backends: vec![
                u_forge_core::lemonade::InstalledBackend {
                    recipe: "llamacpp".to_string(),
                    backend: "rocm".to_string(),
                    state: "unsupported".to_string(),
                    ..Default::default()
                },
                u_forge_core::lemonade::InstalledBackend {
                    recipe: "flm".to_string(),
                    backend: "npu".to_string(),
                    state: "installable".to_string(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let rows = backend_rows(&catalog);
        assert_eq!(rows.len(), 1);
        assert!(
            rows.iter()
                .any(|row| row.recipe == "flm" && row.can_install())
        );
        assert!(!rows.iter().any(|row| row.backend == "rocm"));
    }

    #[test]
    fn blocked_rows_offer_host_specific_guidance_not_server_commands() {
        let catalog = LemonadeServerCatalog {
            backends: vec![u_forge_core::lemonade::InstalledBackend {
                recipe: "gufo".into(),
                backend: "rocm".into(),
                format: "container".into(),
                state: "action_required".into(),
                message: "Account cannot open the GPU devices".into(),
                action: "arbitrary command".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let row = backend_rows(&catalog).pop().unwrap();
        assert!(!row.can_install());
        assert!(row.message.contains("cannot open"));
        let steps = row.operator_steps(LemonadeOwnership::Embedded).unwrap();
        assert!(steps.contains("crun") && steps.contains("id -nG"));
        assert!(!steps.contains("arbitrary command"));
        let remote = row.operator_steps(LemonadeOwnership::External).unwrap();
        assert!(remote.contains("server operator") && !remote.contains("podman info"));
    }

    #[test]
    fn external_confirmation_is_single_use_and_specific_to_the_requested_job() {
        let mut panel = SetupPanel::new(
            LemonadeOwnership::External,
            &Default::default(),
            &AppConfig::default(),
        );
        let install = || ExternalAction::Install("gufo".into(), "rocm".into());
        assert!(!panel.confirm_action(install()));
        assert!(
            !panel.confirm_action(ExternalAction::Provision(SetupChatTarget {
                id: "chat".into(),
                recipe: "llamacpp".into(),
                checkpoint: "artifact".into(),
                artifacts: Default::default(),
                origin: Default::default()
            }))
        );
        assert!(!panel.confirm_action(install()));
        assert!(panel.confirm_action(install()));
        assert!(!panel.confirm_action(install()));
        panel.refresh_catalog(&Default::default());
        assert!(!panel.confirm_action(install()));
    }

    #[test]
    fn backend_groups_keep_recipe_variants_together_and_describe_targets() {
        use u_forge_core::lemonade::{InstalledBackend, catalog::RecipeMetadata};
        let mut catalog = LemonadeServerCatalog::default();
        for (recipe, backend, state, device) in [
            ("flm", "npu", "installed", "amd_npu"),
            ("llamacpp", "vulkan", "installable", "amd_igpu"),
            ("llamacpp", "cpu", "installed", "cpu"),
        ] {
            catalog.backends.push(InstalledBackend {
                recipe: recipe.into(),
                backend: backend.into(),
                state: state.into(),
                devices: vec![device.into()],
                ..Default::default()
            });
        }
        catalog.recipes.insert(
            "llamacpp".into(),
            RecipeMetadata {
                display_name: "llama.cpp".into(),
                order: Some(0),
                default_backend: Some("vulkan".into()),
                ..Default::default()
            },
        );
        let groups = backend_groups(&catalog, &AppConfig::default(), &[], &[]);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].title, "llama.cpp");
        assert_eq!(groups[0].rows.len(), 2);
        assert_eq!(groups[1].title, "flm");

        let vulkan = groups[0]
            .rows
            .iter()
            .find(|row| row.backend == "vulkan")
            .unwrap();
        let labels: Vec<_> = vulkan.tags.iter().map(|tag| tag.label.as_str()).collect();
        assert!(labels.contains(&"Available"));
        assert!(labels.contains(&"Server default"));
        assert!(labels.contains(&"AMD iGPU"));
    }

    #[test]
    fn backend_filter_defaults_to_current_features_and_show_all_exposes_future_engines() {
        use u_forge_core::lemonade::{InstalledBackend, catalog::RecipeMetadata};
        let mut catalog = LemonadeServerCatalog::default();
        for recipe in ["llamacpp", "future", "gufo", "loom", "flm"] {
            let mut model = chat_model(recipe, &[], true);
            model.recipe = recipe.into();
            catalog.models.push(model);
            catalog.backends.push(InstalledBackend {
                recipe: recipe.into(),
                backend: "cpu".into(),
                state: "installed".into(),
                ..Default::default()
            });
        }
        catalog.recipes.insert(
            "future".into(),
            RecipeMetadata {
                display_name: "New Engine".into(),
                modality: "Text".into(),
                supported_modes: vec!["chat".into()],
                order: Some(0),
                ..Default::default()
            },
        );
        let mut config = AppConfig::default();
        config.chat.preferred_device = ChatDevice::Cpu;
        config.embedding.standard.npu_enabled = false;
        let mut panel = SetupPanel::new(LemonadeOwnership::Embedded, &catalog, &config);
        assert_eq!(panel.backend_groups.len(), 5);
        let first = &panel.backend_groups[0];
        assert_eq!(first.title, "New Engine");
        assert_eq!(first.summary, "Text · Server modes: chat");
        assert!(!first.relevant);
        assert_eq!(panel.chat_models.len(), 1);
        assert_eq!(panel.chat_models[0].recipe, "llamacpp");
        assert_eq!(
            panel.backend_groups.iter().filter(|g| g.relevant).count(),
            1
        );
        assert!(
            panel
                .backend_groups
                .iter()
                .any(|g| g.relevant && g.summary.contains("1/1 chat"))
        );
        catalog.models.clear();
        catalog.recipes.clear();
        panel.refresh_catalog(&catalog);
        assert!(panel.chat_models.is_empty());
        assert!(
            !panel
                .backend_groups
                .iter()
                .any(|g| g.title == "New Engine" || g.summary.contains("1/1"))
        );
    }
}
