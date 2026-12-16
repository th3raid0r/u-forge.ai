//! Embedding trait definitions and provider types.
//!
//! The [`EmbeddingProvider`] trait and supporting types live here.
//! The [`LemonadeProvider`] implementation lives in
//! [`crate::lemonade::embedding`] and is re-exported below.

use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

// ── Re-exports ────────────────────────────────────────────────────────────────
pub use crate::lemonade::embedding::LemonadeProvider;

// ─────────────────────────────────────────────────────────────────────────────
// Provider type identifiers
// ─────────────────────────────────────────────────────────────────────────────

/// Identifies which backend is powering an [`EmbeddingProvider`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum EmbeddingProviderType {
    /// Lemonade Server HTTP provider (AMD OpenAI-compatible API).
    Lemonade,
}

// ─────────────────────────────────────────────────────────────────────────────
// Model info (our own type — no fastembed dependency)
// ─────────────────────────────────────────────────────────────────────────────

/// Human-readable metadata about an embedding model.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingModelInfo {
    /// Model identifier as understood by the backend (e.g. `"nomic-embed-text"`).
    pub name: String,
    /// Output vector dimensionality.
    pub dimensions: usize,
    /// Free-form description.
    pub description: Option<String>,
}

/// Identity of an embedding function, not of a queue, device, or model alias.
/// Providers may assert equality only for the same proven function. A new
/// checkpoint, quantization, or an unverified execution variant must have a
/// different identity (or no identity if its provenance is unknown).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmbeddingSpace {
    /// Human-recognizable model identifier; never sufficient on its own.
    pub model: String,
    /// Immutable revision/digest of the actual artifact(s), including quantization.
    pub checkpoint_revision: String,
    /// Versioned input handling contract, including tokenizer, templates and limits.
    pub preprocessing: String,
    /// Versioned pooling and output normalization contract.
    pub output_transform: String,
    /// Proven implementation or equivalence class. Include variant/build when
    /// equivalence has not been established across them.
    pub implementation: String,
    pub dimensions: usize,
}

/// Approved GPU registrations. Context is part of the persisted preprocessing identity.
pub(crate) struct QwenProfile {
    pub model: &'static str,
    pub checkpoint: &'static str,
    pub context: usize,
    pub dimensions: usize,
}

impl QwenProfile {
    pub const DEFAULT: Self = Self {
        model: "Qwen3-Embedding-4B-GGUF",
        checkpoint: "Qwen/Qwen3-Embedding-4B-GGUF:Qwen3-Embedding-4B-Q8_0.gguf",
        context: 16384,
        dimensions: 2560,
    };

    pub const LEGACY: Self = Self {
        model: "Qwen3-Embedding-8B-GGUF",
        checkpoint: "Qwen/Qwen3-Embedding-8B-GGUF:Qwen3-Embedding-8B-Q8_0.gguf",
        context: 32768,
        dimensions: 4096,
    };

    pub fn for_model(id: &str) -> Option<Self> {
        [Self::DEFAULT, Self::LEGACY]
            .into_iter()
            .find(|p| p.model == id)
    }

    pub fn space(&self) -> EmbeddingSpace {
        EmbeddingSpace {
            model: self.model.into(),
            checkpoint_revision: self.checkpoint.into(),
            preprocessing: format!("qwen3-embedding:literal:{}:v1", self.context),
            output_transform: "qwen3-embedding:default-pooling:cosine:v1".into(),
            implementation: "lemonade:llamacpp:gpu:openai-embeddings:v1".into(),
            dimensions: self.dimensions,
        }
    }
}

impl EmbeddingSpace {
    /// Application-approved equivalence class for ordinary standard retrieval.
    /// Serving names and hardware remain in the live profile, not the index.
    pub(crate) fn standard_gemma() -> Self {
        Self {
            model: "google/embeddinggemma-300m".into(),
            checkpoint_revision: "lemonade:embed-gemma:300m+ggml-org:Q8_0:v1".into(),
            preprocessing: "embeddinggemma:literal:2048:v1".into(),
            output_transform: "embeddinggemma:default-pooling:cosine:v1".into(),
            implementation: "lemonade:openai-embeddings:standard:v1".into(),
            dimensions: 768,
        }
    }

