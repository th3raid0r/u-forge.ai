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
    #[serde(default)]
    pub max_context_window: Option<usize>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub is_busy: bool,
    #[serde(default)]
    pub is_streaming: bool,
}

/// Snapshot from `GET /api/v1/health`.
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
