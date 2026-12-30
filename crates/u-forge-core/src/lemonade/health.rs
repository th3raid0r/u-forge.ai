//! Lemonade Server health endpoint — loaded model detection.
//!
//! The `/health` response lists all models that are currently loaded and
//! ready to serve requests.  Use [`LemonadeHealth::fetch`] to get a snapshot,
//! then [`LemonadeHealth::is_model_loaded`] to check a specific model name.
//!
//! Unlike `GET /models`, which lists *downloaded* models, the health endpoint
//! reflects what is actually running in memory.

use std::{collections::HashMap, sync::Arc};

use anyhow::Result;
use serde::Deserialize;

use super::client::{LemonadeConnection, LemonadeHttpClient};

/// Reported execution classes, not physical placement or independent workers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceClasses {
    pub cpu: bool,
    pub gpu: bool,
    pub npu: bool,
}

impl DeviceClasses {
    /// Accept the pinned pipe delimiter and legacy whitespace. Do not
    /// discard an unknown part to manufacture a qualified single device.
    pub(super) fn parse(raw: &str) -> Option<Self> {
        let mut classes = Self::default();
        for part in raw.split('|') {
            if part.trim().is_empty() {
                return None;
            }
            for class in part.split_whitespace() {
                let present = match class {
                    "cpu" => &mut classes.cpu,
                    "gpu" => &mut classes.gpu,
                    "npu" => &mut classes.npu,
                    _ => return None,
                };
                if *present {
                    return None;
                }
                *present = true;
            }
        }
        Some(classes)
    }
}

/// A single model entry from the `all_models_loaded` array in the health response.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LoadedModelEntry {
    pub model_name: String,
    #[serde(rename = "type", default)]
    pub model_type: String,
    /// As reported (including combined `gpu|npu`, legacy whitespace and unknowns).
    #[serde(default)]
    pub device: String,
    #[serde(default)]
    pub recipe: String,
    #[serde(default)]
    pub backend_url: String,
    #[serde(default)]
    pub checkpoint: String,
    #[serde(default)]
    pub recipe_options: serde_json::Value,
    /// Optional per-request limits. Older routers omit the entire report.
    #[serde(default)]
    pub parallel: serde_json::Value,
    #[serde(default)]
    pub max_context_window: Option<usize>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub is_busy: bool,
    #[serde(default)]
    pub is_streaming: bool,
    // Older snapshots omit these. Explicit contrary evidence is not a
    // ready resident, even when the ID and options still appear in the list.
    pub status: Option<String>,
    pub loaded: Option<bool>,
    pub backend_alive: Option<bool>,
    pub backend_health: Option<String>,
    pub watchdog_reset: Option<bool>,
}

impl LoadedModelEntry {
    /// No class evidence for missing, `none`, malformed or unknown devices.
    /// The original spelling remains available for discovery diagnostics.
    pub fn device_classes(&self) -> Option<DeviceClasses> {
        DeviceClasses::parse(&self.device)
    }

    pub(super) fn chat_context(&self) -> Option<usize> {
        let configured = super::runtime::reported_context(&self.recipe_options);
        let per_request = super::load::positive_context(&self.parallel["context_tokens"]);
        configured.into_iter().chain(per_request).min()
    }

    pub(super) fn chat_capacity(&self) -> usize {
        let p = &self.parallel;
        if !matches!(self.recipe.as_str(), "gufo" | "llamacpp" | "loom")
            || !(p["kv"] == "per_request" || p["on_overflow"] == "queue")
            || super::load::positive_context(&p["context_tokens"]).is_none()
        {
            return 1;
        }
        super::load::positive_context(&p["requests"])
            .unwrap_or(1)
            .min(super::runtime::MAX_CHAT_REQUESTS)
    }

    pub(super) fn is_serving(&self) -> bool {
        matches!(self.status.as_deref(), None | Some("ready" | "in_use"))
            && matches!(
                self.backend_health.as_deref(),
                None | Some("ready" | "busy")
            )
            && self.loaded != Some(false)
            && self.backend_alive != Some(false)
            && self.watchdog_reset != Some(true)
    }
}

/// Server-reported policy. Health does not disclose usage-log content mode.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapturePolicy {
    pub telemetry: Option<bool>,
    pub captures: Option<Vec<&'static str>>,
    pub usage_log: Option<bool>,
}

