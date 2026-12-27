//! Exercise format-1 checkpoints from earlier graph catalogs.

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

type LegacyChunk = (i64, ChunkId, &'static str, &'static str);

fn insert_chunks(db: &Connection, owner: ObjectId, date: &str) -> Result<[LegacyChunk; 2]> {
    let rows = [
        (3, ChunkId::new_v4(), "user_note", "Handwritten"),
        (41, ChunkId::new_v4(), "description", "Ambiguous"),
    ];
    for (i, (rowid, id, kind, text)) in rows.iter().enumerate() {
        db.execute(
            "INSERT INTO chunks (rowid,id,object_id,chunk_type,content,token_count,created_at)
             VALUES (?1,?2,?3,?4,?5,1,?6)",
            params![rowid, id.to_string(), owner.to_string(), kind, text, date],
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
    Ok(rows)
}

#[tokio::test]
async fn restore_migrates_only_the_copy_and_replays_the_existing_ticket() -> Result<()> {
    restore_development_world(0).await?;
    restore_development_world(2).await?;
    restore_development_world(3).await?;
    restore_development_world(4).await?;
    restore_development_world(5).await
}

async fn restore_development_world(version: i64) -> Result<()> {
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
    let rows = insert_chunks(&db, a, date)?;
    if version >= 2 {
        db.execute_batch(include_str!(
            "../../../../src/graph/storage/migrations/002.sql"
        ))?;
    }
    if version >= 3 {
        db.execute_batch(include_str!(
            "../../../../src/graph/storage/migrations/003.sql"
        ))?;
    }
    if version >= 4 {
        db.execute_batch(include_str!(
            "../../../../src/graph/storage/migrations/004.sql"
        ))?;
    }
    if version >= 5 {
        db.execute_batch(include_str!(
            "../../../../src/graph/storage/migrations/005.sql"
        ))?;
    }
    db.pragma_update(None, "user_version", version)?;
    db.execute(
        "INSERT INTO pending_import_index VALUES (?1,?2)",
        params![a.to_string(), &[7u8; 16]],
    )?;
    assert_eq!(fs::read(world.join(GRAPH))?, before);
    assert!(fs::metadata(world.join("knowledge.db-wal"))?.len() > 0);
    run(Action::Backup, &world, &checkpoint, || Ok(()))?;
    let sealed = fs::read(checkpoint.join(IMAGE))?;
    let manifest: Value = serde_json::from_reader(File::open(checkpoint.join(MANIFEST))?)?;
    let mut tables = AUTHORITATIVE.to_vec();
    if version >= 3 {
        tables.push("mutation_receipts");
    }
    assert_eq!(manifest["graph"]["authoritative"], json!(tables));
    let widths = run(Action::Restore, &checkpoint, &restored, || Ok(()))?;
    assert_eq!(fs::read(checkpoint.join(IMAGE))?, sealed);
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        version
    );
    let rollback = root.path().join("rollback");
    run(Action::RestoreOriginal, &checkpoint, &rollback, || Ok(()))?;
    let old = Connection::open(rollback.join(GRAPH))?;
    assert_eq!(
        old.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        version
    );
    assert_eq!(old.table_exists(None, "mutation_receipts")?, version >= 3);
    assert_eq!(
        old.prepare("SELECT source_key FROM edges").is_ok(),
        version >= 4
    );
    assert_eq!(
        old.prepare("SELECT visibility_overrides FROM nodes")
            .is_ok(),
        version >= 5
    );
    assert!(!old.table_exists(None, "citation_handles")?);
    assert_eq!(fs::read(checkpoint.join(IMAGE))?, sealed);

    let copy = Connection::open(restored.join(GRAPH))?;
    assert_eq!(
        copy.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        6
    );
    assert!(
        copy.prepare("SELECT 1 FROM edges WHERE source_key='' AND target_key=''")?
            .exists([])?
    );
    assert!(
        copy.prepare("SELECT 1 FROM pending_import_index WHERE object_id=?1 AND ticket=?2")?
            .exists(params![a.to_string(), &[7u8; 16]])?
    );
    // Maintenance is deliberately *not* part of open. It must be safe later.
    copy.execute_batch("VACUUM")?;
    let graph = widths.open(&restored)?;
    let world = graph.world_id()?;
    if version >= 3 {
        let original: String = old.query_row(
            "SELECT value FROM schema_metadata WHERE key='world_id'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(world.simple().to_string(), original);
    }
    assert_eq!(
        graph.resolve_citation_handle(world, "location:summergate")?,
        Some(a)
    );
    assert_eq!(
        graph.resolve_citation_handle(world, "location:shore")?,
        Some(b)
    );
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

fn released_world(world: &Path) -> Result<Connection> {
    // Register vec0 in the test process without opening the release database.
    let registration = tempdir()?;
    KnowledgeGraphStorage::new(registration.path())?;
    fs::create_dir(world)?;
    let db = Connection::open(world.join(GRAPH))?;
    db.execute_batch(include_str!("../../../../tests/fixtures/v0.1.1.sql"))?;
    Ok(db)
}

#[test]
fn released_world_upgrades_only_the_restored_copy() -> Result<()> {
    let root = tempdir()?;
    let world = root.path().join("release");
    let checkpoint = root.path().join("checkpoint");
    let restored = root.path().join("copy");
    let db = released_world(&world)?;
    let owner = ObjectId::new_v4();
    db.execute(
        "INSERT INTO nodes VALUES (?1,'location',NULL,'Harbor','{}',
           '2026-08-13T00:00:00Z','2026-08-13T00:00:00Z')",
        [owner.to_string()],
    )?;
    // v0.1.1 recorded provider names and widths, not typed embedding spaces.
    db.execute_batch(
        "INSERT INTO schema_metadata VALUES ('chunks_vec_fingerprint','standard@4'),
                                            ('chunks_vec_hq_fingerprint','quality@8');
         PRAGMA wal_checkpoint(TRUNCATE);",
    )?;
    let original = fs::read(world.join(GRAPH))?;
    let rows = insert_chunks(&db, owner, "2026-08-13T01:00:00Z")?;
    let wal = fs::read(world.join("knowledge.db-wal"))?;
    assert!(!wal.is_empty());
    assert_eq!(fs::read(world.join(GRAPH))?, original);
    run(Action::Backup, &world, &checkpoint, || Ok(()))?;
    let sealed = fs::read(checkpoint.join(IMAGE))?;
    let marker = fs::read(checkpoint.join(MANIFEST))?;
    let manifest: Value = serde_json::from_slice(&marker)?;
    assert_eq!(manifest["graph"]["pending_work"], json!([]));
    let widths = run(Action::Restore, &checkpoint, &restored, || Ok(()))?;
    assert_eq!(fs::read_dir(&restored)?.count(), 1);

    let copy = Connection::open(restored.join(GRAPH))?;
    assert_eq!(
        copy.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        6
    );
    assert!(
        !copy
            .prepare("SELECT 1 FROM pending_import_index")?
            .exists([])?
    );
    let version = || copy.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0));
    let before = version()?;
    for _ in 0..2 {
        let graph = widths.open(&restored)?;
        for (rowid, id, kind, text) in rows {
            assert_eq!(
                graph.search_chunks_fts(text, 5)?,
                vec![(id, owner, text.to_owned())]
            );
            assert!(
                copy.prepare(
                    "SELECT 1 FROM chunks WHERE id=?1 AND rowid=?2
                     AND chunk_type=?3 AND projection_slot IS NULL"
                )?
                .exists(params![id.to_string(), rowid, kind])?
            );
            for table in ["chunks_vec", "chunks_vec_hq"] {
                let vector = |conn: &Connection| {
                    conn.query_row(
                        &format!("SELECT embedding FROM {table} WHERE rowid=?1"),
                        [rowid],
                        |r| r.get::<_, Vec<u8>>(0),
                    )
                };
                assert_eq!(vector(&copy)?, vector(&db)?);
            }
        }
        // Preserving bytes must not bless unverified vectors for semantic search.
        assert!(
            graph
                .search_chunks_semantic(&space(4), &[1.0; 4], 1)
                .unwrap_err()
                .is::<u_forge_core::UnidentifiedEmbeddingSpace>()
        );
        assert!(
            graph
                .search_chunks_semantic_hq(&space(8), &[1.0; 8], 1)
                .unwrap_err()
                .is::<u_forge_core::UnidentifiedEmbeddingSpace>()
        );
    }
    assert_eq!(version()?, before);
    let metadata = |conn: &Connection| -> rusqlite::Result<Vec<(String, String)>> {
        conn.prepare("SELECT key,value FROM schema_metadata ORDER BY key")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    };
    let mut expected = metadata(&db)?;
    let world_id: String = copy.query_row(
        "SELECT value FROM schema_metadata WHERE key='world_id'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(world_id.len(), 32);
    expected.push(("world_id".into(), world_id));
    expected.sort();
    assert_eq!(metadata(&copy)?, expected);
    // v0.1.1 did not ship a checkpoint tool. Rollback must be possible
    // with this tool without letting its ordinary opener upgrade the result.
    let rollback = root.path().join("rollback");
    run(Action::RestoreOriginal, &checkpoint, &rollback, || Ok(()))?;
    assert_eq!(fs::read_dir(&rollback)?.count(), 1);
    let old = Connection::open(rollback.join(GRAPH))?;
    assert_eq!(
        old.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))?,
        0
    );
    assert!(
        !old.prepare("SELECT 1 FROM sqlite_schema WHERE name='pending_import_index'")?
            .exists([])?
    );
    assert_eq!(metadata(&old)?, metadata(&db)?);
    assert_eq!(
        old.query_row(
            "SELECT id FROM chunks JOIN chunks_fts ON chunks_fts.rowid=chunks.rowid
             WHERE chunks_fts MATCH 'Handwritten'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        rows[0].1.to_string()
    );
    assert_eq!(fs::read(checkpoint.join(IMAGE))?, sealed);
    assert_eq!(fs::read(checkpoint.join(MANIFEST))?, marker);
    assert_eq!(fs::read(world.join(GRAPH))?, original);
    assert_eq!(fs::read(world.join("knowledge.db-wal"))?, wal);
    Ok(())
}

