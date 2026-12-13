//! Ordinary synchronous retrieval. Unlike the private native pilot, this
//! adapter consumes Lemonade's service contract, not an engine protocol.

use std::time::Instant;

use super::{
    LoadedModelEntry, ModelLoadOptions, QualityTier, SelectedModel,
    client::{LemonadeHttpClient, MAX_ERROR_BODY_BYTES},
    load::{LoadRequest, build_llamacpp_args, inferred_recipe},
    runtime::{LoadedProfileKey, health_matches},
    selector::chat_device_slot,
    serving_admission::transport::{OwnedTransport, WireOutcome},
};
use crate::queue::{InferenceError, InferenceResult, TimeoutClass};

#[derive(Debug, Clone)]
pub(super) struct RetrievalProfile {
    key: LoadedProfileKey,
    high_quality: bool,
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
    fn has_room_for_hq(&self, key: &LoadedProfileKey) -> bool {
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

impl RetrievalProfile {
    pub(super) fn selected(selected: &SelectedModel, options: ModelLoadOptions) -> Self {
        Self::new(
            &selected.model_id,
            &selected.recipe,
            &selected.checkpoint,
            options,
            selected.quality_tier == QualityTier::High,
        )
    }

    pub(super) fn inferred(model: &str, options: &ModelLoadOptions) -> Self {
        Self::new(model, inferred_recipe(model), "", options.clone(), false)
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
        Self { key, high_quality }
    }

    pub(super) async fn activate<T: Send>(
        &self,
        session: &mut OwnedTransport<'_, T>,
        client: &LemonadeHttpClient,
        model: &str,
    ) -> InferenceResult<()> {
        let key = &self.key;
        if model != key.model_id {
            return Err(InferenceError::provider(
                "retrieval model changed after selection",
            ));
        }
        // A catalog ID never authorizes reuse. When options are omitted the
        // declarative load reconciles defaults (a no-op for a matching model).
        let can_reuse = key.load_options.ctx_size.is_some() && key.device.is_some();
        if can_reuse || self.high_quality {
            let live = session
                .prepare(async { Ok(client.get_json::<LiveResidency>("/health").await.ok()) })
                .await?;
            if can_reuse
                && live.as_ref().is_some_and(|health| {
                    let models = &health.all_models_loaded;
                    models.iter().filter(|m| m.model_name == model).count() == 1
                        && health_matches(models, key)
                })
            {
                tracing::debug!(model, "Reusing live retrieval profile");
                return Ok(());
            }
            if self.high_quality && !live.is_some_and(|health| health.has_room_for_hq(key)) {
                return Err(InferenceError::CapabilityUnavailable {
                    capability: "spare HQ embedding residency",
                });
            }
        }
        let body = LoadRequest::for_recipe(model, &key.recipe, &key.load_options);
        exchange(session, "load", TimeoutClass::ModelActivation, async {
            let response: serde_json::Value =
                model_response(client.post_model_load_response(&body).await?, model).await?;
            anyhow::ensure!(
                response["status"] == "success"
                    && response["model_name"] == model
                    && response["recipe"] == key.recipe
                    && key
                        .checkpoint
                        .as_ref()
                        .is_none_or(|id| response["checkpoint"] == *id)
                    && response.get("error").is_none(),
                "Lemonade did not acknowledge the selected retrieval profile"
            );
            Ok(())
        })
        .await
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Lemonade refused model activation before execution")]
struct LoadRefused;

/// ModelRoute::handle can return the same correlated load refusal before
/// invoking embeddings or rerank, including for providers without a profile.
pub(super) async fn post_inference<U: serde::de::DeserializeOwned>(
    client: &LemonadeHttpClient,
    path: &str,
    body: &serde_json::Value,
) -> anyhow::Result<U> {
    let model = body["model"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing model"))?;
    model_response(client.post_json_response(path, body).await?, model).await
}

async fn model_response<U: serde::de::DeserializeOwned>(
    (response, url): (reqwest::Response, String),
    model: &str,
) -> anyhow::Result<U> {
    if response.status().is_success() {
        return Ok(response.json().await?);
    }
    anyhow::ensure!(response.url() == &reqwest::Url::parse(&url)?);
    validate_load_refusal(response, model).await?;
    Err(LoadRefused.into())
}

/// Lemonade v2026.50.10 ModelLoader::write_load_error. Neither a generic
/// OpenAI error nor a load *failure* establishes pre-execution refusal.
async fn validate_load_refusal(mut response: reqwest::Response, model: &str) -> anyhow::Result<()> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        error: Refusal,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Refusal {
        requested_model: String,
        param: String,
        r#type: String,
        code: String,
        message: String,
    }

    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        anyhow::ensure!(chunk.len() <= MAX_ERROR_BODY_BYTES - bytes.len());
        bytes.extend_from_slice(&chunk);
    }
    let Envelope { error } = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(
        error.requested_model == model
            && error.param == "model"
            && error.r#type == error.code
            && !error.message.is_empty()
            && matches!(
                (response.status().as_u16(), error.code.as_str()),
                (404, "model_not_found" | "model_not_supported")
                    | (409, "router_residency_conflict" | "slots_pinned_error")
                    | (400, "model_load_refused")
            )
    );
    Ok(())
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
            tracing::debug!(
                operation,
                success = response.is_ok(),
                service_us = started.elapsed().as_micros() as u64,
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
            LemonadeConnection, LemonadeOwnership, LemonadeTimeouts,
            serving_admission::ServingAdmission,
        },
        queue::{CancellationToken, admission::FabricAdmission},
    };
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
        for (status, body, truncated) in [
            ("500 Internal Server Error", failed, false),
            ("404 Not Found", oversized, false),
            ("404 Not Found", other, false),
            ("404 Not Found", ambiguous, false),
            ("502 Bad Gateway", refusal.clone(), false),
            // Even a syntactically complete prefix is not the complete body.
            ("404 Not Found", refusal, true),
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
                    RetrievalProfile::inferred("user.rank", &ModelLoadOptions::default())
                        .activate(session, &client, "user.rank")
                        .await
                })
            }));
            assert!(futures::poll!(&mut request).is_pending());
            let (mut peer, _) = listener.accept().await.unwrap();
            let mut input = [0; b"POST /v1/load ".len()];
            peer.read_exact(&mut input).await.unwrap();
            assert_eq!(&input, b"POST /v1/load ");
            let length = body.to_string().len() + usize::from(truncated);
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}"
            );
            peer.write_all(reply.as_bytes()).await.unwrap();
            drop(peer);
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
