use super::*;
use crate::{startup_tests::FakeLemonade, ui::click_control};
use gpui::{TestAppContext, VisualTestContext};
use serde_json::json;
use std::path::Path;

const GEMMA: &str = "gemma-4-E4B-it";
const GGUF: &str = "Gemma-4-E4B-it-GGUF";

fn fixture(path: &Path) -> FakeLemonade {
    std::fs::write(path, "[lemonade]\nhardware_profile_initialized=true\n[chat]\npreferred_device='cpu'\nrouting_preference='performance'\nrerank=false\n[embedding.standard]\nnpu_enabled=false\nllamacpp_device='disabled'\n").unwrap();
    let config = AppConfig::load(path).unwrap();
    let mut pair = config.backend_profiles();
    pair.logical.lineup =
        serde_json::from_value(json!([GEMMA, "registration:A", "registration:Cold"])).unwrap();
    pair.logical.chat = Some(pair.logical.lineup[1].clone());
    config.persist_backend_profiles(&pair).unwrap();
    let server = FakeLemonade::configured();
    server.respond("/v1/models", Some(json!({"data":[
        {"id":"A","recipe":"llamacpp","labels":["chat"],"checkpoint":"a","downloaded":true},
        {"id":"gemma-4-E4B-it-Loom","recipe":"loom","labels":["chat"],"checkpoint":"loom-fun/unsloth-gemma-4-E4B-it-loom","downloaded":false},
        {"id":GGUF,"recipe":"llamacpp","labels":["chat"],"checkpoint":"unsloth/gemma-4-E4B-it-GGUF:Q4_K_M","downloaded":true},
        {"id":"ggml-org/embeddinggemma-300M-GGUF","recipe":"llamacpp","labels":["embeddings"],"checkpoint":"ggml-org/embeddinggemma-300M-GGUF:Q8_0","downloaded":true},
        {"id":"Cold","recipe":"llamacpp","labels":["chat"],"checkpoint":"cold","downloaded":false}
    ]})));
    server
}

fn desktop<'a>(
    server: &FakeLemonade,
    path: &Path,
    cx: &'a mut TestAppContext,
) -> (Entity<AppView>, &'a mut VisualTestContext) {
    cx.update(UiTheme::init);
    let app = server.desktop(path, cx);
    mount(app, cx)
}

fn mount(
    app: Entity<AppView>,
    cx: &mut TestAppContext,
) -> (Entity<AppView>, &mut VisualTestContext) {
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(app.clone(), window, cx));
    app.update(cx, |app, cx| {
        app.world_setup = None;
        app.dock_state.activate_panel(PanelId::Assistant);
        app.dock_state.toggle_zoom(PanelId::Assistant);
        app.sync_dock_presentational_state(cx);
        cx.notify();
    });
    cx.run_until_parked();
    (app, cx)
}

fn open_menu(cx: &mut VisualTestContext) {
    let model = cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .into_iter()
            .find(|el| el.label().is_some_and(|name| name.starts_with("Model: ")))
            .unwrap()
    });
    cx.simulate_click(model.bounds().center(), Default::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("command-popup").is_some());
}

