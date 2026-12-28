use super::*;
use crate::{EdgeAnchor, EdgeType};
use serde_json::json;

fn package() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../defaults/example_data/asterion/ontology"
    ))
}

fn history_dir() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../defaults/ontology"
    ))
}

fn release() -> Result<Release> {
    Ok(crate::schema::package::load_chain(history_dir(), "u-forge-default", 1)?.remove(0))
}

fn current_release() -> Result<Release> {
    Release::read_snapshot(&fs::read(package().join("schema.json"))?)
}

#[test]
fn starter_upgrade_preserves_asterion_and_composes_rules() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(temp.path())?;
    let cancel = CancellationToken::new();
    let initial = release()?;
    let install = graph.preview_migration(history_dir(), initial.identity(), None)?;
    graph.apply_migration(&install, &cancel)?;
    let (_, facts, _) = wire::read_selected(&package().join(".."), None, &cancel)?;
    facts.restore(&graph, &cancel)?;

    let target = crate::schema::package::load_chain(history_dir(), "u-forge-default", 2)?
        .pop()
        .unwrap();
    let upgrade = graph.preview_migration(history_dir(), target.identity(), None)?;
    assert_eq!(upgrade.report().steps.len(), 1);
    graph.apply_migration(&upgrade, &cancel)?;
    assert!(Snapshot::capture(&graph, &target, &cancel)? == facts);
    let view = graph.ontology();
    assert_eq!(target.definition().edge_types.len(), 25);
    let within = view.edge("within").unwrap();
    for kind in ["asset", "rule", "homebrew"] {
        assert!(within.allows_endpoints(kind, kind));
    }
    assert!(!within.allows_endpoints("homebrew", "rule"));

    let add = |kind: &str, name: &str, properties| {
        let mut node = ObjectMetadata::new(kind.into(), name.into());
        node.properties = properties;
        graph.add_object(node)
    };
    let rule = add("rule", "True AI", json!({"kind":"system"}))?;
    let robot = add(
        "homebrew",
        "Positronic Robot",
        json!({"operation":"introduce","effect":"Use the following mechanics."}),
    )?;
    for name in ["Reasoning", "Autonomy"] {
        let mechanic = add("rule", name, json!({"kind":"mechanic"}))?;
        let change = add(
            "homebrew",
            name,
            json!({"operation":"override","effect":"Apply the robotics laws."}),
        )?;
        graph.connect_objects(mechanic, rule, EdgeType::new("within"))?;
        graph.connect_objects(change, mechanic, EdgeType::new("modifies_rule"))?;
        graph.connect_objects(change, robot, EdgeType::new("within"))?;
    }
    let actor = add("actor", "Pilot", json!({}))?;
    graph.connect_objects(actor, robot, EdgeType::new("can_use"))?;
    graph.connect_objects(actor, rule, EdgeType::new("can_use"))?;
    Ok(())
}

