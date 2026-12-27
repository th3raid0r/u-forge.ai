use super::*;
use gpui::{Bounds, Pixels, ScrollDelta, ScrollEvent, point, size};
use serde_json::json;

mod migration;
mod portable;
pub(super) use portable::pin_model;
mod workload;

#[gpui::test]
fn power_profile_placement_is_explicit_and_scoped(cx: &mut TestAppContext) {
    use u_forge_core::LlamaCppDevice::{Auto, Disabled};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(
        &path,
        r#"
[lemonade]
hardware_profile_initialized = true
[chat]
rerank = true
[embedding.standard]
npu_enabled = false
llamacpp_device = 'cpu'
[reranking]
llamacpp_device = 'gpu'
"#,
    )
    .unwrap();
    let server = cpu_gpu_server();
    let (_app, settings, cx) = open_portable(cx, server.connection(), &path);
    let original = AppConfig::load(&path).unwrap();
    let draft =
        |cx: &mut VisualTestContext| settings.read_with(cx, |s, _| s.draft.backend_profiles());
    let mut expected = original.backend_profiles();
    assert!(cx.debug_bounds("settings-standard-npu").is_none());
    assert!(cx.debug_bounds("settings-standard-llama").is_none());
    press(cx, "advanced-details");
    expose(cx, "settings-standard-npu");
    expose(cx, "settings-standard-llama");
    press(cx, "advanced-details");
    press(cx, "policy-saver");
    press(cx, "policy-performance");
    assert_eq!(draft(cx), expected);

    press(cx, "standard-follow");
    expected.performance.embedding.standard.npu_enabled = true;
    expected.performance.embedding.standard.llamacpp_device = Auto;
    assert_eq!(draft(cx), expected);
    press(cx, "standard-disable");
    let disabled = draft(cx).performance.embedding.standard;
    assert!(!disabled.npu_enabled);
    assert_eq!(disabled.llamacpp_device, Disabled);
    press(cx, "standard-enable");
    assert_eq!(draft(cx), expected);
    press(cx, "rerank-follow");
    assert_eq!(
        AppConfig::load(&path).unwrap().backend_profiles(),
        original.backend_profiles()
    );
    settings.update(cx, |s, cx| s.discard(&original, cx));
    assert_eq!(draft(cx), original.backend_profiles());

    press(cx, "rerank-follow");
    press(cx, "standard-follow");
    expected.performance.reranking.llamacpp_device = Auto;
    assert_eq!(draft(cx), expected);
    click(cx, "settings-save");
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), expected);
}

