use super::*;
use std::path::Path;
use u_forge_core::SchemaIngestion;

pub(super) fn world() -> (Arc<KnowledgeGraph>, TempDir) {
    let dir = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let schema = SchemaIngestion::load_import_directory(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../defaults/example_data/asterion/ontology"),
    )
    .unwrap();
    let preview = graph.preview_imported_schemas(schema).unwrap();
    graph
        .activate_schemas(&preview, &CancellationToken::new())
        .unwrap();
    (graph, dir)
}

async fn edit_example(graph: &Arc<KnowledgeGraph>, binding: &MutationRun, topic: &str) -> String {
    let code = format!("return help('example.{topic}').example;");
    let result = turn(graph, binding, &code).await;
    result["value"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn batch_example_verifies_numbered_records_and_links_in_one_script() {
    let (graph, _dir) = world();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let result = turn(
        &graph,
        &binding,
        &edit_example(&graph, &binding, "batch").await,
    )
    .await;
    assert_eq!(result["value"], r#"{"verified":3}"#, "{result}");
    assert_eq!(result["committed"].as_array().unwrap().len(), 7);
    let place = graph.find_by_name_only("Harbor").unwrap()[0].id;
    let links = graph.get_all_edges().unwrap();
    for name in ["Guard 01", "Guard 02", "Guard 03"] {
        let guard = graph.find_by_name_only(name).unwrap()[0].id;
        assert!(links.iter().any(|e| e.from == guard && e.to == place));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn disclosure_example_preserves_original_actors_and_private_facts() {
    let (graph, _dir) = world();
    let mut sender = ObjectMetadata::new("actor".into(), "Mara".into());
    let old = json!({"id":"password","fact":"Nine crows."});
    sender.properties = json!({"secrets":[old]});
    let mara = graph.add_object(sender).unwrap();
    let siv = graph
        .add_object(ObjectMetadata::new("actor".into(), "Siv".into()))
        .unwrap();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let result = turn(
        &graph,
        &binding,
        &edit_example(&graph, &binding, "disclosure").await,
    )
    .await;
    assert_eq!(result["committed"].as_array().unwrap().len(), 2, "{result}");
    let page: Value = serde_json::from_str(result["value"].as_str().unwrap()).unwrap();
    let speech = page["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["kind"] == "speech")
        .unwrap();
    assert_eq!(speech["sender"]["id"], json!(mara));
    assert_eq!(speech["recipient"]["id"], json!(siv));
    assert_eq!(speech["message"], "The tunnel is not private.");
    assert!(!page.to_string().contains("miller"));
    assert_eq!(graph.get_all_objects().unwrap().len(), 2);
    let saved = graph.get_object(mara).unwrap().unwrap();
    assert_eq!(saved.name, "Mara");
    assert_eq!(graph.get_object(siv).unwrap().unwrap().name, "Siv");
    assert_eq!(
        saved.properties["secrets"],
        json!([old,{"id":"tunnel","fact":"The miller listens through the tunnel."}])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn plain_link_with_metadata_is_created_and_read_back_in_one_script() {
    let (graph, _dir) = world();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let (result, _) = reported_with_params(
        &graph,
        &binding,
        r#"
        const a = await graph.upsert_node({name:'Mara',object_type:'actor'});
        const f = await graph.upsert_node({name:'Guild',object_type:'faction'});
        await graph.upsert_edge({source:a.node_id,target:f.node_id,edge_type:'member_of',
          weight:0.75,metadata:{role:'Archivist',since:'Founders Day'}});
        const {items} = await graph.related(a.node_id);
        return {signature:help('graph.upsert_edge').signature,
          edges:items.map(({from,to,edge_type,direction,weight,metadata}) =>
                          ({from,to,edge_type,direction,weight,metadata}))};
        "#,
        AgentParams {
            assistant_mode: AssistantMode::Code,
            ..Default::default()
        },
    )
    .await;
    assert_eq!(result["committed"].as_array().unwrap().len(), 3, "{result}");
    assert_eq!(result["refused"], json!([]));
    let readback: Value = serde_json::from_str(result["value"].as_str().unwrap()).unwrap();
    assert_eq!(
        readback["edges"],
        json!([{
            "from":result["committed"][0]["node_id"], "to":result["committed"][1]["node_id"],
            "edge_type":"member_of", "direction":"out", "weight":0.75,
            "metadata":{"role":"Archivist", "since":"Founders Day"}
        }])
    );
    let signature = readback["signature"].as_str().unwrap();
    assert!(
        signature.contains("weight?") && signature.contains("metadata?"),
        "{signature}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn missing_link_endpoints_can_be_repaired_without_recreating_nodes() {
    let (graph, _dir) = world();
    let failed = turn(
        &graph,
        &graph.begin_mutation_run(None, true).unwrap(),
        r#"
        const a = await graph.upsert_node({name:'Mara',object_type:'actor'});
        const f = await graph.upsert_node({name:'Guild',object_type:'faction'});
        const link = {source:a.id,target:f.id,edge_type:'member_of'};
        try { await graph.upsert_edge({...link,metadata:{role:'Archivist'}}); } catch {}
        await graph.upsert_edge(link);
        "#,
    )
    .await;
    assert_eq!(failed["committed"].as_array().unwrap().len(), 2, "{failed}");
    assert_eq!(failed["refused"], json!([3, 4]));
    assert_eq!(failed["retry"], false);
    let hint = failed["error"].as_str().unwrap();
    assert!(hint.contains("receipt.node_id"), "{hint}");
    assert!(graph.get_all_edges().unwrap().is_empty());
    assert!(!failed.to_string().contains("Archivist"));

    // Using receipt fields on unique hits omits the same two JSON keys.
    let wrong_fields = turn(
        &graph,
        &graph.begin_mutation_run(None, true).unwrap(),
        r#"
        const a = await graph.resolve('Mara'), f = await graph.resolve('Guild');
        return await graph.upsert_edge({source:a.node_id,target:f.node_id,edge_type:'member_of'});
        "#,
    )
    .await;
    assert_eq!(wrong_fields["committed"], json!([]));
    assert_eq!(wrong_fields["refused"], json!([3]));
    let hint = wrong_fields["error"].as_str().unwrap();
    assert!(
        hint.contains("receipt.node_id") && hint.contains("hit.id"),
        "{hint}"
    );
    for (reply, call) in [(&failed, "3"), (&failed, "4"), (&wrong_fields, "3")] {
        let reason = reply["write_refusals"][call]["reason"].as_str().unwrap();
        assert!(
            reason.contains("node_id") && reason.contains("committed") && reason.contains("hit.id"),
            "{reason}"
        );
        assert!(!reason.contains("graph.edit"), "{reason}");
    }

    let repair = turn(
        &graph,
        &graph.begin_mutation_run(None, true).unwrap(),
        r#"
        const a = await graph.resolve('Mara'), f = await graph.resolve('Guild');
        if (!a.id || !f.id) return {a,f};
        return await graph.upsert_edge({source:a.id,target:f.id,edge_type:'member_of'});
        "#,
    )
    .await;
    assert_eq!(repair["committed"].as_array().unwrap().len(), 1, "{repair}");
    assert_eq!(graph.get_all_objects().unwrap().len(), 2);
    let links = graph.get_all_edges().unwrap();
    assert_eq!(links.len(), 1);
    assert_eq!(json!(links[0].from), failed["committed"][0]["node_id"]);
    assert_eq!(json!(links[0].to), failed["committed"][1]["node_id"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn membership_readback_distinguishes_missing_roles_and_agendas() {
    let (graph, _dir) = world();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let discovery = turn(
        &graph,
        &binding,
        "return await graph.read({op:'edge_schema',name:'member_of'});",
    )
    .await;
    assert!(discovery["value"].as_str().unwrap().contains("role"));
    assert!(graph.get_all_objects().unwrap().is_empty());
    let edits = turn(&graph, &binding, r#"
        for (const [person, faction, agenda, role, job] of [
          ['Mara','Guild','Buy the mill','Chair',null],
          ['Siv','Council',null,null,'Station engineer']
        ]) {
          const a = await graph.upsert_node({name:person,object_type:'actor',properties:job ? {role:job} : {}});
          const f = await graph.upsert_node({name:faction,object_type:'faction',properties:agenda ? {agenda} : {}});
          await graph.edit({op:'link',edge:{from:{id:a.node_id,anchor:null},to:{id:f.node_id,anchor:null},edge_type:'member_of'},metadata:role ? {role} : {}});
        }
        await graph.upsert_edge({source:'Siv',target:'Mara',edge_type:'secrets'});
    "#).await;
    assert_eq!(edits["committed"].as_array().unwrap().len(), 6, "{edits}");
    assert!(edits["error"].is_string());
    let read = graph.begin_mutation_run(None, false).unwrap();
    let failed = turn(
        &graph,
        &read,
        "const hit = await graph.resolve('Guild'); return await graph.related(hit.id, 'member_of', 0);",
    )
    .await;
    assert_eq!(failed["refused"], json!([2]));
    let hint = failed["error"].as_str().unwrap();
    assert!(
        hint.contains("graph.related") && hint.contains("offset") && hint.contains("edge_type"),
        "{hint}"
    );
    assert!(!hint.contains("member_of"));
    let verify = turn(
        &graph,
        &read,
        r#"
        const facts = [];
        for (const name of ['Guild','Council']) {
          const f = await graph.node(await graph.resolve(name));
          for (const e of (await graph.related(f, 0)).items) {
            if (e.edge_type !== 'member_of' || e.direction !== 'in') continue;
            const person = await graph.node(e.from);
            facts.push({name,member:person.name,job:person.properties.role ?? 'missing',
              role:e.metadata.role ?? 'missing',agenda:f.properties.agenda ?? 'missing'});
          }
        }
        return facts;
    "#,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(verify["value"].as_str().unwrap()).unwrap(),
        json!([
            {"name":"Guild","member":"Mara","job":"missing","role":"Chair","agenda":"Buy the mill"},
            {"name":"Council","member":"Siv","job":"Station engineer","role":"missing","agenda":"missing"}
        ])
    );
}