#[gpui::test]
fn managed_auto_can_apply_refreshed_gguf_without_pinning_cold_gufo(cx: &mut TestAppContext) {
    const QWEN: &str = "Qwen4-35B-A3B";
    const READY: &str = "Qwen4-35B-A3B-GGUF";
    const COLD: &str = "Qwen4-35B-A3B-Gufo";
    const INITIAL: &str = "Gemma-4-26B-A4B-it-GGUF";
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = fixture(&path);
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    pair.performance.chat.preferred_device = u_forge_core::ChatDevice::Auto;
    let picker = pair.picker_mut(pair.active);
    picker.lineup = serde_json::from_value(json!([QWEN, "gemma-4-26B-A4B-it"])).unwrap();
    picker.chat = None;
    config.persist_backend_profiles(&pair).unwrap();
    let engine = json!({"state":"installed","devices":["amd_gpu"]});
    server.respond("/v1/system-info", Some(json!({
        "Physical Memory":"64 GB",
        "devices":{"amd_gpu":[{"available":true,"family":"gfx1151","integrated":true,"vram_gb":64.0}],
            "amd_npu":{"available":true,"family":"XDNA2"}},
        "recipes":{"llamacpp":{"backends":{"rocm":engine,"vulkan":engine}},
            "loom":{"backends":{"hrx":engine}},
            "gufo":{"backends":{"rocm":{"state":"installable","devices":["amd_gpu"]}}}}
    })));
    let inventory = |downloaded| {
        let checkpoint = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL";
        server.respond("/v1/models", Some(json!({"data":[
            {"id":COLD,"recipe":"gufo","labels":["chat"],"checkpoint":checkpoint,"size":22.0,"downloaded":false},
            {"id":READY,"recipe":"llamacpp","labels":["chat"],"checkpoint":checkpoint,"size":22.0,"downloaded":downloaded},
            {"id":"Qwen4-35B-A3B-Loom","recipe":"loom","labels":["chat"],"checkpoint":"loom-fun/Qwen-Qwen4-35B-A3B-loom","size":22.0,"downloaded":false},
            {"id":INITIAL,"recipe":"llamacpp","labels":["chat"],"checkpoint":"unsloth/gemma-4-26B-A4B-it-GGUF:UD-Q4_K_M","size":16.0,"downloaded":true}
        ]})));
    };
    inventory(false);
    cx.update(UiTheme::init);
    let launch = |cx: &mut TestAppContext| {
        server.desktop_with_ownership(&path, LemonadeOwnership::Embedded, cx)
    };
    let session = |app: &Entity<AppView>, cx: &VisualTestContext| {
        app.read_with(cx, |a, cx| a.chat_panel.read(cx).selected_chat_route())
    };
    {
        let (app, cx) = mount(launch(cx), cx);
        assert_eq!(session(&app, cx), Some(format!("GPU · {INITIAL}")));
        inventory(true);
        app.update(cx, |a, cx| a.do_refresh_lemonade_setup(cx));
        cx.run_until_parked();
        assert_eq!(session(&app, cx), Some(format!("GPU · {INITIAL}")));
        let id = &pair.picker(pair.active).lineup[0];
        app.update(cx, |a, cx| {
            let saved = a.saved_settings();
            let auto = ChatProfiles::from_catalog(a.chat_catalog().unwrap(), saved);
            assert_eq!(auto.preview(&saved.chat).profile.unwrap().model, READY);
            let mut pin = pair.clone();
            pin.picker_mut(pin.active).chat = Some(id.clone());
            let candidate = pin.project(a.saved_settings());
            let profiles = ChatProfiles::from_catalog(a.chat_catalog().unwrap(), &candidate);
            assert_eq!(
                profiles
                    .resolve(candidate.chat.mode(), &candidate.chat)
                    .profile
                    .unwrap()
                    .model,
                READY
            );
            assert_eq!(profiles.configured_target().unwrap().model, COLD);
            let reason = a.switch_model(Some(id), cx).unwrap_err();
            assert!(reason.contains("ROCm ready"), "{reason}");
        });
        open_menu(cx);
        click_control(cx, "Auto — Apply Qwen4-35B-A3B-GGUF · ROCm");
        cx.run_until_parked();
        assert_eq!(session(&app, cx), Some(format!("GPU · {READY}")));
    }
    let (app, cx) = mount(launch(cx), cx);
    assert_eq!(session(&app, cx), Some(format!("GPU · {READY}")));
    open_menu(cx);
    cx.update(|window, _| {
        let rows = gpui::base::test_support::snapshots(window);
        let pin = rows
            .iter()
            .find(|row| row.label().is_some_and(|s| s.starts_with(QWEN)))
            .unwrap();
        assert_eq!(pin.disabled(), Some(true));
        assert!(
            pin.label()
                .unwrap()
                .contains("ROCm ready · choose ROCm in Settings")
        );
        assert!(
            rows.iter()
                .any(|row| row.label() == Some("Auto — Qwen4-35B-A3B-GGUF · ROCm"))
        );
    });
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.backend_profiles(), pair);
    // Following the backend hint should make the logical pin usable.
    let picker = pair.picker_mut(pair.active);
    let id = picker.lineup[0].clone();
    picker
        .backends
        .insert(id.clone(), u_forge_core::config::ChatBackend::Rocm);
    app.update(cx, |a, cx| {
        a.saved_config = Some(saved.persist_backend_profiles(&pair).unwrap());
        a.switch_model(Some(&id), cx).unwrap();
    });
    cx.run_until_parked();
    pair.picker_mut(pair.active).chat = Some(id);
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), pair);
    assert_eq!(session(&app, cx), Some(format!("GPU · {READY}")));
    assert!(server.pulls().is_empty());
    assert_eq!(server.request_count("/v1/install"), 0);
}

