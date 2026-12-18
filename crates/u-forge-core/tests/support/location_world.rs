//! Disposable ID-field candidate and a three-node world.
use anyhow::Result;
use serde_json::{Value, json};
use std::{fs, path::Path};
use u_forge_core::{DataIngestion, KnowledgeGraph, SchemaDefinition, SchemaIngestion};

#[path = "location_rows.rs"]
mod rows;
pub use rows::{VAULT, WARDEN};

pub fn candidate(dir: &Path) -> Result<SchemaDefinition> {
    for (mut schema, (key, inverse)) in rows::definitions()
        .into_iter()
        .zip([("currentLocation", "hosts"), ("locatedIn", "contains")])
    {
        let kind = schema["name"].as_str().unwrap().to_owned();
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
    let mut rows = vec![
        rows::warden(text),
        rows::place("Windport"),
        rows::place(VAULT),
    ];
    if let Some(target) = target {
        rows.push(rows::edge(WARDEN, "located_in", target));
    }
    let file = dir.join("locations.jsonl");
    fs::write(
        &file,
        rows.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )?;
    let mut import = DataIngestion::new(&graph);
    import.import_json_data(file).await?;
    assert_eq!(import.get_stats().objects_created, 3);
    assert_eq!(
        import.get_stats().relationships_created,
        usize::from(target.is_some())
    );
    Ok(graph)
}
