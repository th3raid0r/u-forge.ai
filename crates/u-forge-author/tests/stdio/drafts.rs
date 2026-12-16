use super::*;
use u_forge_core::schema::package::{Identity, load_chain};

impl Client {
    fn ok(&mut self, name: &str, args: Value) -> Value {
        self.call(name, args, false)
    }

    fn reject(&mut self, name: &str, args: Value, code: &str) -> Value {
        let error = self.call(name, args, true)["error"].clone();
        assert_eq!(error["code"], code, "{name}: {error}");
        error
    }

    fn edit(&mut self, draft: &mut Value, change: Value) {
        *draft = self.ok("edit_draft", json!({"draft":draft,"change":change}))["draft"].clone();
    }
}

fn approval(review: &Value) -> Value {
    json!({"draft":review["draft"],"preview":review["preview"]})
}

fn author(cli: bool) -> Result<(Value, Vec<Vec<u8>>)> {
    let tmp = tempdir()?;
    let root = tmp.path().join("scratch");
    let output = tmp.path().join("export");
    std::fs::create_dir(&output)?;
    drop(Workspace::initialize(
        &root,
        Initialize::Legacy {
            directory: "tests/fixtures/village".into(),
            ontology: "village".into(),
        },
    )?);
    let mut client = Client::launch(&root, cli, Some(&output));
    if !cli {
        let catalog = client.request("tools/list", json!({}));
        let tools = catalog["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 18);
        for tool in tools {
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
            for key in ["workspace", "path", "directory", "output"] {
                assert!(tool["inputSchema"]["properties"].get(key).is_none());
            }
        }
    }
    let old = client.ok("status", json!({}));
    let revision = &old["revision"];
    let start = json!({"expected_revision":revision,"version":2});
    let location = json!({"expected_revision":revision,"name":"Ford","object_type":"location","properties":{}});
    let to = client.ok("insert", location.clone())["committed"].clone();
    let npc =
        json!({"expected_revision":revision,"name":"Iva","object_type":"npc","properties":{}});
    let id = client.ok("insert", npc.clone())["committed"].clone();
    client.ok(
        "connect",
        json!({"from":id,"to":to,"edge_type":"lives_in","expected_revision":revision}),
    );
    let mut intent = json!({"expected_revision":revision,"name":"Ash","object_type":"npc","properties":{"on_duty":true}});
    let rejection = client.reject("insert", intent.clone(), "invalid_node");
    assert_eq!(rejection["fields"][0]["key"], "on_duty");

    // A declined, valid alternative v2 must not reserve the version.
    let mut draft = client.ok("start_draft", start.clone())["draft"].clone();
    client.edit(&mut draft,json!({"kind":"object","object":"guild","declaration":{"name":"add_guild","properties":{"seat":{"type":"string"}}}}));
    client.edit(&mut draft,json!({"kind":"relationship","object":"guild","field":"seat","declaration":{"edgeType":"based_in","targetType":"location"}}));
    let declined = client.ok("preview_draft", json!({"draft":draft}));
    client.ok("discard_draft", json!({"draft":draft}));
    client.reject("apply_draft", approval(&declined), "stale_draft");
    assert_eq!(client.ok("status", json!({})), old);
    assert_eq!(std::fs::read_dir(root.join("packages"))?.count(), 1);

    draft = client.ok("start_draft", start)["draft"].clone();
    // The edit succeeded, but the caller lost its reply.
    client.ok("edit_draft", json!({"draft":draft,"change":{"kind":"property","object":"npc","field":"on_duty","declaration":{"type":"boolean","required":true}}}));
    client.reject("inspect_draft", json!({"draft":draft}), "stale_draft");
    client.reject("discard_draft", json!({"draft":draft}), "stale_draft");
    let recovered = client.ok("inspect_draft", json!({}));
    assert_eq!(recovered["changed_types"], json!(["npc"]));
    draft = recovered["draft"].clone();
    let blocked = client.ok("preview_draft", json!({"draft":draft}));
    assert!(
        !blocked["report"]["steps"][0]["conflicts"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    client.reject("apply_draft", approval(&blocked), "blocked");
    let rules = |value: Value| json!({"kind":"rules","rules":[{"operation":"default_if_absent","object":"npc","field":"on_duty","value":value}]});
    client.edit(&mut draft, rules(json!("false")));
    let invalid = client.reject("validate_draft", json!({"draft":draft}), "invalid_draft");
    assert!(invalid["message"].as_str().unwrap().contains("npc.on_duty"));
    assert_eq!(invalid["fields"][0]["key"], "on_duty");
    assert_eq!(
        client.reject("preview_draft", json!({"draft":draft}), "invalid_draft"),
        invalid
    );
    client.edit(&mut draft, rules(json!(false)));
    let obsolete = client.ok("preview_draft", json!({"draft":draft}));
    client.edit(
        &mut draft,
        json!({"kind":"icon","object":"npc","key":"watch","points":[[0,255],[128,0],[255,255]]}),
    );
    client.reject("apply_draft", approval(&obsolete), "stale_draft");
    client.reject(
        "apply_draft",
        json!({"draft":draft,"preview":obsolete["preview"]}),
        "stale_preview",
    );
    #[cfg(unix)]
    {
        let redirected = client.ok("preview_draft", json!({"draft":draft}));
        let digest = redirected["report"]["target"]["sha256"].as_str().unwrap();
        let destination = root.join("packages").join(digest);
        std::os::unix::fs::symlink(&output, &destination)?;
        client.reject("apply_draft", approval(&redirected), "storage");
        assert_eq!(std::fs::read_dir(&output)?.count(), 0);
        std::fs::remove_file(destination)?;
    }
    let stale = client.ok("preview_draft", json!({"draft":draft}));
    let other = client.ok("insert", location)["committed"].clone();
    client.reject("apply_draft", approval(&stale), "stale_preview");
    assert_eq!(client.ok("status", json!({})), old);
    assert_eq!(client.ok("node", json!({"id":other}))["name"], "Ford");
    assert_eq!(client.ok("node", json!({"id":id}))["properties"], json!({}));
    assert_eq!(
        client.reject("insert", intent.clone(), "invalid_node"),
        rejection
    );
    assert_eq!(std::fs::read_dir(&output)?.count(), 0);

    // Review a *different* v2 after the stale transaction.
    client.edit(
        &mut draft,
        json!({"kind":"icon","object":"npc","key":"watch","points":[[0,0],[128,255],[255,0]]}),
    );
    let inspected = client.ok("inspect_draft", json!({"draft":draft}));
    assert_eq!(inspected["changed_types"], json!(["npc"]));
    let valid = client.ok("validate_draft", json!({"draft":draft}));
    let review = client.ok("preview_draft", json!({"draft":draft}));
    let report = &review["report"];
    assert_eq!(report["installed"], old["package"]);
    assert_eq!(report["target"], valid["target"]);
    assert_ne!(report["target"], stale["report"]["target"]);
    let mut affected = report["steps"][0]["nodes"].clone();
    assert_eq!(affected.as_array().unwrap().len(), 1);
    assert_eq!(affected[0]["id"], id);
    assert_eq!(affected[0]["after"], json!({"on_duty":false}));
    affected[0]["id"] = json!("original");
    assert_eq!(
        client.ok("apply_draft", approval(&review))["committed"],
        valid["target"]
    );
    let current = client.ok("status", json!({}));
    assert_eq!(current["package"], valid["target"]);
    let describe = client.ok("describe", json!({"object_type":"npc"}));
    assert_eq!(describe["icon"], "watch");
    assert_eq!(describe["required_in_properties"], json!(["on_duty"]));
    assert_eq!(
        client.ok("node", json!({"id":id}))["properties"]["on_duty"],
        false
    );
    assert_eq!(client.ok("edges", json!({"id":id}))["items"][0]["to"], to);
    client.reject("insert", intent.clone(), "stale_revision");
    let mut missing = npc.clone();
    missing["expected_revision"] = current["revision"].clone();
    assert_eq!(
        client.reject("insert", missing, "invalid_node")["fields"][0]["key"],
        "on_duty"
    );
    intent["expected_revision"] = current["revision"].clone();
    client.ok("insert", intent);
    client.reject(
        "export_release",
        json!({"expected_revision":revision}),
        "stale_revision",
    );
    let exported = client.ok(
        "export_release",
        json!({"expected_revision":current["revision"]}),
    );
    assert_eq!(exported["exported"], current["package"]);
    client.finish();
    assert_eq!(to_value(Workspace::open(&root)?.status()?)?, current);
    std::fs::remove_dir_all(&root)?;

    // A new process and populated v1, using only the exported bytes.
    let chain = load_chain(&output, "village", 2)?;
    let target: Identity = from_value(exported["exported"].clone())?;
    assert_eq!(chain[1].identity(), &target);
    let replay = tmp.path().join("replay");
    let baseline = Workspace::initialize(
        &replay,
        Initialize::Package {
            directory: output.clone(),
            target: chain[0].identity().clone(),
        },
    )?;
    let revision = baseline.status()?.revision;
    drop(baseline);
    let mut fresh = Client::launch(&replay, cli, Some(&output));
    let mut npc = npc;
    npc["expected_revision"] = json!(revision);
    let replay_id = fresh.ok("insert", npc)["committed"].clone();
    let start = fresh.ok(
        "start_draft",
        json!({"expected_revision":revision,"version":2,"exported_sha256":target.sha256}),
    );
    let preview = fresh.ok("preview_draft", json!({"draft":start["draft"]}));
    assert_eq!(preview["report"]["target"], json!(target));
    fresh.ok("apply_draft", approval(&preview));
    assert_eq!(
        fresh.ok("node", json!({"id":replay_id}))["properties"]["on_duty"],
        false
    );
    assert_eq!(fresh.ok("describe", json!({"object_type":"npc"})), describe);
    // A reopened content-addressed chain can itself become the base of v3.
    fresh.finish();
    let mut next = Client::launch(&replay, cli, Some(&output));
    let revision = next.ok("status", json!({}))["revision"].clone();
    let third = next.ok(
        "start_draft",
        json!({"expected_revision":revision,"version":3}),
    );
    let preview = next.ok("preview_draft", json!({"draft":third["draft"]}));
    assert_eq!(preview["report"]["installed"], json!(target));
    next.ok("apply_draft", approval(&preview));
    next.finish();
    assert_eq!(Workspace::open(&replay)?.status()?.package.version, 3);
    Ok((
        affected,
        chain
            .iter()
            .map(|release| release.render())
            .collect::<Result<_>>()?,
    ))
}

#[test]
fn same_draft_affected_facts_and_export_over_cli_and_mcp() -> Result<()> {
    assert_eq!(author(true)?, author(false)?);
    Ok(())
}
