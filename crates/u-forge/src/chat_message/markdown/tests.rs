use super::*;
use crate::ui::theme::UiTheme;
use gpui::{
    TestAppContext,
    http_client::{FakeHttpClient, Response},
};
use std::{cell::RefCell, sync::Mutex};

thread_local! {
    pub(super) static IMAGES: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

fn record_requests(cx: &mut TestAppContext) -> Arc<Mutex<Vec<String>>> {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    cx.update(|cx| {
        UiTheme::init(cx);
        cx.set_http_client(FakeHttpClient::create(move |request| {
            log.lock().unwrap().push(request.uri().to_string());
            async {
                Ok(Response::builder()
                    .status(404)
                    .body(Default::default())
                    .unwrap())
            }
        }));
    });
    requests
}

#[gpui::test]
fn image_only_answers_use_local_placeholder(cx: &mut TestAppContext) {
    let requests = record_requests(cx);
    let remote = "https://example.invalid/only";
    let data = "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=";
    for (uri, source) in [
        (remote, format!("![only]({remote})")),
        (remote, format!("![only][ref]\n\n[ref]: {remote}")),
        (data, format!("![]({data})")),
    ] {
        let row =
            cx.new(|cx| ChatMessageView::new_text(ChatMessageRole::Assistant, source.clone(), cx));
        row.update(cx, |row, cx| row.finish_answer(source.len(), cx));
        let stored = row.read_with(cx, |row, _| row.to_stored());
        let restored = cx.new(|cx| ChatMessageView::from_stored(stored, None, cx));
        for message in [row, restored] {
            IMAGES.with_borrow_mut(Vec::clear);
            let (_, cx) = cx.add_window_view(|window, cx| {
                gpui::component::Root::new(message.clone(), window, cx)
            });
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
            message.read_with(cx, |row, cx| {
                assert_eq!(row.copy_text_for_context(cx), source);
                assert!(row.document().is_some(), "literal fallback for {uri}");
            });
            assert!(cx.debug_bounds("message-body").is_none());
            IMAGES.with_borrow(|log| assert!(log.iter().any(|s| s == uri), "{log:?}"));
            assert!(requests.lock().unwrap().is_empty());
            let embedded = ImageSource::Image(Arc::new(Image::from_bytes(
                ImageFormat::Svg,
                b"<svg></svg>".to_vec(),
            )));
            assert!(!cx.update(|_, cx| embedded.is_asset_cached(cx)));
        }
    }
}

#[gpui::test]
fn first_layout_and_repaint_never_load_content(cx: &mut TestAppContext) {
    const SOURCE: &str = "[visit](https://example.invalid/visit)\n\n<img src=\"https://example.invalid/html\">\n\nInline ![one](https://example.invalid/inline) ![two][ref]\n\n[![three](file:///no-such-image.svg)](https://example.invalid/linked)\n\n![four](data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=)\n\n[ref]: https://example.invalid/ref\n";
    let requests = record_requests(cx);
    let row = cx.new(|cx| ChatMessageView::new_text(ChatMessageRole::Assistant, SOURCE.into(), cx));
    row.update(cx, |row, cx| row.finish_answer(SOURCE.len(), cx));
    let stored = row.read_with(cx, |row, _| row.to_stored());
    let restored = cx.new(|cx| ChatMessageView::from_stored(stored, None, cx));
    for message in [row, restored] {
        IMAGES.with_borrow_mut(Vec::clear);
        let (_, cx) = cx
            .add_window_view(|window, cx| gpui::component::Root::new(message.clone(), window, cx));
        cx.run_until_parked();
        let doc = message.read_with(cx, |row, cx| {
            assert_eq!(row.copy_text_for_context(cx), SOURCE);
            row.document().unwrap()
        });
        doc.update(cx, |doc, cx| doc.set_hit_testable(true, cx));
        cx.run_until_parked();
        let position = cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let doc = doc.read(cx);
            let rendered = doc.rendered_text();
            assert!(rendered.as_str().contains("<img src="), "{rendered:?}");
            doc.bounds_for_source_offset(3, Default::default())
                .unwrap()
                .center()
        });
        cx.simulate_click(position, Default::default());
        cx.run_until_parked();
        assert_eq!(cx.opened_url(), None);
        assert!(requests.lock().unwrap().is_empty());
        IMAGES.with_borrow(|log| {
            for uri in [
                "https://example.invalid/inline",
                "https://example.invalid/ref",
                "file:///no-such-image.svg",
                "data:image/svg+xml;base64,PHN2Zz48L3N2Zz4=",
            ] {
                assert!(log.iter().any(|s| s == uri), "missing {uri}: {log:?}");
            }
            assert!(!log.iter().any(|s| s.contains("/html")));
        });
        let embedded = ImageSource::Image(Arc::new(Image::from_bytes(
            ImageFormat::Svg,
            b"<svg></svg>".to_vec(),
        )));
        assert!(!cx.update(|_, cx| embedded.is_asset_cached(cx)));
    }
}

