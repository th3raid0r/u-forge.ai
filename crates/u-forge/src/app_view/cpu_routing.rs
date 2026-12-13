//! Startup-only cohort. Opted profiles never construct legacy Lemonade
//! providers, even while qualification is pending or after it fails.

use std::sync::Arc;

use futures::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use gpui::Context;
use u_forge_core::{
    lemonade::cpu_chat::{CpuChat, CpuChatLaunchError},
    queue::CancellationToken,
};

use super::AppView;

#[cfg(test)]
mod tests;

pub(crate) const LIMITATIONS: &str = "Keyword search remains available. Standard semantic work requires its own verified CPU opt-in. Model switching, thinking, Rig tools, HQ embeddings, reranking, speech, and backend management are unavailable. Existing vectors and other model pins are kept.";

type LaunchResult = Result<Arc<CpuChat>, CpuChatLaunchError>;

pub(super) struct CpuLaunch {
    cancellation: CancellationToken,
    result: Shared<BoxFuture<'static, LaunchResult>>,
}

impl CpuLaunch {
    fn start(view: &AppView) -> Self {
        let cancellation = CancellationToken::new();
        let config = view.state.app_config.clone();
        let graph = view.state.graph.clone();
        let token = cancellation.clone();
        let task = view.state.tokio_rt.spawn(async move {
            CpuChat::launch_for_graph(&config, graph, token)
                .await
                .map(Arc::new)
        });
        let result = async move {
            task.await
                .map_err(|error| CpuChatLaunchError::retirement_unconfirmed(error.into()))?
        }
        .boxed()
        .shared();
        Self {
            cancellation,
            result,
        }
    }

    pub(super) async fn shutdown(self) -> anyhow::Result<()> {
        self.cancellation.cancel();
        match self.result.await {
            Ok(session) => session.shutdown().await,
            Err(CpuChatLaunchError::Unavailable(_)) => Ok(()),
            Err(error @ CpuChatLaunchError::RetirementUnconfirmed(_)) => Err(error.into()),
        }
    }
}

impl AppView {
    pub(super) fn uses_cpu_routing(&self) -> bool {
        self.state.app_config.manual_routing_preference.is_some()
    }

    pub(super) fn start_cpu_routing(&mut self, cx: &mut Context<Self>) {
        if self.cpu_launch.is_some() {
            return;
        }
        if self.cpu_external {
            self.cpu_status =
                "Native CPU routing unavailable: this launch supplied an external connection."
                    .into();
            self.chat_panel.update(cx, |panel, cx| {
                panel.use_cpu_chat_only();
                panel.set_connect_failed(&self.cpu_status);
                cx.notify();
            });
            return;
        }
        let launch = CpuLaunch::start(self);
        let result = launch.result.clone();
        let signal_launch = CpuLaunch {
            cancellation: launch.cancellation.clone(),
            result: result.clone(),
        };
        self._lemonade_signal_task = Some(self.state.tokio_rt.spawn(async move {
            match tokio::signal::ctrl_c().await {
                Ok(()) => {
                    if let Err(error) = signal_launch.shutdown().await {
                        tracing::error!(%error, "Could not confirm CPU routing shutdown on Ctrl-C");
                    }
                    std::process::exit(130);
                }
                Err(error) => {
                    tracing::warn!(%error, "Could not install the Ctrl-C shutdown handler")
                }
            }
        }));
        self.cpu_launch = Some(launch);
        self.chat_panel.update(cx, |panel, cx| {
            panel.use_cpu_chat_only();
            panel.set_connecting(true);
            cx.notify();
        });
        cx.spawn(async move |this, cx| {
            let result = result.await;
            this.update(cx, move |view, cx| {
                if view.cpu_launch.is_none() {
                    return;
                }
                match result {
                    Ok(owner) => {
                        view.cpu_status = "Verified native CPU chat is available.".into();
                        view.chat_panel.update(cx, |panel, cx| {
                            panel.set_cpu_chat(owner.clone(), &view.state.app_config);
                            cx.notify();
                        });
                        match owner.standard_embeddings() {
                            Ok(Some(queue)) => {
                                view.cpu_status = "Verified native CPU chat and standard embeddings are available.".into();
                                view.state.replace_embedding_queues(queue.clone(), None);
                                view.search_panel.update(cx, |panel, cx| {
                                    panel.use_cpu_standard_queue(queue);
                                    cx.notify();
                                });
                                view.run_embedding_plan(true, cx);
                            }
                            Ok(None) => {}
                            Err(reason) => {
                                view.cpu_status = format!("Verified native CPU chat is available. Standard semantic work unavailable: {reason}.");
                                view.state.embedding_status = Some(format!("Standard semantic work unavailable: {reason}"));
                            }
                        }
                        view.cpu_chat = Some(owner);
                    }
                    Err(error) => {
                        view.cpu_status = format!(
                            "Native CPU routing unavailable: {error}. Restart to requalify."
                        );
                        view.chat_panel.update(cx, |panel, cx| {
                            panel.set_connect_failed(&view.cpu_status);
                            cx.notify();
                        });
                    }
                }
                if let Some(settings) = &view.settings_view {
                    settings.update(cx, |settings, cx| {
                        settings.set_cpu_routing(
                            view.cpu_chat.clone(),
                            view.cpu_status.clone(),
                            cx,
                        );
                    });
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}
