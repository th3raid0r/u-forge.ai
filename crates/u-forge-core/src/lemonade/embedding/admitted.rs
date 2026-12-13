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
use parking_lot::Mutex;
use reqwest::{Request, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{order_batch_response, single_vector};
use crate::{
    ai::embeddings::{
        EmbeddingModelInfo, EmbeddingProvider, EmbeddingProviderType, EmbeddingSpace,
    },
    lemonade::{
        LemonadeConnection, LemonadeOwnership, LemonadeServerCatalog, ModelLoadOptions,
        QualityTier, SelectedModel,
        embedding_identity::{BoundProcess, EmbeddingIdentity, RouterProof},
        load::LoadRequest,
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
    router: Option<Arc<RouterProof>>,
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
    client: reqwest::Client,
    model: String,
    checkpoint: String,
    options: ModelLoadOptions,
    router: Option<Arc<RouterProof>>, // None is reserved for the HTTP fixture.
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
        connection: Arc<LemonadeConnection>,
        selected: &SelectedModel,
        dimensions: usize,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Self> {
        // `/embeddings` itself can implicitly download/load. Do not send
        // either request to an external or unattested target in this adapter.
        if connection.ownership() != LemonadeOwnership::Embedded
            || connection.owned_router_pid().is_none()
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
            || !reqwest::Url::parse(connection.api_base())
                .is_ok_and(|url| url.scheme() == "http" && url.host_str() == Some("127.0.0.1"))
        {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "attested embedding",
            });
        }
        let client = dedicated_client(&connection)?;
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
                            let router = RouterProof::for_owned(&connection)
                                .await
                                .map_err(InferenceError::provider)?;
                            if !router.supports_staged_transport() {
                                return Err(InferenceError::CapabilityUnavailable {
                                    capability: "attested embedding transport",
                                });
                            }
                            Ok(Arc::new(router))
                        })
                        .await?;
                    let target = Arc::new(Target {
                        serving: connection.serving_admission(),
                        connection,
                        client,
                        model,
                        checkpoint,
                        options,
                        router: Some(router.clone()),
                    });
                    target.load(sequence).await?;
                    let identity = sequence
                        .prepare(async {
                            EmbeddingIdentity::attest_with_router(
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
        let process = process
            .filter(|process| process.supports_staged_transport)
            .ok_or(InferenceError::CapabilityUnavailable {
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

fn dedicated_client(connection: &LemonadeConnection) -> InferenceResult<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .http1_only()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(connection.timeouts().connect)
        .build()
        .map_err(InferenceError::provider)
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
        if self.router.is_some() {
            sequence
                .prepare(async {
                    // Do not let stale selection turn a private activation into an
                    // implicit download or activate a changed registration.
                    let catalog =
                        LemonadeServerCatalog::discover_with_connection(self.connection.clone())
                            .await
                            .map_err(|error| {
                                InferenceError::classify_timeout(
                                    error,
                                    TimeoutClass::ModelActivation,
                                )
                            })?;
                    if catalog.has_installed_backend("llamacpp", "cpu")
                        && catalog
                            .downloaded_models_with_label("embeddings")
                            .iter()
                            .any(|model| {
                                model.id == self.model
                                    && model.recipe == "llamacpp"
                                    && model.checkpoint == self.checkpoint
                            })
                    {
                        Ok(())
                    } else {
                        Err(InferenceError::CapabilityUnavailable {
                            capability: "selected installed embedding profile",
                        })
                    }
                })
                .await?;
        }
        let body = serde_json::to_value(LoadRequest::for_recipe(
            &self.model,
            "llamacpp",
            &self.options,
        ))
        .map_err(InferenceError::provider)?;
        let key = if body.get("llamacpp_args").is_some() {
            self.connection
                .admin_api_key()
                .ok_or_else(|| {
                    InferenceError::provider(
                        "embedding load options require the owned admin credential",
                    )
                })?
                .into()
        } else {
            self.connection.api_key()
        };
        let request = self.request(ExchangeRoute::Load, &body, key)?;
        self.exchange(sequence, ExchangeRoute::Load, request, None, |value| {
            let result: LoadAck = serde_json::from_value(value)?;
            ensure!(
                result.status == "success"
                    && result.model_name == self.model
                    && result.recipe == "llamacpp"
                    && result.checkpoint == self.checkpoint,
                "load did not acknowledge the selected embedding profile"
            );
            Ok(())
        })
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
        let request = self.request(kind, &body, self.connection.api_key())?;
        self.exchange(sequence, kind, request, pin, |value| {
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

    fn request(
        &self,
        kind: ExchangeRoute,
        body: &impl Serialize,
        key: Option<&str>,
    ) -> InferenceResult<Request> {
        let timeout = match kind {
            ExchangeRoute::Load => self.connection.timeouts().readiness_load,
            _ => self.connection.timeouts().non_stream_completion,
        };
        let builder = self
            .client
            .post(self.connection.api_url(kind.path()))
            .header(header::ACCEPT_ENCODING, "identity")
            .timeout(timeout)
            .json(body);
        match key {
            Some(key) => builder.bearer_auth(key),
            None => builder,
        }
        .build()
        .map_err(InferenceError::provider)
    }

    async fn exchange<T: Send, Final: Send>(
        &self,
        sequence: &mut OwnedTransport<Final>,
        kind: ExchangeRoute,
        request: Request,
        pin: BackendPin,
        terminal: impl FnOnce(Value) -> anyhow::Result<T> + Send,
    ) -> InferenceResult<T> {
        sequence
            .prepare(async {
                if let Some(router) = &self.router {
                    router.check_snapshot().map_err(InferenceError::provider)?;
                }
                Ok(())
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
                    router: self.router.clone(),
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
        request: Request,
        pin: BackendPin,
        terminal: impl FnOnce(Value) -> anyhow::Result<T>,
    ) -> InferenceResult<T> {
        let transport_error = |error: reqwest::Error| {
            if error.is_timeout() {
                InferenceError::TimedOut {
                    class: kind.timeout_class(),
                }
            } else {
                InferenceError::provider(error.without_url())
            }
        };
        let response = self
            .client
            .execute(request)
            .await
            .map_err(transport_error)?;
        let status = response.status();
        // No proxy, redirects, automatic retries, or EOF-delimited success.
        let headers = response.headers();
        let lengths = headers.get_all(header::CONTENT_LENGTH);
        let mut lengths = lengths.iter();
        let length = lengths
            .next()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<usize>().ok());
        let unambiguous = lengths.next().is_none()
            && !headers.contains_key(header::TRANSFER_ENCODING)
            && !headers.contains_key(header::CONTENT_ENCODING);
        let bytes = response.bytes().await.map_err(transport_error)?;
        if status != StatusCode::OK || !unambiguous || length != Some(bytes.len()) {
            return Err(InferenceError::provider(format!(
                "unconfirmed embedding HTTP terminal (status {status})"
            )));
        }
        let body = serde_json::from_slice(&bytes)
            .map_err(|_| InferenceError::provider("invalid embedding terminal JSON"))?;
        let result = terminal(body).map_err(InferenceError::provider)?;
        if let Some(router) = &self.router {
            router.check_snapshot().map_err(InferenceError::provider)?;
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
