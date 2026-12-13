//! Ordinary synchronous retrieval. Unlike the private native pilot, this
//! adapter consumes Lemonade's service contract, not an engine protocol.

use std::time::Instant;

use super::{
    LoadedModelEntry, ModelLoadOptions, QualityTier, SelectedModel,
    client::LemonadeHttpClient,
    load::{
        LoadRequest, ReplyName, build_llamacpp_args, inferred_recipe, ordinary_alias_target,
        ordinary_registration, validate_load_refusal,
    },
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

    /// Only a verified alias changes the expected reply name. Keep that
    /// evidence local to this reservation, including any automatic reload
    /// before a probe, inference or singleton fallback.
    pub(super) async fn activate<T: Send>(
        &self,
        session: &mut OwnedTransport<'_, T>,
        client: &LemonadeHttpClient,
        model: &str,
    ) -> InferenceResult<String> {
        let mut key = self.key.clone();
        if model != key.model_id {
            return Err(InferenceError::provider(
                "retrieval model changed after selection",
            ));
        }
        // A catalog ID never authorizes reuse. When options are omitted the
        // declarative load reconciles defaults (a no-op for a matching model).
        let can_reuse = key.load_options.ctx_size.is_some() && key.device.is_some();
        let live = if can_reuse || self.high_quality {
            session
                .prepare(async { Ok(client.get_json::<LiveResidency>("/health").await.ok()) })
                .await?
        } else {
            None
        };
        let mut alias = None;
        if let Some(checkpoint) = key.checkpoint.as_deref()
            && !key.recipe.is_empty()
            && !live.as_ref().is_some_and(|health| {
                health
                    .all_models_loaded
                    .iter()
                    .any(|m| m.model_name == model)
            })
            && let Some(target) = session
                .prepare(async { Ok(ordinary_alias_target(client, model, &key.recipe).await) })
                .await?
        {
            // The pin rewrites aliases only. Health names the public row;
            // a winning user registration changes the wire name, not the
            // requested id or the evidence required for a persisted lane.
            let registration = session
                .prepare(async {
                    Ok(ordinary_registration(client, &target, &key.recipe, checkpoint).await)
                })
                .await?;
            if let Some((canonical, public)) = registration {
                key.model_id = public;
                alias = Some(canonical);
            } else if !target.starts_with("builtin.") {
                key.model_id = target.clone();
                alias = Some(target);
            }
        }
        if can_reuse
            && live.as_ref().is_some_and(|health| {
                let models = &health.all_models_loaded;
                models
                    .iter()
                    .filter(|m| m.model_name == key.model_id)
                    .count()
                    == 1
                    && health_matches(models, &key)
            })
        {
            tracing::debug!(model, "Reusing live retrieval profile");
            return Ok(alias.unwrap_or(key.model_id));
        }
        if self.high_quality && !live.is_some_and(|health| health.has_room_for_hq(&key)) {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "spare HQ embedding residency",
            });
        }
        let reply_name = if key.checkpoint.is_some() {
            ReplyName::Exact(alias.as_deref().unwrap_or(model))
        } else {
            ReplyName::Direct(client, model)
        };
        let body = LoadRequest::for_recipe(model, &key.recipe, &key.load_options);
        exchange(session, "load", TimeoutClass::ModelActivation, async {
            let response: serde_json::Value = model_response(
                client.post_model_load_response(&body).await?,
                reply_name,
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
                    && reply_name.matches(reported, Some(&response)).await,
                "Lemonade did not acknowledge the selected retrieval profile"
            );
            Ok(reported.to_owned())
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
    expected: Option<&str>,
) -> anyhow::Result<U> {
    let model = body["model"]
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("missing model"))?;
    model_response(
        client.post_json_response(path, body).await?,
        expected.map_or(ReplyName::Direct(client, model), ReplyName::Exact),
        false,
    )
    .await
}

async fn model_response<U: serde::de::DeserializeOwned>(
    (response, url): (reqwest::Response, String),
    model: ReplyName<'_>,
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
            LemonadeConnection, LemonadeOwnership, LemonadeTimeouts, client::MAX_ERROR_BODY_BYTES,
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
                                None,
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
                        .activate(session, &client, "user.rank")
                        .await
                        .map(|_| ())
                })
            }));
            assert!(futures::poll!(&mut request).is_pending());
            let (mut peer, _) = listener.accept().await.unwrap();
            let path = if route == "plain" { "load" } else { route };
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

        async fn reply(listener: &TcpListener, path: &str, status: &str, body: Value) {
            let (mut peer, _) = listener.accept().await.unwrap();
            let mut input = vec![0; path.len()];
            peer.read_exact(&mut input).await.unwrap();
            assert_eq!(input, path.as_bytes());
            let body = body.to_string();
            peer.write_all(format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()
            ).as_bytes()).await.unwrap();
        }

        enum Route {
            Selected,
            Direct,
            Automatic,
        }
        use Route::*;
        for (route, field, value, reported) in [
            (Selected, "id", json!("Other"), "Ranker"),
            (Selected, "checkpoint", json!("different"), "Ranker"),
            (Selected, "downloaded", json!(false), "Ranker"),
            (Direct, "checkpoint", json!("different"), "Ranker"),
            (Direct, "id", json!("Ranker"), "Other"),
            (Automatic, "recipe", json!("flm"), "Ranker"),
            (Automatic, "id", json!("Other"), "Ranker"),
            (Automatic, "id", json!("Ranker"), "Other"),
        ] {
            let selected = matches!(route, Selected);
            let automatic = matches!(route, Automatic);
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
                        return exchange(
                            session,
                            "rerank",
                            TimeoutClass::Provider,
                            post_inference::<Value>(
                                &client,
                                "/rerank",
                                &json!({"model":"rank"}),
                                None,
                            ),
                        )
                        .await
                        .map(|_| ());
                    }
                    let checkpoint = if selected { "weights" } else { "" };
                    RetrievalProfile::new("rank", "llamacpp", checkpoint, Default::default(), false)
                        .activate(session, &client, "rank")
                        .await
                        .map(|_| ())
                })
            });
            let metadata = async || {
                reply(&listener, "GET /internal/aliases ", "200 OK", json!({"aliases":[{
                    "alias":"rank", "target":"builtin.Ranker", "recipe":"llamacpp", "downloaded":true
                }]})).await;
                let mut row = json!({"id":"Ranker", "checkpoint":"weights", "recipe":"llamacpp", "downloaded":true});
                row[field] = value.clone();
                reply(&listener, "GET /v1/models/builtin.Ranker ", "200 OK", row).await;
            };
            let server = async {
                if selected {
                    metadata().await;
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
                if !selected {
                    metadata().await;
                }
            };
            let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                tokio::join!(request, server)
            })
            .await
            .unwrap();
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
                        None,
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
