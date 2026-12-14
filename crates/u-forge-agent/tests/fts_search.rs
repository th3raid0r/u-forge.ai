use rig::tool::{Tool, ToolContext};
use serde_json::json;
use std::sync::Arc;
use tempfile::TempDir;
use u_forge_agent::FtsSearchTool;
use u_forge_core::{ChunkType, KnowledgeGraph, ObjectBuilder};

#[tokio::test]
async fn keyword_tool_returns_the_best_node_and_its_best_chunk_first() {
    let dir = TempDir::new().unwrap();
    let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
    let city = ObjectBuilder::location("City".into())
        .add_to_graph(&graph)
        .unwrap();
    let archive = ObjectBuilder::location("Archive".into())
        .add_to_graph(&graph)
        .unwrap();
    // Put the best chunk beyond the tool's four candidates for a one-node request.
    let [city_best, _, _, _, archive_best] = [
        (city, "The Vault stands by the river"),
        (city, "A long walk to the Vault from the old gate"),
        (
            archive,
            "The records mention a Vault among many other sites",
        ),
        (city, "There are many paths through the city to the Vault"),
        (archive, "Vault Vault Vault"),
    ]
    .map(|(node, text)| {
        let ids = graph
            .add_text_chunk(node, text.into(), ChunkType::UserNote)
            .unwrap();
        assert_eq!(ids.len(), 1);
        ids[0]
    });

    let tool = FtsSearchTool::new(graph);
    for limit in [1, 2] {
        let output = tool
            .call(
                &mut ToolContext::new(),
                json!({"query": "Vault?", "limit": limit}),
            )
            .await
            .unwrap();
        let best = format!(
            "[1] Archive (location) [id: {archive}]\n  Chunk: {archive_best}\n  Matched content: Vault Vault Vault\n"
        );
        assert!(output.contains(&best), "{output}");
        assert_eq!(output.matches("Matched content:").count(), limit);
        if limit == 2 {
            let next = format!(
                "[2] City (location) [id: {city}]\n  Chunk: {city_best}\n  Matched content: The Vault stands by the river\n"
            );
            assert!(output.contains(&next), "{output}");
        }
    }
}
