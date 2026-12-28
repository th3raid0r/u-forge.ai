//! #519: 41 records, 40 directed links, no search refresh. No seed IDs returned.
use anyhow::Result;
use serde_json::json;
use std::path::Path;
use u_forge_core::{
    Edge, EdgeAnchor, EdgeEdit, EdgeType, KnowledgeGraph, ObjectBuilder, SchemaIngestion,
    queue::CancellationToken, schema::Visibility,
};

pub fn world(dir: &Path) -> Result<KnowledgeGraph> {
    let graph = KnowledgeGraph::new(dir)?;
    let mut rules = SchemaIngestion::load_import_directory(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../defaults/example_data/asterion/ontology"),
    )?;
    // Let a person carry the same live pressure as a place in this fixture.
    let situations = rules.object_types["place"].properties["situations"].clone();
    rules
        .object_types
        .get_mut("actor")
        .unwrap()
        .properties
        .insert("situations".into(), situations);
    let preview = graph.preview_imported_schemas(rules)?;
    let cancel = CancellationToken::new();
    graph.activate_schemas(&preview, &cancel)?;

    let actor = |name: &str| ObjectBuilder::custom("actor".into(), name.into());
    let a = actor("Lantern A")
        .with_json_property(
            "secrets".into(),
            json!([
                {"id":"one","fact":"First private note"},
                {"id":"two","fact":"Second private note"}
            ]),
        )
        .with_json_property(
            "situations".into(),
            json!([{"issue":"Blackout","status":"live"}]),
        )
        .add_to_graph(&graph)?;
    let b = actor("Echo [B]").add_to_graph(&graph)?;
    let c = actor("Echo [B]")
        .with_json_property("situations".into(), json!([]))
        .add_to_graph(&graph)?;
    let stance = |from, to| {
        EdgeEdit::Put(
            Edge::new(from, to, EdgeType::new("stance_toward"))
                .with_metadata("stance".into(), "trusts".into()),
        )
    };
    let mut lantern = graph.begin_patch(a)?;
    for key in ["one", "two"] {
        lantern.edges.push(EdgeEdit::Put(
            Edge::new(a, b, EdgeType::new("shared_with"))
                .with_from_anchor(EdgeAnchor::new("secrets", key))
                .with_metadata("message".into(), format!("Warning {key}")),
        ));
    }
    lantern
        .edges
        .extend([stance(b, a), stance(a, a), stance(a, c)]);
    graph.commit_edit(&lantern, &cancel)?;

    let admiral = actor("Admiral").add_to_graph(&graph)?;
    let mut fleet = graph.begin_patch(admiral)?;
    for i in 1..=35 {
        let sailor = actor(&format!("Sailor {i}")).add_to_graph(&graph)?;
        fleet.edges.push(stance(admiral, sailor));
    }
    graph.commit_edit(&fleet, &cancel)?;

    let mut hidden = actor("Hidden isolate").build();
    hidden
        .visibility_overrides
        .insert("name".into(), Visibility::Private);
    graph.add_object(hidden)?;
    ObjectBuilder::custom("place".into(), "Empty island".into()).add_to_graph(&graph)?;
    Ok(graph)
}