#[gpui::test]
fn power_profile_placement_keeps_exact_pins_and_disabled_roles(cx: &mut TestAppContext) {
    use u_forge_core::{
        LlamaCppDevice::{Auto, Disabled},
        config::{ExactSelection, ExecutionTarget},
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n").unwrap();
    let config = AppConfig::load(&path).unwrap();
    let mut expected = config.backend_profiles();
    let profile = &mut expected.performance;
    profile.selections.standard = Some(ExactSelection {
        model: "Pinned".into(),
        target: ExecutionTarget::Cpu,
    });
    profile.embedding.standard.npu_enabled = false;
    profile.embedding.standard.llamacpp_device = u_forge_core::LlamaCppDevice::Cpu;
    profile.reranking.llamacpp_device = Disabled;
    profile.chat.rerank = true;
    config.persist_backend_profiles(&expected).unwrap();

    let server = cpu_gpu_server();
    server.respond("/v1/models", Some(json!({"data":[
        {"id":"Rank","recipe":"llamacpp","labels":["reranking"],"checkpoint":"rank","downloaded":false}
    ]})));
    let (_app, settings, cx) = open_portable(cx, server.connection(), &path);
    let draft =
        |cx: &mut VisualTestContext| settings.read_with(cx, |s, _| s.draft.backend_profiles());
    assert_eq!(draft(cx), expected);
    press(cx, "base-Reranking-registration:Rank");
    assert_eq!(draft(cx).performance, expected.performance);
    expected = draft(cx);
    press(cx, "standard-follow");
    expected.performance.embedding.standard.npu_enabled = true;
    expected.performance.embedding.standard.llamacpp_device = Auto;
    assert_eq!(draft(cx), expected);
    press(cx, "rerank-enable");
    expected.performance.reranking.llamacpp_device = Auto;
    assert_eq!(draft(cx), expected);
}

fn wheel(cx: &mut VisualTestContext, position: gpui::Point<Pixels>, dy: f32) {
    cx.simulate_event(ScrollEvent {
        position,
        delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
        ..Default::default()
    });
    cx.run_until_parked();
}

fn expose(cx: &mut VisualTestContext, id: &'static str) -> Bounds<Pixels> {
    let viewport = cx.debug_bounds("settings-viewport").unwrap();
    for _ in 0..32 {
        let bounds = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"));
        assert!(
            bounds.size.width > px(0.)
                && bounds.size.height > px(0.)
                && bounds.left() >= viewport.left()
                && bounds.right() <= viewport.right(),
            "{id} {bounds:?} clipped by {viewport:?}"
        );
        if bounds.top() >= viewport.top() && bounds.bottom() <= viewport.bottom() {
            return bounds;
        }
        let dy = if bounds.top() < viewport.top() {
            96.
        } else {
            -96.
        };
        wheel(
            cx,
            point(viewport.right() - px(1.), viewport.bottom() - px(3.)),
            dy,
        );
    }
    panic!(
        "{id} unreachable: {:?} in {viewport:?}",
        cx.debug_bounds(id)
    );
}

pub(super) fn press(cx: &mut VisualTestContext, id: &'static str) {
    expose(cx, id);
    click(cx, id);
}

#[gpui::test]
fn inline_inventory_scrolls_and_never_selects_on_download(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("u-forge.toml");
    std::fs::write(&path,"[lemonade]\nhardware_profile_initialized=true\n[chat]\npreferred_device='cpu'\n[chat.cpu]\nmodel='A'\n").unwrap();
    let before = std::fs::read(&path).unwrap();
    let server = FakeLemonade::configured();
    let rows = ('A'..='Z').map(|letter|json!({"id":letter.to_string(),"checkpoint":format!("model-{letter}"),"recipe":"llamacpp","labels":["chat"],"downloaded":letter=='A'})).collect::<Vec<_>>();
    server.respond("/v1/models", Some(json!({"data":rows})));
    let (app, settings, cx) = open_with_connection(cx, server.management_connection(), &path);
    let service = app.read_with(cx, |app, _| app.setup_panel.clone());
    for (w, h) in [(1440., 900.), (1024., 640.)] {
        cx.simulate_resize(size(px(w), px(h)));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let header = expose(cx, "backend-service");
        let viewport = cx.debug_bounds("settings-viewport").unwrap();
        let list = expose(cx, "chat-inventory");
        let select = expose(cx, "favorite-Chat-registration:B");
        let download = expose(cx, "artifact-Chat-registration:B-B");
        assert!(select.right() <= download.left());
        assert!(
            select.top() >= list.top() && select.bottom() <= list.bottom(),
            "select {select:?}, list {list:?}"
        );
        // Drag the live thumb across row height, then release over a cache action.
        let thumb = point(
            list.right() - gpui::component::scroll::Scrollbar::width() / 2.,
            list.top() + px(12.),
        );
        assert!(download.right() < thumb.x);
        let left = gpui::MouseButton::Left;
        let mods = gpui::Modifiers::none();
        cx.simulate_mouse_move(thumb, None, mods);
        cx.simulate_mouse_down(thumb, left, mods);
        let end = point(thumb.x, download.center().y);
        cx.simulate_mouse_move(end, Some(left), mods);
        cx.simulate_mouse_up(download.center(), left, mods);
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("favorite-Chat-registration:B")
                .unwrap()
                .top()
                < select.top()
        );
        assert_eq!(cx.debug_bounds("chat-inventory").unwrap(), list);
        assert!(server.pulls().is_empty());
        assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
        wheel(cx, list.center(), 4000.);
        assert_eq!(
            cx.debug_bounds("favorite-Chat-registration:B").unwrap(),
            select
        );
        wheel(cx, select.center(), -96.);
        assert_eq!(cx.debug_bounds("chat-inventory").unwrap(), list);
        assert!(
            cx.debug_bounds("favorite-Chat-registration:B")
                .unwrap()
                .top()
                < select.top()
        );
        wheel(cx, select.center(), 96.);
        // Line wheel over the model label and pixel deltas over the cache
        // control must scroll the rows without moving the Settings viewport.
        let label = point(list.left() + px(30.), select.center().y);
        cx.simulate_event(ScrollEvent {
            position: label,
            delta: ScrollDelta::Lines(point(0., -1.)),
            ..Default::default()
        });
        cx.run_until_parked();
        let after_line = cx
            .debug_bounds("favorite-Chat-registration:B")
            .unwrap()
            .top();
        assert!(after_line < select.top());
        assert_eq!(cx.debug_bounds("chat-inventory").unwrap(), list);
        let cache = cx
            .debug_bounds("artifact-Chat-registration:B-B")
            .unwrap()
            .center();
        wheel(cx, cache, -12.);
        assert!(
            cx.debug_bounds("favorite-Chat-registration:B")
                .unwrap()
                .top()
                < after_line
        );
        assert_eq!(cx.debug_bounds("chat-inventory").unwrap(), list);
        wheel(cx, label, -4000.);
        assert_eq!(cx.debug_bounds("chat-inventory").unwrap(), list);
        assert!(
            cx.debug_bounds("favorite-Chat-registration:Z")
                .unwrap()
                .bottom()
                <= list.bottom()
        );
        wheel(cx, label, -24.);
        let shifted = cx.debug_bounds("chat-inventory").unwrap();
        assert!(shifted.top() < list.top());
        wheel(cx, shifted.center(), 4000.);
        assert_eq!(cx.debug_bounds("chat-inventory").unwrap(), shifted);
        wheel(cx, shifted.center(), 24.);
        assert_eq!(cx.debug_bounds("chat-inventory").unwrap(), list);
        assert_eq!(
            cx.debug_bounds("favorite-Chat-registration:B").unwrap(),
            select
        );
        let mut previous = list;
        for id in [
            "standard-heading",
            "hq-heading",
            "rerank-heading",
            "engine-heading",
        ] {
            let section = cx.debug_bounds(id).unwrap();
            assert!(
                section.top() >= previous.bottom(),
                "overlap {id}: {section:?}, {previous:?}"
            );
            previous = section;
        }
        assert!(cx.debug_bounds("provision-profile").is_none());
        assert!(cx.debug_bounds("install-components").is_none());
        let end = expose(cx, "engine-heading");
        assert_eq!(cx.debug_bounds("settings-viewport").unwrap(), viewport);
        assert!(cx.debug_bounds("backend-service").unwrap().top() < header.top());
        eprintln!(
            "{w}×{h} viewport={viewport:?} list={list:?} select={select:?} download={download:?} final={end:?}"
        );
    }
    press(cx, "backend-service");
    press(cx, "artifact-Chat-registration:A-A"); // inert check
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    press(cx, "policy-saver");
    let route = app.read_with(cx, |app, cx| app.chat_panel.read(cx).selected_chat_route());
    for (id, name) in [
        ("artifact-Chat-registration:B-B", "B"),
        (
            "cache-StandardEmbedding",
            "user.ggml-org/embeddinggemma-300M-GGUF",
        ),
        ("cache-HighQualityEmbedding", "Qwen3-Embedding-4B-GGUF"),
        ("cache-Reranking", "bge-reranker-v2-m3-GGUF"),
        ("cache-NpuEmbedding", "embed-gemma-300m-FLM"),
    ] {
        let mut expected = server.pulls();
        press(cx, id);
        assert_eq!(server.pulls(), expected, "external confirmation required");
        press(cx, id);
        expected.push(name.to_owned());
        assert_eq!(
            server.pulls(),
            expected,
            "{id}: {:?}",
            service.read_with(cx, |p, _| p.feedback())
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            route,
            app.read_with(cx, |app, cx| app.chat_panel.read(cx).selected_chat_route())
        );
        settings.read_with(cx, |s, _| {
            assert_eq!(s.draft.chat.cpu.model, None);
            assert_eq!(
                s.draft
                    .backend_profiles()
                    .performance
                    .chat
                    .cpu
                    .model
                    .as_deref(),
                Some("A")
            );
            assert_eq!(s.draft.chat.mode(), PowerSaver);
            assert!(s.is_dirty());
        });
    }
    server.respond("/v1/downloads",Some(json!({"downloads":[{"id":"model:B","status":"downloading","running":true,"percent":37}]})));
    press(cx, "service-recheck");
    press(cx, "artifact-Chat-registration:B-B");
    assert_eq!(server.request_count("/v1/downloads/control"), 0);
    press(cx, "artifact-Chat-registration:B-B");
    assert_eq!(server.request_count("/v1/downloads/control"), 1);
    assert_eq!(
        settings.read_with(cx, |s, _| s.draft.chat.cpu.model.clone()),
        None
    );
    pin_model(cx, "backend-Chat-registration:B");
    assert_eq!(
        settings.read_with(cx, |s, _| s
            .draft
            .chat_picker()
            .chat
            .unwrap()
            .as_str()
            .to_owned()),
        "registration:B"
    );
    assert_eq!(server.pulls().len(), 5);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}