#[gpui::test]
fn saved_lineup_switches_one_provider_and_reopens(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = fixture(&path);
    let turns = server.hold_turns();
    let mut expected = AppConfig::load(&path).unwrap().backend_profiles();
    {
        let (app, cx) = desktop(&server, &path, cx);
        let reads = server.request_count("/v1/models?show_all=true");
        app.update(cx, |app, _| {
            app.state
                .lemonade_catalog
                .as_mut()
                .unwrap()
                .topology_observation
                .expire_for_test()
        });
        open_menu(cx);
        assert_eq!(server.request_count("/v1/models?show_all=true"), reads + 1);
        let mut rows = cx.update(|window, _| {
            gpui::base::test_support::snapshots(window)
                .into_iter()
                .filter(|el| el.role() == Some(gpui::Role::MenuItem))
                .map(|el| {
                    (
                        el.label().unwrap_or_default().to_string(),
                        el.disabled(),
                        el.bounds().origin.y,
                    )
                })
                .collect::<Vec<_>>()
        });
        rows.sort_by(|a, b| a.2.partial_cmp(&b.2).unwrap());
        assert_eq!(rows.len(), 5, "{rows:?}");
        assert_eq!(rows[0].0, "Auto — A · CPU");
        assert_eq!(rows[1].0, GEMMA);
        assert_eq!(rows[2].0, "A");
        assert!(rows[3].0.contains("Downloads") && rows[3].1 == Some(true));
        assert_eq!(rows[4].0, "Manage models…");
        click_control(cx, GEMMA);
        cx.run_until_parked();
        let original = expected.logical.chat.clone();
        expected.picker_mut(expected.active).chat =
            Some(expected.picker(expected.active).lineup[0].clone());
        assert_eq!(
            expected
                .picker(u_forge_core::routing_policy::ManualRoutingPreference::PowerSaver)
                .chat,
            original
        );
        assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), expected);
        let (panel, rt) =
            app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
        let turn = panel.update(cx, |p, cx| p.send_cpu_test_message("hello", cx));
        let held = turns
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap();
        assert_eq!(held.request["model"], GGUF);
        app.update(cx, |app, cx| {
            assert!(app.switch_model(None, cx).unwrap_err().contains("finish"))
        });
        assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), expected);
        let chunk = json!({"id":"chat","object":"chat.completion.chunk","created":0,"model":GGUF,"choices":[{"index":0,"delta":{"role":"assistant","content":"ready"},"finish_reason":"stop"}]});
        held.reply
            .send(format!("data: {chunk}\n\ndata: [DONE]\n\n"))
            .unwrap();
        rt.block_on(turn).unwrap();
        cx.run_until_parked();
    }
    let (app, cx) = desktop(&server, &path, cx);
    app.read_with(cx, |a, cx| {
        assert_eq!(
            a.chat_panel.read(cx).selected_chat_route().as_deref(),
            Some("CPU · Gemma-4-E4B-it-GGUF")
        )
    });
    open_menu(cx);
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    expected.picker_mut(expected.active).chat = None;
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), expected);
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn missed_replies_allow_switching_and_meaning_search_in_the_same_chat(cx: &mut TestAppContext) {
    use crate::search_panel::SearchMode;
    use u_forge_core::{ChunkType, LlamaCppDevice, ObjectBuilder};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = fixture(&path);
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    pair.performance.embedding.standard.llamacpp_device = LlamaCppDevice::Cpu;
    config.persist_backend_profiles(&pair).unwrap();
    startup_selection_tests::embedding_probe(&server, "ggml-org/embeddinggemma-300M-GGUF");
    let id = {
        let graph = KnowledgeGraph::new(path.with_extension("db")).unwrap();
        let id = ObjectBuilder::location("Harbor".into())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .add_text_chunk(id, "Docks".into(), ChunkType::Description)
            .unwrap();
        id
    };
    let turns = server.hold_turns();
    let (app, cx) = desktop(&server, &path, cx);
    let (chat, search, rt) = app.read_with(cx, |a, _| {
        (
            a.chat_panel.clone(),
            a.search_panel.clone(),
            a.state.tokio_rt.clone(),
        )
    });
    let meaning = |cx: &mut VisualTestContext| {
        let before = server.request_count("/v1/embeddings");
        search.update(cx, |p, cx| {
            p.submit_test_query_in_mode("port", SearchMode::Semantic, cx)
        });
        cx.run_until_parked();
        assert!(search.read_with(cx, |p, _| p.has_test_result(id)));
        assert!(server.request_count("/v1/embeddings") > before);
    };
    let send = |cx: &mut VisualTestContext, model: &str, prompt: &str, reply: &str| {
        let turn = chat.update(cx, |p, cx| p.send_cpu_test_message(prompt, cx));
        let held = turns
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap();
        assert_eq!(held.request["model"], model);
        let messages = held.request["messages"].as_array().unwrap();
        assert_eq!(messages.last().unwrap()["content"], prompt);
        if prompt != "hello" {
            assert!(messages.iter().any(|m| m["content"] == "first answer"));
        }
        let body = if reply.is_empty() {
            String::new() // HTTP end without a terminal choice or [DONE].
        } else {
            let chunk = json!({"choices":[{"delta":{"content":reply},"finish_reason":"stop"}]});
            format!("data: {chunk}\n\ndata: [DONE]\n\n")
        };
        held.reply.send(body).unwrap();
        let outcome = rt.block_on(turn);
        cx.run_until_parked();
        if reply.is_empty() {
            assert!(outcome.is_err());
        } else {
            outcome.unwrap();
            chat.read_with(cx, |p, cx| assert_eq!(p.last_test_message(cx), reply));
        }
    };
    meaning(cx);
    send(cx, "A", "hello", "first answer");
    let warm_a = json!({"status":"ok","all_models_loaded":[{
        "model_name":"A","recipe":"llamacpp","checkpoint":"a","device":"cpu",
        "type":"llm","recipe_options":server.loaded_options()
    }]});
    send(cx, "A", "lost on A", "");

    // A failed send must not interrupt local edits or Words search.
    let graph = app.read_with(cx, |a, _| a.state.graph.clone());
    graph
        .add_text_chunk(id, "Breakwater".into(), ChunkType::UserNote)
        .unwrap();
    search.update(cx, |p, cx| {
        p.submit_test_query_in_mode("Breakwater", SearchMode::Fts5, cx)
    });
    cx.run_until_parked();
    assert!(search.read_with(cx, |p, _| p.has_test_result(id)));

    open_menu(cx);
    click_control(cx, GEMMA);
    cx.run_until_parked();
    assert_eq!(
        app.read_with(cx, |a, _| a.lemonade_init_state),
        LemonadeInitState::Ready
    );

    // A is still resident. A real refusal must reach this send, not the next one.
    server.respond("/v1/health", Some(warm_a.clone()));
    server.respond_once("/v1/load", None);
    let busy = chat.update(cx, |p, cx| p.send_cpu_test_message("busy", cx));
    let error = rt.block_on(busy).unwrap_err();
    assert!(
        matches!(&error, u_forge_core::lemonade::ChatRunError::Runtime(message) if message.contains("HTTP 503")),
        "{error:?}"
    );
    cx.run_until_parked();
    assert!(cx.debug_bounds("profile-reload-error").is_some());
    chat.read_with(cx, |p, cx| {
        assert!(p.last_test_message(cx).contains("HTTP 503"))
    });
    let loads = server.request_count("/v1/load");
    send(cx, GGUF, "follow up", "second answer");
    assert!(cx.debug_bounds("profile-reload-error").is_none());
    assert_eq!(server.request_count("/v1/load"), loads + 1);
    meaning(cx);

    // Reverse the switch with the requested model already serving.
    send(cx, GGUF, "lost on B", "");
    open_menu(cx);
    click_control(cx, "A");
    cx.run_until_parked();
    server.respond("/v1/health", Some(warm_a));
    let loads = server.request_count("/v1/load");
    send(cx, "A", "back on A", "third answer");
    assert_eq!(server.request_count("/v1/load"), loads);
    assert_eq!(server.request_count("/v1/chat/completions"), 5);
    meaning(cx);
}

