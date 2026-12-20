use anyhow::Result;
use serde_json::json;
use std::fs;
use tempfile::TempDir;
use u_forge_core::{
    Edge, EdgeAnchor, EdgeEdit, EdgeKey, EdgeType, EditError, GraphChange, GraphMutation,
    KnowledgeGraph, ObjectId, ObjectMetadata, SchemaDefinition, SchemaIngestion,
    graph::read::Match, ingest::export_json_data, queue::CancellationToken,
};

fn definition() -> Result<SchemaDefinition> {
    let dir = TempDir::new()?;
    let actor = json!({
        "name":"add_actor",
        "properties":{
            "objectives":{"type":"array","items":{"type":"object","properties":{
                "id":{"type":"string","required":true}, "aim":{"type":"string"},
                "progress":{"type":"string"}, "retired":{"type":"boolean"}
            }}}
        },
        "anchors":{"objectives":{"key":"id","retired":"retired"}},
        "anchoredEdges":[
            {"edgeType":"targets","sourceCollection":"objectives","targetType":"place"},
            {"edgeType":"depends_on","sourceCollection":"objectives","targetType":"actor","targetCollection":"objectives"}
        ]
    });
    let event = json!({
        "name":"add_event",
        "properties":{"result":{"type":"string","relationship":{"edgeType":"completes","targetType":"actor"}}},
        "anchoredEdges":[{"edgeType":"completes","targetType":"actor","targetCollection":"objectives"}]
    });
    let place = json!({"name":"add_place", "properties":{}});
    for (name, value) in [("actor", actor), ("event", event), ("place", place)] {
        fs::write(
            dir.path().join(format!("{name}.schema.json")),
            value.to_string(),
        )?;
    }
    SchemaIngestion::load_schemas_from_directory(dir.path(), "imported_schemas", "1")
}

fn actor(name: &str) -> ObjectMetadata {
    let mut node = ObjectMetadata::new("actor".into(), name.into());
    node.properties["objectives"] = json!([
        {"id":"toll-exemption", "aim":"Exempt bread boats", "progress":"1/2"},
        {"id":"winter-supply", "aim":"Provision the winter crews"}
    ]);
    node
}

fn objective(key: &str) -> EdgeAnchor {
    EdgeAnchor::new("objectives", key)
}

fn edge(from: ObjectId, label: &str, to: ObjectId) -> Edge {
    Edge::new(from, to, EdgeType::new(label))
}

fn world() -> Result<(TempDir, KnowledgeGraph, ObjectId, ObjectId, ObjectId)> {
    let dir = TempDir::new()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    graph.get_schema_manager().save_schema(&definition()?)?;
    let siv = graph.add_object(actor("Siv"))?;
    let gate = graph.add_object(ObjectMetadata::new("place".into(), "River Gate".into()))?;
    let seal = graph.add_object(ObjectMetadata::new(
        "event".into(),
        "The second seal".into(),
    ))?;
    Ok((dir, graph, siv, gate, seal))
}

#[test]
fn follow_a_completed_objective_to_its_target() -> Result<()> {
    let (_dir, graph, siv, gate, seal) = world()?;
    let toll = objective("toll-exemption");
    let winter = objective("winter-supply");
    for link in [
        edge(seal, "completes", siv).with_to_anchor(winter.clone()),
        edge(seal, "completes", siv).with_to_anchor(toll.clone()),
        edge(siv, "targets", gate).with_from_anchor(toll.clone()),
    ] {
        graph.apply_mutation(GraphMutation::UpsertEdge(link))?;
    }

    let start = graph.find_exact("The second seal", 0)?;
    assert_eq!(start.outcome, Match::Unique);
    let event = start.candidates.items[0].id;
    let first = graph.incident_edges(event, 0)?.unwrap();
    assert_eq!(first.items.len(), 2);
    assert_eq!(first.items[0].to_anchor.as_deref(), Some(&toll));
    assert_eq!(first.items[1].to_anchor.as_deref(), Some(&winter));
    let completed = &first.items[0];
    let second = graph.incident_edges(completed.to, 0)?.unwrap();
    assert_eq!(second.items.len(), 3);
    assert!(second.items.contains(completed));
    let target = second
        .items
        .iter()
        .find(|link| {
            link.from == completed.to
                && link.edge_type.as_str() == "targets"
                && link.from_anchor == completed.to_anchor
        })
        .unwrap();
    assert_eq!(graph.get_object(target.to)?.unwrap().name, "River Gate");
    Ok(())
}