#[gpui::test]
fn filters_keep_drafts_and_cache_actions_independent(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    let before = "[lemonade]\nhardware_profile_initialized=true\n[chat]\npreferred_device='cpu'\n[chat.cpu]\nmodel='Atlas'\n";
    std::fs::write(&path, before).unwrap();
    let server = cpu_gpu_server();
    let mut rows = vec![
        json!({"id":"Atlas","checkpoint":"atlas","recipe":"llamacpp","labels":["chat"],"downloaded":true}),
    ];
    for n in 0..25 {
        for label in ["chat", "reranking"] {
            let id = format!("{label}-Nova-{n}");
            rows.push(json!({"id":id,"checkpoint":id,"recipe":"llamacpp","labels":[label],"downloaded":false}));
        }
    }
    server.respond("/v1/models", Some(json!({"data": rows})));
    let (app, settings, cx) = open_with_connection(cx, server.management_connection(), &path);
    let draft =
        |cx: &mut VisualTestContext| settings.read_with(cx, |s, _| s.draft.backend_profiles());
    let initial = draft(cx);
    let route = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, cx| app.chat_panel.read(cx).selected_chat_route())
    };
    let active = route(cx);
    for (w, h) in [(1440., 900.), (1024., 640.)] {
        cx.simulate_resize(size(px(w), px(h)));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let list = expose(cx, "chat-inventory");
        wheel(cx, list.center(), -400.);
        press(cx, "chat-filter");
        let prior = cx
            .debug_bounds("favorite-Chat-registration:Atlas")
            .unwrap()
            .top();
        cx.simulate_keystrokes("pagedown");
        assert!(
            cx.debug_bounds("favorite-Chat-registration:Atlas")
                .unwrap()
                .top()
                < prior
        );
        cx.simulate_keystrokes("pageup");
        assert_eq!(
            cx.debug_bounds("favorite-Chat-registration:Atlas")
                .unwrap()
                .top(),
            prior
        );
        cx.simulate_input("ATLAS");
        expose(cx, "favorite-Chat-registration:Atlas");
        assert!(cx.debug_bounds("chat-empty").is_none());
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("zzzz");
        expose(cx, "chat-empty");
        expose(cx, "release-Performance-Chat(Cpu)");
        assert!(
            cx.debug_bounds("favorite-Chat-registration:chat-Nova-24")
                .is_none()
        );
        press(cx, "chat-clear");
        assert!(cx.debug_bounds("chat-empty").is_none());
        let top = expose(cx, "chat-inventory");
        assert!(
            cx.debug_bounds("favorite-Chat-registration:Atlas")
                .unwrap()
                .top()
                >= top.top()
        );
        // Clear returns focus to the field. Match all tokens in the model name or file ID.
        cx.simulate_input("CHAT nova-24");
        expose(cx, "favorite-Chat-registration:chat-Nova-24");
        assert!(
            cx.debug_bounds("favorite-Chat-registration:chat-Nova-23")
                .is_none()
        );
        press(cx, "Reranking-filter");
        cx.simulate_input("RERANK nova-17");
        expose(cx, "base-Reranking-registration:reranking-Nova-17");
        assert!(
            cx.debug_bounds("base-Reranking-registration:reranking-Nova-18")
                .is_none()
        );
        assert!(
            cx.debug_bounds("favorite-Chat-registration:chat-Nova-24")
                .is_some()
        );
        assert_eq!(draft(cx), initial);
        assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
        assert!(server.pulls().is_empty());
        press(cx, "Reranking-clear");
        if w > 1024. {
            press(cx, "chat-clear");
        }
    }
    press(cx, "artifact-Chat-registration:chat-Nova-24-chat-Nova-24");
    press(cx, "artifact-Chat-registration:chat-Nova-24-chat-Nova-24");
    assert_eq!(server.pulls(), ["chat-Nova-24"]);
    assert_eq!(draft(cx), initial);
    pin_model(cx, "backend-Chat-registration:chat-Nova-24");
    let edited = draft(cx);
    assert_eq!(
        edited.picker(Performance).chat.unwrap().as_str(),
        "registration:chat-Nova-24"
    );
    assert_eq!(
        edited.performance.chat.selection(),
        initial.performance.chat.selection()
    );
    press(cx, "chat-clear");
    cx.simulate_input("absent");
    press(cx, "service-recheck");
    expose(cx, "chat-empty");
    expose(cx, "base-Chat-auto");
    assert_eq!(draft(cx), edited);
    assert_eq!(route(cx), active);
    assert_eq!(server.pulls(), ["chat-Nova-24"]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
}

