mod common;
#[path = "retrieval/hybrid.rs"]
mod hybrid;

use u_forge_core::search::{SearchStageStatus as Status, WindowEnd};
use u_forge_documents::{
    PassageMode,
    PassageSearch::{Semantic, SemanticDuringGeneration, Words},
};

use common::Model;
use std::sync::Arc;
use u_forge_core::queue::{CancellationToken, InferenceError};
use u_forge_documents::{
    CancelToken, Import, Issue, Library, LibraryError, Passage, Retrieval, Source,
};

fn partial(source: &Source, text: &str) -> Import {
    Import {
        conversion: None,
        format: u_forge_documents::Format::PDF,
        source: source.clone(),
        pages_done: 1,
        pages_selected: 2,
        issues: vec![Issue::TimedOut],
        passages: ["Welcome", text]
            .into_iter()
            .enumerate()
            .map(|(i, text)| Passage {
                source: source.clone(),
                item_ref: format!("#/texts/{i}"),
                location: None,
                text: text.into(),
                regions: vec![],
                headings: vec!["Harbor".into()],
                table: None,
            })
            .collect(),
    }
}

#[tokio::test]
async fn subscriptions_filter_each_lane_before_limiting_and_follow_moves() -> anyhow::Result<()> {
    use u_forge_documents::{PassageSearch::UserSemantic, UNGROUPED};
    use uuid::Uuid;

    let root = tempfile::tempdir()?;
    let mut library = Library::open_in(root.path())?;
    let ledger = library.stage("Ledger", b"Smugglers")?;
    let rules = library.stage("Travel", b"Travel")?;
    library.publish(&partial(&ledger, "Open the floodgate"), &CancelToken::new())?;
    library.publish(
        &partial(&rules, "One watch to cross the harbor."),
        &CancelToken::new(),
    )?;
    let coast = library.create_group("Salt Coast")?;
    library.move_document(ledger.document_id, coast)?;
    let (harbor, inland) = (Uuid::new_v4(), Uuid::new_v4());
    library.set_subscription(harbor, coast, true)?;
    let read = |world| Library::open_in(root.path()).map(|db| Retrieval::for_world(db, world));
    let both = read(harbor)?;
    let shared = read(inland)?;
    let token = CancellationToken::new();
    let model = Arc::new(Model::default());
    let queue = model.queue();
    for source in [&ledger, &rules] {
        both.index(source, &queue, &token).await?;
    }
    assert_eq!(both.editions(&token).await?.len(), 2);
    assert_eq!(shared.editions(&token).await?[0].source, rules);
    for route in [
        Words,
        Semantic(None),
        SemanticDuringGeneration,
        UserSemantic(Some(&queue)),
    ] {
        let hit = shared.search("Harbor", None, 1, route, &token).await?;
        assert_eq!(hit.hits[0].passage.source, rules);
        assert_eq!(hit.editions.len(), 1);
    }
    let nearest = shared
        .search("release water?", None, 1, Semantic(Some(&queue)), &token)
        .await?;
    assert_eq!(nearest.hits[0].passage.source, rules);
    assert_eq!(nearest.semantic_coverage.len(), 1);
    let id = Some(ledger.document_id);
    assert_eq!(
        both.search("floodgate", id, 1, Words, &token)
            .await?
            .hits
            .len(),
        1
    );
    library.set_subscription(inland, UNGROUPED, false)?;
    let before = model.inputs.lock().unwrap().len();
    for route in [Words, Semantic(None), Semantic(Some(&queue))] {
        let empty = shared.search("Harbor", None, 5, route, &token).await?;
        assert!(empty.hits.is_empty() && empty.editions.is_empty());
    }
    for route in [Words, Semantic(None), Semantic(Some(&queue))] {
        assert!(matches!(
            shared.search("floodgate", id, 5, route, &token).await,
            Err(LibraryError::UnknownDocument(_))
        ));
    }
    assert_eq!(model.inputs.lock().unwrap().len(), before);
    assert_eq!(both.editions(&token).await?.len(), 2);
    library.set_subscription(inland, UNGROUPED, true)?;
    library.move_document(ledger.document_id, UNGROUPED)?;
    let found = shared
        .search("release water?", id, 1, Semantic(Some(&queue)), &token)
        .await?;
    assert_eq!(found.hits[0].passage.source, ledger);
    assert_eq!(found.semantic_coverage[0].indexed, 2);
    Ok(())
}

