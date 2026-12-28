use super::*;
use crate::{
    pdf_library::tests::settle,
    ui::{click_control, theme::UiTheme},
};
use gpui::TestAppContext;

impl Search {
    pub(in crate::pdf_library) fn busy(&self) -> bool {
        self.job.is_some() || self.preview.as_ref().is_some_and(|p| p.task.is_some())
    }
}

#[gpui::test]
fn words_query_failure_is_not_an_empty_result(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let dialog = cx.new(|cx| {
        LibraryDialog::new(
            profile.path().into(),
            runtime.handle().clone(),
            cx.focus_handle(),
            cx,
        )
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::base::Root::new(dialog.clone(), w, cx));
    cx.update(|window, _| window.refresh());
    settle(&dialog, cx);
    click_control(cx, "Words · All books");
    click_control(cx, "Search");
    settle(&dialog, cx);
    dialog.read_with(cx, |d, _| {
        let search = d.search.as_ref().unwrap();
        assert!(search.results.is_none());
        assert!(search.status.contains("no searchable words"));
    });
    cx.update(|window, cx| {
        dialog
            .read(cx)
            .search
            .as_ref()
            .unwrap()
            .query
            .focus_handle(cx)
            .focus(window, cx)
    });
    cx.simulate_input("73");
    cx.simulate_keystrokes("enter");
    settle(&dialog, cx);
    dialog.read_with(cx, |d, _| {
        let search = d.search.as_ref().unwrap();
        assert!(search.results.as_ref().unwrap().hits.is_empty());
        assert_eq!(search.status, "No matching indexed passages");
    });
}

#[gpui::test]
fn editing_words_cancels_inflight_search_and_prevents_import_refresh(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let dialog = cx.new(|cx| {
        LibraryDialog::new(
            profile.path().into(),
            runtime.handle().clone(),
            cx.focus_handle(),
            cx,
        )
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::base::Root::new(dialog.clone(), w, cx));
    cx.update(|window, _| window.refresh());
    settle(&dialog, cx);
    click_control(cx, "Words · All books");
    cx.simulate_input("73");
    cx.simulate_keystrokes("enter");
    settle(&dialog, cx);
    assert!(dialog.read_with(cx, |d, _| d.search.as_ref().unwrap().results.is_some()));

    cx.simulate_keystrokes("ctrl-a");
    cx.simulate_input("74");
    dialog.update(cx, |d, cx| {
        d.refresh_words(cx); // the import completion path
        let search = d.search.as_ref().unwrap();
        assert!(search.results.is_none() && search.job.is_none() && search.status.is_empty());
    });

    // Hold the only blocking worker so the second edit races a real pending query.
    let (release, wait) = std::sync::mpsc::channel::<()>();
    let blocker = runtime.spawn_blocking(move || wait.recv());
    cx.simulate_keystrokes("enter");
    let token = dialog.read_with(cx, |d, _| {
        d.search
            .as_ref()
            .unwrap()
            .job
            .as_ref()
            .unwrap()
            .cancel
            .clone()
    });
    cx.simulate_input("5");
    release.send(()).unwrap();
    runtime.block_on(blocker).unwrap().unwrap();
    assert!(token.is_cancelled());
    dialog.update(cx, |d, cx| d.refresh_words(cx));
    settle(&dialog, cx);
    dialog.read_with(cx, |d, cx| {
        let search = d.search.as_ref().unwrap();
        assert_eq!(search.query.read(cx).value(cx), "745");
        assert!(search.results.is_none() && search.job.is_none() && search.status.is_empty());
    });
}

#[gpui::test]
#[ignore = "set DOCLING_LAYOUT_ONNX to the Docling int8 model"]
fn desktop_pdf_corpus(cx: &mut TestAppContext) {
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let dialog = cx.new(|cx| {
        LibraryDialog::new(
            profile.path().into(),
            runtime.handle().clone(),
            cx.focus_handle(),
            cx,
        )
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::base::Root::new(dialog.clone(), w, cx));
    cx.update(|window, _| window.refresh());
    settle(&dialog, cx);
    let corpus = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/documents");
    for name in ["Salt", "Salt", "Iron"] {
        let path = corpus.join(format!("{name}.pdf"));
        dialog.update(cx, |d, cx| d.start(Request::File(path, None), cx));
        settle(&dialog, cx);
        dialog.read_with(cx, |d, _| {
            assert!(d.editions.iter().all(complete), "{}", d.status)
        });
    }
    let salt = dialog.read_with(cx, |d, _| {
        assert_eq!(d.editions.len(), 2);
        d.editions
            .iter()
            .find(|e| e.title == "Salt")
            .unwrap()
            .clone()
    });
    click_control(cx, "Words · All books");
    cx.simulate_input("Roll d100 73");
    cx.simulate_keystrokes("enter");
    settle(&dialog, cx);
    dialog.read_with(cx, |d, _| {
        let words = d.search.as_ref().unwrap().results.as_ref().unwrap();
        assert_eq!(words.hits.len(), 2);
        for hit in &words.hits {
            let p = &hit.passage;
            let text = evidence(p);
            assert_eq!(p.regions[0].page_no, 2);
            assert!(text.contains("Roll d100 | Harbor consequence"));
            if p.source == salt.source {
                assert!(text.contains("Salt Harbor") && text.contains("73 | Open the floodgate"));
            } else {
                assert!(text.contains("Iron Harbor") && text.contains("73 | Seal the vault"));
            }
        }
    });
    click_control(cx, "Back to books");
    click_control(cx, &format!("Words in {}", label(&salt)));
    cx.simulate_input("73");
    cx.simulate_keystrokes("enter");
    settle(&dialog, cx);
    click_control(cx, "Show p. 2");
    settle(&dialog, cx);
    dialog.read_with(cx, |d, _| {
        let search = d.search.as_ref().unwrap();
        let hits = &search.results.as_ref().unwrap().hits;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].passage.source, salt.source);
        assert!(search.preview.as_ref().unwrap().image.is_some());
    });
    click_control(cx, "Back to results");
    settle(&dialog, cx);
    click_control(cx, "Back to books");
    let broken = corpus.join("Broken.pdf");
    dialog.update(cx, |d, cx| {
        d.start(Request::File(broken, Some(salt.source.document_id)), cx)
    });
    settle(&dialog, cx);
    click_control(cx, "Words · All books");
    cx.simulate_input("73");
    cx.simulate_keystrokes("enter");
    settle(&dialog, cx);
    dialog.read_with(cx, |d, _| {
        let hits = &d.search.as_ref().unwrap().results.as_ref().unwrap().hits;
        assert_eq!(hits.len(), 2);
        let p = &hits
            .iter()
            .find(|h| h.passage.source.document_id == salt.source.document_id)
            .unwrap()
            .passage;
        assert_ne!(p.source, salt.source);
        assert!(evidence(p).contains("Ambiguous header"));
        assert!(!evidence(p).contains("Harbor consequence"));
    });
}
