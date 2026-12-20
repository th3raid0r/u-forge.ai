use super::fact_edits::{edges, node};
use super::*;
use std::fs;
use uuid::Uuid;

#[test]
fn shipped_world_survives_granted_import_reopen_and_export() -> Result<()> {
    let tmp = tempdir()?;
    let example = Path::new("../../defaults/example_data/eel-gate");
    let files = [
        "manifest.json",
        "nodes.jsonl",
        "edges.jsonl",
        "ontology/u-forge-default.v1.ontology.json",
    ];
    let bundle = tmp.path().join("handoff");
    fs::create_dir_all(bundle.join("ontology"))?;
    for file in files {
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
    let args = json!({"sha256":"b4a65412cadddd1b5aa28b6e809d72288b36b5c2b2beab86e6ab89a1bf4a4b68"});
    let imported = receiver.ok("import_world", args.clone());
    assert_eq!(imported["package"]["ontology"], "u-forge-default");
    assert_eq!(imported["package"]["version"], 1);
    receiver.reject("import_world", args.clone(), "already_created");
    assert_eq!(
        receiver.ok("status", json!({}))["revision"],
        imported["revision"]
    );
    assert!(root.join("knowledge.db").is_file());
    assert_eq!(sibling.read_dir()?.count(), 0);
    receiver.finish();
    for file in files {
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
    // The two assets are both named Witness. Follow their actual IDs through MCP.
    let id = |n: u128| json!(Uuid::from_u128(0x4000_8000_0000_0000_0000_u128 + n));
    for (shell, mark, recording) in [(17, "cobalt 17", 14), (18, "ochre 18", 13)] {
        let witness = id(shell);
        assert_eq!(node(&mut sender, &witness)["name"], "Witness");
        assert_eq!(node(&mut sender, &witness)["properties"]["mark"], mark);
        let links = edges(&mut sender, &witness);
        let current: Vec<_> = links
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["edge_type"] == "current_recording" && e["from"] == witness)
            .map(|e| e["to"].clone())
            .collect();
        assert_eq!(current, [id(recording)]);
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
    assert_eq!(exported["sha256"], args["sha256"]);
    assert_eq!(exported["node_count"], 16);
    assert_eq!(exported["edge_count"], 31);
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
