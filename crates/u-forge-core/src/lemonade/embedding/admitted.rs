//! Staged owned embedding route. Nothing in desktop/provider construction
//! selects this adapter until the combined serving-cohort cutover.

use std::{
    sync::{Arc, LazyLock},
    time::Instant,
};

use anyhow::ensure;
use async_openai::types::embeddings::{
    CreateEmbeddingRequest, CreateEmbeddingResponse, EmbeddingInput,
};
use async_trait::async_trait;
use hyper::Method;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{order_batch_response, single_vector};
use crate::{
    ai::embeddings::{
        EmbeddingModelInfo, EmbeddingProvider, EmbeddingProviderType, EmbeddingSpace,
    },
    lemonade::{
        EmbeddedLemonade, LemonadeConnection, ModelLoadOptions, QualityTier, SelectedModel,
        embedding_identity::{BoundProcess, EmbeddingIdentity},
        load::LoadRequest,
        owned_http::{Credential, OwnedHttp, PreparedRequest},
        owned_native::{OwnedNative, RouterWitness},
        serving_admission::{
            ServingAdmission,
            transport::{OwnedTransport, WireOutcome},
        },
    },
    queue::{
        CancellationToken, InferenceError, InferenceResult, TimeoutClass,
        admission::{AttemptRecovery, EmbeddingOrigin},
    },
};

// Until there is a certified recovery adapter, retain the exact handle, route
// and router process identity for investigation, without storing credentials,
// input, or a response. The global claim allows at most one unresolved wire
// exchange. Completing a different exchange cannot clear a fence.
static RECOVERY: LazyLock<RecoverySlot> = LazyLock::new(Mutex::default);
type RecoverySlot = Mutex<Option<Recovery>>;
struct Recovery {
    id: uuid::Uuid,
    route: ExchangeRoute,
    api_base: String,
    router: Option<Arc<RouterWitness>>,
    backend: Option<Arc<BoundProcess>>,
    attempt: AttemptRecovery,
}

#[derive(Clone, Copy, Debug)]
enum ExchangeRoute {
    Load,
    Probe,
    Embeddings,
}

impl ExchangeRoute {
    fn path(self) -> &'static str {
        match self {
            Self::Load => "/load",
            Self::Probe | Self::Embeddings => "/embeddings",
        }
    }

    fn timeout_class(self) -> TimeoutClass {
        match self {
            Self::Load => TimeoutClass::ModelActivation,
            _ => TimeoutClass::Provider,
        }
    }
}

#[derive(Clone)]
struct Target {
    connection: Arc<LemonadeConnection>,
    serving: ServingAdmission,
    model: String,
    checkpoint: String,
    options: ModelLoadOptions,
    router: Option<Arc<OwnedHttp>>, // None is reserved for the HTTP fixture.
}

#[derive(Clone)]
pub(crate) struct AdmittedEmbedding {
    target: Arc<Target>,
    dimensions: usize,
    identity: Option<Arc<EmbeddingIdentity>>, // None is reserved for the HTTP fixture.
    #[cfg(test)]
    fixture_space: Option<EmbeddingSpace>,
}

