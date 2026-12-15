//! Serialized Lemonade loaded-profile coordination.

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use crate::{
    config::ReasoningControl,
    queue::{CancellationToken, InferenceError},
};

use super::{
    LemonadeConnection, LemonadeHealth, LemonadeHttpClient, LoadedModelEntry, ModelLoadOptions,
    health::DeviceClasses,
    load::{LoadRequest, OrdinaryLoad, build_llamacpp_args},
    serving_admission::{
        ServingAdmission,
        transport::{ServiceSession, WireOutcome},
    },
    unload::unload_chat_acknowledged,
};

#[allow(dead_code)] // Private until all live entrants participate in admission.
#[cfg(target_os = "linux")]
pub(super) mod direct_admission;

/// Three-state reasoning policy used by both direct and agent requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReasoningPolicy {
    #[default]
    Default,
    Enabled,
    Disabled,
}

impl ReasoningPolicy {
    pub fn request_hint(self) -> Option<bool> {
        match self {
            Self::Default => None,
            Self::Enabled => Some(true),
            Self::Disabled => Some(false),
        }
    }
}

/// State resolved together for one LLM request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LemonadeRuntimeProfile {
    pub model_id: String,
    pub checkpoint: Option<String>,
    pub recipe: String,
    pub backend: Option<String>,
    pub device: Option<String>,
    pub reasoning: ReasoningPolicy,
    pub reasoning_control: ReasoningControl,
    pub reasoning_capable: bool,
    pub load_options: ModelLoadOptions,
}

impl LemonadeRuntimeProfile {
    /// Compatibility constructor. New selection code should additionally set
    /// recipe/backend/capability using the builder methods below.
    pub fn new(
        model_id: impl Into<String>,
        reasoning_enabled: bool,
        load_options: ModelLoadOptions,
    ) -> Self {
        Self {
            model_id: model_id.into(),
            checkpoint: None,
            recipe: String::new(),
            backend: None,
            device: None,
            reasoning: if reasoning_enabled {
                ReasoningPolicy::Enabled
            } else {
                ReasoningPolicy::Disabled
            },
            reasoning_control: ReasoningControl::Request,
            reasoning_capable: false,
            load_options,
        }
    }

    pub fn with_backend_profile(
        mut self,
        recipe: impl Into<String>,
        backend: Option<String>,
        device: Option<String>,
    ) -> Self {
        self.recipe = recipe.into();
        self.backend = backend;
        self.device = device;
        self
    }

    pub fn with_checkpoint(mut self, checkpoint: impl Into<String>) -> Self {
        let checkpoint = checkpoint.into();
        self.checkpoint = (!checkpoint.is_empty()).then_some(checkpoint);
        self
    }

    pub fn with_reasoning(
        mut self,
        policy: ReasoningPolicy,
        control: ReasoningControl,
        capable: bool,
    ) -> Self {
        self.reasoning = policy;
        self.reasoning_control = control;
        self.reasoning_capable = capable;
        self
    }

