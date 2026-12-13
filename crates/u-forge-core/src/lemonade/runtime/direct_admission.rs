//! Shared profile activation for the staged direct stream and activation-only callers.

use std::time::Instant;

use anyhow::ensure;

use super::{LemonadeRuntime, LemonadeRuntimeProfile, LoadedProfileKey, health_matches};
use crate::{
    lemonade::{
        LemonadeHealth, LemonadeOwnership, ModelLoadOptions,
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
        let health = session.prepare(checked_health(runtime)).await?;
        let previous = runtime
            .active_profile()
            .filter(|key| key.model_id != self.key.model_id);
        let client = LemonadeHttpClient::from_connection(runtime.connection.clone());
        if let Some(previous) = &previous {
            session
                .exchange(|wire| {
                    activation_exchange(wire, async {
                        unload_chat_acknowledged(&client, &previous.model_id).await?;
                        *runtime.active.lock().expect("runtime state mutex poisoned") = None;
                        Ok(())
                    })
                })
                .await?;
        }
        let loaded = !health_matches(&health, &self.key);
        if loaded {
            session
                .exchange(|wire| {
                    activation_exchange(wire, async {
                        load_chat_acknowledged(
                            &client,
                            &self.key.model_id,
                            &self.checkpoint,
                            &self.options,
                        )
                        .await?;
                        // Record acknowledged residency even if the caller left during load.
                        *runtime.active.lock().expect("runtime state mutex poisoned") =
                            Some(self.key.clone());
                        Ok(())
                    })
                })
                .await?;
        }
        if loaded || previous.is_some() {
            // Residency evidence, not execution/fence recovery. Do not let the
            // generation route auto-load after an unexpected or changed profile.
            let health = session.prepare(checked_health(runtime)).await?;
            if !health_matches(&health, &self.key) {
                return Err(InferenceError::provider(
                    "activated Lemonade profile could not be verified",
                ));
            }
        }
        *runtime.active.lock().expect("runtime state mutex poisoned") = Some(self.key.clone());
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

async fn checked_health(runtime: &LemonadeRuntime) -> InferenceResult<LemonadeHealth> {
    let health = LemonadeHealth::fetch_with_connection(runtime.connection.clone())
        .await
        .map_err(|error| InferenceError::classify_timeout(error, TimeoutClass::ModelActivation))?;
    if health.status != "ok" || health.version.as_deref() != Some(ROUTER_VERSION) {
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