#[test]
fn editable_world_needs_no_hash_or_earlier_release() -> Result<()> {
    use crate::SchemaIngestion;
    let temp = tempfile::tempdir()?;
    let world = temp.path().join("edited");
    fs::create_dir_all(world.join("ontology"))?;
    for name in [
        "manifest.json",
        "nodes.jsonl",
        "edges.jsonl",
        "ontology/schema.json",
    ] {
        fs::copy(package().join("..").join(name), world.join(name))?;
    }
    let schema = world.join("ontology/schema.json");
    let mut rules: serde_json::Value = serde_json::from_slice(&fs::read(&schema)?)?;
    rules["definitions"]["actor"]["properties"]["alias"] = json!({"type":"string"});
    fs::write(&schema, serde_json::to_vec(&rules)?)?;
    let nodes = world.join("nodes.jsonl");
    let data = fs::read_to_string(&nodes)?.replace("Night shift courier", "Station pilot");
    fs::write(&nodes, data.trim_end())?;

    let cancel = CancellationToken::new();
    let desktop = KnowledgeGraph::new(temp.path().join("desktop"))?;
    let (_, snapshot, _) = wire::read_selected(&world, None, &cancel)?;
    let original = desktop.preview_imported_schemas(release()?.canvas_definition()?)?;
    desktop.activate_schemas(&original, &cancel)?;
    snapshot.restore(&desktop, &cancel)?;
    let preview =
        desktop.preview_imported_schemas(SchemaIngestion::load_import_directory(&schema)?)?;
    desktop.activate_schemas(&preview, &cancel)?;
    assert!(
        desktop
            .ontology()
            .object("actor", None)
            .unwrap()
            .definition
            .properties
            .contains_key("alias")
    );

    // The desktop exports what was saved, not whatever happens to be on disk now.
    let version = rules["version"].as_u64().unwrap();
    rules["version"] = json!(version + 1);
    fs::write(&schema, serde_json::to_vec(&rules)?)?;
    let saved = temp.path().join("saved");
    let exported = desktop.export_desktop_world(&saved, &cancel)?;
    assert_eq!(u64::from(exported.package.version), version);
    let (_, reopened, saved_rules) = wire::read_selected(&saved, None, &cancel)?;
    assert_eq!(
        saved_rules.source().definitions["actor"]["properties"]["alias"],
        json!({"type":"string"})
    );
    assert!(reopened == snapshot);
    assert!(
        reopened
            .nodes
            .iter()
            .any(|n| n.properties["role"] == "Station pilot")
    );

    // A later snapshot is also a valid starting point for managed migrations.
    let workspace = config(&temp.path().join("scratch"));
    let imported = import_world(&world, None, &workspace, &cancel)?;
    assert_eq!(u64::from(imported.summary.package.version), version + 1);
    let graph = KnowledgeGraph::with_storage_config(&workspace)?;
    let directory = workspace.db_path.join(PACKAGES);
    let base = graph.installed_release(&directory)?.unwrap();
    let successor = base.successor()?.validate(Some(&base))?;
    successor.publish(&directory)?;
    let upgrade = graph.preview_migration(&directory, successor.identity(), None)?;
    assert_eq!(upgrade.report().steps.len(), 1);
    graph.apply_migration(&upgrade, &cancel)?;
    let output = temp.path().join("next");
    graph.export_world(&successor, &output, &cancel)?;
    let (summary, facts, next_rules) = wire::read_selected(&output, None, &cancel)?;
    assert_eq!(
        next_rules.source().definitions,
        saved_rules.source().definitions
    );
    assert_eq!(u64::from(summary.package.version), version + 2);
    assert!(facts == snapshot);
    assert_eq!(output.join("ontology").read_dir()?.count(), 1);
    Ok(())
}

