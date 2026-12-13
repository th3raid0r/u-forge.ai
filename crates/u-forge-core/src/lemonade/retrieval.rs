//! Ordinary synchronous retrieval. Unlike the private native pilot, this
//! adapter consumes Lemonade's service contract, not an engine protocol.

use std::time::Instant;

use super::{
    LemonadeHealth, ModelLoadOptions, SelectedModel,
    client::LemonadeHttpClient,
    load::{LoadRequest, build_llamacpp_args, inferred_recipe},
    runtime::{LoadedProfileKey, health_matches},
    selector::chat_device_slot,
    serving_admission::transport::{OwnedTransport, WireOutcome},
};
use crate::queue::{InferenceError, InferenceResult, TimeoutClass};

#[derive(Debug, Clone)]
pub(super) struct RetrievalProfile(LoadedProfileKey);

impl RetrievalProfile {
    pub(super) fn selected(selected: &SelectedModel, options: ModelLoadOptions) -> Self {
        Self::new(
            &selected.model_id,
            &selected.recipe,
            &selected.checkpoint,
            options,
        )
    }

    pub(super) fn inferred(model: &str, options: &ModelLoadOptions) -> Self {
        Self::new(model, inferred_recipe(model), "", options.clone())
    }

    // #110 has already established the recipe and exact options here. Do
    // not re-infer the recipe from a user-defined registration's spelling.
    #[cfg(target_os = "linux")]
    pub(super) fn for_attested_reload(
        selected: Option<&Self>,
        model: &str,
        options: &ModelLoadOptions,
    ) -> Self {
        let checkpoint = selected.and_then(|profile| profile.0.checkpoint.as_deref());
        Self::new(
            model,
            "llamacpp",
            checkpoint.unwrap_or_default(),
            options.clone(),
        )
    }

    fn new(model: &str, recipe: &str, checkpoint: &str, mut options: ModelLoadOptions) -> Self {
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
        Self(LoadedProfileKey {
            model_id: model.into(),
            checkpoint: (!checkpoint.is_empty()).then(|| checkpoint.to_owned()),
            recipe: recipe.into(),
            device: device.map(str::to_owned),
            backend,
            load_options: options,
            reasoning: None,
        })
    }

    pub(super) async fn activate<T: Send>(
        &self,
        session: &mut OwnedTransport<'_, T>,
        client: &LemonadeHttpClient,
        model: &str,
    ) -> InferenceResult<()> {
        let key = &self.0;
        if model != key.model_id {
            return Err(InferenceError::provider(
                "retrieval model changed after selection",
            ));
        }
        // A catalog ID never authorizes reuse. When options are omitted the
        // declarative load reconciles defaults (a no-op for a matching model).
        if key.load_options.ctx_size.is_some() && key.device.is_some() {
            let live = session
                .prepare(async {
                    Ok(
                        LemonadeHealth::fetch_with_connection(client.connection().clone())
                            .await
                            .ok(),
                    )
                })
                .await?;
            if live.is_some_and(|health| {
                let models = &health.all_models_loaded;
                models.iter().filter(|m| m.model_name == model).count() == 1
                    && health_matches(models, key)
            }) {
                tracing::debug!(model, "Reusing live retrieval profile");
                return Ok(());
            }
        }
        let body = LoadRequest::for_recipe(model, &key.recipe, &key.load_options);
        exchange(session, "load", TimeoutClass::ModelActivation, async {
            let response: serde_json::Value = client.post_model_load(&body).await?;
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
                    client.post_json::<_, serde_json::Value>("/rerank", &serde_json::json!({})),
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
