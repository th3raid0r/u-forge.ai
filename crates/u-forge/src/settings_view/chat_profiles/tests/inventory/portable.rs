use super::*;

const GGUF: &str = "Gemma-4-E4B-it-GGUF";
const BASE: &str = "gemma-4-E4B-it";
fn models() -> serde_json::Value {
    json!({"data":[
        {"id":GGUF,"recipe":"llamacpp","labels":["chat"],"checkpoint":"unsloth/gemma-4-E4B-it-GGUF:Q4_K_M","downloaded":true},
        {"id":"gemma-4-E4B-it-Loom","recipe":"loom","labels":["chat"],"checkpoint":"loom-fun/unsloth-gemma-4-E4B-it-loom","downloaded":false},
        {"id":"A","recipe":"llamacpp","labels":["chat"],"checkpoint":"a","downloaded":true},
        {"id":"Small","recipe":"llamacpp","labels":["embeddings"],"checkpoint":"small","downloaded":false},
        {"id":"Qwen3-Embedding-8B-GGUF","recipe":"llamacpp","labels":["embeddings"],"checkpoint":"large","downloaded":false},
        {"id":"Rank","recipe":"llamacpp","labels":["reranking"],"checkpoint":"rank","downloaded":false}
    ]})
}
fn loom_server() -> FakeLemonade {
    let server = cpu_gpu_server();
    server.respond(
        "/v1/system-info",
        Some(json!({
            "devices":{"cpu":{"available":true},"amd_gpu":[{"available":true,"family":"gfx1151"}]},
            "recipes":{
                "llamacpp":{"backends":{"cpu":{"state":"installed","devices":["cpu"]}}},
                "loom":{"backends":{"hrx":{"state":"installed","devices":["amd_gpu"]}}}
            }
        })),
    );
    server
}

fn profile(path: &std::path::Path) {
    std::fs::write(path,"[lemonade]\nhardware_profile_initialized=true\n[chat]\nrouting_preference='performance'\nrerank=false\n[embedding.standard]\nnpu_enabled=false\nllamacpp_device='disabled'\n[models]\nllm_model_preferences=['A']\n").unwrap();
}
fn empty_profile(path: &std::path::Path) {
    profile(path);
    let config = AppConfig::load(path).unwrap();
    let mut pair = config.backend_profiles();
    pair.picker_mut(Performance).lineup.clear();
    config.persist_backend_profiles(&pair).unwrap();
}

pub(in crate::settings_view::chat_profiles::tests) fn pin_model(
    cx: &mut VisualTestContext,
    key: &'static str,
) {
    press(cx, key);
    crate::ui::click_control(cx, "Pin this model");
    cx.run_until_parked();
}

#[gpui::test]
fn qwen_embedding_4b_is_only_in_the_high_quality_picker(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
    let server = cpu_gpu_server();
    let mut rows = models();
    rows["data"].as_array_mut().unwrap().push(json!({
        "id":"Qwen3-Embedding-4B-GGUF","recipe":"llamacpp","labels":["embeddings"],
        "checkpoint":"Qwen/Qwen3-Embedding-4B-GGUF:Qwen3-Embedding-4B-Q8_0.gguf","downloaded":false
    }));
    server.respond("/v1/models", Some(rows));
    let (_app, settings, cx) = open_portable(cx, server.management_connection(), &path);
    expose(cx, "chat-inventory");
    assert!(
        cx.debug_bounds("base-StandardEmbedding-registration:Qwen3-Embedding-4B-GGUF")
            .is_none()
    );
    press(
        cx,
        "base-HighQualityEmbedding-registration:Qwen3-Embedding-4B-GGUF",
    );
    settings.read_with(cx, |s, _| {
        assert!(s.draft.logical_standard.is_none());
        assert_eq!(
            s.draft.logical_high_quality.as_ref().unwrap().as_str(),
            "registration:Qwen3-Embedding-4B-GGUF"
        );
    });
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn sampling_external_refresh_keeps_the_activated_key_until_reactivation(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    let exact = sampling_id(&format!("registration:{GGUF}"));
    let shared = sampling_id(BASE);
    pair.picker_mut(Performance).lineup = vec![exact.clone()];
    pair.sampling.set(exact.clone(), false, sample(0.75, None));
    config.persist_backend_profiles(&pair).unwrap();

    let server = cpu_gpu_server();
    let mut local = models();
    local["data"][0]["registry_source"] = json!("local");
    server.respond("/v1/models", Some(local));
    let send = |app: &Entity<AppView>, cx: &mut VisualTestContext, temperature: f64| {
        let (panel, rt) =
            app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
        let turns = server.hold_turns();
        let task = panel.update(cx, |p, cx| p.send_cpu_test_message("Hello", cx));
        let held = turns
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap();
        assert_eq!(held.request["model"], GGUF);
        assert_eq!(held.request["temperature"], temperature);
        held.reply.send(done(GGUF)).unwrap();
        rt.block_on(task).unwrap();
        cx.run_until_parked();
    };
    {
        let (app, settings, cx) = open_portable(cx, server.connection(), &path);
        assert_eq!(
            settings.read_with(cx, |s, _| s.chooser.active_sampling.clone()),
            Some((exact.clone(), false))
        );
        let reads = server.request_count("/v1/models?show_all=true");
        let loads = server.request_count("/v1/load");
        server.respond("/v1/models", Some(models()));
        press(cx, "refresh-chat-profiles");
        assert!(server.request_count("/v1/models?show_all=true") > reads);
        press(cx, "settings-expert");
        // The initial editing target follows the running session, not the new row.
        press(cx, "settings-sampling-off");
        assert_eq!(
            settings.read_with(cx, |s, _| s.chooser.edit_sampling.clone()),
            Some((exact.clone(), false))
        );
        press(cx, "settings-sampling-model");
        click_control(cx, BASE);
        press(cx, "settings-sampling-temp-minus");
        click(cx, "settings-save");
        assert_eq!(server.request_count("/v1/load"), loads);
        assert_eq!(
            AppConfig::load(&path)
                .unwrap()
                .chat
                .sampling
                .get(&shared, false),
            sample(0., None)
        );
        send(&app, cx, 0.75);
        assert!(
            cx.debug_bounds("sampling-alias-remove-0").is_none(),
            "Expert treats the dispatched registration as unsent"
        );
        press(cx, "settings-sampling-model");
        click_control(cx, exact.as_str());
        press(cx, "settings-sampling-temp-plus");
        click(cx, "settings-save");
        send(&app, cx, 0.85);
    }
    let (app, settings, cx) = open_portable(cx, server.connection(), &path);
    assert_eq!(
        settings.read_with(cx, |s, _| s.chooser.active_sampling.clone()),
        Some((shared.clone(), false))
    );
    press(cx, "settings-expert");
    expose(cx, "sampling-alias-remove-0");
    send(&app, cx, 0.);
    pair.sampling.set(shared, false, sample(0., None));
    pair.sampling.set(exact, false, sample(0.85, None));
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), pair);
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn grouped_backend_edits_keep_the_exact_favorite(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    let exact = format!("registration:{GGUF}");
    *pair.picker_mut(Performance) = serde_json::from_value(json!({"lineup":[exact]})).unwrap();
    config.persist_backend_profiles(&pair).unwrap();
    let server = loom_server();
    server.respond("/v1/models", Some(models()));
    let (_app, settings, cx) = open_portable(cx, server.management_connection(), &path);
    expose(cx, "chat-inventory");
    press(cx, "backend-Chat-registration:Gemma-4-E4B-it-GGUF");
    crate::ui::click_control(cx, "CPU");
    cx.run_until_parked();
    settings.read_with(cx, |s, _| {
        let picker = s.draft.chat_picker();
        assert_eq!(picker.lineup[0].as_str(), exact);
        assert_eq!(
            picker.backends[&picker.lineup[0]],
            u_forge_core::config::ChatBackend::Cpu
        );
    });
}

