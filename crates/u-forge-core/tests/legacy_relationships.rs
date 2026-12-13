//! Characterize legacy endpoint sets through the public write and import paths.

use std::{collections::HashMap, fs, path::Path};

use anyhow::Result;
use serde_json::json;
use tempfile::TempDir;
use u_forge_core::{DataIngestion, KnowledgeGraph, ObjectBuilder, ObjectId, SchemaIngestion};

fn reopen_with_schema(world: &Path, schemas: &Path) -> Result<KnowledgeGraph> {
    let schema = SchemaIngestion::load_schemas_from_directory(schemas, "imported_schemas", "1")?;
    KnowledgeGraph::new(world)?
        .get_schema_manager()
        .save_schema(&schema)?;
    KnowledgeGraph::new(world)
}

// Use external declarations, not a hand-built EdgeTypeSchema with the pairing already lost.
fn legacy_world(temp: &TempDir) -> Result<(KnowledgeGraph, HashMap<&'static str, ObjectId>)> {
    for (kind, target) in [("A", Some("B")), ("B", None), ("C", Some("D")), ("D", None)] {
        let mut properties = json!({"name": {"type": "string"}});
        if let Some(target) = target {
            properties["link"] = json!({
                "type": "string", "relationship": {"edgeType": "links", "targetType": target}
            });
        }
        let schema = json!({"name": format!("add_{kind}"), "properties": properties});
        fs::write(
            temp.path().join(format!("{kind}.schema.json")),
            schema.to_string(),
        )?;
    }
    let graph = reopen_with_schema(temp.path(), temp.path())?;
    let ontology = graph.ontology();
    let links = ontology.edge("links").unwrap().definition;
    assert_eq!(links.allowed_source_types, ["A", "C"]);
    assert_eq!(links.allowed_target_types, ["B", "D"]);

    let mut ids = HashMap::new();
    for kind in ["A", "B", "C", "D"] {
        let id = ObjectBuilder::custom(kind.into(), kind.into()).add_to_graph(&graph)?;
        ids.insert(kind, id);
    }
    Ok((graph, ids))
}

const ACCEPTED: [(&str, &str); 4] = [("A", "B"), ("C", "D"), ("A", "D"), ("C", "B")];
// One invalid source, one invalid target: schema-less writes would accept both.
const REJECTED: [(&str, &str); 2] = [("B", "D"), ("A", "C")];

fn assert_cross_product(graph: &KnowledgeGraph, ids: &HashMap<&str, ObjectId>) -> Result<()> {
    let edges = graph.get_all_edges()?;
    assert_eq!(edges.len(), ACCEPTED.len());
    for (from, to) in ACCEPTED {
        assert!(
            edges.iter().any(|edge| {
                edge.from == ids[from] && edge.to == ids[to] && edge.edge_type.as_str() == "links"
            }),
            "missing {from} → {to}"
        );
    }
    Ok(())
}

#[test]
fn direct_writes_accept_declared_and_crossed_pairs() -> Result<()> {
    let temp = TempDir::new()?;
    let (graph, ids) = legacy_world(&temp)?;
    for (from, to) in ACCEPTED {
        graph.connect_objects_str(ids[from], ids[to], "links")?;
    }
    for (from, to) in REJECTED {
        assert!(
            graph
                .connect_objects_str(ids[from], ids[to], "links")
                .is_err()
        );
    }
    assert_cross_product(&graph, &ids)
}

#[tokio::test]
async fn strict_import_accepts_declared_and_crossed_pairs() -> Result<()> {
    let temp = TempDir::new()?;
    let (graph, ids) = legacy_world(&temp)?;
    let file = temp.path().join("links.jsonl");
    let rows = ACCEPTED
        .into_iter()
        .chain(REJECTED)
        .map(|(from, to)| {
            json!({"entitytype": "edge", "from": from, "to": to, "edgeType": "links"}).to_string()
        })
        .collect::<Vec<_>>();
    fs::write(&file, rows.join("\n"))?;
    let mut import = DataIngestion::new(&graph);
    import.import_json_data(file).await?;
    let stats = import.get_stats();
    assert_eq!(stats.relationships_created, ACCEPTED.len());
    assert_eq!(stats.edge_records_skipped, REJECTED.len());
    let diagnostics = fs::read_to_string(stats.diagnostics_path.as_ref().unwrap())?;
    assert!(diagnostics.contains("does not allow source type 'B'"));
    assert!(diagnostics.contains("does not allow target type 'C'"));
    assert_cross_product(&graph, &ids)
}

const FOUNDATION: &str = include_str!("../../../defaults/example_data/foundation-example.jsonl");

fn sine_nomine(temp: &TempDir) -> Result<KnowledgeGraph> {
    let schemas = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults/schemas/Sine Nomine");
    reopen_with_schema(temp.path(), &schemas)
}

#[tokio::test]
async fn foundation_has_no_crossed_pairs_among_accepted_edges() -> Result<()> {
    let temp = TempDir::new()?;
    let graph = sine_nomine(&temp)?;
    // Keep the diagnostics sidecar out of the shipped example directory.
    let file = temp.path().join("foundation.jsonl");
    fs::write(&file, FOUNDATION)?;
    let mut import = DataIngestion::new(&graph);
    import.import_json_data(file).await?;
    let stats = import.get_stats();
    assert_eq!(stats.parse_errors, 0);
    assert_eq!((stats.edges_parsed, stats.edge_records_skipped), (312, 101));
    assert_eq!(stats.relationships_created, 211);
    let nodes: HashMap<_, _> = graph
        .get_all_objects()?
        .into_iter()
        .map(|node| (node.id, node))
        .collect();
    let ontology = graph.ontology();
    let edges = graph.get_all_edges()?;
    assert_eq!(edges.len(), stats.relationships_created);
    let mut explicit = HashMap::new();
    let mut unspecified = 0;
    for edge in &edges {
        let source = &nodes[&edge.from];
        let target = &nodes[&edge.to];
        let label = edge.edge_type.as_str();
        let object = ontology
            .object(&source.object_type, source.schema_name.as_deref())
            .unwrap();
        // Compare to the owning fields, not the pooled target list being characterized.
        let mut declarations = object
            .definition
            .properties
            .values()
            .filter_map(|p| p.relationship.as_ref())
            .filter(|r| r.edge_type == label);
        if declarations
            .clone()
            .any(|r| r.target_type.as_ref() == Some(&target.object_type))
        {
            *explicit.entry(label).or_insert(0) += 1;
        } else {
            assert!(
                declarations.any(|r| r.target_type.is_none()),
                "no declaration for {} -[{label}]-> {}",
                source.name,
                target.name
            );
            unspecified += 1;
        }
    }
    assert_eq!(
        explicit,
        HashMap::from([("a_part_of", 48), ("located_in", 26)])
    );
    assert_eq!(unspecified, 137);
    Ok(())
}
