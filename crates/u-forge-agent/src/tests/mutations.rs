use super::*;
use crate::stream::AgentTools;
use crate::tools::mutation::{EdgeWrite, NodeWrite};
use crate::{MutationDelivery, UpsertEdgeTool, UpsertNodeTool};

#[test]
fn conflicting_retry_gives_the_same_recovery_before_and_during_commit() -> anyhow::Result<()> {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let binding = graph.begin_mutation_run(None, true)?;
    let request = |name| {
        binding.request(
            0,
            "upsert_node",
            json!({"name":name,"object_type":"location"}),
        )
    };
    let edit = |name: &str| graph.begin_create(ObjectMetadata::new("location".into(), name.into()));
    let log = crate::report::WriteLog::default();
    let retry = request("Dock")?;
    let attempt = log.begin(crate::WriteOperation::UpsertNode, None);
    assert!(attempt.lookup(&graph, &retry)?.is_none());
    let token = CancellationToken::new();
    graph.commit_mutation(&request("Port")?, &edit("Port"), &token)?;
    assert!(matches!(
        attempt.commit(&graph, &retry, &edit("Dock"), &token),
        Err(u_forge_core::EditError::RequestConflict(_))
    ));
    assert!(matches!(
        log.begin(crate::WriteOperation::UpsertNode, None)
            .lookup(&graph, &retry),
        Err(u_forge_core::EditError::RequestConflict(_))
    ));
    let entries = log.handle(graph.clone()).resolve();
    for entry in entries {
        assert!(
            matches!(entry.status, crate::WriteStatus::Refused(reason) if reason.contains("new turn"))
        );
    }
    Ok(())
}

#[test]
fn lost_host_result_reconciles_only_the_issued_slots() -> anyhow::Result<()> {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let binding = graph.begin_mutation_run(None, true)?;
    let log = crate::report::WriteLog::default();
    let report = log.handle(graph.clone());
    for slot in [0, 1] {
        let request = binding.request(
            slot,
            "upsert_node",
            json!({"name":"Port","object_type":"location"}),
        )?;
        let attempt = log.begin(crate::WriteOperation::UpsertNode, Some(slot + 1));
        assert!(attempt.lookup(&graph, &request)?.is_none());
        if slot == 0 {
            // Simulate the instant after graph publication but before the
            // detached host records the returned receipt.
            let edit = graph.begin_create(ObjectMetadata::new("location".into(), "Port".into()));
            graph.commit_mutation(&request, &edit, &CancellationToken::new())?;
        }
    }
    let entries = report.resolve();
    let port = graph.find_by_name_only("Port")?[0].id;
    assert!(
        matches!(entries[0].status, crate::WriteStatus::Saved { node, replayed: None, .. } if node == port)
    );
    assert!(matches!(entries[1].status, crate::WriteStatus::Unconfirmed));
    Ok(())
}