#[test]
fn hand_edited_facts_never_silently_drop_a_field() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let cancel = CancellationToken::new();
    let dir = temp.path();
    wire::write(dir, &current_release()?, &history(), &cancel)?;
    let nodes = dir.join("nodes.jsonl");
    let data = fs::read_to_string(&nodes)?;
    for edit in [
        data.replace(
            "\"objectives\":",
            "\"role\":\"Pilot\",\"role\":\"Courier\",\"objectives\":",
        ),
        data.replace("\"properties\":", "\"role\":\"Pilot\",\"properties\":"),
    ] {
        assert_ne!(edit, data);
        fs::write(&nodes, edit)?;
        assert!(wire::read_selected(dir, None, &cancel).is_err());
    }
    Ok(())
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
    let preview = graph.preview_migration(history_dir(), release.identity(), None)?;
    graph.apply_migration(&preview, &cancel)?;
    let mut facts = history();
    facts.edges[0].weight = 0.0;
    let actor = facts
        .nodes
        .iter_mut()
        .find(|n| n.object_type == "actor")
        .unwrap();
    actor
        .visibility_overrides
        .insert("objectives".into(), crate::schema::Visibility::Public);
    facts.restore(&graph, &cancel)?;
    let bundle = dir.path().join("world");
    let exported = graph.export_world(&release, &bundle, &cancel)?;
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(bundle.join("manifest.json"))?)?;
    assert_eq!(manifest["version"], 3);
    assert_eq!(manifest["files"].as_array().unwrap().len(), 3);
    assert!(graph.export_world(&release, &bundle, &cancel).is_err());
    let target = config(&dir.path().join("copy"));
    assert!(import_world(&bundle, Some("wrong"), &target, &cancel).is_err());
    assert!(!target.db_path.exists());
    let world = import_world(&bundle, None, &target, &cancel)?.world_id;
    use std::os::unix::fs::PermissionsExt;
    for path in [&bundle, &target.db_path] {
        assert_eq!(path.metadata()?.permissions().mode() & 0o077, 0);
    }
    assert_ne!(world, graph.world_id()?);
    assert!(import_world(&bundle, None, &target, &cancel).is_err());
    let copy = KnowledgeGraph::with_storage_config(&target)?;
    assert_eq!(world, copy.world_id()?);
    for node in &facts.nodes {
        let handle = copy.citation_handle(world, node.id)?.unwrap();
        assert_eq!(copy.resolve_citation_handle(world, &handle)?, Some(node.id));
        assert_eq!(
            copy.resolve_citation_handle(graph.world_id()?, &handle)?,
            None
        );
    }
    let release = copy
        .installed_release(&target.db_path.join(PACKAGES))?
        .unwrap();
    let readback = Snapshot::capture(&copy, &release, &cancel)?;
    assert_eq!(facts.nodes, readback.nodes);
    assert_eq!(facts.edges, readback.edges);
    assert_eq!(readback.edges[0].weight.to_bits(), 0.0_f32.to_bits());
    let second = copy.export_world(&release, &dir.path().join("second"), &cancel)?;
    assert_eq!(exported.package, second.package);
    Ok(())
}

#[tokio::test]
async fn desktop_starter_commits_only_the_exact_example_with_its_rules() -> Result<()> {
    use crate::{SchemaIngestion, ingest::pipeline::create_world};
    let temp = tempfile::tempdir()?;
    let starter =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../defaults/example_data/asterion");
    let manifest = starter.join("manifest.json");
    let rules = SchemaIngestion::load_import_directory(&starter.join("ontology"))?;
    let token = CancellationToken::new();
    let dir = temp.path().join("world");
    let graph = KnowledgeGraph::new(&dir)?;
    let preview = graph.preview_imported_schemas(rules.clone())?;
    let mut different = rules.clone();
    different.description.push_str(" modified");
    let wrong = graph.preview_imported_schemas(different)?;
    assert!(
        create_world(&graph, &wrong, Some(&manifest), &token)
            .await
            .is_err()
    );
    assert!(graph.ontology().schema("imported_schemas").is_none());

    // A failed insert must not leave a populated or even schema-only world.
    graph.storage.conn.lock().execute_batch(
        "CREATE TEMP TRIGGER skip_edges BEFORE INSERT ON edges BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    assert!(
        create_world(&graph, &preview, Some(&manifest), &token)
            .await
            .is_err()
    );
    assert_eq!(graph.get_stats()?.node_count, 0);
    assert!(graph.ontology().schema("imported_schemas").is_none());
    graph
        .storage
        .conn
        .lock()
        .execute_batch("DROP TRIGGER skip_edges")?;
    let (_, stats) = create_world(&graph, &preview, Some(&manifest), &token).await?;
    let stats = stats?.unwrap();
    assert_eq!(
        (stats.objects_created, stats.relationships_created),
        (15, 36)
    );
    assert!(stats.chunks_indexed > 0);
    assert!(
        create_world(&graph, &preview, Some(&manifest), &token)
            .await
            .is_err()
    );
    drop(graph);

    let graph = KnowledgeGraph::new(&dir)?;
    let (_, expected, _) = wire::read_selected(&starter, None, &token)?;
    let mut saved = Snapshot::read_on(&graph.storage.conn.lock().transaction()?, &token)?;
    saved.sort();
    assert_eq!(saved.nodes, expected.nodes);
    assert_eq!(saved.edges, expected.edges);
    assert!(
        graph
            .ontology()
            .schema("imported_schemas")
            .unwrap()
            .object_types["actor"]
            .canvas_icon()
            .is_some()
    );

    let empty = KnowledgeGraph::new(temp.path().join("empty"))?;
    let preview = empty.preview_imported_schemas(rules)?;
    let (_, stats) = create_world(&empty, &preview, None, &token).await?;
    assert!(stats?.is_none());
    assert_eq!(empty.get_stats()?.node_count, 0);
    assert_eq!(
        empty
            .ontology()
            .schema("imported_schemas")
            .unwrap()
            .object_types
            .len(),
        8
    );
    Ok(())
}

