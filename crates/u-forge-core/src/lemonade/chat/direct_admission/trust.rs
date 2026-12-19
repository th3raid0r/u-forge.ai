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
                owned.check_router()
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
                Ok::<_, anyhow::Error>(Some(BoundBackend { live }))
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

    pub(super) fn check_before_output(&self, _proof: Option<&BoundBackend>) -> Result<()> {
        match self {
            Self::Owned(owned) => owned.check_router(),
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
                let proof = proof.context("missing selected chat profile")?;
                let live = live_backend(owned, client, key).await?;
                ensure!(
                    live.backend_url == proof.live.backend_url
                        && live.recipe_options == proof.live.recipe_options,
                    "the native CPU chat route changed during generation"
                );
                owned.check_router()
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
    live: LoadedModelEntry,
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

async fn live_backend(
    owned: &OwnedChat,
    client: &LemonadeHttpClient,
    key: &LoadedProfileKey,
) -> Result<LoadedModelEntry> {
    owned.check_router()?;
    let health = crate::lemonade::LemonadeHealth::fetch_with_client(client).await?;
    let mut loaded = health
        .all_models_loaded
        .into_iter()
        .filter(|entry| entry.model_name == key.model_id);
    let live = loaded.next().context("native chat model is not resident")?;
    ensure!(
        loaded.next().is_none()
            && health_matches(std::slice::from_ref(&live), key)
            && live.model_type == "llm"
            && live.device == "cpu",
        "unsupported live CPU chat route"
    );
    owned.check_router()?;
    Ok(live)
}
