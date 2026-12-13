use tempfile::TempDir;
use u_forge_core::{
    ChunkType, HybridSearchConfig, KnowledgeGraph, ObjectBuilder, SearchStageStatus,
    queue::InferenceQueueBuilder, search_hybrid_response,
};

#[tokio::test]
async fn hybrid_fallback_scores_the_ranked_fts_prefix_but_semantic_only_skips_it() {
    let dir = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(dir.path()).unwrap();
    let queue = InferenceQueueBuilder::new().build();
    let add = |name: &str, text: &str| {
        let node = ObjectBuilder::location(name.into())
            .add_to_graph(&graph)
            .unwrap();
        let chunks = graph
            .add_text_chunk(node, text.into(), ChunkType::UserNote)
            .unwrap();
        (node, chunks[0])
    };
    let story = add(
        "City",
        "The Vault stands at the edge of the city by the river",
    );
    let focus = add("Archive", "Vault Vault Vault");

    for fts_limit in [1, 2] {
        let config = HybridSearchConfig {
            alpha: 0.5,
            fts_limit,
            rerank: false,
            ..Default::default()
        };
        let response = search_hybrid_response(&graph, &queue, None, "Vault?", &config)
            .await
            .unwrap();
        assert_eq!(response.outcomes.fts.status, SearchStageStatus::Applied);
        assert_eq!(
            response.outcomes.standard_semantic.status,
            SearchStageStatus::Unavailable
        );
        assert_eq!(response.results.len(), fts_limit);
        for (rank, result) in response.results.iter().enumerate() {
            let (node, chunk) = [focus, story][rank];
            assert_eq!(result.node.id, node);
            assert_eq!(result.sources.fts_rank, Some(rank));
            assert_eq!(result.matched_chunks.len(), 1);
            let evidence = &result.matched_chunks[0];
            assert_eq!(evidence.id, chunk);
            assert_eq!(evidence.fts_rank, Some(rank));
            let score = 0.5 / (60.0 + rank as f32);
            assert!((evidence.score - score).abs() < f32::EPSILON);
            assert!((result.score - score).abs() < f32::EPSILON);
        }
    }

    let semantic_only = HybridSearchConfig {
        alpha: 1.0,
        ..Default::default()
    };
    let response = search_hybrid_response(&graph, &queue, None, "Vault?", &semantic_only)
        .await
        .unwrap();
    assert_eq!(
        response.outcomes.fts.status,
        SearchStageStatus::IntentionallySkipped
    );
    assert!(response.results.is_empty());
}
