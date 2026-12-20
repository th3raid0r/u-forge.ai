//! A cache request has no profile, device edit, activation or save path.
use super::*;
use crate::setup_panel::{CacheRequested, CacheTarget, SetupChatTarget};
use anyhow::{Result, ensure};
use u_forge_core::lemonade::SetupComponentState;
async fn cache_exact(session: &mut SetupSession, request: &CacheRequested) -> Result<()> {
    match &request.target {
        CacheTarget::Chat(target) | CacheTarget::Registration(target, _) => {
            session
                .cache_registration(
                    target,
                    request.retry,
                    |_| Ok(()),
                    |catalog| {
                        ensure!(
                            SetupChatTarget::capture(catalog, &target.id)? == *target,
                            "Registration changed. Recheck models."
                        );
                        let model = catalog
                            .models
                            .iter()
                            .find(|m| m.id == target.id)
                            .ok_or_else(|| anyhow::anyhow!("Missing model"))?;
                        let compatible =
                            if let CacheTarget::Registration(_, labels) = &request.target {
                                &model.labels == labels
                            } else {
                                model.supports_chat_download()
                            };
                        ensure!(compatible, "Model capability changed. Recheck models.");
                        Ok(if model.downloaded {
                            SetupComponentState::Ready
                        } else {
                            SetupComponentState::NeedsDownload
                        })
                    },
                )
                .await?;
        }
        CacheTarget::Component(component, observed) => {
            let verify = |catalog: &LemonadeServerCatalog| -> Result<()> {
                let mut registrations = catalog
                    .models
                    .iter()
                    .filter(|m| component.matches_model_id(&m.id));
                if let Some(model) = registrations.next() {
                    ensure!(
                        registrations.next().is_none(),
                        "Ambiguous model. Recheck models."
                    );
                    ensure!(
                        model.recipe == component.recipe.unwrap_or("llamacpp"),
                        "Unexpected local recipe. Recheck models."
                    );
                    if let Some(old) = observed {
                        ensure!(
                            SetupChatTarget::capture(catalog, &model.id)? == *old,
                            "Registration changed. Recheck models."
                        );
                    }
                } else {
                    ensure!(
                        observed.is_none(),
                        "Registration disappeared. Recheck models."
                    );
                }
                Ok(())
            };
            verify(&session.catalog)?;
            session.pull_component(component, request.retry).await?;
            verify(&session.catalog)?;
        }
    }
    Ok(())
}

impl AppView {
    pub(in crate::app_view) fn cache_model(
        &mut self,
        request: CacheRequested,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = self.state.lemonade_connection.clone().filter(|c| {
            self.chat_catalog()
                .is_some_and(|catalog| catalog.base_url == c.api_base())
        }) else {
            self.setup_panel.update(cx, |panel, cx| {
                panel.finish_cache(true, "Reconnect and recheck models first.".into());
                cx.notify();
            });
            return;
        };
        let generation = self.lemonade_init_generation;
        let rt = self.state.tokio_rt.clone();
        let events = self.state.management_events.clone();
        let lock = self.state.management_lock.clone();
        let name = request.target.name().to_owned();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    rt.block_on(async move {
                        let mut session = SetupSession::start(
                            connection,
                            events,
                            lock,
                            request.confirmed_external,
                            Discovery::FilesOnly,
                        )
                        .await?;
                        let result = cache_exact(&mut session, &request).await;
                        // Recover failed or detached durable jobs as well as successful pulls.
                        let jobs = session.manager.downloads().await;
                        Ok::<_, anyhow::Error>((session.catalog, jobs, result))
                    })
                })
                .await;
            this.update(cx, |view, cx| {
                let onboarding = view.bootstrap.queued.remove(&name);
                if generation != view.lemonade_init_generation {
                    return;
                }
                let result = result.and_then(|(catalog, jobs, outcome)| {
                    let catalog = view.publish_catalog(catalog, cx);
                    view.setup_panel.update(cx, |panel, _| {
                        panel.refresh_catalog(&catalog);
                        let revision = panel.begin_download_refresh();
                        panel.finish_download_refresh(revision, jobs);
                    });
                    outcome
                });
                let failed = result.is_err();
                let message = match result {
                    Ok(()) => format!("Downloaded {name}."),
                    Err(error) => format!("Could not download {name}: {error}"),
                };
                if onboarding {
                    view.bootstrap.notice = failed.then_some(message);
                    cx.notify();
                    return;
                }
                view.setup_panel.update(cx, |panel, cx| {
                    panel.finish_cache(failed, message);
                    cx.notify();
                });
            })
            .ok();
        })
        .detach();
    }
}
