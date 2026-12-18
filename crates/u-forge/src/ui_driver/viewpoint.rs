//! Shared by the canvas input test and the isolated screenshot scenario.
use anyhow::Result;
use serde_json::json;
use std::path::Path;
use u_forge_core::{
    Edge, EdgeAnchor, EdgeType, GraphMutation, KnowledgeGraph, ObjectId, ObjectMetadata,
    SchemaIngestion, queue::CancellationToken,
};

pub fn proposal() -> Result<u_forge_core::SchemaDefinition> {
    // The loose reader prints progress to stdout, which belongs to the
    // driver protocol. Compile the same files through the package reader.
    let mut candidate = u_forge_core::schema::package::Candidate::initial("sine-nomine");
    let path = Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/drafts/sine-nomine/proposal/schemas"
    ));
    for file in SchemaIngestion::list_schema_files(path)? {
        let value: serde_json::Value = serde_json::from_slice(&std::fs::read(file)?)?;
        candidate
            .definitions
            .insert(value["name"].as_str().unwrap().to_owned(), value);
    }
    Ok(candidate.validate(None)?.definition().clone())
}

pub fn seed(graph: &KnowledgeGraph) -> Result<[ObjectId; 5]> {
    let schema = proposal()?;
    graph.activate_schemas(
        &graph.preview_imported_schemas(schema)?,
        &CancellationToken::new(),
    )?;
    let add = |index: usize, kind: &str, name: &str, properties| {
        let mut object = ObjectMetadata::new(kind.into(), name.into());
        object.id = ObjectId::parse_str(&format!("{index:08}-0000-4000-8000-000000000000"))?;
        object.properties = properties;
        graph.add_object(object)
    };
    let mara = add(
        1,
        "actor",
        "Mara",
        json!({"role":"miller","secrets":[
            {"id":"entrance","title":"Tunnel entrance","fact":"The third floorboard lifts a latch leading to the west bank."},
            {"id":"password","title":"Passphrase","fact":"Nine crows."}
        ]}),
    )?;
    let ivo = add(2, "actor", "Ivo", json!({}))?;
    let stranger = add(3, "actor", "Ivo", json!({}))?;
    let mill = add(4, "place", "Mill", json!({}))?;
    let yard = add(5, "place", "Yard", json!({}))?;
    for link in [
        Edge::new(mara, ivo, EdgeType::new("shared_with"))
            .with_from_anchor(EdgeAnchor::new("secrets", "entrance"))
            .with_metadata(
                "message".into(),
                "Look beneath the mill’s third floorboard.".into(),
            )
            .with_metadata("when".into(), "During the siege.".into()),
        Edge::new(ivo, mill, EdgeType::new("located_at")),
        Edge::new(mill, yard, EdgeType::new("within")),
    ] {
        graph.apply_mutation(GraphMutation::UpsertEdge(link))?;
    }
    graph.save_layout(&[
        (mara, 0., 0.),
        (ivo, 100., -50.),
        (stranger, -110., 75.),
        (mill, 175., 30.),
        (yard, 65., 95.),
    ])?;
    Ok([mara, ivo, stranger, mill, yard])
}
