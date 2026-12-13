use super::*;
use tempfile::tempdir;
use u_forge_core::{
    ChunkType, Edge, EdgeType, KnowledgeGraphStorage, ObjectBuilder, SchemaDefinition, TextChunk,
};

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
