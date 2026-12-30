use super::*;
use crate::tests::harbor;
use docling_pdf::{Completion, Converted};
use u_forge_core::queue::CancellationToken;

#[test]
fn words_distinguish_missing_empty_limited_failed_and_cancelled() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let token = CancellationToken::new();
    let salt = library.stage("Salt", b"Salt")?;
    let scope = Some(salt.document_id);
    let convert = CancelToken::new();
    library.publish(&partial(&salt, 1), &convert)?;
    let iron = library.stage("Iron", b"Iron")?;
    library.publish(&extraction(&iron), &convert)?;
    let none = library.words("73", scope, 5, &token)?;
    assert!(none.hits.is_empty() && !none.truncated);
    assert_eq!(none.editions[0].coverage.as_ref().unwrap().pages_done, 1);
    let combined = library.words("73", None, 5, &token)?;
    assert_eq!(combined.editions.len(), 2);
    assert_eq!(combined.hits.len(), 1);
    assert_eq!(combined.hits[0].passage.source, iron);
    let partial = library.words("wait", scope, 5, &token)?;
    assert_eq!(partial.hits.len(), 1);
    assert_eq!(partial.hits[0].passage.source, salt);
    library.publish(&extraction(&salt), &convert)?;
    let limited = library.words("Dockside, d100: 73?", None, 1, &token)?;
    assert!(limited.truncated && limited.hits.len() == 1);
    assert!(limited.hits[0].score.is_finite());
    assert_eq!(
        library.words("73", scope, 5, &token)?.hits[0]
            .passage
            .source,
        salt
    );
    assert!(library.words("AND", None, 1, &token)?.hits.is_empty());
    assert!(matches!(
        library.words("?!", None, 1, &token),
        Err(LibraryError::EmptyQuery)
    ));
    assert!(matches!(
        library.words("73", Some(Uuid::new_v4()), 1, &token),
        Err(LibraryError::UnknownDocument(_))
    ));
    let stop = CancellationToken::new();
    stop.cancel();
    assert!(matches!(
        library.words("73", None, 1, &stop),
        Err(LibraryError::Cancelled)
    ));
    library.0.execute_batch("DROP TABLE words")?;
    assert!(matches!(
        library.words("73", None, 1, &token),
        Err(LibraryError::Storage(_))
    ));
    Ok(())
}

#[test]
fn retry_and_retirement_invalidate_vectors_but_not_historical_evidence() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let convert = CancelToken::new();
    let salt = library.stage("Salt", b"Salt")?;
    let seed = |library: &Library| -> anyhow::Result<()> {
        library.0.execute(
            "INSERT INTO semantic_editions (revision, space, hq_space) VALUES (?1, 'fixture', 'hq')",
            params![salt.revision],
        )?;
        library.0.execute(
            "INSERT INTO passage_vectors (passage_id, embedding, hq_embedding)
             SELECT id, x'0000803f', x'0000803f' FROM searchable",
            [],
        )?;
        Ok(())
    };
    let indexed = |library: &Library| {
        library.0.query_row(
            "SELECT (SELECT count(*) FROM semantic_editions), count(*) FROM passage_vectors",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
    };
    library.publish(&partial(&salt, 1), &convert)?;
    seed(&library)?;
    assert!(indexed(&library)?.1 > 0);
    let original = extraction(&salt);
    library.publish(&original, &convert)?;
    assert_eq!(indexed(&library)?, (0, 0));
    seed(&library)?;
    let iron = library.stage_replacement(salt.document_id, "Iron", b"Iron")?;
    library.publish(&partial(&iron, 1), &convert)?;
    library.publish(&original, &convert)?;
    let expected = (1, original.passages.len() as i64);
    assert_eq!(indexed(&library)?, expected);

    let mut replacement = extraction(&iron);
    replacement.passages[1].source = salt.clone();
    assert!(matches!(
        library.publish(&replacement, &convert),
        Err(LibraryError::SourceMismatch)
    ));
    assert_eq!(indexed(&library)?, expected);
    library.publish(&extraction(&iron), &convert)?;
    drop(library);
    let library = Library::open_in(profile.path())?;
    assert_eq!(indexed(&library)?, (0, 0));
    let citation = &original.passages[1];
    assert_eq!(library.resolve(citation)?.as_ref(), Some(citation));
    let words = library.words("73", None, 5, &CancellationToken::new())?;
    assert_eq!(words.hits.len(), 1);
    assert_eq!(words.hits[0].passage.source, iron);
    Ok(())
}

