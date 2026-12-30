//! Ordinary chat preferences. These are catalog choices, not admitted routes.

use std::collections::BTreeMap;

use super::ChatPhase;
use crate::{
    AppConfig, ChatConfig, ChatDevice,
    config::{AutoChat, BackendChat, ChatBackend},
    lemonade::{
        BackendState, Capability, LemonadeServerCatalog, ModelSelector, SelectedModel,
        catalog::LogicalModelId,
        selector::{Fit, assess_fit},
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
    pub logical: LogicalModelId,
    pub fit: Fit,
    load_options: crate::ModelLoadOptions,
    tool_capable: bool,
    recipe: String,
    backend: String,
    checkpoint: String,
}

impl ChatProfile {
    /// Check saved intent without replacing the canonical execution identity.
    pub fn matches_choice(&self, id: &LogicalModelId) -> bool {
        self.logical
            .matches_chat_choice(id.as_str(), &self.model, &self.recipe)
    }

    /// Materialize the exact load profile, not just the GGUF registration:
    /// Auto and CPU can expose the same model with different backends.
    pub fn selected_model(&self, selector: &ModelSelector<'_>) -> Option<SelectedModel> {
        selector.confirmed_chat(self).filter(|model| {
            model.recipe == self.recipe
                && model.checkpoint == self.checkpoint
                && model.load_opts == self.load_options
                && model.tool_capable == self.tool_capable
        })
    }

    pub fn recipe(&self) -> &str {
        &self.recipe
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
    backends: Option<&'a BTreeMap<LogicalModelId, ChatBackend>>,
    require_tools: bool,
}

#[derive(Default)]
pub struct ChatProfiles {
    logical_constraint: bool,
    profile_lineup: bool,
    insufficient: Vec<(String, RouteClass)>,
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

fn ordered(profiles: &[ChatProfile], lineup: &[LogicalModelId]) -> Vec<ChatProfile> {
    lineup
        .iter()
        .flat_map(|id| profiles.iter().filter(move |p| p.matches_choice(id)))
        .cloned()
        .collect()
}

impl ChatProfiles {
    pub fn from_catalog(catalog: &LemonadeServerCatalog, config: &AppConfig) -> Self {
        let picker = config.chat_picker();
        Self::build(
            catalog,
            config,
            Intent {
                model: picker.chat.as_ref(),
                lineup: &picker.lineup,
                backends: Some(&picker.backends),
                require_tools: false,
            },
        )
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
        Self::build(
            catalog,
            config,
            Intent {
                model,
                lineup,
                require_tools,
                backends: None,
            },
        )
    }

    fn build(catalog: &LemonadeServerCatalog, config: &AppConfig, intent: Intent<'_>) -> Self {
        // A refresh can be the first successful system-info observation.
        // Match startup's one-time GPU policy for both preview and Save
        // without initializing the draft or persisting anything here.
        let mut effective = config.clone();
        effective.initialize_hardware_profile(catalog);
        let topology = catalog.topology();
        let ready = Self::inventory(catalog, &effective, intent, ChatPhase::Activation);
        let profiles = ready.choices;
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
                ordered(&profiles, intent.lineup)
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
            insufficient: ready.insufficient,
            choices: profiles,
            logical_constraint: intent.model.is_some(),
            profile_lineup: intent.backends.is_some() && !intent.lineup.is_empty(),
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

        let mut candidates = Self::inventory(catalog, config, scope, ChatPhase::Setup);
        candidates.profile_lineup = self.profile_lineup;
        candidates.lineup.clone_from(&self.lineup);
        // With no runnable rows, use the same order for the one managed
        // recommendation. Never let an installable sibling borrow ready rank.
        if self.profile_lineup
            && chat.unpinned_auto()
            && self.resolve(chat.mode(), chat).profile.is_none()
        {
            candidates.lineup = ordered(&candidates.choices, scope.lineup);
        }
        if let Some(pin) = intent.legacy_auto_pin() {
            candidates.choices.retain(|p| p.model == pin);
        }
        candidates.resolve(chat.mode(), chat).profile.cloned()
    }

    pub fn provisionable(catalog: &LemonadeServerCatalog, config: &AppConfig) -> Self {
        Self::inventory(catalog, config, Intent::default(), ChatPhase::Setup)
    }

    fn inventory(
        catalog: &LemonadeServerCatalog,
        config: &AppConfig,
        intent: Intent<'_>,
        phase: ChatPhase,
    ) -> Self {
        let mut candidates = Self::default();
        let selector = ModelSelector::new(catalog, &config.models, &config.embedding);
        for model in crate::lemonade::setup_chat_models(catalog) {
            if model.id.trim().is_empty()
                || (phase == ChatPhase::Setup && model.checkpoint.trim().is_empty())
                || (intent.require_tools && !model.supports_tool_calling())
            {
                continue;
            }
            let Some(logical) = catalog.logical_id_for(Capability::TextGeneration, &model.id)
            else {
                continue;
            };
            let matches_choice = |id: &LogicalModelId| {
                logical.matches_chat_choice(id.as_str(), &model.id, &model.recipe)
            };
            if intent.model.is_some_and(|wanted| !matches_choice(wanted)) {
                continue;
            }
            // Exact legacy slots retain their own device constraints. A picker
            // override applies to this row only, including an Assistant pin.
            let requested = intent
                .backends
                .filter(|_| config.chat.unpinned_auto() || intent.model.is_some())
                .and_then(|map| {
                    let id = intent
                        .model
                        .unwrap_or_else(|| logical.picker_id(intent.lineup, model));
                    map.get(id)
                });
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
            // llama.cpp GPU backends precede CPU. Only an eligible, fitting
            // route for this very registration can displace the picker CPU.
            let mut ready_gpu = false;
            for backend in backends {
                if requested.is_some_and(|choice| {
                    ChatBackend::from_route(&model.recipe, &backend) != Some(*choice)
                }) {
                    continue;
                }
                let class = match backend.as_str() {
                    "cpu" => RouteClass::Cpu,
                    "npu" => RouteClass::Npu,
                    _ if model.recipe == "gufo" => RouteClass::GpuWithXdna,
                    _ => RouteClass::Gpu,
                };
                let report =
                    catalog
                        .topology()
                        .assess(&model.id, Capability::TextGeneration, &backend);
                let eligible = match phase {
                    ChatPhase::Setup => report.can_provision(class),
                    ChatPhase::Activation => report.confirms_class(class),
                };
                if !eligible {
                    continue;
                }
                if phase == ChatPhase::Activation
                    && class == RouteClass::Cpu
                    && report.backend_state != BackendState::Installed
                    && ready_gpu
                    // Only legacy picker selections depend on its GPU
                    // substitution. Auto and portable choices materialize
                    // CPU directly; a fitting GPU may be forbidden in Saver.
                    && !config.chat.unpinned_auto()
                    && intent.model.is_none()
                    && !intent.lineup.iter().any(matches_choice)
                {
                    continue;
                }
                let load_options = selector.options_for_backend(model, Some(&backend));
                let fit = assess_fit(
                    catalog,
                    model,
                    Capability::TextGeneration,
                    load_options.ctx_size,
                    class,
                    &report,
                );
                if fit == Fit::Insufficient {
                    candidates.insufficient.push((model.id.clone(), class));
                }
                if !fit.possible() {
                    continue;
                }
                ready_gpu |= class == RouteClass::Gpu;
                candidates.choices.push(ChatProfile {
                    class,
                    logical: logical.clone(),
                    load_options,
                    tool_capable: model.supports_tool_calling(),
                    fit,
                    model: model.id.clone(),
                    recipe: model.recipe.clone(),
                    backend,
                    checkpoint: model.checkpoint.clone(),
                });
            }
        }
        // Stable sort: preserve backend preference and catalog order for ties.
        candidates.choices.sort_by_key(|p| {
            let gpu = p.device() == ChatDevice::Gpu;
            let vulkan = config.models.default_gpu_runtime == crate::GpuRuntimePreference::Vulkan;
            let family = match p.logical.as_str() {
                "Qwen4-35B-A3B" if gpu => 0,
                "gemma-4-E4B-it" if gpu => 1,
                _ => 2,
            };
            (
                // Inventory positions back the legacy picker. Compare fit
                // within a class, not against CPU as if it were known to fit.
                p.class == RouteClass::Cpu,
                // Auto ranks capacity first. For an explicit logical model,
                // uncertain KV cost only breaks ties within an engine;
                // impossible routes were already excluded above.
                intent.model.is_none() && gpu && p.fit == Fit::Unknown,
                gpu && vulkan && p.backend != "vulkan",
                family,
                match p.recipe.as_str() {
                    "gufo" => 0,
                    "loom" => 1,
                    _ => 2,
                },
                gpu && p.fit == Fit::Unknown,
                config
                    .models
                    .llm_model_preferences
                    .iter()
                    .position(|id| id == &p.model)
                    .unwrap_or(usize::MAX),
                phase == ChatPhase::Setup
                    && !catalog
                        .models
                        .iter()
                        .any(|m| m.id == p.model && m.downloaded),
            )
        });
        candidates
    }

    /// Ready registrations rejected on estimated capacity, not evidence
    /// that the runtime attempted or refused a load.
    pub fn insufficient_capacity(&self) -> &[(String, RouteClass)] {
        &self.insufficient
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
        if let Some(pin) = intent.legacy_auto_pin()
            && (self.logical_constraint || self.insufficient.iter().any(|(id, _)| id == pin))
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
        // A checked CPU model should not lose to an unchecked GPU model.
        // Keep the ordinary fallback for empty or wholly unavailable lists.
        let enabled = self.profile_lineup
            && lineup
                .iter()
                .any(|p| !(mode.defers_gpu() && p.device() == ChatDevice::Gpu));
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
                .filter(|p| p.device() == device && (!enabled || lineup.contains(p)))
                .min_by_key(|p| {
                    (
                        Some(p.model.as_str()) != preferences.model_pin,
                        Some(&p.model) != pin.as_ref(),
                        chat.unpinned_auto() && device == ChatDevice::Gpu && p.fit == Fit::Unknown,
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
                    _ if !self.insufficient.is_empty() => "Insufficient estimated device memory. Reduce context or choose another model or device.",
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
            _ if !mode.defers_gpu()
                && profile.is_some_and(|p| p.class == RouteClass::Cpu)
                && self
                    .insufficient
                    .iter()
                    .any(|(id, _)| Some(id.as_str()) == profile.map(|p| p.model.as_str())) =>
            {
                "GPU memory estimate exceeded; using the same model on CPU."
            }
            (_, _, SelectionReason::CompatibleFallback) => {
                "Higher-priority devices have no eligible model."
            }
            _ if !mode.defers_gpu() && !self.insufficient.is_empty() => {
                "Other candidates exceed estimated device memory."
            }
            _ => "Automatic selection.",
        });
        ChatSelection { profile, reason }
    }
}

#[cfg(test)]
mod tests;
