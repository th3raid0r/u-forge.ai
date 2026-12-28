mod legacy;
mod replay;

use super::*;
use tempfile::tempdir;
use u_forge_core::{ChunkType, Edge, EdgeType, ObjectBuilder, SchemaDefinition, TextChunk};

#[test]
fn committed_wal_edit_restores_with_identity_and_offline_fts() -> Result<()> {
    let root = tempdir()?;
    let world = root.path().join("original");
    let checkpoint = root.path().join("checkpoint");
    let restored = root.path().join("new world");
    let storage = KnowledgeGraphStorage::new_with_embedding_dimensions(&world, 16, 32)?;
    let schema = SchemaDefinition::create_default();
    storage.save_schema(&schema)?;
    let a = ObjectBuilder::character("Echo".into())
        .with_json_property("level".into(), json!(4))
        .with_json_property("flags".into(), json!([true, false]))
        .build();
    let b = ObjectBuilder::character("Echo".into()).build();
    storage.upsert_nodes(&[a.clone(), b.clone()])?;
    let edge = Edge::new(a.id, b.id, EdgeType::new("knows"))
        .with_weight(0.625)
        .with_metadata("source".into(), "chapter three".into());
    storage.upsert_edge(edge.clone())?;
    storage.save_layout(&[(a.id, 7.5, -3.25), (b.id, -10.0, 9.0)])?;
    let first = TextChunk::new(a.id, "Silverpine".into(), ChunkType::SessionNote);
    let mut edited = TextChunk::new(b.id, "Oldtown".into(), ChunkType::UserNote);
    storage.upsert_chunk(first.clone())?;
    storage.upsert_chunk(edited.clone())?;
    for file in [
        "chat_history.db",
        "chat_history.db-wal",
        "workspace-ui.json",
        "u-forge.toml",
    ] {
        fs::write(world.join(file), "excluded fixture")?;
    }

    let db = world.join(GRAPH);
    let wal = world.join("knowledge.db-wal");
    let observer = Connection::open(&db)?;
    let original_ticket: Vec<u8> = observer.query_row(
        "SELECT ticket FROM pending_import_index WHERE object_id = ?1",
        [a.id.to_string()],
        |row| row.get(0),
    )?;
    assert_eq!(original_ticket.len(), 16);
    observer.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    assert_eq!(fs::metadata(&wal)?.len(), 0);
    let main_before = fs::read(&db)?;
    edited.content = "Summergate".into();
    storage.upsert_chunk(edited.clone())?;
    let committed = fs::read(&wal)?;
    assert!(!committed.is_empty());
    assert_eq!(fs::read(&db)?, main_before);

    run(Action::Backup, &world, &checkpoint, || Ok(()))?;
    let manifest: Value = serde_json::from_reader(File::open(checkpoint.join(MANIFEST))?)?;
    assert_eq!(manifest["version"], 1);
    assert_eq!(
        manifest["storage"],
        json!({"embedding_dimensions":16,"high_quality_embedding_dimensions":32})
    );
    assert_eq!(manifest["sidecars"]["included"], json!([]));
    assert_eq!(
        manifest["derived_indexes"]["copied"],
        json!(["chunks_fts", "chunks_vec", "chunks_vec_hq"])
    );
    assert!(!manifest.to_string().contains("excluded fixture"));
    assert_eq!(fs::read_dir(&checkpoint)?.count(), 2);

    let widths = run(Action::Restore, &checkpoint, &restored, || Ok(()))?;
    assert_eq!(fs::read_dir(&restored)?.count(), 1);
    let graph = widths.open(&restored)?;
    let ticket: Vec<u8> = Connection::open(restored.join(GRAPH))?.query_row(
        "SELECT ticket FROM pending_import_index WHERE object_id = ?1",
        [a.id.to_string()],
        |row| row.get(0),
    )?;
    assert_eq!(ticket, original_ticket);
    assert_eq!(graph.find_by_name_only("Echo")?.len(), 2);
    for node in [&a, &b] {
        assert_eq!(json!(graph.get_object(node.id)?), json!(node));
    }
    assert_eq!(graph.get_all_edges()?, vec![edge]);
    assert_eq!(graph.load_layout()?, storage.load_layout()?);
    let reopened = KnowledgeGraphStorage::new_with_embedding_dimensions(&restored, 16, 32)?;
    assert_eq!(json!(reopened.get_schema(&schema.name)?), json!(schema));
    for note in [&first, &edited] {
        assert_eq!(json!(graph.get_text_chunks(note.object_id)?), json!([note]));
        assert_eq!(
            graph.search_chunks_fts(&note.content, 5)?,
            vec![(note.id, note.object_id, note.content.clone())]
        );
    }
    assert!(graph.search_chunks_fts("Oldtown", 5)?.is_empty());
    graph.delete_object(a.id)?;
    assert!(storage.get_node(a.id)?.is_some());
    assert_eq!(fs::read(&db)?, main_before);
    assert_eq!(fs::read(&wal)?, committed);
    Ok(())
}

