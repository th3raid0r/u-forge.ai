mod common;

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
                text: text.into(),
                regions: vec![],
                headings: vec!["Harbor".into()],
                table: None,
            })
            .collect(),
    }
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
