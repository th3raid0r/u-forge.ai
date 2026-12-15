//! Unified Lemonade Server catalog — replaces the registry + system_info +
//! capabilities trio.
//!
//! [`LemonadeServerCatalog::discover`] requires `/models` and independently
//! enriches the result with `/system-info` and `/health`. Capability predicates
//! (`has_npu`, `has_gpu`, etc.) are computed on-the-fly from the cached data
//! rather than stored as a 16-boolean struct.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use anyhow::Result;
use tracing::info;

use super::client::{LemonadeConnection, LemonadeHttpClient};
use super::health::LemonadeHealth;
use super::system_info::AmdDevices;
use super::topology::{LemonadeTopology, TopologyObservation};

mod logical;
mod remote;
pub use logical::{IdentityEvidence, LogicalCandidate, LogicalModel, LogicalModelId};
pub use remote::RemoteRoute;

// ── Wire-format helpers ───────────────────────────────────────────────────────

#[derive(Debug, serde::Deserialize)]
struct RawModelsResponse {
    data: Vec<RawModelEntry>,
}

#[derive(Debug, serde::Deserialize)]
struct RawModelEntry {
    id: String,
    #[serde(flatten)]
    extra: HashMap<String, serde_json::Value>,
    #[serde(default)]
    recipe: String,
    #[serde(default)]
    labels: Vec<String>,
    #[serde(default)]
    downloaded: Option<bool>,
    #[serde(default)]
    size: Option<f64>,
    #[serde(default)]
    checkpoint: String,
    #[serde(default, alias = "max_context_length", alias = "context_window")]
    max_context_window: Option<usize>,
    #[serde(default)]
    recipe_options: serde_json::Value,
}

// ── Public catalog types ──────────────────────────────────────────────────────

/// A model entry as returned by `GET /api/v1/models`.
///
/// No role classification — just the raw server data.  Selection logic that
/// interprets labels and recipes lives in `ModelSelector`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CatalogModel {
    pub id: String,
    /// Recipe name: `"llamacpp"`, `"flm"`, `"whispercpp"`, `"kokoro"`, `"sd-cpp"`.
    pub recipe: String,
    /// Server-supplied labels: `"chat"`, `"embeddings"`, `"reranking"`, `"audio"`,
    /// `"tts"`, etc.
    pub labels: HashSet<String>,
    /// Whether the model weights have been downloaded locally.
    pub downloaded: bool,
    /// Model size in gigabytes, when reported by the server.
    pub size_gb: Option<f64>,
    /// Checkpoint path or identifier, when reported by the server.
    pub checkpoint: String,
    /// Named artifacts including any projector, draft model and quantized main weights.
    pub checkpoints: HashMap<String, String>,
    /// Registry or local origin as reported (not a trust or compatibility assertion).
    pub source: Option<String>,
    pub registry_source: Option<String>,
    /// Loaded or configured context, falling back to the model ceiling.
    pub context_length: Option<usize>,
    /// Optional minimum residency hint, distinct from download size or free memory.
    pub min_resident_gb: Option<f64>,
    /// Maximum context accepted by this model, when the server can determine it.
    pub max_context_window: Option<usize>,
    /// Per-model recipe defaults returned by Lemonade.
    pub recipe_options: serde_json::Value,
}

impl CatalogModel {
    pub fn supports_tool_calling(&self) -> bool {
        self.labels.contains("tool-calling")
    }

    /// Lemonade deploys chat models as LLMs even with a transcription label.
    /// Audio input and chat-transcription alone do not serve /audio/transcriptions.
    pub fn supports_transcription(&self) -> bool {
        self.labels.contains("transcription")
            && !self.labels.contains("chat")
            && !self.labels.contains("tts")
            && self.recipe != "kokoro"
    }

    pub fn supports_reasoning(&self) -> bool {
        self.labels.contains("reasoning")
    }
}

/// Presentation hints from system-info, never authority to select or load a model.
/// Parse optional fields independently: a new shape must not erase device evidence.
#[derive(Debug, Clone, Default)]
pub struct RecipeMetadata {
    pub display_name: String,
    pub modality: String,
    pub supported_modes: Vec<String>,
    pub order: Option<u64>,
    pub default_backend: Option<String>,
    pub selectable_backend: Option<bool>,
    pub uses_ctx_size: Option<bool>,
    pub slot_policy: Option<String>,
    pub options: Vec<String>,
}

