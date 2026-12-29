//! Pre-dispatch inventory gate. Only an unsent turn, unsubmitted query or
//! pending indexing intent can wait here; never retry a provider call.
use super::*;

type Registration = (String, String, String, Option<String>);

#[derive(Clone, PartialEq)]
pub(in crate::app_view) struct Routes {
    pub(super) chat: Option<ChatProfile>,
    // A label-only change can alter effective thinking without changing the
    // exact route that admitted the queued turn.
    reasoning_capable: bool,
    remote: Option<RemoteRoute>,
    acquiring: Option<ChatProfile>,
    retrieval: [Option<Registration>; 3],
}

impl Routes {
    pub(super) fn standard_model(&self) -> Option<&str> {
        self.retrieval[0]
            .as_ref()
            .map(|registration| registration.0.as_str())
    }

    pub(super) fn retain_active(&mut self, standard: bool, hq: bool, rerank: bool) {
        for (route, active) in self.retrieval.iter_mut().zip([standard, hq, rerank]) {
            if !active {
                *route = None;
            }
        }
    }

    pub(super) fn new(chat: &LemonadeChatActivation, plan: &RetrievalPlan) -> Self {
        Self {
            chat: chat.profile.clone(),
            reasoning_capable: chat
                .models
                .get(chat.preferred_idx)
                .is_some_and(|model| model.reasoning_capable),
            remote: chat.remote().cloned(),
            acquiring: chat.acquiring.clone(),
            retrieval: [&plan.standard, &plan.hq, &plan.rerank].map(|route| {
                route.as_ref().ok().map(|m| {
                    (
                        m.model_id.clone(),
                        m.recipe.clone(),
                        m.checkpoint.clone(),
                        m.backend.clone(),
                    )
                })
            }),
        }
    }
}

