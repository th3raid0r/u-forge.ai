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
async fn nested_macros_share_one_limit_across_reads_searches_and_writes() {
    let (graph, _dir) = authoring::world();
    let guardian = graph
        .add_object(ObjectMetadata::new("actor".into(), "Guardian".into()))
        .unwrap();
    let mut host = host(&graph);
    host.macros = [
        script(
            "search",
            r#"
            for (let i = 0; i < 40; i++) await tools.search_fts({query: 'Guardian'});
            for (const name of ['search_semantic', 'search_hybrid', 'edit']) {
                try { await tools[name]({}); } catch {}
            }
            "#,
        ),
        script(
            "inspect",
            r#"
            await macro('search');
            for (let i = 0; i < 915; i++) await graph.read({op:'stats'});
            "#,
        ),
    ]
    .into();
    // 41 reads + 40 searches + 3 refusals + 915 reads leave exactly one call.
    let result = host
        .run(
            format!(
                r#"
                for (let i = 0; i < 40; i++) await graph.related('{guardian}', i);
                await graph.viewpoint({{viewpoint_id: '{guardian}'}});
                await macro('inspect');
                const made = await graph.upsert_node({{name:'Port', object_type:'faction', properties:{{}}}});
                await graph.upsert_edge({{source:'{guardian}', target:made.node_id, edge_type:'member_of'}});
                "#
            ),
            None,
        )
        .await
        .unwrap();
    assert!(
        result["error"].as_str().unwrap().contains("1,000"),
        "{result}"
    );
    assert_eq!(result["refused"], json!([82, 83, 84]));
    assert_eq!(result["committed"].as_array().unwrap().len(), 1);
    assert!(graph.get_all_edges().unwrap().is_empty());
    let report = host.tools.writes.handle(graph).resolve();
    assert!(matches!(report.as_slice(), [
        WriteAttempt { script_call: Some(84), status: WriteStatus::Refused(reason), .. },
        WriteAttempt { script_call: Some(1000), status: WriteStatus::Saved { .. }, .. },
    ] if result["write_refusals"]["84"]["reason"] == *reason));
}

const ENROLL: &str = r#"
    const watch = await graph.upsert_node({
        name: 'Haven Watch', object_type: 'faction', properties: {}
    });
    for (let i = 1; i <= 20; i++) {
        const member = await graph.upsert_node({
            name: 'Crew ' + i, object_type: 'actor', properties: {}
        });
        await graph.upsert_edge({
            source: member.node_id, target: watch.node_id, edge_type: 'member_of'
        });
    }
"#;

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn one_program_creates_a_faction_and_twenty_memberships() {
    let (graph, _dir) = authoring::world();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let code = format!("{ENROLL} return (await graph.related(watch.node_id)).items.length;");
    let result = turn(&graph, &binding, &code).await;
    assert_eq!(result["value"], "20", "{result}");
    assert_eq!(result["refused"], json!([]));
    let commits = result["committed"].as_array().unwrap();
    assert_eq!(commits.len(), 41);
    assert!(commits.iter().all(|c| c["replayed"] == false));
    let watch = graph.find_by_name_only("Haven Watch").unwrap()[0].id;
    let links = graph.get_all_edges().unwrap();
    assert_eq!(links.len(), 20);
    for i in 1..=20 {
        let member = graph.find_by_name_only(&format!("Crew {i}")).unwrap()[0].id;
        assert!(
            links
                .iter()
                .any(|e| e.from == member && e.to == watch && e.edge_type.as_str() == "member_of")
        );
    }
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn worker_limits_are_distinct_from_exceptions_and_keep_commits() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let host = host(&graph);
    for (code, expected) in [
        ("throw Error('RAW_SENTINEL');", "JavaScript failed"),
        ("console.log('RAW_SENTINEL'.repeat(400));", "console"),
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
