use super::*;
use crate::{
    AppView, confirmation_modal::ConfirmationAccepted, startup::StartupTimeline,
    startup_tests::FakeLemonade,
};
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use std::sync::Arc;
use u_forge_core::KnowledgeGraph;

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn graph_only_settings_offer_no_model_and_auto_explicitly_clears_only_gpu(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let (settings, cx) = cx.add_window_view(|_, cx| {
        let mut config = AppConfig::default();
        config.chat.preferred_device = ChatDevice::Cpu;
        config.chat.cpu.model = Some("keep".into());
        config.chat.gpu.model = Some("old".into());
        SettingsView::new(config, None, cx)
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    for id in ["chat-saver", "chat-performance", "chat-exact"] {
        assert!(cx.debug_bounds(id).is_none());
    }
    click(cx, "chat-auto");
    settings.read_with(cx, |view, cx| {
        assert!(view.is_dirty());
        assert_eq!(view.draft.chat.preferred_device, ChatDevice::Auto);
        assert!(view.draft.chat.gpu.model.is_none());
        assert!(view.gpu_model.read(cx).content.is_empty());
        assert_eq!(view.draft.chat.cpu.model.as_deref(), Some("keep"));
        assert_eq!(view.chooser.saved.gpu.model.as_deref(), Some("old"));
    });
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    server: &FakeLemonade,
    path: &std::path::Path,
) -> (
    Entity<AppView>,
    Entity<SettingsView>,
    &'a mut VisualTestContext,
) {
    std::fs::write(
        path,
        r#"[lemonade]
hardware_profile_initialized = true
[chat.gpu]
model = "old"
[chat.cpu]
model = "previous"
temperature = 0.4
[chat.npu]
model = "keep"
"#,
    )
    .unwrap();
    open_existing(cx, server, path)
}

fn open_existing<'a>(
    cx: &'a mut TestAppContext,
    server: &FakeLemonade,
    path: &std::path::Path,
) -> (
    Entity<AppView>,
    Entity<SettingsView>,
    &'a mut VisualTestContext,
) {
    cx.update(UiTheme::init);
    let mut config = AppConfig::load(path).unwrap();
    config.storage.db_path = path.with_extension("db");
    let graph = Arc::new(KnowledgeGraph::with_storage_config(&config.storage).unwrap());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (app, cx) = cx.add_window_view(|_, cx| {
        AppView::new_profiled(
            u_forge_graph_view::build_snapshot(&graph).unwrap(),
            graph.clone(),
            graph.get_schema_manager(),
            config.data.import_file.clone(),
            config.data.schema_dir.clone(),
            Arc::new(config),
            Arc::new(runtime),
            StartupTimeline::default(),
            Some(server.connection()),
            cx,
        )
    });
    cx.run_until_parked();
    let settings = cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.world_setup = None;
            app.setup_open = false;
            app.open_settings(window, cx);
            app.settings_view.clone().unwrap()
        })
    });
    cx.run_until_parked();
    (app, settings, cx)
}

#[gpui::test]
fn preview_apply_and_save_reopen_the_exact_preference(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    click(cx, "chat-exact");
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    click(cx, "chat-model-0");
    settings.read_with(cx, |view, cx| {
        assert!(view.is_dirty());
        assert_eq!(view.draft.chat.preferred_device, ChatDevice::Cpu);
        assert_eq!(view.cpu_model.read(cx).content, "Gemma-4-E4B-it-GGUF");
        assert_eq!(view.chooser.saved.cpu.model.as_deref(), Some("previous"));
    });
    assert_eq!(
        AppConfig::load(&path).unwrap().chat.cpu.model.as_deref(),
        Some("previous")
    );
    click(cx, "settings-save");
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    let restarted = AppConfig::load(&path).unwrap();
    assert_eq!(restarted.chat.preferred_device, ChatDevice::Cpu);
    assert_eq!(
        restarted.chat.cpu.model.as_deref(),
        Some("Gemma-4-E4B-it-GGUF")
    );
    assert_eq!(restarted.chat.cpu.temperature, Some(0.4));
    assert_eq!(restarted.chat.gpu.model.as_deref(), Some("old"));
    assert_eq!(restarted.chat.npu.model.as_deref(), Some("keep"));
    assert_eq!(restarted.manual_routing_preference, None);
    assert!(app.read_with(cx, |app, _| app.settings_view.is_some()));
}