    #[cfg(test)]
    pub(crate) fn old_cpu_fixture() -> Self {
        Self {
            model: "ggml-org/embeddinggemma-300M-GGUF".into(),
            checkpoint_revision: format!("gguf:sha256:{}", "a".repeat(64)),
            preprocessing:
                "lemond:openai-embedding-forward:v1;llamacpp:gguf-tokenizer-and-profile:v1".into(),
            output_transform:
                "llamacpp:gguf-pooling-and-profile;lemond:openai-embedding-forward:v1:float".into(),
            implementation: format!("owned-linux-llamacpp-cpu:v2:sha256:{}", "b".repeat(64)),
            dimensions: 768,
        }
    }

    /// The former CPU profile hashes the context and launch arguments together
    /// with binaries. It identifies an EmbedGemma lane but cannot certify
    /// equivalent preprocessing. Recompute, never relabel its vectors.
    pub(crate) fn legacy_cpu_gemma(&self) -> bool {
        let digest = |value: &str, prefix| {
            value
                .strip_prefix(prefix)
                .is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        self.dimensions == 768
            && matches!(
                self.model.as_str(),
                "ggml-org/embeddinggemma-300M-GGUF" | "user.ggml-org/embeddinggemma-300M-GGUF"
            )
            && digest(&self.checkpoint_revision, "gguf:sha256:")
            && digest(&self.implementation, "owned-linux-llamacpp-cpu:v2:sha256:")
            && self.preprocessing
                == "lemond:openai-embedding-forward:v1;llamacpp:gguf-tokenizer-and-profile:v1"
            && self.output_transform
                == "llamacpp:gguf-pooling-and-profile;lemond:openai-embedding-forward:v1:float"
    }

    #[cfg(any(test, all(target_os = "linux", feature = "native-search-fixture")))]
    pub(crate) fn fixture(model: &str, dimensions: usize) -> Self {
        Self {
            model: model.into(),
            checkpoint_revision: "test-fixture:v1".into(),
            preprocessing: "literal:v1".into(),
            output_transform: "test-f32:v1".into(),
            implementation: "deterministic-fixture:v1".into(),
            dimensions,
        }
    }

    /// Check that every required identity field is present. This validates
    /// the representation, not the evidence supplied by a provider.
    pub fn is_valid(&self) -> bool {
        self.dimensions > 0
            && [
                &self.model,
                &self.checkpoint_revision,
                &self.preprocessing,
                &self.output_transform,
                &self.implementation,
            ]
            .iter()
            .all(|value| !value.trim().is_empty())
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// EmbeddingProvider trait
// ─────────────────────────────────────────────────────────────────────────────

/// Core trait for all embedding backends.
///
/// Implementations must be `Send + Sync` so they can be shared across async tasks.
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// Expose the concrete service adapter without inferring admission support
    /// from a provider label or delegating priority to a queue submitter.
    #[doc(hidden)]
    fn as_lemonade(&self) -> Option<&LemonadeProvider> {
        None
    }

    /// Embed a single text string into a dense vector.
    async fn embed(&self, text: &str) -> Result<Vec<f32>>;

    /// Embed a batch of texts, returning one vector per input in the same order.
    async fn embed_batch(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>>;

    /// Number of dimensions in each output vector.
    fn dimensions(&self) -> Result<usize>;

    /// Maximum number of tokens the model can process in one call.
    fn max_tokens(&self) -> Result<usize>;

    /// Which backend powers this provider.
    fn provider_type(&self) -> EmbeddingProviderType;

    /// Optional model metadata.  Returns `None` when unavailable.
    fn model_info(&self) -> Option<EmbeddingModelInfo>;

    /// Immutable, evidenced identity covering both single and batch calls.
    /// An implementation must fail a call rather than emit vectors if its
    /// execution no longer satisfies this contract. Unknown providers can
    /// embed ad hoc but must not participate in a persisted semantic lane.
    fn embedding_space(&self) -> Option<EmbeddingSpace> {
        None
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::require_integration_url;

    async fn live_embedding_provider(url: &str) -> Option<LemonadeProvider> {
        let catalog = crate::lemonade::LemonadeServerCatalog::discover(url)
            .await
            .unwrap();
        let cfg = crate::config::AppConfig::default();
        let selector = crate::lemonade::ModelSelector::new(&catalog, &cfg.models, &cfg.embedding);
        let Some(selected) = selector.select_embedding_models().into_iter().next() else {
            eprintln!("SKIP: No downloaded embedding model available in catalog");
            return None;
        };
        let already_loaded: Vec<String> = catalog
            .loaded
            .iter()
            .map(|model| model.model_name.clone())
            .collect();
        Some(
            LemonadeProvider::new_with_load(
                url,
                &selected.model_id,
                &selected.load_opts,
                &already_loaded,
            )
            .await
            .unwrap_or_else(|err| {
                panic!(
                    "Failed to connect to Lemonade embedding model '{}': {err}",
                    selected.model_id
                )
            }),
        )
    }

    // ── Unit tests (no server required) ──────────────────────────────────────

    #[test]
    fn test_embedding_provider_type_serialize() {
        let t = EmbeddingProviderType::Lemonade;
        let json = serde_json::to_string(&t).unwrap();
        let back: EmbeddingProviderType = serde_json::from_str(&json).unwrap();
        assert_eq!(t, back);
    }

    #[test]
    fn test_embedding_model_info_fields() {
        let info = EmbeddingModelInfo {
            name: "embed-gemma-300m-FLM".to_string(),
            dimensions: 768,
            description: Some("Test model".to_string()),
        };
        assert_eq!(info.name, "embed-gemma-300m-FLM");
        assert_eq!(info.dimensions, 768);
        assert!(info.description.is_some());
    }

    #[test]
    fn embedding_space_requires_complete_evidence_and_round_trips() {
        let space = EmbeddingSpace {
            model: "fixture".into(),
            checkpoint_revision: "fixed-artifact:v1".into(),
            preprocessing: "literal:utf8:v1".into(),
            output_transform: "mean:l2:v1".into(),
            implementation: "fixture:v1".into(),
            dimensions: 3,
        };
        assert!(space.is_valid());
        let serialized = serde_json::to_string(&space).unwrap();
        assert_eq!(
            serde_json::from_str::<EmbeddingSpace>(&serialized).unwrap(),
            space
        );
        for different in [
            EmbeddingSpace {
                checkpoint_revision: "fixed-artifact:v2".into(),
                ..space.clone()
            },
            EmbeddingSpace {
                preprocessing: "literal:utf8:v2".into(),
                ..space.clone()
            },
            EmbeddingSpace {
                output_transform: "last-token:l2:v1".into(),
                ..space.clone()
            },
            EmbeddingSpace {
                implementation: "unverified-backend:v1".into(),
                ..space.clone()
            },
        ] {
            assert_ne!(different, space);
        }
        assert!(
            !EmbeddingSpace {
                implementation: " ".into(),
                ..space.clone()
            }
            .is_valid()
        );
        assert!(
            !EmbeddingSpace {
                dimensions: 0,
                ..space
            }
            .is_valid()
        );
    }

    // ── Integration tests (require a running Lemonade Server) ─────────────────

    #[tokio::test]
    async fn test_lemonade_provider_connect_and_dimensions() {
        let url = require_integration_url!();
        let Some(provider) = live_embedding_provider(&url).await else {
            return;
        };
        let dims = provider.dimensions().unwrap();
        assert!(dims > 0, "Expected non-zero dimensions, got {dims}");
        assert_eq!(provider.provider_type(), EmbeddingProviderType::Lemonade);
        let info = provider.model_info().unwrap();
        assert_eq!(info.name, provider.model);
        assert_eq!(info.dimensions, dims);
    }

    #[tokio::test]
    async fn test_lemonade_embed_batch() {
        let url = require_integration_url!();
        let Some(provider) = live_embedding_provider(&url).await else {
            return;
        };
        let dims = provider.dimensions().unwrap();

        let texts = vec![
            "First sentence.".to_string(),
            "Second sentence, a bit longer.".to_string(),
            "Third.".to_string(),
        ];
        let embeddings = provider.embed_batch(texts.clone()).await;
        assert!(
            embeddings.is_ok(),
            "embed_batch() failed: {:?}",
            embeddings.err()
        );
        let embeddings = embeddings.unwrap();
        assert_eq!(embeddings.len(), texts.len(), "Wrong number of embeddings");
        for emb in &embeddings {
            assert_eq!(emb.len(), dims, "Dimension mismatch in batch");
            assert!(
                emb.iter().all(|&x| x.is_finite()),
                "Non-finite value in batch embedding"
            );
        }
    }
}
