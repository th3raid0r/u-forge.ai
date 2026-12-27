use super::*;
use crate::{WriteAttempt, WriteOperation, WriteStatus};
use u_forge_core::{EdgeAnchor, EdgeKey, ObjectId};

fn authoring() -> Result<(tempfile::TempDir, Arc<KnowledgeGraph>)> {
    let dir = tempfile::tempdir()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let rules = SchemaIngestion::load_import_directory(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../defaults/example_data/asterion/ontology"),
    )?;
    let preview = graph.preview_imported_schemas(rules)?;
    graph.activate_schemas(&preview, &Default::default())?;
    Ok((dir, graph))
}

fn script(code: &str) -> ScriptMacro {
    ScriptMacro {
        name: "author".into(),
        description: String::new(),
        code: code.into(),
        params: Default::default(),
    }
}

fn saved_receipt(
    attempt: &WriteAttempt,
    call: u64,
    operation: WriteOperation,
    replay: bool,
) -> Value {
    assert_eq!(attempt.script_call, Some(call));
    assert_eq!(attempt.operation, operation);
    let WriteStatus::Saved {
        operation_id,
        node,
        edges,
        replayed,
    } = &attempt.status
    else {
        panic!("not committed: {attempt:?}")
    };
    assert_eq!(*replayed, Some(replay));
    json!({"operation_id":operation_id,"node_id":node,"edges":edges,"replayed":replay})
}

