//! Ordinary chat preferences. These are catalog choices, not admitted routes.

use std::collections::BTreeMap;

use super::{ChatPhase, recommend_chat};
use crate::{
    AppConfig, ChatConfig, ChatDevice,
    config::{AutoChat, BackendChat},
    lemonade::{
        BackendState, Capability, LemonadeServerCatalog, ModelSelector, SelectedModel,
        catalog::LogicalModelId,
        selector::is_gpu_backend,
        topology::{DeviceKind, InventoryStatus},
    },
    routing_policy::{
        DeviceStatus, EligibleRoute, ManualRoutingPreference, PinStatus, RouteClass, RouteDecision,
        RoutePreferences, RoutingRole, SaverDeferral, SelectionReason, resolve_route,
    },
};

/// Keep the evidence identity for revalidation even though only device and
/// model are written to the profile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatProfile {
    pub class: RouteClass,
    pub model: String,
    recipe: String,
    backend: String,
    checkpoint: String,
}

impl ChatProfile {
    /// Materialize the exact load profile, not just the GGUF registration:
    /// Auto and CPU can expose the same model with different backends.
    pub fn selected_model(&self, selector: &ModelSelector<'_>) -> Option<SelectedModel> {
        selector
            .chat_picker_models(&self.device())
            .into_iter()
            .find(|model| {
                model.model_id == self.model
                    && model.recipe == self.recipe
                    && model.checkpoint == self.checkpoint
                    && (model.recipe != "llamacpp" || model.backend.as_ref() == Some(&self.backend))
            })
    }

    /// Exact recipe backend assessed by the catalog, for Setup preflight.
    pub fn backend(&self) -> &str {
        &self.backend
    }

    pub fn device(&self) -> ChatDevice {
        match self.class {
            RouteClass::Cpu => ChatDevice::Cpu,
            RouteClass::Npu => ChatDevice::Npu,
            RouteClass::Gpu | RouteClass::GpuWithXdna => ChatDevice::Gpu,
        }
    }
}

/// Catalog result, not evidence of a live load or an admission grant.
#[derive(Debug, PartialEq, Eq)]
pub struct ChatSelection<'a> {
    pub profile: Option<&'a ChatProfile>,
    pub reason: &'static str,
}

#[derive(Clone, Copy, Default)]
struct Intent<'a> {
    model: Option<&'a LogicalModelId>,
    lineup: &'a [LogicalModelId],
    require_tools: bool,
}

impl Intent<'_> {
    fn accepts(&self, catalog: &LemonadeServerCatalog, id: &str) -> bool {
        catalog
            .logical_id_for(Capability::TextGeneration, id)
            .is_some_and(|logical| self.model.is_none_or(|wanted| *wanted == logical))
            && (!self.require_tools
                || catalog
                    .models
                    .iter()
                    .any(|m| m.id == id && m.supports_tool_calling()))
    }
}

#[derive(Default)]
pub struct ChatProfiles {
    logical_constraint: bool,
    auto_chat: AutoChat,
    choices: Vec<ChatProfile>,
    // Full activation identities, never just IDs: a ready CPU registration
    // must not promote an installable GPU backend for the same weights.
    lineup: Vec<ChatProfile>,
    // Prediction for the active profile at discovery time. Never insert a
    // provisionable registration into the serving choices.
    configured: Option<ChatProfile>,
    managed: bool,
    inventory_failure: Option<&'static str>,
    flm_failure: Option<FlmFailure>,
    flm_downloads: BTreeMap<String, bool>,
}

#[derive(Clone, Copy)]
enum FlmFailure {
    MissingWeights,
    Backend(BackendState),
    Device,
    Model,
}