impl RecipeMetadata {
    fn from_report(value: &serde_json::Value) -> Self {
        let string = |key: &str| {
            value[key]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        Self {
            display_name: string("display_name").unwrap_or_default(),
            modality: string("modality").unwrap_or_default(),
            supported_modes: value["supported_modes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|mode| mode.as_str().map(str::to_owned))
                .collect(),
            order: value["order"].as_u64(),
            default_backend: string("default_backend"),
            selectable_backend: value["selectable_backend"].as_bool(),
            uses_ctx_size: value["uses_ctx_size"].as_bool(),
            slot_policy: string("slot_policy"),
            options: value["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|option| option["name"].as_str().map(str::to_owned))
                .collect(),
        }
    }
}

/// A recipe/backend combination reported by `GET /api/v1/system-info`.
#[derive(Debug, Clone, Default)]
pub struct InstalledBackend {
    /// Recipe name, e.g. `"llamacpp"`, `"flm"`, `"whispercpp"`, `"kokoro"`.
    pub recipe: String,
    /// Backend name, e.g. `"cuda"`, `"rocm"`, `"vulkan"`, `"cpu"`, `"npu"`.
    pub backend: String,
    /// Lemonade device IDs this backend targets, e.g. `["amd_igpu"]`.
    pub devices: Vec<String>,
    /// Installation state: `"installed"`, `"installable"`, `"unsupported"`, etc.
    pub state: String,
    pub description: String,
    pub message: String,
    pub action: String,
    pub format: String,
    pub version: Option<String>,
}

impl InstalledBackend {
    // Description, message and suggested action are server display text.
    fn same_routing_state(&self, other: &Self) -> bool {
        self.recipe == other.recipe
            && self.backend == other.backend
            && self.devices == other.devices
            && self.state == other.state
            && self.format == other.format
            && self.version == other.version
    }

    pub fn lifecycle_state(&self) -> BackendState {
        BackendState::from_reported(&self.state)
    }
}

/// Backend lifecycle state, including missing or stale catalog evidence.
/// Readiness does not establish model or hardware eligibility on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendState {
    Missing,
    Stale,
    Installed,
    UpdateAvailable,
    Installable,
    UpdateRequired,
    ActionRequired,
    Unsupported,
    Unrecognized,
}

impl BackendState {
    pub fn from_reported(state: &str) -> Self {
        match state {
            "installed" => Self::Installed,
            "update_available" => Self::UpdateAvailable,
            "installable" => Self::Installable,
            "update_required" => Self::UpdateRequired,
            "action_required" => Self::ActionRequired,
            "unsupported" => Self::Unsupported,
            _ => Self::Unrecognized,
        }
    }

    /// Setup can use the current installation without a provisioning step.
    /// This does not guarantee that a subsequent model load won't upgrade it.
    pub fn is_ready(self) -> bool {
        matches!(self, Self::Installed | Self::UpdateAvailable)
    }

    /// Setup must explicitly install or update this backend before use.
    pub fn needs_provisioning(self) -> bool {
        matches!(self, Self::Installable | Self::UpdateRequired)
    }

    pub fn is_setup_candidate(self) -> bool {
        self.is_ready() || self.needs_provisioning()
    }
}

/// Discovery hint only. Reuse requires fresh health under the serving grant.
pub use super::health::LoadedModelEntry as LoadedModel;

/// Optional discovery metadata and failures for UI diagnostics.
#[derive(Debug, Clone, Default)]
pub struct CatalogDiagnostics {
    /// Registration ids carrying non-local or indirect routing metadata.
    pub blocked_acquisitions: HashSet<String>,
    pub health: Option<String>,
    pub capture_policy: super::health::CapturePolicy,
    pub system_info: Option<String>,
}

/// One-shot discovery snapshot: fetches `/models`, `/system-info`, and
/// `/health` concurrently and caches the results.
///
/// Construct via [`LemonadeServerCatalog::discover`].
///
/// Capability predicates are computed on-the-fly from the cached data —
/// no 16-boolean struct, no stored capability flags.
#[derive(Debug, Clone, Default)]
pub struct LemonadeServerCatalog {
    pub remote_chats: Vec<RemoteRoute>,
    pub base_url: String,
    /// All models returned by the server (downloaded and not yet downloaded).
    pub models: Vec<CatalogModel>,
    /// All recipe/backend combinations reported by `/system-info`.
    pub backends: Vec<InstalledBackend>,
    pub recipes: HashMap<String, RecipeMetadata>,
    /// Physical device evidence; not derived from installed backend targets.
    pub amd_devices: AmdDevices,
    /// Serving runtime's physical inventory observation, separate from legacy slots.
    pub topology_observation: TopologyObservation,
    /// Models currently loaded and serving requests, from `/health`.
    pub loaded: Vec<LoadedModel>,
    /// Processor description string from `/system-info`.
    pub processor: String,
    /// Physical RAM reported by `/system-info`, in gigabytes.
    pub memory_gb: f64,
    /// Lemonade version reported by `/health`.
    pub server_version: Option<String>,
    /// Overall health status when returned by the server.
    pub health_status: Option<String>,
    /// Maximum simultaneously loaded models, keyed by model type.
    pub max_models: HashMap<String, usize>,
    /// Failures from optional enrichment endpoints.
    pub diagnostics: CatalogDiagnostics,
}

impl LemonadeServerCatalog {
    /// A newer read of the same routing inputs doesn't revoke an unsent
    /// turn. Ignore observation time and transient residency: actual loads
    /// and worker placement must still be checked at serving admission.
    pub fn same_routing_inventory(&self, other: &Self) -> bool {
        self.base_url == other.base_url
            && self.server_version == other.server_version
            && self.max_models == other.max_models
            && self.memory_gb == other.memory_gb
            && self.amd_devices == other.amd_devices
            && self
                .topology_observation
                .same_devices(&other.topology_observation)
            && self.backends.len() == other.backends.len()
            && self
                .backends
                .iter()
                .zip(&other.backends)
                .all(|(a, b)| a.same_routing_state(b))
            && self.remote_chats == other.remote_chats
            && self.diagnostics.blocked_acquisitions == other.diagnostics.blocked_acquisitions
            && self.diagnostics.system_info == other.diagnostics.system_info
            && self.same_registrations(other)
    }

    fn same_registrations(&self, other: &Self) -> bool {
        if self.models == other.models {
            return true;
        }
        // Preserve ordering within each selector: unranked candidates can
        // tie-break in catalog order. Interleaving different roles is immaterial.
        fn by_id(models: &[CatalogModel]) -> Vec<&CatalogModel> {
            let mut rows: Vec<_> = models.iter().collect();
            rows.sort_by_key(|m| &m.id);
            rows
        }
        by_id(&self.models) == by_id(&other.models)
            && ["chat", "embeddings", "reranking"].iter().all(|label| {
                let relevant = |row: &&CatalogModel| row.labels.contains(*label);
                self.models
                    .iter()
                    .filter(relevant)
                    .eq(other.models.iter().filter(relevant))
            })
    }

    /// Feed synthetic inventory through the same parsers as /system-info.
    #[cfg(any(test, feature = "catalog-fixture"))]
    pub fn set_devices_for_test(&mut self, devices: serde_json::Value) {
        let raw = serde_json::json!({"devices":devices});
        self.amd_devices = AmdDevices::from_system_info(&raw);
        self.topology_observation = TopologyObservation::from_system_info(&raw, &self.amd_devices)
            .with_context(
                super::LemonadeOwnership::External,
                std::time::Instant::now(),
            );
    }
    /// Fetch `/models`, `/system-info`, and `/health` concurrently and build
    /// a catalog snapshot.
    ///
    /// Returns an error only when the required `/models` endpoint fails.
    pub async fn discover(base_url: &str) -> Result<Self> {
        let connection = Arc::new(LemonadeConnection::external(base_url)?);
        Self::discover_with_connection(connection).await
    }

    pub async fn discover_with_connection(connection: Arc<LemonadeConnection>) -> Result<Self> {
        let total_start = std::time::Instant::now();
        connection.discovery.store(
            LemonadeConnection::next_binding_epoch(),
            std::sync::atomic::Ordering::Release,
        );
        let ownership = connection.ownership();
        let client = LemonadeHttpClient::from_connection(connection);
        let base = client.base_url.clone();

        let (models_result, sysinfo_result, health_result) = tokio::join!(
            // Setup needs the full built-in catalog, not OpenAI's default
            // downloaded-only view.
            async {
                let start = std::time::Instant::now();
                let result = client
                    .get_json::<RawModelsResponse>("/models?show_all=true")
                    .await;
                info!(
                    endpoint = "models",
                    success = result.is_ok(),
                    duration_us = start.elapsed().as_micros() as u64,
                    "Lemonade metadata request completed"
                );
                result
            },
            async {
                let start = std::time::Instant::now();
                let result = Self::fetch_system_info(&client).await;
                info!(
                    endpoint = "system_info",
                    success = result.is_ok(),
                    duration_us = start.elapsed().as_micros() as u64,
                    "Lemonade metadata request completed"
                );
                result
            },
            async {
                let start = std::time::Instant::now();
                let result = LemonadeHealth::fetch_with_client(&client).await;
                info!(
                    endpoint = "health",
                    success = result.is_ok(),
                    duration_us = start.elapsed().as_micros() as u64,
                    "Lemonade metadata request completed"
                );
                result
            },
        );
        let models_resp = models_result?;

        let system_info_error = sysinfo_result.as_ref().err().map(ToString::to_string);
        let (backends, recipes, processor, memory_gb, amd_devices, devices, providers) =
            sysinfo_result.unwrap_or_default();
        let mut seen = HashSet::new();
        let mut duplicates = HashSet::new();
        for m in &models_resp.data {
            if !seen.insert(&m.id) {
                duplicates.insert(&m.id);
            }
        }
        let remote_chats = models_resp
            .data
            .iter()
            .filter(|m| !duplicates.contains(&m.id))
            .filter_map(|m| m.remote(&base, &providers))
            .collect();
        let blocked_acquisitions = models_resp
            .data
            .iter()
            .filter(|m| {
                let source = m.extra.get("source").filter(|v| !v.is_null());
                let components = m
                    .extra
                    .get("components")
                    .is_some_and(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()));
                !super::load::direct_local(
                    components,
                    &m.extra,
                    source.map(|v| v.as_str().unwrap_or("")),
                    |name| m.labels.iter().any(|label| label == name),
                )
            })
            .map(|m| m.id.clone())
            .collect();
        let models: Vec<CatalogModel> = models_resp
            .data
            .into_iter()
            .map(|m| CatalogModel {
                id: m.id,
                recipe: m.recipe,
                labels: m.labels.into_iter().collect(),
                downloaded: m.downloaded.unwrap_or(false),
                size_gb: m.size.filter(|size| *size > 0.0),
                checkpoints: m
                    .extra
                    .get("checkpoints")
                    .and_then(|v| v.as_object())
                    .into_iter()
                    .flatten()
                    .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                    .collect(),
                source: m
                    .extra
                    .get("source")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                registry_source: m
                    .extra
                    .get("registry_source")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                context_length: m
                    .extra
                    .get("context_length")
                    .and_then(|v| v.as_u64())
                    .and_then(|v| usize::try_from(v).ok())
                    .filter(|v| *v > 0),
                min_resident_gb: m
                    .extra
                    .get("min_resident_gb")
                    .and_then(|v| v.as_f64())
                    .filter(|v| *v > 0.0),
                checkpoint: m.checkpoint,
                max_context_window: m.max_context_window,
                recipe_options: m.recipe_options,
            })
            .collect();

        let health_error = health_result.as_ref().err().map(ToString::to_string);
        let LemonadeHealth {
            version: server_version,
            status,
            all_models_loaded: loaded,
            max_models,
            capture_policy,
        } = health_result.unwrap_or_default();
        let health_status = health_error.is_none().then_some(status);

        let topology_observation = devices.with_context(ownership, total_start);
        info!(
            model_count = models.len(),
            downloaded_count = models.iter().filter(|m| m.downloaded).count(),
            backend_count = backends.len(),
            loaded_count = loaded.len(),
            %processor,
            memory_gb,
            duration_us = total_start.elapsed().as_micros() as u64,
            "Lemonade server catalog built",
        );

        Ok(Self {
            base_url: base,
            remote_chats,
            amd_devices,
            topology_observation,
            models,
            backends,
            recipes,
            loaded,
            processor,
            memory_gb,
            server_version,
            health_status,
            max_models,
            diagnostics: CatalogDiagnostics {
                blocked_acquisitions,
                health: health_error,
                capture_policy,
                system_info: system_info_error,
            },
        })
    }

    /// Inspect physical inventory and route eligibility without another request.
    /// To recheck, discover a new catalog using the same serving connection.
    pub fn topology(&self) -> LemonadeTopology<'_> {
        LemonadeTopology::new(self)
    }