    fn loaded_key_and_options(&self) -> Result<(LoadedProfileKey, ModelLoadOptions)> {
        let mut options = self.load_options.clone();
        options.ctx_size = self.load_options.ctx_size_for_recipe(&self.recipe);
        let reload_reasoning = self.reasoning_control == ReasoningControl::Reload
            && self.reasoning_capable
            && self.recipe == "llamacpp";

        if self.recipe != "llamacpp" && !self.recipe.is_empty() {
            options.llamacpp_backend = None;
            options.llamacpp_device = None;
            options.llamacpp_args = None;
        } else if reload_reasoning {
            let existing = options.llamacpp_args.as_deref().unwrap_or_default();
            if existing.contains("--chat-template-kwargs") {
                return Err(anyhow!(
                    "llamacpp_args contains u-forge-owned flag --chat-template-kwargs"
                ));
            }
            if let Some(enabled) = self.reasoning.request_hint() {
                let managed = format!("--chat-template-kwargs '{{\"enable_thinking\":{enabled}}}'");
                options.llamacpp_args = Some(if existing.is_empty() {
                    managed
                } else {
                    format!("{existing} {managed}")
                });
            }
        }

        // The selected backend is a load option, never a per-request device
        // override. Compare exactly what LoadRequest sends, including the
        // generated (u)batch flags and reload-scoped reasoning arguments.
        let mut backend = self.backend.clone();
        if self.recipe == "llamacpp" {
            backend = backend.or_else(|| options.llamacpp_backend.clone());
            options.llamacpp_backend.clone_from(&backend);
        }
        let mut key = LoadedProfileKey {
            model_id: self.model_id.clone(),
            checkpoint: self.checkpoint.clone(),
            recipe: self.recipe.clone(),
            backend,
            device: self.device.clone(),
            load_options: options.clone(),
            reasoning: reload_reasoning.then_some(self.reasoning),
        };
        if self.recipe == "llamacpp" {
            key.load_options.llamacpp_args = build_llamacpp_args(&options);
        }
        Ok((key, options))
    }
}

/// Only fields that can require backend reload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedProfileKey {
    pub model_id: String,
    pub checkpoint: Option<String>,
    pub recipe: String,
    pub backend: Option<String>,
    pub device: Option<String>,
    pub load_options: ModelLoadOptions,
    pub reasoning: Option<ReasoningPolicy>,
}

/// RAII proof that one loaded-profile conflict domain is reserved.
pub struct LemonadeRuntimeLease {
    pub(super) profile_guard: OwnedMutexGuard<()>,
    pub(super) profile: LemonadeRuntimeProfile,
    pub(super) session: ServiceSession,
    pub reload_performed: bool,
    pub degraded_authority: Option<String>,
}

/// Health reports the public spelling. For a verified registration, keep
/// its qualified release address in the active key, not the /load reply.
struct ActiveProfile {
    key: LoadedProfileKey,
    health_id: String,
    // An acknowledged load owns the release slot even during cancellation
    // drain. Only observed effective state may be published as active.
    verified: bool,
}

impl ActiveProfile {
    fn matches(&self, live: &LemonadeHealth) -> bool {
        health_matches_named(&live.all_models_loaded, &self.health_id, &self.key)
    }
}

impl From<LoadedProfileKey> for ActiveProfile {
    fn from(key: LoadedProfileKey) -> Self {
        Self {
            health_id: key.model_id.clone(),
            verified: true,
            key,
        }
    }
}

/// Coordinates health comparison, reload, request startup, and response life.
pub struct LemonadeRuntime {
    connection: Arc<LemonadeConnection>,
    gate: Arc<AsyncMutex<()>>,
    serving: ServingAdmission,
    active: Mutex<Option<ActiveProfile>>,
    // Only the staged adapter uses this: a trusted load acknowledgement can
    // establish slot ownership before the requested profile is verified.
    #[cfg(target_os = "linux")]
    staged_model: Mutex<Option<String>>,
}

impl LemonadeRuntime {
    pub fn new(base_url: impl AsRef<str>) -> Self {
        let connection = LemonadeConnection::external(base_url.as_ref()).unwrap_or_else(|_| {
            LemonadeConnection::external("http://127.0.0.1:1/v1")
                .expect("static fallback Lemonade URL is valid")
        });
        Self::from_connection(Arc::new(connection))
    }

    pub fn from_connection(connection: Arc<LemonadeConnection>) -> Self {
        let gate = connection.llm_runtime_gate();
        Self {
            serving: connection.serving_admission(),
            connection,
            gate,
            active: Mutex::new(None),
            #[cfg(target_os = "linux")]
            staged_model: Mutex::new(None),
        }
    }

    pub fn connection(&self) -> &Arc<LemonadeConnection> {
        &self.connection
    }