#[test]
fn checkpoint_rejects_near_misses_even_without_a_journal() -> Result<()> {
    for change in [
        "DROP TRIGGER chunks_au",
        "CREATE TABLE unexpected(x)",
        "CREATE TABLE pending_import_index(object_id TEXT, ticket TEXT)",
        "UPDATE schema_metadata SET value='5' WHERE key='chunks_vec_dims'",
        "PRAGMA user_version=2",
        "PRAGMA user_version=3",
        "PRAGMA user_version=4",
        "PRAGMA user_version=5",
        "PRAGMA user_version=6",
    ] {
        let root = tempdir()?;
        let world = root.path().join("world");
        let checkpoint = root.path().join("checkpoint");
        let db = released_world(&world)?;
        db.execute_batch(change)?;
        assert!(
            run(Action::Backup, &world, &checkpoint, || Ok(())).is_err(),
            "{change}"
        );
        assert!(!checkpoint.join(MANIFEST).exists());
    }
    Ok(())
}

#[test]
fn a_current_graph_without_the_journal_is_not_a_release_world() -> Result<()> {
    let root = tempdir()?;
    let world = root.path().join("current");
    let checkpoint = root.path().join("checkpoint");
    KnowledgeGraphStorage::new(&world)?;
    Connection::open(world.join(GRAPH))?.execute_batch("DROP TABLE pending_import_index")?;
    let before = fs::read(world.join(GRAPH))?;
    assert!(run(Action::Backup, &world, &checkpoint, || Ok(())).is_err());
    assert!(!checkpoint.join(MANIFEST).exists());
    assert!(KnowledgeGraphStorage::new(&world).is_err());
    assert_eq!(fs::read(world.join(GRAPH))?, before);
    Ok(())
}

