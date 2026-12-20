//! Ordinary synchronous retrieval. Unlike the private native pilot, this
//! adapter consumes Lemonade's service contract, not an engine protocol.

use std::time::Instant;

use super::{
    Capability, LoadedModelEntry, ModelLoadOptions, QualityTier, SelectedModel,
    client::LemonadeHttpClient,
    load::{LoadRequest, build_llamacpp_args, local_model, validate_load_refusal},
    runtime::{LoadedProfileKey, health_matches},
    selector::chat_device_slot,
    serving_admission::transport::{OwnedTransport, WireOutcome},
};
use crate::EmbeddingSpace;
use crate::queue::{InferenceError, InferenceResult, TimeoutClass};

#[derive(Debug, Clone)]
pub(super) struct RetrievalProfile {
    pub(super) key: LoadedProfileKey,
    high_quality: bool,
    pub(super) companion_of: Option<String>,
    space: Option<EmbeddingSpace>,
    origin: Origin,
}

#[derive(Debug, Clone)]
enum Origin {
    Selected,
    // Preserve the original options until the recipe is known. In particular
    // a llama.cpp alias can itself be spelled with a non-llama suffix.
    Inferred(ModelLoadOptions),
    // An expected /load reply, never evidence of current residency.
    Direct { wire: String },
}

/// Unlike discovery, an omitted resident list cannot mean an empty server.
#[derive(serde::Deserialize)]
struct LiveResidency {
    #[serde(default)]
    status: String,
    #[serde(default)]
    max_models: std::collections::HashMap<String, usize>,
    all_models_loaded: Vec<LoadedModelEntry>,
}

impl LiveResidency {
    fn has_room_for_companion(&self, key: &LoadedProfileKey) -> bool {
        let limit = self.max_models.get("embedding").copied().unwrap_or(0);
        if self.status != "ok" || limit < 2 {
            return false;
        }
        // Require a vacant slot, not a guess at Lemonade's eviction victim.
        // Pinned and busy residents count too. FLM has one slot per type
        // even when the server-wide embedding limit is higher.
        let mut occupied = 0;
        for resident in &self.all_models_loaded {
            if resident.model_type.is_empty() {
                return false;
            }
            if resident.model_type != "embedding" {
                continue;
            }
            // Reconciliation replaces this model in place. This is slot
            // accounting only; the declarative load still has to succeed.
            if resident.model_name == key.model_id && resident.recipe == key.recipe {
                continue;
            }
            if key.recipe == "flm" && (resident.recipe.is_empty() || resident.recipe == "flm") {
                return false;
            }
            occupied += 1;
        }
        occupied < limit
    }
}

const STANDARD_GEMMA_CONTEXT: usize = 2048;

impl SelectedModel {
    pub(super) fn registered_space(&self) -> Option<EmbeddingSpace> {
        self.registered_profile().map(|(space, _)| space)
    }

    // Setup registrations, not a heuristic over model names or vector width.
    fn registered_profile(&self) -> Option<(EmbeddingSpace, usize)> {
        if self.standard_gemma() {
            return Some((EmbeddingSpace::standard_gemma(), STANDARD_GEMMA_CONTEXT));
        }
        let profile = crate::ai::embeddings::QwenProfile::for_model(&self.model_id)?;
        (self.quality_tier == QualityTier::High
            && self.recipe == "llamacpp"
            && super::selector::is_gpu_backend(self.backend.as_deref())
            && self.checkpoint == profile.checkpoint
            && self.load_opts.llamacpp_args.is_none()
            && self.load_opts.ctx_size.is_none_or(|n| n == profile.context)
            && self.max_context_window.is_none_or(|n| n >= profile.context))
        .then(|| (profile.space(), profile.context))
    }

    fn standard_gemma_args(&self) -> bool {
        if self.load_opts.llamacpp_args.is_none() {
            return true;
        }
        // The CPU benchmark spells out the microbatch that /load generates.
        // Compare the entire argument string, including any injected batch size.
        self.recipe == "llamacpp"
            && self.backend.as_deref() == Some("cpu")
            && build_llamacpp_args(&self.load_opts)
                == build_llamacpp_args(&ModelLoadOptions {
                    ctx_size: Some(STANDARD_GEMMA_CONTEXT),
                    ..Default::default()
                })
    }