#[gpui::test]
fn recovered_inventory_uses_first_startup_policy_for_preview_and_save(cx: &mut TestAppContext) {
    use u_forge_core::lemonade::ModelSelector;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    std::fs::write(
        &path,
        "[lemonade]\nhardware_profile_initialized = false\n[models]\ndefault_gpu_runtime = \"vulkan\"\n",
    )
    .unwrap();
    let server = FakeLemonade::configured();
    server.respond("/v1/system-info", None);
    let (app, settings, cx) = open_existing(cx, &server, &path);
    assert!(cx.debug_bounds("chat-exact").is_none());
    let before = std::fs::read(&path).unwrap();
    let recover = |cpu_state| {
        server.respond(
            "/v1/system-info",
            Some(serde_json::json!({
                "devices": {
                    "cpu": {"available": true},
                    "nvidia_gpu": [{"available": true}]
                },
                "recipes": {"llamacpp": {"backends": {
                    "cpu": {"state": cpu_state, "devices": ["cpu"]},
                    "cuda": {"state": "installed", "devices": ["nvidia_gpu"]}
                }}}
            })),
        );
    };

    // Only exact installed CPU can force this GGUF off CUDA.
    recover("installed");
    click(cx, "refresh-chat-profiles");
    settings.update(cx, |view, cx| {
        let catalog = view.chooser.catalog.clone().unwrap();
        let mut changed = view.chooser.saved.clone();
        changed.gpu.model = Some("external".into());
        view.sync_hardware_profile(&changed, &catalog, cx);
        assert!(!view.draft.lemonade.hardware_profile_initialized);
    });
    click(cx, "chat-saver");
    settings.update(cx, |view, cx| {
        let catalog = view.chooser.catalog.clone().unwrap();
        let saved = view.chooser.saved.clone();
        assert!(view.is_dirty());
        view.sync_hardware_profile(&saved, &catalog, cx);
        assert!(!view.draft.lemonade.hardware_profile_initialized);
    });
    recover("update_available");
    click(cx, "refresh-chat-profiles");
    settings.read_with(cx, |view, _| {
        let catalog = view.chooser.catalog.as_ref().unwrap();
        assert_eq!(view.draft.chat.preferred_device, ChatDevice::Cpu);
        assert_eq!(
            view.draft.models.default_gpu_runtime,
            GpuRuntimePreference::Vulkan
        );
        let mut startup = view.draft.clone();
        assert!(startup.initialize_hardware_profile(catalog));
        assert_eq!(
            startup.models.default_gpu_runtime,
            GpuRuntimePreference::Vendor
        );
        let picker = ModelSelector::new(catalog, &startup.models, &startup.embedding)
            .chat_picker_models(&startup.chat.preferred_device);
        assert_eq!(picker[0].backend.as_deref(), Some("cuda"));
        assert_eq!(Some(&picker[0].model_id), startup.chat.cpu.model.as_ref());
        assert_eq!(
            view.chat_choices().unwrap().choices(),
            ChatProfiles::from_catalog(catalog, &startup).choices()
        );

        // An already initialized profile keeps an explicit Vulkan preference.
        startup.models.default_gpu_runtime = GpuRuntimePreference::Vulkan;
        let initialized = ChatProfiles::from_catalog(catalog, &startup);
        assert_eq!(
            initialized
                .recommend(PowerSaver, &startup.chat)
                .unwrap()
                .device(),
            ChatDevice::Cpu
        );
    });
    assert!(cx.debug_bounds("chat-saver").is_none());
    assert!(cx.debug_bounds("chat-performance").is_some());
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |view, _| view.is_dirty()
        && view.status.as_deref().unwrap().contains("expired")));
    assert_eq!(std::fs::read(&path).unwrap(), before);

    recover("installed");
    click(cx, "refresh-chat-profiles");
    click(cx, "settings-save");
    let saved = AppConfig::load(&path).unwrap();
    assert!(saved.lemonade.hardware_profile_initialized);
    assert_eq!(
        saved.models.default_gpu_runtime,
        GpuRuntimePreference::Vendor
    );
    assert_eq!(saved.chat.preferred_device, ChatDevice::Cpu);
    assert_eq!(saved.chat.cpu.model.as_deref(), Some("Gemma-4-E4B-it-GGUF"));

    // Rediscovery initialized the saved profile; a second Save in this
    // same tab must neither reject the edit nor restore pre-init defaults.
    app.update(cx, |app, cx| {
        app.world_setup = None;
        app.setup_open = false;
        cx.notify();
    });
    settings.update(cx, |view, cx| {
        view.draft.ui.font_size = 21.0;
        view.mark_dirty(cx);
    });
    cx.run_until_parked();
    click(cx, "settings-save");
    assert!(!settings.read_with(cx, |view, _| view.is_dirty()));
    let edited = AppConfig::load(&path).unwrap();
    assert_eq!(edited.ui.font_size, 21.0);
    assert!(edited.lemonade.hardware_profile_initialized);
    assert_eq!(
        edited.models.default_gpu_runtime,
        GpuRuntimePreference::Vendor
    );
    assert_eq!(edited.chat.preferred_device, ChatDevice::Cpu);
    assert_eq!(edited.chat.cpu.model, saved.chat.cpu.model);
}

