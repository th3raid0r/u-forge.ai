//! Shared profile activation for the staged direct stream and activation-only callers.

use std::time::Instant;

use anyhow::ensure;
use serde::Deserialize;

use super::{LemonadeRuntime, LemonadeRuntimeProfile, LoadedProfileKey, health_matches};
use crate::{
    lemonade::{
        LoadedModelEntry, ModelLoadOptions,
        chat::direct_admission::DirectTrust,
        client::LemonadeHttpClient,
        load::{build_llamacpp_args, load_chat_acknowledged},
        serving_admission::transport::{OnWire, OwnedTransport, WireOutcome},
        unload::unload_chat_acknowledged,
    },
    queue::{CancellationToken, InferenceError, InferenceResult, TimeoutClass},
};

const ROUTER_VERSION: &str = "2026.50.10";

pub(in crate::lemonade) struct DirectProfile {
    key: LoadedProfileKey,
    options: ModelLoadOptions,
    checkpoint: String,
}

impl DirectProfile {
    pub(in crate::lemonade) fn new(profile: &LemonadeRuntimeProfile) -> anyhow::Result<Self> {
        let (mut key, mut options) = profile.loaded_key_and_options()?;
        ensure!(
            key.recipe == "llamacpp" && key.backend.as_deref() == Some("cpu"),
            "staged chat supports only the pinned CPU llama.cpp route"
        );
        ensure!(
            !key.model_id.is_empty(),
            "staged chat requires an exact model ID"
        );
        options.llamacpp_backend = Some("cpu".into());
        key.load_options.llamacpp_backend = options.llamacpp_backend.clone();
        // Compare what /load actually sends, including generated (u)batch
        // arguments. Otherwise a warm, same-context profile could mask a
        // changed load configuration.
        key.load_options.llamacpp_args = build_llamacpp_args(&options);
        let checkpoint = key
            .checkpoint
            .clone()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow::anyhow!("staged chat requires a concrete model checkpoint"))?;
        Ok(Self {
            key,
            options,
            checkpoint,
        })
    }

    pub(in crate::lemonade) fn model(&self) -> &str {
        &self.key.model_id
    }

    pub(in crate::lemonade) async fn activate<T>(
        &self,
        runtime: &LemonadeRuntime,
        session: &mut OwnedTransport<'_, T>,
        trust: &DirectTrust,
        client: &LemonadeHttpClient,
    ) -> InferenceResult<bool> {
        let started = Instant::now();
        let health = session.prepare(checked_health(client, trust)).await?;
        session.prepare(trust.preflight(client, &self.key)).await?;
        let previous = runtime
            .staged_model
            .lock()
            .expect("runtime state mutex poisoned")
            .clone();
        let mut unloaded = false;
        if let Some(previous) = previous
            && previous != self.key.model_id
            && health.is_resident(&previous)
        {
            session
                .exchange(|wire| {
                    activation_exchange(wire, trust, async {
                        runtime.set_direct_profile(None);
                        unload_chat_acknowledged(client, &previous).await?;
                        runtime.set_direct_model(None);
                        trust.check_router()
                    })
                })
                .await?;
            unloaded = true;
        }
        // A live option value doesn't tell us whether it came from a previous
        // request or today's server/model defaults. Re-declare omitted fields;
        // the pinned /load route resolves them and is a no-op if already equal.
        let options = &self.key.load_options;
        let loaded = options.ctx_size.is_none()
            || options.llamacpp_args.is_none()
            || !health_matches(&health.all_models_loaded, &self.key);
        if loaded {
            session
                .exchange(|wire| {
                    activation_exchange(wire, trust, async {
                        runtime.set_direct_profile(None);
                        load_chat_acknowledged(
                            client,
                            &self.key.model_id,
                            &self.checkpoint,
                            &self.options,
                        )
                        .await?;
                        trust.check_router()?;
                        // Preserve acknowledged ownership even if cancellation
                        // prevents the follow-up health check from running.
                        runtime.set_direct_model(Some(&self.key.model_id));
                        Ok(())
                    })
                })
                .await?;
        }
        if loaded || unloaded {
            // For omitted options, reconciliation is the declarative load ack,
            // not a wildcard health match. Verify residency, route identity and
            // all explicit options before publishing a key or sending chat.
            let health = session.prepare(checked_health(client, trust)).await?;
            if !health.is_resident(&self.key.model_id) {
                runtime.set_direct_model(None);
            }
            if !health_matches(&health.all_models_loaded, &self.key) {
                return Err(InferenceError::provider(
                    "activated Lemonade profile could not be verified",
                ));
            }
        }
        tracing::debug!(
            role = "direct_chat",
            loaded,
            elapsed_us = started.elapsed().as_micros() as u64,
            "Lemonade profile activation"
        );
        Ok(loaded)
    }
}