    fn standard_gemma(&self) -> bool {
        self.quality_tier == QualityTier::Standard
            && self.standard_gemma_args()
            && self
                .load_opts
                .ctx_size
                .is_none_or(|n| n == STANDARD_GEMMA_CONTEXT)
            && (matches!(
                (
                    self.recipe.as_str(),
                    self.model_id
                        .strip_prefix("user.")
                        .unwrap_or(&self.model_id),
                    self.checkpoint.as_str()
                ),
                ("flm", "embed-gemma-300m-FLM", "embed-gemma:300m")
                    | (
                        "llamacpp",
                        "ggml-org/embeddinggemma-300M-GGUF",
                        "ggml-org/embeddinggemma-300M-GGUF:Q8_0"
                    )
            ) || (self.recipe == "llamacpp"
                && self
                    .model_id
                    .strip_prefix("user.")
                    .is_some_and(|id| !id.trim().is_empty())
                && self.checkpoint == "ggml-org/embeddinggemma-300M-GGUF:Q8_0"))
    }
}

impl RetrievalProfile {
    /// Only an explicitly selected, revalidatable registration can be warm.
    /// No-load, alias-inferred and attested-reload paths remain exclusive.
    pub(super) fn search_shape(
        &self,
        stage: crate::queue::admission::SearchStage,
        query_bytes: usize,
        documents: &[String],
    ) -> Option<crate::queue::admission::SearchShape> {
        (matches!(self.origin, Origin::Selected)
            && !self.high_quality
            && self.key.device.is_some()
            && self.key.load_options.ctx_size.is_some()
            && self.key.checkpoint.is_some())
        .then(|| crate::queue::admission::SearchShape {
            stage,
            profile: self.key.clone(),
            query_bytes,
            documents: documents.len(),
            document_bytes: documents.iter().map(String::len).sum(),
        })
    }

    pub(super) fn selected(selected: &SelectedModel, mut options: ModelLoadOptions) -> Self {
        let space = selected.registered_profile().map(|(space, context)| {
            options.ctx_size = Some(context);
            space
        });
        let mut profile = Self::new(
            &selected.model_id,
            &selected.recipe,
            &selected.checkpoint,
            options,
            selected.quality_tier == QualityTier::High,
        );
        profile.space = space;
        profile
    }

    pub(super) fn space_for(&self, model: &str) -> Option<&EmbeddingSpace> {
        self.space.as_ref().filter(|_| model == self.key.model_id)
    }

    pub(super) fn matches_embedding_reply(&self, wire: Option<&str>, reported: &str) -> bool {
        // FastFlowLMServer::embeddings in the pin forwards the checkpoint
        // tag, not the public registration. llama.cpp forwards the request.
        self.space.is_some()
            && (reported == self.key.model_id
                || Some(reported) == wire
                || (self.key.recipe == "flm" && self.key.checkpoint.as_deref() == Some(reported)))
    }

    pub(super) fn inferred(model: &str, options: &ModelLoadOptions) -> Self {
        Self {
            origin: Origin::Inferred(options.clone()),
            ..Self::new(model, "", "", Default::default(), false)
        }
    }

    // #110 has already established the recipe and exact options here. Do
    // not re-infer the recipe from a user-defined registration's spelling.
    #[cfg(target_os = "linux")]
    pub(super) fn for_attested_reload(
        selected: Option<&Self>,
        model: &str,
        options: &ModelLoadOptions,
    ) -> Self {
        let checkpoint = selected.and_then(|profile| profile.key.checkpoint.as_deref());
        Self::new(
            model,
            "llamacpp",
            checkpoint.unwrap_or_default(),
            options.clone(),
            selected.is_some_and(|profile| profile.high_quality),
        )
    }

    fn new(
        model: &str,
        recipe: &str,
        checkpoint: &str,
        mut options: ModelLoadOptions,
        high_quality: bool,
    ) -> Self {
        // Compare what LoadRequest actually sends, including merged engine
        // flags. The batch size of the producer never enters this profile.
        if recipe == "llamacpp" {
            options.llamacpp_args = build_llamacpp_args(&options);
        } else {
            options.llamacpp_backend = None;
            options.llamacpp_device = None;
            options.llamacpp_args = None;
        }
        let backend = options.llamacpp_backend.clone();
        let device = match recipe {
            "flm" => Some("npu"),
            "llamacpp" if backend.is_some() => chat_device_slot(recipe, backend.as_deref()),
            _ => None,
        };
        let key = LoadedProfileKey {
            model_id: model.into(),
            checkpoint: (!checkpoint.is_empty()).then(|| checkpoint.to_owned()),
            recipe: recipe.into(),
            device: device.map(str::to_owned),
            backend,
            load_options: options,
            reasoning: None,
        };
        Self {
            key,
            high_quality,
            companion_of: None,
            space: None,
            origin: Origin::Selected,
        }
    }

