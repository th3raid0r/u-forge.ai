use anyhow::Result;
use std::fs;
use tempfile::tempdir;
use u_forge_author::{Initialize, Workspace, WorkspaceBinding};
use u_forge_core::{KnowledgeGraph, schema::package::Candidate};

#[test]
fn explicit_legacy_is_self_contained_and_never_overwrites() -> Result<()> {
    let tmp = tempdir()?;
    let source = tmp.path().join("schema");
    let root = tmp.path().join("world");
    let init = || {
        Workspace::initialize(
            &root,
            Initialize::Legacy {
                directory: source.clone(),
                ontology: "test".into(),
            },
        )
    };
    assert!(Workspace::open(&root).is_err());
    assert!(init().is_err());
    fs::create_dir(&source)?;
    assert!(init().is_err());
    fs::write(source.join("thing.json"), "{")?;
    assert!(init().is_err());
    assert!(!root.exists());
    fs::write(
        source.join("thing.json"),
        r#"{"name":"add_thing","properties":{}}"#,
    )?;
    let revision = init()?.status()?.revision;
    assert!(init().is_err());
    fs::remove_dir_all(source)?;
    assert_eq!(Workspace::open(&root)?.status()?.revision, revision);
    fs::remove_dir_all(root.join("packages"))?;
    assert!(Workspace::open(&root).is_err());
    Ok(())
}

#[test]
fn pin_package_and_world_and_reject_missing_or_unrelated_databases() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("world");
    let mut candidate = Candidate::initial("boats");
    candidate.definitions.insert(
        "boat".into(),
        serde_json::json!({"name":"add_boat","properties":{}}),
    );
    let base = candidate.validate(None)?;
    base.publish(tmp.path())?;
    let next = base.successor()?.validate(Some(&base))?;
    next.publish(tmp.path())?;
    let init = |root: &std::path::Path, target| {
        Workspace::initialize(
            root,
            Initialize::Package {
                directory: tmp.path().into(),
                target,
            },
        )
    };
    let mut wrong = next.identity().clone();
    wrong.sha256.clear();
    assert!(init(&root, wrong).is_err());
    let other = tmp.path().join("other");
    let graph = KnowledgeGraph::new(&other)?;
    assert!(Workspace::open(&other).is_err());
    assert!(init(&other, next.identity().clone()).is_err());
    assert!(graph.list_schemas()?.is_empty());
    drop(init(&root, next.identity().clone())?);
    assert_eq!(Workspace::open(&root)?.status()?.package, next.identity());
    let binding = WorkspaceBinding::bind(root.clone())?;
    assert_eq!(binding.reopen()?.status()?.package, next.identity());
    let original = tmp.path().join("original");
    fs::rename(&root, &original)?;
    drop(init(&root, next.identity().clone())?);
    assert!(binding.reopen().is_err());
    fs::write(root.join("scratch-world-id"), graph.world_id()?.to_string())?;
    assert!(Workspace::open(&root).is_err());
    fs::remove_file(root.join("knowledge.db"))?;
    assert!(Workspace::open(&root).is_err());
    assert!(!root.join("knowledge.db").exists());
    Ok(())
}
