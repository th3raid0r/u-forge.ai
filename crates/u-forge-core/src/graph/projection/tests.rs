use super::*;
use crate::{EmbeddingSpace, ObjectBuilder};
use rusqlite::hooks::Action;
use tempfile::tempdir;

#[test]
fn revision_matches_locked_splitter_and_tokenizer() {
    let lock: toml::Value = toml::from_str(include_str!("../../../../../Cargo.lock")).unwrap();
    for name in ["text-splitter", "tiktoken-rs"] {
        let package = lock["package"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"].as_str() == Some(name))
            .unwrap();
        let version = package["version"].as_str().unwrap();
        assert!(REVISION.contains(&format!("/{name}-{version}/")));
    }
}

#[test]
fn paths_v2_replays_ordinary_harmony_chunks_and_both_vector_indexes() -> Result<()> {
    use sha2::{Digest, Sha256};

    let root = tempdir()?;
    let open = || KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8);
    let storage = open()?;
    let mut node = ObjectBuilder::location("Harbor".into()).build();
    node.properties = serde_json::json!({
        "log": "Watch <|endoftext|> 東京 مرحبا 🌊\n".repeat(100)
    });
    let token = CancellationToken::new();
    storage.upsert_node(node.clone())?;
    storage.project_pending_chunks(&token)?;
    let before = storage.get_chunks_for_node(node.id)?;
    // Golden ordered (content, count) pairs from tiktoken-rs 0.12.0.
    let pieces: Vec<_> = before.iter().map(|c| (&c.content, c.token_count)).collect();
    assert_eq!(pieces.iter().map(|p| p.1).collect::<Vec<_>>(), [894, 523]);
    let digest = Sha256::digest(serde_json::to_vec(&pieces)?);
    assert_eq!(
        format!("{digest:x}"),
        "4a1325c19c2c899d3be5093afd2805b15bc4d93b711cc4f43328692c5bcd6b57"
    );
    let standard = EmbeddingSpace::fixture("standard", 4);
    let hq = EmbeddingSpace::fixture("hq", 8);
    let id = before[0].id;
    storage.upsert_chunk_embedding(&standard, id, &[1.; 4])?;
    storage.upsert_chunk_embedding_hq(&hq, id, &[1.; 8])?;
    storage.upsert_node(node.clone())?;
    const ORIGINAL: &str =
        "paths-v2/text-splitter-0.33.6/tiktoken-rs-0.12.0/o200k-harmony-ordinary/1024/reserve-128";
    storage.conn.lock().execute(
        "UPDATE schema_metadata SET value=?1 WHERE key='search_projection'",
        [ORIGINAL],
    )?;
    drop(storage);

    let storage = open()?;
    assert_eq!(storage.project_pending_chunks(&token)?, 0);
    assert_eq!(
        serde_json::to_value(storage.get_chunks_for_node(node.id)?)?,
        serde_json::to_value(&before)?
    );
    assert_eq!(
        storage.search_chunks_semantic(&standard, &[1.; 4], 1)?[0].0,
        id
    );
    assert_eq!(
        storage.search_chunks_semantic_hq(&hq, &[1.; 8], 1)?[0].0,
        id
    );
    // Compatibility is not permission to bless a stale saved count.
    storage.upsert_node(node.clone())?;
    storage.conn.lock().execute(
        "UPDATE chunks SET token_count=1 WHERE projection_slot=0",
        [],
    )?;
    let error = storage.project_pending_chunks(&token).unwrap_err();
    assert!(error.to_string().contains("Token counts changed"));
    assert_eq!(storage.pending_page("", 1)?, [node.id]);
    let revision: String = storage.conn.lock().query_row(
        "SELECT value FROM schema_metadata WHERE key='search_projection'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(revision, ORIGINAL);
    Ok(())
}

#[test]
fn long_multiline_value_repeats_its_real_path_on_continuations() -> Result<()> {
    let root = tempdir()?;
    let storage = KnowledgeGraphStorage::new(root.path())?;
    let token = CancellationToken::new();
    let mut node = ObjectBuilder::location("Harbor".into()).build();
    let prose = format!(
        "{}\nTailmoon",
        "字\n/properties/fake: moonrise  ".repeat(450)
    );
    node.properties = serde_json::json!({"conditions":[{"when":prose}]});
    storage.upsert_node(node.clone())?;
    assert!(storage.project_pending_chunks(&token)? > 2);
    let tail = storage.search_chunks_fts("Tailmoon", 2)?;
    assert!(tail[0].2.contains("/properties/conditions/0/when"));
    for chunk in storage.get_chunks_for_node(node.id)? {
        assert_eq!(chunk.token_count, crate::text::count_tokens(&chunk.content));
        assert!(chunk.token_count <= super::super::MAX_CHUNK_TOKENS);
    }
    storage.upsert_node(node)?;
    assert_eq!(storage.project_pending_chunks(&token)?, 0);
    assert_eq!(storage.search_chunks_fts("Tailmoon", 2)?, tail);
    Ok(())
}

#[test]
fn already_published_boundaries_survive_new_splitter_preferences() -> Result<()> {
    let root = tempdir()?;
    let storage = KnowledgeGraphStorage::new(root.path())?;
    let node = ObjectBuilder::location("Harbor".into()).build();
    storage.upsert_node(node.clone())?;
    let token = CancellationToken::new();
    storage.project_pending_chunks(&token)?;
    // Simulate a different legal boundary decision without changing source.
    let doc = node.search_document(vec![]).text;
    let (a, b) = doc.split_at(doc.find("Type:").unwrap());
    let id = ChunkId::new_v4();
    {
        let db = storage.conn.lock();
        db.execute(
            "UPDATE chunks SET content=?1,token_count=?2 WHERE projection_slot=0",
            params![a, crate::text::count_tokens(a) as i64],
        )?;
        db.execute("INSERT INTO chunks(id,object_id,chunk_type,content,token_count,created_at,projection_slot)
            SELECT ?1,object_id,chunk_type,?2,?3,created_at,1 FROM chunks WHERE projection_slot=0",params![id.to_string(),b,crate::text::count_tokens(b) as i64])?;
    }
    storage.upsert_node(node.clone())?;
    assert_eq!(storage.project_pending_chunks(&token)?, 0);
    assert_eq!(storage.get_chunks_for_node(node.id)?[1].id, id);
    Ok(())
}

#[test]
fn nested_and_relationship_evidence_replays_only_owned_documents() -> Result<()> {
    let root = tempdir()?;
    let graph = crate::KnowledgeGraph::new(root.path())?;
    let token = CancellationToken::new();
    let mut oath = crate::ObjectMetadata::new("Oath".into(), "Vow".into());
    let mut place = ObjectBuilder::location("Oldtower".into()).build();
    oath.properties = serde_json::json!({"conditions":[{"when":"Oldmoon", "_note":"Privatelore"}],
        "rolls":[false, 314159],"a/b~c":"Visible", "_source_id":"Privatelore"});
    let link = crate::Edge::new(oath.id, place.id, crate::EdgeType::new("guards"))
        .with_metadata("reason".into(), "Moonlight".into())
        .with_metadata("_private".into(), "Privatelore".into());
    graph.storage.upsert_nodes(&[oath.clone(), place.clone()])?;
    graph.storage.upsert_edge(link.clone())?;
    graph.refresh_search(&token)?;
    let hits = graph.search_chunks_fts("Oldmoon", 5)?;
    assert_eq!(hits[0].1, oath.id);
    let document = &hits[0].2;
    assert!(document.contains("/properties/conditions/0/when: Oldmoon"));
    assert!(document.contains("/properties/rolls/0: false\n/properties/rolls/1: 314159"));
    assert!(document.contains("/properties/a~1b~0c: Visible"));
    assert!(document.contains(&format!(
        "/relationships/guards/{}/{}/metadata/reason: Moonlight",
        oath.id, place.id
    )));
    assert!(graph.search_chunks_fts("Privatelore", 5)?.is_empty());
    graph.storage.upsert_edge(link)?;
    assert_eq!(graph.refresh_search(&token)?, 0);
    let note = graph.add_text_chunk(
        oath.id,
        "Oldmoon 314159 Oldtower".into(),
        ChunkType::UserNote,
    )?[0];
    oath.properties["conditions"][0]["when"] = "Newmoon".into();
    oath.properties["rolls"][1] = 271828.into();
    place.name = "Newtower".into();
    graph.storage.upsert_nodes(&[oath.clone(), place])?;
    drop(graph);
    let graph = crate::KnowledgeGraph::new(root.path())?;
    assert_eq!(graph.refresh_search(&token)?, 2);
    for old in ["Oldmoon", "314159", "Oldtower"] {
        let hits = graph.search_chunks_fts(old, 5)?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, note);
    }
    let updated = graph.search_chunks_fts("Newmoon AND 271828 AND Newtower", 5)?;
    assert_eq!(updated[0].1, oath.id);
    assert!(updated[0].2.contains("Vow guards Newtower"));
    Ok(())
}

#[test]
fn vector_sink_rejects_superseded_generated_rows_without_blocking_authored_text() -> Result<()> {
    let root = tempdir()?;
    let storage = KnowledgeGraphStorage::new_with_embedding_dimensions(root.path(), 4, 8)?;
    let node = ObjectBuilder::location("Harbor".into()).build();
    storage.upsert_node(node.clone())?;
    let token = CancellationToken::new();
    storage.project_pending_chunks(&token)?;
    let generated = storage.get_chunks_for_node(node.id)?[0].id;
    let authored = TextChunk::new(node.id, "Note".into(), ChunkType::UserNote);
    storage.upsert_chunk(authored.clone())?;
    let standard = EmbeddingSpace::fixture("standard", 4);
    let hq = EmbeddingSpace::fixture("hq", 8);
    storage.upsert_chunk_embedding(&standard, generated, &[1.; 4])?;
    storage.upsert_node(node)?;
    assert!(
        storage
            .upsert_chunk_embedding_hq(&hq, generated, &[1.; 8])
            .is_err()
    );
    storage.project_pending_chunks(&token)?;
    storage.conn.lock().execute(
        "UPDATE schema_metadata SET value='future' WHERE key='search_projection'",
        [],
    )?;
    assert!(
        storage
            .upsert_chunk_embedding(&standard, generated, &[2.; 4])
            .is_err()
    );
    assert!(
        storage
            .upsert_chunk_embedding_hq(&hq, generated, &[1.; 8])
            .is_err()
    );
    storage.upsert_chunk_embedding(&standard, authored.id, &[1.; 4])?;
    storage.upsert_chunk_embedding_hq(&hq, authored.id, &[1.; 8])?;
    assert_eq!(
        storage.search_chunks_semantic_hq(&hq, &[1.; 8], 5)?[0].0,
        authored.id
    );
    Ok(())
}

#[test]
fn expanded_paths_defer_until_offline_replay() -> Result<()> {
    let root = tempdir()?;
    let graph = crate::KnowledgeGraph::new(root.path())?;
    let mut node = ObjectBuilder::location("Harbor".into()).build();
    node.properties = serde_json::json!({"rolls":vec![0; 7000], "signal":"Tailmoon"});
    assert!(node.properties.to_string().len() < 16384);
    graph.storage.upsert_node(node)?;
    assert!(graph.refresh_search_after_save()?.is_none());
    assert!(graph.search_pending()?);
    assert!(graph.search_chunks_fts("Tailmoon", 2)?.is_empty());
    assert!(graph.refresh_search(&CancellationToken::new())? > 1);
    assert!(!graph.search_pending()?);
    assert_eq!(graph.search_chunks_fts("Tailmoon", 2)?.len(), 1);
    Ok(())
}

#[test]
fn save_budget_is_shared_across_both_endpoint_documents() -> Result<()> {
    let root = tempdir()?;
    let graph = crate::KnowledgeGraph::new(root.path())?;
    let a = ObjectBuilder::location("Harbor".into()).build();
    let b = ObjectBuilder::location("Tower".into()).build();
    let mut link = crate::Edge::new(a.id, b.id, crate::EdgeType::new("guards"));
    for i in 0..80 {
        link.metadata.insert(format!("key{i}"), "Tailmoon".into());
    }
    let size = a
        .search_document(link.evidence(&a.name, &b.name).collect())
        .text
        .len();
    assert!((8193..16384).contains(&size));
    graph.storage.upsert_nodes(&[a, b])?;
    graph.storage.upsert_edge(link)?;
    assert!(graph.refresh_search_after_save()?.is_none());
    assert!(graph.search_pending()?);
    assert!(graph.search_chunks_fts("Tailmoon", 2)?.is_empty());
    graph.refresh_search(&CancellationToken::new())?;
    assert!(!graph.search_pending()?);
    assert_eq!(graph.search_chunks_fts("Tailmoon", 2)?.len(), 2);
    Ok(())
}

#[test]
fn relationship_metadata_defers_until_offline_replay() -> Result<()> {
    let root = tempdir()?;
    let graph = crate::KnowledgeGraph::new(root.path())?;
    let a = ObjectBuilder::location("Harbor".into()).build();
    let b = ObjectBuilder::location("Tower".into()).build();
    let link = crate::Edge::new(a.id, b.id, crate::EdgeType::new("guards"))
        .with_metadata("note".into(), format!("{} Tailmoon", "word ".repeat(4000)));
    graph.storage.upsert_nodes(&[a, b])?;
    assert!(graph.refresh_search_after_save()?.is_some());
    graph.storage.upsert_edge(link)?;
    assert!(graph.refresh_search_after_save()?.is_none());
    assert!(graph.search_pending()?);
    assert!(graph.search_chunks_fts("Tailmoon", 2)?.is_empty());
    assert!(graph.refresh_search(&CancellationToken::new())? > 2);
    assert!(!graph.search_pending()?);
    assert_eq!(graph.search_chunks_fts("Tailmoon", 2)?.len(), 2);
    Ok(())
}

#[test]
fn legacy_projection_upgrade_is_offline_and_unknown_revisions_block_publication() -> Result<()> {
    let root = tempdir()?;
    let graph = crate::KnowledgeGraph::new(root.path())?;
    let token = CancellationToken::new();
    let node = ObjectBuilder::location("Harbor".into()).build();
    graph.storage.upsert_node(node.clone())?;
    graph.refresh_search(&token)?;
    graph.storage.conn.lock().execute_batch(
        "DELETE FROM schema_metadata WHERE key='search_projection';
        UPDATE chunks SET content='Outdated' WHERE projection_slot IS NOT NULL",
    )?;
    drop(graph);
    let graph = crate::KnowledgeGraph::new(root.path())?;
    assert!(graph.search_pending()?);
    assert!(graph.refresh_search_after_save()?.is_none());
    assert_eq!(graph.search_chunks_fts("Outdated", 5)?.len(), 1);
    assert_eq!(graph.refresh_search(&token)?, 1);
    assert!(graph.search_chunks_fts("Outdated", 5)?.is_empty());
    let storage = &graph.storage;
    storage.upsert_node(node.clone())?;
    let standard = EmbeddingSpace::fixture("standard", super::super::EMBEDDING_DIMENSIONS);
    let access = storage.prepare_rechunk(node.id, &standard, None)?;
    storage.conn.lock().execute(
        "UPDATE schema_metadata SET value='future' WHERE key='search_projection'",
        [],
    )?;
    assert!(
        storage
            .replace_rechunked_node(
                &access,
                &[vec![1.; super::super::EMBEDDING_DIMENSIONS]],
                None,
                &token
            )
            .is_err()
    );
    assert!(graph.refresh_search(&token).is_err());
    assert_eq!(graph.get_stats()?.embedded_count, 0);
    assert_eq!(storage.pending_page("", 1)?, [node.id]);
    Ok(())
}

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
