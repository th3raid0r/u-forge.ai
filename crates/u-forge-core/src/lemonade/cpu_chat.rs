//! Owned, cache-only native CPU chat. No URL, credentials, management or
//! general-purpose provider escape this serving owner.

use anyhow::Result;

use super::{ChatRequest, ChatRunHandle};
use crate::{
    queue::{CancellationToken, InferenceError, InferenceResult},
    routing_activation::{RoutingControl, RoutingMode},
};

pub const MODEL: &str = "Gemma-4-E4B-it-GGUF";
pub const CONTEXT: usize = 2048;

pub struct CpuChat {
    #[cfg(target_os = "linux")]
    inner: native::Session,
}

impl CpuChat {
    pub async fn launch(mode: RoutingMode, cancellation: CancellationToken) -> Result<Self> {
        #[cfg(target_os = "linux")]
        {
            // Cancellation of a UI waiter does not abandon qualification or
            // retirement of a child that has already been launched.
            return tokio::spawn(native::Session::launch(mode, cancellation))
                .await?
                .map(|inner| Self { inner });
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (mode, cancellation);
            anyhow::bail!("Native CPU chat is only qualified on x86-64 Linux")
        }
    }

    pub fn control(&self) -> Option<RoutingControl> {
        #[cfg(target_os = "linux")]
        return self.inner.control();
        #[cfg(not(target_os = "linux"))]
        None
    }

    pub fn start_run(
        &self,
        request: ChatRequest,
        cancellation: CancellationToken,
    ) -> InferenceResult<ChatRunHandle> {
        if request.model.as_deref().is_some_and(|model| model != MODEL) {
            return Err(InferenceError::CapabilityUnavailable {
                capability: "requested chat model",
            });
        }
        #[cfg(target_os = "linux")]
        return self.inner.start_run(request, cancellation);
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
        return self.inner.shutdown().await;
        #[cfg(not(target_os = "linux"))]
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod native;
