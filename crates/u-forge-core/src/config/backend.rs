//! Backend drafts own two profiles. AppConfig is the active projection plus
//! only the inactive profile, so existing flat edits have a single owner.
use super::*;
use crate::routing_policy::ManualRoutingPreference as Mode;

/// User intent, not proof that the recipe can run on this device. GPU recipes
/// can have additional hardware requirements (notably Gufo's XDNA device).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionTarget {
    Cpu,
    Gpu,
    Npu,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExactSelection {
    pub model: String,
    pub target: ExecutionTarget,
}

/// None means Auto; availability, enablement and device restrictions are
/// independent. Never infer a selection from a preference list or seeded lane.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendSelections {
    pub standard: Option<ExactSelection>,
    pub high_quality: Option<ExactSelection>,
    pub reranking: Option<ExactSelection>,
    pub transcription: Option<ExactSelection>,
    pub speech: Option<ExactSelection>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendChat {
    #[serde(default = "default_true")]
    pub local_models_only: bool,
    #[serde(default)]
    pub remote_chat: Option<RemoteChat>,
    pub preferred_device: ChatDevice,
    pub reasoning_control: ReasoningControl,
    pub gpu: ChatDeviceConfig,
    pub npu: ChatDeviceConfig,
    pub cpu: ChatDeviceConfig,
    pub max_history_turns: usize,
    pub max_context_tokens: usize,
    pub response_reserve: usize,
    pub rerank: bool,
}

impl From<&ChatConfig> for BackendChat {
    fn from(chat: &ChatConfig) -> Self {
        Self {
            local_models_only: chat.local_models_only,
            remote_chat: chat.remote_chat.clone(),
            preferred_device: chat.preferred_device.clone(),
            reasoning_control: chat.reasoning_control,
            gpu: chat.gpu.clone(),
            npu: chat.npu.clone(),
            cpu: chat.cpu.clone(),
            max_history_turns: chat.max_history_turns,
            max_context_tokens: chat.max_context_tokens,
            response_reserve: chat.response_reserve,
            rerank: chat.rerank,
        }
    }
}

/// Exact Lemonade registration. Neither a device nor a fallback preference.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteChat {
    pub model: String,
    pub provider: String,
    pub checkpoint: String,
}

impl BackendChat {
    /// An old model-only pin is not evidence of a GPU override.
    pub fn legacy_auto_pin(&self) -> Option<&str> {
        match self.preferred_device {
            ChatDevice::Auto => self.gpu.model.as_deref(),
            _ => None,
        }
    }

    /// Explicit model + target only. Also check legacy_auto_pin on import.
    pub fn selection(&self) -> Option<ExactSelection> {
        let (slot, target) = match self.preferred_device {
            ChatDevice::Auto => return None,
            ChatDevice::Gpu => (&self.gpu, ExecutionTarget::Gpu),
            ChatDevice::Cpu => (&self.cpu, ExecutionTarget::Cpu),
            ChatDevice::Npu => (&self.npu, ExecutionTarget::Npu),
        };
        Some(ExactSelection {
            model: slot.model.clone()?,
            target,
        })
    }

    pub fn select(&mut self, choice: Option<ExactSelection>) {
        self.remote_chat = None;
        let Some(choice) = choice else {
            match self.preferred_device {
                ChatDevice::Cpu => self.cpu.model = None,
                ChatDevice::Npu => self.npu.model = None,
                _ => (),
            }
            self.preferred_device = ChatDevice::Auto;
            self.gpu.model = None;
            return;
        };
        let (device, slot) = match choice.target {
            ExecutionTarget::Cpu => (ChatDevice::Cpu, &mut self.cpu),
            ExecutionTarget::Gpu => (ChatDevice::Gpu, &mut self.gpu),
            ExecutionTarget::Npu => (ChatDevice::Npu, &mut self.npu),
        };
        self.preferred_device = device;
        slot.model = Some(choice.model);
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendProfile {
    pub picker: Option<ChatPicker>,
    #[serde(default)]
    pub workload: WorkloadPlan,
    pub chat: BackendChat,
    pub embedding: EmbeddingDeviceConfig,
    pub reranking: RerankingConfig,
    pub models: ModelConfig,
    pub max_loaded_models: usize,
    #[serde(default)]
    pub selections: BackendSelections,
}

/// Scheduling preferences, independent of exact selections and vector identity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkloadPlan {
    pub auto_chat: AutoChat,
    pub indexing: BackgroundIndexing,
    pub search_admission: SearchAdmission,
}

/// Serving grant policy for independent ordinary hybrid search stages only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchAdmission {
    #[default]
    Bounded,
    Immediate,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoChat {
    #[default]
    Recommended,
    PreferReady,
    ReadyOnly,
}

/// Ordered local registration IDs. Inventory is deliberately not required to edit.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>")]
pub struct ChatLineup(Vec<String>);

impl ChatLineup {
    pub const LIMIT: usize = 6;

