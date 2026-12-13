use serde_json::json;
use tempfile::TempDir;
use u_forge_core::{
    DataIngestion, EdgeTypeSchema, KnowledgeGraph, ObjectMetadata, ObjectTypeSchema,
    PropertySchema, SchemaDefinition,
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
        manager.save_schema(&services(namespace, field)).unwrap();
    }
    let bound = ObjectMetadata::new("Service".into(), "Storage".into())
        .with_schema("alpha".into())
        .with_json_property("latency".into(), json!(5));
    graph.add_object(bound.clone()).unwrap();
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
    graph.add_object(unbound).unwrap();
    let file = temp.path().join("services.jsonl");
    std::fs::write(&file, r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"Service","properties":{"name":"API","replicas":"3","latency":9}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000002","nodetype":"Team","properties":{"name":"Platform"}}
{"entitytype":"edge","from":"API","to":"Platform","edgeType":"owned_by"}
{"entitytype":"edge","from":"API","to":"Storage","edgeType":"depends_on"}
{"entitytype":"edge","from":"API","to":"Platform","edgeType":"depends_on"}"#).unwrap();
    let mut import = DataIngestion::new(&graph);
    import.import_json_data(&file).await.unwrap();
    let stats = import.get_stats();
    assert_eq!(stats.objects_created, 2);
    assert_eq!(stats.relationships_created, 2);
    assert_eq!(stats.dropped_properties, 1);
    assert!(stats.diagnostics_path.is_some());
    let api = graph.find_by_name("Service", "API").unwrap().pop().unwrap();
    assert_eq!(api.schema_name.as_deref(), Some("imported_schemas"));
    assert_eq!(api.properties, json!({"replicas": 3.0}));

    // Before cutover the Assistant's last-in-name-order merge disagrees
    // with both the bound edit and the unbound create above.
    let prompt = graph.merged_schema_definition().unwrap().unwrap();
    assert_eq!(prompt.object_types["Service"].description, "zeta");
    assert_eq!(prompt.edge_types["owned_by"].description, "zeta");
}