#[test]
fn checkpoint_declares_and_preserves_retired_citation_handles() -> Result<()> {
    let root = tempdir()?;
    let world = root.path().join("world");
    let checkpoint = root.path().join("checkpoint");
    let graph = KnowledgeGraph::new(&world)?;
    let origin = graph.world_id()?;
    let node = ObjectBuilder::location("Echo [North]".into()).build();
    graph.add_object(node.clone())?;
    let retired = graph.citation_handle(origin, node.id)?.unwrap();
    graph.delete_object(node.id)?;
    drop(graph);

    run(Action::Backup, &world, &checkpoint, || Ok(()))?;
    let manifest: Value = serde_json::from_reader(File::open(checkpoint.join(MANIFEST))?)?;
    let mut tables = AUTHORITATIVE.to_vec();
    tables.extend(["mutation_receipts", "citation_handles"]);
    assert_eq!(manifest["graph"]["authoritative"], json!(tables));

    for action in [Action::Restore, Action::RestoreOriginal] {
        let restored = root.path().join(format!("{action:?}"));
        let widths = run(action, &checkpoint, &restored, || Ok(()))?;
        let copy = widths.open(&restored)?;
        let id = copy.add_object(node.clone())?;
        assert_eq!(copy.resolve_citation_handle(origin, &retired)?, None);
        assert_eq!(
            copy.citation_handle(origin, id)?.as_deref(),
            Some("location:echo-north-2")
        );
    }
    Ok(())
}

#[test]
fn checkpoint_preserves_parallel_embedded_endpoints_and_their_schema() -> Result<()> {
    use u_forge_core::{EdgeAnchor, GraphMutation, ObjectMetadata, SchemaIngestion};

    let root = tempdir()?;
    let world = root.path().join("world");
    let checkpoint = root.path().join("checkpoint");
    let restored = root.path().join("restored");
    fs::write(
        root.path().join("actor.schema.json"),
        json!({
            "name":"add_actor",
            "properties":{"goals":{"type":"array","items":{"type":"object","properties":{
                "id":{"type":"string","required":true}
            }}}},
            "anchors":{"goals":{"key":"id"}},
            "anchoredEdges":[{"edgeType":"pursues","targetType":"actor","targetCollection":"goals"}]
        })
        .to_string(),
    )?;
    let schema =
        SchemaIngestion::load_schemas_from_directory(root.path(), "imported_schemas", "1")?;
    let graph = KnowledgeGraph::new(&world)?;
    graph.get_schema_manager().save_schema(&schema)?;
    let mut actor = ObjectMetadata::new("actor".into(), "Siv".into());
    actor.properties["goals"] = json!([{"id":"a"}, {"id":"b"}]);
    let id = graph.add_object(actor)?;
    let edges = ["a", "b"].map(|key| {
        Edge::new(id, id, EdgeType::new("pursues")).with_to_anchor(EdgeAnchor::new("goals", key))
    });
    for edge in &edges {
        graph.apply_mutation(GraphMutation::UpsertEdge(edge.clone()))?;
    }
    drop(graph);
    run(Action::Backup, &world, &checkpoint, || Ok(()))?;
    let widths = run(Action::Restore, &checkpoint, &restored, || Ok(()))?;
    let graph = widths.open(&restored)?;
    for edge in edges {
        let anchor = edge.to_anchor.as_deref().unwrap();
        assert_eq!(graph.get_anchor_relationships(id, anchor)?, [edge]);
    }
    Ok(())
}