#[test]
fn only_the_current_edition_contributes_to_words() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let token = CancellationToken::new();
    let convert = CancelToken::new();
    let salt = library.stage("Harbor", b"Salt")?;
    let original = extraction(&salt);
    library.publish(&original, &convert)?;
    let citation = library
        .words("floodgate", None, 1, &token)?
        .hits
        .remove(0)
        .passage;
    let iron = library.stage_replacement(salt.document_id, "Harbor", b"Iron")?;
    let mut pending = partial(&iron, 1);
    pending.passages[0].text = "vault".into();
    library.publish(&pending, &convert)?;
    assert!(library.words("vault", None, 1, &token)?.hits.is_empty());
    let current = library.words("floodgate", None, 1, &token)?;
    assert_eq!(current.hits[0].passage, citation);
    assert_eq!(current.editions.len(), 2);
    let mut new = extraction(&iron);
    new.passages[0].text = "vault".into();
    new.passages.retain(|p| !p.text.contains("floodgate"));
    library.publish(&new, &convert)?;
    library.publish(&new, &convert)?;
    drop(library);
    let library = Library::open_in(profile.path())?;
    assert!(library.words("floodgate", None, 1, &token)?.hits.is_empty());
    assert!(
        library
            .words("73", Some(salt.document_id), 5, &token)?
            .hits
            .is_empty()
    );
    let hits = library.words("vault", None, 5, &token)?.hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].passage.source, iron);
    assert_eq!(library.resolve(&citation)?, Some(citation));
    Ok(())
}

