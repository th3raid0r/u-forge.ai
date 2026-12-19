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
        assert_eq!(rows[0].0, "Auto");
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
