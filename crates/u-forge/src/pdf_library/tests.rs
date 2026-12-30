use super::*;
use crate::ui::{click_control, theme::UiTheme};
use gpui::{Entity, TestAppContext, VisualTestContext};
use std::time::{Duration, Instant};
use u_forge_documents::{Import, Issue};

pub(super) fn settle(dialog: &Entity<LibraryView>, cx: &mut VisualTestContext) {
    wait_until(dialog, cx, |d| !d.busy());
}

pub(super) fn settle_search(panel: &Entity<Search>, cx: &mut VisualTestContext) {
    wait_until(panel, cx, |d| !d.busy());
}

pub(super) fn wait_until<T: 'static>(
    dialog: &Entity<T>,
    cx: &mut VisualTestContext,
    ready: impl Fn(&T) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        cx.run_until_parked();
        if dialog.read_with(cx, |d, _| ready(d)) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "library operation did not settle"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[gpui::test]
fn browse_and_replace_are_explicit_and_reopening_lists_saved_pdfs(cx: &mut TestAppContext) {
    // Real SQLite workers wake GPUI from the Tokio blocking pool.
    cx.background_executor.allow_parking();
    cx.update(UiTheme::init);
    let profile = tempfile::tempdir().unwrap();
    let mut library = Library::open_in(profile.path()).unwrap();
    let source = library.stage("Salt", b"saved").unwrap();
    library
        .publish(
            &Import {
                conversion: None,
                format: u_forge_documents::Format::PDF,
                source: source.clone(),
                pages_done: 0,
                pages_selected: 2,
                issues: vec![Issue::TimedOut],
                passages: vec![],
            },
            &CancelToken::new(),
        )
        .unwrap();
    drop(library);
    let server = crate::startup_tests::FakeLemonade::fresh();
    let app = server.desktop(&profile.path().join("app.toml"), cx);
    let tab = app.update(cx, |app, cx| {
        app.world_setup = None;
        app.open_library_in(profile.path().into(), cx).unwrap()
    });
    let (_, cx) = cx.add_window_view(|w, cx| gpui::component::Root::new(app.clone(), w, cx));
    cx.simulate_resize(gpui::size(gpui::px(1600.), gpui::px(900.)));
    settle(&tab, cx);
    tab.read_with(cx, |d, _| {
        assert_eq!(d.editions[0].source, source);
        assert_eq!(
            coverage(&d.editions[0]),
            "Partial · 0/2 pages · 0 passages · Timed out"
        );
    });
    click_control(cx, "Replace…");
    click_control(cx, "Browse for a path");
    cx.simulate_path_prompt_response(|opts| {
        assert!(opts.files && !opts.multiple && !opts.directories);
        Some(vec!["new.pdf".into()])
    });
    cx.run_until_parked();
    app.read_with(cx, |app, cx| {
        let (kind, picker) = app.path_picker.as_ref().unwrap();
        assert!(matches!(kind, crate::path_picker::PathPickerKind::Pdf { replace: Some(id) } if *id == source.document_id));
        assert_eq!(picker.read(cx).path_field.read(cx).value(cx), "new.pdf");
        assert!(tab.read(cx).job.is_none());
    });
    click_control(cx, "Cancel");
    cx.update(|window, cx| {
        assert!(app.read(cx).path_picker.is_none());
        assert!(tab.read(cx).focus.contains_focused(window, cx));
    });
    click_control(cx, "Import document…");
    click_control(cx, "Browse for a path");
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    app.read_with(cx, |app, cx| {
        let (_, picker) = app.path_picker.as_ref().unwrap();
        assert!(picker.read(cx).path_field.read(cx).value(cx).is_empty());
    });
    cx.simulate_keystrokes("escape");
    assert!(app.read_with(cx, |app, cx| app.path_picker.is_none()
        && tab.read(cx).job.is_none()));

    // Browse returns the same editable path as a paste; confirmation should
    // import a non-PDF file through the same worker.
    click_control(cx, "Import document…");
    click_control(cx, "Browse for a path");
    cx.simulate_path_prompt_response(|_| {
        Some(vec![
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/documents/Signal.md"),
        ])
    });
    cx.run_until_parked();
    // The dialog and its confirm button have the same accessible name.
    let confirm = cx.update(|window, _| {
        gpui::base::test_support::snapshots(window)
            .into_iter()
            .find(|el| {
                el.role() == Some(gpui::Role::Button) && el.label() == Some("Import document")
            })
            .unwrap()
            .bounds()
    });
    cx.simulate_click(confirm.center(), gpui::Modifiers::none());
    settle(&tab, cx);
    assert!(app.read_with(cx, |app, _| app.path_picker.is_none()));
    tab.read_with(cx, |d, _| {
        assert!(
            d.editions
                .iter()
                .any(|e| e.title == "Signal" && complete(e)),
            "{}",
            d.status
        );
    });

    // A failed path must leave enough of the smallest canvas for another import.
    cx.simulate_resize(gpui::size(gpui::px(646.), gpui::px(360.)));
    let missing = profile.path().join(format!(
        "{}Chart.pdf",
        "Missing customs records/".repeat(24)
    ));
    tab.update(cx, |t, cx| {
        t.import_file(missing.clone(), None, UNGROUPED, cx)
    });
    settle(&tab, cx);
    assert!(tab.read_with(cx, |t, _| t.status.contains(missing.to_str().unwrap())));
    click_control(cx, "Connections");
    click_control(cx, "Document Library");
    click_control(cx, "Import document…");
    assert!(app.read_with(cx, |app, _| app.path_picker.is_some()));
}

