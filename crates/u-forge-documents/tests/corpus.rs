//! Run with `make test-document-pdfs` to exercise executable-relative assets.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use u_forge_core::queue::CancellationToken;
use u_forge_documents::{CancelToken, Header, ImportError, Issue, Library, PdfImporter};
use uuid::Uuid;

const SALT: &[u8] = include_bytes!("../../../benchmarks/documents/Salt.pdf");
const IRON: &[u8] = include_bytes!("../../../benchmarks/documents/Iron.pdf");
const BROKEN: &[u8] = include_bytes!("../../../benchmarks/documents/Broken.pdf");

#[test]
#[ignore = "requires a staged executable without models"]
fn missing_layout() {
    let mut importer = PdfImporter::new().unwrap();
    let result = importer.import(Uuid::nil(), SALT, &CancelToken::new(), None, None);
    assert!(
        matches!(result, Err(ImportError::MissingLayout(_))),
        "{result:?}"
    );
}

#[test]
#[ignore = "requires a staged executable with the Docling layout model"]
fn packaged_import() {
    let start = Instant::now();
    let mut importer = PdfImporter::new().unwrap();
    eprintln!("pipeline: {:?}", start.elapsed());

    let profile = tempfile::tempdir().unwrap();
    let mut library = Library::open_in(profile.path()).unwrap();
    let salt = library.stage("Salt", SALT).unwrap();
    let token = CancelToken::new();
    let search = CancellationToken::new();
    let mut first = None;
    for (name, bytes, answer) in [
        ("Salt", SALT, "Open the floodgate"),
        ("Salt", SALT, "Open the floodgate"),
        ("Iron", IRON, "Seal the vault"),
        ("Broken", BROKEN, "Open the floodgate"),
    ] {
        let source = if name == "Broken" {
            library
                .stage_replacement(salt.document_id, name, bytes)
                .unwrap()
        } else {
            library.stage(name, bytes).unwrap()
        };
        let doc_id = source.document_id;
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let start = Instant::now();
        let import = importer
            .import(
                doc_id,
                bytes,
                &token,
                None,
                Some(Arc::new(move |pg| {
                    sink.lock()
                        .unwrap()
                        .push((pg.pages_done, pg.pages_selected))
                })),
            )
            .unwrap();
        eprintln!(
            "{name}: {:?}, {} passages",
            start.elapsed(),
            import.passages.len()
        );
        assert!(import.is_complete(), "{:?}", import.issues);
        assert_eq!((import.pages_done, import.pages_selected), (2, 2));
        let mut progress = events.lock().unwrap();
        progress.sort_unstable();
        assert_eq!(*progress, [(1, 2), (2, 2)]);
        assert_eq!(import.source, source);
        assert!(import.passages.iter().any(|p| p.table.is_none()
            && p.text == "Roll once when a ship reaches the harbor."
            && p.regions[0].page_no == 2));

        let rolls: Vec<_> = import
            .passages
            .iter()
            .filter_map(|p| p.table.as_ref()?.cells.first()?.parse::<usize>().ok())
            .collect();
        assert_eq!(rolls, (1..=100).collect::<Vec<_>>());
        let hit = import
            .passages
            .iter()
            .find(|p| p.table.as_ref().is_some_and(|row| row.cells[0] == "73"))
            .unwrap();
        let row = hit.table.as_ref().unwrap();
        assert_eq!(hit.source, import.source);
        assert_eq!(hit.item_ref, "#/tables/1");
        assert_eq!(hit.headings, [format!("{name} Harbor")]);
        assert_eq!(hit.regions[0].page_no, 2);
        assert_eq!(hit.regions[0].bbox.coord_origin, "BOTTOMLEFT");
        assert_eq!(row.cells, ["73", answer]);
        if name == "Broken" {
            assert_eq!(row.row, 22);
            assert_eq!(row.header, Header::Ambiguous);
        } else {
            assert_eq!(row.row, 23);
            assert_eq!(
                row.header,
                Header::RepeatedFirstRow(vec!["Roll d100".into(), "Harbor consequence".into()])
            );
        }
        if let Some(original) = &first {
            if name == "Salt" {
                assert_eq!(hit, original);
            } else {
                assert_ne!(hit.source.revision, original.source.revision);
            }
        } else {
            assert_eq!(
                hit.source.revision,
                "e41a1635ca55be9f45b5f1b98d9504543c15c1bff873b3685a9d3656df06747d"
            );
            first = Some(hit.clone());
        }

        library.publish(&import, &token).unwrap();
        drop(library);
        library = Library::open_in(profile.path()).unwrap();
        let scoped = library.words("73", Some(doc_id), 10, &search).unwrap();
        assert_eq!(scoped.editions.len(), 1);
        assert_eq!(scoped.hits.len(), 1);
        assert_eq!(&scoped.hits[0].passage, hit);
        assert_eq!(library.resolve(hit).unwrap().as_ref(), Some(hit));
        assert_eq!(library.pdf(&source).unwrap().unwrap(), bytes);
        let combined = library.words("73", None, 10, &search).unwrap();
        assert!(!combined.truncated);
        assert_eq!(combined.hits.len(), if name == "Salt" { 1 } else { 2 });
        assert!(combined.hits.iter().any(|h| &h.passage == hit));
        if name == "Iron" {
            assert!(
                combined
                    .hits
                    .iter()
                    .any(|h| Some(&h.passage) == first.as_ref())
            );
            let labeled = library.words("Roll d100 73", None, 10, &search).unwrap();
            assert_eq!(labeled.hits.len(), 2);
        }
        if name == "Broken" {
            assert!(
                library
                    .words("Salt 73", None, 10, &search)
                    .unwrap()
                    .hits
                    .is_empty()
            );
            assert!(
                library
                    .words("d100 73", Some(doc_id), 10, &search)
                    .unwrap()
                    .hits
                    .is_empty()
            );
            assert_eq!(library.resolve(first.as_ref().unwrap()).unwrap(), first);
            assert_eq!(library.pdf(&salt).unwrap().unwrap(), SALT);
        }
        eprintln!(
            "{name} after reopen: {} combined hits for 73, scoped p.2 row {}: {answer}",
            combined.hits.len(),
            row.row
        );
    }

    let retry_profile = tempfile::tempdir().unwrap();
    let mut library = Library::open_in(retry_profile.path()).unwrap();
    assert_eq!(library.resolve(first.as_ref().unwrap()).unwrap(), None);
    let staged = library.stage("Salt", SALT).unwrap();
    let id = staged.document_id;
    let partial = importer
        .import(id, SALT, &token, Some(Duration::ZERO), None)
        .unwrap();
    assert!(!partial.is_complete());
    assert_eq!(partial.issues, [Issue::TimedOut]);
    assert_eq!((partial.pages_done, partial.pages_selected), (0, 2));
    assert!(partial.passages.is_empty());
    library.publish(&partial, &token).unwrap();

    // The staged runner sets one Docling worker. A page can render ahead,
    // but cancellation must stop processing before the second callback.
    let completed = Arc::new(Mutex::new(Vec::new()));
    let sink = completed.clone();
    let stop = token.clone();
    let result = importer.import(
        id,
        SALT,
        &token,
        None,
        Some(Arc::new(move |pg| {
            sink.lock()
                .unwrap()
                .push((pg.pages_done, pg.pages_selected));
            stop.cancel();
        })),
    );
    assert!(matches!(result, Err(ImportError::Cancelled)));
    assert_eq!(*completed.lock().unwrap(), [(1, 2)]);
    drop(library);
    let mut library = Library::open_in(retry_profile.path()).unwrap();
    let before = library.words("73", None, 1, &search).unwrap();
    assert!(before.hits.is_empty());
    assert_eq!(
        before.editions[0].coverage.as_ref().unwrap().issues,
        [Issue::TimedOut]
    );
    let bytes = library.pdf(&staged).unwrap().unwrap();
    let fresh = CancelToken::new();
    let retry = importer.import(id, &bytes, &fresh, None, None).unwrap();
    assert!(retry.is_complete());
    let mut expected = first.unwrap();
    expected.source = staged;
    assert!(retry.passages.contains(&expected));
    assert!(library.publish(&retry, &fresh).unwrap().is_complete());
    assert_eq!(
        library.words("73", None, 1, &search).unwrap().hits[0].passage,
        expected
    );
}
