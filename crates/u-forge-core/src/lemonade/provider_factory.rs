//! Provider factory — builds live provider instances from [`SelectedModel`] values.
//!
//! [`ProviderFactory::build`] is the single entry point that replaces the 10
//! functions in `device_factory.rs` and the per-device constructors in
//! `hardware/`.  It branches on [`Capability`] and the model's recipe/backend
//! to construct the right provider, attach the GPU resource manager where
//! needed, and return a [`BuiltProvider`] ready for queue registration.
//!
//! # GPU resource manager attachment
//!
//! The factory attaches `gpu_manager` when the resolved backend targets shared
//! GPU memory:
//! - `llamacpp` + `rocm` / `vulkan` / `metal` → GPU
//! - `whispercpp` with a GPU manager provided → GPU (caller decides)
//! - `flm` (NPU) and `kokoro` (CPU) → never GPU-locked
//!
//! Pass `None` for `gpu_manager` when you know no GPU contention is possible
//! (e.g. CPU-only deployments).

use std::sync::Arc;

use anyhow::Result;
use tracing::info;

use crate::ai::embeddings::EmbeddingProvider;
use crate::ai::transcription::TranscriptionProvider;

use super::chat::LemonadeChatProvider;
use super::client::LemonadeConnection;
use super::embedding::LemonadeProvider;
use super::gpu_manager::GpuResourceManager;
use super::load::{ModelLoadOptions, load_model_for_recipe_with_connection};
use super::rerank::{LemonadeRerankProvider, RerankProvider};
use super::runtime::{LemonadeRuntime, LemonadeRuntimeProfile, ReasoningPolicy};
use super::selector::{SelectedModel, chat_device_slot};
use super::stt::LemonadeSttProvider;
use super::transcription::LemonadeTranscriptionProvider;
use super::tts::LemonadeTtsProvider;

// ── Capability ────────────────────────────────────────────────────────────────

/// The inference capability a provider supplies.
///
/// Passed to [`ProviderFactory::build`] to select the right provider type.
/// Stored on [`BuiltProvider`] so the queue builder can route to the correct
/// internal channel without inspecting the concrete type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    Embedding,
    Transcription,
    TextGeneration,
    TextToSpeech,
    Reranking,
}

// ── ProviderSlot ──────────────────────────────────────────────────────────────

/// Type-safe union of the provider objects the queue builder accepts.
///
/// The variants mirror the five [`Capability`] values.  Trait-object variants
/// (`Embedding`, `Transcription`) allow multiple concrete implementations to
/// share a slot; concrete-type variants (`Chat`, `Tts`) avoid an unnecessary
/// allocation where there is only one implementation.
pub enum ProviderSlot {
    Embedding(Arc<dyn EmbeddingProvider>),
    Transcription(Arc<dyn TranscriptionProvider>),
    Chat(Box<CoordinatedChatProvider>),
    Tts(Box<LemonadeTtsProvider>),
    Rerank(Arc<dyn RerankProvider>),
}

/// Chat provider plus the live profile coordinator required by every queued
/// non-streaming or streaming generation.
#[derive(Clone)]
pub struct CoordinatedChatProvider {
    pub provider: LemonadeChatProvider,
    pub runtime: Arc<LemonadeRuntime>,
    pub profile: LemonadeRuntimeProfile,
}

impl CoordinatedChatProvider {
    /// Candidate for the root provider cutover. Construct from the resolved
    /// profile before issuing any legacy/eager activation.
    #[allow(dead_code)]
    #[cfg(target_os = "linux")]
    pub(super) async fn staged_direct(
        &self,
        launcher: Arc<super::EmbeddedLemonade>,
    ) -> Result<super::chat::direct_admission::StagedDirectChat> {
        super::chat::direct_admission::StagedDirectChat::new(
            self.provider.clone(),
            self.runtime.clone(),
            &self.profile,
            launcher,
        )
        .await
    }
}

// ── BuiltProvider ─────────────────────────────────────────────────────────────

