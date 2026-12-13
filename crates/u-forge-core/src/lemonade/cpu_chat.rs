//! Owned, cache-only native CPU chat. No URL, credentials, management or
//! general-purpose provider escape this serving owner.

use anyhow::Result;

use super::{ChatRequest, ChatRunHandle};
use crate::{
    AppConfig, ChatDevice, ReasoningControl,
    queue::{CancellationToken, InferenceError, InferenceResult},
    routing_activation::{RoutingMode, RoutingStatus},
    routing_policy::ManualRoutingPreference,
};

pub const MODEL: &str = "Gemma-4-E4B-it-GGUF";
pub const CONTEXT: usize = 2048;

pub struct CpuChat {
    #[cfg(target_os = "linux")]
    inner: native::Session,
}

impl CpuChat {
    pub async fn launch(config: &AppConfig, cancellation: CancellationToken) -> Result<Self> {
        let mode = validate(config)?;
        #[cfg(target_os = "linux")]
        {
            // Cancellation of a UI waiter does not abandon qualification or
            // retirement of a child that has already been launched.
            tokio::spawn(native::Session::launch(mode, config.clone(), cancellation))
                .await?
                .map(|inner| Self { inner })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (mode, cancellation);
            anyhow::bail!("Native CPU chat is only qualified on x86-64 Linux")
        }
    }

    pub fn changes(&self) -> Option<tokio::sync::watch::Receiver<RoutingStatus>> {
        #[cfg(target_os = "linux")]
        {
            self.inner.control().map(|control| control.changes())
        }
        #[cfg(not(target_os = "linux"))]
        None
    }

    pub fn request_mode(&self, mode: RoutingMode) {
        #[cfg(target_os = "linux")]
        self.inner.request_mode(mode);
        #[cfg(not(target_os = "linux"))]
        let _ = mode;
    }

    pub fn start_run(
        &self,
        request: ChatRequest,
        cancellation: CancellationToken,
    ) -> InferenceResult<ChatRunHandle> {
        if request.model.as_deref().is_some_and(|model| model != MODEL)
            || request
                .messages
                .iter()
                .any(|message| !matches!(message.role.as_str(), "system" | "user" | "assistant"))
        {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "requested chat model",
            });
        }
        #[cfg(target_os = "linux")]
        {
            self.inner.start_run(request, cancellation)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = cancellation;
            Err(InferenceError::CapabilityUnavailable {
                capability: "native CPU chat",
            })
        }
    }

    pub async fn shutdown(&self) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            self.inner.shutdown().await
        }
        #[cfg(not(target_os = "linux"))]
        Ok(())
    }
}

fn validate(config: &AppConfig) -> Result<RoutingMode> {
    use anyhow::{Context, ensure};
    let mode = config
        .manual_routing_preference
        .context("Native CPU chat requires explicit opt-in")?;
    ensure!(
        config.chat.preferred_device == ChatDevice::Cpu
            && config.chat.cpu.model.as_deref() == Some(MODEL)
            && config.chat.reasoning_control == ReasoningControl::Request,
        "Native CPU routing requires [chat] preferred_device = 'cpu', request reasoning control, and [chat.cpu] model = '{MODEL}'"
    );
    let options = config.models.load_options_for(MODEL);
    ensure!(
        options.ctx_size.is_none_or(|v| v == CONTEXT)
            && options.ubatch_size.is_none_or(|v| v == 128)
            && options.batch_size.is_none()
            && options
                .llamacpp_args
                .as_deref()
                .is_none_or(|v| v == "--threads 4 --parallel 1"),
        "Custom load options conflict with the verified native CPU chat profile"
    );
    Ok(match mode {
        ManualRoutingPreference::Performance => RoutingMode::Performance,
        ManualRoutingPreference::PowerSaver => RoutingMode::PowerSaver,
    })
}

#[cfg(target_os = "linux")]
mod native;
#[cfg(target_os = "linux")]
mod preference;
