use crate::{ChunkId, ChunkType, KnowledgeGraph, ObjectBuilder, TextChunk};
use tempfile::TempDir;
use uuid::Uuid;

const STORY: &str =
    "A long story listing many sites such as the Vault at the edge of the city by the river";
const FOCUS: &str = "Vault Vault Vault";

fn assert_fts_order(first: &str, second: &str, expected_order: [usize; 2]) {
    for insertion_order in [[0, 1], [1, 0]] {
        let dir = TempDir::new().unwrap();
        let graph = KnowledgeGraph::new(dir.path()).unwrap();
        // Fix the UUIDs so a rank tie must resolve independently of SQLite rowid.
        let chunks = [(1, "A", first), (2, "B", second)].map(|(id, name, content)| {
            let node = ObjectBuilder::location(name.into())
                .add_to_graph(&graph)
                .unwrap();
            let mut chunk = TextChunk::new(node, content.into(), ChunkType::UserNote);
            chunk.id = ChunkId(Uuid::from_u128(id));
            chunk
        });
        for i in insertion_order {
            graph.storage.upsert_chunk(chunks[i].clone()).unwrap();
        }
        let expected = expected_order.map(|i| {
            let c = &chunks[i];
            (c.id, c.object_id, c.content.clone())
        });
        for limit in [1, 2] {
            assert_eq!(
                graph.search_chunks_fts("Vault", limit).unwrap(),
                expected[..limit]
            );
        }
    }
}

#[test]
fn fts_ranks_before_limiting_and_preserves_joined_rows() {
    assert_fts_order(STORY, FOCUS, [1, 0]);
}

#[test]
fn fts_breaks_rank_ties_by_chunk_id_before_limiting() {
    assert_fts_order(FOCUS, FOCUS, [0, 1]);
}