#[gpui::test]
fn managed_cache_and_save_share_one_missing_registration(cx: &mut TestAppContext) {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
    use u_forge_core::lemonade::LemonadeOwnership;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    let before = r#"[lemonade]
hardware_profile_initialized = true
[embedding]
high_quality_embedding = false
[embedding.standard]
npu_enabled = false
llamacpp_device = 'disabled'
[reranking]
llamacpp_device = 'disabled'
[chat]
preferred_device = 'cpu'
[chat.cpu]
model = 'A'
"#;
    std::fs::write(&path, before).unwrap();
    let server = FakeLemonade::configured();
    let inventory = |cached: bool| {
        json!({"data":[
            {"id":"A","checkpoint":"model-A","recipe":"llamacpp","labels":["chat"],"downloaded":true},
            {"id":"B","checkpoint":"model-B","recipe":"llamacpp","labels":["chat"],"downloaded":cached}
        ]})
    };
    server.respond("/v1/models", Some(inventory(false)));
    let connection = server.connection_with_ownership(LemonadeOwnership::Embedded);
    let (app, settings, cx) = open_with_connection(cx, connection, &path);
    let active = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, cx| app.chat_panel.read(cx).selected_chat_route())
    };
    assert!(active(cx).unwrap().ends_with(" · A"));
    assert!(server.pulls().is_empty());
    server.complete_next_pull(inventory(true));
    press(cx, "artifact-Chat-registration:B-B");
    assert_eq!(server.pulls(), ["B"]);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert!(active(cx).unwrap().ends_with(" · A"));
    settings.read_with(cx, |s, _| {
        assert_eq!(s.draft.chat.cpu.model.as_deref(), Some("A"));
        assert!(!s.is_dirty());
    });

    // Eviction leaves a completed durable job. Both callers see the same
    // missing row, but only the first may replace that job.
    server.respond(
        "/v1/downloads",
        Some(json!({"downloads":[{
            "id":"model:B", "status":"completed", "running":false
        }]})),
    );
    server.respond("/v1/downloads/control", Some(json!({"status":"ok"})));
    server.respond("/v1/models", Some(inventory(false)));
    press(cx, "service-recheck");
    press(cx, "release-Performance-Chat(Cpu)");
    pin_model(cx, "backend-Chat-registration:B");
    let cache = expose(cx, "artifact-Chat-registration:B-B").center();
    let save = cx.debug_bounds("settings-save").unwrap().center();
    server.complete_next_pull(inventory(true));
    let service = app.read_with(cx, |app, _| app.setup_panel.clone());
    let requested = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = requested.clone();
    let _sub = cx.update(|_, cx| {
        cx.subscribe(
            &service,
            move |_, event: &crate::setup_panel::CacheRequested, _| {
                observed.set(event.target.name() == "B");
            },
        )
    });
    // Dispatch both clicks before GPUI can drain either background task.
    cx.update(|window, cx| {
        for position in [cache, save] {
            window.dispatch_event(
                PlatformInput::MouseDown(MouseDownEvent {
                    position,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
            window.dispatch_event(
                PlatformInput::MouseUp(MouseUpEvent {
                    position,
                    button: MouseButton::Left,
                    click_count: 1,
                    ..Default::default()
                }),
                cx,
            );
        }
    });
    cx.run_until_parked();
    assert!(requested.get());
    assert_eq!(server.pulls(), ["B", "B"], "one pull per cache miss");
    assert_eq!(server.request_count("/v1/downloads/control"), 1);
    assert_eq!(
        AppConfig::load(&path)
            .unwrap()
            .chat_picker()
            .chat
            .unwrap()
            .as_str(),
        "registration:B"
    );
    assert!(active(cx).unwrap().ends_with(" · B"));
    press(cx, "artifact-Chat-registration:B-B");
    assert_eq!(server.pulls(), ["B", "B"]);
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
}

#[gpui::test]
fn inline_inventory_saves_a_missing_pin_but_rejects_a_removed_registration(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(
        &path,
        "[lemonade]\nhardware_profile_initialized=true\n[chat]\npreferred_device='cpu'\n",
    )
    .unwrap();
    let server = FakeLemonade::configured();
    let inventory = |checkpoint: &str| {
        json!({"data":[
            {"id":"B", "recipe":"llamacpp", "labels":["chat"], "checkpoint":checkpoint, "downloaded":false}
        ]})
    };
    server.respond("/v1/models", Some(inventory("original")));
    let (_app, settings, cx) = open_with_connection(cx, server.management_connection(), &path);
    pin_model(cx, "backend-Chat-registration:B");
    server.respond("/v1/models", Some(json!({"data":[]})));
    press(cx, "service-recheck");
    click(cx, "settings-save");
    assert!(settings.read_with(cx, |s, _| s.is_dirty()));
    assert!(AppConfig::load(&path).unwrap().chat_picker().chat.is_none());
    server.respond("/v1/models", Some(inventory("original")));
    press(cx, "service-recheck");
    click(cx, "settings-save");
    assert_eq!(
        AppConfig::load(&path)
            .unwrap()
            .chat_picker()
            .chat
            .unwrap()
            .as_str(),
        "registration:B"
    );
    assert!(
        server.pulls().is_empty(),
        "external Save is not management consent"
    );
    assert!(settings.read_with(cx, |s, _| s.chooser.profiles.choices().is_empty()));
}

#[gpui::test]
fn inline_inventory_offers_install_hq_and_first_run_offline(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(&path, "[embedding]\nhigh_quality_embedding=false\n").unwrap();
    let server = FakeLemonade::configured();
    server.respond(
        "/v1/system-info",
        Some(json!({
            "devices":{"cpu":{"available":true}},
            "recipes":{"llamacpp":{"backends":{"cpu":{"state":"installable","devices":["cpu"]}}}}
        })),
    );
    let (app, settings, cx) = open_with_connection(cx, server.management_connection(), &path);
    press(cx, "settings-hq");
    assert!(
        settings.read_with(cx, |s, _| s.draft.embedding.high_quality_embedding
            && s.is_dirty())
    );
    press(cx, "engine-llamacpp-cpu");
    assert_eq!(server.request_count("/v1/install"), 0);
    press(cx, "engine-llamacpp-cpu");
    assert_eq!(server.request_count("/v1/install"), 1);
    assert!(server.pulls().is_empty());
    press(cx, "setup-offline");
    assert!(app.read_with(cx, |app, _| app.world_setup.is_some()));
    assert!(
        settings.read_with(cx, |s, _| s.draft.embedding.high_quality_embedding
            && s.is_dirty())
    );
    assert!(
        !AppConfig::load(&path)
            .unwrap()
            .embedding
            .high_quality_embedding
    );
}

#[gpui::test]
fn inline_inventory_rechecks_the_exact_registration_before_showing_a_check(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n").unwrap();
    let server = FakeLemonade::configured();
    let inventory = |checkpoint: &str, downloaded: bool| {
        json!({"data":[
            {"id":"B", "recipe":"llamacpp", "labels":["chat"], "checkpoint":checkpoint, "downloaded":downloaded}
        ]})
    };
    server.respond("/v1/models", Some(inventory("original", false)));
    let (_app, settings, cx) = open_with_connection(cx, server.management_connection(), &path);
    // A swap between painting the row and acquiring the lock is not consent.
    press(cx, "artifact-Chat-registration:B-B");
    server.respond("/v1/models", Some(inventory("changed", false)));
    press(cx, "artifact-Chat-registration:B-B");
    assert!(server.pulls().is_empty());
    // A completed SSE stream without changed inventory must not show a check.
    server.complete_next_pull(inventory("changed", false));
    press(cx, "artifact-Chat-registration:B-B");
    press(cx, "artifact-Chat-registration:B-B");
    assert_eq!(server.pulls(), ["B"]);
    assert!(settings.read_with(cx, |s, _| {
        !s.chooser.catalog.as_ref().unwrap().models[0].downloaded
    }));
    server.complete_next_pull(inventory("changed", true));
    press(cx, "artifact-Chat-registration:B-B");
    press(cx, "artifact-Chat-registration:B-B");
    assert_eq!(server.pulls(), ["B", "B"]);
    assert!(settings.read_with(cx, |s, _| {
        s.chooser.catalog.as_ref().unwrap().models[0].downloaded
    }));
    press(cx, "artifact-Chat-registration:B-B");
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    assert_eq!(server.pulls(), ["B", "B"]);
    pin_model(cx, "backend-Chat-registration:B");
    assert_eq!(
        settings.read_with(cx, |s, _| s
            .draft
            .chat_picker()
            .chat
            .unwrap()
            .as_str()
            .to_owned()),
        "registration:B"
    );
}

#[gpui::test]
fn expert_context_round_trips_per_model_without_changing_batch_or_generation(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(
        &path,
        r#"[lemonade]
hardware_profile_initialized = true
[chat.gpu]
model = "Chat-GGUF"
max_tokens = 321
[models.load_params.Chat-GGUF]
batch_size = 512
"#,
    )
    .unwrap();
    let server = cpu_gpu_server();
    let (_, _settings, cx) = open_existing(cx, &server, &path);
    let baseline = AppConfig::load(&path).unwrap().backend_profiles();
    press(cx, "settings-expert");
    press(cx, "settings-context-Chat-GGUF-8192");
    click(cx, "settings-save");
    let mut expected = baseline.clone();
    expected
        .performance
        .models
        .load_params
        .get_mut("Chat-GGUF")
        .unwrap()
        .ctx_size = Some(8192);
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), expected);
    press(cx, "settings-context-Chat-GGUF-Auto");
    click(cx, "settings-save");
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), baseline);
}

