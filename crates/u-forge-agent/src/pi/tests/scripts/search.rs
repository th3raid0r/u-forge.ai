use super::*;
use u_forge_core::ObjectBuilder;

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
