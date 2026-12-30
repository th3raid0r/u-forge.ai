use super::*;
use crate::{
    panel_contracts::WorldCanvasViewId,
    pdf_library::tests::{settle, settle_search},
    ui::{click_control, theme::UiTheme},
};
use gpui::{TestAppContext, VisualTestContext, px, size};
use std::time::{Duration, Instant};

fn opened(app: &Entity<crate::AppView>, cx: &mut VisualTestContext) -> Entity<Reader> {
    let reader = app.read_with(cx, |a, _| {
        assert_eq!(a.readers.len(), 1);
        let reader = a.readers[0].clone();
        assert_eq!(
            a.active_world_canvas_view,
            WorldCanvasViewId::DocumentReader(reader.entity_id())
        );
        reader
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if reader.read_with(cx, |r, _| r.loading.is_none() && r.parsing.is_none()) {
            return reader;
        }
        assert!(Instant::now() < deadline, "reader did not settle");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[gpui::test]
fn saved_pdf_without_markdown_opens_an_unavailable_tab(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    Library::open_in(profile.path())
        .unwrap()
        .stage("Harbor", b"Salt")
        .unwrap();
    let server = crate::startup_tests::FakeLemonade::fresh();
    let app = server.desktop(&profile.path().join("app.toml"), cx);
    let tab = app.update(cx, |a, cx| {
        a.world_setup = None;
        a.open_library_in(profile.path().into(), cx).unwrap()
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(app.clone(), w, cx));
    cx.simulate_resize(size(px(1600.), px(900.)));
    settle(&tab, cx);
    let title = tab.read_with(cx, |t, _| label(&t.editions[0]));
    click_control(cx, &format!("Read {title}"));
    let reader = opened(&app, cx);
    reader.read_with(cx, |r, _| {
        assert!(r.status.contains("unavailable"));
        assert!(r.document.is_none());
    });
    click_control(cx, "Connections");
    click_control(cx, &title);
    assert_eq!(opened(&app, cx), reader);
    click_control(cx, &format!("Close {title}"));
    app.read_with(cx, |a, _| {
        assert!(a.readers.is_empty());
        assert_eq!(
            a.active_world_canvas_view,
            WorldCanvasViewId::DocumentLibrary
        );
    });
}

#[gpui::test]
#[ignore = "set DOCLING_LAYOUT_ONNX to the Docling int8 model"]
fn desktop_pdf_document_search_compares_passages_and_rejects_a_retry(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let mut db = Library::open_in(profile.path()).unwrap();
    let bytes = include_bytes!("../../../../../benchmarks/documents/Ferry.pdf");
    let source = db.stage("Blackwater", bytes).unwrap();
    let cancel = CancelToken::new();
    let mut import = PdfImporter::new()
        .unwrap()
        .import(source.document_id, bytes, &cancel, None, None)
        .unwrap();
    import.issues.push(u_forge_documents::Issue::TimedOut);
    db.publish(&import, &cancel).unwrap();
    let edition = db.editions().unwrap().remove(0);
    let server = crate::startup_tests::FakeLemonade::fresh();
    let app = server.desktop(&profile.path().join("app.toml"), cx);
    let (tab, panel) = app.update(cx, |app, cx| {
        app.world_setup = None;
        app.mount_document_search(profile.path().into(), cx)
            .unwrap();
        (
            app.open_library_in(profile.path().into(), cx).unwrap(),
            app.document_search.clone().unwrap(),
        )
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(app.clone(), w, cx));
    cx.simulate_resize(size(px(1400.), px(1000.)));
    settle(&tab, cx);
    click_control(cx, "Document Search");
    click_control(cx, "Search documents");
    cx.simulate_input("ferry");
    cx.simulate_keystrokes("enter");
    settle_search(&panel, cx);

    let select = |cx: &mut VisualTestContext, phrase: &str| {
        let label = cx.update(|window, _| {
            gpui::base::test_support::snapshots(window)
                .into_iter()
                .filter_map(|e| e.label().map(str::to_owned))
                .find(|label| label.starts_with("Blackwater") && label.contains(phrase))
                .unwrap()
        });
        click_control(cx, &label);
        opened(&app, cx)
    };
    for phrase in ["three silver", "red flag"] {
        // opened() also checks there is exactly one reader tab.
        let reader = select(cx, phrase);
        reader.read_with(cx, |r, cx| {
            let hit = r.citation.as_ref().unwrap();
            assert_eq!(r.edition, edition);
            assert_eq!(search::pages(hit), [1]);
            let location = db
                .read_markdown(&edition, Some(hit))
                .unwrap()
                .unwrap()
                .location
                .unwrap();
            let text = r.document.as_ref().unwrap().read(cx).rendered_text();
            assert!(text.as_str()[text.range_for_source(location).unwrap()].contains(phrase));
        });
        click_control(cx, "Show p. 1");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            if reader.read_with(cx, |r, _| r.preview.as_ref().unwrap().task.is_none()) {
                break;
            }
            assert!(Instant::now() < deadline, "page preview did not settle");
            std::thread::sleep(Duration::from_millis(5));
        }
        reader.read_with(cx, |r, _| {
            let preview = r.preview.as_ref().unwrap();
            assert!(preview.image.is_some(), "{}", preview.status);
            assert_eq!(preview.page_no, 1);
        });
        if phrase == "three silver" {
            click_control(cx, "Back to passage");
        } else {
            click_control(cx, "Document Library");
            click_control(cx, &format!("Read {}", label(&edition)));
            assert_eq!(opened(&app, cx), reader);
        }
        reader.read_with(cx, |r, _| {
            assert!(r.preview.is_none() && r.document.is_some())
        });
    }

    // Same revision, quote and page, but no longer the cited publication.
    import.issues.pop();
    assert!(db.publish(&import, &cancel).unwrap().is_complete());
    let stale = select(cx, "three silver");
    stale.read_with(cx, |r, _| {
        assert!(r.status.contains("unavailable") && r.document.is_none());
        assert!(r.citation.as_ref().unwrap().text.contains("three silver"));
    });
}

#[gpui::test]
#[ignore = "set DOCLING_LAYOUT_ONNX to the Docling int8 model"]
fn desktop_pdf_reader_opens_the_result_even_after_replacement(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let server = crate::startup_tests::FakeLemonade::fresh();
    let app = server.desktop(&profile.path().join("app.toml"), cx);
    let tab = app.update(cx, |a, cx| {
        a.world_setup = None;
        a.open_library_in(profile.path().into(), cx).unwrap()
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(app.clone(), w, cx));
    cx.simulate_resize(size(px(1600.), px(900.)));
    settle(&tab, cx);
    let corpus = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/documents");
    let mut library = Library::open_in(profile.path()).unwrap();
    let bytes = std::fs::read(corpus.join("Salt.pdf")).unwrap();
    let source = library.stage("Salt", &bytes).unwrap();
    let cancel = CancelToken::new();
    let mut importer = PdfImporter::new().unwrap();
    let mut salt_import = importer
        .import(source.document_id, &bytes, &cancel, None, None)
        .unwrap();
    // Publish an incomplete attempt and then accept a retry with the same
    // quoted row. Neither the PDF hash nor the quote distinguishes the two.
    salt_import.issues.push(u_forge_documents::Issue::TimedOut);
    assert!(
        !library
            .publish(&salt_import, &cancel)
            .unwrap()
            .is_complete()
    );
    let panel = app.update(cx, |a, cx| {
        a.mount_document_search(profile.path().into(), cx).unwrap();
        a.document_search.clone().unwrap()
    });
    click_control(cx, "Document Search");
    click_control(cx, "Search documents");
    cx.simulate_input("73");
    cx.simulate_keystrokes("enter");
    settle_search(&panel, cx);
    let hit = cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .into_iter()
            .filter_map(|e| e.label().map(str::to_owned))
            .find(|label| label.starts_with("Salt") && label.contains("Open the floodgate"))
            .unwrap()
    });
    click_control(cx, &hit);
    let partial = opened(&app, cx);
    for _ in 0..3 {
        cx.update(|w, cx| w.draw(cx).clear(cx));
    }
    let (title, quote, top) = partial.read_with(cx, |r, cx| {
        let state = r.document.as_ref().unwrap().read(cx);
        let top = state.list_state().logical_scroll_top();
        assert!(top.item_ix > 0);
        (label(&r.edition), r.citation.clone().unwrap(), top)
    });
    click_control(cx, "Document Library");
    // A less complete retry is rejected. Returning must not reload the tab.
    let last = salt_import.passages.pop().unwrap();
    library.publish(&salt_import, &cancel).unwrap();
    salt_import.passages.push(last);
    click_control(cx, &title);
    assert_eq!(opened(&app, cx), partial);
    partial.read_with(cx, |r, cx| {
        let state = r.document.as_ref().unwrap().read(cx);
        assert_eq!(state.list_state().logical_scroll_top(), top);
    });
    click_control(cx, "Document Library");
    salt_import.issues.pop();
    assert!(
        library
            .publish(&salt_import, &cancel)
            .unwrap()
            .is_complete()
    );
    assert_eq!(library.resolve(&quote).unwrap().as_ref(), Some(&quote));
    click_control(cx, &title);
    assert_eq!(opened(&app, cx), partial);
    partial.read_with(cx, |r, _| {
        assert!(r.document.is_none() && r.status.contains("unavailable"));
        assert_eq!(r.citation.as_ref(), Some(&quote));
    });
    click_control(cx, &format!("Close {title}"));

    click_control(cx, &hit);
    let stale = opened(&app, cx);
    stale.read_with(cx, |r, _| {
        assert!(r.document.is_none() && r.status.contains("unavailable"));
        let passage = r.citation.as_ref().unwrap();
        assert_eq!(search::pages(passage), [2]);
        assert!(search::evidence(passage).contains("Open the floodgate"));
    });
    let title = stale.read_with(cx, |r, _| label(&r.edition));
    click_control(cx, &format!("Close {title}"));
    click_control(cx, "Search documents");
    cx.simulate_keystrokes("enter");
    settle_search(&panel, cx);

    // A second library handle replaces the edition after the fresh search.
    let salt = library.editions().unwrap().remove(0);
    assert_ne!(
        salt.publication,
        stale.read_with(cx, |r, _| r.edition.publication)
    );
    let bytes = std::fs::read(corpus.join("Iron.pdf")).unwrap();
    let iron = library
        .stage_replacement(salt.source.document_id, "Salt", &bytes)
        .unwrap();
    let import = importer
        .import(iron.document_id, &bytes, &cancel, None, None)
        .unwrap();
    assert!(library.publish(&import, &cancel).unwrap().is_complete());
    click_control(cx, &hit);
    let reader = opened(&app, cx);
    // Kit reveals the off-screen block, measures its grid and then reveals
    // the line within it on the following frames.
    for _ in 0..3 {
        cx.update(|w, cx| w.draw(cx).clear(cx));
    }
    reader.read_with(cx, |r, cx| {
        assert!(r.status.is_empty(), "{}", r.status);
        let hit = r.citation.as_ref().unwrap();
        assert_eq!(hit.source, salt.source);
        assert_eq!(search::pages(hit), [2]);
        let reading = library.read_markdown(&salt, Some(hit)).unwrap().unwrap();
        let state = r.document.as_ref().unwrap().read(cx);
        let text = state.rendered_text();
        assert_eq!(text.source(), reading.text);
        assert!(text.as_str().starts_with("Salt Harbor"));
        let range = text.range_for_source(reading.location.unwrap()).unwrap();
        assert!(text.as_str()[range].contains("Open the floodgate"));
        let top = state.list_state().logical_scroll_top();
        assert!(top.item_ix > 0, "{top:?}");
    });
    click_control(cx, "Document Library");
    click_control(cx, &hit);
    assert_eq!(opened(&app, cx), reader);
}
