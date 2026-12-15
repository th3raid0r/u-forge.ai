//! Shared model intent. Neither projection nor persistence consults discovery.
use super::*;
use crate::lemonade::{Capability, LemonadeServerCatalog};
use crate::routing_policy::ManualRoutingPreference as Mode;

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

    fn shared(self, models: &mut LogicalModels) -> &mut Option<LogicalModelId> {
        match self {
            Self::Chat(_) => &mut models.chat,
            Self::Standard => &mut models.standard,
            Self::HighQuality => &mut models.high_quality,
            Self::Reranking => &mut models.reranking,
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
        let shared = slot.shared(&mut self.logical);
        if shared.as_ref().is_some_and(|saved| saved != &id) {
            bail!("A different shared model is already selected");
        }
        *shared = Some(id);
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
        if !self.logical.lineup.is_empty() && self.logical.lineup != lineup {
            bail!("A different shared lineup is already selected");
        }
        self.logical.lineup = lineup;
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
            let id = model.as_str();
            if id.is_empty() || id.trim() != id || id.contains(char::is_control) {
                bail!(
                    "Expected a non-empty logical model ID without surrounding whitespace or controls"
                );
            }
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
            chat: config.chat.logical_model.clone(),
            standard: config.logical_standard.clone(),
            high_quality: config.logical_high_quality.clone(),
            reranking: config.logical_reranking.clone(),
            lineup: config.logical_lineup.clone(),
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