// Optional metadata must not invalidate residency checks. Never retain the
// usage path or arbitrary strings from an operator's server.
fn capture_policy<'de, D: serde::Deserializer<'de>>(de: D) -> Result<CapturePolicy, D::Error> {
    let value = serde_json::Value::deserialize(de)?;
    let captures = value["captures"].as_array().map(|items| {
        let mut labels = Vec::new();
        for item in items {
            let label = match item.as_str() {
                Some("inputs") => "inputs",
                Some("outputs") => "outputs",
                Some("thinking") => "thinking",
                _ => "unknown",
            };
            if !labels.contains(&label) {
                labels.push(label);
            }
        }
        labels
    });
    Ok(CapturePolicy {
        telemetry: value["enabled"].as_bool(),
        captures,
        usage_log: value["usage_log"]["enabled"].as_bool(),
    })
}

/// Snapshot from `GET /v1/health`.
///
/// Fetches reject missing residency and unhealthy responses. Discovery
/// can still proceed without them; absence of evidence is not eviction.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct LemonadeHealth {
    /// Overall server status (`"ok"` when healthy).
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub version: Option<String>,
    /// All models that are currently loaded and serving requests.
    pub all_models_loaded: Vec<LoadedModelEntry>,
    #[serde(default)]
    pub max_models: HashMap<String, usize>,
    #[serde(default, rename = "telemetry", deserialize_with = "capture_policy")]
    pub capture_policy: CapturePolicy,
}

impl LemonadeHealth {
    /// Fetch the health snapshot from `GET {base_url}/health`.
    pub async fn fetch(base_url: &str) -> Result<Self> {
        let connection = Arc::new(LemonadeConnection::external(base_url)?);
        Self::fetch_with_connection(connection).await
    }

    pub async fn fetch_with_connection(connection: Arc<LemonadeConnection>) -> Result<Self> {
        let client = LemonadeHttpClient::from_connection(connection);
        Self::fetch_with_client(&client).await
    }

    pub(super) async fn fetch_with_client(client: &LemonadeHttpClient) -> Result<Self> {
        let health: Self = client.get_json("/health").await?;
        anyhow::ensure!(health.status == "ok", "Lemonade health status is not ok");
        Ok(health)
    }

    /// Returns `true` if `model_name` appears in the currently-loaded model list.
    pub fn is_model_loaded(&self, model_name: &str) -> bool {
        self.all_models_loaded
            .iter()
            .any(|m| m.model_name == model_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parallel_capacity_uses_the_per_request_window_and_pool_overflow_behavior() {
        let mut row = LoadedModelEntry {
            recipe: "loom".into(),
            recipe_options: serde_json::json!({"ctx_size":65536}),
            ..Default::default()
        };
        assert_eq!(row.chat_capacity(), 1);
        row.parallel = serde_json::json!({"context_tokens":8192,"requests":3,"kv":"shared","on_overflow":"error"});
        assert_eq!(row.chat_context(), Some(8192));
        assert_eq!(row.chat_capacity(), 1);
        row.parallel["on_overflow"] = "queue".into();
        assert_eq!(row.chat_capacity(), 3);
        row.parallel["requests"] = 0.into();
        assert_eq!(row.chat_capacity(), 1);
    }

    #[test]
    fn optional_capture_metadata_is_bounded_and_independent() {
        let parse = |telemetry| {
            serde_json::from_value::<LemonadeHealth>(serde_json::json!({
                "status":"ok", "all_models_loaded":[], "telemetry":telemetry
            }))
            .unwrap()
            .capture_policy
        };
        let policy = parse(serde_json::json!({
            "enabled":true, "captures":["inputs","outputs","thinking","discard",null],
            "usage_log":{"enabled":false,"path":"discard"}
        }));
        assert_eq!(policy.telemetry, Some(true));
        assert_eq!(policy.usage_log, Some(false));
        assert_eq!(
            policy.captures.as_deref().unwrap(),
            ["inputs", "outputs", "thinking", "unknown"]
        );
        assert!(!format!("{policy:?}").contains("discard"));
        let partial = parse(
            serde_json::json!({"enabled":"false","captures":{},"usage_log":{"enabled":true}}),
        );
        assert_eq!(
            partial,
            CapturePolicy {
                usage_log: Some(true),
                ..Default::default()
            }
        );
        assert_eq!(parse(serde_json::Value::Null), CapturePolicy::default());
    }
}
