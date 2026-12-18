//! Independent newline JSON-RPC client: exercise the shipped transport, not its router.
#[path = "stdio/creation.rs"]
mod creation;
#[path = "stdio/drafts.rs"]
mod drafts;
#[path = "stdio/fact_edits.rs"]
mod fact_edits;
#[path = "stdio/handoff.rs"]
mod handoff;
#[path = "stdio/narrative.rs"]
mod narrative;
#[path = "stdio/search.rs"]
mod search;
use anyhow::Result;
use serde_json::{Value, from_value, json, to_value};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};
use tempfile::tempdir;
use u_forge_author::{Initialize, Node, Workspace};
use u_forge_core::{KnowledgeGraph, queue::CancellationToken};

const BIN: &str = env!("CARGO_BIN_EXE_u-forge-author-mcp");
const TIMEOUT: Duration = Duration::from_secs(10);

struct Client {
    child: Child,
    stdout: Receiver<String>,
    id: u32,
    cli: bool,
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Client {
    fn start(root: &Path) -> Self {
        Self::launch(root, false, None)
    }

    fn launch(root: &Path, cli: bool, output: Option<&Path>) -> Self {
        let mut command = Command::new(if cli {
            env!("CARGO_BIN_EXE_u-forge-author")
        } else {
            BIN
        });
        command.env_clear().arg("--workspace").arg(root);
        if cli {
            command.arg("session");
        }
        if let Some(path) = output {
            command.arg("--author-schema").arg(path);
        }
        Self::spawn(command, cli)
    }

    fn create(root: &Path) -> Self {
        let mut command = Command::new(BIN);
        command.env_clear().arg("--create-workspace").arg(root);
        Self::spawn(command, false)
    }

    fn spawn(mut command: Command, cli: bool) -> Self {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        let (tx, stdout) = mpsc::channel();
        thread::spawn(move || {
            for line in reader.lines() {
                if tx.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut client = Self {
            child,
            stdout,
            id: 0,
            cli,
        };
        if cli {
            return client;
        }
        let init = client.request(
            "initialize",
            json!({
                "protocolVersion":"2025-11-25","capabilities":{},
                "clientInfo":{"name":"offline","version":"1"}
            }),
        );
        assert_eq!(init["result"]["capabilities"], json!({"tools":{}}));
        assert_eq!(init["result"]["serverInfo"]["name"], "u-forge-author-mcp");
        client.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        client
    }

    fn send(&mut self, message: Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}));
        let line = self.stdout.recv_timeout(TIMEOUT).unwrap();
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["jsonrpc"], "2.0");
        assert_eq!(response["id"], self.id, "{response}");
        response
    }

    fn call(&mut self, name: &str, args: Value, error: bool) -> Value {
        if self.cli {
            self.send(json!({"operation":name,"arguments":args}));
            let line = self.stdout.recv_timeout(TIMEOUT).unwrap();
            let value: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(value.get("error").is_some(), error, "{name}: {value}");
            return value;
        }
        let response = self.request("tools/call", json!({"name":name,"arguments":args}));
        let result = &response["result"];
        assert_eq!(result["isError"], error, "{response}");
        let value = &result["structuredContent"];
        assert!(value.is_object(), "{response}");
        assert_eq!(value.get("error").is_some(), error);
        value.clone()
    }

    fn ok(&mut self, name: &str, args: Value) -> Value {
        self.call(name, args, false)
    }

    fn reject(&mut self, name: &str, args: Value, code: &str) -> Value {
        let error = self.call(name, args, true)["error"].clone();
        assert_eq!(error["code"], code, "{name}: {error}");
        error
    }

    fn finish(mut self) {
        drop(self.child.stdin.take());
        assert_eq!(
            self.stdout.recv_timeout(TIMEOUT),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
        assert!(self.child.wait().unwrap().success());
    }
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

#[test]
fn launch_and_tool_schemas_limit_access_to_one_world() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("scratch");
    let output = Command::new(BIN)
        .env_clear()
        .arg("--workspace")
        .arg(&root)
        .output()?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
    assert!(!root.exists());
    drop(harbor(&root)?);
    let mut client = Client::start(&root);
    let start = json!({"expected_revision":"old","version":2});
    let denied = client.request(
        "tools/call",
        json!({"name":"start_draft","arguments":start}),
    );
    assert!(
        denied.get("error").is_some() || denied["result"]["isError"] == true,
        "{denied}"
    );
    let mut cli = Client::launch(&root, true, None);
    assert_eq!(
        cli.call("start_draft", start, true)["error"]["code"],
        "denied"
    );
    cli.finish();
    let list = client.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    let mut names = Vec::new();
    for tool in tools {
        let name = tool["name"].as_str().unwrap();
        names.push(name);
        let schema = &tool["inputSchema"];
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema["properties"].get("workspace").is_none());
        if matches!(
            name,
            "insert"
                | "connect"
                | "update_relationship"
                | "unlink"
                | "update_properties"
                | "replace_relationship"
        ) {
            assert!(
                schema["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("expected_revision"))
            );
        }
        if matches!(name, "connect" | "replace_relationship") {
            assert_eq!(schema["properties"]["from"]["format"], "uuid");
        }
        if matches!(
            name,
            "update_relationship" | "unlink" | "update_properties" | "replace_relationship"
        ) {
            assert_eq!(schema["properties"]["request_id"]["format"], "uuid");
            let required = schema["required"].as_array().unwrap();
            assert!(required.contains(&json!("request_id")));
            assert!(required.contains(&json!("expected_fact_version")));
        }
    }
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "backfill_embeddings",
            "connect",
            "describe",
            "edges",
            "embed_query",
            "find",
            "insert",
            "node",
            "refresh_search",
            "relationship",
            "replace_relationship",
            "rerank",
            "search_fts",
            "search_semantic",
            "search_status",
            "status",
            "targets",
            "types",
            "unlink",
            "update_properties",
            "update_relationship",
            "viewpoint"
        ]
    );
    for (name, arguments) in [
        ("status", json!({"workspace":"other"})),
        (
            "insert",
            json!({"name":"Wren","object_type":"ship","properties":{"crew":3}}),
        ),
        ("node", json!({"id":"not-a-uuid"})),
    ] {
        let bad = client.request("tools/call", json!({"name":name,"arguments":arguments}));
        assert_eq!(bad["result"]["isError"], true, "{bad}");
    }
    std::fs::rename(&root, tmp.path().join("old"))?;
    drop(harbor(&root)?);
    assert_eq!(
        client.call("status", json!({}), true)["error"]["code"],
        "storage"
    );
    client.finish();
    Ok(())
}

