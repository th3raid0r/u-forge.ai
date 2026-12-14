//! Real external definitions, persisted and reopened. No fixture-specific resolver.
use anyhow::Result;
use serde_json::json;
use std::fs;
use u_forge_core::{KnowledgeGraph, ObjectMetadata, queue::CancellationToken};
#[path = "support/pairs.rs"]
mod pairs;
use pairs::rules;
#[path = "support/foundation.rs"]
mod foundation;

#[tokio::test]
async fn imported_evidence_preview_and_explicit_resolution_survive_reopen() -> Result<()> {
    use foundation::{HARDIN, VAULT};
    use u_forge_core::{Edge, EdgeEdit, EdgeType, ObjectId};
    let token = CancellationToken::new();
    for (text, target, status) in [
        (Some("Terminus"), Some("Terminus"), "matching"),
        (Some("Terminus"), None, "text-only"),
        (None, Some(VAULT), "edge-only"),
        (Some("Terminus"), Some("Terminus"), "ambiguous"),
        (Some("Not in this world"), None, "missing target"),
        (Some("Terminus"), Some(VAULT), "conflicting"),
    ] {
        let temp = tempfile::tempdir()?;
        let dir = temp.path();
        let graph = foundation::world(dir, text, target).await?;
        if status == "ambiguous" {
            let mut other = graph.find_by_name("location", "Terminus")?.remove(0);
            other.id = ObjectId::new_v4();
            graph.add_object(other)?;
        }
        let preview = graph.preview_imported_schemas(foundation::candidate(dir)?)?;
        let line = preview
            .changes()
            .iter()
            .find(|s| s.contains(HARDIN) && s.contains("currentLocation"))
            .unwrap();
        assert!(line.contains(status), "{line}");
        let node = graph.find_by_name("npc", HARDIN)?.remove(0);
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
        let new = graph.find_by_name("location", "Terminus")?[0].id;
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
        graph.delete_object(new)?;
        assert!(graph.get_relationships(id)?.is_empty());
        assert_eq!(graph.get_object(id)?.unwrap(), saved);
    }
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
