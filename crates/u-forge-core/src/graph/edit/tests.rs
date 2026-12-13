use super::*;
use crate::{ChunkType, EdgeTypeSchema, ObjectTypeSchema, SchemaDefinition};
use rusqlite::hooks::Action;
use tempfile::{TempDir, tempdir};
use tokio::sync::broadcast::{Receiver, error::TryRecvError};

fn schema() -> SchemaDefinition {
    let mut schema = SchemaDefinition::new("services".into(), "1".into(), String::new());
    for label in ["Service", "Team", "Project"] {
        schema.add_object_type(
            label.into(),
            ObjectTypeSchema::new(label.into(), String::new()),
        );
    }
    for (label, target) in [("owned_by", "Team"), ("depends_on", "Service")] {
        schema.add_edge_type(
            label.into(),
            EdgeTypeSchema::new(label.into(), String::new())
                .with_source_types(vec!["Service".into()])
                .with_target_types(vec![target.into()]),
        );
    }
    schema
}

fn world() -> anyhow::Result<(TempDir, KnowledgeGraph)> {
    let dir = tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    graph.get_schema_manager().save_schema(&schema())?;
    Ok((dir, graph))
}

fn node(kind: &str, name: &str) -> ObjectMetadata {
    ObjectMetadata::new(kind.into(), name.into())
}

fn edge(from: ObjectId, label: &str, to: ObjectId) -> Edge {
    Edge::new(from, to, EdgeType::new(label))
}

fn ownership(graph: &KnowledgeGraph) -> anyhow::Result<Edge> {
    let service = graph.add_object(node("Service", "Store"))?;
    let team = graph.add_object(node("Team", "Accounts"))?;
    graph.connect_objects_str(service, team, "owned_by")?;
    Ok(graph.get_relationships(service)?.pop().unwrap())
}

fn quiet(events: &mut Receiver<GraphChange>) {
    assert_eq!(events.try_recv(), Err(TryRecvError::Empty));
}

fn commit(graph: &KnowledgeGraph, edit: &GraphEdit) -> Result<EditReceipt, EditError> {
    graph.commit_edit(edit, &CancellationToken::new())
}

#[test]
fn create_with_assigned_id_and_self_loop_publishes_once_then_noop_is_silent() -> anyhow::Result<()>
{
    let (_dir, graph) = world()?;
    let mut events = graph.subscribe_changes();
    let mut create = graph.begin_create(node("Service", "Cache"));
    let id = create.node.id;
    let loopback = edge(id, "depends_on", id);
    create.edges.push(EdgeEdit::Put(loopback.clone()));
    assert!(graph.get_object(id)?.is_none());
    let receipt = commit(&graph, &create)?;
    assert_eq!(receipt.operation_id, create.operation_id);
    assert_eq!(
        receipt.changes,
        [
            GraphChange::ObjectUpserted { id, created: true },
            GraphChange::EdgeUpserted(loopback.clone()),
        ]
    );
    assert_eq!(receipt.affected_ids, HashSet::from([id]));
    assert_eq!(receipt.committed.edges().len(), 1);
    assert_eq!(graph.get_relationships(id)?, [loopback.clone()]);
    for event in receipt.changes {
        assert_eq!(events.try_recv()?, event);
    }
    assert!(matches!(commit(&graph, &create), Err(EditError::AlreadyExists(found)) if found == id));
    assert!(graph.add_object(create.node.clone()).is_err());
    let mut patch = receipt.committed.patch();
    patch.edges.push(EdgeEdit::Put(loopback));
    let noop = commit(&graph, &patch)?;
    assert!(noop.changes.is_empty() && noop.affected_ids.is_empty());
    assert_eq!(noop.committed.node(), &create.node);
    assert_eq!(graph.get_all_edges()?.len(), 1);
    patch.node.object_type = "Team".into();
    assert!(matches!(
        commit(&graph, &patch),
        Err(EditError::InvalidEdge { .. })
    ));
    quiet(&mut events);
    Ok(())
}

