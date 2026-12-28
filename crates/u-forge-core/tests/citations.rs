//! Ordinary citations belong to the persisted world, not its directory.

use anyhow::Result;
use tempfile::tempdir;
use u_forge_core::{
    ChunkType, KnowledgeGraph, KnowledgeGraphStorage, ObjectBuilder, ObjectId, ObjectMetadata,
};

fn echo(cue: &str) -> ObjectMetadata {
    ObjectBuilder::custom("place".into(), "Echo [North]".into())
        .with_description(cue.into())
        .build()
}

fn check(graph: &KnowledgeGraph, id: ObjectId, handle: &str) -> Result<()> {
    let origin = graph.world_id()?;
    assert_eq!(graph.citation_handle(origin, id)?.as_deref(), Some(handle));
    assert_eq!(graph.resolve_citation_handle(origin, handle)?, Some(id));
    Ok(())
}

#[test]
fn matched_notes_distinguish_same_name_locations_by_owner_id() -> Result<()> {
    let root = tempdir()?;
    let graph = KnowledgeGraph::new(root.path())?;
    let mut expected = std::collections::HashMap::new();
    for (note, handle) in [
        ("pier salt", "location:echo-north"),
        ("pier iron", "location:echo-north-2"),
    ] {
        let id = ObjectBuilder::location("Echo [North]".into()).add_to_graph(&graph)?;
        let chunk = graph.add_text_chunk(id, note.into(), ChunkType::UserNote)?[0];
        expected.insert(note, (chunk, id, handle));
    }

    // Join evidence by UUID, not by rank or by parsing the bracketed name.
    for (chunk, owner, text) in graph.search_chunks_fts("pier", 2)? {
        let (expected_chunk, expected_owner, handle) = expected.remove(text.as_str()).unwrap();
        assert_eq!((chunk, owner), (expected_chunk, expected_owner));
        check(&graph, owner, handle)?;
    }
    assert!(expected.is_empty());
    Ok(())
}

#[test]
fn duplicate_places_keep_distinct_exact_handles_across_rename_and_reopen() -> Result<()> {
    let root = tempdir()?;
    let graph = KnowledgeGraph::new(root.path())?;
    let origin = graph.world_id()?;
    let harbor = graph.add_object(echo("Tidal port"))?;
    let ridge = graph.add_object(echo("Mountain pass"))?;
    assert_ne!(harbor, ridge);
    check(&graph, harbor, "place:echo-north")?;
    check(&graph, ridge, "place:echo-north-2")?;
    for miss in [
        "Echo [North]",
        "place:Echo-North",
        "place:echo-north ",
        "place:echo",
        "place:echo-north-1",
    ] {
        assert_eq!(graph.resolve_citation_handle(origin, miss)?, None, "{miss}");
    }

    let mut edited = graph.get_object(harbor)?.unwrap();
    edited.name = "Port Royal".into();
    edited.object_type = "settlement".into();
    graph.update_object(edited)?;
    drop(graph);
    let graph = KnowledgeGraph::new(root.path())?;
    assert_eq!(graph.world_id()?, origin);
    check(&graph, harbor, "place:echo-north")?;
    check(&graph, ridge, "place:echo-north-2")?;
    assert_eq!(
        graph.resolve_citation_handle(origin, "settlement:port-royal")?,
        None
    );

    graph.delete_object(harbor)?;
    assert_eq!(graph.citation_handle(origin, harbor)?, None);
    drop(graph);
    let graph = KnowledgeGraph::new(root.path())?;
    let replacement = graph.add_object(echo("New port"))?;
    assert_ne!(harbor, replacement);
    check(&graph, replacement, "place:echo-north-3")?;
    check(&graph, ridge, "place:echo-north-2")?;
    assert_eq!(
        graph.resolve_citation_handle(origin, "place:echo-north")?,
        None
    );
    Ok(())
}

#[test]
fn upserts_preserve_handles_and_skip_natural_suffix_collisions() -> Result<()> {
    let root = tempdir()?;
    let storage = KnowledgeGraphStorage::new(root.path())?;
    let mut first = echo("Tidal port");
    let numbered = ObjectBuilder::custom("place".into(), "Echo North 2".into()).build();
    let other = echo("Mountain pass");
    storage.upsert_nodes(&[first.clone(), numbered.clone(), other.clone()])?;
    first.name = "New name".into();
    storage.upsert_node(first.clone())?;
    let graph = KnowledgeGraph::new(root.path())?;
    check(&graph, first.id, "place:echo-north")?;
    check(&graph, numbered.id, "place:echo-north-2")?;
    check(&graph, other.id, "place:echo-north-3")?;
    let actor =
        ObjectBuilder::custom("actor".into(), "Echo [North]".into()).add_to_graph(&graph)?;
    check(&graph, actor, "actor:echo-north")?;
    let place =
        ObjectBuilder::custom("Port City".into(), "Québec / 北".into()).add_to_graph(&graph)?;
    check(&graph, place, "port-city:québec-北")?;
    let unnamed = ObjectBuilder::custom("place".into(), "?!".into()).add_to_graph(&graph)?;
    check(&graph, unnamed, "place:unnamed")
}

#[test]
fn clearing_nodes_keeps_the_world_but_replacing_it_at_the_same_path_does_not() -> Result<()> {
    let root = tempdir()?;
    let path = root.path().join("active");
    let graph = KnowledgeGraph::new(&path)?;
    let origin = graph.world_id()?;
    let node = echo("Tidal port");
    graph.add_object(node.clone())?;
    check(&graph, node.id, "place:echo-north")?;
    graph.clear_data()?;
    assert_eq!(graph.world_id()?, origin);
    graph.add_object(node.clone())?;
    check(&graph, node.id, "place:echo-north-2")?;
    graph.clear_all()?;
    drop(graph);
    let graph = KnowledgeGraph::new(&path)?;
    assert_eq!(graph.world_id()?, origin);
    graph.add_object(node.clone())?;
    check(&graph, node.id, "place:echo-north-3")?;
    for retired in ["place:echo-north", "place:echo-north-2"] {
        assert_eq!(graph.resolve_citation_handle(origin, retired)?, None);
    }
    drop(graph);

    let moved = root.path().join("moved");
    std::fs::rename(&path, &moved)?;
    let replacement = KnowledgeGraph::new(&path)?;
    assert_ne!(replacement.world_id()?, origin);
    let id = replacement.add_object(echo("Different world"))?;
    check(&replacement, id, "place:echo-north")?;
    assert_eq!(replacement.citation_handle(origin, id)?, None);
    assert_eq!(
        replacement.resolve_citation_handle(origin, "place:echo-north")?,
        None
    );
    let original = KnowledgeGraph::new(&moved)?;
    assert_eq!(original.world_id()?, origin);
    check(&original, node.id, "place:echo-north-3")?;
    Ok(())
}
