//! CPU pilot embeddings reserve admission through the complete response, even on cancellation.

use std::{
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use anyhow::ensure;
use async_openai::types::embeddings::{
    CreateEmbeddingRequest, CreateEmbeddingResponse, EmbeddingInput,
};
use async_trait::async_trait;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{order_batch_response, single_vector};
use crate::{
    ai::embeddings::{
        EmbeddingModelInfo, EmbeddingProvider, EmbeddingProviderType, EmbeddingSpace,
    },
    lemonade::{
        EmbeddedLemonade, LemonadeConnection, LemonadeHttpClient, LoadedModelEntry,
        ModelLoadOptions, QualityTier, SelectedModel,
        embedding_identity::EmbeddingIdentity,
        load::LoadRequest,
        serving_admission::{
            ServingAdmission,
            transport::{OwnedTransport, PolicyDispatch, WireOutcome},
        },
    },
    queue::{
        CancellationToken, InferenceError, InferenceResult, TimeoutClass,
        admission::{AttemptRecovery, EmbeddingOrigin},
    },
    routing_activation::{
        BulkPublication, DispatchBlocked, FixedCompanion, ProfileGeneration, RouteTarget,
    },
    routing_policy::RouteClass,
};

// Retain the exact recovery handle until its own exchange completes or is retired.
static RECOVERY: LazyLock<RecoverySlot> = LazyLock::new(Mutex::default);
type RecoverySlot = Mutex<Option<Recovery>>;
struct Recovery {
    id: uuid::Uuid,
    route: ExchangeRoute,
    api_base: String,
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
    launcher: Option<Arc<EmbeddedLemonade>>,
}

#[derive(Clone)]
pub(crate) struct AdmittedEmbedding {
    target: Arc<Target>,
    dimensions: usize,
    identity: Option<Arc<EmbeddingIdentity>>, // None is reserved for the HTTP fixture.
    generation: ProfileGeneration,
    routing: Option<FixedCompanion>,
    #[cfg(any(test, feature = "native-search-fixture"))]
    fixture_space: Option<EmbeddingSpace>,
}

static NEXT_GENERATION: AtomicU64 = AtomicU64::new(1);

impl AdmittedEmbedding {
    pub(crate) fn route_identity(&self) -> (RouteTarget, ProfileGeneration) {
        (
            RouteTarget {
                id: format!("standard-embedding:{}", self.target.model),
                model: self.target.model.clone(),
                class: RouteClass::Cpu,
            },
            self.generation,
        )
    }

    pub(crate) fn bind_fixed_companion(mut self, routing: FixedCompanion) -> Self {
        self.routing = Some(routing);
        self
    }

    pub(crate) fn begin_bulk_publication(&self) -> InferenceResult<Option<BulkPublication>> {
        self.routing
            .as_ref()
            .map(FixedCompanion::begin_bulk_publication)
            .transpose()
            .map_err(blocked)
    }

    async fn dispatch_policy(
        &self,
        origin: EmbeddingOrigin,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Option<PolicyDispatch>> {
        let Some(routing) = &self.routing else {
            return Ok(None);
        };
        let mut changes = routing.changes();
        let prepared = loop {
            cancellation.check_cancelled()?;
            changes.borrow_and_update();
            match routing.try_prepare() {
                Ok(prepared) => break prepared,
                Err(DispatchBlocked::Preparing | DispatchBlocked::InFlight)
                    if origin == EmbeddingOrigin::Bulk =>
                {
                    // The bounded bulk producer can wait behind chat.
                    // Search never waits behind the session's active slot.
                    tokio::select! {
                        biased;
                        _ = cancellation.cancelled() => return Err(cancellation.error()),
                        next = changes.changed() => next.map_err(InferenceError::provider)?,
                    }
                }
                Err(reason) => return Err(blocked(reason)),
            }
        };
        let (target, generation) = self.route_identity();
        Ok(Some(PolicyDispatch {
            prepared,
            target_id: target.id,
            generation,
        }))
    }

    /// Activate *one* selected, downloaded CPU profile for a lane. Construct
    /// only the selected candidate, never all hardware alternatives. Use a
    /// new activation for changed selection/options/credentials, not a hint
    /// derived from a catalog-loaded model name.
    #[cfg(test)]
    pub(crate) async fn activate(
        launcher: Arc<EmbeddedLemonade>,
        connection: Arc<LemonadeConnection>,
        selected: &SelectedModel,
        dimensions: usize,
        cancellation: &CancellationToken,
    ) -> InferenceResult<Self> {
        Self::activate_checked(
            launcher,
            connection,
            selected,
            dimensions,
            cancellation,
            |_| Ok(()),
        )
        .await
    }

    pub(crate) async fn activate_checked(
        launcher: Arc<EmbeddedLemonade>,
        connection: Arc<LemonadeConnection>,
        selected: &SelectedModel,
        dimensions: usize,
        cancellation: &CancellationToken,
        check_space: impl FnOnce(&EmbeddingSpace) -> anyhow::Result<()> + Send + 'static,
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
            || selected
                .registered_space()
                .is_none_or(|space| space.dimensions != dimensions)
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
                    let _retirement = launcher.isolated_embedding_guard()?;
                    let target = Arc::new(Target {
                        serving: connection.serving_admission(),
                        connection,
                        model,
                        checkpoint,
                        options,
                        launcher: Some(launcher),
                    });
                    target.load(sequence).await?;
                    let identity = sequence
                        .prepare(async {
                            EmbeddingIdentity::attest(
                                target.connection.clone(),
                                &target.model,
                                dimensions,
                                target.options.clone(),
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
                    check_space(&identity.space).map_err(InferenceError::provider)?;
                    let adapter = Self {
                        target,
                        dimensions,
                        identity: Some(identity),
                        generation: ProfileGeneration(
                            NEXT_GENERATION.fetch_add(1, Ordering::Relaxed),
                        ),
                        routing: None,
                        #[cfg(any(test, feature = "native-search-fixture"))]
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
        sequence: &mut OwnedTransport<'_, Final>,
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
        let policy = self.dispatch_policy(origin, cancellation).await?;
        self.target
            .serving
            .run_embedding_sequence_with_policy(origin, cancellation, policy, move |sequence| {
                Box::pin(async move {
                    let _retirement = adapter.target.retirement_guard()?;
                    adapter
                        .singleton(
                            sequence,
                            text,
                            !matches!(origin, EmbeddingOrigin::Search(_)),
                        )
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
        let policy = self
            .dispatch_policy(EmbeddingOrigin::Bulk, cancellation)
            .await?;
        self.target
            .serving
            .run_embedding_sequence_with_policy(EmbeddingOrigin::Bulk, cancellation, policy, move |sequence| {
                Box::pin(async move {
                    let _retirement = adapter.target.retirement_guard()?;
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

    pub(in crate::lemonade) fn is_native_standard_for(
        &self,
        connection: &Arc<LemonadeConnection>,
    ) -> bool {
        if !Arc::ptr_eq(&self.target.connection, connection) {
            return false;
        }
        // The isolated pilot binds only its attested, fixed standard
        // companion. Do not bring staged HQ or unrelated queues into a turn.
        match &self.target.launcher {
            Some(launcher) => self.routing.is_some() && launcher.is_isolated(),
            None => cfg!(any(test, feature = "native-search-fixture")),
        }
    }

    pub(in crate::lemonade) fn model(&self) -> &str {
        &self.target.model
    }

    /// Only called by the owning native chat driver, on its borrowed child
    /// sequence. Never load, queue, retry, or take the companion policy gate.
    pub(in crate::lemonade) async fn awaited_resident_query<Final: Send>(
        &self,
        sequence: &mut OwnedTransport<'_, Final>,
        text: String,
    ) -> InferenceResult<Vec<f32>> {
        let _retirement = self.target.retirement_guard()?;
        self.singleton(sequence, text, false).await
    }

    #[cfg(any(test, feature = "native-search-fixture"))]
    pub(in crate::lemonade) fn fixture(
        connection: Arc<LemonadeConnection>,
        serving: ServingAdmission,
        model: &str,
    ) -> Self {
        Self {
            target: Arc::new(Target {
                connection,
                serving,
                model: model.into(),
                checkpoint: "private/fixture".into(),
                options: ModelLoadOptions::default(),
                launcher: None,
            }),
            dimensions: 1,
            identity: None,
            generation: ProfileGeneration(NEXT_GENERATION.fetch_add(1, Ordering::Relaxed)),
            routing: None,
            fixture_space: Some(EmbeddingSpace::fixture(model, 1)),
        }
    }

    async fn singleton<Final: Send>(
        &self,
        sequence: &mut OwnedTransport<'_, Final>,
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

fn blocked(reason: DispatchBlocked) -> InferenceError {
    match reason {
        DispatchBlocked::RecoveryRequired => InferenceError::FabricUncertain,
        DispatchBlocked::NoRoute | DispatchBlocked::LegacyNoSelection => {
            InferenceError::CapabilityUnavailable {
                capability: "native CPU embedding",
            }
        }
        DispatchBlocked::Switching => InferenceError::Superseded,
        DispatchBlocked::Preparing | DispatchBlocked::InFlight => InferenceError::FabricBusy,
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
        #[cfg(any(test, feature = "native-search-fixture"))]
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

type BackendPin = Option<(Arc<EmbeddingIdentity>, Arc<LoadedModelEntry>)>;

impl Target {
    fn retirement_guard(&self) -> InferenceResult<Option<tokio::sync::OwnedRwLockReadGuard<()>>> {
        match &self.launcher {
            Some(launcher) => launcher.isolated_embedding_guard(),
            None => Ok(None),
        }
    }

    async fn load<Final: Send>(
        &self,
        sequence: &mut OwnedTransport<'_, Final>,
    ) -> InferenceResult<()> {
        let body = serde_json::to_value(LoadRequest::for_recipe(
            &self.model,
            "llamacpp",
            &self.options,
        ))
        .map_err(InferenceError::provider)?;
        if body.get("llamacpp_args").is_some() && !self.connection.has_admin_api_key() {
            return Err(InferenceError::provider("missing owned admin credential"));
        }
        if self.launcher.is_some() {
            let client = LemonadeHttpClient::from_connection(self.connection.clone());
            sequence
                .prepare(async {
                    let preflight = async {
                        let models: Models = client.get_json("/models?show_all=true").await?;
                        let mut models = models.data.iter().filter(|m| m.id == self.model);
                        let model = models.next().ok_or_else(|| anyhow::anyhow!(
                            "selected CPU embedding model is absent from the owned catalog"
                        ))?;
                        ensure!(models.next().is_none()
                            && model.recipe == "llamacpp" && model.checkpoint == self.checkpoint
                            && model.labels.iter().any(|label| label.eq_ignore_ascii_case("embeddings")),
                            "selected CPU embedding model has an ambiguous or different catalog identity");
                        ensure!(model.downloaded, "selected CPU embedding checkpoint is not installed in the private cache");
                        Ok::<_,anyhow::Error>(())
                    };
                    preflight.await.map_err(|e| {
                        InferenceError::classify_timeout(e, TimeoutClass::ModelActivation)
                    })
                })
                .await?;
        }
        self.exchange(sequence, ExchangeRoute::Load, &body, None, |value| {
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
        sequence: &mut OwnedTransport<'_, Final>,
        kind: ExchangeRoute,
        texts: Vec<String>,
        pin: BackendPin,
    ) -> InferenceResult<CreateEmbeddingResponse> {
        if self.launcher.is_some() && pin.is_none() {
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
        self.exchange(sequence, kind, &body, pin, |value| {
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
        sequence: &mut OwnedTransport<'_, Final>,
        kind: ExchangeRoute,
        body: &(impl Serialize + Sync),
        pin: BackendPin,
        terminal: impl FnOnce(Value) -> anyhow::Result<T> + Send,
    ) -> InferenceResult<T> {
        if !self.connection.has_api_key() {
            return Err(InferenceError::provider(
                "missing owned inference credential",
            ));
        }
        if self
            .launcher
            .as_ref()
            .is_some_and(|launcher| launcher.is_shutting_down())
        {
            return Err(InferenceError::FabricUncertain);
        }
        let id = uuid::Uuid::new_v4();
        let start = Instant::now();
        let mut armed = false;
        let mut confirmed = false;
        let result = sequence
            .exchange(|wire| {
                armed = true;
                if let Some(launcher) = &self.launcher
                    && launcher.is_isolated()
                {
                    launcher.retain_native_attempt_recovery(wire.recovery);
                } else {
                    *RECOVERY.lock() = Some(Recovery {
                        id,
                        route: kind,
                        api_base: self.connection.api_base().into(),
                        attempt: wire.recovery,
                    });
                }
                // The owned driver may report cancellation even when the
                // exact exchange finished during drain. Keep physical and
                // logical outcomes separate when retiring recovery metadata.
                let confirmed = &mut confirmed;
                async move {
                    let client = LemonadeHttpClient::from_connection(self.connection.clone());
                    let post = match kind {
                        ExchangeRoute::Load => client.post_model_load_response(body).await,
                        _ => client.post_json_response(kind.path(), body).await,
                    };
                    let (response, _) = match post {
                        Ok(response) => response,
                        Err(error) => {
                            // A failed connect sent no request. Do not fence another lane
                            // for work Lemonade could not have received. A lost response
                            // after dispatch remains uncertain.
                            let unsent = error
                                .downcast_ref::<reqwest::Error>()
                                .is_some_and(reqwest::Error::is_connect);
                            let failure =
                                InferenceError::classify_timeout(error, kind.timeout_class());
                            if unsent {
                                *confirmed = true;
                                return WireOutcome::TrustedCompletion(Err(failure));
                            }
                            return WireOutcome::Uncertain(failure);
                        }
                    };
                    match Self::read_terminal(kind, response, pin, terminal).await {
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
        kind: ExchangeRoute,
        response: reqwest::Response,
        pin: BackendPin,
        terminal: impl FnOnce(Value) -> anyhow::Result<T>,
    ) -> InferenceResult<T> {
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|error| InferenceError::classify_timeout(error, kind.timeout_class()))?;
        if !status.is_success() {
            return Err(InferenceError::provider(format!(
                "Lemonade {} returned {status}",
                kind.path()
            )));
        }
        let body = serde_json::from_slice(&bytes)
            .map_err(|_| InferenceError::provider("invalid embedding terminal JSON"))?;
        let result = terminal(body).map_err(InferenceError::provider)?;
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
