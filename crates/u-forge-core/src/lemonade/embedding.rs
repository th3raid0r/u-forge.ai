//! Lemonade-backed embedding provider.
//!
//! This module contains the [`LemonadeProvider`] implementation of
//! [`EmbeddingProvider`].  The trait definitions live in
//! [`crate::ai::embeddings`] and are dependency-free; this module handles
//! all Lemonade-specific HTTP logic.

use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_openai::types::embeddings::{
    CreateEmbeddingRequest, CreateEmbeddingResponse, Embedding, EmbeddingInput,
};
use async_openai::{Client, config::OpenAIConfig};
use async_trait::async_trait;
use tracing::info;

use crate::ai::embeddings::{
    EmbeddingModelInfo, EmbeddingProvider, EmbeddingProviderType, EmbeddingSpace,
};

#[cfg(target_os = "linux")]
use super::embedding_identity::EmbeddingIdentity;

use super::client::{
    LemonadeConnection, make_lemonade_openai_client, make_lemonade_openai_client_for,
};

// ── LemonadeProvider ──────────────────────────────────────────────────────────

/// Embedding provider backed by [Lemonade Server](https://github.com/lemonade-sdk/lemonade).
///
/// Uses the OpenAI-compatible `POST /api/v1/embeddings` endpoint.  The server
/// must be running before this provider is constructed; `new` probes the
/// dimensions by sending a single dummy request.
///
/// This provider is fully async — no Tokio threads are ever blocked (fixes BUG-5).
pub struct LemonadeProvider {
    client: Client<OpenAIConfig>,
    /// Model identifier, e.g. `"nomic-embed-text"`.
    pub model: String,
    /// Human-readable base URL, stored for model_info display only.
    pub base_url: String,
    /// Probed on construction.
    dimensions: usize,
    #[cfg(target_os = "linux")]
    identity: Option<EmbeddingIdentity>,
}

impl LemonadeProvider {
    /// Connect to a Lemonade Server instance and probe the embedding dimensions.
    ///
    /// Does **not** call `/api/v1/load` first — the model must already be loaded
    /// (or auto-loaded by the server on first request).  Use
    /// [`new_with_load`](Self::new_with_load) to explicitly load the model with
    /// custom options such as a larger context window.
    ///
    /// # Errors
    /// Returns an error if the server is unreachable or the model is not loaded.
    pub async fn new(base_url: &str, model: &str) -> Result<Self> {
        let client = make_lemonade_openai_client(base_url);
        Self::probe(client, base_url, model).await
    }

    pub async fn from_connection(connection: Arc<LemonadeConnection>, model: &str) -> Result<Self> {
        let client = make_lemonade_openai_client_for(&connection);
        Self::probe(client, connection.api_base(), model).await
    }

    /// Probe the model and establish its space if the loaded runtime can
    /// prove its provenance. An unknown space is available only for ad-hoc
    /// inference and is never admitted to a persisted vector lane.
    pub async fn from_connection_for_lane(
        connection: Arc<LemonadeConnection>,
        model: &str,
        load_opts: &super::ModelLoadOptions,
    ) -> Result<Self> {
        let provider = Self::from_connection(connection.clone(), model).await?;
        #[cfg(target_os = "linux")]
        {
            let mut provider = provider;
            if connection.ownership() == super::client::LemonadeOwnership::Embedded {
                match EmbeddingIdentity::attest(
                    connection,
                    model,
                    provider.dimensions,
                    load_opts.clone(),
                )
                .await
                {
                    Ok(identity) => provider.identity = Some(identity),
                    Err(error) => {
                        tracing::debug!(model, %error, "No verified embedding identity; provider is not eligible for vector lanes")
                    }
                }
            }
            Ok(provider)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = load_opts;
            Ok(provider)
        }
    }

    async fn request(&self, req: CreateEmbeddingRequest) -> Result<CreateEmbeddingResponse> {
        #[cfg(target_os = "linux")]
        if let Some(identity) = &self.identity {
            anyhow::ensure!(
                req.model == identity.space.model,
                "embedding model changed after verification"
            );
            let process = identity.begin().await?;
            let response = self.client.embeddings().create(req).await?;
            identity.confirm(&process).await?;
            anyhow::ensure!(
                response.model == identity.space.model,
                "embedding response was not for the verified model"
            );
            return Ok(response);
        }
        Ok(self.client.embeddings().create(req).await?)
    }

    async fn probe(client: Client<OpenAIConfig>, base_url: &str, model: &str) -> Result<Self> {
        let start = std::time::Instant::now();
        let probe_req = CreateEmbeddingRequest {
            model: model.to_string(),
            input: EmbeddingInput::StringArray(vec!["dimension probe".to_string()]),
            encoding_format: None,
            dimensions: None,
            user: None,
        };

        let probe_resp = client.embeddings().create(probe_req).await.map_err(|e| {
            anyhow!(
                "Failed to connect to Lemonade Server at {}: {}",
                base_url,
                e
            )
        })?;

        let dimensions = probe_resp
            .data
            .first()
            .map(|e| e.embedding.len())
            .ok_or_else(|| {
                anyhow!(
                    "Failed to probe embedding dimensions from Lemonade Server — \
                     check that model '{}' is loaded (run: lemonade pull {})",
                    model,
                    model
                )
            })?;

        info!(
            base_url,
            model,
            dimensions,
            duration_us = start.elapsed().as_micros() as u64,
            "LemonadeProvider connected"
        );

        Ok(Self {
            client,
            model: model.to_string(),
            base_url: base_url.to_string(),
            dimensions,
            #[cfg(target_os = "linux")]
            identity: None,
        })
    }

