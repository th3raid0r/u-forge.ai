//! Real external definitions, persisted and reopened. No fixture-specific resolver.
use anyhow::Result;
use serde_json::json;
use std::fs;
use u_forge_core::{KnowledgeGraph, ObjectMetadata, queue::CancellationToken};
#[path = "support/pairs.rs"]
mod pairs;
use pairs::rules;
#[path = "support/location_world.rs"]
mod location_world;

#[tokio::test]
async fn imported_evidence_preview_and_explicit_resolution_survive_reopen() -> Result<()> {
    use location_world::{VAULT, WARDEN};
    use u_forge_core::{Edge, EdgeEdit, EdgeType, ObjectId};
    let token = CancellationToken::new();
    for (text, target, status) in [
        (Some("Windport"), Some("Windport"), "matching"),
        (Some("Windport"), None, "text-only"),
        (None, Some(VAULT), "edge-only"),
        (Some("Windport"), Some("Windport"), "ambiguous"),
        (Some("Not in this world"), None, "missing target"),
        (Some("Windport"), Some(VAULT), "conflicting"),
    ] {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let graph = location_world::world(dir, text, target).await?;
        if status == "ambiguous" {
            let mut other = graph.find_by_name("location", "Windport")?.remove(0);
            other.id = ObjectId::new_v4();
            graph.add_object(other)?;
        }
        let preview = graph.preview_imported_schemas(location_world::candidate(dir)?)?;
        let line = preview
            .changes()
            .iter()
            .find(|s| s.contains(WARDEN) && s.contains("currentLocation"))
            .unwrap();
        assert!(line.contains(status), "{line}");
        let node = graph.find_by_name("npc", WARDEN)?.remove(0);
        let id = node.id;
        let old = graph.get_relationships(id)?;
        assert_eq!(old.len(), usize::from(target.is_some()));
        assert_eq!(
            node.properties
                .get("currentLocation")
                .and_then(|v| v.as_str()),
            text
        );
        drop(graph);
        let graph = KnowledgeGraph::new(dir)?;
        assert_eq!(graph.get_object(id)?.unwrap(), node);
        assert_eq!(graph.get_relationships(id)?, old);
        if status != "conflicting" {
            continue;
        }
        let mut incoming = graph.begin_patch(old[0].to)?;
        let mut replacement = old[0].clone();
        replacement.metadata.insert("note".into(), "changed".into());
        incoming.edges.push(EdgeEdit::Put(replacement));
        assert!(graph.commit_edit(&incoming, &token).is_err());
        incoming.edges.clear();
        incoming.edges.push(EdgeEdit::Remove((&old[0]).into()));
        let err = graph.commit_edit(&incoming, &token).unwrap_err();
        assert!(err.to_string().contains("resolve"), "{err}");
        drop(graph);
        let graph = KnowledgeGraph::new(dir)?;
        assert_eq!(graph.get_object(id)?.unwrap(), node);
        assert_eq!(graph.get_relationships(id)?, old);
        let new = graph.find_by_name("location", "Windport")?[0].id;
        let mut patch = graph.begin_patch(id)?;
        patch.node.properties["currentLocation"] = json!("changed");
        assert!(graph.commit_edit(&patch, &token).is_err());
        patch.node.properties = node.properties.clone();
        patch.edges.push(EdgeEdit::Put(Edge::new(
            id,
            new,
            EdgeType::new("located_in"),
        )));
        patch.edges.push(EdgeEdit::Remove((&old[0]).into()));
        assert!(graph.commit_edit(&patch, &token).is_err());
        patch.confirm_field("located_in", Some(old[0].to));
        assert!(graph.commit_edit(&patch, &token).is_err());
        assert_eq!(graph.get_object(id)?.unwrap(), node);
        assert_eq!(graph.get_relationships(id)?, old);
        patch.confirm_field("located_in", Some(new));
        graph.commit_edit(&patch, &token)?;
        drop(graph);
        let graph = KnowledgeGraph::new(dir)?;
        let saved = graph.get_object(id)?.unwrap();
        assert!(saved.properties.get("currentLocation").is_none());
        let evidence: serde_json::Value = serde_json::from_str(
            saved.properties["originalLocationEvidence"]
                .as_str()
                .unwrap(),
        )?;
        assert_eq!(evidence, json!({"text":text,"originalEdges":old}));
        assert_eq!(graph.get_relationships(id)?[0].to, new);
        let mut incoming = graph.begin_patch(new)?;
        let edge = graph.get_relationships(id)?.remove(0);
        incoming.edges.push(EdgeEdit::Remove((&edge).into()));
        graph.commit_edit(&incoming, &token)?;
        assert!(graph.get_relationships(id)?.is_empty());
        graph.connect_objects_str(id, new, "located_in")?;
        graph.delete_object(new)?;
        assert!(graph.get_relationships(id)?.is_empty());
        assert_eq!(graph.get_object(id)?.unwrap(), saved);
    }
    Ok(())
}

