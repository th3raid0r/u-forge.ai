use super::*;

fn design() -> Value {
    json!({"ontology":"sky-loom", "definitions":{
        "weaver":{"name":"add_weaver","properties":{
            "thread":{"type":"string","required":true},
            "station":{"type":"string","relationship":{"edgeType":"tends","targetType":"loom"}}
        }},
        "loom":{"name":"add_loom","properties":{}}
    }})
}

#[test]
fn validate_create_author_and_reopen_through_mcp() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("sky");
    let mut client = Client::create(&root);
    let catalog = client.request("tools/list", json!({}));
    let tools = catalog["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 21);
    for name in ["validate_world", "create_world"] {
        let schema = &tools.iter().find(|t| t["name"] == name).unwrap()["inputSchema"];
        assert_eq!(schema["additionalProperties"], false);
        for key in ["path", "workspace", "directory", "output"] {
            assert!(schema["properties"].get(key).is_none());
        }
    }
    client.reject("status", json!({}), "not_created");
    for bad in [
        json!({"ontology":"../other","definitions":design()["definitions"]}),
        json!({"ontology":"sky-loom","definitions":{}}),
    ] {
        client.reject("validate_world", bad, "invalid_ontology");
    }
    let package = client.ok("validate_world", design())["package"].clone();
    assert_eq!(package["ontology"], "sky-loom");
    assert_eq!(package["version"], 1);
    let create = json!({"sha256":package["sha256"]});
    let mut bad = design();
    bad["definitions"].as_object_mut().unwrap().remove("loom");
    let error = client.reject("validate_world", bad, "invalid_ontology");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("weaver.station") && message.contains("loom"),
        "{message}"
    );
    client.reject("create_world", create.clone(), "not_validated");
    assert_eq!(client.ok("validate_world", design())["package"], package);
    client.reject("create_world", json!({"sha256":"wrong"}), "not_validated");
    let other = tmp.path().join("other");
    let response = client.request(
        "tools/call",
        json!({"name":"create_world","arguments":{"sha256":package["sha256"],"path":other}}),
    );
    assert_eq!(response["result"]["isError"], true);
    assert!(!other.exists() && !root.exists());

    let created = client.ok("create_world", create.clone());
    assert_eq!(created["node_count"], 0);
    assert_eq!(created["edge_count"], 0);
    assert_eq!(created["package"], package);
    let status = client.ok("status", json!({}));
    assert_eq!(status["package"], package);
    assert_eq!(status["revision"], created["revision"]);
    assert_eq!(
        client.ok("types", json!({}))["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(
        client.ok("describe", json!({"object_type":"weaver"}))["required_in_properties"],
        json!(["thread"])
    );
    assert_eq!(
        client.ok("relationship", json!({"edge_type":"tends"}))["definition"]["allowed_source_types"],
        json!(["weaver"])
    );
    assert_eq!(
        client.ok(
            "targets",
            json!({"edge_type":"tends","source_type":"weaver"})
        )["items"],
        json!(["loom"])
    );
    let revision = &status["revision"];
    let insert = |object_type: &str, name: &str, properties: Value| json!({"expected_revision":revision,"object_type":object_type,"name":name,"properties":properties});
    let from =
        client.ok("insert", insert("weaver", "Kelo", json!({"thread":"fog"})))["committed"].clone();
    let to = client.ok("insert", insert("loom", "East Wind", json!({})))["committed"].clone();
    client.ok(
        "connect",
        json!({"expected_revision":revision,"from":from,"to":to,"edge_type":"tends"}),
    );
    client.reject("create_world", create, "already_created");
    client.finish();

    // A fresh creation request cannot overwrite the saved facts.
    let mut existing = Client::create(&root);
    existing.ok("validate_world", design());
    existing.reject(
        "create_world",
        json!({"sha256":package["sha256"]}),
        "destination_exists",
    );
    existing.reject("status", json!({}), "not_created");
    existing.finish();

    let mut reopened = Client::start(&root);
    assert_eq!(reopened.ok("status", json!({})), status);
    assert_eq!(
        reopened.ok("node", json!({"id":from}))["properties"]["thread"],
        "fog"
    );
    assert_eq!(reopened.ok("node", json!({"id":to}))["name"], "East Wind");
    let edge = &reopened.ok("edges", json!({"id":to}))["items"][0];
    assert_eq!(edge["from"], from);
    assert_eq!(edge["to"], to);
    assert_eq!(edge["edge_type"], "tends");
    reopened.finish();
    Ok(())
}

#[test]
fn creation_rejects_existing_empty_directory() -> Result<()> {
    let tmp = tempdir()?;
    let mut client = Client::create(tmp.path());
    let validated = client.ok("validate_world", design());
    client.reject(
        "create_world",
        json!({"sha256":validated["package"]["sha256"]}),
        "destination_exists",
    );
    client.finish();
    assert_eq!(std::fs::read_dir(tmp.path())?.count(), 0);
    Ok(())
}
