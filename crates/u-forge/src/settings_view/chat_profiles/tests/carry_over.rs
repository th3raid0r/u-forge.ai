use super::*;
use serde_json::json;
use std::{fs, path::Path, process::Command};
use u_forge_core::{config::UserPaths, lemonade::LemonadeOwnership};

// The unmodified defaults/config/u-forge.toml from v0.1.1 (31acc767).
fn seed_released_profile(root: &Path) {
    let data = root.join("data/u-forge");
    let config = root.join("config/u-forge");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::write(data.join(".defaults-revision"), "1\n").unwrap();
    // Reproduce the released launcher's path substitutions and a saved GPU choice.
    let profile = include_str!("v0.1.1.toml")
        .replace("./data/db", data.join("db").to_str().unwrap())
        .replace("./defaults/", &format!("{}/defaults/", data.display()))
        .replace(
            "hardware_profile_initialized = false",
            "hardware_profile_initialized = true",
        )
        .replace("Gemma-4-E4B-it-GGUF", "Saved-GGUF")
        .replace("font_size = 16.0", "font_size = 18.0")
        .replace("max_loaded_models = 2", "max_loaded_models = 3");
    fs::write(config.join("u-forge.toml"), profile).unwrap();
}

#[gpui::test]
fn desktop_profile_restart(cx: &mut TestAppContext) {
    // Isolate XDG discovery without changing the environment of concurrent tests.
    // A new process for each launch also discards the GPUI and serving state.
    let Ok(phase) = std::env::var("UFORGE_FIXTURE_LAUNCH") else {
        for released in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            if released {
                seed_released_profile(root);
            }
            for launch in ["save", "restart", "missing"] {
                let status = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        std::thread::current().name().unwrap(),
                        "--nocapture",
                    ])
                    .current_dir(root)
                    .env_clear()
                    .env("HOME", root)
                    .env("XDG_CONFIG_HOME", root.join("config"))
                    .env("XDG_DATA_HOME", root.join("data"))
                    .env("XDG_CACHE_HOME", root.join("cache"))
                    .env("UFORGE_FIXTURE_LAUNCH", launch)
                    .env("UFORGE_FIXTURE_RELEASED", released.to_string())
                    .status()
                    .unwrap();
                assert!(status.success(), "{launch}, released={released}");
                assert!(root.join("data/u-forge/db/knowledge.db").is_file());
            }
        }
        return;
    };
    let released = std::env::var("UFORGE_FIXTURE_RELEASED").unwrap() == "true";
    let defaults = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults");
    let paths = UserPaths::discover().unwrap();
    let root = std::env::current_dir().unwrap();
    assert_eq!(paths.config_dir, root.join("config/u-forge"));
    assert_eq!(paths.data_dir, root.join("data/u-forge"));
    assert_eq!(paths.cache_dir, root.join("cache/u-forge"));
    let config = AppConfig::load_user(&defaults).unwrap();
    assert_eq!(config.storage.db_path, paths.db_dir);
    assert!(paths.cache_dir.join("lemonade").is_dir());
    assert!(
        paths
            .defaults_dir
            .join("example_data/asterion/manifest.json")
            .is_file()
    );
    assert!(config.chat.local_models_only);
    assert_eq!(
        config.chat.max_tool_turns,
        if released {
            5
        } else {
            ChatConfig::default_max_tool_turns()
        }
    );
    assert_eq!(config.ui.font_size, if released { 18.0 } else { 16.0 });
    assert_eq!(
        config.lemonade.max_loaded_models,
        if released { 3 } else { 2 }
    );
    assert_eq!(
        config.chat.gpu.model.as_deref(),
        (released && phase == "save").then_some("Saved-GGUF")
    );
    assert_eq!(config.chat.npu.model.as_deref(), Some("gemma4-it-e4b-FLM"));
    if phase != "save" {
        assert_eq!(
            config.chat_picker().chat.unwrap().as_str(),
            "registration:Picked-GGUF"
        );
    }

    let server = cpu_gpu_server();
    let mut models = vec!["Saved-GGUF"];
    if phase != "missing" {
        models.push("Picked-GGUF");
    }
    // Both embedding lanes and reranking are cached too: on first launch the
    // GPU hardware profile enables HQ and would otherwise request its weights.
    let mut rows = crate::startup_tests::configured_models();
    rows.retain(|row| row["id"] != "Gemma-4-E4B-it-GGUF");
    for row in &mut rows {
        row["downloaded"] = json!(true);
    }
    rows.extend(models.into_iter().map(|id| {
        json!({"id": id, "checkpoint": id, "downloaded": true,
                   "labels": ["chat"], "recipe": "llamacpp"})
    }));
    server.respond("/v1/models", Some(json!({"data":rows})));
    let turns = server.hold_turns();
    cx.update(UiTheme::init);
    server.respond(
        "/internal/config",
        Some(json!({"max_loaded_models": if released { 3 } else { 2 }})),
    );
    let connection = server.connection_with_ownership(LemonadeOwnership::Embedded);
    let (app, settings, cx) = open_config(cx, connection, config);
    let (panel, rt) = app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
    let dispatch = |cx: &mut VisualTestContext, expected: &'static str| {
        // Managed sends first queue for discovery. Join before GPUI polls
        // the observer for the asynchronously created run.
        let _observer = app.update(cx, |_, cx| {
            cx.observe(&panel, move |_, panel, cx| {
                if let Some(task) = panel.read(cx).test_completion() {
                    let turn = turns
                        .recv_timeout(std::time::Duration::from_secs(3))
                        .unwrap();
                    turn.reply.send(done(expected)).unwrap();
                    rt.block_on(task).unwrap();
                    assert_eq!(turn.request["model"], expected);
                }
            })
        });
        panel.update(cx, |p, cx| p.queue_startup_turn(cx));
        cx.run_until_parked();
        assert_eq!(server.request_count("/v1/chat/completions"), 1);
        assert_eq!(server.loaded_options()["model_name"], expected);
    };
    match phase.as_str() {
        "save" => {
            if released {
                dispatch(cx, "Saved-GGUF");
                // A logical choice must not silently supersede an imported exact pin.
                click(cx, "advanced-details");
                press(cx, "release-Performance-Chat(Gpu)");
            }
            pin_model(cx, "backend-Chat-registration:Picked-GGUF");
            click(cx, "settings-save");
            assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
        }
        "restart" => dispatch(cx, "Picked-GGUF"),
        "missing" => {
            assert!(
                panel
                    .read_with(cx, |p, _| p.selected_chat_route())
                    .is_none()
            );
            settings.read_with(cx, |s, _| {
                let preview = s.chat_choices().unwrap().preview(&s.draft.chat);
                assert!(preview.reason.contains("unavailable"), "{}", preview.reason);
            });
        }
        _ => unreachable!(),
    }
    assert!(server.request_count("/internal/config") > 0);
    assert_eq!(server.request_count("/internal/set"), 0);
    assert_eq!(server.pulls(), Vec::<String>::new());
}