#[tokio::test]
#[cfg(target_os = "linux")]
async fn desktop_handoff_round_trips_disclosure_and_custody() -> Result<()> {
    use crate::{
        GraphMutation, SchemaIngestion,
        ingest::{export_json_data, pipeline},
    };

    let temp = tempfile::tempdir()?;
    let source = temp.path().join("source");
    let graph = KnowledgeGraph::new(&source)?;
    let rules = SchemaIngestion::load_import_directory(package())?;
    let cancel = CancellationToken::new();
    let preview = graph.preview_imported_schemas(rules.clone())?;
    pipeline::create_world(&graph, &preview, None, &cancel)
        .await?
        .1?;
    let mut witness = ObjectMetadata::new("actor".into(), "Witness".into());
    witness.properties = json!({"secrets":[
        {"id":"false-alarm", "title":"False alarm", "fact":"The loud box is broken."},
        {"id":"listening-device", "title":"Listening device", "fact":"The device is hidden inside the clock."}
    ]});
    let witness = graph.add_object(witness)?;
    let listener = graph.add_object(ObjectMetadata::new("actor".into(), "Witness".into()))?;
    let owner = graph.add_object(ObjectMetadata::new("faction".into(), "Union".into()))?;
    let carrier = graph.add_object(ObjectMetadata::new("actor".into(), "Courier".into()))?;
    let device = graph.add_object(ObjectMetadata::new(
        "asset".into(),
        "Listening device".into(),
    ))?;
    for edge in [
        Edge::new(witness, listener, EdgeType::new("shared_with"))
            .with_from_anchor(EdgeAnchor::new("secrets", "listening-device"))
            .with_metadata("message".into(), "Someone is listening.".into())
            .with_metadata("when".into(), "After the meeting".into()),
        Edge::new(device, owner, EdgeType::new("owned_by")),
        Edge::new(device, carrier, EdgeType::new("carried_by")),
    ] {
        graph.apply_mutation(GraphMutation::UpsertEdge(edge))?;
    }
    let jsonl = temp.path().join("incomplete.jsonl");
    assert!(
        export_json_data(&graph, &jsonl)
            .unwrap_err()
            .to_string()
            .contains("anchors")
    );
    assert!(!jsonl.exists());

    let release = current_release()?;
    let capture = |graph| {
        Snapshot::capture_matching(graph, &cancel, |schema| {
            check_desktop_rules(schema, release.canvas_definition()?)
        })
    };
    let original = capture(&graph)?;
    let bundle = temp.path().join("export");
    let exported = graph.export_desktop_world(&bundle, &cancel)?;
    assert_eq!((exported.node_count, exported.edge_count), (5, 3));
    // Export must leave earlier handoffs intact as well. Only their layout
    // matters to the destination check; it does not parse the old package.
    let legacy = temp.path().join("legacy");
    fs::create_dir_all(legacy.join("ontology"))?;
    for file in [
        "manifest.json",
        "nodes.jsonl",
        "edges.jsonl",
        "ontology/sine-nomine.v1.ontology.json",
    ] {
        fs::File::create(legacy.join(file))?;
    }
    for parent in [
        &bundle,
        &bundle.join("ontology"),
        &legacy,
        &legacy.join("ontology"),
    ] {
        let nested = parent.join("nested-export");
        let error = graph.export_desktop_world(&nested, &cancel).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("outside the existing world handoff")
        );
        assert!(!nested.exists());
    }
    let manifest = bundle.join("manifest.json");
    assert!(pipeline::import_world_handoff(&graph, &manifest, &cancel).is_err());

    let copy = temp.path().join("fresh");
    let fresh = KnowledgeGraph::new(&copy)?;
    let mut different = rules;
    different.description.push_str(" changed");
    let preview = fresh.preview_imported_schemas(different)?;
    assert!(
        pipeline::create_world(&fresh, &preview, Some(&manifest), &cancel)
            .await
            .is_err()
    );
    let (_, indexed) = pipeline::import_world_handoff(&fresh, &manifest, &cancel)?;
    assert!(indexed?.chunks_indexed > 0);
    assert_ne!(fresh.world_id()?, graph.world_id()?);
    drop(fresh);
    let reopened = KnowledgeGraph::new(&copy)?;
    let reexport = reopened.export_desktop_world(&temp.path().join("reexport"), &cancel)?;
    assert_eq!(exported.package, reexport.package);
    assert!(capture(&reopened)? == original);
    assert!(capture(&graph)? == original);
    Ok(())
}

