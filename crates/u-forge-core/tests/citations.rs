//! Ordinary citations belong to the persisted world, not its directory.

use anyhow::Result;
use tempfile::tempdir;
use u_forge_core::{KnowledgeGraph, ObjectBuilder};

#[test]
fn clearing_nodes_keeps_the_world_but_replacing_it_at_the_same_path_does_not() -> Result<()> {
    let root = tempdir()?;
    let path = root.path().join("active");
    let graph = KnowledgeGraph::new(&path)?;
    let origin = graph.world_id()?;
    ObjectBuilder::custom("place".into(), "Echo [North]".into()).add_to_graph(&graph)?;
    graph.clear_data()?;
    assert_eq!(graph.world_id()?, origin);
    graph.clear_all()?;
    drop(graph);
    assert_eq!(KnowledgeGraph::new(&path)?.world_id()?, origin);

    let moved = root.path().join("moved");
    std::fs::rename(&path, &moved)?;
    let replacement = KnowledgeGraph::new(&path)?;
    assert_ne!(replacement.world_id()?, origin);
    assert_eq!(KnowledgeGraph::new(&moved)?.world_id()?, origin);
    Ok(())
}
