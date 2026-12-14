//! Disposable copies of the two declarations and actual JSONL records only.
use anyhow::Result;
use serde_json::{Value, json};
use std::{fs, path::Path};
use u_forge_core::{DataIngestion, KnowledgeGraph, SchemaDefinition, SchemaIngestion};

pub const HARDIN: &str = "Mayor Salvor Hardin";
pub const VAULT: &str = "Seldon Vault";

pub fn candidate(dir: &Path) -> Result<SchemaDefinition> {
    for (kind, key, inverse) in [
        ("npc", "currentLocation", "hosts"),
        ("location", "locatedIn", "contains"),
    ] {
        let source = match kind {
            "npc" => include_str!("../../../../defaults/schemas/Sine Nomine/npc.schema.json"),
            _ => include_str!("../../../../defaults/schemas/Sine Nomine/location.schema.json"),
        };
        let mut schema: Value = serde_json::from_str(source)?;
        let fields = &mut schema["properties"];
        fields["originalLocationEvidence"] = json!({"type":"string"});
        fields[key]["required"] = json!(false);
        fields[key]["relationship"]["idField"] = json!({"cardinality":"one","inverseLabel":inverse,"evidenceField":"originalLocationEvidence"});
        fs::write(dir.join(format!("{kind}.schema.json")), schema.to_string())?;
    }
    SchemaIngestion::load_schemas_from_directory(dir, "imported_schemas", "1")
}

pub async fn world(dir: &Path, text: Option<&str>, target: Option<&str>) -> Result<KnowledgeGraph> {
    let graph = KnowledgeGraph::new(dir)?;
    graph.get_schema_manager().save_schema(&candidate(dir)?)?;
    let mut rows = Vec::new();
    for line in include_str!("../../../../defaults/example_data/foundation-example.jsonl").lines() {
        let mut row: Value = serde_json::from_str(line)?;
        match row["properties"]["name"].as_str() {
            Some(HARDIN) => {
                if let Some(text) = text {
                    row["properties"]["currentLocation"] = json!(text);
                } else {
                    row["properties"]
                        .as_object_mut()
                        .unwrap()
                        .remove("currentLocation");
                }
            }
            Some("Terminus" | VAULT) => (),
            _ if row["from"] == HARDIN && row["edgeType"] == "located_in" => {
                let Some(target) = target else { continue };
                row["to"] = json!(target);
            }
            _ => continue,
        }
        rows.push(row.to_string());
    }
    let file = dir.join("foundation.jsonl");
    fs::write(&file, rows.join("\n"))?;
    let mut import = DataIngestion::new(&graph);
    import.import_json_data(file).await?;
    assert_eq!(import.get_stats().objects_created, 3);
    assert_eq!(
        import.get_stats().relationships_created,
        usize::from(target.is_some())
    );
    Ok(graph)
}
