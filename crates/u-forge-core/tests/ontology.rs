use serde_json::json;
use tempfile::TempDir;
use u_forge_core::{
    DataIngestion, EdgeTypeSchema, KnowledgeGraph, ObjectMetadata, ObjectTypeSchema,
    PropertySchema, SchemaDefinition, SchemaIngestion,
};

fn services(namespace: &str, field: &str) -> SchemaDefinition {
    let mut schema = SchemaDefinition::new(namespace.into(), "1".into(), String::new());
    schema.add_object_type(
        "Service".into(),
        ObjectTypeSchema::new("Service".into(), namespace.into())
            .with_property(field.into(), PropertySchema::number(field))
            .with_required_property(field.into()),
    );
    schema.add_object_type(
        "Team".into(),
        ObjectTypeSchema::new("Team".into(), String::new()),
    );
    for (label, target) in [("owned_by", "Team"), ("depends_on", "Service")] {
        schema.add_edge_type(
            label.into(),
            EdgeTypeSchema::new(label.into(), namespace.into())
                .with_source_types(vec!["Service".into()])
                .with_target_types(vec![target.into()]),
        );
    }
    schema
}

#[tokio::test]
async fn collisions_keep_strict_bindings_and_unbound_import_precedence() {
    let temp = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    let manager = graph.get_schema_manager();
    for (namespace, field) in [
        ("zeta", "timeout"),
        ("default", "capacity"),
        ("alpha", "latency"),
        ("imported_schemas", "replicas"),
    ] {
        let mut schema = services(namespace, field);
        if namespace == "alpha" {
            // An edge does NOT inherit the target object's namespace.
            schema
                .edge_types
                .get_mut("depends_on")
                .unwrap()
                .allowed_target_types = vec!["Team".into()];
        }
        manager.save_schema(&schema).unwrap();
    }
    let bound = ObjectMetadata::new("Service".into(), "Storage".into())
        .with_schema("alpha".into())
        .with_json_property("latency".into(), json!(5));
    graph.add_object(bound.clone()).unwrap();
    assert!(graph.validate_object(&bound).await.unwrap().valid);
    let ontology = graph.ontology();
    assert_eq!(
        ontology
            .object("Service", Some("alpha"))
            .unwrap()
            .schema
            .name,
        "alpha"
    );
    assert_eq!(
        ontology.object("Service", None).unwrap().schema.name,
        "imported_schemas"
    );
    assert_eq!(
        ontology.edge("depends_on").unwrap().schema.name,
        "imported_schemas"
    );
    let mut invalid = bound.clone();
    invalid.properties = json!({"replicas": 4});
    assert!(graph.update_object(invalid.clone()).is_err());
    invalid.schema_name = Some("missing".into());
    assert!(graph.update_object(invalid).is_err());
    assert_eq!(
        graph.get_object(bound.id).unwrap().unwrap().properties,
        bound.properties
    );

    let unbound = ObjectMetadata::new("Service".into(), "Router".into())
        .with_json_property("replicas".into(), json!(2));
    let mut uncoerced = unbound.clone();
    uncoerced.properties = json!({"replicas": "2"});
    assert!(graph.add_object(uncoerced).is_err());
    graph.add_object(unbound).unwrap();
    let file = temp.path().join("services.jsonl");
    std::fs::write(&file, r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"Service","properties":{"name":"API","replicas":"3","latency":9}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000002","nodetype":"Team","properties":{"name":"Platform"}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000003","nodetype":"Service","properties":{"name":"Storage","replicas":99}}
{"entitytype":"edge","from":"API","to":"Platform","edgeType":"owned_by"}
{"entitytype":"edge","from":"API","to":"Storage","edgeType":"depends_on"}
{"entitytype":"edge","from":"API","to":"Platform","edgeType":"depends_on"}"#).unwrap();
    let mut import = DataIngestion::new(&graph);
    import.import_json_data(&file).await.unwrap();
    let stats = import.get_stats();
    assert_eq!(stats.objects_created, 2);
    assert_eq!(stats.relationships_created, 2);
    assert_eq!(stats.dropped_properties, 1);
    assert_eq!(stats.objects_reused, 1);
    assert_eq!(stats.edge_records_skipped, 1);
    let diagnostics = std::fs::read_to_string(stats.diagnostics_path.as_ref().unwrap()).unwrap();
    assert!(diagnostics.contains("object:Service:property:latency"));
    let reused = graph.get_object(bound.id).unwrap().unwrap();
    assert_eq!(reused.schema_name.as_deref(), Some("alpha"));
    assert_eq!(reused.properties, bound.properties);
    let api = graph.find_by_name("Service", "API").unwrap().pop().unwrap();
    assert_eq!(api.schema_name.as_deref(), Some("imported_schemas"));
    assert_eq!(api.properties, json!({"replicas": 3.0}));

    // The bounded prompt can represent every binding without overwriting
    // the strict unbound selection, even when the last name sorts later.
    assert_eq!(
        ontology
            .object_variants("Service")
            .map(|s| s.schema.name.as_str())
            .collect::<Vec<_>>(),
        ["imported_schemas", "default", "alpha", "zeta"]
    );
    assert_eq!(
        ontology.edge("owned_by").unwrap().definition.description,
        "imported_schemas"
    );
}

