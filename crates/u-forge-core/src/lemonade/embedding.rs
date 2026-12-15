//! Lemonade-backed embedding provider.
//!
//! This module contains the [`LemonadeProvider`] implementation of
//! [`EmbeddingProvider`].  The trait definitions live in
//! [`crate::ai::embeddings`] and are dependency-free; this module handles
//! all Lemonade-specific HTTP logic.

use std::{sync::Arc, time::Instant};

use anyhow::{Result, anyhow};
use async_openai::types::embeddings::{CreateEmbeddingResponse, Embedding};
use async_trait::async_trait;
use tracing::info;

use crate::ai::embeddings::{
    EmbeddingModelInfo, EmbeddingProvider, EmbeddingProviderType, EmbeddingSpace,
};

#[cfg(target_os = "linux")]
use super::embedding_identity::EmbeddingIdentity;

use super::{
    ModelLoadOptions,
    client::{LemonadeConnection, LemonadeHttpClient},
    retrieval::{RetrievalProfile, RetrievalRegistration, exchange, prepare_inference},
    serving_admission::{ServingAdmission, transport::OwnedTransport},
    topology::FabricClaim,
};
use crate::queue::{
    CancellationToken, InferenceError, InferenceResult, TimeoutClass, admission::EmbeddingOrigin,
};

// Kept crate-internal until the complete serving cohort honors admission.
#[cfg(target_os = "linux")]
#[allow(dead_code, reason = "staged for combined embedding/chat cutover")]
pub(crate) mod admitted;

// ── LemonadeProvider ──────────────────────────────────────────────────────────

/// Content-free provider measurements shared by clones of one benchmark route.
/// Install after probing and drain after all submitted jobs have terminated.
#[derive(Clone, Default)]
pub struct EmbeddingTrace(Arc<parking_lot::Mutex<EmbeddingMeasurements>>);

#[derive(Default)]
pub struct EmbeddingMeasurements {
    /// Attempts at the embedding exchange boundary, including bulk fallback.
    pub request_items: Vec<usize>,
    pub calls: Vec<EmbeddingCall>,
}

pub struct EmbeddingCall {
    pub start: Instant,
    pub end: Instant,
    pub bulk: bool,
    pub items: usize,
    pub text_bytes: usize,
    pub succeeded: bool,
}

impl EmbeddingTrace {
    pub fn take(&self) -> EmbeddingMeasurements {
        std::mem::take(&mut *self.0.lock())
    }
}

/// Embedding provider backed by [Lemonade Server](https://github.com/lemonade-sdk/lemonade).
///
/// Uses the OpenAI-compatible `POST /api/v1/embeddings` endpoint.  The server
/// must be running before this provider is constructed; `new` probes the
/// dimensions by sending a single dummy request.
///
/// This provider is fully async — no Tokio threads are ever blocked (fixes BUG-5).
#[derive(Clone)]
pub struct LemonadeProvider {
    trace: Option<EmbeddingTrace>,
    client: LemonadeHttpClient,
    profile: Option<RetrievalProfile>,
    /// Model identifier, e.g. `"nomic-embed-text"`.
    pub model: String,
    /// Human-readable base URL, stored for model_info display only.
    pub base_url: String,
    /// Probed on construction.
    dimensions: usize,
    #[cfg(target_os = "linux")]
    identity: Option<Arc<EmbeddingIdentity>>,
}