    /// Resolve direct constructors once, under the initial grant. Pin their
    /// expected reply tuple, not service state: every later alias batch must
    /// get its own matching declarative load acknowledgement.
    pub(super) async fn activate<T: Send>(
        &mut self,
        session: &mut OwnedTransport<'_, T>,
        client: &LemonadeHttpClient,
        model: &str,
        operation: Capability,
    ) -> InferenceResult<String> {
        if model != self.key.model_id {
            return Err(InferenceError::provider(
                "retrieval model changed after selection",
            ));
        }
        let inferred = if let Origin::Inferred(options) = &self.origin {
            let target = session
                .prepare(local_model(client, model, operation, "", None))
                .await?;
            *self = Self {
                origin: Origin::Direct {
                    wire: target.names.wire.clone(),
                },
                ..Self::new(
                    model,
                    &target.recipe,
                    &target.checkpoint,
                    options.clone(),
                    false,
                )
            };
            Some(target)
        } else {
            None
        };
        let mut key = self.key.clone();
        // A catalog ID never authorizes reuse. When options are omitted the
        // declarative load reconciles defaults (a no-op for a matching model).
        let can_reuse = !matches!(&self.origin, Origin::Direct { wire } if wire != model)
            && key.load_options.ctx_size.is_some()
            && key.device.is_some();
        let live = if can_reuse || self.high_quality || self.companion_of.is_some() {
            session
                .prepare(async { Ok(client.get_json::<LiveResidency>("/health").await.ok()) })
                .await?
        } else {
            None
        };
        let target = match inferred {
            Some(target) => target,
            None => {
                session
                    .prepare(local_model(
                        client,
                        model,
                        operation,
                        &key.recipe,
                        key.checkpoint.as_deref(),
                    ))
                    .await?
            }
        };
        if let Some(primary) = &self.companion_of
            && (target.names.release == *primary || target.names.wire != model)
        {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "distinct direct embedding registration",
            });
        }
        if session.warm_only()
            && (target.names.public != model
                || !live.as_ref().is_some_and(|health| health.status == "ok"))
        {
            return Err(InferenceError::FabricBusy);
        }
        let reply = target.names.wire;
        if let Origin::Direct { wire } = &self.origin
            && *wire != reply
        {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "unchanged retrieval registration",
            });
        }
        if !live.as_ref().is_some_and(|health| {
            health
                .all_models_loaded
                .iter()
                .any(|entry| entry.model_name == model)
        }) {
            key.model_id = target.names.public;
        }
        if (self.high_quality || self.companion_of.is_some())
            && !live
                .as_ref()
                .is_some_and(|health| health.has_room_for_companion(&key))
        {
            return Err(InferenceError::CapabilityUnavailable {
                capability: if self.high_quality {
                    "spare HQ embedding residency"
                } else {
                    "spare companion embedding residency"
                },
            });
        }
        if can_reuse
            && live.as_ref().is_some_and(|health| {
                let models = &health.all_models_loaded;
                matches!(health.status.as_str(), "" | "ok")
                    && models
                        .iter()
                        .filter(|m| m.model_name == key.model_id)
                        .count()
                        == 1
                    && health_matches(models, &key)
            })
        {
            tracing::debug!(model, "Reusing live retrieval profile");
            return Ok(reply);
        }
        if session.warm_only() {
            tracing::debug!(
                model,
                fallback = true,
                "Cold retrieval cannot overlap a stream"
            );
            return Err(InferenceError::FabricBusy);
        }
        let body = LoadRequest::for_recipe(model, &key.recipe, &key.load_options);
        let reported = exchange(session, "load", TimeoutClass::ModelActivation, async {
            let response: serde_json::Value = model_response(
                client.post_model_load_response(&body).await?,
                &reply,
                body.has_backend_args(),
            )
            .await?;
            let reported = response["model_name"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("missing load model"))?;
            anyhow::ensure!(
                response["status"] == "success"
                    && response["recipe"] == key.recipe
                    && key
                        .checkpoint
                        .as_ref()
                        .is_none_or(|id| response["checkpoint"] == *id)
                    && response.get("error").is_none()
                    && reported == reply,
                "Lemonade did not acknowledge the selected retrieval profile"
            );
            Ok(reported.to_owned())
        })
        .await?;
        // A model acknowledgement contains no effective backend evidence.
        if matches!(self.origin, Origin::Selected) && key.device.is_some() {
            let health = session
                .prepare(async {
                    super::LemonadeHealth::fetch_with_client(client)
                        .await
                        .map_err(InferenceError::provider)
                })
                .await?;
            if !health_matches(&health.all_models_loaded, &key) {
                return Err(InferenceError::CapabilityUnavailable {
                    capability: "verified effective retrieval load",
                });
            }
        }
        Ok(reported)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Lemonade refused model activation before execution")]
