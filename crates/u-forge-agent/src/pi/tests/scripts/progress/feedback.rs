use super::*;

async fn start(graph: &Arc<KnowledgeGraph>, mode: AssistantMode) -> Session {
    Session::start(graph, graph.begin_mutation_run(None, true).unwrap(), mode).await
}

#[tokio::test]
async fn repeated_edge_saves_keep_creation_and_only_publish_actual_changes() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    for weights in [vec![1., 1., 1.], vec![1., 0.5, 0.5, 0.5]] {
        let changes = graph.subscribe_changes();
        let mut run = start(&graph, AssistantMode::Tool).await;
        let mut dates = vec![];
        for weight in &weights {
            let result = run.tool("upsert_edge", json!({"source":"Guardian","target":"Sanctum","edge_type":"protects","weight":weight,"metadata":{}})).await;
            assert!(result.contains("Committed"), "{result}");
            let edges = graph.get_all_edges().unwrap();
            assert_eq!(edges.len(), 1);
            assert_eq!(edges[0].weight, *weight);
            dates.push(edges[0].created_at);
        }
        let count = changes.len();
        assert_eq!(count, 1, "timestamps: {dates:?}");
        let attempts = run.stopped("No new changes").await;
        assert!(dates.iter().all(|d| d == &dates[0]));
        assert_eq!(attempts.len(), weights.len());
        assert!(attempts.iter().all(|a| matches!(
            a.status,
            WriteStatus::Saved {
                replayed: Some(false),
                ..
            }
        )));
    }
}
