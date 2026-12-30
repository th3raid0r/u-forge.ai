use super::*;
use crate::{AppView, startup::StartupTimeline, startup_tests::FakeLemonade};
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use std::sync::Arc;
use u_forge_core::{KnowledgeGraph, config::SamplingOverrides, lemonade::catalog::LogicalModelId};

fn sampling_id(id: &str) -> LogicalModelId {
    serde_json::from_value(serde_json::json!(id)).unwrap()
}

fn chat_id() -> LogicalModelId {
    sampling_id("registration:Chat-GGUF")
}

fn sample(temperature: f32, top_p: Option<f32>) -> SamplingOverrides {
    SamplingOverrides {
        temperature: Some(temperature),
        top_p,
        ..Default::default()
    }
}

fn seed_sampling(path: &std::path::Path, top_p: Option<f32>) {
    let app = AppConfig::load(path).unwrap();
    let mut pair = app.backend_profiles();
    pair.sampling.set(chat_id(), false, sample(0.25, top_p));
    app.persist_backend_profiles(&pair).unwrap();
}

mod carry_over;
mod inventory;
use inventory::{pin_model, press};
const GEMMA: &str = "backend-Chat-registration:Gemma-4-E4B-it-GGUF";
const GEMMA_FILE: &str = "artifact-Chat-registration:Gemma-4-E4B-it-GGUF-Gemma-4-E4B-it-GGUF";

#[cfg(target_os = "linux")]
impl SettingsView {
    pub(crate) fn save_test_profile(&mut self, config: &AppConfig, cx: &mut Context<Self>) {
        self.draft.embedding = config.embedding.clone();
        self.draft.lemonade.max_loaded_models = config.lemonade.max_loaded_models;
        self.draft.chat.response_reserve = config.chat.response_reserve;
        self.mark_dirty(cx);
        cx.emit(SettingsSaveRequested);
    }
}

use crate::ui::click_control;

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn graph_only_settings_offer_no_model_and_can_release_imported_pins(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let (settings, cx) = cx.add_window_view(|_, cx| {
        let mut config = AppConfig::default();
        config.chat.preferred_device = ChatDevice::Cpu;
        config.chat.cpu.model = Some("keep".into());
        config.chat.gpu.model = Some("old".into());
        let mut settings = SettingsView::new(config, None, cx);
        settings.chooser.advanced_details = true;
        settings
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    for id in ["chat-model-0", "chat-exact"] {
        assert!(cx.debug_bounds(id).is_none());
    }
    press(cx, "release-Performance-Chat(Cpu)");
    press(cx, "release-Performance-Chat(Gpu)");
    click_control(cx, "Performance: release Cpu constraint");
    settings.read_with(cx, |view, _| {
        assert!(view.is_dirty());
        assert_eq!(view.draft.chat.preferred_device, ChatDevice::Auto);
        assert!(view.draft.chat.gpu.model.is_none());
        assert!(view.draft.chat.cpu.model.is_none());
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
    open_with_connection(cx, server.connection(), path)
}

fn open_with_connection<'a>(
    cx: &'a mut TestAppContext,
    connection: Arc<u_forge_core::lemonade::LemonadeConnection>,
    path: &std::path::Path,
) -> (
    Entity<AppView>,
    Entity<SettingsView>,
    &'a mut VisualTestContext,
) {
    let (app, settings, cx) = open_portable(cx, connection, path);
    // Exercise the same picker with advanced details expanded.
    click(cx, "advanced-details");
    (app, settings, cx)
}

fn open_portable<'a>(
    cx: &'a mut TestAppContext,
    connection: Arc<u_forge_core::lemonade::LemonadeConnection>,
    path: &std::path::Path,
) -> (
    Entity<AppView>,
    Entity<SettingsView>,
    &'a mut VisualTestContext,
) {
    cx.update(UiTheme::init);
    let mut config = AppConfig::load(path).unwrap();
    config.storage.db_path = path.with_extension("db");
    open_config(cx, connection, config)
}

fn open_config(
    cx: &mut TestAppContext,
    connection: Arc<u_forge_core::lemonade::LemonadeConnection>,
    config: AppConfig,
) -> (
    Entity<AppView>,
    Entity<SettingsView>,
    &mut VisualTestContext,
) {
    let timeline = StartupTimeline::default();
    let prepared = crate::startup::prepare_app(&config, &timeline).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let app = cx.new(|cx| {
        AppView::new_profiled(
            prepared.snapshot,
            prepared.graph,
            prepared.schema_manager,
            config.data.import_file.clone(),
            config.data.schema_dir.clone(),
            Arc::new(config),
            Arc::new(runtime),
            timeline,
            Some(connection),
            cx,
        )
    });
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(app.clone(), window, cx));
    cx.run_until_parked();
    let settings = cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.world_setup = None;
            app.open_backend_settings(window, cx);
            app.settings_view.clone().unwrap()
        })
    });
    cx.run_until_parked();
    (app, settings, cx)
}

fn continue_offline(app: &Entity<AppView>, cx: &mut VisualTestContext) {
    let setup = app.read_with(cx, |app, _| app.setup_panel.clone());
    setup.update(cx, |_, cx| {
        cx.emit(crate::setup_panel::SetupClosed::ContinueOffline)
    });
}

fn open_initial_import(
    app: &Entity<AppView>,
    cx: &mut VisualTestContext,
) -> Entity<crate::world_setup::WorldSetupModal> {
    continue_offline(app, cx);
    cx.run_until_parked();
    crate::ui::click_control(cx, "Import Schema/Universe");
    app.read_with(cx, |app, _| app.world_setup.clone().unwrap())
}

fn world_schema(temp: &tempfile::TempDir) -> std::path::PathBuf {
    let dir = temp.path().join("schemas");
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        dir.join("character.json"),
        r#"{"name":"add_character","description":"Character","properties":{"name":{"type":"string","required":true}}}"#,
    )
    .unwrap();
    dir
}

fn world_data(temp: &tempfile::TempDir) -> std::path::PathBuf {
    let import = temp.path().join("world.jsonl");
    std::fs::write(
        &import,
        r#"{"entitytype":"node","id":"source-1","nodetype":"character","properties":{"name":"Hardin"}}"#,
    )
    .unwrap();
    import
}

#[gpui::test]
fn first_run_settings_font_save_keeps_world_paths(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    let modal = open_initial_import(&app, cx);
    let schema = world_schema(&temp);
    let import = world_data(&temp);
    modal.update(cx, |_, cx| {
        cx.emit(crate::world_setup::WorldCreateRequested {
            schema_dir: schema.clone(),
            data_file: Some(import.clone()),
        })
    });
    assert_eq!(AppConfig::load(&path).unwrap().data.schema_dir, schema);
    cx.run_until_parked();
    crate::ui::click_control(cx, "Open universe");
    app.read_with(cx, |app, _| {
        assert!(app.state.schema_loaded && app.world_setup.is_none());
        assert_eq!(app.state.graph.get_stats().unwrap().node_count, 1);
    });
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    settings.update(cx, |view, cx| {
        view.draft.ui.font_size = 19.0;
        view.mark_dirty(cx);
        cx.emit(SettingsSaveRequested);
    });
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.ui.font_size, 19.0);
    assert_eq!(saved.data.schema_dir, schema);
    assert_eq!(saved.data.import_file, import);
    settings.read_with(cx, |view, cx| {
        assert_eq!(view.schema_dir.read(cx).value(cx), schema.to_str().unwrap());
        assert_eq!(
            view.import_file.read(cx).value(cx),
            import.to_str().unwrap()
        );
    });
    app.read_with(cx, |app, _| {
        assert_eq!(app.state.schema_dir, schema);
        assert_eq!(app.state.data_file, import);
    });
}

#[gpui::test]
fn first_run_rejected_bootstrap_keeps_saved_and_draft_paths(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    let modal = open_initial_import(&app, cx);
    let before = std::fs::read(&path).unwrap();
    let saved = AppConfig::load(&path).unwrap().data;
    let graph = app.read_with(cx, |app, _| app.state.graph.clone());
    let active = graph.ontology();
    let import = world_data(&temp);
    let mut assert_rejected = |dir| {
        modal.update(cx, |_, cx| {
            cx.emit(crate::world_setup::WorldCreateRequested {
                schema_dir: dir,
                data_file: Some(import.clone()),
            })
        });
        cx.run_until_parked();
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(Arc::ptr_eq(&active, &graph.ontology()));
        settings.read_with(cx, |view, _| {
            assert_eq!(view.draft.data.schema_dir, saved.schema_dir);
            assert_eq!(view.draft.data.import_file, saved.import_file);
        });
    };
    assert_rejected(temp.path().join("missing"));
    // Even a valid directory cannot bootstrap over existing facts.
    u_forge_core::ObjectBuilder::character("Salvor".into())
        .add_to_graph(&graph)
        .unwrap();
    assert_rejected(world_schema(&temp));
}

#[gpui::test]
fn first_run_reopen_after_activation_allows_data_only_retry(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let schema = world_schema(&temp);
    let import = world_data(&temp);
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized = true\n").unwrap();
    let mut config = AppConfig::load(&path).unwrap();
    config.data.schema_dir = schema.clone();
    config.data.import_file = import.clone();
    config.persist_settings(&config).unwrap();
    // Stop at the actual commit boundary, before the separate data phase.
    {
        let graph = KnowledgeGraph::new(path.with_extension("db")).unwrap();
        let definition = u_forge_core::SchemaIngestion::load_schemas_from_directory(
            schema,
            "imported_schemas",
            "1.0.0",
        )
        .unwrap();
        let preview = graph.preview_imported_schemas(definition).unwrap();
        assert!(preview.is_bootstrap());
        graph
            .activate_schemas(&preview, &u_forge_core::queue::CancellationToken::new())
            .unwrap();
    }
    let server = FakeLemonade::configured();
    let (app, _, cx) = open_existing(cx, &server, &path);
    continue_offline(&app, cx);
    let graph = app.read_with(cx, |app, _| {
        assert!(app.state.schema_loaded && app.world_setup.is_none());
        assert_eq!(app.state.data_file, import);
        app.state.graph.clone()
    });
    assert_eq!(graph.get_stats().unwrap().node_count, 0);
    let active = graph.ontology();
    app.update(cx, |app, cx| app.do_import_data(cx));
    cx.run_until_parked();
    assert_eq!(graph.get_stats().unwrap().node_count, 1);
    assert!(Arc::ptr_eq(&active, &graph.ontology()));
}

