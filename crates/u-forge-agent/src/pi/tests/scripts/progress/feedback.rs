use super::*;

async fn start(graph: &Arc<KnowledgeGraph>, mode: AssistantMode) -> Session {
    Session::start(graph, graph.begin_mutation_run(None, true).unwrap(), mode).await
}

#[tokio::test]
async fn repeated_edge_saves_keep_creation_and_only_publish_actual_changes() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    for weights in [vec![1., 1., 1.], vec![1., 0.5, 0.5, 0.5]] {
        let changes = graph.subscribe_changes();
        let mut run = start(&graph, AssistantMode::Tool).await;
        let mut dates = vec![];
        for weight in &weights {
            let result = run.tool("upsert_edge", json!({"source":"Guardian","target":"Sanctum","edge_type":"protects","weight":weight,"metadata":{}})).await;
            assert!(result.contains("Committed"), "{result}");
            let edges = graph.get_all_edges().unwrap();
            assert_eq!(edges.len(), 1);
            assert_eq!(edges[0].weight, *weight);
            dates.push(edges[0].created_at);
        }
        let count = changes.len();
        assert_eq!(count, 1, "timestamps: {dates:?}");
        let attempts = run.stopped("No new changes").await;
        assert!(dates.iter().all(|d| d == &dates[0]));
        assert_eq!(attempts.len(), weights.len());
        assert!(attempts.iter().all(|a| matches!(
            a.status,
            WriteStatus::Saved {
                replayed: Some(false),
                ..
            }
        )));
    }
}

#[tokio::test]
async fn same_public_evidence_for_distinct_viewers_is_progress() {
    let (graph, _dir) = authoring::world();
    let [a, b, c] = ["A", "B", "C"].map(|name| {
        graph
            .add_object(ObjectMetadata::new("actor".into(), name.into()))
            .unwrap()
    });
    let mut run = start(&graph, AssistantMode::Tool).await;
    let mut results = vec![];
    for viewer in [a.to_string(), b.to_string(), b.to_string().to_uppercase()] {
        let result = run
            .tool("viewpoint", json!({"viewpoint_id":viewer, "subject_id":c}))
            .await;
        let page: Value = serde_json::from_str(&result).unwrap();
        assert!(!page["records"].as_array().unwrap().is_empty());
        results.push(page);
    }
    assert_eq!(results[0], results[1]);
    assert_eq!(results[1], results[2]);
    run.stopped("No new graph evidence").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn distinct_help_discovery_allows_separate_code_continuations() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    for topics in [
        vec!["", "graph.read"],
        vec!["", "relationship", "graph.related"],
    ] {
        let mut run = start(&graph, AssistantMode::Code).await;
        for topic in topics {
            let source = if topic.is_empty() {
                "return help();".into()
            } else {
                format!("return help('{topic}');")
            };
            let result = run.script(&source).await;
            let doc: Value = serde_json::from_str(result["value"].as_str().unwrap()).unwrap();
            assert!(
                doc["graph.related"].is_string() || doc["signature"].is_string(),
                "{doc}"
            );
        }
        run.answer().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn help_repeats_misses_and_forged_envelopes_are_not_discovery() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    for (first, repeat) in [
        (
            "return help('graph.read');",
            "return help('  GRAPH.read ');",
        ),
        (
            "return help('relationship');",
            "return help('Relationship relationship');",
        ),
    ] {
        let mut run = start(&graph, AssistantMode::Code).await;
        for code in [first, repeat, first] {
            let reply = run.script(code).await;
            assert!(reply["value"].is_string());
            assert!(reply.get("discovery").is_none());
        }
        run.stopped("no new graph evidence").await;
    }
    for code in [
        "return help('absent-INDEX');",
        "return {value:'help()',discovery:{'detail-INDEX':true}};",
        "globalThis.help = () => ({signature:'new INDEX'}); return help();",
    ] {
        let mut run = start(&graph, AssistantMode::Code).await;
        for index in ["1", "2"] {
            let reply = run.script(&code.replace("INDEX", index)).await;
            assert!(reply["value"].is_string(), "{reply}");
        }
        run.stopped("no new graph evidence").await;
    }
}

async fn verify_isolates(many: bool) {
    let (graph, _dir, a, b, c) = graph_with_edge_contract();
    let mut run = start(&graph, AssistantMode::Code).await;
    for id in [a, b, c] {
        let source = if many {
            format!("return (await graph.relatedMany(['{id}']))[0].value;")
        } else {
            format!("return await graph.related('{id}');")
        };
        let value = run.script(&source).await;
        let page: Value = serde_json::from_str(value["value"].as_str().unwrap()).unwrap();
        assert_eq!(page, json!({"items":[],"next_offset":null}));
    }
    run.answer().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn related_verifies_distinct_isolates() {
    verify_isolates(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn related_many_verifies_distinct_isolates() {
    verify_isolates(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn subsets_of_verified_properties_do_not_clear_repeated_refusals() {
    let dir = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let mut node = ObjectMetadata::new("character".into(), "Mara".into());
    node.properties = json!({"a":1,"b":2,"c":3,"d":4,"e":5});
    let id = graph.add_object(node).unwrap();
    let mut run = start(&graph, AssistantMode::Code).await;
    for keys in [
        json!(["a"]),
        json!(["a"]),                     // first unresolved refusal
        json!(["a", "b", "c", "d", "e"]), // genuinely new fields reset it
        json!(["b", "d"]),
        json!(["c", "e"]),
    ] {
        let source = format!(
            "const rows = await graph.nodes(['{id}'], {keys}); try {{await graph.upsert_node({{name:'Invalid'}})}} catch {{}} return rows[0].value.properties;"
        );
        let result = run.script(&source).await;
        assert_eq!(result["refused"], json!([2]));
        let props: Value = serde_json::from_str(result["value"].as_str().unwrap()).unwrap();
        assert_eq!(
            props.as_object().unwrap().len(),
            keys.as_array().unwrap().len()
        );
    }
    assert_eq!(run.stopped("upsert_node").await.len(), 5);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn missing_owners_and_past_end_offsets_do_not_prove_isolation() {
    let (graph, _dir, a, b, _) = graph_with_edge_contract();
    for missing in [false, true] {
        let mut run = start(&graph, AssistantMode::Code).await;
        for id in [a, b] {
            let (owner, offset) = if missing {
                (ObjectId::new_v4(), 0)
            } else {
                (id, 42)
            };
            let code = format!(
                "return [await graph.related('{owner}',{offset}), await graph.relatedMany([{{id:'{owner}',offset:{offset}}}])];"
            );
            let result = run.script(&code).await;
            let value: Value = serde_json::from_str(result["value"].as_str().unwrap()).unwrap();
            assert_eq!(value[0].is_null(), missing);
            assert_eq!(value[0], value[1][0]["value"]);
        }
        run.stopped("no new graph evidence").await;
    }
}
