//! Shared model intent. Neither projection nor persistence consults discovery.
use super::*;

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
