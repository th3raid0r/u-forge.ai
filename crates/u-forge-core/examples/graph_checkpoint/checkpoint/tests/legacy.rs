//! Exercise a real format-1 checkpoint made *before* the graph acquired a user_version.

use super::*;
use rusqlite::params;
use u_forge_core::{ChunkId, EmbeddingSpace, ObjectId, setup_and_index};

fn space(dimensions: usize) -> EmbeddingSpace {
    EmbeddingSpace {
        model: "migration fixture".into(),
        checkpoint_revision: "fixture:v1".into(),
        preprocessing: "none".into(),
        output_transform: "one-hot".into(),
        implementation: "fixture:f32".into(),
        dimensions,
    }
}

#[tokio::test]
async fn restore_migrates_only_the_copy_and_replays_the_existing_ticket() -> Result<()> {
    let root = tempdir()?;
    let world = root.path().join("legacy");
    let checkpoint = root.path().join("checkpoint");
    let restored = root.path().join("copy");
    // Register sqlite-vec without opening the pre-cutover world in the app.
    KnowledgeGraphStorage::new(&root.path().join("fresh"))?;
    fs::create_dir(&world)?;
    let db = Connection::open(world.join(GRAPH))?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
    db.execute_batch(&format!(
        include_str!("../../../../src/graph/storage/migrations/001.sql"),
        embedding_dimensions = 4,
        high_quality_embedding_dimensions = 8,
    ))?;
    let a = ObjectId::new_v4();
    let b = ObjectId::new_v4();
    let date = "2026-01-01T00:00:00Z";
    for (id, name) in [(a, "Summergate"), (b, "Shore")] {
        db.execute(
            "INSERT INTO nodes VALUES (?1,'location',NULL,?2,'{}',?3,?3)",
            params![id.to_string(), name, date],
        )?;
    }
    db.execute(
        r#"INSERT INTO edges VALUES (?1,?2,'borders',0.5,'{"source":"atlas"}',?3)"#,
        params![a.to_string(), b.to_string(), date],
    )?;
    db.execute(
        "INSERT INTO node_positions VALUES (?1,3,-2,1)",
        [a.to_string()],
    )?;
    let (standard, hq) = (space(4), space(8));
    db.execute(
        "INSERT INTO schema_metadata VALUES ('chunks_vec_space_v1',?1),('chunks_vec_hq_space_v1',?2)",
        params![serde_json::to_string(&standard)?, serde_json::to_string(&hq)?],
    )?;
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    let before = fs::read(world.join(GRAPH))?;
    let rows = [
        (3, ChunkId::new_v4(), "user_note", "Handwritten"),
        (41, ChunkId::new_v4(), "description", "Ambiguous"),
    ];
    for (i, (rowid, id, kind, text)) in rows.iter().enumerate() {
        db.execute(
            "INSERT INTO chunks (rowid,id,object_id,chunk_type,content,token_count,created_at)
             VALUES (?1,?2,?3,?4,?5,1,?6)",
            params![rowid, id.to_string(), a.to_string(), kind, text, date],
        )?;
        let mut vector = [0.0f32; 8];
        vector[i] = 1.0;
        db.execute(
            "INSERT INTO chunks_vec(rowid,embedding) VALUES (?1,vec_f32(?2))",
            params![rowid, serde_json::to_string(&vector[..4])?],
        )?;
        db.execute(
            "INSERT INTO chunks_vec_hq(rowid,embedding) VALUES (?1,vec_f32(?2))",
            params![rowid, serde_json::to_string(&vector)?],
        )?;
    }
    db.execute(
        "INSERT INTO pending_import_index VALUES (?1,?2)",
        params![a.to_string(), &[7u8; 16]],
    )?;
    assert_eq!(fs::read(world.join(GRAPH))?, before);
    assert!(fs::metadata(world.join("knowledge.db-wal"))?.len() > 0);
    run(Action::Backup, &world, &checkpoint, || Ok(()))?;
    let sealed = fs::read(checkpoint.join(IMAGE))?;
    let widths = run(Action::Restore, &checkpoint, &restored, || Ok(()))?;
    assert_eq!(fs::read(checkpoint.join(IMAGE))?, sealed);
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        0
    );

    let copy = Connection::open(restored.join(GRAPH))?;
    assert!(
        copy.prepare("SELECT 1 FROM pending_import_index WHERE object_id=?1 AND ticket=?2")?
            .exists(params![a.to_string(), &[7u8; 16]])?
    );
    // Maintenance is deliberately *not* part of open. It must be safe later.
    copy.execute_batch("VACUUM")?;
    let graph = widths.open(&restored)?;
    assert_eq!(graph.load_layout()?[&a], (3.0, -2.0));
    let edge = graph.get_all_edges()?.pop().unwrap();
    assert_eq!((edge.from, edge.to, edge.weight), (a, b, 0.5));
    assert_eq!(edge.metadata["source"], "atlas");
    assert_eq!(setup_and_index(&graph, "", "").await?.chunks_indexed, 1);
    assert_eq!(setup_and_index(&graph, "", "").await?.chunks_indexed, 0);
    assert_eq!(graph.search_chunks_fts("Summergate", 5)?.len(), 1);
    for (i, (rowid, id, kind, text)) in rows.iter().enumerate() {
        assert!(
            copy.prepare(
                "SELECT 1 FROM chunks WHERE rowid=?1 AND id=?2 AND chunk_type=?3
                              AND projection_slot IS NULL AND content=?4 AND created_at=?5"
            )?
            .exists(params![rowid, id.to_string(), kind, text, date])?
        );
        assert_eq!(
            graph.search_chunks_fts(text, 5)?,
            vec![(*id, a, text.to_string())]
        );
        let mut vector = [0.0; 8];
        vector[i] = 1.0;
        assert_eq!(
            graph.search_chunks_semantic(&standard, &vector[..4], 1)?[0].0,
            *id
        );
        assert_eq!(graph.search_chunks_semantic_hq(&hq, &vector, 1)?[0].0, *id);
    }
    Ok(())
}
