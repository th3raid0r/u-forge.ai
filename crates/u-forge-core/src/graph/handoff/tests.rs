use super::*;
use crate::{EdgeAnchor, EdgeType};
use serde_json::json;

fn package() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/drafts/sine-nomine/proposal/package"
    ))
}

fn release() -> Result<Release> {
    Ok(load_chain(package(), "sine-nomine", 1)?.remove(0))
}

fn config(path: &Path) -> StorageConfig {
    StorageConfig {
        db_path: path.into(),
        ..Default::default()
    }
}

fn history() -> Snapshot {
    let mut actor = ObjectMetadata::new("actor".into(), "Siv".into());
    actor.properties = json!({"objectives":[
        {"id":"a", "aim":"Bread", "progress":0, "retired":true},
        {"id":"b", "aim":"Bread", "retired":false}
    ]});
    let event =
        ObjectMetadata::new("event".into(), "Ruling".into()).with_schema("imported_schemas".into());
    let edges = ["a", "b"].map(|key| {
        Edge::new(event.id, actor.id, EdgeType::new("completes"))
            .with_to_anchor(EdgeAnchor::new("objectives", key))
            .with_weight(0.1)
            .with_metadata("outcome".into(), "two seals".into())
    });
    let mut nodes = vec![actor, event];
    nodes.sort_by_key(|n| n.id.0);
    Snapshot {
        nodes,
        edges: edges.into(),
    }
}

#[test]
#[cfg(target_os = "linux")]
fn handoff_restores_retired_history_bindings_times_and_full_keys() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("original");
    let graph = KnowledgeGraph::new(&source)?;
    let release = release()?;
    let cancel = CancellationToken::new();
    let preview = graph.preview_migration(package(), release.identity(), None)?;
    graph.apply_migration(&preview, &cancel)?;
    let facts = history();
    facts.restore(&graph)?;
    let bundle = dir.path().join("world");
    let exported = graph.export_world(&release, &bundle, &cancel)?;
    assert!(graph.export_world(&release, &bundle, &cancel).is_err());
    let target = config(&dir.path().join("copy"));
    assert!(import_world(&bundle, "wrong", &target, &cancel).is_err());
    assert!(!target.db_path.exists());
    let (_, world) = import_world(&bundle, &exported.sha256, &target, &cancel)?;
    assert_ne!(world, graph.world_id()?);
    assert!(import_world(&bundle, &exported.sha256, &target, &cancel).is_err());
    let copy = KnowledgeGraph::with_storage_config(&target)?;
    assert_eq!(world, copy.world_id()?);
    let readback = Snapshot::capture(&copy, &release)?;
    assert_eq!(facts.nodes, readback.nodes);
    assert_eq!(facts.edges, readback.edges);
    let second = copy.export_world(&release, &dir.path().join("second"), &cancel)?;
    assert_eq!(exported.sha256, second.sha256);
    Ok(())
}

#[test]
fn handoff_rejects_rehashed_invalid_facts_before_publication() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let target = config(&dir.path().join("copy"));
    let source = dir.path().join("source");
    let release = release()?;
    let reject = |edit: fn(&mut Snapshot), reason: &str| -> Result<()> {
        let mut facts = history();
        edit(&mut facts);
        fs::create_dir(&source)?;
        let summary = wire::write(&source, &release, &facts)?;
        let error =
            import_world(&source, &summary.sha256, &target, &CancellationToken::new()).unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");
        assert!(!target.db_path.exists());
        fs::remove_dir_all(&source)?;
        Ok(())
    };
    reject(|s| s.nodes.push(s.nodes[1].clone()), "Duplicate")?;
    reject(|s| s.edges.push(s.edges[1].clone()), "Duplicate")?;
    reject(
        |s| s.edges[0].to = crate::ObjectId::new_v4(),
        "Missing target",
    )?;
    reject(
        |s| s.edges[0].to_anchor.as_mut().unwrap().key = "absent".into(),
        "anchor",
    )?;
    reject(
        |s| s.nodes[0].schema_name = Some("other".into()),
        "Invalid node",
    )?;
    reject(
        |s| s.nodes[0].properties["extra"] = json!(true),
        "Invalid node",
    )?;
    reject(
        |s| {
            let actor = s
                .nodes
                .iter_mut()
                .find(|n| n.object_type == "actor")
                .unwrap();
            actor.properties["objectives"][1]["id"] = json!("a");
        },
        "Invalid node",
    )?;
    reject(
        |s| {
            s.edges[0].metadata.insert("extra".into(), "invalid".into());
        },
        "validation",
    )?;
    Ok(())
}

#[test]
fn handoff_no_clobber_even_if_destination_appears_during_build() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("taken");
    let cancel = CancellationToken::new();
    let result = publish(&path, &cancel, |stage| {
        fs::write(stage.join("complete"), "data")?;
        fs::create_dir(&path)?;
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(path.read_dir()?.count(), 0);
    let other = dir.path().join("cancelled");
    assert!(publish(&other, &cancel, |_| Ok(cancel.cancel())).is_err());
    assert!(!other.exists());
    Ok(())
}