impl AdmittedEmbedding {
    /// Activate *one* selected, downloaded CPU profile for a lane. Construct
    /// only the selected candidate, never all hardware alternatives. Use a
    /// new activation for changed selection/options/credentials, not a hint
    /// derived from a catalog-loaded model name.
    pub(crate) async fn activate(
        launcher: Arc<EmbeddedLemonade>,
        connection: Arc<LemonadeConnection>,
        selected: &SelectedModel,
        dimensions: usize,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Self> {
        // `/embeddings` itself can implicitly download/load. Do not send
        // either request to an external or unattested target in this adapter.
        if !Arc::ptr_eq(&connection, &launcher.connection())
            || !connection.has_api_key()
            || selected.recipe != "llamacpp"
            || selected.backend.as_deref() != Some("cpu")
            || selected
                .load_opts
                .llamacpp_backend
                .as_deref()
                .is_some_and(|device| device != "cpu")
            || selected.quality_tier == QualityTier::NotApplicable
            || selected.checkpoint.is_empty()
            || dimensions == 0
        {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "attested embedding",
            });
        }
        let model = selected.model_id.clone();
        let checkpoint = selected.checkpoint.clone();
        let mut options = selected.load_opts.clone();
        options.llamacpp_backend = Some("cpu".into());
        let serving = connection.serving_admission();
        serving
            .run_embedding_sequence(EmbeddingOrigin::AdHoc, cancellation, move |sequence| {
                Box::pin(async move {
                    let router = sequence
                        .prepare(async {
                            let router = OwnedNative::attest(launcher)
                                .await
                                .map_err(InferenceError::provider)?;
                            OwnedHttp::new(Arc::new(router), connection.clone())
                                .map(Arc::new)
                                .map_err(InferenceError::provider)
                        })
                        .await?;
                    let target = Arc::new(Target {
                        serving: connection.serving_admission(),
                        connection,
                        model,
                        checkpoint,
                        options,
                        router: Some(router.clone()),
                    });
                    target.load(sequence).await?;
                    let identity = sequence
                        .prepare(async {
                            EmbeddingIdentity::attest_staged(
                                target.connection.clone(),
                                &target.model,
                                dimensions,
                                target.options.clone(),
                                router,
                            )
                            .await
                            .map(Arc::new)
                            .map_err(|error| {
                                InferenceError::classify_timeout(
                                    error,
                                    TimeoutClass::ModelActivation,
                                )
                            })
                        })
                        .await?;
                    let adapter = Self {
                        target,
                        dimensions,
                        identity: Some(identity),
                        #[cfg(test)]
                        fixture_space: None,
                    };
                    let pin = adapter.pin(sequence, false).await?;
                    let data = adapter
                        .target
                        .vectors(
                            sequence,
                            ExchangeRoute::Probe,
                            vec!["dimension probe".into()],
                            pin,
                        )
                        .await?;
                    adapter.check_vector(
                        &single_vector(data.data).map_err(InferenceError::provider)?,
                    )?;
                    Ok(adapter)
                })
            })
            .await
    }

    async fn pin<Final: Send>(
        &self,
        sequence: &mut OwnedTransport<Final>,
        may_activate: bool,
    ) -> InferenceResult<BackendPin> {
        let Some(identity) = &self.identity else {
            return Ok(None);
        };
        let read = || async {
            identity.resident().await.map_err(|error| {
                InferenceError::classify_timeout(error, TimeoutClass::ModelActivation)
            })
        };
        let mut process = sequence.prepare(read()).await?;
        if process.is_none() && may_activate {
            // Do not implement load via the legacy identity.begin(); that
            // would hide transport and cancellation inside a readiness check.
            self.target.load(sequence).await?;
            process = sequence.prepare(read()).await?;
        }
        let process = process.ok_or(InferenceError::CapabilityUnavailable {
            capability: "resident attested embedding profile",
        })?;
        Ok(Some((identity.clone(), process)))
    }

    fn check_vector(&self, vector: &[f32]) -> InferenceResult<()> {
        if vector.len() != self.dimensions || !vector.iter().all(|value| value.is_finite()) {
            return Err(InferenceError::provider(
                "incorrectly sized or non-finite embedding",
            ));
        }
        Ok(())
    }

    pub(crate) async fn single(
        &self,
        text: String,
        origin: EmbeddingOrigin,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Vec<f32>> {
        let adapter = self.clone();
        self.target
            .serving
            .run_embedding_sequence(origin, cancellation, move |sequence| {
                Box::pin(async move {
                    adapter
                        .singleton(sequence, text, origin != EmbeddingOrigin::UserSearch)
                        .await
                })
            })
            .await
    }

    pub(crate) async fn batch(
        &self,
        texts: Vec<String>,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Vec<Vec<f32>>> {
        let adapter = self.clone();
        self.target
            .serving
            .run_embedding_sequence(EmbeddingOrigin::Bulk, cancellation, move |sequence| {
                Box::pin(async move {
                    let pin = adapter.pin(sequence, true).await?;
                    let response = adapter
                        .target
                        .vectors(sequence, ExchangeRoute::Embeddings, texts.clone(), pin)
                        .await?;
                    if let Some(vectors) = order_batch_response(response.data, texts.len()) {
                        for vector in &vectors {
                            adapter.check_vector(vector)?;
                        }
                        return Ok(vectors);
                    }
                    tracing::debug!(
                        count = texts.len(),
                        "Malformed embedding indexes; retaining bulk claim for sequential fallback"
                    );
                    let mut vectors = Vec::with_capacity(texts.len());
                    for text in texts {
                        // The sequence is still reserved as bulk. Each singleton both
                        // revalidates its pin and must separately win send eligibility.
                        vectors.push(adapter.singleton(sequence, text, false).await?);
                    }
                    Ok(vectors)
                })
            })
            .await
    }

    async fn singleton<Final: Send>(
        &self,
        sequence: &mut OwnedTransport<Final>,
        text: String,
        may_activate: bool,
    ) -> InferenceResult<Vec<f32>> {
        let pin = self.pin(sequence, may_activate).await?;
        let response = self
            .target
            .vectors(sequence, ExchangeRoute::Embeddings, vec![text], pin)
            .await?;
        let vector = single_vector(response.data).map_err(InferenceError::provider)?;
        self.check_vector(&vector)?;
        Ok(vector)
    }
}

#[async_trait]
impl EmbeddingProvider for AdmittedEmbedding {
    async fn embed(&self, text: &str) -> anyhow::Result<Vec<f32>> {
        Ok(self
            .single(
                text.into(),
                EmbeddingOrigin::AdHoc,
                &CancellationToken::new(),
            )
            .await?)
    }

    async fn embed_batch(&self, texts: Vec<String>) -> anyhow::Result<Vec<Vec<f32>>> {
        Ok(self.batch(texts, &CancellationToken::new()).await?)
    }

    fn dimensions(&self) -> anyhow::Result<usize> {
        Ok(self.dimensions)
    }
    fn max_tokens(&self) -> anyhow::Result<usize> {
        Ok(crate::DEFAULT_EMBEDDING_CONTEXT_TOKENS)
    }
    fn provider_type(&self) -> EmbeddingProviderType {
        EmbeddingProviderType::Lemonade
    }
    fn model_info(&self) -> Option<EmbeddingModelInfo> {
        Some(EmbeddingModelInfo {
            name: self.target.model.clone(),
            dimensions: self.dimensions,
            description: None,
        })
    }
    fn embedding_space(&self) -> Option<EmbeddingSpace> {
        #[cfg(test)]
        if let Some(space) = &self.fixture_space {
            return Some(space.clone());
        }
        self.identity
            .as_ref()
            .map(|identity| identity.space.clone())
    }
}

#[derive(Deserialize)]
struct Models {
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
    recipe: String,
    checkpoint: String,
    #[serde(default)]
    downloaded: bool,
    #[serde(default)]
    labels: Vec<String>,
}

#[derive(Deserialize)]
struct LoadAck {
    status: String,
    model_name: String,
    recipe: String,
    checkpoint: String,
}

type BackendPin = Option<(Arc<EmbeddingIdentity>, Arc<BoundProcess>)>;

impl Target {
    async fn load<Final: Send>(&self, sequence: &mut OwnedTransport<Final>) -> InferenceResult<()> {
        let body = serde_json::to_value(LoadRequest::for_recipe(
            &self.model,
            "llamacpp",
            &self.options,
        ))
        .map_err(InferenceError::provider)?;
        let credential = if body.get("llamacpp_args").is_some() {
            Credential::Admin
        } else {
            Credential::Inference
        };
        credential
            .key(&self.connection)
            .map_err(InferenceError::provider)?;
        if let Some(http) = &self.router {
            sequence
                .prepare(async {
                    // Do not use the general catalog client: the inference key
                    // must not reach a pooled or unverified metadata listener.
                    let preflight = async {
                        let (models, info) = tokio::try_join!(
                            http.get::<Models>("/models?show_all=true"),
                            http.get::<Value>("/system-info"),
                        )?;
                        let mut models = models.data.iter().filter(|m| m.id == self.model);
                        ensure!(
                            models.next().is_some_and(|m| m.downloaded
                                && m.recipe == "llamacpp"
                                && m.checkpoint == self.checkpoint
                                && m.labels
                                    .iter()
                                    .any(|label| label.eq_ignore_ascii_case("embeddings")))
                                && models.next().is_none()
                                && info
                                    .pointer("/recipes/llamacpp/backends/cpu/state")
                                    .and_then(Value::as_str)
                                    == Some("installed"),
                            "selected CPU embedding profile is not uniquely installed"
                        );
                        http.router.preflight_cpu().await
                    };
                    preflight.await.map_err(|e| {
                        InferenceError::classify_timeout(e, TimeoutClass::ModelActivation)
                    })
                })
                .await?;
        }
        self.exchange(
            sequence,
            ExchangeRoute::Load,
            &body,
            credential,
            None,
            |value| {
                let result: LoadAck = serde_json::from_value(value)?;
                ensure!(
                    result.status == "success"
                        && result.model_name == self.model
                        && result.recipe == "llamacpp"
                        && result.checkpoint == self.checkpoint,
                    "load did not acknowledge the selected embedding profile"
                );
                Ok(())
            },
        )
        .await
    }

    async fn vectors<Final: Send>(
        &self,
        sequence: &mut OwnedTransport<Final>,
        kind: ExchangeRoute,
        texts: Vec<String>,
        pin: BackendPin,
    ) -> InferenceResult<CreateEmbeddingResponse> {
        if self.router.is_some() && pin.is_none() {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "attested embedding transport",
            });
        }
        let body = CreateEmbeddingRequest {
            model: self.model.clone(),
            input: EmbeddingInput::StringArray(texts),
            encoding_format: None,
            dimensions: None,
            user: None,
        };
        self.exchange(sequence, kind, &body, Credential::Inference, pin, |value| {
            ensure!(
                value.get("error").is_none()
                    && value["object"] == "list"
                    && value["model"] == self.model
                    && value["data"].is_array(),
                "no correlated embedding success envelope"
            );
            // The trusted terminal envelope is not the same as a usable
            // result. Invalid payload/index/dimensions fail logically.
            Ok(serde_json::from_value::<CreateEmbeddingResponse>(value))
        })
        .await?
        .map_err(|_| InferenceError::provider("invalid embedding response payload"))
    }

    async fn exchange<T: Send, Final: Send>(
        &self,
        sequence: &mut OwnedTransport<Final>,
        kind: ExchangeRoute,
        body: &(impl Serialize + Sync),
        credential: Credential,
        pin: BackendPin,
        terminal: impl FnOnce(Value) -> anyhow::Result<T> + Send,
    ) -> InferenceResult<T> {
        let body = serde_json::to_vec(body).map_err(InferenceError::provider)?;
        let request = sequence
            .prepare(async {
                let request = PreparedRequest::connect(
                    &self.connection,
                    self.router.as_ref().map(|http| http.router.as_ref()),
                    Method::POST,
                    kind.path(),
                    body,
                    credential,
                )
                .await
                .map_err(|e| InferenceError::classify_timeout(e, kind.timeout_class()))?;
                if let Some((identity, backend)) = &pin {
                    identity
                        .check_staged(backend)
                        .map_err(InferenceError::provider)?;
                }
                Ok(request)
            })
            .await?;
        let id = uuid::Uuid::new_v4();
        let start = Instant::now();
        let mut armed = false;
        let mut confirmed = false;
        let result = sequence
            .exchange(|wire| {
                armed = true;
                *RECOVERY.lock() = Some(Recovery {
                    id,
                    route: kind,
                    api_base: self.connection.api_base().into(),
                    router: self.router.as_ref().map(|http| http.router.witness.clone()),
                    backend: pin.as_ref().map(|(_, backend)| backend.clone()),
                    attempt: wire.recovery,
                });
                // The owned driver may report cancellation even when the
                // exact exchange finished during drain. Keep physical and
                // logical outcomes separate when retiring recovery metadata.
                let confirmed = &mut confirmed;
                async move {
                    match self.read_terminal(kind, request, pin, terminal).await {
                        Ok(result) => {
                            *confirmed = true;
                            WireOutcome::TrustedCompletion(Ok(result))
                        }
                        Err(error) => WireOutcome::Uncertain(error),
                    }
                }
            })
            .await;
        if confirmed {
            let mut pending = RECOVERY.lock();
            if pending.as_ref().is_some_and(|exchange| exchange.id == id) {
                pending.take();
            }
        }
        if armed && !confirmed {
            tracing::warn!(exchange = %id, ?kind, "Unconfirmed Lemonade embedding exchange fenced");
        }
        tracing::debug!(
            ?kind,
            armed,
            terminal_confirmed = confirmed,
            elapsed_us = start.elapsed().as_micros() as u64,
            "Lemonade embedding wire exchange"
        );
        result
    }

    async fn read_terminal<T>(
        &self,
        kind: ExchangeRoute,
        request: PreparedRequest,
        pin: BackendPin,
        terminal: impl FnOnce(Value) -> anyhow::Result<T>,
    ) -> InferenceResult<T> {
        let timeout = match kind {
            ExchangeRoute::Load => self.connection.timeouts().readiness_load,
            _ => self.connection.timeouts().non_stream_completion,
        };
        let bytes = tokio::time::timeout(timeout, request.success())
            .await
            .map_err(|_| InferenceError::TimedOut {
                class: kind.timeout_class(),
            })?
            .map_err(InferenceError::provider)?;
        let body = serde_json::from_slice(&bytes)
            .map_err(|_| InferenceError::provider("invalid embedding terminal JSON"))?;
        let result = terminal(body).map_err(InferenceError::provider)?;
        if let Some(http) = &self.router {
            http.router
                .check_router()
                .map_err(InferenceError::provider)?;
            if matches!(kind, ExchangeRoute::Load) {
                EmbeddingIdentity::confirm_loaded_child(http, &self.model)
                    .await
                    .map_err(|e| InferenceError::classify_timeout(e, kind.timeout_class()))?;
            }
        }
        if let Some((identity, process)) = pin {
            identity
                .confirm(&process)
                .await
                .map_err(|error| InferenceError::classify_timeout(error, kind.timeout_class()))?;
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