impl LemonadeProvider {
    /// Observe calls without decorating the provider or changing queue dispatch.
    pub fn with_trace(mut self, trace: EmbeddingTrace) -> Self {
        self.trace = Some(trace);
        self
    }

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
        Self::from_connection(Arc::new(LemonadeConnection::external(base_url)?), model).await
    }

    pub async fn from_connection(connection: Arc<LemonadeConnection>, model: &str) -> Result<Self> {
        Self::activate(connection, model, None, None).await
    }

    /// Probe a preloaded lane. Attestation still runs inside the probe's
    /// reservation; an unknown space is available only for ad-hoc inference.
    pub async fn from_connection_for_lane(
        connection: Arc<LemonadeConnection>,
        model: &str,
        load_opts: &ModelLoadOptions,
    ) -> Result<Self> {
        Self::activate(connection, model, None, Some(load_opts.clone())).await
    }

    pub async fn new_with_load(
        base_url: &str,
        model: &str,
        load_opts: &ModelLoadOptions,
        already_loaded: &[String],
    ) -> Result<Self> {
        Self::from_connection_with_load(
            Arc::new(LemonadeConnection::external(base_url)?),
            model,
            load_opts,
            already_loaded,
        )
        .await
    }

    pub async fn from_connection_with_load(
        connection: Arc<LemonadeConnection>,
        model: &str,
        load_opts: &ModelLoadOptions,
        _already_loaded: &[String],
    ) -> Result<Self> {
        let profile = RetrievalProfile::inferred(model, load_opts);
        Self::activate(connection, model, Some(profile), None).await
    }

    /// One claim covers load, dimension probe and optional live identity.
    /// Do not publish a provider between these steps.
    pub(super) async fn activate(
        connection: Arc<LemonadeConnection>,
        model: &str,
        profile: Option<RetrievalProfile>,
        lane: Option<ModelLoadOptions>,
    ) -> Result<Self> {
        let model = model.to_owned();
        let serving = connection.serving_admission();
        let provider = serving
            .run_embedding_sequence(
                EmbeddingOrigin::AdHoc,
                &CancellationToken::new(),
                move |session| Box::pin(Self::probe(session, connection, model, profile, lane)),
            )
            .await?;
        Ok(provider)
    }

    async fn probe(
        session: &mut OwnedTransport<'_, Self>,
        connection: Arc<LemonadeConnection>,
        model: String,
        mut profile: Option<RetrievalProfile>,
        lane: Option<ModelLoadOptions>,
    ) -> InferenceResult<Self> {
        let registered = profile.as_ref().and_then(|p| p.space_for(&model)).cloned();
        let client = if registered.is_some() {
            LemonadeHttpClient::local_embedding(connection.clone())
                .map_err(InferenceError::provider)?
        } else {
            LemonadeHttpClient::from_connection(connection.clone())
        };
        let expected = if let Some(profile) = &mut profile {
            Some(
                profile
                    .activate(session, &client, &model, super::Capability::Embedding)
                    .await?,
            )
        } else {
            None
        };
        let body = serde_json::json!({"model":model, "input":["dimension probe"]});
        let (_, post) = session
            .prepare(prepare_inference(
                &client,
                &body,
                super::Capability::Embedding,
                profile.as_ref(),
                expected.as_deref(),
            ))
            .await?;
        let response: CreateEmbeddingResponse =
            exchange(session, "probe", TimeoutClass::ModelActivation, post).await?;
        let probe = single_vector(response.data).map_err(InferenceError::provider)?;
        let dimensions = probe.len();
        if let Some(space) = &registered
            && (!probe.iter().all(|x| x.is_finite())
                || dimensions != space.dimensions
                || !profile.as_ref().is_some_and(|p| {
                    p.matches_embedding_reply(expected.as_deref(), &response.model)
                }))
        {
            return Err(InferenceError::provider(
                "unexpected registered embedding probe",
            ));
        }
        if dimensions == 0 {
            return Err(InferenceError::provider("empty embedding dimension probe"));
        }
        #[cfg(target_os = "linux")]
        let identity = session
            .prepare(async {
                if registered.is_none() && let Some(opts) = lane
                    && connection.ownership() == super::LemonadeOwnership::Embedded
                {
                    match EmbeddingIdentity::attest(connection.clone(), &model, dimensions, opts)
                        .await
                    {
                        Ok(identity) => return Ok(Some(Arc::new(identity))),
                        Err(error) => {
                            tracing::debug!(model, %error, "Unverified embedding space; ad-hoc only")
                        }
                    }
                }
                Ok(None)
            })
            .await?;
        #[cfg(not(target_os = "linux"))]
        let _ = lane;
        info!(model, dimensions, "LemonadeProvider connected");
        Ok(Self {
            base_url: connection.api_base().to_owned(),
            client,
            model,
            profile,
            dimensions,
            trace: None,
            #[cfg(target_os = "linux")]
            identity,
        })
    }

    async fn request<T: Send>(
        &self,
        session: &mut OwnedTransport<'_, T>,
        texts: &[String],
        claim: &FabricClaim,
        original: Option<&RetrievalRegistration>,
        expected: Option<&str>,
    ) -> InferenceResult<(Vec<Embedding>, RetrievalRegistration)> {
        let first = original.is_none();
        // A changed live space is a hard failure. Only absence permits a
        // reload, and the replacement must prove the same space before POST.
        #[cfg(target_os = "linux")]
        let pin = if let Some(identity) = &self.identity {
            if self.model != identity.space.model {
                return Err(InferenceError::provider(
                    "embedding model changed after verification",
                ));
            }
            let read = || async { identity.resident().await.map_err(InferenceError::provider) };
            let mut process = session.prepare(read()).await?;
            if process.is_none() && first {
                let mut profile = RetrievalProfile::for_attested_reload(
                    self.profile.as_ref(),
                    &self.model,
                    identity.reload_options(),
                );
                profile
                    .activate(
                        session,
                        &self.client,
                        &self.model,
                        super::Capability::Embedding,
                    )
                    .await?;
                process = session.prepare(read()).await?;
            }
            Some((
                identity,
                process.ok_or(InferenceError::CapabilityUnavailable {
                    capability: "resident attested embedding profile",
                })?,
            ))
        } else {
            None
        };
        let body = serde_json::json!({"model":self.model,"input":texts});
        let (registration, post) = session
            .prepare(prepare_inference(
                &self.client,
                &body,
                super::Capability::Embedding,
                self.profile.as_ref(),
                expected,
            ))
            .await?;
        // No-load providers have no activation expectation. Compare the fresh
        // lookup with the batch's actual target before arming any singleton.
        if original.is_some_and(|initial| initial != &registration) {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "unchanged retrieval registration",
            });
        }
        // Preparation performs an asynchronous registration lookup. Recheck the
        // grant after it, including on every re-admitted fallback singleton.
        if let FabricClaim::Resident(binding) = claim {
            session.prepare(binding.verify(&self.client)).await?;
        }
        if let Some(trace) = &self.trace {
            trace.0.lock().request_items.push(texts.len());
        }
        let response: CreateEmbeddingResponse = exchange(
            session,
            if first { "embeddings" } else { "bulk_fallback" },
            TimeoutClass::Provider,
            post,
        )
        .await?;
        #[cfg(target_os = "linux")]
        if let Some((identity, process)) = pin {
            session
                .prepare(async {
                    identity
                        .confirm(&process)
                        .await
                        .map_err(InferenceError::provider)
                })
                .await?;
            if response.model != identity.space.model {
                return Err(InferenceError::provider(
                    "embedding response was not for the verified model",
                ));
            }
        }
        if let Some(profile) = &self.profile
            && profile.space_for(&self.model).is_some()
            && !profile.matches_embedding_reply(expected, &response.model)
        {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "unchanged registered embedding response model",
            });
        }
        Ok((response.data, registration))
    }

    pub(crate) async fn single(
        &self,
        text: String,
        origin: EmbeddingOrigin,
        cancellation: CancellationToken,
    ) -> InferenceResult<Vec<f32>> {
        let mut vectors = self.vectors(vec![text], origin, &cancellation).await?;
        Ok(vectors.pop().expect("singleton response validated"))
    }

    pub(crate) async fn batch(
        &self,
        texts: Vec<String>,
        cancellation: CancellationToken,
    ) -> InferenceResult<Vec<Vec<f32>>> {
        self.vectors(texts, EmbeddingOrigin::Bulk, &cancellation)
            .await
    }

    async fn vectors(
        &self,
        texts: Vec<String>,
        origin: EmbeddingOrigin,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Vec<Vec<f32>>> {
        let measurement = self.trace.as_ref().map(|trace| {
            (
                trace,
                Instant::now(),
                texts.len(),
                texts.iter().map(String::len).sum(),
            )
        });
        let result = self
            .collect_vectors(
                &self.client.connection().serving_admission(),
                texts,
                origin,
                cancellation,
            )
            .await;
        if let Some((trace, start, items, text_bytes)) = measurement {
            let end = Instant::now();
            trace.0.lock().calls.push(EmbeddingCall {
                start,
                end,
                items,
                text_bytes,
                bulk: origin == EmbeddingOrigin::Bulk,
                succeeded: result.is_ok(),
            });
        }
        result
    }

    /// Activate one explicitly selected alternate, not all candidates. A cold
    /// companion must have a spare slot and cannot replace the primary or
    /// bypass its space, registration, transport or permission checks.
    pub async fn activate_companion(
        &self,
        selected: &super::SelectedModel,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Self> {
        const UNAVAILABLE: InferenceError = InferenceError::CapabilityUnavailable {
            capability: "independent resident embedding companion",
        };
        if self.client.connection().placement.is_none() {
            return Err(UNAVAILABLE);
        }
        if selected.recipe == "llamacpp"
            && !matches!(
                selected.backend.as_deref(),
                Some("cpu" | "cuda" | "rocm" | "metal" | "vulkan")
            )
        {
            return Err(UNAVAILABLE);
        }
        let mut options = selected.load_opts.clone();
        options.llamacpp_backend.clone_from(&selected.backend);
        let mut profile = RetrievalProfile::selected(selected, options);
        let model = selected.model_id.clone();
        let space = profile.space_for(&model).ok_or(UNAVAILABLE)?;
        if self.embedding_space().as_ref() != Some(space) || self.model == model {
            return Err(UNAVAILABLE);
        }
        let primary = self.clone();
        let connection = self.client.connection().clone();
        connection
            .serving_admission()
            .run_embedding_sequence(
                EmbeddingOrigin::BulkCompanion,
                cancellation,
                move |session| {
                    Box::pin(async move {
                        let first = session
                            .prepare(async { Ok(primary.resident_claim().await) })
                            .await?;
                        let FabricClaim::Resident(binding) = &first else {
                            return Err(UNAVAILABLE);
                        };
                        profile.companion_of = Some(binding.registration().into());
                        let companion =
                            Self::probe(session, connection, model, Some(profile), None).await?;
                        session.prepare(binding.verify(&primary.client)).await?;
                        let second = session
                            .prepare(async { Ok(companion.resident_claim().await) })
                            .await?;
                        if first.conflicts_with(&second) {
                            return Err(UNAVAILABLE);
                        }
                        Ok(companion)
                    })
                },
            )
            .await
    }

    /// Scheduling hint only. Every physical attempt re-observes the worker
    /// after admission. No loads, probes of dimensions or warming here.
    pub async fn resident_claim(&self) -> FabricClaim {
        if let Some(profile) = &self.profile
            && profile.space_for(&self.model).is_some()
        {
            return FabricClaim::resident(&self.client, &profile.key, super::Capability::Embedding)
                .await;
        }
        FabricClaim::for_connection(self.client.connection())
    }

    async fn activate_profile<T: Send>(
        &mut self,
        session: &mut OwnedTransport<'_, T>,
        claim: &FabricClaim,
    ) -> InferenceResult<Option<String>> {
        if matches!(claim, FabricClaim::Resident(_)) {
            return Ok(Some(self.model.clone()));
        }
        #[cfg(target_os = "linux")]
        if self.identity.is_some() {
            // request() checks the attested resident process instead.
            return Ok(None);
        }
        let Some(profile) = &mut self.profile else {
            return Ok(None);
        };
        if profile.companion_of.is_some() {
            // A lost secondary must not evict or reload over the primary.
            return Err(InferenceError::CapabilityUnavailable {
                capability: "resident embedding companion",
            });
        }
        profile
            .activate(
                session,
                &self.client,
                &self.model,
                super::Capability::Embedding,
            )
            .await
            .map(Some)
    }

    async fn collect_vectors(
        &self,
        serving: &ServingAdmission,
        texts: Vec<String>,
        origin: EmbeddingOrigin,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Vec<Vec<f32>>> {
        let claim = tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err(cancellation.error()),
            claim = self.resident_claim() => claim,
        };
        let serving = serving.with_claim(claim.clone());
        let mut provider = self.clone();
        let shape = match (origin, texts.as_slice(), &provider.profile) {
            #[cfg(target_os = "linux")]
            _ if provider.identity.is_some() => None,
            (EmbeddingOrigin::Search(_), [query], Some(profile)) => profile.search_shape(
                crate::queue::admission::SearchStage::Semantic,
                query.len(),
                &[],
            ),
            _ => None,
        };
        let ((data, registration), texts, expected) = serving
            .run_retrieval_sequence(origin, shape, cancellation, move |session| {
                Box::pin(async move {
                    let expected = provider.activate_profile(session, &claim).await?;
                    let response = provider
                        .request(session, &texts, &claim, None, expected.as_deref())
                        .await?;
                    Ok((response, texts, expected))
                })
            })
            .await?;

        let vectors = if origin != EmbeddingOrigin::Bulk {
            vec![single_vector(data).map_err(InferenceError::provider)?]
        } else if let Some(vectors) = order_batch_response(data, texts.len()) {
            vectors
        } else {
            tracing::debug!(
                count = texts.len(),
                "Malformed batch; sequential bulk fallback"
            );
            let mut vectors = Vec::with_capacity(texts.len());
            for text in texts {
                // The previous transport has settled and released its claim.
                // Keep the original registration as a constraint, not proof of reuse.
                let mut provider = self.clone();
                let original = expected.clone();
                let target = registration.clone();
                let claim = serving.claim();
                let (data, _) = serving
                    .run_embedding_sequence(EmbeddingOrigin::Bulk, cancellation, move |session| {
                        Box::pin(async move {
                            let current = provider.activate_profile(session, &claim).await?;
                            if current != original {
                                return Err(InferenceError::CapabilityUnavailable {
                                    capability: "unchanged retrieval registration",
                                });
                            }
                            provider
                                .request(
                                    session,
                                    &[text],
                                    &claim,
                                    Some(&target),
                                    current.as_deref(),
                                )
                                .await
                        })
                    })
                    .await?;
                let vector = single_vector(data).map_err(InferenceError::provider)?;
                self.validate_vector(&vector)?;
                vectors.push(vector);
            }
            return Ok(vectors);
        };
        for vector in &vectors {
            self.validate_vector(vector)?;
        }
        Ok(vectors)
    }

    fn validate_vector(&self, vector: &[f32]) -> InferenceResult<()> {
        if vector.len() != self.dimensions || !vector.iter().all(|x| x.is_finite()) {
            return Err(InferenceError::provider(
                "incorrectly sized or non-finite embedding",
            ));
        }
        Ok(())
    }
}

#[async_trait]
impl EmbeddingProvider for LemonadeProvider {
    fn as_lemonade(&self) -> Option<&LemonadeProvider> {
        Some(self)
    }

    async fn embed(&self, text: &str) -> Result<Vec<f32>> {
        Ok(self
            .single(
                text.to_owned(),
                EmbeddingOrigin::AdHoc,
                CancellationToken::new(),
            )
            .await?)
    }

    async fn embed_batch(&self, texts: Vec<String>) -> Result<Vec<Vec<f32>>> {
        Ok(self.batch(texts, CancellationToken::new()).await?)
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
        if let Some(space) = self.profile.as_ref().and_then(|p| p.space_for(&self.model)) {
            return Some(space.clone());
        }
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

    async fn next_embedding(
        listener: &tokio::net::TcpListener,
    ) -> (tokio::net::TcpStream, serde_json::Value) {
        use crate::lemonade::model_fixture;
        let socket = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            model_fixture::accept(listener, |path| {
                model_fixture::direct(path, "llamacpp", "embeddings")
            }),
        )
        .await
        .expect("missing embedding request");
        read_embedding(socket).await
    }

    async fn read_embedding(
        socket: tokio::net::TcpStream,
    ) -> (tokio::net::TcpStream, serde_json::Value) {
        use serde_json::Value;
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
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
        (socket.into_inner(), request["input"].clone())
    }

    async fn bulk_fixture() -> (tokio::net::TcpListener, ServingAdmission, LemonadeProvider) {
        use crate::queue::admission::FabricAdmission;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let connection = Arc::new(LemonadeConnection::external(&url).unwrap());
        // Never install this intentionally unrecoverable fence on the shared owner.
        let serving = ServingAdmission::fixture(&connection, FabricAdmission::default());
        let provider = LemonadeProvider {
            trace: None,
            client: LemonadeHttpClient::from_connection(connection),
            profile: None,
            model: "mock".into(),
            base_url: url,
            dimensions: 1,
            #[cfg(target_os = "linux")]
            identity: None,
        };
        (listener, serving, provider)
    }

    #[tokio::test]
    async fn no_load_fallback_rejects_alias_remap_before_second_singleton() {
        use crate::lemonade::model_fixture::{accept, row};
        use serde_json::{Value, json};
        use tokio::io::AsyncWriteExt;

        let (listener, serving, provider) = bulk_fixture().await;
        let token = CancellationToken::new();
        let batch = provider.collect_vectors(
            &serving,
            vec!["a".into(), "b".into()],
            EmbeddingOrigin::Bulk,
            &token,
        );
        let remap_read = std::cell::Cell::new(false);
        let server = async {
            for (target, expected) in [
                ("X", json!(["a", "b"])),
                ("X", json!(["a"])),
                ("Y", json!(["b"])),
            ] {
                let socket = accept(&listener, |path| match path {
                    "/v1/models/user.mock"
                    | "/v1/models/extra.mock"
                    | "/v1/models/builtin.mock" => Some(Value::Null),
                    "/v1/models/mock" => Some(row("mock", "llamacpp", "embeddings", "weights")),
                    "/internal/aliases" => Some(json!({"aliases":[{
                        "alias":"mock", "target":target, "recipe":"llamacpp", "downloaded":true
                    }]})),
                    _ if path == format!("/v1/models/user.{target}") => {
                        remap_read.set(target == "Y");
                        Some(row(target, "llamacpp", "embeddings", "weights"))
                    }
                    _ => None,
                })
                .await;
                let (mut socket, input) = read_embedding(socket).await;
                assert_eq!(input, expected);
                assert_eq!(target, "X", "second singleton POST after alias remap");
                // One vector is malformed for the pair but valid for singleton one.
                let body = json!({"object":"list","model":"mock","data":[
                    {"object":"embedding","index":0,"embedding":[1.0]}
                ],"usage":{"prompt_tokens":0,"total_tokens":0}})
                .to_string();
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        };
        tokio::select! {
            result = batch => assert!(matches!(result, Err(InferenceError::CapabilityUnavailable {
                capability: "unchanged retrieval registration",
            })), "{result:?}"),
            () = server => panic!("unexpected completion"),
            () = tokio::time::sleep(std::time::Duration::from_secs(5)) => panic!("batch stalled"),
        }
        assert!(
            remap_read.get(),
            "batch stopped before resolving the new target"
        );
    }

    #[tokio::test]
    async fn truncated_fallback_fences_waiting_generation() {
        use tokio::io::AsyncWriteExt;

        let (listener, serving, provider) = bulk_fixture().await;
        let token = CancellationToken::new();
        let mut batch = Box::pin(provider.collect_vectors(
            &serving,
            vec!["a".into(), "b".into()],
            EmbeddingOrigin::Bulk,
            &token,
        ));
        assert!(futures::poll!(&mut batch).is_pending());
        let (mut socket, input) = next_embedding(&listener).await;
        assert_eq!(input, serde_json::json!(["a", "b"]));
        let body = r#"{"object":"list","model":"mock","data":[],"usage":{"prompt_tokens":0,"total_tokens":0}}"#;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await
            .unwrap();

        let (mut singleton, input) = tokio::select! {
            request = next_embedding(&listener) => request,
            result = &mut batch => panic!("batch ended before fallback: {result:?}"),
        };
        assert_eq!(input, serde_json::json!(["a"]));
        let mut waiting = Box::pin(serving.owner().admit_generation(serving.claim(), &token));
        assert!(futures::poll!(&mut waiting).is_pending());
        singleton
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
            .await
            .unwrap();
        drop(singleton);
        assert!(matches!(batch.await, Err(InferenceError::FabricUncertain)));
        assert!(matches!(
            waiting.await,
            Err(InferenceError::FabricUncertain)
        ));
        assert!(futures::poll!(Box::pin(listener.accept())).is_pending());
    }

    #[tokio::test]
    async fn queued_bulk_preserves_http_batches_order_and_sequential_fallback() {
        use crate::lemonade::{BuiltProvider, Capability, ProviderSlot};
        use crate::queue::{CancellationToken, InferenceQueueBuilder};
        use serde_json::json;
        use tokio::io::AsyncWriteExt;

        let _guard = crate::lemonade::serving_admission::SHARED_OWNER_TEST
            .lock()
            .await;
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
                let (mut socket, actual) = next_embedding(&listener).await;
                assert_eq!(actual, json!(input), "request {call}");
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
                socket.write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                ).as_bytes()).await.unwrap();
            }
        };
        let client = async {
            let trace = super::EmbeddingTrace::default();
            let provider = Arc::new(
                LemonadeProvider::new(&format!("http://{addr}/v1"), "mock")
                    .await
                    .unwrap()
                    .with_trace(trace.clone()),
            );
            let queue = InferenceQueueBuilder::new()
                .with_provider(BuiltProvider {
                    name: "HTTP fixture".into(),
                    capability: Capability::Embedding,
                    provider: ProviderSlot::Embedding(provider.clone()),
                    weight: 10,
                })
                .build();
            assert!(queue.uses_lemonade_embedding_service());
            let vectors = queue
                .embed_bulk_with_cancellation(texts.iter().cloned(), CancellationToken::new())
                .await
                .unwrap();
            assert_eq!(vectors, (0..35).map(|i| vec![i as f32]).collect::<Vec<_>>());
            assert_eq!(queue.stats().counters.succeeded, 2);
            let measured = trace.take();
            assert_eq!(measured.request_items, [32, 3, 1, 1, 1]);
            assert_eq!(measured.calls.len(), 2);
            assert!(measured.calls.iter().all(|c| c.succeeded && c.bulk));
            assert_eq!(queue.embed_many(texts).await.unwrap(), vectors);
            assert_eq!(queue.stats().counters.succeeded, 4);
            trace.take();
            let vectors = queue.embed_many(full).await.unwrap();
            assert_eq!(trace.take().request_items, [32; 32]);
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
