use super::*;
use crate::{EdgeTypeSchema, EditError, ObjectTypeSchema};
use tempfile::tempdir;

fn rules() -> SchemaDefinition {
    let mut schema = SchemaDefinition::new("imported_schemas".into(), "1".into(), String::new());
    for name in ["Oath", "Bell", "Tower"] {
        schema.add_object_type(
            name.into(),
            ObjectTypeSchema::new(name.into(), String::new()),
        );
    }
    schema.add_edge_type(
        "binds".into(),
        EdgeTypeSchema::new("binds".into(), String::new())
            .with_source_types(vec!["Oath".into()])
            .with_target_types(vec!["Bell".into(), "Tower".into()]),
    );
    schema
}

fn lore(graph: &KnowledgeGraph) -> Result<ObjectId> {
    let oath = graph.add_object(ObjectMetadata::new("Oath".into(), "The vow".into()))?;
    let bell = graph.add_object(ObjectMetadata::new("Bell".into(), "Dawn".into()))?;
    graph.connect_objects_weighted_str(oath, bell, "binds", 0.42)?;
    Ok(bell)
}

#[test]
fn removed_used_type_and_narrowed_oath_bell_are_not_repairs() -> Result<()> {
    let dir = tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    graph.get_schema_manager().save_schema(&rules())?;
    let bell = lore(&graph)?;
    let original = graph.ontology();
    let edges = graph.get_all_edges()?;
    let mut events = graph.subscribe_changes();
    let mut removed = rules();
    removed.object_types.remove("Bell");
    let mut narrowed = rules();
    narrowed
        .edge_types
        .get_mut("binds")
        .unwrap()
        .allowed_target_types = vec!["Tower".into()];
    for (candidate, reason) in [
        (removed, "Unknown object type"),
        (narrowed, "does not allow target type"),
    ] {
        let preview = graph.preview_imported_schemas(candidate)?;
        let report = preview.conflicts().join("\n");
        assert!(
            report.contains(reason)
                && report.contains("Dawn")
                && report.contains(&bell.to_string()),
            "{report}"
        );
        assert!(
            graph
                .activate_schemas(&preview, &CancellationToken::new())
                .is_err()
        );
        assert!(Arc::ptr_eq(&original, &graph.ontology()));
    }
    assert!(events.try_recv().is_err());
    graph.clear_schemas()?;
    assert_eq!(events.try_recv()?, GraphChange::SchemasCleared);
    let reopened = KnowledgeGraph::new(dir.path())?;
    assert!(reopened.ontology().is_empty());
    assert_eq!(reopened.get_all_edges()?, edges);
    assert_eq!(reopened.get_object(bell)?.unwrap().name, "Dawn");
    Ok(())
}

#[test]
fn failed_insert_after_placeholder_removal_rolls_back_on_reopen() -> Result<()> {
    let dir = tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let bell = lore(&graph)?;
    let mut old = rules();
    old.name = "default".into();
    graph.get_schema_manager().save_schema(&old)?;
    let mut archive = rules();
    archive.name = "archive".into();
    graph.get_schema_manager().save_schema(&archive)?;
    let previous = graph.ontology();
    let preview = graph.preview_imported_schemas(rules())?;
    let changes = preview.changes().join("\n");
    assert!(
        changes.contains("Object collision Bell")
            && changes.contains("Relationship collision binds")
    );
    assert!(preview.conflicts().is_empty());
    let mut events = graph.subscribe_changes();
    graph.storage.conn.lock().execute_batch(
        "CREATE TEMP TRIGGER fail_activation BEFORE INSERT ON schemas
        WHEN NOT EXISTS (SELECT 1 FROM schemas WHERE name='default')
        BEGIN SELECT RAISE(ABORT,'injected activation failure'); END;",
    )?;
    let Err(error) = graph.activate_schemas(&preview, &CancellationToken::new()) else {
        panic!("unexpected commit")
    };
    assert!(
        error.to_string().contains("injected activation failure"),
        "{error}"
    );
    assert!(events.try_recv().is_err());
    assert!(Arc::ptr_eq(&previous, &graph.ontology()));
    drop(graph);
    let graph = KnowledgeGraph::new(dir.path())?;
    assert!(graph.ontology().matches_definitions(&[old, archive]));
    assert_eq!(graph.get_object(bell)?.unwrap().name, "Dawn");
    assert_eq!(graph.get_all_edges()?[0].weight, 0.42);
    Ok(())
}

#[test]
fn activation_checks_preview_and_return_rechecks_current_lore() -> Result<()> {
    let dir = tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let old = rules();
    graph.get_schema_manager().save_schema(&old)?;
    let mut changed = old.clone();
    changed.object_types.remove("Tower");
    let stale = graph.preview_imported_schemas(changed.clone())?;
    let bell = lore(&KnowledgeGraph::new(dir.path())?)?;
    let token = CancellationToken::new();
    assert!(graph.activate_schemas(&stale, &token).is_err());
    let mut events = graph.subscribe_changes();
    let draft = graph.begin_patch(bell)?;
    let preview = graph.preview_imported_schemas(changed.clone())?;
    assert!(events.try_recv().is_err());
    let previous = graph.activate_schemas(&preview, &token)?;
    assert_eq!(events.try_recv()?, GraphChange::SchemasActivated);
    assert!(graph.ontology().matches_definitions(&[changed]));
    assert!(matches!(
        graph.commit_edit(&draft, &token),
        Err(EditError::OntologyChanged)
    ));
    let mut edit = graph.begin_patch(bell)?;
    edit.node.name = "Midnight".into();
    graph.commit_edit(&edit, &token)?;
    let back = graph.preview_previous_schemas(&previous)?;
    graph.activate_schemas(&back, &token)?;
    let graph = KnowledgeGraph::new(dir.path())?;
    assert!(graph.ontology().matches_definitions(&[old]));
    assert_eq!(graph.get_object(bell)?.unwrap().name, "Midnight");
    Ok(())
}