#[test]
fn exact_outcomes_and_incident_pages_are_stable_across_offsets() -> Result<()> {
    let (_dir, graph, siv, gate, _) = world()?;
    let absent = ObjectId::new_v4();
    assert!(graph.get_object(absent)?.is_none());
    assert!(graph.incident_edges(absent, 0)?.is_none());
    assert!(graph.incident_edges(siv, 0)?.unwrap().items.is_empty());
    assert_eq!(graph.find_exact("siv", 0)?.outcome, Match::Missing);
    assert_eq!(graph.find_exact("Siv", 1)?.outcome, Match::Unique);

    let mut ids = vec![siv];
    for _ in 0..32 {
        ids.push(graph.add_object(actor("Siv"))?);
    }
    for &id in &ids {
        let link = edge(id, "targets", gate).with_from_anchor(objective("winter-supply"));
        graph.apply_mutation(GraphMutation::UpsertEdge(link))?;
    }
    ids.sort_by_key(|id| id.0);
    for (offset, expected, next) in [
        (0, &ids[..32], Some(32)),
        (32, &ids[32..], None),
        (33, &ids[33..], None),
    ] {
        let lookup = graph.find_exact("Siv", offset)?;
        assert_eq!(lookup.outcome, Match::Ambiguous);
        assert_eq!(lookup.candidates.next_offset, next);
        assert_eq!(
            lookup
                .candidates
                .items
                .iter()
                .map(|c| c.id)
                .collect::<Vec<_>>(),
            expected
        );
        let links = graph.incident_edges(gate, offset)?.unwrap();
        assert_eq!(links.next_offset, next);
        assert_eq!(
            links.items.iter().map(|e| e.from).collect::<Vec<_>>(),
            expected
        );
    }
    Ok(())
}

