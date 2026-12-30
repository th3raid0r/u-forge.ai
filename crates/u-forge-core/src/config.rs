//! Desktop configuration and migration of per-user TOML profiles.
//!
//! [`AppConfig`] projects the active settings, not both backend profiles.
//! Model and device permissions constrain selection; distinct devices can
//! still compete for memory and require serialized execution.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::ai::embeddings::QwenProfile;
use crate::lemonade::load::ModelLoadOptions;

#[cfg(test)]
#[path = "config/routing_tests.rs"]
mod routing_tests;

#[path = "config/backend.rs"]
mod backend;
#[path = "config/backend_file.rs"]
mod backend_file;
#[path = "config/logical.rs"]
mod logical;
#[path = "config/sampling.rs"]
mod sampling;
use crate::lemonade::catalog::LogicalModelId;
pub use logical::{ChatBackend, ChatPicker, LegacyModelSlot, LogicalModels};
pub use sampling::{LegacySampling, SamplingOverrides, SamplingProfiles};
#[cfg(test)]
#[path = "config/backend_tests.rs"]
mod backend_tests;
#[cfg(test)]
#[path = "config/logical_tests.rs"]
mod logical_tests;
pub use backend::{
    AutoChat, BackendChat, BackendProfile, BackendProfiles, BackendSelections, BackgroundIndexing,
    ChatLineup, ExactSelection, ExecutionTarget, RemoteChat, SearchAdmission, WorkloadPlan,
};

const DEFAULTS_REVISION: u32 = 4;
const STARTER: &str = "example_data/asterion";

/// Canonical per-user paths used by the desktop application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserPaths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub config_file: PathBuf,
    pub defaults_dir: PathBuf,
    pub db_dir: PathBuf,
}

impl UserPaths {
    /// Resolve the XDG bases. Relative XDG values are invalid and therefore
    /// fall back to the corresponding directory below an absolute `$HOME`.
    pub fn discover() -> Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| anyhow!("cannot determine an absolute HOME for u-forge user data"))?;
        let config_base =
            absolute_env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        let data_base =
            absolute_env_path("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"));
        let cache_base = absolute_env_path("XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache"));
        Ok(Self::from_bases(config_base, data_base, cache_base))
    }

    fn from_bases(config_base: PathBuf, data_base: PathBuf, cache_base: PathBuf) -> Self {
        let config_dir = config_base.join("u-forge");
        let data_dir = data_base.join("u-forge");
        let cache_dir = cache_base.join("u-forge");
        Self {
            config_file: config_dir.join("u-forge.toml"),
            defaults_dir: data_dir.join("defaults"),
            db_dir: data_dir.join("db"),
            config_dir,
            data_dir,
            cache_dir,
        }
    }

    fn initialize(&self, packaged_defaults: &Path) -> Result<()> {
        if !packaged_defaults.is_dir() {
            bail!(
                "packaged defaults directory is missing: {}",
                packaged_defaults.display()
            );
        }
        std::fs::create_dir_all(&self.config_dir)
            .with_context(|| format!("creating {}", self.config_dir.display()))?;
        std::fs::create_dir_all(&self.data_dir)
            .with_context(|| format!("creating {}", self.data_dir.display()))?;
        std::fs::create_dir_all(self.cache_dir.join("lemonade"))
            .with_context(|| format!("creating {}", self.cache_dir.display()))?;

        self.seed_defaults(packaged_defaults)?;
        if !self.config_file.exists() {
            self.write_config_template(packaged_defaults)?;
        }
        Ok(())
    }

    fn seed_defaults(&self, packaged_defaults: &Path) -> Result<()> {
        let marker = self.data_dir.join(".defaults-revision");
        let revision = if marker.try_exists()? {
            let revision = std::fs::read_to_string(&marker)
                .with_context(|| format!("reading {}", marker.display()))?
                .trim()
                .parse::<u32>()
                .with_context(|| format!("parsing {}", marker.display()))?;
            if revision > DEFAULTS_REVISION {
                bail!(
                    "user defaults revision {revision} is newer than supported revision {DEFAULTS_REVISION}"
                );
            }
            if revision == 0 {
                bail!("no defaults migration is defined from revision {revision}");
            }
            revision
        } else {
            0
        };

        // Revision 3 introduced the demo. Revision 4 adds independent, versioned
        // rules. After seeding, restore missing directories, not individual files:
        // a user may have edited or removed parts of their copy.
        let demo = self.defaults_dir.join(STARTER);
        if revision < 3 && demo.try_exists()? {
            copy_missing_tree(&packaged_defaults.join(STARTER), &demo)?;
        } else {
            seed_directory(&packaged_defaults.join(STARTER), &demo)?;
        }
        seed_directory(
            &DataConfig::schema_in(packaged_defaults),
            &DataConfig::schema_in(&self.defaults_dir),
        )?;
        if revision != DEFAULTS_REVISION {
            atomic_write(&marker, format!("{DEFAULTS_REVISION}\n").as_bytes())?;
        }
        Ok(())
    }

    fn write_config_template(&self, packaged_defaults: &Path) -> Result<()> {
        use toml_edit::value;

        let _lock = lock_profile(&self.config_file)?;
        if self.config_file.try_exists()? {
            return Ok(());
        }
        let template = packaged_defaults.join("config/u-forge.toml");
        let text = std::fs::read_to_string(&template)
            .with_context(|| format!("reading config template {}", template.display()))?;
        let mut document = text
            .parse::<toml_edit::DocumentMut>()
            .with_context(|| format!("parsing config template {}", template.display()))?;
        document["storage"]["db_path"] = value(path_text(&self.db_dir));
        document["data"]["schema_dir"] =
            value(path_text(&DataConfig::schema_in(&self.defaults_dir)));
        // Populate the same defaulted profile fields as Backend Save, without
        // running the legacy importer or requiring a server.
        let config = AppConfig::parse_profile(&document.to_string())?;
        config.patch_profiles(&mut document, &config.backend_profiles())?;
        atomic_write(&self.config_file, document.to_string().as_bytes())
    }
}

fn absolute_env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

// A failed or interrupted copy must not leave a directory that looks seeded.
fn seed_directory(source: &Path, destination: &Path) -> Result<()> {
    if destination.try_exists()? {
        return Ok(());
    }
    let parent = destination.parent().context("missing defaults directory")?;
    std::fs::create_dir_all(parent)?;
    let staging = tempfile::tempdir_in(parent)?;
    copy_missing_tree(source, staging.path())?;
    if let Err(error) = std::fs::rename(staging.path(), destination)
        && !destination.is_dir()
    {
        return Err(error).with_context(|| format!("seeding {}", destination.display()));
    }
    Ok(())
}

fn copy_missing_tree(source: &Path, destination: &Path) -> Result<()> {
    std::fs::create_dir_all(destination)
        .with_context(|| format!("creating {}", destination.display()))?;
    for entry in
        std::fs::read_dir(source).with_context(|| format!("reading {}", source.display()))?
    {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_missing_tree(&entry.path(), &target)?;
        } else if !target.exists() {
            let bytes = std::fs::read(entry.path())?;
            atomic_write(&target, &bytes)?;
        }
    }
    Ok(())
}

/// Serialize profile read/modify/replace across cooperating processes. Keep
/// the sidecar permanently: locking the replaced TOML inode (or removing this
/// file at unlock) would let another writer lock a different inode.
pub(crate) fn lock_profile(path: &Path) -> Result<std::fs::File> {
    let file = open_profile_lock(path)?;
    file.lock()
        .with_context(|| format!("locking profile {}", path.display()))?;
    Ok(file)
}

#[cfg(target_os = "linux")]
#[derive(Debug, thiserror::Error)]
#[error("the profile is busy with another writer; retry the mode change")]
pub(crate) struct ProfileBusy;

#[cfg(target_os = "linux")]
pub(crate) fn try_lock_profile(path: &Path) -> Result<std::fs::File> {
    let file = open_profile_lock(path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(ProfileBusy.into()),
        Err(std::fs::TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("locking profile {}", path.display()))
        }
    }
}

fn open_profile_lock(path: &Path) -> Result<std::fs::File> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut lock_path = path.as_os_str().to_owned();
    lock_path.push(".lock");
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("opening profile lock for {}", path.display()))
}

fn read_profile_or_empty(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error).with_context(|| format!("reading profile {}", path.display())),
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow!("path has no parent: {}", path.display()))?;
    std::fs::create_dir_all(parent)?;
    let temp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("u-forge"),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, path)?;
    Ok(())
}

/// Only synchronize omissions inside a strictly decoded, fully owned profile.
fn merge_item(target: &mut toml_edit::Item, source: &toml_edit::Item, sync: bool) {
    if let (Some(table), Some(desired)) = (target.as_table_like_mut(), source.as_table_like()) {
        if sync {
            let removed: Vec<_> = table
                .iter()
                .filter(|(key, _)| !desired.contains_key(key))
                .map(|(key, _)| key.to_owned())
                .collect();
            for key in removed {
                table.remove(&key);
            }
        }
        for (key, value) in desired.iter() {
            if let Some(item) = table.get_mut(key) {
                merge_item(item, value, sync);
            } else {
                table.insert(key, value.clone());
            }
        }
        return;
    }
    let decor = target.as_value().map(|value| value.decor().clone());
    *target = source.clone();
    if let (Some(decor), Some(value)) = (decor, target.as_value_mut()) {
        *value.decor_mut() = decor;
    }
}

/// Lemonade Server runtime settings managed by u-forge for its owned server.
///
/// Corresponds to the `[lemonade]` section of `u-forge.toml`. External
/// Lemonade processes remain operator-owned and are never mutated implicitly.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LemonadeConfig {
    /// Maximum simultaneously loaded models per model type.
    ///
    /// Three permits the standard CPU/GPU embedding model, optional NPU
    /// embedding model, and high-quality embedding model to remain resident.
    #[serde(default = "LemonadeConfig::default_max_loaded_models")]
    pub max_loaded_models: usize,

    /// Whether one-time hardware-derived defaults have been persisted.
    /// Missing values are treated as initialized so existing profiles are not
    /// silently rewritten; the packaged first-run template opts in explicitly.
    #[serde(default = "default_true")]
    pub hardware_profile_initialized: bool,
}

impl LemonadeConfig {
    pub const fn default_max_loaded_models() -> usize {
        // Match the packaged profile: standard and HQ can coexist.
        2
    }
}

impl Default for LemonadeConfig {
    fn default() -> Self {
        Self {
            max_loaded_models: Self::default_max_loaded_models(),
            hardware_profile_initialized: true,
        }
    }
}

// ── EmbeddingDeviceConfig ─────────────────────────────────────────────────────

/// Which logical device a llama.cpp-backed lane may use.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LlamaCppDevice {
    /// Application policy only. Never sent as a Lemonade backend.
    Auto,
    Disabled,
    #[default]
    Cpu,
    Gpu,
}

/// Per-lane embedding policy. FLM/NPU is independent from the single
/// llama.cpp device because the recipes have distinct model identities.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingLaneConfig {
    #[serde(default)]
    pub npu_enabled: bool,
    #[serde(default)]
    pub llamacpp_device: LlamaCppDevice,
}

impl Default for EmbeddingLaneConfig {
    fn default() -> Self {
        Self {
            npu_enabled: false,
            llamacpp_device: LlamaCppDevice::Cpu,
        }
    }
}

fn default_hq_lane() -> EmbeddingLaneConfig {
    // The feature is opt-in. An omitted lane must not disable it a second time.
    EmbeddingLaneConfig {
        npu_enabled: false,
        llamacpp_device: LlamaCppDevice::Gpu,
    }
}

/// Per-device settings for the embedding subsystem.
///
/// Corresponds to the `[embedding]` section of `u-forge.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingDeviceConfig {
    /// Legacy NPU flag inherited by Standard when neither lane is specified.
    #[serde(default = "default_true", skip_serializing)]
    pub npu_enabled: bool,

    /// Legacy whole-subsystem GPU flag, retained only for config migration.
    #[serde(default = "default_true", skip_serializing)]
    pub gpu_enabled: bool,

    /// The native CPU pilot still checks this veto independently of the lane.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub cpu_enabled: bool,

    /// Exact model requested for the native CPU routing pilot only. Absent
    /// means chat-only in that cohort; ordinary routing ignores this key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_cpu_standard_model: Option<String>,

    /// Standard embedding lane.
    #[serde(default)]
    pub standard: EmbeddingLaneConfig,

    /// High-quality embedding lane.
    #[serde(default = "default_hq_lane")]
    pub high_quality: EmbeddingLaneConfig,

    /// Allow a separate high-quality index alongside Standard.
    #[serde(default)]
    pub high_quality_embedding: bool,

    /// Legacy NPU dispatch weight. Not a routing mode or permission to use a device.
    #[serde(
        default = "default_npu_weight",
        skip_serializing_if = "is_default_npu_weight"
    )]
    pub npu_weight: u32,

    /// Legacy GPU dispatch weight. Ignored by manual retrieval.
    #[serde(
        default = "default_gpu_weight",
        skip_serializing_if = "is_default_gpu_weight"
    )]
    pub gpu_weight: u32,

    /// Legacy CPU dispatch weight. Ignored by manual retrieval.
    #[serde(
        default = "default_cpu_weight",
        skip_serializing_if = "is_default_cpu_weight"
    )]
    pub cpu_weight: u32,
}