/// A live provider instance ready for registration with [`InferenceQueueBuilder`].
///
/// Produced by [`ProviderFactory::build`].
pub struct BuiltProvider {
    /// Human-readable label for logging, e.g. `"rocm/Gemma-4-26B-A4B-it-GGUF"`.
    pub name: String,
    /// The inference capability this provider supplies.
    pub capability: Capability,
    /// The wrapped provider instance.
    pub provider: ProviderSlot,
    /// Dispatch weight used by [`WeightedEmbedDispatcher`] for embedding
    /// workers.  Ignored for non-embedding capabilities (use any value).
    ///
    /// [`WeightedEmbedDispatcher`]: crate::queue::weighted::WeightedEmbedDispatcher
    pub weight: u32,
}

// ── ProviderFactory ───────────────────────────────────────────────────────────

/// Builds live provider instances from [`SelectedModel`] descriptors.
pub struct ProviderFactory;

impl ProviderFactory {
    /// Construct a provider for `selected` and return it wrapped in a
    /// [`BuiltProvider`].
    ///
    /// # Parameters
    /// - `selected`       — Model descriptor from [`ModelSelector`].
    /// - `capability`     — Which inference capability to wire up.
    /// - `base_url`       — Lemonade Server API base URL (e.g. `http://localhost:13305/api/v1`).
    /// - `weight`         — Dispatch weight (relevant only for `Embedding` workers).
    /// - `gpu_manager`    — Shared GPU lock; attach when the model will share GPU memory
    ///   with STT or LLM workloads.
    /// - `already_loaded` — Model IDs currently loaded on the server (from the catalog's
    ///   `loaded` field).  The load round-trip is skipped for any model whose ID appears
    ///   here.  Pass `&[]` to always send the load request.
    ///
    /// # Errors
    ///
    /// Returns an error if the server is unreachable, the model fails to load,
    /// or (for embedding) the dimension probe fails.
    ///
    /// [`ModelSelector`]: super::selector::ModelSelector
    pub async fn build(
        selected: &SelectedModel,
        capability: Capability,
        base_url: &str,
        weight: u32,
        gpu_manager: Option<Arc<GpuResourceManager>>,
        already_loaded: &[String],
    ) -> Result<BuiltProvider> {
        let connection = Arc::new(LemonadeConnection::external(base_url)?);
        Self::build_with_connection(
            selected,
            capability,
            connection,
            weight,
            gpu_manager,
            already_loaded,
        )
        .await
    }

    pub async fn build_with_connection(
        selected: &SelectedModel,
        capability: Capability,
        connection: Arc<LemonadeConnection>,
        weight: u32,
        gpu_manager: Option<Arc<GpuResourceManager>>,
        already_loaded: &[String],
    ) -> Result<BuiltProvider> {
        let model_id = &selected.model_id;
        let load_opts = Self::merge_backend(&selected.load_opts, selected.backend.as_deref());
        let name = Self::provider_name(selected);

        let provider = match capability {
            Capability::Embedding => {
                Self::build_embedding(
                    &connection,
                    model_id,
                    &selected.recipe,
                    &load_opts,
                    already_loaded,
                    &name,
                )
                .await?
            }
            Capability::Reranking => {
                Self::build_reranker(
                    &connection,
                    model_id,
                    &selected.recipe,
                    &load_opts,
                    already_loaded,
                    &name,
                )
                .await?
            }
            Capability::Transcription => {
                Self::build_stt(
                    &connection,
                    model_id,
                    &load_opts,
                    &selected.recipe,
                    gpu_manager,
                    already_loaded,
                    &name,
                )
                .await?
            }
            Capability::TextGeneration => {
                Self::build_llm(&connection, selected, gpu_manager, &name).await?
            }
            Capability::TextToSpeech => Self::build_tts(&connection, model_id, &name),
        };

        Ok(BuiltProvider {
            name,
            capability,
            provider,
            weight,
        })
    }

    // ── Private build helpers ─────────────────────────────────────────────────

    async fn build_embedding(
        connection: &Arc<LemonadeConnection>,
        model_id: &str,
        recipe: &str,
        load_opts: &ModelLoadOptions,
        already_loaded: &[String],
        name: &str,
    ) -> Result<ProviderSlot> {
        load_model_for_recipe_with_connection(
            connection.clone(),
            model_id,
            recipe,
            load_opts,
            already_loaded,
        )
        .await?;
        let provider =
            LemonadeProvider::from_connection_for_lane(connection.clone(), model_id, load_opts)
                .await?;
        info!(model = model_id, name, dimensions = ?provider.dimensions(), "Embedding provider built");
        Ok(ProviderSlot::Embedding(Arc::new(provider)))
    }