#[gpui::test]
fn menu_power_switch_applies_the_saved_profile_without_saving_drafts(cx: &mut TestAppContext) {
    use u_forge_core::config::SearchAdmission;
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = fixture(&path);
    let config = AppConfig::load(&path).unwrap();
    let mut profiles = config.backend_profiles();
    profiles.power_saver.workload.search_admission = SearchAdmission::Immediate;
    config.persist_backend_profiles(&profiles).unwrap();
    let (app, cx) = desktop(&server, &path, cx);
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    cx.run_until_parked();
    click_control(cx, "Increase Text size");
    save_external_limits(&path);
    click_control(cx, "Power profile: Power saver");
    profiles.active = PowerMode::PowerSaver;
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.backend_profiles(), profiles);
    assert_eq!(saved.ui.font_size, config.ui.font_size);
    app.read_with(cx, |app, cx| {
        let settings = app.settings_view.as_ref().unwrap().read(cx);
        assert!(settings.dirty_for(false));
        assert!(!settings.dirty_for(true));
        assert_eq!(settings.draft().chat.mode(), PowerMode::PowerSaver);
        assert_ne!(settings.draft().ui.font_size, saved.ui.font_size);
        assert!(!app.profile_pending);
        assert_eq!(app.state.app_config.chat.mode(), PowerMode::PowerSaver);
        assert_eq!(app.state.app_config.workload, profiles.power_saver.workload);
    });

    let panel = app.read_with(cx, |app, _| app.chat_panel.clone());
    let next = panel.update(cx, |panel, cx| panel.capture_test_send(cx));
    assert_eq!(next.ui.font_size, config.ui.font_size);
    assert_eq!(next.chat.max_tool_turns, 24);
    assert_eq!(next.chat.agent.repeated_call_limit, 3);
    click_control(cx, "Save");
    assert_reopened_limits(&path, config.ui.font_size + 1.0);
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_backend_settings(window, cx)));
    cx.run_until_parked();
    click_control(cx, "Performance");
    click_control(cx, "Power profile: Performance");
    app.read_with(cx, |app, cx| {
        let settings = app.settings_view.as_ref().unwrap().read(cx);
        assert!(settings.dirty_for(true));
        assert_eq!(settings.draft().chat.mode(), PowerMode::Performance);
        assert_eq!(app.state.app_config.chat.mode(), PowerMode::PowerSaver);
    });
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), profiles);
}