#[gpui::test]
fn reapplying_the_saved_choice_cannot_block_unrelated_edits(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    click(cx, "chat-saver");
    click(cx, "settings-save");
    app.update(cx, |app, cx| {
        app.world_setup = None;
        app.setup_open = false;
        cx.notify();
    });
    settings.update(cx, |view, cx| {
        view.draft.ui.font_size = 21.0;
        view.mark_dirty(cx);
    });
    cx.run_until_parked();
    click(cx, "chat-saver");
    assert!(settings.read_with(cx, |s, _| s.chooser.applied.is_empty()));
    app.update(cx, |app, _| app.state.lemonade_catalog = None);
    settings.update(cx, |view, cx| view.set_chat_catalog(None, cx));
    click(cx, "settings-save");
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.ui.font_size, 21.0);
    assert_eq!(saved.chat.preferred_device, ChatDevice::Cpu);
    assert_eq!(saved.chat.cpu.model.as_deref(), Some("Gemma-4-E4B-it-GGUF"));
}

#[gpui::test]
fn stale_save_and_close_save_leave_draft_open_until_refresh(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    let before = std::fs::read(&path).unwrap();
    click(cx, "chat-saver");
    app.update(cx, |app, _| {
        app.state
            .lemonade_catalog
            .as_mut()
            .unwrap()
            .backends
            .clear()
    });
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |view, _| {
        view.status.as_deref().unwrap().contains("expired")
    }));
    let modal = cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.request_close_settings(window, cx);
            app.confirmation.clone().unwrap()
        })
    });
    modal.update(cx, |_, cx| cx.emit(ConfirmationAccepted));
    cx.run_until_parked();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(app.read_with(cx, |app, _| app.settings_view.is_some()));
    assert!(settings.read_with(cx, |view, _| view.is_dirty()));
    click(cx, "refresh-chat-profiles");
    click(cx, "settings-save");
    assert!(!settings.read_with(cx, |view, _| view.is_dirty()));
    assert!(app.read_with(cx, |app, _| app.settings_view.is_some()));
}

