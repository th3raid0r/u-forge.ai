//! One private Vulkan launch and its exact retirement, independent of the
//! executor that requested the launch or waits for a reply.

use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::{
    runtime,
    sync::{oneshot, watch},
};
use tokio_util::sync::CancellationToken as Stop;

use crate::queue::{CancellationToken, InferenceError, InferenceResult};

type Retirement = Result<(), Arc<anyhow::Error>>;

pub(super) struct Supervisor {
    pub(super) executor: runtime::Handle,
    pub(super) stopping: Stop,
    retired: watch::Receiver<Option<Retirement>>,
    #[cfg(test)]
    pub(super) retirement_polled: Arc<tokio::sync::Notify>,
}

impl Supervisor {
    pub(super) async fn launch<S: Clone + Send + 'static>(
        cancellation: &CancellationToken,
        launch: impl AsyncFnOnce(&CancellationToken) -> Result<S> + Send + 'static,
        retire: impl AsyncFnOnce(S) -> Result<()> + Send + 'static,
    ) -> Result<(Self, S)> {
        cancellation.check_cancelled()?;
        let caller = cancellation.clone();
        let (mut publish, launched) = oneshot::channel();
        std::thread::Builder::new()
            .name("owned-vulkan-chat".into())
            .spawn(move || {
                // Retirement cannot interleave between the wire task dropping
                // its profile guard and settling the attempt in the same poll.
                let runtime = match runtime::Builder::new_current_thread().enable_all().build() {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = publish.send(Err(error.into()));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let launched = {
                        let startup = CancellationToken::new();
                        let mut pending = std::pin::pin!(launch(&startup));
                        tokio::select! {
                            biased;
                            _ = async {
                                tokio::select! {
                                    _ = publish.closed() => (),
                                    _ = caller.cancelled() => (),
                                }
                            } => {
                                // The startup future may already own a child.
                                // Cancel readiness, not the task responsible for it.
                                startup.cancel();
                                pending.await
                            }
                            result = &mut pending => result,
                        }
                    };
                    let session = match launched {
                        Ok(session) => session,
                        Err(error) => {
                            let error = if caller.is_cancelled()
                                && matches!(
                                    error.downcast_ref::<InferenceError>(),
                                    Some(InferenceError::Cancelled)
                                ) {
                                caller.error().into()
                            } else {
                                error
                            };
                            if let Err(Err(error)) = publish.send(Err(error))
                                && !error.is::<InferenceError>()
                            {
                                tracing::error!(%error, "Abandoned native Vulkan launch failed");
                            }
                            return;
                        }
                    };

                    let stopping = Stop::new();
                    let (report, retired) = watch::channel(None);
                    #[cfg(test)]
                    let retirement_polled = Arc::new(tokio::sync::Notify::new());
                    // If the receiver disappeared, dropping this unpublished owner
                    // requests the same retirement as dropping a delivered owner.
                    let _ = publish.send(Ok((
                        Self {
                            executor: runtime::Handle::current(),
                            stopping: stopping.clone(),
                            retired,
                            #[cfg(test)]
                            retirement_polled: retirement_polled.clone(),
                        },
                        session.clone(),
                    )));
                    stopping.cancelled().await;
                    let retire = retire(session);
                    #[cfg(test)]
                    let retire = async {
                        let mut retire = std::pin::pin!(retire);
                        let polled = futures::poll!(&mut retire);
                        retirement_polled.notify_one();
                        match polled {
                            std::task::Poll::Ready(result) => result,
                            std::task::Poll::Pending => retire.await,
                        }
                    };
                    let result = retire.await.map_err(Arc::new);
                    if let Err(error) = &result {
                        tracing::error!(%error, "Unconfirmed native Vulkan retirement");
                    }
                    // Only exact retirement can report success; closing ingress
                    // neither proves quiescence nor clears an attempt receipt.
                    report.send_replace(Some(result));
                });
            })?;
        let (owner, session) = launched
            .await
            .context("Vulkan supervisor stopped during launch")??;
        if cancellation.is_cancelled() {
            owner.retire().await?;
            cancellation.check_cancelled()?;
        }
        Ok((owner, session))
    }

    pub(super) async fn retire(&self) -> Result<()> {
        self.stopping.cancel();
        let mut retired = self.retired.clone();
        retired
            .wait_for(Option::is_some)
            .await
            .context("Vulkan supervisor stopped without retirement evidence")?
            .clone()
            .expect("retirement result")
            .map_err(anyhow::Error::msg)
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stopping.cancel();
    }
}

pub(super) fn check_open(stopping: &Stop) -> InferenceResult<()> {
    if stopping.is_cancelled() {
        return Err(InferenceError::FabricUncertain);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use anyhow::bail;
    use tokio::time::timeout;

    use super::*;

    const WAIT: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn launch_waiter_loss_cancels_readiness_without_abandoning_owned_startup() {
        let (started, starting) = oneshot::channel();
        let (retired, done) = oneshot::channel();
        let waiting = tokio::spawn(async {
            Supervisor::launch(
                &CancellationToken::new(),
                async |token| {
                    started.send(()).unwrap();
                    token.cancelled().await;
                    // Model readiness winning a race with caller loss. No one
                    // received the owner, but the supervisor must retire it.
                    Ok(42)
                },
                async |session| {
                    retired.send(session).unwrap();
                    Ok(())
                },
            )
            .await
        });
        timeout(WAIT, starting).await.unwrap().unwrap();
        waiting.abort();
        assert!(matches!(waiting.await, Err(error) if error.is_cancelled()));
        assert_eq!(timeout(WAIT, done).await.unwrap().unwrap(), 42);
    }

    #[tokio::test]
    async fn stopped_ingress_stays_closed_and_retirement_failure_survives_waiter_loss() {
        let (release, wait) = oneshot::channel();
        let (supervisor, ()) = Supervisor::launch(
            &CancellationToken::new(),
            async |_| Ok(()),
            async |()| {
                wait.await?;
                bail!("unconfirmed exact tree")
            },
        )
        .await
        .unwrap();
        {
            let mut retire = std::pin::pin!(supervisor.retire());
            assert!(futures::poll!(&mut retire).is_pending());
            timeout(WAIT, supervisor.retirement_polled.notified())
                .await
                .unwrap();
        }
        release.send(()).unwrap();
        for _ in 0..2 {
            let result = timeout(WAIT, supervisor.retire()).await.unwrap();
            assert_eq!(result.unwrap_err().to_string(), "unconfirmed exact tree");
            assert!(matches!(
                check_open(&supervisor.stopping),
                Err(InferenceError::FabricUncertain)
            ));
        }
    }
}
