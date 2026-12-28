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
fn mutation_receipt_and_facts_share_the_cancellation_boundary() -> anyhow::Result<()> {
    let (dir, graph) = world()?;
    let run = graph.begin_mutation_run(None, true)?;
    let request = run.request(0, "create", "private value")?;
    let edit = graph.begin_create(node("Service", "private value"));
    let token = CancellationToken::new();
    let interrupt = token.clone();
    graph
        .storage
        .conn
        .lock()
        .update_hook(Some(move |action, _: &str, table: &str, _| {
            if action == Action::SQLITE_INSERT && table == "mutation_receipts" {
                interrupt.cancel();
            }
        }))?;
    let mut events = graph.subscribe_changes();
    assert!(matches!(
        graph.commit_mutation(&request, &edit, &token),
        Err(EditError::Cancelled(_))
    ));
    assert!(graph.lookup_mutation(&request)?.is_none());
    assert!(graph.get_object(edit.node.id)?.is_none());
    quiet(&mut events);
    let token = CancellationToken::new();
    let saved = graph.commit_mutation(&request, &edit, &token)?;
    assert!(saved.publication.is_some());
    events.try_recv()?;
    let ticket =
        || {
            graph.storage.conn.lock().query_row(
                "SELECT ticket FROM pending_import_index",
                [],
                |r| r.get::<_, Vec<u8>>(0),
            )
        };
    let before = ticket()?;
    let retry = graph.begin_create(node("Service", "private value"));
    let replay = graph.commit_mutation(&request, &retry, &token)?;
    assert!(replay.publication.is_none());
    assert_eq!(saved.node, replay.node);
    assert_eq!(before, ticket()?);
    quiet(&mut events);
    assert!(
        !graph
            .storage
            .conn
            .lock()
            .prepare("SELECT 1 FROM mutation_receipts WHERE outcome LIKE '%private value%'")?
            .exists([])?
    );
    drop(graph);
    let graph = KnowledgeGraph::new(dir.path())?;
    assert_eq!(graph.lookup_mutation(&request)?.unwrap().node, saved.node);
    assert!(matches!(
        graph.lookup_mutation(&run.request(0, "create", "changed")?),
        Err(EditError::RequestConflict(_))
    ));
    assert!(
        graph
            .lookup_mutation(&run.request(1, "create", "private value")?)?
            .is_none()
    );
    let (_other, successor) = world()?;
    assert!(successor.commit_mutation(&request, &retry, &token).is_err());
    assert!(successor.get_object(retry.node.id)?.is_none());
    Ok(())
}

#[test]
fn mutation_citations_require_committed_identity_even_after_reopen() -> anyhow::Result<()> {
    let (dir, graph) = world()?;
    let run = graph.begin_mutation_run(None, true)?;
    let origin = run.world_id();
    let request = run.request(0, "upsert_node", ())?;
    let service = node("Service", "Store");
    let edit = graph.begin_create(service.clone());
    let saved = graph.commit_mutation(&request, &edit, &CancellationToken::new())?;
    let op = saved.operation_id;
    drop(graph);

    let graph = KnowledgeGraph::new(dir.path())?;
    assert_eq!(
        graph.mutation_citations(origin, op)?[&saved.node],
        ("service:store".into(), "Store".into())
    );
    assert!(graph.mutation_citations(Uuid::new_v4(), op)?.is_empty());
    graph.delete_object(saved.node)?;
    graph.add_object(service)?;
    assert!(graph.mutation_citations(origin, op)?.is_empty());

    // Earlier receipts are still valid deduplication keys, not evidence of
    // the current UUID's identity.
    graph.storage.conn.lock().execute(
        "UPDATE mutation_receipts SET outcome=json_remove(outcome, '$.citation_digests') WHERE request_id=?1",
        [op.to_string()],
    )?;
    assert!(graph.mutation_citations(origin, op)?.is_empty());
    assert!(
        graph
            .commit_mutation(&request, &edit, &CancellationToken::new())?
            .publication
            .is_none()
    );
    Ok(())
}

