// Integration tests for KnowledgeGraph facade and ObjectBuilder.
// This file is included from lib.rs via #[cfg(test)] #[path = "lib_tests.rs"] mod tests;

use tempfile::TempDir;

use crate::graph::MAX_CHUNK_TOKENS;
use crate::schema::ValidationRule;
use crate::types::{ChunkType, EdgeType};
use crate::{
    EMBEDDING_DIMENSIONS, EdgeTypeSchema, EmbeddingSpace, EmbeddingSpaceMismatch, EmbeddingTarget,
    GraphChange, KnowledgeGraph, ObjectBuilder, ObjectTypeSchema, PropertySchema, SchemaDefinition,
    StorageConfig,
};

fn create_test_graph() -> (KnowledgeGraph, TempDir) {
    let temp_dir = TempDir::new().unwrap();
    let graph = KnowledgeGraph::new(temp_dir.path()).unwrap();
    (graph, temp_dir)
}

async fn create_test_graph_async() -> (KnowledgeGraph, TempDir) {
    create_test_graph()
}

#[test]
fn reopen_enforces_all_persisted_schemas_before_the_first_write() {
    let (graph, tmp) = create_test_graph();
    let mut world = SchemaDefinition::new("world".into(), "1".into(), String::new());
    world.add_object_type(
        "oath".into(),
        ObjectTypeSchema::new("oath".into(), String::new()),
    );
    let manager = graph.get_schema_manager();
    manager
        .save_schema(&SchemaDefinition::create_default())
        .unwrap();
    manager.save_schema(&world).unwrap();
    drop(manager);
    drop(graph);

    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let oath = ObjectBuilder::custom("oath".into(), "Promise".into())
        .with_property("undeclared".into(), "value".into())
        .build();
    let error = graph.add_object(oath.clone()).unwrap_err().to_string();
    assert!(error.contains("undeclared"), "{error}");
    let first = ObjectBuilder::character("First".into())
        .add_to_graph(&graph)
        .unwrap();
    let second = ObjectBuilder::character("Second".into())
        .add_to_graph(&graph)
        .unwrap();
    drop(graph);

    let graph = KnowledgeGraph::with_storage_config(&StorageConfig {
        db_path: tmp.path().into(),
        ..StorageConfig::default()
    })
    .unwrap();
    let edge_error = graph
        .connect_objects_str(first, second, "invented_edge")
        .unwrap_err();
    assert!(
        edge_error.to_string().contains("Unknown edge type"),
        "{edge_error}"
    );
    assert_eq!(graph.add_object(oath).unwrap_err().to_string(), error);
    assert_eq!(graph.get_stats().unwrap().node_count, 2);
    assert!(graph.get_relationships(first).unwrap().is_empty());
}

#[test]
fn clearing_a_reopened_world_retires_its_cached_rules() {
    let (graph, tmp) = create_test_graph();
    graph
        .get_schema_manager()
        .save_schema(&SchemaDefinition::create_default())
        .unwrap();
    drop(graph);

    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let manager = graph.get_schema_manager();
    let mut changes = graph.subscribe_changes();
    graph.clear_all().unwrap();
    assert!(matches!(changes.try_recv(), Ok(GraphChange::AllCleared)));
    assert!(manager.list_schemas().unwrap().is_empty());
    ObjectBuilder::custom("oath".into(), "Promise".into())
        .add_to_graph(&graph)
        .unwrap();

    let mut world = SchemaDefinition::new("world".into(), "1".into(), String::new());
    world.add_object_type(
        "oath".into(),
        ObjectTypeSchema::new("oath".into(), String::new()),
    );
    manager.save_schema(&world).unwrap();
    let rejected = ObjectBuilder::character("Stale".into()).build();
    let error = graph.add_object(rejected.clone()).unwrap_err().to_string();
    drop(manager);
    drop(graph);
    let reopened = KnowledgeGraph::new(tmp.path()).unwrap();
    assert_eq!(
        reopened.add_object(rejected).unwrap_err().to_string(),
        error
    );
}

