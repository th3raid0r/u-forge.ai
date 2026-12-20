//! One explicit or managed operation. The lock covers discovery through
//! terminal progress and rediscovery, including retries from the downloads UI.

use super::*;
use crate::setup_panel::SetupChatTarget;
use anyhow::{Result, anyhow, bail, ensure};
use u_forge_core::lemonade::{
    BackendState, DownloadAction, SetupBackendChoice, SetupComponent, SetupComponentState,
};

mod configured;
pub(in crate::app_view) use configured::AcquisitionReview;
pub(super) use configured::{Demand, Inventory};

// Keep the same evidence requirement across job waits, rechecks and readback.
#[derive(Clone, Copy)]
pub(super) enum Discovery {
    FilesOnly,
    Backend,
}

impl Discovery {
    async fn read(self, connection: &Arc<LemonadeConnection>) -> Result<LemonadeServerCatalog> {
        // A management session is checking concrete registrations. Confirm
        // a completely empty response before treating them all as absent.
        let catalog = read_inventory(connection.clone(), true).await?;
        if matches!(self, Self::Backend)
            && let Some(reason) = &catalog.diagnostics.system_info
        {
            bail!("Cannot verify backend prerequisites: {reason}");
        }
        Ok(catalog)
    }
}

pub(super) struct SetupSession {
    discovery: Discovery,
    cancellation: Option<CancellationToken>,
    _guard: tokio::sync::OwnedMutexGuard<()>,
    connection: Arc<LemonadeConnection>,
    pub(super) manager: LemonadeManagement,
    pub(super) catalog: LemonadeServerCatalog,
    events: tokio::sync::broadcast::Sender<ManagementProgressEvent>,
    confirmed: bool,
}

#[cfg(test)]
mod tests;

impl SetupSession {
    pub(super) async fn start(
        connection: Arc<LemonadeConnection>,
        events: tokio::sync::broadcast::Sender<ManagementProgressEvent>,
        lock: Arc<tokio::sync::Mutex<()>>,
        confirmed: bool,
        discovery: Discovery,
    ) -> Result<Self> {
        let guard = lock.lock_owned().await;
        let manager = LemonadeManagement::new(connection.clone());
        manager.authorize_mutation(confirmed).await?;
        let catalog = discovery.read(&connection).await?;
        Ok(Self {
            discovery,
            _guard: guard,
            cancellation: None,
            connection,
            manager,
            catalog,
            events,
            confirmed,
        })
    }