#[tokio::test]
async fn stage_outcomes_distinguish_discovery_empty_failure_and_fallback() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut library = Library::open_in(root.path())?;
    let salt = library.stage("Salt", b"Salt")?;
    library.publish(&partial(&salt, "Open the floodgate"), &CancelToken::new())?;
    let iron = library.stage("Iron", b"Iron")?;
    library.publish(&partial(&iron, "Seal the vault"), &CancelToken::new())?;
    let reader = Retrieval::from(library);
    let token = CancellationToken::new();
    let model = Arc::new(Model::default());
    let queue = model.queue();
    let semantic = || Semantic(Some(&queue));
    let absent = reader
        .search("floodgate", None, 1, semantic(), &token)
        .await?;
    assert_eq!(
        absent.outcomes.standard_semantic.status,
        Status::Unavailable
    );
    assert_eq!(absent.hits[0].passage.source, salt);
    assert!(model.inputs.lock().unwrap().is_empty());

    reader.index(&salt, &queue, &token).await?;
    let other = Arc::new(Model {
        version: 1,
        ..Default::default()
    });
    reader.index(&iron, &other.queue(), &token).await?;
    drop(reader);
    let reader = Retrieval::from(Library::open_in(root.path())?);
    let query = "release water?";
    let exact = reader.search(query, None, 2, Words, &token).await?;
    assert_eq!(exact.outcomes.fts.status, Status::Applied);
    assert_eq!(exact.fts.unwrap().end, WindowEnd::Exhausted);
    assert!(exact.hits.is_empty());
    let found = reader.search(query, None, 1, semantic(), &token).await?;
    assert_eq!(found.outcomes.standard_semantic.status, Status::Applied);
    assert_eq!(found.outcomes.fts.status, Status::IntentionallySkipped);
    assert_eq!(found.standard_semantic.unwrap().end, WindowEnd::Truncated);
    assert_eq!(found.hits[0].passage.source, salt);
    assert_eq!(found.hits[0].semantic_distance, Some(0.));
    assert_eq!(found.hits[0].rrf_score, Some(1. / 60.));
    assert_eq!(found.hits[0].query_id, found.query_id);
    assert_eq!(found.hits[0].rank, 1);
    assert_eq!(found.semantic_coverage.len(), 2);
    for c in &found.semantic_coverage {
        assert_eq!(c.indexed, if c.source == salt { 2 } else { 0 });
    }
    assert_eq!(model.inputs.lock().unwrap().last().unwrap(), query);
    assert_eq!(serde_json::to_value(&found)?["scope"], "documents");

    let before = model.inputs.lock().unwrap().len();
    for route in [semantic(), Semantic(None), SemanticDuringGeneration] {
        let reserved = matches!(route, SemanticDuringGeneration);
        let fallback = reader
            .search("vault", Some(iron.document_id), 1, route, &token)
            .await?;
        assert_eq!(fallback.requested, PassageMode::Semantic);
        assert_eq!(fallback.generation_slot_fallback, reserved);
        assert_eq!(
            fallback.outcomes.standard_semantic.status,
            if reserved {
                Status::IntentionallySkipped
            } else {
                Status::Unavailable
            }
        );
        assert_eq!(fallback.outcomes.fts.status, Status::Applied);
        assert_eq!(fallback.hits[0].passage.source, iron);
        assert!(fallback.hits[0].fts_score.is_some());
        assert!(fallback.hits[0].semantic_distance.is_none());
    }
    let held = reader
        .search("floodgate", None, 1, SemanticDuringGeneration, &token)
        .await?;
    assert!(held.generation_slot_fallback);
    assert_eq!(held.hits[0].passage, found.hits[0].passage);
    assert_eq!(model.inputs.lock().unwrap().len(), before);

    let failed = reader.search("fail", None, 5, semantic(), &token).await?;
    assert_eq!(failed.outcomes.standard_semantic.status, Status::Failed);
    assert!(matches!(
        failed.embedding_error,
        Some(InferenceError::ProviderFailed { .. })
    ));
    assert!(
        serde_json::to_value(&failed)?
            .get("embedding_error")
            .is_none()
    );
    assert_eq!(failed.outcomes.fts.status, Status::Applied);
    assert!(failed.hits.is_empty() && failed.standard_semantic.is_none());
    let db = rusqlite::Connection::open(root.path().join("documents/library.db"))?;
    db.execute("UPDATE passage_vectors SET embedding = zeroblob(8)", [])?;
    let bad_width = reader
        .search("floodgate", None, 1, semantic(), &token)
        .await?;
    assert_eq!(bad_width.outcomes.standard_semantic.status, Status::Failed);
    assert_eq!(bad_width.hits[0].passage, found.hits[0].passage);
    assert_eq!(bad_width.outcomes.fts.status, Status::Applied);
    assert!(bad_width.standard_semantic.is_none());
    assert!(
        bad_width.semantic_coverage.is_empty(),
        "{:?}",
        bad_width.semantic_coverage
    );
    db.execute_batch("DROP TABLE words")?;
    let failed = reader.search("vault", None, 5, Words, &token).await?;
    assert_eq!(failed.outcomes.fts.status, Status::Failed);
    assert!(failed.fts.is_none() && failed.hits.is_empty());
    Ok(())
}