    /// Acquire the runtime through response completion. If live health cannot
    /// establish the requested profile, explicitly reload rather than trusting
    /// the local cache or an `already_loaded` list. Verify the effective
    /// profile again after a mutation, before handing off the grant.
    pub async fn acquire(
        self: &Arc<Self>,
        profile: &LemonadeRuntimeProfile,
    ) -> Result<LemonadeRuntimeLease> {
        self.acquire_inner(profile, &CancellationToken::new()).await
    }

    async fn acquire_inner(
        self: &Arc<Self>,
        profile: &LemonadeRuntimeProfile,
        cancellation: &CancellationToken,
    ) -> Result<LemonadeRuntimeLease> {
        // Never queue for profile ownership holding a fabric needed by the
        // current run. Carry the one grant into the provider, not a reacquire.
        let guard = self.gate.clone().lock_owned().await;
        let mut serving = self.serving.clone();
        if self.connection.placement.is_some()
            && self
                .active
                .lock()
                .expect("runtime state mutex poisoned")
                .as_ref()
                .is_none_or(|old| {
                    old.health_id == profile.model_id || old.key.model_id == profile.model_id
                })
        {
            let client = LemonadeHttpClient::from_connection(self.connection.clone());
            let (key, _) = profile.loaded_key_and_options()?;
            let claim = super::topology::FabricClaim::resident(
                &client,
                &key,
                super::Capability::TextGeneration,
            )
            .await;
            serving = serving.with_claim(claim);
        }
        let session = ServiceSession::generation(&serving, cancellation).await?;
        let (reload_performed, degraded_authority) =
            self.ensure_profile(profile, &session, cancellation).await?;
        Ok(LemonadeRuntimeLease {
            profile_guard: guard,
            profile: profile.clone(),
            session,
            reload_performed,
            degraded_authority,
        })
    }

