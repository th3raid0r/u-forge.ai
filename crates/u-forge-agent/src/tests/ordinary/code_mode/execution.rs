//! Real helper and graph, no inference. See `make test-rig-code-mode`.
mod comparison;
use super::*;
use crate::{ScriptMacro, stream::AgentTools, tools::code_mode::CodeMode};

fn host(graph: &Arc<KnowledgeGraph>) -> CodeMode {
    let agent = script_agent("http://127.0.0.1:1/v1", graph.clone());
    let tools = AgentTools::new(
        graph.begin_mutation_run(None, true).unwrap(),
        graph.ontology(),
        CancellationToken::new(),
    );
    agent.code_host(agent.worker.as_ref().unwrap(), &tools)
}

fn script(name: &str, code: &str) -> ScriptMacro {
    ScriptMacro {
        name: name.into(),
        description: name.into(),
        params: Default::default(),
        code: code.into(),
    }
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn utf8_source_limit_applies_to_each_body() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let mut host = host(&graph);
    let code = format!("return 42;//{}", "é".repeat(32_762));
    assert_eq!(code.len(), 64 * 1024);
    let over = format!(" {code}");
    host.macros = [script("exact", &code), script("over", &over)].into();
    for params in [None, Some(Default::default())] {
        let result = host.run(code.clone(), params.clone()).await.unwrap();
        assert_eq!(result["value"], "42");
        let error = host.run(over.clone(), params).await.unwrap_err();
        assert!(error.to_string().contains("65536"), "{error}");
    }
    let result = host
        .run(
            "try { await macro('over'); } catch { return await macro('exact'); }".into(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(result["value"], "42");
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn nested_search_and_mutation_attempts_share_one_allowance_but_paging_does_not() {
    let (graph, _dir) = authoring::world();
    let guardian = graph
        .add_object(ObjectMetadata::new("actor".into(), "Guardian".into()))
        .unwrap();
    let mut host = host(&graph);
    host.macros = [script(
        "search",
        r#"
        for (let i = 0; i < 28; i++) await tools.search_fts({query: 'Guardian'});
        for (const name of ['search_semantic', 'search_hybrid', 'edit']) {
            try { await tools[name]({}); } catch {}
        }
        "#,
    )]
    .into();
    let result = host
        .run(
            format!(
                r#"
                for (let i = 0; i < 40; i++) await graph.related('{guardian}', i);
                await graph.viewpoint({{viewpoint_id: '{guardian}'}});
                await macro('search');
                const made = await graph.upsert_node({{name:'Port', object_type:'faction', properties:{{}}}});
                try {{ await graph.upsert_edge({{source:'{guardian}', target:made.node_id, edge_type:'member_of'}}); }} catch {{}}
                try {{ await tools.search_fts({{query:'Guardian'}}); }} catch {{}}
                return (await graph.node(made.node_id)).name;
                "#
            ),
            None,
        )
        .await
        .unwrap();
    assert_eq!(result["value"], "Port", "{result}");
    assert_eq!(result["refused"], json!([70, 71, 72, 74, 75]));
    assert_eq!(result["committed"].as_array().unwrap().len(), 1);
    assert!(graph.get_all_edges().unwrap().is_empty());
    let report = host.tools.writes.handle(graph).resolve();
    assert!(matches!(report.as_slice(), [
        WriteAttempt { script_call: Some(72), status: WriteStatus::Refused(_), .. },
        WriteAttempt { script_call: Some(73), status: WriteStatus::Saved { .. }, .. },
        WriteAttempt { script_call: Some(74), status: WriteStatus::Refused(reason), .. },
    ] if reason.contains("32") && result["write_refusals"]["74"]["reason"] == *reason));
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn ninth_write_across_nested_macros_keeps_eight_receipts() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let mut host = host(&graph);
    host.macros = [script(
        "add",
        "return graph.upsert_node({name:params.name, object_type:'location', properties:{description:'Harbor'}});",
    )]
    .into();
    let result = host
        .run(
            "for (let i=1; i<=9; i++) await macro('add', {name:'Port '+i});".into(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(result["refused"], json!([9]));
    assert_eq!(result["committed"].as_array().unwrap().len(), 8);
    assert!(result["error"].as_str().unwrap().contains("8"), "{result}");
    assert!(graph.find_by_name_only("Port 9").unwrap().is_empty());
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn worker_limits_are_distinct_from_exceptions_and_keep_commits() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let host = host(&graph);
    for (code, expected) in [
        ("throw Error('RAW_SENTINEL');", "JavaScript failed"),
        ("console.log('RAW_SENTINEL'.repeat(400));", "console"),
        (
            "for (let i=0; i<33; i++) await tools.search_fts({query:'Guardian'});",
            "32 search",
        ),
    ] {
        let result = host.run(code.into(), None).await.unwrap();
        let error = result["error"].as_str().unwrap();
        assert!(
            error.contains(expected) && !error.contains("frame"),
            "{result}"
        );
        assert!(!result.to_string().contains("RAW_SENTINEL"));
    }
    // Under the JS heap limit, over the wire limit once escaped as JSON.
    let code = format!("{CREATE} return String.fromCharCode(1).repeat(1500000);");
    let result = host.run(code, None).await.unwrap();
    assert!(
        result["error"].as_str().unwrap().contains("8 MiB frame"),
        "{result}"
    );
    let port = graph.find_by_name_only("Port").unwrap()[0].id;
    assert_eq!(result["committed"][0]["node_id"], json!(port));
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn stop_after_long_loop_then_replay_at_call_limit_preserves_receipt() {
    timeout(WAIT, async {
        let (graph, _dir, ..) = graph_with_edge_contract();
        let binding = graph.begin_mutation_run(None, true).unwrap();
        let mut events = graph.subscribe_changes();
        let code = format!("for (let i=0; i<999; i++) await graph.read({{op:'stats'}}); {CREATE}");
        let (run, _, report, _) = begin(
            graph.clone(),
            binding.clone(),
            &format!("{code} for (;;) {{}}"),
            false,
        )
        .await;
        events.recv().await.unwrap();
        run.cancellation.cancel();
        assert!(run.completion.await.is_err());
        let report = report.resolve();
        let [
            WriteAttempt {
                script_call: Some(1000),
                status: WriteStatus::Saved { operation_id, .. },
                ..
            },
        ] = report.as_slice()
        else {
            panic!("lost committed write: {report:?}")
        };
        let result = turn(
            &graph,
            &binding,
            &format!("{code} await graph.resolve('Port');"),
        )
        .await;
        assert_eq!(result["committed"][0]["operation_id"], *operation_id);
        assert_eq!(result["committed"][0]["replayed"], true);
        assert!(
            result["error"].as_str().unwrap().contains("1,000"),
            "{result}"
        );
        assert!(events.try_recv().is_err());
    })
    .await
    .unwrap();
}