#[gpui::test]
fn live_save_rebases_world_paths_and_rejects_a_revoked_activation(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = Arc::new(cpu_gpu_server());
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized = true\n").unwrap();
    let (app, settings, cx) = open_existing(cx, &server, &path);
    let (panel, search, graph) = app.read_with(cx, |app, _| {
        (
            app.chat_panel.clone(),
            app.search_panel.clone(),
            app.state.graph.clone(),
        )
    });
    let id = u_forge_core::ObjectBuilder::character("Hardin".into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(id, "Seldon Vault".into(), u_forge_core::ChunkType::UserNote)
        .unwrap();
    let schema = world_schema(&temp);
    let initial = settings.read_with(cx, |s, _| {
        s.chooser
            .catalog
            .as_ref()
            .unwrap()
            .topology()
            .snapshot_started_at()
    });
    let revoke = server.clone();
    let _watch = app.update(cx, |_, cx| {
        let mut once = true;
        cx.observe(&settings, move |app, settings, cx| {
            let view = settings.read(cx);
            if once
                && view.chooser.live_pending
                && view
                    .chooser
                    .catalog
                    .as_ref()
                    .is_some_and(|c| c.topology().snapshot_started_at() > initial)
            {
                once = false;
                // The first activation has its private snapshot. Revoke its
                // registration before GPUI can publish the completed build.
                revoke.respond("/v1/models", Some(serde_json::json!({"data":[]})));
                let catalog = app
                    .state
                    .tokio_rt
                    .block_on(LemonadeServerCatalog::discover_with_connection(
                        app.state.lemonade_connection.clone().unwrap(),
                    ))
                    .unwrap();
                app.publish_catalog(catalog, cx);
            }
        })
    });
    click(cx, "policy-saver");
    search.update(cx, |p, cx| p.submit_test_query("Vault", cx));
    settings.update(cx, |_, cx| cx.emit(SettingsSaveRequested));
    assert!(settings.read_with(cx, |s, _| s.chooser.live_pending));
    // Hardin already exists. Change the path through Application Settings,
    // not first-run setup, without draining the pending search or discovery.
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    let field = settings.read_with(cx, |s, _| s.schema_dir.clone());
    // This tab has not painted yet; use the fixture window without
    // draining discovery or relying on the entity's last render.
    cx.update(|window, cx| {
        field.update(cx, |field, cx| {
            field.set_content("", cx);
            field.insert_at_cursor(schema.to_str().unwrap(), window, cx);
        })
    });
    settings.update(cx, |_, cx| cx.emit(SettingsSaveRequested));
    assert_eq!(AppConfig::load(&path).unwrap().data.schema_dir, schema);
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_backend_settings(window, cx)));
    assert!(settings.read_with(cx, |s, _| s.chooser.live_pending));
    // Supersede the first discovery before driving its GPUI completion.
    // Same mode, explicit pin: only this revision may reach activation.
    settings.update(cx, |s, cx| {
        s.draft.chat.preferred_device = ChatDevice::Cpu;
        s.draft.chat.cpu.model = Some("Chat-GGUF".into());
        s.mark_dirty(cx);
        cx.emit(SettingsSaveRequested);
    });
    cx.run_until_parked();
    assert!(!search.read_with(cx, |p, _| p.has_test_result(id)));
    assert!(panel.read_with(cx, |p, _| p.selected_chat_route().is_none()));
    assert!(settings.read_with(cx, |s, _| !s.chooser.live_pending
        && s.chooser.session_mode == Some(PowerSaver)));
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.data.schema_dir, schema);
    assert_eq!(saved.chat.mode(), PowerSaver);
    assert_eq!(saved.chat.cpu.model.as_deref(), Some("Chat-GGUF"));
    app.read_with(cx, |app, _| {
        assert_eq!(app.state.app_config.data.schema_dir, schema);
        assert!(
            app.state
                .lemonade_catalog
                .as_ref()
                .unwrap()
                .models
                .is_empty()
        );
    });
    search.update(cx, |p, cx| p.submit_test_query("Vault", cx));
    cx.run_until_parked();
    assert!(search.read_with(cx, |p, _| p.has_test_result(id)));
}

#[gpui::test]
fn first_run_settings_conflict_requires_resolving_the_draft(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    let draft = temp.path().join("draft");
    settings.update(cx, |view, cx| {
        view.draft.data.schema_dir = draft.clone();
        view.draft.ui.font_size = 19.0;
        view.mark_dirty(cx);
    });
    let modal = open_initial_import(&app, cx);
    let before = std::fs::read(&path).unwrap();
    let schema = world_schema(&temp);
    modal.update(cx, |_, cx| {
        cx.emit(crate::world_setup::WorldCreateRequested {
            schema_dir: schema,
            data_file: None,
        })
    });
    assert_eq!(std::fs::read(&path).unwrap(), before);
    settings.read_with(cx, |view, _| {
        assert_eq!(view.draft.data.schema_dir, draft);
        assert_eq!(view.draft.ui.font_size, 19.0);
        assert!(view.is_dirty());
    });
}

#[gpui::test]
fn assistant_turns_switch_between_automatic_and_explicit_on_save(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    cx.run_until_parked();
    let auto = ChatConfig::default_max_tool_turns();
    click_control(cx, "Tool turns: Automatic");
    click_control(cx, "Increase Model calls including answer");
    settings.read_with(cx, |view, _| assert_eq!(view.draft.chat.max_tool_turns, 25));
    app.read_with(cx, |app, _| {
        assert_eq!(app.state.app_config.chat.max_tool_turns, auto)
    });
    click_control(cx, "Save");
    assert_eq!(AppConfig::load(&path).unwrap().chat.max_tool_turns, 25);
    click_control(cx, "Tool turns: Limited");
    click_control(cx, "Save");
    assert_eq!(AppConfig::load(&path).unwrap().chat.max_tool_turns, auto);
    app.read_with(cx, |app, _| {
        assert_eq!(app.state.app_config.chat.max_tool_turns, auto)
    });
}

#[gpui::test]
fn assistant_mode_applies_on_save(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    cx.run_until_parked();
    for (label, mode) in [
        ("Chat", AssistantMode::Chat),
        ("Tool", AssistantMode::Tool),
        ("Code", AssistantMode::Code),
        ("Hybrid", AssistantMode::Hybrid),
    ] {
        click_control(cx, &format!("Assistant mode: {label}"));
        settings.read_with(cx, |view, _| {
            assert_eq!(view.draft.chat.assistant_mode, mode)
        });
        app.read_with(cx, |app, cx| {
            assert_ne!(app.chat_panel.read(cx).assistant_mode, mode);
        });
        click_control(cx, "Save");
        assert_eq!(AppConfig::load(&path).unwrap().chat.assistant_mode, mode);
        app.read_with(cx, |app, cx| {
            assert_eq!(app.chat_panel.read(cx).assistant_mode, mode);
            assert_eq!(app.state.app_config.chat.assistant_mode, mode);
        });
        settings.read_with(cx, |view, _| {
            let status = view.status.as_deref().unwrap();
            assert!(status.contains("next turn"));
            assert!(!status.contains("Restart"));
        });
    }
}

#[gpui::test]
fn preview_apply_and_save_reopen_the_logical_preference(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    assert!(cx.debug_bounds("chat-exact").is_none());
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    pin_model(cx, GEMMA);
    settings.read_with(cx, |view, _| {
        assert!(view.is_dirty());
        assert_eq!(
            view.draft.chat_picker().chat.unwrap().as_str(),
            "registration:Gemma-4-E4B-it-GGUF"
        );
        assert_eq!(view.chooser.saved.cpu.model.as_deref(), Some("previous"));
    });
    assert_eq!(
        AppConfig::load(&path).unwrap().chat.cpu.model.as_deref(),
        Some("previous")
    );
    click(cx, "settings-save");
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    let restarted = AppConfig::load(&path).unwrap();
    assert_eq!(
        restarted.chat_picker().chat.unwrap().as_str(),
        "registration:Gemma-4-E4B-it-GGUF"
    );
    assert_eq!(restarted.chat.cpu.model.as_deref(), Some("previous"));
    assert_eq!(
        restarted.chat.sampling.legacy[0].values.temperature,
        Some(0.4)
    );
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
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized = false\n").unwrap();
    let server = FakeLemonade::configured();
    server.respond("/v1/system-info", None);
    let (app, settings, cx) = open_existing(cx, &server, &path);
    assert!(settings.read_with(cx, |s, _| s.chat_choices().is_none()));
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
    pin_model(cx, GEMMA);
    press(cx, GEMMA);
    click_control(cx, "CPU");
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
        assert_eq!(view.draft.chat.preferred_device, ChatDevice::Auto);
        assert_eq!(
            view.draft.models.default_gpu_runtime,
            GpuRuntimePreference::Vendor
        );
        let mut startup = view.draft.clone();
        // #229 never reseeds a projected pair. A fresh flat launch would initialize.
        assert!(
            AppConfig::load(&path)
                .unwrap()
                .initialize_hardware_profile(catalog)
        );
        assert!(!startup.initialize_hardware_profile(catalog));
        assert_eq!(
            startup.models.default_gpu_runtime,
            GpuRuntimePreference::Vendor
        );
        let picker = ModelSelector::new(catalog, &startup.models, &startup.embedding)
            .chat_picker_models(&startup.chat.preferred_device);
        assert_eq!(picker[0].backend.as_deref(), Some("cuda"));
        assert_eq!(picker[0].model_id, "Gemma-4-E4B-it-GGUF");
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
    // An updatable backend is provisionable. Remove CPU evidence entirely:
    // the file should stay listed but the CPU override must fail validation.
    server.respond(
        "/v1/system-info",
        Some(serde_json::json!({
            "devices": {"nvidia_gpu": [{"available": true}]},
            "recipes": {"llamacpp": {"backends": {
                "cuda": {"state": "installed", "devices": ["nvidia_gpu"]}
            }}}
        })),
    );
    click(cx, "refresh-chat-profiles");
    assert!(cx.debug_bounds(GEMMA).is_some());
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |view, _| view.is_dirty()
        && view.status.as_deref().unwrap().contains("expired")));
    assert_eq!(std::fs::read(&path).unwrap(), before);

    recover("installed");
    click(cx, "refresh-chat-profiles");
    click(cx, "settings-save");
    let saved = AppConfig::load(&path).unwrap();
    assert!(!saved.lemonade.hardware_profile_initialized);
    assert_eq!(
        saved.models.default_gpu_runtime,
        GpuRuntimePreference::Vendor
    );
    assert_eq!(
        saved.chat_picker().backends.values().next(),
        Some(&u_forge_core::config::ChatBackend::Cpu)
    );

    // Live discovery cannot write defaults; Application saves retain the profile.
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    settings.update(cx, |view, cx| {
        view.draft.ui.font_size = 21.0;
        view.mark_dirty(cx);
    });
    cx.run_until_parked();
    click(cx, "settings-save");
    assert!(!settings.read_with(cx, |view, _| view.is_dirty()));
    let edited = AppConfig::load(&path).unwrap();
    assert_eq!(edited.ui.font_size, 21.0);
    assert!(!edited.lemonade.hardware_profile_initialized);
    assert_eq!(
        edited.models.default_gpu_runtime,
        GpuRuntimePreference::Vendor
    );
    assert_eq!(edited.chat_picker(), saved.chat_picker());
}