// Neither restore mode may treat a valid digest as proof of a supported schema.
#[test]
fn restore_checks_the_sealed_catalog_and_journal_declaration() -> Result<()> {
    let root = tempdir()?;
    let world = root.path().join("world");
    let checkpoint = root.path().join("checkpoint");
    let _db = released_world(&world)?;
    run(Action::Backup, &world, &checkpoint, || Ok(()))?;
    let image = checkpoint.join(IMAGE);
    let reject = |case: &str, snapshot: &Snapshot| -> Result<()> {
        fs::write(
            checkpoint.join(MANIFEST),
            serde_json::to_vec(&manifest(&image, snapshot)?)?,
        )?;
        for action in [Action::Restore, Action::RestoreOriginal] {
            let destination = root.path().join(format!("{case}-{action:?}"));
            assert!(run(action, &checkpoint, &destination, || Ok(())).is_err());
            assert!(!destination.join(GRAPH).exists());
        }
        Ok(())
    };
    let mut snapshot = verify_checkpoint(&checkpoint)?;
    snapshot.has_import_journal = true;
    reject("invented-journal", &snapshot)?;
    snapshot.has_import_journal = false;
    Connection::open(&image)?.execute_batch("PRAGMA user_version=7")?;
    reject("newer", &snapshot)?;
    Connection::open(&image)?.execute_batch("PRAGMA user_version=0; DROP INDEX idx_nodes_name")?;
    reject("partial", &snapshot)?;
    Ok(())
}
