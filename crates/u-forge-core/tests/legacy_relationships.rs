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
