use super::*;
use u_forge_core::config::{BackendProfiles, ExecutionTarget};

const NPU: &str = "gemma4-it-e4b-FLM";
const GPU: &str = "Desktop-GGUF";

fn dual_server() -> FakeLemonade {
    let server = FakeLemonade::configured();
    server.respond(
        "/v1/models",
        Some(json!({"data":[
            {"id":GPU,"recipe":"llamacpp","labels":["chat"],"checkpoint":GPU,"downloaded":true},
            {"id":NPU,"recipe":"flm","labels":["chat"],"checkpoint":NPU,"downloaded":true}
        ]})),
    );
    server.respond("/v1/system-info", Some(json!({
        "devices":{"amd_npu":{"available":true,"family":"XDNA2"},"nvidia_gpu":[{"available":true}]},
        "recipes":{
            "llamacpp":{"backends":{"cuda":{"state":"installed","devices":["nvidia_gpu"]}}},
            "flm":{"backends":{"npu":{"state":"installed","devices":["amd_npu"]}}}
        }
    })));
    server
}

fn select(
    settings: &Entity<SettingsView>,
    cx: &mut VisualTestContext,
    model: &str,
    device: ChatDevice,
) {
    let index = settings.read_with(cx, |s, _| {
        s.chat_choices()
            .unwrap()
            .choices()
            .iter()
            .position(|p| p.model == model && p.device() == device)
            .unwrap()
    });
    let buttons = [
        "chat-model-0",
        "chat-model-1",
        "chat-model-2",
        "chat-model-3",
    ];
    press(cx, buttons[index]);
    settings.read_with(cx, |s, _| {
        assert_eq!(s.draft.chat.preferred_device, device);
        assert_eq!(
            s.draft.chat.active_device_config().model.as_deref(),
            Some(model)
        );
    });
}

fn dispatch(
    app: &Entity<AppView>,
    cx: &mut VisualTestContext,
    server: &FakeLemonade,
    model: &str,
    saved: BackendProfiles,
) {
    let turns = server.hold_turns();
    let (panel, rt) = app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
    let task = panel.update(cx, |p, cx| p.send_cpu_test_message("Hello", cx));
    let turn = turns
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert_eq!(turn.request["model"], model);
    let chat = &saved.get(saved.active).chat;
    let (temperature, backend) = match model {
        GPU => (chat.gpu.temperature, Some("cuda")),
        NPU => (chat.npu.temperature, None),
        _ => (chat.cpu.temperature, Some("cpu")),
    };
    assert_eq!(
        turn.request["temperature"].as_f64().unwrap() as f32,
        temperature.unwrap()
    );
    let options = server.loaded_options();
    assert_eq!(options["model_name"], model);
    // FLM is NPU-only and must not inherit any llama.cpp backend option.
    assert_eq!(options["llamacpp_backend"].as_str(), backend);
    turn.reply.send(done(model)).unwrap();
    rt.block_on(task).unwrap();
    cx.run_until_parked();
}

fn two_model_server() -> FakeLemonade {
    let server = cpu_gpu_server();
    server.respond("/v1/models", Some(json!({"data":[
        {"id":"A","recipe":"llamacpp","labels":["chat"],"checkpoint":"model-A","downloaded":true},
        {"id":"B","recipe":"llamacpp","labels":["chat"],"checkpoint":"model-B","downloaded":true}
    ]})));
    server
}

#[gpui::test]
fn saver_auto_forgets_superseded_chat_choices(cx: &mut TestAppContext) {
    for (cpu_slot, save_exact) in [("", false), ("model = 'A'", false), ("", true)] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("u-forge.toml");
        std::fs::write(
            &path,
            format!(
                r#"[lemonade]
hardware_profile_initialized = true
[chat]
routing_preference = 'power_saver'
rerank = false
[chat.cpu]
{cpu_slot}
temperature = 0.4
[chat.npu]
model = 'imported'
temperature = 0.7
[embedding.standard]
npu_enabled = false
llamacpp_device = 'disabled'
"#
            ),
        )
        .unwrap();
        let read = || AppConfig::load(&path).unwrap().backend_profiles();
        let mut expected = read();
        {
            let server = two_model_server();
            let (app, settings, cx) = open_existing(cx, &server, &path);
            dispatch(&app, cx, &server, "A", read());
            select(&settings, cx, "B", ChatDevice::Cpu);
            press(cx, "settings-expert");
            press(cx, "settings-cpu-temp-plus");
            if save_exact {
                click(cx, "settings-save");
                dispatch(&app, cx, &server, "B", read());
                press(cx, "policy-performance");
                press(cx, "policy-saver");
            }
            select(&settings, cx, "A", ChatDevice::Gpu);
            assert!(cx.debug_bounds("chat-power-warning").is_some());
            if save_exact {
                click(cx, "settings-save");
                assert_eq!(read().power_saver.chat.preferred_device, ChatDevice::Gpu);
            }
            press(cx, "chat-auto");
            click(cx, "settings-save");
            dispatch(&app, cx, &server, "A", read());
            expected.power_saver.chat.cpu.temperature = Some(0.5);
            assert_eq!(read(), expected);
        }
        let server = two_model_server();
        let (app, settings, cx) = open_existing(cx, &server, &path);
        assert_eq!(
            settings.read_with(cx, |s, _| s.draft.backend_profiles()),
            expected
        );
        dispatch(&app, cx, &server, "A", read());
    }
}