#[test]
fn mixed_label_or_unsafe_evidence_slot_never_publish() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let graph = KnowledgeGraph::new(dir)?;
    let original = rules(dir, "Bell", "one")?;
    graph.get_schema_manager().save_schema(&original)?;
    for mixed in [true, false] {
        let mut candidate = original.clone();
        let field = candidate
            .object_types
            .get_mut("Oath")
            .unwrap()
            .properties
            .get_mut("bound")
            .unwrap()
            .relationship
            .as_mut()
            .unwrap();
        if mixed {
            field.inverse_label = None;
        } else {
            field.evidence_field = Some("name".into());
        }
        assert!(graph.preview_imported_schemas(candidate.clone()).is_err());
        assert!(graph.get_schema_manager().save_schema(&candidate).is_err());
    }
    assert!(rules(dir, "Bell", "sometimes").is_err());
    let reopened = KnowledgeGraph::new(dir)?;
    assert_eq!(reopened.ontology().edge("binds").unwrap().pairs.len(), 2);
    Ok(())
}

#[test]
fn retype_cannot_evade_single_target_by_retaining_two_edges() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(temp.path())?;
    let mut schema = rules(temp.path(), "Door", "many")?;
    let seal = schema.object_types.get_mut("Seal").unwrap();
    seal.properties
        .get_mut("bound")
        .unwrap()
        .relationship
        .as_mut()
        .unwrap()
        .cardinality = u_forge_core::schema::Cardinality::ManyToOne;
    graph.get_schema_manager().save_schema(&schema)?;
    let oath = graph.add_object(ObjectMetadata::new("Oath".into(), "Vow".into()))?;
    for name in ["East", "West"] {
        let door = graph.add_object(ObjectMetadata::new("Door".into(), name.into()))?;
        graph.connect_objects_str(oath, door, "binds")?;
    }
    let mut edit = graph.begin_patch(oath)?;
    edit.node.object_type = "Seal".into();
    assert!(graph.commit_edit(&edit, &CancellationToken::new()).is_err());
    assert_eq!(graph.get_object(oath)?.unwrap().object_type, "Oath");
    assert_eq!(graph.get_relationships(oath)?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn directed_pairs_import_writes_and_revision_recovery() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    KnowledgeGraph::new(dir)?
        .get_schema_manager()
        .save_schema(&rules(dir, "Bell", "one")?)?;
    let graph = KnowledgeGraph::new(dir)?;
    let add =
        |kind: &str, name: &str| graph.add_object(ObjectMetadata::new(kind.into(), name.into()));
    let oath = add("Oath", "Vow")?;
    let bell = add("Bell", "Dawn")?;
    let second = add("Bell", "Noon")?;
    let seal = add("Seal", "Wax")?;
    let door = add("Door", "Gate")?;
    let file = dir.join("edges.jsonl");
    fs::write(
        &file,
        [bell, second]
            .into_iter()
            .map(|to| {
                json!({"entitytype":"edge","from":oath,"to":to,"edgeType":"binds"}).to_string()
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )?;
    let mut contested = u_forge_core::DataIngestion::new(&graph);
    contested.import_json_data(&file).await?;
    assert_eq!(contested.get_stats().edge_records_skipped, 2);
    assert!(graph.get_relationships(oath)?.is_empty());
    let report = fs::read_to_string(contested.get_stats().diagnostics_path.as_ref().unwrap())?;
    assert!(
        report.contains("single_target_conflict")
            && report.contains(&bell.to_string())
            && report.contains(&second.to_string())
    );
    fs::write(
        &file,
        [(oath, door), (seal, bell), (oath, bell), (seal, door)]
            .into_iter()
            .map(|(from, to)| {
                json!({"entitytype":"edge","from":from,"to":to,"edgeType":"binds"}).to_string()
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )?;
    let mut import = u_forge_core::DataIngestion::new(&graph);
    import.import_json_data(file).await?;
    assert_eq!(import.get_stats().relationships_created, 2);
    assert_eq!(import.get_stats().edge_records_skipped, 2);
    assert!(
        fs::read_to_string(import.get_stats().diagnostics_path.as_ref().unwrap())?
            .contains("directed pair")
    );
    for (from, to) in [(oath, door), (seal, bell), (bell, oath)] {
        assert!(
            graph
                .connect_objects_str(from, to, "binds")
                .unwrap_err()
                .to_string()
                .contains("directed pair")
        );
    }
    graph.connect_objects_str(oath, bell, "binds")?;
    graph.connect_objects_str(seal, door, "binds")?;
    assert!(graph.connect_objects_str(oath, second, "binds").is_err());
    let token = CancellationToken::new();
    let wrong = graph.preview_imported_schemas(rules(dir, "Door", "one")?)?;
    assert!(
        wrong
            .conflicts()
            .iter()
            .any(|s| s.contains("Vow") && s.contains("Dawn"))
    );
    assert!(graph.activate_schemas(&wrong, &token).is_err());
    let many = graph.preview_imported_schemas(rules(dir, "Bell", "many")?)?;
    let previous = graph.activate_schemas(&many, &token)?;
    graph.connect_objects_str(oath, second, "binds")?;
    let narrow = graph.preview_previous_schemas(&previous)?;
    assert!(narrow.conflicts().join(" ").contains("only one target"));
    assert!(graph.activate_schemas(&narrow, &token).is_err());
    graph.delete_object(second)?;
    graph.activate_schemas(&graph.preview_previous_schemas(&previous)?, &token)?;
    drop(graph);
    let graph = KnowledgeGraph::new(dir)?;
    assert_eq!(graph.get_relationships(oath)?[0].to, bell);
    assert_eq!(graph.get_relationships(seal)?[0].to, door);
    Ok(())
}
