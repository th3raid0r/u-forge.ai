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

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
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
    let example = include_str!("../../../code_mode.md")
        .rsplit_once("```js")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let result = turn(&graph, &binding, example).await;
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

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn plain_link_with_metadata_points_to_graph_edit_without_echoing_values() {
    let (graph, _dir) = world();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let result = turn(
        &graph,
        &binding,
        r#"
        const a = await graph.upsert_node({name:'Mara',object_type:'actor',properties:{}});
        const f = await graph.upsert_node({name:'Guild',object_type:'faction',properties:{}});
        await graph.upsert_edge({source:a.node_id,target:f.node_id,edge_type:'member_of',metadata:{role:'Archivist'}});
        "#,
    )
    .await;
    assert_eq!(result["committed"].as_array().unwrap().len(), 2, "{result}");
    assert_eq!(result["refused"], json!([3]));
    let refusal = &result["write_refusals"]["3"];
    assert_eq!(refusal["operation"], "upsert_edge");
    let reason = refusal["reason"].as_str().unwrap();
    assert!(
        reason.contains("graph.edit") && reason.contains("metadata"),
        "{reason}"
    );
    assert!(!reason.contains("Archivist"));
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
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
    let verify = turn(
        &graph,
        &graph.begin_mutation_run(None, false).unwrap(),
        r#"
        const facts = [];
        for (const name of ['Guild','Council']) {
          const f = await graph.node(await graph.resolve(name));
          for (const e of (await graph.related(f)).items) {
            if (e.edge_type !== 'member_of' || e.to !== f.id) continue;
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
