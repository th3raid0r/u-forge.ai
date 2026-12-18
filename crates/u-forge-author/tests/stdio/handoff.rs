use super::fact_edits::{edges, insert, node};
use super::*;
use std::{collections::BTreeMap, fs};
use u_forge_core::schema::package::Identity;
use uuid::Uuid;

const PACKAGE: &str = "../../docs/drafts/sine-nomine/proposal/package";
const RELEASE: &str = "sine-nomine.v1.ontology.json";

fn fixture(root: &Path, enriched: bool) -> Result<(Ids, Facts)> {
    let target = Identity {
        ontology: "sine-nomine".into(),
        version: 1,
        sha256: "8ac2e93af54ac316df2fcea7b14263147df15baa56298fe14d6e1cea6de19377".into(),
    };
    let world = Workspace::initialize(
        root,
        Initialize::Package {
            directory: PACKAGE.into(),
            target,
        },
    )?;
    let revision = json!(world.status()?.revision);
    drop(world);
    let mut c = Client::start(root);
    let mut ids = hearing(&mut c, &revision);
    if enriched {
        enrich(&mut c, &revision, &mut ids);
    }
    let facts = Facts::read(&mut c, &ids);
    facts.check(enriched);
    c.finish();
    Ok((ids, facts))
}

#[test]
fn schema_valid_swapped_shells_fail_the_hearing_oracle() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("source");
    let (ids, before) = fixture(&root, true)?;
    let mut c = Client::start(&root);
    let rev = c.ok("status", json!({}))["revision"].clone();
    for (write, shell) in [("a", "17"), ("b", "18")] {
        move_edge(&mut c, &rev, &ids[write], "writes_to", &ids[shell]);
        move_edge(&mut c, &rev, &ids[shell], "current_recording", &ids[write]);
    }
    let swapped = Facts::read(&mut c, &ids);
    assert_eq!(swapped.nodes, before.nodes);
    assert_eq!(swapped.links.len(), before.links.len());
    assert!(!swapped.correct_recordings());
    c.finish();
    Ok(())
}

type Ids = BTreeMap<&'static str, Value>;

fn transfer_client(root: &Path, directory: &Path, importing: bool) -> Client {
    let (workspace, operation) = if importing {
        ("--create-workspace", "--import-world")
    } else {
        ("--workspace", "--export-world")
    };
    let mut command = Command::new(BIN);
    command
        .env_clear()
        .arg(workspace)
        .arg(root)
        .arg(operation)
        .arg(directory);
    Client::spawn(command, false)
}

#[test]
fn shipped_example_opens_in_a_new_workspace() -> Result<()> {
    let tmp = tempdir()?;
    // A host path is literal, even if SQLite would treat it as a URI.
    let mut command = Command::new(BIN);
    let sibling = tmp.path().join("copy");
    fs::create_dir(&sibling)?;
    command
        .env_clear()
        .current_dir(tmp.path())
        .args(["--create-workspace", "file:copy", "--import-world"])
        .arg(Path::new("../../defaults/example_data/eel-gate").canonicalize()?);
    let mut client = Client::spawn(command, false);
    let args = json!({"sha256":"a1e6c81f5c83bdad421e9d6d325ffdf6a99127cc7631e2750d26e2d7405518ad"});
    client.ok("import_world", args.clone());
    client.reject("import_world", args, "already_created");
    let ids = [
        "siv",
        "orra",
        "oars",
        "eel",
        "flax",
        "reed",
        "iron",
        "chime",
        "pledge",
        "ruling",
        "rule",
        "exception",
        "a",
        "b",
        "17",
        "18",
    ]
    .into_iter()
    .zip((1..=14).chain([17, 18]))
    .map(|(key, n)| (key, json!(Uuid::from_u128(0x4000_8000_0000_0000_0000 + n))))
    .collect();
    Facts::read(&mut client, &ids).check(true);
    assert!(tmp.path().join("file:copy/knowledge.db").is_file());
    assert_eq!(sibling.read_dir()?.count(), 0);
    client.finish();
    Ok(())
}

