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

/// Put Ash Hamlet closer to Salvor on screen than the ferry he lives near.
/// The five ports trade with Smyrno and relay cargo around the coast.
pub fn trade_routes(graph: &KnowledgeGraph) -> Result<[ObjectId; 6]> {
    graph.activate_schemas(
        &graph.preview_imported_schemas(starter_schema()?)?,
        &CancellationToken::new(),
    )?;
    let salvor = add(graph, 1, "actor", "Salvor Hardin", json!({"role":"mayor"}))?;
    let talla = add(graph, 2, "actor", "Talla Reed", json!({"role":"courier"}))?;
    let orrin = add(
        graph,
        3,
        "actor",
        "Orrin Pike",
        json!({
            "role":"customs clerk",
            "objectives":[{"id":"raid","aim":"Seize the untaxed wool before market day."}],
            "secrets":[{"id":"bribe","title":"Missing tariffs","fact":"I pocketed the ferry tolls."}]
        }),
    )?;
    let mut positions = vec![(salvor, 0., 0.), (talla, 250., 110.), (orrin, -150., 10.)];
    let mut place = |name: &str, kind: &str, x, y| -> Result<_> {
        let id = add(
            graph,
            positions.len() + 1,
            "place",
            name,
            json!({"kind":kind}),
        )?;
        positions.push((id, x, y));
        Ok(id)
    };
    let gate = place("Tidegate", "walled town", 5., -95.)?;
    let landing = place("Ferry Landing", "river crossing", 150., -125.)?;
    let pass = place("Wool Pass", "mountain pass", 140., 155.)?;
    let hamlet = place("Ash Hamlet", "sheep farming village", 75., 65.)?;
    let smyrno = place("Kingdom of Smyrno", "island kingdom", -130., 170.)?;
    let ports = [
        place("Glass Bay", "glassworks", -240., 85.)?,
        place("Herring Point", "fish market", -255., 215.)?,
        place("Salt Quay", "salt pans", -130., 275.)?,
        place("Red Wharf", "dyeworks", 0., 235.)?,
        place("Greenhaven", "timber yards", -45., 100.)?,
    ];
    for (from, to) in [(salvor, gate), (talla, pass), (orrin, ports[0])] {
        graph.connect_objects_str(from, to, "located_at")?;
    }
    for edge in [
        Edge::new(landing, gate, EdgeType::new("connects_to"))
            .with_metadata("route".into(), "The ferry runs only on the ebb.".into()),
        Edge::new(pass, hamlet, EdgeType::new("connects_to"))
            .with_metadata("route".into(), "Drovers’ road".into()),
        Edge::new(orrin, salvor, EdgeType::new("shared_with"))
            .with_from_anchor(EdgeAnchor::new("secrets", "bribe"))
            .with_metadata("message".into(), "The toll chest is empty.".into()),
        Edge::new(orrin, hamlet, EdgeType::new("targets"))
            .with_from_anchor(EdgeAnchor::new("objectives", "raid")),
        Edge::new(talla, salvor, EdgeType::new("stance_toward")).with_metadata(
            "stance".into(),
            "Distrusts the mayor’s tax collectors.".into(),
        ),
    ] {
        graph.apply_mutation(GraphMutation::UpsertEdge(edge))?;
    }
    for port in ports {
        graph.connect_objects_str(port, smyrno, "connects_to")?;
    }
    for pair in ports.windows(2) {
        graph.connect_objects_str(pair[0], pair[1], "connects_to")?;
    }
    graph.save_layout(&positions)?;
    Ok([salvor, talla, orrin, landing, smyrno, hamlet])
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