impl DirectProfile {
    pub(in crate::lemonade) fn key(&self) -> &LoadedProfileKey {
        &self.key
    }

    pub(in crate::lemonade) async fn verify_resident(
        &self,
        trust: &DirectTrust,
        client: &LemonadeHttpClient,
        companion: Option<&str>,
    ) -> InferenceResult<()> {
        let health = checked_health(client, trust).await?;
        if !health_matches(&health.all_models_loaded, &self.key) {
            return Err(InferenceError::provider(
                "retained native chat profile changed",
            ));
        }
        if companion.is_some_and(|model| !health.is_resident(model)) {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "co-resident native CPU embedding profile",
            });
        }
        Ok(())
    }
}

impl LemonadeRuntime {
    pub(in crate::lemonade) fn set_direct_profile(&self, verified: Option<LoadedProfileKey>) {
        *self.active.lock().expect("runtime state mutex poisoned") = verified.map(Into::into);
    }

    pub(in crate::lemonade) fn set_direct_model(&self, model: Option<&str>) {
        *self
            .staged_model
            .lock()
            .expect("runtime state mutex poisoned") = model.map(str::to_owned);
    }

    pub(in crate::lemonade) async fn lock_direct_profile(
        &self,
        cancellation: &CancellationToken,
    ) -> InferenceResult<tokio::sync::OwnedMutexGuard<()>> {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(cancellation.error()),
            guard = self.gate.clone().lock_owned() => Ok(guard),
        }
    }
}

// A missing residency list is not an authoritative empty list on this route.
#[derive(Deserialize)]
struct DirectHealth {
    status: String,
    version: String,
    all_models_loaded: Vec<LoadedModelEntry>,
}

impl DirectHealth {
    fn is_resident(&self, model: &str) -> bool {
        self.all_models_loaded
            .iter()
            .any(|entry| entry.model_name == model)
    }
}

async fn checked_health(
    client: &LemonadeHttpClient,
    trust: &DirectTrust,
) -> InferenceResult<DirectHealth> {
    trust.check_router().map_err(InferenceError::provider)?;
    let health: DirectHealth = client
        .get_json("/health")
        .await
        .map_err(|error| InferenceError::classify_timeout(error, TimeoutClass::ModelActivation))?;
    if health.status != "ok" || health.version != ROUTER_VERSION {
        return Err(InferenceError::provider(
            "unsupported Lemonade router version for staged chat",
        ));
    }
    trust.check_router().map_err(InferenceError::provider)?;
    Ok(health)
}

async fn activation_exchange(
    wire: OnWire,
    trust: &DirectTrust,
    request: impl Future<Output = anyhow::Result<()>>,
) -> WireOutcome<()> {
    if let Err(error) = trust.check_router() {
        // Do not poll the request or fence an operation that was never sent.
        return WireOutcome::TrustedCompletion(Err(InferenceError::provider(error)));
    }
    // The pinned HTTP route has no late proof/recovery channel. Keep this
    // handle with this exchange; do not fabricate a replacement on failure.
    let _recovery = wire.recovery;
    match request.await {
        Ok(()) => WireOutcome::TrustedCompletion(Ok(())),
        Err(error) => WireOutcome::Uncertain(InferenceError::classify_timeout(
            error,
            TimeoutClass::ModelActivation,
        )),
    }
}
