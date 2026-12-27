use super::*;
use crate::tests::harbor;
use docling_pdf::{Completion, Converted};

fn extraction(source: &Source) -> Import {
    crate::project(
        source.clone(),
        Converted {
            document: harbor(true),
            completion: Completion::Complete,
        },
        &CancelToken::new(),
    )
    .unwrap()
}

fn partial(source: &Source, done: usize) -> Import {
    let mut import = extraction(source);
    import.pages_done = done;
    import.issues.push(Issue::TimedOut);
    import.passages.retain(|p| p.regions[0].page_no <= done);
    import
}

#[test]
fn reopen_recovers_exact_bytes_not_a_similarly_named_book() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let original = Library::open_in(profile.path())?.stage("Harbor", b"Salt")?;
    let mut library = Library::open_in(profile.path())?;
    assert_eq!(library.stage("Renamed", b"Salt")?, original);
    let other = library.stage("Harbor", b"Iron")?;
    assert_ne!(original.document_id, other.document_id);
    assert_eq!(library.pdf(&original)?.unwrap(), b"Salt");
    assert_eq!(library.pdf(&other)?.unwrap(), b"Iron");
    let wrong = Source {
        document_id: other.document_id,
        ..original
    };
    assert_eq!(library.pdf(&wrong)?, None);
    Ok(())
}

#[test]
fn interrupted_first_import_keeps_coverage_and_retries_after_reopen() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let source = library.stage("Harbor", b"Salt")?;
    assert_eq!(library.editions()?[0].coverage, None);
    let token = CancelToken::new();
    let empty = library.publish(&partial(&source, 0), &token)?;
    assert!(!empty.is_complete());
    assert_eq!(empty.passage_count, 0);
    let interrupted = partial(&source, 1);
    let saved = library.publish(&interrupted, &token)?;
    assert_eq!(saved.issues, [Issue::TimedOut]);
    assert_eq!((saved.pages_done, saved.pages_selected), (1, 2));
    assert!(saved.passage_count > 0);
    drop(library);

    let mut library = Library::open_in(profile.path())?;
    assert_eq!(library.editions()?[0].coverage.as_ref(), Some(&saved));
    let citation = &interrupted.passages[0];
    assert_eq!(library.resolve(citation)?.as_ref(), Some(citation));
    assert_eq!(library.publish(&partial(&source, 0), &token)?, saved);
    let mut full = extraction(&source);
    full.passages[0].text = "A ship departs.".into();
    let complete = library.publish(&full, &token)?;
    assert!(complete.is_complete());
    assert_eq!(library.resolve(citation)?, None);
    assert_eq!(library.publish(&interrupted, &token)?, complete);
    assert_eq!(
        library.resolve(&full.passages[0])?.as_ref(),
        Some(&full.passages[0])
    );
    Ok(())
}

#[test]
fn replacement_is_atomic_and_preserves_historical_citations() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let token = CancelToken::new();
    let salt = library.stage("Harbor", b"Salt")?;
    let old = extraction(&salt);
    library.publish(&old, &token)?;
    let stale = library.stage_replacement(salt.document_id, "Draft", b"Draft")?;
    let iron = library.stage_replacement(salt.document_id, "Harbor", b"Iron")?;
    assert!(matches!(
        library.publish(&extraction(&stale), &token),
        Err(LibraryError::SourceMismatch)
    ));
    let pending = library.publish(&partial(&iron, 1), &token)?;
    let mut new = extraction(&iron);
    let stopped = CancelToken::new();
    stopped.cancel();
    assert!(matches!(
        library.publish(&new, &stopped),
        Err(LibraryError::Cancelled)
    ));
    // Fail on the second passage after edition switch and first insert.
    new.passages[1].source = salt.clone();
    assert!(matches!(
        library.publish(&new, &token),
        Err(LibraryError::SourceMismatch)
    ));
    drop(library);

    let mut library = Library::open_in(profile.path())?;
    let entries = library.editions()?;
    assert_eq!(entries.len(), 2);
    assert!(entries[0].current && entries[0].source == salt);
    assert!(!entries[1].current && entries[1].source == iron);
    assert_eq!(entries[1].coverage, Some(pending));
    new.passages[1].source = iron.clone();
    assert!(library.publish(&new, &token)?.is_complete());
    assert!(matches!(
        library.publish(&old, &token),
        Err(LibraryError::SourceMismatch)
    ));
    let library = Library::open_in(profile.path())?;
    let entries = library.editions()?;
    assert_eq!(entries.len(), 1);
    assert!(entries[0].current && entries[0].source == iron);
    let citation = old.passages.last().unwrap();
    assert_eq!(library.resolve(citation)?.as_ref(), Some(citation));
    assert_eq!(library.pdf(&salt)?.unwrap(), b"Salt");
    let mut wrong = citation.clone();
    wrong.source.document_id = Uuid::new_v4();
    assert_eq!(library.resolve(&wrong)?, None);
    Ok(())
}
