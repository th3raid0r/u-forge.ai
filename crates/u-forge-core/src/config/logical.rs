//! Portable model intent. Neither projection nor persistence consults discovery.
use super::*;
use crate::lemonade::{Capability, LemonadeServerCatalog};
use crate::routing_policy::ManualRoutingPreference as Mode;

/// An explicit implementation, never a device grant or evidence of readiness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatBackend {
    Flm,
    Gufo,
    Loom,
    Cpu,
    Cuda,
    Rocm,
    Vulkan,
    Metal,
}

impl ChatBackend {
    pub fn from_route(recipe: &str, backend: &str) -> Option<Self> {
        Some(match (recipe, backend) {
            ("flm", "npu") => Self::Flm,
            ("gufo", "rocm") => Self::Gufo,
            ("loom", "hrx") => Self::Loom,
            ("llamacpp", "cpu") => Self::Cpu,
            ("llamacpp", "cuda") => Self::Cuda,
            ("llamacpp", "rocm") => Self::Rocm,
            ("llamacpp", "vulkan") => Self::Vulkan,
            ("llamacpp", "metal") => Self::Metal,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatPicker {
    pub chat: Option<LogicalModelId>,
    pub lineup: Vec<LogicalModelId>,
    #[serde(default)]
    pub backends: std::collections::BTreeMap<LogicalModelId, ChatBackend>,
}

impl ChatPicker {
    fn inherited(
        mode: Mode,
        chat: Option<LogicalModelId>,
        saved: &[LogicalModelId],
        exact: &ChatLineup,
    ) -> Self {
        if chat.is_some() || !saved.is_empty() || !exact.ids().is_empty() {
            return Self {
                chat,
                lineup: saved.to_vec(),
                ..Self::default()
            };
        }
        Self::factory(mode)
    }

    // Logical catalog identities only. Shared tiers can occupy different
    // positions; neither lineup is inferred from exact registration preferences.
    const QWEN_0_8B: &'static str = "Qwen3.5-0.8B";
    const QWEN_4B: &'static str = "Qwen3.5-4B";
    const QWEN_35B: &'static str = "Qwen4-35B-A3B";
    const GEMMA_12B: &'static str = "gemma-4-12B-it";
    const PERFORMANCE: [&'static str; 6] = [
        Self::QWEN_35B,
        "gemma-4-26B-A4B-it",
        Self::GEMMA_12B,
        "gemma-4-E4B-it",
        Self::QWEN_4B,
        Self::QWEN_0_8B,
    ];
    const POWER_SAVER: [&'static str; 6] = [
        Self::QWEN_0_8B,
        "Qwen3.5-2B",
        Self::QWEN_4B,
        "Qwen3.5-9B",
        Self::GEMMA_12B,
        Self::QWEN_35B,
    ];

    pub fn factory(mode: Mode) -> Self {
        // Selection still checks the actual artifact, context and available memory.
        let tiers = match mode {
            Mode::Performance => Self::PERFORMANCE,
            Mode::PowerSaver => Self::POWER_SAVER,
        };
        let mut picker = Self {
            lineup: tiers.map(|s| LogicalModelId(s.into())).into(),
            ..Self::default()
        };
        if mode == Mode::PowerSaver {
            picker.backends = picker
                .lineup
                .iter()
                .cloned()
                .map(|id| (id, ChatBackend::Flm))
                .collect();
        }
        picker
    }
}

impl AppConfig {
    pub fn chat_picker(&self) -> ChatPicker {
        match &self.chat_backends {
            Some(backends) => ChatPicker {
                chat: self.chat.logical_model.clone(),
                lineup: self.logical_lineup.clone(),
                backends: backends.clone(),
            },
            None => ChatPicker::inherited(
                self.chat.mode(),
                self.chat.logical_model.clone(),
                &self.logical_lineup,
                &self.models.chat_lineup,
            ),
        }
    }
}

impl BackendProfiles {
    pub fn picker(&self, mode: Mode) -> ChatPicker {
        let profile = self.get(mode);
        profile.picker.clone().unwrap_or_else(|| {
            ChatPicker::inherited(
                mode,
                self.logical.chat.clone(),
                &self.logical.lineup,
                &profile.models.chat_lineup,
            )
        })
    }

    /// Split old shared intent on the first edit, not on open. An explicitly
    /// cleared list must remain empty, including after Save and restart.
    pub fn picker_mut(&mut self, mode: Mode) -> &mut ChatPicker {
        if self.get(mode).picker.is_none() {
            self.performance.picker = Some(self.picker(Mode::Performance));
            self.power_saver.picker = Some(self.picker(Mode::PowerSaver));
            self.logical.chat = None;
            self.logical.lineup.clear();
        }
        self.get_mut(mode).picker.as_mut().unwrap()
    }

    pub(super) fn validate_models(&self) -> Result<()> {
        self.logical.validate()?;
        match (&self.performance.picker, &self.power_saver.picker) {
            (None, None) => Ok(()),
            (Some(a), Some(b)) if self.logical.chat.is_none() && self.logical.lineup.is_empty() => {
                for picker in [a, b] {
                    LogicalModels {
                        chat: picker.chat.clone(),
                        lineup: picker.lineup.clone(),
                        ..Default::default()
                    }
                    .validate()?;
                    for id in picker.backends.keys() {
                        validate_id(id)?;
                    }
                }
                Ok(())
            }
            _ => bail!(
                "Expected two independent chat pickers or a legacy shared choice, not mixed ownership"
            ),
        }
    }
}

fn validate_id(model: &LogicalModelId) -> Result<()> {
    let id = model.as_str();
    if id.is_empty() || id.trim() != id || id.contains(char::is_control) {
        bail!("Expected a non-empty logical model ID without surrounding whitespace or controls");
    }
    Ok(())
}

/// A legacy choice is scoped to one mode and, for chat, one slot. Auto's
/// model-only pin occupies the GPU slot but does not imply GPU permission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyModelSlot {
    Chat(ExecutionTarget),
    Standard,
    HighQuality,
    Reranking,
}

impl LegacyModelSlot {
    fn capability(self) -> Capability {
        match self {
            Self::Chat(_) => Capability::TextGeneration,
            Self::Standard | Self::HighQuality => Capability::Embedding,
            Self::Reranking => Capability::Reranking,
        }
    }
}

impl BackendProfile {
    /// Returns the exact registration even when dormant or absent from discovery.
    pub fn legacy_model(&self, slot: LegacyModelSlot) -> Option<&str> {
        match slot {
            LegacyModelSlot::Chat(ExecutionTarget::Gpu) => self.chat.gpu.model.as_deref(),
            LegacyModelSlot::Chat(ExecutionTarget::Cpu) => self.chat.cpu.model.as_deref(),
            LegacyModelSlot::Chat(ExecutionTarget::Npu) => self.chat.npu.model.as_deref(),
            LegacyModelSlot::Standard => {
                self.selections.standard.as_ref().map(|s| s.model.as_str())
            }
            LegacyModelSlot::HighQuality => self
                .selections
                .high_quality
                .as_ref()
                .map(|s| s.model.as_str()),
            LegacyModelSlot::Reranking => {
                self.selections.reranking.as_ref().map(|s| s.model.as_str())
            }
        }
    }

    /// Explicitly discard just this registration (and its exact retrieval target).
    /// Chat device restrictions, remote choices, sampling and lane policy survive.
    pub fn release_legacy_model(&mut self, slot: LegacyModelSlot) {
        match slot {
            LegacyModelSlot::Chat(ExecutionTarget::Gpu) => self.chat.gpu.model = None,
            LegacyModelSlot::Chat(ExecutionTarget::Cpu) => self.chat.cpu.model = None,
            LegacyModelSlot::Chat(ExecutionTarget::Npu) => self.chat.npu.model = None,
            LegacyModelSlot::Standard => self.selections.standard = None,
            LegacyModelSlot::HighQuality => self.selections.high_quality = None,
            LegacyModelSlot::Reranking => self.selections.reranking = None,
        }
    }
}

impl BackendChat {
    /// Independent confirmation: changing the device to Auto must not silently
    /// revive a dormant GPU model as an Auto pin, or demote an exact pin.
    pub fn release_device(&mut self) -> Result<()> {
        if self.preferred_device != ChatDevice::Auto
            && (self.selection().is_some() || self.gpu.model.is_some())
        {
            bail!("Resolve the selected and GPU model pins before switching to Auto");
        }
        self.preferred_device = ChatDevice::Auto;
        Ok(())
    }
}

impl BackendProfiles {
    /// User-confirmed promotion of one slot. Other mode/slot overrides remain
    /// independently visible, including conflicting and offline registrations.
    pub fn promote_legacy_model(
        &mut self,
        mode: Mode,
        slot: LegacyModelSlot,
        catalog: &LemonadeServerCatalog,
    ) -> Result<()> {
        let registration = self
            .get(mode)
            .legacy_model(slot)
            .context("No legacy model in this slot")?;
        let id = catalog
            .logical_id_for(slot.capability(), registration)
            .context(
                "Missing or ambiguous legacy registration; keep the pin or choose a replacement",
            )?;
        let current = match slot {
            LegacyModelSlot::Chat(_) => self.picker(mode).chat,
            LegacyModelSlot::Standard => self.logical.standard.clone(),
            LegacyModelSlot::HighQuality => self.logical.high_quality.clone(),
            LegacyModelSlot::Reranking => self.logical.reranking.clone(),
        };
        if current.is_some_and(|saved| saved != id) {
            bail!("A different model is already selected");
        }
        *match slot {
            LegacyModelSlot::Chat(_) => &mut self.picker_mut(mode).chat,
            LegacyModelSlot::Standard => &mut self.logical.standard,
            LegacyModelSlot::HighQuality => &mut self.logical.high_quality,
            LegacyModelSlot::Reranking => &mut self.logical.reranking,
        } = Some(id);
        self.get_mut(mode).release_legacy_model(slot);
        Ok(())
    }

    /// Convert the complete list or nothing. The first occurrence wins when
    /// multiple aliases project to one ID. Never guess a missing entry's ID.
    pub fn promote_legacy_lineup(
        &mut self,
        mode: Mode,
        catalog: &LemonadeServerCatalog,
    ) -> Result<()> {
        let mut lineup = Vec::new();
        for registration in self.get(mode).models.chat_lineup.ids() {
            let id = catalog
                .logical_id_for(Capability::TextGeneration, registration)
                .with_context(|| {
                    format!("Missing or ambiguous Auto lineup registration: {registration}")
                })?;
            if !lineup.contains(&id) {
                lineup.push(id);
            }
        }
        if lineup.is_empty() {
            bail!("No legacy lineup to convert");
        }
        let current = self.picker(mode);
        if !current.lineup.is_empty() && current.lineup != lineup {
            bail!("A different lineup is already selected in this profile");
        }
        self.picker_mut(mode).lineup = lineup;
        self.get_mut(mode).models.chat_lineup = ChatLineup::default();
        Ok(())
    }
}

/// Absent IDs mean Auto only in the absence of a profile-specific constraint.
/// The lineup is a preference for unpinned Auto, not a source of selections.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LogicalModels {
    pub chat: Option<LogicalModelId>,
    pub standard: Option<LogicalModelId>,
    pub high_quality: Option<LogicalModelId>,
    pub reranking: Option<LogicalModelId>,
    pub lineup: Vec<LogicalModelId>,
}

impl LogicalModels {
    pub(super) fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    pub(super) fn validate(&self) -> Result<()> {
        for model in [
            &self.chat,
            &self.standard,
            &self.high_quality,
            &self.reranking,
        ]
        .into_iter()
        .flatten()
        .chain(&self.lineup)
        {
            validate_id(model)?;
        }
        if self.lineup.len() > ChatLineup::LIMIT {
            bail!("Auto chat lineup is full");
        }
        for (index, model) in self.lineup.iter().enumerate() {
            if self.lineup[..index].contains(model) {
                bail!("Duplicate logical Auto chat lineup entry");
            }
        }
        Ok(())
    }

    pub(super) fn capture(config: &AppConfig) -> Self {
        Self {
            chat: config
                .chat
                .logical_model
                .clone()
                .filter(|_| config.chat_backends.is_none()),
            standard: config.logical_standard.clone(),
            high_quality: config.logical_high_quality.clone(),
            reranking: config.logical_reranking.clone(),
            lineup: if config.chat_backends.is_none() {
                config.logical_lineup.clone()
            } else {
                Vec::new()
            },
        }
    }

    pub(super) fn apply(&self, config: &mut AppConfig) {
        config.chat.logical_model = self.chat.clone();
        config.logical_standard = self.standard.clone();
        config.logical_high_quality = self.high_quality.clone();
        config.logical_reranking = self.reranking.clone();
        config.logical_lineup.clone_from(&self.lineup);
    }
}
