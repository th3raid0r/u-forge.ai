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
    let queue = |node: &_| storage.upsert_nodes(std::slice::from_ref(node));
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
    let dirty = || other.upsert_nodes(std::slice::from_ref(&node));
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
    storage.upsert_nodes(std::slice::from_ref(&node))?;
    storage.project_pending_chunks(&token)?;
    let mut edited = storage.get_chunks_for_node(node.id)?.pop().unwrap();
    edited.content = "Manuscript".into();
    storage.upsert_chunk(edited.clone())?;
    node.name = "Newtown".into();
    storage.upsert_nodes(&[node])?;
    assert_eq!(storage.project_pending_chunks(&token)?, 1);
    assert_eq!(storage.search_chunks_fts("Manuscript", 5)?[0].0, edited.id);
    assert_eq!(storage.search_chunks_fts("Newtown", 5)?.len(), 1);
    Ok(())
}

#[test]
fn endpoint_rename_supersedes_neighbor_plan_across_connections() -> Result<()> {
    let root = tempdir()?;
    let storage = KnowledgeGraphStorage::new(root.path())?;
    let other = KnowledgeGraphStorage::new(root.path())?;
    let a = ObjectBuilder::location("Harbor".into()).build();
    let mut b = ObjectBuilder::location("Oldtown".into()).build();
    storage.upsert_nodes(&[a.clone(), b.clone()])?;
    storage.upsert_edge(crate::Edge::new(a.id, b.id, crate::EdgeType::new("guards")))?;
    let stale = ProjectionSource::read(&storage.conn.lock(), a.id)?
        .unwrap()
        .plan(ChunkType::Imported)?;
    b.name = "Newtown".into();
    other.upsert_nodes(&[b])?;
    let token = CancellationToken::new();
    assert_eq!(storage.publish_pending(&[stale], &token)?, 0);
    assert!(storage.search_chunks_fts("Oldtown", 5)?.is_empty());
    drop((other, storage));
    let reopened = KnowledgeGraphStorage::new(root.path())?;
    assert_eq!(reopened.project_pending_chunks(&token)?, 2);
    assert_eq!(reopened.search_chunks_fts("Newtown", 5)?.len(), 2);
    assert!(reopened.search_chunks_fts("Oldtown", 5)?.is_empty());
    Ok(())
}

#[test]
fn edge_tickets_follow_commits_cascades_and_renames() -> Result<()> {
    let root = tempdir()?;
    let storage = KnowledgeGraphStorage::new(root.path())?;
    let a = ObjectBuilder::location("Harbor".into()).build();
    let mut b = ObjectBuilder::location("Oldtown".into()).build();
    let c = ObjectBuilder::location("Elsewhere".into()).build();
    let token = CancellationToken::new();
    storage.upsert_nodes(&[a.clone(), b.clone(), c.clone()])?;
    assert_eq!(storage.project_pending_chunks(&token)?, 3);
    let pending = || -> Result<HashSet<String>> {
        Ok(storage
            .conn
            .lock()
            .prepare("SELECT object_id FROM pending_import_index")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let pair = HashSet::from([a.id.to_string(), b.id.to_string()]);
    let link = crate::Edge::new(a.id, b.id, crate::EdgeType::new("guards"));
    let invalid = crate::Edge::new(c.id, ObjectId::new_v4(), crate::EdgeType::new("guards"));
    assert!(storage.upsert_edges(&[link.clone(), invalid]).is_err());
    assert!(pending()?.is_empty());
    storage.upsert_edge(link.clone())?;
    assert_eq!(pending()?, pair);
    assert_eq!(storage.project_pending_chunks(&token)?, 2);
    assert_eq!(storage.search_chunks_fts("guards", 10)?.len(), 2);
    storage.delete_edge(a.id, b.id, "guards")?;
    assert_eq!(pending()?, pair);
    assert_eq!(storage.project_pending_chunks(&token)?, 2);
    assert!(storage.search_chunks_fts("guards", 10)?.is_empty());
    storage.upsert_edge(link)?;
    storage.project_pending_chunks(&token)?;
    let note = TextChunk::new(a.id, "Oldtown remains in prose".into(), ChunkType::UserNote);
    storage.upsert_chunk(note.clone())?;
    b.name = "Newtown".into();
    storage.upsert_node(b.clone())?;
    assert_eq!(pending()?, pair);
    assert_eq!(storage.project_pending_chunks(&token)?, 2);
    assert_eq!(storage.search_chunks_fts("Newtown", 10)?.len(), 2);
    assert_eq!(
        storage.search_chunks_fts("Oldtown", 10)?,
        [(note.id, a.id, note.content)]
    );
    storage.delete_node(b.id)?;
    assert_eq!(pending()?, HashSet::from([a.id.to_string()]));
    assert_eq!(storage.project_pending_chunks(&token)?, 1);
    assert!(storage.search_chunks_fts("Newtown", 10)?.is_empty());
    Ok(())
}

#[test]
fn changing_authored_text_retires_both_vectors_but_not_the_row() -> Result<()> {
    let root = tempdir()?;
    let storage = KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8)?;
    let node = ObjectBuilder::location("Harbor".into()).build();
    let mut chunk = TextChunk::new(node.id, "Oldtown".into(), ChunkType::UserNote);
    storage.upsert_node(node)?;
    storage.upsert_chunk(chunk.clone())?;
    storage.upsert_chunk_embedding(&EmbeddingSpace::fixture("std", 4), chunk.id, &[1.; 4])?;
    storage.upsert_chunk_embedding_hq(&EmbeddingSpace::fixture("hq", 8), chunk.id, &[1.; 8])?;
    storage.upsert_chunk(chunk.clone())?;
    let stats = storage.get_stats()?;
    assert_eq!((stats.embedded_count, stats.embedded_hq_count), (1, 1));
    chunk.content = "Newtown".into();
    storage.upsert_chunk(chunk.clone())?;
    let stats = storage.get_stats()?;
    assert_eq!((stats.embedded_count, stats.embedded_hq_count), (0, 0));
    assert_eq!(storage.search_chunks_fts("Newtown", 1)?[0].0, chunk.id);
    Ok(())
}

#[test]
fn interrupted_bulk_projection_keeps_only_unpublished_pages_pending() -> Result<()> {
    let root = tempdir()?;
    let storage = KnowledgeGraphStorage::new(root.path())?;
    let rows: Vec<_> = (0..PAGE * 3 + 1)
        .map(|i| ObjectBuilder::location(format!("Harbor{i}")).build())
        .collect();
    storage.upsert_nodes(&rows)?;
    storage.conn.lock().execute_batch(&format!(
        "CREATE TEMP TRIGGER interrupt_page BEFORE INSERT ON chunks
         WHEN (SELECT count(*) FROM chunks) = {}
         BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
        PAGE + 1
    ))?;
    let token = CancellationToken::new();
    assert!(
        storage
            .project_pending_chunks(&token)
            .unwrap_err()
            .to_string()
            .contains("interrupted")
    );
    assert_eq!(storage.get_stats()?.chunk_count, PAGE);
    drop(storage);
    let storage = KnowledgeGraphStorage::new(root.path())?;
    assert_eq!(storage.project_pending_chunks(&token)?, rows.len() - PAGE);
    assert_eq!(storage.get_stats()?.chunk_count, rows.len());
    Ok(())
}