impl Default for EmbeddingDeviceConfig {
    fn default() -> Self {
        Self {
            npu_enabled: true,
            gpu_enabled: true,
            cpu_enabled: true,
            native_cpu_standard_model: None,
            standard: EmbeddingLaneConfig::default(),
            high_quality: default_hq_lane(),
            high_quality_embedding: false,
            npu_weight: default_npu_weight(),
            gpu_weight: default_gpu_weight(),
            cpu_weight: default_cpu_weight(),
        }
    }
}

/// Device policy for the cross-encoder reranking lane.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RerankingConfig {
    #[serde(default)]
    pub llamacpp_device: LlamaCppDevice,
}

impl Default for RerankingConfig {
    fn default() -> Self {
        Self {
            llamacpp_device: LlamaCppDevice::Cpu,
        }
    }
}

// ── ModelLoadParams ───────────────────────────────────────────────────────────

/// Per-model load parameters stored in `u-forge.toml` under `[models.load_params]`.
///
/// All fields are optional; unset fields fall back to server defaults.
///
/// # Example TOML
///
/// ```toml
/// [models.load_params]
/// "embed-gemma-300m-FLM"    = { ctx_size = 2048 }
/// "bge-reranker-v2-m3-GGUF" = { ctx_size = 8192, batch_size = 512, ubatch_size = 512 }
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelLoadParams {
    /// Context window size in tokens passed to `POST /api/v1/load`.
    pub ctx_size: Option<usize>,

    /// Physical batch size for prompt processing (`--batch-size`).
    ///
    /// Applies only to llamacpp GGUF models.
    pub batch_size: Option<usize>,

    /// Micro-batch size (`--ubatch-size`).
    ///
    /// Ordinary Assistant loads leave this to the backend unless explicitly
    /// set. Other loads retain the legacy default of matching `ctx_size`.
    pub ubatch_size: Option<usize>,

    /// Additional safe arguments forwarded to llama-server.
    pub llamacpp_args: Option<String>,
}

// ── ModelConfig ───────────────────────────────────────────────────────────────

/// Preferred implementation for logical GPU lanes.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum GpuRuntimePreference {
    #[default]
    Vendor,
    Vulkan,
}

/// Infer the one supported GPU vendor from Lemonade's llama.cpp backend and
/// device inventory. Device IDs win over backend names so an AMD/NVIDIA system
/// that currently exposes only Vulkan still retains its native preference.
fn reported_vendor_gpu_backend(
    catalog: &crate::lemonade::LemonadeServerCatalog,
) -> Option<&'static str> {
    let candidates = catalog
        .backends
        .iter()
        .filter(|candidate| {
            candidate.recipe == "llamacpp" && candidate.lifecycle_state().is_setup_candidate()
        })
        .collect::<Vec<_>>();
    let has_device = |vendor: &str| {
        candidates.iter().any(|candidate| {
            candidate
                .devices
                .iter()
                .any(|device| device.to_ascii_lowercase().contains(vendor))
        })
    };
    let has_backend = |backend: &str| {
        candidates
            .iter()
            .any(|candidate| candidate.backend == backend)
    };

    if has_device("nvidia") {
        Some("cuda")
    } else if has_device("amd") {
        Some("rocm")
    } else if has_device("apple") {
        Some("metal")
    } else if has_backend("cuda") && !has_backend("rocm") {
        Some("cuda")
    } else if has_backend("rocm") && !has_backend("cuda") {
        Some("rocm")
    } else if has_backend("metal") {
        Some("metal")
    } else {
        None
    }
}

/// Model-level settings, primarily per-model load-parameter overrides.
///
/// Corresponds to the `[models]` section of `u-forge.toml`.
///
/// Built-in defaults cover the preferred Lemonade catalog models. Additional
/// entries under `[models.load_params]` configure models without recompiling.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    /// Per-model load parameters (ctx window, batch sizes).
    ///
    /// Keys are the exact model IDs reported by Lemonade Server.
    #[serde(default = "default_model_load_params")]
    pub load_params: BTreeMap<String, ModelLoadParams>,

    /// HQ embedding registrations eligible for automatic selection.
    /// Both Qwen variants also remain HQ-only when explicitly selected.
    #[serde(default = "default_hq_embedding_models")]
    pub high_quality_embedding_models: Vec<String>,

    /// Legacy backend order, read for migration but no longer persisted.
    #[serde(default = "default_llamacpp_backend_preference", skip_serializing)]
    pub llamacpp_backend_preference: Vec<String>,

    /// GPU runtime policy used whenever a lane targets the logical GPU.
    #[serde(default)]
    pub default_gpu_runtime: GpuRuntimePreference,

    /// Preference list for embedding models.  First downloaded match wins.
    ///
    /// When empty (user has not overridden), any downloaded model with the
    /// `"embeddings"` label is eligible; the list only controls ordering.
    #[serde(default = "default_embedding_model_preferences")]
    pub embedding_model_preferences: Vec<String>,

    /// Preference list for reranker models.
    #[serde(default = "default_reranker_model_preferences")]
    pub reranker_model_preferences: Vec<String>,

    /// Preference list for STT models.
    #[serde(default = "default_stt_model_preferences")]
    pub stt_model_preferences: Vec<String>,

    /// Optional tie-breaker for runnable models under unpinned Auto only.
    #[serde(default)]
    pub chat_lineup: ChatLineup,

    /// Preference list for LLM models.
    #[serde(default = "default_llm_model_preferences")]
    pub llm_model_preferences: Vec<String>,

    /// Preference list for TTS models.
    #[serde(default = "default_tts_model_preferences")]
    pub tts_model_preferences: Vec<String>,
}

impl ModelConfig {
    /// Both Qwen registrations belong to HQ regardless of Auto preferences.
    pub fn is_high_quality_embedding(&self, id: &str) -> bool {
        QwenProfile::for_model(id).is_some()
            || self
                .high_quality_embedding_models
                .iter()
                .any(|model| model == id)
    }

    /// Ordered GPU backends for setup and activation. Vendor mode prefers a
    /// native runtime and permits Vulkan fallback; Vulkan mode is explicit.
    pub fn gpu_backend_preference(
        &self,
        catalog: &crate::lemonade::LemonadeServerCatalog,
    ) -> Vec<String> {
        match self.default_gpu_runtime {
            GpuRuntimePreference::Vendor => reported_vendor_gpu_backend(catalog)
                .into_iter()
                .chain(std::iter::once("vulkan"))
                .map(String::from)
                .collect(),
            GpuRuntimePreference::Vulkan => vec!["vulkan".to_string()],
        }
    }

    /// Build a [`ModelLoadOptions`] for `model_id` from the configured params.
    ///
    /// Returns an all-`None` (server-default) `ModelLoadOptions` when the
    /// model is not listed in `[models.load_params]`.
    pub fn load_options_for(&self, model_id: &str) -> ModelLoadOptions {
        match self.load_params.get(model_id) {
            Some(p) => ModelLoadOptions {
                ctx_size: p.ctx_size,
                batch_size: p.batch_size,
                ubatch_size: p.ubatch_size,
                llamacpp_args: p.llamacpp_args.clone(),
                ..Default::default()
            },
            None => ModelLoadOptions::default(),
        }
    }

    /// Return the configured context-window size for `model_id`.
    ///
    /// Falls back to [`DEFAULT_EMBEDDING_CONTEXT_TOKENS`](crate::DEFAULT_EMBEDDING_CONTEXT_TOKENS)
    /// when the model is not listed or its `ctx_size` is unset.
    pub fn ctx_size_for(&self, model_id: &str) -> usize {
        self.load_params
            .get(model_id)
            .and_then(|p| p.ctx_size)
            .unwrap_or(crate::DEFAULT_EMBEDDING_CONTEXT_TOKENS)
    }
}

impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            load_params: default_model_load_params(),
            high_quality_embedding_models: default_hq_embedding_models(),
            llamacpp_backend_preference: default_llamacpp_backend_preference(),
            default_gpu_runtime: GpuRuntimePreference::default(),
            embedding_model_preferences: default_embedding_model_preferences(),
            reranker_model_preferences: default_reranker_model_preferences(),
            stt_model_preferences: default_stt_model_preferences(),
            chat_lineup: ChatLineup::default(),
            llm_model_preferences: default_llm_model_preferences(),
            tts_model_preferences: default_tts_model_preferences(),
        }
    }
}

// ── ChatConfig ────────────────────────────────────────────────────────────────

/// Which device to use for LLM chat inference.
///
/// Corresponds to the `preferred_device` key in the `[chat]` section of
/// `u-forge.toml`.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ChatDevice {
    /// Let u-forge choose based on available hardware.
    ///
    /// Uses the GPU pin when present. Manual routing ranks eligible profiles;
    /// automatic selection does not measure latency or power.
    #[default]
    Auto,
    /// AMD/Nvidia GPU — llamacpp GGUF models via ROCm / Vulkan / CUDA.
    Gpu,
    /// AMD NPU — FLM models via the Ryzen AI stack.
    Npu,
    /// Host CPU — llama.cpp GGUF models.
    Cpu,
}

impl ChatDevice {
    fn config_key(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Gpu => "gpu",
            Self::Npu => "npu",
            Self::Cpu => "cpu",
        }
    }
}

/// How reasoning policy affects the loaded Lemonade model.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningControl {
    /// Use Lemonade's request-scoped `enable_thinking` control.
    #[default]
    Request,
    /// Reload reasoning-capable llama.cpp models with managed template kwargs.
    Reload,
}

/// Optional model and generation overrides for a GPU, NPU or CPU chat slot.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ChatDeviceConfig {
    /// Override the model id for this device (e.g. `"Gemma-4-26B-A4B-it-GGUF"`).
    ///
    /// When `None`, the model is auto-selected from the Lemonade registry.
    pub model: Option<String>,

    /// Token ceiling for generation requests on this device.
    pub max_tokens: Option<u32>,

    /// Stop sequences: generation halts when any of these strings is emitted.
    pub stop: Option<Vec<String>>,
}

/// Repeat policy is independent of model context and the tool-round limit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(from = "StoredAgentConfig")]
pub struct AgentBudgetConfig {
    pub repeated_call_limit: usize,
}

// Validate old files without carrying obsolete controls into runtime settings.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredAgentConfig {
    #[serde(rename = "schema_summary_tokens")]
    _schema: Option<usize>,
    #[serde(rename = "cumulative_request_tokens")]
    _requests: Option<usize>,
    #[serde(rename = "cumulative_tool_output_tokens")]
    _outputs: Option<usize>,
    #[serde(default = "AgentBudgetConfig::default_repeated_call_limit")]
    repeated_call_limit: usize,
}

impl From<StoredAgentConfig> for AgentBudgetConfig {
    fn from(value: StoredAgentConfig) -> Self {
        Self {
            repeated_call_limit: value.repeated_call_limit,
        }
    }
}

impl AgentBudgetConfig {
    fn default_repeated_call_limit() -> usize {
        1
    }

    /// Reconcile configured agent limits with the active model context.
    pub fn reconcile(&self, context: usize) -> anyhow::Result<EffectiveAgentBudget> {
        if context < 2 {
            anyhow::bail!("effective model context is too small for an agent request");
        }
        Ok(EffectiveAgentBudget {
            context_tokens: context,
            repeated_call_limit: self.repeated_call_limit,
        })
    }
}

impl Default for AgentBudgetConfig {
    fn default() -> Self {
        Self {
            repeated_call_limit: Self::default_repeated_call_limit(),
        }
    }
}

/// Active-model-safe limits consumed by `u-forge-agent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectiveAgentBudget {
    pub context_tokens: usize,
    pub repeated_call_limit: usize,
}

impl Default for EffectiveAgentBudget {
    fn default() -> Self {
        AgentBudgetConfig::default()
            .reconcile(usize::MAX)
            .expect("default agent budget is valid")
    }
}

/// Retrieval and tool policy captured for an Assistant turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AssistantMode {
    /// Best Match followed by one read-only answer.
    Chat,
    /// Ordinary graph tools only.
    Tool,
    /// Add run_js when the worker is ready.
    #[default]
    Hybrid,
    /// Require a successful run_js call before answering.
    Code,
}

