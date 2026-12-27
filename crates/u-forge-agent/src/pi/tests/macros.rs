mod writes;

use super::*;
use crate::{GraphAgent, ScriptMacro};
use u_forge_core::{
    KnowledgeGraph, SchemaIngestion,
    ingest::pipeline,
    lemonade::{ChatEvent, ChatRunContext},
    queue::InferenceQueueBuilder,
};

fn embedded(graph: Arc<KnowledgeGraph>) -> Result<GraphAgent> {
    embedded_with_queue(graph, Arc::new(InferenceQueueBuilder::new().build()))
}

fn embedded_with_queue(
    graph: Arc<KnowledgeGraph>,
    queue: Arc<u_forge_core::queue::InferenceQueue>,
) -> Result<GraphAgent> {
    let mut agent = GraphAgent::new("http://127.0.0.1:1/v1", graph, queue, None, "")?;
    agent.worker = None;
    agent.macro_plugin = Some(native()?);
    Ok(agent)
}

async fn saved(agent: &Arc<GraphAgent>, script: &ScriptMacro) -> Result<Value> {
    let (reply, attempts) =
        reported(agent, script, agent.graph.begin_mutation_run(None, false)?).await?;
    assert!(attempts.is_empty());
    assert_eq!(reply["committed"], json!([]));
    Ok(reply)
}

