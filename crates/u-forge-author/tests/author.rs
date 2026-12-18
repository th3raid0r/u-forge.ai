use anyhow::Result;
use serde_json::{Value, from_value, json, to_value};
use std::{path::Path, process::Command};
use tempfile::tempdir;
use u_forge_author::{Describe, Edges, Initialize, Node, Types, Workspace};
use u_forge_core::{KnowledgeGraph, ObjectId, queue::CancellationToken};

fn cli(root: &Path, operation: &str, input: Option<Value>, success: bool) -> Value {
    let mut command = Command::new(env!("CARGO_BIN_EXE_u-forge-author"));
    command
        .env_clear()
        .arg("--workspace")
        .arg(root)
        .arg(operation);
    if let Some(input) = input {
        command.arg(input.to_string());
    }
    let output = command.output().unwrap();
    assert_eq!(output.status.success(), success, "{operation}: {output:?}");
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(response.get("error").is_none(), success, "{response}");
    response
}

fn harbor(root: &Path) -> Result<Workspace> {
    Workspace::initialize(
        root,
        Initialize::Legacy {
            directory: "tests/fixtures/harbor".into(),
            ontology: "harbor".into(),
        },
    )
}

fn fixture(contents: &str, revision: &str) -> Value {
    let mut input: Value = serde_json::from_str(contents).unwrap();
    input["expected_revision"] = json!(revision);
    input
}

#[test]
fn paired_requests_and_reopened_facts() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("scratch");
    let status = cli(
        &root,
        "init",
        Some(json!({"source":"legacy", "directory":"tests/fixtures/harbor", "ontology":"harbor"})),
        true,
    );
    let world = Workspace::open(&root)?;
    let revision = world.status()?.revision;
    assert_eq!(status, to_value(world.status()?)?);
    let success = fixture(include_str!("fixtures/insert.json"), &revision);
    let rejected = fixture(include_str!("fixtures/reject.json"), &revision);
    let direct = world.insert(from_value(success.clone())?)?.committed;
    let via_cli: ObjectId =
        from_value(cli(&root, "insert", Some(success), true)["committed"].clone())?;
    assert_ne!(direct, via_cli);
    let reopened = Workspace::open(&root)?;
    for id in [direct, via_cli] {
        let node = reopened.node(Node { id })?;
        assert_eq!(node.name, "Wren");
        assert_eq!(node.schema_name.as_deref(), Some("imported_schemas"));
        assert_eq!(node.properties, json!({"crew":3}));
        assert_eq!(
            cli(&root, "node", Some(json!({"id":id})), true),
            to_value(node)?
        );
    }
    let issue = world.insert(from_value(rejected.clone())?).unwrap_err();
    let error = cli(&root, "insert", Some(rejected), false);
    assert_eq!(error["error"], to_value(issue)?);
    assert_eq!(error["error"]["fields"][0]["key"], "crew");
    assert_eq!(error["error"]["fields"][0]["code"], "type_mismatch");
    let matches = cli(&root, "find", Some(json!({"name":"Wren"})), true);
    assert_eq!(matches["outcome"], "ambiguous");
    assert_eq!(matches["candidates"]["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        cli(&root, "find", Some(json!({"name":"Other"})), true)["outcome"],
        "missing"
    );
    assert_eq!(cli(&root, "status", None, true), status);
    Ok(())
}

#[test]
fn discovery_matches_strict_commits_and_rejections_leave_facts_intact() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("scratch");
    let world = harbor(&root)?;
    let revision = world.status()?.revision;
    assert_eq!(
        cli(&root, "types", None, true),
        to_value(world.types(Types::default()))?
    );
    let description = cli(&root, "describe", Some(json!({"object_type":"ship"})), true);
    assert_eq!(
        description["definition"]["required_properties"],
        json!(["crew"])
    );
    assert_eq!(
        description["definition"]["properties"]["crew"]["validation"]["min_value"],
        1.0
    );
    let edge = cli(
        &root,
        "relationship",
        Some(json!({"edge_type":"visits"})),
        true,
    );
    assert_eq!(edge["directed_pairs"][0]["single"], true);
    for (source, expected) in [("ship", json!(["port"])), ("port", json!([]))] {
        assert_eq!(
            cli(
                &root,
                "targets",
                Some(json!({"edge_type":"visits","source_type":source})),
                true
            )["items"],
            expected
        );
    }
    let ship = world
        .insert(from_value(fixture(
            include_str!("fixtures/insert.json"),
            &revision,
        ))?)?
        .committed;
    let make_port = |name| json!({"expected_revision":revision,"name":name,"object_type":"port","properties":{}});
    let port = world.insert(from_value(make_port("Bay"))?)?.committed;
    let other = world.insert(from_value(make_port("Lake"))?)?.committed;
    let connect =
        |from, to| json!({"expected_revision":revision,"from":from,"to":to,"edge_type":"visits"});
    let key = cli(&root, "connect", Some(connect(ship, port)), true);
    assert_eq!(
        key["committed"],
        json!({"from":ship,"to":port,"edge_type":"visits"})
    );
    let graph = KnowledgeGraph::new(&root)?;
    let nodes = graph.get_all_objects()?;
    let edges = graph.get_all_edges()?;
    assert_eq!(edges.len(), 1);
    for (properties, expected) in [
        (json!({}), "missing_required"),
        (json!({"crew":0}), "validation_failed"),
        (json!({"crew":2,"foo":1}), "unknown_property"),
    ] {
        let issue = world.insert(from_value(json!({"expected_revision":revision,"object_type":"ship","name":"Rejected","properties":properties}))?).unwrap_err();
        assert_eq!(to_value(issue)?["fields"][0]["code"], expected);
    }
    let missing = ObjectId::new_v4();
    for (from, to, code) in [
        (missing, port, "missing_endpoint"),
        (ship, missing, "missing_endpoint"),
        (port, ship, "invalid_edge"),
        (ship, other, "invalid_edge"),
        (ship, port, "duplicate_edge"),
    ] {
        let error = cli(&root, "connect", Some(connect(from, to)), false);
        assert_eq!(error["error"]["code"], code, "{error}");
        if code == "missing_endpoint" {
            assert_eq!(error["error"]["endpoint"], json!(missing));
        } else {
            assert_eq!(error["error"]["edge"]["from"], json!(from));
        }
    }
    let reopened = KnowledgeGraph::new(&root)?;
    assert_eq!(reopened.get_all_objects()?, nodes);
    assert_eq!(reopened.get_all_edges()?, edges);
    assert_eq!(
        cli(&root, "edges", Some(json!({"id":port})), true),
        to_value(world.edges(Edges {
            id: port,
            offset: 0
        })?)?
    );
    Ok(())
}

