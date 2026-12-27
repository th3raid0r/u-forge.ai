//! Sparse request overrides. Generation limits, stop sequences and routing
//! remain independent of the catalog model and effective thinking state.
use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SamplingOverrides {
    pub temperature: Option<f32>,
    pub top_p: Option<f32>,
    pub top_k: Option<u32>,
    pub min_p: Option<f32>,
    pub frequency_penalty: Option<f32>,
    pub presence_penalty: Option<f32>,
    pub repetition_penalty: Option<f32>,
    pub seed: Option<u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SamplingProfiles {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    thinking: BTreeMap<LogicalModelId, SamplingOverrides>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    non_thinking: BTreeMap<LogicalModelId, SamplingOverrides>,
}

impl SamplingProfiles {
    pub(super) fn is_empty(&self) -> bool {
        self.thinking.is_empty() && self.non_thinking.is_empty()
    }

    pub fn get(&self, model: &LogicalModelId, thinking: bool) -> SamplingOverrides {
        let profiles = if thinking {
            &self.thinking
        } else {
            &self.non_thinking
        };
        profiles.get(model).copied().unwrap_or_default()
    }

    pub fn set(&mut self, model: LogicalModelId, thinking: bool, values: SamplingOverrides) {
        let profiles = if thinking {
            &mut self.thinking
        } else {
            &mut self.non_thinking
        };
        if values == SamplingOverrides::default() {
            profiles.remove(&model);
        } else {
            profiles.insert(model, values);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};

    #[test]
    fn shared_sampling_is_sparse_and_survives_switch_reset_and_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.toml");
        let app = AppConfig::load(&path)?;
        let mut pair = app.backend_profiles();
        let a = LogicalModelId("Qwen3.5-4B".into());
        let b = LogicalModelId("registration:local".into());
        pair.picker_mut(Performance).chat = Some(a.clone());
        pair.picker_mut(PowerSaver).chat = Some(b.clone());
        let zero = SamplingOverrides {
            temperature: Some(0.),
            top_k: Some(0),
            seed: Some(0),
            ..Default::default()
        };
        let other = SamplingOverrides {
            top_p: Some(0.75),
            ..Default::default()
        };
        pair.sampling.set(a.clone(), false, zero);
        pair.sampling.set(b.clone(), true, other);
        let saved = app.persist_backend_profiles(&pair)?;
        let text = std::fs::read_to_string(&path)?;
        assert!(!text.contains("penalty"));
        assert_eq!(text.matches("temperature").count(), 1);
        pair.active = PowerSaver;
        let saved = saved.persist_backend_profiles(&pair)?;
        let restarted = AppConfig::load(&path)?;
        assert_eq!(restarted.backend_profiles(), pair);
        assert_eq!(restarted.chat.sampling.get(&a, false), zero);
        assert_eq!(
            restarted.chat.sampling.get(&a, true),
            SamplingOverrides::default()
        );
        assert_eq!(
            restarted.chat.sampling.get(&b, false),
            SamplingOverrides::default()
        );
        pair.sampling.set(a, false, SamplingOverrides::default());
        saved.persist_backend_profiles(&pair)?;
        assert!(restarted.persist_backend_profiles(&pair).is_err());
        assert!(!std::fs::read_to_string(&path)?.contains("non_thinking"));
        assert_eq!(AppConfig::load(&path)?.chat.sampling.get(&b, true), other);
        Ok(())
    }
}