    async fn build_reranker(
        connection: &Arc<LemonadeConnection>,
        model_id: &str,
        recipe: &str,
        load_opts: &ModelLoadOptions,
        already_loaded: &[String],
        name: &str,
    ) -> Result<ProviderSlot> {
        let provider = LemonadeRerankProvider::from_connection(connection.clone(), model_id);
        load_model_for_recipe_with_connection(
            connection.clone(),
            model_id,
            recipe,
            load_opts,
            already_loaded,
        )
        .await?;
        info!(model = model_id, name, "Reranker provider built");
        Ok(ProviderSlot::Rerank(Arc::new(provider)))
    }

    async fn build_stt(
        connection: &Arc<LemonadeConnection>,
        model_id: &str,
        _load_opts: &ModelLoadOptions,
        recipe: &str,
        gpu_manager: Option<Arc<GpuResourceManager>>,
        _already_loaded: &[String],
        name: &str,
    ) -> Result<ProviderSlot> {
        // whispercpp with a GPU manager → GPU-locked STT (enforces sharing policy).
        // flm (NPU) or whispercpp without a GPU manager → simple provider, no lock.
        let provider: Arc<dyn TranscriptionProvider> = if recipe == "whispercpp" {
            if let Some(gpu) = gpu_manager {
                info!(model = model_id, name, "STT provider built (GPU-locked)");
                Arc::new(LemonadeSttProvider::from_connection(
                    connection.clone(),
                    model_id,
                    gpu,
                ))
            } else {
                info!(model = model_id, name, "STT provider built (no GPU lock)");
                Arc::new(LemonadeTranscriptionProvider::from_connection(
                    connection.clone(),
                    model_id,
                ))
            }
        } else {
            // FLM (NPU) or any other recipe — no GPU contention.
            info!(
                model = model_id,
                name, "STT provider built (NPU/CPU, no GPU lock)"
            );
            Arc::new(LemonadeTranscriptionProvider::from_connection(
                connection.clone(),
                model_id,
            ))
        };

        Ok(ProviderSlot::Transcription(provider))
    }

    pub(super) fn prepare_llm(
        connection: &Arc<LemonadeConnection>,
        selected: &SelectedModel,
        gpu_manager: Option<Arc<GpuResourceManager>>,
    ) -> CoordinatedChatProvider {
        let model_id = &selected.model_id;
        let load_opts = Self::merge_backend(&selected.load_opts, selected.backend.as_deref());
        let gpu = if Self::backend_uses_gpu(selected) {
            gpu_manager
        } else {
            None
        };
        let provider = LemonadeChatProvider::from_connection(connection.clone(), model_id, gpu);
        let runtime = Arc::new(LemonadeRuntime::from_connection(connection.clone()));
        let device =
            chat_device_slot(&selected.recipe, selected.backend.as_deref()).map(str::to_owned);
        let profile = LemonadeRuntimeProfile::new(model_id, false, load_opts)
            .with_checkpoint(selected.checkpoint.clone())
            .with_backend_profile(selected.recipe.clone(), selected.backend.clone(), device)
            .with_reasoning(
                ReasoningPolicy::Default,
                crate::config::ReasoningControl::Request,
                selected.reasoning_capable,
            );
        CoordinatedChatProvider {
            provider,
            runtime,
            profile,
        }
    }

    async fn build_llm(
        connection: &Arc<LemonadeConnection>,
        selected: &SelectedModel,
        gpu_manager: Option<Arc<GpuResourceManager>>,
        name: &str,
    ) -> Result<ProviderSlot> {
        let chat = Self::prepare_llm(connection, selected, gpu_manager);
        // Build-time activation also uses live health authority; the lease is
        // released immediately because no request has started yet.
        drop(chat.runtime.acquire(&chat.profile).await?);
        info!(
            model = selected.model_id,
            name,
            gpu_locked = chat.provider.gpu.is_some(),
            "LLM provider built"
        );
        Ok(ProviderSlot::Chat(Box::new(chat)))
    }

    fn build_tts(connection: &Arc<LemonadeConnection>, model_id: &str, name: &str) -> ProviderSlot {
        let provider = LemonadeTtsProvider::from_connection(connection.clone(), model_id);
        info!(model = model_id, name, "TTS provider built");
        ProviderSlot::Tts(Box::new(provider))
    }

