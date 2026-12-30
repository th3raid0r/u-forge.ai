//! Desktop profile format, one-time upgrade and paired settings writer.
use super::*;
use crate::routing_policy::ManualRoutingPreference as Mode;
use toml_edit::{DocumentMut, Item, Table};

const CONFIG_VERSION: i64 = 1;

pub(super) fn take_version(document: &mut toml::Value) -> Result<bool> {
    let Some(version) = document
        .as_table_mut()
        .and_then(|root| root.remove("config_version"))
    else {
        return Ok(false);
    };
    if version.as_integer() != Some(CONFIG_VERSION) {
        bail!("Unsupported desktop config_version: {version}");
    }
    if document.get("backend").is_none() {
        bail!("Missing backend profiles in versioned desktop configuration");
    }
    Ok(true)
}

pub(super) fn factory_profiles() -> Result<BackendProfiles> {
    #[derive(Deserialize)]
    struct Template {
        backend: BackendProfiles,
    }
    let template: Template =
        toml::from_str(include_str!("../../../../defaults/config/u-forge.toml"))?;
    Ok(template.backend)
}

fn set_bge_batches(profile: &mut BackendProfile, batch: Option<usize>) {
    if let Some(bge) = profile.models.load_params.get_mut(factory::RERANKER) {
        bge.batch_size = batch;
        bge.ubatch_size = batch;
    }
}

pub(super) fn is_factory_pair(profiles: &BackendProfiles) -> Result<bool> {
    let mut template = factory_profiles()?;
    if profiles == &template {
        return Ok(true);
    }
    // Before #678 the desktop saved the template's explicit Performance
    // batches and Rust's context-only Power Saver row. Compare the whole
    // previous pair without changing either saved profile.
    set_bge_batches(&mut template.performance, Some(2048));
    set_bge_batches(&mut template.power_saver, None);
    Ok(profiles == &template)
}

/// For a flat install without a routing choice, Power Saver is synthesized.
/// If the entire backend matches the old flat defaults, reproduce the old
/// desktop's pending pair. Mixing old Performance with new Power Saver would
/// look like an explicit Performance edit on restart.
fn migrate_flat_factory(profiles: &mut BackendProfiles) -> Result<bool> {
    let mut template = factory_profiles()?;
    if *profiles == template {
        return Ok(true);
    }
    set_bge_batches(&mut template.performance, Some(2048));
    if *profiles != template {
        return Ok(false);
    }
    set_bge_batches(&mut profiles.power_saver, None);
    Ok(true)
}

