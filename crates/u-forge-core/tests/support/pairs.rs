use anyhow::Result;
use serde_json::json;
use std::{fs, path::Path};
use u_forge_core::{SchemaDefinition, SchemaIngestion};

pub fn rules(dir: &Path, target: &str, cardinality: &str) -> Result<SchemaDefinition> {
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