/// Global chat / RAG settings.
///
/// Corresponds to the `[chat]` section of `u-forge.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatConfig {
    /// Shared by both power profiles; serialized once under backend.
    #[serde(skip)]
    pub sampling: SamplingProfiles,
    /// Shared across modes, projected here for Auto acquisition policy.
    #[serde(skip)]
    pub logical_model: Option<LogicalModelId>,
    #[serde(default = "default_true")]
    pub local_models_only: bool,
    #[serde(default)]
    pub remote_chat: Option<RemoteChat>,
    /// Preferred inference device (`auto` | `gpu` | `npu` | `cpu`).
    #[serde(default)]
    pub preferred_device: ChatDevice,

    /// Ordinary desktop policy. Omission means Performance, not a different selector.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing_preference: Option<crate::routing_policy::ManualRoutingPreference>,

    /// Whether reasoning is request-scoped or part of loaded-model identity.
    #[serde(default)]
    pub reasoning_control: ReasoningControl,

    /// GPU model, token limit and stop sequences.
    #[serde(default)]
    pub gpu: ChatDeviceConfig,

    /// NPU model, token limit and stop sequences.
    #[serde(default)]
    pub npu: ChatDeviceConfig,

    /// CPU model, token limit and stop sequences.
    #[serde(default)]
    pub cpu: ChatDeviceConfig,

    /// System prompt sent to the LLM before every conversation.
    #[serde(default = "ChatConfig::default_system_prompt")]
    pub system_prompt: String,

    /// Maximum number of prior turns (user + assistant pairs) kept in context.
    ///
    /// Retained for persisted-config compatibility. Active chat requests use
    /// token fitting against an explicit Lemonade load context when present.
    #[serde(default = "ChatConfig::default_max_history_turns", skip_serializing)]
    pub max_history_turns: usize,

    /// Legacy application-side context limit, retained only so older configs
    /// deserialize. Lemonade owns automatic context sizing when `ctx_size` is
    /// omitted, so this value is never an active request ceiling.
    #[serde(default = "ChatConfig::default_max_context_tokens", skip_serializing)]
    pub max_context_tokens: usize,

    /// Legacy fallback generation maximum.
    ///
    /// Per-device `max_tokens` is used when configured. This value is no longer
    /// subtracted from the model's input context.
    #[serde(default = "ChatConfig::default_response_reserve")]
    pub response_reserve: usize,

    /// Multi-turn graph-agent safety limits.
    #[serde(default)]
    pub agent: AgentBudgetConfig,

    /// Hybrid-search balance: 0.0 = FTS5-only, 1.0 = semantic-only.
    #[serde(default = "ChatConfig::default_alpha")]
    pub alpha: f32,

    /// Number of knowledge-graph nodes returned per query.
    #[serde(default = "ChatConfig::default_search_limit")]
    pub search_limit: usize,

    /// Maximum lexical candidates gathered before fusion.
    #[serde(default = "ChatConfig::default_candidate_limit")]
    pub fts_limit: usize,

    /// Maximum semantic candidates gathered before fusion.
    #[serde(default = "ChatConfig::default_candidate_limit")]
    pub semantic_limit: usize,

    /// Apply the configured cross-encoder reranker in hybrid searches.
    #[serde(default = "default_true")]
    pub rerank: bool,

    /// Relative HQ rank weight. See [`crate::search::HybridSearchConfig::hq_semantic_boost`].
    #[serde(default = "ChatConfig::default_hq_semantic_boost")]
    pub hq_semantic_boost: f32,

    #[serde(default)]
    pub assistant_mode: AssistantMode,

    /// Optional model call ceiling, including the final answer. Missing means
    /// automatic. Retain the numeric interface and all saved TOML integers.
    #[serde(
        default = "ChatConfig::default_max_tool_turns",
        skip_serializing_if = "ChatConfig::automatic_tool_turns"
    )]
    pub max_tool_turns: usize,
}

impl ChatConfig {
    pub fn mode(&self) -> crate::routing_policy::ManualRoutingPreference {
        self.routing_preference
            .unwrap_or(crate::routing_policy::ManualRoutingPreference::Performance)
    }

    /// Compatibility with the optional plan API; all ordinary profiles participate.
    pub fn retrieval_preference(&self) -> Option<crate::routing_policy::ManualRoutingPreference> {
        Some(self.mode())
    }

    /// Return the device config that matches the current `preferred_device`.
    ///
    /// Auto reads the GPU pin for compatibility. The effective route may
    /// select a different device; use its own generation limits at activation.
    pub fn active_device_config(&self) -> &ChatDeviceConfig {
        match self.preferred_device {
            ChatDevice::Auto | ChatDevice::Gpu => &self.gpu,
            ChatDevice::Npu => &self.npu,
            ChatDevice::Cpu => &self.cpu,
        }
    }

    pub fn active_device_config_mut(&mut self) -> &mut ChatDeviceConfig {
        match self.preferred_device {
            ChatDevice::Auto | ChatDevice::Gpu => &mut self.gpu,
            ChatDevice::Npu => &mut self.npu,
            ChatDevice::Cpu => &mut self.cpu,
        }
    }

    fn default_system_prompt() -> String {
        "You are a knowledgeable assistant for a TTRPG worldbuilding tool. \
         Answer questions accurately based on the provided knowledge graph context. \
         Be concise and informative."
            .to_string()
    }

    fn default_max_history_turns() -> usize {
        10
    }

    fn default_max_context_tokens() -> usize {
        4096
    }

    fn default_response_reserve() -> usize {
        1024
    }

    fn default_alpha() -> f32 {
        0.5
    }

    fn default_search_limit() -> usize {
        3
    }

    fn default_candidate_limit() -> usize {
        20
    }

    fn default_hq_semantic_boost() -> f32 {
        3.0
    }

    /// In-memory marker only, outside TOML's signed integer range on desktop.
    /// Like an unknown context, this is never enforced as a numeric limit.
    pub const fn default_max_tool_turns() -> usize {
        usize::MAX
    }

    fn automatic_tool_turns(limit: &usize) -> bool {
        *limit == Self::default_max_tool_turns()
    }
}

impl Default for ChatConfig {
    fn default() -> Self {
        Self {
            sampling: SamplingProfiles::default(),
            logical_model: None,
            local_models_only: true,
            remote_chat: None,
            preferred_device: ChatDevice::Auto,
            routing_preference: None,

            reasoning_control: ReasoningControl::Request,
            gpu: ChatDeviceConfig::default(),
            npu: ChatDeviceConfig::default(),
            cpu: ChatDeviceConfig::default(),
            system_prompt: Self::default_system_prompt(),
            max_history_turns: Self::default_max_history_turns(),
            max_context_tokens: Self::default_max_context_tokens(),
            response_reserve: Self::default_response_reserve(),
            agent: AgentBudgetConfig::default(),
            alpha: Self::default_alpha(),
            search_limit: Self::default_search_limit(),
            fts_limit: Self::default_candidate_limit(),
            semantic_limit: Self::default_candidate_limit(),
            rerank: true,
            hq_semantic_boost: Self::default_hq_semantic_boost(),
            assistant_mode: AssistantMode::default(),
            max_tool_turns: Self::default_max_tool_turns(),
        }
    }
}

// ── AppConfig ─────────────────────────────────────────────────────────────────

// ── StorageConfig ─────────────────────────────────────────────────────────────

/// Storage / persistence settings.
///
/// Corresponds to the `[storage]` section of `u-forge.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "StorageSettings")]
pub struct StorageConfig {
    /// Path to the SQLite database directory. Defaults to `./data/db/`.
    pub db_path: PathBuf,

    /// Programmatic seed for initializing the standard index, not a user setting.
    #[serde(skip_serializing)]
    pub embedding_dimensions: usize,

    /// Programmatic seed for initializing the high-quality index.
    #[serde(skip_serializing)]
    pub high_quality_embedding_dimensions: usize,
}

// Recognize retired keys without letting profile values override index seeds.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StorageSettings {
    #[serde(default = "StorageConfig::default_db_path")]
    db_path: PathBuf,
    #[serde(default, rename = "embedding_dimensions")]
    _standard: serde::de::IgnoredAny,
    #[serde(default, rename = "high_quality_embedding_dimensions")]
    _high_quality: serde::de::IgnoredAny,
}

impl From<StorageSettings> for StorageConfig {
    fn from(settings: StorageSettings) -> Self {
        Self {
            db_path: settings.db_path,
            ..Self::default()
        }
    }
}

impl StorageConfig {
    fn default_db_path() -> PathBuf {
        PathBuf::from("./data/db")
    }
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            db_path: Self::default_db_path(),
            embedding_dimensions: crate::EMBEDDING_DIMENSIONS,
            high_quality_embedding_dimensions: crate::HIGH_QUALITY_EMBEDDING_DIMENSIONS,
        }
    }
}

// ── DataConfig ────────────────────────────────────────────────────────────────

/// Data import settings.
///
/// Corresponds to the `[data]` section of `u-forge.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataConfig {
    /// Optional initial data. A blank path starts a world with rules only.
    ///
    /// # Example
    /// ```toml
    /// [data]
    /// import_file = "./my-campaign/world.jsonl"
    /// ```
    #[serde(default)]
    pub import_file: PathBuf,

    /// Directory containing an editable schema, an initial package or loose definitions.
    #[serde(default = "DataConfig::default_schema_dir")]
    pub schema_dir: PathBuf,
}

impl DataConfig {
    /// The release template selects the current version, not the contents of
    /// a user's schemas folder. The same layout ships beside the executable.
    pub fn schema_in(defaults: &Path) -> PathBuf {
        static RELATIVE: std::sync::LazyLock<PathBuf> = std::sync::LazyLock::new(|| {
            let template: toml::Table =
                toml::from_str(include_str!("../../../defaults/config/u-forge.toml"))
                    .expect("valid packaged configuration");
            let path = template["data"]["schema_dir"]
                .as_str()
                .expect("packaged schema_dir");
            Path::new(path)
                .strip_prefix("./defaults")
                .expect("schema under defaults")
                .to_owned()
        });
        defaults.join(&*RELATIVE)
    }

    fn default_schema_dir() -> PathBuf {
        Self::schema_in(Path::new("./defaults"))
    }
}

impl Default for DataConfig {
    fn default() -> Self {
        Self {
            import_file: PathBuf::new(),
            schema_dir: Self::default_schema_dir(),
        }
    }
}

// ── UiConfig ──────────────────────────────────────────────────────────────────

/// Default logical-pixel baseline for interface geometry and icons.
pub const DEFAULT_UI_INTERFACE_SIZE: f32 = 22.0;

/// UI / display settings.
///
/// Corresponds to the `[ui]` section of `u-forge.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UiConfig {
    /// Base content font size in pixels, used as the rem unit for application
    /// text without also forcing controls and icons to the same scale.
    ///
    /// GPUI's semantic text sizes (`text_xs`, `text_sm`, etc.) scale relative
    /// to this value:
    /// - `text_xs` = 0.75 × font_size  (labels, timestamps, captions)
    /// - `text_sm` = 0.875 × font_size (body, menu items, panel headers)
    ///
    /// Defaults to `16.0` (standard web/desktop baseline). Increase for text
    /// accessibility without changing the interface geometry.
    #[serde(default = "UiConfig::default_font_size")]
    pub font_size: f32,

    /// Independent interface baseline in logical pixels. Controls, panel
    /// chrome, spacing, and icons scale from this value while content text
    /// continues to use `font_size`.
    ///
    /// Omitted keys default to `22.0`; the packaged template selects `20.0`.
    #[serde(default = "UiConfig::default_interface_size")]
    pub interface_size: f32,

    /// Reveal diagnostics and low-level runtime controls intended for
    /// troubleshooting or expert configuration. Ordinary worldbuilding,
    /// relationships, import, model choice, and reasoning on/off remain
    /// available when this is false.
    #[serde(default)]
    pub show_advanced_controls: bool,

    /// Place application-rendered window controls on the left edge of a
    /// client-side title bar. The default follows the common Linux/Windows
    /// convention and keeps minimize, maximize, and close on the right.
    #[serde(default)]
    pub window_controls_left: bool,

    /// Show containment branches and actor affiliations in both Universe lists.
    #[serde(default = "default_true")]
    pub nest_universe_rows: bool,
}

impl UiConfig {
    fn default_font_size() -> f32 {
        16.0
    }

    fn default_interface_size() -> f32 {
        DEFAULT_UI_INTERFACE_SIZE
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            font_size: Self::default_font_size(),
            interface_size: Self::default_interface_size(),
            show_advanced_controls: false,
            window_controls_left: false,
            nest_universe_rows: true,
        }
    }
}

// ── AppConfig ─────────────────────────────────────────────────────────────────

/// Top-level application configuration.
///
/// Loaded from the canonical XDG `u-forge.toml` by [`AppConfig::load_user`].
/// Use [`AppConfig::default`] when no config file is present or required.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct AppConfig {
    /// Shared model intent; the chat pin lives in ChatConfig for acquisition.
    #[serde(skip)]
    pub logical_standard: Option<LogicalModelId>,
    #[serde(skip)]
    pub logical_high_quality: Option<LogicalModelId>,
    #[serde(skip)]
    pub logical_reranking: Option<LogicalModelId>,
    #[serde(skip)]
    pub logical_lineup: Vec<LogicalModelId>,
    /// Some (including an empty map) denotes independent profile ownership.
    #[serde(skip)]
    pub chat_backends: Option<std::collections::BTreeMap<LogicalModelId, ChatBackend>>,

    /// Present only after projection from an explicit backend pair.
    #[serde(skip)]
    pub inactive_backend: Option<Box<BackendProfile>>,

    /// Exact non-chat selections in the effective profile.
    #[serde(skip)]
    pub selections: BackendSelections,

    #[serde(skip)]
    pub workload: WorkloadPlan,

    /// File this configuration was loaded from, or the per-user path selected
    /// for first persistence. Never serialized into TOML.
    #[serde(skip)]
    pub source_path: Option<PathBuf>,

    /// An interrupted first run must not reseed user-edited hardware choices.
    #[serde(skip)]
    pub custom_hardware_profile: bool,

    /// Explicit opt-in to isolated native CPU chat. Absence uses ordinary chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual_routing_preference: Option<crate::routing_policy::ManualRoutingPreference>,

    /// Runtime configuration for the app-owned Lemonade Server.
    #[serde(default)]
    pub lemonade: LemonadeConfig,

    /// Embedding-specific device settings.
    #[serde(default)]
    pub embedding: EmbeddingDeviceConfig,

    /// Reranking provider device policy. `chat.rerank` separately controls
    /// whether search invokes the provider.
    #[serde(default)]
    pub reranking: RerankingConfig,

    /// Model-level settings (context-window limits, etc.).
    #[serde(default)]
    pub models: ModelConfig,

    /// Global chat / RAG settings.
    #[serde(default)]
    pub chat: ChatConfig,

    /// Storage / persistence settings.
    #[serde(default)]
    pub storage: StorageConfig,

    /// Data import settings.
    #[serde(default)]
    pub data: DataConfig,

    /// UI / display settings.
    #[serde(default)]
    pub ui: UiConfig,
}

