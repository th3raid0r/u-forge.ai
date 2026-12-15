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
fn profile(path: &std::path::Path) {
    std::fs::write(path,"[lemonade]\nhardware_profile_initialized=true\n[chat]\nrouting_preference='performance'\nrerank=false\n[embedding.standard]\nnpu_enabled=false\nllamacpp_device='disabled'\n[models]\nllm_model_preferences=['A']\n").unwrap();
}
#[gpui::test]
fn portable_picker_lineup_refresh_discard_and_restart(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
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
        press(cx, "base-Chat-gemma-4-E4B-it");
        let labels = cx.update(|window, _| {
            gpui::base::test_support::snapshots(window)
                .into_iter()
                .filter(|node| node.label() == Some("Chat: gemma-4-E4B-it"))
                .collect::<Vec<_>>()
        });
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[0].role(), Some(gpui::Role::RadioButton));
        assert_eq!(labels[0].checked(), Some(true));
        press(cx, "favorite-Chat-registration:A");
        press(cx, "favorite-Chat-gemma-4-E4B-it");
        press(cx, "favorite-Up-1");
        press(cx, "policy-saver");
        settings.read_with(cx, |s, _| {
            assert_eq!(s.draft.logical_lineup[0].as_str(), BASE);
            assert_eq!(s.draft.chat.logical_model.as_ref().unwrap().as_str(), BASE);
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
    press(cx, "base-Chat-gemma-4-E4B-it");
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
fn portable_save_drains_turn_and_activates_preview_without_repinning(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    profile(&path);
    let server = cpu_gpu_server();
    server.respond("/v1/models", Some(models()));
    let turns = server.hold_turns();
    let (app, settings, cx) = open_portable(cx, server.connection(), &path);
    let (panel, rt) = app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
    press(cx, "base-Chat-gemma-4-E4B-it");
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
    assert_eq!(saved.chat.logical_model.unwrap().as_str(), BASE);
    assert_eq!(saved.chat.preferred_device, ChatDevice::Auto);
    assert!(saved.chat.cpu.model.is_none() && saved.chat.gpu.model.is_none());
}
