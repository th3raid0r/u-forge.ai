use super::*;
use crate::ui::{click_control, theme::UiTheme};
use gpui::{TestAppContext, VisualTestContext};
use std::time::{Duration, Instant};
use u_forge_documents::{Import, Issue};

pub(super) fn settle(dialog: &Entity<LibraryView>, cx: &mut VisualTestContext) {
    wait_until(dialog, cx, |d| {
        d.job.is_none() && d.search.as_ref().is_none_or(|s| !s.busy())
    });
}

pub(super) fn wait_until(
    dialog: &Entity<LibraryView>,
    cx: &mut VisualTestContext,
    ready: impl Fn(&LibraryView) -> bool,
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
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let dialog = cx.new(|cx| LibraryView::new(profile.path().into(), runtime.handle().clone(), cx));
    let (_, cx) = cx.add_window_view(|w, cx| gpui::base::Root::new(dialog.clone(), w, cx));
    cx.update(|window, _| window.refresh());
    settle(&dialog, cx);
    dialog.read_with(cx, |d, _| {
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
    dialog.read_with(cx, |d, cx| {
        assert_eq!(d.replacing.as_ref().unwrap().source, source);
        assert_eq!(d.path.read(cx).value(cx), "new.pdf");
        assert!(d.job.is_none());
    });
    click_control(cx, "Back");
    assert!(dialog.read_with(cx, |d, cx| d.replacing.is_none()
        && d.path.read(cx).value(cx).is_empty()));
    click_control(cx, "Browse for a path");
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    assert!(
        dialog.read_with(cx, |d, cx| d.path.read(cx).value(cx).is_empty()
            && d.job.is_none())
    );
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
        Request::File(path, None),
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
    assert_eq!(library.pdf(&pending)?.unwrap(), b"new");
    Ok(())
}