impl AppConfig {
    /// Load from a specific TOML file path.
    ///
    /// Returns `Ok(AppConfig::default())` if the file does not exist, so
    /// callers never need to treat a missing config file as an error.
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self {
                source_path: Some(path.to_path_buf()),
                ..Self::default()
            });
        }

        let text = std::fs::read_to_string(path)?;
        let mut config = Self::parse_profile(&text)?;
        config.source_path = Some(path.to_path_buf());
        info!(path = %path.display(), "AppConfig loaded");
        Ok(config)
    }

    pub(crate) fn parse_profile(text: &str) -> Result<Self> {
        Ok(Self::from_profile(toml::from_str(text)?)?.0)
    }

    // The flag lets the desktop publish an upgraded versioned pair once.
    fn from_profile(document: toml::Value) -> Result<(Self, bool)> {
        use crate::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
        let mut current = document.clone();
        let versioned = backend_file::take_version(&mut current)?;
        // Retired opt-in; accept old XDG profiles without relaxing unknown-key checks.
        if let Some(chat) = current.get_mut("chat").and_then(toml::Value::as_table_mut) {
            chat.remove("route_retrieval");
            if let Some(legacy) = chat.remove("force_code_mode") {
                let required: bool = legacy.try_into().context("chat.force_code_mode")?;
                let mode = if required {
                    AssistantMode::Code
                } else {
                    AssistantMode::Hybrid
                };
                chat.entry("assistant_mode")
                    .or_insert(toml::Value::try_from(mode)?);
            }
        }
        let pair = current
            .as_table_mut()
            .and_then(|root| root.remove("backend"));
        let mut flat = sampling::take_legacy(&mut current, Performance)?;
        let mut config: Self = current.try_into()?;
        if let Some(mut pair) = pair {
            backend_file::reject_mixed_profile(&document)?;
            backend_file::discard_chat_limits(&mut pair)?;
            let mut legacy = Vec::new();
            for (key, mode) in [("performance", Performance), ("power_saver", PowerSaver)] {
                if let Some(profile) = pair.get_mut(key) {
                    legacy.extend(sampling::take_legacy(profile, mode)?);
                }
            }
            let mut profiles: BackendProfiles = pair.try_into()?;
            profiles.validate_models()?;
            let migrated = !legacy.is_empty();
            for entry in &mut legacy {
                entry.model = profiles.picker(entry.mode).chat;
            }
            profiles.sampling.legacy.extend(legacy);
            let mut projected = profiles.project(&config);
            if versioned && !config.lemonade.hardware_profile_initialized {
                projected.custom_hardware_profile = !backend_file::is_factory_pair(&profiles)?;
            }
            return Ok((projected, migrated));
        }
        for entry in &mut flat {
            entry.mode = config.chat.mode();
        }
        config.chat.sampling.legacy = flat;
        let has_lane_config = document
            .get("embedding")
            .and_then(toml::Value::as_table)
            .is_some_and(|embedding| {
                embedding.contains_key("standard") || embedding.contains_key("high_quality")
            });
        if !has_lane_config {
            let llamacpp_device = if config.embedding.gpu_enabled {
                LlamaCppDevice::Gpu
            } else if config.embedding.cpu_enabled {
                LlamaCppDevice::Cpu
            } else {
                LlamaCppDevice::Disabled
            };
            config.embedding.standard = EmbeddingLaneConfig {
                npu_enabled: config.embedding.npu_enabled,
                llamacpp_device,
            };
            config.embedding.high_quality = EmbeddingLaneConfig {
                npu_enabled: false,
                llamacpp_device,
            };
            // Scope changes must not turn legacy embedding flags into a
            // replacement for an explicit reranking device.
            if document
                .get("reranking")
                .and_then(|table| table.get("llamacpp_device"))
                .is_none()
            {
                config.reranking.llamacpp_device = llamacpp_device;
            }
        }
        let has_gpu_runtime = document
            .get("models")
            .and_then(toml::Value::as_table)
            .is_some_and(|models| models.contains_key("default_gpu_runtime"));
        if !has_gpu_runtime
            && config
                .models
                .llamacpp_backend_preference
                .first()
                .is_some_and(|backend| backend == "vulkan")
        {
            config.models.default_gpu_runtime = GpuRuntimePreference::Vulkan;
        }
        if !config.lemonade.hardware_profile_initialized {
            config.custom_hardware_profile = ["models", "embedding", "reranking"]
                .iter()
                .any(|key| document.get(*key).is_some())
                && config.backend_profiles() != backend_file::factory_profiles()?;
        }
        Ok((config, false))
    }

    /// Apply the one-time, VRAM-balanced defaults derived from a successful
    /// Lemonade `/system-info` snapshot. Returns whether the profile changed.
    pub fn initialize_hardware_profile(
        &mut self,
        catalog: &crate::lemonade::LemonadeServerCatalog,
    ) -> bool {
        if (self.inactive_backend.is_some() && self.custom_hardware_profile)
            || self.lemonade.hardware_profile_initialized
            || catalog.diagnostics.system_info.is_some()
        {
            return false;
        }
        // Never reseed an existing custom profile, even if first discovery
        // was interrupted before its initialized marker was persisted.
        if self.inactive_backend.is_none()
            && (self.chat.routing_preference.is_some() || self.custom_hardware_profile)
        {
            self.lemonade.hardware_profile_initialized = true;
            return true;
        }
        let usable = |recipe: &str, backend: &str| {
            catalog.backends.iter().any(|candidate| {
                candidate.recipe == recipe
                    && candidate.backend == backend
                    && candidate.lifecycle_state().is_setup_candidate()
            })
        };
        let vendor_gpu = reported_vendor_gpu_backend(catalog).is_some();
        let vulkan_gpu = usable("llamacpp", "vulkan");
        let gpu = vendor_gpu || vulkan_gpu;

        self.embedding.standard = EmbeddingLaneConfig {
            npu_enabled: true,
            llamacpp_device: LlamaCppDevice::Auto,
        };
        self.embedding.high_quality = EmbeddingLaneConfig {
            npu_enabled: false,
            llamacpp_device: if gpu {
                LlamaCppDevice::Gpu
            } else {
                LlamaCppDevice::Disabled
            },
        };
        self.embedding.high_quality_embedding = gpu;
        if self.reranking.llamacpp_device != LlamaCppDevice::Disabled {
            self.reranking.llamacpp_device = LlamaCppDevice::Auto;
        }
        self.models.default_gpu_runtime = if vendor_gpu {
            GpuRuntimePreference::Vendor
        } else {
            GpuRuntimePreference::Vulkan
        };
        // Chat Auto follows live discovery, including after a backend Recheck.
        self.lemonade.hardware_profile_initialized = true;
        true
    }

    /// Create the canonical XDG profile from packaged defaults when necessary,
    /// then load its single authoritative configuration file.
    pub fn load_user(packaged_defaults: &Path) -> Result<Self> {
        let paths = UserPaths::discover()?;
        paths.initialize(packaged_defaults)?;
        Self::load_desktop_profile(&paths.config_file)
            .with_context(|| format!("loading user configuration {}", paths.config_file.display()))
    }

    fn per_user_config_path() -> Option<PathBuf> {
        UserPaths::discover().ok().map(|paths| paths.config_file)
    }

    fn edit_profile(
        &self,
        patch: impl FnOnce(&Path, &mut toml_edit::DocumentMut) -> Result<()>,
    ) -> Result<PathBuf> {
        let (path, ()) = self.edit_profile_with_projection(patch, |_| Ok(()))?;
        Ok(path)
    }

    /// Project the exact bytes to publish before replacing the locked profile.
    /// Narrow edits need not decode unrelated application settings.
    fn edit_profile_with_projection<T>(
        &self,
        patch: impl FnOnce(&Path, &mut toml_edit::DocumentMut) -> Result<()>,
        project: impl FnOnce(&str) -> Result<T>,
    ) -> Result<(PathBuf, T)> {
        let path = self
            .source_path
            .clone()
            .or_else(Self::per_user_config_path)
            .context("cannot determine a configuration path")?;
        let _lock = lock_profile(&path)?;
        let mut document = read_profile_or_empty(&path)?.parse::<toml_edit::DocumentMut>()?;
        patch(&path, &mut document)?;
        let text = document.to_string();
        let projected = project(&text)?;
        atomic_write(&path, text.as_bytes())?;
        Ok((path, projected))
    }

    /// Both Setup and Settings depend on the saved inference choices. Check
    /// them under the writer lock using startup defaults and legacy migration,
    /// without rejecting unrelated sections in a narrow Setup edit.
    fn check_inference_baseline(
        &self,
        path: &Path,
        document: &toml_edit::DocumentMut,
    ) -> Result<ChatConfig> {
        let mut inputs = document.clone();
        inputs.as_table_mut().retain(|key, _| {
            matches!(
                key,
                "manual_routing_preference"
                    | "config_version"
                    | "backend"
                    | "chat"
                    | "embedding"
                    | "reranking"
                    | "models"
                    | "lemonade"
            )
        });
        // A missing profile uses AppConfig::default; a present, empty
        // profile still goes through legacy migration, as in load().
        let disk = if document.is_empty() && !path.try_exists()? {
            Self::default()
        } else {
            Self::parse_profile(&inputs.to_string())?
        };
        if disk.manual_routing_preference != self.manual_routing_preference
            || disk.chat.routing_preference != self.chat.routing_preference
            || disk.inactive_backend != self.inactive_backend
            || disk.chat.sampling != self.chat.sampling
            || LogicalModels::capture(&disk) != LogicalModels::capture(self)
            || BackendProfile::capture(&disk) != BackendProfile::capture(self)
            || disk.lemonade.hardware_profile_initialized
                != self.lemonade.hardware_profile_initialized
        {
            bail!("Inference preferences changed on disk. Reload the profile before saving.");
        }
        Ok(disk.chat)
    }

    /// Persist setup choices while preserving comments and unknown keys.
    pub fn persist_lemonade_setup(
        &self,
        high_quality_embedding: bool,
        preferred_device: ChatDevice,
        chat_pin: Option<&str>,
        reasoning_control: ReasoningControl,
    ) -> Result<PathBuf> {
        use toml_edit::{Item, Table, value};

        self.edit_profile(|path, document| {
            self.check_inference_baseline(path, document)?;
            if self.inactive_backend.is_some() {
                let mut next = self.clone();
                next.embedding.high_quality_embedding = high_quality_embedding;
                next.chat.preferred_device = preferred_device;
                next.chat.reasoning_control = reasoning_control;
                if let Some(pin) = chat_pin {
                    next.chat.active_device_config_mut().model = Some(pin.to_owned());
                }
                return self.patch_profiles(document, &next.backend_profiles());
            }
            for section in ["embedding", "chat"] {
                if document.get(section).is_none() {
                    document[section] = Item::Table(Table::new());
                }
            }
            document["embedding"]["high_quality_embedding"] = value(high_quality_embedding);
            let device = preferred_device.config_key();
            document["chat"]["preferred_device"] = value(device);
            document["chat"]["reasoning_control"] = value(match reasoning_control {
                ReasoningControl::Request => "request",
                ReasoningControl::Reload => "reload",
            });
            // An automatic provisioning target is not a model preference.
            if let Some(pin) = chat_pin {
                let section = if device == "auto" { "gpu" } else { device };
                if document["chat"].is_table() && document["chat"].get(section).is_none() {
                    document["chat"][section] = Item::Table(Table::new());
                }
                document["chat"][section]["model"] = value(pin);
            }
            Ok(())
        })
    }

    /// Save only world paths changed from this loaded profile. In particular,
    /// a schema-only import leaves the latest import file on disk untouched.
    pub fn persist_world_paths(&self, paths: &DataConfig) -> Result<PathBuf> {
        use toml_edit::{Item, table, value};

        self.edit_profile(|_, document| {
            let defaults = DataConfig::default();
            for (key, previous, next, default) in [
                (
                    "schema_dir",
                    &self.data.schema_dir,
                    &paths.schema_dir,
                    defaults.schema_dir,
                ),
                (
                    "import_file",
                    &self.data.import_file,
                    &paths.import_file,
                    defaults.import_file,
                ),
            ] {
                if previous == next {
                    continue;
                }
                let data = document["data"]
                    .or_insert(table())
                    .as_table_like_mut()
                    .context("invalid data section")?;
                let item = data.entry(key).or_insert(Item::None);
                let current = if item.is_none() {
                    default.as_path()
                } else {
                    Path::new(item.as_str().context("invalid universe path")?)
                };
                if current != previous {
                    bail!("data.{key} changed on disk. Reload the profile before saving.");
                }
                let text = next.to_str().context("universe path is not valid UTF-8")?;
                merge_item(item, &value(text), false);
            }
            Ok(())
        })
    }

    /// Persist user-facing UI choices while preserving comments and unrelated
    /// configuration keys.
    pub fn persist_ui_settings(
        &self,
        font_size: f32,
        interface_size: f32,
        show_advanced_controls: bool,
        window_controls_left: bool,
    ) -> Result<PathBuf> {
        use toml_edit::{Item, Table, value};

        self.edit_profile(|_, document| {
            if !document.contains_key("ui") {
                document["ui"] = Item::Table(Table::new());
            }
            let ui = document["ui"]
                .as_table_like_mut()
                .context("invalid ui section")?;
            ui.insert("font_size", value(font_size as f64));
            ui.insert("interface_size", value(interface_size as f64));
            ui.insert("show_advanced_controls", value(show_advanced_controls));
            ui.insert("window_controls_left", value(window_controls_left));
            Ok(())
        })
    }

    /// Persist retrieval controls revealed by the advanced Settings view.
    pub fn persist_retrieval_settings(
        &self,
        fts_limit: usize,
        semantic_limit: usize,
        rerank: bool,
    ) -> Result<PathBuf> {
        use toml_edit::{Item, Table, value};

        self.edit_profile(|path, document| {
            let paired = self.inactive_backend.is_some() || document.contains_key("backend");
            if paired {
                self.check_inference_baseline(path, document)?;
                let mut profiles = self.backend_profiles();
                profiles.get_mut(profiles.active).chat.rerank = rerank;
                self.patch_profiles(document, &profiles)?;
            }
            if !document.contains_key("chat") {
                document["chat"] = Item::Table(Table::new());
            }
            let chat = document["chat"]
                .as_table_like_mut()
                .context("invalid chat section")?;
            chat.insert("fts_limit", value(fts_limit as i64));
            chat.insert("semantic_limit", value(semantic_limit as i64));
            if !paired {
                chat.insert("rerank", value(rerank));
            }
            Ok(())
        })
    }

    /// Persist the complete typed settings model while retaining comments and
    /// unrelated keys already present in the user's TOML document.
    ///
    /// Existing scalar decoration is copied onto replacement values. Tables are
    /// merged recursively, so application-owned values are updated without
    /// flattening the file into a generated configuration dump.
    pub fn persist_settings(&self, settings: &AppConfig) -> Result<PathBuf> {
        self.edit_profile(|path, document| {
            let disk = self.check_inference_baseline(path, document)?;
            // Only a full Settings save replaces these choices. Check under
            // the same lock before merging or removing an automatic limit.
            if disk.max_tool_turns != self.chat.max_tool_turns
                || disk.agent.repeated_call_limit != self.chat.agent.repeated_call_limit
            {
                bail!("Assistant limits changed on disk. Reload the profile before saving.");
            }
            self.patch_settings(document, settings)
        })
    }

    fn patch_settings(
        &self,
        document: &mut toml_edit::DocumentMut,
        settings: &AppConfig,
    ) -> Result<()> {
        use toml_edit::{DocumentMut, Item};

        if let Some(chat) = document.get_mut("chat").and_then(Item::as_table_like_mut) {
            if settings.chat.routing_preference.is_none() {
                chat.remove("routing_preference");
            }
            chat.remove("route_retrieval");
            chat.remove("force_code_mode");
            if ChatConfig::automatic_tool_turns(&settings.chat.max_tool_turns) {
                chat.remove("max_tool_turns");
            }
        }
        // Serde omits None, so merging the serialized tables alone can't
        // clear a pin (notably the GPU pin used by Auto).
        for (device, next) in [
            ("gpu", &settings.chat.gpu),
            ("npu", &settings.chat.npu),
            ("cpu", &settings.chat.cpu),
        ] {
            if next.model.is_none()
                && let Some(table) = document
                    .get_mut("chat")
                    .and_then(|chat| chat.get_mut(device))
                    .and_then(Item::as_table_like_mut)
            {
                table.remove("model");
            }
        }
        let serialized = toml::to_string(settings)?;
        let mut desired = serialized.parse::<DocumentMut>()?;
        if self.inactive_backend.is_some()
            || settings.inactive_backend.is_some()
            // An unrelated application save must not turn a flat baseline
            // into a pair behind the caller's back. Its untouched legacy
            // keys survive the non-sync merge below.
            || self.chat.sampling != settings.chat.sampling
            || (!self.chat.sampling.legacy.is_empty()
                && (self.chat.mode() != settings.chat.mode()
                    || self.chat.gpu.model != settings.chat.gpu.model
                    || self.chat.npu.model != settings.chat.npu.model
                    || self.chat.cpu.model != settings.chat.cpu.model))
            || !LogicalModels::capture(settings).is_empty()
            || settings.selections != BackendSelections::default()
            || settings.workload != WorkloadPlan::default()
        {
            if self.inactive_backend.is_some()
                && (self.chat.routing_preference != settings.chat.routing_preference
                    || self.inactive_backend != settings.inactive_backend)
            {
                bail!("Use persist_backend_profiles to change the mode or inactive profile.");
            }
            backend_file::take_backend(&mut desired);
            self.patch_profiles(document, &settings.backend_profiles())?;
        }
        for section in [
            "lemonade",
            "embedding",
            "reranking",
            "models",
            "chat",
            "storage",
            "data",
            "ui",
        ] {
            if let Some(source) = desired.get(section) {
                if let Some(target) = document.get_mut(section) {
                    merge_item(target, source, false);
                } else {
                    document[section] = source.clone();
                }
            }
        }
        backend_file::remove_retired_settings(document);
        if let Some(embedding) = document.get_mut("embedding").and_then(Item::as_table_mut) {
            embedding.remove("npu_enabled");
            embedding.remove("gpu_enabled");
            if settings.embedding.cpu_enabled {
                embedding.remove("cpu_enabled");
            }
        }
        if let Some(models) = document.get_mut("models").and_then(Item::as_table_mut) {
            models.remove("llamacpp_backend_preference");
        }
        Ok(())
    }
}