#[test]
fn cancelled_explicit_swap_rolls_back_both_edges_and_receipt() -> anyhow::Result<()> {
    let (dir, graph) = world()?;
    let old = ownership(&graph)?;
    let next = graph.add_object(node("Team", "Treasury"))?;
    let mut edit = graph.begin_patch(old.from)?;
    let new = edge(old.from, "owned_by", next);
    edit.edges.push(EdgeEdit::Remove((&old).into()));
    edit.edges.push(EdgeEdit::Put(new.clone()));
    let delivery = Uuid::new_v4();
    let intent = (EdgeKey::from(&old), EdgeKey::from(&new));
    let request = graph.explicit_mutation_request(delivery, "replace", &intent)?;
    let token = CancellationToken::new();
    let interrupt = token.clone();
    graph
        .storage
        .conn
        .lock()
        .update_hook(Some(move |action, _: &str, table: &str, _| {
            if action == Action::SQLITE_INSERT && table == "mutation_receipts" {
                interrupt.cancel();
            }
        }))?;
    let mut events = graph.subscribe_changes();
    assert!(matches!(
        graph.commit_mutation(&request, &edit, &token),
        Err(EditError::Cancelled(_))
    ));
    quiet(&mut events);
    drop(graph);

    let graph = KnowledgeGraph::new(dir.path())?;
    let request = graph.explicit_mutation_request(delivery, "replace", &intent)?;
    assert!(graph.lookup_mutation(&request)?.is_none());
    assert_eq!(graph.get_relationships(old.from)?, vec![old.clone()]);
    let receipt = graph.commit_mutation(&request, &edit, &CancellationToken::new())?;
    assert!(receipt.publication.is_some());
    assert_eq!(graph.get_relationships(old.from)?, vec![new]);
    assert!(graph.lookup_mutation(&request)?.is_some());
    Ok(())
}

#[test]
fn edge_revision_includes_payload_without_time_or_key_changes() -> anyhow::Result<()> {
    let old = edge(ObjectId::new_v4(), "owned_by", ObjectId::new_v4());
    let changed = old
        .clone()
        .with_metadata("record".into(), "departure".into());
    assert_ne!(old.revision_digest()?, changed.revision_digest()?);
    Ok(())
}

#[test]
fn only_the_matching_selected_receipt_advances_a_turn() -> anyhow::Result<()> {
    let (dir, graph) = world()?;
    let service = graph.add_object(node("Service", "Store"))?;
    let team = graph.add_object(node("Team", "Accounts"))?;
    let mut run = graph.begin_mutation_run(Some(team), true)?;
    let mut other = graph.begin_mutation_run(Some(team), true)?;
    let request = run.request(0, "rename", team)?;
    let mut rename = graph.begin_patch(team)?;
    rename.node.name = "Ledger".into();
    let token = CancellationToken::new();
    graph.commit_mutation(&request, &rename, &token)?;
    drop(graph);

    let graph = KnowledgeGraph::new(dir.path())?;
    let saved = graph.lookup_mutation(&request)?.unwrap();
    let mut link = graph.begin_patch(service)?;
    link.edges
        .push(EdgeEdit::Put(edge(service, "owned_by", team)));
    request.advance_selection(&mut other, &saved);
    assert!(matches!(
        graph.commit_mutation(&other.request(1, "link", team)?, &link, &token),
        Err(EditError::NodeChanged(id)) if id == team
    ));
    request.advance_selection(&mut run, &saved);
    graph.commit_mutation(&run.request(1, "link", team)?, &link, &token)?;
    assert_eq!(graph.get_relationships(service)?.len(), 1);
    Ok(())
}