    pub(super) async fn ensure_profile(
        self: &Arc<Self>,
        profile: &LemonadeRuntimeProfile,
        session: &ServiceSession,
        cancellation: &CancellationToken,
    ) -> Result<(bool, Option<String>)> {
        let (mut key, load_options) = profile.loaded_key_and_options()?;
        let client = LemonadeHttpClient::from_connection(self.connection.clone());
        if let Some(binding) = &session.binding {
            // Never issue load/unload under a warm-only partial reservation,
            // including Rig resume after an awaited tool.
            anyhow::ensure!(
                binding.profile() == &key,
                "acquired Lemonade profile changed"
            );
            session.verify_binding(&client, cancellation).await?;
            let mut active = ActiveProfile::from(key);
            active.health_id = binding.public_name().into();
            active.key.model_id = binding.registration().into();
            *self.active.lock().expect("runtime state mutex poisoned") = Some(active);
            return Ok((false, None));
        }
        let target =
            super::chat::check_chat(&client, &key.model_id, Some(profile), cancellation).await?;
        let live = LemonadeHealth::fetch_with_client(&client).await;
        let mut reply_name = None;
        let mut release = None;
        if key.checkpoint.is_some()
            && !key.recipe.is_empty()
            && !live
                .as_ref()
                .is_ok_and(|health| health.is_model_loaded(&key.model_id))
        {
            let model = target.names;
            reply_name = Some(model.wire);
            release = Some(model.release);
            key.model_id = model.public;
        }
        let (live_matches, degraded_authority) = match live {
            Ok(health) => {
                // Another client may already have evicted the slot.
                // Missing health, unlike observed absence, cannot retire it.
                let mut active = self.active.lock().expect("runtime state mutex poisoned");
                if active
                    .as_ref()
                    .is_some_and(|old| !health.is_model_loaded(&old.health_id))
                {
                    *active = None;
                }
                if let Some(old) = active.as_mut() {
                    old.verified &= old.matches(&health);
                }
                let matches = health_matches(&health.all_models_loaded, &key);
                // Selecting an already resident public row directly skips
                // discovery. Keep its verified release name across reuse or
                // an options-only reload, never across a changed profile.
                if release.is_none()
                    && let Some(old) = active.as_ref()
                    && old.health_id == key.model_id
                    && old.key.model_id != key.model_id
                    && old.key.checkpoint == key.checkpoint
                    && old.key.recipe == key.recipe
                {
                    reply_name = Some(key.model_id.clone());
                    release = Some(old.key.model_id.clone());
                }
                (matches, None)
            }
            Err(error) => (
                false,
                Some(format!(
                    "health unavailable; profile was explicitly loaded: {error:#}"
                )),
            ),
        };

        let mut slot = ActiveProfile::from(key);
        if let Some(release) = release {
            slot.key.model_id = release;
        }

        // A runtime represents one feature's model slot. Release the model
        // previously owned by that slot before activating a different model so
        // Lemonade never has to evict an unrelated capability merely to make
        // room for the replacement. Profile-only changes for the same model
        // continue through the ordinary reload path below.
        let previous_model = self
            .active
            .lock()
            .expect("runtime state mutex poisoned")
            .as_ref()
            .filter(|active| active.health_id != slot.health_id)
            .map(|active| active.key.model_id.clone());
        let released = previous_model.is_some();
        if let Some(previous_model) = previous_model {
            let unload_client = client.clone();
            let model = previous_model.clone();
            let runtime = self.clone();
            session
                .request(cancellation, &client, move |_| async move {
                    unload_chat_acknowledged(&unload_client, &model).await?;
                    // A cancelled caller no longer publishes or dispatches,
                    // but an acknowledged unload still retired our slot.
                    *runtime.active.lock().expect("runtime state mutex poisoned") = None;
                    Ok(())
                })
                .await
                .with_context(|| {
                    format!(
                        "failed to release previous Lemonade model {previous_model} before activating {}",
                        profile.model_id
                    )
                })?;
        }

        slot.verified = live_matches && !released;
        if live_matches {
            *self.active.lock().expect("runtime state mutex poisoned") = Some(slot);
        } else {
            let load_client = client.clone();
            let model = profile.model_id.clone();
            let recipe = profile.recipe.clone();
            let runtime = self.clone();
            session
                .exchange(cancellation, &client, move |_| async move {
                    let body = LoadRequest::for_recipe(&model, &recipe, &load_options);
                    match body
                        .post_ordinary(&load_client, &slot.key, reply_name.as_deref())
                        .await
                    {
                        Ok(OrdinaryLoad::Acknowledged) => {
                            // Acknowledgement during drain still owns the slot.
                            *runtime.active.lock().expect("runtime state mutex poisoned") =
                                Some(slot);
                            WireOutcome::TrustedCompletion(Ok(()))
                        }
                        Ok(OrdinaryLoad::Refused(reason)) => {
                            WireOutcome::TrustedCompletion(Err(InferenceError::provider(reason)))
                        }
                        Err(error) => WireOutcome::Uncertain(InferenceError::provider(error)),
                    }
                })
                .await
                .with_context(|| {
                    format!("failed to activate Lemonade profile {}", profile.model_id)
                })?;
        }
        if !live_matches || released {
            // The pinned /load ack identifies the model, not the effective
            // backend or options. This read is not another physical attempt.
            // A mismatch fails this caller, never loops or fences a settled POST.
            let health = tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(cancellation.error().into()),
                result = LemonadeHealth::fetch_with_client(&client) => result
                    .context("failed to verify the activated Lemonade profile")?,
            };
            cancellation.check_cancelled()?;
            let mut active = self.active.lock().expect("runtime state mutex poisoned");
            let slot = active
                .as_mut()
                .context("Lemonade slot was released during activation")?;
            anyhow::ensure!(
                slot.matches(&health),
                "Lemonade did not activate the requested profile for {}",
                profile.model_id
            );
            slot.verified = true;
        }
        Ok((!live_matches, degraded_authority))
    }

    /// Acquire or activate a profile while allowing the owning operation to
    /// interrupt gate wait, health discovery, and the model load request.
    pub async fn acquire_with_cancellation(
        self: &Arc<Self>,
        profile: &LemonadeRuntimeProfile,
        cancellation: &crate::queue::CancellationToken,
    ) -> crate::queue::InferenceResult<LemonadeRuntimeLease> {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(cancellation.error()),
            result = self.acquire_inner(profile, cancellation) => result.map_err(|error| {
                if let Some(cause) = error.downcast_ref::<crate::queue::InferenceError>()
                    && !matches!(cause, crate::queue::InferenceError::ProviderFailed { .. })
                {
                    return cause.clone();
                }
                crate::queue::InferenceError::classify_timeout(
                    error,
                    crate::queue::TimeoutClass::ModelActivation,
                )
            }),
        }
    }

    /// Compatibility activation. Prefer `acquire` and retain its lease through
    /// the complete request/stream.
    pub async fn activate(self: &Arc<Self>, profile: &LemonadeRuntimeProfile) -> Result<bool> {
        let lease = self.acquire(profile).await?;
        Ok(lease.reload_performed)
    }

    pub fn active_profile(&self) -> Option<LoadedProfileKey> {
        self.active
            .lock()
            .expect("runtime state mutex poisoned")
            .as_ref()
            .filter(|slot| slot.verified)
            .map(|slot| slot.key.clone())
    }
}

