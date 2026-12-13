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

// Kept crate-internal until the complete serving cohort honors admission.
#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "staged for combined embedding/chat cutover")]
pub(crate) mod admitted;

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

        single_vector(resp.data)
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

fn single_vector(data: Vec<Embedding>) -> Result<Vec<f32>> {
    let [item]: [Embedding; 1] = data.try_into().map_err(|_| {
        anyhow!("Lemonade Server did not return exactly one embedding for the input")
    })?;
    anyhow::ensure!(item.index == 0, "Invalid singleton embedding index");
    Ok(item.embedding)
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

    #[tokio::test]
    async fn queued_bulk_preserves_http_batches_order_and_sequential_fallback() {
        use crate::lemonade::{BuiltProvider, Capability, ProviderSlot};
        use crate::queue::{CancellationToken, InferenceQueueBuilder};
        use serde_json::{Value, json};
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        let texts = (0..35).map(|i| i.to_string()).collect::<Vec<_>>();
        let mut expected = vec![
            vec!["dimension probe".to_owned()],
            texts[..32].to_vec(),
            texts[32..].to_vec(),
        ];
        expected.extend(texts[32..].iter().map(|text| vec![text.clone()]));
        // Repeat the same wire sequence through the public embed_many API.
        expected.extend_from_within(1..);
        let full = (0..1024).map(|i| i.to_string()).collect::<Vec<_>>();
        expected.extend(full.chunks(32).map(<[_]>::to_vec));
        // Last request checks the error path for a malformed singleton, which
        // is never a valid ordered fallback result.
        let bad_singleton = expected.len();
        expected.push(vec!["35".into()]);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = async {
            for (call, input) in expected.into_iter().enumerate() {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                socket.read_line(&mut line).await.unwrap();
                assert_eq!(line, "POST /v1/embeddings HTTP/1.1\r\n");
                let mut content_length = None;
                loop {
                    line.clear();
                    assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    if let Some((key, length)) = line.split_once(':')
                        && key.eq_ignore_ascii_case("content-length")
                    {
                        content_length = Some(length.trim().parse().unwrap());
                    }
                }
                let mut request = vec![0; content_length.unwrap()];
                socket.read_exact(&mut request).await.unwrap();
                let request: Value = serde_json::from_slice(&request).unwrap();
                assert_eq!(request["model"], "mock");
                assert_eq!(request["input"], json!(input), "request {call}");
                let data = input
                    .iter()
                    .enumerate()
                    .rev() // Backends need not send results in input order.
                    .map(|(index, text)| {
                        let index = if input.len() == 3 {
                            0 // Tail response has duplicate indexes.
                        } else if call == bad_singleton {
                            1 // Invalid index on a singleton.
                        } else {
                            index
                        };
                        let value = text.parse::<f32>().unwrap_or(0.0);
                        json!({"object": "embedding", "index": index, "embedding": [value]})
                    })
                    .collect::<Vec<_>>();
                let body = json!({"object": "list", "model": "mock", "data": data,
                    "usage": {"prompt_tokens": 0, "total_tokens": 0}});
                let body = body.to_string();
                socket.get_mut().write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                ).as_bytes()).await.unwrap();
            }
        };
        let client = async {
            let provider = Arc::new(
                LemonadeProvider::new(&format!("http://{addr}/v1"), "mock")
                    .await
                    .unwrap(),
            );
            let queue = InferenceQueueBuilder::new()
                .with_provider(BuiltProvider {
                    name: "HTTP fixture".into(),
                    capability: Capability::Embedding,
                    provider: ProviderSlot::Embedding(provider.clone()),
                    weight: 10,
                })
                .build();
            let vectors = queue
                .embed_bulk_with_cancellation(texts.iter().cloned(), CancellationToken::new())
                .await
                .unwrap();
            assert_eq!(vectors, (0..35).map(|i| vec![i as f32]).collect::<Vec<_>>());
            assert_eq!(queue.stats().counters.succeeded, 2);
            assert_eq!(queue.embed_many(texts).await.unwrap(), vectors);
            assert_eq!(queue.stats().counters.succeeded, 4);
            let vectors = queue.embed_many(full).await.unwrap();
            assert_eq!(
                vectors,
                (0..1024).map(|i| vec![i as f32]).collect::<Vec<_>>()
            );
            assert_eq!(queue.stats().counters.succeeded, 4 + 32);
            assert_eq!(queue.stats().counters.retries, 0);
            assert!(provider.embed("35").await.is_err());
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(server, client);
        })
        .await
        .expect("HTTP fixture did not observe the exact request sequence");
    }
}