#[test]
fn user_library_survives_world_reset_without_changing_graph_or_vectors() -> anyhow::Result<()> {
    use u_forge_core::{
        ChunkType, EMBEDDING_DIMENSIONS, EmbeddingSpace, HIGH_QUALITY_EMBEDDING_DIMENSIONS,
        KnowledgeGraph, ObjectBuilder,
    };

    let profile = tempfile::tempdir()?;
    let root = profile.path();
    let mut paths = UserPaths {
        data_dir: root.join("data"),
        config_dir: root.join("config"),
        config_file: root.join("config/u-forge.toml"),
        defaults_dir: root.join("data/defaults"),
        cache_dir: root.join("cache"),
        db_dir: root.join("data/db/first"),
    };
    let first = KnowledgeGraph::new(&paths.db_dir)?;
    let node = ObjectBuilder::custom("port".into(), "Dawn".into()).add_to_graph(&first)?;
    let chunk = first.add_text_chunk(node, "Quayside".into(), ChunkType::UserNote)?[0];
    let fixture = |dimensions| EmbeddingSpace {
        model: "fixture".into(),
        checkpoint_revision: "1".into(),
        preprocessing: "literal".into(),
        output_transform: "unit".into(),
        implementation: "fixture".into(),
        dimensions,
    };
    let standard = fixture(EMBEDDING_DIMENSIONS);
    let hq = fixture(HIGH_QUALITY_EMBEDDING_DIMENSIONS);
    let a = vec![0.25; standard.dimensions];
    let b = vec![0.5; hq.dimensions];
    first.upsert_chunk_embedding(&standard, chunk, &a)?;
    first.upsert_chunk_embedding_hq(&hq, chunk, &b)?;
    let snapshot = |graph: &KnowledgeGraph| -> anyhow::Result<_> {
        let stats = graph.get_stats()?;
        Ok((
            stats.node_count,
            stats.edge_count,
            stats.chunk_count,
            stats.embedded_count,
            stats.embedded_hq_count,
            graph.search_chunks_semantic(&standard, &a, 1)?,
            graph.search_chunks_semantic_hq(&hq, &b, 1)?,
        ))
    };
    let before = snapshot(&first)?;
    assert_eq!((before.4, before.5[0].0, before.6[0].0), (1, chunk, chunk));
    let mut library = Library::open(&paths)?;
    let source = library.stage("Salt", b"Salt")?;
    library.publish(&extraction(&source), &CancelToken::new())?;
    let find = |library: &Library| -> anyhow::Result<_> {
        let result = library.words("floodgate", None, 1, &CancellationToken::new())?;
        assert_eq!(result.hits.len(), 1);
        Ok(result.hits.into_iter().next().unwrap().passage)
    };
    let citation = find(&library)?;
    drop(library);
    assert_eq!(snapshot(&first)?, before);
    assert!(first.search_chunks_fts("floodgate", 1)?.is_empty());

    paths.db_dir = root.join("data/db/second");
    let second = KnowledgeGraph::new(&paths.db_dir)?;
    ObjectBuilder::custom("port".into(), "Dusk".into()).add_to_graph(&second)?;
    assert_eq!(find(&Library::open(&paths)?)?, citation);
    second.clear_all()?;
    drop(second);
    assert_eq!(
        KnowledgeGraph::new(&paths.db_dir)?.get_stats()?.node_count,
        0
    );
    assert_eq!(find(&Library::open(&paths)?)?, citation);
    assert_eq!(snapshot(&first)?, before);
    Ok(())
}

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
fn upgrade_separates_snapshots_without_changing_citations_or_words() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let dir = profile.path().join("documents");
    std::fs::create_dir(&dir)?;
    let mut db = Connection::open(dir.join("library.db"))?;
    Migrations::new(vec![
        M::up(include_str!("../library.sql")),
        M::up(include_str!("../passages.sql")),
        M::up(include_str!("../words.sql")),
    ])
    .to_latest(&mut db)?;
    let id = Uuid::new_v4();
    let mut citations = Vec::new();
    for (state, bytes) in [("historical", b"Salt"), ("current", b"Iron")] {
        let source = Source::new(id, bytes);
        let mut import = extraction(&source);
        let citation = import.passages.pop().unwrap();
        import.passages = vec![citation.clone()];
        db.execute(
            "INSERT INTO editions (document_id, revision, title, pdf, state, coverage)
             VALUES (?1, ?2, 'Harbor', ?3, ?4, ?5)",
            params![
                id.to_string(),
                source.revision,
                bytes,
                state,
                serde_json::to_string(&Coverage::from(&import))?
            ],
        )?;
        db.execute(
            "INSERT INTO passages (revision, item_ref, grid_row, evidence) VALUES (?1, ?2, ?3, ?4)",
            params![
                source.revision,
                citation.item_ref,
                grid_row(&citation),
                serde_json::to_string(&citation)?
            ],
        )?;
        citations.push(citation);
    }
    drop(db);
    let library = Library::open_in(profile.path())?;
    for (citation, bytes) in citations.iter().zip([b"Salt", b"Iron"]) {
        assert_eq!(library.original(&citation.source)?.unwrap(), bytes);
        assert_eq!(library.resolve(citation)?.as_ref(), Some(citation));
    }
    let result = library.words("73", None, 5, &CancellationToken::new())?;
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.hits[0].passage, citations[1]);
    assert_eq!(result.editions[0].group_id, UNGROUPED);
    assert_eq!(result.editions[0].format, Format::PDF);
    assert!(library.read_markdown(&result.editions[0], None)?.is_none());
    assert!(
        library
            .read_markdown(&result.editions[0], Some(&citations[1]))?
            .is_none()
    );
    assert_eq!(
        result.editions[0].coverage.as_ref().unwrap().passage_count,
        1
    );
    Ok(())
}