#[gpui::test]
fn menu_switch_publishes_clean_settings_limits_to_the_next_send(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = fixture(&path);
    let (app, cx) = desktop(&server, &path, cx);
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    cx.run_until_parked();
    let panel = app.read_with(cx, |app, _| app.chat_panel.clone());
    let previous = panel.update(cx, |panel, cx| panel.capture_test_send(cx));
    save_external_limits(&path);
    click_control(cx, "Power profile: Power saver");
    app.read_with(cx, |app, cx| {
        let settings = app.settings_view.as_ref().unwrap().read(cx);
        assert!(!settings.dirty_for(false));
        assert_eq!(settings.draft().chat.max_tool_turns, 24);
        assert_eq!(settings.draft().chat.agent.repeated_call_limit, 3);
        assert!(!app.profile_pending);
    });
    let next = panel.update(cx, |panel, cx| panel.capture_test_send(cx));
    assert_eq!(
        previous.chat.max_tool_turns,
        u_forge_core::ChatConfig::default_max_tool_turns()
    );
    assert_eq!(previous.chat.agent.repeated_call_limit, 1);
    assert_eq!(next.chat.mode(), PowerMode::PowerSaver);
    assert_eq!(next.chat.max_tool_turns, 24);
    assert_eq!(next.chat.agent.repeated_call_limit, 3);
}