// Older pairs wrote both limits. Validate their original types but keep
// them out of the effective profiles, equality checks and all future saves.
pub(super) fn discard_chat_limits(pair: &mut toml::Value) -> Result<()> {
    for mode in ["performance", "power_saver"] {
        if let Some(chat) = pair
            .get_mut(mode)
            .and_then(|profile| profile.get_mut("chat"))
            .and_then(toml::Value::as_table_mut)
        {
            for key in ["max_history_turns", "max_context_tokens"] {
                if let Some(value) = chat.remove(key) {
                    value
                        .try_into::<usize>()
                        .with_context(|| format!("backend.{mode}.chat.{key}"))?;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn remove_retired_settings(document: &mut DocumentMut) {
    if let Some(storage) = document
        .get_mut("storage")
        .and_then(Item::as_table_like_mut)
    {
        storage.remove("embedding_dimensions");
        storage.remove("high_quality_embedding_dimensions");
    }
    if let Some(chat) = document.get_mut("chat").and_then(Item::as_table_like_mut) {
        chat.remove("route_retrieval");
        chat.remove("max_history_turns");
        chat.remove("max_context_tokens");
        if let Some(agent) = chat.get_mut("agent").and_then(Item::as_table_like_mut) {
            agent.remove("schema_summary_tokens");
            agent.remove("cumulative_request_tokens");
            agent.remove("cumulative_tool_output_tokens");
        }
    }
}

const CHAT_KEYS: &[&str] = &[
    "local_models_only",
    "remote_chat",
    "preferred_device",
    "reasoning_control",
    "gpu",
    "npu",
    "cpu",
    "max_history_turns",
    "max_context_tokens",
    "response_reserve",
    "rerank",
];

/// Do not mask edits made by an old writer after cutover.
pub(super) fn reject_mixed_profile(document: &toml::Value) -> Result<()> {
    if ["embedding", "models", "reranking"]
        .iter()
        .any(|key| document.get(key).is_some())
        || document
            .get("lemonade")
            .and_then(|table| table.get("max_loaded_models"))
            .is_some()
        || document.get("chat").is_some_and(|chat| {
            chat.get("routing_preference").is_some()
                || CHAT_KEYS.iter().any(|key| chat.get(key).is_some())
        })
    {
        bail!(
            "Mixed flat and paired backend settings; resolve the conflicting values before saving."
        );
    }
    Ok(())
}

/// Move legacy values with their decoration, leaving shared fields in place.
pub(super) fn take_backend(document: &mut DocumentMut) -> Table {
    let mut profile = Table::new();
    for key in ["embedding", "models", "reranking"] {
        if let Some(item) = document.remove(key) {
            profile.insert(key, item);
        }
    }
    if let Some(limit) = document
        .get_mut("lemonade")
        .and_then(Item::as_table_like_mut)
        .and_then(|table| table.remove("max_loaded_models"))
    {
        profile.insert("max_loaded_models", limit);
    }
    if let Some(chat) = document.get_mut("chat").and_then(Item::as_table_like_mut) {
        chat.remove("route_retrieval");
        chat.remove("routing_preference");
        let mut backend = Table::new();
        for key in CHAT_KEYS {
            if let Some(item) = chat.remove(key) {
                backend.insert(key, item);
            }
        }
        profile.insert("chat", Item::Table(backend));
    }
    profile
}

impl AppConfig {
    /// Upgrade only the desktop's authoritative file. Arbitrary loads and
    /// writer baseline reads stay read-only, including for unversioned files.
    pub(super) fn load_desktop_profile(path: &Path) -> Result<Self> {
        let _lock = lock_profile(path)?;
        let text = std::fs::read_to_string(path)?;
        let source: toml::Value = toml::from_str(&text)?;
        let migrate = source.get("config_version").is_none();
        let (mut config, legacy_sampling) = Self::from_profile(source)?;
        if migrate || legacy_sampling {
            let mut document = text.parse::<DocumentMut>()?;
            let mut profiles = config.backend_profiles();
            if migrate {
                // The old packaged weights differed from the Rust defaults.
                // Neither set represents a user override or a device choice.
                for profile in [&mut profiles.performance, &mut profiles.power_saver] {
                    let e = &mut profile.embedding;
                    if (e.npu_weight, e.gpu_weight, e.cpu_weight) == (100, 40, 10) {
                        e.gpu_weight = default_gpu_weight();
                    }
                }
                // A saved pair already represents explicit choices, even if an
                // old interrupted launch left the discovery flag unset.
                if !config.lemonade.hardware_profile_initialized
                    && (config.inactive_backend.is_some()
                        || config.chat.routing_preference.is_some()
                        || !migrate_flat_factory(&mut profiles)?)
                {
                    document["lemonade"]["hardware_profile_initialized"] = toml_edit::value(true);
                }
                remove_retired_settings(&mut document);
                document["config_version"] = toml_edit::value(CONFIG_VERSION);
            }
            config.patch_profiles(&mut document, &profiles)?;
            let migrated = document.to_string();
            config = Self::parse_profile(&migrated)?;
            atomic_write(path, migrated.as_bytes())?;
        }
        config.source_path = Some(path.to_owned());
        Ok(config)
    }

    /// Save only the pair, returning its projection over the latest shared
    /// application settings. The receiver is the original saved baseline.
    pub fn persist_backend_profiles(&self, profiles: &BackendProfiles) -> Result<Self> {
        let (path, mut saved) = self.edit_profile_with_projection(
            |path, document| {
                self.check_inference_baseline(path, document)?;
                self.patch_profiles(document, profiles)
            },
            Self::parse_profile,
        )?;
        saved.source_path = Some(path);
        Ok(saved)
    }

    pub(super) fn patch_profiles(
        &self,
        document: &mut DocumentMut,
        profiles: &BackendProfiles,
    ) -> Result<()> {
        profiles.validate_models()?;
        let desired = toml::to_string(profiles)?.parse::<DocumentMut>()?;
        if !document.contains_key("backend") {
            let old = take_backend(document);
            let mode = match self.chat.mode() {
                Mode::Performance => "performance",
                Mode::PowerSaver => "power_saver",
            };
            let mut pair = Table::new();
            pair.insert(mode, Item::Table(old));
            document["backend"] = Item::Table(pair);
        }
        // This subtree is strictly decoded under the lock. Sync it exactly:
        // omitted options and removed load-parameter entries must disappear.
        merge_item(&mut document["backend"], desired.as_item(), true);
        let mut result: toml::Table = toml::from_str(&document.to_string())?;
        let saved: BackendProfiles = result
            .remove("backend")
            .context("missing backend pair")?
            .try_into()?;
        if saved != *profiles {
            bail!("Backend profile could not be saved without losing settings");
        }
        Ok(())
    }
}
