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
    let backend = match model {
        GPU => Some("cuda"),
        NPU => None,
        _ => Some("cpu"),
    };
    let id = panel.read_with(cx, |p, _| p.active_sampling().unwrap().0);
    assert_eq!(
        turn.request
            .get("temperature")
            .map(|v| v.as_f64().unwrap() as f32),
        saved.sampling.get(&id, false).temperature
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
fn sampling_exact_alias_edits_canonical_profile_and_reopens_on_exact_flm(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(
        &path,
        "[lemonade]\nhardware_profile_initialized=true\n[chat.npu]\ntemperature=0.0\n",
    )
    .unwrap();
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    let alias = sampling_id("registration:gemma4-it-e4b-FLM");
    let base = sampling_id("gemma-4-E4B-it");
    let unrelated = sampling_id("registration:Desktop-GGUF");
    let picker = pair.picker_mut(Performance);
    picker.chat = Some(alias.clone());
    picker.lineup = vec![
        alias.clone(),
        sampling_id("registration:Gemma-4-E4B-it-GGUF"),
        unrelated.clone(),
    ];
    picker
        .backends
        .insert(alias.clone(), u_forge_core::config::ChatBackend::Flm);
    let exact = picker.clone();
    pair.sampling.set(alias.clone(), false, sample(0.75, None));
    pair.sampling.set(base.clone(), false, sample(0.25, None));
    pair.sampling
        .set(unrelated.clone(), false, sample(0.5, None));
    config.persist_backend_profiles(&pair).unwrap();
    let server = dual_server();
    server.respond("/v1/models",Some(json!({"data":[
        {"id":NPU,"recipe":"flm","labels":["chat"],"checkpoint":"gemma4-it:e4b","downloaded":true},
        {"id":"Gemma-4-E4B-it-GGUF","recipe":"llamacpp","labels":["chat"],"checkpoint":"unsloth/gemma-4-E4B-it-GGUF:Q4_K_M","downloaded":true},
        {"id":GPU,"recipe":"llamacpp","labels":["chat"],"checkpoint":GPU,"downloaded":true}
    ]})));
    {
        let (_app, settings, cx) = open_existing(cx, &server, &path);
        settings.update(cx, |s, cx| {
            assert_eq!(s.chooser.active_sampling, Some((base.clone(), false)));
            // With no active model, the initial target comes from the exact picker.
            s.chooser.active_sampling = None;
            cx.notify();
        });
        press(cx, "settings-expert");
        press(cx, "settings-sampling-defaults");
        settings.read_with(cx, |s, _| {
            assert_eq!(
                s.draft.chat.sampling.get(&base, false),
                SamplingOverrides::default()
            );
            assert_eq!(s.draft.chat.sampling.get(&alias, false), sample(0.75, None));
        });
        press(cx, "sampling-alias-copy-0");
        settings.read_with(cx, |s, _| {
            assert_eq!(s.draft.chat.sampling.get(&base, false), sample(0.75, None))
        });
        press(cx, "settings-sampling-defaults");
        // A selection made before discovery also resolves against the new rows.
        settings.update(cx, |s, cx| {
            s.chooser.edit_sampling = Some((alias.clone(), false));
            cx.notify();
        });
        press(cx, "settings-sampling-model");
        cx.update(|window, _| {
            let rows = gpui::base::test_support::snapshots(window);
            let menu = rows
                .iter()
                .filter(|r| r.role() == Some(gpui::Role::MenuItem))
                .filter_map(|r| r.label())
                .collect::<Vec<_>>();
            assert_eq!(menu.len(), 2);
            assert!(menu.contains(&base.as_str()) && menu.contains(&unrelated.as_str()));
        });
        click_control(cx, base.as_str());
        press(cx, "sampling-copy-0");
        click(cx, "settings-save");
        pair.sampling.set(base.clone(), false, sample(0., None));
        assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), pair);
    }
    let (app, settings, cx) = open_existing(cx, &server, &path);
    assert_eq!(settings.read_with(cx, |s, _| s.draft.chat_picker()), exact);
    assert_eq!(
        settings.read_with(cx, |s, _| s.chooser.active_sampling.clone()),
        Some((base, false))
    );
    dispatch(&app, cx, &server, NPU, pair.clone());
    press(cx, "settings-expert");
    press(cx, "sampling-alias-remove-0");
    click(cx, "settings-save");
    pair.sampling.set(alias, false, Default::default());
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), pair);
}

