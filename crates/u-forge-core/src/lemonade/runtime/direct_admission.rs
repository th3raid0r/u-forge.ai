//! Shared profile activation for the staged direct stream and activation-only callers.

use std::time::Instant;

use anyhow::ensure;
use serde::Deserialize;

use super::{LemonadeRuntime, LemonadeRuntimeProfile, LoadedProfileKey, health_matches};
use crate::{
    lemonade::{
        LemonadeOwnership, LoadedModelEntry, ModelLoadOptions,
        client::LemonadeHttpClient,
        load::{build_llamacpp_args, load_chat_acknowledged},
        serving_admission::transport::{OnWire, OwnedTransport, WireOutcome},
        unload::unload_chat_acknowledged,
    },
    queue::{CancellationToken, InferenceError, InferenceResult, TimeoutClass},
};

// This is a source-verified protocol slice, not runtime attestation. The
// embedded launch site must supply provenance for router + backend at cutover.
const ROUTER_VERSION: &str = "2026.50.10";

pub(in crate::lemonade) struct DirectProfile {
    key: LoadedProfileKey,
    options: ModelLoadOptions,
    checkpoint: String,
}

impl DirectProfile {
    pub(in crate::lemonade) fn new(
        runtime: &LemonadeRuntime,
        profile: &LemonadeRuntimeProfile,
    ) -> anyhow::Result<Self> {
        let conn = runtime.connection();
        let origin = reqwest::Url::parse(conn.origin())?;
        let loopback = origin.host_str().is_some_and(|host| {
            host.trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        });
        ensure!(
            conn.ownership() == LemonadeOwnership::Embedded && loopback,
            "staged chat requires an owned direct loopback route"
        );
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
        session: &mut OwnedTransport<T>,
    ) -> InferenceResult<bool> {
        let started = Instant::now();
        let client = LemonadeHttpClient::from_connection(runtime.connection.clone());
        let health = session.prepare(checked_health(&client)).await?;
        let previous = runtime
            .staged_model
            .lock()
            .expect("runtime state mutex poisoned")
            .clone();
        let mut unloaded = false;
        if let Some(previous) = previous {
            if !health.is_resident(&previous) {
                // Another staged slot can evict this model at capacity. This
                // only retires local residency; admission has already granted
                // the claim, and health cannot clear a fence.
                runtime.set_direct_profile(None);
                runtime.set_direct_model(None);
            } else if previous != self.key.model_id {
                session
                    .exchange(|wire| {
                        activation_exchange(wire, async {
                            runtime.set_direct_profile(None);
                            unload_chat_acknowledged(&client, &previous).await?;
                            runtime.set_direct_model(None);
                            Ok(())
                        })
                    })
                    .await?;
                unloaded = true;
            }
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
                    activation_exchange(wire, async {
                        runtime.set_direct_profile(None);
                        load_chat_acknowledged(
                            &client,
                            &self.key.model_id,
                            &self.checkpoint,
                            &self.options,
                        )
                        .await?;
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
            let health = session.prepare(checked_health(&client)).await?;
            if !health.is_resident(&self.key.model_id) {
                runtime.set_direct_model(None);
            }
            if !health_matches(&health.all_models_loaded, &self.key) {
                return Err(InferenceError::provider(
                    "activated Lemonade profile could not be verified",
                ));
            }
        }
        runtime.set_direct_model(Some(&self.key.model_id));
        runtime.set_direct_profile(Some(self.key.clone()));
        tracing::debug!(
            role = "direct_chat",
            loaded,
            elapsed_us = started.elapsed().as_micros() as u64,
            "Lemonade profile activation"
        );
        Ok(loaded)
    }
}

impl LemonadeRuntime {
    fn set_direct_profile(&self, verified: Option<LoadedProfileKey>) {
        *self.active.lock().expect("runtime state mutex poisoned") = verified;
    }

    fn set_direct_model(&self, model: Option<&str>) {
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

async fn checked_health(client: &LemonadeHttpClient) -> InferenceResult<DirectHealth> {
    let health: DirectHealth = client
        .get_json("/health")
        .await
        .map_err(|error| InferenceError::classify_timeout(error, TimeoutClass::ModelActivation))?;
    if health.status != "ok" || health.version != ROUTER_VERSION {
        return Err(InferenceError::provider(
            "unsupported Lemonade router version for staged chat",
        ));
    }
    Ok(health)
}

async fn activation_exchange(
    wire: OnWire,
    request: impl Future<Output = anyhow::Result<()>>,
) -> WireOutcome<()> {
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