// ── Default value helpers ─────────────────────────────────────────────────────

fn is_true(flag: &bool) -> bool {
    *flag
}

fn default_true() -> bool {
    true
}

// Do not seed dispatch metadata in new profiles. Preserve explicit overrides.
fn is_default_npu_weight(value: &u32) -> bool {
    *value == default_npu_weight()
}

fn is_default_gpu_weight(value: &u32) -> bool {
    *value == default_gpu_weight()
}

fn is_default_cpu_weight(value: &u32) -> bool {
    *value == default_cpu_weight()
}

fn default_npu_weight() -> u32 {
    100
}

fn default_gpu_weight() -> u32 {
    50
}

fn default_cpu_weight() -> u32 {
    10
}

fn default_hq_embedding_models() -> Vec<String> {
    vec![QwenProfile::DEFAULT.model.to_string()]
}

fn default_llamacpp_backend_preference() -> Vec<String> {
    vec!["rocm".to_string(), "vulkan".to_string(), "cpu".to_string()]
}

/// Exact registration preferences, not logical picker IDs or artifact evidence.
/// Setup also needs the custom GGUF pull name, distinct from its catalog ID.
pub(crate) mod factory {
    pub const GEMMA_FLM: &str = "embed-gemma-300m-FLM";
    pub const GEMMA_GGUF: &str = "ggml-org/embeddinggemma-300M-GGUF";
    pub const GEMMA_CUSTOM: &str = "user.ggml-org/embeddinggemma-300M-GGUF";
    pub const RERANKER: &str = "bge-reranker-v2-m3-GGUF";
    pub const STT: [&str; 2] = ["whisper-v3-turbo-FLM", "Whisper-Large-v3-Turbo"];
    pub const LLM: [&str; 2] = ["Gemma-4-26B-A4B-it-GGUF", "qwen3.5-4B-FLM"];
    pub const TTS: &str = "kokoro-v1";
}

pub(crate) const STANDARD_GEMMA_REGISTRATIONS: &[&str] = &[
    factory::GEMMA_FLM,
    factory::GEMMA_GGUF,
    factory::GEMMA_CUSTOM,
];

fn default_embedding_model_preferences() -> Vec<String> {
    STANDARD_GEMMA_REGISTRATIONS
        .iter()
        .map(|id| (*id).to_owned())
        .collect()
}

fn default_reranker_model_preferences() -> Vec<String> {
    vec![factory::RERANKER.into()]
}

fn default_stt_model_preferences() -> Vec<String> {
    factory::STT.map(String::from).into()
}

fn default_llm_model_preferences() -> Vec<String> {
    factory::LLM.map(String::from).into()
}

fn default_tts_model_preferences() -> Vec<String> {
    vec![factory::TTS.into()]
}