const AUTHOR: &str = r#"
    const before = await macro("worldReport");
    const actor = {name:"Mara", object_type:"actor", properties:{
        secrets:[{id:"tunnel",fact:"The miller listens."}]
    }};
    const first = graph.upsert_node(actor);
    actor.name = "Siv";
    delete actor.properties;
    const [a, b] = await Promise.all([first, graph.upsert_node(actor)]);
    const place = await graph.upsert_node({name:"Harbor", object_type:"place"});
    const plain = await graph.upsert_edge({source:b.node_id, target:place.node_id,
        edge_type:"located_at", weight:0.75});
    const [secret] = await graph.items(a.node_id,"secrets");
    const link = await graph.edit({op:"link",edge:{
        from:{id:a.node_id,anchor:secret.anchor},to:{id:b.node_id,anchor:null},
        edge_type:"shared_with"},metadata:{message:"The tunnel is not private."}});
    const page = await graph.viewpoint({viewpoint_id:b.node_id,subject_id:a.node_id});
    return {before, receipts:[a,b,place,plain,link], page};
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn native_writes_bind_slots_and_return_graph_identities() -> Result<()> {
    let (_dir, graph) = authoring()?;
    let agent = Arc::new(embedded(graph.clone())?);
    let binding = graph.begin_mutation_run(None, true)?;
    let (reply, attempts) = reported(&agent, &script(AUTHOR), binding).await?;
    assert_eq!(reply["refused"], json!([]), "{reply}");
    assert_eq!(attempts.len(), 5, "{reply}");
    use WriteOperation::{Link, UpsertEdge, UpsertNode};
    let expected = [
        (2, UpsertNode),
        (3, UpsertNode),
        (4, UpsertNode),
        (5, UpsertEdge),
        (8, Link),
    ]
    .into_iter()
    .zip(&attempts)
    .map(|((call, op), attempt)| saved_receipt(attempt, call, op, false))
    .collect::<Vec<_>>();
    assert_eq!(reply["committed"], json!(expected));
    let returned: Value = serde_json::from_str(reply["value"].as_str().context("no JS return")?)?;
    assert_eq!(returned["receipts"], reply["committed"]);
    assert_eq!(returned["before"], json!({"nodes":0,"relationships":0}));
    let id = |name: &str| -> Result<ObjectId> {
        let nodes = graph.find_by_name_only(name)?;
        assert_eq!(nodes.len(), 1);
        Ok(nodes[0].id)
    };
    let (a, b, place) = (id("Mara")?, id("Siv")?, id("Harbor")?);
    for (receipt, node) in expected.iter().zip([a, b, place]) {
        assert_eq!(receipt["node_id"], json!(node));
    }
    let edges = graph.get_all_edges()?;
    assert_eq!(edges.len(), 2);
    let plain = edges.iter().find(|e| e.from == b && e.to == place).unwrap();
    assert_eq!(plain.weight, 0.75);
    assert_eq!(expected[3]["edges"], json!([EdgeKey::from(plain)]));
    let disclosure = edges.iter().find(|e| e.from == a && e.to == b).unwrap();
    assert_eq!(disclosure.edge_type.as_str(), "shared_with");
    assert_eq!(
        disclosure.from_anchor.as_deref(),
        Some(&EdgeAnchor::new("secrets", "tunnel"))
    );
    assert_eq!(disclosure.metadata["message"], "The tunnel is not private.");
    assert_eq!(expected[4]["edges"], json!([EdgeKey::from(disclosure)]));
    assert_eq!(
        returned["page"],
        json!(graph.viewpoint(Some(b), Some(a), 0, 16)?)
    );
    assert!(
        returned["page"]
            .to_string()
            .contains("The tunnel is not private.")
    );
    assert!(!returned["page"].to_string().contains("miller"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn only_host_grants_and_commits_survive_refusals_and_exceptions() -> Result<()> {
    let (_dir, graph) = authoring()?;
    let agent = Arc::new(embedded(graph.clone())?);
    let forged = script(
        r#"
        try { await graph.upsert_node({name:"Forbidden",object_type:"actor"}); } catch {}
        return {committed:[{operation_id:"fake"}],refused:[],writable:true};
    "#,
    );
    let (reply, attempts) =
        reported(&agent, &forged, graph.begin_mutation_run(None, false)?).await?;
    assert!(reply["value"].as_str().unwrap().contains("fake"));
    assert_eq!(reply["committed"], json!([]));
    assert_eq!(reply["refused"], json!([1]));
    assert_eq!(attempts.len(), 1);
    assert!(matches!(attempts[0].status, WriteStatus::Refused(_)));
    assert!(graph.get_all_objects()?.is_empty());

    let partial = script(
        r#"
        await graph.upsert_node({name:"Saved",object_type:"actor"});
        try { await graph.upsert_node({name:"Forged",object_type:"actor",slot:0}); } catch {}
        const hit = await graph.resolve("Saved");
        await graph.upsert_edge({source:hit.id,target:hit.id,edge_type:"located_at"});
    "#,
    );
    let binding = graph.begin_mutation_run(None, true)?;
    let (reply, attempts) = reported(&agent, &partial, binding.clone()).await?;
    assert_eq!(reply["retry"], false, "{reply}");
    assert!(reply["error"].is_string() && reply.get("value").is_none());
    assert_eq!(attempts.len(), 3);
    let receipt = saved_receipt(&attempts[0], 1, WriteOperation::UpsertNode, false);
    assert_eq!(reply["committed"], json!([receipt]));
    assert_eq!(reply["refused"], json!([2, 4]));
    for (attempt, call) in attempts[1..].iter().zip([2, 4]) {
        assert_eq!(attempt.script_call, Some(call));
        let WriteStatus::Refused(reason) = attempt.status else {
            panic!("{attempt:?}")
        };
        assert_eq!(
            reply["write_refusals"][call.to_string()],
            json!({"operation":attempt.operation,"reason":reason})
        );
    }
    assert_eq!(graph.get_all_objects()?.len(), 1);
    assert!(graph.get_all_edges()?.is_empty());
    let changed =
        script("return await graph.upsert_node({name:'Replacement',object_type:'actor'});");
    let (conflict, attempts) = reported(&agent, &changed, binding).await?;
    assert_eq!(conflict["committed"], json!([]));
    assert!(
        matches!(attempts[0].status,WriteStatus::Refused(reason) if reason.contains("earlier operation"))
    );
    assert_eq!(graph.get_all_objects()?.len(), 1);
    assert_eq!(
        receipt["node_id"],
        json!(graph.find_by_name_only("Saved")?[0].id)
    );
    Ok(())
}