#[test]
fn same_event_distinct_objectives_in_both_directions_after_reopen() -> Result<()> {
    let (dir, graph, siv, gate, seal) = world()?;
    let orra = graph.add_object(actor("Orra"))?;
    let token = CancellationToken::new();
    let toll = objective("toll-exemption");
    let winter = objective("winter-supply");
    let plain = edge(seal, "completes", siv);
    let first = plain.clone().with_to_anchor(toll.clone());
    let second = plain.clone().with_to_anchor(winter.clone());
    let target = edge(siv, "targets", gate).with_from_anchor(toll.clone());
    let other = edge(orra, "targets", gate).with_from_anchor(toll.clone());
    let mut edit = graph.begin_patch(seal)?;
    edit.edges
        .extend([first.clone(), second.clone(), plain.clone()].map(EdgeEdit::Put));
    let mut changes = graph.subscribe_changes();
    let receipt = graph.commit_edit(&edit, &token)?;
    assert_eq!(receipt.committed.edges().len(), 3);
    for e in [&first, &second, &plain] {
        assert_eq!(changes.try_recv()?, GraphChange::EdgeUpserted(e.clone()));
    }
    for e in [&target, &other] {
        graph.apply_mutation(GraphMutation::UpsertEdge(e.clone()))?;
    }
    let mut edit = graph.begin_patch(siv)?;
    edit.node.name = "Siv of River Gate".into();
    let items = edit.node.properties["objectives"].as_array_mut().unwrap();
    assert_eq!(items[0]["progress"], "1/2");
    items[0]["aim"] = json!("End the toll");
    items.reverse();
    graph.commit_edit(&edit, &token)?;
    drop(graph);

    let graph = KnowledgeGraph::new(dir.path())?;
    let owner = graph.get_object(siv)?.unwrap();
    assert_eq!(
        graph.ontology().anchor_item(&owner, &toll)?["aim"],
        "End the toll"
    );
    assert_eq!(
        graph.ontology().anchor_item(&owner, &toll)?["progress"],
        "1/2"
    );
    assert_eq!(graph.get_all_objects()?.len(), 4);
    assert_eq!(graph.query_subgraph(seal, 3)?.edges.len(), 5);
    assert_eq!(graph.canvas_rows()?.edges, std::slice::from_ref(&plain));
    let completions = graph.get_relationships(seal)?;
    assert_eq!(completions.len(), 3);
    assert!(
        completions.contains(&first)
            && completions.contains(&second)
            && completions.contains(&plain)
    );
    let targets = graph.get_relationships(gate)?;
    assert_eq!(targets.len(), 2);
    assert!(targets.contains(&target) && targets.contains(&other));
    let links = graph.get_anchor_relationships(siv, &toll)?;
    assert_eq!(links.len(), 2);
    assert!(links.contains(&first) && links.contains(&target));
    assert_eq!(graph.get_anchor_relationships(orra, &toll)?, [other]);
    assert_eq!(
        graph.get_anchor_relationships(siv, &winter)?,
        std::slice::from_ref(&second)
    );
    graph.refresh_search(&token)?;
    let text = &graph.get_text_chunks(seal)?[0].content;
    for key in ["toll-exemption", "winter-supply"] {
        assert!(text.contains(&format!("/to/objectives/{key}")), "{text}");
    }
    let export = dir.path().join("out.jsonl");
    fs::write(&export, "previous export")?;
    assert!(
        export_json_data(&graph, &export)
            .unwrap_err()
            .to_string()
            .contains("anchors")
    );
    assert_eq!(fs::read_to_string(export)?, "previous export");

    let mut update = graph.begin_patch(seal)?;
    let mut stale = update.clone();
    let changed = first.clone().with_weight(0.5);
    update.edges.push(EdgeEdit::Put(changed.clone()));
    graph.commit_edit(&update, &token)?;
    stale.edges.push(EdgeEdit::Remove(EdgeKey::from(&first)));
    assert!(matches!(
        graph.commit_edit(&stale, &token),
        Err(EditError::EdgeChanged(_))
    ));
    graph.delete_edge(seal, siv, "completes")?;
    assert_eq!(graph.get_relationships(seal)?.len(), 2);
    let mut remove = graph.begin_patch(siv)?;
    let key = EdgeKey::from(&changed);
    remove.edges.push(EdgeEdit::Remove(key.clone()));
    let receipt = graph.commit_edit(&remove, &token)?;
    assert_eq!(receipt.changes, [GraphChange::AnchoredEdgeDeleted(key)]);
    drop(graph);
    let graph = KnowledgeGraph::new(dir.path())?;
    assert_eq!(graph.get_relationships(seal)?, [second]);
    assert_eq!(graph.get_anchor_relationships(siv, &toll)?, [target]);
    graph.delete_object(siv)?;
    assert!(graph.get_relationships(seal)?.is_empty());
    assert_eq!(graph.get_relationships(gate)?.len(), 1);
    Ok(())
}

