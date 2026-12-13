use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::*;
use crate::lemonade::{LoadedModelEntry, runtime::health_matches};
use crate::queue::admission::AttemptRecovery;

#[derive(Clone)]
pub(in crate::lemonade) enum DirectTrust {
    Owned(Arc<OwnedChat>),
    #[cfg(test)]
    Fixture(Arc<std::sync::atomic::AtomicBool>),
    #[cfg(feature = "native-search-fixture")]
    RigFixture(Arc<AtomicU64>),
}

impl DirectTrust {
    pub(in crate::lemonade) fn check_router(&self) -> Result<()> {
        match self {
            Self::Owned(owned) => owned.check_router(),
            #[cfg(feature = "native-search-fixture")]
            Self::RigFixture(_) => Ok(()),
            #[cfg(test)]
            Self::Fixture(alive) => {
                ensure!(
                    alive.load(Ordering::Acquire),
                    "fixture router evidence lost"
                );
                Ok(())
            }
        }
    }

    pub(in crate::lemonade) async fn preflight(
        &self,
        client: &LemonadeHttpClient,
        key: &LoadedProfileKey,
    ) -> InferenceResult<()> {
        match self {
            Self::Owned(owned) => async {
                owned.local_checkpoint(
                    key.checkpoint
                        .as_deref()
                        .context("missing chat checkpoint")?,
                )?;
                // Exact native, downloaded catalog entry only. Health is used
                // for residency after load, not to allow a different route.
                owned.check_router()?;
                let models: Models = client.get_json("/models").await?;
                owned.check_router()?;
                let mut matches = models.data.iter().filter(|entry| entry.id == key.model_id);
                let m = matches
                    .next()
                    .context("chat model absent from owned catalog")?;
                ensure!(
                    matches.next().is_none()
                        && m.downloaded
                        && m.recipe == "llamacpp"
                        && m.source == "extra_models_dir"
                        && Some(m.checkpoint.as_str()) == key.checkpoint.as_deref(),
                    "unverified native CPU chat catalog route"
                );
                if let Some(args) = &key.load_options.llamacpp_args {
                    let mut args = args.split_whitespace();
                    while let Some(flag) = args.next() {
                        ensure!(
                            matches!(
                                flag,
                                "--batch-size" | "--ubatch-size" | "--threads" | "--parallel"
                            ) && args
                                .next()
                                .is_some_and(|value| value.parse::<u32>().is_ok()),
                            "unsupported staged CPU chat load option"
                        );
                    }
                }
                owned.preflight_cpu().await
            }
            .await
            .map_err(InferenceError::provider),
            #[cfg(test)]
            Self::Fixture(_) => self.check_router().map_err(InferenceError::provider),
            #[cfg(feature = "native-search-fixture")]
            Self::RigFixture(_) => Ok(()),
        }
    }

    pub(super) async fn bind_backend(
        &self,
        client: &LemonadeHttpClient,
        key: &LoadedProfileKey,
    ) -> InferenceResult<Option<BoundBackend>> {
        match self {
            Self::Owned(owned) => async {
                let live = live_backend(owned, client, key).await?;
                let proof = owned
                    .attest_backend(
                        live.pid,
                        live.model.backend_url.clone(),
                        live.launch_command.clone(),
                        owned.local_checkpoint(
                            key.checkpoint
                                .as_deref()
                                .context("missing chat checkpoint")?,
                        )?,
                    )
                    .await?;
                Ok::<_, anyhow::Error>(Some(BoundBackend { live, proof }))
            }
            .await
            .map_err(InferenceError::provider),
            #[cfg(test)]
            Self::Fixture(_) => Ok(None),
            #[cfg(feature = "native-search-fixture")]
            Self::RigFixture(child) if child.load(Ordering::Acquire) == 1 => Ok(None),
            #[cfg(feature = "native-search-fixture")]
            Self::RigFixture(_) => Err(InferenceError::provider(
                "fixture original child not present",
            )),
        }
    }

    pub(super) fn check_before_output(&self, proof: Option<&BoundBackend>) -> Result<()> {
        match self {
            Self::Owned(owned) => proof
                .context("missing executing CPU chat child proof")?
                .proof
                .check(owned),
            #[cfg(test)]
            Self::Fixture(_) => Ok(()),
            #[cfg(feature = "native-search-fixture")]
            Self::RigFixture(child) => {
                ensure!(
                    child.load(Ordering::Acquire) == 1,
                    "fixture native CPU chat child changed"
                );
                Ok(())
            }
        }
    }

    pub(super) async fn confirm_backend(
        &self,
        client: &LemonadeHttpClient,
        key: &LoadedProfileKey,
        proof: Option<&BoundBackend>,
    ) -> InferenceResult<()> {
        match self {
            Self::Owned(owned) => async {
                let proof = proof.context("missing executing CPU chat child proof")?;
                let live = live_backend(owned, client, key).await?;
                ensure!(
                    live.pid == proof.live.pid
                        && live.model.backend_url == proof.live.model.backend_url
                        && live.launch_command == proof.live.launch_command,
                    "the native CPU chat child changed during generation"
                );
                proof.proof.check(owned)
            }
            .await
            .map_err(InferenceError::provider),
            #[cfg(test)]
            Self::Fixture(_) => self.check_router().map_err(InferenceError::provider),
            #[cfg(feature = "native-search-fixture")]
            Self::RigFixture(_) => self
                .check_before_output(proof)
                .map_err(InferenceError::provider),
        }
    }

    pub(super) fn retain_recovery(&self, receipt: AttemptRecovery) {
        match self {
            Self::Owned(owned) => owned.launcher.retain_direct_chat_recovery(receipt),
            #[cfg(test)]
            Self::Fixture(_) => {}
            #[cfg(feature = "native-search-fixture")]
            Self::RigFixture(_) => {}
        }
    }
}

pub(super) struct BoundBackend {
    live: LiveBackend,
    proof: BackendProof,
}

#[derive(Deserialize)]
struct Models {
    data: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
    #[serde(default)]
    downloaded: bool,
    #[serde(default)]
    recipe: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    checkpoint: String,
}

#[derive(Deserialize)]
struct Health {
    status: String,
    version: String,
    all_models_loaded: Vec<LiveBackend>,
}

#[derive(Deserialize)]
struct LiveBackend {
    #[serde(flatten)]
    model: LoadedModelEntry,
    #[serde(default)]
    pid: u32,
    #[serde(default)]
    launch_command: Vec<String>,
}

async fn live_backend(
    owned: &OwnedChat,
    client: &LemonadeHttpClient,
    key: &LoadedProfileKey,
) -> Result<LiveBackend> {
    owned.check_router()?;
    let health: Health = client.get_json("/health").await?;
    ensure!(
        health.status == "ok" && health.version == "2026.50.10",
        "unexpected owned chat router health"
    );
    let mut loaded = health
        .all_models_loaded
        .into_iter()
        .filter(|entry| entry.model.model_name == key.model_id);
    let live = loaded.next().context("native chat model is not resident")?;
    ensure!(
        loaded.next().is_none()
            && health_matches(std::slice::from_ref(&live.model), key)
            && live.model.model_type == "llm"
            && live.model.device == "cpu",
        "unsupported live CPU chat route"
    );
    owned.check_router()?;
    Ok(live)
}
