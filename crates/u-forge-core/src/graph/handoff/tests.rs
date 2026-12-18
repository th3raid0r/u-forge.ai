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
    let mut facts = history();
    facts.edges[0].weight = 0.0;
    facts.restore(&graph, &cancel)?;
    let bundle = dir.path().join("world");
    let exported = graph.export_world(&release, &bundle, &cancel)?;
    assert!(graph.export_world(&release, &bundle, &cancel).is_err());
    let target = config(&dir.path().join("copy"));
    assert!(import_world(&bundle, "wrong", &target, &cancel).is_err());
    assert!(!target.db_path.exists());
    let world = import_world(&bundle, &exported.sha256, &target, &cancel)?.world_id;
    use std::os::unix::fs::PermissionsExt;
    for path in [&bundle, &target.db_path] {
        assert_eq!(path.metadata()?.permissions().mode() & 0o077, 0);
    }
    assert_ne!(world, graph.world_id()?);
    assert!(import_world(&bundle, &exported.sha256, &target, &cancel).is_err());
    let copy = KnowledgeGraph::with_storage_config(&target)?;
    assert_eq!(world, copy.world_id()?);
    let readback = Snapshot::capture(&copy, &release, &cancel)?;
    assert_eq!(facts.nodes, readback.nodes);
    assert_eq!(facts.edges, readback.edges);
    assert_eq!(readback.edges[0].weight.to_bits(), 0.0_f32.to_bits());
    let second = copy.export_world(&release, &dir.path().join("second"), &cancel)?;
    assert_eq!(exported.sha256, second.sha256);
    Ok(())
}

#[test]
fn handoff_one_revision_even_when_an_edit_commits_between_table_reads() -> Result<()> {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    let dir = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let release = release()?;
    let cancel = CancellationToken::new();
    let preview = graph.preview_migration(package(), release.identity(), None)?;
    graph.apply_migration(&preview, &cancel)?;
    let facts = history();
    facts.restore(&graph, &cancel)?;
    let mut writer = Some(rusqlite::Connection::open(dir.path().join("knowledge.db"))?);
    graph
        .storage
        .conn
        .lock()
        .authorizer(Some(move |ctx: AuthContext<'_>| {
            if matches!(
                ctx.action,
                AuthAction::Read {
                    table_name: "edges",
                    ..
                }
            ) && let Some(peer) = writer.take()
            {
                peer.execute_batch(
                    "BEGIN IMMEDIATE; UPDATE nodes SET name='Renamed';
                UPDATE edges SET weight=0.5; COMMIT;",
                )
                .unwrap();
            }
            Authorization::Allow
        }))?;
    let snapshot = Snapshot::capture(&graph, &release, &cancel)?;
    assert_eq!(snapshot.nodes, facts.nodes);
    assert_eq!(snapshot.edges, facts.edges);
    assert_eq!(graph.get_all_objects()?[0].name, "Renamed");
    assert_eq!(graph.get_all_edges()?[0].weight, 0.5);
    Ok(())
}

#[test]
fn handoff_cancel_mid_restore_interrupts_anchored_edges() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let release = release()?;
    let cancel = CancellationToken::new();
    let preview = graph.preview_migration(package(), release.identity(), None)?;
    graph.apply_migration(&preview, &cancel)?;
    let interrupt = cancel.clone();
    graph
        .storage
        .conn
        .lock()
        .update_hook(Some(move |_, _: &str, table: &str, _| {
            if table == "edges" {
                interrupt.cancel();
            }
        }))?;
    assert!(history().restore(&graph, &cancel).is_err());
    assert!(cancel.is_cancelled());
    assert!(graph.get_all_edges()?.is_empty());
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
        let summary = wire::write(&source, &release, &facts, &CancellationToken::new())?;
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
        |s| {
            let shell = ObjectMetadata::new("asset".into(), "Witness".into());
            let peer = ObjectMetadata::new("actor".into(), "Orra".into());
            let other = s.edges[0].to;
            s.edges = [peer.id, other]
                .map(|id| Edge::new(shell.id, id, EdgeType::new("carried_by")))
                .into();
            s.edges.sort_by_key(|e| e.to.0);
            s.nodes.extend([peer, shell]);
            s.nodes.sort_by_key(|n| n.id.0);
        },
        "only one target",
    )?;
    reject(
        |s| {
            let peer = ObjectMetadata::new("actor".into(), "Siv".into());
            for edge in &mut s.edges {
                edge.to = peer.id;
            }
            s.nodes.push(peer);
            s.nodes.sort_by_key(|n| n.id.0);
        },
        "Missing anchor",
    )?;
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
    reject(|s| s.edges[0].weight = -0.0, "weight")?;
    Ok(())
}

