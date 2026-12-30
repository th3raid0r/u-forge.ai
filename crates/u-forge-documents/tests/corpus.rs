//! Run with `make test-document-pdfs` to exercise executable-relative assets.
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

mod common;
#[path = "corpus/formats.rs"]
mod formats;
#[cfg(target_os = "linux")]
#[path = "corpus/owned.rs"]
mod owned;

use common::Model;
use u_forge_core::{
    queue::CancellationToken,
    search::{SearchStageStatus as Status, WindowEnd},
};
use u_forge_documents::{CancelToken, Header, ImportError, Issue, Library, PdfImporter};
use u_forge_documents::{
    Passage, PassageEvidence, PassageMode,
    PassageSearch::{Semantic, SemanticDuringGeneration, Words},
    Retrieval,
};
use uuid::Uuid;

const SALT: &[u8] = include_bytes!("../../../benchmarks/documents/Salt.pdf");
const FERRY: &[u8] = include_bytes!("../../../benchmarks/documents/Ferry.pdf");
const CROSSINGS: &[u8] = include_bytes!("../../../benchmarks/documents/Crossings.pdf");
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
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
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
        assert_eq!(library.original(&source).unwrap().unwrap(), bytes);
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
            runtime
                .block_on(check_semantics(
                    profile.path(),
                    first.as_ref().unwrap(),
                    hit,
                ))
                .unwrap();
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
            assert_eq!(library.original(&salt).unwrap().unwrap(), SALT);
            runtime.block_on(async {
                let model = Arc::new(Model::default());
                let queue = model.queue();
                let reader = Retrieval::from(Library::open_in(profile.path()).unwrap());
                let fallback = reader
                    .search("73", Some(doc_id), 5, Semantic(Some(&queue)), &search)
                    .await
                    .unwrap();
                assert_eq!(
                    fallback.outcomes.standard_semantic.status,
                    Status::Unavailable
                );
                assert_eq!(&fallback.hits[0].passage, hit);
                assert!(model.inputs.lock().unwrap().is_empty());
                let combined = reader
                    .search("release water?", None, 1, Semantic(Some(&queue)), &search)
                    .await
                    .unwrap();
                assert_eq!(combined.outcomes.standard_semantic.status, Status::Applied);
                assert_eq!(combined.editions.len(), 2);
                assert_eq!(combined.hits[0].passage.headings, ["Iron Harbor"]);
                assert!(
                    combined
                        .semantic_coverage
                        .iter()
                        .any(|c| c.source == source && c.indexed == 0)
                );
            });
        }
        eprintln!(
            "{name} after reopen: {} combined hits for 73, scoped p.2 row {}: {answer}",
            combined.hits.len(),
            row.row
        );
    }

    // Ferry uses font sizes. Crossings uses equal-size headings with a PDF
    // outline that places Lost cargo outside the Crossings chapter.
    for (name, bytes, parent) in [
        ("Ferry", FERRY, "Crossing the Blackwater"),
        ("Crossings", CROSSINGS, "Crossings"),
    ] {
        let ferry = library.stage(name, bytes).unwrap();
        let scope = Some(ferry.document_id);
        let import = importer
            .import(ferry.document_id, bytes, &token, None, None)
            .unwrap();
        assert!(library.publish(&import, &token).unwrap().is_complete());
        drop(library);
        library = Library::open_in(profile.path()).unwrap();
        let fares = library
            .words(&format!("{parent} silver lantern"), scope, 3, &search)
            .unwrap();
        assert_eq!(fares.hits.len(), 1);
        let rule = &fares.hits[0].passage;
        assert_eq!(rule.source, ferry);
        assert_eq!(rule.headings, [parent, "Night fares"]);
        assert_eq!(rule.regions.len(), 2);
        assert_eq!(library.resolve(rule).unwrap().as_ref(), Some(rule));
        assert!(
            library
                .words("lantern flag", scope, 3, &search)
                .unwrap()
                .hits
                .is_empty()
        );
        let model = Arc::new(Model::default());
        let reader = Retrieval::from(Library::open_in(profile.path()).unwrap());
        runtime
            .block_on(async { reader.index(&ferry, &model.queue(), &search).await })
            .unwrap();
        let inputs = model.inputs.lock().unwrap();
        assert_eq!(inputs.len(), 3);
        assert_eq!(inputs[0], format!("{parent} Night fares\n{}", rule.text));
        assert!(inputs[1].starts_with(&format!("{parent} Flood warning\n")));
        if name == "Crossings" {
            assert!(inputs[2].starts_with("Lost cargo\n"));
        }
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
    let bytes = library.original(&staged).unwrap().unwrap();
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

const EXACT: &str = "Roll d100 73";
const LIMIT: usize = 3;

fn queries([salt, iron]: [&Passage; 2]) -> [(&'static str, Option<Uuid>); 7] {
    let salt = Some(salt.source.document_id);
    let iron = Some(iron.source.document_id);
    [
        (EXACT, salt),
        (EXACT, iron),
        (EXACT, None),
        ("release water?", salt),
        ("release water?", None),
        ("protect riches!", iron),
        ("protect riches!", None),
    ]
}

fn check_ranked(
    evidence: &PassageEvidence,
    query: &str,
    scope: Option<Uuid>,
    citations: [&Passage; 2],
) {
    assert_eq!(evidence.requested, PassageMode::Semantic);
    assert!(!evidence.generation_slot_fallback);
    assert_eq!(evidence.query, query);
    assert_eq!(evidence.document_id, scope);
    assert_eq!(evidence.outcomes.fts.status, Status::IntentionallySkipped);
    assert_eq!(evidence.outcomes.standard_semantic.status, Status::Applied);
    assert_eq!(
        evidence.standard_semantic.unwrap().end,
        WindowEnd::Truncated
    );
    assert_eq!(evidence.hits.len(), LIMIT);
    assert_eq!(
        evidence.semantic_coverage.len(),
        if scope.is_some() { 1 } else { 2 }
    );
    for coverage in &evidence.semantic_coverage {
        let edition = evidence
            .editions
            .iter()
            .find(|e| e.source == coverage.source)
            .unwrap();
        assert_eq!(
            coverage.indexed,
            edition.coverage.as_ref().unwrap().passage_count
        );
        assert!(coverage.indexed > 0);
    }
    for (index, hit) in evidence.hits.iter().enumerate() {
        assert_eq!(hit.query_id, evidence.query_id);
        assert_eq!(hit.rank, index + 1);
        assert!(hit.semantic_distance.unwrap().is_finite());
        assert!(hit.fts_score.is_none());
        assert!(citations.iter().any(|c| c.source == hit.passage.source));
        assert!(scope.is_none_or(|id| id == hit.passage.source.document_id));
    }
}

async fn check_semantics(
    root: &std::path::Path,
    salt: &Passage,
    iron: &Passage,
) -> anyhow::Result<()> {
    let model = Arc::new(Model::default());
    let queue = model.queue();
    let token = CancellationToken::new();
    let reader = Retrieval::from(Library::open_in(root)?);
    let mut indexed = 0;
    for citation in [salt, iron] {
        indexed += reader.index(&citation.source, &queue, &token).await?;
    }
    drop(reader);
    let library = Library::open_in(root)?;
    let expected: usize = library
        .editions()?
        .iter()
        .map(|e| e.coverage.as_ref().unwrap().passage_count)
        .sum();
    assert_eq!(indexed, expected);
    {
        let inputs = model.inputs.lock().unwrap();
        assert_eq!(inputs.len(), indexed);
        assert!(
            inputs
                .iter()
                .any(|s| s == "Salt Harbor\nRoll d100 Harbor consequence\n73\tOpen the floodgate")
        );
        assert!(
            inputs
                .iter()
                .any(|s| s == "Iron Harbor\nRoll d100 Harbor consequence\n73\tSeal the vault")
        );
    }

    let reader = Retrieval::from(Library::open_in(root)?);
    for (query, scope) in queries([salt, iron]) {
        let words = reader.search(query, scope, LIMIT, Words, &token).await?;
        assert_eq!(words.outcomes.fts.status, Status::Applied);
        let evidence = reader
            .search(query, scope, LIMIT, Semantic(Some(&queue)), &token)
            .await?;
        check_ranked(&evidence, query, scope, [salt, iron]);
        for hit in &evidence.hits {
            assert_eq!(library.resolve(&hit.passage)?.as_ref(), Some(&hit.passage));
        }
        if query == EXACT {
            assert_eq!(words.hits.len(), if scope.is_some() { 1 } else { 2 });
        } else {
            assert!(words.hits.is_empty());
            let citation = if query == "release water?" {
                salt
            } else {
                iron
            };
            let winner = &evidence.hits[0];
            assert_eq!(winner.semantic_distance, Some(0.));
            assert_eq!(&winner.passage, citation);
            eprintln!(
                "semantic {query:?} scope={scope:?}: {:?} p.{} {:?}, distance={:?}",
                winner.passage.headings,
                winner.passage.regions[0].page_no,
                winner.passage.text,
                winner.semantic_distance
            );
        }
    }
    let before = model.inputs.lock().unwrap().len();
    assert_eq!(before, indexed + 7);
    // A better neighbor in another edition must not consume the scoped limit.
    let scoped = reader
        .search(
            "release water?",
            Some(iron.source.document_id),
            1,
            Semantic(Some(&queue)),
            &token,
        )
        .await?;
    assert_eq!(scoped.hits[0].passage.source, iron.source);
    assert_eq!(scoped.hits[0].semantic_distance, Some(1.));
    let held = reader
        .search("Roll d100 73", None, 5, SemanticDuringGeneration, &token)
        .await?;
    assert!(held.generation_slot_fallback);
    assert_eq!(
        held.outcomes.standard_semantic.status,
        Status::IntentionallySkipped
    );
    assert_eq!(held.outcomes.fts.status, Status::Applied);
    assert_eq!(held.hits.len(), 2);
    for citation in [salt, iron] {
        assert!(held.hits.iter().any(|hit| &hit.passage == citation));
    }
    assert_eq!(model.inputs.lock().unwrap().len(), before + 1);
    eprintln!(
        "deterministic: {indexed} indexed + 8 queries; generation fallback 2 Words hits, 0 requests"
    );
    Ok(())
}
