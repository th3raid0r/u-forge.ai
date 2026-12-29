use anyhow::Result;
use serde_json::{Value, json};
use std::path::Path;
use tempfile::tempdir;
use u_forge_core::{
    ChunkType, KnowledgeGraph, ObjectMetadata,
    queue::CancellationToken,
    schema::package::{Candidate, Origin, Release, Rule},
};

fn root() -> Result<Release> {
    let mut draft = Candidate::initial("harbor");
    draft.definitions.insert(
        "ship".into(),
        json!({"name":"add_ship", "properties":{
            "flag":{"type":"string"}, "crew":{"type":"number"}, "docked":{"type":"boolean"},
            "port":{"type":"string", "relationship":{"edgeType":"visits", "targetType":"port"}}
        }}),
    );
    draft
        .definitions
        .insert("port".into(), json!({"name":"add_port", "properties":{}}));
    draft.validate(None)
}

fn backfill(base: &Release, value: Value) -> Result<Release> {
    let mut draft = base.successor()?;
    let ship = &mut draft.definitions.get_mut("ship").unwrap()["properties"];
    let Origin::Upgrade { rules, .. } = &mut draft.origin else {
        unreachable!()
    };
    for (key, value) in [
        ("crew", value),
        ("docked", json!(true)),
        ("flag", json!("blue")),
    ] {
        ship[key]["required"] = json!(true);
        rules.push(Rule::DefaultIfAbsent {
            object: "ship".into(),
            field: key.into(),
            value,
        });
    }
    draft.validate(Some(base))
}

fn rename(base: &Release) -> Result<Release> {
    let mut draft = base.successor()?;
    let ship = draft.definitions.get_mut("ship").unwrap()["properties"]
        .as_object_mut()
        .unwrap();
    let field = ship.remove("flag").unwrap();
    ship.insert("colors".into(), field);
    let Origin::Upgrade { rules, .. } = &mut draft.origin else {
        unreachable!()
    };
    rules.push(Rule::Rename {
        object: "ship".into(),
        from: "flag".into(),
        to: "colors".into(),
    });
    draft.validate(Some(base))
}

fn install(graph: &KnowledgeGraph, dir: &Path, release: &Release) -> Result<()> {
    release.publish(dir)?;
    let preview = graph.preview_migration(dir, release.identity(), None)?;
    graph.apply_migration(&preview, &CancellationToken::new())
}

fn ship(name: &str) -> ObjectMetadata {
    ObjectMetadata::new("ship".into(), name.into())
}

#[test]
fn rename_cannot_strand_a_visibility_override_on_an_absent_field() -> Result<()> {
    let dir = tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let base = root()?;
    install(&graph, dir.path(), &base)?;
    let mut vessel = ship("Wren");
    vessel
        .visibility_overrides
        .insert("flag".into(), u_forge_core::schema::Visibility::Private);
    let id = graph.add_object(vessel.clone())?;
    let moved = rename(&base)?;
    moved.publish(dir.path())?;
    let preview = graph.preview_migration(dir.path(), moved.identity(), None)?;
    assert!(
        preview.report().steps[0]
            .conflicts
            .iter()
            .any(|c| c.node == Some(id)
                && c.field.as_deref() == Some("flag")
                && c.reason.contains("visibility"))
    );
    assert!(
        graph
            .apply_migration(&preview, &CancellationToken::new())
            .is_err()
    );
    assert_eq!(graph.get_object(id)?, Some(vessel));
    Ok(())
}

