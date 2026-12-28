mod turn;
use super::*;
use crate::{WriteAttempt, WriteOperation, WriteStatus, tests::saved_writes::saved_receipt};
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
    if (typeof params !== "undefined" && params.finish) await graph.upsert_node({name:"After",object_type:"place"});
    const page = await graph.viewpoint({viewpoint_id:b.node_id,subject_id:a.node_id});
    return {before, receipts:[a,b,place,plain,link], page};
"#;

fn author_receipts(attempts: &[WriteAttempt], replay: bool) -> Vec<Value> {
    assert_eq!(attempts.len(), 5);
    use WriteOperation::{Link, UpsertEdge, UpsertNode};
    [
        (2, UpsertNode),
        (3, UpsertNode),
        (4, UpsertNode),
        (5, UpsertEdge),
        (8, Link),
    ]
    .into_iter()
    .zip(attempts)
    .map(|((call, op), attempt)| saved_receipt(attempt, call, op, replay))
    .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn stop_after_keyed_publication_then_reopen_and_retry_the_same_turn() -> Result<()> {
    use tokio::time::{Duration, Instant, timeout_at};
    use u_forge_core::GraphChange;
    let (dir, graph) = authoring()?;
    let binding = serde_json::to_vec(&graph.begin_mutation_run(None, true)?)?;
    let mut body = script(AUTHOR);
    body.params.insert("finish".into(), json!(true));
    let original = serde_json::to_vec(&body)?;
    let mut agent = embedded(graph.clone())?;
    let plugin = agent.macro_plugin.as_ref().unwrap();
    let ms = plugin.schema().parameters.as_value()["properties"]["timeoutMs"]["default"]
        .as_u64()
        .context("missing plugin timeout")?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    agent.pause_write = Some((8, tx));
    let deadline = Instant::now() + Duration::from_millis(ms) / 2;
    let (mut run, report) = Arc::new(agent).start_macro_reported(
        ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
        serde_json::from_slice(&binding)?,
        body,
    );
    let child = timeout_at(deadline, rx.recv())
        .await?
        .context("link not published")?;
    assert!(matches!(
        run.events.try_recv(),
        Ok(ChatEvent::ToolCallStart { .. })
    ));
    assert!(matches!(
        run.events.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
    assert!(!child.is_cancelled());
    assert_eq!(graph.get_all_objects()?.len(), 3);
    let edges = graph.get_all_edges()?;
    assert_eq!(edges.len(), 2);
    let link = edges
        .iter()
        .find(|e| e.edge_type.as_str() == "shared_with")
        .unwrap();
    assert_eq!(
        link.from_anchor.as_deref(),
        Some(&EdgeAnchor::new("secrets", "tunnel"))
    );
    assert_eq!(link.metadata["message"], "The tunnel is not private.");
    assert!(graph.find_by_name_only("After")?.is_empty());
    run.cancellation.cancel();
    timeout_at(deadline, child.cancelled())
        .await
        .context("Stop did not reach Pi")?;
    timeout_at(deadline, live::interrupted(run)).await??;
    assert!(Instant::now() < deadline, "late Stop acknowledgement");
    let mut receipts = author_receipts(&report.resolve(), false);
    assert_eq!(receipts[4]["edges"], json!([EdgeKey::from(link)]));
    for receipt in &mut receipts {
        receipt["replayed"] = json!(true);
    }
    drop(graph);

    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let (queue, embeddings) = crate::tests::counting_embedding_queue();
    let agent = Arc::new(embedded_with_queue(graph.clone(), queue)?);
    let mut events = graph.subscribe_changes();
    let revision = graph.canvas_revision();
    let mut after = None;
    let mut indexed = 0;
    for replay_tail in [false, true] {
        let (reply, attempts) = reported(
            &agent,
            &serde_json::from_slice(&original)?,
            serde_json::from_slice(&binding)?,
        )
        .await?;
        assert_eq!(reply["refused"], json!([]), "{reply}");
        assert_eq!(attempts.len(), 6, "{reply}");
        assert_eq!(author_receipts(&attempts[..5], true), receipts);
        let tail = saved_receipt(&attempts[5], 9, WriteOperation::UpsertNode, replay_tail);
        let mut expected = receipts.clone();
        expected.push(tail.clone());
        assert_eq!(reply["committed"], json!(expected));
        let returned: Value =
            serde_json::from_str(reply["value"].as_str().context("missing JS return")?)?;
        assert_eq!(returned["receipts"], json!(receipts));
        let added = graph.find_by_name_only("After")?;
        assert_eq!(added.len(), 1);
        assert_eq!(tail["node_id"], json!(added[0].id));
        if let Some(previous) = &after {
            assert_eq!(previous, &tail["operation_id"]);
            assert_eq!(
                embeddings.load(Ordering::SeqCst),
                indexed,
                "replay re-embedded a saved item"
            );
        } else {
            assert_eq!(
                events.try_recv()?,
                GraphChange::ObjectUpserted {
                    id: added[0].id,
                    created: true
                }
            );
            after = Some(tail["operation_id"].clone());
            indexed = embeddings.load(Ordering::SeqCst);
            assert!(indexed > 0, "missing write did not exercise indexing");
        }
        assert!(matches!(
            events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
        assert_eq!(graph.canvas_revision(), revision + 1);
        assert_eq!(graph.get_all_objects()?.len(), 4);
        let current = graph.get_all_edges()?;
        assert_eq!(current.len(), 2);
        for edge in &edges {
            let saved = current
                .iter()
                .find(|e| EdgeKey::from(*e) == EdgeKey::from(edge))
                .unwrap();
            assert_eq!(saved.revision_digest()?, edge.revision_digest()?);
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn caught_fail_fast_keeps_requested_creates() -> Result<()> {
    crate::tests::saved_writes::fail_fast(true, || {
        let (dir, graph) = authoring()?;
        Ok((dir, Arc::new(embedded(graph)?)))
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn uncaught_fail_fast_keeps_requested_creates() -> Result<()> {
    crate::tests::saved_writes::fail_fast(false, || {
        let (dir, graph) = authoring()?;
        Ok((dir, Arc::new(embedded(graph)?)))
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn fail_fast_waits_for_both_items_reads_and_their_continuation() -> Result<()> {
    for caught in [true, false] {
        let (_dir, graph) = authoring()?;
        let id = u_forge_core::ObjectBuilder::custom("actor".into(), "Guardian".into())
            .with_json_property(
                "secrets".into(),
                json!([{"id":"password","fact":"Nine crows."}]),
            )
            .add_to_graph(&graph)?;
        let siblings = format!("stats(), graph.items('{id}', 'secrets').then(create)");
        // The owner and schema reads occupy calls 3 and 4.
        crate::tests::saved_writes::check_continuation(
            Arc::new(embedded(graph)?),
            caught,
            &siblings,
            5,
        )
        .await?;
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn malformed_writes_are_numbered_before_the_first_valid_create() -> Result<()> {
    for argument in ["null", "[]"] {
        let (_dir, graph) = authoring()?;
        let agent = Arc::new(embedded(graph.clone())?);
        let body = script(&format!(
            r#"
            try {{ await graph.upsert_node({argument}); }} catch {{}}
            return await graph.upsert_node({{name:"Mara",object_type:"actor"}});
        "#
        ));
        let binding = graph.begin_mutation_run(None, true)?;
        for replay in [false, true] {
            let (reply, attempts) = reported(&agent, &body, binding.clone()).await?;
            assert_eq!(reply["refused"], json!([1]), "{reply}");
            assert_eq!(attempts.len(), 2);
            assert_eq!(attempts[0].script_call, Some(1));
            let WriteStatus::Refused(reason) = attempts[0].status else {
                panic!("{attempts:?}")
            };
            assert_eq!(
                reply["write_refusals"],
                json!({"1":{"operation":"upsert_node","reason":reason}})
            );
            let receipt = saved_receipt(&attempts[1], 2, WriteOperation::UpsertNode, replay);
            assert_eq!(reply["committed"], json!([receipt]));
            assert_eq!(
                serde_json::from_str::<Value>(reply["value"].as_str().context("missing return")?)?,
                receipt
            );
            assert_eq!(graph.find_by_name_only("Mara")?.len(), 1);
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn only_the_initial_snapshot_is_excluded_from_script_numbers() -> Result<()> {
    let (_dir, graph) = authoring()?;
    let agent = Arc::new(embedded(graph.clone())?);
    let script = script(
        r#"
        await globalThis.tools.saved_script({});
        try { await graph.upsert_node({name:"Bad", object_type:"unknown"}); } catch {}
        return 42;
    "#,
    );
    let (reply, attempts) =
        reported(&agent, &script, graph.begin_mutation_run(None, true)?).await?;
    assert_eq!(reply["value"], "42");
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].script_call, Some(2));
    assert_eq!(reply["refused"], json!([2]), "{reply}");
    let WriteStatus::Refused(reason) = attempts[0].status else {
        panic!("{attempts:?}")
    };
    assert_eq!(
        reply["write_refusals"],
        json!({"2":{"operation":"upsert_node","reason":reason}})
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn native_writes_bind_slots_and_return_graph_identities() -> Result<()> {
    let (_dir, graph) = authoring()?;
    let agent = Arc::new(embedded(graph.clone())?);
    let binding = graph.begin_mutation_run(None, true)?;
    let (reply, attempts) = reported(&agent, &script(AUTHOR), binding).await?;
    check_author(&graph, &reply, &attempts)
}

fn check_author(graph: &KnowledgeGraph, reply: &Value, attempts: &[WriteAttempt]) -> Result<()> {
    assert_eq!(reply["refused"], json!([]), "{reply}");
    assert_eq!(attempts.len(), 5, "{reply}");
    let expected = author_receipts(attempts, false);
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