#[test]
fn failed_clear_preserves_data_rules_and_observers() {
    let (graph, tmp) = create_test_graph();
    graph
        .get_schema_manager()
        .save_schema(&SchemaDefinition::create_default())
        .unwrap();
    ObjectBuilder::character("First".into())
        .add_to_graph(&graph)
        .unwrap();
    rusqlite::Connection::open(tmp.path().join("knowledge.db"))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER interrupt_reset AFTER DELETE ON schemas
             BEGIN SELECT RAISE(ABORT, 'stop reset'); END;",
        )
        .unwrap();
    let mut changes = graph.subscribe_changes();
    assert!(graph.clear_all().is_err());
    assert_eq!(graph.get_stats().unwrap().node_count, 1);
    assert_eq!(graph.list_schemas().unwrap(), ["default"]);
    let invalid = ObjectBuilder::custom("oath".into(), "Promise".into()).build();
    assert!(graph.add_object(invalid).is_err());
    assert!(matches!(
        changes.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
}

#[test]
fn reopen_without_definitions_still_accepts_open_properties() {
    let (graph, tmp) = create_test_graph();
    drop(graph);
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    assert!(graph.list_schemas().unwrap().is_empty());
    ObjectBuilder::custom("oath".into(), "Promise".into())
        .with_property("undeclared".into(), "value".into())
        .add_to_graph(&graph)
        .unwrap();
}

#[test]
fn reopen_rejects_a_broken_definition_even_alongside_a_valid_one() {
    let (graph, tmp) = create_test_graph();
    graph
        .get_schema_manager()
        .save_schema(&SchemaDefinition::create_default())
        .unwrap();
    drop(graph);

    use rusqlite::types::Value;
    for definition in [
        Value::Text("{".into()),
        Value::Text("{}".into()),
        Value::Blob(vec![0xff]),
        // A mismatched name would shadow the valid default in a name-keyed cache.
        Value::Text(serde_json::to_string(&SchemaDefinition::create_default()).unwrap()),
    ] {
        let conn = rusqlite::Connection::open(tmp.path().join("knowledge.db")).unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO schemas (name, definition) VALUES ('world', ?1)",
            rusqlite::params![definition],
        )
        .unwrap();
        drop(conn);
        let error = KnowledgeGraph::new(tmp.path())
            .err()
            .expect("must reject a broken schema");
        let message = error.to_string();
        assert!(
            message.contains("world") && message.contains("repair or restore"),
            "{message}"
        );
    }
}

#[test]
fn test_weighted_relationships() {
    let (graph, _tmp) = create_test_graph();

    let sauron_id = ObjectBuilder::character("Sauron".to_string())
        .add_to_graph(&graph)
        .unwrap();
    let frodo_id = ObjectBuilder::character("Frodo".to_string())
        .add_to_graph(&graph)
        .unwrap();

    graph
        .connect_objects_weighted_str(sauron_id, frodo_id, "enemy_of", 0.9)
        .unwrap();

    let rels = graph.get_relationships(sauron_id).unwrap();
    assert_eq!(rels.len(), 1);
    assert!((rels[0].weight - 0.9).abs() < 1e-6);
    assert_eq!(rels[0].edge_type, EdgeType::new("enemy_of"));
}

// ── split_text (via add_text_chunk) ──────────────────────────────────────

#[test]
fn test_add_text_chunk_long_content_stored_as_multiple_chunks() {
    let (graph, _tmp) = create_test_graph();
    let obj_id = ObjectBuilder::character("Verbose".to_string())
        .add_to_graph(&graph)
        .unwrap();

    // Generate content that is 3× the token limit so it must split into ≥3 chunks.
    // "word" is 1 token; with spaces each repetition stays ~1 token.
    let word_repeats = MAX_CHUNK_TOKENS * 3 + 1;
    let long_content = "word ".repeat(word_repeats);
    let chunk_ids = graph
        .add_text_chunk(obj_id, long_content.clone(), ChunkType::Description)
        .unwrap();

    assert!(
        chunk_ids.len() >= 3,
        "expected ≥3 chunks for {}-token content, got {}",
        word_repeats,
        chunk_ids.len()
    );

    // All chunks must be retrievable and within the token budget.
    let stored = graph.get_text_chunks(obj_id).unwrap();
    assert_eq!(stored.len(), chunk_ids.len());
    for chunk in &stored {
        assert!(
            chunk.token_count <= MAX_CHUNK_TOKENS,
            "chunk exceeds MAX_CHUNK_TOKENS: {} tokens",
            chunk.token_count
        );
    }

    // The concatenated content must cover all original words.
    let original_words: Vec<_> = long_content.split_whitespace().collect();
    let stored_words: Vec<_> = stored
        .iter()
        .flat_map(|c| c.content.split_whitespace())
        .collect();
    assert_eq!(
        original_words, stored_words,
        "stored chunks must cover all original words in order"
    );
}