#[tokio::test]
async fn committed_mutations_share_slots_across_host_and_rig_replay() -> anyhow::Result<()> {
    let (graph, _dir, guardian, _, _) = graph_with_edge_contract();
    let (queue, _) = counting_embedding_queue();
    let binding = graph.begin_mutation_run(None, true)?;
    let turn = || AgentTools::new(binding.clone(), graph.ontology(), CancellationToken::new());
    let create = json!({"object_type":"location","name":"Moonhaven"});
    let mut first = None;
    for replay in [false, true] {
        let tools = turn();
        let nodes = UpsertNodeTool::new(graph.clone(), queue.clone(), None)
            .during_generation(tools.clone());
        let edges = UpsertEdgeTool::new(graph.clone(), queue.clone(), None)
            .during_generation(tools.clone());
        let source = graph.find_by_name_only("Guardian")?[0].id;
        assert_eq!(source, guardian);
        let created = nodes.upsert(create.clone().try_into()?, None).await?;
        let id = created.node_id;
        assert_eq!(graph.get_object(id)?.unwrap().name, "Moonhaven");
        let link = json!({"source":source,"target":id,"edge_type":"protects"});
        let linked = edges.upsert(link.clone().try_into()?, None).await?;
        assert_eq!(linked.edges.len(), 1);
        assert_eq!((linked.edges[0].from, linked.edges[0].to), (source, id));
        let update = json!({"node_id":id,"object_type":"location","name":"Moonhaven",
            "properties":{"description":"A sheltered port"}});
        let updated = nodes.upsert(update.clone().try_into()?, None).await?;
        assert_eq!(updated.node_id, id);
        for outcome in [&created, &linked, &updated] {
            assert_eq!(outcome.replayed, replay);
            assert!(serde_json::to_value(outcome)?.get("message").is_none());
        }
        // Pre-host receipt identity uses the original tool name and decoded DTO,
        // including absent optionals serialized as null, not the raw payload.
        let old_create = binding.request(
            0,
            "upsert_node",
            serde_json::from_value::<crate::tools::UpsertNodeArgs>(create.clone())?,
        )?;
        let old_link = binding.request(
            1,
            "upsert_edge",
            json!({"source":source,"target":id,"edge_type":"protects","weight":null}),
        )?;
        assert_eq!(graph.lookup_mutation(&old_create)?.unwrap().node, id);
        assert_eq!(
            graph.lookup_mutation(&old_link)?.unwrap().edges,
            linked.edges
        );
        let identities = (
            id,
            created.operation_id,
            linked.operation_id,
            updated.operation_id,
        );
        if let Some(original) = &first {
            assert_eq!(original, &identities);
        }
        first = Some(identities);
        // A later invalid endpoint pair must not roll back earlier writes.
        let invalid = json!({"source":id,"target":source,"edge_type":"protects"});
        assert!(
            edges
                .upsert(invalid.try_into()?, None)
                .await
                .unwrap_err()
                .to_string()
                .contains("endpoint pair")
        );
        assert_eq!(graph.find_by_name_only("Moonhaven")?.len(), 1);
        assert_eq!(graph.get_all_edges()?.len(), 1);
        assert_eq!(
            graph.get_object(id)?.unwrap().properties["description"],
            "A sheltered port"
        );
        assert_eq!(tools.take_pending().is_some(), !replay);
        let writes = tools.writes.handle(graph.clone()).resolve();
        assert_eq!(writes.len(), 4);
        assert!(writes.iter().all(|entry| entry.script_call.is_none()));
        assert!(
            matches!(&writes[1].status, crate::WriteStatus::Saved { edges, replayed: Some(previous), .. }
            if edges == &linked.edges && *previous == replay)
        );
        assert!(
            matches!(writes[3].status, crate::WriteStatus::Refused(reason) if reason.contains("direction"))
        );

        // Retry the same sequence with Rig calls on either side of a host call.
        let retry = turn();
        let nodes = UpsertNodeTool::new(graph.clone(), queue.clone(), None)
            .during_generation(retry.clone());
        let edges = UpsertEdgeTool::new(graph.clone(), queue.clone(), None)
            .during_generation(retry.clone());
        let mut ctx = ToolContext::new();
        assert!(
            nodes
                .call(&mut ctx, create.clone())
                .await?
                .contains("(replay)")
        );
        assert!(edges.upsert(link.try_into()?, None).await?.replayed);
        assert!(nodes.call(&mut ctx, update).await?.contains("(replay)"));
        assert!(retry.take_pending().is_none());
    }
    let nodes = UpsertNodeTool::new(graph.clone(), queue, None).during_generation(turn());
    let changed = json!({"object_type":"location","name":"Different"});
    assert!(
        nodes
            .upsert(changed.try_into()?, None)
            .await
            .unwrap_err()
            .to_string()
            .contains("different operation")
    );
    assert!(graph.find_by_name_only("Different")?.is_empty());
    Ok(())
}

