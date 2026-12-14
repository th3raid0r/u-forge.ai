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
    let exact = node.search_document(vec![]).text;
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
    graph.storage.upsert_nodes(std::slice::from_ref(&node))?;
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

#[tokio::test]
async fn ordinary_backfill_rejects_delayed_authored_and_generated_edits() -> Result<()> {
    for authored in [true, false] {
        let (graph, _tmp) = make_graph();
        let id = ObjectBuilder::location("Westhaven".into()).add_to_graph(&graph)?;
        assert_eq!(graph.refresh_search_after_save()?, Some(vec![id]));
        if authored {
            graph.add_text_chunk(id, "Manuscript".into(), ChunkType::UserNote)?;
        }
        let started = Arc::new(Semaphore::new(0));
        let release = Arc::new(Semaphore::new(0));
        let queue = InferenceQueueBuilder::new()
            .with_provider(BuiltProvider {
                name: "delayed".into(),
                capability: Capability::Embedding,
                provider: ProviderSlot::Embedding(Arc::new(LateEmbeddingProvider {
                    dimensions: EMBEDDING_DIMENSIONS,
                    started: started.clone(),
                    release: release.clone(),
                    cancellation: None,
                })),
                weight: 1,
            })
            .build();
        let edit = async {
            tokio::time::timeout(std::time::Duration::from_secs(2), started.acquire())
                .await??
                .forget();
            if authored {
                let mut note = graph
                    .get_text_chunks(id)?
                    .into_iter()
                    .find(|c| c.content == "Manuscript")
                    .unwrap();
                note.content = "Revised".into();
                graph.storage.upsert_chunk(note)?;
            } else {
                let mut draft = graph.begin_patch(id)?;
                draft.node.name = "Revised".into();
                graph.commit_edit(&draft, &CancellationToken::new())?;
                // The old UUID is still present: deletion alone cannot fence this race.
                assert!(graph.search_pending()?);
            }
            release.add_permits(1);
            Ok::<_, anyhow::Error>(())
        };
        let (result, edited) = tokio::join!(
            EmbeddingPlan::embed_all().execute(&graph, &queue, None, |_| {}),
            edit
        );
        edited?;
        assert_eq!(result.stored, 0);
        assert_eq!(result.skipped, if authored { 2 } else { 1 });
        assert_eq!(graph.get_stats()?.embedded_count, 0);
        graph.refresh_search(&CancellationToken::new())?;
        assert_eq!(graph.search_chunks_fts("Revised", 5)?.len(), 1);
        assert!(graph.search_chunks_fts("Manuscript", 5)?.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn ordinary_visibility_from_commit_to_fts_to_mock_ann() -> Result<()> {
    use std::time::Instant;
    let (graph, _tmp) = make_graph();
    let token = CancellationToken::new();
    let queue = make_embed_queue();
    let space = queue.embedding_space().unwrap();
    let sweep = || EmbeddingPlan::embed_all().execute(&graph, &queue, None, |_| {});
    let hub = ObjectBuilder::location("Westhaven".into()).add_to_graph(&graph)?;
    graph.refresh_search(&token)?;
    assert_eq!(sweep().await.stored, 1);
    for degree in [0, 128] {
        if degree > 0 {
            let nodes = (0..degree)
                .map(|n| ObjectBuilder::location(format!("Harbor{n}")).build())
                .collect::<Vec<_>>();
            graph.storage.upsert_nodes(&nodes)?;
            let edges = nodes
                .iter()
                .map(|n| crate::Edge::new(n.id, hub, crate::EdgeType::new("guards")))
                .collect::<Vec<_>>();
            graph.storage.upsert_edges(&edges)?;
        }
        let unrelated =
            ObjectBuilder::location(format!("Independent{degree}")).add_to_graph(&graph)?;
        graph.refresh_search(&token)?;
        sweep().await;
        let stable = graph.get_text_chunks(unrelated)?[0].id;
        let mut draft = graph.begin_patch(hub)?;
        let old = draft.node.name.clone();
        let term = format!("Summergate{degree}");
        draft.node.name = term.clone();
        let t = Instant::now();
        let receipt = graph.commit_edit(&draft, &token)?;
        let commit = t.elapsed();
        assert_eq!(receipt.affected_ids.len(), degree + 1);
        let inline = graph.refresh_search_after_save()?;
        let returned = t.elapsed();
        assert_eq!(inline.is_some(), degree == 0);
        if inline.is_none() {
            assert!(graph.search_pending()?);
            graph.refresh_search(&token)?;
        }
        let hits = graph.search_chunks_fts(&term, 1000)?;
        let lexical = t.elapsed();
        assert_eq!(
            hits.iter()
                .map(|h| h.1)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            degree + 1
        );
        assert!(graph.search_chunks_fts(&old, 1000)?.is_empty());
        assert_eq!(graph.get_text_chunks(unrelated)?[0].id, stable);
        let outcome = sweep().await;
        assert_eq!(outcome.stored, hits.len());
        let vectors = graph.search_chunks_semantic(space, &vec![1.; EMBEDDING_DIMENSIONS], 512)?;
        let semantic = t.elapsed();
        assert!(hits.iter().all(|hit| vectors.iter().any(|v| v.0 == hit.0)));
        eprintln!(
            "degree={degree} commit={commit:?} save_return={returned:?} exact_fts={lexical:?} mock_ann={semantic:?} refreshed_chunks={}",
            hits.len()
        );
    }
    Ok(())
}

#[tokio::test]
async fn bulk_import_visibility_uses_the_same_offline_pages_and_optional_sweep() -> Result<()> {
    let (graph, tmp) = make_graph();
    let token = CancellationToken::new();
    let queue = make_embed_queue();
    let input = tmp.path().join("bulk.jsonl");
    let rows = (0..1000).map(|n| format!(
        r#"{{"entitytype":"node","id":"town{n}","nodetype":"location","properties":{{"name":"Harbor{n}"}}}}"#
    )).collect::<Vec<_>>();
    std::fs::write(&input, rows.join("\n"))?;
    let mut import = crate::DataIngestion::new(&graph);
    let start = std::time::Instant::now();
    import.import_json_data(&input).await?;
    let committed = start.elapsed();
    assert_eq!(import.get_stats().objects_created, 1000);
    assert!(graph.refresh_search_after_save()?.is_none());
    assert_eq!(graph.get_stats()?.chunk_count, 0);
    assert_eq!(graph.refresh_search(&token)?, 1000);
    let hits = graph.search_chunks_fts("Harbor997", 5)?;
    let lexical = start.elapsed();
    assert_eq!(hits.len(), 1);
    let result = EmbeddingPlan::embed_all()
        .execute(&graph, &queue, None, |_| {})
        .await;
    assert_eq!(result.stored, 1000);
    let vectors = graph.search_chunks_semantic(
        queue.embedding_space().unwrap(),
        &vec![1.; EMBEDDING_DIMENSIONS],
        1000,
    )?;
    assert!(vectors.iter().any(|v| v.0 == hits[0].0));
    let semantic = start.elapsed();
    eprintln!("bulk=1000 through_commit={committed:?} exact_fts={lexical:?} mock_ann={semantic:?}");
    Ok(())
}
