use anyhow::Result;
use u_forge_core::{KnowledgeGraph, ObjectBuilder, graph::read::PAGE_SIZE};

#[test]
fn inventory_pages_are_bounded_repeatable_and_ordered_by_identity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let empty = graph.inventory(None)?;
    assert!(empty.items.is_empty() && empty.next_cursor.is_none());

    let mut ids = Vec::new();
    for _ in 0..2 * PAGE_SIZE {
        ids.push(ObjectBuilder::custom("actor".into(), "Echo [B]".into()).add_to_graph(&graph)?);
    }
    ids.sort_by_key(|id| id.0);
    let first = graph.inventory(None)?;
    assert_eq!(first.items.len(), PAGE_SIZE);
    assert_ne!(empty.revision, first.revision);
    let cursor = first.next_cursor.as_deref().unwrap();
    let last = graph.inventory(Some(cursor))?;
    assert_eq!(graph.inventory(Some(cursor))?, last);
    assert_eq!(last.revision, first.revision);
    assert_eq!(last.items.len(), PAGE_SIZE);
    assert!(last.next_cursor.is_none());
    let found: Vec<_> = first
        .items
        .iter()
        .chain(&last.items)
        .map(|row| row.id)
        .collect();
    assert_eq!(found, ids);
    Ok(())
}

#[test]
fn inventory_rejects_stale_cursors_including_changes_from_other_handles() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let other = KnowledgeGraph::new(dir.path())?;
    for _ in 0..=PAGE_SIZE {
        ObjectBuilder::custom("actor".into(), "Echo".into()).add_to_graph(&graph)?;
    }
    assert!(graph.inventory(Some("broken")).is_err());
    for writer in [&graph, &other] {
        let page = graph.inventory(None)?;
        let cursor = page.next_cursor.as_deref().unwrap();
        assert!(other.inventory(Some(cursor)).is_err());
        let mut row = writer.get_object(page.items[0].id)?.unwrap();
        row.name.push('!');
        writer.update_object(row)?;
        assert!(graph.inventory(Some(cursor)).is_err());
        assert_ne!(graph.inventory(None)?.revision, page.revision);
    }
    Ok(())
}