impl AppView {
    pub(in crate::app_view) fn check_demand(
        &mut self,
        sweep: Option<bool>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(connection) = self
            .state
            .lemonade_connection
            .clone()
            .filter(|c| c.ownership() == LemonadeOwnership::Embedded)
        else {
            return false;
        };
        if self.uses_cpu_routing() || self.profile_pending {
            return false;
        }
        if let Some(sweep) = sweep {
            self.pending_sweep = Some(self.pending_sweep.unwrap_or(false) || sweep);
        }
        if matches!(
            self.lemonade_init_state,
            LemonadeInitState::Discovering | LemonadeInitState::CapabilitiesLoading
        ) {
            return true;
        }
        // A partial first discovery had no hardware for choosing the starter.
        // Run discovery on the next request before looking up its download.
        if self.saved_config.is_none() && onboarding::needs_starter_defaults(&self.state.app_config)
        {
            self.do_init_lemonade(cx);
            return true;
        }
        self.lemonade_init_state = LemonadeInitState::CapabilitiesLoading;
        let demand = self.demand(connection.clone());
        let token = demand.cancellation.clone();
        let previous = self.active_routes.clone();
        let config = self.state.app_config.clone();
        let rt = self.state.tokio_rt.clone();
        let graph = self.state.graph.clone();
        let startup = self.startup.clone();
        cx.spawn(async move |this, cx| {
            let guard = token.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    rt.block_on(async move {
                        let inventory = demand.reconcile(&config).await?;
                        let chat = prepare_lemonade_chat(connection, &inventory.catalog, &config);
                        let plan = RetrievalPlan::for_indexing(&inventory.catalog, &config, &graph);
                        let routes = plan.as_ref().map(|plan| Routes::new(&chat, plan));
                        let activation = if guard.is_cancelled()
                            || (!inventory.changed && routes == previous && previous.is_some())
                        {
                            None
                        } else {
                            Some(
                                activate_lemonade_capabilities(
                                    chat,
                                    inventory.catalog.clone(),
                                    config,
                                    &graph,
                                    startup,
                                )
                                .await?,
                            )
                        };
                        Ok::<_, anyhow::Error>((inventory, activation))
                    })
                })
                .await;
            this.update(cx, |view, cx| {
                if token.is_cancelled() || view.profile_pending {
                    view.lemonade_init_state = LemonadeInitState::Offline;
                    view.advance_live_profile(cx);
                    return;
                }
                view.lemonade_init_state = LemonadeInitState::Ready;
                match result {
                    Ok((inventory, activation)) => view.finish_demand(inventory, activation, cx),
                    Err(_) => view
                        .fail_demand("Model check failed. Check Backend Settings and retry.", cx),
                }
                // The ready page can enable HQ during an import-triggered
                // inventory refresh as well as during initial discovery.
                view.apply_queued_hq(cx);
            })
            .ok();
        })
        .detach();
        true
    }

    fn finish_demand(
        &mut self,
        inventory: Inventory,
        activation: Option<LemonadeActivation>,
        cx: &mut Context<Self>,
    ) {
        let superseded = self.state.lemonade_catalog.as_ref().is_some_and(|current| {
            current.topology().snapshot_started_at()
                > inventory.catalog.topology().snapshot_started_at()
                && !current.same_routing_inventory(&inventory.catalog)
        });
        self.publish_inventory(inventory, cx);
        if superseded {
            self.fail_demand("Inventory changed. Check Backend Settings and retry.", cx);
        } else if let Some(activation) = activation {
            self.apply_lemonade_activation(activation, cx);
        } else {
            self.resume_demand(cx);
        }
    }

    pub(super) fn fail_demand(&mut self, reason: &str, cx: &mut Context<Self>) {
        self.lemonade_init_state = LemonadeInitState::Degraded;
        self.active_routes = None;
        self.set_library_queues(None, None, cx);
        self.pending_sweep = None;
        self.state.embedding_status = Some(reason.into());
        self.chat_panel.update(cx, |panel, cx| {
            panel.cancel_pending_demand(cx);
            panel.set_connect_failed(reason);
            cx.notify();
        });
        self.search_panel.update(cx, |panel, cx| {
            panel.set_queues(None, None);
            panel.resume_pending_search(cx);
        });
        cx.notify();
    }

    pub(super) fn resume_demand(&mut self, cx: &mut Context<Self>) {
        self.chat_panel
            .update(cx, |panel, cx| panel.finish_capability_initialization(cx));
        self.search_panel.update(cx, |panel, cx| {
            if self.bootstrap.hq_changed {
                // These queues retire immediately for the requested HQ switch.
                // Let Best Match run on keywords instead of cancelling its work.
                panel.set_queues(None, None);
            }
            panel.resume_pending_search(cx);
        });
        if let Some(sweep) = self.pending_sweep.take() {
            self.dispatch_embedding_plan(sweep, cx);
        }
    }
}