fn save_external_limits(path: &Path) {
    let before = AppConfig::load(path).unwrap();
    assert_eq!(
        before.chat.max_tool_turns,
        u_forge_core::ChatConfig::default_max_tool_turns()
    );
    let mut other = before.clone();
    other.chat.max_tool_turns = 24;
    other.chat.agent.repeated_call_limit = 3;
    before.persist_settings(&other).unwrap();
}

fn assert_reopened_limits(path: &Path, font_size: f32) {
    let reopened = AppConfig::load(path).unwrap();
    assert_eq!(reopened.chat.max_tool_turns, 24);
    assert_eq!(reopened.chat.agent.repeated_call_limit, 3);
    assert_eq!(reopened.ui.font_size, font_size);
}

#[gpui::test]
fn backend_save_rebases_untouched_limits_under_a_font_draft(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = fixture(&path);
    let (app, cx) = desktop(&server, &path, cx);
    let before = AppConfig::load(&path).unwrap();
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    cx.run_until_parked();
    click_control(cx, "Increase Text size");
    save_external_limits(&path);
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_backend_settings(window, cx)));
    cx.run_until_parked();
    click_control(cx, "Power saver");
    click_control(cx, "Save");
    let rebased = AppConfig::load(&path).unwrap();
    assert_eq!(rebased.chat.mode(), PowerMode::PowerSaver);
    assert_reopened_limits(&path, before.ui.font_size);
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    cx.run_until_parked();
    click_control(cx, "Save");
    assert_reopened_limits(&path, before.ui.font_size + 1.0);
}

#[gpui::test]
fn menu_rebase_preserves_conflicting_limit_and_font_drafts(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = fixture(&path);
    let (app, cx) = desktop(&server, &path, cx);
    let before = AppConfig::load(&path).unwrap();
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    cx.run_until_parked();
    click_control(cx, "Increase Text size");
    click_control(cx, "Tool turns: Automatic");
    click_control(cx, "Increase Model calls including answer");
    save_external_limits(&path);
    click_control(cx, "Power profile: Power saver");
    click_control(cx, "Save");
    assert_reopened_limits(&path, before.ui.font_size);
    app.read_with(cx, |app, cx| {
        let settings = app.settings_view.as_ref().unwrap().read(cx);
        assert!(settings.dirty_for(false));
        assert_eq!(settings.draft().chat.max_tool_turns, 25);
        assert_eq!(settings.draft().chat.agent.repeated_call_limit, 3);
        assert_eq!(settings.draft().ui.font_size, before.ui.font_size + 1.0);
    });
    click_control(cx, "Decrease Model calls including answer");
    click_control(cx, "Save");
    assert_reopened_limits(&path, before.ui.font_size + 1.0);
}