    /// The exact `installed` state used by automatic llama.cpp selection.
    /// Loading a backend with a pending optional update can upgrade it, even
    /// when the app does not request installation separately.
    pub fn has_installed_backend(&self, recipe: &str, backend: &str) -> bool {
        self.backends.iter().any(|b| {
            b.recipe == recipe
                && b.backend == backend
                && b.lifecycle_state() == BackendState::Installed
        })
    }

    /// Setup sees an existing installation, including an optional update.
    pub fn has_ready_backend(&self, recipe: &str, backend: &str) -> bool {
        self.backends
            .iter()
            .any(|b| b.recipe == recipe && b.backend == backend && b.lifecycle_state().is_ready())
    }

    /// Returns `true` if any ready backend targets an NPU device (`"amd_npu"`).
    pub fn has_npu(&self) -> bool {
        self.backends
            .iter()
            .any(|b| b.lifecycle_state().is_ready() && b.devices.iter().any(|d| d == "amd_npu"))
    }

    /// Returns `true` if any ready backend targets a GPU device
    /// (`"amd_igpu"` or a string containing `"gpu"`).
    pub fn has_gpu(&self) -> bool {
        self.backends.iter().any(|b| {
            b.lifecycle_state().is_ready()
                && b.devices
                    .iter()
                    .any(|d| d == "amd_igpu" || d.contains("gpu"))
        })
    }