/// Built-in load parameters for known models.
fn default_model_load_params() -> BTreeMap<String, ModelLoadParams> {
    fn ctx(ctx_size: usize) -> ModelLoadParams {
        ModelLoadParams {
            ctx_size: Some(ctx_size),
            ..Default::default()
        }
    }
    let mut m = BTreeMap::new();
    for &id in STANDARD_GEMMA_REGISTRATIONS {
        m.insert(id.into(), ctx(2048));
    }
    // Older profiles can still specify this non-preferred registration.
    m.insert("embed-gemma-300M-GGUF".into(), ctx(2048));
    for profile in [QwenProfile::DEFAULT, QwenProfile::LEGACY] {
        m.insert(profile.model.to_string(), ctx(profile.context));
    }
    // BGE must fit a whole query/document pair in one physical batch.
    m.insert(
        factory::RERANKER.into(),
        ModelLoadParams {
            batch_size: Some(8192),
            ubatch_size: Some(8192),
            ..ctx(8192)
        },
    );
    m
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn tool_turns_missing_is_automatic_and_saved_numbers_survive_upgrade() -> Result<()> {
        let template: toml::Value =
            toml::from_str(include_str!("../../../defaults/config/u-forge.toml"))?;
        let turns = ChatConfig::default().max_tool_turns;
        assert_eq!(turns, usize::MAX);
        assert!(template["chat"].get("max_tool_turns").is_none());

        let dir = tempfile::tempdir()?;
        let path = dir.path().join("custom.toml");
        for saved in [None, Some(0), Some(5), Some(24), Some(32), Some(100)] {
            let value = saved
                .map(|n| format!("max_tool_turns = {n}"))
                .unwrap_or_default();
            std::fs::write(
                &path,
                format!("[chat]\n{value}\n[chat.agent]\nrepeated_call_limit = 4\n"),
            )?;
            let config = AppConfig::load_desktop_profile(&path)?;
            assert_eq!(config.chat.max_tool_turns, saved.unwrap_or(turns));
            config.persist_settings(&config)?;
            let reopened = AppConfig::load(&path)?;
            assert_eq!(reopened.chat.max_tool_turns, saved.unwrap_or(turns));
            let mut draft = reopened.clone();
            draft.chat.max_tool_turns = turns;
            reopened.persist_settings(&draft)?;
            let text = std::fs::read_to_string(&path)?;
            assert!(!text.contains("max_tool_turns"));
            let auto = AppConfig::load_desktop_profile(&path)?;
            assert_eq!(auto.chat.max_tool_turns, turns);
            assert_eq!(auto.chat.agent.repeated_call_limit, 4);
            draft.chat.max_tool_turns = 24;
            auto.persist_settings(&draft)?;
            assert_eq!(AppConfig::load(&path)?.chat.max_tool_turns, 24);
        }
        Ok(())
    }

    #[test]
    fn packaged_template_uses_conservative_consumer_defaults() {
        let config =
            AppConfig::parse_profile(include_str!("../../../defaults/config/u-forge.toml"))
                .unwrap();

        assert_eq!(config.lemonade.max_loaded_models, 2);
        assert!(!config.lemonade.hardware_profile_initialized);
        assert!(!config.ui.show_advanced_controls);
        assert!(config.chat.gpu.model.is_none());
        let profiles = config.backend_profiles();
        for chat in [profiles.performance.chat, profiles.power_saver.chat] {
            for slot in [chat.gpu, chat.npu, chat.cpu] {
                assert_eq!(
                    slot,
                    ChatDeviceConfig {
                        model: slot.model.clone(),
                        max_tokens: slot.max_tokens,
                        ..Default::default()
                    }
                );
            }
        }
    }

    #[test]
    fn omitted_hq_policy_allows_gpu_but_explicit_limits_win() {
        let cfg: AppConfig = toml::from_str("[embedding]\nhigh_quality_embedding = true").unwrap();
        assert_eq!(cfg.lemonade.max_loaded_models, 2);
        assert_eq!(
            cfg.embedding.high_quality.llamacpp_device,
            LlamaCppDevice::Gpu
        );
        let limited: AppConfig = toml::from_str(
            "[lemonade]\nmax_loaded_models = 1\n[embedding.high_quality]\nllamacpp_device = 'disabled'",
        )
        .unwrap();
        assert_eq!(limited.lemonade.max_loaded_models, 1);
        assert_eq!(
            limited.embedding.high_quality.llamacpp_device,
            LlamaCppDevice::Disabled
        );
    }

    #[test]
    fn default_agent_budget_has_no_application_context_ceiling() {
        let chat = ChatConfig::default();
        let effective = chat.agent.reconcile(usize::MAX).unwrap();
        assert_eq!(effective.context_tokens, usize::MAX);
        assert!(chat.agent.reconcile(1).is_err());
    }

    #[test]
    fn agent_budget_config_deserializes_below_chat() {
        let mut file = NamedTempFile::new().unwrap();
        write!(
            file,
            "[chat.agent]\nschema_summary_tokens = 321\ncumulative_request_tokens = 4321\n\
             cumulative_tool_output_tokens = 654\nrepeated_call_limit = 3\n"
        )
        .unwrap();
        let config = AppConfig::load(file.path()).unwrap();
        let effective = config.chat.agent.reconcile(4096).unwrap();
        assert_eq!(effective.context_tokens, 4096);
        assert_eq!(effective.repeated_call_limit, 3);
        assert_eq!(
            toml::to_string(&config.chat.agent).unwrap().trim(),
            "repeated_call_limit = 3"
        );
        assert!(toml::from_str::<AgentBudgetConfig>("unknown = 1").is_err());
    }

    #[tokio::test]
    async fn packaged_world_bootstraps_from_a_new_user_profile() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let paths = UserPaths::from_bases(
            temp.path().join("config"),
            temp.path().join("data"),
            temp.path().join("cache"),
        );
        let packaged = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults");
        paths.initialize(&packaged)?;
        let config = AppConfig::load_desktop_profile(&paths.config_file)?;
        let starter = paths.defaults_dir.join(STARTER);
        assert_eq!(
            config.data.schema_dir,
            paths.defaults_dir.join("schemas/u-forge-default/v2")
        );
        assert!(config.data.import_file.as_os_str().is_empty());
        let rules = crate::SchemaIngestion::load_import_directory(&config.data.schema_dir)?;
        let view = crate::schema::EffectiveOntology::try_from(rules)?;
        assert!(
            view.edge("within")
                .unwrap()
                .allows_endpoints("rule", "rule")
        );

        let manifest = starter.join("manifest.json");
        let demo_schema = starter.join("ontology");
        let graph = crate::KnowledgeGraph::new(&paths.db_dir)?;
        let load = || {
            crate::ingest::setup_and_index(
                &graph,
                demo_schema.to_str().unwrap(),
                manifest.to_str().unwrap(),
            )
        };
        let stats = load().await?;
        assert_eq!(
            (stats.objects_created, stats.relationships_created),
            (15, 36)
        );
        assert!(!load().await?.fresh_import);
        Ok(())
    }

    #[test]
    fn user_profile_seeds_and_transforms_packaged_defaults_once() {
        let temp = tempfile::tempdir().unwrap();
        let packaged = temp.path().join("package/defaults");
        std::fs::create_dir_all(packaged.join("config")).unwrap();
        let schema_dir = DataConfig::schema_in(&packaged);
        std::fs::create_dir_all(&schema_dir).unwrap();
        std::fs::create_dir_all(packaged.join(STARTER)).unwrap();
        std::fs::write(
            packaged.join("config/u-forge.toml"),
            "# retained\n[storage]\ndb_path = \"template\"\n[data]\nimport_file = \"template\"\nschema_dir = \"template\"\n",
        )
        .unwrap();
        let schema = schema_dir.join("schema.json");
        std::fs::write(&schema, "{}\n").unwrap();
        std::fs::write(packaged.join(STARTER).join("manifest.json"), "{}\n").unwrap();

        let paths = UserPaths::from_bases(
            temp.path().join("config"),
            temp.path().join("data"),
            temp.path().join("cache"),
        );
        paths.initialize(&packaged).unwrap();

        let text = std::fs::read_to_string(&paths.config_file).unwrap();
        assert!(text.contains("# retained"));
        assert!(text.contains(&path_text(&paths.db_dir)));
        let schema_dir = DataConfig::schema_in(&paths.defaults_dir);
        assert!(text.contains(&path_text(&schema_dir)));
        let copied_schema = schema_dir.join("schema.json");
        assert!(copied_schema.is_file());
        assert_eq!(
            std::fs::read_to_string(paths.data_dir.join(".defaults-revision")).unwrap(),
            "4\n"
        );

        std::fs::remove_file(&copied_schema).unwrap();
        std::fs::write(&paths.config_file, "[storage]\ndb_path = \"custom\"\n").unwrap();
        paths.initialize(&packaged).unwrap();
        assert!(
            !copied_schema.exists(),
            "deleted defaults must stay deleted"
        );
        assert!(
            std::fs::read_to_string(&paths.config_file)
                .unwrap()
                .contains("custom")
        );
    }

    #[test]
    fn revision_three_seeds_rules_and_restores_missing_directories_only() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let paths = UserPaths::from_bases(
            temp.path().join("config"),
            temp.path().join("data"),
            temp.path().join("cache"),
        );
        let packaged = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults");
        let demo = paths.defaults_dir.join(STARTER);
        std::fs::create_dir_all(&demo)?;
        std::fs::write(demo.join("manifest.json"), "my demo")?;
        std::fs::write(paths.data_dir.join(".defaults-revision"), "3\n")?;
        paths.initialize(&packaged)?;
        let schema = DataConfig::schema_in(&paths.defaults_dir).join("schema.json");
        let shipped = std::fs::read(DataConfig::schema_in(&packaged).join("schema.json"))?;
        assert_eq!(std::fs::read(&schema)?, shipped);
        assert_eq!(
            std::fs::read_to_string(demo.join("manifest.json"))?,
            "my demo"
        );
        assert!(!demo.join("ontology").exists());

        std::fs::write(&schema, "my rules")?;
        std::fs::remove_dir_all(paths.defaults_dir.join("example_data"))?;
        paths.initialize(&packaged)?;
        assert!(demo.join("ontology/schema.json").is_file());
        assert_eq!(std::fs::read_to_string(&schema)?, "my rules");

        std::fs::remove_dir_all(schema.parent().unwrap())?;
        paths.initialize(&packaged)?;
        assert_eq!(std::fs::read(&schema)?, shipped);
        std::fs::remove_dir_all(&paths.defaults_dir)?;
        paths.initialize(&packaged)?;
        assert_eq!(std::fs::read(schema)?, shipped);
        assert!(demo.join("manifest.json").is_file());
        Ok(())
    }

    #[test]
    fn revision_two_profiles_get_asterion_without_rewriting_saved_files() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let paths = UserPaths::from_bases(
            temp.path().join("config"),
            temp.path().join("data"),
            temp.path().join("cache"),
        );
        std::fs::create_dir_all(&paths.config_dir)?;
        std::fs::create_dir_all(&paths.defaults_dir)?;
        let marker = paths.data_dir.join(".defaults-revision");
        std::fs::write(&marker, "2\n")?;
        let custom = "[data]\nschema_dir = \"my-campaign\"\n";
        std::fs::write(&paths.config_file, custom)?;
        let local_file = paths.defaults_dir.join("personal.json");
        std::fs::write(&local_file, "{}\n")?;

        let packaged = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults");
        paths.initialize(&packaged)?;

        let manifest = Path::new(STARTER).join("manifest.json");
        assert_eq!(
            std::fs::read(paths.defaults_dir.join(&manifest))?,
            std::fs::read(packaged.join(&manifest))?
        );
        assert_eq!(std::fs::read_to_string(marker)?, "4\n");
        assert_eq!(std::fs::read_to_string(&paths.config_file)?, custom);
        assert_eq!(std::fs::read_to_string(local_file)?, "{}\n");
        Ok(())
    }

    #[test]
    fn world_paths_save_keeps_factory_hardware_defaults_pending_on_reload() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("u-forge.toml");
        std::fs::write(&path, include_str!("../../../defaults/config/u-forge.toml"))?;
        let config = AppConfig::load(&path)?;
        let paths = DataConfig {
            schema_dir: dir.path().join("ontology"),
            import_file: dir.path().join("world.jsonl"),
        };
        assert_eq!(config.persist_world_paths(&paths)?, path);

        let saved = AppConfig::load(&path)?;
        assert_eq!(saved.data.schema_dir, paths.schema_dir);
        assert_eq!(saved.data.import_file, paths.import_file);
        assert!(!saved.lemonade.hardware_profile_initialized);
        assert!(!saved.custom_hardware_profile);
        Ok(())
    }

    #[test]
    fn world_paths_schema_only_keeps_newer_import_file_and_custom_backend() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("u-forge.toml");
        let config = AppConfig::load(&path)?;
        let newer = "[lemonade]\nhardware_profile_initialized = false\n\
                     [embedding]\ngpu_weight = 87\n[chat.gpu]\nmodel = 'pinned'\n\
                     [data]\nimport_file = 'newer.jsonl' # keep this path\n";
        std::fs::write(&path, newer)?;
        let paths = DataConfig {
            schema_dir: dir.path().join("ontology"),
            ..config.data.clone()
        };
        config.persist_world_paths(&paths)?;

        let saved = AppConfig::load(&path)?;
        assert_eq!(saved.data.schema_dir, paths.schema_dir);
        assert_eq!(saved.data.import_file, Path::new("newer.jsonl"));
        assert!(saved.custom_hardware_profile);
        assert!(std::fs::read_to_string(&path)?.starts_with(newer));
        Ok(())
    }

    #[test]
    fn world_paths_save_rejects_conflicting_edits_without_partial_writes() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("u-forge.toml");
        std::fs::write(&path, "[data]\n")?;
        let config = AppConfig::load(&path)?;
        let paths = DataConfig {
            schema_dir: dir.path().join("ontology"),
            import_file: dir.path().join("world.jsonl"),
        };
        for key in ["schema_dir", "import_file"] {
            let newer = format!("[data]\n{key} = 'newer'\n");
            std::fs::write(&path, &newer)?;
            assert!(config.persist_world_paths(&paths).is_err(), "stale {key}");
            assert_eq!(std::fs::read_to_string(&path)?, newer);
        }
        Ok(())
    }

    #[test]
    fn stale_font_save_cannot_replace_a_new_tool_limit_or_automatic() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("custom.toml");
        std::fs::write(&path, "[chat]\n")?;
        for limit in [24, 5, ChatConfig::default_max_tool_turns()] {
            let stale = AppConfig::load_desktop_profile(&path)?;
            let mut writer = stale.clone();
            writer.chat.max_tool_turns = limit;
            stale.persist_settings(&writer)?;
            let saved = std::fs::read_to_string(&path)?;
            let mut draft = stale.clone();
            draft.ui.font_size += 1.;
            let result = stale.persist_settings(&draft);
            assert_eq!(AppConfig::load(&path)?.chat.max_tool_turns, limit);
            assert!(result.unwrap_err().to_string().contains("Reload"));
            assert_eq!(std::fs::read_to_string(&path)?, saved);
        }
        Ok(())
    }

    #[test]
    fn ui_save_keeps_newer_inference_edits_that_block_a_stale_settings_save() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("custom.toml");
        std::fs::write(&path, "[chat.gpu]\nmodel = 'original'\n")?;
        let stale = AppConfig::load(&path)?;
        let newer = "[chat.gpu]\nmodel = 'new' # keep pin\n\n[other]\ncustom = 42\n";
        std::fs::write(&path, newer)?;

        assert_eq!(stale.persist_ui_settings(16.0, 1.0, true, false)?, path);
        let saved = std::fs::read_to_string(&path)?;
        assert!(saved.starts_with(newer));
        let document: toml::Value = toml::from_str(&saved)?;
        assert_eq!(document["ui"]["font_size"].as_float(), Some(16.0));

        let error = stale.persist_settings(&stale).unwrap_err();
        assert!(error.to_string().contains("Inference preferences changed"));
        assert_eq!(std::fs::read_to_string(&path)?, saved);
        Ok(())
    }

    #[test]
    fn setup_and_mode_saves_reject_competing_profile_edits_before_writing() {
        use crate::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u-forge.toml");
        for mode in [None, Some(Performance)] {
            let mut baseline = AppConfig::default();
            baseline.lemonade.hardware_profile_initialized = true;
            baseline.chat.routing_preference = mode;
            for edit in 0..14 {
                std::fs::write(&path, toml::to_string(&baseline).unwrap()).unwrap();
                let stale = AppConfig::load(&path).unwrap();
                let mut other = stale.clone();
                match edit {
                    0 => other.chat.routing_preference = Some(PowerSaver),
                    1 => other.chat.preferred_device = ChatDevice::Cpu,
                    2 => other.chat.gpu.model = Some("new".into()),
                    3 => other.chat.cpu.model = Some("cpu-pin".into()),
                    4 => other.chat.reasoning_control = ReasoningControl::Reload,
                    5 => other.embedding.high_quality_embedding = true,
                    6 => other.models.default_gpu_runtime = GpuRuntimePreference::Vulkan,
                    7 => other.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled,
                    8 => other.chat.npu.model = Some("npu-pin".into()),
                    9 => other.models.embedding_model_preferences = vec!["replacement".into()],
                    10 => other.embedding.gpu_weight = 777,
                    11 => other.lemonade.max_loaded_models = 9,
                    12 => other.embedding.native_cpu_standard_model = Some("keep".into()),
                    _ => {
                        other.models.load_params.insert(
                            "custom".into(),
                            ModelLoadParams {
                                ctx_size: Some(2048),
                                ..Default::default()
                            },
                        );
                    }
                }
                stale.persist_settings(&other).unwrap();
                let before = std::fs::read(&path).unwrap();
                let mut mode_only = stale.clone();
                mode_only.chat.routing_preference = Some(PowerSaver);
                assert!(
                    stale.persist_settings(&mode_only).is_err(),
                    "Settings {mode:?} edit {edit}"
                );
                assert_eq!(std::fs::read(&path).unwrap(), before);
                assert!(
                    stale
                        .persist_lemonade_setup(
                            false,
                            ChatDevice::Gpu,
                            Some("old"),
                            ReasoningControl::Request
                        )
                        .is_err(),
                    "{mode:?} edit {edit}"
                );
                assert_eq!(std::fs::read(&path).unwrap(), before);
            }
        }
    }

    #[test]
    fn setup_keeps_inline_tables_narrow_and_protects_private_opt_in() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u-forge.toml");
        let save = |config: &AppConfig| {
            config.persist_lemonade_setup(
                false,
                ChatDevice::Cpu,
                Some("selected"),
                ReasoningControl::Request,
            )
        };
        save(&AppConfig::load(&path).unwrap()).unwrap();
        let inline = "chat = { routing_preference = 'performance', gpu = { model = 'untouched' } }\nembedding = { gpu_weight = 47 }\n";
        std::fs::write(&path, inline).unwrap();
        save(&AppConfig::load(&path).unwrap()).unwrap();
        let saved = AppConfig::load(&path).unwrap();
        assert_eq!(saved.chat.cpu.model.as_deref(), Some("selected"));
        assert_eq!(saved.chat.gpu.model.as_deref(), Some("untouched"));
        assert_eq!(saved.embedding.gpu_weight, 47);
        assert!(saved.chat.routing_preference.is_some());
        let opted_in = format!(
            "manual_routing_preference = 'power_saver'\n{}",
            std::fs::read_to_string(&path).unwrap()
        );
        std::fs::write(&path, &opted_in).unwrap();
        assert!(save(&saved).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), opted_in);
    }

    #[test]
    fn setup_persistence_preserves_comments_and_unknown_keys() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(
            &path,
            "# keep this comment\nunknown = 42\n\n[chat]\npreferred_device = \"cpu\"\n",
        )
        .unwrap();
        // Match the known profile at each Save. An unrelated unknown key
        // still survives even though full startup parsing would reject it.
        let load_known = || {
            let text = std::fs::read_to_string(&path).unwrap();
            let mut config = AppConfig::parse_profile(&text.replace("unknown = 42", "")).unwrap();
            config.source_path = Some(path.clone());
            config
        };
        let config = load_known();
        let written = config
            .persist_lemonade_setup(
                true,
                ChatDevice::Npu,
                Some("chat-model-FLM"),
                ReasoningControl::Reload,
            )
            .unwrap();
        assert_eq!(written, path);
        load_known()
            .persist_lemonade_setup(false, ChatDevice::Auto, None, ReasoningControl::Reload)
            .unwrap();
        let text = std::fs::read_to_string(written).unwrap();
        assert!(!text.contains("[chat.gpu]"));
        assert!(text.contains("# keep this comment"));
        assert!(text.contains("unknown = 42"));
        assert!(text.contains("preferred_device = \"auto\""));
        assert!(text.contains("reasoning_control = \"reload\""));
        assert!(text.contains("model = \"chat-model-FLM\""));
    }

    #[test]
    fn ui_persistence_preserves_comments_and_unrelated_sections() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(
            &path,
            "# keep this comment\n\n[chat]\npreferred_device = \"cpu\"\n",
        )
        .unwrap();
        let config = AppConfig {
            source_path: Some(path.clone()),
            ..AppConfig::default()
        };

        let written = config.persist_ui_settings(18.0, 24.0, true, true).unwrap();
        assert_eq!(written, path);
        let text = std::fs::read_to_string(written).unwrap();
        assert!(text.contains("# keep this comment"));
        assert!(text.contains("preferred_device = \"cpu\""));
        assert!(text.contains("font_size = 18.0"));
        assert!(text.contains("interface_size = 24.0"));
        assert!(text.contains("show_advanced_controls = true"));
        assert!(text.contains("window_controls_left = true"));

        let reloaded = AppConfig::load(&path).unwrap();
        assert_eq!(reloaded.ui.font_size, 18.0);
        assert_eq!(reloaded.ui.interface_size, 24.0);
        assert!(reloaded.ui.show_advanced_controls);
        assert!(reloaded.ui.window_controls_left);
    }

    #[test]
    fn universe_panel_nesting_defaults_on_and_round_trips_in_settings() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("config.toml");
        std::fs::write(&path, "[ui]\nfont_size = 17.0\n")?;
        let config = AppConfig::load(&path)?;
        assert!(config.ui.nest_universe_rows);
        let mut next = config.clone();
        next.ui.nest_universe_rows = false;
        config.persist_settings(&next)?;
        let flat = AppConfig::load(&path)?;
        assert!(!flat.ui.nest_universe_rows);
        flat.persist_settings(&config)?;
        assert!(AppConfig::load(&path)?.ui.nest_universe_rows);
        Ok(())
    }

    #[test]
    fn retrieval_persistence_round_trips_advanced_controls() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(&path, "# retained\n[ui]\nfont_size = 17.0\n").unwrap();
        let config = AppConfig {
            source_path: Some(path.clone()),
            ..AppConfig::default()
        };

        config.persist_retrieval_settings(35, 45, false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# retained"));
        assert!(text.contains("font_size = 17.0"));

        let reloaded = AppConfig::load(&path).unwrap();
        assert_eq!(reloaded.chat.fts_limit, 35);
        assert_eq!(reloaded.chat.semantic_limit, 45);
        assert!(!reloaded.chat.rerank);
    }

    #[test]
    fn legacy_saver_import_keeps_auto_slot_pin_and_device_restrictions_without_writing() {
        use crate::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
        let source = include_str!("config/fixtures/legacy-saver.toml");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("u-forge.toml");
        std::fs::write(&path, source).unwrap();
        let saved = AppConfig::load(&path).unwrap();
        assert_eq!(saved.manual_routing_preference, Some(Performance));
        assert_eq!(saved.chat.mode(), PowerSaver);
        assert_eq!(saved.chat.preferred_device, ChatDevice::Auto);
        assert_eq!(
            saved.chat.active_device_config().model,
            saved.chat.gpu.model
        );
        assert_eq!(saved.chat.gpu.model.as_deref(), Some("my-local-chat"));
        assert_eq!(
            saved.models.default_gpu_runtime,
            GpuRuntimePreference::Vulkan
        );
        assert_eq!(saved.embedding.standard, EmbeddingLaneConfig::default());
        assert_eq!(saved.reranking.llamacpp_device, LlamaCppDevice::Disabled);
        assert_eq!(std::fs::read_to_string(path).unwrap(), source);
    }

    #[test]
    fn legacy_embedding_flags_preserve_disabled_reranking_across_retrieval_changes() {
        use crate::routing_policy::ManualRoutingPreference::Performance;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("u-forge.toml");
        let profile = r#"[embedding]
gpu_enabled = false
cpu_enabled = true
[reranking]
llamacpp_device = "disabled"
[chat]
routing_preference = "performance"
"#;
        for flag in ["route_retrieval = true", "route_retrieval = false", ""] {
            std::fs::write(&path, format!("{profile}{flag}")).unwrap();
            let mut previous = None;
            for _ in 0..2 {
                let saved = AppConfig::load(&path).unwrap();
                saved.persist_settings(&saved).unwrap();
                let text = std::fs::read_to_string(&path).unwrap();
                assert!(!text.contains("route_retrieval"));
                if let Some(previous) = previous.replace(text.clone()) {
                    assert_eq!(previous, text);
                }
                let restarted = AppConfig::load(&path).unwrap();
                assert_eq!(restarted.chat.retrieval_preference(), Some(Performance));
                assert_eq!(
                    restarted.embedding.standard.llamacpp_device,
                    LlamaCppDevice::Cpu
                );
                assert_eq!(
                    restarted.reranking.llamacpp_device,
                    LlamaCppDevice::Disabled
                );
            }
        }
    }

    #[test]
    fn legacy_flags_supply_missing_reranking_device_even_with_empty_table() {
        let config = AppConfig::parse_profile(
            r#"[chat]
routing_preference = "performance"
route_retrieval = true
[embedding]
gpu_enabled = false
cpu_enabled = false
[reranking]
"#,
        )
        .unwrap();
        assert_eq!(config.reranking.llamacpp_device, LlamaCppDevice::Disabled);
    }

    #[test]
    fn first_discovery_does_not_reenable_disabled_reranking() {
        let mut config = AppConfig::parse_profile(
            r#"[lemonade]
hardware_profile_initialized = false
[chat]
routing_preference = "performance"
[reranking]
llamacpp_device = "disabled"
"#,
        )
        .unwrap();
        assert!(config.initialize_hardware_profile(&Default::default()));
        assert_eq!(config.reranking.llamacpp_device, LlamaCppDevice::Disabled);
    }

    #[test]
    fn omitted_mode_uses_performance_and_stale_saves_are_rejected() {
        use crate::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(
            &path,
            r#"# preserve
[chat]
route_retrieval = false
[models]
default_gpu_runtime = "vulkan"
[embedding]
gpu_weight = 91
gpu_enabled = false
npu_enabled = false
[lemonade]
hardware_profile_initialized = false
"#,
        )
        .unwrap();
        let chat_only = AppConfig::load(&path).unwrap();
        assert_eq!(chat_only.chat.mode(), Performance);
        assert_eq!(chat_only.chat.retrieval_preference(), Some(Performance));
        let mut draft = chat_only.clone();
        draft.chat.routing_preference = Some(Performance);
        chat_only.persist_settings(&draft).unwrap();
        let mut active = AppConfig::load(&path).unwrap();
        assert_eq!(active.chat.retrieval_preference(), Some(Performance));
        assert!(chat_only.persist_settings(&chat_only).is_err());
        assert!(
            chat_only
                .persist_lemonade_setup(false, ChatDevice::Auto, None, ReasoningControl::Request)
                .is_err()
        );
        assert!(active.initialize_hardware_profile(&Default::default()));
        assert_eq!(
            active.models.default_gpu_runtime,
            GpuRuntimePreference::Vulkan
        );
        assert_eq!(
            active.embedding.standard.llamacpp_device,
            LlamaCppDevice::Cpu
        );
        assert!(!active.embedding.standard.npu_enabled);
        assert!(!active.initialize_hardware_profile(&Default::default()));
        active.chat.routing_preference = Some(PowerSaver);
        AppConfig::load(&path)
            .unwrap()
            .persist_settings(&active)
            .unwrap();
        let saved = AppConfig::load(&path).unwrap();
        assert_eq!(saved.chat.retrieval_preference(), Some(PowerSaver));
        active.chat.routing_preference = None;
        assert_eq!(active.chat.retrieval_preference(), Some(Performance));
        saved.persist_settings(&active).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# preserve") && text.contains("gpu_weight = 91"));
        assert!(!text.contains("route_retrieval"));
        assert!(!text.contains("routing_preference"));
    }

    #[test]
    fn ordinary_chat_policy_round_trips_without_migrating_weights_or_opt_in() {
        use crate::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(
            &path,
            r#"# custom
[embedding]
gpu_weight = 77
gpu_enabled = false
cpu_enabled = false
npu_enabled = false
[models]
default_gpu_runtime = "vulkan"
[lemonade]
hardware_profile_initialized = true
[chat.gpu]
model = "keep"
"#,
        )
        .unwrap();
        let original = AppConfig::load(&path).unwrap();
        assert_eq!(original.chat.routing_preference, None);
        for mode in [Some(Performance), Some(PowerSaver), None] {
            let previous = AppConfig::load(&path).unwrap();
            let mut desired = previous.clone();
            desired.chat.routing_preference = mode;
            previous.persist_settings(&desired).unwrap();
            let saved = AppConfig::load(&path).unwrap();
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(saved.chat.routing_preference, mode);
            assert_eq!(saved.manual_routing_preference, None);
            assert_eq!(saved.chat.gpu.model.as_deref(), Some("keep"));
            assert_eq!(
                saved.models.default_gpu_runtime,
                GpuRuntimePreference::Vulkan
            );
            assert!(saved.lemonade.hardware_profile_initialized);
            assert_eq!(saved.embedding.gpu_weight, 77);
            assert!(!saved.embedding.standard.npu_enabled);
            assert_eq!(
                saved.embedding.standard.llamacpp_device,
                LlamaCppDevice::Disabled
            );
            assert!(previous.persist_settings(&previous).is_err());
            saved.persist_settings(&saved).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# custom"));
        assert!(!text.contains("routing_preference"));
        let pilot = format!("manual_routing_preference = 'performance'\n{text}");
        std::fs::write(&path, &pilot).unwrap();
        assert!(original.persist_settings(&original).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), pilot);
    }

    #[test]
    fn settings_reject_concurrent_device_only_changes_including_implicit_auto() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(&path, "[chat]\n").unwrap();
        let current = AppConfig::load(&path).unwrap();
        let mut desired = current.clone();
        desired.ui.font_size = 19.0;
        let other = AppConfig::load(&path).unwrap();
        other
            .persist_lemonade_setup(false, ChatDevice::Cpu, None, ReasoningControl::Request)
            .unwrap();
        let before = std::fs::read(&path).unwrap();
        assert!(current.persist_settings(&desired).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);

        let cpu = AppConfig::load(&path).unwrap();
        std::fs::write(&path, "[chat]\n").unwrap();
        assert!(cpu.persist_settings(&cpu).is_err());
        current.persist_settings(&desired).unwrap();
        assert_eq!(AppConfig::load(&path).unwrap().ui.font_size, 19.0);
    }

    #[test]
    fn settings_reject_pin_loss_on_empty_or_deleted_profile() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        for device in ["gpu", "cpu", "npu"] {
            std::fs::write(&path, format!("[chat.{device}]\nmodel = \"A\"\n")).unwrap();
            let current = AppConfig::load(&path).unwrap();
            let mut desired = current.clone();
            desired.ui.font_size = 19.0;

            std::fs::write(&path, "").unwrap();
            assert!(current.persist_settings(&desired).is_err());
            assert!(std::fs::read(&path).unwrap().is_empty());

            std::fs::remove_file(&path).unwrap();
            assert!(current.persist_settings(&desired).is_err());
            assert!(!path.exists());
        }
    }

    #[test]
    fn settings_first_save_can_create_profile_with_a_new_pin() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        let current = AppConfig::load(&path).unwrap();
        let mut desired = current.clone();
        desired.chat.gpu.model = Some("A".into());
        current.persist_settings(&desired).unwrap();
        let saved = AppConfig::load(&path).unwrap();
        assert_eq!(saved.chat.preferred_device, ChatDevice::Auto);
        assert_eq!(saved.chat.gpu.model.as_deref(), Some("A"));
    }

    #[test]
    fn settings_clear_only_the_auto_pin_and_reject_concurrent_pin_changes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(
            &path,
            r#"[chat]
preferred_device = "npu"
[chat.gpu]
model = "old"
temperature = 0.2
[chat.npu]
model = "keep"
[chat.cpu]
model = "also-keep"
"#,
        )
        .unwrap();
        let current = AppConfig::load(&path).unwrap();
        let mut desired = current.clone();
        desired.chat.preferred_device = ChatDevice::Auto;
        desired.chat.active_device_config_mut().model = None;
        current.persist_settings(&desired).unwrap();
        let restarted = AppConfig::load(&path).unwrap();
        assert_eq!(restarted.chat.preferred_device, ChatDevice::Auto);
        assert_eq!(restarted.chat.gpu.model, None);
        assert_eq!(
            restarted.chat.sampling.legacy[0].values.temperature,
            Some(0.2)
        );
        assert_eq!(restarted.chat.npu.model.as_deref(), Some("keep"));
        assert_eq!(restarted.chat.cpu.model.as_deref(), Some("also-keep"));

        restarted
            .persist_lemonade_setup(
                false,
                ChatDevice::Auto,
                Some("new"),
                ReasoningControl::Request,
            )
            .unwrap();
        let before = std::fs::read_to_string(&path).unwrap();
        assert!(restarted.persist_settings(&desired).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn full_settings_persistence_is_typed_lossless_and_removes_legacy_budgets() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.toml");
        std::fs::write(
            &path,
            "# retained header\ncustom_key = 42\n\n[chat]\nfts_limit = 7 # retained scalar comment\n\n[chat.agent]\nschema_summary_tokens = 31\ncumulative_request_tokens = 1234\ncumulative_tool_output_tokens = 567\n",
        )
        .unwrap();
        // Start from the actual migrated lanes, not the missing-file defaults.
        // Keep the unknown top-level key on disk to exercise the lossless merge.
        let source = std::fs::read_to_string(&path).unwrap();
        let mut current = AppConfig::parse_profile(&source.replace("custom_key = 42", "")).unwrap();
        current.source_path = Some(path.clone());
        let mut desired = current.clone();
        desired.chat.fts_limit = 37;
        desired.chat.semantic_limit = 29;
        desired.ui.font_size = 18.0;
        desired.embedding.high_quality_embedding = true;
        desired.lemonade.max_loaded_models = 4;

        let written = current.persist_settings(&desired).unwrap();
        assert_eq!(written, path);
        let text = std::fs::read_to_string(written).unwrap();
        assert!(text.contains("# retained header"));
        assert!(text.contains("custom_key = 42"));
        assert!(text.contains("fts_limit = 37 # retained scalar comment"));
        assert!(text.contains("semantic_limit = 29"));
        assert!(text.contains("font_size = 18.0"));
        assert!(text.contains("high_quality_embedding = true"));
        assert!(text.contains("max_loaded_models = 4"));
        assert!(!text.contains("schema_summary_tokens"));
        assert!(!text.contains("cumulative_request_tokens"));
        assert!(!text.contains("cumulative_tool_output_tokens"));
    }

    #[test]
    fn test_default_model_load_params() {
        let cfg = AppConfig::default();
        assert_eq!(cfg.models.ctx_size_for("embed-gemma-300m-FLM"), 2048);
        assert_eq!(
            cfg.models.ctx_size_for("ggml-org/embeddinggemma-300M-GGUF"),
            2048
        );
        assert_eq!(
            cfg.models
                .ctx_size_for("user.ggml-org/embeddinggemma-300M-GGUF"),
            2048
        );
        assert_eq!(cfg.models.ctx_size_for("bge-reranker-v2-m3-GGUF"), 8192);
        assert_eq!(cfg.models.ctx_size_for("Qwen3-Embedding-4B-GGUF"), 16384);
        assert_eq!(cfg.models.ctx_size_for("Qwen3-Embedding-8B-GGUF"), 32768);
        // Unknown model falls back to default
        assert_eq!(
            cfg.models.ctx_size_for("unknown-model-GGUF"),
            crate::DEFAULT_EMBEDDING_CONTEXT_TOKENS
        );
    }

    #[test]
    fn test_load_options_for_unknown_model_returns_defaults() {
        let cfg = AppConfig::default();
        let opts = cfg.models.load_options_for("unknown-model-GGUF");
        assert!(opts.ctx_size.is_none());
        assert!(opts.batch_size.is_none());
        assert!(opts.ubatch_size.is_none());
    }

    #[test]
    fn missing_profile_keeps_the_requested_save_path_without_creating_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.toml");
        let cfg = AppConfig::load(&path).unwrap();
        assert_eq!(cfg.source_path.as_ref(), Some(&path));
        assert!(!path.exists());
        assert_eq!(
            cfg.lemonade.hardware_profile_initialized,
            AppConfig::default().lemonade.hardware_profile_initialized
        );
    }

    #[test]
    fn test_load_full_toml() {
        let mut f = NamedTempFile::new().unwrap();
        write!(
            f,
            r#"
[embedding]
npu_enabled  = true
gpu_enabled  = true
cpu_enabled  = false
npu_weight   = 200
gpu_weight   = 75
cpu_weight   = 5

[lemonade]
max_loaded_models = 2

[storage]
db_path = "./tmp/kg"
embedding_dimensions = 1024
high_quality_embedding_dimensions = 2048
"#
        )
        .unwrap();

        let cfg = AppConfig::load(f.path()).unwrap();
        assert!(cfg.embedding.npu_enabled);
        assert!(cfg.embedding.gpu_enabled);
        assert!(!cfg.embedding.cpu_enabled);
        assert_eq!(cfg.embedding.npu_weight, 200);
        assert_eq!(cfg.embedding.gpu_weight, 75);
        assert_eq!(cfg.embedding.cpu_weight, 5);
        assert_eq!(cfg.lemonade.max_loaded_models, 2);
        assert_eq!(cfg.storage.db_path, PathBuf::from("./tmp/kg"));
        assert_eq!(
            cfg.storage.embedding_dimensions,
            crate::EMBEDDING_DIMENSIONS
        );
        assert_eq!(
            cfg.storage.high_quality_embedding_dimensions,
            crate::HIGH_QUALITY_EMBEDDING_DIMENSIONS
        );

        let mut draft = cfg.clone();
        draft.storage.embedding_dimensions = 32;
        draft.storage.high_quality_embedding_dimensions = 64;
        assert!(
            !toml::to_string(&draft.storage)
                .unwrap()
                .contains("dimensions")
        );
        cfg.persist_settings(&draft).unwrap();
        let saved = std::fs::read_to_string(f.path()).unwrap();
        assert!(!saved.contains("embedding_dimensions"));
        assert_eq!(
            AppConfig::load(f.path()).unwrap().storage.db_path,
            cfg.storage.db_path
        );
    }

    #[test]
    fn test_load_model_load_params_from_toml() {
        let mut f = NamedTempFile::new().unwrap();
        write!(
            f,
            r#"
[models.load_params]
"embed-gemma-300m-FLM"    = {{ ctx_size = 1024 }}
"my-custom-model-FLM"     = {{ ctx_size = 8192 }}
"bge-reranker-v2-m3-GGUF" = {{ ctx_size = 8192, batch_size = 512, ubatch_size = 512, llamacpp_args = "--threads 6" }}
"#
        )
        .unwrap();

        let cfg = AppConfig::load(f.path()).unwrap();
        assert_eq!(cfg.models.ctx_size_for("embed-gemma-300m-FLM"), 1024);
        assert_eq!(cfg.models.ctx_size_for("my-custom-model-FLM"), 8192);

        let rerank_opts = cfg.models.load_options_for("bge-reranker-v2-m3-GGUF");
        assert_eq!(rerank_opts.ctx_size, Some(8192));
        assert_eq!(rerank_opts.batch_size, Some(512));
        assert_eq!(rerank_opts.ubatch_size, Some(512));
        assert_eq!(rerank_opts.llamacpp_args.as_deref(), Some("--threads 6"));
    }

    #[test]
    fn test_load_partial_toml_uses_defaults_for_missing_fields() {
        let mut f = NamedTempFile::new().unwrap();
        write!(
            f,
            r#"
[embedding]
cpu_enabled = false
"#
        )
        .unwrap();

        let cfg = AppConfig::load(f.path()).unwrap();
        assert!(cfg.embedding.npu_enabled); // default
        assert!(cfg.embedding.gpu_enabled); // default
        assert!(!cfg.embedding.cpu_enabled); // overridden
        assert_eq!(cfg.embedding.npu_weight, 100); // default
    }

    fn backend(recipe: &str, backend: &str, devices: &[&str]) -> crate::lemonade::InstalledBackend {
        crate::lemonade::InstalledBackend {
            recipe: recipe.to_string(),
            backend: backend.to_string(),
            devices: devices.iter().map(|device| (*device).to_string()).collect(),
            state: "installed".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn first_run_profile_uses_npu_and_cuda_with_vram_balanced_lanes() {
        let catalog = crate::lemonade::LemonadeServerCatalog {
            backends: vec![
                backend("flm", "npu", &["amd_npu"]),
                backend("llamacpp", "cuda", &["nvidia_gpu"]),
                backend("llamacpp", "vulkan", &["nvidia_gpu"]),
            ],
            ..Default::default()
        };
        let mut config = AppConfig::default();
        config.lemonade.hardware_profile_initialized = false;

        assert!(config.initialize_hardware_profile(&catalog));
        assert!(config.lemonade.hardware_profile_initialized);
        assert!(config.embedding.standard.npu_enabled);
        assert_eq!(
            config.embedding.standard.llamacpp_device,
            LlamaCppDevice::Auto
        );
        assert_eq!(
            config.embedding.high_quality.llamacpp_device,
            LlamaCppDevice::Gpu
        );
        assert!(config.embedding.high_quality_embedding);
        assert_eq!(config.reranking.llamacpp_device, LlamaCppDevice::Auto);
        assert_eq!(
            config.models.default_gpu_runtime,
            GpuRuntimePreference::Vendor
        );
        assert_eq!(config.chat.preferred_device, ChatDevice::Auto);
    }

    #[test]
    fn first_run_profile_uses_vulkan_when_no_vendor_runtime_exists() {
        let catalog = crate::lemonade::LemonadeServerCatalog {
            backends: vec![backend("llamacpp", "vulkan", &["gpu"])],
            ..Default::default()
        };
        let mut config = AppConfig::default();
        config.lemonade.hardware_profile_initialized = false;

        assert!(config.initialize_hardware_profile(&catalog));
        assert_eq!(
            config.models.default_gpu_runtime,
            GpuRuntimePreference::Vulkan
        );
        assert_eq!(config.chat.preferred_device, ChatDevice::Auto);
        assert!(config.embedding.standard.npu_enabled);
    }

    #[test]
    fn first_run_profile_retains_amd_vendor_preference_from_vulkan_device() {
        let catalog = crate::lemonade::LemonadeServerCatalog {
            backends: vec![backend("llamacpp", "vulkan", &["amd_igpu"])],
            ..Default::default()
        };
        let mut config = AppConfig::default();
        config.lemonade.hardware_profile_initialized = false;

        assert!(config.initialize_hardware_profile(&catalog));
        assert_eq!(
            config.models.default_gpu_runtime,
            GpuRuntimePreference::Vendor
        );
        assert_eq!(
            config.models.gpu_backend_preference(&catalog),
            vec!["rocm".to_string(), "vulkan".to_string()]
        );
    }

    #[test]
    fn failed_system_info_keeps_first_run_profile_pending() {
        let mut catalog = crate::lemonade::LemonadeServerCatalog::default();
        catalog.diagnostics.system_info = Some("unavailable".to_string());
        let mut config = AppConfig::default();
        config.lemonade.hardware_profile_initialized = false;

        assert!(!config.initialize_hardware_profile(&catalog));
        assert!(!config.lemonade.hardware_profile_initialized);
        assert_eq!(config.chat.preferred_device, ChatDevice::Auto);
    }

    #[test]
    fn test_unknown_keys_are_rejected_at_each_config_path() {
        let cases = [
            ("top level", "unexpected_root = true\n", "unexpected_root"),
            (
                "embedding",
                "[embedding]\nunexpected_embedding = true\n",
                "unexpected_embedding",
            ),
            (
                "models",
                "[models]\nunexpected_models = true\n",
                "unexpected_models",
            ),
            (
                "model load params",
                "[models.load_params]\ncustom = { ctx_sze = 12 }\n",
                "ctx_sze",
            ),
            ("chat", "[chat]\nsearch_limt = 4\n", "search_limt"),
            (
                "chat device",
                "[chat.gpu]\ntemprature = 0.5\n",
                "temprature",
            ),
            (
                "chat agent",
                "[chat.agent]\nrepeeted_call_limit = 2\n",
                "repeeted_call_limit",
            ),
            (
                "storage",
                "[storage]\nembedding_dimensons = 768\n",
                "embedding_dimensons",
            ),
            (
                "data",
                "[data]\nimport_flie = 'world.jsonl'\n",
                "import_flie",
            ),
            ("ui", "[ui]\nfont_sze = 14.0\n", "font_sze"),
        ];

        for (path, source, unknown_key) in cases {
            let mut file = NamedTempFile::new().unwrap();
            write!(file, "{source}").unwrap();
            let error = AppConfig::load(file.path()).unwrap_err().to_string();
            assert!(
                error.contains(unknown_key),
                "error for {path} did not identify {unknown_key:?}: {error}"
            );
        }
    }
}
