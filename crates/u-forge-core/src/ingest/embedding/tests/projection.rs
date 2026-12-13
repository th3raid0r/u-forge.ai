use super::*;
use rusqlite::{Connection, params};

#[tokio::test]
async fn legacy_rechunk_reuses_offline_slots_and_never_claims_even_exact_matches() -> Result<()> {
    let (_registered, root) = make_graph();
    let world = root.path().join("legacy");
    std::fs::create_dir(&world)?;
    let db = Connection::open(world.join("knowledge.db"))?;
    db.execute_batch(&format!(
        include_str!("../../../graph/storage/migrations/001.sql"),
        embedding_dimensions = EMBEDDING_DIMENSIONS,
        high_quality_embedding_dimensions = HIGH_QUALITY_EMBEDDING_DIMENSIONS,
    ))?;
    let mut node = ObjectBuilder::location("Oldtown".into()).build();
    let key = node.id.to_string();
    let date = node.created_at.to_rfc3339();
    db.execute(
        "INSERT INTO nodes VALUES (?1,'location',NULL,?2,'{}',?3,?3)",
        params![key, node.name, date],
    )?;
    let exact = node.flatten_for_embedding(&[]);
    let legacy = [
        (ChunkId::new_v4(), "description", exact.as_str()),
        (ChunkId::new_v4(), "imported", "Legacyprose"),
        (ChunkId::new_v4(), "unknown", "Opaque"),
        (ChunkId::new_v4(), "user_note", "Annotated\n  page"),
    ];
    for (id, kind, content) in legacy {
        db.execute(
            "INSERT INTO chunks VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                id.to_string(),
                key,
                kind,
                content,
                crate::text::count_tokens(content) as i64,
                date
            ],
        )?;
    }
    db.execute(
        "INSERT INTO pending_import_index VALUES (?1,randomblob(16))",
        [&key],
    )?;
    let graph = KnowledgeGraph::new(&world)?;
    let authored = graph.add_text_chunk(node.id, "Independent".into(), ChunkType::Description)?[0];
    let token = CancellationToken::new();
    assert_eq!(graph.storage.project_pending_chunks(&token)?, 1);
    let hits = graph.search_chunks_fts("Oldtown", 5)?;
    // The ambiguous text is a separate document, not an ownership heuristic.
    assert_eq!(hits.len(), 2);
    let generated = hits.iter().find(|hit| hit.0 != legacy[0].0).unwrap().0;
    let standard = make_embed_queue();
    let hq = make_embed_queue_with_dimensions(HIGH_QUALITY_EMBEDDING_DIMENSIONS);
    assert_eq!(
        rechunk_and_embed(&graph, &standard, None, node.id).await?,
        1
    );
    // Fill HQ only. Neither this nor the fully covered rerun should re-embed standard.
    assert_eq!(
        rechunk_and_embed(&graph, &standard, Some(&hq), node.id).await?,
        0
    );
    let version = || db.query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0));
    let before = version()?;
    assert_eq!(
        rechunk_and_embed(&graph, &standard, Some(&hq), node.id).await?,
        0
    );
    assert_eq!(version()?, before);
    assert_eq!(standard.stats().counters.submitted, 1);
    assert_eq!(hq.stats().counters.submitted, 1);
    assert_eq!(graph.search_chunks_fts("Oldtown", 5)?, hits);
    let assert_mapped = |table| -> Result<()> {
        let sql = format!("SELECT c.id FROM chunks c JOIN {table} v ON c.rowid=v.rowid");
        assert_eq!(
            db.query_row(&sql, [], |r| r.get::<_, String>(0))?,
            generated.to_string()
        );
        Ok(())
    };
    assert_mapped("chunks_vec")?;
    assert_mapped("chunks_vec_hq")?;

    node.name = "Summergate".into();
    graph
        .storage
        .write_import_nodes(std::slice::from_ref(&node), true)?;
    let access = graph.storage.prepare_rechunk(
        node.id,
        standard.embedding_space().unwrap(),
        hq.embedding_space(),
    )?;
    // Fail after text, acknowledgement and standard writes but before HQ publication.
    let error = graph
        .storage
        .replace_rechunked_node(
            &access,
            &[vec![1.0; EMBEDDING_DIMENSIONS]],
            Some(&[vec![1.0]]),
            &token,
        )
        .unwrap_err();
    assert!(error.to_string().contains("dimension mismatch"), "{error}");
    assert!(
        db.prepare("SELECT 1 FROM pending_import_index WHERE object_id=?1")?
            .exists([&key])?
    );
    assert_eq!(graph.search_chunks_fts("Oldtown", 5)?, hits);
    assert_mapped("chunks_vec")?;
    assert_mapped("chunks_vec_hq")?;
    assert_eq!(
        rechunk_and_embed(&graph, &standard, Some(&hq), node.id).await?,
        1
    );
    assert!(
        !db.prepare("SELECT 1 FROM pending_import_index")?
            .exists([])?
    );
    drop(graph);
    let graph = KnowledgeGraph::new(&world)?;
    assert_eq!(graph.search_chunks_fts("Summergate", 5)?.len(), 1);
    assert_eq!(
        graph.search_chunks_fts("Oldtown", 5)?,
        vec![(legacy[0].0, node.id, exact.clone())]
    );
    assert_eq!(graph.search_chunks_fts("Independent", 5)?[0].0, authored);
    for (id, kind, content) in legacy {
        assert!(
            db.prepare(
                "SELECT 1 FROM chunks WHERE id=?1 AND object_id=?2 AND chunk_type=?3
                            AND content=?4 AND created_at=?5 AND projection_slot IS NULL"
            )?
            .exists(params![id.to_string(), key, kind, content, date])?
        );
    }
    Ok(())
}