#[test]
fn eel_gate_survives_offline_handoff_with_and_without_recording_evidence() -> Result<()> {
    for enriched in [false, true] {
        let tmp = tempdir()?;
        let source = tmp.path().join("source");
        let bundle = tmp.path().join("handoff");
        let fresh = tmp.path().join("fresh");
        let again = tmp.path().join("re-export");
        let (ids, before) = fixture(&source, enriched)?;
        let mut sender = transfer_client(&source, &bundle, false);
        let status = sender.ok("status", json!({}));
        let redirected = tmp.path().join("not-granted");
        let denied = sender.request(
            "tools/call",
            json!({"name":"export_world","arguments":{"path":redirected}}),
        );
        assert!(denied.get("error").is_some() || denied["result"]["isError"] == true);
        assert!(!redirected.exists() && !bundle.exists());
        let exported = sender.ok("export_world", json!({}));
        assert_eq!(exported["package"], status["package"]);
        assert_eq!(exported["node_count"], ids.len());
        assert_eq!(exported["edge_count"], before.links.len());
        sender.finish();
        fs::remove_dir_all(source)?;
        let ontology = format!("ontology/{RELEASE}");
        assert!(fs::read(bundle.join(&ontology))? == fs::read(Path::new(PACKAGE).join(RELEASE))?);
        let files = ["manifest.json", "nodes.jsonl", "edges.jsonl", &ontology];
        let original = files.map(|file| fs::read(bundle.join(file)).unwrap());

        let mut receiver = transfer_client(&fresh, &bundle, true);
        receiver.call("import_world", json!({"sha256":"0".repeat(64)}), true);
        assert!(!fresh.exists());
        let imported = receiver.ok("import_world", json!({"sha256":exported["sha256"]}));
        assert_ne!(imported["revision"], status["revision"]);
        for key in ["package", "node_count", "edge_count"] {
            assert_eq!(imported[key], exported[key]);
        }
        assert_eq!(
            receiver.ok("status", json!({}))["revision"],
            imported["revision"]
        );
        assert_eq!(
            node(&mut receiver, &ids["17"])["properties"]["mark"],
            "cobalt 17"
        );
        receiver.finish();
        for (file, bytes) in files.into_iter().zip(&original) {
            assert!(
                fs::read(bundle.join(file))? == *bytes,
                "import changed {file}"
            );
        }
        fs::remove_dir_all(bundle)?;

        let mut reopened = transfer_client(&fresh, &again, false);
        let after = Facts::read(&mut reopened, &ids);
        after.check(enriched);
        assert_eq!(after.nodes, before.nodes);
        assert_eq!(after.links, before.links);
        assert_eq!(reopened.ok("export_world", json!({})), exported);
        reopened.finish();
        for (file, bytes) in files.into_iter().zip(original) {
            assert!(fs::read(again.join(file))? == bytes, "changed {file}");
        }
    }
    Ok(())
}

