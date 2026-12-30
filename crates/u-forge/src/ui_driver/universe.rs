//! Shared GPUI and Wayland fixture: Mara pilots the disputed Reed County ferry.
use anyhow::Result;
use std::path::Path;
use u_forge_core::{
    DataConfig, KnowledgeGraph, ObjectBuilder, SchemaIngestion, queue::CancellationToken,
};

pub fn seed(graph: &KnowledgeGraph) -> Result<()> {
    let defaults = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults");
    let schema = SchemaIngestion::load_import_directory(&DataConfig::schema_in(&defaults))?;
    graph.activate_schemas(
        &graph.preview_imported_schemas(schema)?,
        &CancellationToken::new(),
    )?;
    let mut positions = Vec::new();
    let mut add = |kind: &str, name: &str, x, y| -> Result<_> {
        let node = ObjectBuilder::custom(kind.into(), name.into());
        let node = match kind {
            "actor" => node.with_property("role".into(), "ferry pilot".into()),
            "rule" => node.with_property("kind".into(), "ability".into()),
            _ => node,
        };
        let id = node.add_to_graph(graph)?;
        positions.push((id, x, y));
        Ok(id)
    };
    let kingdom = add("place", "Kingdom of Aster", -110., -160.)?;
    let reed = add("place", "Reed County", -200., -40.)?;
    let salt = add("place", "Salt County", -45., -40.)?;
    let port = add("place", "Port Rill", -200., 80.)?;
    add("place", "Free City of Orra", -45., 80.)?;
    let watch = add("faction", "Harbor Watch", 100., -160.)?;
    let guild = add("faction", "River Guild", 205., -35.)?;
    let mara = add("actor", "Mara", 100., 80.)?;
    let ai = add("rule", "True AI", -110., 180.)?;
    let autonomy = add("rule", "Autonomy", 110., 180.)?;
    for (child, parent) in [
        (reed, kingdom),
        (salt, kingdom),
        (port, reed),
        (autonomy, ai),
    ] {
        graph.connect_objects_str(child, parent, "within")?;
    }
    for faction in [watch, guild] {
        graph.connect_objects_str(mara, faction, "member_of")?;
    }
    graph.save_layout(&positions)?;
    Ok(())
}