#[test]
fn identical_bytes_keep_the_first_format_after_reopening() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let token = CancelToken::new();
    let bytes = b"# Turn the key before ringing the bell.";
    let txt = Format::from_path(Path::new("Notice.TXT")).unwrap();
    let original = Library::open_in(profile.path())?
        .stage_with_cancellation(None, UNGROUPED, "Notice", txt, bytes, &token)?;
    let mut library = Library::open_in(profile.path())?;
    let renamed = library.stage_with_cancellation(
        None,
        UNGROUPED,
        "Notes",
        Format::from_path(Path::new("Notes.md")).unwrap(),
        bytes,
        &token,
    )?;
    assert_eq!(original, renamed);
    assert_eq!(library.editions()?[0].format.extension(), "txt");
    assert_eq!(library.original(&renamed)?.unwrap(), bytes);
    Ok(())
}

#[test]
fn markdown_follows_the_search_snapshot_through_retry_and_replacement() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let salt = library.stage("Harbor", b"Salt")?;
    let cancel = CancelToken::new();
    library.publish(&partial(&salt, 1), &cancel)?;
    let first = library.editions()?.remove(0);
    let old = extraction(&salt);
    let passage = &old.passages[0];
    library.publish(&partial(&salt, 0), &cancel)?;
    assert!(library.read_markdown(&first, Some(passage))?.is_some());
    library.publish(&old, &cancel)?;
    // This one quote survived the retry; the original conversion did not.
    assert_eq!(library.resolve(passage)?.as_ref(), Some(passage));
    assert!(library.read_markdown(&first, Some(passage))?.is_none());
    let found = library.words("arrives", None, 5, &CancellationToken::new())?;
    let edition = &found.editions[0];
    let hit = &found
        .hits
        .iter()
        .find(|h| h.passage.regions[0].page_no == 2)
        .unwrap()
        .passage;
    let replacement = library.stage_replacement(salt.document_id, "Harbor", b"Iron")?;
    let mut document = harbor(true);
    document.add_heading(2, "New tariffs");
    let revised = crate::project(
        replacement,
        Converted {
            document,
            completion: Completion::Complete,
        },
        &cancel,
    )?;
    library.publish(&revised, &cancel)?;
    drop(library);

    let library = Library::open_in(profile.path())?;
    let reading = library.read_markdown(edition, Some(hit))?.unwrap();
    assert_eq!(reading.text, harbor(true).export_to_markdown());
    let range = reading.location.unwrap();
    assert_eq!(&reading.text[range.clone()], hit.text);
    assert!(reading.text[..range.start].contains(&hit.text));
    assert_eq!(
        library.read_markdown(edition, None)?.unwrap().text,
        reading.text
    );
    let current = &library.editions()?[0];
    assert!(library.read_markdown(current, Some(hit))?.is_none());
    assert!(
        library
            .read_markdown(current, None)?
            .unwrap()
            .text
            .contains("New tariffs")
    );
    let mut changed = hit.clone();
    changed.text.push('?');
    assert!(library.read_markdown(edition, Some(&changed))?.is_none());
    Ok(())
}

#[test]
fn source_page_renders_the_cited_revision_after_replacement() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let bytes = include_bytes!("../../../../benchmarks/documents/Salt.pdf");
    let salt = library.stage("Harbor", bytes)?;
    let cancel = CancelToken::new();
    library.publish(&extraction(&salt), &cancel)?;
    let mut citation = library
        .words("73", None, 1, &CancellationToken::new())?
        .hits
        .remove(0)
        .passage;
    let replacement = library.stage_replacement(salt.document_id, "Harbor", b"different")?;
    library.publish(&extraction(&replacement), &cancel)?;
    drop(library);

    let reopened = Library::open_in(profile.path())?;
    assert!(reopened.source_page(&citation, 1)?.is_none());
    let page = reopened.source_page(&citation, 2)?.unwrap();
    assert_eq!(page.page_no, 2);
    assert!(page.png.starts_with(b"\x89PNG"));
    citation.text.push('?');
    assert!(reopened.source_page(&citation, 2)?.is_none());
    Ok(())
}