    /// All downloaded models carrying the given label.
    pub fn downloaded_models_with_label(&self, label: &str) -> Vec<&CatalogModel> {
        self.models
            .iter()
            .filter(|m| m.downloaded && m.labels.contains(label))
            .collect()
    }

    /// All downloaded models using the given recipe.
    pub fn downloaded_models_with_recipe(&self, recipe: &str) -> Vec<&CatalogModel> {
        self.models
            .iter()
            .filter(|m| m.downloaded && m.recipe == recipe)
            .collect()
    }

    /// Returns `true` if the model with the given ID is currently loaded and
    /// serving requests.
    pub fn is_model_loaded(&self, model_id: &str) -> bool {
        self.loaded.iter().any(|m| m.model_name == model_id)
    }

    /// Capacity for a model type, conservatively defaulting to one when the
    /// server did not report current capacity data.
    pub fn capacity_for(&self, model_type: &str) -> usize {
        self.max_models.get(model_type).copied().unwrap_or(1)
    }

    // ── Private helpers ───────────────────────────────────────────────────────

    /// Read hardware identity and backend availability from the same snapshot.
    async fn fetch_system_info(
        client: &LemonadeHttpClient,
    ) -> Result<(
        Vec<InstalledBackend>,
        HashMap<String, RecipeMetadata>,
        String,
        f64,
        AmdDevices,
        TopologyObservation,
        HashSet<String>,
    )> {
        let raw: serde_json::Value = client.get_json("/system-info").await?;

        let processor = raw
            .get("Processor")
            .and_then(|v| v.as_str())
            .or_else(|| raw.pointer("/cpu/name").and_then(|v| v.as_str()))
            .unwrap_or("")
            .to_string();

        // "Physical Memory" is reported as e.g. "94.07 GB" — extract the number.
        let memory_gb = raw
            .get("Physical Memory")
            .and_then(|v| v.as_str())
            .and_then(|s| s.split_whitespace().next())
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);

