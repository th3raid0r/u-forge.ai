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
async fn positional_viewpoint_reaches_the_host_even_when_caught() {
    let (graph, _dir) = authoring::world();
    let actor = |name: &str| {
        graph
            .add_object(ObjectMetadata::new("actor".into(), name.into()))
            .unwrap()
    };
    let (viewer, subject) = (actor("Guardian"), actor("Visitor"));
    let binding = graph.begin_mutation_run(None, false).unwrap();
    let call = format!("await graph.viewpoint('{viewer}','{subject}')");
    let caught = turn(
        &graph,
        &binding,
        &format!("try {{ {call}; }} catch {{}} return 42;"),
    )
    .await;
    let failed = turn(&graph, &binding, &call).await;
    assert_eq!(caught["value"], "42", "{caught} / {failed}");
    assert_eq!(caught["refused"], json!([1]), "{caught} / {failed}");
    assert_eq!(failed["refused"], json!([1]), "{failed}");
    let error = failed["error"].as_str().unwrap();
    assert!(
        error.contains("call 1 was refused")
            && error.contains("graph.viewpoint({viewpoint_id:")
            && error.contains("subject_id:"),
        "{error}"
    );
    let valid = format!(
        "return await graph.viewpoint({{viewpoint_id:'{viewer}',subject_id:'{subject}'}});"
    );
    let result = turn(&graph, &binding, &valid).await;
    let page = graph.viewpoint(Some(viewer), Some(subject), 0, 16).unwrap();
    assert!(!page.records.is_empty());
    assert_eq!(result["refused"], json!([]), "{result}");
    assert_eq!(
        serde_json::from_str::<Value>(result["value"].as_str().unwrap()).unwrap(),
        json!(page)
    );
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn saved_worker_retains_writes_after_fail_fast() -> anyhow::Result<()> {
    for caught in [true, false] {
        crate::tests::saved_writes::fail_fast(caught, || {
            let (graph, dir) = authoring::world();
            Ok((dir, script_agent("http://127.0.0.1:1/v1", graph)))
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn saved_worker_debug_and_non_json_results() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let host = host(&graph);
    for (code, expected) in [
        (
            "console.debug('stats'); return (await graph.read({op:'stats'})).nodes;",
            graph.get_stats().unwrap().node_count.to_string(),
        ),
        ("return undefined;", String::new()),
        ("return Symbol('missing');", "Symbol(missing)".into()),
    ] {
        let result = host
            .run(code.into(), Some(Default::default()))
            .await
            .unwrap();
        assert_eq!(result["value"], expected, "{result}");
    }
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn both_compact_id_macros_return_the_same_uuid_on_the_worker() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let host = host(&graph);
    for script in crate::tests::uuid_macros() {
        let result = host.run(script.code, Some(script.params)).await.unwrap();
        assert_eq!(result["value"], "7606784d717244e0996ebebdb640227b");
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

fn enroll_and_count() -> String {
    format!("{ENROLL} return (await graph.related(watch.node_id)).items.length;")
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn one_program_creates_a_faction_and_twenty_memberships() {
    let (graph, _dir) = authoring::world();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let (result, report) = reported_turn(&graph, &binding, &enroll_and_count()).await;
    assert_eq!(result["value"], "20", "{result}");
    assert_eq!(result["refused"], json!([]));
    assert_faction_receipts(&result, &report, false);
    assert_eq!(graph.get_all_objects().unwrap().len(), 21);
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

fn assert_faction_receipts(result: &Value, report: &[WriteAttempt], replayed: bool) {
    let commits = result["committed"].as_array().unwrap();
    assert_eq!(commits.len(), 41);
    assert_eq!(report.len(), commits.len());
    for (attempt, commit) in report.iter().zip(commits) {
        let WriteStatus::Saved {
            operation_id,
            node,
            edges,
            ..
        } = &attempt.status
        else {
            panic!("lost committed write: {attempt:?}");
        };
        assert_eq!(commit["operation_id"], *operation_id);
        assert_eq!(commit["node_id"], json!(node));
        assert_eq!(commit["edges"], json!(edges));
        assert_eq!(commit["replayed"], replayed);
    }
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn receipt_pressure_stops_the_continuation_without_losing_commits() {
    timeout(WAIT, async {
        let (graph, _dir) = authoring::world();
        let binding = graph.begin_mutation_run(None, true).unwrap();
        let mut params = AgentParams {
            assistant_mode: AssistantMode::Code,
            max_tokens: Some(1024),
            ..Default::default()
        };
        params.budget.context_tokens = 4096;
        let (mut run, _listener, report, _) =
            begin_with_params(graph, binding, &enroll_and_count(), params).await;
        let Some(ChatEvent::ToolResult { content, .. }) = run.events.recv().await else {
            panic!("missing script result")
        };
        let result: Value = serde_json::from_str(&content).unwrap();
        assert_eq!(result["value"], "20", "{result}");
        let Err(ChatRunError::ContextOverflow { diagnostics, .. }) = run.completion.await else {
            panic!("expected a context stop before the second model call")
        };
        assert_eq!(diagnostics.model_calls, 1);
        assert_eq!(
            diagnostics.tool_output_tokens,
            crate::budget::count_tokens(&content)
        );
        assert_faction_receipts(&result, &report.resolve(), false);
        eprintln!(
            "Count and 41 receipts: {} bytes, {} estimated tool output tokens",
            content.len(),
            diagnostics.tool_output_tokens
        );
    })
    .await
    .unwrap();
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
async fn stop_then_replay_at_call_limit_preserves_all_receipts_and_refusals() {
    timeout(WAIT, async {
        let (graph, _dir) = authoring::world();
        let binding = graph.begin_mutation_run(None, true).unwrap();
        let mut events = graph.subscribe_changes();
        // Leave room for a caught refusal and all 41 writes, but no more calls.
        let code = format!(
            r#"
            for (let i = 0; i < 958; i++) await graph.read({{op:'stats'}});
            try {{
                await graph.upsert_edge({{
                    source: 'Missing', target: 'Haven Watch', edge_type: 'member_of'
                }});
            }} catch {{}}
            {ENROLL}
            "#
        );
        let (run, _listener, report, _) = begin(
            graph.clone(),
            binding.clone(),
            &format!("{code} for (;;) {{}}"),
            AssistantMode::Hybrid,
        )
        .await;
        for _ in 0..41 {
            events.recv().await.unwrap();
        }
        run.cancellation.cancel();
        assert!(matches!(
            run.completion.await,
            Err(ChatRunError::Interrupted(InferenceError::Cancelled))
        ));
        let report = report.resolve();
        let [
            WriteAttempt {
                script_call: Some(959),
                operation: WriteOperation::UpsertEdge,
                status: WriteStatus::Refused(reason),
            },
            saved @ ..,
        ] = report.as_slice()
        else {
            panic!("lost write refusal: {report:?}")
        };
        assert_eq!(saved.last().unwrap().script_call, Some(1000));

        let result = turn(
            &graph,
            &binding,
            &format!("{code} await graph.resolve('Haven Watch');"),
        )
        .await;
        assert!(
            result["error"].as_str().unwrap().contains("1,000"),
            "{result}"
        );
        assert_eq!(result["refused"], json!([959]));
        assert_eq!(result["write_refusals"]["959"]["operation"], "upsert_edge");
        assert_eq!(result["write_refusals"]["959"]["reason"], *reason);
        assert_faction_receipts(&result, saved, true);
        assert_eq!(graph.get_all_objects().unwrap().len(), 21);
        assert_eq!(graph.get_all_edges().unwrap().len(), 20);
        assert!(events.is_empty());
    })
    .await
    .unwrap();
}