#[cfg(test)]
#[gpui::test]
fn onboarding_recovers_starter_chat_on_demand_after_degraded_discovery(
    cx: &mut gpui::TestAppContext,
) {
    use crate::startup_tests::{FakeLemonade, configured_models};
    use serde_json::json;

    cx.update(crate::UiTheme::init);
    for (reconnect, hq) in [(false, false), (true, false), (true, true), (false, true)] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("u-forge.toml");
        std::fs::write(
            &path,
            include_str!("../../../../../defaults/config/u-forge.toml"),
        )
        .unwrap();
        let server = FakeLemonade::configured();
        let mut models = configured_models();
        models.last_mut().unwrap()["downloaded"] = json!(true);
        models.retain(|row| row["labels"][0] != "chat");
        models.push(
            json!({"id":"Starter-GGUF","checkpoint":"Starter-GGUF","recipe":"llamacpp",
            "size":0.25,"labels":["chat"],"downloaded":false}),
        );
        server.respond("/v1/models", Some(json!({"data":models})));
        server.respond("/v1/system-info", None);
        let app = server.desktop_with_ownership(&path, LemonadeOwnership::Embedded, cx);
        assert!(server.pulls().is_empty());
        assert!(
            !AppConfig::load(&path)
                .unwrap()
                .lemonade
                .hardware_profile_initialized
        );

        if hq {
            app.update(cx, |app, cx| app.set_onboarding_hq(true, cx));
            cx.run_until_parked();
        }
        server.respond(
            "/v1/system-info",
            Some(json!({
                "devices":{"cpu":{"available":true}},
                "recipes":{"llamacpp":{"backends":{"cpu":{"state":"installed","devices":["cpu"]}}}}
            })),
        );
        models.last_mut().unwrap()["downloaded"] = json!(true);
        server.complete_next_pull(json!({"data":models}));
        if reconnect {
            app.update(cx, |app, cx| app.do_init_lemonade(cx));
            cx.run_until_parked();
        } else {
            let (search, id) = search_during_recovery(&app, cx);
            cx.run_until_parked();
            assert!(search.read_with(cx, |panel, _| panel.has_test_result(id)));
            // Search can still return a hit after a rerank failure. Check that
            // it also settled admission before tearing down this fixture.
            app.read_with(cx, |view, _| {
                let connection = view.state.lemonade_connection.as_ref().unwrap();
                view.state
                    .tokio_rt
                    .block_on(connection.wait_for_serving_drain())
                    .expect("onboarding search left serving admission uncertain");
            });
        }
        assert_eq!(server.pulls(), ["Starter-GGUF"]);
        let saved = AppConfig::load(&path).unwrap();
        assert_eq!(saved.embedding.high_quality_embedding, hq);
        assert_eq!(
            saved.chat.active_device_config().model.as_deref(),
            Some("Starter-GGUF")
        );
    }
}

#[cfg(test)]
fn search_during_recovery(
    app: &gpui::Entity<AppView>,
    cx: &mut gpui::TestAppContext,
) -> (
    gpui::Entity<crate::search_panel::SearchPanel>,
    u_forge_core::ObjectId,
) {
    use u_forge_core::{ChunkType, ObjectBuilder};
    app.update(cx, |app, cx| {
        let graph = &app.state.graph;
        let id = ObjectBuilder::character("Mayor".into())
            .add_to_graph(graph)
            .unwrap();
        graph
            .add_text_chunk(id, "Seldon Vault".into(), ChunkType::Description)
            .unwrap();
        app.search_panel
            .update(cx, |panel, cx| panel.submit_test_query("Vault", cx));
        (app.search_panel.clone(), id)
    })
}

#[cfg(test)]
#[gpui::test]
fn onboarding_failed_rediscovery_releases_search_and_queued_chat(cx: &mut gpui::TestAppContext) {
    use crate::startup_tests::FakeLemonade;

    cx.update(crate::UiTheme::init);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    std::fs::write(
        &path,
        include_str!("../../../../../defaults/config/u-forge.toml"),
    )
    .unwrap();
    let server = FakeLemonade::configured();
    server.respond("/v1/system-info", None);
    let app = server.desktop_with_ownership(&path, LemonadeOwnership::Embedded, cx);
    assert!(
        app.read_with(cx, |app, _| onboarding::needs_starter_defaults(
            &app.state.app_config
        ))
    );
    server.fail_models(true);
    let chat = app.read_with(cx, |app, _| app.chat_panel.clone());
    chat.update(cx, |panel, cx| panel.queue_startup_turn(cx));
    let (search, id) = search_during_recovery(&app, cx);
    cx.run_until_parked();
    assert!(search.read_with(cx, |panel, _| panel.has_test_result(id)));
    chat.update(cx, |panel, cx| panel.assert_startup_dispatch(false, cx));
}