#[test]
fn desktop_handoff_does_not_reuse_a_cleared_worlds_retry_ledger() -> Result<()> {
    use crate::{SchemaIngestion, ingest::pipeline};
    let temp = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(temp.path())?;
    let cancel = CancellationToken::new();
    let rules =
        graph.preview_imported_schemas(SchemaIngestion::load_import_directory(package())?)?;
    graph.activate_schemas(&rules, &cancel)?;
    let original = graph.world_id()?;
    let run = graph.begin_mutation_run(None, true)?;
    let request = run.request(0, "create", "Original campaign")?;
    let edit = graph.begin_create(ObjectMetadata::new(
        "actor".into(),
        "Original campaign".into(),
    ));
    let receipt = graph.commit_mutation(&request, &edit, &cancel)?;

    graph.storage.clear_data_only()?;
    graph.activate_schemas(&graph.preview_clear_schemas()?, &cancel)?;
    drop(graph);
    let graph = KnowledgeGraph::new(temp.path())?;
    assert!(
        graph
            .preview_imported_schemas(SchemaIngestion::load_import_directory(package())?)?
            .is_bootstrap()
    );
    let manifest = package().join("../manifest.json");
    let result = pipeline::import_world_handoff(&graph, &manifest, &cancel);
    let error = result
        .err()
        .context("Import reused a cleared world's retry ledger")?;
    assert!(error.to_string().contains("fresh desktop profile"));
    assert_eq!(graph.world_id()?, original);
    assert_eq!(graph.lookup_mutation(&request)?.unwrap().node, receipt.node);
    assert_eq!(graph.get_stats()?.node_count, 0);
    assert!(graph.ontology().schema("imported_schemas").is_none());
    Ok(())
}