fn hearing(c: &mut Client, rev: &Value) -> Ids {
    let mut ids = Ids::new();
    let mut add = |key, kind, name, props| {
        ids.insert(key, insert(c, rev, kind, name, props));
    };
    add(
        "siv",
        "actor",
        "Siv",
        json!({"objectives":[
            {"id":"toll","aim":"Exempt bread boats","progress":2,"threshold":2},
            {"id":"proof","aim":"Secure a ruling"}
        ]}),
    );
    add("orra", "actor", "Orra", json!({}));
    add("oars", "faction", "Brass Oars", json!({}));
    add(
        "eel",
        "place",
        "Eel Gate",
        json!({
            "coordinates":{"x":2,"y":-1},
            "rumors":[{"id":"promise","claim":"Nobody promised free passage."},
                      {"id":"bed","claim":"The clerk sleeps on water."}],
            "encounters":[{"id":"mask","scene":"Masked fiddler"},{"id":"eel","scene":"Eel seller"}]
        }),
    );
    add("flax", "place", "Flax Gate", json!({}));
    add("reed", "temporal", "Reed Years", json!({}));
    add("iron", "temporal", "Iron Years", json!({}));
    add("chime", "event", "First Chime", json!({}));
    add(
        "pledge",
        "event",
        "Old pledge",
        json!({"outcome":"Bread boats shall pass free."}),
    );
    add(
        "ruling",
        "event",
        "The second seal",
        json!({
            "outcome":"Toll exemption granted. Both shells returned to the basket."
        }),
    );
    add(
        "rule",
        "rule",
        "Undertone",
        json!({
            "kind":"spell","cost":"1 breath","effect":"Hear three promises.",
            "source":{"publication":"Songs for the Ferryman","edition":"2","page":"19"}
        }),
    );
    add(
        "exception",
        "homebrew",
        "One voice in the iron",
        json!({
            "operation":"restrict","effect":"Hear only the latest promise.","scope":["place","temporal"]
        }),
    );
    add("17", "asset", "Witness", json!({"mark":"cobalt 17"}));
    add("18", "asset", "Witness", json!({"mark":"ochre 18"}));

    let mut link = |from: &str, label: &str, to: &str, mut args: Value| {
        args["expected_revision"] = rev.clone();
        args["from"] = ids[from].clone();
        args["to"] = ids[to].clone();
        args["edge_type"] = json!(label);
        c.ok("connect", args);
    };
    link(
        "chime",
        "marks_boundary",
        "reed",
        json!({"metadata":{"boundary":"ends"}}),
    );
    link(
        "chime",
        "marks_boundary",
        "iron",
        json!({"metadata":{"boundary":"begins"}}),
    );
    link(
        "pledge",
        "during",
        "reed",
        json!({"metadata":{"date":"Rush 81 / green knot"}}),
    );
    link(
        "ruling",
        "during",
        "iron",
        json!({"metadata":{"date":"Bell 26"}}),
    );
    link("ruling", "located_at", "eel", json!({}));
    link(
        "ruling",
        "adjudicates",
        "eel",
        json!({
            "metadata":{"verdict":"refuted"},"to_anchor":{"collection":"rumors","key":"promise"}
        }),
    );
    link(
        "ruling",
        "scene_result",
        "eel",
        json!({
            "metadata":{"result":"skipped"},"to_anchor":{"collection":"encounters","key":"mask"}
        }),
    );
    let goal = |key: &str| json!({"collection":"objectives","key":key});
    link("siv", "targets", "eel", json!({"from_anchor":goal("toll")}));
    for key in ["toll", "proof"] {
        link("ruling", "completes", "siv", json!({"to_anchor":goal(key)}));
    }
    link(
        "exception",
        "modifies_rule",
        "rule",
        json!({"metadata":{"clause":"effect"}}),
    );
    for scope in ["eel", "iron"] {
        link("exception", "applies_to", scope, json!({}));
    }
    for participant in ["siv", "orra", "17", "18"] {
        link("ruling", "involves", participant, json!({}));
    }
    for (shell, carrier) in [("17", "orra"), ("18", "siv")] {
        link(shell, "owned_by", "oars", json!({}));
        link(shell, "carried_by", carrier, json!({}));
    }
    ids
}

fn move_edge(c: &mut Client, rev: &Value, from: &Value, label: &str, to: &Value) {
    let rows = edges(c, from);
    let old = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["from"] == *from && e["edge_type"] == label)
        .unwrap();
    c.ok("replace_relationship", json!({"request_id":Uuid::new_v4(),"expected_revision":rev,
        "expected_fact_version":old["fact_version"],"from":from,"edge_type":label,"old_to":old["to"],"new_to":to}));
}

fn enrich(c: &mut Client, rev: &Value, ids: &mut Ids) {
    for (write, actor, shell, source) in
        [("a", "siv", "18", "pledge"), ("b", "orra", "17", "ruling")]
    {
        ids.insert(write, insert(c, rev, "event", "Recording", json!({})));
        for (from, label, to) in [
            (write, "within", "ruling"),
            (write, "involves", actor),
            (write, "writes_to", shell),
            (write, "derived_from", source),
            (shell, "current_recording", write),
        ] {
            let mut args =
                json!({"expected_revision":rev,"from":ids[from],"edge_type":label,"to":ids[to]});
            if label == "involves" {
                args["metadata"] = json!({"role":"operator"});
            }
            c.ok("connect", args);
        }
    }
    let mut siv = node(c, &ids["siv"]);
    let goals = &mut siv["properties"]["objectives"];
    goals.as_array_mut().unwrap().reverse();
    goals[0]["retired"] = json!(true);
    c.ok(
        "update_properties",
        json!({"request_id":Uuid::new_v4(),"expected_revision":rev,
        "expected_fact_version":siv["fact_version"],"id":ids["siv"],
        "change":{"kind":"patch","path":"/objectives","value":siv["properties"]["objectives"]}}),
    );
    move_edge(c, rev, &ids["17"], "carried_by", &ids["siv"]);
    move_edge(c, rev, &ids["18"], "carried_by", &ids["orra"]);
}

struct Facts {
    nodes: BTreeMap<&'static str, Value>,
    links: Vec<Value>,
}