#[gpui::test]
fn saver_auto_forgets_superseded_chat_choices(cx: &mut TestAppContext) {
    for (cpu_slot, save_pin) in [("", false), ("model = 'A'", false), ("", true)] {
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
            let (app, _settings, cx) = open_existing(cx, &server, &path);
            dispatch(&app, cx, &server, "A", read());
            pin_model(cx, "backend-Chat-registration:B");
            press(cx, "settings-expert");
            press(cx, "settings-sampling-model");
            click_control(cx, "registration:B");
            press(cx, "sampling-copy-1"); // Old CPU slot, not the dormant NPU pin.
            press(cx, "settings-sampling-temp-plus");
            if save_pin {
                click(cx, "settings-save");
                dispatch(&app, cx, &server, "B", read());
                press(cx, "policy-performance");
                press(cx, "policy-saver");
            }
            pin_model(cx, "backend-Chat-registration:A");
            if save_pin {
                click(cx, "settings-save");
                assert_eq!(
                    read().picker(PowerSaver).chat.unwrap().as_str(),
                    "registration:A"
                );
            }
            press(cx, "base-Chat-auto");
            click(cx, "settings-save");
            dispatch(&app, cx, &server, "A", read());
            expected.picker_mut(PowerSaver).chat = None;
            expected
                .sampling
                .set(sampling_id("registration:B"), false, sample(0.5, None));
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
            assert_eq!(imported.sampling.legacy[0].values.temperature, Some(0.6));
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
            assert!(cx.debug_bounds("release-PowerSaver-Chat(Npu)").is_some());
            press(cx, "settings-expert");
            press(cx, "sampling-copy-0");
            press(cx, "settings-sampling-temp-plus");
            press(cx, "settings-standard-npu");
            let mut saver = draft(cx).power_saver;
            assert_eq!(saver.chat.selection().unwrap().target, ExecutionTarget::Npu);
            let npu = settings.read_with(cx, |s, _| s.chooser.active_sampling.clone().unwrap().0);
            assert_eq!(draft(cx).sampling.get(&npu, false).temperature, Some(0.7));
            assert!(saver.embedding.standard.npu_enabled);
            if separate {
                click(cx, "settings-save");
                assert_eq!(read().power_saver, saver);
            }
            let before = std::fs::read(&path).unwrap();
            press(cx, "policy-performance");
            assert_eq!(draft(cx).performance, imported.performance);
            pin_model(cx, "backend-Chat-registration:Desktop-GGUF");
            // The first picker edit materializes both inherited lineups.
            saver.picker = Some(imported.picker(PowerSaver));
            press(cx, "settings-sampling-model");
            click_control(cx, "registration:Desktop-GGUF");
            press(cx, "settings-sampling-temp-plus");
            if draft(cx).performance.embedding.standard.npu_enabled {
                press(cx, "settings-standard-npu");
            }
            let performance = draft(cx).performance;
            assert_eq!(
                draft(cx).picker(Performance).chat.unwrap().as_str(),
                "registration:Desktop-GGUF"
            );
            assert_eq!(
                draft(cx)
                    .sampling
                    .get(&sampling_id("registration:Desktop-GGUF"), false)
                    .temperature,
                Some(0.1)
            );
            assert_eq!(draft(cx).sampling.get(&npu, false).temperature, Some(0.7));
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
        press(cx, "settings-sampling-model");
        let id = if next == GPU {
            sampling_id("registration:Desktop-GGUF")
        } else {
            settings.read_with(cx, |s, _| {
                s.chooser
                    .catalog
                    .as_ref()
                    .unwrap()
                    .logical_id_for(u_forge_core::lemonade::Capability::TextGeneration, NPU)
                    .unwrap()
            })
        };
        click_control(cx, id.as_str());
        press(cx, "settings-sampling-temp-plus");
        assert_eq!(read(), expected);
        dispatch(&app, cx, &server, current, read());
        click(cx, "settings-save");
        let edited = read();
        assert_eq!(edited.active, mode);
        assert_eq!(edited.get(active), expected.get(active));
        assert_eq!(edited.get(mode), expected.get(mode));
        assert_ne!(
            edited.sampling.get(&id, false),
            expected.sampling.get(&id, false)
        );
        dispatch(&app, cx, &server, next, read());
    }
}
