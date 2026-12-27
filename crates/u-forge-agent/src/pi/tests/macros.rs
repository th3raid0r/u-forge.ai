use super::*;
use crate::{GraphAgent, ScriptMacro};
use u_forge_core::{
    KnowledgeGraph, SchemaIngestion,
    ingest::pipeline,
    lemonade::{ChatEvent, ChatRunContext},
    queue::InferenceQueueBuilder,
};

fn embedded(graph: Arc<KnowledgeGraph>) -> Result<GraphAgent> {
    let mut agent = GraphAgent::new(
        "http://127.0.0.1:1/v1",
        graph,
        Arc::new(InferenceQueueBuilder::new().build()),
        None,
        "",
    )?;
    agent.worker = None;
    agent.macro_plugin = Some(native()?);
    Ok(agent)
}

async fn saved(agent: &Arc<GraphAgent>, script: &ScriptMacro) -> Result<Value> {
    let mut run = agent.clone().start_macro(
        ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
        agent.graph.begin_mutation_run(None, false)?,
        script.clone(),
    );
    let Some(ChatEvent::ToolCallStart {
        internal_id,
        name,
        args_display,
    }) = run.events.recv().await
    else {
        anyhow::bail!("missing macro start");
    };
    assert_eq!(name, "run_js");
    assert_eq!(internal_id, script.name);
    assert_eq!(
        serde_json::from_str::<Value>(&args_display)?,
        json!({"code":script.code,"params":script.params})
    );
    let Some(ChatEvent::ToolResult {
        internal_id,
        content,
    }) = run.events.recv().await
    else {
        anyhow::bail!("missing macro result: {:?}", run.completion.await);
    };
    assert_eq!(internal_id, script.name);
    assert_eq!(run.completion.await.unwrap(), None);
    assert!(run.events.recv().await.is_none());
    Ok(serde_json::from_str(&content)?)
}

async fn value(agent: &Arc<GraphAgent>, script: &ScriptMacro) -> Result<Value> {
    let reply = saved(agent, script).await?;
    let text = reply["value"]
        .as_str()
        .with_context(|| format!("macro failed: {reply}"))?;
    Ok(serde_json::from_str(text)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn asterion_saved_brief_nested_helpers_and_projected_speech() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let bundle = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults/example_data/asterion");
    let rules = SchemaIngestion::load_import_directory(&bundle.join("ontology"))?;
    let preview = graph.preview_imported_schemas(rules)?;
    let (_, stats) = pipeline::create_world(
        &graph,
        &preview,
        Some(&bundle.join("manifest.json")),
        &Default::default(),
    )
    .await?;
    stats?.context("Asterion not imported")?;
    let rhea = graph.find_exact("Rhea Olos", 0)?.candidates.items[0].id;
    let bren = graph.find_exact("Bren Kada", 0)?.candidates.items[0].id;
    let agent = Arc::new(embedded(graph.clone())?);
    let brief = agent
        .macros
        .iter()
        .find(|m| m.name == "characterBrief")
        .unwrap();
    let actual = value(&agent, brief).await?;
    assert_eq!(actual["id"], json!(rhea));
    assert_eq!(
        actual["properties"],
        json!(graph.get_object(rhea)?.unwrap().properties)
    );

    let mut join = brief.clone();
    join.name = "join".into();
    join.params.insert("name".into(), json!("Bren Kada"));
    join.code = r#"
        const a = await macro("characterBrief");
        const b = await macro("characterBrief", params);
        const secret = (await graph.items(a.id, "secrets")).find(i => i.anchor.key === "pocketed-bug");
        const link = (await graph.related("urn:uuid:" + a.id.toUpperCase())).items
            .find(e => e.from_anchor?.key === secret.anchor.key && e.other === b.id);
        const back = (await graph.related("{" + b.id + "}")).items.find(e => e.other === a.id && e.edge_type === "shared_with");
        return {from:a.id, to:b.id, direction:[link.direction,back.direction], message:link.metadata.message,
            lookup:help("  jOiN\t\n\u00a0anchored  ")["graph.related"], brief:help("macro.characterBrief"),
            names:Object.keys(help()), stats:JSON.parse(await tools.read({op:"stats"}))};
    "#.into();
    let answer = value(&agent, &join).await?;
    assert_eq!(answer["from"], json!(rhea));
    assert_eq!(answer["to"], json!(bren));
    assert_eq!(answer["direction"], json!(["out", "in"]));
    assert_eq!(answer["message"], "Someone is listening.");
    assert_eq!(answer["stats"], json!({"nodes":15,"relationships":36}));
    assert!(answer["lookup"].is_string());
    assert_eq!(answer["brief"]["code"], brief.code);
    let names = answer["names"].as_array().unwrap();
    assert!(names.contains(&json!("graph.viewpoint")));
    assert!(!names.contains(&json!("graph.edit")) && !names.contains(&json!("example.batch")));

    // A separate personal question, not supplemented by the GM join.
    join.params = serde_json::from_value(json!({"viewpoint_id":bren,"subject_id":rhea}))?;
    join.code = "return await graph.viewpoint(params);".into();
    let page = value(&agent, &join).await?;
    assert_eq!(page, json!(graph.viewpoint(Some(bren), Some(rhea), 0, 16)?));
    assert!(
        page["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["kind"] == "speech" && r["message"] == "Someone is listening.")
    );
    assert!(
        !page.to_string().contains("pocketed-bug")
            && !page.to_string().contains("Meridian listening device")
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn native_starts_are_per_tree_not_model_turns() -> Result<()> {
    let (_dir, graph) = world()?;
    let plugin = native()?;
    let read = Arc::new(saved::Binding::read(graph.clone(), graph.ontology()));
    for n in [41, 128, 129, 1, 1000, 1] {
        let result = saved::execute(
            plugin.clone(),
            vec![read.clone()],
            format!(
                "let nodes = 0; for (let i=0; i<{n}; i++) {{
                const reply = await tools.read({{op:'stats'}});
                nodes += JSON.parse(reply.content[0].text).nodes;
             }} return nodes;"
            ),
        )
        .await?;
        let details = result.details.context("missing plugin summary")?;
        let calls = details["calls"]
            .as_array()
            .context("missing native calls")?;
        assert_eq!(calls.len(), n.min(128), "n={n}: {}", details["error"]);
        assert!(
            calls
                .iter()
                .all(|c| c["name"] == "read" && c["status"] == "done")
        );
        assert_eq!(result.is_error, n > 128);
        if n > 128 {
            assert!(
                details["error"]
                    .as_str()
                    .unwrap()
                    .contains("tool call budget exceeded (128 total / 8 active)"),
                "{details}"
            );
            assert!(details["result"].is_null());
        } else {
            assert_eq!(details["result"], n);
        }
    }
    Ok(())
}
