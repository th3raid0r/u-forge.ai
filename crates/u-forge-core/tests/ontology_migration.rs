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