    /// Explicitly load `model` via `POST /api/v1/load` with the given options,
    /// then connect and probe embedding dimensions.
    ///
    /// Pass `already_loaded` (from the server catalog) to skip the round-trip
    /// when the model is already running.
    pub async fn new_with_load(
        base_url: &str,
        model: &str,
        load_opts: &crate::lemonade::ModelLoadOptions,
        already_loaded: &[String],
    ) -> Result<Self> {
        crate::lemonade::load_model(base_url, model, load_opts, already_loaded)
            .await
            .map_err(|e| {
                anyhow!(
                    "Failed to load model '{}' before connecting to Lemonade Server: {}",
                    model,
                    e
                )
            })?;
        Self::new(base_url, model).await
    }

    pub async fn from_connection_with_load(
        connection: Arc<LemonadeConnection>,
        model: &str,
        load_opts: &crate::lemonade::ModelLoadOptions,
        already_loaded: &[String],
    ) -> Result<Self> {
        crate::lemonade::load_model_with_connection(
            connection.clone(),
            model,
            load_opts,
            already_loaded,
        )
        .await
        .map_err(|e| anyhow!("Failed to load model '{model}' before connecting: {e}"))?;
        Self::from_connection(connection, model).await
    }
}

#[async_trait]
impl EmbeddingProvider for LemonadeProvider {
    async fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let req = CreateEmbeddingRequest {
            model: self.model.clone(),
            input: EmbeddingInput::StringArray(vec![text.to_string()]),
            encoding_format: None,
            dimensions: None,
            user: None,
        };

        let resp = self.request(req).await?;

        resp.data
            .into_iter()
            .next()
            .map(|e| e.embedding)
            .ok_or_else(|| anyhow!("Lemonade Server returned no embedding in response"))
    }

    async fn embed_batch(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>> {
        let req = CreateEmbeddingRequest {
            model: self.model.clone(),
            input: EmbeddingInput::StringArray(texts.clone()),
            encoding_format: None,
            dimensions: None,
            user: None,
        };

        let resp = self.request(req).await?;

        let received = resp.data.len();
        if let Some(vectors) = order_batch_response(resp.data, texts.len()) {
            return Ok(vectors);
        }

        tracing::debug!(
            expected = texts.len(),
            received,
            model = %self.model,
            "Invalid batch indexes or count — falling back to sequential single-embed calls"
        );
        let mut results = Vec::with_capacity(texts.len());
        for text in &texts {
            results.push(self.embed(text).await?);
        }
        Ok(results)
    }

    fn dimensions(&self) -> Result<usize> {
        Ok(self.dimensions)
    }

    fn max_tokens(&self) -> Result<usize> {
        Ok(crate::DEFAULT_EMBEDDING_CONTEXT_TOKENS)
    }

    fn provider_type(&self) -> EmbeddingProviderType {
        EmbeddingProviderType::Lemonade
    }

    fn embedding_space(&self) -> Option<EmbeddingSpace> {
        #[cfg(target_os = "linux")]
        if let Some(identity) = &self.identity {
            return (self.model == identity.space.model).then(|| identity.space.clone());
        }
        None
    }

    fn model_info(&self) -> Option<EmbeddingModelInfo> {
        Some(EmbeddingModelInfo {
            name: self.model.clone(),
            dimensions: self.dimensions,
            description: Some(format!("Lemonade Server model at {}", self.base_url)),
        })
    }
}

fn order_batch_response(mut data: Vec<Embedding>, expected: usize) -> Option<Vec<Vec<f32>>> {
    if data.len() != expected {
        return None;
    }
    data.sort_unstable_by_key(|item| item.index);
    // Exactly one result must address each input, even when the counts match.
    data.into_iter()
        .enumerate()
        .map(|(index, item)| (index == item.index as usize).then_some(item.embedding))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_response_requires_one_vector_per_input_index() {
        let item = |index, value| Embedding {
            index,
            object: "embedding".into(),
            embedding: vec![value],
        };
        assert_eq!(
            order_batch_response(vec![item(1, 20.0), item(0, 10.0)], 2),
            Some(vec![vec![10.0], vec![20.0]])
        );
        assert!(order_batch_response(vec![item(0, 10.0)], 2).is_none());
        assert!(order_batch_response(vec![item(0, 10.0), item(0, 20.0)], 2).is_none());
        assert!(order_batch_response(vec![item(0, 10.0), item(2, 20.0)], 2).is_none());
    }
}