impl FlmFailure {
    // Explain a rejected route, never grant one. Only use fixed labels here:
    // server diagnostics can include endpoint URLs, paths and response bodies.
    fn label(self) -> &'static str {
        match self {
            Self::MissingWeights => {
                "FLM chat weights not reported as downloaded. Download the model on this server."
            }
            Self::Backend(BackendState::Installable) => "Install the FLM backend on this server.",
            Self::Backend(BackendState::UpdateRequired) => "Update the FLM backend on this server.",
            Self::Backend(BackendState::Missing) => {
                "FLM backend not reported. Refresh system-info."
            }
            Self::Backend(_) => "FLM backend unavailable. Check its status on this server.",
            Self::Device => "No confirmed XDNA device for FLM. Check system-info.",
            Self::Model => "No eligible FLM chat model. Check the server catalog.",
        }
    }

    fn from_catalog(catalog: &LemonadeServerCatalog, downloads: &BTreeMap<String, bool>) -> Self {
        // All FLM chat registrations share the same backend and device.
        // Assess even undownloaded rows, which the picker never sees.
        let Some(id) = downloads.keys().next() else {
            return Self::Model;
        };
        let topology = catalog.topology();
        let report = topology.assess(id, Capability::TextGeneration, "npu");
        if !report.backend_state.is_ready() {
            Self::Backend(report.backend_state)
        } else if !report.target.is_some_and(|target| {
            target
                .candidate_devices
                .iter()
                .any(|d| d.kind == DeviceKind::XdnaNpu)
        }) {
            Self::Device
        } else if !downloads.values().any(|&downloaded| downloaded) {
            Self::MissingWeights
        } else {
            Self::Model
        }
    }
}

impl ChatProfiles {
    pub fn from_catalog(catalog: &LemonadeServerCatalog, config: &AppConfig) -> Self {
        Self::for_logical(catalog, config, None, &[], false)
    }

    /// Constrain both serving and acquisition without manufacturing a device
    /// pin (which would authorize GPU use in Power saver). A lineup orders
    /// ready alternatives only, like the legacy registration lineup.
    pub fn for_logical(
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
        model: Option<&LogicalModelId>,
        lineup: &[LogicalModelId],
        require_tools: bool,
    ) -> Self {
        let intent = Intent {
            model,
            lineup,
            require_tools,
        };
        // A refresh can be the first successful system-info observation.
        // Match startup's one-time GPU policy for both preview and Save
        // without initializing the draft or persisting anything here.
        let mut effective = config.clone();
        effective.initialize_hardware_profile(catalog);
        let selector = ModelSelector::new(catalog, &effective.models, &effective.embedding);
        let topology = catalog.topology();
        let mut profiles = Vec::new();
        // Resolve both ways, as at startup. An installed GPU must not hide
        // a GGUF's explicit CPU option, nor imply the CPU engine exists.
        for device in [ChatDevice::Auto, ChatDevice::Cpu] {
            for model in selector.chat_picker_models(&device) {
                let (class, backend) = match (model.recipe.as_str(), model.backend.as_deref()) {
                    ("llamacpp", Some("cpu")) => (RouteClass::Cpu, "cpu"),
                    ("llamacpp", Some(gpu)) if is_gpu_backend(Some(gpu)) => (RouteClass::Gpu, gpu),
                    ("flm", _) => (RouteClass::Npu, "npu"),
                    (recipe, _) => {
                        let Some(backend) = super::amd_chat_backend(recipe) else {
                            continue;
                        };
                        let class = if recipe == "gufo" {
                            RouteClass::GpuWithXdna
                        } else {
                            RouteClass::Gpu
                        };
                        (class, backend)
                    }
                };
                if (device == ChatDevice::Cpu) != (class == RouteClass::Cpu)
                    || model.model_id.trim().is_empty()
                    || !intent.accepts(catalog, &model.model_id)
                {
                    continue;
                }
                let report = topology.assess(&model.model_id, Capability::TextGeneration, backend);
                // Topology accepts optional updates, never required ones.
                // Only assess the backend the picker actually resolved above:
                // optional CPU updates cannot force GGUF off an installed GPU.
                if !report.confirms_class(class) {
                    continue;
                }
                let profile = ChatProfile {
                    class,
                    model: model.model_id,
                    recipe: model.recipe,
                    backend: backend.to_owned(),
                    checkpoint: model.checkpoint,
                };
                if !profiles.contains(&profile) {
                    profiles.push(profile);
                }
            }
        }
        let preferred = recommend_chat(catalog, ChatPhase::Activation, &ChatDevice::Gpu, None);
        profiles.sort_by_key(|profile| Some(profile.model.as_str()) != preferred.model);
        let inventory_failure = if catalog.diagnostics.system_info.is_some() {
            Some("Lemonade system-info failed. Reconnect to refresh inventory.")
        } else if topology.inventory_status() != InventoryStatus::Reported
            || catalog.backends.is_empty()
        {
            Some("Incomplete or expired system-info. Refresh inventory.")
        } else {
            None
        };
        let flm_downloads: BTreeMap<_, _> = catalog
            .models
            .iter()
            .filter(|m| m.recipe == "flm" && m.labels.contains("chat"))
            .map(|m| (m.id.clone(), m.downloaded))
            .collect();
        let flm_failure = (!profiles.iter().any(|p| p.class == RouteClass::Npu))
            .then(|| FlmFailure::from_catalog(catalog, &flm_downloads));
        let mut result = Self {
            lineup: if !intent.lineup.is_empty() {
                intent
                    .lineup
                    .iter()
                    .flat_map(|id| {
                        profiles.iter().filter(move |p| {
                            catalog
                                .logical_id_for(Capability::TextGeneration, &p.model)
                                .as_ref()
                                == Some(id)
                        })
                    })
                    .cloned()
                    .collect()
            } else {
                config
                    .models
                    .chat_lineup
                    .ids()
                    .iter()
                    .flat_map(|id| profiles.iter().filter(move |p| &p.model == id))
                    .cloned()
                    .collect()
            },
            choices: profiles,
            logical_constraint: model.is_some(),
            auto_chat: config.workload.auto_chat,
            configured: None,
            managed: topology.ownership() == Some(crate::lemonade::LemonadeOwnership::Embedded),
            inventory_failure,
            flm_failure,
            flm_downloads,
        };
        if config.chat.remote_chat.is_none() {
            result.configured = result.predict(catalog, &effective, intent);
        }
        result
    }