#[test]
fn replacement_commits_only_the_diff_and_keeps_layout_notes_and_cascades() -> anyhow::Result<()> {
    let (dir, graph) = world()?;
    let old = ownership(&graph)?;
    let id = old.from;
    let team = graph.add_object(node("Team", "Audit"))?;
    graph.save_layout(&[(id, 3., 5.)])?;
    let text = graph.add_text_chunk(id, "Independent notes".into(), ChunkType::UserNote)?;
    let mut edit = graph.begin_patch(id)?;
    edit.node.name = "New Store".into();
    let replacement = edge(id, "owned_by", team).with_weight(0.75);
    edit.edges = vec![
        EdgeEdit::Remove((&old).into()),
        EdgeEdit::Put(replacement.clone()),
    ];
    let mut events = graph.subscribe_changes();
    let receipt = commit(&graph, &edit)?;
    assert_eq!(receipt.affected_ids, HashSet::from([id, old.to, team]));
    assert_eq!(
        receipt.changes,
        [
            GraphChange::ObjectUpserted { id, created: false },
            GraphChange::EdgeDeleted {
                from: id,
                to: old.to,
                edge_type: "owned_by".into()
            },
            GraphChange::EdgeUpserted(replacement.clone()),
        ]
    );
    for event in receipt.changes {
        assert_eq!(events.try_recv()?, event);
    }
    quiet(&mut events);

    let reopened = KnowledgeGraph::new(dir.path())?;
    assert_eq!(
        reopened.get_object(id)?.as_ref(),
        Some(receipt.committed.node())
    );
    assert_eq!(receipt.committed.node().name, "New Store");
    assert_eq!(receipt.committed.node().created_at, edit.node.created_at);
    assert_eq!(reopened.get_all_edges()?, [replacement]);
    assert_eq!(reopened.load_layout()?[&id], (3., 5.));
    assert_eq!(reopened.get_text_chunks(id)?[0].id, text[0]);
    reopened.delete_object(id)?;
    assert!(reopened.get_all_edges()?.is_empty());
    assert!(reopened.get_text_chunks(id)?.is_empty());
    Ok(())
}

#[test]
fn rejected_replacements_roll_back_node_and_explicit_removal() -> anyhow::Result<()> {
    let (_dir, graph) = world()?;
    let old = ownership(&graph)?;
    let mut edit = graph.begin_patch(old.from)?;
    let mut events = graph.subscribe_changes();
    edit.node.name = "Must not stick".into();
    edit.edges = vec![
        EdgeEdit::Remove((&old).into()),
        EdgeEdit::Put(edge(old.from, "owned_by", old.from)),
    ];
    assert!(matches!(
        commit(&graph, &edit),
        Err(EditError::InvalidEdge { .. })
    ));
    let missing = ObjectId::new_v4();
    edit.edges[1] = EdgeEdit::Put(edge(old.from, "owned_by", missing));
    assert!(matches!(commit(&graph, &edit), Err(EditError::MissingEndpoint(id)) if id == missing));
    assert_eq!(
        graph.get_object(old.from)?.as_ref(),
        Some(edit.original().unwrap().node())
    );
    assert_eq!(graph.get_all_edges()?, [old]);
    quiet(&mut events);
    Ok(())
}

#[test]
fn failure_and_cancellation_after_staging_leave_no_delta_or_event() -> anyhow::Result<()> {
    let (dir, graph) = world()?;
    let old = ownership(&graph)?;
    let mut edit = graph.begin_patch(old.from)?;
    edit.node.name = "After staging".into();
    edit.edges = vec![
        EdgeEdit::Remove((&old).into()),
        EdgeEdit::Put(edge(old.from, "depends_on", old.from)),
    ];
    let mut events = graph.subscribe_changes();
    graph.storage.conn.lock().execute_batch(
        "CREATE TEMP TRIGGER fail_write BEFORE INSERT ON edges
         WHEN EXISTS(SELECT 1 FROM nodes WHERE name = 'After staging')
         BEGIN SELECT RAISE(ABORT, 'injected after node'); END;",
    )?;
    assert!(format!("{:#}", commit(&graph, &edit).unwrap_err()).contains("injected after node"));
    graph
        .storage
        .conn
        .lock()
        .execute_batch("DROP TRIGGER fail_write")?;

    let token = CancellationToken::new();
    let interrupt = token.clone();
    graph
        .storage
        .conn
        .lock()
        .update_hook(Some(move |action, _: &str, table: &str, _| {
            if action == Action::SQLITE_INSERT && table == "edges" {
                interrupt.cancel();
            }
        }))?;
    assert!(matches!(
        graph.commit_edit(&edit, &token),
        Err(EditError::Cancelled(_))
    ));
    assert!(token.is_cancelled());
    let other = KnowledgeGraph::new(dir.path())?;
    assert_eq!(
        other.get_object(old.from)?.as_ref(),
        Some(edit.original().unwrap().node())
    );
    assert_eq!(other.get_all_edges()?, [old]);
    quiet(&mut events);
    let retry = commit(&graph, &edit)?;
    assert_eq!(retry.operation_id, edit.operation_id);
    assert_eq!(retry.changes.len(), 3);
    Ok(())
}