#[gpui::test]
fn grouped_flm_checkbox_and_restore_defaults_are_profile_drafts(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    let performance = pair.picker(Performance);
    let saver = pair.picker(PowerSaver);
    for mode in [Performance, PowerSaver] {
        *pair.picker_mut(mode) = serde_json::from_value(json!({
            "chat": BASE, "lineup": [BASE, "registration:gemma4-it-e4b-FLM"],
            "backends": {(BASE): "cpu", "registration:gemma4-it-e4b-FLM": "flm"}
        }))
        .unwrap();
    }
    config.persist_backend_profiles(&pair).unwrap();
    let before = std::fs::read(&path).unwrap();
    let server = cpu_gpu_server();
    let mut rows = models();
    rows["data"].as_array_mut().unwrap().push(json!({
        "id":"gemma4-it-e4b-FLM","recipe":"flm","checkpoint":"gemma4-it:e4b",
        "labels":["chat"],"downloaded":true
    }));
    server.respond("/v1/models", Some(rows));
    let (_app, settings, cx) = open_portable(cx, server.management_connection(), &path);
    expose(cx, "chat-inventory");
    assert!(
        cx.debug_bounds("favorite-Chat-registration:gemma4-it-e4b-FLM")
            .is_none()
    );
    assert!(
        cx.debug_bounds("artifact-Chat-gemma-4-E4B-it-gemma4-it-e4b-FLM")
            .is_some()
    );
    assert!(cx.debug_bounds("provision-profile").is_none());
    assert!(cx.debug_bounds("settings-save").is_some());
    for (key, remaining) in [
        ("backend-Chat-gemma-4-E4B-it", 1),
        ("backend-Chat-registration:gemma4-it-e4b-FLM", 0),
    ] {
        press(cx, key);
        crate::ui::click_control(cx, "Auto");
        cx.run_until_parked();
        settings.read_with(cx, |s, _| {
            let picker = s.draft.chat_picker();
            assert_eq!(picker.backends.len(), remaining);
            assert_eq!(picker.lineup.len(), 2);
        });
    }
    press(cx, "favorite-Chat-gemma-4-E4B-it");
    assert!(settings.read_with(cx, |s, _| s.draft.chat_picker().lineup.is_empty()));
    press(cx, "restore-chat-defaults");
    settings.read_with(cx, |s, _| {
        assert_eq!(s.draft.chat_picker(), performance);
        assert_eq!(s.draft.backend_profiles().power_saver, pair.power_saver);
    });
    assert_eq!(std::fs::read(&path).unwrap(), before);
    click(cx, "settings-save");
    assert_eq!(AppConfig::load(&path).unwrap().chat_picker(), performance);
    press(cx, "policy-saver");
    press(cx, "restore-chat-defaults");
    click(cx, "settings-save");
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.chat_picker(), saver);
    assert_eq!(saved.backend_profiles().picker(Performance), performance);
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn fresh_chat_profiles_start_with_six_independent_tiers(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
    let server = cpu_gpu_server();
    server.respond("/v1/models", Some(models()));
    let (_, settings, cx) = open_portable(cx, server.connection(), &path);
    let lineup =
        |cx: &mut VisualTestContext| settings.read_with(cx, |s, _| s.draft.chat_picker().lineup);
    let performance = lineup(cx);
    assert_eq!(performance.len(), 6);
    expose(cx, "chat-inventory");
    let gemma = "favorite-Chat-gemma-4-E4B-it";
    let a = "favorite-Chat-registration:A";
    assert!(cx.debug_bounds(gemma).unwrap().top() < cx.debug_bounds(a).unwrap().top());
    press(cx, "backend-Chat-gemma-4-E4B-it");
    crate::ui::click_control(cx, "CPU");
    cx.run_until_parked();
    settings.read_with(cx, |s, _| {
        let profile = s.chooser.profiles.preview(&s.draft.chat).profile.unwrap();
        assert_eq!((profile.model.as_str(), profile.backend()), (GGUF, "cpu"));
        assert!(s.draft.chat.unpinned_auto());
    });
    press(cx, "policy-saver");
    let saver = lineup(cx);
    assert_eq!(saver.len(), 6);
    assert_ne!(performance, saver);
    assert!(settings.read_with(cx, |s, _| {
        let picker = s.draft.chat_picker();
        picker
            .lineup
            .iter()
            .all(|id| picker.backends.get(id) == Some(&u_forge_core::config::ChatBackend::Flm))
    }));
    press(cx, "favorite-Remove-0");
    press(cx, "policy-performance");
    assert_eq!(lineup(cx), performance);
    click(cx, "settings-save");
    let saved = AppConfig::load(&path).unwrap();
    let pair = saved.backend_profiles();
    assert_eq!(pair.picker(PowerSaver).lineup, saver[1..]);
    assert_eq!(pair.picker(Performance).lineup, performance);
    assert_eq!(
        saved.chat_picker().backends[&performance[3]],
        u_forge_core::config::ChatBackend::Cpu
    );
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn portable_inventory_keeps_columns_aligned_and_file_actions_separate(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    empty_profile(&path);
    let before = std::fs::read(&path).unwrap();
    let server = loom_server();
    let mut catalog = models();
    macro_rules! long {
        () => {
            "Zebra-Worldbuilding-Large-Chat-128k-Extended-Context-Instruction-Finetune-GGUF-Q4_K_M"
        };
    }
    catalog["data"].as_array_mut().unwrap().push(json!({
        "id":long!(),"recipe":"llamacpp","labels":["chat"],"checkpoint":"long","downloaded":false
    }));
    server.respond("/v1/models", Some(catalog));
    let (_app, settings, cx) = open_portable(cx, server.management_connection(), &path);
    for width in [1024., 1440.] {
        cx.simulate_resize(size(px(width), px(740.)));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let list = expose(cx, "chat-inventory");
        let planned = settings.read_with(cx, |s, _| {
            s.chooser
                .profiles
                .configured_target()
                .unwrap()
                .model
                .clone()
        });
        let mut bounds = |id: &'static str| {
            cx.debug_bounds(id)
                .unwrap_or_else(|| panic!("missing {id}"))
        };
        let short = bounds("backend-Chat-registration:A");
        let cached = bounds("artifact-Chat-registration:A-A");
        for (model, pin) in [
            (
                "model-cell-Chat-gemma-4-E4B-it",
                "backend-Chat-gemma-4-E4B-it",
            ),
            (
                "model-cell-Chat-registration:A",
                "backend-Chat-registration:A",
            ),
            (
                concat!("model-cell-Chat-registration:", long!()),
                concat!("backend-Chat-registration:", long!()),
            ),
        ] {
            let model = bounds(model);
            let pin = bounds(pin);
            assert!(
                model.left() >= list.left() && model.size.width > px(90.),
                "{model:?} in {list:?}"
            );
            assert!(model.right() <= pin.left() && pin.right() <= cached.left());
            assert_eq!(pin.left(), short.left());
            assert!((pin.center().y - model.center().y).abs() < px(1.));
        }
        let gguf = bounds("artifact-Chat-gemma-4-E4B-it-Gemma-4-E4B-it-GGUF");
        let loom = bounds("artifact-Chat-gemma-4-E4B-it-gemma-4-E4B-it-Loom");
        assert!(gguf.bottom() <= loom.top() || loom.bottom() <= gguf.top());
        let pin = bounds("backend-Chat-gemma-4-E4B-it");
        let checkbox = bounds("favorite-Chat-gemma-4-E4B-it");
        assert!(
            checkbox.right() <= pin.left()
                && checkbox.top() < pin.bottom()
                && checkbox.bottom() > pin.top()
        );
        let (primary, other) = match planned.as_str() {
            GGUF => (gguf, loom),
            "gemma-4-E4B-it-Loom" => (loom, gguf),
            unexpected => panic!("unexpected fixture plan {unexpected}"),
        };
        assert!((primary.center().y - pin.center().y).abs() < px(1.));
        assert!(other.top() >= primary.bottom());
        for file in [
            gguf,
            loom,
            bounds(concat!(
                "artifact-Chat-registration:",
                long!(),
                "-",
                long!()
            )),
        ] {
            assert!((file.center().x - cached.center().x).abs() < px(1.));
            assert!(file.right() <= list.right() && file.left() >= short.right());
        }
        press(cx, "artifact-Chat-gemma-4-E4B-it-Gemma-4-E4B-it-GGUF");
        assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    }
    // Exact registration searches find the logical row without hiding siblings.
    press(cx, "chat-filter");
    cx.simulate_input(GGUF);
    expose(cx, "artifact-Chat-gemma-4-E4B-it-gemma-4-E4B-it-Loom");
    assert!(cx.debug_bounds("backend-Chat-registration:A").is_none());
    press(cx, "favorite-Chat-gemma-4-E4B-it");
    settings.read_with(cx, |s, _| {
        assert!(s.draft.chat.logical_model.is_none());
        assert_eq!(s.draft.logical_lineup[0].as_str(), BASE);
    });
    assert!(server.pulls().is_empty());
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[gpui::test]
fn portable_full_lineup_allows_removal_without_unpinning(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    pair.logical = serde_json::from_value(json!({
        "chat": BASE,
        "lineup": [BASE, "registration:B", "registration:C", "registration:D", "registration:E", "registration:F"]
    })).unwrap();
    config.persist_backend_profiles(&pair).unwrap();
    let before = std::fs::read_to_string(&path).unwrap();
    let server = cpu_gpu_server();
    server.respond("/v1/models", Some(models()));
    let (_app, settings, cx) = open_portable(cx, server.management_connection(), &path);
    let logical = |cx: &mut VisualTestContext| settings.read_with(cx, |s, _| s.draft.chat_picker());
    let original = logical(cx);
    assert_eq!(
        original.lineup.len(),
        u_forge_core::config::ChatLineup::LIMIT
    );
    press(cx, "favorite-Chat-registration:A");
    assert_eq!(logical(cx), original);
    press(cx, "favorite-Chat-gemma-4-E4B-it");
    assert_eq!(logical(cx).lineup, original.lineup[1..]);
    press(cx, "favorite-Chat-registration:A");
    let replaced = logical(cx);
    assert_eq!(replaced.lineup.len(), original.lineup.len());
    assert_eq!(replaced.lineup.last().unwrap().as_str(), "registration:A");
    assert_eq!(replaced.chat.unwrap().as_str(), BASE);
    press(cx, "base-Chat-auto");
    assert!(logical(cx).chat.is_none());
    assert_eq!(logical(cx).lineup, replaced.lineup);
    assert!(server.pulls().is_empty());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

#[gpui::test]
fn portable_keyboard_selects_without_cache_and_draws_accessibility_tree(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    empty_profile(&path);
    let server = cpu_gpu_server();
    server.respond("/v1/models", Some(models()));
    let (_app, settings, cx) = open_portable(cx, server.management_connection(), &path);
    expose(cx, "favorite-Chat-gemma-4-E4B-it");
    let focused = |cx: &mut VisualTestContext| {
        cx.update(|w, _| {
            gpui::base::test_support::snapshots(w).iter().any(|el| {
                el.label() == Some("Assistant lineup: gemma-4-E4B-it") && el.focused() == Some(true)
            })
        })
    };
    for _ in 0..100 {
        cx.simulate_keystrokes("tab");
        if focused(cx) {
            break;
        }
    }
    assert!(focused(cx));
    cx.simulate_keystrokes("tab");
    assert!(!focused(cx));
    cx.simulate_keystrokes("shift-tab");
    assert!(focused(cx));
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    let keystroke =
        cx.update(|_, cx| gpui::Keystroke::parse_with_os("space", cx.platform_info().os).unwrap());
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    settings.read_with(cx, |s, _| {
        assert!(s.draft.chat.logical_model.is_none());
        assert_eq!(s.draft.logical_lineup[0].as_str(), BASE);
    });
    cx.simulate_accessibility_activation();
    cx.update(|w, cx| w.draw(cx).clear(cx));
    cx.update(|w, _| {
        let nodes = gpui::base::test_support::snapshots(w);
        let selected = nodes
            .iter()
            .filter(|el| {
                el.role() == Some(gpui::Role::CheckBox)
                    && el
                        .label()
                        .is_some_and(|label| label.starts_with("Assistant lineup: "))
                    && el.checked() == Some(true)
            })
            .map(|el| el.label().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(selected, ["Assistant lineup: gemma-4-E4B-it"]);
    });
    assert!(server.pulls().is_empty());
    assert_eq!(server.request_count("/v1/install"), 0);
}

#[gpui::test]
fn portable_picker_lineup_refresh_discard_and_restart(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    empty_profile(&path);
    let server = cpu_gpu_server();
    server.respond("/v1/models", Some(models()));
    {
        let (app, settings, cx) = open_portable(cx, server.connection(), &path);
        let route = |cx: &mut VisualTestContext| {
            app.read_with(cx, |a, cx| {
                a.chat_panel.read(cx).selected_chat_route().unwrap()
            })
        };
        assert_eq!(route(cx), format!("GPU · {GGUF}"));
        pin_model(cx, "backend-Chat-gemma-4-E4B-it");
        let labels = cx.update(|window, _| {
            gpui::base::test_support::snapshots(window)
                .into_iter()
                .filter(|node| node.label() == Some("Assistant lineup: gemma-4-E4B-it"))
                .collect::<Vec<_>>()
        });
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[0].role(), Some(gpui::Role::CheckBox));
        assert_eq!(labels[0].checked(), Some(false));
        press(cx, "favorite-Chat-registration:A");
        press(cx, "favorite-Chat-gemma-4-E4B-it");
        press(cx, "favorite-Up-1");

        settings.read_with(cx, |s, _| {
            assert_eq!(s.draft.logical_lineup[0].as_str(), BASE);
            assert_eq!(s.draft.chat.logical_model.as_ref().unwrap().as_str(), BASE);
        });
        press(cx, "policy-saver");
        settings.read_with(cx, |s, _| {
            assert_eq!(s.draft.chat_picker().lineup.len(), 6);
            assert!(s.draft.chat.logical_model.is_none());
            assert_eq!(
                s.chooser
                    .profiles
                    .preview(&s.draft.chat)
                    .profile
                    .unwrap()
                    .backend(),
                "cpu"
            );
        });
        assert_eq!(route(cx), format!("GPU · {GGUF}"));
        settings.update(cx, |s, cx| s.discard(&AppConfig::load(&path).unwrap(), cx));
        cx.run_until_parked();
        assert!(
            settings.read_with(cx, |s, _| s.draft.chat.logical_model.is_none()
                && s.draft.logical_lineup.is_empty())
        );
        press(cx, "favorite-Chat-registration:A");
        press(cx, "base-StandardEmbedding-registration:Small");
        press(
            cx,
            "base-HighQualityEmbedding-registration:Qwen3-Embedding-8B-GGUF",
        );
        press(cx, "base-Reranking-registration:Rank");
        cx.update(|window, _| {
            let nodes = gpui::base::test_support::snapshots(window);
            for role in ["StandardEmbedding", "HighQualityEmbedding", "Reranking"] {
                let checked: Vec<_> = nodes
                    .iter()
                    .filter(|node| {
                        node.role() == Some(gpui::Role::RadioButton)
                            && node.label().is_some_and(|s| s.starts_with(role))
                            && node.checked() == Some(true)
                    })
                    .collect();
                assert_eq!(checked.len(), 1, "{role}");
                assert_ne!(checked[0].label(), Some(format!("{role}: Auto").as_str()));
            }
        });
        click(cx, "settings-save");
        assert_eq!(route(cx), "GPU · A");
        let saved = AppConfig::load(&path).unwrap();
        assert!(saved.chat.unpinned_auto());
        assert!(
            saved.logical_standard.is_some()
                && saved.logical_high_quality.is_some()
                && saved.logical_reranking.is_some()
        );
        assert_eq!(saved.logical_lineup[0].as_str(), "registration:A");
        assert!(server.pulls().is_empty());
    }
    let (app, settings, cx) = open_portable(cx, server.connection(), &path);
    assert_eq!(
        app.read_with(cx, |a, cx| a
            .chat_panel
            .read(cx)
            .selected_chat_route()
            .unwrap()),
        "GPU · A"
    );
    pin_model(cx, "backend-Chat-gemma-4-E4B-it");
    click(cx, "settings-save");
    server.respond("/v1/models", Some(json!({"data":[]})));
    press(cx, "refresh-chat-profiles");
    settings.read_with(cx, |s, _| {
        assert_eq!(s.draft.chat.logical_model.as_ref().unwrap().as_str(), BASE);
        assert!(s.chooser.profiles.preview(&s.draft.chat).profile.is_none());
    });
    assert!(server.pulls().is_empty());
    assert_eq!(server.request_count("/v1/install"), 0);
}

#[gpui::test]
fn portable_save_rechecks_local_pin_after_ordinary_remote_release(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    let before = "[lemonade]\nhardware_profile_initialized=true\n[chat]\nrouting_preference='performance'\npreferred_device='cpu'\n[chat.cpu]\nmodel='A'\n";
    std::fs::write(&path, before).unwrap();
    let server = FakeLemonade::configured();
    let remote = json!({"id":"lab.Qwen3-GGUF","checkpoint":"Qwen3-GGUF","recipe":"cloud","labels":["cloud","chat"],"cloud_provider":"lab","downloaded":true});
    server.respond("/v1/system-info", Some(json!({
        "cloud":{"providers":[{"name":"lab","wire_format":"openai","runtime_key_set":true}]},
        "devices":{"cpu":{"available":true,"family":"x86_64"}},
        "recipes":{"llamacpp":{"backends":{"cpu":{"state":"installed","devices":["cpu"],"version":"test"}}}}
    })));
    server.respond("/internal/aliases", Some(json!({"aliases":[]})));
    server.respond("/v1/models/lab.Qwen3-GGUF", Some(remote.clone()));
    let inventory = |include_b| {
        let mut rows = vec![
            remote.clone(),
            json!({"id":"A","recipe":"llamacpp","labels":["chat"],"checkpoint":"a","downloaded":true}),
        ];
        if include_b {
            rows.push(json!({"id":"B","recipe":"llamacpp","labels":["chat"],"checkpoint":"b","downloaded":false}));
        }
        server.respond("/v1/models", Some(json!({"data":rows})));
    };
    inventory(true);
    let (_, settings, cx) = open_existing(cx, &server, &path);
    press(cx, "release-Performance-Chat(Cpu)");
    pin_model(cx, "backend-Chat-registration:B");
    press(cx, "advanced-details");
    press(cx, "local-models-only");
    press(cx, "remote-chat-lab.Qwen3-GGUF");
    press(cx, "local-Performance");
    settings.read_with(cx, |s, _| {
        assert!(s.draft.chat.remote_chat.is_none());
        assert_eq!(
            s.draft.chat_picker().chat.unwrap().as_str(),
            "registration:B"
        );
    });
    inventory(false);
    press(cx, "refresh-chat-profiles");
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |s, _| s.is_dirty()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn portable_save_refreshes_expired_workload_proposal_before_acquisition(cx: &mut TestAppContext) {
    use u_forge_core::{config::AutoChat, lemonade::LemonadeOwnership};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n[chat]\nrouting_preference='performance'\n[models]\nllm_model_preferences=['B']\n").unwrap();
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    pair.performance.workload.auto_chat = AutoChat::ReadyOnly;
    config.persist_backend_profiles(&pair).unwrap();
    let before = std::fs::read_to_string(&path).unwrap();
    let server = FakeLemonade::configured();
    let inventory = |cached: bool| {
        json!({"data":[
            {"id":"B","checkpoint":"model-B","recipe":"llamacpp","labels":["chat"],"downloaded":cached}
        ]})
    };
    server.respond("/v1/models", Some(inventory(false)));
    let connection = server.connection_with_ownership(LemonadeOwnership::Embedded);
    let (app, settings, cx) = open_portable(cx, connection, &path);
    let live = |cx: &mut VisualTestContext| {
        app.read_with(cx, |a, _| a.state.app_config.workload.auto_chat)
    };
    assert_eq!(live(cx), AutoChat::ReadyOnly);
    press(cx, "chat-recommended");
    settings.read_with(cx, |s, _| {
        assert!(s.draft.chat.unpinned_auto());
        assert_eq!(s.chooser.profiles.configured_target().unwrap().model, "B");
    });
    // A fresh discovery with the same route but different files is not
    // the proposal displayed in the editor.
    app.update(cx, |a, _| {
        a.state
            .lemonade_catalog
            .as_mut()
            .unwrap()
            .models
            .iter_mut()
            .find(|model| model.id == "B")
            .unwrap()
            .checkpoints
            .insert("projector".into(), "unreviewed".into());
    });
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |s, _| s.is_dirty()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert!(server.pulls().is_empty());
    press(cx, "refresh-chat-profiles");

    let reads = server.request_count("/v1/models?show_all=true");
    expire_inventory(&app, &settings, cx);
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |s, _| s.is_dirty()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert_eq!(live(cx), AutoChat::ReadyOnly);
    assert!(server.request_count("/v1/models?show_all=true") > reads);
    settings.read_with(cx, |s, _| {
        assert_eq!(s.chooser.profiles.configured_target().unwrap().model, "B");
    });
    assert!(server.pulls().is_empty());
    server.complete_next_pull(inventory(true));
    click(cx, "settings-save");
    assert_eq!(server.pulls(), ["B"]);
    assert_eq!(live(cx), AutoChat::Recommended);
    assert_eq!(AppConfig::load(&path).unwrap().workload.auto_chat, live(cx));
    assert_eq!(
        app.read_with(cx, |a, cx| a.chat_panel.read(cx).selected_chat_route())
            .as_deref(),
        Some("CPU · B")
    );
}

#[gpui::test]
fn portable_mixed_favorite_and_dormant_edits(cx: &mut TestAppContext) {
    for action in [
        "release-Performance-Chat(Npu)",
        "promote-Performance-Chat(Npu)",
    ] {
        for favorite_first in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("u-forge.toml");
            let before = "[lemonade]\nhardware_profile_initialized=true\n[chat]\nrouting_preference='performance'\npreferred_device='cpu'\n[chat.cpu]\nmodel='A'\n[chat.npu]\nmodel='A'\n";
            std::fs::write(&path, before).unwrap();
            let server = FakeLemonade::configured();
            let inventory = |include_b| {
                let mut rows = vec![
                    json!({"id":"A","recipe":"llamacpp","labels":["chat"],"checkpoint":"a","downloaded":true}),
                ];
                if include_b {
                    rows.push(json!({"id":"B","recipe":"llamacpp","labels":["chat"],"checkpoint":"b","downloaded":false}));
                }
                server.respond("/v1/models", Some(json!({"data":rows})));
            };
            inventory(true);
            let (_app, settings, window) = open_portable(cx, server.connection(), &path);
            if !favorite_first {
                press(window, action);
            }
            press(window, "advanced-details");
            press(window, "favorite-Remove-0");
            press(window, "favorite-Chat-registration:B");
            press(window, "advanced-details");
            if favorite_first {
                press(window, action);
            }
            settings.read_with(window, |s, _| {
                assert!(
                    s.draft
                        .chat_picker()
                        .lineup
                        .iter()
                        .any(|id| id.as_str() == "registration:B")
                );
                assert!(s.draft.chat.npu.model.is_none());
            });
            inventory(false);
            press(window, "refresh-chat-profiles");
            click(window, "settings-save");
            assert!(settings.read_with(window, |s, _| s.is_dirty()));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
            inventory(true);
            press(window, "refresh-chat-profiles");
            click(window, "settings-save");
            let saved = AppConfig::load(&path).unwrap();
            assert!(
                saved
                    .chat_picker()
                    .lineup
                    .iter()
                    .any(|id| id.as_str() == "registration:B")
            );
            assert!(saved.chat.npu.model.is_none());
            assert_eq!(
                saved.chat.logical_model.is_some(),
                action.starts_with("promote")
            );
            assert!(server.pulls().is_empty());
        }
    }
}

#[gpui::test]
fn idle_settings_keep_downloads_visible_without_polling(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
    let server = loom_server();
    server.respond("/v1/models", Some(models()));
    let (_app, settings, cx) = open_portable(cx, server.management_connection(), &path);
    let artifact = "artifact-Chat-gemma-4-E4B-it-gemma-4-E4B-it-Loom";
    expose(cx, artifact);
    let reads = server.request_count("/v1/models?show_all=true");
    // Age the rendered observation, not the connection generation. Moving
    // the app's start stamp before launch would simulate a different session.
    settings.update(cx, |view, cx| {
        view.chooser
            .catalog
            .as_mut()
            .unwrap()
            .topology_observation
            .expire_for_test();
        cx.notify();
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds(artifact).is_some(),
        "idle time hid the download"
    );
    assert_eq!(server.request_count("/v1/models?show_all=true"), reads);
    // Expiry shouldn't hide files or authorize a pull of a changed target.
    press(cx, artifact);
    let mut swapped = models();
    swapped["data"][1]["checkpoint"] = json!("replacement");
    server.respond("/v1/models", Some(swapped));
    press(cx, artifact);
    assert!(server.pulls().is_empty());
    assert!(server.request_count("/v1/models?show_all=true") > reads);
}

#[gpui::test]
fn portable_cache_rechecks_artifact_without_editing_a_legacy_draft(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    let before = "[lemonade]\nhardware_profile_initialized=true\n[chat]\nrouting_preference='performance'\npreferred_device='cpu'\n[chat.cpu]\nmodel='A'\n[chat.npu]\nmodel='dormant'\n";
    std::fs::write(&path, before).unwrap();
    let server = loom_server();
    server.respond("/v1/models", Some(models()));
    let (_app, settings, cx) = open_portable(cx, server.management_connection(), &path);
    let artifact = "artifact-Chat-gemma-4-E4B-it-gemma-4-E4B-it-Loom";
    let expect_action = |cx: &mut VisualTestContext, action: &str| {
        cx.update(|w, _| {
            let label = format!("{action} · gemma-4-E4B-it-Loom");
            assert!(
                gpui::base::test_support::snapshots(w)
                    .iter()
                    .any(|node| node.label() == Some(label.as_str())),
                "missing {label}"
            );
        });
    };
    expose(cx, artifact);
    expect_action(cx, "Download");
    press(cx, artifact);
    expect_action(cx, "Confirm");
    let mut replacement = models();
    replacement["data"][1]["checkpoints"] =
        json!({"main":"loom-fun/unsloth-gemma-4-E4B-it-loom","projector":"new"});
    server.respond("/v1/models", Some(replacement.clone()));
    press(cx, artifact);
    assert!(server.pulls().is_empty());
    replacement["data"][1]["downloaded"] = json!(true);
    server.complete_next_pull(replacement);
    press(cx, artifact);
    press(cx, artifact);
    assert_eq!(server.pulls(), ["gemma-4-E4B-it-Loom"]);
    expect_action(cx, "Downloaded");
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    pin_model(cx, "backend-Chat-gemma-4-E4B-it");
    settings.read_with(cx, |s, _| {
        assert_eq!(s.draft.chat.cpu.model.as_deref(), Some("A"));
        assert!(s.chooser.profiles.preview(&s.draft.chat).profile.is_none());
    });
    press(cx, "release-Performance-Chat(Cpu)");
    settings.read_with(cx, |s, _| {
        assert!(s.draft.chat.cpu.model.is_none());
        assert_eq!(s.draft.chat.preferred_device, ChatDevice::Cpu);
        assert_eq!(s.draft.chat.npu.model.as_deref(), Some("dormant"));
        assert_eq!(
            s.chooser
                .profiles
                .preview(&s.draft.chat)
                .profile
                .unwrap()
                .model,
            GGUF
        );
    });
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    server.respond("/v1/models", Some(json!({"data":[]})));
    press(cx, "refresh-chat-profiles");
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |s, _| s.is_dirty()));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert_eq!(server.pulls(), ["gemma-4-E4B-it-Loom"]);
}

#[gpui::test]
fn portable_cache_rechecks_chat_capability_without_system_info(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
    let server = loom_server();
    let mut rows = models();
    server.respond("/v1/models", Some(rows.clone()));
    server.respond("/v1/system-info", None);
    let (_, settings, cx) = open_portable(cx, server.management_connection(), &path);
    let artifact = "artifact-Chat-gemma-4-E4B-it-gemma-4-E4B-it-Loom";
    press(cx, artifact);
    rows["data"][1]["labels"] = json!(["embeddings"]);
    server.respond("/v1/models", Some(rows));
    press(cx, artifact);
    assert!(server.pulls().is_empty());
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
}

#[gpui::test]
fn portable_cache_confirms_download_without_system_info(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
    let before = std::fs::read(&path).unwrap();
    let server = loom_server();
    let mut rows = models();
    server.respond("/v1/models", Some(rows.clone()));
    server.respond("/v1/system-info", None);
    let (app, settings, cx) = open_portable(cx, server.management_connection(), &path);
    let draft =
        |cx: &mut VisualTestContext| settings.read_with(cx, |s, _| s.draft.backend_profiles());
    let route = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, cx| app.chat_panel.read(cx).selected_chat_route())
    };
    let initial = draft(cx);
    let active = route(cx);
    let artifact = "artifact-Chat-gemma-4-E4B-it-gemma-4-E4B-it-Loom";
    press(cx, artifact);
    assert!(server.pulls().is_empty());

    // Backend discovery stays unavailable through confirmation and readback.
    rows["data"][1]["downloaded"] = json!(true);
    server.complete_next_pull(rows);
    press(cx, artifact);
    assert_eq!(server.pulls(), ["gemma-4-E4B-it-Loom"]);
    cx.update(|w, _| {
        assert!(
            gpui::base::test_support::snapshots(w)
                .iter()
                .any(|node| node.label() == Some("Downloaded · gemma-4-E4B-it-Loom"))
        );
    });
    assert_eq!(server.request_count("/v1/install"), 0);
    assert_eq!(route(cx), active);
    assert_eq!(draft(cx), initial);
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[gpui::test]
fn portable_engine_matrix_preserves_the_profile_choice(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
    let server = FakeLemonade::configured();
    let qwen = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL";
    let mut inventory = models();
    inventory["data"][0]["size"] = json!(5.97);
    inventory["data"][1]["size"] = json!(8.0);
    inventory["data"][1]["downloaded"] = json!(true);
    let rows = inventory["data"].as_array_mut().unwrap();
    rows.truncate(2);
    for (name, recipe) in [
        ("Qwen4-35B-A3B-Gufo", "gufo"),
        ("Qwen4-35B-A3B-GGUF", "llamacpp"),
    ] {
        rows.push(json!({"id":name,"recipe":recipe,"checkpoint":qwen,"labels":["chat"],"size":22.0,"downloaded":true}));
    }
    server.respond("/v1/models", Some(inventory));
    let hardware = |amd: bool, vram: f64| {
        let gpu = if amd { "amd_gpu" } else { "nvidia_gpu" };
        let vendor = if amd { "rocm" } else { "cuda" };
        let engine = json!({"state":"installed","devices":[gpu]});
        server.respond("/v1/system-info",Some(json!({
            "Physical Memory":"64 GB",
            "devices":{"cpu":{"available":true},(gpu):[{"family":if amd{"gfx1151"}else{"ampere"},"available":true,"integrated":amd,"vram_gb":vram}],
                "amd_npu":{"available":amd,"family":"XDNA2"}},
            "recipes":{"llamacpp":{"backends":{"cpu":{"state":"installed","devices":["cpu"]},(vendor):engine,"vulkan":engine}},
                "gufo":{"backends":{"rocm":engine}},"loom":{"backends":{"hrx":engine}}}
        })));
    };
    hardware(true, 64.);
    let (app, settings, cx) = open_portable(cx, server.connection(), &path);
    let check = |cx: &mut VisualTestContext, base: &str, recipe: &str, backend: &str| {
        settings.read_with(cx, |s, _| {
            let p = s.chooser.profiles.preview(&s.draft.chat).profile.unwrap();
            assert_eq!(p.logical.as_str(), base);
            assert_eq!((p.recipe(), p.backend()), (recipe, backend));
        });
    };
    pin_model(cx, "backend-Chat-Qwen4-35B-A3B");
    check(cx, "Qwen4-35B-A3B", "gufo", "rocm");
    pin_model(cx, "backend-Chat-gemma-4-E4B-it");
    check(cx, BASE, "loom", "hrx");
    press(cx, "runtime-vulkan");
    check(cx, BASE, "llamacpp", "vulkan");
    press(cx, "runtime-vendor");
    check(cx, BASE, "loom", "hrx");
    hardware(false, 12.);
    press(cx, "refresh-chat-profiles");
    check(cx, BASE, "llamacpp", "cuda");
    press(cx, "runtime-vulkan");
    check(cx, BASE, "llamacpp", "vulkan");
    press(cx, "runtime-vendor");
    pin_model(cx, "backend-Chat-Qwen4-35B-A3B");
    check(cx, "Qwen4-35B-A3B", "llamacpp", "cpu");
    press(cx, "base-Chat-auto");
    check(cx, BASE, "llamacpp", "cuda");
    assert!(settings.read_with(cx, |s, _| s.draft.chat.unpinned_auto()));
    pin_model(cx, "backend-Chat-gemma-4-E4B-it");
    hardware(false, 2.);
    press(cx, "refresh-chat-profiles");
    check(cx, BASE, "llamacpp", "cpu");
    assert!(settings.read_with(cx, |s, _| {
        !s.chooser.profiles.insufficient_capacity().is_empty()
    }));
    assert!(app.read_with(cx, |a, _| a.state.app_config.chat.logical_model.is_none()));
    assert!(server.pulls().is_empty());
    click(cx, "settings-save");
    assert_eq!(
        app.read_with(cx, |a, cx| a
            .chat_panel
            .read(cx)
            .selected_chat_route()
            .unwrap()),
        format!("CPU · {GGUF}")
    );
}

