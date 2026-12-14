//! Lemonade does not distinguish a hosted provider from a second Lemonade
//! behind an OpenAI-compatible provider. Admit only a named chat leaf.
use super::{LemonadeHttpClient, LemonadeServerCatalog, RawModelEntry};
use crate::{
    ChatConfig,
    config::RemoteChat,
    lemonade::{QualityTier, SelectedModel},
};
use anyhow::{Result, ensure};
use serde_json::Value;
use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteRoute {
    pin: RemoteChat,
    tools: bool,
    base: String,
}

pub(super) fn providers(info: &Value) -> HashSet<String> {
    let mut seen = HashSet::new();
    let mut eligible = HashSet::new();
    for row in info
        .pointer("/cloud/providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = row["name"].as_str() else {
            continue;
        };
        if !seen.insert(name) {
            eligible.remove(name);
        } else if row["wire_format"] == "openai"
            && (row["env_var_set"] == true || row["runtime_key_set"] == true)
        {
            eligible.insert(name.to_owned());
        }
    }
    eligible
}

impl RawModelEntry {
    pub(super) fn remote(&self, base: &str, providers: &HashSet<String>) -> Option<RemoteRoute> {
        let provider = self.extra.get("cloud_provider")?.as_str()?;
        let has = |label: &str| self.labels.iter().any(|l| l == label);
        if self.recipe != "cloud"
            || self.downloaded != Some(true)
            || !has("chat")
            || !has("cloud")
            || !providers.contains(provider)
            || [provider, &self.id, &self.checkpoint]
                .iter()
                .any(|s| s.trim().is_empty())
            || [
                "router",
                "routing",
                "classifier",
                "collection",
                "fallback",
                "default",
                "models",
                "alias",
                "provider",
                "cloud",
            ]
            .iter()
            .any(|k| self.extra.contains_key(*k))
            || ["router", "classifier", "collection"].into_iter().any(has)
            || self
                .extra
                .get("components")
                .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
            || self.extra.get("checkpoints").is_some_and(|v| {
                v["main"] != self.checkpoint || v.as_object().is_none_or(|m| m.len() != 1)
            })
        {
            return None;
        }
        Some(RemoteRoute {
            pin: RemoteChat {
                model: self.id.clone(),
                provider: provider.into(),
                checkpoint: self.checkpoint.clone(),
            },
            tools: self.labels.iter().any(|l| l == "tool-calling"),
            base: base.into(),
        })
    }
}

impl LemonadeServerCatalog {
    pub fn remote_route(&self, chat: &ChatConfig) -> Option<&RemoteRoute> {
        let pin = chat.remote_chat.as_ref()?;
        self.remote_chats
            .iter()
            .find(|r| !chat.local_models_only && &r.pin == pin && r.base == self.base_url)
    }
}

impl RemoteRoute {
    pub fn pin(&self) -> &RemoteChat {
        &self.pin
    }
    pub fn selected_model(&self) -> SelectedModel {
        SelectedModel {
            model_id: self.pin.model.clone(),
            recipe: "cloud".into(),
            backend: None,
            load_opts: Default::default(),
            quality_tier: QualityTier::NotApplicable,
            checkpoint: self.pin.checkpoint.clone(),
            max_context_window: None,
            tool_capable: self.tools,
            reasoning_capable: false,
            diagnostics: vec![],
        }
    }

    pub(in crate::lemonade) async fn verify(
        &self,
        client: &LemonadeHttpClient,
        model: &str,
        tools: bool,
    ) -> Result<()> {
        ensure!(
            client.base_url == self.base && model == self.pin.model && (!tools || self.tools),
            "Remote chat selection changed"
        );
        let detail = client
            .get_model_json::<RawModelEntry>(model)
            .await?
            .ok_or_else(|| anyhow::anyhow!("Remote chat registration missing"))?;
        let info: Value = client.get_json("/system-info").await?;
        ensure!(
            detail.remote(&self.base, &providers(&info)).as_ref() == Some(self),
            "Remote chat registration or provider changed. Review Backend Settings."
        );
        // Alias IDs echo the requested name even when their target changes.
        // A denied or malformed listing cannot establish a direct leaf.
        let aliases = client.alias_metadata::<Value>().await?;
        ensure!(
            aliases
                .as_ref()
                .and_then(|v| v["aliases"].as_array())
                .is_some_and(|rows| rows
                    .iter()
                    .all(|a| a["alias"].as_str().is_some_and(|s| s != model))),
            "Cannot verify a direct remote registration (alias or missing alias metadata)"
        );
        Ok(())
    }
}