#[test]
fn reject_ambiguous_or_undeclared_anchors_without_partial_changes() -> Result<()> {
    let (_dir, graph, siv, gate, seal) = world()?;
    let token = CancellationToken::new();
    let mut changes = graph.subscribe_changes();
    for items in [
        json!([{}]),
        json!([{"id":" "}]),
        json!([{"id":"x"},{"id":"x","retired":true}]),
    ] {
        let mut edit = graph.begin_patch(siv)?;
        edit.node.properties["objectives"] = items;
        assert!(matches!(
            graph.commit_edit(&edit, &token),
            Err(EditError::InvalidNode(_))
        ));
    }
    let valid = edge(seal, "completes", siv).with_to_anchor(objective("toll-exemption"));
    for invalid in [
        edge(seal, "completes", siv).with_to_anchor(objective("missing")),
        edge(seal, "completes", siv).with_to_anchor(EdgeAnchor::new("other", "toll-exemption")),
        edge(seal, "completes", siv).with_to_anchor(EdgeAnchor::new("", "")),
        edge(siv, "completes", seal).with_from_anchor(objective("toll-exemption")),
        edge(siv, "targets", seal).with_from_anchor(objective("toll-exemption")),
    ] {
        let mut edit = graph.begin_patch(seal)?;
        edit.node.name = "Not committed".into();
        edit.edges
            .extend([EdgeEdit::Put(valid.clone()), EdgeEdit::Put(invalid)]);
        assert!(matches!(
            graph.commit_edit(&edit, &token),
            Err(EditError::InvalidEdge { .. })
        ));
    }
    assert!(graph.connect_objects_str(siv, gate, "targets").is_err());
    assert!(
        graph
            .get_anchor_relationships(siv, &objective("missing"))
            .is_err()
    );
    assert!(graph.get_all_edges()?.is_empty());
    assert_eq!(graph.get_object(seal)?.unwrap().name, "The second seal");
    assert!(changes.try_recv().is_err());
    graph.clear_schemas()?;
    assert!(
        graph
            .apply_mutation(GraphMutation::UpsertEdge(valid))
            .is_err()
    );
    Ok(())
}

