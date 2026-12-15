//! Provider factory — builds live provider instances from [`SelectedModel`] values.
//!
//! [`ProviderFactory::build`] is the single entry point that replaces the 10
//! functions in `device_factory.rs` and the per-device constructors in
//! `hardware/`.  It branches on [`Capability`] and the model's recipe/backend
//! to return a [`BuiltProvider`] ready for queue registration.
//!
//! The recipe selects speech contention policy, not a separate device lock.

use std::sync::Arc;

use anyhow::Result;
use tracing::info;

use crate::ai::embeddings::EmbeddingProvider;
use crate::ai::transcription::TranscriptionProvider;

use super::chat::LemonadeChatProvider;
use super::client::LemonadeConnection;
use super::embedding::LemonadeProvider;
use super::load::ModelLoadOptions;
use super::rerank::{LemonadeRerankProvider, RerankProvider};
use super::retrieval::RetrievalProfile;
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
    /// Compatibility metadata only; the queue ignores this value.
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
    /// - `weight`         — Compatibility metadata; not a routing input.
    /// - `already_loaded` — Compatibility hint only. Retrieval never uses a
    ///   catalog snapshot to authorize profile reuse.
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
        already_loaded: &[String],
    ) -> Result<BuiltProvider> {
        let connection = Arc::new(LemonadeConnection::external(base_url)?);
        Self::build_with_connection(selected, capability, connection, weight, already_loaded).await
    }

    pub async fn build_with_connection(
        selected: &SelectedModel,
        capability: Capability,
        connection: Arc<LemonadeConnection>,
        weight: u32,
        _already_loaded: &[String],
    ) -> Result<BuiltProvider> {
        let model_id = &selected.model_id;
        let load_opts = Self::merge_backend(&selected.load_opts, selected.backend.as_deref());
        let name = Self::provider_name(selected);

        let provider = match capability {
            Capability::Embedding => {
                let profile = RetrievalProfile::selected(selected, load_opts.clone());
                let provider = LemonadeProvider::activate(
                    connection.clone(),
                    model_id,
                    Some(profile),
                    Some(load_opts),
                )
                .await?;
                info!(model = model_id, name, dimensions = ?provider.dimensions(), "Embedding provider built");
                ProviderSlot::Embedding(Arc::new(provider))
            }
            Capability::Reranking => {
                let provider =
                    LemonadeRerankProvider::from_connection(connection.clone(), model_id)
                        .with_profile(RetrievalProfile::selected(selected, load_opts));
                ProviderSlot::Rerank(Arc::new(provider))
            }
            Capability::Transcription => {
                // Fail fast at provider entry, not ahead of a queue backlog.
                let provider: Arc<dyn TranscriptionProvider> = if selected.recipe == "whispercpp" {
                    let mut provider =
                        LemonadeSttProvider::from_connection(connection.clone(), model_id);
                    provider.selection = Some(selected.into());
                    Arc::new(provider)
                } else {
                    let mut provider = LemonadeTranscriptionProvider::from_connection(
                        connection.clone(),
                        model_id,
                    );
                    provider.selection = Some(selected.into());
                    Arc::new(provider)
                };
                ProviderSlot::Transcription(provider)
            }
            Capability::TextGeneration => Self::build_llm(&connection, selected, &name).await?,
            Capability::TextToSpeech => Self::build_tts(&connection, selected, &name),
        };

        Ok(BuiltProvider {
            name,
            capability,
            provider,
            weight,
        })
    }

    // ── Private build helpers ─────────────────────────────────────────────────

    pub(super) fn prepare_llm(
        connection: &Arc<LemonadeConnection>,
        selected: &SelectedModel,
    ) -> CoordinatedChatProvider {
        let model_id = &selected.model_id;
        let load_opts = Self::merge_backend(&selected.load_opts, selected.backend.as_deref());
        let provider = LemonadeChatProvider::from_connection(connection.clone(), model_id);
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
        name: &str,
    ) -> Result<ProviderSlot> {
        let chat = Self::prepare_llm(connection, selected);
        // Build-time activation also uses live health authority; the lease is
        // released immediately because no request has started yet.
        drop(chat.runtime.acquire(&chat.profile).await?);
        info!(model = selected.model_id, name, "LLM provider built");
        Ok(ProviderSlot::Chat(Box::new(chat)))
    }

    fn build_tts(
        connection: &Arc<LemonadeConnection>,
        selected: &SelectedModel,
        name: &str,
    ) -> ProviderSlot {
        let model_id = selected.model_id.as_str();
        let mut provider = LemonadeTtsProvider::from_connection(connection.clone(), model_id);
        provider.selection = Some(selected.into());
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
            llamacpp_device: opts.llamacpp_device.clone(),
            llamacpp_args: opts.llamacpp_args.clone(),
        }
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

    #[test]
    fn prepared_chat_keeps_device_evidence_for_profile_validation() {
        let connection = Arc::new(LemonadeConnection::external("http://127.0.0.1:1/v1").unwrap());
        for (recipe, backend, device) in [
            ("llamacpp", Some("cuda"), "gpu"),
            ("llamacpp", Some("rocm"), "gpu"),
            ("llamacpp", Some("vulkan"), "gpu"),
            ("llamacpp", Some("metal"), "gpu"),
            ("llamacpp", Some("cpu"), "cpu"),
            ("flm", None, "npu"),
        ] {
            let chat = ProviderFactory::prepare_llm(&connection, &sel("m", recipe, backend));
            assert_eq!(chat.profile.device.as_deref(), Some(device));
            assert_eq!(chat.profile.backend.as_deref(), backend);
        }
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
            llamacpp_device: None,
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

    // The first downloaded embedding may be a GGUF. Exercise the actual FLM
    // registration separately, including the post-probe query and reply tag.
    #[tokio::test]
    async fn exact_dynamic_flm_embed_gemma_query() {
        const ID: &str = "embed-gemma-300m-FLM";
        let url = crate::test_helpers::require_integration_url!();
        let catalog = crate::lemonade::LemonadeServerCatalog::discover(&url)
            .await
            .unwrap();
        if !catalog.models.iter().any(|m| m.id == ID && m.downloaded) {
            eprintln!("SKIP {ID}: exact registration not cached");
            return;
        }
        let mut selected = sel(ID, "flm", None);
        selected.quality_tier = QualityTier::Standard;
        selected.checkpoint = "embed-gemma:300m".into();
        let built = ProviderFactory::build(&selected, Capability::Embedding, &url, 100, &[])
            .await
            .expect("activate exact FLM EmbedGemma");
        let ProviderSlot::Embedding(provider) = built.provider else {
            panic!("expected embedding provider");
        };
        assert_eq!(
            provider.embedding_space(),
            Some(crate::ai::embeddings::EmbeddingSpace::standard_gemma())
        );
        let vector = provider.embed("query probe").await.unwrap();
        assert_eq!(vector.len(), 768);
        assert!(vector.iter().all(|x| x.is_finite()));
        eprintln!("{ID}: standard probe and query succeeded");
    }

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

        let built = ProviderFactory::build(&selected, Capability::Embedding, &url, 100, &[])
            .await
            .expect("build embedding provider");

        assert_eq!(built.capability, Capability::Embedding);
        assert_eq!(built.weight, 100);
        assert!(matches!(built.provider, ProviderSlot::Embedding(_)));
    }
}