pub(super) fn health_matches(models: &[LoadedModelEntry], key: &LoadedProfileKey) -> bool {
    health_matches_named(models, &key.model_id, key)
}

fn health_matches_named(models: &[LoadedModelEntry], name: &str, key: &LoadedProfileKey) -> bool {
    let mut named = models.iter().filter(|loaded| loaded.model_name == name);
    let Some(loaded) = named.next() else {
        return false;
    };
    named.next().is_none()
        && loaded.is_serving()
        && key
            .checkpoint
            .as_deref()
            .is_none_or(|checkpoint| loaded.checkpoint == checkpoint)
        && (key.recipe.is_empty() || loaded.recipe == key.recipe)
        && key.device.as_deref().is_none_or(|device| {
            DeviceClasses::parse(device)
                .is_some_and(|required| loaded.device_classes() == Some(required))
        })
        && option_matches(
            key.load_options.ctx_size,
            &loaded.recipe_options,
            &["ctx_size", "context_size", "n_ctx"],
        )
        && option_matches(
            key.backend.as_deref(),
            &loaded.recipe_options,
            &["llamacpp_backend", "backend"],
        )
        && option_matches(
            key.load_options.llamacpp_device.as_deref(),
            &loaded.recipe_options,
            &["llamacpp_device"],
        )
        && llamacpp_args_match(key, &loaded.recipe_options)
}

fn llamacpp_args_match(key: &LoadedProfileKey, options: &serde_json::Value) -> bool {
    let Some(expected) = key.load_options.llamacpp_args.as_deref() else {
        return true;
    };
    let Some(actual) = options["llamacpp_args"].as_str() else {
        return false;
    };

    // The pin appends one slot unless --parallel (alias -np) overrides it.
    // Keep the entire requested string intact, including quoted template JSON:
    // no subset matching, reordering, or stripping overrides from live args.
    let explicit_parallel = expected.split_ascii_whitespace().any(|arg| {
        let flag = arg
            .split('=')
            .next()
            .unwrap_or_default()
            .trim_matches(['\'', '"']);
        matches!(flag, "--parallel" | "-np")
    });
    if key.recipe != "llamacpp" || explicit_parallel {
        return actual == expected;
    }
    let with_default = if expected.is_empty() {
        actual == "--parallel 1"
    } else {
        actual.strip_suffix(" --parallel 1") == Some(expected)
    };
    match options.get("merge_args") {
        Some(serde_json::Value::Bool(true)) => with_default,
        Some(serde_json::Value::Bool(false)) => actual == expected,
        None => actual == expected || with_default, // legacy rows omit merge_args
        Some(_) => false,
    }
}