#[test]
fn paired_fixtures_and_directed_edges_match_reopened_operations() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("scratch");
    let world = harbor(&root)?;
    let mut client = Client::start(&root);
    let status = client.call("status", json!({}), false);
    assert_eq!(status, to_value(world.status()?)?);
    let revision = &status["revision"];
    let fixture = |raw: &str| {
        let mut input: Value = serde_json::from_str(raw).unwrap();
        input["expected_revision"] = revision.clone();
        input
    };
    let bad = fixture(include_str!("fixtures/reject.json"));
    let issue = world.insert(from_value(bad.clone())?).unwrap_err();
    assert_eq!(client.call("insert", bad, true)["error"], to_value(issue)?);
    let good = fixture(include_str!("fixtures/insert.json"));
    let direct = world.insert(from_value(good.clone())?)?.committed;
    let ship = client.call("insert", good, false)["committed"].clone();
    let port = client.call(
        "insert",
        json!({"expected_revision":revision,"object_type":"port","name":"Bay","properties":{}}),
        false,
    )["committed"]
        .clone();
    let connect = |from: &Value, to: &Value| json!({"from":from,"to":to,"edge_type":"visits","expected_revision":revision});
    assert_eq!(
        client.call("connect", connect(&port, &ship), true)["error"]["code"],
        "invalid_edge"
    );
    assert_eq!(
        client.call("edges", json!({"id":ship}), false)["items"],
        json!([])
    );
    assert_eq!(
        client.call(
            "targets",
            json!({"source_type":"ship","edge_type":"visits"}),
            false
        )["items"],
        json!(["port"])
    );
    assert!(
        client.call("relationship", json!({"edge_type":"visits"}), false)["directed_pairs"]
            .is_array()
    );
    let key = client.call("connect", connect(&ship, &port), false);
    assert_eq!(key["committed"]["from"], ship);
    let edges = client.call("edges", json!({"id":port}), false);
    assert_eq!(edges["items"][0]["from"], ship);
    let candidates = client.call("find", json!({"name":"Wren"}), false);
    assert_eq!(
        candidates["candidates"]["items"].as_array().unwrap().len(),
        2
    );
    let node = client.call("node", json!({"id":ship}), false);
    client.finish();
    let reopened = Workspace::open(&root)?;
    let expected = reopened.node(Node { id: direct })?;
    let persisted = reopened.node(from_value(json!({"id":ship}))?)?;
    assert_ne!(expected.id, persisted.id);
    assert_eq!(expected.name, persisted.name);
    assert_eq!(expected.properties, persisted.properties);
    assert_eq!(to_value(persisted)?, node);
    assert_eq!(
        to_value(reopened.edges(from_value(json!({"id":port}))?)?)?,
        edges
    );
    Ok(())
}

#[test]
fn rediscover_external_migration_without_reconnecting() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("scratch");
    drop(harbor(&root)?);
    let mut client = Client::start(&root);
    let old = client.call("status", json!({}), false);
    let describe = json!({"object_type":"ship"});
    assert_eq!(
        client.call("describe", describe.clone(), false)["icon"],
        Value::Null
    );
    let mut input = json!({"expected_revision":old["revision"],"object_type":"ship","name":"Wren","properties":{"crew":3}});
    let id = client.call("insert", input.clone(), false)["committed"].clone();

    let graph = KnowledgeGraph::new(&root)?;
    let packages = root.join("packages");
    let base = graph.installed_release(&packages)?.unwrap();
    let mut draft = base.successor()?;
    draft.definitions.get_mut("ship").unwrap()["properties"]["flag"] = json!({"type":"string"});
    draft
        .assets
        .polygons
        .insert("sail".into(), vec![[0, 0], [0, 255], [255, 255]]);
    draft.set_icon("ship", Some("sail"))?;
    let next = draft.validate(Some(&base))?;
    next.publish(&packages)?;
    let preview = graph.preview_migration(&packages, next.identity(), None)?;
    graph.apply_migration(&preview, &CancellationToken::new())?;

    assert_eq!(
        client.call("insert", input.clone(), true)["error"]["code"],
        "stale_revision"
    );
    let status = client.call("status", json!({}), false);
    assert_ne!(old["revision"], status["revision"]);
    assert_eq!(status["package"], to_value(next.identity())?);
    let types = client.call("types", json!({}), false);
    assert!(
        types["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "ship" && t["icon"] == "sail")
    );
    let current = client.call("describe", describe, false);
    assert_eq!(current["points"][1], json!([0, 255]));
    assert!(current["definition"]["properties"]["flag"].is_object());
    assert_eq!(client.call("node", json!({"id":id}), false)["name"], "Wren");
    input["expected_revision"] = status["revision"].clone();
    input["properties"]["flag"] = json!("blue");
    client.call("insert", input, false);
    client.finish();
    assert_eq!(graph.get_all_objects()?.len(), 2);
    Ok(())
}