#[gpui::test]
fn assistant_model_control_opens_backend_without_switching_the_session(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    std::fs::write(
        &path,
        "[lemonade]\nhardware_profile_initialized=true\n[chat.gpu]\nmodel='old'\n",
    )
    .unwrap();
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    pair.picker_mut(pair.active).lineup.clear();
    config.persist_backend_profiles(&pair).unwrap();
    let (app, settings, cx) = open_existing(cx, &server, &path);
    let before = std::fs::read(&path).unwrap();
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    cx.run_until_parked();
    assert!(!settings.read_with(cx, |s, _| s.backend));
    app.update(cx, |app, cx| {
        use crate::panel_contracts::PanelId;
        app.dock_state.activate_panel(PanelId::Assistant);
        app.dock_state.toggle_zoom(PanelId::Assistant);
        app.sync_dock_presentational_state(cx);
        cx.notify();
    });
    cx.run_until_parked();
    let model = cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .into_iter()
            .find(|el| el.label().is_some_and(|name| name.starts_with("Model: ")))
            .unwrap()
    });
    cx.simulate_click(model.bounds().center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(app.read_with(cx, |app, _| app.dock_state.zoomed_panel().is_none()));
    assert!(settings.read_with(cx, |s, _| s.backend && !s.is_dirty()));
    assert!(cx.debug_bounds("policy-performance").is_some());
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[gpui::test]
fn workspace_tabs_share_one_draft_without_cross_saving_or_provisioning(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    app.update(cx, |app, _| app.state.schema_loaded = true);
    let graph = app.read_with(cx, |app, _| app.graph_canvas.clone());
    let initial = std::fs::read(&path).unwrap();
    click(cx, "policy-saver");
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("policy-saver").is_none());
    settings.update(cx, |s, cx| {
        s.draft.ui.font_size = 22.;
        s.mark_dirty(cx);
    });
    cx.run_until_parked();
    click_control(cx, "Backend Settings");
    assert!(settings.read_with(cx, |s, _| s.dirty_for(false) && s.dirty_for(true)));
    assert_eq!(std::fs::read(&path).unwrap(), initial);
    click(cx, "settings-save");
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.chat.mode(), PowerSaver);
    assert_ne!(saved.ui.font_size, 22.);
    click_control(cx, "Settings");
    assert!(settings.read_with(cx, |s, _| s.is_dirty() && s.draft.ui.font_size == 22.));
    click(cx, "settings-save");
    let reads = server.request_count("/v1/downloads");
    click_control(cx, "Backend Settings");
    assert_eq!(server.request_count("/v1/downloads"), reads + 1);
    assert_eq!(server.request_count("/v1/downloads/control"), 0);
    assert!(cx.debug_bounds("backend-service").is_some());
    assert!(cx.debug_bounds("backend-setup").is_none());
    assert!(cx.debug_bounds("chat-device").is_none());
    pin_model(cx, GEMMA);
    assert!(settings.read_with(cx, |s, _| s.is_dirty()
        && s.draft.chat_picker().chat.is_some()));
    cx.update(|window, cx| app.update(cx, |app, cx| app.request_close_settings(window, cx)));
    cx.run_until_parked();
    click_control(cx, "Discard");
    cx.run_until_parked();
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_backend_settings(window, cx)));
    assert!(settings.read_with(cx, |s, _| !s.is_dirty()
        && s.draft.chat_picker().chat.is_none()));
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.ui.font_size, 22.);
    assert_eq!(saved.chat.mode(), PowerSaver);
    assert_eq!(server.request_count("/v1/pull"), 0);
    assert_eq!(server.request_count("/v1/install"), 0);
    assert_eq!(app.read_with(cx, |app, _| app.graph_canvas.clone()), graph);
}

#[gpui::test]
fn reapplying_the_saved_choice_cannot_block_unrelated_edits(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    pin_model(cx, GEMMA);
    click(cx, "settings-save");
    pin_model(cx, GEMMA);
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    settings.update(cx, |view, cx| {
        view.draft.ui.font_size = 21.0;
        view.mark_dirty(cx);
    });
    cx.run_until_parked();

    app.update(cx, |app, _| app.state.lemonade_catalog = None);
    settings.update(cx, |view, cx| view.set_chat_catalog(None, cx));
    click(cx, "settings-save");
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.ui.font_size, 21.0);
    assert_eq!(
        saved.chat_picker().chat.unwrap().as_str(),
        "registration:Gemma-4-E4B-it-GGUF"
    );
}

fn expire_inventory(
    app: &Entity<AppView>,
    settings: &Entity<SettingsView>,
    cx: &mut VisualTestContext,
) {
    // Age both copies while the rendered selection buttons are still visible.
    app.update(cx, |app, _| {
        app.state
            .lemonade_catalog
            .as_mut()
            .unwrap()
            .topology_observation
            .expire_for_test();
    });
    settings.update(cx, |view, _| {
        view.chooser
            .catalog
            .as_mut()
            .unwrap()
            .topology_observation
            .expire_for_test();
    });
}

#[gpui::test]
fn selecting_after_inventory_expiry_rechecks_without_manual_refresh(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    let reads = server.request_count("/v1/models?show_all=true");
    expire_inventory(&app, &settings, cx);
    pin_model(cx, GEMMA);
    let picked = settings.read_with(cx, |view, _| view.draft.chat_picker());
    assert!(picked.chat.is_some());
    assert_eq!(server.request_count("/v1/models?show_all=true"), reads + 1);
    assert!(cx.debug_bounds("chat-missing").is_none());
    assert!(cx.debug_bounds(GEMMA).is_some());
    expire_inventory(&app, &settings, cx);
    click(cx, "policy-saver");
    assert_eq!(server.request_count("/v1/models?show_all=true"), reads + 2);
    assert!(cx.debug_bounds(GEMMA).is_some());
    click(cx, "policy-performance");
    assert_eq!(
        settings.read_with(cx, |view, _| view.draft.chat_picker()),
        picked
    );
    click(cx, "settings-save");
    assert_eq!(AppConfig::load(&path).unwrap().chat_picker(), picked);
    assert!(cx.debug_bounds("chat-missing").is_none());
}