async fn reported(
    agent: &Arc<GraphAgent>,
    script: &ScriptMacro,
    binding: u_forge_core::MutationRun,
) -> Result<(Value, Vec<crate::WriteAttempt>)> {
    let (mut run, report) = agent.clone().start_macro_reported(
        ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
        binding,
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
    Ok((serde_json::from_str(&content)?, report.resolve()))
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
    assert!(names.contains(&json!("graph.edit")) && names.contains(&json!("example.batch")));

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
async fn original_and_migrated_sources_stay_readable_and_separate() -> Result<()> {
    let (_dir, graph) = world()?;
    let mut agent = embedded(graph)?;
    let [original, migrated] = crate::tests::uuid_macros();
    // Use the desktop editor's 64 KiB multibyte layout, with a real call
    // at the bottom so both direct and nested runs must consume the tail.
    let mut large = ScriptMacro::examples().remove(0);
    large.name = "large".into();
    let body = "return await graph.read({op:'stats'});";
    large.code = format!("// {}\n", "é".repeat(62)).repeat(511) + &format!("{body:>128}");
    assert_eq!(large.code.len(), 64 * 1024);
    let library = [original.clone(), migrated.clone(), large.clone()];
    let bytes = serde_json::to_vec(&library)?;
    agent.set_macros(serde_json::from_slice::<Vec<ScriptMacro>>(&bytes)?.into());
    let agent = Arc::new(agent);
    let failure = saved(&agent, &agent.macros[0]).await?;
    assert!(
        failure["error"]
            .as_str()
            .is_some_and(|s| s.contains("RegExp are not supported")),
        "{failure}"
    );
    assert!(failure.get("value").is_none());
    let alternative = saved(&agent, &agent.macros[1]).await?;
    assert_eq!(alternative["value"], "7606784d717244e0996ebebdb640227b");
    let stats = value(&agent, &agent.macros[2]).await?;
    assert_eq!(stats, json!({"nodes":1,"relationships":0}));
    let mut inspect = migrated.clone();
    inspect.code = r#"
        return {old:help("macro.compactId").code, source:help("macro.large").code,
            stats:await macro("large")};
    "#
    .into();
    let report = value(&agent, &inspect).await?;
    assert_eq!(report["old"], original.code);
    assert_eq!(report["source"].as_str(), Some(large.code.as_str()));
    assert_eq!(report["stats"], stats);
    assert_eq!(serde_json::to_vec(&*agent.macros)?, bytes);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn saved_library_fetch_uses_one_start_shared_by_nested_macros() -> Result<()> {
    let (_dir, graph) = world()?;
    let agent = Arc::new(embedded(graph)?);
    let mut script = agent.macros[0].clone();
    script.code = r#"
        let nodes = 0;
        for (let i = 0; i < params.n; i++) nodes += (await macro("worldReport")).nodes;
        return nodes;
    "#
    .into();
    script.params.insert("n".into(), json!(127));
    assert_eq!(value(&agent, &script).await?, 127);
    script.params.insert("n".into(), json!(128));
    let failure = saved(&agent, &script).await?;
    assert!(
        failure["error"]
            .as_str()
            .is_some_and(|s| s.contains("tool call budget exceeded")),
        "{failure}"
    );
    script.params.insert("n".into(), json!(1));
    assert_eq!(value(&agent, &script).await?, 1);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn refused_read_numbers_survive_catch_and_failure() -> Result<()> {
    let (_dir, graph) = world()?;
    let agent = Arc::new(embedded(graph)?);
    let mut script = agent.macros[0].clone();
    script.code = r#"try { await graph.node("invalid"); } catch {} return 42;"#.into();
    let caught = saved(&agent, &script).await?;
    assert_eq!(caught["value"], "42");
    assert_eq!(caught["refused"], json!([1]), "{caught}");

    script.code = r#"
        await macro("worldReport");
        try { await graph.viewpoint({viewpoint_id:"invalid"}); } catch {}
        await graph.read({op:"stats"});
        await graph.node("invalid");
    "#
    .into();
    let failure = saved(&agent, &script).await?;
    assert!(
        failure["error"].is_string() && failure.get("value").is_none(),
        "{failure}"
    );
    assert_eq!(failure["refused"], json!([2, 4]), "{failure}");

    script.code = r#"
        await Promise.allSettled([
            graph.node("invalid"), graph.read({op:"stats"}), graph.node("invalid")
        ]);
        return 42;
    "#
    .into();
    assert_eq!(saved(&agent, &script).await?["refused"], json!([1, 3]));

    script.code = "return {refused:[7]};".into();
    let clean = saved(&agent, &script).await?;
    assert_eq!(clean["refused"], json!([]), "{clean}");
    assert_eq!(clean["value"], r#"{"refused":[7]}"#);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn sequential_large_reads_release_native_results() -> Result<()> {
    let (_dir, graph) = world()?;
    let bytes = 1_153_434;
    let id = u_forge_core::ObjectBuilder::location("Archive".into())
        .with_property("description".into(), "x".repeat(bytes))
        .add_to_graph(&graph)?;
    let agent = Arc::new(embedded(graph)?);
    let mut script = agent.macros[0].clone();
    script.params.insert("id".into(), json!(id));
    script.code = r#"
        const lengths = [];
        for (let i = 0; i < 17; i++) {
            const node = await graph.node(params.id);
            lengths.push(node.properties.description.length);
        }
        const stats = await graph.read({op:"stats"});
        return {lengths, stats};
    "#
    .into();
    // Repeat with the library snapshot itself above Pi's inline threshold.
    for size in [0, bytes] {
        script
            .params
            .insert("padding".into(), json!("x".repeat(size)));
        let report = value(&agent, &script).await?;
        assert_eq!(report["lengths"], json!(vec![bytes; 17]));
        assert_eq!(report["stats"], json!({"nodes":2,"relationships":0}));
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn saved_debug_keeps_the_native_console_local() -> Result<()> {
    let (_dir, graph) = world()?;
    let agent = Arc::new(embedded(graph)?);
    let mut script = agent.macros[0].clone();
    script.code = "console.debug('stats'); return await graph.read({op:'stats'});".into();
    assert_eq!(
        value(&agent, &script).await?,
        json!({"nodes":1,"relationships":0})
    );
    script.code = "return console !== globalThis.console && console.debug === console.log;".into();
    assert_eq!(value(&agent, &script).await?, true);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn saved_non_json_values_keep_the_worker_text_contract() -> Result<()> {
    let (_dir, graph) = world()?;
    let agent = Arc::new(embedded(graph)?);
    let mut script = agent.macros[0].clone();
    for (source, expected) in [
        ("return undefined;", ""),
        ("return Symbol('missing');", "Symbol(missing)"),
    ] {
        script.code = source.into();
        let reply = saved(&agent, &script).await?;
        assert_eq!(reply["value"], expected, "{reply}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn native_starts_are_per_tree_not_model_turns() -> Result<()> {
    let (_dir, graph) = world()?;
    let plugin = native()?;
    let read = Arc::new(saved::Binding::read(graph.clone(), graph.ontology()));
    for n in [41, 128, 129, 1, 1000, 1] {
        let (result, refused) = saved::execute(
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
        assert!(refused.is_empty());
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