#[test]
fn pinned_read_preserves_both_vector_lanes_and_excludes_later_commits() -> Result<()> {
    let root = tempdir()?;
    let world = root.path().join("world");
    let checkpoint = root.path().join("checkpoint");
    let restored = root.path().join("restored");
    let graph = Widths {
        embedding_dimensions: 4,
        high_quality_embedding_dimensions: 8,
    }
    .open(&world)?;
    let id = ObjectBuilder::location("Grove".into()).add_to_graph(&graph)?;
    let note = graph.add_text_chunk(id, "Fir".into(), ChunkType::UserNote)?[0];
    let fixture = |dimensions| u_forge_core::EmbeddingSpace {
        model: "checkpoint fixture".into(),
        checkpoint_revision: "fixture:v1".into(),
        preprocessing: "none".into(),
        output_transform: "constant".into(),
        implementation: "fixture:f32".into(),
        dimensions,
    };
    let (standard, hq) = (fixture(4), fixture(8));
    graph.upsert_chunk_embedding(&standard, note, &[1.0; 4])?;
    graph.upsert_chunk_embedding_hq(&hq, note, &[1.0; 8])?;
    let mut written = false;
    run(Action::Backup, &world, &checkpoint, || {
        if !written {
            graph.add_text_chunk(id, "Later".into(), ChunkType::UserNote)?;
            written = true;
        }
        Ok(())
    })?;
    assert!(written);
    assert_eq!(graph.search_chunks_fts("Later", 1)?.len(), 1);
    let saved = run(Action::Restore, &checkpoint, &restored, || Ok(()))?.open(&restored)?;
    assert!(saved.search_chunks_fts("Later", 1)?.is_empty());
    assert_eq!(
        saved.search_chunks_semantic(&standard, &[1.0; 4], 1)?[0].0,
        note
    );
    assert_eq!(
        saved.search_chunks_semantic_hq(&hq, &[1.0; 8], 1)?[0].0,
        note
    );
    Ok(())
}

#[test]
fn interrupt_between_real_sqlite_steps_never_publishes_partial_output() -> Result<()> {
    let root = tempdir()?;
    let world = root.path().join("original");
    let checkpoint = root.path().join("checkpoint");
    let graph = KnowledgeGraph::new(&world)?;
    // Exceed a step even before counting any index pages.
    let id = ObjectBuilder::location("Ridge".into())
        .with_description("x".repeat(512 * 1024))
        .add_to_graph(&graph)?;
    let original = fs::read(world.join(GRAPH))?;
    let wal = fs::read(world.join("knowledge.db-wal"))?;
    let interrupt = || bail!("interrupted between steps");
    let partial = root.path().join("partial");
    let err = run(Action::Backup, &world, &partial, interrupt).unwrap_err();
    assert_eq!(err.to_string(), "interrupted between steps");
    assert!(!partial.join(MANIFEST).exists());
    assert!(run(Action::Restore, &partial, &checkpoint, || Ok(())).is_err());
    assert_eq!(fs::read(world.join(GRAPH))?, original);
    assert_eq!(fs::read(world.join("knowledge.db-wal"))?, wal);

    run(Action::Backup, &world, &checkpoint, || Ok(()))?;
    let sealed = fs::read(checkpoint.join(IMAGE))?;
    let marker = fs::read(checkpoint.join(MANIFEST))?;
    let failed_restore = root.path().join("failed restore");
    let err = run(Action::Restore, &checkpoint, &failed_restore, interrupt).unwrap_err();
    assert_eq!(err.to_string(), "interrupted between steps");
    assert!(!failed_restore.join(GRAPH).exists());
    assert_eq!(fs::read(checkpoint.join(IMAGE))?, sealed);
    assert_eq!(fs::read(checkpoint.join(MANIFEST))?, marker);
    assert_eq!(fs::read(world.join(GRAPH))?, original);
    assert_eq!(fs::read(world.join("knowledge.db-wal"))?, wal);
    let fresh = root.path().join("retry");
    let widths = run(Action::Restore, &checkpoint, &fresh, || Ok(()))?;
    assert!(widths.open(&fresh)?.get_object(id)?.is_some());
    Ok(())
}