#[gpui::test]
fn idle_backend_menu_rechecks_without_a_draft_edit(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    let reads = server.request_count("/v1/models?show_all=true");
    expire_inventory(&app, &settings, cx);
    press(cx, GEMMA);
    assert_eq!(server.request_count("/v1/models?show_all=true"), reads + 1);
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    click_control(cx, "CPU");
    assert!(settings.read_with(cx, |s, _| {
        s.draft
            .chat_picker()
            .backends
            .values()
            .any(|b| *b == u_forge_core::config::ChatBackend::Cpu)
    }));
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn stale_edit_keeps_grouped_rows_until_the_refresh_completes(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    expire_inventory(&app, &settings, cx);
    settings.update(cx, |s, cx| s.switch_profile(PowerSaver, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(settings.read_with(cx, |s, _| s.chooser.refreshing
        && s.chat_choices().is_none()));
    assert!(cx.debug_bounds(GEMMA).is_some());
    assert!(cx.debug_bounds(GEMMA_FILE).is_some());
    cx.run_until_parked();
    assert!(settings.read_with(cx, |s, _| !s.chooser.refreshing
        && s.chat_choices().is_some()));
}

#[gpui::test]
fn settings_confirms_inventory_loss_without_flashing_empty_rows(cx: &mut TestAppContext) {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (_app, settings, cx) = open(cx, &server, &path);
    pin_model(cx, GEMMA);
    let draft = settings.read_with(cx, |s, _| s.draft.backend_profiles());
    let reads = || server.request_count("/v1/models?show_all=true");
    for (endpoint, reply) in [
        ("/v1/models", None),
        ("/v1/system-info", None),
        ("/v1/system-info", Some(json!({}))),
        ("/v1/models", Some(json!({"data":[]}))),
    ] {
        let before = reads();
        server.respond_once(endpoint, reply);
        settings.update(cx, |s, cx| s.request_catalog_refresh(cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds(GEMMA).is_some(), "pending {endpoint}");
        assert!(cx.debug_bounds("chat-missing").is_none());
        cx.run_until_parked();
        assert_eq!(reads(), before + 2, "{endpoint}");
        assert!(cx.debug_bounds(GEMMA).is_some());
        assert!(cx.debug_bounds("chat-missing").is_none());
        settings.read_with(cx, |s, _| {
            assert_eq!(s.draft.backend_profiles(), draft);
            assert!(s.is_dirty() && s.chat_choices().is_some());
        });
    }
    let before = reads();
    server.respond("/v1/models", Some(json!({"data":[]})));
    click(cx, "refresh-chat-profiles");
    assert_eq!(reads(), before + 2);
    assert!(cx.debug_bounds("chat-missing").is_some());
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn service_recheck_confirms_a_single_missed_system_info_read(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    let before = server.request_count("/v1/system-info");
    server.respond_once("/v1/system-info", None);
    app.update(cx, |app, cx| app.do_refresh_lemonade_setup(cx));
    cx.run_until_parked();
    assert_eq!(server.request_count("/v1/system-info"), before + 2);
    assert!(settings.read_with(cx, |s, _| s.chat_choices().is_some()));
    assert!(cx.debug_bounds(GEMMA).is_some());
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn expired_save_rechecks_but_never_commits_a_removed_choice(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    let before = std::fs::read(&path).unwrap();
    pin_model(cx, GEMMA);
    let picked = settings.read_with(cx, |view, _| view.draft.backend_profiles());
    // Partial discovery is not proof that the selected target disappeared.
    settings.update(cx, |view, cx| {
        let mut partial = view.chooser.catalog.clone().unwrap();
        partial.backends.clear();
        view.set_chat_catalog(Some(partial), cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-unknown").is_some());
    assert!(cx.debug_bounds("chat-missing").is_none());
    expire_inventory(&app, &settings, cx);
    server.fail_models(true);
    click(cx, "settings-save");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(settings.read_with(cx, |view, _| {
        view.status
            .as_deref()
            .unwrap()
            .contains("Could not refresh")
    }));
    assert!(cx.debug_bounds("chat-unknown").is_some());
    assert!(cx.debug_bounds("chat-missing").is_none());

    server.fail_models(false);
    server.respond("/v1/models", Some(serde_json::json!({"data": []})));
    // Draw the actual tab before giving the async response a chance to land.
    settings.update(cx, |view, cx| view.request_catalog_refresh(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("chat-checking").is_some());
    assert!(cx.debug_bounds("chat-missing").is_none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("chat-missing").is_some());
    assert!(cx.debug_bounds("chat-checking").is_none());
    click(cx, "settings-save");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(settings.read_with(cx, |view, _| view.is_dirty()
        && view.draft.backend_profiles() == picked
        && view.status.as_deref().unwrap().contains("expired")));
}

#[gpui::test]
fn stale_save_and_close_save_leave_draft_open_until_refresh(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    let before = std::fs::read(&path).unwrap();
    pin_model(cx, GEMMA);
    press(cx, GEMMA);
    click_control(cx, "CPU");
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
    cx.update(|window, cx| app.update(cx, |app, cx| app.request_close_settings(window, cx)));
    cx.run_until_parked();
    click_control(cx, "Save Settings");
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
    assert!(cx.debug_bounds(GEMMA).is_some());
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
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_backend_settings(window, cx)));
    cx.run_until_parked();
    assert!(app.read_with(cx, |app, _| {
        app.state
            .lemonade_catalog
            .as_ref()
            .unwrap()
            .models
            .is_empty()
    }));
    assert!(cx.debug_bounds(GEMMA).is_none());
    assert!(cx.debug_bounds("chat-exact").is_none());
    assert!(settings.read_with(cx, |view, _| view.chooser.refreshing));
}

#[gpui::test]
fn late_discovery_cannot_restore_a_removed_chat_model(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    pin_model(cx, GEMMA);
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
    assert!(cx.debug_bounds(GEMMA).is_none());
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |view, _| view.is_dirty()
        && view.status.as_deref().unwrap().contains("expired")));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[gpui::test]
fn failed_live_discovery_retires_both_routes_and_allows_reconnect(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    let panel = app.read_with(cx, |app, _| app.chat_panel.clone());
    // A logical pin doesn't replace imported device restrictions.
    press(cx, "release-Performance-Chat(Gpu)");
    press(cx, "release-Performance-Chat(Cpu)");
    pin_model(cx, GEMMA);
    server.fail_models(true);
    settings.update(cx, |_, cx| cx.emit(SettingsSaveRequested));
    // The saved profile owns the next reconnect.
    assert_eq!(
        AppConfig::load(&path)
            .unwrap()
            .chat_picker()
            .chat
            .unwrap()
            .as_str(),
        "registration:Gemma-4-E4B-it-GGUF"
    );
    assert!(settings.read_with(cx, |s, _| s.chooser.live_pending));
    panel.update(cx, |panel, cx| {
        panel.assert_send_and_retry_blocked(true, cx)
    });
    cx.run_until_parked();
    app.read_with(cx, |view, _| {
        assert!(view.state.inference_queue.is_none());
        assert!(
            view.state
                .retrieval_status
                .as_deref()
                .unwrap()
                .contains("Discovery failed")
        );
        assert_eq!(
            view.state.app_config.chat_picker().chat.unwrap().as_str(),
            "registration:Gemma-4-E4B-it-GGUF"
        );
    });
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
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds(GEMMA).is_some());
    click(cx, "refresh-chat-profiles");
    assert!(cx.debug_bounds(GEMMA).is_none());
    server.fail_models(false);
    click(cx, "refresh-chat-profiles");
    pin_model(cx, GEMMA);
    assert!(settings.read_with(cx, |view, _| view.is_dirty()));
    click(cx, "settings-save");
    assert!(!settings.read_with(cx, |view, _| view.is_dirty()));
    assert_eq!(
        AppConfig::load(&path)
            .unwrap()
            .chat_picker()
            .chat
            .unwrap()
            .as_str(),
        "registration:Gemma-4-E4B-it-GGUF"
    );
}

#[gpui::test]
fn power_profile_execution_details_are_opt_in(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n").unwrap();
    let server = cpu_gpu_server();
    server.respond(
        "/v1/models",
        Some(serde_json::json!({"data": [{
            "id": "Gemma-4-E4B-it-GGUF", "recipe": "llamacpp", "labels": ["chat", "tool-calling"],
            "downloaded": true, "checkpoint": "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M"
        }]})),
    );
    let (_app, settings, cx) = open_portable(cx, server.connection(), &path);
    settings.read_with(cx, |s, _| {
        let preview = s.chat_choices().unwrap().preview(&s.draft.chat);
        assert_eq!(s.preview_name(preview.profile.unwrap()), "gemma-4-E4B-it");
        assert_eq!(s.chooser.session_name.as_deref(), Some("gemma-4-E4B-it"));
        assert_eq!(
            s.chooser.session_route.as_deref(),
            Some("GPU · Gemma-4-E4B-it-GGUF")
        );
        assert_eq!(
            s.chooser.session_details.as_deref(),
            Some("llamacpp / cuda")
        );
    });
    for expanded in [false, true, false] {
        assert!(cx.debug_bounds("backend-Chat-gemma-4-E4B-it").is_some());
        assert!(
            cx.debug_bounds("artifact-Chat-gemma-4-E4B-it-Gemma-4-E4B-it-GGUF")
                .is_some()
        );
        assert!(cx.debug_bounds("lineup-input").is_none());
        assert!(cx.debug_bounds("chat-model-0").is_none());
        for id in ["session-execution", "preview-execution"] {
            assert_eq!(cx.debug_bounds(id).is_some(), expanded, "{id}");
        }
        assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
        click_control(cx, "Advanced: execution details and engines");
    }
}

#[gpui::test]
fn power_profile_is_effective_before_explicit_migration(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n").unwrap();
    let server = FakeLemonade::configured();
    let (_app, settings, cx) = open_portable(cx, server.connection(), &path);
    let selected = |cx: &mut VisualTestContext, mode: ManualRoutingPreference| {
        cx.update(|w, _| {
            gpui::base::test_support::snapshots(w)
                .iter()
                .find(|el| el.label() == Some(mode.label()))
                .unwrap()
                .selected()
        })
    };
    for width in [1440., 900.] {
        cx.simulate_resize(gpui::size(px(width), px(800.)));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(selected(cx, Performance), Some(true));
        assert_eq!(selected(cx, PowerSaver), Some(false));
        let power = cx.debug_bounds("policy-saver").unwrap();
        let gpu = cx.debug_bounds("runtime-vendor").unwrap();
        assert!(power.bottom() < gpu.top());
        settings.read_with(cx, |s, _| {
            assert!(!s.is_dirty());
            assert_eq!(s.draft.chat.routing_preference, None);
        });
    }
    click_control(cx, "Performance");
    settings.read_with(cx, |s, _| {
        assert!(s.is_dirty());
        assert_eq!(s.draft.chat.routing_preference, Some(Performance));
    });
    click_control(cx, "Power saver");
    click_control(cx, "GPU runtime: Vulkan");
    assert_eq!(selected(cx, PowerSaver), Some(true));
    assert_eq!(selected(cx, Performance), Some(false));
    settings.read_with(cx, |s, _| {
        assert_eq!(
            s.draft.models.default_gpu_runtime,
            GpuRuntimePreference::Vulkan
        );
        assert_eq!(s.draft.chat.routing_preference, Some(PowerSaver));
    });
    click_control(cx, "GPU runtime: Vendor");
    assert_eq!(selected(cx, PowerSaver), Some(true));
    assert_eq!(
        AppConfig::load(&path).unwrap().chat.routing_preference,
        None
    );
}

#[gpui::test]
fn policy_save_coalesces_across_cancel_second_save_and_reopen(cx: &mut TestAppContext) {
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
    settings.update(cx, |s, cx| {
        s.draft.chat.response_reserve += 1;
        s.mark_dirty(cx);
    });
    settings.read_with(cx, |view, _| {
        assert!(view.is_dirty());
        assert_eq!(view.draft.chat.routing_preference, Some(Performance));
        assert_eq!(view.draft.chat.preferred_device, ChatDevice::Auto);
        assert_eq!(view.draft.chat.gpu.model.as_deref(), Some("old"));
        assert_eq!(
            view.draft.chat_picker(),
            view.chooser.baseline.picker(Performance)
        );
    });
    let completion = cx.update(|_, cx| {
        let completion = panel.update(cx, |panel, cx| panel.send_cpu_test_message("busy", cx));
        settings.update(cx, |_, cx| cx.emit(SettingsSaveRequested));
        completion
    });
    assert_ne!(std::fs::read(&path).unwrap(), before);
    assert!(settings.read_with(cx, |s, _| !s.is_dirty() && s.chooser.live_pending));
    let before_discovery = server.request_count("/v1/models?show_all=true");
    settings.update(cx, |s, cx| {
        s.switch_profile(PowerSaver, cx);
        cx.emit(SettingsSaveRequested);
    });
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.selected_chat_route()),
        Some(launch.clone())
    );
    assert_eq!(
        app.read_with(cx, |a, _| a.state.app_config.chat.routing_preference),
        None
    );
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.chat.routing_preference, Some(PowerSaver));
    assert_eq!(saved.chat.preferred_device, ChatDevice::Auto);
    assert_eq!(saved.chat.gpu.model, None);
    assert_eq!(
        saved
            .backend_profiles()
            .performance
            .chat
            .gpu
            .model
            .as_deref(),
        Some("old")
    );
    assert_eq!(saved.manual_routing_preference, None);
    panel.update(cx, |panel, cx| {
        panel.shutdown_run(cx);
        cx.notify();
    });
    assert!(completion.peek().is_some());
    cx.run_until_parked();
    assert_eq!(
        server.request_count("/v1/models?show_all=true"),
        before_discovery + 1
    );
    settings.read_with(cx, |s, _| {
        assert!(!s.is_dirty() && !s.chooser.live_pending);
        assert_eq!(s.chooser.session_mode, Some(PowerSaver));
        assert_eq!(s.chooser.session_route.as_ref(), Some(&launch));
    });

    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.request_close_settings(window, cx);
            app.open_backend_settings(window, cx);
        })
    });
    cx.run_until_parked();
    let reopened = app.read_with(cx, |app, _| app.settings_view.clone().unwrap());
    reopened.read_with(cx, |s, _| {
        assert_eq!(s.draft.chat.routing_preference, Some(PowerSaver));
        assert!(!s.chooser.live_pending);
        assert_eq!(s.chooser.session_mode, Some(PowerSaver));
        assert!(!s.is_dirty());
    });
    app.update(cx, |app, _| app.state.lemonade_catalog = None);
    reopened.update(cx, |view, cx| view.set_chat_catalog(None, cx));
    assert!(cx.debug_bounds("policy-legacy").is_none());
    assert!(cx.debug_bounds("policy-retrieval").is_none());
    assert_eq!(AppConfig::load(&path).unwrap().chat.mode(), PowerSaver);
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.selected_chat_route()),
        Some(launch)
    );
}

#[gpui::test]
fn remote_chat_requires_a_saved_opt_out_and_revokes_the_live_provider(cx: &mut TestAppContext) {
    remote_revocation(cx, false);
}

#[gpui::test]
fn remote_chat_revocation_after_managed_rediscovery_blocks_tool_resume(cx: &mut TestAppContext) {
    remote_revocation(cx, true);
}