#[gpui::test]
fn empty_prefix_keeps_the_parser_and_code_whitespace(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let row = cx.new(|cx| ChatMessageView::new_text(ChatMessageRole::Assistant, String::new(), cx));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(row.clone(), window, cx));
    row.update(cx, |row, cx| {
        row.append_answer("[ref]: https://example.invalid", cx)
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("message-body").is_some());
    let doc = row.read_with(cx, |row, _| row.document().unwrap());
    row.update(cx, |row, cx| {
        row.append_answer("\n\n```text\n    λ = 42  ", cx)
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("message-body").is_none());
    cx.update(|window, cx| doc.read(cx).focus_handle().clone().focus(window, cx));
    cx.simulate_keystrokes("ctrl-a");
    cx.run_until_parked();
    row.read_with(cx, |row, cx| {
        assert_eq!(row.copy_text_for_context(cx), "    λ = 42  ")
    });
    row.update(cx, |row, cx| row.append_answer("\n```\n\ncontinued", cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-c");
    assert_eq!(
        cx.read_from_clipboard().unwrap().text().as_deref(),
        Some("    λ = 42  ")
    );
    row.read_with(cx, |row, cx| {
        assert_eq!(row.document(), Some(doc));
        assert_eq!(row.copy_text_for_context(cx), "    λ = 42  ");
    });
}

#[gpui::test]
fn live_sources_leave_selection_and_diagnostics_intact(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let row = cx.new(|cx| ChatMessageView::new_text(ChatMessageRole::Assistant, String::new(), cx));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(row.clone(), window, cx));
    let id = u_forge_core::ObjectId::new_v4();
    let prose = "Café 🧙";
    let sources = format!("\n\nScript sources:\n- Café: `{id}`");
    row.update(cx, |row, cx| row.append_answer(prose, cx));
    cx.run_until_parked();
    let doc = row.read_with(cx, |row, _| row.document().unwrap());
    cx.update(|window, cx| doc.read(cx).focus_handle().clone().focus(window, cx));
    cx.simulate_keystrokes("ctrl-a");
    cx.run_until_parked();
    row.update(cx, |row, cx| row.append_answer(&sources, cx));
    cx.run_until_parked();
    doc.read_with(cx, |doc, _| assert_eq!(doc.rendered_text().source(), prose));
    let diagnostic = "\n[Cancelled]";
    row.update(cx, |row, cx| {
        let end = row.text().len();
        row.append_text(diagnostic, cx);
        row.finish_answer(end, cx);
    });
    cx.run_until_parked();
    row.read_with(cx, |row, cx| {
        assert_eq!(row.copy_text_for_context(cx), prose);
        assert_eq!(row.copy_text(), format!("{prose}{sources}{diagnostic}"));
        assert_eq!(row.visible_references(), [id]);
        assert_eq!(
            row.answer.as_ref().unwrap().literal_text(row.text()),
            format!("{prose}{diagnostic}")
        );
    });
}

#[gpui::test]
fn partial_markup_stays_offline(cx: &mut TestAppContext) {
    let requests = record_requests(cx);
    let row = cx.new(|cx| ChatMessageView::new_text(ChatMessageRole::Assistant, String::new(), cx));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(row.clone(), window, cx));
    IMAGES.with_borrow_mut(Vec::clear);
    for chunk in [
        "[visit](https://example.invalid",
        "/link)\n\n![a](https://example.invalid/",
        "partial)\n\n![b](file:///no-such-image",
        ".svg)\n\n<img src=\"https://example.invalid/",
        "html\">",
    ] {
        row.update(cx, |row, cx| row.append_answer(chunk, cx));
        cx.run_until_parked();
        row.read_with(cx, |row, cx| {
            assert_eq!(
                row.document().unwrap().read(cx).rendered_text().source(),
                row.text()
            );
        });
        assert!(requests.lock().unwrap().is_empty());
        assert_eq!(cx.opened_url(), None);
    }
    IMAGES.with_borrow(|log| {
        assert!(log.iter().any(|url| url.ends_with("/partial")), "{log:?}");
        assert!(
            log.iter().any(|url| url.ends_with("no-such-image.svg")),
            "{log:?}"
        );
        assert!(!log.iter().any(|url| url.ends_with("/html")));
    });
}

#[gpui::test]
fn background_parse_keeps_the_configured_document(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let source = format!(
        "# Long answer\n\n{}\n\n<b>literal</b>",
        "A long line. ".repeat(400)
    );
    let row =
        cx.new(|cx| ChatMessageView::new_text(ChatMessageRole::Assistant, source.clone(), cx));
    row.update(cx, |row, cx| row.finish_answer(source.len(), cx));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(row.clone(), window, cx));
    cx.run_until_parked();
    row.read_with(cx, |row, cx| {
        let doc = row.document().unwrap();
        let rendered = doc.read(cx).rendered_text();
        assert!(rendered.as_str().starts_with("Long answer"));
        assert!(rendered.as_str().contains("<b>literal</b>"));
        assert_eq!(row.copy_text_for_context(cx), source);
    });
}

#[gpui::test]
fn empty_projection_keeps_selectable_source(cx: &mut TestAppContext) {
    cx.update(UiTheme::init);
    let source = "[unused]: https://example.invalid";
    let row = cx.new(|cx| ChatMessageView::new_text(ChatMessageRole::Assistant, source.into(), cx));
    row.update(cx, |row, cx| row.finish_answer(source.len(), cx));
    let (_, cx) =
        cx.add_window_view(|window, cx| gpui::component::Root::new(row.clone(), window, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("message-body").is_some());
    row.read_with(cx, |row, cx| {
        assert_eq!(row.copy_text_for_context(cx), source)
    });
}