#[tokio::test]
async fn reused_importer_selects_the_active_revision_once_per_file() {
    let temp = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    let mut import = DataIngestion::new(&graph);
    let file = temp.path().join("services.jsonl");
    for (name, field) in [("First", "capacity"), ("Second", "latency")] {
        graph
            .get_schema_manager()
            .save_schema(&services("ops", field))
            .unwrap();
        let row = json!({
            "entitytype": "node", "id": "00000000-0000-0000-0000-000000000001",
            "nodetype": "Service", "properties": {"name": name, (field): "5"}
        });
        std::fs::write(&file, row.to_string()).unwrap();
        import.import_json_data(&file).await.unwrap();
        let stored = graph.find_by_name("Service", name).unwrap().pop().unwrap();
        assert_eq!(stored.schema_name.as_deref(), Some("ops"));
        assert_eq!(stored.properties, json!({(field): 5.0}));
    }
}

#[test]
fn fallback_is_per_label_and_old_snapshots_keep_their_revision() {
    let temp = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    let manager = graph.get_schema_manager();
    manager.save_schema(&services("zeta", "timeout")).unwrap();
    let mut alpha = services("alpha", "latency");
    manager.save_schema(&alpha).unwrap();
    let first = graph.ontology();
    let service = first.object("Service", None).unwrap();
    assert_eq!(service.schema.id, alpha.id);
    assert_eq!(first.edge("owned_by").unwrap().schema.name, "alpha");

    // Same schema ID and version; the snapshot, not the version string,
    // identifies the active definitions.
    alpha.object_types.clear();
    manager.save_schema(&alpha).unwrap();
    let second = graph.ontology();
    assert!(second.object("Service", Some("alpha")).is_none());
    assert_eq!(second.object("Service", None).unwrap().schema.name, "zeta");
    assert!(service.definition.properties.contains_key("latency"));

    manager
        .save_schema(&services("default", "capacity"))
        .unwrap();
    manager
        .save_schema(&SchemaDefinition::new(
            "imported_schemas".into(),
            "1".into(),
            String::new(),
        ))
        .unwrap();
    let view = graph.ontology();
    assert_eq!(view.object("Service", None).unwrap().schema.name, "default");
    assert_eq!(view.edge("owned_by").unwrap().schema.name, "default");
    manager.delete_schema("default").unwrap();
    assert_eq!(
        graph
            .ontology()
            .object("Service", None)
            .unwrap()
            .schema
            .name,
        "zeta"
    );
    graph.clear_schemas().unwrap();
    assert!(graph.ontology().is_empty());
    assert_eq!(view.object("Service", None).unwrap().schema.name, "default");
}

#[test]
fn shipped_sine_nomine_definitions_resolve_after_offline_reopen() {
    let temp = TempDir::new().unwrap();
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults/schemas/Sine Nomine");
    let shipped =
        SchemaIngestion::load_schemas_from_directory(path, "imported_schemas", "1").unwrap();
    {
        let graph = KnowledgeGraph::new(temp.path()).unwrap();
        graph
            .get_schema_manager()
            .save_schema(&SchemaDefinition::create_default())
            .unwrap();
        graph.get_schema_manager().save_schema(&shipped).unwrap();
    }
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    let view = graph.ontology();
    assert_eq!(view.object("location", None).unwrap().schema.id, shipped.id);
    assert_eq!(
        view.object("location", Some("default"))
            .unwrap()
            .schema
            .name,
        "default"
    );
    assert_eq!(view.edge("located_in").unwrap().schema.id, shipped.id);
    let mut npc = ObjectMetadata::new("npc".into(), "Mayor".into());
    npc.properties = json!({"role":"Mayor","status":"active","currentLocation":"Terminus","description":"Mayor of Terminus"});
    graph.add_object(npc).unwrap();
}
