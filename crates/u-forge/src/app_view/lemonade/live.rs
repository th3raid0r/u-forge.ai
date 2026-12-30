//! Ordinary Backend Save. Admission closes at durable Save, not when the
//! background task eventually gets CPU. Startup owns any already queued send.
use super::*;

mod assistant;

fn route_changed(old: &AppConfig, new: &AppConfig) -> bool {
    // Compare effective intent, not whether this is the first edit of a
    // legacy shared picker. Limit changes are applied separately from acquisition.
    let active = |config: &AppConfig| {
        let mut pair = config.backend_profiles();
        pair.picker_mut(pair.active);
        (pair.get(pair.active).clone(), pair.logical)
    };
    let (mut previous, old_shared) = active(old);
    let (requested, new_shared) = active(new);
    previous.max_loaded_models = requested.max_loaded_models;
    crate::settings_view::copy_backend_chat_request_options(&mut previous.chat, &requested.chat);
    old.chat.mode() != new.chat.mode() || previous != requested || old_shared != new_shared
}

impl AppView {
    /// Rebase at publication too: paths and Application may have been saved
    /// while a provider was loading. Never copy the restart-scoped storage path
    /// into the session or write the activation snapshot back to disk.
    fn live_config(&self) -> Arc<AppConfig> {
        let saved = self.saved_settings();
        let mut next = saved.clone();
        let active = &self.state.app_config;
        crate::settings_view::copy_live_application(&mut next, active);
        // A quick switch also refreshes saved limits from disk. Publish those
        // to future sends, not the old session limits or an open draft.
        next.chat.max_tool_turns = saved.chat.max_tool_turns;
        next.chat.agent.repeated_call_limit = saved.chat.agent.repeated_call_limit;
        next.storage = active.storage.clone();
        next.lemonade = active.lemonade.clone();
        next.lemonade.max_loaded_models = saved.lemonade.max_loaded_models;
        Arc::new(next)
    }