#[tokio::test]
async fn host_never_mints_a_grant_or_accepts_delivery_or_ontology_input() -> anyhow::Result<()> {
    let (graph, _dir, guardian, sanctum, _) = graph_with_edge_contract();
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let nodes = UpsertNodeTool::new(graph.clone(), queue.clone(), None);
    let edges = UpsertEdgeTool::new(graph.clone(), queue, None);
    let create = json!({"object_type":"location","name":"Forbidden"});
    let link = json!({"source":guardian,"target":sanctum,"edge_type":"protects"});
    assert!(
        NodeWrite::try_from(json!({"object_type":"location","name":"Forbidden","ontology":{}}))
            .is_err()
    );
    assert!(
        EdgeWrite::try_from(
            json!({"source":guardian,"target":sanctum,"edge_type":"protects","slot":0})
        )
        .is_err()
    );
    let mut ctx = ToolContext::new();
    assert!(nodes.call(&mut ctx, create.clone()).await.is_err());
    assert!(edges.call(&mut ctx, link.clone()).await.is_err());
    let private = nodes.map_error(crate::ToolError::Diagnostic(
        "private storage detail".into(),
    ));
    assert!(
        !private
            .model_output()
            .render()
            .contains("private storage detail")
    );
    for writable in [None, Some(false), Some(true)] {
        let (nodes, edges) = if let Some(writable) = writable {
            let token = CancellationToken::new();
            if writable {
                token.cancel();
            }
            let tools = AgentTools::new(
                graph.begin_mutation_run(None, writable)?,
                graph.ontology(),
                token,
            );
            (
                nodes.clone().during_generation(tools.clone()),
                edges.clone().during_generation(tools),
            )
        } else {
            (nodes.clone(), edges.clone())
        };
        assert!(
            nodes
                .upsert(create.clone().try_into()?, None)
                .await
                .is_err()
        );
        assert!(edges.upsert(link.clone().try_into()?, None).await.is_err());
    }
    assert!(graph.find_by_name_only("Forbidden")?.is_empty());
    assert!(graph.get_all_edges()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn assistant_cannot_resolve_imported_text_or_record_a_success_for_it() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(location_world::world(dir.path(), Some("Windport"), None).await?);
    let source = graph.find_by_name("npc", location_world::WARDEN)?.remove(0);
    let target = graph.find_by_name("location", location_world::VAULT)?[0].id;
    let args = json!({"source":source.id,"target":target,"edge_type":"located_in"});
    let run = graph.begin_mutation_run(Some(source.id), true)?;
    let request = run.request(0, UpsertEdgeTool::NAME, &args)?;
    let mut ctx = ToolContext::new();
    let delivery = MutationDelivery { run, slot: 0 };
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let tool = UpsertEdgeTool::new(graph.clone(), queue, None).with_delivery(delivery);
    let err = tool.call(&mut ctx, args).await.unwrap_err();
    assert!(err.to_string().contains("Confirm the target ID"), "{err}");
    assert_eq!(graph.get_object(source.id)?.unwrap(), source);
    assert!(graph.get_relationships(source.id)?.is_empty());
    assert!(graph.lookup_mutation(&request)?.is_none());
    Ok(())
}

#[tokio::test]
async fn explicit_targets_survive_selection_changes_but_not_deletion_or_revocation() {
    let (graph, _dir, selected, other, _) = graph_with_edge_contract();
    let run = graph.begin_mutation_run(Some(selected), true).unwrap();
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let tool = UpsertNodeTool::new(graph.clone(), queue.clone(), None);
    let mut ctx = ToolContext::new();
    let explicit = json!({"node_id":other.to_string(),"name":"Westhaven","object_type":"location"});
    let delivery = MutationDelivery {
        run: graph.begin_mutation_run(None, false).unwrap(),
        slot: 0,
    };
    assert!(
        tool.clone()
            .with_delivery(delivery)
            .call(&mut ctx, explicit.clone())
            .await
            .unwrap_err()
            .to_string()
            .contains("Read-only")
    );
    graph
        .add_object(ObjectMetadata::new("character".into(), "Unrelated".into()))
        .unwrap();
    let delivery = MutationDelivery {
        run: run.clone(),
        slot: 0,
    };
    tool.with_delivery(delivery)
        .call(&mut ctx, explicit)
        .await
        .unwrap();
    assert_eq!(graph.get_object(other).unwrap().unwrap().name, "Westhaven");
    assert_eq!(
        graph.get_object(selected).unwrap().unwrap().name,
        "Guardian"
    );
    graph.delete_object(selected).unwrap();
    graph
        .add_object(ObjectMetadata::new(
            "character".into(),
            selected.to_string(),
        ))
        .unwrap();
    let delivery = MutationDelivery { run, slot: 1 };
    let link = UpsertEdgeTool::new(graph.clone(), queue, None).with_delivery(delivery);
    let error = link
        .call(
            &mut ctx,
            json!({"source":selected.to_string(),"target":"Westhaven","edge_type":"protects"}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no longer exists"));
    assert!(graph.get_all_edges().unwrap().is_empty());
}

#[tokio::test]
async fn selected_rename_then_edge_uses_only_the_committed_post_image() {
    for (restart, external) in [(false, false), (true, false), (false, true), (true, true)] {
        let (mut graph, dir, guardian, sanctum, _) = graph_with_edge_contract();
        let binding =
            serde_json::to_string(&graph.begin_mutation_run(Some(guardian), true).unwrap())
                .unwrap();
        let queue = Arc::new(InferenceQueueBuilder::new().build());
        let mut ctx = ToolContext::new();
        for attempt in 0..=usize::from(restart) {
            if attempt == 1 {
                drop(graph);
                graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
            }
            let tools = crate::stream::AgentTools::new(
                serde_json::from_str(&binding).unwrap(),
                graph.ontology(),
                CancellationToken::new(),
            );
            let result = UpsertNodeTool::new(graph.clone(), queue.clone(), None)
                .during_generation(tools.clone())
                .call(
                    &mut ctx,
                    json!({"node_id":guardian,"name":"Warden","object_type":"character"}),
                )
                .await
                .unwrap();
            assert_eq!(result.contains("replay"), attempt == 1);
            if external && attempt == 0 {
                let mut edit = graph.begin_patch(guardian).unwrap();
                edit.node.name = "Outside edit".into();
                graph.commit_edit(&edit, &CancellationToken::new()).unwrap();
            }
            if restart && attempt == 0 {
                continue;
            }
            let report = tools.writes.handle(graph.clone());
            let edge = UpsertEdgeTool::new(graph.clone(), queue.clone(), None)
                .during_generation(tools)
                .call(
                    &mut ctx,
                    json!({"source":guardian,"target":sanctum,"edge_type":"protects"}),
                )
                .await;
            if external {
                assert!(edge.unwrap_err().to_string().contains("changed since"));
                assert!(matches!(
                    &report.resolve().last().unwrap().status,
                    crate::WriteStatus::Refused(reason) if reason.contains("changed") && reason.contains("new turn")
                ));
                assert!(graph.get_all_edges().unwrap().is_empty());
            } else {
                edge.unwrap();
                assert_eq!(graph.get_all_edges().unwrap().len(), 1);
            }
        }
    }
}

#[tokio::test]
async fn identical_slots_replay_and_distinct_slots_create_even_with_identical_arguments() {
    let (graph, _dir, _, _, _) = graph_with_edge_contract();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let args = json!({"object_type":"location","name":"Echo"});
    let mut ctx = ToolContext::new();
    for attempt in 0..2 {
        let tools = crate::stream::AgentTools::new(
            binding.clone(),
            graph.ontology(),
            CancellationToken::new(),
        );
        let create = UpsertNodeTool::new(
            graph.clone(),
            Arc::new(InferenceQueueBuilder::new().build()),
            None,
        )
        .during_generation(tools);
        for _ in 0..2 {
            let result = create.call(&mut ctx, args.clone()).await.unwrap();
            assert_eq!(result.contains("replay"), attempt == 1);
            assert!(result.contains("Fields: /name /object_type"));
        }
        assert_eq!(graph.find_by_name_only("Echo").unwrap().len(), 2);
    }
    let delivery = MutationDelivery {
        run: binding,
        slot: 0,
    };
    let create = UpsertNodeTool::new(
        graph.clone(),
        Arc::new(InferenceQueueBuilder::new().build()),
        None,
    );
    let error = create
        .with_delivery(delivery)
        .call(
            &mut ctx,
            json!({"object_type":"location","name":"Different"}),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("different operation"));
    assert!(graph.find_by_name_only("Different").unwrap().is_empty());
}

#[tokio::test]
async fn edge_replay_uses_committed_identities_and_current_readiness_not_live_names() {
    let (graph, dir, guardian, sanctum, _) = graph_with_edge_contract();
    let mut ctx = ToolContext::new();
    let delivery = MutationDelivery {
        run: graph.begin_mutation_run(None, true).unwrap(),
        slot: 0,
    };
    let args = json!({"source":"Guardian","target":"Sanctum","edge_type":"protects"});
    let offline = || Arc::new(InferenceQueueBuilder::new().build());
    let saved = UpsertEdgeTool::new(graph.clone(), offline(), None)
        .with_delivery(delivery.clone())
        .call(&mut ctx, args.clone())
        .await
        .unwrap();
    assert!(saved.contains("Keyword search current"));
    graph.delete_object(sanctum).unwrap();
    graph
        .add_object(ObjectMetadata::new("location".into(), "Sanctum".into()))
        .unwrap();
    drop(graph);
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let replay = UpsertEdgeTool::new(graph.clone(), offline(), None)
        .with_delivery(delivery.clone())
        .call(&mut ctx, args)
        .await
        .unwrap();
    assert!(replay.contains(&format!("{guardian} -[protects]-> {sanctum}")));
    assert!(
        replay.contains("Keyword indexing pending")
            && replay.contains("Semantic indexing unavailable")
    );
    assert!(graph.search_pending().unwrap());
    assert!(graph.get_all_edges().unwrap().is_empty());
}
