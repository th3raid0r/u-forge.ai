//! Native Pi script execution limits and mutation delivery, without inference.
mod comparison;
use super::*;
use crate::{ScriptMacro, tests::saved_writes::reported};

fn script(name: &str, code: &str) -> ScriptMacro {
    ScriptMacro {
        name: name.into(),
        description: name.into(),
        params: Default::default(),
        code: code.into(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn positional_viewpoint_gives_guidance_without_a_host_call() {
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
    assert_eq!(caught["refused"], json!([]), "{caught} / {failed}");
    assert_eq!(failed["refused"], json!([]), "{failed}");
    let error = failed["error"].as_str().unwrap();
    assert!(
        error.contains("graph.viewpoint({viewpoint_id:") && error.contains("subject_id:"),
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn utf8_source_limit_applies_to_each_body() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let mut agent = GraphAgent::graph_only(graph.clone()).unwrap();
    let code = format!("return 42;//{}", "é".repeat(32_762));
    assert_eq!(code.len(), 64 * 1024);
    let over = format!(" {code}");
    agent.set_macros([script("exact", &code), script("over", &over)].into());
    let agent = Arc::new(agent);
    let binding = graph.begin_mutation_run(None, false).unwrap();
    assert_eq!(turn(&graph, &binding, &code).await["value"], "42");
    let (mut run, _, report, _) =
        begin(graph.clone(), binding.clone(), &over, AssistantMode::Code).await;
    let Some(ChatEvent::ToolResult { content, .. }) = run.events.recv().await else {
        panic!("missing native validation error")
    };
    assert!(content.contains("65536"), "{content}");
    run.cancellation.cancel();
    assert!(run.completion.await.is_err());
    assert!(!report.has_attempts());

    for source in [
        &code[..],
        "try { await macro('over'); } catch { return await macro('exact'); }",
    ] {
        let (result, _) = reported(&agent, &script("outer", source), binding.clone())
            .await
            .unwrap();
        assert_eq!(result["value"], "42", "{result}");
    }
    let tools = crate::stream::AgentTools::new(binding, graph.ontology(), Default::default());
    let error = crate::pi::saved::run(
        crate::pi::code_plugin().unwrap(),
        &agent,
        &tools,
        script("over", &over),
    )
    .await
    .unwrap_err();
    assert!(error.to_string().contains("64 KiB"), "{error}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn nested_macros_share_one_limit_across_reads_searches_and_writes() {
    let (graph, _dir) = authoring::world();
    let guardian = graph
        .add_object(ObjectMetadata::new("actor".into(), "Guardian".into()))
        .unwrap();
    let mut host = GraphAgent::graph_only(graph.clone()).unwrap();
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
            for (let i = 0; i < 42; i++) await graph.read({op:'stats'});
            "#,
        ),
    ]
    .into();
    // The library snapshot plus 41 reads, 40 searches, 3 refusals and
    // 42 reads leave exactly one of the 128 native starts for a write.
    let code = format!(
        r#"
                for (let i = 0; i < 40; i++) await graph.related('{guardian}', i);
                await graph.viewpoint({{viewpoint_id: '{guardian}'}});
                await macro('inspect');
                const made = await graph.upsert_node({{name:'Port', object_type:'faction', properties:{{}}}});
                await graph.upsert_edge({{source:'{guardian}', target:made.node_id, edge_type:'member_of'}});
                "#
    );
    let (result, report) = reported(
        &Arc::new(host),
        &script("mixed", &code),
        graph.begin_mutation_run(None, true).unwrap(),
    )
    .await
    .unwrap();
    assert!(
        result["error"]
            .as_str()
            .unwrap()
            .contains("tool call budget exceeded"),
        "{result}"
    );
    assert_eq!(result["refused"], json!([82, 83, 84]));
    assert_eq!(result["committed"].as_array().unwrap().len(), 1);
    assert!(graph.get_all_edges().unwrap().is_empty());
    assert!(matches!(report.as_slice(), [
        WriteAttempt { script_call: Some(84), status: WriteStatus::Refused(reason), .. },
        WriteAttempt { script_call: Some(127), status: WriteStatus::Saved { .. }, .. },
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn native_limits_are_distinct_from_exceptions_and_keep_commits() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let agent = Arc::new(GraphAgent::graph_only(graph.clone()).unwrap());
    let binding = graph.begin_mutation_run(None, true).unwrap();
    for (code, expected) in [
        ("throw Error('bad input');", "bad input"),
        (
            "console.log('RAW_SENTINEL'.repeat(6000));",
            "log budget exceeded",
        ),
    ] {
        let (result, _) = reported(&agent, &script("limits", code), binding.clone())
            .await
            .unwrap();
        assert!(
            result["error"].as_str().unwrap().contains(expected),
            "{result}"
        );
        assert!(!result.to_string().contains("RAW_SENTINEL"));
    }
    // Escaped JSON exceeds the native 1 MiB limit even though the source value fits.
    let code = format!("{CREATE} return String.fromCharCode(1).repeat(200000);");
    let (result, report) = reported(&agent, &script("large", &code), binding)
        .await
        .unwrap();
    assert!(
        result["error"].as_str().unwrap().contains("1 MiB"),
        "{result}"
    );
    let port = graph.find_by_name_only("Port").unwrap()[0].id;
    assert_eq!(result["committed"][0]["node_id"], json!(port));
    assert_eq!(report.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn stop_then_replay_at_call_limit_preserves_all_receipts_and_refusals() {
    timeout(WAIT, async {
        let (graph, _dir) = authoring::world();
        let binding = graph.begin_mutation_run(None, true).unwrap();
        let mut events = graph.subscribe_changes();
        // Leave room for a caught refusal and all 41 writes, but no more calls.
        let code = format!(
            r#"
            for (let i = 0; i < 85; i++) await graph.read({{op:'stats'}});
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
                script_call: Some(86),
                operation: WriteOperation::UpsertEdge,
                status: WriteStatus::Refused(reason),
            },
            saved @ ..,
        ] = report.as_slice()
        else {
            panic!("lost write refusal: {report:?}")
        };
        assert_eq!(saved.last().unwrap().script_call, Some(127));

        let result = turn(
            &graph,
            &binding,
            &format!("{code} await graph.resolve('Haven Watch');"),
        )
        .await;
        assert!(
            result["error"]
                .as_str()
                .unwrap()
                .contains("tool call budget exceeded"),
            "{result}"
        );
        assert_eq!(result["refused"], json!([86]));
        assert_eq!(result["write_refusals"]["86"]["operation"], "upsert_edge");
        assert_eq!(result["write_refusals"]["86"]["reason"], *reason);
        assert_faction_receipts(&result, saved, true);
        assert_eq!(graph.get_all_objects().unwrap().len(), 21);
        assert_eq!(graph.get_all_edges().unwrap().len(), 20);
        assert!(events.is_empty());
    })
    .await
    .unwrap();
}