    /// Decide once whether Save will hand off. Freeze the Settings proposal
    /// before writing; a later discovery or a slow write cannot replace it.
    pub(in crate::app_view) fn prepare_live_profile(
        &self,
        settings: &SettingsView,
        candidate: &AppConfig,
    ) -> Result<Option<AcquisitionReview>, &'static str> {
        if !settings.backend {
            return Ok(None);
        }
        let current = self.saved_settings();
        let switch = route_changed(current, candidate);
        let catalog = self.chat_catalog();
        let preview = settings.validate_chat_profiles(current, catalog, switch)?;
        if !switch {
            return Ok(None);
        }
        let Some(preview) = preview else {
            // Offline edits grant no permission to acquire on reconnect.
            return Ok(Some(AcquisitionReview::default()));
        };
        let stale = "Model proposal changed or expired. Refresh and review before saving.";
        let catalog = catalog.ok_or(stale)?;
        let review = AcquisitionReview::capture(preview, candidate);
        if review != AcquisitionReview::capture(catalog, candidate)
            || preview.topology_observation.is_stale()
            || catalog.topology_observation.is_stale()
        {
            return Err(stale);
        }
        Ok(Some(review))
    }

    pub(in crate::app_view) fn request_live_profile(
        &mut self,
        review: AcquisitionReview,
        cx: &mut Context<Self>,
    ) {
        self.profile_discovery_only = false;
        self.profile_review = Some(Arc::new(review));
        self.restart_live_profile(cx);
    }

    pub(in crate::app_view) fn restart_live_profile(&mut self, cx: &mut Context<Self>) {
        self.demand_token.supersede();
        self.demand_token = CancellationToken::new();
        self.profile_revision = self.profile_revision.wrapping_add(1);
        if self.profile_pending {
            return;
        }
        self.profile_pending = true;
        self.pending_sweep = None;
        self.active_routes = None;
        self.set_library_queues(None, None, cx);
        self.state.embedding_plan.drain();
        self.search_panel.update(cx, |panel, cx| {
            panel.managed_demand = false;
            panel.cancel_pending_demand();
            panel.set_queues(None, None);
            cx.notify();
        });
        self.chat_panel.update(cx, |panel, cx| {
            panel.cancel_pending_demand(cx);
            panel.set_profile_pending(true);
            cx.notify();
        });
        self.state.retrieval_status = Some(
            "Switch pending: waiting for current work and checking providers. Keyword search remains available.".into(),
        );
        self.sync_profile_status(cx);
    }

    fn sync_profile_status(&self, cx: &mut Context<Self>) {
        if let Some(settings) = &self.settings_view {
            settings.update(cx, |view, cx| {
                view.show_live_profile(&self.state.app_config.chat, self.profile_pending, cx);
                view.set_retrieval_status(self.state.retrieval_status.clone(), cx);
            });
        }
        cx.notify();
    }

    /// Called on chat join, plan acknowledgment and lifecycle completion.
    /// The existing discovery state owns single flight, including reconnects.
    pub(in crate::app_view) fn advance_live_profile(&mut self, cx: &mut Context<Self>) {
        if !self.profile_pending
            || self.setup_installing
            || self.chat_panel.read(cx).has_active_run()
            || self.state.embedding_plan.is_active()
            || matches!(
                self.lemonade_init_state,
                LemonadeInitState::Discovering | LemonadeInitState::CapabilitiesLoading
            )
        {
            return;
        }
        self.lemonade_init_state = LemonadeInitState::Discovering;
        self.chat_panel.update(cx, |panel, cx| {
            panel.begin_rediscovery();
            cx.notify();
        });
        let Some(connection) = self.state.lemonade_connection.clone() else {
            self.fail_live_profile("No connection. Use Connect to retry.", cx);
            return;
        };
        let revision = self.profile_revision;
        let recover_standard = self.bootstrap.recover_standard_at.take() == Some(revision);
        let demand = (!self.profile_discovery_only).then(|| self.demand(connection.clone()));
        let requested = self.live_config();
        let had_models = self.had_models();
        let limit_lock = self
            .profile_limit_pending
            .then(|| self.state.management_lock.clone());
        let runtime = self.state.tokio_rt.clone();
        let graph = self.state.graph.clone();
        let startup = self.startup.clone();
        cx.spawn(async move |this, cx| {
            let client = connection.clone();
            let rt = runtime.clone();
            let discovery = cx
                .background_executor()
                .spawn(async move {
                    rt.block_on(async move {
                        client.wait_for_serving_drain().await.map_err(
                            |_| "Serving is fenced: previous request completion is uncertain.",
                        )?;
                        if let Some(lock) = limit_lock
                            && client.ownership() == LemonadeOwnership::Embedded
                        {
                            let _guard = lock.lock().await;
                            LemonadeManagement::new(client.clone())
                                .set_max_loaded_models(requested.lemonade.max_loaded_models, false)
                                .await
                                .map_err(
                                    |_| "Managed model limit update failed. Use Connect to retry.",
                                )?;
                        }
                        // Finish the normal profile drain before returning to
                        // onboarding's Standard-first acquisition path.
                        if recover_standard {
                            return Ok(None);
                        }
                        let inventory = if let Some(demand) = demand {
                            demand.reconcile(&requested).await
                        } else {
                            read_inventory(client, had_models)
                                .await
                                .map(|catalog| Inventory {
                                    catalog,
                                    issues: vec![],
                                    changed: false,
                                })
                        };
                        inventory.map(Some).map_err(
                            |_| "Discovery failed. Check Lemonade and use Connect to retry.",
                        )
                    })
                })
                .await;
            let Ok(Some((catalog, config))) = this.update(cx, |view, cx| {
                if view.retry_superseded(revision, cx) {
                    return None;
                }
                let catalog = match discovery {
                    Ok(Some(inventory)) => view.publish_inventory(inventory, cx),
                    Ok(None) => {
                        view.commit_live_config(cx);
                        view.lemonade_init_state = LemonadeInitState::Offline;
                        view.do_init_lemonade(cx);
                        return None;
                    }
                    Err(reason) => {
                        view.fail_live_profile(reason, cx);
                        return None;
                    }
                };
                view.lemonade_init_state = LemonadeInitState::CapabilitiesLoading;
                Some((catalog, view.live_config()))
            }) else {
                return;
            };
            let observed = catalog.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let chat = prepare_lemonade_chat(connection, &catalog, &config);
                    runtime.block_on(activate_lemonade_capabilities(
                        chat, catalog, config, &graph, startup,
                    ))
                })
                .await;
            this.update(cx, |view, cx| {
                if view.retry_superseded(revision, cx) {
                    return;
                }
                if view.chat_catalog().is_none_or(|current| {
                    current.topology().snapshot_started_at()
                        != observed.topology().snapshot_started_at()
                        && !current.same_routing_inventory(&observed)
                }) {
                    view.lemonade_init_state = LemonadeInitState::Offline;
                    view.advance_live_profile(cx);
                    return;
                }
                let Ok(activation) = result else {
                    view.fail_live_profile(
                        "Capability activation failed. Use Connect to retry.",
                        cx,
                    );
                    return;
                };
                view.state.catalog_chat_profile = activation.chat.profile.clone();
                view.commit_live_config(cx);
                view.lemonade_init_state = LemonadeInitState::Ready;
                view.apply_lemonade_activation(activation, cx);
                view.sync_profile_status(cx);
            })
            .ok();
        })
        .detach();
    }

    fn retry_superseded(&mut self, revision: u64, cx: &mut Context<Self>) -> bool {
        if revision == self.profile_revision {
            return false;
        }
        self.lemonade_init_state = LemonadeInitState::Offline;
        self.advance_live_profile(cx);
        true
    }

    fn commit_live_config(&mut self, cx: &mut Context<Self>) {
        self.profile_pending = false;
        self.profile_limit_pending = false;
        self.profile_discovery_only = false;
        let config = self.live_config();
        self.state.apply_inference_config(config);
        self.sync_document_search_config(cx);
        self.search_panel.update(cx, |panel, cx| {
            panel.managed_demand = self
                .state
                .lemonade_connection
                .as_ref()
                .is_some_and(|c| c.ownership() == LemonadeOwnership::Embedded);
            panel.set_app_config(self.state.app_config.clone());
            cx.notify();
        });
        self.chat_panel.update(cx, |panel, cx| {
            panel.set_request_config(self.state.app_config.clone());
            panel.set_profile_pending(false);
            cx.notify();
        });
    }

    fn fail_live_profile(&mut self, reason: &str, cx: &mut Context<Self>) {
        self.commit_live_config(cx);
        self.lemonade_init_state = LemonadeInitState::Failed;
        self.lemonade_init_started = std::time::Instant::now();
        self.sync_chat_catalog(cx);
        self.chat_panel.update(cx, |panel, cx| {
            panel.set_connect_failed(reason);
            cx.notify();
        });
        self.state.retrieval_status = Some(format!("{reason} Keyword search remains available."));
        self.sync_profile_status(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use u_forge_core::config::{ExactSelection, ExecutionTarget};

    #[test]
    fn splitting_shared_favorites_to_edit_the_inactive_mode_does_not_drain() {
        use u_forge_core::routing_policy::ManualRoutingPreference::{Performance, PowerSaver};
        let app = AppConfig::default();
        let mut pair = app.backend_profiles();
        pair.logical.lineup = pair.picker(Performance).lineup;
        pair.logical.chat = Some(pair.logical.lineup[0].clone());
        let before = pair.project(&app);
        pair.picker_mut(PowerSaver).lineup.reverse();
        assert!(!route_changed(&before, &pair.project(&app)));
        pair.picker_mut(Performance).lineup.reverse();
        assert!(route_changed(&before, &pair.project(&app)));
    }

    #[test]
    fn only_effective_profile_changes_require_acquisition_review() {
        let launch = AppConfig::default();
        let mut pair = launch.backend_profiles();
        pair.power_saver.chat.response_reserve += 1;
        pair.performance.max_loaded_models += 1;
        let staged = pair.project(&launch);
        assert!(!route_changed(&launch, &staged));
        pair.sampling.set(
            pair.picker(pair.active).lineup[0].clone(),
            false,
            u_forge_core::config::SamplingOverrides {
                temperature: Some(0.5),
                top_p: Some(0.75),
                ..Default::default()
            },
        );
        pair.performance.chat.npu.max_tokens = Some(128);
        assert!(!route_changed(&staged, &pair.project(&launch)));
        pair.performance.chat.gpu.model = Some("explicit".into());
        assert!(route_changed(&staged, &pair.project(&launch)));
        pair.performance.chat.gpu.model = None;
        pair.performance.chat.response_reserve += 1;
        assert!(route_changed(&staged, &pair.project(&launch)));
        let mut selection = staged.clone();
        selection.selections.standard = Some(ExactSelection {
            model: "same".into(),
            target: ExecutionTarget::Cpu,
        });
        assert!(route_changed(&staged, &selection));
        let mut gpu = selection.clone();
        gpu.selections.standard.as_mut().unwrap().target = ExecutionTarget::Gpu;
        assert!(route_changed(&selection, &gpu));
    }
}