#[gpui::test]
fn refresh_publishes_removed_models_after_settings_closes(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    assert!(cx.debug_bounds("chat-saver").is_some());
    server.respond("/v1/models", Some(serde_json::json!({"data": []})));

    // Start the real discovery subscription, but close the clean tab before
    // driving the executor that delivers the response.
    settings.update(cx, |view, cx| {
        view.chooser.refreshing = true;
        view.chooser.catalog = None;
        cx.emit(RefreshChatProfiles);
    });
    cx.update(|window, cx| app.update(cx, |app, cx| app.request_close_settings(window, cx)));
    assert!(app.read_with(cx, |app, _| app.settings_view.is_none()));
    cx.run_until_parked();
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    cx.run_until_parked();
    assert!(app.read_with(cx, |app, _| {
        app.state
            .lemonade_catalog
            .as_ref()
            .unwrap()
            .models
            .is_empty()
    }));
    assert!(cx.debug_bounds("chat-saver").is_none());
    assert!(cx.debug_bounds("chat-exact").is_none());
    assert!(settings.read_with(cx, |view, _| view.chooser.refreshing));
}

#[gpui::test]
fn late_discovery_cannot_restore_a_removed_chat_model(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    click(cx, "chat-saver");
    let before = std::fs::read(&path).unwrap();
    // Complete two real observations on the same connection, then deliver
    // them in reverse order as if the first was held up by downloads.
    app.update(cx, |app, cx| {
        let connection = app.state.lemonade_connection.clone().unwrap();
        let discover = || {
            app.state
                .tokio_rt
                .block_on(LemonadeServerCatalog::discover_with_connection(
                    connection.clone(),
                ))
                .unwrap()
        };
        let delayed = discover();
        let mut newer = discover();
        newer.models.retain(|m| !m.labels.contains("chat"));
        app.publish_catalog(newer, cx);
        let effective = app.publish_catalog(delayed, cx);
        assert!(!effective.models.iter().any(|m| m.labels.contains("chat")));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-saver").is_none());
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |view, _| view.is_dirty()
        && view.status.as_deref().unwrap().contains("expired")));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[gpui::test]
fn saved_profile_blocks_old_sends_until_metadata_and_reconnects_after_failure(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    let panel = app.read_with(cx, |app, _| app.chat_panel.clone());
    click(cx, "chat-saver");
    server.fail_models(true);
    settings.update(cx, |_, cx| cx.emit(SettingsSaveRequested));
    // The Save subscription has run; hold back metadata by not driving
    // the GPUI executor until both paths have tried to use the old profile.
    assert_eq!(
        AppConfig::load(&path).unwrap().chat.preferred_device,
        ChatDevice::Cpu
    );
    panel.update(cx, |panel, cx| {
        panel.assert_send_and_retry_blocked(true, cx)
    });
    cx.run_until_parked();
    server.fail_models(false);
    // Enter now requests a reconnect without consuming input.
    panel.update(cx, |panel, cx| {
        panel.assert_send_and_retry_blocked(false, cx)
    });
    panel.update(cx, |panel, cx| {
        panel.assert_send_and_retry_blocked(true, cx)
    });
    cx.run_until_parked();
    let completion = panel.update(cx, |panel, cx| panel.send_cpu_test_message("new", cx));
    panel.update(cx, |panel, cx| panel.shutdown_run(cx));
    assert!(completion.peek().is_some());
    cx.run_until_parked();
}

#[gpui::test]
fn failed_rediscovery_can_refresh_and_save_without_claiming_activation(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    server.fail_models(true);
    settings.update(cx, |view, cx| {
        view.draft.ui.font_size = 19.0;
        view.mark_dirty(cx);
        cx.emit(SettingsSaveRequested);
    });
    cx.run_until_parked();
    app.update(cx, |app, cx| {
        app.world_setup = None;
        app.setup_open = false;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-saver").is_none());
    server.fail_models(false);
    click(cx, "refresh-chat-profiles");
    click(cx, "chat-saver");
    assert!(settings.read_with(cx, |view, _| view.is_dirty()));
    click(cx, "settings-save");
    assert!(!settings.read_with(cx, |view, _| view.is_dirty()));
    assert_eq!(
        AppConfig::load(&path).unwrap().chat.preferred_device,
        ChatDevice::Cpu
    );
}

#[gpui::test]
fn policy_save_keeps_launch_route_across_cancel_second_save_reopen_and_rollback(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    let before = std::fs::read(&path).unwrap();
    let panel = app.read_with(cx, |app, _| app.chat_panel.clone());
    let launch = panel
        .read_with(cx, |panel, _| panel.selected_chat_route())
        .unwrap();
    click(cx, "policy-performance");
    settings.read_with(cx, |view, _| {
        assert!(view.is_dirty());
        assert_eq!(view.draft.chat.routing_preference, Some(Performance));
        assert_eq!(view.draft.chat.preferred_device, ChatDevice::Auto);
        assert_eq!(view.draft.chat.gpu.model.as_deref(), Some("old"));
        assert!(view.chooser.applied.is_empty());
    });
    let completion = cx.update(|_, cx| {
        let completion = panel.update(cx, |panel, cx| panel.send_cpu_test_message("busy", cx));
        settings.update(cx, |_, cx| cx.emit(SettingsSaveRequested));
        completion
    });
    panel.update(cx, |panel, cx| panel.shutdown_run(cx));
    assert!(completion.peek().is_some());
    cx.run_until_parked();
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(settings.read_with(cx, |s, _| s.is_dirty()
        && s.status.as_deref().unwrap().contains("active chat")));

    // A manual Save must not trigger even a failed provider replacement.
    server.fail_models(true);
    for (button, mode) in [
        ("policy-performance", Performance),
        ("policy-saver", PowerSaver),
    ] {
        click(cx, button);
        click(cx, "settings-save");
        let saved = AppConfig::load(&path).unwrap();
        assert_eq!(saved.chat.routing_preference, Some(mode));
        assert_eq!(saved.chat.preferred_device, ChatDevice::Auto);
        assert_eq!(saved.chat.gpu.model.as_deref(), Some("old"));
        assert_eq!(saved.manual_routing_preference, None);
        settings.read_with(cx, |s, _| {
            assert!(!s.is_dirty());
            assert!(s.chooser.restart_pending);
            assert!(s.status.as_deref().unwrap().contains("Restart"));
            assert_eq!(s.chooser.session_mode, None);
            assert_eq!(s.chooser.session_route.as_ref(), Some(&launch));
        });
        assert_eq!(
            app.read_with(cx, |a, _| a.state.app_config.chat.routing_preference),
            None
        );
    }

    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.request_close_settings(window, cx);
            app.open_settings(window, cx);
        })
    });
    cx.run_until_parked();
    let reopened = app.read_with(cx, |app, _| app.settings_view.clone().unwrap());
    reopened.read_with(cx, |s, _| {
        assert_eq!(s.draft.chat.routing_preference, Some(PowerSaver));
        assert!(s.chooser.restart_pending);
        assert!(!s.is_dirty());
    });
    app.update(cx, |app, _| app.state.lemonade_catalog = None);
    reopened.update(cx, |view, cx| view.set_chat_catalog(None, cx));
    click(cx, "policy-legacy");
    click(cx, "settings-save");
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("routing_preference")
    );
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.selected_chat_route()),
        Some(launch)
    );
}