#[test]
fn refuses_existing_or_nested_output_and_never_creates_a_missing_source_graph() -> Result<()> {
    let root = tempdir()?;
    let world = root.path().join("original");
    let checkpoint = root.path().join("checkpoint");
    let empty = root.path().join("empty");
    fs::create_dir(&empty)?;
    assert!(run(Action::Backup, &empty, &root.path().join("bad"), || Ok(())).is_err());
    assert!(!empty.join(GRAPH).exists());
    let graph = KnowledgeGraph::new(&world)?;
    let id = ObjectBuilder::character("Still here".into()).add_to_graph(&graph)?;
    run(Action::Backup, &world, &checkpoint, || Ok(()))?;
    for (action, source) in [(Action::Backup, &world), (Action::Restore, &checkpoint)] {
        for target in [&empty, &world, &checkpoint, &source.join("nested")] {
            assert!(run(action, source, target, || Ok(())).is_err());
        }
        assert!(!source.join("nested").exists());
    }
    assert_eq!(fs::read_dir(&empty)?.count(), 0);
    assert!(graph.get_object(id)?.is_some());
    Ok(())
}

#[test]
fn missing_width_is_not_repaired_or_guessed() -> Result<()> {
    let root = tempdir()?;
    let world = root.path().join("original");
    let checkpoint = root.path().join("checkpoint");
    let _graph = KnowledgeGraph::new(&world)?;
    let db = Connection::open(world.join(GRAPH))?;
    let deleted = db.execute(
        "DELETE FROM schema_metadata WHERE key='chunks_vec_hq_dims'",
        [],
    )?;
    assert_eq!(deleted, 1);
    let failure = run(Action::Backup, &world, &checkpoint, || Ok(())).unwrap_err();
    assert!(failure.to_string().contains("chunks_vec_hq_dims"));
    assert!(!checkpoint.join(MANIFEST).exists());
    assert!(
        !db.prepare("SELECT 1 FROM schema_metadata WHERE key='chunks_vec_hq_dims'")?
            .exists([])?
    );
    Ok(())
}

#[test]
fn rejects_truncated_or_changed_manifest_and_modified_image() -> Result<()> {
    let root = tempdir()?;
    let world = root.path().join("original");
    let checkpoint = root.path().join("checkpoint");
    let _graph = KnowledgeGraph::new(&world)?;
    run(Action::Backup, &world, &checkpoint, || Ok(()))?;
    let marker = checkpoint.join(MANIFEST);
    let bytes = fs::read(&marker)?;
    let reject = |name: &str| {
        let target = root.path().join(name);
        assert!(run(Action::Restore, &checkpoint, &target, || Ok(())).is_err());
        assert!(!target.join(GRAPH).exists());
    };
    fs::remove_file(&marker)?;
    reject("missing");
    fs::write(&marker, &bytes[..bytes.len() / 2])?;
    reject("truncated");
    for (name, field, replacement) in [
        ("version", "/version", json!(2)),
        ("file", "/graph/file", json!("../knowledge.db")),
        ("width", "/storage/embedding_dimensions", json!(99)),
        (
            "hq",
            "/storage/high_quality_embedding_dimensions",
            json!(99),
        ),
        ("sidecar", "/sidecars/included", json!(["chat_history.db"])),
    ] {
        let mut value: Value = serde_json::from_slice(&bytes)?;
        *value.pointer_mut(field).unwrap() = replacement;
        fs::write(&marker, serde_json::to_vec(&value)?)?;
        reject(name);
    }
    fs::write(&marker, bytes)?;
    let unexpected = checkpoint.join("snapshot.sqlite-wal");
    fs::write(&unexpected, "not part of the sealed image")?;
    reject("unexpected sidecar");
    fs::remove_file(unexpected)?;
    // Still valid SQLite with identical widths; only the digest distinguishes it.
    Connection::open(checkpoint.join(IMAGE))?.execute_batch("PRAGMA user_version=42")?;
    reject("modified image");
    Ok(())
}