#[test]
fn mutation_checks_selection_and_unique_names_under_the_writer_lock() -> anyhow::Result<()> {
    let (_dir, graph) = world()?;
    let old = ownership(&graph)?;
    let run = graph.begin_mutation_run(Some(old.to), true)?;
    let mut request = run.request(0, "link", "Accounts")?;
    request.expect_name("Accounts", old.to);
    let mut edit = graph.begin_patch(old.from)?;
    edit.edges.push(EdgeEdit::Put(old.clone()));
    graph.add_object(node("Team", "Accounts"))?;
    let token = CancellationToken::new();
    assert!(
        graph
            .commit_mutation(&request, &edit, &token)
            .unwrap_err()
            .to_string()
            .contains("uniquely")
    );
    let mut target = graph.begin_patch(old.to)?;
    target.node.name = "Changed".into();
    commit(&graph, &target)?;
    assert!(
        matches!(graph.commit_mutation(&request,&edit,&token),Err(EditError::NodeChanged(id)) if id == old.to)
    );
    assert!(graph.lookup_mutation(&request)?.is_none());
    Ok(())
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
    assert_eq!(
        graph.get_relationships(id)?,
        std::slice::from_ref(&loopback)
    );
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

// The closest f64 below 1.0 must remain distinct from 1.0 in stored revisions.
const RATIO: f64 = 0.9999999999999999;

#[test]
fn numeric_receipt_can_be_reused_without_a_spurious_node_conflict() -> anyhow::Result<()> {
    let dir = tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let mut create = graph.begin_create(node("Service", "Cache"));
    create.node.properties = serde_json::json!({"ratio": RATIO});
    let receipt = commit(&graph, &create)?;
    let id = create.node.id;
    assert_eq!(receipt.committed.node(), &graph.get_object(id)?.unwrap());

    let mut rename = receipt.committed.patch();
    rename.node.name = "Store".into();
    commit(&graph, &rename)?;
    let saved = graph.get_object(id)?.unwrap();
    assert_eq!(saved.name, "Store");
    assert_eq!(saved.properties["ratio"].as_f64(), Some(RATIO));
    Ok(())
}

#[test]
fn numeric_schema_bound_survives_commit_and_reopen() -> anyhow::Result<()> {
    use crate::{PropertySchema, schema::ValidationRule};

    let dir = tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let mut definition = schema();
    let bound = ValidationRule::new().with_value_range(None, Some(RATIO));
    definition.add_object_type(
        "Meter".into(),
        ObjectTypeSchema::new("Meter".into(), String::new()).with_property(
            "ratio".into(),
            PropertySchema::number("Ratio").with_validation(bound),
        ),
    );
    graph.get_schema_manager().save_schema(&definition)?;
    let mut create = graph.begin_create(node("Meter", "Rate"));
    create.node.properties = serde_json::json!({"ratio": RATIO});
    commit(&graph, &create)?;
    drop(graph);

    let graph = KnowledgeGraph::new(dir.path())?;
    let mut patch = graph.begin_patch(create.node.id)?;
    patch.node.properties = serde_json::json!({"ratio": 1.0});
    assert!(matches!(
        commit(&graph, &patch),
        Err(EditError::InvalidNode(_))
    ));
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
    graph.refresh_search(&CancellationToken::new())?;
    assert!(!graph.search_pending()?);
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
    assert!(!other.search_pending()?);
    quiet(&mut events);
    let retry = commit(&graph, &edit)?;
    assert_eq!(retry.operation_id, edit.operation_id);
    assert_eq!(retry.changes.len(), 3);
    assert!(other.search_pending()?);
    Ok(())
}

#[test]
fn another_writer_cannot_lose_a_node_edit_or_resurrect_a_deleted_node() -> anyhow::Result<()> {
    let (dir, graph) = world()?;
    let old = ownership(&graph)?;
    let other = KnowledgeGraph::new(dir.path())?;
    let mut events = graph.subscribe_changes();
    let mut stale = graph.begin_patch(old.from)?;
    stale.node.name = "Stale draft".into();
    let mut latest = other.get_object(old.from)?.unwrap();
    latest.name = "Other author".into();
    other.update_object(latest.clone())?;
    assert!(matches!(commit(&graph, &stale), Err(EditError::NodeChanged(id)) if id == old.from));
    assert_eq!(graph.get_object(old.from)?.unwrap().name, latest.name);
    let patch = graph.begin_patch(old.from)?;
    other.delete_object(old.from)?;
    assert!(matches!(commit(&graph, &patch), Err(EditError::Deleted(id)) if id == old.from));
    assert!(graph.update_object(latest).is_err());
    assert!(graph.get_object(old.from)?.is_none());
    assert!(graph.get_all_edges()?.is_empty());
    quiet(&mut events);
    Ok(())
}

#[test]
fn touched_edge_revisions_include_payload_and_absence_but_not_unrelated_edits() -> anyhow::Result<()>
{
    let (dir, graph) = world()?;
    let old = ownership(&graph)?;
    let team = graph.add_object(node("Team", "Another team"))?;
    let other = KnowledgeGraph::new(dir.path())?;
    let mut events = graph.subscribe_changes();
    let mut edit = graph.begin_patch(old.from)?;
    edit.node.name = "Rename".into();
    edit.edges.push(EdgeEdit::Remove((&old).into()));

    // Even a replacement that preserves created_at conflicts.
    let changed = old.clone().with_weight(0.5);
    other.apply_mutation(crate::GraphMutation::UpsertEdge(changed.clone()))?;
    assert!(
        matches!(commit(&graph, &edit), Err(EditError::EdgeChanged(key)) if key == (&old).into())
    );
    assert_eq!(graph.get_all_edges()?, std::slice::from_ref(&changed));
    assert_eq!(graph.get_object(old.from)?.unwrap().name, "Store");

    let mut insert = graph.begin_patch(old.from)?;
    let new = edge(old.from, "owned_by", team);
    insert.edges.push(EdgeEdit::Put(new.clone()));
    other.connect_objects_str(old.from, team, "owned_by")?;
    assert!(
        matches!(commit(&graph, &insert), Err(EditError::EdgeChanged(key)) if key == (&new).into())
    );

    let mut vanished = graph.begin_patch(old.from)?;
    vanished.edges.push(EdgeEdit::Remove((&old).into()));
    other.delete_edge(old.from, old.to, "owned_by")?;
    assert!(matches!(
        commit(&graph, &vanished),
        Err(EditError::EdgeChanged(_))
    ));
    quiet(&mut events);

    let mut rename = graph.begin_patch(old.from)?;
    rename.node.name = "Renamed".into();
    let mut unrelated = other.get_object(old.to)?.unwrap();
    unrelated.name = "Unrelated edit".into();
    other.update_object(unrelated)?;
    other.connect_objects_str(old.from, old.from, "depends_on")?;
    let receipt = commit(&graph, &rename)?;
    assert_eq!(receipt.affected_ids, HashSet::from([old.from, team]));
    assert_eq!(receipt.committed.edges().len(), 2);
    assert_eq!(
        events.try_recv()?,
        GraphChange::ObjectUpserted {
            id: old.from,
            created: false
        }
    );
    quiet(&mut events);
    assert_eq!(graph.get_object(old.to)?.unwrap().name, "Unrelated edit");
    Ok(())
}

#[test]
fn retype_protects_both_directions_and_new_incident_edges() -> anyhow::Result<()> {
    let (dir, graph) = world()?;
    let old = ownership(&graph)?;
    let other = KnowledgeGraph::new(dir.path())?;
    let mut events = graph.subscribe_changes();
    for id in [old.from, old.to] {
        let mut edit = graph.begin_patch(id)?;
        edit.node.object_type = "Project".into();
        assert!(
            matches!(commit(&graph, &edit), Err(EditError::InvalidEdge { key, .. }) if key == (&old).into())
        );
        assert!(graph.update_object(edit.node).is_err());
    }
    let mut retype = graph.begin_patch(old.to)?;
    retype.node.object_type = "Project".into();
    retype.edges.push(EdgeEdit::Remove((&old).into()));
    let another = other.add_object(node("Service", "Compute"))?;
    other.connect_objects_str(another, old.to, "owned_by")?;
    assert!(
        matches!(commit(&graph, &retype), Err(EditError::EdgeChanged(key)) if key.from == another)
    );
    assert_eq!(graph.get_object(old.to)?.unwrap().object_type, "Team");
    assert_eq!(graph.get_all_edges()?.len(), 2);
    quiet(&mut events);
    Ok(())
}

#[test]
fn ontology_revision_includes_even_an_unrelated_namespace_on_reopen() -> anyhow::Result<()> {
    let (dir, graph) = world()?;
    let draft = graph.begin_create(node("Team", "Accounts"));
    let archive = SchemaDefinition::new("archive".into(), "1".into(), String::new());
    graph.get_schema_manager().save_schema(&archive)?;
    let reopened = KnowledgeGraph::new(dir.path())?;
    assert_eq!(graph.world_id()?, reopened.world_id()?);
    let current = reopened.ontology().revision_digest()?;
    assert_eq!(current, graph.ontology().revision_digest()?);
    assert_ne!(current, draft.ontology().revision_digest()?);
    assert!(matches!(
        commit(&reopened, &draft),
        Err(EditError::OntologyChanged)
    ));
    assert!(reopened.get_all_objects()?.is_empty());
    Ok(())
}

#[test]
fn persisted_definitions_not_cache_or_version_strings_guard_commit() -> anyhow::Result<()> {
    let (dir, graph) = world()?;
    let old = ownership(&graph)?;
    let other = KnowledgeGraph::new(dir.path())?;
    let mut edit = graph.begin_patch(old.from)?;
    edit.node.name = "Stale ontology".into();
    let create = graph.begin_create(node("Service", "Not created"));
    let mut events = graph.subscribe_changes();
    let mut replacement = edit.ontology().edge("owned_by").unwrap().schema.clone();
    // Neither the namespace UUID, version nor timestamp changes.
    replacement.edge_types.remove("owned_by");
    other.get_schema_manager().save_schema(&replacement)?;
    assert!(matches!(
        commit(&graph, &edit),
        Err(EditError::OntologyChanged)
    ));
    assert!(matches!(
        commit(&graph, &create),
        Err(EditError::OntologyChanged)
    ));
    assert!(graph.get_object(create.node.id)?.is_none());
    assert_eq!(graph.get_object(old.from)?.unwrap().name, "Store");
    assert_eq!(graph.get_all_edges()?, [old]);
    quiet(&mut events);
    Ok(())
}

#[test]
fn legacy_violation_can_be_deferred_then_repaired_without_erasing_edge_evidence()
-> anyhow::Result<()> {
    let dir = tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let from = graph.add_object(node("Project", "Store"))?;
    let to = graph.add_object(node("Team", "Accounts"))?;
    graph.connect_objects_weighted_str(from, to, "owned_by", 0.75)?;
    let evidence = graph.get_all_edges()?.pop().unwrap();
    graph.get_schema_manager().save_schema(&schema())?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let mut rename = graph.begin_patch(from)?;
    rename.node.name = "Confirmed name".into();
    let saved = commit(&graph, &rename)?;
    assert_eq!(saved.committed.edges()[&(&evidence).into()], evidence);
    let mut events = graph.subscribe_changes();
    let mut repair = saved.committed.patch();
    repair.node.object_type = "Team".into();
    assert!(
        matches!(commit(&graph, &repair), Err(EditError::PreexistingViolation { key, .. }) if key == (&evidence).into())
    );
    assert_eq!(graph.get_all_edges()?, std::slice::from_ref(&evidence));
    quiet(&mut events);

    // The GM confirms a corrected source type. No reconstructed edge, guessed
    // target or delete: its full original payload and timestamp survive.
    repair.node.object_type = "Service".into();
    let receipt = commit(&graph, &repair)?;
    assert_eq!(
        receipt.changes,
        [GraphChange::ObjectUpserted {
            id: from,
            created: false
        }]
    );
    assert_eq!(graph.get_all_edges()?, [evidence]);
    assert_eq!(graph.get_object(from)?.unwrap().object_type, "Service");
    Ok(())
}

#[test]
fn stale_standalone_writes_cannot_undo_the_ontology_guard() -> anyhow::Result<()> {
    let (dir, graph) = world()?;
    let old = ownership(&graph)?;
    let mut events = graph.subscribe_changes();
    let other = KnowledgeGraph::new(dir.path())?;
    let mut changed = schema();
    changed.edge_types.remove("depends_on");
    other.get_schema_manager().save_schema(&changed)?;
    assert!(
        graph
            .connect_objects_str(old.from, old.from, "depends_on")
            .is_err()
    );
    assert!(
        graph
            .import_edges(vec![edge(old.from, "depends_on", old.from)])
            .is_err()
    );
    assert_eq!(other.get_all_edges()?, [old]);
    quiet(&mut events);
    Ok(())
}

#[test]
fn new_target_is_validated_against_current_type_not_the_draft_view() -> anyhow::Result<()> {
    let (dir, graph) = world()?;
    let old = ownership(&graph)?;
    let team = graph.add_object(node("Team", "New owner"))?;
    let mut edit = graph.begin_patch(old.from)?;
    edit.edges = vec![
        EdgeEdit::Remove((&old).into()),
        EdgeEdit::Put(edge(old.from, "owned_by", team)),
    ];
    let other = KnowledgeGraph::new(dir.path())?;
    let mut target = other.get_object(team)?.unwrap();
    target.object_type = "Project".into();
    other.update_object(target)?;
    let mut events = graph.subscribe_changes();
    assert!(matches!(
        commit(&graph, &edit),
        Err(EditError::InvalidEdge { .. })
    ));
    assert_eq!(graph.get_all_edges()?, [old]);
    quiet(&mut events);
    Ok(())
}

#[test]
fn edge_only_write_cannot_escape_the_subject_or_report_a_node_update() -> anyhow::Result<()> {
    let (_dir, graph) = world()?;
    let old = ownership(&graph)?;
    let mut events = graph.subscribe_changes();
    let mut patch = graph.begin_patch(old.to)?;
    patch.node.id = old.from;
    assert!(matches!(
        commit(&graph, &patch),
        Err(EditError::WrongSubject)
    ));
    patch.node.id = old.to;
    patch.edges = vec![EdgeEdit::Put(edge(old.from, "depends_on", old.from))];
    assert!(matches!(
        commit(&graph, &patch),
        Err(EditError::InvalidOperation(_))
    ));
    let changed = old.clone().with_weight(0.25);
    patch.edges = vec![
        EdgeEdit::Put(changed.clone()),
        EdgeEdit::Remove((&old).into()),
    ];
    assert!(matches!(
        commit(&graph, &patch),
        Err(EditError::InvalidOperation(_))
    ));
    quiet(&mut events);
    patch.edges.pop();
    let receipt = commit(&graph, &patch)?;
    assert_eq!(receipt.committed.node(), &patch.node);
    assert_eq!(receipt.affected_ids, HashSet::from([old.from, old.to]));
    let expected = GraphChange::EdgeUpserted(changed.clone());
    assert_eq!(receipt.changes, std::slice::from_ref(&expected));
    assert_eq!(events.try_recv()?, expected);
    quiet(&mut events);
    assert_eq!(graph.get_all_edges()?, [changed]);
    Ok(())
}

#[test]
fn an_ignored_write_cannot_appear_in_the_receipt() -> anyhow::Result<()> {
    let (_dir, graph) = world()?;
    let old = ownership(&graph)?;
    let mut edit = graph.begin_patch(old.from)?;
    edit.node.name = "Must roll back".into();
    edit.edges.push(EdgeEdit::Remove((&old).into()));
    let mut events = graph.subscribe_changes();
    graph.storage.conn.lock().execute_batch(
        "CREATE TEMP TRIGGER ignore_delete BEFORE DELETE ON edges BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    assert!(commit(&graph, &edit).is_err());
    assert_eq!(graph.get_object(old.from)?.unwrap().name, "Store");
    assert_eq!(graph.get_all_edges()?, [old]);
    quiet(&mut events);
    Ok(())
}

#[test]
fn unreadable_legacy_metadata_cannot_be_mistaken_for_an_empty_map() -> anyhow::Result<()> {
    let (_dir, graph) = world()?;
    let old = ownership(&graph)?;
    let mut edit = graph.begin_patch(old.from)?;
    edit.edges
        .push(EdgeEdit::Put(old.clone().with_weight(0.25)));
    let raw = r#"{"evidence":{"original":"preserve this"}} "#;
    graph
        .storage
        .conn
        .lock()
        .execute("UPDATE edges SET metadata=?1", [raw])?;
    let mut events = graph.subscribe_changes();
    assert!(commit(&graph, &edit).is_err());
    assert!(graph.begin_patch(old.from).is_err());
    quiet(&mut events);
    let retained: String =
        graph
            .storage
            .conn
            .lock()
            .query_row("SELECT metadata FROM edges", [], |r| r.get(0))?;
    assert_eq!(retained, raw);
    Ok(())
}