#[gpui::test]
fn switching_rebases_only_backend_under_an_application_draft(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = fixture(&path);
    let (app, cx) = desktop(&server, &path, cx);
    let before = AppConfig::load(&path).unwrap();
    cx.update(|window, cx| app.update(cx, |app, cx| app.open_settings(window, cx)));
    cx.run_until_parked();
    click_control(cx, "Increase Text size");
    let settings = app.read_with(cx, |app, _| app.settings_view.clone().unwrap());
    let size = settings.read_with(cx, |s, _| s.draft().ui.font_size);
    assert_ne!(size, before.ui.font_size);
    app.update(cx, |app, cx| app.switch_model(None, cx).unwrap());
    cx.run_until_parked();
    settings.read_with(cx, |s, _| {
        assert!(!s.backend && s.dirty_for(false) && !s.dirty_for(true));
        assert!(s.draft().chat.logical_model.is_none());
        assert_eq!(s.draft().ui.font_size, size);
    });
    let after = AppConfig::load(&path).unwrap();
    assert_eq!(after.ui.font_size, before.ui.font_size);
    assert!(after.chat.logical_model.is_none());
}

#[gpui::test]
fn incompatible_exact_and_remote_constraints_cannot_be_overridden(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = fixture(&path);
    let (app, cx) = desktop(&server, &path, cx);
    let before = std::fs::read(&path).unwrap();
    app.update(cx, |a, cx| {
        let mut saved = a.saved_settings().clone();
        let gemma = saved.logical_lineup[0].clone();
        let cold = saved.logical_lineup[2].clone();
        assert!(a.switch_model(Some(&cold), cx).is_err());
        saved.chat.cpu.model = Some("A".into());
        a.saved_config = Some(saved.clone());
        assert!(
            a.switch_model(Some(&gemma), cx)
                .unwrap_err()
                .contains("pins")
        );
        saved.chat.cpu.model = None;
        saved.chat.remote_chat = Some(u_forge_core::config::RemoteChat {
            model: "Cloud".into(),
            provider: "external".into(),
            checkpoint: "cloud".into(),
        });
        for local_only in [true, false] {
            saved.chat.local_models_only = local_only;
            a.saved_config = Some(saved.clone());
            assert!(
                a.switch_model(Some(&gemma), cx)
                    .unwrap_err()
                    .contains("remote")
            );
            assert!(a.switch_model(None, cx).unwrap_err().contains("remote"));
        }
        assert!(!a.profile_pending);
    });
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn manage_models_respects_dirty_backend_and_conflicts(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    let server = fixture(&path);
    let (app, cx) = desktop(&server, &path, cx);
    let before = std::fs::read(&path).unwrap();
    open_menu(cx);
    click_control(cx, "Manage models…");
    cx.run_until_parked();
    let button = cx.debug_bounds("policy-saver").unwrap();
    cx.simulate_click(button.center(), Default::default());
    cx.run_until_parked();
    app.update(cx, |a, cx| {
        let settings = a.settings_view.clone().unwrap();
        assert!(settings.read(cx).dirty_for(true));
        assert!(a.switch_model(None, cx).unwrap_err().contains("pending"));
        assert!(settings.read(cx).dirty_for(true));
        settings.update(cx, |s, cx| s.discard(a.saved_settings(), cx));
    });
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let other = AppConfig::load(&path).unwrap();
    let mut pair = other.backend_profiles();
    pair.logical.lineup.reverse();
    other.persist_backend_profiles(&pair).unwrap();
    app.update(cx, |a, cx| {
        assert!(
            a.switch_model(None, cx)
                .unwrap_err()
                .contains("Could not switch")
        );
        assert!(!a.profile_pending);
    });
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), pair);
}