fn cpu_gpu_server() -> FakeLemonade {
    let server = FakeLemonade::configured();
    server.respond(
        "/v1/models",
        Some(serde_json::json!({"data": [{
            "id": "Chat-GGUF", "recipe": "llamacpp", "labels": ["chat", "tool-calling"],
            "downloaded": true, "checkpoint": "same-gguf"
        }]})),
    );
    server.respond(
        "/v1/system-info",
        Some(serde_json::json!({
            "devices": {"cpu": {"available": true}, "nvidia_gpu": [{"available": true}]},
            "recipes": {"llamacpp": {"backends": {
                "cpu": {"state": "installed", "devices": ["cpu"]},
                "cuda": {"state": "installed", "devices": ["nvidia_gpu"]}
            }}}
        })),
    );
    server
}

#[gpui::test]
fn mode_only_save_rejects_competing_runtime_or_lane_edit(cx: &mut TestAppContext) {
    use u_forge_core::LlamaCppDevice;

    let server = cpu_gpu_server();
    for runtime_edit in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("u-forge.toml");
        std::fs::write(
            &path,
            "[chat]\nrouting_preference = 'power_saver'\n[embedding.standard]\nllamacpp_device = 'cpu'\n",
        )
        .unwrap();
        let (app, settings, cx) = open_existing(cx, &server, &path);
        let other = AppConfig::load(&path).unwrap();
        let mut edited = other.clone();
        if runtime_edit {
            edited.models.default_gpu_runtime = GpuRuntimePreference::Vulkan;
        } else {
            edited.embedding.standard.llamacpp_device = LlamaCppDevice::Disabled;
        }
        other.persist_settings(&edited).unwrap();
        let before = std::fs::read(&path).unwrap();

        click(cx, "refresh-chat-profiles");
        click(cx, "policy-performance");
        click(cx, "settings-save");
        settings.read_with(cx, |view, _| {
            assert!(view.is_dirty());
            assert_eq!(view.draft.chat.routing_preference, Some(Performance));
            assert_eq!(view.chooser.saved.routing_preference, Some(PowerSaver));
            assert!(!view.chooser.restart_pending);
            assert!(view.status.as_deref().unwrap().contains("changed on disk"));
        });
        app.read_with(cx, |app, cx| {
            assert_eq!(
                app.chat_panel.read(cx).selected_chat_route().as_deref(),
                Some("CPU · Chat-GGUF")
            );
        });
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }
}

