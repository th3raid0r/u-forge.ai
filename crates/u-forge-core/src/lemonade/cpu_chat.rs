//! Owned, cache-only native CPU chat. No URL, credentials, management or
//! general-purpose provider escape this serving owner.

use std::sync::Arc;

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

/// Ordinary unavailability is safe to ignore on quit; an unconfirmed private
/// tree is not. Keep the distinction even for shared startup waiters.
#[derive(Clone, Debug, thiserror::Error)]
pub enum CpuChatLaunchError {
    #[error("{0:#}")]
    Unavailable(#[source] Arc<dyn std::error::Error + Send + Sync>),
    #[error("Could not confirm retirement of failed native CPU startup: {0:#}")]
    RetirementUnconfirmed(#[source] Arc<dyn std::error::Error + Send + Sync>),
}

impl CpuChatLaunchError {
    pub fn retirement_unconfirmed(error: anyhow::Error) -> Self {
        Self::RetirementUnconfirmed(error.into_boxed_dyn_error().into())
    }

    fn from_startup(error: anyhow::Error) -> Self {
        match error.downcast::<Self>() {
            Ok(typed) => typed,
            Err(error) => Self::Unavailable(error.into_boxed_dyn_error().into()),
        }
    }
}

pub struct CpuChat {
    #[cfg(target_os = "linux")]
    inner: native::Session,
}

impl CpuChat {
    pub async fn launch(
        config: &AppConfig,
        cancellation: CancellationToken,
    ) -> std::result::Result<Self, CpuChatLaunchError> {
        let mode = validate(config).map_err(CpuChatLaunchError::from_startup)?;
        #[cfg(target_os = "linux")]
        {
            // Cancellation of a UI waiter does not abandon qualification or
            // retirement of a child that has already been launched.
            tokio::spawn(native::Session::launch(mode, config.clone(), cancellation))
                .await
                .map_err(|error| CpuChatLaunchError::retirement_unconfirmed(error.into()))?
                .map(|inner| Self { inner })
                .map_err(CpuChatLaunchError::from_startup)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (mode, cancellation);
            Err(CpuChatLaunchError::from_startup(anyhow::anyhow!(
                "Native CPU chat is only qualified on x86-64 Linux"
            )))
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
pub(super) mod preference;