    pub fn ids(&self) -> &[String] {
        &self.0
    }
}

impl TryFrom<Vec<String>> for ChatLineup {
    type Error = &'static str;

    fn try_from(ids: Vec<String>) -> Result<Self, Self::Error> {
        if ids.len() > Self::LIMIT {
            return Err("Auto chat lineup is full");
        }
        for (i, id) in ids.iter().enumerate() {
            if id.trim().is_empty() || id.trim() != id || id.contains(char::is_control) {
                return Err("Expected a local model ID");
            }
            if ids[..i].contains(id) {
                return Err("Duplicate Auto chat lineup entry");
            }
        }
        Ok(Self(ids))
    }
}

impl ChatConfig {
    pub fn unpinned_auto(&self) -> bool {
        self.preferred_device == ChatDevice::Auto
            && self.logical_model.is_none()
            && self.active_device_config().model.is_none()
            && self.remote_chat.is_none()
    }
}

impl AutoChat {
    /// A device choice, legacy Auto pin or remote registration retains
    /// its own acquisition contract, regardless of the activity preset.
    pub fn effective(self, chat: &ChatConfig) -> Self {
        if chat.unpinned_auto() {
            self
        } else {
            Self::Recommended
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackgroundIndexing {
    #[default]
    Throughput,
    Balanced,
    Responsive,
}

impl BackendProfile {
    pub fn capture(config: &AppConfig) -> Self {
        let chat = &config.chat;
        // Old input-only flags have already been migrated into lane/runtime
        // settings. Do not compare their discarded spellings after a restart.
        let mut embedding = config.embedding.clone();
        embedding.npu_enabled = true;
        embedding.gpu_enabled = true;
        let mut models = config.models.clone();
        models.llamacpp_backend_preference = default_llamacpp_backend_preference();
        Self {
            picker: config.chat_backends.as_ref().map(|_| config.chat_picker()),
            chat: BackendChat::from(chat),
            embedding,
            reranking: config.reranking.clone(),
            models,
            max_loaded_models: config.lemonade.max_loaded_models,
            workload: config.workload,
            selections: config.selections.clone(),
        }
    }

    fn apply(&self, config: &mut AppConfig) {
        let chat = &mut config.chat;
        chat.local_models_only = self.chat.local_models_only;
        chat.remote_chat = self.chat.remote_chat.clone();
        chat.preferred_device = self.chat.preferred_device.clone();
        chat.reasoning_control = self.chat.reasoning_control;
        chat.gpu = self.chat.gpu.clone();
        chat.npu = self.chat.npu.clone();
        chat.cpu = self.chat.cpu.clone();
        chat.max_history_turns = self.chat.max_history_turns;
        chat.max_context_tokens = self.chat.max_context_tokens;
        chat.response_reserve = self.chat.response_reserve;
        chat.rerank = self.chat.rerank;
        config.embedding = self.embedding.clone();
        config.reranking = self.reranking.clone();
        config.models = self.models.clone();
        config.lemonade.max_loaded_models = self.max_loaded_models;
        config.workload = self.workload;
        config.selections = self.selections.clone();
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackendProfiles {
    #[serde(default, skip_serializing_if = "LogicalModels::is_empty")]
    pub logical: LogicalModels,
    pub active: Mode,
    pub performance: BackendProfile,
    pub power_saver: BackendProfile,
}

impl BackendProfiles {
    pub fn get(&self, mode: Mode) -> &BackendProfile {
        match mode {
            Mode::Performance => &self.performance,
            Mode::PowerSaver => &self.power_saver,
        }
    }

    pub fn get_mut(&mut self, mode: Mode) -> &mut BackendProfile {
        match mode {
            Mode::Performance => &mut self.performance,
            Mode::PowerSaver => &mut self.power_saver,
        }
    }

    /// Pure projection. Does not publish, provision or change the running service.
    pub fn project(&self, application: &AppConfig) -> AppConfig {
        let mut config = application.clone();
        self.get(self.active).apply(&mut config);
        self.logical.apply(&mut config);
        let picker = self.get(self.active).picker.as_ref();
        config.chat_backends = picker.map(|p| p.backends.clone());
        if let Some(picker) = picker {
            config.chat.logical_model.clone_from(&picker.chat);
            config.logical_lineup.clone_from(&picker.lineup);
        }
        config.chat.routing_preference = Some(self.active);
        config.inactive_backend = Some(Box::new(match self.active {
            Mode::Performance => self.power_saver.clone(),
            Mode::PowerSaver => self.performance.clone(),
        }));
        config.custom_hardware_profile = true;
        config
    }
}

impl AppConfig {
    /// Import an old profile into its effective mode only. The other mode is
    /// independent even when the old profile contained an explicit pin.
    pub fn backend_profiles(&self) -> BackendProfiles {
        let active = self.chat.mode();
        let current = BackendProfile::capture(self);
        let other = self
            .inactive_backend
            .as_deref()
            .cloned()
            .unwrap_or_else(|| {
                // Only a newly created profile opts into automatic placement.
                // Deserialization defaults retain the old device semantics.
                let mut fresh = Self::default();
                fresh.embedding.standard.npu_enabled = true;
                fresh.embedding.standard.llamacpp_device = LlamaCppDevice::Auto;
                fresh.reranking.llamacpp_device = LlamaCppDevice::Auto;
                BackendProfile::capture(&fresh)
            });
        let (performance, power_saver) = match active {
            Mode::Performance => (current, other),
            Mode::PowerSaver => (other, current),
        };
        BackendProfiles {
            logical: LogicalModels::capture(self),
            active,
            performance,
            power_saver,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Mode::{Performance, PowerSaver};

    #[test]
    fn project_both_drafts_without_copying_application_or_seeded_intent() {
        let app = AppConfig::parse_profile(include_str!("fixtures/legacy-saver.toml")).unwrap();
        let mut pair = app.backend_profiles();
        assert_eq!(pair.active, PowerSaver);
        assert!(pair.performance.chat.selection().is_none());
        assert!(pair.power_saver.chat.selection().is_none());
        assert_eq!(
            pair.power_saver.chat.legacy_auto_pin(),
            Some("my-local-chat")
        );
        let choice = ExactSelection {
            model: "same-model".into(),
            target: ExecutionTarget::Cpu,
        };
        pair.get_mut(Performance).chat.select(Some(choice.clone()));
        assert_eq!(pair.performance.chat.selection(), Some(choice.clone()));
        pair.performance.selections.standard = Some(choice.clone());
        pair.power_saver.chat.select(None);
        pair.power_saver.chat.cpu.temperature = Some(0.75);
        for mode in [Performance, PowerSaver, Performance] {
            pair.active = mode;
            let projection = pair.project(&app);
            assert_eq!(projection.backend_profiles(), pair);
            assert_eq!(projection.chat.mode(), mode);
            assert_eq!(projection.chat.system_prompt, "Campaign prompt");
            assert_eq!(
                projection.storage.embedding_dimensions,
                crate::EMBEDDING_DIMENSIONS
            );
            assert_eq!(projection.manual_routing_preference, Some(Performance));
            assert_eq!(
                projection.selections.standard,
                (mode == Performance).then(|| choice.clone())
            );
        }
        assert!(pair.power_saver.chat.gpu.model.is_none());
        assert!(app.chat.gpu.model.is_some());
        let factory =
            AppConfig::parse_profile(include_str!("../../../../defaults/config/u-forge.toml"))
                .unwrap();
        let seeded = factory.backend_profiles();
        assert!(seeded.performance.chat.selection().is_none());
        assert_eq!(seeded.performance.selections, BackendSelections::default());
    }
}