#[gpui::test]
fn portable_save_drains_turn_and_activates_preview_without_repinning(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
    let server = cpu_gpu_server();
    server.respond("/v1/models", Some(models()));
    let turns = server.hold_turns();
    let (app, settings, cx) = open_portable(cx, server.connection(), &path);
    let (panel, rt) = app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
    pin_model(cx, "backend-Chat-gemma-4-E4B-it");
    click(cx, "settings-save");
    let turn = panel.update(cx, |p, cx| p.send_cpu_test_message("first", cx));
    let held = turns
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert_eq!(held.request["model"], GGUF);
    assert_eq!(server.loaded_options()["llamacpp_backend"], "cuda");
    settings.update(cx, |s, cx| {
        s.switch_profile(PowerSaver, cx);
        assert_eq!(
            s.chooser
                .profiles
                .preview(&s.draft.chat)
                .profile
                .unwrap()
                .backend(),
            "cpu"
        );
        cx.emit(SettingsSaveRequested);
    });
    assert!(settings.read_with(cx, |s, _| s.chooser.live_pending));
    assert_eq!(
        panel.read_with(cx, |p, _| p.selected_chat_route().unwrap()),
        format!("GPU · {GGUF}")
    );
    held.reply.send(done(GGUF)).unwrap();
    rt.block_on(turn).unwrap();
    cx.run_until_parked();
    assert_eq!(
        panel.read_with(cx, |p, _| p.selected_chat_route().unwrap()),
        format!("CPU · {GGUF}")
    );
    let turn = panel.update(cx, |p, cx| p.send_cpu_test_message("second", cx));
    let held = turns
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap();
    assert_eq!(held.request["model"], GGUF);
    assert_eq!(server.loaded_options()["llamacpp_backend"], "cpu");
    held.reply.send(done(GGUF)).unwrap();
    rt.block_on(turn).unwrap();
    cx.run_until_parked();
    let saved = AppConfig::load(&path).unwrap();
    assert!(saved.chat.logical_model.is_none());
    assert_eq!(
        saved
            .backend_profiles()
            .picker(Performance)
            .chat
            .unwrap()
            .as_str(),
        BASE
    );
    assert_eq!(saved.chat.preferred_device, ChatDevice::Auto);
    assert!(saved.chat.cpu.model.is_none() && saved.chat.gpu.model.is_none());
}