#[gpui::test]
fn sampling_overrides_survive_save_and_clear_without_changing_generation(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    let legacy = r#"[lemonade]
hardware_profile_initialized = true
[chat.gpu]
model = "Chat-GGUF"
max_tokens = 321
temperature = 0.3
top_p = 0.9
frequency_penalty = 0.3
stop = ["END"]
[chat.npu]
top_k = 0
min_p = 0.05
presence_penalty = -0.5
repetition_penalty = 1.1
seed = 0
"#;
    std::fs::write(&path, legacy).unwrap();
    let server = cpu_gpu_server();
    let (_, settings, cx) = open_existing(cx, &server, &path);
    let mut expected = AppConfig::load(&path).unwrap().backend_profiles();
    press(cx, "settings-expert");
    press(cx, "settings-expert");
    assert_eq!(
        settings.read_with(cx, |s, _| s.draft.backend_profiles()),
        expected
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), legacy);

    press(cx, "settings-expert");
    press(cx, "sampling-copy-0");
    press(cx, "settings-sampling-top-p-clear");
    press(cx, "settings-sampling-on");
    press(cx, "sampling-copy-1");
    press(cx, "settings-sampling-temp-minus");
    press(cx, "sampling-remove-0");
    click(cx, "settings-save");
    let mut off = expected.sampling.legacy.remove(0).values;
    off.top_p = None;
    let mut on = expected.sampling.legacy[0].values;
    on.temperature = Some(0.);
    expected.sampling.set(chat_id(), false, off);
    expected.sampling.set(chat_id(), true, on);
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), expected);

    press(cx, "settings-sampling-defaults");
    click(cx, "settings-save");
    expected.sampling.set(chat_id(), true, Default::default());
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), expected);
}

