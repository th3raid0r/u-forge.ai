use super::*;

// Exercise the saved-program entry point, with no model, search or supplied IDs.
pub(super) async fn saved(graph: &Arc<KnowledgeGraph>, code: &str) -> Value {
    saved_result(graph, code).await.0
}

pub(super) async fn saved_result(graph: &Arc<KnowledgeGraph>, code: &str) -> (Value, String) {
    run_saved_result(
        graph,
        crate::ScriptMacro {
            name: "discover".into(),
            description: String::new(),
            params: Default::default(),
            code: code.into(),
        },
    )
    .await
}

pub(super) async fn run_saved(graph: &Arc<KnowledgeGraph>, script: crate::ScriptMacro) -> Value {
    run_saved_result(graph, script).await.0
}

async fn run_saved_result(
    graph: &Arc<KnowledgeGraph>,
    script: crate::ScriptMacro,
) -> (Value, String) {
    let agent = Arc::new(GraphAgent::graph_only(graph.clone()).unwrap());
    let mut run = agent.start_macro(
        ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
        graph.begin_mutation_run(None, false).unwrap(),
        script,
    );
    assert!(matches!(
        run.events.recv().await,
        Some(ChatEvent::ToolCallStart { .. })
    ));
    let Some(ChatEvent::ToolResult { content, .. }) = run.events.recv().await else {
        panic!("missing scan result")
    };
    assert_eq!(run.completion.await.unwrap(), None);
    let result: Value = serde_json::from_str(&content).unwrap();
    assert_eq!(result["refused"], json!([]), "{result}");
    let value = result["value"]
        .as_str()
        .unwrap_or_else(|| panic!("{content}"));
    (serde_json::from_str(value).unwrap(), content)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn inventory_discovers_every_gm_identity_without_seeds_or_changing_viewpoint()
-> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    assert_eq!(graph.get_all_edges()?.len(), 40);
    let mut expected = graph.get_all_objects()?;
    assert_eq!(expected.len(), 41);
    expected.sort_by_key(|row| row.id.0);
    let found = saved(
        &graph,
        r#"
        const first = await graph.inventory();
        const last = await graph.read({op:'inventory', cursor:first.next_cursor});
        const rows = [...first.items, ...last.items];
        const viewer = rows.find(r => r.name === 'Lantern A');
        const hidden = rows.find(r => r.name === 'Hidden isolate');
        const view = await graph.viewpoint({viewpoint_id:viewer.id, subject_id:hidden.id});
        return {rows, sizes:[first.items.length,last.items.length], end:last.next_cursor, view};
    "#,
    )
    .await;
    assert_eq!(found["sizes"], json!([32, 9]));
    assert_eq!(found["end"], Value::Null);
    assert_eq!(found["view"]["records"], json!([]));
    let rows: Vec<_> = expected
        .iter()
        .map(|n| json!({"id":n.id,"name":n.name,"object_type":n.object_type}))
        .collect();
    assert_eq!(found["rows"], json!(rows));
    let help = saved(&graph, "return help('graph.inventory');").await;
    let sample = saved(&graph, help["example"].as_str().unwrap()).await;
    assert_eq!(sample, json!({"sample":rows[..3].to_vec(),"more":true}));
    let help = saved(&graph, "return help('graph.inventoryPages');").await;
    let scan = saved(&graph, help["example"].as_str().unwrap()).await;
    assert_eq!(scan, json!({"actors":40,"exhaustive":true}));
    let help = saved(&graph, "return help('graph.relatedManyPages');").await;
    let batch = saved(&graph, help["example"].as_str().unwrap()).await;
    assert_eq!(batch["status"]["complete"], true);
    assert_eq!(batch["finished"].as_array().unwrap().len(), 3);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn relationship_pages_stop_on_request_without_claiming_exhaustion() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    let example = saved(&graph, "return help('graph.relatedPages');").await;
    let code = example["example"]
        .as_str()
        .unwrap()
        .replace("Rhea Olos", "Admiral");
    assert_eq!(
        saved(&graph, &code).await,
        json!({"outgoing":35,"complete":true})
    );
    let interrupted = format!(
        "const read = graph.related;
         graph.related = (id, offset) => {{
           if (offset) throw Error('interrupted');
           return read(id, offset);
         }};
         {code}"
    );
    assert_eq!(
        saved(&graph, &interrupted).await,
        json!({"outgoing":32,"complete":false,"reason":"Error: interrupted"})
    );
    let result = saved(
        &graph,
        r#"
        const hub = await graph.resolve('Admiral');
        const read = graph.related, calls = [];
        graph.related = (id, offset) => { calls.push(offset); return read(id, offset); };
        const first = await graph.relatedPages(hub, async () => false);
        const sizes = [];
        const all = await graph.relatedPages(hub, page => sizes.push(page.items.length));
        return {first, all, calls, sizes};
        "#,
    )
    .await;
    assert_eq!(
        result,
        json!({"first":false,"all":true,"calls":[0,0,32],"sizes":[32,3]})
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn visitors_see_empty_and_exact_boundary_pages_once() -> anyhow::Result<()> {
    use u_forge_core::{Edge, EdgeEdit, EdgeType, ObjectBuilder};

    let dir = TempDir::new()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let sizes = r#"
        const sizes = [];
        const complete = await graph.inventoryPages(page => sizes.push(page.items.length));
        return {sizes, complete};
    "#;
    assert_eq!(
        saved(&graph, sizes).await,
        json!({"sizes":[0],"complete":true})
    );
    let mut ids = vec![];
    for i in 0..32 {
        ids.push(ObjectBuilder::custom("actor".into(), format!("Actor {i}")).add_to_graph(&graph)?);
    }
    assert_eq!(
        saved(&graph, sizes).await,
        json!({"sizes":[32],"complete":true})
    );
    let mut edit = graph.begin_patch(ids[0])?;
    for &id in &ids {
        edit.edges
            .push(EdgeEdit::Put(Edge::new(ids[0], id, EdgeType::new("knows"))));
    }
    graph.commit_edit(&edit, &CancellationToken::new())?;
    let result = saved(
        &graph,
        r#"
        const sizes = [];
        for (const name of ['Actor 0', 'Actor 1']) {
          const actor = await graph.resolve(name);
          await graph.relatedPages(actor, page => sizes.push(page.items.length));
        }
        return sizes;
        "#,
    )
    .await;
    assert_eq!(result, json!([32, 1]));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn page_errors_and_an_inventory_stop_do_not_look_like_exhaustion() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    let result = saved(
        &graph,
        r#"
        const hub = await graph.resolve('Admiral');
        const empty = await graph.resolve('Hidden isolate');
        const sizes = [];
        await graph.relatedPages(empty, page => sizes.push(page.items.length));
        const errors = [];
        async function check(run) {
          try { await run(); } catch (error) { errors.push(error.message); }
        }
        const visit = () => {};
        await check(() => graph.relatedPages('00000000-0000-0000-0000-000000000000', visit));
        const related = graph.related;
        graph.related = async (id, offset) => {
          const page = await related(id, offset);
          if (offset) page.next_offset = offset;
          return page;
        };
        await check(() => graph.relatedPages(hub, visit));
        const read = graph.inventory;
        let calls = 0;
        graph.inventory = cursor => { calls++; return read(cursor); };
        const stopped = await graph.inventoryPages(async () => false);
        graph.inventory = async cursor => {
          const page = await read(cursor);
          if (cursor) page.next_cursor = cursor;
          return page;
        };
        await check(() => graph.inventoryPages(visit));
        // Mutation during the final visitor would escape a cursor-only check.
        let visitedLast = false;
        graph.inventory = async cursor => {
          const page = await read(cursor);
          if (visitedLast) page.revision = 'changed';
          return page;
        };
        await check(() => graph.inventoryPages(page => { visitedLast = !page.next_cursor; }));
        return {sizes, stopped, calls, errors};
        "#,
    )
    .await;
    assert_eq!(
        result,
        json!({"sizes":[0], "stopped":false, "calls":1, "errors":[
            "Missing relationship owner", "Invalid or repeated relationship offset",
            "Invalid or repeated inventory cursor", "Inventory changed"
        ]})
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn coverage_example_separates_enumeration_reads_and_complete_scores() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    let example = saved(&graph, "return help('example.coverage');").await;
    let code = example["example"].as_str().unwrap();
    let report = saved(&graph, code).await;
    // The five Lantern links contribute 9 incidences (the self-link only
    // once), and the separate Admiral component contributes 70.
    assert_eq!(
        report,
        json!({
            "scope":"GM: all nodes; score actors", "enumerated":41, "read":41, "eligible":40,
            "scored":40, "incidentTotal":79, "exhaustive":true, "complete":true,
            "omitted":{"missing":0,"readFailed":0,"notActor":1,"linksIncomplete":0}
        })
    );

    // Simulate a vanished isolate and an interrupted second neighborhood
    // page. Keep the other 38 complete scores, not 32 partial Admiral links.
    let partial = saved(
        &graph,
        &format!(
            r#"
        const nodeRead = graph.node, edges = graph.related;
        graph.node = row => row.name === 'Hidden isolate' ? null : nodeRead(row);
        graph.related = (node, offset) => {{
          if (offset) throw new Error('interrupted');
          return edges(node, offset);
        }};
        {code}
    "#
        ),
    )
    .await;
    assert_eq!(partial["enumerated"], 41);
    assert_eq!(partial["read"], 40);
    assert_eq!(partial["eligible"], 39);
    assert_eq!(partial["scored"], 38);
    assert_eq!(partial["incidentTotal"], 44);
    assert_eq!(partial["omitted"]["missing"], 1);
    assert_eq!(partial["omitted"]["linksIncomplete"], 1);
    assert_eq!(partial["exhaustive"], true);
    assert_eq!(partial["complete"], false);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn coverage_example_requires_restart_on_interruption_or_edit() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    let example = saved(&graph, "return help('example.coverage');").await;
    let code = example["example"].as_str().unwrap();
    let interrupted = saved(
        &graph,
        &format!(
            r#"
        const fetch = graph.inventory;
        graph.inventory = cursor => {{
          if (cursor) throw new Error('interrupted');
          return fetch(cursor);
        }};
        {code}
    "#
        ),
    )
    .await;
    assert_eq!(interrupted["enumerated"], 32);
    assert_eq!(interrupted["exhaustive"], false);
    assert_eq!(interrupted["complete"], false);
    assert!(interrupted["restart"].is_string());

    // Commit an actual edit between pages. The host refuses the stale
    // continuation; the example must not turn the refusal into exhaustion.
    let binding = graph.begin_mutation_run(None, true)?;
    let result = turn(
        &graph,
        &binding,
        &format!(
            r#"
        const fetch = graph.inventory;
        graph.inventory = async cursor => {{
          if (cursor) await graph.upsert_node({{name:'Arrival',object_type:'actor'}});
          return fetch(cursor);
        }};
        {code}
    "#
        ),
    )
    .await;
    assert_eq!(result["committed"].as_array().unwrap().len(), 1, "{result}");
    assert_eq!(result["refused"].as_array().unwrap().len(), 1, "{result}");
    let changed: Value = serde_json::from_str(result["value"].as_str().unwrap())?;
    assert_eq!(changed, interrupted);
    Ok(())
}
