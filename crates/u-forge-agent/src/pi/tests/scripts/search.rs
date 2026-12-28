use super::*;
use crate::{ScriptMacro, tests::counting_embedding_queue, tests::saved_writes::reported};
use u_forge_core::{ChunkType, ObjectBuilder};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn standalone_ranked_search_uses_the_bound_queue_or_reports_unavailable() -> anyhow::Result<()>
{
    let dir = TempDir::new()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let (queue, calls) = counting_embedding_queue();
    let space = queue.embedding_space().unwrap();
    let texts = ["Salt pier", "Iron gate on the hillside"];
    let vectors = queue.embed_many(texts.map(String::from).into()).await?;
    let mut records = Vec::new();
    for (text, vector) in texts.into_iter().zip(vectors) {
        let id = ObjectBuilder::location("Echo [North]".into()).add_to_graph(&graph)?;
        let chunk = graph.add_text_chunk(id, text.into(), ChunkType::UserNote)?[0];
        graph.upsert_chunk_embedding(space, chunk, &vector)?;
        records.push((id, chunk));
    }
    let script = ScriptMacro {
        name: "ranked".into(),
        description: String::new(),
        params: Default::default(),
        code: r#"
            const query = 'Salt pier';
            return [await graph.search({mode:'semantic',query}),
                    await graph.search({mode:'hybrid',query,alpha:0.5,rerank:false})];
        "#
        .into(),
    };
    let offline = inventory::saved(&graph, &script.code).await;
    assert_eq!(offline[0]["hits"], json!([]));
    for result in offline.as_array().unwrap() {
        assert_eq!(result["generation_slot_fallback"], false);
        assert_eq!(
            result["outcomes"]["standard_semantic"]["status"],
            "unavailable"
        );
        assert!(result["coverage"]["standard_semantic"].is_null());
    }
    assert_eq!(offline[1]["outcomes"]["fts"]["status"], "applied");
    assert_eq!(offline[1]["hits"][0]["id"], json!(records[0].0));

    let agent = Arc::new(GraphAgent::new(
        "http://127.0.0.1:1/v1",
        graph.clone(),
        queue,
        None,
        "",
    )?);
    let before = calls.load(std::sync::atomic::Ordering::SeqCst);
    let (reply, attempts) =
        reported(&agent, &script, graph.begin_mutation_run(None, false)?).await?;
    assert!(attempts.is_empty());
    assert_eq!(reply["refused"], json!([]), "{reply}");
    let results: Value = serde_json::from_str(reply["value"].as_str().unwrap())?;
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), before + 2);
    assert_eq!(results[0]["requested"]["mode"], "semantic");
    assert_eq!(
        results[0]["outcomes"]["fts"]["status"],
        "intentionally_skipped"
    );
    assert_eq!(
        results[1]["requested"],
        json!({"mode":"hybrid","alpha":0.5,"rerank":false})
    );
    assert_eq!(results[1]["outcomes"]["fts"]["status"], "applied");
    for result in results.as_array().unwrap() {
        assert_eq!(result["generation_slot_fallback"], false);
        assert_eq!(result["outcomes"]["standard_semantic"]["status"], "applied");
        assert_eq!(result["hits"].as_array().unwrap().len(), 2);
        for (i, (id, chunk)) in records.iter().enumerate() {
            let hit = &result["hits"][i];
            assert_eq!(hit["id"], json!(id));
            assert_eq!(hit["rank"], i + 1);
            assert!(hit["rrf_score"].is_number());
            let matched = &hit["matched_chunks"][0];
            assert_eq!(matched["id"], json!(chunk));
            assert!(matched["semantic_distance"].is_number());
            assert_eq!(matched["semantic_rank"], i);
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn assistant_search_preserves_requested_mode_and_actual_keyword_fallback()
-> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let id = ObjectBuilder::location("Echo [North]".into()).add_to_graph(&graph)?;
    graph.add_text_chunk(id, "Salt pier".into(), ChunkType::UserNote)?;
    let binding = graph.begin_mutation_run(None, false)?;
    let code = r#"
        try { await graph.search({mode:'semantic',query:'pier',alpha:1}); } catch {}
        const results = [];
        for (const mode of ['semantic','hybrid']) {
            const page = await graph.search({mode,query:'pier'});
            const node = await graph.node(page.hits[0]);
            results.push({page,id:node.id});
        }
        return results;
    "#;
    for mode in [AssistantMode::Hybrid, AssistantMode::Code] {
        let params = AgentParams {
            assistant_mode: mode,
            ..Default::default()
        };
        let (reply, attempts) = reported_with_params(&graph, &binding, code, params).await;
        assert!(attempts.is_empty());
        assert_eq!(reply["refused"], json!([1]), "{reply}");
        let results: Value = serde_json::from_str(reply["value"].as_str().unwrap())?;
        for (i, requested) in ["semantic", "hybrid"].into_iter().enumerate() {
            assert_eq!(results[i]["id"], json!(id));
            let page = &results[i]["page"];
            assert_eq!(page["requested"]["mode"], requested);
            assert_eq!(page["generation_slot_fallback"], true);
            assert_eq!(page["outcomes"]["fts"]["status"], "applied");
            for lane in ["standard_semantic", "high_quality_semantic", "reranking"] {
                assert_eq!(page["outcomes"][lane]["status"], "intentionally_skipped");
            }
            assert_eq!(page["hits"][0]["matched_chunks"][0]["fts_rank"], 0);
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn saved_keyword_hits_reopen_by_id_and_report_coverage() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let mut records = Vec::new();
    for cue in ["Iron pier", "Salt pier"] {
        let id = ObjectBuilder::location("Echo [North]".into())
            .with_description(cue.into())
            .add_to_graph(&graph)?;
        records.push((id, cue));
    }
    graph.refresh_search(&CancellationToken::new())?;
    let result = inventory::saved(
        &graph,
        r#"
        const search = (query,limit) => graph.search({mode:'fts',query,limit});
        const all = await search('pier'), nodes = [];
        for (const hit of all.hits) nodes.push(await graph.node(hit));
        return {all,nodes,limited:await search('pier',1),empty:await search('absent'),
            failed:await search('OR'),text:await tools.search_fts({query:'pier'})};
        "#,
    )
    .await;
    let all = &result["all"];
    assert_eq!(all["scope"], "graph");
    assert_eq!(all["requested"]["mode"], "fts");
    assert_eq!(all["query"], "pier");
    assert_eq!(all["hits"].as_array().unwrap().len(), 2);
    for (i, hit) in all["hits"].as_array().unwrap().iter().enumerate() {
        let index = records
            .iter()
            .position(|(id, _)| json!(id) == hit["id"])
            .unwrap();
        let (id, cue) = records.remove(index);
        assert_eq!(hit["query_id"], all["query_id"]);
        assert_eq!(hit["rank"], i + 1);
        assert_eq!(hit["name"], "Echo [North]");
        assert_eq!(hit["object_type"], "location");
        let chunk = &hit["matched_chunks"][0];
        assert!(chunk["id"].is_string() && chunk["fts_score"].is_number());
        assert!(
            chunk["content"]
                .as_str()
                .unwrap()
                .contains(&format!("/properties/description: {cue}"))
        );
        assert_eq!(result["nodes"][i]["id"], json!(id));
        assert_eq!(result["nodes"][i]["properties"]["description"], cue);
    }
    assert_eq!(result["limited"]["coverage"]["nodes"]["end"], "truncated");
    assert_eq!(result["empty"]["hits"], json!([]));
    assert_eq!(result["empty"]["outcomes"]["fts"]["status"], "applied");
    assert_eq!(result["empty"]["coverage"]["fts"]["end"], "exhausted");
    assert_eq!(result["failed"]["outcomes"]["fts"]["status"], "failed");
    assert!(result["failed"]["coverage"]["fts"].is_null());
    let text = result["text"].as_str().unwrap();
    assert!(text.contains("FTS search results") && !text.contains("[cite:"));
    Ok(())
}
