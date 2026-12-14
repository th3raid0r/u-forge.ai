use super::*;
use u_forge_core::config::{AutoChat, BackgroundIndexing, SearchAdmission, WorkloadPlan};

#[gpui::test]
fn workload_drafts_save_reopen_discard_and_handoff_without_changing_models(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(
        &path,
        "[lemonade]\nhardware_profile_initialized=true\n[chat]\nrouting_preference='performance'\npreferred_device='cpu'\n[chat.cpu]\nmodel='Chat-GGUF'\n",
    )
    .unwrap();
    let server = cpu_gpu_server();
    let (app, settings, cx) = open_existing(cx, &server, &path);
    let mut expected = settings.read_with(cx, |s, _| s.draft.backend_profiles());
    let activity = |cx: &mut VisualTestContext| {
        settings.read_with(cx, |s, _| {
            crate::settings_view::workload::activity(s.draft.workload)
        })
    };
    expected.performance.workload = WorkloadPlan {
        auto_chat: AutoChat::PreferReady,
        indexing: BackgroundIndexing::Balanced,
        search_admission: SearchAdmission::Immediate,
    };
    expected.power_saver.workload = WorkloadPlan {
        auto_chat: AutoChat::ReadyOnly,
        indexing: BackgroundIndexing::Responsive,
        search_admission: SearchAdmission::Bounded,
    };
    assert_eq!(activity(cx), "Default");
    press(cx, "chat-prefer-ready");
    assert_eq!(activity(cx), "Custom");
    press(cx, "index-balanced");
    assert_eq!(activity(cx), "Balanced");
    press(cx, "search-immediate");
    press(cx, "activity-default");
    assert_eq!(activity(cx), "Default");
    press(cx, "activity-balanced");
    press(cx, "policy-saver");
    assert_eq!(activity(cx), "Default");
    press(cx, "activity-live");
    assert_eq!(activity(cx), "Live session");
    press(cx, "policy-performance");
    assert_eq!(activity(cx), "Balanced");
    assert_eq!(
        settings.read_with(cx, |s, _| s.draft.backend_profiles()),
        expected
    );
    let live =
        |cx: &mut VisualTestContext| app.read_with(cx, |app, _| app.state.app_config.workload);
    assert_eq!(live(cx), WorkloadPlan::default());
    assert_eq!(
        AppConfig::load(&path).unwrap().workload,
        WorkloadPlan::default()
    );
    click(cx, "settings-save");
    assert_eq!(live(cx), expected.performance.workload);
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(saved.backend_profiles(), expected);
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.request_close_settings(window, cx);
            app.world_setup = None;
            app.open_backend_settings(window, cx);
        })
    });
    cx.run_until_parked();
    let reopened = app.read_with(cx, |app, _| app.settings_view.clone().unwrap());
    assert_eq!(
        reopened.read_with(cx, |s, _| s.draft.backend_profiles()),
        expected
    );
    press(cx, "search-bounded");
    press(cx, "chat-ready-only");
    assert_eq!(
        reopened.read_with(cx, |s, _| crate::settings_view::workload::activity(
            s.draft.workload
        )),
        "Custom"
    );
    press(cx, "chat-recommended");
    press(cx, "policy-saver");
    press(cx, "index-throughput");
    reopened.update(cx, |s, cx| s.discard(&saved, cx));
    assert_eq!(
        reopened.read_with(cx, |s, _| s.draft.backend_profiles()),
        expected
    );
    press(cx, "search-bounded");
    click(cx, "settings-save");
    assert_eq!(live(cx).search_admission, SearchAdmission::Bounded);
    assert_eq!(AppConfig::load(&path).unwrap().workload, live(cx));
    // A batch-size-only edit must rebuild the active queues too.
    press(cx, "index-responsive");
    click(cx, "settings-save");
    assert_eq!(live(cx).indexing, BackgroundIndexing::Responsive);
    assert!(server.pulls().is_empty());
}
