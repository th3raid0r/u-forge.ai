mod common;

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
