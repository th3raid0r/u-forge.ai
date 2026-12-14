//! Real external definitions, persisted and reopened. No fixture-specific resolver.
use anyhow::Result;
use serde_json::json;
use std::{fs, path::Path};
use u_forge_core::{
    KnowledgeGraph, ObjectMetadata, SchemaDefinition, SchemaIngestion, queue::CancellationToken,
};

fn rules(dir: &Path, target: &str, cardinality: &str) -> Result<SchemaDefinition> {
    for (kind, to) in [
        ("Oath", target),
        ("Seal", "Door"),
        ("Bell", ""),
        ("Door", ""),
    ] {
        let mut properties = json!({"name":{"type":"string"}});
        if !to.is_empty() {
            properties["bound"] = json!({"type":"string","relationship":{"edgeType":"binds", "targetType":to,
                "idField":{"cardinality":cardinality,"inverseLabel":"bound by"}}});
        }
        fs::write(
            dir.join(format!("{kind}.schema.json")),
            json!({"name":format!("add_{kind}"),"properties":properties}).to_string(),
        )?;
    }
    SchemaIngestion::load_schemas_from_directory(dir, "imported_schemas", "1")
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