fn remote_revocation(cx: &mut TestAppContext, tools: bool) {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let turns = server.hold_turns();
    let mut row = json!({"id":"lab.Qwen3-GGUF","checkpoint":"Qwen3-GGUF","recipe":"cloud","labels":["cloud","chat"],"cloud_provider":"lab","downloaded":true});
    if tools {
        row["labels"] = json!(["cloud", "chat", "tool-calling"]);
    }
    server.respond("/v1/models", Some(json!({"data":[row]})));
    server.respond("/v1/models/lab.Qwen3-GGUF", Some(row));
    let auth = |enabled: bool| {
        server.respond(
            "/v1/system-info",
            Some(json!({"cloud":{"providers":[
                {"name":"lab","wire_format":"openai","runtime_key_set":enabled}
            ]}})),
        );
    };
    auth(true);
    server.respond("/internal/aliases", Some(json!({"aliases":[]})));
    let (app, settings, cx) = if tools {
        use u_forge_core::lemonade::LemonadeOwnership;
        std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n").unwrap();
        open_with_connection(
            cx,
            server.connection_with_ownership(LemonadeOwnership::Embedded),
            &path,
        )
    } else {
        open(cx, &server, &path)
    };
    let (panel, rt) = app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
    let route = |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.selected_chat_route());
    const ID: &str = "remote-chat-lab.Qwen3-GGUF";
    assert!(cx.debug_bounds(ID).is_none());
    click(cx, "local-models-only");
    settings.read_with(cx, |s, _| {
        assert!(!s.draft.chat.local_models_only);
        assert_eq!(s.chooser.catalog.as_ref().unwrap().remote_chats.len(), 1);
    });
    click(cx, ID);
    assert!(AppConfig::load(&path).unwrap().chat.local_models_only);
    assert_eq!(route(cx), None);
    settings.update(cx, |s, cx| {
        assert!(s.draft.chat.remote_chat.is_some());
        s.discard(&AppConfig::load(&path).unwrap(), cx);
    });
    cx.run_until_parked();
    settings.read_with(cx, |s, _| {
        assert!(s.draft.chat.local_models_only);
        assert!(s.draft.chat.remote_chat.is_none());
    });
    assert!(cx.debug_bounds(ID).is_none());
    click(cx, "local-models-only");
    settings.read_with(cx, |s, _| {
        assert!(!s.draft.chat.local_models_only);
        assert_eq!(s.chooser.catalog.as_ref().unwrap().remote_chats.len(), 1);
    });
    click(cx, ID);
    settings.read_with(cx, |s, _| {
        let mut changed = s.chooser.catalog.clone().unwrap();
        changed.remote_chats.clear();
        assert!(
            s.validate_chat_profiles(&AppConfig::load(&path).unwrap(), Some(&changed), true)
                .is_err()
        );
    });
    click(cx, "settings-save");
    assert_eq!(route(cx).as_deref(), Some("Remote · lab.Qwen3-GGUF"));
    if !tools {
        settings.update(cx, |s, _| {
            assert_eq!(s.remote_pin_status(), "Remote");
            let catalog = s.chooser.catalog.take().unwrap();
            s.chooser.refreshing = true;
            assert_eq!(s.remote_pin_status(), "Checking…");
            s.chooser.refreshing = false;
            assert_eq!(s.remote_pin_status(), "Not verified");
            let mut missing = catalog.clone();
            missing.remote_chats.clear();
            s.chooser.catalog = Some(missing);
            assert_eq!(s.remote_pin_status(), "Unavailable — refresh or replace");
            s.chooser.catalog.as_mut().unwrap().diagnostics.system_info = Some("offline".into());
            assert_eq!(s.remote_pin_status(), "Not verified");
            s.draft.chat.local_models_only = true;
            assert_eq!(s.remote_pin_status(), "Disabled by Local models only");
            s.draft.chat.local_models_only = false;
            s.chooser.catalog = Some(catalog);
        });
    }
    let saved = AppConfig::load(&path).unwrap();
    assert!(!saved.chat.local_models_only);
    assert!(saved.backend_profiles().power_saver.chat.local_models_only);
    // Let GPUI drive managed rediscovery without registering a test scheduler
    // waker on Tokio's event channel until the held producer has joined.
    let (resume, gate) = tokio::sync::oneshot::channel();
    panel.update(cx, |p, _| p.observer_gate = Some(gate));
    let run = if tools {
        panel.update(cx, |p, cx| p.queue_startup_turn(cx));
        cx.run_until_parked();
        panel.read_with(cx, |p, _| p.test_completion().unwrap())
    } else {
        panel.update(cx, |p, cx| p.send_cpu_test_message("fixture", cx))
    };
    let held = turns
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert_eq!(held.request["model"], "lab.Qwen3-GGUF");
    if tools {
        assert!(held.request["tools"].is_array());
        // Managed demand can publish a changed inventory during a held turn.
        auth(false);
        panel.update(cx, |_, cx| cx.emit(crate::chat_panel::ChatDemand));
        cx.run_until_parked();
        assert_eq!(route(cx), None);
    } else {
        assert!(held.request.get("tools").is_none());
    }
    settings.update(cx, |s, cx| {
        s.draft.chat.local_models_only = true;
        s.mark_dirty(cx);
        cx.emit(SettingsSaveRequested);
    });
    auth(true);
    let response = if tools {
        let tool = json!({"index":0,"id":"call-0","type":"function",
            "function":{"name":"search_fts","arguments":json!({"query":"Guardian"}).to_string()}});
        delta(
            "lab.Qwen3-GGUF",
            json!({"role":"assistant","tool_calls":[tool]}),
            json!(null),
        ) + &delta("lab.Qwen3-GGUF", json!({}), json!("tool_calls"))
            + "data: [DONE]\n\n"
    } else {
        done("Qwen3-GGUF")
    };
    held.reply.send(response).unwrap();
    let result =
        rt.block_on(async { tokio::time::timeout(std::time::Duration::from_secs(3), run).await });
    assert_eq!(server.request_count("/v1/chat/completions"), 1);
    assert!(result.unwrap().is_err());
    resume.send(()).unwrap();
    cx.run_until_parked();
    let restored = AppConfig::load(&path).unwrap();
    assert_eq!(restored.chat.remote_chat, saved.chat.remote_chat);
    assert!(restored.chat.local_models_only);
    assert_eq!(route(cx), None);
    for path in [
        "/v1/pull",
        "/v1/load",
        "/v1/unload",
        "/v1/install",
        "/internal/settings",
    ] {
        assert_eq!(server.request_count(path), 0, "{path}");
    }
}

#[gpui::test]
fn saver_applies_its_own_choice_after_the_active_turn(cx: &mut TestAppContext) {
    use serde_json::json;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let turns = server.hold_turns();
    let models = ["A-GGUF", "B-GGUF"].map(|id| {
        json!({"id":id, "recipe":"llamacpp", "labels":["chat"], "downloaded":true, "checkpoint":id})
    });
    server.respond("/v1/models", Some(json!({"data":models})));
    std::fs::write(
        &path,
        r#"[lemonade]
hardware_profile_initialized = true
[chat]
preferred_device = 'cpu'
routing_preference = 'performance'
rerank = false
[chat.cpu]
model = 'A-GGUF'
[embedding.standard]
npu_enabled = false
llamacpp_device = 'disabled'
"#,
    )
    .unwrap();
    let (app, settings, cx) = open_with_connection(cx, server.management_connection(), &path);
    app.update(cx, |a, _| a.state.schema_loaded = true); // Keep Setup from opening the world wizard.
    let (setup, panel, rt) = app.read_with(cx, |a, _| {
        (
            a.setup_panel.clone(),
            a.chat_panel.clone(),
            a.state.tokio_rt.clone(),
        )
    });
    let route =
        |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.selected_chat_route().unwrap());
    assert_eq!(route(cx), "CPU · A-GGUF");
    settings.update(cx, |s, cx| {
        s.draft.chat.cpu.model = Some("B-GGUF".into());
        s.mark_dirty(cx);
    });
    setup.update(cx, |p, cx| {
        assert!(p.setup_request().is_err()); // Confirm external provisioning.
        cx.emit(p.setup_request().unwrap());
    });
    cx.run_until_parked();
    app.read_with(cx, |a, _| {
        let status = a.state.management_status.as_deref().unwrap();
        assert!(status.starts_with("Provisioning complete."), "{status}");
    });
    let staged = AppConfig::load(&path).unwrap();
    assert_eq!(staged.chat.cpu.model.as_deref(), Some("B-GGUF"));
    assert_eq!(staged.chat.mode(), Performance);
    assert!(settings.read_with(cx, |s, _| !s.chooser.live_pending && !s.is_dirty()));
    assert_eq!(route(cx), "CPU · B-GGUF");

    let turn = panel.update(cx, |p, cx| p.send_cpu_test_message("hello", cx));
    let held = turns
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert_eq!(held.request["model"], "B-GGUF");
    // Do not pump GPUI's test scheduler while the Tokio turn is held.
    settings.update(cx, |s, cx| {
        s.switch_profile(PowerSaver, cx);
        assert!(s.draft.chat.cpu.model.is_none());
        let mut pair = s.draft.backend_profiles();
        pair.power_saver
            .chat
            .select(Some(u_forge_core::config::ExactSelection {
                model: "A-GGUF".into(),
                target: u_forge_core::config::ExecutionTarget::Cpu,
            }));
        s.draft = pair.project(&s.draft);
        s.rebuild_chat_choices();
        s.mark_dirty(cx);
        cx.emit(SettingsSaveRequested);
    });
    assert_eq!(AppConfig::load(&path).unwrap().chat.mode(), PowerSaver);
    assert!(settings.read_with(cx, |s, _| s.chooser.live_pending));
    assert_eq!(route(cx), "CPU · B-GGUF");
    held.reply.send(done("B-GGUF")).unwrap();
    rt.block_on(turn).unwrap();
    cx.run_until_parked();
    assert_eq!(route(cx), "CPU · A-GGUF");
    assert_eq!(
        app.read_with(cx, |a, _| a.state.app_config.chat.mode()),
        PowerSaver
    );
    let next = panel.update(cx, |p, cx| p.send_cpu_test_message("again", cx));
    let current = turns
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert_eq!(current.request["model"], "A-GGUF");
    current.reply.send(done("A-GGUF")).unwrap();
    rt.block_on(next).unwrap();
    cx.run_until_parked();
}

fn delta(model: &str, content: serde_json::Value, finish: serde_json::Value) -> String {
    use serde_json::json;
    let chunk = json!({
        "id":"chat","object":"chat.completion.chunk","created":0,"model":model,
        "choices":[{"index":0,"delta":content,"finish_reason":finish}],
    });
    format!("data: {chunk}\n\n")
}

fn done(model: &str) -> String {
    use serde_json::json;
    delta(
        model,
        json!({"role":"assistant","content":"ready"}),
        json!(null),
    ) + &delta(model, json!({}), json!("stop"))
        + "data: [DONE]\n\n"
}

fn assistant_save_fixture(path: &std::path::Path, tool_calling: bool) -> FakeLemonade {
    use serde_json::json;

    std::fs::write(path, "[lemonade]\nhardware_profile_initialized=true\n[chat]\npreferred_device='cpu'\nsystem_prompt='Original fixture prompt'\nmax_tool_turns=3\n[chat.agent]\nrepeated_call_limit=2\n[chat.cpu]\nmodel='Chat-GGUF'\n").unwrap();
    let server = FakeLemonade::configured();
    let labels = if tool_calling {
        vec!["chat", "tool-calling"]
    } else {
        vec!["chat"]
    };
    server.respond(
        "/v1/models",
        Some(json!({"data":[{
            "id":"Chat-GGUF", "recipe":"llamacpp", "labels":labels,
            "checkpoint":"Chat-GGUF", "downloaded":true
        }]})),
    );
    server
}