// A legacy spelling can supply missing evidence, never override or hide
// contrary evidence. JSON equality keeps numeric and string options distinct.
fn option_matches<T>(expected: Option<T>, object: &serde_json::Value, names: &[&str]) -> bool
where
    serde_json::Value: PartialEq<T>,
{
    let Some(expected) = expected else {
        return true;
    };
    let mut values = names.iter().filter_map(|name| object.get(name)).peekable();
    values.peek().is_some() && values.all(|actual| *actual == expected)
}

#[cfg(test)]
mod profile_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn request_reasoning_is_not_loaded_identity() {
        let normal = LemonadeRuntimeProfile::new("model", false, ModelLoadOptions::default());
        let reasoning = LemonadeRuntimeProfile::new("model", true, ModelLoadOptions::default());
        assert_eq!(
            normal.loaded_key_and_options().unwrap().0,
            reasoning.loaded_key_and_options().unwrap().0
        );
    }

    #[test]
    fn reload_reasoning_is_managed_loaded_identity() {
        let profile = LemonadeRuntimeProfile::new("model", true, ModelLoadOptions::default())
            .with_backend_profile("llamacpp", Some("rocm".into()), Some("gpu".into()))
            .with_reasoning(ReasoningPolicy::Enabled, ReasoningControl::Reload, true);
        let (key, options) = profile.loaded_key_and_options().unwrap();
        assert_eq!(key.reasoning, Some(ReasoningPolicy::Enabled));
        assert!(options.llamacpp_args.unwrap().contains("enable_thinking"));
    }

    #[test]
    fn rejects_user_owned_template_flag_and_drops_llama_args_for_flm() {
        let conflict = LemonadeRuntimeProfile::new(
            "model",
            true,
            ModelLoadOptions {
                llamacpp_args: Some("--chat-template-kwargs x".into()),
                ..Default::default()
            },
        )
        .with_backend_profile("llamacpp", None, None)
        .with_reasoning(ReasoningPolicy::Enabled, ReasoningControl::Reload, true);
        assert!(conflict.loaded_key_and_options().is_err());

        let flm = LemonadeRuntimeProfile::new(
            "model-FLM",
            true,
            ModelLoadOptions {
                llamacpp_backend: Some("rocm".into()),
                llamacpp_args: Some("--foo".into()),
                ..Default::default()
            },
        )
        .with_backend_profile("flm", None, Some("npu".into()));
        let (_, options) = flm.loaded_key_and_options().unwrap();
        assert!(options.llamacpp_backend.is_none());
        assert!(options.llamacpp_args.is_none());
    }

    #[tokio::test]
    async fn live_profile_drives_reload_external_detection_and_serialization() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let loaded = Arc::new(tokio::sync::Mutex::new(None::<serde_json::Value>));
        let reloads = Arc::new(AtomicUsize::new(0));
        let lifecycle = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
        let server_loaded = loaded.clone();
        let server_reloads = reloads.clone();
        let server_lifecycle = lifecycle.clone();
        let server = tokio::spawn(async move {
            loop {
                use crate::lemonade::model_fixture;
                let mut socket = model_fixture::accept(&listener, |path| {
                    model_fixture::direct(path, "llamacpp", "chat")
                })
                .await;
                let loaded = server_loaded.clone();
                let reloads = server_reloads.clone();
                let lifecycle = server_lifecycle.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buffer = [0_u8; 2048];
                    let header_end;
                    loop {
                        let read = socket.read(&mut buffer).await.unwrap();
                        if read == 0 {
                            return;
                        }
                        request.extend_from_slice(&buffer[..read]);
                        if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = end + 4;
                            break;
                        }
                    }
                    let headers = String::from_utf8_lossy(&request[..header_end]).into_owned();
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(str::trim)
                                .and_then(|v| v.parse::<usize>().ok())
                        })
                        .unwrap_or(0);
                    while request.len() < header_end + content_length {
                        let read = socket.read(&mut buffer).await.unwrap();
                        if read == 0 {
                            break;
                        }
                        request.extend_from_slice(&buffer[..read]);
                    }
                    let path = headers.split_whitespace().nth(1).unwrap().to_string();
                    let body = if path == "/v1/health" {
                        let live = loaded.lock().await.clone();
                        serde_json::json!({ "status": "ok", "all_models_loaded": live.into_iter().collect::<Vec<_>>() })
                    } else if path == "/v1/load" {
                        let request_body: serde_json::Value =
                            serde_json::from_slice(&request[header_end..]).unwrap();
                        let model_name = request_body["model_name"].as_str().unwrap();
                        let backend = request_body["llamacpp_backend"].as_str().unwrap();
                        assert_eq!(request_body["llamacpp_args"], "--ubatch-size 4096");
                        lifecycle
                            .lock()
                            .await
                            .push(format!("load:{model_name}:{backend}"));
                        reloads.fetch_add(1, Ordering::SeqCst);
                        *loaded.lock().await = Some(serde_json::json!({
                            "model_name": request_body["model_name"],
                            "recipe": "llamacpp",
                            "device": if backend == "cpu" { "cpu" } else { "gpu" },
                            "recipe_options": {
                                "ctx_size": request_body["ctx_size"],
                                "llamacpp_backend": request_body["llamacpp_backend"],
                                "merge_args": true,
                                "llamacpp_args": "--ubatch-size 4096 --parallel 1",
                            }
                        }));
                        serde_json::json!({"status":"success","model_name":model_name})
                    } else if path == "/v1/unload" {
                        let request_body: serde_json::Value =
                            serde_json::from_slice(&request[header_end..]).unwrap();
                        let model_name = request_body["model_name"].as_str().unwrap();
                        lifecycle.lock().await.push(format!("unload:{model_name}"));
                        *loaded.lock().await = None;
                        serde_json::json!({"status":"success","model_name":model_name})
                    } else {
                        panic!("unexpected {path}")
                    };
                    let body = body.to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                });
            }
        });

        let connection = Arc::new(
            LemonadeConnection::with_credentials(
                &format!("http://{address}"),
                super::super::LemonadeOwnership::External,
                None,
                None,
                super::super::LemonadeTimeouts::default(),
            )
            .unwrap(),
        );
        let runtime = Arc::new(LemonadeRuntime::from_connection(connection));
        let profile = LemonadeRuntimeProfile::new(
            "model",
            true,
            ModelLoadOptions {
                ctx_size: Some(4096),
                llamacpp_backend: Some("rocm".into()),
                ..Default::default()
            },
        )
        .with_backend_profile("llamacpp", Some("rocm".into()), Some("gpu".into()));

        let first = runtime.acquire(&profile).await.unwrap();
        assert!(first.reload_performed);
        drop(first);
        let unchanged = runtime.acquire(&profile).await.unwrap();
        assert!(!unchanged.reload_performed);

        // A device switch waits for the old response. The server replaces
        // the same GGUF on one /load; there is no explicit /unload here.
        let cpu = profile.clone().with_backend_profile(
            "llamacpp",
            Some("cpu".into()),
            Some("cpu".into()),
        );
        let switch = runtime.acquire(&cpu);
        tokio::pin!(switch);
        assert!(
            tokio::time::timeout(Duration::from_millis(30), &mut switch)
                .await
                .is_err()
        );
        assert_eq!(reloads.load(Ordering::SeqCst), 1);
        drop(unchanged);
        assert!(switch.await.unwrap().reload_performed);
        assert!(!runtime.acquire(&cpu).await.unwrap().reload_performed);
        assert!(runtime.acquire(&profile).await.unwrap().reload_performed);
        assert!(!runtime.acquire(&profile).await.unwrap().reload_performed);
        assert_eq!(
            lifecycle.lock().await.as_slice(),
            ["load:model:rocm", "load:model:cpu", "load:model:rocm"]
        );

        let replacement_profile = LemonadeRuntimeProfile::new(
            "replacement-model",
            true,
            ModelLoadOptions {
                ctx_size: Some(4096),
                llamacpp_backend: Some("rocm".into()),
                ..Default::default()
            },
        )
        .with_backend_profile("llamacpp", Some("rocm".into()), Some("gpu".into()));
        let replacement = runtime.acquire(&replacement_profile).await.unwrap();
        assert!(replacement.reload_performed);
        drop(replacement);
        assert_eq!(
            lifecycle.lock().await.as_slice(),
            [
                "load:model:rocm",
                "load:model:cpu",
                "load:model:rocm",
                "unload:model",
                "load:replacement-model:rocm",
            ]
        );

        *loaded.lock().await = Some(serde_json::json!({
            "model_name": "changed-by-other-client", "recipe": "llamacpp", "device": "gpu"
        }));
        let external_change = runtime.acquire(&replacement_profile).await.unwrap();
        assert!(external_change.reload_performed);
        drop(external_change);
        assert_eq!(reloads.load(Ordering::SeqCst), 5);
        assert_eq!(
            lifecycle.lock().await.as_slice(),
            [
                "load:model:rocm",
                "load:model:cpu",
                "load:model:rocm",
                "unload:model",
                "load:replacement-model:rocm",
                "load:replacement-model:rocm",
            ]
        );
        server.abort();
    }

    #[tokio::test]
    async fn cancellation_during_model_load_releases_runtime_gate() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let load_started = Arc::new(tokio::sync::Semaphore::new(0));
        let server_started = load_started.clone();
        let server = tokio::spawn(async move {
            loop {
                use crate::lemonade::model_fixture;
                let mut socket = model_fixture::accept(&listener, |path| {
                    model_fixture::direct(path, "llamacpp", "chat")
                })
                .await;
                let load_started = server_started.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buffer = [0_u8; 1024];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        let read = socket.read(&mut buffer).await.unwrap();
                        if read == 0 {
                            return;
                        }
                        request.extend_from_slice(&buffer[..read]);
                    }
                    let headers = String::from_utf8_lossy(&request);
                    let path = headers.split_whitespace().nth(1).unwrap_or_default();
                    if path == "/v1/health" {
                        let body = r#"{"status":"ok","all_models_loaded":[]}"#;
                        let response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        socket.write_all(response.as_bytes()).await.unwrap();
                    } else if path == "/v1/load" {
                        load_started.add_permits(1);
                        // Keep the load request active until cancellation drops
                        // the HTTP future and closes the client connection.
                        let _ = socket.read(&mut buffer).await;
                    }
                });
            }
        });
        let connection =
            Arc::new(LemonadeConnection::external(&format!("http://{address}/v1")).unwrap());
        // This mock never acknowledges /load. Isolate its intentional fence.
        let mut runtime = LemonadeRuntime::from_connection(connection);
        runtime.serving = ServingAdmission::fixture(&runtime.connection, Default::default());
        let runtime = Arc::new(runtime);
        let profile = LemonadeRuntimeProfile::new("model", false, ModelLoadOptions::default())
            .with_backend_profile("llamacpp", Some("cpu".into()), Some("cpu".into()));
        let cancellation = crate::queue::CancellationToken::new();
        let acquire = tokio::spawn({
            let runtime = runtime.clone();
            let profile = profile.clone();
            let cancellation = cancellation.clone();
            async move {
                runtime
                    .acquire_with_cancellation(&profile, &cancellation)
                    .await
            }
        });
        load_started.acquire().await.unwrap().forget();
        cancellation.cancel();
        let result = tokio::time::timeout(Duration::from_secs(1), acquire)
            .await
            .expect("model load did not react to cancellation")
            .unwrap();
        assert!(matches!(
            result,
            Err(crate::queue::InferenceError::Cancelled)
        ));
        assert!(
            runtime.gate.try_lock().is_ok(),
            "runtime gate remained held"
        );
        server.abort();
    }
}