#[gpui::test]
fn edit_both_profiles_save_once_reopen_and_change_only_inactive(cx: &mut TestAppContext) {
    use u_forge_core::lemonade::LemonadeOwnership;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    let before = "[lemonade]\nhardware_profile_initialized=true\n[chat.cpu]\ntemperature=0.4\n[embedding]\nhigh_quality_embedding=false\n[embedding.standard]\nnpu_enabled=false\nllamacpp_device='disabled'\n[reranking]\nllamacpp_device='disabled'\n";
    std::fs::write(&path, before).unwrap();
    let server = cpu_gpu_server();
    server.respond("/v1/models", Some(json!({"data":[
        {"id":"Chat-GGUF","recipe":"llamacpp","labels":["chat"],"checkpoint":"same","downloaded":true},
        {"id":"Pending","recipe":"llamacpp","labels":["chat"],"checkpoint":"pending","downloaded":false},
        {"id":"Rank","recipe":"llamacpp","labels":["reranking"],"checkpoint":"rank","downloaded":false}
    ]})));
    let (app, settings, cx) = open_with_connection(
        cx,
        server.connection_with_ownership(LemonadeOwnership::Embedded),
        &path,
    );
    let requests = server.request_count("/v1/models?show_all=true");
    let initial = settings.read_with(cx, |s, _| s.draft.backend_profiles());
    pin_model(cx, "backend-Chat-registration:Chat-GGUF");
    press(cx, "settings-expert");
    press(cx, "sampling-copy-0");
    press(cx, "settings-sampling-temp-plus");
    press(cx, "settings-standard-npu");
    press(cx, "policy-saver");
    pin_model(cx, "backend-Chat-registration:Pending");
    press(cx, "base-Reranking-registration:Rank");
    press(cx, "policy-performance");
    let draft = settings.read_with(cx, |s, _| s.draft.backend_profiles());
    assert_eq!(draft.active, Performance);
    assert_eq!(
        draft.picker(Performance).chat.unwrap().as_str(),
        "registration:Chat-GGUF"
    );
    assert_eq!(draft.sampling.get(&chat_id(), false).temperature, Some(0.5));
    assert_ne!(
        draft.performance.embedding.standard.npu_enabled,
        initial.performance.embedding.standard.npu_enabled
    );
    assert_eq!(draft.power_saver.embedding, initial.power_saver.embedding);
    assert_eq!(draft.sampling.legacy, initial.sampling.legacy);
    assert_eq!(
        draft.picker(PowerSaver).chat.unwrap().as_str(),
        "registration:Pending"
    );
    assert_eq!(
        draft.logical.reranking.as_ref().unwrap().as_str(),
        "registration:Rank"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert_eq!(server.request_count("/v1/models?show_all=true"), requests);
    assert!(server.pulls().is_empty());
    click(cx, "settings-save");
    assert_eq!(AppConfig::load(&path).unwrap().backend_profiles(), draft);
    assert!(server.pulls().is_empty());
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.request_close_settings(window, cx);
            app.world_setup = None;
            app.open_backend_settings(window, cx);
        })
    });
    cx.run_until_parked();
    let reopened = app.read_with(cx, |app, _| app.settings_view.clone().unwrap());
    press(cx, "advanced-details");
    assert_eq!(
        reopened.read_with(cx, |s, _| s.draft.backend_profiles()),
        draft
    );
    let reads = server.request_count("/v1/models?show_all=true");
    press(cx, "policy-saver");
    press(cx, "base-Chat-auto");
    press(cx, "policy-performance");
    click(cx, "settings-save");
    let saved = AppConfig::load(&path).unwrap().backend_profiles();
    assert_eq!(saved.performance, draft.performance);
    assert_eq!(saved.picker(PowerSaver).chat, None);
    assert_eq!(saved.logical.reranking, draft.logical.reranking);
    assert_eq!(server.request_count("/v1/models?show_all=true"), reads);
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn managed_refresh_updates_thinking_before_dispatch_and_reuses_unchanged_routes(
    cx: &mut TestAppContext,
) {
    use u_forge_core::lemonade::LemonadeOwnership;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n[chat]\npreferred_device='gpu'\nrerank=false\n[chat.gpu]\nmodel='Chat-GGUF'\n[embedding]\nhigh_quality_embedding=false\n[embedding.standard]\nnpu_enabled=false\nllamacpp_device='disabled'\n").unwrap();
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    pair.sampling.set(chat_id(), true, sample(0.75, None));
    pair.sampling.set(chat_id(), false, sample(0., None));
    config.persist_backend_profiles(&pair).unwrap();
    let server = cpu_gpu_server();
    let respond = |labels: &[&str]| {
        server.respond(
            "/v1/models",
            Some(json!({"data": [{
                "id": "Chat-GGUF", "recipe": "llamacpp", "labels": labels,
                "checkpoint": "same-gguf", "downloaded": true
            }]})),
        );
    };
    respond(&["chat", "reasoning"]);
    let (app, _, cx) = open_with_connection(
        cx,
        server.connection_with_ownership(LemonadeOwnership::Embedded),
        &path,
    );
    let (panel, rt, startup) = app.read_with(cx, |a, _| {
        (
            a.chat_panel.clone(),
            a.state.tokio_rt.clone(),
            a.startup.clone(),
        )
    });
    let activations = || {
        startup
            .events()
            .iter()
            .filter(|e| e.phase == "lemonade_activation_ui_apply")
            .count()
    };
    let initial = activations();
    assert_eq!(
        panel.read_with(cx, |p, _| p.active_sampling()),
        Some((chat_id(), true))
    );
    let turns = server.hold_turns();
    let (send, requests) = std::sync::mpsc::channel();
    let _observer = app.update(cx, |_, cx| {
        cx.observe(&panel, move |_, panel, cx| {
            if let Some(task) = panel.read(cx).test_completion() {
                let turn = turns
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap();
                send.send(turn.request).unwrap();
                turn.reply.send(done("Chat-GGUF")).unwrap();
                rt.block_on(task).unwrap();
            }
        })
    });
    let dispatch = |cx: &mut VisualTestContext| {
        let reads = server.request_count("/v1/models?show_all=true");
        panel.update(cx, |p, cx| p.queue_startup_turn(cx));
        cx.run_until_parked();
        assert!(server.request_count("/v1/models?show_all=true") > reads);
        let request = requests.try_recv().unwrap();
        assert_eq!(request["model"], "Chat-GGUF");
        assert_eq!(request["temperature"], 0.);
        assert_eq!(
            panel.read_with(cx, |p, _| p.active_sampling()),
            Some((chat_id(), false))
        );
    };
    respond(&["chat"]);
    dispatch(cx);
    assert_eq!(activations(), initial + 1);
    press(cx, "settings-expert");
    press(cx, "settings-sampling-on");
    press(cx, "settings-sampling-temp-plus");
    click(cx, "settings-save");
    assert_eq!(
        AppConfig::load(&path)
            .unwrap()
            .chat
            .sampling
            .get(&chat_id(), true),
        sample(0.85, None)
    );
    dispatch(cx);
    assert_eq!(activations(), initial + 1);
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn saver_gpu_save_dispatches_cached_target_and_inactive_edit_does_not_reload(
    cx: &mut TestAppContext,
) {
    use u_forge_core::{config::ExecutionTarget, lemonade::LemonadeOwnership};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n[chat]\nrouting_preference='power_saver'\npreferred_device='gpu'\nrerank=false\n[chat.gpu]\nmodel='Chat-GGUF'\n[embedding]\nhigh_quality_embedding=false\n[embedding.standard]\nnpu_enabled=false\nllamacpp_device='disabled'\n").unwrap();
    let server = cpu_gpu_server();
    let turns = server.hold_turns();
    server.respond("/v1/models", Some(json!({"data":[
        {"id":"Chat-GGUF","recipe":"llamacpp","labels":["chat"],"checkpoint":"Chat-GGUF","downloaded":true}
    ]})));
    let (app, _, cx) = open_with_connection(
        cx,
        server.connection_with_ownership(LemonadeOwnership::Embedded),
        &path,
    );
    let (panel, rt) = app.read_with(cx, |a, _| (a.chat_panel.clone(), a.state.tokio_rt.clone()));
    let route =
        |cx: &mut VisualTestContext| panel.read_with(cx, |p, _| p.selected_chat_route().unwrap());
    assert_eq!(route(cx), "GPU · Chat-GGUF");
    press(cx, "settings-expert");
    press(cx, "settings-sampling-temp-plus");
    assert!(cx.debug_bounds("chat-power-warning").is_some());
    click(cx, "settings-save");
    let saved = AppConfig::load(&path).unwrap().backend_profiles();
    assert_eq!(saved.active, PowerSaver);
    assert_eq!(
        saved.power_saver.chat.selection().unwrap().target,
        ExecutionTarget::Gpu
    );
    assert_eq!(route(cx), "GPU · Chat-GGUF");

    // Managed sends queue for discovery. Join the producer before the
    // deterministic GPUI dispatcher polls its completion observer.
    let _observer = app.update(cx, |_, cx| {
        cx.observe(&panel, move |_, panel, cx| {
            if let Some(task) = panel.read(cx).test_completion() {
                let turn = turns
                    .recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap();
                assert_eq!(turn.request["model"], "Chat-GGUF");
                turn.reply.send(done("Chat-GGUF")).unwrap();
                rt.block_on(task).unwrap();
            }
        })
    });
    let dispatch = |cx: &mut VisualTestContext| {
        panel.update(cx, |p, cx| p.queue_startup_turn(cx));
        cx.run_until_parked();
        assert_eq!(server.loaded_options()["llamacpp_backend"], "cuda");
    };
    dispatch(cx);
    let loads = server.request_count("/v1/load");
    assert!(loads > 0);
    let discoveries = server.request_count("/v1/models?show_all=true");
    press(cx, "policy-performance");
    pin_model(cx, "backend-Chat-registration:Chat-GGUF");
    press(cx, "policy-saver");
    click(cx, "settings-save");
    let edited = AppConfig::load(&path).unwrap().backend_profiles();
    assert_ne!(saved.performance, edited.performance);
    let mut expected = saved.clone();
    expected.picker_mut(Performance);
    assert_eq!(expected.power_saver, edited.power_saver);
    assert_eq!(route(cx), "GPU · Chat-GGUF");
    assert_eq!(
        server.request_count("/v1/models?show_all=true"),
        discoveries
    );
    dispatch(cx);
    assert_eq!(server.request_count("/v1/load"), loads);
    assert_eq!(server.request_count("/v1/chat/completions"), 2);
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn saver_gpu_then_auto_reopens_with_cpu_retrieval(cx: &mut TestAppContext) {
    use u_forge_core::lemonade::selector::retrieval::RetrievalPlan;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n[chat]\nrouting_preference='power_saver'\nrerank=true\n[embedding.standard]\nnpu_enabled=false\nllamacpp_device='cpu'\n[reranking]\nllamacpp_device='cpu'\n").unwrap();
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    let gpu = |model: &str| {
        Some(u_forge_core::config::ExactSelection {
            model: model.into(),
            target: u_forge_core::config::ExecutionTarget::Gpu,
        })
    };
    pair.power_saver.selections.standard = gpu("ggml-org/embeddinggemma-300M-GGUF");
    pair.power_saver.selections.reranking = gpu("Rank");
    config.persist_backend_profiles(&pair).unwrap();
    let server = cpu_gpu_server();
    server.respond("/v1/models", Some(json!({"data":[
        {"id":"Chat-GGUF","recipe":"llamacpp","labels":["chat"],"checkpoint":"same","downloaded":true},
        {"id":"ggml-org/embeddinggemma-300M-GGUF","recipe":"llamacpp","labels":["embeddings"],"checkpoint":"ggml-org/embeddinggemma-300M-GGUF:Q8_0","downloaded":true},
        {"id":"Rank","recipe":"llamacpp","labels":["reranking"],"checkpoint":"rank","downloaded":true}
    ]})));
    let (app, settings, cx) = open_existing(cx, &server, &path);
    let graph = app.read_with(cx, |app, _| app.state.graph.clone());
    let assert_cpu = |s: &SettingsView| {
        assert_eq!(s.draft.chat.mode(), PowerSaver);
        let plan =
            RetrievalPlan::for_startup(s.chooser.catalog.as_ref().unwrap(), &s.draft, &graph)
                .unwrap();
        assert_eq!(plan.standard.unwrap().backend.as_deref(), Some("cpu"));
        assert_eq!(plan.rerank.unwrap().backend.as_deref(), Some("cpu"));
    };
    press(cx, "settings-expert");
    press(cx, "settings-sampling-temp-plus");
    server.respond(
        "/v1/system-info",
        Some(json!({
            "devices":{"cpu":{"available":true}},
            "recipes":{"llamacpp":{"backends":{"cpu":{"state":"installed","devices":["cpu"]}}}}
        })),
    );
    press(cx, "refresh-chat-profiles");
    assert!(cx.debug_bounds("StandardEmbedding-missing").is_some());
    assert!(cx.debug_bounds("Reranking-missing").is_some());
    assert!(cx.debug_bounds("StandardEmbedding-power-warning").is_some());
    press(cx, "release-PowerSaver-Standard");
    assert!(cx.debug_bounds("Reranking-power-warning").is_some());
    press(cx, "release-PowerSaver-Reranking");
    settings.read_with(cx, |s, _| assert_cpu(s));
    click(cx, "settings-save");
    let saved = AppConfig::load(&path).unwrap().backend_profiles();
    assert!(saved.power_saver.selections.standard.is_none());
    assert!(saved.power_saver.selections.reranking.is_none());
    assert!(saved.sampling.get(&chat_id(), false).temperature.is_some());
    cx.update(|window, cx| {
        app.update(cx, |app, cx| {
            app.request_close_settings(window, cx);
            app.world_setup = None;
            app.open_backend_settings(window, cx);
        })
    });
    cx.run_until_parked();
    app.read_with(cx, |app, cx| {
        let view = app.settings_view.as_ref().unwrap().read(cx);
        assert_eq!(view.draft.backend_profiles(), saved);
        assert_cpu(view);
    });
}

#[gpui::test]
fn performance_gufo_requires_xdna_and_changed_inactive_row_blocks_save(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    let before = "[lemonade]\nhardware_profile_initialized=true\n";
    std::fs::write(&path, before).unwrap();
    let server = FakeLemonade::configured();
    server.respond("/v1/models",Some(json!({"data":[{"id":"Gufo","recipe":"gufo","labels":["chat"],"checkpoint":"gufo","downloaded":false}]})));
    let inventory = |available| {
        server.respond("/v1/system-info",Some(json!({
        "devices":{"cpu":{"available":true},"amd_gpu":[{"available":true,"family":"gfx1151"}],"amd_npu":{"available":available,"family":"XDNA2"}},
        "recipes":{"gufo":{"backends":{"rocm":{"state":"installed","devices":["amd_gpu"]}}}}
    })))
    };
    inventory(true);
    let (_, settings, cx) = open_existing(cx, &server, &path);
    pin_model(cx, "backend-Chat-registration:Gufo");
    press(cx, "backend-Chat-registration:Gufo");
    click_control(cx, "Gufo");
    inventory(false);
    press(cx, "refresh-chat-profiles");
    assert!(cx.debug_bounds("backend-Chat-registration:Gufo").is_some());
    press(cx, "policy-saver");
    click(cx, "settings-save");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert!(settings.read_with(cx, |s, _| {
        s.is_dirty()
            && s.draft
                .backend_profiles()
                .picker(Performance)
                .chat
                .is_some()
    }));
    inventory(true);
    press(cx, "refresh-chat-profiles");
    click(cx, "settings-save");
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(
        saved
            .backend_profiles()
            .picker(Performance)
            .chat
            .unwrap()
            .as_str(),
        "registration:Gufo"
    );
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn lineup_only_save_replaces_the_live_chat_and_clear_restores_auto(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n[chat]\nrouting_preference='performance'\n[models]\nllm_model_preferences=['A','B']\n").unwrap();
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    pair.picker_mut(Performance).lineup.clear();
    config.persist_backend_profiles(&pair).unwrap();
    let server = cpu_gpu_server();
    server.respond(
        "/v1/models",
        Some(json!({"data":[
            {"id":"A","recipe":"llamacpp","labels":["chat"],"checkpoint":"a","downloaded":true},
            {"id":"B","recipe":"llamacpp","labels":["chat"],"checkpoint":"b","downloaded":true}
        ]})),
    );
    let (app, settings, cx) = open_existing(cx, &server, &path);
    let route = |cx: &mut VisualTestContext| {
        app.read_with(cx, |app, cx| {
            app.chat_panel.read(cx).selected_chat_route().unwrap()
        })
    };
    let preview = |cx: &mut VisualTestContext| {
        settings.read_with(cx, |s, _| {
            s.chat_choices()
                .unwrap()
                .preview(&s.draft.chat)
                .profile
                .unwrap()
                .model
                .clone()
        })
    };
    assert_eq!(route(cx), "GPU · A");
    press(cx, "favorite-Chat-registration:A");
    press(cx, "favorite-Chat-registration:B");
    press(cx, "favorite-Up-1");
    assert_eq!(preview(cx), "B");
    assert_eq!(route(cx), "GPU · A");
    click(cx, "settings-save");
    assert_eq!(route(cx), "GPU · B");
    let saved = AppConfig::load(&path).unwrap();
    assert_eq!(
        saved
            .chat_picker()
            .lineup
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>(),
        ["registration:B", "registration:A"]
    );
    press(cx, "favorite-Down-0");
    assert_eq!(preview(cx), "A");
    press(cx, "favorite-Remove-0");
    assert_eq!(preview(cx), "B");
    settings.update(cx, |s, cx| s.discard(&saved, cx));
    assert_eq!(
        settings.read_with(cx, |s, _| s.draft.chat_picker()),
        saved.chat_picker()
    );
    press(cx, "favorite-Remove-0");
    press(cx, "favorite-Remove-0");
    click(cx, "settings-save");
    assert_eq!(route(cx), "GPU · A");
    assert!(
        AppConfig::load(&path)
            .unwrap()
            .chat_picker()
            .lineup
            .is_empty()
    );
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn missing_imported_lineup_can_be_released_without_conversion(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(&path, "[lemonade]\nhardware_profile_initialized=true\n").unwrap();
    let config = AppConfig::load(&path).unwrap();
    let mut pair = config.backend_profiles();
    pair.performance.models.chat_lineup = vec!["Missing".to_owned()].try_into().unwrap();
    config.persist_backend_profiles(&pair).unwrap();
    let server = FakeLemonade::configured();
    let (_, settings, cx) = open_portable(cx, server.connection(), &path);
    click_control(cx, "Release exact lineup");
    assert!(settings.read_with(cx, |s, _| s.is_dirty()
        && s.draft.models.chat_lineup.ids().is_empty()));
    assert_eq!(
        AppConfig::load(&path).unwrap().models.chat_lineup.ids(),
        ["Missing"]
    );
    click(cx, "settings-save");
    let saved = AppConfig::load(&path).unwrap();
    assert!(saved.models.chat_lineup.ids().is_empty());
    assert!(saved.chat_picker().lineup.is_empty());
    assert_eq!(
        saved.backend_profiles().picker(PowerSaver),
        pair.picker(PowerSaver)
    );
    assert!(server.pulls().is_empty());
}

#[gpui::test]
fn offline_saved_override_survives_conflict_discard_and_reopen(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    std::fs::write(&path,"[lemonade]\nhardware_profile_initialized=true\n[chat]\npreferred_device='cpu'\n[chat.cpu]\nmodel='Missing'\n").unwrap();
    let server = FakeLemonade::configured();
    let original = AppConfig::load(&path).unwrap();
    let mut external = original.backend_profiles();
    external.power_saver.chat.response_reserve += 1;
    {
        let (app, settings, cx) = open_existing(cx, &server, &path);
        app.update(cx, |app, _| app.state.lemonade_catalog = None);
        settings.update(cx, |view, cx| view.set_chat_catalog(None, cx));
        assert!(cx.debug_bounds("chat-unknown").is_some());
        assert!(cx.debug_bounds("chat-missing").is_none());
        press(cx, "settings-standard-npu");
        press(cx, "policy-saver");
        press(cx, "settings-rerank");
        let edited = settings.read_with(cx, |s, _| s.draft.backend_profiles());
        let outside = original.persist_backend_profiles(&external).unwrap();
        click(cx, "settings-save");
        assert!(settings.read_with(cx, |s, _| s.is_dirty()
            && s.status.as_deref().unwrap().contains("changed on disk")));
        assert_eq!(
            settings.read_with(cx, |s, _| s.draft.backend_profiles()),
            edited
        );
        settings.update(cx, |s, cx| s.discard(&original, cx));
        assert_eq!(
            settings.read_with(cx, |s, _| s.draft.backend_profiles()),
            original.backend_profiles()
        );
        assert!(cx.debug_bounds("chat-unknown").is_some());
        assert_eq!(
            AppConfig::load(&path).unwrap().backend_profiles(),
            outside.backend_profiles()
        );
    }
    let (app, reopened, cx) = open_existing(cx, &server, &path);
    app.update(cx, |app, _| app.state.lemonade_catalog = None);
    reopened.update(cx, |s, cx| s.set_chat_catalog(None, cx));
    press(cx, "favorite-Remove-0");
    press(cx, "policy-saver");
    click(cx, "settings-save");
    let pair = AppConfig::load(&path).unwrap().backend_profiles();
    assert_eq!(pair.active, PowerSaver);
    assert_eq!(pair.performance.chat.selection().unwrap().model, "Missing");
    assert_eq!(
        pair.picker(Performance).lineup.len() + 1,
        original.chat_picker().lineup.len()
    );
    external.picker_mut(Performance);
    assert_eq!(pair.power_saver, external.power_saver);
}

#[gpui::test]
fn pending_component_cache_cannot_select_or_replace_an_inactive_draft(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("u-forge.toml");
    let before = "[lemonade]\nhardware_profile_initialized=true\n";
    std::fs::write(&path, before).unwrap();
    let server = cpu_gpu_server();
    let inventory = |checkpoint: &str, cached| {
        json!({"data":[
            {"id":"Rank","recipe":"llamacpp","labels":["reranking"],"checkpoint":checkpoint,"downloaded":cached}
        ]})
    };
    server.respond("/v1/models", Some(inventory("original", false)));
    let (_, settings, cx) = open_with_connection(cx, server.management_connection(), &path);
    server.complete_next_pull(inventory("original", true));
    press(cx, "artifact-Reranking-registration:Rank-Rank");
    press(cx, "artifact-Reranking-registration:Rank-Rank");
    assert_eq!(server.pulls(), ["Rank"]);
    assert!(settings.read_with(cx, |s, _| !s.is_dirty()
        && s.draft.logical_reranking.is_none()));
    press(cx, "base-Reranking-registration:Rank");
    press(cx, "policy-saver");
    server.respond("/v1/models", Some(json!({"data":[]})));
    press(cx, "service-recheck");
    click(cx, "settings-save");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    assert!(settings.read_with(cx, |s, _| s.is_dirty()
        && s.status.as_deref().unwrap().contains("expired")));
    press(cx, "policy-performance");
    server.respond("/v1/models", Some(inventory("original", true)));
    press(cx, "service-recheck");
    click(cx, "settings-save");
    assert_eq!(
        AppConfig::load(&path)
            .unwrap()
            .logical_reranking
            .unwrap()
            .as_str(),
        "registration:Rank"
    );
    assert_eq!(server.pulls(), ["Rank"]);
}