#[test]
fn reopen_recovers_exact_bytes_not_a_similarly_named_book() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let original = Library::open_in(profile.path())?.stage("Harbor", b"Salt")?;
    let mut library = Library::open_in(profile.path())?;
    assert_eq!(library.stage("Renamed", b"Salt")?, original);
    let other = library.stage("Harbor", b"Iron")?;
    assert_ne!(original.document_id, other.document_id);
    assert_eq!(library.original(&original)?.unwrap(), b"Salt");
    assert_eq!(library.original(&other)?.unwrap(), b"Iron");
    let wrong = Source {
        document_id: other.document_id,
        ..original
    };
    assert_eq!(library.original(&wrong)?, None);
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

fn cancel_on_contention(
    library: &Library,
    root: &Path,
    begin: &str,
) -> anyhow::Result<CancelToken> {
    // rusqlite's busy handler takes a function pointer. Release the other
    // connection's lock only after SQLite reports contention.
    thread_local! {
        static BLOCKER: std::cell::Cell<Option<(Connection, CancelToken)>> = const { std::cell::Cell::new(None) };
    }
    let blocker = Library::open_in(root)?.0;
    blocker.execute_batch(begin)?;
    let stop = CancelToken::new();
    BLOCKER.set(Some((blocker, stop.clone())));
    library.0.busy_handler(Some(|_| {
        let Some((blocker, token)) = BLOCKER.take() else {
            return false;
        };
        token.cancel();
        blocker.execute_batch("ROLLBACK").is_ok()
    }))?;
    Ok(stop)
}

#[test]
fn cancelling_blocked_staging_preserves_the_pending_replacement() -> anyhow::Result<()> {
    check_cancelled_staging("BEGIN IMMEDIATE", b"Broken")?;
    check_cancelled_staging("BEGIN IMMEDIATE", b"Salt")
}

#[test]
fn reader_blocked_replacement_preserves_the_pending_edition_on_cancel() -> anyhow::Result<()> {
    check_cancelled_staging("BEGIN; SELECT * FROM editions", b"Broken")
}

#[test]
fn reader_blocked_reselection_preserves_the_pending_edition_on_cancel() -> anyhow::Result<()> {
    check_cancelled_staging("BEGIN; SELECT * FROM editions", b"Salt")
}

fn check_cancelled_staging(begin: &str, bytes: &[u8]) -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let salt = library.stage("Salt", b"Salt")?;
    library.publish(&extraction(&salt), &CancelToken::new())?;
    library.stage_replacement(salt.document_id, "Iron", b"Iron")?;
    let before = library.editions()?;
    let stop = cancel_on_contention(&library, profile.path(), begin)?;
    let result = library.stage_with_cancellation(
        Some(salt.document_id),
        UNGROUPED,
        "Second choice",
        Format::PDF,
        bytes,
        &stop,
    );
    assert!(stop.is_cancelled());
    assert_eq!(
        Library::open_in(profile.path())?.editions()?,
        before,
        "{result:?}"
    );
    assert!(matches!(result, Err(LibraryError::Cancelled)), "{result:?}");
    Ok(())
}

#[test]
fn reader_blocked_publication_keeps_the_current_edition_on_cancel() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let salt = library.stage("Salt", b"Salt")?;
    library.publish(&extraction(&salt), &CancelToken::new())?;
    let pending = library.stage_replacement(salt.document_id, "Iron", b"Iron")?;
    let before = library.editions()?;
    let stop = cancel_on_contention(&library, profile.path(), "BEGIN; SELECT * FROM editions")?;
    let result = library.publish(&extraction(&pending), &stop);
    assert!(stop.is_cancelled());
    assert!(matches!(result, Err(LibraryError::Cancelled)), "{result:?}");
    assert_eq!(Library::open_in(profile.path())?.editions()?, before);
    Ok(())
}

