use serde_json::{Value, json};
use std::{path::Path, sync::Arc};
use tempfile::TempDir;
use u_forge_core::{
    DataIngestion, KnowledgeGraph, ObjectMetadata, ObjectTypeSchema, PropertySchema, PropertyType,
    SchemaDefinition, SchemaIngestion, schema::ValidationRule,
};

#[path = "support/quantity.rs"]
mod quantity;

fn example(kind: &PropertyType) -> Value {
    match kind {
        PropertyType::String | PropertyType::Text | PropertyType::Reference(_) => json!("example"),
        PropertyType::Enum(options) => json!(options[0]),
        PropertyType::Number => json!(1.0),
        PropertyType::Boolean => json!(true),
        PropertyType::Array(_) => json!([]),
        PropertyType::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, field)| (key.clone(), example(&field.property_type)))
                .collect(),
        ),
    }
}

#[tokio::test]
async fn every_default_type_uses_its_rules_in_preview_preflight_and_persistence() {
    let temp = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    let dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults/example_data/eel-gate/ontology");
    let schema = SchemaIngestion::load_import_directory(&dir).unwrap();
    let manager = graph.get_schema_manager();
    manager.save_schema(&schema).unwrap();
    assert_eq!(schema.object_types.len(), 8);
    for (label, definition) in &schema.object_types {
        let mut node = ObjectMetadata::new(label.clone(), label.clone());
        for (key, field) in &definition.properties {
            if key == "name" {
                continue;
            }
            node.properties[key] = example(&field.property_type);
        }
        assert!(graph.validate_object(&node).await.unwrap().valid, "{label}");
        assert!(
            manager
                .preflight_properties(label, None, node.properties.as_object_mut().unwrap())
                .is_empty()
        );
        graph.add_object(node.clone()).unwrap();
        for key in definition.properties.keys().filter(|key| *key != "name") {
            let mut invalid = node.clone();
            invalid.properties[key] = Value::Null;
            let preview = graph.validate_object(&invalid).await.unwrap();
            assert_eq!(preview.errors.len(), 1, "{label}.{key}");
            assert_eq!(&preview.errors[0].property, key);
            assert_eq!(
                manager
                    .preflight_properties(label, None, invalid.properties.as_object_mut().unwrap())
                    .len(),
                1
            );
            assert!(graph.update_object(invalid).is_err(), "{label}.{key}");
        }
        assert_eq!(
            graph.get_object(node.id).unwrap().unwrap().properties,
            node.properties
        );
    }
}

#[tokio::test]
async fn currency_import_keeps_string_quantity_and_accounts_for_dropped_tags() {
    let temp = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    graph
        .get_schema_manager()
        .save_schema(&quantity::schema())
        .unwrap();
    let file = temp.path().join("currency.jsonl");
    std::fs::write(&file, r#"{"entitytype":"node","id":"00000000-0000-0000-0000-000000000001","nodetype":"currency","properties":{"name":"Crowns","quantity":"42","tags":[]}}
{"entitytype":"node","id":"00000000-0000-0000-0000-000000000002","nodetype":"currency","properties":{"name":"Invalid","quantity":42}}"#).unwrap();
    let mut import = DataIngestion::new(&graph);
    import.import_json_data(&file).await.unwrap();
    let stats = import.get_stats();
    assert_eq!(stats.objects_created, 1);
    assert_eq!(stats.dropped_properties, 1);
    let diagnostics = std::fs::read_to_string(stats.diagnostics_path.as_ref().unwrap()).unwrap();
    assert!(diagnostics.contains("object:currency:property:tags"));
    assert!(diagnostics.contains("property 'quantity': expected string, got number"));
    let nodes = graph.get_nodes_paginated(0, 10).unwrap();
    assert_eq!(nodes[0].properties, json!({"quantity":"42"}));
    assert!(graph.validate_object(&nodes[0]).await.unwrap().valid);
}

#[tokio::test]
async fn positional_schema_array_cannot_replace_required_currency_quantity() {
    let temp = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("a.schema.json"),
        r#"{"name":"add_currency","properties":{"quantity":{"type":"string","required":true}}}"#,
    )
    .unwrap();
    let schema =
        SchemaIngestion::load_schemas_from_directory(dir.path(), "imported_schemas", "1.0.0")
            .unwrap();
    let manager = graph.get_schema_manager();
    manager.save_schema(&schema).unwrap();
    let prior = graph.ontology();

    std::fs::write(
        dir.path().join("z.schema.json"),
        r#"["add_currency","Currency",{},false]"#,
    )
    .unwrap();
    let data = dir.path().join("currency.jsonl");
    std::fs::write(
        &data,
        r#"{"entitytype":"node","id":"source-1","nodetype":"currency","properties":{"name":"Crowns","quantity":"42"}}"#,
    )
    .unwrap();
    let error = u_forge_core::import_schemas_and_data(&graph, dir.path(), &data)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("z.schema.json"), "{error:#}");
    assert!(Arc::ptr_eq(&prior, &graph.ontology()));
    assert_eq!(graph.get_stats().unwrap().node_count, 0);
    let missing = ObjectMetadata::new("currency".into(), "Crowns".into());
    assert!(manager.validate_object_cached_strict(&missing).is_err());
    let valid = missing.with_json_property("quantity".into(), json!("42"));
    manager.validate_object_cached_strict(&valid).unwrap();
}

#[test]
fn failed_compilation_does_not_replace_rules_in_memory_or_storage() {
    let temp = TempDir::new().unwrap();
    let mut schema = SchemaDefinition::new("world".into(), "1".into(), String::new());
    let node = ObjectMetadata::new("record".into(), "Record".into())
        .with_json_property("code".into(), json!("abc"));
    let rule = |pattern: &str| {
        ObjectTypeSchema::new("record".into(), String::new()).with_property(
            "code".into(),
            PropertySchema::string("code")
                .with_validation(ValidationRule::new().with_pattern(pattern.into())),
        )
    };
    schema.add_object_type("record".into(), rule("^abc$"));
    {
        let graph = KnowledgeGraph::new(temp.path()).unwrap();
        let manager = graph.get_schema_manager();
        manager.save_schema(&schema).unwrap();
        let prior = graph.ontology();
        schema.object_types.insert("record".into(), rule("["));
        assert!(manager.save_schema(&schema).is_err());
        assert!(Arc::ptr_eq(&prior, &graph.ontology()));
        manager.validate_object_cached_strict(&node).unwrap();
    }
    {
        let graph = KnowledgeGraph::new(temp.path()).unwrap();
        let manager = graph.get_schema_manager();
        manager.validate_object_cached_strict(&node).unwrap();
        schema.object_types.insert("record".into(), rule("^xyz$"));
        assert!(
            !manager
                .validate_object_with_schema(&node, &schema)
                .unwrap()
                .valid
        );
        manager.validate_object_cached_strict(&node).unwrap();
        manager.save_schema(&schema).unwrap();
        assert!(manager.validate_object_cached_strict(&node).is_err());
    }
    let graph = KnowledgeGraph::new(temp.path()).unwrap();
    let manager = graph.get_schema_manager();
    assert!(manager.validate_object_cached_strict(&node).is_err());
    graph.clear_schemas().unwrap();
    manager.validate_object_cached_strict(&node).unwrap();
    schema.object_types.insert("record".into(), rule("^abc$"));
    manager.save_schema(&schema).unwrap();
    manager.validate_object_cached_strict(&node).unwrap();
}