struct LoadRefused;

/// A constraint across one batch and its singletons, never proof of residency.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct RetrievalRegistration {
    wire: String,
    recipe: String,
    checkpoint: String,
}

/// Read-only preparation returns an unpolled POST for the wire arm. Derive
/// both the endpoint and the checked name from this same request.
pub(super) async fn prepare_inference<'a, U: serde::de::DeserializeOwned>(
    client: &'a LemonadeHttpClient,
    body: &'a serde_json::Value,
    operation: Capability,
    profile: Option<&RetrievalProfile>,
    expected: Option<&str>,
) -> InferenceResult<(
    RetrievalRegistration,
    impl Future<Output = anyhow::Result<U>> + Send + 'a,
)> {
    let path = match operation {
        Capability::Embedding => "/embeddings",
        Capability::Reranking => "/rerank",
        _ => return Err(InferenceError::provider("not a retrieval operation")),
    };
    let model = body["model"]
        .as_str()
        .ok_or_else(|| InferenceError::provider("missing retrieval model"))?;
    let (recipe, checkpoint) = profile.map_or(("", None), |p| {
        (p.key.recipe.as_str(), p.key.checkpoint.as_deref())
    });
    let target = local_model(client, model, operation, recipe, checkpoint).await?;
    if expected.is_some_and(|name| name != target.names.wire) {
        return Err(InferenceError::CapabilityUnavailable {
            capability: "unchanged retrieval registration",
        });
    }
    let registration = RetrievalRegistration {
        wire: target.names.wire.clone(),
        recipe: target.recipe,
        checkpoint: target.checkpoint,
    };
    Ok((registration, async move {
        post_inference(client, path, body, &target.names.wire).await
    }))
}

/// ModelRoute::handle can return the same correlated load refusal before
/// invoking embeddings or rerank, including for providers without a profile.
async fn post_inference<U: serde::de::DeserializeOwned>(
    client: &LemonadeHttpClient,
    path: &str,
    body: &serde_json::Value,
    expected: &str,
) -> anyhow::Result<U> {
    model_response(
        client.post_json_response(path, body).await?,
        expected,
        false,
    )
    .await
}

async fn model_response<U: serde::de::DeserializeOwned>(
    (response, url): (reqwest::Response, String),
    model: &str,
    backend_args: bool,
) -> anyhow::Result<U> {
    if response.status().is_success() {
        anyhow::ensure!(response.url() == &reqwest::Url::parse(&url)?);
        return Ok(response.json().await?);
    }
    validate_load_refusal(response, &url, model, backend_args).await?;
    Err(LoadRefused.into())
}