#[test]
fn retry_after_reopening_uses_the_pending_format_and_keeps_the_old_citation() -> anyhow::Result<()>
{
    use u_forge_documents::Format;
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let group = library.create_group("Harbor")?;
    let token = CancelToken::new();
    let run = |library: &mut Library, request| {
        import::run(
            library,
            &mut None,
            request,
            &token,
            watch::channel(String::new()).0,
        )
    };
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/documents/Tides.epub");
    run(&mut library, Request::File(path, None, group))?;
    let original = library.editions()?.remove(0);
    let id = original.source.document_id;
    let words = library.words("Ebb beacon", Some(id), 5, &CancellationToken::new())?;
    let chapter = &words.hits[0].passage;
    let saved = library.read_markdown(&original, Some(chapter))?.unwrap();
    let bytes = include_bytes!("../../../../benchmarks/documents/Password.txt");
    let pending = library.stage_with_cancellation(
        Some(id),
        UNGROUPED,
        "Password",
        Format::from_path(std::path::Path::new("Password.txt")).unwrap(),
        bytes,
        &token,
    )?;
    drop(library);

    let mut library = Library::open_in(profile.path())?;
    assert_eq!(library.editions()?.len(), 2);
    run(&mut library, Request::Retry(pending.clone()))?;
    let library = Library::open_in(profile.path())?;
    let editions = library.editions()?;
    assert_eq!(editions.len(), 1);
    assert_eq!(editions[0].source, pending);
    assert!(editions[0].current && complete(&editions[0]));
    assert_eq!(editions[0].group_id, group);
    let words = library.words("kingfisher", Some(id), 5, &CancellationToken::new())?;
    assert!(words.hits[0].passage.headings.is_empty());
    assert!(
        library
            .words("beacon", Some(id), 5, &CancellationToken::new())?
            .hits
            .is_empty()
    );
    let historical = library.read_markdown(&original, Some(chapter))?.unwrap();
    assert_eq!(historical.text, saved.text);
    assert_eq!(historical.location, saved.location);
    Ok(())
}

#[test]
fn ordinary_import_of_a_pending_pdf_requires_explicit_retry() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let salt = library.stage("Salt", b"Salt")?;
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/documents/Iron.pdf");
    let iron = library.stage_replacement(salt.document_id, "Iron", &std::fs::read(&path)?)?;
    let before = library.editions()?;
    drop(library);

    let mut library = Library::open_in(profile.path())?;
    let mut importer = None;
    let result = import::run(
        &mut library,
        &mut importer,
        Request::File(path, None, UNGROUPED),
        &CancelToken::new(),
        watch::channel(String::new()).0,
    )?;
    assert_eq!(library.editions()?, before);
    assert!(importer.is_none());
    assert!(
        result.contains("Retry") && result.contains("Iron"),
        "{result}"
    );
    assert_eq!(before[1].source, iron);
    Ok(())
}

#[test]
fn cancelled_retry_leaves_the_snapshot_and_current_edition_alone() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let source = library.stage("Salt", b"saved")?;
    let pending = library.stage_replacement(source.document_id, "Iron", b"new")?;
    let cancel = CancelToken::new();
    cancel.cancel();
    let error = import::run(
        &mut library,
        &mut None,
        Request::Retry(pending.clone()),
        &cancel,
        watch::channel(String::new()).0,
    )
    .unwrap_err();
    assert_eq!(import::message(&error), "Import cancelled.");
    let editions = library.editions()?;
    assert!(editions[0].current && editions[0].source == source);
    assert!(!editions[1].current && editions[1].source == pending);
    assert_eq!(library.original(&pending)?.unwrap(), b"new");
    Ok(())
}
