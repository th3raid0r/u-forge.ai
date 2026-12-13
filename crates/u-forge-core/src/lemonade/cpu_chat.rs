//! Owned, cache-only native CPU serving. No URL, credentials or management
//! escape this owner. The optional queue is an admitted standard-only lane.

use anyhow::Result;

use super::{ChatRequest, ChatRunHandle};
use crate::{
    AppConfig, ChatDevice, KnowledgeGraph, ReasoningControl,
    queue::{CancellationToken, InferenceError, InferenceQueue, InferenceResult},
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
        Self::launch_inner(config, None, cancellation).await
    }

    /// Qualify the optional standard lane against this desktop's actual graph.
    pub async fn launch_for_graph(
        config: &AppConfig,
        graph: std::sync::Arc<KnowledgeGraph>,
        cancellation: CancellationToken,
    ) -> Result<Self> {
        Self::launch_inner(config, Some(graph), cancellation).await
    }

    async fn launch_inner(
        config: &AppConfig,
        graph: Option<std::sync::Arc<KnowledgeGraph>>,
        cancellation: CancellationToken,
    ) -> Result<Self> {
        let mode = validate(config)?;
        #[cfg(target_os = "linux")]
        {
            // Cancellation of a UI waiter does not abandon qualification or
            // retirement of a child that has already been launched.
            tokio::spawn(native::Session::launch(
                mode,
                config.clone(),
                graph,
                cancellation,
            ))
            .await?
            .map(|inner| Self { inner })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (mode, graph, cancellation);
            anyhow::bail!("Native CPU chat is only qualified on x86-64 Linux")
        }
    }

    /// Only the private session's admitted standard lane (not a generic runtime).
    pub fn standard_embeddings(&self) -> Result<Option<InferenceQueue>, &str> {
        #[cfg(target_os = "linux")]
        {
            self.inner
                .standard
                .as_ref()
                .cloned()
                .map_err(String::as_str)
        }
        #[cfg(not(target_os = "linux"))]
        Ok(None)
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
#[cfg(target_os = "linux")]
mod standard;