#[gpui::test]
fn assistant_application_save_keeps_running_limits_and_updates_next_tool_run(
    cx: &mut TestAppContext,
) {
    use serde_json::json;
    use std::time::Duration;
    use u_forge_core::lemonade::ChatRunError;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = assistant_save_fixture(&path, true);
    let turns = server.hold_turns();
    let (app, settings, cx) = open_existing(cx, &server, &path);
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    let (panel, rt) = app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
    let send = |cx: &mut VisualTestContext, text| {
        panel.update(cx, |panel, cx| panel.send_cpu_test_message(text, cx))
    };
    let receive = |prompt: &str, completion: &u_forge_core::lemonade::ChatRunCompletion| {
        let turn = turns
            .recv_timeout(Duration::from_secs(3))
            .unwrap_or_else(|error| {
                panic!("Pi request: {error}; completion: {:?}", completion.peek());
            });
        assert_eq!(turn.request["model"], "Chat-GGUF");
        assert!(turn.request["tools"].is_array());
        let system = &turn.request["messages"][0];
        assert_eq!(system["role"], "system");
        let content = system["content"].as_str().expect("Pi system prompt string");
        assert!(
            content.starts_with(prompt),
            "expected {prompt:?}, got {content:?}"
        );
        assert!(content.contains("## Tool-use guidelines"));
        turn
    };
    let search = |id, query| {
        let tool = json!({"index":0,"id":format!("search-{id}"),"type":"function",
            "function":{"name":"search_fts","arguments":json!({"query":query}).to_string()}});
        delta(
            "Chat-GGUF",
            json!({"role":"assistant","tool_calls":[tool]}),
            json!(null),
        ) + &delta("Chat-GGUF", json!({}), json!("tool_calls"))
            + "data: [DONE]\n\n"
    };
    let counts = || {
        ["/v1/models?show_all=true", "/v1/load", "/v1/unload"]
            .map(|path| server.request_count(path))
    };

    let first = send(cx, "Search for amber");
    let held = receive("Original fixture prompt", &first);
    let before_save = counts();
    let active_db = app.read_with(cx, |app, _| app.state.app_config.storage.db_path.clone());
    let next_db = temp.path().join("next-launch-db");
    settings.update(cx, |view, cx| {
        view.draft.chat.system_prompt = "Saved fixture prompt".into();
        view.draft.chat.max_tool_turns = 2;
        view.draft.chat.agent.repeated_call_limit = 0;
        view.draft.storage.db_path = next_db.clone();
        view.mark_dirty(cx);
        cx.emit(SettingsSaveRequested);
    });
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.chat.system_prompt, "Saved fixture prompt");
    assert_eq!(saved.chat.max_tool_turns, 2);
    assert_eq!(saved.chat.agent.repeated_call_limit, 0);
    assert_eq!(saved.storage.db_path, next_db);
    assert_eq!(
        app.read_with(cx, |app, _| app.state.app_config.storage.db_path.clone()),
        active_db
    );

    held.reply.send(search(0, "amber")).unwrap();
    receive("Original fixture prompt", &first)
        .reply
        .send(search(1, "amber"))
        .unwrap();
    receive("Original fixture prompt", &first)
        .reply
        .send(done("Chat-GGUF"))
        .unwrap();
    rt.block_on(first).unwrap();
    cx.run_until_parked();

    for (question, query) in [
        ("Search amber again", "amber"),
        ("Search amber and bronze", "bronze"),
    ] {
        let run = send(cx, question);
        let turn = receive("Saved fixture prompt", &run);
        assert!(
            turn.request["messages"]
                .to_string()
                .contains("Search for amber")
        );
        turn.reply.send(search(0, "amber")).unwrap();
        receive("Saved fixture prompt", &run)
            .reply
            .send(search(1, query))
            .unwrap();
        let result = rt
            .block_on(async { tokio::time::timeout(Duration::from_secs(3), run).await })
            .expect("expected the tool run to stop without another request");
        if query == "amber" {
            assert!(
                matches!(result, Err(ChatRunError::RepeatStop { .. })),
                "{result:?}"
            );
        } else {
            assert!(
                matches!(result, Err(ChatRunError::TurnLimit { max_turns: 2 })),
                "{result:?}"
            );
        }
        cx.run_until_parked();
    }
    assert_eq!(
        counts(),
        before_save,
        "Assistant Save triggered provider work"
    );
    settings.read_with(cx, |view, _| {
        let status = view.status.as_deref().unwrap();
        assert!(status.contains("Restart to use the new database directory."));
        assert!(status.contains("System prompt and tool limit changes apply on the next turn."));
    });
}

#[gpui::test]
fn assistant_application_save_keeps_queued_prompt_and_failed_or_discarded_draft_inactive(
    cx: &mut TestAppContext,
) {
    use std::time::Duration;
    use u_forge_core::lemonade::ChatRunCompletion;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = assistant_save_fixture(&path, false);
    let turns = server.hold_turns();
    let (app, settings, cx) = open_existing(cx, &server, &path);
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    let (panel, rt) = app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
    let assert_request =
        |cx: &mut VisualTestContext, completion: ChatRunCompletion, prompt: &str, has_history| {
            let turn = turns
                .recv_timeout(Duration::from_secs(3))
                .expect("direct request");
            assert_eq!(turn.request["model"], "Chat-GGUF");
            assert!(turn.request.get("tools").is_none());
            assert_eq!(turn.request["messages"][0]["role"], "system");
            assert_eq!(turn.request["messages"][0]["content"], prompt);
            if has_history {
                assert_eq!(turn.request["messages"][1]["content"], "Hello");
            }
            turn.reply.send(done("Chat-GGUF")).unwrap();
            rt.block_on(completion).unwrap();
            cx.run_until_parked();
        };

    panel.update(cx, |panel, cx| {
        panel.begin_capability_initialization();
        panel.queue_startup_turn(cx);
    });
    settings.update(cx, |view, cx| {
        view.draft.chat.system_prompt = "Saved fixture prompt".into();
        view.mark_dirty(cx);
        cx.emit(SettingsSaveRequested);
    });
    settings.read_with(cx, |view, _| assert!(!view.is_dirty(), "{:?}", view.status));
    let queued = panel.update(cx, |panel, cx| {
        panel.finish_capability_initialization(cx);
        panel.test_completion().expect("released queued turn")
    });
    assert_request(cx, queued, "Original fixture prompt", false);

    // A save with an unreadable TOML baseline must not publish any of its values.
    let saved = std::fs::read(&path).unwrap();
    std::fs::write(&path, "[broken").unwrap();
    settings.update(cx, |view, cx| {
        view.draft.chat.system_prompt = "Failed fixture prompt".into();
        view.draft.chat.max_tool_turns = 1;
        view.draft.chat.agent.repeated_call_limit = 0;
        view.mark_dirty(cx);
        cx.emit(SettingsSaveRequested);
    });
    std::fs::write(&path, saved).unwrap();
    settings.read_with(cx, |view, _| {
        assert!(view.is_dirty());
        assert!(
            view.status
                .as_deref()
                .unwrap()
                .starts_with("Could not save settings:")
        );
    });
    let next = panel.update(cx, |p, cx| p.send_cpu_test_message("After failed Save", cx));
    assert_request(cx, next, "Saved fixture prompt", true);

    cx.update(|window, cx| app.update(cx, |app, cx| app.request_close_settings(window, cx)));
    click_control(cx, "Discard");
    settings.read_with(cx, |view, _| assert!(!view.is_dirty()));
    let next = panel.update(cx, |p, cx| p.send_cpu_test_message("After Discard", cx));
    assert_request(cx, next, "Saved fixture prompt", true);
    app.read_with(cx, |app, _| {
        assert_eq!(app.state.app_config.chat.max_tool_turns, 3);
        assert_eq!(app.state.app_config.chat.agent.repeated_call_limit, 2);
    });
}

#[gpui::test]
fn sampling_shares_one_model_across_power_modes_and_discards_only_the_draft(
    cx: &mut TestAppContext,
) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n").unwrap();
    let server = cpu_gpu_server();
    let (app, settings, cx) = open_existing(cx, &server, &path);
    let turns = server.hold_turns();
    let (panel, rt) = app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
    let send = |cx: &mut VisualTestContext, backend: &str| {
        let completion = panel.update(cx, |p, cx| p.send_cpu_test_message("Hello", cx));
        let turn = turns
            .recv_timeout(std::time::Duration::from_secs(4))
            .unwrap();
        assert_eq!(turn.request["model"], "Chat-GGUF");
        assert_eq!(turn.request["temperature"], 0.);
        assert_eq!(server.loaded_options()["llamacpp_backend"], backend);
        turn.reply.send(done("Chat-GGUF")).unwrap();
        rt.block_on(completion).unwrap();
        cx.run_until_parked();
    };
    assert!(cx.debug_bounds("settings-sampling-model").is_none());
    press(cx, "settings-expert");
    press(cx, "settings-sampling-temp-minus");
    click(cx, "settings-save");
    send(cx, "cuda");
    press(cx, "policy-saver");
    click(cx, "settings-save");
    send(cx, "cpu");
    let saved = AppConfig::load(&path).unwrap().backend_profiles();
    assert_eq!(saved.active, PowerSaver);
    assert_eq!(saved.sampling.get(&chat_id(), false), sample(0., None));
    press(cx, "settings-sampling-defaults");
    assert!(settings.read_with(cx, |s, _| s.is_dirty()));
    cx.update(|window, cx| app.update(cx, |app, cx| app.request_close_settings(window, cx)));
    cx.run_until_parked();
    click_control(cx, "Discard");
    cx.run_until_parked();
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), saved);
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.world_setup = None;
            app.open_backend_settings(window, cx);
        })
    });
    cx.run_until_parked();
    app.read_with(cx, |app, cx| {
        let reopened = app.settings_view.as_ref().unwrap().read(cx);
        assert!(!reopened.is_dirty());
        assert_eq!(reopened.draft.backend_profiles(), saved);
    });
    send(cx, "cpu");
}