impl Facts {
    fn read(c: &mut Client, ids: &Ids) -> Self {
        let mut nodes = BTreeMap::new();
        let mut links = Vec::new();
        for (&key, id) in ids {
            nodes.insert(key, node(c, id));
            let page = c.ok("edges", json!({"id":id}));
            assert!(page["next_offset"].is_null());
            links.extend(
                page["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| e["from"] == *id)
                    .cloned(),
            );
        }
        // Read tokens are local; compare every persisted field, including timestamps.
        for row in nodes.values_mut().chain(&mut links) {
            row.as_object_mut().unwrap().remove("fact_version");
        }
        Self { nodes, links }
    }

    fn out(&self, from: &str, label: &str) -> Vec<&Value> {
        self.links
            .iter()
            .filter(|e| e["from"] == self.nodes[from]["id"] && e["edge_type"] == label)
            .collect()
    }

    fn one(&self, from: &str, label: &str, to: &str) -> bool {
        matches!(self.out(from,label).as_slice(), [e] if e["to"] == self.nodes[to]["id"])
    }

    fn correct_recordings(&self) -> bool {
        [("18", "siv", "pledge"), ("17", "orra", "ruling")]
            .into_iter()
            .all(|(shell, actor, source)| {
                ["a", "b"].into_iter().any(|write| {
                    self.one(shell, "current_recording", write)
                        && self.one(write, "writes_to", shell)
                        && self.one(write, "within", "ruling")
                        && self.one(write, "involves", actor)
                        && self.out(write, "involves")[0]["metadata"]["role"] == "operator"
                        && self.one(write, "derived_from", source)
                })
            })
    }

    fn check(&self, enriched: bool) {
        assert_eq!(self.out("ruling", "involves").len(), 4);
        if !enriched {
            assert!(!self.links.iter().any(|e| matches!(
                e["edge_type"].as_str(),
                Some("writes_to" | "derived_from" | "current_recording")
            )));
            return;
        }
        assert!(self.correct_recordings());
        for (shell, mark, carrier) in [("17", "cobalt 17", "siv"), ("18", "ochre 18", "orra")] {
            assert_eq!(self.nodes[shell]["name"], "Witness");
            assert_eq!(self.nodes[shell]["properties"]["mark"], mark);
            assert!(self.one(shell, "carried_by", carrier));
        }
        let goals = &self.nodes["siv"]["properties"]["objectives"];
        assert_eq!(goals[0]["id"], "proof");
        assert!(goals[0].get("progress").is_none());
        assert_eq!(goals[1]["progress"], 2);
        assert_eq!(self.out("siv", "targets")[0]["from_anchor"]["key"], "toll");
        let completed = self.out("ruling", "completes");
        assert_eq!(completed.len(), 2);
        for key in ["proof", "toll"] {
            assert!(
                completed
                    .iter()
                    .any(|e| e["to"] == self.nodes["siv"]["id"] && e["to_anchor"]["key"] == key)
            );
        }
        for (collection, label, field, answer) in [
            ("rumors", "adjudicates", "verdict", "refuted"),
            ("encounters", "scene_result", "result", "skipped"),
        ] {
            let results: Vec<_> = self.nodes["eel"]["properties"][collection]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| {
                    self.out("ruling", label)
                        .into_iter()
                        .find(|e| {
                            e["to"] == self.nodes["eel"]["id"]
                                && e["to_anchor"]["key"] == item["id"]
                        })
                        .map(|e| &e["metadata"][field])
                })
                .collect();
            assert_eq!(results, [Some(&json!(answer)), None]);
        }
        for (era, boundary, event) in [("reed", "ends", "pledge"), ("iron", "begins", "ruling")] {
            assert!(self.one(event, "during", era));
            assert!(
                self.out("chime", "marks_boundary")
                    .iter()
                    .any(|e| e["to"] == self.nodes[era]["id"]
                        && e["metadata"]["boundary"] == boundary)
            );
        }
        assert!(self.one("exception", "modifies_rule", "rule"));
        assert_eq!(
            self.nodes["exception"]["properties"]["scope"],
            json!(["place", "temporal"])
        );
        let scoped = |key: &str| {
            self.out("exception", "applies_to")
                .iter()
                .any(|e| e["to"] == self.nodes[key]["id"])
        };
        for place in ["eel", "flax"] {
            for era in ["reed", "iron"] {
                let rule = if scoped(place) && scoped(era) {
                    "exception"
                } else {
                    "rule"
                };
                assert_eq!(
                    self.nodes[rule]["properties"]["effect"],
                    if (place, era) == ("eel", "iron") {
                        "Hear only the latest promise."
                    } else {
                        "Hear three promises."
                    }
                );
            }
        }
    }
}