/// One dispatch arm per synchronous POST. Only a decoded operation response
/// establishes service completion. A connection failure before sending is safe
/// to retry; an interrupted or ambiguous response must fence the shared owner.
pub(super) async fn exchange<T: Send, U>(
    session: &mut OwnedTransport<'_, T>,
    operation: &'static str,
    class: TimeoutClass,
    request: impl Future<Output = anyhow::Result<U>> + Send,
) -> InferenceResult<U> {
    session
        .exchange(|_| async move {
            let started = Instant::now();
            let response = request.await;
            let elapsed = started.elapsed().as_micros() as u64;
            let activation = matches!(class, TimeoutClass::ModelActivation);
            tracing::debug!(
                operation,
                success = response.is_ok(),
                activation_us = if activation { elapsed } else { 0 },
                service_us = if activation { 0 } else { elapsed },
                "Lemonade retrieval exchange"
            );
            match response {
                Ok(value) => WireOutcome::TrustedCompletion(Ok(value)),
                Err(error) if error.is::<LoadRefused>() => {
                    WireOutcome::TrustedCompletion(Err(InferenceError::CapabilityUnavailable {
                        capability: "requested Lemonade model",
                    }))
                }
                Err(error) => {
                    let http = error.downcast_ref::<reqwest::Error>();
                    let timed_out = http.is_some_and(reqwest::Error::is_timeout);
                    if http.is_some_and(reqwest::Error::is_connect) {
                        let failure = if timed_out {
                            InferenceError::TimedOut { class }
                        } else {
                            InferenceError::provider("Lemonade connection failed before dispatch")
                        };
                        WireOutcome::TrustedCompletion(Err(failure))
                    } else {
                        // Do not echo response bodies or retry the operation
                        // after a possibly sent, unconfirmed exchange.
                        tracing::warn!(
                            operation,
                            timed_out,
                            "Unconfirmed Lemonade retrieval response; fencing service"
                        );
                        WireOutcome::Uncertain(if timed_out {
                            InferenceError::TimedOut { class }
                        } else {
                            InferenceError::FabricUncertain
                        })
                    }
                }
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        lemonade::{
            LemonadeConnection, LemonadeOwnership, LemonadeTimeouts, client::MAX_ERROR_BODY_BYTES,
            serving_admission::ServingAdmission,
        },
        queue::{CancellationToken, admission::FabricAdmission},
    };
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn cpu_gemma_explicit_microbatch_matches_the_generated_profile() {
        let mut selected = SelectedModel {
            model_id: "ggml-org/embeddinggemma-300M-GGUF".into(),
            recipe: "llamacpp".into(),
            checkpoint: "ggml-org/embeddinggemma-300M-GGUF:Q8_0".into(),
            backend: Some("cpu".into()),
            quality_tier: QualityTier::Standard,
            load_opts: ModelLoadOptions {
                ctx_size: Some(2048),
                llamacpp_backend: Some("cpu".into()),
                ..Default::default()
            },
            max_context_window: None,
            tool_capable: false,
            reasoning_capable: false,
            diagnostics: vec![],
        };
        let generated = RetrievalProfile::selected(&selected, selected.load_opts.clone());
        selected.load_opts.llamacpp_args = Some("--ubatch-size 2048".into());
        let explicit = RetrievalProfile::selected(&selected, selected.load_opts.clone());
        assert_eq!(explicit.key, generated.key);
        assert_eq!(
            explicit.space_for(&selected.model_id),
            Some(&EmbeddingSpace::standard_gemma())
        );
        assert_eq!(explicit.space, generated.space);

        selected.load_opts.batch_size = Some(512);
        assert!(selected.registered_space().is_none());
        selected.load_opts.batch_size = None;
        let mut gpu = selected.clone();
        gpu.backend = Some("vulkan".into());
        gpu.load_opts.llamacpp_backend = gpu.backend.clone();
        assert!(gpu.registered_space().is_none());

        for args in ["--ubatch-size 512", "--threads 1 --ubatch-size 2048"] {
            selected.load_opts.llamacpp_args = Some(args.into());
            assert!(selected.registered_space().is_none(), "{args}");
        }
    }

    async fn reply(
        listener: &tokio::net::TcpListener,
        path: &str,
        status: &str,
        body: serde_json::Value,
    ) {
        let (mut peer, _) = listener.accept().await.unwrap();
        let mut input = vec![0; path.len()];
        peer.read_exact(&mut input).await.unwrap();
        assert_eq!(input, path.as_bytes());
        let body = body.to_string();
        peer.write_all(format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()
            ).as_bytes()).await.unwrap();
    }

    #[tokio::test]
    async fn uncorrelated_or_incomplete_load_errors_still_fence_replacements() {
        let refusal = serde_json::json!({"error":{
            "type":"model_not_found", "code":"model_not_found", "param":"model",
            "requested_model":"user.rank", "message":"Model 'user.rank' was not found."
        }});
        let mut other = refusal.clone();
        other["error"]["requested_model"] = "user.other".into();
        let mut ambiguous = refusal.clone();
        ambiguous["error"]["type"] = "model_load_error".into();
        let mut failed = ambiguous.clone();
        failed["error"]["code"] = "model_load_error".into();
        let mut oversized = refusal.clone();
        oversized["error"]["message"] = "x".repeat(MAX_ERROR_BODY_BYTES).into();
        let admin = serde_json::json!({"error":{
            "message":"Admin authorization is required to change backend arguments or collection manifest sources",
            "type":"invalid_request_error", "code":"admin_required"
        }});
        let mut generic = admin.clone();
        generic["error"]["message"] = "Admin authorization is required".into();
        let wrong_name =
            serde_json::json!({"status":"success","model_name":"rank","recipe":"llamacpp"});
        let wrong_recipe =
            serde_json::json!({"status":"success","model_name":"user.rank","recipe":"flm"});
        for (route, status, body, truncated) in [
            ("load", "200 OK", wrong_name, false),
            ("load", "200 OK", wrong_recipe, false),
            ("load", "500 Internal Server Error", failed, false),
            ("load", "404 Not Found", oversized, false),
            ("load", "404 Not Found", other, false),
            ("load", "404 Not Found", ambiguous, false),
            ("load", "502 Bad Gateway", refusal.clone(), false),
            ("load", "403 Forbidden", generic, false),
            ("plain", "403 Forbidden", admin.clone(), false),
            ("rerank", "403 Forbidden", admin.clone(), false),
            ("embeddings", "403 Forbidden", admin.clone(), false),
            // Even a syntactically complete prefix is not the complete body.
            ("load", "403 Forbidden", admin, true),
            ("load", "404 Not Found", refusal, true),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let connection = Arc::new(
                LemonadeConnection::with_credentials(
                    &format!("http://{}/v1", listener.local_addr().unwrap()),
                    LemonadeOwnership::External,
                    None,
                    None,
                    LemonadeTimeouts::default(),
                )
                .unwrap(),
            );
            let owner = FabricAdmission::default();
            let serving = ServingAdmission::fixture(&connection, owner.clone());
            let client = LemonadeHttpClient::from_connection(connection.clone());
            let token = CancellationToken::new();
            let mut request = Box::pin(serving.run_owned_exclusive(&token, move |session| {
                Box::pin(async move {
                    if matches!(route, "rerank" | "embeddings") {
                        return exchange(
                            session,
                            route,
                            TimeoutClass::Provider,
                            post_inference::<serde_json::Value>(
                                &client,
                                &format!("/{route}"),
                                &serde_json::json!({"model":"user.rank"}),
                                "user.rank",
                            ),
                        )
                        .await
                        .map(|_| ());
                    }
                    let opts = ModelLoadOptions {
                        ctx_size: (route == "load").then_some(2048),
                        ..Default::default()
                    };
                    RetrievalProfile::inferred("user.rank", &opts)
                        .activate(session, &client, "user.rank", Capability::Reranking)
                        .await
                        .map(|_| ())
                })
            }));
            assert!(futures::poll!(&mut request).is_pending());
            let path = if route == "plain" { "load" } else { route };
            if path == "load" {
                reply(
                    &listener,
                    "GET /v1/models/user.rank ",
                    "200 OK",
                    crate::lemonade::model_fixture::row("rank", "llamacpp", "reranking", "weights"),
                )
                .await;
            }
            let (mut peer, _) = listener.accept().await.unwrap();
            let expected = format!("POST /v1/{path} ");
            let mut input = vec![0; expected.len()];
            peer.read_exact(&mut input).await.unwrap();
            assert_eq!(input, expected.as_bytes());
            let length = body.to_string().len() + usize::from(truncated);
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            );
            peer.write_all(reply.as_bytes()).await.unwrap();
            drop(peer);
            // No management service to corroborate a different reply name.
            drop(listener);
            assert!(matches!(
                request.await,
                Err(InferenceError::FabricUncertain)
            ));
            let replacement = ServingAdmission::fixture(&connection, owner);
            assert!(matches!(
                replacement
                    .owner()
                    .admit_exclusive(replacement.claim(), &token)
                    .await,
                Err(InferenceError::FabricUncertain)
            ));
        }
    }

    #[tokio::test]
    async fn alias_name_alone_cannot_settle_a_mismatched_load_or_refusal() {
        use serde_json::{Value, json};
        use tokio::net::TcpListener;

        enum Route {
            Selected,
            Direct,
            Automatic,
            ShadowedDirect,
            ShadowedAutomatic,
        }
        use Route::*;
        let builtin = "builtin.Ranker";
        let extra = "extra.Ranker";
        for (route, target, field, value, reported) in [
            (Selected, builtin, "id", json!("Other"), "Ranker"),
            (
                Selected,
                builtin,
                "checkpoint",
                json!("different"),
                "Ranker",
            ),
            (Selected, builtin, "downloaded", json!(false), "Ranker"),
            (Direct, builtin, "checkpoint", json!("different"), "Ranker"),
            (Direct, builtin, "id", json!("Ranker"), "Other"),
            (Automatic, builtin, "recipe", json!("flm"), "Ranker"),
            (Automatic, builtin, "id", json!("Other"), "Ranker"),
            // Discovery after an automatic POST cannot prove which model
            // refused the request when the rewritten bare key is shadowed.
            (Automatic, builtin, "id", json!(builtin), "Ranker"),
            (Automatic, builtin, "id", json!("Ranker"), "Other"),
            (Direct, extra, "source", json!("huggingface"), extra),
            (Automatic, extra, "id", json!("Other"), extra),
            (Automatic, extra, "id", json!("Ranker"), "Ranker"),
            (Selected, "user.Ranker", "id", json!("Ranker"), extra),
            // A bare alias cannot name a shadowed registration.
            (Automatic, "Ranker", "id", json!(extra), extra),
            // A real user.rank takes precedence. Neither the alias reply
            // nor a direct reply with a different checkpoint can settle it.
            (ShadowedDirect, builtin, "id", json!("rank"), "Ranker"),
            (
                ShadowedDirect,
                builtin,
                "checkpoint",
                json!("changed"),
                "rank",
            ),
            (ShadowedAutomatic, builtin, "id", json!("rank"), "Ranker"),
            // A malformed winner isn't a 404 authorizing alias fallback.
            (ShadowedAutomatic, builtin, "id", json!("other"), "Ranker"),
        ] {
            let selected = matches!(route, Selected);
            let automatic = matches!(route, Automatic | ShadowedAutomatic);
            let shadowed = matches!(route, ShadowedDirect | ShadowedAutomatic);
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let client =
                LemonadeHttpClient::new(&format!("http://{}/v1", listener.local_addr().unwrap()));
            let connection = client.connection().clone();
            let owner = FabricAdmission::default();
            let serving = ServingAdmission::fixture(&connection, owner.clone());
            let token = CancellationToken::new();
            let request = serving.run_owned_exclusive(&token, move |session| {
                Box::pin(async move {
                    if automatic {
                        let body = json!({"model":"rank"});
                        let (_, post) = session
                            .prepare(prepare_inference::<Value>(
                                &client,
                                &body,
                                Capability::Reranking,
                                None,
                                None,
                            ))
                            .await?;
                        return exchange(session, "rerank", TimeoutClass::Provider, post)
                            .await
                            .map(|_| ());
                    }
                    let mut profile = if selected {
                        RetrievalProfile::new(
                            "rank",
                            "llamacpp",
                            "weights",
                            Default::default(),
                            false,
                        )
                    } else {
                        RetrievalProfile::inferred("rank", &Default::default())
                    };
                    profile
                        .activate(session, &client, "rank", Capability::Reranking)
                        .await
                        .map(|_| ())
                })
            });
            let valid = field == "id" && value == if shadowed { "rank" } else { "Ranker" };
            let metadata = async || {
                let exact =
                    crate::lemonade::model_fixture::row("rank", "llamacpp", "reranking", "weights");
                if shadowed {
                    let mut row = exact.clone();
                    row[field] = value.clone();
                    reply(&listener, "GET /v1/models/user.rank ", "200 OK", row).await;
                    if field != "id" || value == "rank" {
                        reply(&listener, "GET /v1/models/rank ", "200 OK", exact).await;
                    }
                    return;
                }
                for namespace in ["user", "extra", "builtin"] {
                    reply(
                        &listener,
                        &format!("GET /v1/models/{namespace}.rank "),
                        "404 Not Found",
                        json!({}),
                    )
                    .await;
                }
                reply(&listener, "GET /v1/models/rank ", "200 OK", exact).await;
                reply(
                    &listener,
                    "GET /internal/aliases ",
                    "200 OK",
                    json!({"aliases":[{
                        "alias":"rank", "target":target, "recipe":"llamacpp", "downloaded":true
                    }]}),
                )
                .await;
                let mut row = crate::lemonade::model_fixture::row(
                    "Ranker",
                    "llamacpp",
                    "reranking",
                    "weights",
                );
                let lookup = if target == "Ranker" {
                    reply(
                        &listener,
                        "GET /v1/models/user.Ranker ",
                        "404 Not Found",
                        json!({}),
                    )
                    .await;
                    extra
                } else {
                    target
                };
                row["source"] = json!(if lookup == extra {
                    "extra_models_dir"
                } else {
                    "huggingface"
                });
                row[field] = value.clone();
                reply(
                    &listener,
                    &format!("GET /v1/models/{lookup} "),
                    "200 OK",
                    row,
                )
                .await;
            };
            let server = async {
                metadata().await;
                if !valid {
                    return;
                }
                if automatic {
                    reply(&listener, "POST /v1/rerank ", "409 Conflict", json!({"error":{
                        "message":"All loaded models are pinned", "param":"model", "requested_model":reported,
                        "type":"slots_pinned_error", "code":"slots_pinned_error"
                    }})).await;
                } else {
                    reply(&listener, "POST /v1/load ", "200 OK", json!({
                        "status":"success", "model_name":reported, "checkpoint":"weights", "recipe":"llamacpp"
                    })).await;
                }
            };
            let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(request, server)
            })
            .await
            .unwrap();
            if !valid {
                assert!(matches!(
                    result,
                    Err(InferenceError::CapabilityUnavailable { .. })
                ));
                let replacement = ServingAdmission::fixture(&connection, owner);
                assert!(
                    replacement
                        .owner()
                        .admit_exclusive(replacement.claim(), &token)
                        .await
                        .is_ok()
                );
                continue;
            }
            assert!(matches!(result, Err(InferenceError::FabricUncertain)));
            let replacement = ServingAdmission::fixture(&connection, owner);
            assert!(matches!(
                replacement
                    .owner()
                    .admit_exclusive(replacement.claim(), &token)
                    .await,
                Err(InferenceError::FabricUncertain)
            ));
        }
    }

    #[tokio::test]
    async fn truncated_service_reply_fences_before_a_replacement_can_dispatch() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connection = Arc::new(
            LemonadeConnection::with_credentials(
                &format!("http://{}/v1", listener.local_addr().unwrap()),
                LemonadeOwnership::External,
                None,
                None,
                LemonadeTimeouts::default(),
            )
            .unwrap(),
        );
        // This test intentionally creates an unrecoverable fence. Never
        // install it on the process owner used by other service tests.
        let owner = FabricAdmission::default();
        let serving = ServingAdmission::fixture(&connection, owner.clone());
        let client = LemonadeHttpClient::from_connection(connection.clone());
        let token = CancellationToken::new();
        let mut request = Box::pin(serving.run_owned_exclusive(&token, move |session| {
            Box::pin(async move {
                exchange(
                    session,
                    "rerank",
                    TimeoutClass::Provider,
                    post_inference::<serde_json::Value>(
                        &client,
                        "/rerank",
                        &serde_json::json!({"model":"rank"}),
                        "rank",
                    ),
                )
                .await
            })
        }));
        assert!(futures::poll!(&mut request).is_pending());
        let (mut peer, _) = listener.accept().await.unwrap();
        let mut input = [0; 1024];
        assert_ne!(peer.read(&mut input).await.unwrap(), 0);
        let replacement = ServingAdmission::fixture(&connection, owner);
        let mut retry = Box::pin(
            replacement
                .owner()
                .admit_exclusive(replacement.claim(), &token),
        );
        assert!(futures::poll!(&mut retry).is_pending());
        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
            .await
            .unwrap();
        drop(peer);
        assert!(matches!(
            request.await,
            Err(InferenceError::FabricUncertain)
        ));
        assert!(matches!(retry.await, Err(InferenceError::FabricUncertain)));
    }
}