#[test]
fn legacy_requires_separate_name_and_supports_bounded_candidates() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("scratch");
    let directory = tmp.path().join("loose");
    std::fs::create_dir(&directory)?;
    std::fs::write(
        directory.join("currency.schema.json"),
        r#"{"name":"add_currency","properties":{"name":{"type":"string","required":true}}}"#,
    )?;
    let world = Workspace::initialize(
        &root,
        Initialize::Legacy {
            directory,
            ontology: "legacy".into(),
        },
    )?;
    let description = world.describe(Describe {
        object_type: "currency".into(),
    })?;
    assert!(description.required_in_properties.is_empty());
    assert!(description.icon.is_none());
    let revision = world.status()?.revision;
    let insert = json!({"object_type":"currency","name":"Pearl","properties":{},"expected_revision":revision});
    for _ in 0..33 {
        world.insert(from_value(insert.clone())?)?;
    }
    let first = cli(&root, "find", Some(json!({"name":"Pearl"})), true);
    let offset = &first["candidates"]["next_offset"];
    assert_eq!(offset, 32);
    assert_eq!(first["candidates"]["items"].as_array().unwrap().len(), 32);
    let last = cli(
        &root,
        "find",
        Some(json!({"name":"Pearl","offset":offset})),
        true,
    );
    assert_eq!(last["outcome"], "ambiguous");
    assert_eq!(last["candidates"]["items"].as_array().unwrap().len(), 1);
    assert!(last["candidates"]["next_offset"].is_null());
    Ok(())
}

#[test]
fn explicit_scope_and_strict_json_requests() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("scratch");
    let world = harbor(&root)?;
    let other = harbor(&tmp.path().join("other"))?;
    let request = fixture(
        include_str!("fixtures/insert.json"),
        &other.status()?.revision,
    );
    assert_eq!(
        cli(&root, "insert", Some(request), false)["error"]["code"],
        "stale_revision"
    );
    let mut override_path = fixture(
        include_str!("fixtures/insert.json"),
        &world.status()?.revision,
    );
    override_path["workspace"] = json!("other");
    assert_eq!(
        cli(&root, "insert", Some(override_path), false)["error"]["code"],
        "invalid_request"
    );
    assert_eq!(
        cli(&root, "insert", Some(json!({})), false)["error"]["code"],
        "invalid_request"
    );
    let output = Command::new(env!("CARGO_BIN_EXE_u-forge-author"))
        .env_clear()
        .arg("status")
        .output()?;
    assert!(!output.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stdout)?["error"]["code"],
        "usage"
    );
    assert!(KnowledgeGraph::new(&root)?.get_all_objects()?.is_empty());
    Ok(())
}

#[test]
fn external_icon_only_activation_invalidates_old_edits_and_refreshes_discovery() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("scratch");
    let world = harbor(&root)?;
    let old = world.status()?.revision;
    let graph = KnowledgeGraph::new(&root)?;
    let packages = root.join("packages");
    let base = graph.installed_release(&packages)?.unwrap();
    let mut draft = base.successor()?;
    draft
        .assets
        .polygons
        .insert("sail".into(), vec![[0, 0], [0, 255], [255, 255]]);
    draft.set_icon("ship", Some("sail"))?;
    let next = draft.validate(Some(&base))?;
    next.publish(&packages)?;
    let preview = graph.preview_migration(&packages, next.identity(), None)?;
    graph.apply_migration(&preview, &CancellationToken::new())?;
    let reopened = Workspace::open(&root)?;
    assert_ne!(reopened.status()?.revision, old);
    assert_eq!(reopened.status()?.package, next.identity());
    let description = reopened.describe(Describe {
        object_type: "ship".into(),
    })?;
    assert_eq!(description.icon.as_deref(), Some("sail"));
    assert_eq!(description.points[1], [0, 255]);
    for handle in [&world, &reopened] {
        let request = fixture(include_str!("fixtures/insert.json"), &old);
        assert_eq!(
            handle.insert(from_value(request)?).unwrap_err().code,
            "stale_revision"
        );
    }
    assert!(graph.get_all_objects()?.is_empty());
    Ok(())
}
