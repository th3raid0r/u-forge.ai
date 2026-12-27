use super::*;

// Exercise the saved-program entry point, with no model, search or supplied IDs.
async fn saved(graph: &Arc<KnowledgeGraph>, code: &str) -> Value {
    let agent = script_agent("http://127.0.0.1:1/v1", graph.clone());
    let mut run = agent.start_macro(
        ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
        graph.begin_mutation_run(None, false).unwrap(),
        crate::ScriptMacro {
            name: "discover".into(),
            description: String::new(),
            params: Default::default(),
            code: code.into(),
        },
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
    serde_json::from_str(
        result["value"]
            .as_str()
            .unwrap_or_else(|| panic!("{content}")),
    )
    .unwrap()
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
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
    Ok(())
}