    // ── Internal helpers ──────────────────────────────────────────────────────

    /// Copy `opts` and inject the resolved llamacpp backend.
    ///
    /// The selector stores the resolved backend on `SelectedModel.backend`; the
    /// `ModelLoadOptions` returned by `ModelConfig::load_options_for` does not
    /// include it.  This merge ensures the `/api/v1/load` call specifies the
    /// correct backend so the server doesn't auto-select a different one.
    fn merge_backend(opts: &ModelLoadOptions, backend: Option<&str>) -> ModelLoadOptions {
        ModelLoadOptions {
            ctx_size: opts.ctx_size,
            batch_size: opts.batch_size,
            ubatch_size: opts.ubatch_size,
            llamacpp_backend: backend.map(String::from),
            llamacpp_args: opts.llamacpp_args.clone(),
        }
    }

    /// Returns `true` when the model's resolved backend occupies shared GPU memory.
    ///
    /// Used to decide whether to attach the `GpuResourceManager`.  Only
    /// GPU recipes and llamacpp models with a GPU backend need the lock;
    /// FLM (NPU) and CPU llamacpp run on dedicated or non-contended resources.
    fn backend_uses_gpu(selected: &SelectedModel) -> bool {
        chat_device_slot(&selected.recipe, selected.backend.as_deref()) == Some("gpu")
    }