#[test]
fn cancelling_while_waiting_for_a_writer_does_not_report_duplicate_success() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let source = library.stage("Salt", b"Salt")?;
    let import = extraction(&source);
    let saved = library.publish(&import, &CancelToken::new())?;
    let citation = import.passages.last().unwrap();

    let stop = cancel_on_contention(&library, profile.path(), "BEGIN IMMEDIATE")?;
    let result = library.publish(&import, &stop);
    assert!(stop.is_cancelled());
    assert!(matches!(result, Err(LibraryError::Cancelled)), "{result:?}");
    assert_eq!(library.editions()?[0].coverage.as_ref(), Some(&saved));
    assert_eq!(library.resolve(citation)?.as_ref(), Some(citation));
    assert_eq!(library.publish(&import, &CancelToken::new())?, saved);
    let words = library.words("73", None, 5, &CancellationToken::new())?;
    assert_eq!(words.hits.len(), 1);
    assert_eq!(&words.hits[0].passage, citation);
    Ok(())
}

#[test]
fn reselecting_current_supersedes_pending_but_ordinary_duplicates_do_not() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let token = CancelToken::new();
    let search = CancellationToken::new();
    let a = library.stage("Salt", b"Salt")?;
    library.publish(&extraction(&a), &token)?;
    let citation = library
        .words("73", None, 1, &search)?
        .hits
        .remove(0)
        .passage;
    let b = library.stage_replacement(a.document_id, "Iron", b"Iron")?;
    assert_eq!(library.stage("Salt again", b"Salt")?, a);
    assert_eq!(library.editions()?[1].source, b);
    assert_eq!(
        library.stage_replacement(a.document_id, "Salt", b"Salt")?,
        a
    );
    drop(library);

    let mut library = Library::open_in(profile.path())?;
    let late = library.publish(&extraction(&b), &token);
    assert!(
        matches!(late, Err(LibraryError::SourceMismatch)),
        "{late:?}"
    );
    let result = library.words("73", None, 5, &search)?;
    assert_eq!(result.editions.len(), 1);
    assert_eq!(result.editions[0].source, a);
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.hits[0].passage, citation);
    assert_eq!(library.resolve(&citation)?, Some(citation));
    Ok(())
}

#[test]
fn membership_follows_the_document_and_subscriptions_follow_the_world() -> anyhow::Result<()> {
    let profile = tempfile::tempdir()?;
    let mut library = Library::open_in(profile.path())?;
    let (harbor, inland) = (Uuid::new_v4(), Uuid::new_v4());
    let coast = library.create_group("Harbor")?;
    let token = CancelToken::new();
    let salt =
        library.stage_with_cancellation(None, coast, "Salt", Format::PDF, b"Salt", &token)?;
    assert_eq!(library.stage("Duplicate", b"Salt")?, salt);
    let iron = library.stage_replacement(salt.document_id, "Iron", b"Iron")?;
    assert!(library.editions()?.iter().all(|e| e.group_id == coast));
    library.rename_group(coast, "Salt Coast")?;
    library.set_subscription(harbor, coast, true)?;
    library.set_subscription(inland, UNGROUPED, false)?;
    drop(library);

    let mut library = Library::open_in(profile.path())?;
    let groups = library.groups(harbor)?;
    assert_eq!(groups[1].name, "Salt Coast");
    assert!(groups.iter().all(|g| g.subscribed));
    assert!(library.groups(inland)?.iter().all(|g| !g.subscribed));
    assert_eq!(
        library
            .groups(Uuid::new_v4())?
            .iter()
            .map(|g| g.subscribed)
            .collect::<Vec<_>>(),
        [true, false]
    );
    library.move_document(salt.document_id, UNGROUPED)?;
    assert!(library.editions()?.iter().all(|e| e.group_id == UNGROUPED));
    library.publish(&extraction(&iron), &token)?;
    let current = library.editions()?;
    assert_eq!(current[0].source, iron);
    assert_eq!(current[0].group_id, UNGROUPED);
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
    let before = library.editions()?;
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
    assert_eq!(entries, before);
    assert!(library.read_markdown(&before[1], None)?.is_some());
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
    assert_eq!(library.original(&salt)?.unwrap(), b"Salt");
    let mut wrong = citation.clone();
    wrong.source.document_id = Uuid::new_v4();
    assert_eq!(library.resolve(&wrong)?, None);
    Ok(())
}
