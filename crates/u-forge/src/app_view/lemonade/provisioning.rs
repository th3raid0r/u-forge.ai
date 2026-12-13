//! One user-requested management operation. The lock covers discovery through
//! terminal progress and rediscovery, including retries from the downloads UI.

use super::*;
use crate::setup_panel::SetupChatTarget;
use anyhow::{Result, anyhow, bail, ensure};
use u_forge_core::lemonade::{
    BackendState, DownloadAction, SetupBackendChoice, SetupComponent, SetupComponentState,
};

pub(super) struct SetupSession {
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
    ) -> Result<Self> {
        let guard = lock.lock_owned().await;
        let manager = LemonadeManagement::new(connection.clone());
        manager.authorize_mutation(confirmed).await?;
        let catalog = Self::discover(&connection).await?;
        Ok(Self {
            _guard: guard,
            connection,
            manager,
            catalog,
            events,
            confirmed,
        })
    }

    async fn discover(connection: &Arc<LemonadeConnection>) -> Result<LemonadeServerCatalog> {
        let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone()).await?;
        if let Some(reason) = &catalog.diagnostics.system_info {
            bail!("Cannot verify backend prerequisites: {reason}");
        }
        Ok(catalog)
    }

    // Jobs outlive their SSE subscriptions. Never start a second job just
    // because the local observer stopped. Only an explicit Retry may remove
    // a matching, stopped job; Remove against a running job would cancel it.
    async fn prepare_job(&self, id: &str, retry: bool) -> Result<()> {
        let jobs = self.manager.downloads().await?;
        let entries = jobs
            .as_array()
            .or_else(|| jobs["downloads"].as_array())
            .or_else(|| jobs["jobs"].as_array())
            .ok_or_else(|| {
                anyhow!("Unrecognized Lemonade downloads response; recheck before starting {id}")
            })?;
        let job = entries.iter().find(|job| {
            job["id"]
                .as_str()
                .or(job["job_id"].as_str())
                .or(job["download_id"].as_str())
                == Some(id)
        });
        let Some(job) = job else {
            ensure!(
                !retry,
                "Job {id} no longer exists; recheck before starting a new job"
            );
            return Ok(());
        };
        ensure!(
            retry,
            "Job {id} already exists; recheck its status or retry it from Downloads"
        );
        ensure!(
            job["running"].as_bool() == Some(false)
                && matches!(
                    job["status"].as_str(),
                    Some("error" | "failed" | "paused" | "cancelled")
                ),
            "Job {id} is not stopped and retryable; recheck Downloads"
        );
        let removed = self
            .manager
            .control_download(id, DownloadAction::Remove, self.confirmed)
            .await?;
        ensure!(
            removed["status"] == "ok" && removed["missing"] != true,
            "Job {id} changed during retry; recheck Downloads"
        );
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
        self.prepare_job(&format!("backend:{recipe}:{}", choice.backend), retry)
            .await?;
        let stream = self
            .manager
            .install_backend_stream(recipe, &choice.backend, self.confirmed)
            .await?;
        forward_management_events(stream, &self.events).await?;
        self.catalog = Self::discover(&self.connection).await?;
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
        self.prepare_job(&format!("model:{model}"), retry).await?;
        self.start_pull(model, checkpoint, recipe, embedding).await
    }

    async fn start_pull(
        &mut self,
        model: &str,
        checkpoint: Option<&str>,
        recipe: Option<&str>,
        embedding: Option<bool>,
    ) -> Result<()> {
        let stream = self
            .manager
            .pull_stream(model, checkpoint, recipe, embedding, self.confirmed)
            .await?;
        forward_management_events(stream, &self.events).await?;
        self.catalog = Self::discover(&self.connection).await?;
        Ok(())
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
            match recipe.as_str() {
                "gufo" => vec!["rocm".into()],
                "loom" => vec!["hrx".into()],
                "llamacpp" => match device {
                    u_forge_core::ChatDevice::Cpu => vec!["cpu".into()],
                    u_forge_core::ChatDevice::Gpu | u_forge_core::ChatDevice::Auto => {
                        let mut p = config.models.gpu_backend_preference(&self.catalog);
                        p.push("cpu".into());
                        p
                    }
                    _ => Vec::new(),
                },
                _ => Vec::new(),
            }
        };
        self.choose_backend(recipe, &preference)
    }

    pub(super) async fn prepare_chat(
        &mut self,
        target: &SetupChatTarget,
        device: &u_forge_core::ChatDevice,
        config: &AppConfig,
    ) -> Result<bool> {
        let id = &target.id;
        let choice = self.chat_backend(target, device, config)?;
        self.install_choice(choice, false).await?;
        target.validate(&self.catalog)?;
        match chat_component_state(&self.catalog, id) {
            SetupComponentState::Ready => Ok(false),
            SetupComponentState::NeedsDownload => {
                // Built-ins are pulled by name, not re-registered. Recheck
                // after waiting for jobs and before sending that name.
                self.prepare_job(&format!("model:{id}"), false).await?;
                self.catalog = Self::discover(&self.connection).await?;
                let backend = self.chat_backend(target, device, config)?;
                ensure!(!backend.needs_install(), "Backend changed. Recheck Setup.");
                if chat_component_state(&self.catalog, id) == SetupComponentState::Ready {
                    return Ok(false);
                }
                self.start_pull(id, None, None, None).await?;
                target.validate(&self.catalog)?;
                ensure!(
                    chat_component_state(&self.catalog, id) == SetupComponentState::Ready,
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