        let mut backends = Vec::new();
        let mut metadata = HashMap::new();
        if let Some(recipes) = raw.get("recipes").and_then(|v| v.as_object()) {
            for (recipe, recipe_val) in recipes {
                metadata.insert(recipe.clone(), RecipeMetadata::from_report(recipe_val));
                if let Some(bmap) = recipe_val.get("backends").and_then(|v| v.as_object()) {
                    for (backend, bval) in bmap {
                        let state = bval
                            .get("state")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let devices: Vec<String> = bval
                            .get("devices")
                            .and_then(|v| v.as_array())
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| v.as_str())
                                    .map(String::from)
                                    .collect()
                            })
                            .unwrap_or_default();
                        let message = bval
                            .get("message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let action = bval
                            .get("action")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let version = bval
                            .get("version")
                            .and_then(|v| v.as_str())
                            .map(ToString::to_string);
                        backends.push(InstalledBackend {
                            recipe: recipe.clone(),
                            backend: backend.clone(),
                            devices,
                            state,
                            description: bval["description"]
                                .as_str()
                                .unwrap_or_default()
                                .to_owned(),
                            message,
                            action,
                            format: bval
                                .get("format")
                                .and_then(|v| v.as_str())
                                .unwrap_or_default()
                                .to_owned(),
                            version,
                        });
                    }
                }
            }
        }

        let amd_devices = AmdDevices::from_system_info(&raw);
        let observation = TopologyObservation::from_system_info(&raw, &amd_devices);
        Ok((
            backends,
            metadata,
            processor,
            memory_gb,
            amd_devices,
            observation,
            remote::providers(&raw),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::require_integration_url;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn make_model(id: &str, recipe: &str, labels: &[&str], downloaded: bool) -> CatalogModel {
        CatalogModel {
            id: id.to_string(),
            recipe: recipe.to_string(),
            labels: labels.iter().map(|s| s.to_string()).collect(),
            downloaded,
            size_gb: None,
            checkpoint: String::new(),
            ..Default::default()
        }
    }

    fn installed(recipe: &str, backend: &str, devices: &[&str]) -> InstalledBackend {
        InstalledBackend {
            recipe: recipe.to_string(),
            backend: backend.to_string(),
            devices: devices.iter().map(|s| s.to_string()).collect(),
            state: "installed".to_string(),
            ..Default::default()
        }
    }

    fn not_installed(recipe: &str, backend: &str, devices: &[&str]) -> InstalledBackend {
        InstalledBackend {
            recipe: recipe.to_string(),
            backend: backend.to_string(),
            devices: devices.iter().map(|s| s.to_string()).collect(),
            state: "installable".to_string(),
            ..Default::default()
        }
    }

    fn empty_catalog(
        models: Vec<CatalogModel>,
        backends: Vec<InstalledBackend>,
    ) -> LemonadeServerCatalog {
        LemonadeServerCatalog {
            base_url: String::new(),
            models,
            backends,
            loaded: vec![],
            processor: String::new(),
            memory_gb: 0.0,
            ..Default::default()
        }
    }

    // ── Unit tests ────────────────────────────────────────────────────────────

    #[test]
    fn test_downloaded_models_with_label_only_returns_downloaded() {
        let catalog = empty_catalog(
            vec![
                make_model("embed-flm", "flm", &["embeddings"], true),
                make_model("embed-gguf", "llamacpp", &["embeddings"], false), // not downloaded
                make_model("kokoro-v1", "kokoro", &["tts"], true),
            ],
            vec![],
        );

        let embeds = catalog.downloaded_models_with_label("embeddings");
        assert_eq!(embeds.len(), 1);
        assert_eq!(embeds[0].id, "embed-flm");

        let tts = catalog.downloaded_models_with_label("tts");
        assert_eq!(tts.len(), 1);
        assert_eq!(tts[0].id, "kokoro-v1");

        let none = catalog.downloaded_models_with_label("reranking");
        assert!(none.is_empty());
    }

    #[test]
    fn test_downloaded_models_with_recipe_only_returns_downloaded() {
        let catalog = empty_catalog(
            vec![
                make_model("llm-gguf", "llamacpp", &["reasoning"], true),
                make_model("tts-cpu", "kokoro", &["tts"], false), // not downloaded
                make_model("embed-flm", "flm", &["embeddings"], true),
            ],
            vec![],
        );

        let llamacpp = catalog.downloaded_models_with_recipe("llamacpp");
        assert_eq!(llamacpp.len(), 1);
        assert_eq!(llamacpp[0].id, "llm-gguf");

        let kokoro = catalog.downloaded_models_with_recipe("kokoro");
        assert!(kokoro.is_empty(), "Not downloaded, so should be excluded");
    }

    #[test]
    fn test_has_installed_backend_checks_state() {
        let catalog = empty_catalog(
            vec![],
            vec![
                installed("flm", "npu", &["amd_npu"]),
                not_installed("llamacpp", "rocm", &["amd_igpu"]),
            ],
        );

        assert!(catalog.has_installed_backend("flm", "npu"));
        assert!(!catalog.has_installed_backend("llamacpp", "rocm")); // installable only
        assert!(!catalog.has_installed_backend("whispercpp", "vulkan")); // not present
    }

    #[test]
    fn test_has_npu_derives_from_backends() {
        let with_npu = empty_catalog(vec![], vec![installed("flm", "npu", &["amd_npu"])]);
        assert!(with_npu.has_npu());
        assert!(!with_npu.has_gpu());

        let no_npu = empty_catalog(vec![], vec![not_installed("flm", "npu", &["amd_npu"])]);
        assert!(!no_npu.has_npu()); // installable, not installed
    }

    #[test]
    fn test_has_gpu_derives_from_backends() {
        let with_gpu = empty_catalog(vec![], vec![installed("llamacpp", "rocm", &["amd_igpu"])]);
        assert!(with_gpu.has_gpu());
        assert!(!with_gpu.has_npu());

        let no_gpu = empty_catalog(vec![], vec![installed("flm", "npu", &["amd_npu"])]);
        assert!(!no_gpu.has_gpu());
    }

    #[test]
    fn test_is_model_loaded() {
        let catalog = LemonadeServerCatalog {
            base_url: String::new(),
            models: vec![],
            backends: vec![],
            loaded: vec![LoadedModel {
                model_name: "embed-gemma-300m-FLM".to_string(),
                recipe: "flm".to_string(),
                device: "npu".to_string(),
                model_type: "embedding".to_string(),
                backend_url: String::new(),
                ..Default::default()
            }],
            processor: String::new(),
            memory_gb: 0.0,
            ..Default::default()
        };

        assert!(catalog.is_model_loaded("embed-gemma-300m-FLM"));
        assert!(!catalog.is_model_loaded("kokoro-v1"));
    }

    #[tokio::test]
    async fn partial_discovery_keeps_optional_failure_and_propagates_auth() {
        for (status, body, expected) in [
            ("503 Service Unavailable", r#"{"error":"warming"}"#, "503"),
            ("200 OK", r#"{"status":"ok"}"#, "health"),
            (
                "200 OK",
                r#"{"status":"degraded","all_models_loaded":[{"model_name":"tool-model"}],"max_models":{"llm":1}}"#,
                "health",
            ),
        ] {
            let catalog = check_discovery(status, body).await;
            assert!(
                catalog
                    .diagnostics
                    .health
                    .as_deref()
                    .is_some_and(|error| error.contains(expected))
            );
            assert_eq!(catalog.diagnostics.capture_policy, Default::default());
        }
    }

    #[tokio::test]
    async fn discovery_reports_usage_even_with_telemetry_off() {
        let catalog = check_discovery("200 OK", r#"{"status":"ok","all_models_loaded":[],"telemetry":{"enabled":false,"usage_log":{"enabled":true}}}"#).await;
        assert!(catalog.diagnostics.health.is_none());
        assert_eq!(catalog.diagnostics.capture_policy.telemetry, Some(false));
        assert_eq!(catalog.diagnostics.capture_policy.usage_log, Some(true));
    }

    type Reply = (&'static str, &'static str);

    const MISSING: Reply = ("404 Not Found", "{}");

    // Sanitized 2026.50.10 responses. Discovery reports a million-token
    // capability, not a request to reserve a million tokens of KV.
    #[tokio::test]
    async fn projected_artifact_and_device_evidence_comes_from_discovery_for_gufo() {
        use crate::lemonade::{
            Capability, ModelSelector, chat_selection::ChatProfiles, selector::Fit,
        };
        use crate::routing_policy::ManualRoutingPreference::Performance;

        let models = (
            "200 OK",
            r#"{"data":[{
                "id":"Qwen4-35B-A3B-Gufo","recipe":"gufo","downloaded":true,
                "labels":["chat","reasoning","tool-calling","vision","mtp"],
                "checkpoint":"unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL",
                "checkpoints":{"main":"unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL",
                               "mmproj":"unsloth/Qwen4-35B-A3B-GGUF:mmproj-BF16.gguf"},
                "size":34.6,"context_length":1048576,"max_context_window":1048576,"recipe_options":{}
            }]}"#,
        );
        let system = (
            "200 OK",
            r#"{"Physical Memory":"125.08 GB","devices":{
                "cpu":{"available":true},"amd_npu":{"available":true,"family":"XDNA2"},
                "amd_gpu":[{"family":"gfx1151","available":true,"integrated":true,
                            "vram_gb":0.5,"virtual_mem_gb":124.0}]},
                "recipes":{"gufo":{"backends":{"rocm":{"devices":["amd_gpu"],"state":"installed"}}}}
            }"#,
        );
        let catalog = discover_with_replies(models, system, MISSING)
            .await
            .unwrap();
        let mut cfg = crate::AppConfig::default();
        cfg.chat.routing_preference = Some(Performance);
        let id = "Qwen4-35B-A3B-Gufo";
        let logical = catalog
            .logical_id_for(Capability::TextGeneration, id)
            .unwrap();
        assert_eq!(logical.as_str(), "Qwen4-35B-A3B");
        for profiles in [
            ChatProfiles::from_catalog(&catalog, &cfg),
            ChatProfiles::for_logical(&catalog, &cfg, Some(&logical), &[], false),
        ] {
            let selection = profiles.resolve(Performance, &cfg.chat);
            let profile = selection.profile.expect(selection.reason);
            assert_eq!(profile.model, id);
            assert_eq!(profile.backend(), "rocm");
            assert_eq!(profile.fit, Fit::Estimated);
            assert_eq!(profiles.preview(&cfg.chat).profile, Some(profile));
            let selector = ModelSelector::new(&catalog, &cfg.models, &cfg.embedding);
            assert_eq!(
                profile
                    .selected_model(&selector)
                    .unwrap()
                    .load_opts
                    .ctx_size,
                None
            );
        }

        // Even when requested explicitly, a universal KV estimate cannot
        // establish that this architecture and cache format won't fit.
        cfg.models
            .load_params
            .entry(id.into())
            .or_default()
            .ctx_size = Some(1_048_576);
        let profiles = ChatProfiles::for_logical(&catalog, &cfg, Some(&logical), &[], false);
        let selected = profiles.resolve(Performance, &cfg.chat);
        let profile = selected.profile.expect(selected.reason);
        assert_eq!(profile.fit, Fit::Unknown);
        assert!(profiles.insufficient_capacity().is_empty());
        let selector = ModelSelector::new(&catalog, &cfg.models, &cfg.embedding);
        let model = profile.selected_model(&selector).unwrap();
        assert_eq!(model.load_opts.ctx_size, Some(1_048_576));
    }

    #[tokio::test]
    async fn projected_artifact_and_device_evidence_comes_from_discovery() {
        let models = (
            "200 OK",
            r#"{"data":[
            {"id":"user.main","recipe":"llamacpp","labels":["chat"],"source":"huggingface",
             "registry_source":"huggingface","downloaded":true,"size":5.97,
             "checkpoints":{"main":"unsloth/gemma-4-E4B-it-GGUF:Q4_K_M","mmproj":"projector"},
             "min_resident_gb":6.8,"context_length":4096,"max_context_window":32768,
             "recipe_options":{"ctx_size":4096}},
            {"id":"router","recipe":"llamacpp","labels":["chat"],"routing":{"version":1}},
            {"id":"other","recipe":"llamacpp","labels":["chat"],"components":["user.main"]}
        ]}"#,
        );
        let system = (
            "200 OK",
            r#"{
            "Physical Memory":"64 GB",
            "devices":{"nvidia_gpu":[{"name":"fixture","available":true,"vram_gb":12.0,"integrated":false}]},
            "recipes":{"llamacpp":{"backends":{
                "cpu":{"devices":["cpu"],"state":"installed"},
                "vulkan":{"devices":["nvidia_gpu"],"state":"installable"},
                "cuda":{"devices":["nvidia_gpu"],"state":"installed"}
            }}}
        }"#,
        );
        let catalog = discover_with_replies(models, system, MISSING)
            .await
            .unwrap();
        let choices = catalog.logical_models(crate::lemonade::Capability::TextGeneration);
        assert_eq!(choices.len(), 1);
        assert_eq!(choices[0].id.as_str(), "gemma-4-E4B-it");
        assert_eq!(choices[0].candidates.len(), 1);
        let candidate = &choices[0].candidates[0];
        let row = candidate.model;
        assert_eq!(row.id, "user.main");
        assert_eq!(row.source.as_deref(), Some("huggingface"));
        assert_eq!(row.registry_source.as_deref(), Some("huggingface"));
        assert_eq!(row.checkpoints["mmproj"], "projector");
        assert_eq!(row.size_gb, Some(5.97));
        assert_eq!(row.min_resident_gb, Some(6.8));
        assert_eq!(row.context_length, Some(4096));
        assert_eq!(row.max_context_window, Some(32768));
        assert_eq!(row.recipe_options["ctx_size"], 4096);
        assert_eq!(candidate.backends().count(), 3);
        assert_eq!(
            candidate.assess("vulkan").backend_state,
            BackendState::Installable
        );
        assert_eq!(catalog.memory_gb, 64.);
        assert_eq!(
            catalog
                .topology()
                .device_inventory()
                .next()
                .unwrap()
                .1
                .vram_gb,
            Some(12.)
        );
    }

    #[tokio::test]
    async fn cold_discovery_keeps_builtin_models_without_optional_endpoints() {
        let models = (
            "200 OK",
            r#"{"data":[{"id":"cold-model","recipe":"llamacpp","downloaded":false}]}"#,
        );
        let catalog = discover_with_replies(models, MISSING, MISSING)
            .await
            .unwrap();
        assert_eq!(catalog.models.len(), 1);
        assert_eq!(catalog.models[0].id, "cold-model");
        assert!(!catalog.models[0].downloaded);
        assert!(catalog.backends.is_empty());
        assert!(catalog.processor.is_empty());
        assert_eq!(catalog.memory_gb, 0.0);
        assert!(catalog.loaded.is_empty());
        assert!(catalog.health_status.is_none());
        assert!(catalog.diagnostics.system_info.unwrap().contains("404"));
        assert!(catalog.diagnostics.health.unwrap().contains("404"));
    }

    #[tokio::test]
    async fn discovery_requires_models_even_when_optional_endpoints_succeed() {
        let error = discover_with_replies(
            ("503 Service Unavailable", "{}"),
            ("200 OK", "{}"),
            ("200 OK", r#"{"status":"ok","all_models_loaded":[]}"#),
        )
        .await
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("/models?show_all=true"), "{message}");
        assert!(message.contains("503"), "{message}");
    }

    async fn discover_with_replies(
        models: Reply,
        system_info: Reply,
        health: Reply,
    ) -> Result<LemonadeServerCatalog> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut paths = Vec::new();
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buffer = [0_u8; 1024];
                loop {
                    let read = socket.read(&mut buffer).await.unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&buffer[..read]);
                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8(request).unwrap();
                assert!(
                    request.contains("authorization: Bearer test-key")
                        || request.contains("Authorization: Bearer test-key")
                );
                let mut parts = request.split_whitespace();
                assert_eq!(
                    parts.next(),
                    Some("GET"),
                    "discovery never mutates the runtime"
                );
                let path = parts.next().unwrap().to_owned();
                paths.push(path.clone());
                let (status, body) = match path.as_str() {
                    "/v1/models?show_all=true" => models,
                    "/v1/system-info" => system_info,
                    "/v1/health" => health,
                    _ => panic!("unexpected path {path}"),
                };
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            paths
        });
        let connection = Arc::new(
            LemonadeConnection::with_credentials(
                &format!("http://{address}"),
                super::super::LemonadeOwnership::External,
                Some("test-key".into()),
                None,
                super::super::LemonadeTimeouts::default(),
            )
            .unwrap(),
        );
        let result = LemonadeServerCatalog::discover_with_connection(connection).await;
        let mut paths = tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .expect("discovery should request all three endpoints")
            .unwrap();
        paths.sort();
        assert_eq!(
            paths,
            ["/v1/health", "/v1/models?show_all=true", "/v1/system-info"]
        );
        let catalog = result?;
        assert_eq!(
            catalog.topology().server().api_base(),
            format!("http://{address}/v1")
        );
        Ok(catalog)
    }

    async fn check_discovery(status: &'static str, body: &'static str) -> LemonadeServerCatalog {
        let models = (
            "200 OK",
            r#"{"data":[{"id":"tool-model","recipe":"llamacpp","labels":["tool-calling","reasoning"],"downloaded":true,"max_context_window":8192,"future_field":true}],"unknown":1}"#,
        );
        let system_info = (
            "200 OK",
            r#"{"Physical Memory":"32.5 GB","cpu":{"name":"Test CPU"},"devices":{"cpu":{"available":true},"amd_gpu":[{"available":true,"family":"gfx1151","integrated":true,"pci_bus_id":"0000:c3:00.0"}],"amd_npu":{"available":true,"family":"XDNA2"}},"recipes":{"next":{"display_name":"Future","modality":"Text","supported_modes":["chat",null],"order":8,"selectable_backend":true,"uses_ctx_size":false,"slot_policy":"exclusive_host","options":[{"name":"next_backend"}],"default_backend":"fast","backends":{"fast":{"state":"installable","description":"New engine","message":"Install first","action":"do not run"}}}},"future_field":true}"#,
        );
        let catalog = discover_with_replies(models, system_info, (status, body))
            .await
            .unwrap();
        assert_eq!(catalog.memory_gb, 32.5);
        assert_eq!(catalog.models.len(), 1);
        assert!(catalog.models[0].downloaded);
        assert!(catalog.models[0].supports_tool_calling());
        assert_eq!(catalog.models[0].max_context_window, Some(8192));
        assert_eq!(catalog.processor, "Test CPU");
        let recipe = &catalog.recipes["next"];
        assert_eq!(recipe.display_name, "Future");
        assert_eq!(recipe.modality, "Text");
        assert_eq!(recipe.supported_modes, ["chat"]);
        assert_eq!(recipe.order, Some(8));
        assert_eq!(recipe.default_backend.as_deref(), Some("fast"));
        assert_eq!(recipe.selectable_backend, Some(true));
        assert_eq!(recipe.uses_ctx_size, Some(false));
        assert_eq!(recipe.slot_policy.as_deref(), Some("exclusive_host"));
        assert_eq!(recipe.options, ["next_backend"]);
        assert_eq!(catalog.backends[0].description, "New engine");
        assert_eq!(catalog.backends[0].message, "Install first");
        assert!(!catalog.has_ready_backend("next", "fast"));
        assert!(catalog.amd_devices.has_xdna());
        assert!(catalog.amd_devices.gpus[0].available);
        assert_eq!(catalog.amd_devices.gpus[0].family, "gfx1151");
        assert!(
            !catalog.has_npu() && !catalog.has_gpu(),
            "no engines are installed"
        );
        assert!(catalog.loaded.is_empty());
        assert!(catalog.max_models.is_empty());
        assert!(catalog.diagnostics.system_info.is_none());
        let topology = catalog.topology();
        assert_eq!(
            topology.ownership(),
            Some(super::super::LemonadeOwnership::External)
        );
        assert_eq!(
            topology.devices().len(),
            3,
            "inventory is independent of engine install or health"
        );
        assert!(topology.devices().into_iter().all(|device| {
            device.fabric.is_some_and(|fabric| {
                fabric.memory == super::super::topology::MemoryFabric::HostRam
            })
        }));
        catalog
    }

    // ── Integration test (requires running Lemonade Server) ───────────────────

    #[tokio::test]
    async fn test_catalog_discover() {
        let url = require_integration_url!();
        let catalog = LemonadeServerCatalog::discover(&url).await.unwrap();

        assert!(
            !catalog.models.is_empty(),
            "Catalog must contain at least one model"
        );

        assert!(
            catalog
                .models
                .iter()
                .all(|model| !model.id.trim().is_empty()),
            "Every catalog model must have an ID"
        );
    }
}