    /// Build a human-readable worker name for logging.
    ///
    /// Prefers `backend/model_id` for llamacpp models (e.g. `"rocm/llm.gguf"`),
    /// falls back to `recipe/model_id` for all others (e.g. `"flm/embed-gemma-FLM"`).
    fn provider_name(selected: &SelectedModel) -> String {
        match &selected.backend {
            Some(backend) => format!("{}/{}", backend, selected.model_id),
            None => format!("{}/{}", selected.recipe, selected.model_id),
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lemonade::load::ModelLoadOptions;
    use crate::lemonade::selector::{QualityTier, SelectedModel};

    fn sel(model_id: &str, recipe: &str, backend: Option<&str>) -> SelectedModel {
        SelectedModel {
            model_id: model_id.to_string(),
            recipe: recipe.to_string(),
            backend: backend.map(String::from),
            load_opts: ModelLoadOptions::default(),
            quality_tier: QualityTier::NotApplicable,
            checkpoint: String::new(),
            max_context_window: None,
            tool_capable: false,
            reasoning_capable: false,
            diagnostics: Vec::new(),
        }
    }

    // ── provider_name ─────────────────────────────────────────────────────────

    #[test]
    fn test_name_llamacpp_uses_backend() {
        let s = sel("embed.gguf", "llamacpp", Some("rocm"));
        assert_eq!(ProviderFactory::provider_name(&s), "rocm/embed.gguf");
    }

    #[test]
    fn test_name_llamacpp_vulkan() {
        let s = sel("llm.gguf", "llamacpp", Some("vulkan"));
        assert_eq!(ProviderFactory::provider_name(&s), "vulkan/llm.gguf");
    }

    #[test]
    fn test_name_llamacpp_cpu() {
        let s = sel("embed.gguf", "llamacpp", Some("cpu"));
        assert_eq!(ProviderFactory::provider_name(&s), "cpu/embed.gguf");
    }

    #[test]
    fn test_name_flm_uses_recipe() {
        let s = sel("embed-gemma-FLM", "flm", None);
        assert_eq!(ProviderFactory::provider_name(&s), "flm/embed-gemma-FLM");
    }

    #[test]
    fn test_name_kokoro_uses_recipe() {
        let s = sel("kokoro-v1", "kokoro", None);
        assert_eq!(ProviderFactory::provider_name(&s), "kokoro/kokoro-v1");
    }

    #[test]
    fn test_name_whispercpp_uses_recipe() {
        let s = sel("Whisper-Large-v3-Turbo", "whispercpp", None);
        assert_eq!(
            ProviderFactory::provider_name(&s),
            "whispercpp/Whisper-Large-v3-Turbo"
        );
    }

    // ── backend_uses_gpu ──────────────────────────────────────────────────────

    #[test]
    fn test_gpu_llamacpp_cuda() {
        assert!(ProviderFactory::backend_uses_gpu(&sel(
            "m",
            "llamacpp",
            Some("cuda")
        )));
    }

    #[test]
    fn test_gpu_llamacpp_rocm() {
        assert!(ProviderFactory::backend_uses_gpu(&sel(
            "m",
            "llamacpp",
            Some("rocm")
        )));
    }

    #[test]
    fn test_gpu_llamacpp_vulkan() {
        assert!(ProviderFactory::backend_uses_gpu(&sel(
            "m",
            "llamacpp",
            Some("vulkan")
        )));
    }

    #[test]
    fn test_gpu_llamacpp_metal() {
        assert!(ProviderFactory::backend_uses_gpu(&sel(
            "m",
            "llamacpp",
            Some("metal")
        )));
    }

    #[test]
    fn test_no_gpu_llamacpp_cpu() {
        assert!(!ProviderFactory::backend_uses_gpu(&sel(
            "m",
            "llamacpp",
            Some("cpu")
        )));
    }

    #[test]
    fn test_no_gpu_flm() {
        assert!(!ProviderFactory::backend_uses_gpu(&sel("m", "flm", None)));
    }

    #[test]
    fn test_no_gpu_whispercpp() {
        assert!(!ProviderFactory::backend_uses_gpu(&sel(
            "m",
            "whispercpp",
            None
        )));
    }

    #[test]
    fn test_no_gpu_kokoro() {
        assert!(!ProviderFactory::backend_uses_gpu(&sel(
            "m", "kokoro", None
        )));
    }

    // ── merge_backend ─────────────────────────────────────────────────────────

    #[test]
    fn test_merge_backend_injects_backend() {
        let opts = ModelLoadOptions {
            ctx_size: Some(4096),
            ..Default::default()
        };
        let merged = ProviderFactory::merge_backend(&opts, Some("rocm"));
        assert_eq!(merged.ctx_size, Some(4096));
        assert_eq!(merged.llamacpp_backend.as_deref(), Some("rocm"));
    }

    #[test]
    fn test_merge_backend_none_leaves_unset() {
        let opts = ModelLoadOptions {
            ctx_size: Some(2048),
            ..Default::default()
        };
        let merged = ProviderFactory::merge_backend(&opts, None);
        assert_eq!(merged.ctx_size, Some(2048));
        assert!(merged.llamacpp_backend.is_none());
    }

    #[test]
    fn test_merge_backend_preserves_all_fields() {
        let opts = ModelLoadOptions {
            ctx_size: Some(8192),
            batch_size: Some(512),
            ubatch_size: Some(256),
            llamacpp_args: Some("--some-flag".to_string()),
            llamacpp_backend: None,
        };
        let merged = ProviderFactory::merge_backend(&opts, Some("vulkan"));
        assert_eq!(merged.ctx_size, Some(8192));
        assert_eq!(merged.batch_size, Some(512));
        assert_eq!(merged.ubatch_size, Some(256));
        assert_eq!(merged.llamacpp_args.as_deref(), Some("--some-flag"));
        assert_eq!(merged.llamacpp_backend.as_deref(), Some("vulkan"));
    }

    // ── Integration (requires running Lemonade Server) ────────────────────────

    #[tokio::test]
    async fn test_build_embedding_provider() {
        let url = crate::test_helpers::require_integration_url!();
        let catalog = crate::lemonade::LemonadeServerCatalog::discover(&url)
            .await
            .unwrap();

        let Some(model) = catalog
            .downloaded_models_with_label("embeddings")
            .into_iter()
            .next()
        else {
            eprintln!("SKIP: no downloaded embedding model");
            return;
        };

        let selected = SelectedModel {
            model_id: model.id.clone(),
            recipe: model.recipe.clone(),
            backend: None,
            load_opts: ModelLoadOptions::default(),
            quality_tier: QualityTier::Standard,
            checkpoint: model.checkpoint.clone(),
            max_context_window: model.max_context_window,
            tool_capable: model.supports_tool_calling(),
            reasoning_capable: model.supports_reasoning(),
            diagnostics: Vec::new(),
        };

        let built = ProviderFactory::build(&selected, Capability::Embedding, &url, 100, None, &[])
            .await
            .expect("build embedding provider");

        assert_eq!(built.capability, Capability::Embedding);
        assert_eq!(built.weight, 100);
        assert!(matches!(built.provider, ProviderSlot::Embedding(_)));
    }
}