// ── Schema integration ────────────────────────────────────────────────────

#[tokio::test]
async fn registered_object_type_is_immediately_visible_and_enforced() {
    let (graph, _tmp) = create_test_graph_async().await;

    let spell_schema = ObjectTypeSchema::new("spell".to_string(), "A magical spell".to_string())
        .with_property(
            "level".to_string(),
            PropertySchema::number("Spell level")
                .with_validation(ValidationRule::new().with_value_range(Some(1.0), Some(5.0))),
        )
        .with_property(
            "school".to_string(),
            PropertySchema::string("School of magic"),
        )
        .with_required_property("level".to_string());

    graph
        .register_object_type("spell", spell_schema)
        .await
        .unwrap();

    assert!(graph.get_schema_manager().is_valid_object_type("spell"));

    let spell = ObjectBuilder::custom("spell".to_string(), "Fireball".to_string())
        .with_json_property(
            "level".to_string(),
            serde_json::Value::Number(serde_json::Number::from(3)),
        )
        .with_json_property(
            "school".to_string(),
            serde_json::Value::String("Evocation".to_string()),
        )
        .build();

    let spell_id = graph.add_object(spell).unwrap();
    let retrieved = graph.get_object(spell_id).unwrap().unwrap();
    assert_eq!(retrieved.name, "Fireball");
    assert_eq!(retrieved.object_type, "spell");

    let unknown = ObjectBuilder::custom("incantation".to_string(), "Unknown".to_string()).build();
    let error = graph.add_object(unknown).unwrap_err().to_string();
    assert!(
        error.contains("Unknown object type 'incantation'"),
        "{error}"
    );

    let undeclared = ObjectBuilder::custom("spell".to_string(), "Wild Magic".to_string())
        .with_json_property("level".to_string(), serde_json::json!(1))
        .with_property("damage".to_string(), "8d6".to_string())
        .build();
    let error = graph.add_object(undeclared).unwrap_err().to_string();
    assert!(
        error.contains("Property 'damage' is not defined"),
        "{error}"
    );

    let missing = ObjectBuilder::custom("spell".to_string(), "Cantrip".to_string()).build();
    let error = graph.add_object(missing).unwrap_err().to_string();
    assert!(
        error.contains("Missing required property: level"),
        "{error}"
    );

    let coercible = ObjectBuilder::custom("spell".to_string(), "String Level".to_string())
        .with_property("level".to_string(), "3".to_string())
        .build();
    let error = graph.add_object(coercible).unwrap_err().to_string();
    assert!(error.contains("Expected: number, Got: string"), "{error}");

    let out_of_range = ObjectBuilder::custom("spell".to_string(), "Impossible".to_string())
        .with_json_property("level".to_string(), serde_json::json!(9))
        .build();
    let error = graph.add_object(out_of_range).unwrap_err().to_string();
    assert!(error.contains("maximum value is 5"), "{error}");

    let stats = graph.get_schema_stats("default").await.unwrap();
    assert!(stats.object_type_count >= 7); // 6 built-in + "spell"
}