    /// Predicted managed acquisition, not evidence of loading or admission.
    pub fn configured_target(&self) -> Option<&ChatProfile> {
        self.configured.as_ref()
    }

    /// Preview a draft without offering an uninstalled model for execution.
    /// External services don't participate in automatic acquisition.
    pub fn preview(&self, chat: &ChatConfig) -> ChatSelection<'_> {
        let selection = self.resolve(chat.mode(), chat);
        if self.managed
            && let Some(target) = self.configured_target()
            && selection.profile != Some(target)
        {
            return ChatSelection {
                profile: Some(target),
                reason: "May require a download or backend install.",
            };
        }
        selection
    }

    /// Recompute after each management operation against the new inventory.
    pub fn acquisition_target(
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
    ) -> Option<ChatProfile> {
        Self::from_catalog(catalog, config).configured
    }

    fn predict(
        &self,
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
        scope: Intent<'_>,
    ) -> Option<ChatProfile> {
        let chat = &config.chat;
        let intent = BackendChat::from(chat);
        // Only unpinned Auto may trade a higher-ranked download or backend
        // install for a route the ordinary activation picker already accepts.
        let policy = self.auto_chat.effective(chat);
        if policy != AutoChat::Recommended {
            let ready = self.resolve(chat.mode(), chat).profile;
            if ready.is_some() || policy == AutoChat::ReadyOnly {
                return ready.cloned();
            }
        }

        let mut candidates = Self::provisionable(catalog, config);
        candidates
            .choices
            .retain(|p| scope.accepts(catalog, &p.model));
        candidates.lineup.clone_from(&self.lineup);
        if let Some(pin) = intent.legacy_auto_pin() {
            candidates.choices.retain(|p| p.model == pin);
        }
        candidates.resolve(chat.mode(), chat).profile.cloned()
    }

    pub(crate) fn provisionable(catalog: &LemonadeServerCatalog, config: &AppConfig) -> Self {
        let chat = &config.chat;
        let pin = chat.active_device_config().model.as_deref();
        let preferred = recommend_chat(catalog, ChatPhase::Setup, &chat.preferred_device, pin);
        let mut models = crate::lemonade::setup_chat_models(catalog);
        models.sort_by_key(|m| {
            (
                Some(m.id.as_str()) != preferred.model,
                config
                    .models
                    .llm_model_preferences
                    .iter()
                    .position(|id| id == &m.id)
                    .unwrap_or(usize::MAX),
                !m.downloaded,
            )
        });
        let mut candidates = Self::default();
        for model in models {
            if model.id.trim().is_empty()
                || model.checkpoint.trim().is_empty()
                || catalog.models.iter().filter(|m| m.id == model.id).count() != 1
                || catalog.diagnostics.blocked_acquisitions.contains(&model.id)
            {
                continue;
            }
            let backends = match model.recipe.as_str() {
                "llamacpp" => {
                    let mut choices = config.models.gpu_backend_preference(catalog);
                    choices.push("cpu".into());
                    choices
                }
                "flm" => vec!["npu".into()],
                recipe => super::amd_chat_backend(recipe)
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            };
            for backend in backends {
                let class = match backend.as_str() {
                    "cpu" => RouteClass::Cpu,
                    "npu" => RouteClass::Npu,
                    _ if model.recipe == "gufo" => RouteClass::GpuWithXdna,
                    _ => RouteClass::Gpu,
                };
                if catalog
                    .topology()
                    .assess(&model.id, Capability::TextGeneration, &backend)
                    .can_provision(class)
                {
                    candidates.choices.push(ChatProfile {
                        class,
                        model: model.id.clone(),
                        recipe: model.recipe.clone(),
                        backend,
                        checkpoint: model.checkpoint.clone(),
                    });
                }
            }
        }
        candidates
    }

    pub fn choices(&self) -> &[ChatProfile] {
        &self.choices
    }

    /// Compare devices independently of the current preference. Keep an
    /// eligible per-device pin first, then use the selector's model order.
    pub fn recommend(
        &self,
        mode: ManualRoutingPreference,
        chat: &ChatConfig,
    ) -> Option<&ChatProfile> {
        self.rank(mode, chat, RoutePreferences::default()).profile
    }

    /// Unlike the independent suggestions, a saved mode respects the
    /// requested device and active pin (the GPU pin for Auto). Keep inactive
    /// pins local to their device; they don't force that device to win.
    pub fn resolve(&self, mode: ManualRoutingPreference, chat: &ChatConfig) -> ChatSelection<'_> {
        if chat.remote_chat.is_some() {
            return ChatSelection {
                profile: None,
                reason: if chat.local_models_only {
                    "Remote selection disabled by Local models only. Choose Auto or another model."
                } else {
                    "Check the selected Lemonade provider and registration in Backend Settings."
                },
            };
        }
        let intent = BackendChat::from(chat);
        let exact = intent.selection();
        if self.logical_constraint
            && let Some(pin) = intent.legacy_auto_pin()
            && !self.choices.iter().any(|p| p.model == pin)
        {
            return ChatSelection {
                profile: None,
                reason: "Model pin unavailable for this selection. Check the registration and Downloads.",
            };
        }
        let mut selection = self.rank(
            mode,
            chat,
            RoutePreferences {
                device: Some(&chat.preferred_device),
                model_pin: exact
                    .as_ref()
                    .map(|choice| choice.model.as_str())
                    .or_else(|| intent.legacy_auto_pin()),
            },
        );
        if selection.profile.is_none() && self.auto_chat.effective(chat) == AutoChat::ReadyOnly {
            selection.reason = "Ready only: no runnable local chat model. Download a compatible model or change Auto chat in Backend Settings.";
        }
        selection
    }

    fn rank(
        &self,
        mode: ManualRoutingPreference,
        chat: &ChatConfig,
        preferences: RoutePreferences<'_>,
    ) -> ChatSelection<'_> {
        let lineup = if chat.unpinned_auto() {
            self.lineup.as_slice()
        } else {
            &[]
        };
        // One route key per device. Keep its exact winner: a model and
        // class can name multiple backends with different readiness.
        let mut winners = Vec::new();
        for (device, key, pin) in [
            (ChatDevice::Gpu, "gpu", &chat.gpu.model),
            (ChatDevice::Npu, "npu", &chat.npu.model),
            (ChatDevice::Cpu, "cpu", &chat.cpu.model),
        ] {
            if let Some(profile) = self
                .choices
                .iter()
                .filter(|p| p.device() == device)
                .min_by_key(|p| {
                    (
                        Some(p.model.as_str()) != preferences.model_pin,
                        Some(&p.model) != pin.as_ref(),
                        lineup
                            .iter()
                            .position(|ready| ready == *p)
                            .unwrap_or(usize::MAX),
                    )
                })
            {
                winners.push((key, profile));
            }
        }
        let candidates: Vec<_> = winners
            .iter()
            .map(|&(key, profile)| EligibleRoute {
                target_id: key,
                model_id: &profile.model,
                class: profile.class,
            })
            .collect();
        let resolution = resolve_route(Some(mode), RoutingRole::Chat, preferences, &candidates);
        // Saver prefers NPU; only explain a missing download on Auto
        // when the server actually confirms the engine and device.
        let pin = preferences
            .model_pin
            .and_then(|id| self.flm_downloads.get(id));
        let failure = if preferences.device == Some(&ChatDevice::Npu) || pin.is_some() {
            self.flm_failure
                .or_else(|| (pin == Some(&false)).then_some(FlmFailure::MissingWeights))
        } else if preferences.device == Some(&ChatDevice::Auto)
            && preferences.model_pin.is_none()
            && (mode == ManualRoutingPreference::PowerSaver || candidates.is_empty())
        {
            self.flm_failure
                .filter(|reason| matches!(reason, FlmFailure::MissingWeights))
        } else {
            None
        }
        .map(FlmFailure::label);
        let RouteDecision::Selected { target, reason } = resolution.decision else {
            return ChatSelection {
                profile: None,
                reason: self.inventory_failure.or(failure).unwrap_or(match resolution.decision {
                    RouteDecision::Deferred {
                        reason: SaverDeferral::ExplicitGpuRequest,
                        ..
                    } => {
                        "Power saver excludes the requested GPU. Choose Auto or a CPU/NPU profile."
                    }
                    RouteDecision::Deferred { .. } => {
                        "Power saver needs an eligible NPU or CPU chat model."
                    }
                    _ if self.logical_constraint => "Selected model unavailable. Check supported engines, device, tool capability and Downloads.",
                    _ if preferences.model_pin.is_some() => "Pinned model unavailable on this device. Check Downloads or Backend Settings.",
                    _ => {
                        "No confirmed route. Refresh inventory or check downloaded models and installed backends."
                    }
                }),
            };
        };
        let profile = winners
            .into_iter()
            .find_map(|(key, profile)| (key == target.target_id).then_some(profile));
        let reason = failure.unwrap_or(match (resolution.device, resolution.pin, reason) {
            (DeviceStatus::Ineligible, _, _) => {
                "Preferred device unavailable; using a compatible route."
            }
            (_, PinStatus::Ineligible, _) => "Pinned model unavailable; using a compatible model.",
            (_, PinStatus::ConflictsWithPreferredDevice, _) => {
                "Pin conflicts with device; using the preferred device."
            }
            (_, _, SelectionReason::ExplicitPin) => "Pinned model.",
            (_, _, SelectionReason::PreferredDevice) => "Preferred device.",
            _ if profile.is_some_and(|p| lineup.contains(p)) => {
                "First runnable lineup choice on this device."
            }
            (_, _, SelectionReason::CompatibleFallback) => {
                "Higher-priority devices have no eligible model."
            }
            _ => "Automatic selection.",
        });
        ChatSelection { profile, reason }
    }
}

#[cfg(test)]
mod tests;
