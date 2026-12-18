//! Characterize legacy endpoint sets through the public write and import paths.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::Path,
};

use anyhow::Result;
use serde_json::{Value, json};
use tempfile::TempDir;
use u_forge_core::ingest::JsonEntry;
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

#[path = "support/location_rows.rs"]
mod rows;
use rows::{VAULT, WARDEN, edge, place, warden};

fn legacy_graph(temp: &TempDir) -> Result<KnowledgeGraph> {
    for schema in rows::definitions() {
        let name = schema["name"].as_str().unwrap();
        fs::write(
            temp.path().join(format!("{name}.schema.json")),
            schema.to_string(),
        )?;
    }
    reopen_with_schema(temp.path(), temp.path())
}

#[tokio::test]
async fn strict_legacy_import_audits_every_record_and_surviving_pair() -> Result<()> {
    let temp = TempDir::new()?;
    let graph = legacy_graph(&temp)?;
    let file = temp.path().join("audit.jsonl");
    let rows = [
        warden(Some("Windport")),
        place("Windport"),
        place(VAULT),
        json!({"entitytype":"node","id":"unnamed","nodetype":"location","properties":{}}),
        edge(WARDEN, "located_in", "Windport"),
        edge(VAULT, "a_part_of", "Windport"),
        edge("Windport", "present_in", WARDEN),
        edge(WARDEN, "located_in", "Missing"),
        edge("Missing", "located_in", "Nowhere"),
        edge(WARDEN, "maintains", VAULT),
        edge(WARDEN, "a_part_of", "Windport"),
    ];
    fs::write(
        &file,
        rows.iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n"),
    )?;
    let mut import = DataIngestion::new(&graph);
    import.import_json_data(file).await?;
    let stats = import.get_stats();
    reconcile_import(&graph, &rows, stats.diagnostics_path.as_ref().unwrap())?;
    assert_eq!(stats.parse_errors, 0);
    assert_eq!(stats.objects_created, 3);
    assert_eq!((stats.edges_parsed, stats.edge_records_skipped), (7, 4));
    assert_eq!(stats.relationships_created, 3);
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
        HashMap::from([("a_part_of", 1), ("located_in", 1)])
    );
    assert_eq!(unspecified, 1);
    Ok(())
}

// This file uses unique literal names for every named node and edge endpoint.
// Compare both directions of the audit: no silent loss and no added facts.
fn reconcile_import(graph: &KnowledgeGraph, rows: &[Value], sidecar: &Path) -> Result<()> {
    let mut diagnostics = fs::read_to_string(sidecar)?
        .lines()
        .map(serde_json::from_str)
        .collect::<serde_json::Result<Vec<Value>>>()?;
    let mut take = |constraint: &str, prefix: String| {
        let index = diagnostics.iter().position(|d| {
            d["category"] == "validation"
                && d["constraint"] == constraint
                && d["item"].as_str().unwrap().starts_with(&prefix)
        });
        diagnostics.swap_remove(index.unwrap_or_else(|| panic!("missing {constraint}: {prefix}")))
    };

    let nodes = graph.get_all_objects()?;
    let mut by_name = HashMap::new();
    for node in &nodes {
        assert!(by_name.insert(node.name.as_str(), node).is_none());
    }
    let mut edges = graph.get_all_edges()?;
    let mut named = HashSet::new();
    let mut unknown = HashSet::new();
    let ontology = graph.ontology();
    for (i, row) in rows.iter().enumerate() {
        let number = i + 1;
        match serde_json::from_value(row.clone())? {
            JsonEntry::Node {
                id,
                node_type,
                mut properties,
            } => {
                if id == "unnamed" {
                    assert!(!properties.contains_key("name"));
                    take("object:<unknown>:property:name", format!("source_id={id};"));
                    continue;
                }
                let name = properties.remove("name").unwrap();
                let node = by_name[name.as_str().unwrap()];
                assert_eq!(node.object_type, node_type, "line {number}");
                assert_eq!(node.properties, Value::Object(properties), "line {number}");
                assert!(named.insert(node.id));
            }
            JsonEntry::Edge {
                from,
                to,
                edge_type,
            } => {
                if from == "Missing" || to == "Missing" {
                    let d = take(
                        "edge_endpoint_resolves_uniquely",
                        format!("{from} -[{edge_type}]-> {to}:"),
                    );
                    let missing = d["details"]["unresolved_endpoints"].as_array().unwrap();
                    assert!(!missing.is_empty());
                    for (role, name) in [("from", from), ("to", to)] {
                        let unresolved = missing.iter().any(|e| {
                            e["role"] == role && e["reference"] == name && e["reason"] == "missing"
                        });
                        assert_eq!(
                            unresolved,
                            !by_name.contains_key(name.as_str()),
                            "line {number}"
                        );
                    }
                    continue;
                }
                let source = by_name[from.as_str()];
                let target = by_name[to.as_str()];
                let undeclared = ontology.edge(&edge_type).is_none();
                if undeclared || (from == WARDEN && edge_type == "a_part_of") {
                    let prefix = format!(
                        "{from}({}) -[{edge_type}]-> {to}({}): ",
                        source.object_type, target.object_type
                    );
                    let d = take(&format!("edge:{edge_type}"), prefix);
                    let item = d["item"].as_str().unwrap();
                    if undeclared {
                        assert!(item.contains("Unknown edge type"));
                        unknown.insert(edge_type);
                    } else {
                        assert!(item.contains("does not allow source type"));
                    }
                    continue;
                }
                let index = edges.iter().position(|e| {
                    e.from == source.id && e.to == target.id && e.edge_type.as_str() == edge_type
                });
                edges.swap_remove(index.unwrap_or_else(|| panic!("missing line {number}: {row}")));
            }
        }
    }
    assert_eq!(named.len(), nodes.len());
    assert_eq!(unknown, HashSet::from(["maintains".to_owned()]));
    assert!(edges.is_empty());
    assert!(diagnostics.is_empty());
    Ok(())
}

