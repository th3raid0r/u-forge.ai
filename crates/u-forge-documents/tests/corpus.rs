//! Run with `make test-document-pdfs` to exercise executable-relative assets.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use u_forge_documents::{CancelToken, Header, ImportError, Issue, PdfImporter};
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

    let id = Uuid::from_u128(1);
    let token = CancelToken::new();
    let mut first = None;
    for (name, bytes, doc_id, answer) in [
        ("Salt", SALT, id, "Open the floodgate"),
        ("Salt", SALT, id, "Open the floodgate"),
        ("Iron", IRON, Uuid::from_u128(2), "Seal the vault"),
        ("Broken", BROKEN, id, "Open the floodgate"),
    ] {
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
        assert_eq!(import.source.document_id, doc_id);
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
    }

    let partial = importer
        .import(id, SALT, &token, Some(Duration::ZERO), None)
        .unwrap();
    assert!(!partial.is_complete());
    assert_eq!(partial.issues, [Issue::TimedOut]);
    assert_eq!((partial.pages_done, partial.pages_selected), (0, 2));
    assert!(partial.passages.is_empty());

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
    let retry = importer
        .import(id, SALT, &CancelToken::new(), None, None)
        .unwrap();
    assert!(retry.is_complete());
    assert!(retry.passages.contains(&first.unwrap()));
}
