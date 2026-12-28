//! Shared by the canvas input test and the isolated screenshot scenario.
use anyhow::Result;
use serde_json::json;
use std::path::Path;
use u_forge_core::{
    Edge, EdgeAnchor, EdgeType, GraphMutation, KnowledgeGraph, ObjectId, ObjectMetadata,
    SchemaIngestion, queue::CancellationToken,
};

pub fn starter_schema() -> Result<u_forge_core::SchemaDefinition> {
    let defaults = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults");
    SchemaIngestion::load_import_directory(&u_forge_core::DataConfig::schema_in(&defaults))
}

fn add(
    graph: &KnowledgeGraph,
    index: usize,
    kind: &str,
    name: &str,
    properties: serde_json::Value,
) -> Result<ObjectId> {
    let mut object = ObjectMetadata::new(kind.into(), name.into());
    object.id = ObjectId::parse_str(&format!("{index:08}-0000-4000-8000-000000000000"))?;
    object.properties = properties;
    graph.add_object(object)
}

fn actors(graph: &KnowledgeGraph) -> Result<[ObjectId; 3]> {
    let schema = starter_schema()?;
    graph.activate_schemas(
        &graph.preview_imported_schemas(schema)?,
        &CancellationToken::new(),
    )?;
    let mara = add(
        graph,
        1,
        "actor",
        "Mara",
        json!({"role":"miller","secrets":[
            {"id":"entrance","title":"Tunnel entrance","fact":"The third floorboard lifts a latch leading to the west bank."},
            {"id":"password","title":"Passphrase","fact":"Nine crows."}
        ]}),
    )?;
    let ivo = add(graph, 2, "actor", "Ivo", json!({}))?;
    let stranger = add(graph, 3, "actor", "Ivo", json!({}))?;
    Ok([mara, ivo, stranger])
}

/// An anchoredEdges-only world: no narrative rule or plain owner relationship.
pub fn anchored_only(graph: &KnowledgeGraph) -> Result<Edge> {
    let dir = tempfile::tempdir()?;
    let fixture = json!({
        "name":"actor",
        "properties":{
            "name":{"type":"string","visibility":"public"},
            "secrets":{"type":"array","items":{"type":"object","properties":{
                "token":{"type":"string","required":true},"fact":{"type":"text"}
            }}},
            "rumors":{"type":"array","items":{"type":"object","properties":{
                "id":{"type":"string","required":true},"claim":{"type":"text"}
            }}}
        },
        "anchors":{"secrets":{"key":"token"},"rumors":{"key":"id"}},
        "anchoredEdges":[{"edgeType":"supports","sourceCollection":"secrets",
            "targetType":"actor","targetCollection":"rumors"}]
    });
    std::fs::write(dir.path().join("actor.schema.json"), fixture.to_string())?;
    let schema = SchemaIngestion::load_schemas_from_directory(dir.path(), "imported_schemas", "1")?;
    graph.activate_schemas(
        &graph.preview_imported_schemas(schema)?,
        &CancellationToken::new(),
    )?;
    let mara = add(
        graph,
        1,
        "actor",
        "Mara",
        json!({"secrets":[{"token":"a","fact":"Door"}]}),
    )?;
    let ivo = add(
        graph,
        2,
        "actor",
        "Ivo",
        json!({"rumors":[{"id":"a","claim":"Door"}]}),
    )?;
    let edge = Edge::new(mara, ivo, EdgeType::new("supports"))
        .with_from_anchor(EdgeAnchor::new("secrets", "a"))
        .with_to_anchor(EdgeAnchor::new("rumors", "a"));
    graph.apply_mutation(GraphMutation::UpsertEdge(edge.clone()))?;
    graph.save_layout(&[(mara, 0., 0.), (ivo, 120., 0.)])?;
    Ok(edge)
}

/// Five directed keys at Mara but only two external neighbors (#532).
pub fn connections(graph: &KnowledgeGraph) -> Result<[ObjectId; 4]> {
    let [a, b, c] = actors(graph)?;
    let isolated = add(graph, 4, "actor", "Alba", json!({}))?;
    for key in ["entrance", "password"] {
        let edge = Edge::new(a, b, EdgeType::new("shared_with"))
            .with_from_anchor(EdgeAnchor::new("secrets", key))
            .with_metadata("message".into(), format!("A hint about {key}."));
        graph.apply_mutation(GraphMutation::UpsertEdge(edge))?;
    }
    for (from, to) in [(b, a), (a, a), (a, c)] {
        let edge = Edge::new(from, to, EdgeType::new("stance_toward"))
            .with_metadata("stance".into(), "trust".into());
        graph.apply_mutation(GraphMutation::UpsertEdge(edge))?;
    }
    graph.save_layout(&[
        (a, 0., 0.),
        (b, 180., 0.),
        (c, -150., 60.),
        (isolated, 80., 100.),
    ])?;
    Ok([a, b, c, isolated])
}

pub fn seed(graph: &KnowledgeGraph) -> Result<[ObjectId; 5]> {
    let [mara, ivo, stranger] = actors(graph)?;
    let mill = add(graph, 4, "place", "Mill", json!({}))?;
    let yard = add(graph, 5, "place", "Yard", json!({}))?;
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