#[gpui::test]
fn sampling_follows_auto_thinking_and_same_gpu_model_switches(cx: &mut TestAppContext) {
    use crate::panel_contracts::PanelId;
    use serde_json::json;
    for rig in [false, true] {
        for policy in ["request", "reload"] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("u-forge.toml");
            std::fs::write(&path, format!("[lemonade]\nhardware_profile_initialized=true\n[chat]\nreasoning_control='{policy}'\n")).unwrap();
            let a = sampling_id("registration:A");
            let b = sampling_id("registration:B");
            let app = AppConfig::load(&path).unwrap();
            let mut pair = app.backend_profiles();
            pair.picker_mut(Performance).lineup = vec![a.clone(), b.clone()];
            pair.sampling.set(a.clone(), false, sample(0., None));
            pair.sampling.set(b.clone(), true, sample(1., None));
            pair.sampling.set(
                b.clone(),
                false,
                SamplingOverrides {
                    top_p: Some(0.75),
                    ..Default::default()
                },
            );
            app.persist_backend_profiles(&pair).unwrap();

            let server = cpu_gpu_server();
            let mut labels = vec!["chat"];
            if rig {
                labels.push("tool-calling");
            }
            let mut reasoning = labels.clone();
            reasoning.push("reasoning");
            server.respond("/v1/models", Some(json!({"data":[
                {"id":"A","recipe":"llamacpp","labels":reasoning,"checkpoint":"model-A","downloaded":true},
                {"id":"B","recipe":"llamacpp","labels":labels,"checkpoint":"model-B","downloaded":true}
            ]})));
            let turns = server.hold_turns();
            let (app, settings, cx) = open_existing(cx, &server, &path);
            let (panel, rt) =
                app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
            let send = |cx: &mut VisualTestContext,
                        id: &str,
                        thinking,
                        temp: Option<f64>,
                        top_p: Option<f64>| {
                assert_eq!(
                    settings.read_with(cx, |s, _| s.chooser.active_sampling.clone()),
                    Some((sampling_id(&format!("registration:{id}")), thinking))
                );
                let task = panel.update(cx, |p, cx| p.send_cpu_test_message("Hello", cx));
                let turn = turns
                    .recv_timeout(std::time::Duration::from_secs(4))
                    .unwrap();
                let body = &turn.request;
                assert_eq!(body["model"], id);
                assert_eq!(body["tools"].is_array(), rig);
                if id == "A" && policy == "request" {
                    assert_eq!(body["enable_thinking"], thinking);
                }
                assert_eq!(
                    body.get("temperature"),
                    temp.map(serde_json::Value::from).as_ref()
                );
                assert_eq!(
                    body.get("top_p"),
                    top_p.map(serde_json::Value::from).as_ref()
                );
                for key in [
                    "frequency_penalty",
                    "presence_penalty",
                    "repetition_penalty",
                    "top_k",
                    "min_p",
                    "seed",
                ] {
                    assert!(body.get(key).is_none(), "{key}");
                }
                let load = server.loaded_options();
                assert_eq!(load["llamacpp_backend"], "cuda");
                if id == "A" && policy == "reload" {
                    assert!(
                        load["llamacpp_args"]
                            .as_str()
                            .unwrap()
                            .contains(&format!("\"enable_thinking\":{thinking}")),
                        "{load}"
                    );
                }
                turn.reply.send(done(id)).unwrap();
                rt.block_on(task).unwrap();
                cx.run_until_parked();
            };
            send(cx, "A", true, None, None);
            app.update(cx, |app, cx| {
                app.dock_state.activate_panel(PanelId::Assistant);
                app.dock_state.toggle_zoom(PanelId::Assistant);
                app.sync_dock_presentational_state(cx);
                cx.notify();
            });
            cx.run_until_parked();
            click_control(cx, "Use thinking");
            cx.run_until_parked();
            send(cx, "A", false, Some(0.), None);
            click_control(cx, "Use thinking");
            cx.run_until_parked();
            send(cx, "A", true, None, None);
            cx.update(|window, cx| app.update(cx, |app, cx| app.open_backend_settings(window, cx)));
            cx.run_until_parked();
            pin_model(cx, "backend-Chat-registration:B");
            click(cx, "settings-save");
            send(cx, "B", false, None, Some(0.75));
            press(cx, "base-Chat-auto");
            click(cx, "settings-save");
            send(cx, "A", true, None, None);
        }
    }
}

#[gpui::test]
fn sampling_save_before_discovery_keeps_the_saved_hardware_choices(cx: &mut TestAppContext) {
    use u_forge_core::lemonade::LemonadeOwnership;

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    std::fs::write(
        &path,
        include_str!("../../../../../defaults/config/u-forge.toml"),
    )
    .unwrap();
    let server = cpu_gpu_server();
    server.fail_models(true);
    let (app, settings, cx) = open_portable(
        cx,
        server.connection_with_ownership(LemonadeOwnership::Embedded),
        &path,
    );
    settings.update(cx, |s, cx| {
        s.draft
            .chat
            .sampling
            .set(chat_id(), false, sample(0.5, None));
        s.mark_dirty(cx);
        cx.emit(SettingsSaveRequested);
    });
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(
        saved.chat.sampling.get(&chat_id(), false).temperature,
        Some(0.5)
    );
    assert!(!saved.embedding.high_quality_embedding);
    server.fail_models(false);
    app.update(cx, |app, cx| app.do_init_lemonade(cx));
    cx.run_until_parked();
    app.read_with(cx, |app, _| {
        assert!(app.state.lemonade_catalog.is_some());
        assert_eq!(app.state.app_config.embedding, saved.embedding);
        assert_eq!(app.state.app_config.chat.sampling, saved.chat.sampling);
    });
}

#[gpui::test]
fn sampling_save_during_chat_keeps_the_turn_and_updates_the_next_request(cx: &mut TestAppContext) {
    use serde_json::json;
    use std::time::Duration;

    for rig in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("u-forge.toml");
        std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n[chat]\npreferred_device='gpu'\n[chat.gpu]\nmodel='Chat-GGUF'\n").unwrap();
        seed_sampling(&path, Some(0.875));
        let server = cpu_gpu_server();
        let labels = if rig {
            vec!["chat", "tool-calling"]
        } else {
            vec!["chat"]
        };
        server.respond(
            "/v1/models",
            Some(json!({"data":[{
                "id":"Chat-GGUF", "recipe":"llamacpp", "labels":labels,
                "checkpoint":"Chat-GGUF", "downloaded":true
            }]})),
        );
        let turns = server.hold_turns();
        let (app, settings, cx) = open_existing(cx, &server, &path);
        let (panel, rt) =
            app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
        let send = |cx: &mut VisualTestContext| {
            panel.update(cx, |p, cx| {
                p.send_cpu_test_message("Search for the Guardian", cx)
            })
        };
        let receive = || {
            turns
                .recv_timeout(Duration::from_secs(3))
                .expect("chat request")
        };
        let first = send(cx);
        let held = receive();
        assert_eq!(held.request["temperature"], 0.25);
        assert_eq!(held.request["top_p"], 0.875);
        assert_eq!(held.request["tools"].is_array(), rig);

        let counts = || {
            ["/v1/models?show_all=true", "/v1/load", "/v1/unload"]
                .map(|path| server.request_count(path))
        };
        let before_save = counts();
        // Age the live observation while the displayed preview is still
        // actionable, as it can be during an in-progress turn.
        app.update(cx, |a, _| {
            a.state
                .lemonade_catalog
                .as_mut()
                .unwrap()
                .topology_observation
                .expire_for_test();
        });
        settings.update(cx, |s, cx| {
            s.draft
                .chat
                .sampling
                .set(chat_id(), false, sample(0.5, Some(0.75)));
            s.mark_dirty(cx);
            s.chooser
                .catalog
                .as_mut()
                .unwrap()
                .topology_observation
                .expire_for_test();
            cx.emit(SettingsSaveRequested);
        });
        settings.read_with(cx, |s, _| {
            assert!(!s.is_dirty(), "{:?}", s.status);
            assert!(!s.chooser.live_pending);
        });
        assert_eq!(
            AppConfig::load(&path)
                .unwrap()
                .chat
                .sampling
                .get(&chat_id(), false)
                .temperature,
            Some(0.5)
        );

        let terminal = if rig {
            let tool = json!({"index":0,"id":"call-0","type":"function",
                "function":{"name":"search_fts","arguments":"{\"query\":\"Guardian\"}"}});
            held.reply
                .send(
                    delta(
                        "Chat-GGUF",
                        json!({"role":"assistant","tool_calls":[tool]}),
                        json!(null),
                    ) + &delta("Chat-GGUF", json!({}), json!("tool_calls"))
                        + "data: [DONE]\n\n",
                )
                .unwrap();
            let continuation = receive();
            assert_eq!(continuation.request["temperature"], 0.25);
            assert_eq!(continuation.request["top_p"], 0.875);
            continuation
        } else {
            held
        };
        terminal.reply.send(done("Chat-GGUF")).unwrap();
        rt.block_on(first).unwrap();
        cx.run_until_parked();
        assert_eq!(
            counts(),
            before_save,
            "sampling edit triggered provider work"
        );

        let next = send(cx);
        let held = receive();
        assert_eq!(held.request["model"], "Chat-GGUF");
        assert_eq!(held.request["temperature"], 0.5);
        assert_eq!(held.request["top_p"], 0.75);
        held.reply.send(done("Chat-GGUF")).unwrap();
        rt.block_on(next).unwrap();
        cx.run_until_parked();

        // Real Expert actions must reach the existing session, including
        // transitions from an explicit zero back to an omitted field.
        press(cx, "settings-expert");
        for (action, temperature) in [
            ("settings-sampling-defaults", None),
            ("settings-sampling-temp-minus", Some(0.0)),
            ("settings-sampling-temp-clear", None),
        ] {
            let before = counts();
            press(cx, action);
            click(cx, "settings-save");
            assert_eq!(counts(), before);
            assert_eq!(
                AppConfig::load(&path)
                    .unwrap()
                    .chat
                    .sampling
                    .get(&chat_id(), false)
                    .temperature,
                temperature
            );
            let next = send(cx);
            let held = receive();
            assert_eq!(held.request["model"], "Chat-GGUF");
            assert_eq!(
                held.request.get("temperature"),
                temperature.map(serde_json::Value::from).as_ref()
            );
            assert!(held.request.get("top_p").is_none());
            held.reply.send(done("Chat-GGUF")).unwrap();
            rt.block_on(next).unwrap();
            cx.run_until_parked();
        }
    }
}

#[gpui::test]
fn sampling_save_keeps_queued_settings_and_does_not_publish_a_rejected_draft(
    cx: &mut TestAppContext,
) {
    use std::time::Duration;
    for rig in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("u-forge.toml");
        std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n[chat]\npreferred_device='gpu'\n[chat.gpu]\nmodel='Chat-GGUF'\nmax_tokens=512\n").unwrap();
        seed_sampling(&path, None);
        let server = cpu_gpu_server();
        if !rig {
            server.respond("/v1/models", Some(serde_json::json!({"data":[
            {"id":"Chat-GGUF","recipe":"llamacpp","labels":["chat"],"checkpoint":"same-gguf","downloaded":true}
        ]})));
        }
        let turns = server.hold_turns();
        let (app, settings, cx) = open_existing(cx, &server, &path);
        let (panel, rt) =
            app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
        let save = |cx: &mut VisualTestContext, temperature, max_tokens| {
            settings.update(cx, |s, cx| {
                s.draft
                    .chat
                    .sampling
                    .set(chat_id(), false, sample(temperature, None));
                s.draft.chat.gpu.max_tokens = Some(max_tokens);
                s.mark_dirty(cx);
                cx.emit(SettingsSaveRequested);
            });
        };
        let join_request =
            |completion: u_forge_core::lemonade::ChatRunCompletion, temperature, max_tokens| {
                let turn = turns.recv_timeout(Duration::from_secs(3)).unwrap();
                assert_eq!(turn.request["model"], "Chat-GGUF");
                assert_eq!(turn.request["tools"].is_array(), rig);
                assert_eq!(turn.request["temperature"], temperature);
                let limit = if rig {
                    "max_tokens"
                } else {
                    "max_completion_tokens"
                };
                assert_eq!(turn.request[limit], max_tokens);
                turn.reply.send(done("Chat-GGUF")).unwrap();
                rt.block_on(completion).unwrap();
            };
        panel.update(cx, |p, cx| {
            p.begin_capability_initialization();
            p.queue_startup_turn(cx);
        });
        save(cx, 0.5, 768);
        settings.read_with(cx, |s, _| assert!(!s.is_dirty(), "{:?}", s.status));
        let queued = panel.update(cx, |p, cx| {
            p.finish_capability_initialization(cx);
            p.test_completion().expect("released queued turn")
        });
        join_request(queued, 0.25, 512);
        cx.run_until_parked();

        // A competing write to the same backend makes the next Save fail under
        // the file lock. The draft survives and neither change enters this session.
        let saved = AppConfig::load(&path).unwrap();
        let mut pair = saved.backend_profiles();
        pair.sampling.set(chat_id(), false, sample(0.125, None));
        saved.persist_backend_profiles(&pair).unwrap();
        save(cx, 1.0, 1024);
        settings.read_with(cx, |s, _| {
            assert!(s.is_dirty());
            assert_eq!(
                s.draft.chat.sampling.get(&chat_id(), false).temperature,
                Some(1.0)
            );
            assert!(
                s.status
                    .as_deref()
                    .unwrap()
                    .starts_with("Could not save settings:")
            );
            assert!(!s.chooser.live_pending);
        });
        assert_eq!(
            AppConfig::load(&path)
                .unwrap()
                .chat
                .sampling
                .get(&chat_id(), false)
                .temperature,
            Some(0.125)
        );
        let next = panel.update(cx, |p, cx| p.send_cpu_test_message("Hello again", cx));
        join_request(next, 0.5, 768);
        cx.run_until_parked();
    }
}