#[tokio::test]
async fn changes_during_embedding_apply_to_final_semantic_and_fallback_reads() -> anyhow::Result<()>
{
    let root = tempfile::tempdir()?;
    let mut library = Library::open_in(root.path())?;
    let salt = library.stage("Salt", b"Salt")?;
    library.publish(&partial(&salt, "Open the floodgate"), &CancelToken::new())?;
    let world = uuid::Uuid::new_v4();
    let reader = Retrieval::for_world(Library::open_in(root.path())?, world);
    let token = CancellationToken::new();
    reader
        .index(&salt, &Arc::new(Model::default()).queue(), &token)
        .await?;
    let model = Arc::new(Model {
        pause: Some(Default::default()),
        ..Default::default()
    });
    let queue = model.queue();
    let change = async {
        let (started, resume) = model.pause.as_ref().unwrap();
        started.notified().await;
        library
            .set_subscription(world, u_forge_documents::UNGROUPED, false)
            .unwrap();
        resume.notify_one();
    };
    let (result, ()) = tokio::join!(
        reader.search("floodgate", None, 5, Semantic(Some(&queue)), &token),
        change
    );
    let result = result?;
    assert_eq!(result.outcomes.fts.status, Status::Applied);
    assert!(result.hits.is_empty() && result.editions.is_empty());
    Ok(())
}