#[gpui::test]
fn saved_policy_changes_the_ordinary_assistant_only_on_fresh_launch(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = cpu_gpu_server();
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized = false\n[chat]\nrouting_preference = 'performance'\n").unwrap();
    {
        let (app, settings, cx) = open_existing(cx, &server, &path);
        let route = |cx: &mut VisualTestContext| {
            app.read_with(cx, |app, cx| {
                app.chat_panel.read(cx).selected_chat_route().unwrap()
            })
        };
        assert_eq!(route(cx), "GPU · Chat-GGUF");
        click(cx, "policy-saver");
        settings.read_with(cx, |view, _| {
            let chat = &view.draft.chat;
            let preview = view.chat_choices().unwrap().resolve(PowerSaver, chat);
            assert_eq!(preview.profile.unwrap().device(), ChatDevice::Cpu);
            assert!(chat.gpu.model.is_none() && chat.cpu.model.is_none());
        });
        click(cx, "settings-save");
        assert_eq!(route(cx), "GPU · Chat-GGUF");
        let saved = AppConfig::load(&path).unwrap();
        assert_eq!(saved.chat.routing_preference, Some(PowerSaver));
        assert!(saved.lemonade.hardware_profile_initialized);
        assert_eq!(
            saved.models.default_gpu_runtime,
            GpuRuntimePreference::Vendor
        );
    }
    // Use the same saved profile with a separate disposable graph.
    let restart = temp.path().join("restarted.toml");
    std::fs::copy(&path, &restart).unwrap();
    let (app, settings, cx) = open_existing(cx, &server, &restart);
    settings.read_with(cx, |view, _| {
        assert_eq!(view.chooser.session_mode, Some(PowerSaver));
        assert!(!view.chooser.restart_pending);
        assert_eq!(
            view.chooser.session_route.as_deref(),
            Some("CPU · Chat-GGUF")
        );
    });
    click(cx, "policy-legacy");
    click(cx, "settings-save");
    assert_eq!(
        AppConfig::load(&restart).unwrap().chat.routing_preference,
        None
    );
    app.read_with(cx, |app, cx| {
        assert_eq!(
            app.state.app_config.chat.routing_preference,
            Some(PowerSaver)
        );
        assert_eq!(
            app.chat_panel.read(cx).selected_chat_route().as_deref(),
            Some("CPU · Chat-GGUF")
        );
    });
}