    fn check_current(&self) -> Result<()> {
        ensure!(
            !self
                .cancellation
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled),
            "Profile superseded"
        );
        Ok(())
    }

    // An observer can be lost while the server still owns the download.
    // Join a running job by observing its durable record, never POST twice.
    // Return false when the caller must verify a recovered result instead.
    async fn prepare_job(&mut self, id: &str, retry: bool) -> Result<bool> {
        self.observe_job(id, retry, false).await
    }

    async fn observe_job(&mut self, id: &str, retry: bool, mut joined: bool) -> Result<bool> {
        for _ in 0..3600 {
            self.check_current()?;
            let jobs = crate::setup_panel::parse_download_jobs(&self.manager.downloads().await?)?;
            let job = jobs.iter().find(|job| job.id == id);
            let Some(job) = job else {
                ensure!(!retry, "Job {id} no longer exists; recheck Downloads");
                if joined {
                    self.catalog = self.discovery.read(&self.connection).await?;
                }
                return Ok(!joined);
            };
            let owned = self.connection.ownership() == LemonadeOwnership::Embedded;
            if owned && !retry && job.allows(DownloadAction::Pause) {
                joined = true;
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
            let completed = owned && !retry && job.allows(DownloadAction::Remove);
            if completed && joined {
                self.catalog = self.discovery.read(&self.connection).await?;
                return Ok(false);
            }
            // A completed record can outlive evicted weights. The caller
            // observed a missing target under the lock. Preserve stopped
            // failures and user pauses until an explicit Retry.
            ensure!(
                completed || (retry && job.retryable()),
                "Job {id} already exists; recheck its status or retry it from Downloads"
            );
            let removed = self
                .manager
                .control_download(id, DownloadAction::Remove, self.confirmed)
                .await?;
            ensure!(
                removed["status"] == "ok" && removed["missing"] != true,
                "Job {id} changed during retry; recheck Downloads"
            );
            return Ok(true);
        }
        bail!("Job {id} still running; recheck Downloads")
    }

    async fn finish_job(
        &mut self,
        id: &str,
        stream: u_forge_core::lemonade::ManagementProgressReceiver,
    ) -> Result<()> {
        if let Err(error) = forward_management_events(stream, &self.events).await {
            // A dropped subscription need not mean that the server stopped.
            // Only join a matching live/completed job; never resend on error.
            if self.connection.ownership() != LemonadeOwnership::Embedded
                || !crate::setup_panel::parse_download_jobs(&self.manager.downloads().await?)?
                    .iter()
                    .any(|job| {
                        job.id == id
                            && (job.allows(DownloadAction::Pause)
                                || job.allows(DownloadAction::Remove))
                    })
            {
                return Err(error);
            }
            self.observe_job(id, false, true).await?;
        } else {
            self.catalog = self.discovery.read(&self.connection).await?;
        }
        Ok(())
    }

    pub(super) async fn ensure_backend(
        &mut self,
        recipe: &str,
        preference: &[String],
        retry: bool,
    ) -> Result<bool> {
        let choice = self.choose_backend(recipe, preference)?;
        self.install_choice(choice, retry).await
    }

    fn choose_backend(&self, recipe: &str, preference: &[String]) -> Result<SetupBackendChoice> {
        select_setup_backend(&self.catalog, recipe, preference).ok_or_else(|| {
            let reason = self
                .catalog
                .backends
                .iter()
                .find(|b| {
                    b.recipe == recipe
                        && (preference.is_empty() || preference.contains(&b.backend))
                        && b.lifecycle_state() == BackendState::ActionRequired
                })
                .map(|b| b.message.as_str())
                .unwrap_or("no compatible backend reported");
            anyhow!("Cannot install {recipe} ({reason}); resolve prerequisites and Recheck")
        })
    }

    pub(super) async fn install_choice(
        &mut self,
        choice: SetupBackendChoice,
        retry: bool,
    ) -> Result<bool> {
        let recipe = choice.recipe.as_str();
        if !choice.needs_install() {
            return Ok(false);
        }
        if !self
            .prepare_job(&format!("backend:{recipe}:{}", choice.backend), retry)
            .await?
        {
            ensure!(
                self.catalog.has_ready_backend(recipe, &choice.backend),
                "Recovered backend is unavailable; recheck Downloads"
            );
            return Ok(false);
        }
        self.check_current()?;
        let stream = self
            .manager
            .install_backend_stream(recipe, &choice.backend, self.confirmed)
            .await?;
        self.finish_job(&format!("backend:{recipe}:{}", choice.backend), stream)
            .await?;
        ensure!(
            self.catalog.has_ready_backend(recipe, &choice.backend),
            "Install finished but {recipe}:{} is not ready; Recheck before continuing",
            choice.backend
        );
        Ok(true)
    }

    pub(super) async fn pull_component(
        &mut self,
        component: &SetupComponent,
        retry: bool,
    ) -> Result<bool> {
        match component_state(&self.catalog, component) {
            SetupComponentState::Ready => return Ok(false),
            SetupComponentState::Conflict(reason) => bail!(reason),
            _ => (),
        }
        let spec = component.pull_spec();
        self.pull(
            spec.model_name,
            spec.checkpoint,
            spec.recipe,
            spec.embedding,
            retry,
        )
        .await?;
        ensure!(
            component_state(&self.catalog, component) == SetupComponentState::Ready,
            "Pull finished but {} is not ready; Recheck before continuing",
            spec.model_name
        );
        Ok(true)
    }

    async fn pull(
        &mut self,
        model: &str,
        checkpoint: Option<&str>,
        recipe: Option<&str>,
        embedding: Option<bool>,
        retry: bool,
    ) -> Result<()> {
        if !self.prepare_job(&format!("model:{model}"), retry).await? {
            return Ok(());
        }
        self.start_pull(model, checkpoint, recipe, embedding).await
    }

    async fn start_pull(
        &mut self,
        model: &str,
        checkpoint: Option<&str>,
        recipe: Option<&str>,
        embedding: Option<bool>,
    ) -> Result<()> {
        self.check_current()?;
        let blocked = &self.catalog.diagnostics.blocked_acquisitions;
        ensure!(
            !blocked.contains(model) && !blocked.contains(model.trim_start_matches("user.")),
            "Indirect or cloud registration; select a local model"
        );
        let stream = self
            .manager
            .pull_stream(model, checkpoint, recipe, embedding, self.confirmed)
            .await?;
        self.finish_job(&format!("model:{model}"), stream).await
    }

    pub(super) fn chat_backend(
        &self,
        target: &SetupChatTarget,
        device: &u_forge_core::ChatDevice,
        config: &AppConfig,
    ) -> Result<SetupBackendChoice> {
        let id = &target.id;
        let recipe = &target.recipe;
        target.validate(&self.catalog)?;
        let manual_backend = crate::setup_panel::manual_setup_backend(config, &self.catalog, id)?;
        ensure!(
            u_forge_core::lemonade::chat_selection::recipe_supports_device(recipe, device),
            "Selected model {id} ({recipe}) cannot run on {device:?}; recheck the model and device"
        );
        let preference = if let Some(backend) = manual_backend {
            vec![backend]
        } else {
            crate::setup_panel::chat_backend_preference(&self.catalog, config, recipe, device)
        };
        // Empty means "any" to the generic installer, not to chat eligibility.
        ensure!(
            !preference.is_empty(),
            "No eligible chat backend for {recipe}; recheck Setup"
        );
        self.choose_backend(recipe, &preference)
    }

    pub(super) async fn prepare_chat(
        &mut self,
        target: &SetupChatTarget,
        device: &u_forge_core::ChatDevice,
        config: &AppConfig,
    ) -> Result<bool> {
        let choice = self.chat_backend(target, device, config)?;
        self.install_choice(choice, false).await?;
        self.cache_chat(target, |session| {
            let backend = session.chat_backend(target, device, config)?;
            ensure!(!backend.needs_install(), "Backend changed. Recheck Setup.");
            Ok(())
        })
        .await
    }

    async fn cache_chat(
        &mut self,
        target: &SetupChatTarget,
        check_backend: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<bool> {
        self.cache_registration(target, false, check_backend, |catalog| {
            target.validate(catalog)?;
            Ok(chat_component_state(catalog, &target.id))
        })
        .await
    }

    pub(super) async fn cache_registration(
        &mut self,
        target: &SetupChatTarget,
        retry: bool,
        check_backend: impl FnOnce(&Self) -> Result<()>,
        state: impl Fn(&LemonadeServerCatalog) -> Result<SetupComponentState>,
    ) -> Result<bool> {
        let id = &target.id;
        ensure!(
            !target.checkpoint.trim().is_empty(),
            "Missing checkpoint. Recheck models."
        );
        match state(&self.catalog)? {
            SetupComponentState::Ready => Ok(false),
            SetupComponentState::NeedsDownload => {
                // Built-ins are pulled by name, not re-registered. Recheck
                // after waiting for jobs and before sending that name.
                let start = self.prepare_job(&format!("model:{id}"), retry).await?;
                self.catalog = self.discovery.read(&self.connection).await?;
                let refreshed = state(&self.catalog)?;
                check_backend(self)?;
                if refreshed == SetupComponentState::Ready {
                    return Ok(false);
                }
                ensure!(start, "Recovered model is unavailable; recheck Downloads");
                self.start_pull(id, None, None, None).await?;
                ensure!(
                    state(&self.catalog)? == SetupComponentState::Ready,
                    "Pull finished but {id} is not ready; Recheck"
                );
                Ok(true)
            }
            _ => bail!("Selected chat model {id} is no longer compatible; Recheck"),
        }
    }

    pub(super) async fn retry(&mut self, id: &str) -> Result<()> {
        if let Some((recipe, backend)) = id.strip_prefix("backend:").and_then(|s| s.split_once(':'))
        {
            self.ensure_backend(recipe, &[backend.to_owned()], true)
                .await?;
        } else if let Some(name) = id.strip_prefix("model:") {
            if let Some(component) = initial_setup_components()
                .into_iter()
                .find(|c| c.pull_spec().model_name == name)
            {
                self.pull_component(&component, true).await?;
            } else {
                let model = self
                    .catalog
                    .models
                    .iter()
                    .find(|m| m.id == name)
                    .ok_or_else(|| anyhow!("Job model {name} no longer exists in the catalog"))?;
                if !model.downloaded {
                    ensure!(
                        u_forge_core::lemonade::chat_selection::ChatPhase::Activation
                            .amd_recipe_ready(&self.catalog, &model.recipe),
                        "Backend for {name} is not installed and compatible; Recheck before retrying"
                    );
                    self.pull(name, None, None, None, true).await?;
                }
            }
        } else {
            bail!("Unrecognized download job {id}; recheck Downloads");
        }
        Ok(())
    }
}