#[tokio::test]
async fn location_text_and_explicit_edges_remain_independent() -> Result<()> {
    let original = warden(Some("Windport"));
    for (edge_target, ambiguous) in [
        (Some("Windport"), false), // matching
        (None, false),             // text only
        (Some(VAULT), false),      // conflicting
        (Some("Windport"), true),  // two distinct location IDs
    ] {
        let temp = TempDir::new()?;
        let graph = legacy_graph(&temp)?;
        let places = temp.path().join("places.jsonl");
        fs::write(&places, format!("{}\n{}", place("Windport"), place(VAULT)))?;
        DataIngestion::new(&graph).import_json_data(places).await?;
        let mut windport = graph.find_by_name("location", "Windport")?;
        assert_eq!(windport.len(), 1); // Even text alone has a unique candidate here.
        if ambiguous {
            // Repeated JSONL nodes with the same type and name would be reused.
            let mut second = windport.remove(0);
            second.id = ObjectId::new_v4();
            graph.add_object(second)?;
        }

        let file = temp.path().join("keeper.jsonl");
        let mut input = original.to_string();
        if let Some(name) = edge_target {
            let edge = edge(WARDEN, "located_in", name);
            input.push('\n');
            input.push_str(&edge.to_string());
        }
        fs::write(&file, input)?;
        let mut import = DataIngestion::new(&graph);
        import.import_json_data(file).await?;
        let stats = import.get_stats();
        assert_eq!(stats.objects_created, 1);
        assert_eq!(stats.edge_records_skipped, usize::from(ambiguous));
        if ambiguous {
            assert_ambiguous_windport(&graph, stats.diagnostics_path.as_ref().unwrap())?;
        } else {
            assert!(stats.diagnostics_path.is_none());
        }

        drop(graph);
        let reopened = KnowledgeGraph::new(temp.path())?;
        let keeper = reopened.find_by_name("npc", WARDEN)?.remove(0);
        assert_eq!(keeper.properties["currentLocation"], "Windport");
        assert_eq!(keeper.properties["role"], "Warden of Windport");
        assert_eq!(
            keeper.properties["description"],
            original["properties"]["description"]
        );
        let edges = reopened.get_all_edges()?;
        if let Some(name) = edge_target.filter(|_| !ambiguous) {
            let target = reopened.find_by_name("location", name)?.remove(0);
            assert_eq!(edges.len(), 1);
            assert_eq!(edges[0].from, keeper.id);
            assert_eq!(edges[0].to, target.id);
            assert_eq!(edges[0].edge_type.as_str(), "located_in");
        } else {
            assert!(edges.is_empty());
        }
    }
    Ok(())
}

fn assert_ambiguous_windport(graph: &KnowledgeGraph, sidecar: &Path) -> Result<()> {
    let diag: Value = serde_json::from_str(&fs::read_to_string(sidecar)?)?;
    assert_eq!(diag["constraint"], "edge_endpoint_resolves_uniquely");
    let unresolved = &diag["details"]["unresolved_endpoints"][0];
    assert_eq!(unresolved["reason"], "ambiguous");
    assert_eq!(unresolved["role"], "to");
    assert_eq!(unresolved["reference"], "Windport");
    let candidates = unresolved["candidates"].as_array().unwrap();
    let places = graph.find_by_name("location", "Windport")?;
    assert_eq!(places.len(), 2);
    assert_eq!(candidates.len(), 2);
    for place in places {
        assert!(candidates.iter().any(|c| c["id"] == json!(place.id)));
    }
    Ok(())
}
