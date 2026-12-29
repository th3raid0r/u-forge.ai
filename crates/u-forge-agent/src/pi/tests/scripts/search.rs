use super::*;
use crate::{ScriptMacro, tests::counting_embedding_queue, tests::saved_writes::reported};
use u_forge_core::{ChunkType, ObjectBuilder};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn saved_settings_match_panel_tool_and_script_rankings() -> anyhow::Result<()> {
    use crate::{pi::ordinary, stream::AgentTools};
    use u_forge_core::{AppConfig, HybridSearchConfig, search::SearchCaller};

    let dir = TempDir::new()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let (queue, _) = counting_embedding_queue();
    for (name, notes) in [
        ("Slipway", &["The ferry is gone."][..]),
        (
            "Customs House",
            &[
                "The ferry ledger lists a crossing after midnight.",
                "A ferryman hid the ferry keys behind the toll box.",
            ],
        ),
        (
            "Bell Tower",
            &["A bell under the river answers the ferry bell."],
        ),
    ] {
        let id = ObjectBuilder::location(name.into()).add_to_graph(&graph)?;
        for note in notes {
            graph.add_text_chunk(id, note.to_string(), ChunkType::UserNote)?;
        }
    }
    for lane in [
        u_forge_core::EmbeddingTarget::Standard,
        u_forge_core::EmbeddingTarget::HighQuality,
    ] {
        u_forge_core::ingest::embed_all_chunks(&graph, &queue, lane).await?;
    }
    let path = dir.path().join("settings.toml");
    let mut agent = GraphAgent::graph_only(graph.clone())?;
    agent.set_graph_queues(Some(queue.clone()), Some(queue.clone()));
    let mut agent = Arc::new(agent);
    let binding = graph.begin_mutation_run(None, false)?;
    let tools = AgentTools::new(binding.clone(), graph.ontology(), CancellationToken::new());
    for (fts_limit, semantic_limit, limit, alpha, boost) in
        [(15, 25, 2, 0.6, 3.5), (10, 30, 1, 0.3, 2.5)]
    {
        let current = AppConfig::load(&path)?;
        let mut next = current.clone();
        next.chat.fts_limit = fts_limit;
        next.chat.semantic_limit = semantic_limit;
        next.chat.search_limit = limit;
        next.chat.alpha = alpha;
        next.chat.hq_semantic_boost = boost;
        next.chat.rerank = false;
        current.persist_settings(&next)?;
        let saved = HybridSearchConfig::from(&AppConfig::load(&path)?.chat);
        assert_eq!(
            saved,
            HybridSearchConfig {
                fts_limit,
                semantic_limit,
                limit,
                alpha,
                hq_semantic_boost: boost,
                rerank: false
            }
        );
        Arc::make_mut(&mut agent).set_search_config(saved);
        let mut catalog = Vec::new();
        ordinary::install(&mut catalog, &agent, &tools, ordinary::Invocation::Tool);
        for (mode, request, args) in [
            ("fts", saved.words(None), json!({"query":"ferry"})),
            ("semantic", saved.meaning(None), json!({"query":"ferry"})),
            (
                "hybrid",
                saved.best_match(None, None, None),
                json!({"query":"ferry"}),
            ),
            (
                "hybrid",
                saved.best_match(Some(3), Some(0.2), Some(true)),
                json!({"query":"ferry","limit":3,"alpha":0.2,"rerank":true}),
            ),
        ] {
            let panel = request
                .run(
                    &graph,
                    &queue,
                    Some(&queue),
                    "ferry",
                    CancellationToken::new(),
                    SearchCaller::User,
                )
                .await?
                .into_evidence(request.requested, false);
            assert_eq!(panel.hits.len(), request.config.limit);
            if mode == "fts" {
                assert_eq!(panel.hits[0].name, "Customs House");
                assert_eq!(panel.hits[0].matched_chunks.len(), 2);
            }
            if request.config.alpha > 0.0 {
                assert_eq!(
                    panel.coverage.high_quality_semantic.unwrap().limit,
                    semantic_limit
                );
            }
            let name = format!("search_{mode}");
            let tool = catalog.iter().find(|t| t.schema().name == name).unwrap();
            let result = tool
                .execute("read", args.clone(), Default::default(), Arc::new(|_| {}))
                .await?;
            let [rpi_agent::TextContentOrImage::Text(content)] = &result.content[..] else {
                panic!("expected one search result");
            };
            let text = &content.text;
            assert!(
                text.contains(&format!("({} nodes)", panel.hits.len())),
                "{text}"
            );
            for hit in &panel.hits {
                assert!(
                    text.contains(&format!(
                        "[{}] {} (location) [id: {}]",
                        hit.rank, hit.name, hit.id
                    )),
                    "{text}"
                );
            }
            let script = ScriptMacro {
                name: "ferryEvidence".into(),
                description: "Find leads on the missing ferry.".into(),
                params: args.as_object().unwrap().clone(),
                code: format!("return await graph.search({{mode:'{mode}', ...params}});"),
            };
            let (reply, _) = reported(&agent, &script, binding.clone()).await?;
            let mut actual: Value = serde_json::from_str(reply["value"].as_str().unwrap())?;
            let mut expected: Value = serde_json::from_str(&serde_json::to_string(&panel)?)?;
            for page in [&mut actual, &mut expected] {
                page.as_object_mut().unwrap().remove("query_id");
                for hit in page["hits"].as_array_mut().unwrap() {
                    hit.as_object_mut().unwrap().remove("query_id");
                }
            }
            assert_eq!(actual, expected, "{mode}: {args}");
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn resolve_example_distinguishes_misses_candidates_and_failed_search() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let id = ObjectBuilder::location("Mara Vale".into()).add_to_graph(&graph)?;
    for _ in 0..2 {
        ObjectBuilder::location("Wharf".into()).add_to_graph(&graph)?;
    }
    graph.refresh_search(&CancellationToken::new())?;
    let docs = inventory::saved(&graph, "return help('graph.resolve');").await;
    let example = docs["example"].as_str().unwrap();
    let lookup = |name: &str| example.replace("'Mara'", &json!(name).to_string());
    let suggestions = inventory::saved(&graph, example).await;
    assert_eq!(suggestions["exact"]["outcome"], "missing");
    assert_eq!(suggestions["fts"], "applied");
    assert_eq!(suggestions["candidates"][0]["id"], json!(id));
    assert_eq!(suggestions["candidates"][0]["name"], "Mara Vale");
    let unique = inventory::saved(&graph, &lookup("Mara Vale")).await;
    assert_eq!(unique["id"], json!(id));
    let ambiguous = inventory::saved(&graph, &lookup("Wharf")).await;
    assert_eq!(ambiguous["exact"]["outcome"], "ambiguous");
    assert_eq!(
        ambiguous["exact"]["candidates"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(ambiguous["ask"].is_string());
    let empty = inventory::saved(&graph, &lookup("Atlantis")).await;
    assert_eq!(empty["search"], "no matches");
    assert_eq!(empty["fts"], "applied");
    let failed = inventory::saved(&graph, &lookup("OR")).await;
    assert_eq!(failed["fts"], "failed");
    assert!(failed.get("search").is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn search_help_merges_overlaps_by_id_without_losing_query_ranks() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let mut expected = Vec::new();
    for (name, cue) in [
        ("Rhea [Olos]", "Mechanic"),
        ("Rhea [Olos]", "Pilot"),
        ("Rhea Vale", "Pilot"),
    ] {
        let id = ObjectBuilder::custom("actor".into(), name.into())
            .with_description(cue.into())
            .add_to_graph(&graph)?;
        expected.push((id, name, cue));
    }
    graph.refresh_search(&CancellationToken::new())?;
    let docs = inventory::saved(
        &graph,
        "return [help(),help('graph.search'),help('example.search')];",
    )
    .await;
    assert!(docs[0]["graph.search"].is_string());
    assert!(docs[0]["example.search"].is_string());
    let example = inventory::saved(&graph, docs[1]["example"].as_str().unwrap()).await;
    assert_eq!(example["requested"]["mode"], "fts");
    let code = docs[2]["example"].as_str().unwrap();
    let saved = inventory::saved(&graph, code).await;
    assert_eq!(
        saved["queries"][1]["outcomes"]["standard_semantic"]["status"],
        "unavailable"
    );
    let reply = turn(&graph, &graph.begin_mutation_run(None, false)?, code).await;
    assert_eq!(reply["refused"], json!([]), "{reply}");
    let assistant: Value = serde_json::from_str(reply["value"].as_str().unwrap())?;
    for result in [&saved, &assistant] {
        let queries = result["queries"].as_array().unwrap();
        assert_eq!(queries.len(), 3);
        let records = result["records"].as_array().unwrap();
        assert_eq!(records.len(), expected.len());
        for (id, name, cue) in &expected {
            let record = records.iter().find(|row| row["id"] == json!(id)).unwrap();
            assert_eq!(record["name"], *name);
            assert_eq!(record["description"], *cue);
            assert_eq!(record["missing"], false);
            let matches = record["matches"].as_array().unwrap();
            let mut origins = vec![&queries[0]["query_id"]];
            if *name == "Rhea [Olos]" {
                origins.push(&queries[2]["query_id"]);
            }
            assert_eq!(
                matches.iter().map(|m| &m["query_id"]).collect::<Vec<_>>(),
                origins
            );
        }
        assert_ne!(queries[0]["query_id"], queries[1]["query_id"]);
        for (i, mode) in ["fts", "semantic", "hybrid"].into_iter().enumerate() {
            let query = &queries[i];
            assert_eq!(query["requested"]["mode"], mode);
            assert_eq!(query["query"], if i == 2 { "Olos" } else { "Rhea" });
            assert_eq!(query["generation_slot_fallback"], false);
            let mut ranks = records
                .iter()
                .flat_map(|row| row["matches"].as_array().unwrap())
                .filter(|m| m["query_id"] == query["query_id"])
                .map(|m| m["rank"].as_u64().unwrap())
                .collect::<Vec<_>>();
            ranks.sort_unstable();
            assert_eq!(
                ranks,
                (1..=query["coverage"]["nodes"]["count"].as_u64().unwrap()).collect::<Vec<_>>()
            );
        }
    }
    Ok(())
}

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
async fn unavailable_assistant_search_keeps_only_hybrid_keyword_hits() -> anyhow::Result<()> {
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
            results.push(page);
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
            let page = &results[i];
            assert_eq!(page["requested"]["mode"], requested);
            assert_eq!(page["generation_slot_fallback"], false);
            assert_eq!(
                page["outcomes"]["standard_semantic"]["status"],
                "unavailable"
            );
        }
        assert_eq!(
            results[0]["outcomes"]["fts"]["status"],
            "intentionally_skipped"
        );
        assert_eq!(results[0]["hits"], json!([]));
        assert_eq!(results[1]["outcomes"]["fts"]["status"], "applied");
        assert_eq!(results[1]["hits"][0]["id"], json!(id));
        assert_eq!(results[1]["hits"][0]["matched_chunks"][0]["fts_rank"], 0);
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
