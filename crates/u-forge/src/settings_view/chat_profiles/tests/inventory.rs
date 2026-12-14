use super::*;
use gpui::{Bounds, Pixels, ScrollDelta, ScrollEvent, point, size};
use serde_json::json;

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

fn press(cx: &mut VisualTestContext, id: &'static str) {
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
        let select = expose(cx, "select-B");
        let download = expose(cx, "cache-B");
        assert!(select.right() <= download.left());
        assert!(
            select.top() >= list.top() && select.bottom() <= list.bottom(),
            "select {select:?}, list {list:?}"
        );
        wheel(cx, select.center(), -96.);
        assert!(cx.debug_bounds("select-B").unwrap().top() < select.top());
        wheel(cx, select.center(), 96.);
        let mut previous = list;
        for id in [
            "standard-heading",
            "hq-heading",
            "rerank-heading",
            "engine-heading",
            "provision-profile",
        ] {
            let section = cx.debug_bounds(id).unwrap();
            assert!(
                section.top() >= previous.bottom(),
                "overlap {id}: {section:?}, {previous:?}"
            );
            previous = section;
        }
        let end = expose(cx, "provision-profile");
        assert_eq!(cx.debug_bounds("settings-viewport").unwrap(), viewport);
        assert!(cx.debug_bounds("backend-service").unwrap().top() < header.top());
        eprintln!(
            "{w}×{h} viewport={viewport:?} list={list:?} select={select:?} download={download:?} final={end:?}"
        );
    }
    press(cx, "backend-service");
    press(cx, "cache-chat-model-0"); // inert check
    assert!(!settings.read_with(cx, |s, _| s.is_dirty()));
    press(cx, "policy-saver");
    let route = app.read_with(cx, |app, cx| app.chat_panel.read(cx).selected_chat_route());
    for (id, name) in [
        ("cache-B", "B"),
        (
            "cache-StandardEmbedding",
            "user.ggml-org/embeddinggemma-300M-GGUF",
        ),
        ("cache-HighQualityEmbedding", "Qwen3-Embedding-8B-GGUF"),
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
            assert_eq!(s.draft.chat.cpu.model.as_deref(), Some("A"));
            assert_eq!(s.draft.chat.mode(), PowerSaver);
            assert!(s.is_dirty());
        });
    }
    server.respond("/v1/downloads",Some(json!({"downloads":[{"id":"model:B","status":"downloading","running":true,"percent":37}]})));
    press(cx, "service-recheck");
    press(cx, "cache-B");
    assert_eq!(server.request_count("/v1/downloads/control"), 0);
    press(cx, "cache-B");
    assert_eq!(server.request_count("/v1/downloads/control"), 1);
    assert_eq!(
        settings.read_with(cx, |s, _| s.draft.chat.cpu.model.clone()),
        Some("A".into())
    );
    press(cx, "select-B");
    assert_eq!(
        settings.read_with(cx, |s, _| s.draft.chat.cpu.model.clone()),
        Some("B".into())
    );
    assert_eq!(server.pulls().len(), 5);
    assert_eq!(std::fs::read(&path).unwrap(), before);
}