#[gpui::test]
fn legacy_saver_and_performance_survive_separate_and_combined_saves(cx: &mut TestAppContext) {
    for (separate, active) in [
        (true, Performance),
        (false, Performance),
        (false, PowerSaver),
    ] {
        let root = tempfile::tempdir().unwrap();
        // Use the canonical XDG layout without changing process-global environment.
        let path = root.path().join("config/u-forge/u-forge.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let legacy = format!(
            r#"[lemonade]
hardware_profile_initialized = true
[chat]
routing_preference = 'power_saver'
preferred_device = 'npu'
rerank = false
[chat.npu]
model = '{NPU}'
temperature = 0.6
[embedding.standard]
npu_enabled = false
llamacpp_device = 'disabled'
"#
        );
        std::fs::write(&path, &legacy).unwrap();
        let read = || AppConfig::load(&path).unwrap().backend_profiles();
        let expected: BackendProfiles = {
            let server = dual_server();
            let (app, settings, cx) = open_existing(cx, &server, &path);
            let draft = |cx: &mut VisualTestContext| {
                settings.read_with(cx, |s, _| s.draft.backend_profiles())
            };
            let imported = draft(cx);
            assert_eq!(imported.active, PowerSaver);
            assert_eq!(imported.power_saver.chat.npu.temperature, Some(0.6));
            // Only the newly created profile gets portable placement.
            // The legacy saver above keeps its disabled lane.
            let mut fresh = AppConfig::default().backend_profiles().performance;
            fresh.embedding.standard.npu_enabled = true;
            fresh.embedding.standard.llamacpp_device = u_forge_core::LlamaCppDevice::Auto;
            fresh.reranking.llamacpp_device = u_forge_core::LlamaCppDevice::Auto;
            assert_eq!(imported.performance, fresh);
            assert_eq!(
                imported.power_saver.embedding.standard.llamacpp_device,
                u_forge_core::LlamaCppDevice::Disabled
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), legacy);
            assert_eq!(imported.power_saver.chat.selection().unwrap().model, NPU);
            press(cx, "chat-auto");
            select(&settings, cx, NPU, ChatDevice::Npu);
            press(cx, "settings-expert");
            press(cx, "settings-npu-temp-plus");
            press(cx, "settings-standard-npu");
            let saver = draft(cx).power_saver;
            assert_eq!(saver.chat.selection().unwrap().target, ExecutionTarget::Npu);
            assert!(saver.chat.npu.temperature.unwrap() > 0.6);
            assert!(saver.embedding.standard.npu_enabled);
            if separate {
                click(cx, "settings-save");
                assert_eq!(read().power_saver, saver);
            }
            let before = std::fs::read(&path).unwrap();
            press(cx, "policy-performance");
            assert_eq!(draft(cx).performance, imported.performance);
            select(&settings, cx, GPU, ChatDevice::Gpu);
            press(cx, "settings-gpu-temp-plus");
            if draft(cx).performance.embedding.standard.npu_enabled {
                press(cx, "settings-standard-npu");
            }
            let performance = draft(cx).performance;
            assert_eq!(
                performance.chat.selection().unwrap().target,
                ExecutionTarget::Gpu
            );
            assert!(performance.chat.gpu.temperature.is_some());
            assert_ne!(performance.chat.gpu.temperature, saver.chat.npu.temperature);
            assert_ne!(performance.embedding.standard, saver.embedding.standard);
            assert_eq!(std::fs::read(&path).unwrap(), before);
            dispatch(&app, cx, &server, NPU, read()); // Preview must not change the running provider.
            if active == PowerSaver {
                press(cx, "policy-saver");
            }
            click(cx, "settings-save");
            let saved = read();
            assert_eq!(saved.active, active);
            assert_eq!(saved.power_saver, saver);
            assert_eq!(saved.performance, performance);
            if active == Performance {
                press(cx, "policy-saver");
                assert_eq!(draft(cx).power_saver, saver);
                dispatch(&app, cx, &server, GPU, read());
            }
            saved
        };
        // A new window, graph handle, runtime and service must reconstruct both
        // profiles from disk, not from a retained chooser or service inventory.
        let server = dual_server();
        let (app, settings, cx) = open_existing(cx, &server, &path);
        assert_eq!(
            settings.read_with(cx, |s, _| s.draft.backend_profiles()),
            expected
        );
        let (button, current, next) = if active == Performance {
            ("policy-saver", GPU, NPU)
        } else {
            ("policy-performance", NPU, GPU)
        };
        press(cx, button);
        let mode = settings.read_with(cx, |s, _| s.draft.chat.mode());
        assert_ne!(mode, active);
        assert_eq!(
            settings.read_with(cx, |s, _| s.draft.backend_profiles().get(mode).clone()),
            *expected.get(mode)
        );
        press(cx, "settings-expert");
        press(
            cx,
            if next == GPU {
                "settings-gpu-temp-plus"
            } else {
                "settings-npu-temp-plus"
            },
        );
        assert_eq!(read(), expected);
        dispatch(&app, cx, &server, current, read());
        click(cx, "settings-save");
        let edited = read();
        assert_eq!(edited.active, mode);
        assert_eq!(edited.get(active), expected.get(active));
        assert_ne!(edited.get(mode), expected.get(mode));
        dispatch(&app, cx, &server, next, read());
    }
}