#[test]
fn retirement_and_unlink_across_connections() -> Result<()> {
    let (dir, graph, siv, gate, seal) = world()?;
    let peer = KnowledgeGraph::new(dir.path())?;
    let token = CancellationToken::new();
    let toll = objective("toll-exemption");
    let winter = objective("winter-supply");
    let mut remove = graph.begin_patch(siv)?;
    remove.node.properties["objectives"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    let first = edge(seal, "completes", siv).with_to_anchor(toll.clone());
    let both = edge(siv, "depends_on", siv)
        .with_from_anchor(toll.clone())
        .with_to_anchor(winter.clone());
    for e in [&first, &both] {
        peer.apply_mutation(GraphMutation::UpsertEdge(e.clone()))?;
    }
    assert!(matches!(
        graph.commit_edit(&remove, &token),
        Err(EditError::InvalidEdge { .. })
    ));
    // Check a peer's new link as well as those present when the draft opened.
    let mut late = peer.begin_patch(gate)?;
    late.edges.push(EdgeEdit::Put(
        edge(siv, "targets", gate).with_from_anchor(toll.clone()),
    ));
    let mut overwrite = peer.begin_patch(seal)?;
    let changed = first.clone().with_weight(0.25);
    overwrite.edges.push(EdgeEdit::Put(changed.clone()));
    let mut retire = graph.begin_patch(siv)?;
    retire.node.properties["objectives"][0]["retired"] = json!(true);
    graph.commit_edit(&retire, &token)?;
    let mut changes = peer.subscribe_changes();
    for rejected in [late, overwrite] {
        assert!(matches!(
            peer.commit_edit(&rejected, &token),
            Err(EditError::InvalidEdge { .. })
        ));
    }
    assert!(
        peer.apply_mutation(GraphMutation::UpsertEdge(changed))
            .is_err()
    );
    assert!(changes.try_recv().is_err());
    drop(graph);
    let graph = KnowledgeGraph::new(dir.path())?;
    let links = graph.get_anchor_relationships(siv, &toll)?;
    assert_eq!(links.len(), 2);
    assert!(links.contains(&first) && links.contains(&both));
    assert_eq!(
        graph.get_anchor_relationships(siv, &winter)?,
        std::slice::from_ref(&both)
    );
    let mut unlink = graph.begin_patch(siv)?;
    unlink.node.properties = remove.node.properties;
    unlink.edges.push(EdgeEdit::Remove(EdgeKey::from(&first)));
    assert!(graph.commit_edit(&unlink, &token).is_err());
    assert_eq!(graph.get_relationships(seal)?, [first]);
    unlink.edges.push(EdgeEdit::Remove(EdgeKey::from(&both)));
    graph.commit_edit(&unlink, &token)?;
    assert!(graph.get_all_edges()?.is_empty());
    assert!(graph.get_anchor_relationships(siv, &toll).is_err());
    Ok(())
}

#[test]
fn retyping_cannot_redirect_a_retained_link_to_a_different_item() -> Result<()> {
    let dir = TempDir::new()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let mut schema = definition()?;
    let original = schema.object_types.get_mut("actor").unwrap();
    let u_forge_core::PropertyType::Array(item) = &mut original
        .properties
        .get_mut("objectives")
        .unwrap()
        .property_type
    else {
        unreachable!()
    };
    let u_forge_core::PropertyType::Object(fields) = item.as_mut() else {
        unreachable!()
    };
    fields.insert("alias".into(), fields["id"].clone());
    let mut renamed = original.clone();
    renamed.name = "guild".into();
    renamed.anchors.get_mut("objectives").unwrap().key = "alias".into();
    schema.add_object_type("guild".into(), renamed);
    graph.get_schema_manager().save_schema(&schema)?;
    let mut node = actor("Siv");
    node.properties["objectives"][0]["alias"] = json!("winter-supply");
    node.properties["objectives"][1]["alias"] = json!("toll-exemption");
    let siv = graph.add_object(node)?;
    let gate = graph.add_object(ObjectMetadata::new("place".into(), "River Gate".into()))?;
    let toll = objective("toll-exemption");
    let target = edge(siv, "targets", gate).with_from_anchor(toll.clone());
    graph.apply_mutation(GraphMutation::UpsertEdge(target.clone()))?;
    let mut edit = graph.begin_patch(siv)?;
    edit.node.object_type = "guild".into();
    let token = CancellationToken::new();
    assert!(matches!(
        graph.commit_edit(&edit, &token),
        Err(EditError::InvalidEdge { .. })
    ));
    edit.edges.push(EdgeEdit::Put(target.with_weight(0.5)));
    assert!(matches!(
        graph.commit_edit(&edit, &token),
        Err(EditError::InvalidEdge { .. })
    ));
    drop(graph);
    let graph = KnowledgeGraph::new(dir.path())?;
    let owner = graph.get_object(siv)?.unwrap();
    assert_eq!(
        graph.ontology().anchor_item(&owner, &toll)?["aim"],
        "Exempt bread boats"
    );
    assert_eq!(graph.get_anchor_relationships(siv, &toll)?[0].weight, 1.0);
    Ok(())
}

#[test]
fn schema_changes_cannot_reinterpret_or_strand_links() -> Result<()> {
    let (dir, graph, siv, gate, _) = world()?;
    let token = CancellationToken::new();
    let peer = KnowledgeGraph::new(dir.path())?;
    let mut stale = peer.begin_patch(siv)?;
    let link = edge(siv, "targets", gate).with_from_anchor(objective("toll-exemption"));
    stale.edges.push(EdgeEdit::Put(link.clone()));
    graph.apply_mutation(GraphMutation::UpsertEdge(link))?;
    let manager = graph.get_schema_manager();
    let mut invalid = definition()?;
    invalid
        .object_types
        .get_mut("actor")
        .unwrap()
        .anchors
        .get_mut("objectives")
        .unwrap()
        .key = "aim".into();
    assert!(manager.save_schema(&invalid).is_err());
    let mut changed = definition()?;
    changed
        .object_types
        .get_mut("actor")
        .unwrap()
        .anchors
        .get_mut("objectives")
        .unwrap()
        .retired = None;
    let preview = graph.preview_imported_schemas(changed.clone())?;
    assert!(!preview.conflicts().is_empty());
    assert!(graph.activate_schemas(&preview, &token).is_err());
    assert!(manager.save_schema(&changed).is_err());
    assert!(manager.delete_schema("imported_schemas").is_err());
    assert!(graph.clear_schemas().is_err());
    let compatible = graph.preview_imported_schemas(definition()?)?;
    graph.activate_schemas(&compatible, &token)?;
    assert!(matches!(
        peer.commit_edit(&stale, &token),
        Err(EditError::OntologyChanged)
    ));
    assert_eq!(graph.get_all_edges()?.len(), 1);
    Ok(())
}