#[gpui::test]
fn retrieval_opt_in_stays_staged_across_saves_and_rolls_back_without_discovery(
    cx: &mut TestAppContext,
) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    server.respond(
        "/v1/load",
        Some(serde_json::json!({
            "status":"success", "model_name":"ggml-org/embeddinggemma-300M-GGUF",
            "recipe":"llamacpp", "checkpoint":"ggml-org/embeddinggemma-300M-GGUF:Q8_0"
        })),
    );
    let probe = |model: &str| {
        server.respond(
            "/v1/embeddings",
            Some(serde_json::json!({
                "object":"list","model":model,
                "data":[{"object":"embedding","index":0,"embedding":vec![0.1_f32;768]}],
                "usage":{"prompt_tokens":1,"total_tokens":1}
            })),
        )
    };
    probe("ggml-org/embeddinggemma-300M-GGUF");
    std::fs::write(
        &path,
        r#"[chat]
routing_preference = "performance"
alpha = 1.0
[embedding]
high_quality_embedding = true
gpu_weight = 15 # keep
[embedding.standard]
llamacpp_device = "cpu"
[embedding.high_quality]
llamacpp_device = "gpu"
[reranking]
llamacpp_device = "disabled"
[models]
default_gpu_runtime = "vulkan"
"#,
    )
    .unwrap();
    {
        let (app, settings, cx) = open_existing(cx, &server, &path);
        let initial_probes = server.request_count("/v1/embeddings");
        assert!(initial_probes > 0, "chat-only must retain Legacy retrieval");
        click(cx, "policy-retrieval");
        for (id, mode) in [
            ("policy-performance", Performance),
            ("policy-saver", PowerSaver),
        ] {
            click(cx, id);
            click(cx, "settings-save");
            let saved = AppConfig::load(&path).unwrap();
            assert_eq!(saved.chat.retrieval_preference(), Some(mode));
            assert_eq!(
                saved.models.default_gpu_runtime,
                GpuRuntimePreference::Vulkan
            );
            assert!(
                std::fs::read_to_string(&path)
                    .unwrap()
                    .contains("gpu_weight = 15 # keep")
            );
            settings.read_with(cx, |view, _| {
                assert!(!view.is_dirty() && view.chooser.restart_pending);
                assert!(!view.chooser.session_retrieval);
                assert!(view.retrieval_status.is_none());
            });
            app.read_with(cx, |app, _| {
                assert_eq!(app.state.app_config.chat.retrieval_preference(), None);
                assert!(app.state.inference_queue.as_ref().unwrap().has_embedding());
            });
            assert_eq!(server.request_count("/v1/embeddings"), initial_probes);
        }
    }

    let restart = tmp.path().join("restart.toml");
    std::fs::copy(&path, &restart).unwrap();
    probe("unrelated-model");
    let before = server.request_count("/v1/embeddings");
    let (app, settings, cx) = open_existing(cx, &server, &restart);
    assert_eq!(server.request_count("/v1/embeddings"), before + 1);
    settings.read_with(cx, |view, _| {
        assert!(view.chooser.session_retrieval);
        let status = view.retrieval_status.as_ref().unwrap();
        assert!(status.contains("HQ indexing and search: GPU deferred in Power saver"));
        assert!(status.contains("Reranking: disabled"));
        assert!(status.contains("Keyword search"));
    });
    // An unrelated probe cannot prove a space. Best Match must still find
    // authored text even with the slider at the semantic-only endpoint.
    let (panel, graph) = app.read_with(cx, |app, _| {
        (app.search_panel.clone(), app.state.graph.clone())
    });
    let id = u_forge_core::ObjectBuilder::character("Hardin".into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(id, "Seldon Vault".into(), u_forge_core::ChunkType::UserNote)
        .unwrap();
    panel.update(cx, |panel, cx| panel.submit_test_query("Vault", cx));
    cx.run_until_parked();
    assert!(panel.read_with(cx, |panel, _| panel.has_test_result(id)));
    assert_eq!(server.request_count("/v1/embeddings"), before + 1);
    app.update(cx, |app, _| app.state.lemonade_catalog = None);
    settings.update(cx, |view, cx| view.set_chat_catalog(None, cx));
    click(cx, "policy-retrieval");
    click(cx, "settings-save");
    let reverted = AppConfig::load(&restart).unwrap();
    assert_eq!(reverted.chat.routing_preference, Some(PowerSaver));
    assert!(!reverted.chat.route_retrieval);
    assert!(
        !std::fs::read_to_string(&restart)
            .unwrap()
            .contains("route_retrieval")
    );
    app.read_with(cx, |app, _| {
        assert_eq!(
            app.state.app_config.chat.retrieval_preference(),
            Some(PowerSaver)
        );
        assert!(!app.state.inference_queue.as_ref().unwrap().has_embedding());
    });
}