#[tokio::test]
async fn asterion_demo_reopens_with_the_original_disclosure_and_custody() -> Result<()> {
    use crate::{SchemaIngestion, ingest::pipeline};
    let bundle = package().join("../../asterion");
    let rules = SchemaIngestion::load_import_directory(&bundle.join("ontology"))?;
    let temp = tempfile::tempdir()?;
    let cancel = CancellationToken::new();
    let graph = KnowledgeGraph::new(temp.path())?;
    let preview = graph.preview_imported_schemas(rules)?;
    let (_, stats) = pipeline::create_world(
        &graph,
        &preview,
        Some(&bundle.join("manifest.json")),
        &cancel,
    )
    .await?;
    let stats = stats?.context("Expected the Asterion demo")?;
    assert_eq!(
        (stats.objects_created, stats.relationships_created),
        (15, 36)
    );
    drop(graph);

    let graph = KnowledgeGraph::new(temp.path())?;
    let release = current_release()?;
    let saved = Snapshot::capture_matching(&graph, &cancel, |schema| {
        check_desktop_rules(schema, release.canvas_definition()?)
    })?;
    let (_, expected, _) = wire::read_selected(&bundle, None, &cancel)?;
    assert!(saved == expected);
    let id = |name| {
        saved
            .nodes
            .iter()
            .find(|node| node.name == name)
            .unwrap()
            .id
    };
    let rhea = id("Rhea Olos");
    let disclosure = saved
        .edges
        .iter()
        .find(|edge| edge.edge_type.as_str() == "shared_with")
        .context("Missing disclosure")?;
    assert_eq!(disclosure.from, rhea);
    assert_eq!(disclosure.to, id("Bren Kada"));
    assert_eq!(
        disclosure.from_anchor.as_deref(),
        Some(&EdgeAnchor::new("secrets", "pocketed-bug"))
    );
    assert_eq!(disclosure.metadata["message"], "Someone is listening.");
    for (label, name, metadata) in [
        ("owned_by", "Meridian Extraction Holdings", "terms"),
        ("carried_by", "Nix Copperwake", "detail"),
    ] {
        assert!(
            saved
                .edges
                .iter()
                .any(|edge| edge.edge_type.as_str() == label
                    && edge.from == id("Union Office Listening Device")
                    && edge.to == id(name)
                    && edge.metadata.contains_key(metadata))
        );
    }
    Ok(())
}

#[test]
fn handoff_one_revision_even_when_an_edit_commits_between_table_reads() -> Result<()> {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    let dir = tempfile::tempdir()?;
    let graph = KnowledgeGraph::new(dir.path())?;
    let release = release()?;
    let cancel = CancellationToken::new();
    let preview = graph.preview_migration(history_dir(), release.identity(), None)?;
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
    let preview = graph.preview_migration(history_dir(), release.identity(), None)?;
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
fn handoff_rejects_invalid_facts_before_publication() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let target = config(&dir.path().join("copy"));
    let source = dir.path().join("source");
    let release = release()?;
    let reject = |edit: fn(&mut Snapshot), reason: &str| -> Result<()> {
        let mut facts = history();
        edit(&mut facts);
        fs::create_dir(&source)?;
        let summary = wire::write(&source, &release, &facts, &CancellationToken::new())?;
        let error = import_world(
            &source,
            Some(&summary.sha256),
            &target,
            &CancellationToken::new(),
        )
        .unwrap_err();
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
    reject(
        |s| {
            s.nodes[0]
                .visibility_overrides
                .insert("undeclared".into(), crate::schema::Visibility::Public);
        },
        "Invalid node",
    )?;
    reject(|s| s.edges[0].weight = -0.0, "weight")?;
    Ok(())
}

#[test]
fn legacy_handoff_corruption_and_unsupported_features_never_reach_publication() -> Result<()> {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir()?;
    let source = dir.path().join("bundle");
    fs::create_dir(&source)?;
    let release = release()?;
    let facts = history();
    let summary = wire::write_legacy(&source, &release, &facts, &CancellationToken::new())?;
    let target = config(&dir.path().join("copy"));
    let reject = |digest: &str| {
        assert!(import_world(&source, Some(digest), &target, &CancellationToken::new()).is_err());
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
        std::os::unix::fs::symlink(history_dir().join(wire::PACKAGE_FILE), &artifact)?;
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
    assert!(
        import_world(
            &bundle,
            Some(&summary.sha256),
            &config,
            &CancellationToken::new()
        )
        .is_err()
    );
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