#[test]
fn handoff_corruption_and_unsupported_features_never_reach_publication() -> Result<()> {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("bundle");
    fs::create_dir(&source)?;
    let release = release()?;
    let facts = history();
    let summary = wire::write(&source, &release, &facts, &CancellationToken::new())?;
    let target = config(&dir.path().join("copy"));
    let reject = |digest: &str| {
        assert!(import_world(&source, digest, &target, &CancellationToken::new()).is_err());
        assert!(!target.db_path.exists());
    };
    let manifest = source.join("manifest.json");
    let original = fs::read_to_string(&manifest)?;
    for changed in [
        original.replace("anchored-edges", "unknown"),
        original.replace("\"version\":1}", "\"version\":2}"),
        original.replace("\"node_count\":2", "\"node_count\":3"),
    ] {
        assert_ne!(changed, original);
        fs::write(&manifest, &changed)?;
        reject(&format!("{:x}", Sha256::digest(changed)));
    }
    fs::write(&manifest, &original)?;
    let edges = source.join("edges.jsonl");
    let data = fs::read_to_string(&edges)?;
    fs::write(&edges, data.replace("two seals", "one seal"))?;
    reject(&summary.sha256);
    // Supply matching lengths, file hashes and trusted manifest hashes. The
    // reader must reject the records themselves, not just damaged transport.
    for changed in [
        data.trim_end().to_owned(),
        data.replace("\"outcome\":", "\"outcome\":\"ignored\",\"outcome\":"),
        data.replace("\"weight\":", "\"extra\":0,\"weight\":"),
        " ".repeat(256 * 1024 + 1),
    ] {
        let mut sealed: serde_json::Value = serde_json::from_str(&original)?;
        sealed["files"]["edges.jsonl"] = json!({
            "bytes": changed.len(), "sha256":format!("{:x}", Sha256::digest(&changed))
        });
        sealed.sort_all_objects();
        let bytes = format!("{sealed}\n");
        fs::write(&manifest, &bytes)?;
        fs::write(&edges, changed)?;
        reject(&format!("{:x}", Sha256::digest(bytes)));
    }
    fs::write(&manifest, original)?;
    fs::write(&edges, data)?;
    let artifact = source.join("ontology").join(wire::PACKAGE_FILE);
    fs::remove_file(&artifact)?;
    reject(&summary.sha256);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(package().join(wire::PACKAGE_FILE), &artifact)?;
        reject(&summary.sha256);
    }
    Ok(())
}

#[test]
#[cfg(target_os = "linux")]
fn handoff_rejects_unopenable_final_sqlite_path() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let parent = dir.path().join("a".repeat(150)).join("b".repeat(150));
    fs::create_dir_all(&parent)?;
    let config = config(&parent.join("c".repeat(200)));
    let bundle = dir.path().join("source");
    fs::create_dir(&bundle)?;
    let summary = wire::write(&bundle, &release()?, &history(), &CancellationToken::new())?;
    assert!(import_world(&bundle, &summary.sha256, &config, &CancellationToken::new()).is_err());
    assert!(!config.db_path.exists());
    Ok(())
}

#[test]
fn handoff_no_clobber_even_if_destination_appears_during_build() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("taken");
    let cancel = CancellationToken::new();
    let result = publish(&path, &cancel, |stage| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(stage.metadata()?.permissions().mode() & 0o077, 0);
        }
        fs::write(stage.join("complete"), "data")?;
        fs::create_dir(&path)?;
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(path.read_dir()?.count(), 0);
    let other = dir.path().join("cancelled");
    assert!(
        publish(&other, &cancel, |_| {
            cancel.cancel();
            Ok(())
        })
        .is_err()
    );
    assert!(!other.exists());
    Ok(())
}
