use super::*;
use crate::{EmbeddingSpace, ObjectBuilder};
use rusqlite::hooks::Action;
use tempfile::tempdir;

#[test]
fn cancelled_replacement_keeps_ticket_and_both_indexes_until_offline_retry() -> Result<()> {
    let root = tempdir()?;
    let open = || KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8);
    let storage = open()?;
    let mut node = ObjectBuilder::location("Oldtown".into()).build();
    let queue = |node: &_| storage.write_import_nodes(std::slice::from_ref(node), true);
    queue(&node)?;
    let token = CancellationToken::new();
    assert_eq!(storage.project_pending_chunks(&token)?, 1);
    let old = storage.get_chunks_for_node(node.id)?[0].id;
    let standard = EmbeddingSpace::fixture("standard", 4);
    let hq = EmbeddingSpace::fixture("hq", 8);
    storage.upsert_chunk_embedding(&standard, old, &[1.0; 4])?;
    storage.upsert_chunk_embedding_hq(&hq, old, &[1.0; 8])?;
    for (kind, text) in [
        (ChunkType::Description, "Independent\n  description"),
        (ChunkType::UserNote, "Handwritten"),
        (ChunkType::Imported, "Manuscript"),
    ] {
        storage.upsert_chunk(TextChunk::new(node.id, text.into(), kind))?;
    }
    let before = storage.get_chunks_for_node(node.id)?;
    node.name = "Newtown".into();
    queue(&node)?;
    let ticket = ProjectionSource::read(&storage.conn.lock(), node.id)?
        .unwrap()
        .ticket
        .unwrap();
    // Interrupt after retiring the old document and inserting its replacement,
    // but before the acknowledgement. Even the trigger side effects roll back.
    let interrupt = token.clone();
    storage
        .conn
        .lock()
        .update_hook(Some(move |action, _: &str, table: &str, _| {
            if action == Action::SQLITE_INSERT && table == "chunks" {
                interrupt.cancel();
            }
        }))?;
    assert!(storage.project_pending_chunks(&token).is_err());
    assert!(token.is_cancelled());
    drop(storage);
    let storage = open()?;
    assert_eq!(
        ProjectionSource::read(&storage.conn.lock(), node.id)?
            .unwrap()
            .ticket,
        Some(ticket)
    );
    assert_eq!(
        serde_json::to_value(storage.get_chunks_for_node(node.id)?)?,
        serde_json::to_value(&before)?
    );
    assert_eq!(storage.search_chunks_fts("Oldtown", 5)?[0].0, old);
    assert!(storage.search_chunks_fts("Newtown", 5)?.is_empty());
    assert_eq!(
        storage.search_chunks_semantic(&standard, &[1.0; 4], 5)?[0].0,
        old
    );
    assert_eq!(
        storage.search_chunks_semantic_hq(&hq, &[1.0; 8], 5)?[0].0,
        old
    );

    let token = CancellationToken::new();
    assert_eq!(storage.project_pending_chunks(&token)?, 1);
    assert_eq!(storage.project_pending_chunks(&token)?, 0);
    assert!(storage.search_chunks_fts("Oldtown", 5)?.is_empty());
    assert_eq!(storage.search_chunks_fts("Newtown", 5)?.len(), 1);
    let stats = storage.get_stats()?;
    assert_eq!((stats.embedded_count, stats.embedded_hq_count), (0, 0));
    let after = storage.get_chunks_for_node(node.id)?;
    assert_eq!(
        serde_json::to_value(&after[..3])?,
        serde_json::to_value(&before[1..])?
    );
    Ok(())
}

#[test]
fn stale_ticket_cannot_publish_or_acknowledge_even_an_identical_source() -> Result<()> {
    let root = tempdir()?;
    let storage = KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8)?;
    let other = KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8)?;
    let node = ObjectBuilder::location("Harbor".into()).build();
    let dirty = || other.write_import_nodes(std::slice::from_ref(&node), true);
    dirty()?;
    let stale = ProjectionSource::read(&storage.conn.lock(), node.id)?
        .unwrap()
        .plan(ChunkType::Imported)?;
    dirty()?;
    let token = CancellationToken::new();
    assert_eq!(storage.publish_pending(&[stale], &token)?, 0);
    assert!(storage.search_chunks_fts("Harbor", 5)?.is_empty());
    assert_eq!(storage.project_pending_chunks(&token)?, 1);
    let old = storage.search_chunks_fts("Harbor", 5)?;
    let standard = EmbeddingSpace::fixture("standard", 4);
    let hq = EmbeddingSpace::fixture("hq", 8);
    storage.upsert_chunk_embedding(&standard, old[0].0, &[1.0; 4])?;
    storage.upsert_chunk_embedding_hq(&hq, old[0].0, &[1.0; 8])?;
    // A real new ticket for already-current text must acknowledge without churn.
    dirty()?;
    assert_eq!(storage.project_pending_chunks(&token)?, 0);
    assert!(
        ProjectionSource::read(&storage.conn.lock(), node.id)?
            .unwrap()
            .ticket
            .is_none()
    );
    assert_eq!(storage.search_chunks_fts("Harbor", 5)?, old);
    assert_eq!(
        storage.search_chunks_semantic(&standard, &[1.0; 4], 5)?[0].0,
        old[0].0
    );
    assert_eq!(
        storage.search_chunks_semantic_hq(&hq, &[1.0; 8], 5)?[0].0,
        old[0].0
    );
    Ok(())
}

#[test]
fn public_edit_relinquishes_generated_ownership_even_without_a_kind_change() -> Result<()> {
    let root = tempdir()?;
    let storage = KnowledgeGraphStorage::new(root.path())?;
    let mut node = ObjectBuilder::location("Oldtown".into()).build();
    let token = CancellationToken::new();
    storage.write_import_nodes(std::slice::from_ref(&node), true)?;
    storage.project_pending_chunks(&token)?;
    let mut edited = storage.get_chunks_for_node(node.id)?.pop().unwrap();
    edited.content = "Manuscript".into();
    storage.upsert_chunk(edited.clone())?;
    node.name = "Newtown".into();
    storage.write_import_nodes(&[node], true)?;
    assert_eq!(storage.project_pending_chunks(&token)?, 1);
    assert_eq!(storage.search_chunks_fts("Manuscript", 5)?[0].0, edited.id);
    assert_eq!(storage.search_chunks_fts("Newtown", 5)?.len(), 1);
    Ok(())
}