#[test]
fn preview_explains_wider_rules_without_affected_facts() -> Result<()> {
    let dir = tempdir()?;
    let world = tempdir()?;
    let graph = KnowledgeGraph::new(world.path())?;
    let mut initial = root()?.source().clone();
    initial.definitions.get_mut("ship").unwrap()["properties"]["flag"]["enum"] = json!(["blue"]);
    let base = initial.validate(None)?;
    install(&graph, dir.path(), &base)?;

    let mut draft = base.successor()?;
    let fields = &mut draft.definitions.get_mut("ship").unwrap()["properties"];
    fields["flag"]["enum"] = json!(["blue", "red"]);
    fields["escort"] = json!({
        "type":"string", "relationship":{"edgeType":"visits", "targetType":"ship"}
    });
    let next = draft.validate(Some(&base))?;
    next.publish(dir.path())?;
    let preview = graph.preview_migration(dir.path(), next.identity(), None)?;
    let report = preview.report();
    let step = &report.steps[0];
    assert!(step.nodes.is_empty() && step.edges.is_empty() && step.conflicts.is_empty());
    let data = serde_json::to_value(step)?;
    let flag = data["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["field"] == "flag")
        .unwrap();
    assert_eq!(
        flag["constraints"]["allowed_values"],
        json!({"before":["blue"],"after":["blue","red"]})
    );
    assert_eq!(
        data["endpoints"]["visits"]["targets"],
        json!({"before":["port"],"after":["port","ship"]})
    );
    let summary = report.summary();
    assert!(summary.contains(r#"ship.flag: change; allowed_values ["blue"] → ["blue","red"]"#));
    assert!(summary.contains(r#"visits: targets ["port"] → ["port","ship"]"#));
    let again = graph.preview_migration(dir.path(), next.identity(), None)?;
    assert_eq!(
        serde_json::to_string(report)?,
        serde_json::to_string(again.report())?
    );
    Ok(())
}

#[test]
fn new_required_object_is_typed_and_id_edges_are_never_inferred() -> Result<()> {
    let dir = tempdir()?;
    let world = tempdir()?;
    let graph = KnowledgeGraph::new(world.path())?;
    let mut initial = root()?.source().clone();
    initial.definitions.get_mut("ship").unwrap()["properties"]["port"]["relationship"]["idField"] =
        json!({"cardinality":"many","inverseLabel":"visited by"});
    let base = initial.validate(None)?;
    install(&graph, dir.path(), &base)?;
    let id = graph.add_object(ship("Day").with_property("port".into(), "Unrelated".into()))?;
    let port = graph.add_object(ObjectMetadata::new("port".into(), "Other".into()))?;
    graph.connect_objects_str(id, port, "visits")?;
    let edges = graph.get_all_edges()?;
    let mut draft = base.successor()?;
    draft.definitions.get_mut("ship").unwrap()["properties"]["cargo"] = json!({
        "type":"object","required":true,"properties":{"insured":{"type":"boolean","required":true}}
    });
    let Origin::Upgrade { rules, .. } = &mut draft.origin else {
        unreachable!()
    };
    rules.push(Rule::DefaultIfAbsent {
        object: "ship".into(),
        field: "cargo".into(),
        value: json!({"insured":false}),
    });
    let next = draft.validate(Some(&base))?;
    install(&graph, dir.path(), &next)?;
    let node = graph.get_object(id)?.unwrap();
    assert_eq!(
        node.properties,
        json!({"port":"Unrelated","cargo":{"insured":false}})
    );
    assert_eq!(graph.get_all_edges()?, edges);
    assert!(graph.add_object(ship("No cargo")).is_err());
    let mut narrower = next.successor()?;
    narrower.definitions.get_mut("ship").unwrap()["properties"]["port"]["relationship"]["idField"]
        ["cardinality"] = json!("one");
    let narrower = narrower.validate(Some(&next))?;
    narrower.publish(dir.path())?;
    let preview = graph.preview_migration(dir.path(), narrower.identity(), None)?;
    assert!(
        preview.report().steps[0]
            .conflicts
            .iter()
            .any(|c| c.reason.contains("cardinality"))
    );
    assert!(
        graph
            .apply_migration(&preview, &CancellationToken::new())
            .is_err()
    );
    assert_eq!(graph.get_all_edges()?, edges);
    Ok(())
}

#[test]
fn legacy_requires_exact_consent_and_other_bindings_stay_exact() -> Result<()> {
    let dir = tempdir()?;
    let loose = tempdir()?;
    let world = tempdir()?;
    let graph = KnowledgeGraph::new(world.path())?;
    for (name, value) in &root()?.source().definitions {
        std::fs::write(
            loose.path().join(format!("{name}.schema.json")),
            value.to_string(),
        )?;
    }
    let base = Candidate::legacy("harbor", loose.path())?;
    let next = backfill(&base, json!(3))?;
    base.publish(dir.path())?;
    next.publish(dir.path())?;
    let mut schema = u_forge_core::schema::SchemaIngestion::load_schemas_from_directory(
        loose.path(),
        "imported_schemas",
        "unknown",
    )?;
    let manager = graph.get_schema_manager();
    manager.save_schema(&schema)?;
    let mut archive = schema.clone();
    archive.name = "archive".into();
    manager.save_schema(&archive)?;
    let local = graph.add_object(ship("Old"))?;
    let foreign = graph.add_object(ship("Old").with_schema("archive".into()))?;
    let untouched = graph.get_object(foreign)?;
    assert!(
        graph
            .preview_migration(dir.path(), next.identity(), None)
            .is_err()
    );
    assert!(
        graph
            .preview_migration(dir.path(), next.identity(), Some(next.identity()))
            .is_err()
    );
    schema
        .object_types
        .get_mut("ship")
        .unwrap()
        .description
        .push('!');
    manager.save_schema(&schema)?;
    assert!(
        graph
            .preview_migration(dir.path(), next.identity(), Some(base.identity()))
            .is_err()
    );
    schema
        .object_types
        .get_mut("ship")
        .unwrap()
        .description
        .pop();
    manager.save_schema(&schema)?;
    let preview = graph.preview_migration(dir.path(), next.identity(), Some(base.identity()))?;
    graph.apply_migration(&preview, &CancellationToken::new())?;
    assert_eq!(graph.get_object(local)?.unwrap().properties["crew"], 3);
    assert_eq!(graph.get_object(foreign)?, untouched);
    assert_eq!(
        graph
            .ontology()
            .object("ship", Some("archive"))
            .unwrap()
            .schema,
        &archive
    );
    let mut drift = graph
        .ontology()
        .object("ship", None)
        .unwrap()
        .schema
        .clone();
    drift
        .object_types
        .get_mut("ship")
        .unwrap()
        .required_properties
        .clear();
    manager.save_schema(&drift)?;
    assert!(graph.installed_package(dir.path()).is_err());
    assert!(
        graph
            .preview_migration(dir.path(), next.identity(), None)
            .is_err()
    );
    Ok(())
}

#[test]
fn a_later_repair_cannot_skip_a_blocked_step() -> Result<()> {
    let dir = tempdir()?;
    let world = tempdir()?;
    let graph = KnowledgeGraph::new(world.path())?;
    let base = root()?;
    install(&graph, dir.path(), &base)?;
    let id = graph.add_object(ship("Before"))?;
    let mut middle = base.successor()?;
    middle.definitions.get_mut("ship").unwrap()["properties"]["crew"]["required"] = json!(true);
    let middle = middle.validate(Some(&base))?;
    middle.publish(dir.path())?;
    let fixed = backfill(&middle, json!(1))?;
    fixed.publish(dir.path())?;
    let preview = graph.preview_migration(dir.path(), fixed.identity(), None)?;
    let steps = &preview.report().steps;
    assert_eq!(steps.len(), 1);
    assert_eq!(&steps[0].release, middle.identity());
    assert!(
        steps[0]
            .conflicts
            .iter()
            .any(|c| c.node == Some(id) && c.field.as_deref() == Some("crew"))
    );
    assert!(
        graph
            .apply_migration(&preview, &CancellationToken::new())
            .is_err()
    );
    assert_eq!(graph.get_object(id)?.unwrap().properties, json!({}));
    assert_eq!(
        graph.installed_package(dir.path())?.as_ref(),
        Some(base.identity())
    );
    Ok(())
}

#[test]
fn stale_world_release_or_definition_never_inherits_consent() -> Result<()> {
    let dir = tempdir()?;
    let world = tempdir()?;
    let graph = KnowledgeGraph::new(world.path())?;
    let base = root()?;
    install(&graph, dir.path(), &base)?;
    let next = backfill(&base, json!(3))?;
    next.publish(dir.path())?;
    let fork = tempdir()?;
    let mut sibling = base.source().clone();
    sibling.definitions.get_mut("ship").unwrap()["description"] = json!("different lineage");
    let sibling = sibling.validate(None)?;
    sibling.publish(fork.path())?;
    let successor = backfill(&sibling, json!(3))?;
    successor.publish(fork.path())?;
    assert!(
        graph
            .preview_migration(fork.path(), successor.identity(), None)
            .is_err()
    );
    let preview = || graph.preview_migration(dir.path(), next.identity(), None);
    let token = CancellationToken::new();
    let peer = KnowledgeGraph::new(world.path())?;
    let stale = preview()?;
    let id = peer.add_object(ship("Changed"))?;
    assert!(
        graph
            .apply_migration(&stale, &token)
            .unwrap_err()
            .to_string()
            .contains("Universe changed")
    );
    let stale = preview()?;
    assert!(peer.apply_migration(&stale, &token).is_err());
    let file = dir.path().join("harbor.v2.ontology.json");
    std::fs::write(&file, backfill(&base, json!(99))?.render()?)?;
    assert!(graph.apply_migration(&stale, &token).is_err());
    std::fs::write(file, next.render()?)?;
    let missing = dir.path().join("harbor.v1.ontology.json");
    std::fs::remove_file(&missing)?;
    assert!(preview().is_err());
    assert!(graph.apply_migration(&stale, &token).is_err());
    base.publish(dir.path())?;
    let mut other = base.definition().clone();
    other.name = "elsewhere".into();
    peer.get_schema_manager().save_schema(&other)?;
    assert!(graph.apply_migration(&stale, &token).is_err());
    assert_eq!(
        peer.installed_package(dir.path())?.as_ref(),
        Some(base.identity())
    );
    assert_eq!(peer.get_object(id)?.unwrap().properties, json!({}));
    Ok(())
}

#[test]
fn blocked_definitions_and_bad_values_are_not_silently_repaired() -> Result<()> {
    let dir = tempdir()?;
    let world = tempdir()?;
    let graph = KnowledgeGraph::new(world.path())?;
    let base = root()?;
    install(&graph, dir.path(), &base)?;
    let id = graph.add_object(ship("Bad"))?;
    let port = graph.add_object(ObjectMetadata::new("port".into(), "Port".into()))?;
    graph.connect_objects_str(id, port, "visits")?;
    let token = CancellationToken::new();
    let mut draft = base.successor()?;
    let fields = draft.definitions.get_mut("ship").unwrap()["properties"]
        .as_object_mut()
        .unwrap();
    fields.remove("flag");
    fields.insert("crew".into(), json!({"type":"string"}));
    fields.get_mut("port").unwrap()["relationship"]["targetType"] = json!("ship");
    let broken = draft.validate(Some(&base))?;
    broken.publish(dir.path())?;
    let preview = graph.preview_migration(dir.path(), broken.identity(), None)?;
    let step = &preview.report().steps[0];
    assert_eq!(step.edges.len(), 1);
    assert!(
        step.conflicts
            .iter()
            .any(|c| c.edge.as_ref() == step.edges.first())
    );
    for key in ["crew", "flag"] {
        assert!(
            step.conflicts
                .iter()
                .any(|c| c.field.as_deref() == Some(key))
        );
    }
    assert!(step.conflicts.iter().any(|c| c.reason.contains("Narrowed")));
    assert!(graph.apply_migration(&preview, &token).is_err());
    let valid = tempdir()?;
    base.publish(valid.path())?;
    let next = backfill(&base, json!(4))?;
    next.publish(valid.path())?;
    let db = rusqlite::Connection::open(world.path().join("knowledge.db"))?;
    for value in [json!(null), json!("3")] {
        db.execute(
            "UPDATE nodes SET properties=?1 WHERE id=?2",
            [json!({"crew":value}).to_string(), id.to_string()],
        )?;
        let preview = graph.preview_migration(valid.path(), next.identity(), None)?;
        let step = &preview.report().steps[0];
        assert_eq!(step.nodes[0].after["crew"], value);
        assert!(
            step.conflicts
                .iter()
                .any(|c| c.node == Some(id) && c.field.as_deref() == Some("crew"))
        );
        assert!(graph.apply_migration(&preview, &token).is_err());
        assert_eq!(
            graph.get_object(id)?.unwrap().properties,
            json!({"crew":value})
        );
    }
    let rename_dir = tempdir()?;
    base.publish(rename_dir.path())?;
    let moved = rename(&base)?;
    moved.publish(rename_dir.path())?;
    db.execute(
        "UPDATE nodes SET properties=?1 WHERE id=?2",
        [
            json!({"flag":"red","colors":"green"}).to_string(),
            id.to_string(),
        ],
    )?;
    let preview = graph.preview_migration(rename_dir.path(), moved.identity(), None)?;
    assert!(
        preview.report().steps[0]
            .conflicts
            .iter()
            .any(|c| c.node == Some(id) && c.field.as_deref() == Some("colors"))
    );
    assert!(graph.apply_migration(&preview, &token).is_err());
    assert_eq!(
        graph.installed_package(dir.path())?.as_ref(),
        Some(base.identity())
    );
    Ok(())
}

#[test]
fn schema_failure_after_repairs_rolls_back_then_icon_successor_never_updates_nodes() -> Result<()> {
    let dir = tempdir()?;
    let world = tempdir()?;
    let graph = KnowledgeGraph::new(world.path())?;
    let base = root()?;
    install(&graph, dir.path(), &base)?;
    let id = graph.add_object(ship("Echo"))?;
    let old = graph.get_object(id)?;
    let next = backfill(&base, json!(4))?;
    next.publish(dir.path())?;
    let db = rusqlite::Connection::open(world.path().join("knowledge.db"))?;
    db.execute_batch(
        "CREATE TRIGGER stop BEFORE UPDATE ON schemas WHEN EXISTS
        (SELECT 1 FROM nodes WHERE json_extract(properties,'$.crew')=4)
        BEGIN SELECT RAISE(ABORT, 'after repairs'); END;",
    )?;
    let mut events = graph.subscribe_changes();
    let preview = graph.preview_migration(dir.path(), next.identity(), None)?;
    assert!(
        graph
            .apply_migration(&preview, &CancellationToken::new())
            .unwrap_err()
            .to_string()
            .contains("after repairs")
    );
    assert!(events.try_recv().is_err());
    assert_eq!(
        graph.installed_package(dir.path())?.as_ref(),
        Some(base.identity())
    );
    drop(graph);
    db.execute_batch("DROP TRIGGER stop;")?;
    let graph = KnowledgeGraph::new(world.path())?;
    assert_eq!(graph.get_object(id)?, old);
    assert_eq!(
        graph.installed_package(dir.path())?.as_ref(),
        Some(base.identity())
    );
    install(&graph, dir.path(), &next)?;
    let repaired = graph.get_object(id)?;
    let mut icon = next.successor()?;
    icon.assets.icons.insert("ship".into(), "sail".into());
    icon.assets
        .polygons
        .insert("sail".into(), vec![[0, 255], [128, 0], [255, 255]]);
    let icon = icon.validate(Some(&next))?;
    icon.publish(dir.path())?;
    db.execute_batch("CREATE TRIGGER stop BEFORE UPDATE ON nodes BEGIN SELECT RAISE(ABORT,'unexpected update'); END;")?;
    let preview = graph.preview_migration(dir.path(), icon.identity(), None)?;
    assert!(preview.report().steps[0].nodes.is_empty());
    graph.apply_migration(&preview, &CancellationToken::new())?;
    db.execute_batch("DROP TRIGGER stop;")?;
    assert_eq!(graph.get_object(id)?, repaired);
    assert_eq!(
        graph.installed_package(dir.path())?.as_ref(),
        Some(icon.identity())
    );
    Ok(())
}

// Opt in because this exercises the separate checkpoint executable via Make.
#[test]
#[ignore = "requires Make and cached graph-checkpoint build dependencies"]
fn restore_pre_migration_checkpoint() -> Result<()> {
    let dir = tempdir()?;
    let world = tempdir()?;
    let save = dir.path().join("sealed");
    let copy = dir.path().join("disposable");
    let rollback = dir.path().join("rollback");
    let checkpoint = |action: &str, source: &Path, dest: &Path| -> Result<()> {
        let status = std::process::Command::new("make")
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .arg("graph-checkpoint")
            .env("ACTION", action)
            .env("SOURCE_DIR", source)
            .env("DEST_DIR", dest)
            .status()?;
        anyhow::ensure!(status.success(), "checkpoint {action} failed");
        Ok(())
    };
    let graph = KnowledgeGraph::new(world.path())?;
    let base = root()?;
    install(&graph, dir.path(), &base)?;
    let id = graph.add_object(ship("Drill"))?;
    let before = graph.get_object(id)?;
    drop(graph);
    checkpoint("backup", world.path(), &save)?;
    checkpoint("restore", &save, &copy)?;
    let graph = KnowledgeGraph::new(&copy)?;
    let next = backfill(&base, json!(4))?;
    install(&graph, dir.path(), &next)?;
    assert_eq!(graph.get_object(id)?.unwrap().properties["crew"], 4);
    drop(graph);
    checkpoint("restore-original", &save, &rollback)?;
    let graph = KnowledgeGraph::new(&rollback)?;
    assert_eq!(
        graph.installed_package(dir.path())?.as_ref(),
        Some(base.identity())
    );
    assert_eq!(graph.get_object(id)?, before);
    Ok(())
}

#[test]
fn ordered_repairs_match_preview_and_survive_reopen() -> Result<()> {
    let dir = tempdir()?;
    let world = tempdir()?;
    let graph = KnowledgeGraph::new(world.path())?;
    let base = root()?;
    install(&graph, dir.path(), &base)?;
    let first = graph.add_object(
        ship("Day")
            .with_schema("imported_schemas".into())
            .with_property("port".into(), "Pier".into()),
    )?;
    let mut night = ship("Night");
    night.properties = json!({"flag":"", "crew":0, "docked":false});
    let second = graph.add_object(night)?;
    let port = graph.add_object(ObjectMetadata::new("port".into(), "Pier".into()))?;
    graph.connect_objects_weighted_str(first, port, "visits", 0.5)?;
    graph.add_text_chunk(first, "secret cargo".into(), ChunkType::UserNote)?;
    let edges = graph.get_all_edges()?;
    let notes = graph.get_text_chunks(first)?;
    let original = graph.get_object(first)?.unwrap();
    assert!(backfill(&base, json!("4")).is_err());
    let next = backfill(&base, json!(4))?;
    let last = rename(&next)?;
    next.publish(dir.path())?;
    last.publish(dir.path())?;
    let preview = graph.preview_migration(dir.path(), last.identity(), None)?;
    let report = preview.report();
    assert_eq!(
        report,
        graph
            .preview_migration(dir.path(), last.identity(), None)?
            .report()
    );
    assert_eq!(report.steps.len(), 2);
    assert!(report.summary().contains("2 repairs"));
    assert!(report.summary().contains("if absent set 4"));
    assert!(report.summary().contains("rename from flag"));
    assert_eq!(report.steps[0].fields[0].default_if_absent, Some(json!(4)));
    for node in &report.steps[0].nodes {
        if node.id == first {
            assert_eq!(node.defaults.len(), 3);
        } else {
            assert_eq!(node.preserved.len(), 3);
        }
    }
    let token = CancellationToken::new();
    token.cancel();
    assert!(graph.apply_migration(&preview, &token).is_err());
    assert_eq!(graph.get_object(first)?.unwrap(), original);
    assert_eq!(
        graph.installed_package(dir.path())?.as_ref(),
        Some(base.identity())
    );
    graph.apply_migration(&preview, &CancellationToken::new())?;
    drop(graph);
    let graph = KnowledgeGraph::new(world.path())?;
    assert_eq!(
        graph.installed_package(dir.path())?.as_ref(),
        Some(last.identity())
    );
    for node in &report.steps[1].nodes {
        assert_eq!(node.after, graph.get_object(node.id)?.unwrap().properties);
    }
    assert_eq!(
        graph.get_object(first)?.unwrap().properties,
        json!({"crew":4,"colors":"blue","docked":true,"port":"Pier"})
    );
    assert_eq!(
        graph.get_object(second)?.unwrap().properties,
        json!({"crew":0,"colors":"","docked":false})
    );
    assert_eq!(graph.get_all_edges()?, edges);
    assert_eq!(
        serde_json::to_value(graph.get_text_chunks(first)?)?,
        serde_json::to_value(notes)?
    );
    assert!(graph.add_object(ship("Dawn")).is_err());
    assert!(
        graph
            .preview_migration(dir.path(), base.identity(), None)
            .is_err()
    );
    let mut events = graph.subscribe_changes();
    let retry = graph.preview_migration(dir.path(), last.identity(), None)?;
    assert!(retry.report().steps.is_empty());
    graph.apply_migration(&retry, &CancellationToken::new())?;
    assert!(events.try_recv().is_err());
    let fresh = tempdir()?;
    let fresh = KnowledgeGraph::new(fresh.path())?;
    install(&fresh, dir.path(), &last)?;
    assert!(fresh.add_object(ship("Dawn")).is_err());
    fresh.add_object(graph.get_object(first)?.unwrap())?;
    Ok(())
}
