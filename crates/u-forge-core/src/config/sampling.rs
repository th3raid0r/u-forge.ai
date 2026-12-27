//! Sparse request overrides. Generation limits, stop sequences and routing
//! remain independent of the catalog model and effective thinking state.
use super::*;
use crate::routing_policy::ManualRoutingPreference as Mode;

/// A device slot never recorded which thinking state the user intended.
/// Keep the source and values together, but outside both request maps.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LegacySampling {
    pub mode: Mode,
    pub device: ExecutionTarget,
    pub registration: Option<String>,
    pub model: Option<LogicalModelId>,
    #[serde(flatten)]
    pub values: SamplingOverrides,
}

pub(super) fn take_legacy(profile: &mut toml::Value, mode: Mode) -> Result<Vec<LegacySampling>> {
    let mut entries = Vec::new();
    let Some(chat) = profile.get_mut("chat") else {
        return Ok(entries);
    };
    for (key, device) in [
        ("gpu", ExecutionTarget::Gpu),
        ("npu", ExecutionTarget::Npu),
        ("cpu", ExecutionTarget::Cpu),
    ] {
        let Some(slot) = chat.get_mut(key).and_then(toml::Value::as_table_mut) else {
            continue;
        };
        let mut fields = toml::Table::new();
        for field in [
            "temperature",
            "top_p",
            "top_k",
            "min_p",
            "frequency_penalty",
            "presence_penalty",
            "repetition_penalty",
            "seed",
        ] {
            if let Some(value) = slot.remove(field) {
                fields.insert(field.into(), value);
            }
        }
        if !fields.is_empty() {
            entries.push(LegacySampling {
                mode,
                device,
                registration: slot
                    .get("model")
                    .and_then(toml::Value::as_str)
                    .map(str::to_owned),
                model: None,
                values: fields
                    .try_into()
                    .with_context(|| format!("chat.{key} sampling"))?,
            });
        }
    }
    Ok(entries)
}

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
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub legacy: Vec<LegacySampling>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    thinking: BTreeMap<LogicalModelId, SamplingOverrides>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    non_thinking: BTreeMap<LogicalModelId, SamplingOverrides>,
}

impl SamplingProfiles {
    pub(super) fn is_empty(&self) -> bool {
        self.legacy.is_empty() && self.thinking.is_empty() && self.non_thinking.is_empty()
    }

    pub fn models(&self) -> impl Iterator<Item = &LogicalModelId> {
        self.thinking.keys().chain(self.non_thinking.keys())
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
    fn paired_legacy_conflicts_keep_both_sources_without_overwriting_a_profile() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.toml");
        let mut pair = AppConfig::default().backend_profiles();
        let id = LogicalModelId("shared".into());
        for mode in [Performance, PowerSaver] {
            pair.picker_mut(mode).chat = Some(id.clone());
        }
        let saved = SamplingOverrides {
            top_p: Some(0.5),
            ..Default::default()
        };
        pair.sampling.set(id.clone(), false, saved);
        let mut backend = toml::Table::try_from(&pair)?;
        for (mode, temp) in [("performance", 0.), ("power_saver", 0.7)] {
            backend[mode]["chat"]["gpu"]
                .as_table_mut()
                .unwrap()
                .insert("temperature".into(), temp.into());
        }
        let mut doc = toml::Table::new();
        doc.insert("config_version".into(), 1.into());
        doc.insert("backend".into(), backend.into());
        let text = toml::to_string(&doc)?;
        std::fs::write(&path, &text)?;
        let read = AppConfig::load(&path)?;
        assert_eq!(std::fs::read_to_string(&path)?, text);
        let app = AppConfig::load_desktop_profile(&path)?;
        assert_eq!(read.backend_profiles(), app.backend_profiles());
        let profiles = &app.chat.sampling;
        assert_eq!(profiles.get(&id, false), saved);
        assert_eq!(profiles.get(&id, true), SamplingOverrides::default());
        assert_eq!(profiles.legacy.len(), 2);
        for (entry, (mode, temp)) in profiles
            .legacy
            .iter()
            .zip([(Performance, 0.), (PowerSaver, 0.7)])
        {
            assert_eq!(entry.mode, mode);
            assert_eq!(entry.model.as_ref(), Some(&id));
            assert_eq!(entry.values.temperature, Some(temp));
        }
        let migrated = std::fs::read_to_string(&path)?;
        assert_ne!(migrated, text);
        assert_eq!(
            AppConfig::load_desktop_profile(&path)?.backend_profiles(),
            app.backend_profiles()
        );
        assert_eq!(std::fs::read_to_string(&path)?, migrated);
        Ok(())
    }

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
