use super::fact_edits::{edges, node};
use super::*;
use std::fs;

#[test]
fn shipped_world_survives_granted_import_reopen_and_export() -> Result<()> {
    let tmp = tempdir()?;
    let example = Path::new("../../defaults/example_data/asterion");
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(example.join("manifest.json"))?)?;
    let files: Vec<_> = manifest["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file.as_str().unwrap())
        .chain(["manifest.json"])
        .collect();
    let bundle = tmp.path().join("handoff");
    fs::create_dir_all(bundle.join("ontology"))?;
    for file in &files {
        fs::copy(example.join(file), bundle.join(file))?;
    }

    // A host path is literal, even if SQLite would treat it as a URI.
    let sibling = tmp.path().join("copy");
    let root = tmp.path().join("file:copy");
    fs::create_dir(&sibling)?;
    let mut command = Command::new(BIN);
    command
        .env_clear()
        .current_dir(tmp.path())
        .args(["--create-workspace", "file:copy", "--import-world"])
        .arg(&bundle);
    let mut receiver = Client::spawn(command, false);
    receiver.call("import_world", json!({"sha256":"0".repeat(64)}), true);
    assert!(!root.exists());
    let args = json!({});
    let imported = receiver.ok("import_world", args.clone());
    assert_eq!(imported["package"]["ontology"], "u-forge-default");
    assert_eq!(
        imported["package"]["version"],
        serde_json::from_slice::<serde_json::Value>(&fs::read(
            example.join("ontology/schema.json")
        )?)?["version"]
    );
    receiver.reject("import_world", args.clone(), "already_created");
    assert_eq!(
        receiver.ok("status", json!({}))["revision"],
        imported["revision"]
    );
    assert!(root.join("knowledge.db").is_file());
    assert_eq!(sibling.read_dir()?.count(), 0);
    receiver.finish();
    for file in &files {
        assert!(
            fs::read(bundle.join(file))? == fs::read(example.join(file))?,
            "import changed {file}"
        );
    }
    fs::remove_dir_all(&bundle)?;

    let mut command = Command::new(BIN);
    command
        .env_clear()
        .arg("--workspace")
        .arg(&root)
        .arg("--export-world")
        .arg(&bundle);
    let mut sender = Client::spawn(command, false);
    // Ownership and current custody are distinct, even though the device
    // description says Rhea originally pocketed it.
    let device = json!("5e24023c-585b-4d94-bd7e-5b9049e76f64");
    assert_eq!(
        node(&mut sender, &device)["name"],
        "Union Office Listening Device"
    );
    let links = edges(&mut sender, &device);
    for (label, name) in [
        ("owned_by", "Meridian Extraction Holdings"),
        ("carried_by", "Nix Copperwake"),
    ] {
        let targets: Vec<_> = links
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["edge_type"] == label && e["from"] == device)
            .map(|e| &e["to"])
            .collect();
        assert_eq!(targets.len(), 1);
        assert_eq!(node(&mut sender, targets[0])["name"], name);
    }
    let redirected = tmp.path().join("not-granted");
    let denied = sender.request(
        "tools/call",
        json!({"name":"export_world","arguments":{"path":redirected}}),
    );
    assert!(denied.get("error").is_some() || denied["result"]["isError"] == true);
    assert!(!redirected.exists() && !bundle.exists());
    let exported = sender.ok("export_world", json!({}));
    sender.finish();
    assert_eq!(exported["node_count"], 15);
    assert_eq!(exported["edge_count"], 36);
    for key in ["package", "node_count", "edge_count"] {
        assert_eq!(exported[key], imported[key]);
    }
    for file in files {
        assert!(
            fs::read(bundle.join(file))? == fs::read(example.join(file))?,
            "changed {file}"
        );
    }
    Ok(())
}
