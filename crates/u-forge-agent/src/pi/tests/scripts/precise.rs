use super::*;
use u_forge_core::{Edge, EdgeAnchor, EdgeType, SchemaIngestion};

pub(super) fn world() -> (Arc<KnowledgeGraph>, TempDir, ObjectId, ObjectId) {
    let dir = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let schemas = TempDir::new().unwrap();
    std::fs::write(schemas.path().join("actor.schema.json"), json!({
        "name":"add_actor",
        "properties":{"notes":{"type":"string"},"objectives":{"visibility":"public","type":"array","items":{"type":"object","properties":{
            "id":{"type":"string","required":true}, "aim":{"type":"string"}, "progress":{"type":"string"}
        }}}},
        "anchors":{"objectives":{"key":"id"}},
        "anchoredEdges":[{"edgeType":"depends_on","sourceCollection":"objectives","targetType":"actor","targetCollection":"objectives"}]
    }).to_string()).unwrap();
    let mut schema =
        SchemaIngestion::load_schemas_from_directory(schemas.path(), "imported_schemas", "1")
            .unwrap();
    schema
        .edge_types
        .get_mut("depends_on")
        .unwrap()
        .properties
        .insert("reason".into(), PropertySchema::string("Why"));
    graph.get_schema_manager().save_schema(&schema).unwrap();
    let actor = || {
        let mut node = ObjectMetadata::new("actor".into(), "Siv".into());
        node.properties["objectives"] = json!([
            {"id":"a","aim":"bread","progress":"0"},
            {"id":"b","aim":"winter","progress":"1"}
        ]);
        graph.add_object(node).unwrap()
    };
    let from = actor();
    let to = actor();
    let mut edit = graph.begin_patch(from).unwrap();
    for (a, b) in [("a", "a"), ("b", "a"), ("b", "b")] {
        edit.edges.push(u_forge_core::EdgeEdit::Put(
            Edge::new(from, to, EdgeType::new("depends_on"))
                .with_metadata("reason".into(), "winter".into())
                .with_weight(0.5)
                .with_from_anchor(EdgeAnchor::new("objectives", a))
                .with_to_anchor(EdgeAnchor::new("objectives", b)),
        ));
    }
    graph.commit_edit(&edit, &CancellationToken::new()).unwrap();
    (graph, dir, from, to)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn visibility_edits_guard_and_replay_one_property_without_changing_values() {
    use u_forge_core::schema::Visibility::{Private, Public};

    let (graph, _dir, id, _) = world();
    let original = graph.get_object(id).unwrap().unwrap();
    let selected = graph.begin_mutation_run(Some(id), true).unwrap();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let private = format!(
        "return await graph.edit({{op:'visibility',id:'{id}',version:{:?},property:'objectives',value:'private'}});",
        original.revision_digest().unwrap()
    );
    let denied = graph.begin_mutation_run(None, false).unwrap();
    assert_eq!(
        turn(&graph, &denied, &private).await["committed"],
        json!([])
    );
    let (result, report) = reported_turn(&graph, &binding, &private).await;
    assert!(matches!(report.as_slice(), [
        WriteAttempt {operation: WriteOperation::Visibility, status: WriteStatus::Saved { node, edges, .. }, .. }
    ] if *node == id && edges.is_empty()));
    assert_eq!(result["committed"][0]["replayed"], false, "{result}");
    let stored = || graph.get_object(id).unwrap().unwrap();
    assert_eq!(stored().visibility_overrides["objectives"], Private);

    // This other turn still holds both the old version and the old selection.
    let (stale, report) = reported_turn(&graph, &selected, &private).await;
    assert_eq!(stale["committed"], json!([]));
    let WriteStatus::Refused(reason) = report[0].status else {
        panic!("expected a stale version");
    };
    assert!(reason.contains("new turn"), "{reason}");
    assert_eq!(stale["write_refusals"]["1"]["reason"], reason);

    let run = graph.begin_mutation_run(None, true).unwrap();
    let program = format!(
        r#"
        if (!help('reset visibility')['graph.edit'] || !help('graph.edit').returns.includes("'default'"))
            throw Error('missing visibility help');
        const id = '{id}';
        const set = async (property, value) => {{
            const {{version}} = await graph.node(id);
            await graph.edit({{op:'visibility',id,version,property,value}});
        }};
        await set('notes','private');
        if ((await graph.node(id)).visibility_overrides.objectives !== 'private')
            throw Error('lost objectives override');
        await set('objectives','public');
        return (await graph.node(id)).visibility_overrides.objectives;
    "#
    );
    let result = turn(&graph, &run, &program).await;
    assert_eq!(result["value"], "public", "{result}");
    let explicit = stored();
    assert_eq!(explicit.properties, original.properties);
    assert_eq!(explicit.visibility_overrides["objectives"], Public);
    assert_eq!(explicit.visibility_overrides["notes"], Private);

    let replay = turn(&graph, &binding, &private).await;
    assert_eq!(replay["committed"][0]["replayed"], true, "{replay}");
    assert_eq!(stored(), explicit);
    let run = graph.begin_mutation_run(None, true).unwrap();
    let reset = format!(
        r#"
        const {{id,version}} = await graph.node('{id}');
        const args = {{op:'visibility',id,version,property:'objectives'}};
        for (const change of [
            {{value:'private',version:{:?}}},
            {{value:'default',property:'unknown'}},
            {{value:'private',property:'unknown'}},
            {{value:'invalid'}}, {{}}
        ]) {{
            try {{ await graph.edit({{...args,...change}}); }} catch {{ continue; }}
            throw Error('invalid edit succeeded');
        }}
        return await graph.edit({{...args,value:'default'}});
    "#,
        original.revision_digest().unwrap()
    );
    let result = turn(&graph, &run, &reset).await;
    assert_eq!(result["refused"], json!([2, 3, 4, 5, 6]), "{result}");
    assert_eq!(result["committed"].as_array().unwrap().len(), 1);
    let node = stored();
    assert_eq!(node.properties, original.properties);
    assert_eq!(
        node.visibility_overrides,
        [("notes".into(), Private)].into()
    );
    let edit = graph.begin_patch(id).unwrap();
    assert_eq!(
        edit.ontology().property_visibility(&node, "objectives"),
        Some(Public)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn inactive_visibility_can_only_be_reset_without_a_schema() {
    let dir = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    // As after Clear Schema: an override can outlive both declaration and value.
    let mut actor = ObjectMetadata::new("actor".into(), "Mara".into());
    actor
        .visibility_overrides
        .insert("role".into(), u_forge_core::schema::Visibility::Private);
    let id = graph.add_object(actor).unwrap();
    let run = graph.begin_mutation_run(None, true).unwrap();
    let program = format!(
        r#"
        const change = async (property, value) => {{
            const {{id, version}} = await graph.node('{id}');
            return graph.edit({{op:'visibility', id, version, property, value}});
        }};
        try {{ await change('notes', 'public'); }} catch {{}}
        return await change('role', 'default');
    "#
    );
    let result = turn(&graph, &run, &program).await;
    assert_eq!(result["refused"], json!([2]), "{result}");
    assert_eq!(result["committed"].as_array().unwrap().len(), 1);
    let actor = graph.get_object(id).unwrap().unwrap();
    assert!(actor.visibility_overrides.is_empty());
    assert_eq!(actor.properties, json!({}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn script_write_feedback_is_local_to_each_execution() {
    let (graph, _dir, ..) = world();
    let tools = crate::stream::AgentTools::new(
        graph.begin_mutation_run(None, true).unwrap(),
        graph.ontology(),
        CancellationToken::new(),
    );
    let agent = script_agent("http://127.0.0.1:1/v1", graph.clone());
    let execute = |code: &str| {
        let script = crate::ScriptMacro {
            name: "feedback".into(),
            description: String::new(),
            params: Default::default(),
            code: code.into(),
        };
        crate::pi::saved::run(crate::pi::code_plugin().unwrap(), &agent, &tools, script)
    };
    let first = execute(r#"
        const put = objectives => tools.upsert_node({name:'Port',object_type:'actor',properties:{objectives}});
        try { await put([{aim:'RAW_SENTINEL'}]); } catch {}
        await put([{id:'saved'}]);
        try { await put(['RAW_SENTINEL']); } catch {}
        return 'done';
    "#).await.unwrap();
    assert_eq!(first["value"], "done");
    assert_eq!(first["committed"].as_array().unwrap().len(), 1);
    assert_eq!(first["refused"], json!([1, 3]));
    assert_eq!(first["write_refusals"]["1"]["operation"], "upsert_node");
    assert!(
        first["write_refusals"]["1"]["reason"]
            .as_str()
            .unwrap()
            .contains("required")
    );
    assert!(
        first["write_refusals"]["3"]["reason"]
            .as_str()
            .unwrap()
            .contains("shape")
    );
    assert!(!first.to_string().contains("RAW_SENTINEL"));

    let second = execute(
        r#"
        try { await tools.RAW_SENTINEL({}); } catch {}
        await tools.upsert_node({name:'Port',object_type:'RAW_SENTINEL'});
    "#,
    )
    .await
    .unwrap();
    // The unknown method throws in JS; only the attempted write reaches Forge.
    assert_eq!(second["refused"], json!([1]));
    assert_eq!(second["retry"], false);
    assert_eq!(second["write_refusals"].as_object().unwrap().len(), 1);
    let report = tools.writes.handle(graph).resolve();
    let WriteStatus::Refused(reason) = report.last().unwrap().status else {
        panic!("expected refusal")
    };
    assert!(reason.contains("Unknown item type"));
    assert_eq!(
        second["write_refusals"]["1"],
        json!({"operation":"upsert_node","reason":reason})
    );
    assert!(!second.to_string().contains("RAW_SENTINEL"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn deleted_link_target_has_the_same_specific_guidance_in_both_reports() {
    let (graph, _dir, source, target, _) = graph_with_edge_contract();
    graph.delete_object(target).unwrap();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let code = format!(
        "await graph.upsert_edge({{source:'{source}',target:'{target}',edge_type:'protects'}});"
    );
    let (result, report) = reported_turn(&graph, &binding, &code).await;
    assert_eq!(result["committed"], json!([]));
    assert_eq!(result["refused"], json!([1]));
    let WriteStatus::Refused(reason) = report[0].status else {
        panic!("expected a refusal");
    };
    assert!(
        reason.contains("target") && reason.contains("no longer exists"),
        "{reason}"
    );
    assert_eq!(
        result["write_refusals"]["1"],
        json!({"operation":"upsert_edge","reason":reason})
    );
}

pub(super) fn setup(from: ObjectId, to: ObjectId) -> String {
    format!(
        r#"
        const from='{from}', to='{to}';
        const end=(id,key)=>({{id,anchor:{{collection:'objectives',key}}}});
        const key=(a,b)=>({{from:end(from,a),to:end(to,b),edge_type:'depends_on'}});
        const read=async args=>JSON.parse(await tools.read(args));
        const edit=async args=>JSON.parse(await tools.edit(args));
        const row=async (a,b)=>(await read({{op:'edges',id:from}})).items.find(e=>e.from_anchor.key===a && e.to_anchor.key===b);
    "#
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn missing_endpoint_anchors_are_not_inferred_or_confused_with_null() {
    let (graph, _dir, from, to) = world();
    let binding = graph.begin_mutation_run(Some(from), true).unwrap();
    let revision = graph.canvas_revision();
    let code = setup(from, to)
        + r#"
        const e = await row('a','a');
        for (const sides of [['from'],['to'],['from','to']]) {
            const edge = key('a','a');
            for (const side of sides) delete edge[side].anchor;
            try { await edit({op:'update',edge,version:e.version,weight:0.7}); } catch {}
        }
        const edge = key('a','a');
        edge.to.anchor = null;
        await edit({op:'update',edge,version:e.version,weight:0.7});
    "#;
    let (result, report) = reported_turn(&graph, &binding, &code).await;
    assert_eq!(result["committed"], json!([]));
    assert_eq!(result["refused"], json!([2, 3, 4, 5]));
    assert_eq!(report.len(), 4);
    assert_eq!(graph.canvas_revision(), revision);
    let reasons = &result["write_refusals"];
    assert_eq!(reasons["5"]["operation"], "update");
    assert!(
        reasons["5"]["reason"]
            .as_str()
            .unwrap()
            .contains("Link missing"),
        "{reasons}"
    );
    for (call, side) in [(2, "from"), (3, "to"), (4, "from"), (4, "to")] {
        let WriteStatus::Refused(reason) = report[call - 2].status else {
            panic!("{report:?}")
        };
        assert_eq!(reasons[call.to_string()]["reason"], reason);
        assert!(
            reason.contains(&format!("edge.{side}.anchor"))
                && reason.contains(&format!("e.{side}_anchor"))
                && reason.contains("null"),
            "{reasons}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn exact_edits_preserve_siblings_and_replay_even_after_a_later_failure() {
    let (graph, _dir, from, to) = world();
    let binding = graph.begin_mutation_run(Some(from), true).unwrap();
    let original = graph.get_object(from).unwrap().unwrap();
    let old = graph.get_all_edges().unwrap();
    let selected = old
        .iter()
        .find(|e| e.from_anchor.as_ref().unwrap().key == "a")
        .unwrap();
    let program = setup(from, to)
        + &format!(
            r#"
        await edit({{op:'patch',id:from,version:{:?},path:'/objectives/0/progress',value:'2'}});
        await edit({{op:'move',edge:key('a','a'),version:{:?},to:end(to,'b')}});
        await edit({{op:'link',edge:key('a','missing')}});
    "#,
            original.revision_digest().unwrap(),
            selected.revision_digest().unwrap()
        );
    let denied = graph.begin_mutation_run(Some(from), false).unwrap();
    let mut events = graph.subscribe_changes();
    let refused = turn(&graph, &denied, &program).await;
    assert_eq!(refused["committed"], json!([]));
    assert!(events.try_recv().is_err());
    let mut previous = None;
    for replay in [false, true] {
        let mut events = graph.subscribe_changes();
        let (result, report) = reported_turn(&graph, &binding, &program).await;
        assert!(matches!(report.as_slice(), [
            WriteAttempt { operation: WriteOperation::Patch, status: WriteStatus::Saved { node, edges, .. }, .. },
            WriteAttempt { operation: WriteOperation::Move, status: WriteStatus::Saved { edges: keys, replayed: Some(previous), .. }, .. },
            WriteAttempt { operation: WriteOperation::Link, script_call: Some(3), status: WriteStatus::Refused(_) },
        ] if *node == from && edges.is_empty() && keys.len() == 2 && *previous == replay
            && keys[0].to_anchor.as_ref().unwrap().key == "a" && keys[1].to_anchor.as_ref().unwrap().key == "b"));
        assert!(result["error"].is_string(), "{result}");
        let commits = result["committed"].as_array().unwrap();
        assert_eq!(commits.len(), 2, "{result}");
        assert_eq!(commits[1]["edges"][0]["to_anchor"]["key"], "a");
        assert_eq!(commits[1]["edges"][1]["to_anchor"]["key"], "b");
        assert!(commits.iter().all(|c| c["replayed"] == replay));
        let ids = commits
            .iter()
            .map(|c| c["operation_id"].clone())
            .collect::<Vec<_>>();
        if let Some(first) = previous {
            assert_eq!(first, ids);
        }
        previous = Some(ids);
        assert_eq!(events.try_recv().is_err(), replay);
        let mut expected = original.properties.clone();
        expected["objectives"][0]["progress"] = json!("2");
        assert_eq!(
            graph.get_object(from).unwrap().unwrap().properties,
            expected
        );
        let edges = graph.get_all_edges().unwrap();
        assert_eq!(edges.len(), 3);
        for edge in &old {
            assert_eq!(edges.contains(edge), edge != selected);
        }
        assert!(
            edges.contains(
                &selected
                    .clone()
                    .with_to_anchor(EdgeAnchor::new("objectives", "b"))
            )
        );
    }
    let changed = turn(&graph, &binding, &program.replace("value:'2'", "value:'3'")).await;
    assert_eq!(changed["committed"], json!([]));
    assert_eq!(changed["refused"], json!([1]));
    let redirected = turn(
        &graph,
        &binding,
        &program.replace("to:end(to,'b')", "to:end(to,'a')"),
    )
    .await;
    assert_eq!(redirected["committed"].as_array().unwrap().len(), 1);
    assert_eq!(redirected["refused"], json!([2]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn create_link_and_replace_replay_the_original_version_not_a_fresh_read() {
    let (graph, _dir, guardian, ..) = graph_with_edge_contract();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let mut version = Value::Null;
    for replay in [false, true] {
        let program = format!(
            r#"
            {CREATE}
            const id=made.node_id;
            const edge={{from:{{id:'{guardian}',anchor:null}},to:{{id,anchor:null}},edge_type:'protects'}};
            await tools.edit({{op:'link',edge}});
            const version={version} ?? JSON.parse(await tools.read({{op:'node',id}})).version;
            await tools.edit({{op:'replace',id,version,properties:{{description:'Dock'}}}});
            return version;
        "#
        );
        let mut events = graph.subscribe_changes();
        let result = turn(&graph, &binding, &program).await;
        let commits = result["committed"].as_array().unwrap();
        assert_eq!(commits.len(), 3, "{result}");
        assert!(commits.iter().all(|c| c["replayed"] == replay));
        assert_eq!(events.try_recv().is_err(), replay);
        version = serde_json::from_str(result["value"].as_str().unwrap()).unwrap();
        let nodes = graph.find_by_name_only("Port").unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].properties, json!({"description":"Dock"}));
        let edges = graph.get_all_edges().unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!((edges[0].from, edges[0].to), (guardian, nodes[0].id));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn guarded_edits_require_an_exact_key_and_current_read() {
    let (graph, _dir, from, to) = world();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let before = graph.get_all_edges().unwrap();
    let program = setup(from, to)
        + r#"
        const node=await read({op:'node',id:from});
        const patch={op:'patch',id:from,version:node.version,path:'/objectives/1/aim',value:'new'};
        const link={op:'link',edge:key('a','b'),weight:0.25};
        const move={op:'move',edge:key('b','a'),version:(await row('b','a')).version,to:end(to,'b')};
        const refuse=async args=>{try { await edit(args); } catch { return; } throw Error();};
        await refuse({...patch,id:'Siv'});
        await refuse({...patch,path:'/objectives/2/aim'});
        await refuse({...patch,path:'/objectives/1/~3'});
        await refuse({...link,edge:{...link.edge,to:{id:to}}});
        await refuse({...link,edge:key('a','a')});
        await refuse({...link,edge:key('a','unknown')});
        await refuse(move);
        await refuse({...link,metadata:{invented:'x'}});
        await refuse({...link,edge:key('a','x'.repeat(600))});
        await refuse({...patch,permission:true});
        await refuse({...link,weight:2});
        await edit(patch);
        await refuse({...patch,value:'stale'});
        await edit(link);
        const edge=await row('a','b');
        await edit({op:'update',edge:link.edge,version:edge.version,weight:0.75,metadata:{reason:"urgent"}});
        await refuse({op:'unlink',edge:link.edge,version:edge.version});
        const changed=await row('a','b');
        await edit({op:'unlink',edge:link.edge,version:changed.version});
        return [edge.weight,changed.weight,changed.metadata.reason];
    "#;
    let (result, report) = reported_turn(&graph, &binding, &program).await;
    assert_eq!(report.len(), 17);
    assert!(matches!(report[1].status, WriteStatus::Refused(reason) if reason.contains("missing")));
    assert!(matches!(report[10].status, WriteStatus::Refused(reason) if reason.contains("weight")));
    assert!(matches!(report.last(), Some(WriteAttempt {
        operation: WriteOperation::Unlink, status: WriteStatus::Saved { edges, .. }, ..
    }) if edges.len() == 1 && edges[0].from == from && edges[0].to == to));
    assert_eq!(result["value"], r#"[0.25,0.75,"urgent"]"#, "{result}");
    assert_eq!(result["refused"].as_array().unwrap().len(), 13);
    assert_eq!(result["committed"].as_array().unwrap().len(), 4);
    assert_eq!(
        graph.get_object(from).unwrap().unwrap().properties["objectives"][1]["aim"],
        "new"
    );
    let after = graph.get_all_edges().unwrap();
    assert_eq!(after.len(), before.len());
    assert!(before.iter().all(|e| after.contains(e)));
}
