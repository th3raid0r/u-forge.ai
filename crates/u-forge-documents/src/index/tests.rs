use super::*;

#[path = "../../tests/common/mod.rs"]
mod common;

#[tokio::test]
async fn same_space_republication_supersedes_an_older_rebuild() -> anyhow::Result<()> {
    use crate::{CancelToken, PassageSearch, tests::harbor};
    use docling_pdf::{Completion, Converted};
    use u_forge_core::search::SearchStageStatus;

    let root = tempfile::tempdir()?;
    let mut library = Library::open_in(root.path())?;
    let salt = library.stage("Salt", b"Salt")?;
    let import = crate::project(
        salt.clone(),
        Converted {
            document: harbor(true),
            completion: Completion::Complete,
        },
        &CancelToken::new(),
    )?;
    library.publish(&import, &CancelToken::new())?;
    let writer = Retrieval::from(library);
    let older = Retrieval::from(Library::open_in(root.path())?);
    let token = CancellationToken::new();
    let a = Arc::new(common::Model::default()).queue();
    let paused = Arc::new(common::Model {
        version: 1,
        pause: Some(Default::default()),
        ..Default::default()
    });
    let b = paused.queue();
    let count = import.passages.len();
    assert_eq!(writer.index(&salt, &a, &token).await?, count);
    let republish = async {
        let (started, resume) = paused.pause.as_ref().unwrap();
        started.notified().await;
        // Allow B to release the shared bulk slot but hold its connection
        // before publication while another library handle commits A again.
        let _hold = older.library.lock().await;
        resume.notify_one();
        writer.index(&salt, &a, &token).await
    };
    let (late, newer) = tokio::join!(older.index(&salt, &b, &token), republish);
    assert_eq!(newer?, count);
    drop((writer, older));
    assert!(matches!(late, Err(LibraryError::IndexChanged)), "{late:?}");

    // Unlike draining in the provider, drain here after inference. All rows
    // are valid; only the final bulk publication permit observes this drain.
    let mut library = Library::open_in(root.path())?;
    let snapshot = Inputs::read(&library.0, salt.clone(), &token)?;
    let committed = snapshot.generation.clone().unwrap();
    let vectors = vec![vec![0., 0., 1.]; count];
    let draining = CancellationToken::new();
    draining.drain_bulk();
    draining.check_cancelled()?;
    assert!(matches!(
        snapshot.publish(
            &mut library.0,
            b.embedding_space().unwrap(),
            vectors,
            &draining
        ),
        Err(LibraryError::Inference(
            u_forge_core::queue::InferenceError::Superseded
        ))
    ));
    drop(library);
    let library = Library::open_in(root.path())?;
    assert_eq!(
        Inputs::read(&library.0, salt.clone(), &token)?.generation,
        Some(committed)
    );
    let reopened = Retrieval::from(library);
    let result = reopened
        .search(
            "release water?",
            Some(salt.document_id),
            1,
            PassageSearch::Semantic(Some(&a)),
            &token,
        )
        .await?;
    assert_eq!(
        result.outcomes.standard_semantic.status,
        SearchStageStatus::Applied
    );
    assert_eq!(result.semantic_coverage[0].indexed, count);
    assert_eq!(result.hits[0].passage.text, "73\tOpen the floodgate");
    Ok(())
}