#[cfg(test)]
#[gpui::test]
fn onboarding_applies_hq_queued_during_an_import_inventory_check(cx: &mut gpui::TestAppContext) {
    use crate::{
        UiTheme,
        startup_tests::{FakeLemonade, configured_models},
    };
    cx.update(UiTheme::init);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    std::fs::write(
        &path,
        r#"
[lemonade]
hardware_profile_initialized = true
[embedding]
high_quality_embedding = false
[embedding.standard]
llamacpp_device = "cpu"
[embedding.high_quality]
llamacpp_device = "disabled"
"#,
    )
    .unwrap();
    let server = FakeLemonade::configured();
    let app = server.desktop_with_ownership(&path, LemonadeOwnership::Embedded, cx);
    let mut models = configured_models();
    models.last_mut().unwrap()["downloaded"] = serde_json::json!(true);
    server.complete_next_pull(serde_json::json!({"data":models}));
    app.update(cx, |app, cx| {
        assert!(app.check_demand(Some(true), cx));
        app.set_onboarding_hq(true, cx);
    });
    let (search, id) = search_during_recovery(&app, cx);
    cx.run_until_parked();
    assert!(search.read_with(cx, |panel, _| panel.has_test_result(id)));
    assert!(app.read_with(cx, |app, _| {
        app.state.app_config.embedding.high_quality_embedding
    }));
    assert_eq!(server.pulls(), ["Qwen3-Embedding-4B-GGUF"]);
}

#[cfg(test)]
#[gpui::test]
fn overlapping_refresh_only_revokes_an_unsent_turn_for_changed_inventory(
    cx: &mut gpui::TestAppContext,
) {
    cx.update(crate::UiTheme::init);
    for change in [
        "new timestamp",
        "capture policy",
        "description",
        "backend state",
        "model order",
        "replacement",
        "blocked",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("u-forge.toml");
        std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n[chat]\npreferred_device='cpu'\nrerank=false\n[embedding.standard]\nllamacpp_device='disabled'\nnpu_enabled=false\n").unwrap();
        let server = crate::startup_tests::FakeLemonade::configured();
        let app = server.desktop(&path, cx);
        app.update(cx, |view, cx| {
            let catalog = view.chat_catalog().unwrap().clone();
            view.chat_panel.update(cx, |panel, cx| {
                panel.managed_demand = true;
                panel.begin_capability_initialization();
                panel.queue_startup_turn(cx);
            });
            // Settings publishes a newer observation while the original
            // on-use inventory is returning to the UI thread.
            let mut newer = view
                .state
                .tokio_rt
                .block_on(LemonadeServerCatalog::discover_with_connection(
                    view.state.lemonade_connection.clone().unwrap(),
                ))
                .unwrap();
            assert_ne!(
                catalog.topology().snapshot_started_at(),
                newer.topology().snapshot_started_at()
            );
            match change {
                "capture policy" => newer.diagnostics.capture_policy.telemetry = Some(true),
                "description" => newer.backends[0].description = "New display text".into(),
                "backend state" => newer.backends[0].state = "unsupported".into(),
                "model order" => newer.models.swap(0, 1),
                "replacement" => {
                    newer
                        .models
                        .iter_mut()
                        .find(|row| row.labels.contains("chat"))
                        .unwrap()
                        .checkpoints
                        .insert("projector".into(), "replacement".into());
                }
                "blocked" => {
                    let chat = newer
                        .models
                        .iter()
                        .find(|row| row.labels.contains("chat"))
                        .unwrap();
                    newer
                        .diagnostics
                        .blocked_acquisitions
                        .insert(chat.id.clone());
                }
                _ => {}
            }
            let replaced = matches!(change, "replacement" | "blocked" | "backend state");
            view.publish_catalog(newer, cx);
            view.finish_demand(
                Inventory {
                    catalog,
                    changed: false,
                    issues: vec![],
                },
                None,
                cx,
            );
            view.chat_panel
                .update(cx, |panel, cx| panel.assert_startup_dispatch(!replaced, cx));
        });
        assert!(server.pulls().is_empty());
    }
}