#[gpui::test]
fn stale_retrieval_toggle_is_rejected_and_legacy_clears_the_extension(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    click(cx, "policy-retrieval");
    assert!(!settings.read_with(cx, |view, _| view.is_dirty()));
    click(cx, "policy-performance");
    click(cx, "policy-retrieval");
    click(cx, "policy-legacy");
    assert!(!settings.read_with(cx, |view, _| view.draft.chat.route_retrieval));
    click(cx, "policy-saver");
    click(cx, "settings-save");
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.chat.routing_preference, Some(PowerSaver));
    assert!(!saved.chat.route_retrieval);
    click(cx, "policy-retrieval");
    app.update(cx, |app, _| app.state.lemonade_catalog = None);
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |view, _| view.is_dirty()
        && view.status.as_ref().unwrap().contains("expired")));
    assert!(!AppConfig::load(&path).unwrap().chat.route_retrieval);
}

#[gpui::test]
fn policy_rejects_stale_catalog_and_external_mode_change(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    let before = std::fs::read(&path).unwrap();
    click(cx, "policy-saver");
    app.update(cx, |app, _| {
        app.state
            .lemonade_catalog
            .as_mut()
            .unwrap()
            .backends
            .clear()
    });
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |s, _| s.is_dirty()
        && s.status.as_deref().unwrap().contains("expired")));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    click(cx, "refresh-chat-profiles");
    let disk = AppConfig::load(&path).unwrap();
    let mut newer = disk.clone();
    newer.chat.routing_preference = Some(Performance);
    disk.persist_settings(&newer).unwrap();
    let before = std::fs::read(&path).unwrap();
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |s, _| s.is_dirty()
        && s.status.as_deref().unwrap().contains("changed on disk")));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[gpui::test]
fn active_run_rejects_profile_save(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    click(cx, "chat-performance");
    let before = std::fs::read(&path).unwrap();
    let panel = app.read_with(cx, |app, _| app.chat_panel.clone());
    let completion = cx.update(|_, cx| {
        let completion = panel.update(cx, |panel, cx| {
            let completion = panel.send_cpu_test_message("test", cx);
            assert!(panel.has_active_run());
            completion
        });
        settings.update(cx, |_, cx| cx.emit(SettingsSaveRequested));
        completion
    });
    // Save has run synchronously. Cancel and join the real producer before
    // polling its GPUI observer: Tokio must never wake the test scheduler.
    panel.update(cx, |panel, cx| panel.shutdown_run(cx));
    assert!(completion.peek().is_some());
    cx.run_until_parked();
    assert!(!panel.read_with(cx, |panel, _| panel.has_active_run()));
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(settings.read_with(cx, |s, _| s.is_dirty()
        && s.status.as_deref().unwrap().contains("active chat")));
}