#[gpui::test]
fn live_save_drains_direct_and_rig_resume_then_uses_the_last_model(cx: &mut TestAppContext) {
    use serde_json::json;
    use std::time::Duration;
    for (rig, stop) in [(false, false), (true, false), (false, true), (true, true)] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("u-forge.toml");
        let server = FakeLemonade::configured();
        let turns = server.hold_turns();
        let labels = if rig {
            vec!["chat", "tool-calling"]
        } else {
            vec!["chat"]
        };
        let models = ["A-GGUF", "B-GGUF", "C-GGUF"].map(|id| {
            json!({
                "id":id, "recipe":"llamacpp", "labels":labels, "downloaded":true, "checkpoint":id
            })
        });
        server.respond("/v1/models", Some(json!({"data":models})));
        std::fs::write(&path, "[lemonade]\nhardware_profile_initialized = true\n[chat]\npreferred_device = 'cpu'\n[chat.cpu]\nmodel = 'A-GGUF'\n").unwrap();
        let (app, settings, cx) = open_existing(cx, &server, &path);
        let (panel, rt) =
            app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
        let send = |cx: &mut VisualTestContext| {
            panel.update(cx, |p, cx| p.send_cpu_test_message("search", cx))
        };
        let receive = || turns.recv_timeout(Duration::from_secs(3));
        let first = send(cx);
        let held = receive().expect("expected a chat request");
        assert_eq!(held.request["model"], "A-GGUF");
        assert_eq!(held.request["tools"].is_array(), rig);
        let loads = server.request_count("/v1/load");
        for id in ["B-GGUF", "C-GGUF"] {
            settings.update(cx, |s, cx| {
                s.draft.chat.cpu.model = Some(id.into());
                s.mark_dirty(cx);
                cx.emit(SettingsSaveRequested);
            });
            assert_eq!(
                AppConfig::load(&path).unwrap().chat.cpu.model.as_deref(),
                Some(id)
            );
            assert!(settings.read_with(cx, |s, _| s.chooser.live_pending));
            assert_eq!(
                panel
                    .read_with(cx, |p, _| p.selected_chat_route())
                    .as_deref(),
                Some("CPU · A-GGUF")
            );
        }
        // Stop the Rig continuation, not the initial request: the awaited
        // tool must finish under A even with two pending profile saves.
        let held = if rig {
            panel.update(cx, |p, cx| p.assert_profile_drain(false, cx));
            let tool = json!({"index":0,"id":"call-0","type":"function",
                "function":{"name":"search_hybrid","arguments":json!({"query":"Guardian"}).to_string()}});
            held.reply
                .send(
                    delta(
                        "A-GGUF",
                        json!({"role":"assistant","tool_calls":[tool]}),
                        json!(null),
                    ) + &delta("A-GGUF", json!({}), json!("tool_calls"))
                        + "data: [DONE]\n\n",
                )
                .unwrap();
            let resume = receive().expect("expected a chat request");
            assert_eq!(resume.request["model"], "A-GGUF");
            assert!(
                resume.request["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m["role"] == "tool")
            );
            resume
        } else {
            held
        };
        panel.update(cx, |p, cx| p.assert_profile_drain(stop, cx));
        if stop {
            // Join the producer while the loopback response is deliberately
            // withheld. The transport still owns admission until its terminal.
            let connection = server.connection();
            rt.block_on(async {
                let stopped = tokio::time::timeout(Duration::from_secs(5), first)
                    .await
                    .expect("Stop must not wait for the held HTTP response");
                assert!(matches!(
                    stopped,
                    Err(u_forge_core::lemonade::ChatRunError::Interrupted(
                        u_forge_core::queue::InferenceError::Cancelled
                    ))
                ));
                let drain = connection.wait_for_serving_drain();
                tokio::pin!(drain);
                assert!(futures::poll!(drain.as_mut()).is_pending());
                held.reply.send(done("A-GGUF")).unwrap();
                tokio::time::timeout(Duration::from_secs(5), drain)
                    .await
                    .unwrap()
                    .unwrap();
            });
        } else {
            held.reply.send(done("A-GGUF")).unwrap();
            rt.block_on(first).unwrap();
        }
        cx.run_until_parked();
        assert_eq!(server.request_count("/v1/load"), loads);
        assert_eq!(
            panel
                .read_with(cx, |p, _| p.selected_chat_route())
                .as_deref(),
            Some("CPU · C-GGUF")
        );
        let next = send(cx);
        let current = receive().expect("expected a chat request");
        assert_eq!(current.request["model"], "C-GGUF");
        assert_eq!(current.request["tools"].is_array(), rig);
        current.reply.send(done("C-GGUF")).unwrap();
        rt.block_on(next).unwrap();
        cx.run_until_parked();
    }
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
            assert!(!view.chooser.live_pending);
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
fn saved_policy_changes_the_ordinary_assistant_live_and_after_restart(cx: &mut TestAppContext) {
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
        assert_eq!(route(cx), "CPU · Chat-GGUF");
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
        assert!(!view.chooser.live_pending);
        assert_eq!(
            view.chooser.session_route.as_deref(),
            Some("CPU · Chat-GGUF")
        );
    });
    click(cx, "policy-performance");
    click(cx, "settings-save");
    assert_eq!(AppConfig::load(&restart).unwrap().chat.mode(), Performance);
    app.read_with(cx, |app, cx| {
        assert_eq!(
            app.state.app_config.chat.routing_preference,
            Some(Performance)
        );
        assert_eq!(
            app.chat_panel.read(cx).selected_chat_route().as_deref(),
            Some("GPU · Chat-GGUF")
        );
    });
}

#[gpui::test]
fn shared_profile_replaces_verified_queues_live_and_rechecks_on_restart(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    // Use the catalog-backed load responder so health reflects the selected options.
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
route_retrieval = false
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
        assert_eq!(
            initial_probes, 1,
            "probe the portable standard registration once"
        );
        let (search, graph) =
            app.read_with(cx, |a, _| (a.search_panel.clone(), a.state.graph.clone()));
        let node = u_forge_core::ObjectBuilder::character("Hardin".into())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .add_text_chunk(
                node,
                "Seldon Vault".into(),
                u_forge_core::ChunkType::UserNote,
            )
            .unwrap();
        for (id, mode) in [
            ("policy-performance", Performance),
            ("policy-saver", PowerSaver),
        ] {
            click(cx, id);
            settings.update(cx, |s, cx| {
                // Exercise two real activations with equivalent retrieval settings.
                let first = s.draft.backend_profiles().performance;
                s.draft.embedding = first.embedding;
                s.draft.reranking = first.reranking;
                s.draft.models.default_gpu_runtime = GpuRuntimePreference::Vulkan;
                s.draft.chat.response_reserve += 1;
                s.mark_dirty(cx);
            });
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
                assert!(!view.is_dirty() && !view.chooser.live_pending);
                assert!(
                    view.retrieval_status
                        .as_ref()
                        .unwrap()
                        .contains(mode.label())
                );
            });
            app.read_with(cx, |app, _| {
                assert_eq!(app.state.app_config.chat.mode(), mode);
                assert!(app.state.inference_queue.as_ref().unwrap().has_embedding());
            });
            assert_eq!(
                server.request_count("/v1/embeddings"),
                // One probe per activation and just one write for both modes.
                initial_probes + if mode == Performance { 2 } else { 3 }
            );
            assert_eq!(graph.get_stats().unwrap().embedded_count, 1);
        }
        search.update(cx, |p, cx| p.submit_test_query("no lexical match", cx));
        cx.run_until_parked();
        assert!(search.read_with(cx, |p, _| p.has_test_result(node)));
        assert_eq!(server.request_count("/v1/embeddings"), initial_probes + 4);
    }

    let restart = tmp.path().join("restart.toml");
    std::fs::copy(&path, &restart).unwrap();
    probe("unrelated-model");
    let before = server.request_count("/v1/embeddings");
    let (app, settings, cx) = open_existing(cx, &server, &restart);
    assert_eq!(server.request_count("/v1/embeddings"), before + 1);
    settings.read_with(cx, |view, _| {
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
    assert_eq!(AppConfig::load(&restart).unwrap().chat.mode(), PowerSaver);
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
fn stale_mode_change_does_not_split_retrieval(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    assert!(cx.debug_bounds("policy-retrieval").is_none());
    assert_eq!(
        settings.read_with(cx, |s, _| s.draft.chat.mode()),
        Performance
    );
    click(cx, "policy-saver");
    click(cx, "settings-save");
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.chat.routing_preference, Some(PowerSaver));
    click(cx, "policy-performance");
    app.update(cx, |app, _| app.state.lemonade_catalog = None);
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |view, _| view.is_dirty()
        && view.status.as_ref().unwrap().contains("expired")));
    assert_eq!(
        AppConfig::load(&path).unwrap().chat.retrieval_preference(),
        Some(PowerSaver)
    );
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
fn failed_persistence_during_active_run_keeps_the_provider_and_draft(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = FakeLemonade::configured();
    let (app, settings, cx) = open(cx, &server, &path);
    pin_model(cx, GEMMA);
    let disk = AppConfig::load(&path).unwrap();
    let mut other = disk.clone();
    other.chat.routing_preference = Some(PowerSaver);
    disk.persist_settings(&other).unwrap();
    let discoveries = server.request_count("/v1/models?show_all=true");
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
    assert_eq!(
        server.request_count("/v1/models?show_all=true"),
        discoveries
    );
    assert!(settings.read_with(cx, |s, _| s.is_dirty()
        && !s.chooser.live_pending
        && s.status.as_deref().unwrap().contains("changed on disk")));
}
