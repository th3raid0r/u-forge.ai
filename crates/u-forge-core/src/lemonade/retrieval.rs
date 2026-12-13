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
        let device = backend
            .as_deref()
            .and_then(|backend| chat_device_slot(recipe, Some(backend)));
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
        if key.load_options.ctx_size.is_some() && key.backend.is_some() {
            let live = session
                .prepare(async {
                    Ok(
                        LemonadeHealth::fetch_with_connection(client.connection().clone())
                            .await
                            .ok(),
                    )
                })
                .await?;
            if live.is_some_and(|health| health_matches(&health.all_models_loaded, key)) {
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
                    let not_sent = error
                        .downcast_ref::<reqwest::Error>()
                        .is_some_and(reqwest::Error::is_connect);
                    let error = InferenceError::classify_timeout(error, class);
                    if not_sent {
                        WireOutcome::TrustedCompletion(Err(error))
                    } else {
                        WireOutcome::Uncertain(error)
                    }
                }
            }
        })
        .await
}