#[tokio::test]
async fn registered_edge_type_is_immediately_visible_and_enforced() {
    let (graph, _tmp) = create_test_graph_async().await;

    graph
        .register_edge_type(
            "protects",
            EdgeTypeSchema::new("protects".to_string(), "Guards a place".to_string())
                .with_source_types(vec!["character".to_string()])
                .with_target_types(vec!["location".to_string()]),
        )
        .await
        .unwrap();

    assert!(graph.get_schema_manager().is_valid_edge_type("protects"));

    let guardian = graph
        .add_object(ObjectBuilder::character("Guardian".to_string()).build())
        .unwrap();
    let location = graph
        .add_object(
            ObjectBuilder::location("Sanctum".to_string())
                .with_property("type".to_string(), "temple".to_string())
                .build(),
        )
        .unwrap();
    let intruder = graph
        .add_object(ObjectBuilder::character("Intruder".to_string()).build())
        .unwrap();

    let error = graph
        .connect_objects_str(guardian, location, "invented_edge")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("Unknown edge type 'invented_edge'"),
        "{error}"
    );

    let error = graph
        .connect_objects_str(guardian, intruder, "protects")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("does not allow target type 'character'"),
        "{error}"
    );

    graph
        .connect_objects_str(guardian, location, "protects")
        .unwrap();
    let relationships = graph.get_relationships(guardian).unwrap();
    assert_eq!(relationships.len(), 1);
    assert_eq!(relationships[0].edge_type.as_str(), "protects");
}

#[tokio::test]
async fn test_validation_failure() {
    let (graph, _tmp) = create_test_graph_async().await;

    use crate::types::ObjectMetadata;
    let bad = ObjectMetadata::new("unknown_type_xyz".to_string(), "Test".to_string());
    let result = graph.validate_object(&bad).await.unwrap();
    assert!(!result.valid);
    assert!(!result.errors.is_empty());

    let insert_result = graph.add_object_validated(bad).await;
    assert!(insert_result.is_err());
}

#[tokio::test]
async fn mutation_boundary_rejects_unknown_properties_once_schema_is_loaded() {
    let (graph, _tmp) = create_test_graph_async().await;
    graph
        .get_schema_manager()
        .load_schema("default")
        .await
        .unwrap();

    let object = ObjectBuilder::character("Strict".to_string())
        .with_property("not_declared".to_string(), "value".to_string())
        .build();
    let error = graph.add_object(object).unwrap_err().to_string();
    assert!(error.contains("not defined in schema"), "{error}");
}

#[tokio::test]
async fn committed_mutations_emit_graph_changes() {
    let (graph, _tmp) = create_test_graph_async().await;
    let mut changes = graph.subscribe_changes();
    let object = ObjectBuilder::character("Observed".to_string()).build();
    let id = graph.add_object(object).unwrap();

    assert_eq!(
        changes.recv().await.unwrap(),
        GraphChange::ObjectUpserted { id, created: true }
    );
}

#[tokio::test]
async fn mutation_boundary_rejects_unknown_edges_once_schema_is_loaded() {
    let (graph, _tmp) = create_test_graph_async().await;
    graph
        .get_schema_manager()
        .load_schema("default")
        .await
        .unwrap();
    let first = graph
        .add_object(ObjectBuilder::character("First".to_string()).build())
        .unwrap();
    let second = graph
        .add_object(ObjectBuilder::character("Second".to_string()).build())
        .unwrap();

    let error = graph
        .connect_objects_str(first, second, "invented_edge")
        .unwrap_err()
        .to_string();
    assert!(error.contains("Unknown edge type"), "{error}");
}
#[test]
fn embedding_lane_rejects_a_different_checkpoint_of_the_same_model() {
    let (graph, _tmp) = create_test_graph();
    let space = EmbeddingSpace::fixture("model-a", EMBEDDING_DIMENSIONS);
    let mut changed = space.clone();
    changed.checkpoint_revision = "new checkpoint".into();
    graph
        .reset_embedding_space(EmbeddingTarget::Standard, &space)
        .unwrap();
    graph
        .check_embedding_space(EmbeddingTarget::Standard, &space)
        .unwrap();
    let error = graph
        .check_embedding_space(EmbeddingTarget::Standard, &changed)
        .unwrap_err();
    assert!(error.is::<EmbeddingSpaceMismatch>());
}
