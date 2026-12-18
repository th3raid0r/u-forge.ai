use super::*;
use crate::{MutationDelivery, UpsertEdgeTool, UpsertNodeTool};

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
    ctx.insert(MutationDelivery { run, slot: 0 });
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let tool = UpsertEdgeTool::new(graph.clone(), queue, None);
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
    ctx.insert(MutationDelivery {
        run: graph.begin_mutation_run(None, false).unwrap(),
        slot: 0,
    });
    assert!(
        tool.call(&mut ctx, explicit.clone())
            .await
            .unwrap_err()
            .to_string()
            .contains("Read-only")
    );
    graph
        .add_object(ObjectMetadata::new("character".into(), "Unrelated".into()))
        .unwrap();
    ctx.insert(MutationDelivery {
        run: run.clone(),
        slot: 0,
    });
    tool.call(&mut ctx, explicit).await.unwrap();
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
    ctx.insert(MutationDelivery { run, slot: 1 });
    let link = UpsertEdgeTool::new(graph.clone(), queue, None);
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
            let edge = UpsertEdgeTool::new(graph.clone(), queue.clone(), None)
                .during_generation(tools)
                .call(
                    &mut ctx,
                    json!({"source":guardian,"target":sanctum,"edge_type":"protects"}),
                )
                .await;
            if external {
                assert!(edge.unwrap_err().to_string().contains("changed since"));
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
    ctx.insert(MutationDelivery {
        run: binding,
        slot: 0,
    });
    let create = UpsertNodeTool::new(
        graph.clone(),
        Arc::new(InferenceQueueBuilder::new().build()),
        None,
    );
    let error = create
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
    ctx.insert(MutationDelivery {
        run: graph.begin_mutation_run(None, true).unwrap(),
        slot: 0,
    });
    let args = json!({"source":"Guardian","target":"Sanctum","edge_type":"protects"});
    let offline = || Arc::new(InferenceQueueBuilder::new().build());
    let saved = UpsertEdgeTool::new(graph.clone(), offline(), None)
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