#[tokio::test]
async fn query_rechecks_retirement_and_observes_parent_cancellation() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut library = Library::open_in(root.path())?;
    let salt = library.stage("Salt", b"Salt")?;
    let import = partial(&salt, "Open the floodgate");
    library.publish(&import, &CancelToken::new())?;
    let reader = Retrieval::from(Library::open_in(root.path())?);
    reader
        .index(
            &salt,
            &Arc::new(Model::default()).queue(),
            &CancellationToken::new(),
        )
        .await?;
    for cancel in [true, false] {
        let model = Arc::new(Model {
            pause: Some(Default::default()),
            ..Default::default()
        });
        let queue = model.queue();
        let token = CancellationToken::new();
        let action = async {
            let (started, resume) = model.pause.as_ref().unwrap();
            started.notified().await;
            if cancel {
                token.cancel();
            } else {
                let iron = library
                    .stage_replacement(salt.document_id, "Iron", b"Iron")
                    .unwrap();
                let mut next = partial(&iron, "Seal the vault");
                next.pages_done = 2;
                next.issues.clear();
                library.publish(&next, &CancelToken::new()).unwrap();
            }
            resume.notify_one();
        };
        let (result, ()) = tokio::join!(
            reader.search("floodgate", None, 5, Semantic(Some(&queue)), &token),
            action
        );
        if cancel {
            assert!(matches!(
                result,
                Err(LibraryError::Inference(InferenceError::Cancelled))
            ));
        } else {
            let result = result?;
            assert_eq!(
                result.outcomes.standard_semantic.status,
                Status::Unavailable
            );
            assert_eq!(result.outcomes.fts.status, Status::Applied);
            assert!(result.hits.is_empty());
            assert_eq!(result.editions[0].title, "Iron");
            assert_eq!(
                library.resolve(&import.passages[1])?.as_ref(),
                Some(&import.passages[1])
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn index_commit_rechecks_the_current_edition_text_and_cancellation() -> anyhow::Result<()> {
    for event in ["retry", "replacement", "cancel", "drain"] {
        let root = tempfile::tempdir()?;
        let mut writer = Library::open_in(root.path())?;
        let source = writer.stage("Salt", b"Salt")?;
        let import = partial(&source, "Open the floodgate");
        writer.publish(&import, &CancelToken::new())?;
        let reader = Retrieval::from(Library::open_in(root.path())?);
        let token = CancellationToken::new();
        let model = Arc::new(Model {
            pause: Some(Default::default()),
            ..Default::default()
        });
        let queue = model.queue();
        let change = async {
            let (started, resume) = model.pause.as_ref().unwrap();
            started.notified().await;
            assert_eq!(writer.words("floodgate", None, 1, &token)?.hits.len(), 1);
            match event {
                "retry" => {
                    writer.publish(&partial(&source, "Seal the vault"), &CancelToken::new())?;
                }
                "replacement" => {
                    let new = writer.stage_replacement(source.document_id, "Iron", b"Iron")?;
                    let mut import = partial(&new, "Seal the vault");
                    import.issues.clear();
                    import.pages_done = 2;
                    writer.publish(&import, &CancelToken::new())?;
                }
                "cancel" => token.cancel(),
                _ => token.drain_bulk(),
            }
            resume.notify_one();
            Ok::<_, LibraryError>(())
        };
        let (result, changed) = tokio::join!(reader.index(&source, &queue, &token), change);
        changed?;
        match event {
            "retry" => assert!(matches!(result, Err(LibraryError::IndexChanged))),
            "replacement" => assert!(matches!(result, Err(LibraryError::SourceMismatch))),
            "cancel" => assert!(matches!(
                result,
                Err(LibraryError::Inference(InferenceError::Cancelled))
            )),
            _ => assert!(matches!(
                result,
                Err(LibraryError::Inference(InferenceError::Superseded))
            )),
        }
        let db = rusqlite::Connection::open(root.path().join("documents/library.db"))?;
        assert!(!db.prepare("SELECT 1 FROM passage_vectors")?.exists([])?);
        assert!(!db.prepare("SELECT 1 FROM semantic_editions")?.exists([])?);
    }
    Ok(())
}

#[tokio::test]
async fn upgrade_enriches_only_missing_hq_and_keeps_standard_after_interruption()
-> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut library = Library::open_in(root.path())?;
    let book = library.stage("Harbor watch", b"Storm orders")?;
    let import = partial(&book, "Open the floodgate only when the watch rings twice.");
    library.publish(&import, &CancelToken::new())?;
    let standard = Arc::new(Model::default());
    let queue = standard.queue();
    let token = CancellationToken::new();
    Retrieval::from(library)
        .index(&book, &queue, &token)
        .await?;
    let db = rusqlite::Connection::open(root.path().join("documents/library.db"))?;
    db.execute_batch(
        "ALTER TABLE semantic_editions DROP COLUMN hq_space;
        ALTER TABLE semantic_editions DROP COLUMN hq_generation;
        ALTER TABLE passage_vectors DROP COLUMN hq_embedding;
        UPDATE semantic_editions SET generation=NULL;
        PRAGMA user_version = 9;",
    )?;
    let reader = Retrieval::from(Library::open_in(root.path())?);
    let slow = Arc::new(Model {
        version: 1,
        pause: Some(Default::default()),
        ..Default::default()
    });
    let stop = CancellationToken::new();
    let slow_queue = slow.queue();
    let interrupt = async {
        let (started, resume) = slow.pause.as_ref().unwrap();
        started.notified().await;
        stop.cancel();
        resume.notify_one();
    };
    let (result, ()) = tokio::join!(
        reader.index_for_meaning(&book, &queue, Some(&slow_queue), &stop),
        interrupt
    );
    assert!(matches!(
        result,
        Err(LibraryError::Inference(InferenceError::Cancelled))
    ));
    let result = reader
        .search("release water?", None, 1, Semantic(Some(&queue)), &token)
        .await?;
    assert_eq!(result.hits[0].passage, import.passages[1]);
    let calls = standard.inputs.lock().unwrap().len();
    let hq = Arc::new(Model {
        version: 1,
        ..Default::default()
    });
    let high = hq.queue();
    for expected in [2, 2, 3] {
        if expected == 3 {
            db.execute("UPDATE passage_vectors SET hq_embedding=NULL WHERE passage_id=(SELECT max(passage_id) FROM passage_vectors)", [])?;
        }
        let coverage = reader
            .index_for_meaning(&book, &queue, Some(&high), &token)
            .await?;
        assert_eq!((coverage.standard, coverage.hq), (2, Some(2)));
        assert_eq!(hq.inputs.lock().unwrap().len(), expected);
        assert_eq!(standard.inputs.lock().unwrap().len(), calls);
    }
    assert!(
        db.prepare(
            "SELECT 1 FROM semantic_editions WHERE generation IS NULL AND hq_generation IS NOT NULL"
        )?
        .exists([])?
    );
    reader.index(&book, &queue, &token).await?;
    assert!(
        !db.prepare("SELECT 1 FROM passage_vectors WHERE hq_embedding IS NOT NULL")?
            .exists([])?
    );
    Ok(())
}

#[tokio::test]
async fn failed_reindex_preserves_the_committed_space_and_vectors() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut library = Library::open_in(root.path())?;
    let source = library.stage("Salt", b"Salt")?;
    library.publish(&partial(&source, "Open the floodgate"), &CancelToken::new())?;
    let reader = Retrieval::from(library);
    let token = CancellationToken::new();
    let model = Arc::new(Model::default());
    let queue = model.queue();
    assert_eq!(reader.index(&source, &queue, &token).await?, 2);
    assert_eq!(
        *model.inputs.lock().unwrap(),
        ["Harbor\nWelcome", "Harbor\nOpen the floodgate"]
    );
    let broken = Arc::new(Model {
        version: 2,
        ..Default::default()
    });
    assert!(matches!(
        reader.index(&source, &broken.queue(), &token).await,
        Err(LibraryError::InvalidEmbedding)
    ));
    drop(reader);
    let db = rusqlite::Connection::open(root.path().join("documents/library.db"))?;
    let space: String =
        db.query_row("SELECT space FROM semantic_editions", [], |row| row.get(0))?;
    assert_eq!(
        space,
        serde_json::to_string(queue.embedding_space().unwrap())?
    );
    let mut stmt = db.prepare("SELECT embedding FROM passage_vectors ORDER BY passage_id")?;
    let bytes = stmt
        .query_map([], |r| r.get::<_, Vec<u8>>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(
        bytes,
        [
            u_forge_core::graph::vector_bytes(&[0., 0., 1.]),
            u_forge_core::graph::vector_bytes(&[1., 0., 0.])
        ]
    );
    Ok(())
}
