//! Structural cutover of the existing XDG file on the first pair Save.
use super::*;
use crate::routing_policy::ManualRoutingPreference as Mode;
use toml_edit::{DocumentMut, Item, Table};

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
    /// Save only the pair, returning its projection over the latest shared
    /// application settings. The receiver is the original saved baseline.
    pub fn persist_backend_profiles(&self, profiles: &BackendProfiles) -> Result<Self> {
        let path = self
            .source_path
            .clone()
            .or_else(Self::per_user_config_path)
            .context("cannot determine a configuration path")?;
        let _lock = lock_profile(&path)?;
        let mut document = read_profile_or_empty(&path)?.parse::<DocumentMut>()?;
        self.check_inference_baseline(&path, &document)?;
        self.patch_profiles(&mut document, profiles)?;
        let text = document.to_string();
        let mut saved = Self::parse_profile(&text)?;
        saved.source_path = Some(path.clone());
        atomic_write(&path, text.as_bytes())?;
        Ok(saved)
    }

    pub(super) fn patch_profiles(
        &self,
        document: &mut DocumentMut,
        profiles: &BackendProfiles,
    ) -> Result<()> {
        profiles.logical.validate()?;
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
