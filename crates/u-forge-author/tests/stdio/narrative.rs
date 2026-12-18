use super::*;

fn proposal(root: &Path) -> Result<(Client, Value)> {
    let mut definitions = serde_json::Map::new();
    for file in std::fs::read_dir("../../docs/drafts/sine-nomine/proposal/schemas")? {
        let schema: Value = serde_json::from_slice(&std::fs::read(file?.path())?)?;
        definitions.insert(schema["name"].as_str().unwrap().into(), schema);
    }
    assert_eq!(definitions.len(), 8);
    let mut client = Client::create(root);
    let package = client.ok(
        "validate_world",
        json!({"ontology":"yard","definitions":definitions}),
    );
    let created = client.ok(
        "create_world",
        json!({"sha256":package["package"]["sha256"]}),
    );
    Ok((client, created["revision"].clone()))
}

#[test]
fn discover_and_draft_narrative_declarations() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("scratch");
    let (mut client, revision) = proposal(&root)?;
    let actor = client.ok("describe", json!({"object_type":"actor"}));
    for direction in ["incoming_rules", "outgoing_rules"] {
        assert!(
            actor[direction]
                .as_array()
                .unwrap()
                .contains(&json!("shared_with"))
        );
    }
    let fields = &actor["definition"]["properties"];
    for (name, marker) in [
        ("role", "public"),
        ("kind", "private"),
        ("stats", "private"),
        ("secrets", "private"),
    ] {
        assert_eq!(fields[name]["visibility"], marker);
    }
    let speech = client.ok("relationship", json!({"edge_type":"shared_with"}));
    assert_eq!(speech["anchored_pairs"][0]["source"]["key_field"], "id");
    let rule = &speech["definition"]["rule"];
    assert_eq!(
        rule["endpoints"]["actor"],
        json!([{"sourceCollection":"secrets","targetType":"actor"}])
    );
    assert_eq!(rule["disclosure"]["message"], "message");
    assert_eq!(
        speech["definition"]["properties"]["message"]["validation"]["required"],
        true
    );
    assert_eq!(rule["visibility"], "private");
    assert_eq!(rule["inverseLabel"], "was told by");
    assert_eq!(rule["cardinality"], "many");
    assert_eq!(
        client.ok(
            "targets",
            json!({"source_type":"actor","edge_type":"shared_with"})
        )["items"],
        json!([])
    );
    client.finish();
    let mut client = Client::launch(&root, false, Some(tmp.path()));
    let mut draft = client.ok(
        "start_draft",
        json!({"expected_revision":revision,"version":2}),
    )["draft"]
        .clone();
    client.edit(
        &mut draft,
        json!({"kind":"visibility","object":"actor","field":"stats","visibility":"public"}),
    );
    client.edit(
        &mut draft,
        json!({"kind":"edge_rule","object":"actor","edge_type":"member_of","declaration":{
            "endpoints":[{"targetType":"faction"}],"visibility":"private","cardinality":"one",
            "properties":{"title":{"type":"string","required":true}}
        }}),
    );
    let review = client.ok("preview_draft", json!({"draft":draft}));
    client.reject(
        "apply_draft",
        json!({"draft":draft,"preview":review["preview"]}),
        "blocked",
    );
    client.edit(
        &mut draft,
        json!({"kind":"edge_rule","object":"actor","edge_type":"member_of","declaration":{
            "endpoints":[{"targetType":"faction"}],"visibility":"private",
            "properties":{"role":{"type":"string"},"since":{"type":"string"},"title":{"type":"string"}}
        }}),
    );
    let review = client.ok("preview_draft", json!({"draft":draft}));
    client.ok(
        "apply_draft",
        json!({"draft":draft,"preview":review["preview"]}),
    );
    let updated = client.ok("describe", json!({"object_type":"actor"}));
    let mut expected = actor;
    expected["definition"]["properties"]["stats"]["visibility"] = json!("public");
    assert_eq!(updated, expected);
    assert_eq!(
        client.ok("relationship", json!({"edge_type":"shared_with"})),
        speech
    );
    let membership = client.ok("relationship", json!({"edge_type":"member_of"}));
    assert!(membership["definition"]["properties"]["title"].is_object());
    assert_eq!(membership["definition"]["rule"]["visibility"], "private");
    assert_eq!(membership["definition"]["rule"]["cardinality"], "many");
    assert_eq!(
        membership["definition"]["rule"]["endpoints"]["actor"],
        json!([{"targetType":"faction"}])
    );
    client.finish();
    Ok(())
}
