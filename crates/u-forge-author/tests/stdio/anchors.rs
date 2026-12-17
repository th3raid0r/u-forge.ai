use super::*;

fn world(root: &Path) -> (Client, Value) {
    let mut client = Client::create(root);
    let validated = client.ok("validate_world", json!({"ontology":"trial-coast","definitions":{
        "actor":{"name":"add_actor","properties":{
            "objectives":{"type":"array","items":{"type":"object","properties":{
                "id":{"type":"string","required":true},"progress":{"type":"number"},"retired":{"type":"boolean"}
            }}}
        },"anchors":{"objectives":{"key":"id","retired":"retired"}},
        "anchoredEdges":[
            {"edgeType":"targets","sourceCollection":"objectives","targetType":"place"},
            {"edgeType":"supports","sourceCollection":"objectives","targetType":"actor","targetCollection":"objectives"}
        ]},
        "event":{"name":"add_event","properties":{
            "subject":{"type":"string","relationship":{"edgeType":"completes","targetType":"actor"}}
        },"anchoredEdges":[{"edgeType":"completes","targetType":"actor","targetCollection":"objectives"}]},
        "place":{"name":"add_place","properties":{}}
    }}));
    let created = client.ok(
        "create_world",
        json!({"sha256":validated["package"]["sha256"]}),
    );
    (client, created["revision"].clone())
}

fn goal(key: &str) -> Value {
    json!({"collection":"objectives","key":key})
}

#[test]
fn discover_plain_and_anchored_pairs_independently() -> Result<()> {
    let tmp = tempdir()?;
    let (mut client, _) = world(&tmp.path().join("trial"));
    let item = json!({"object_type":"actor","collection":"objectives","key_field":"id","retired_field":"retired"});
    let plain = |kind: &str| json!({"object_type":kind,"collection":null,"key_field":null,"retired_field":null});
    for (label, source, target, plain_targets) in [
        ("targets", item.clone(), plain("place"), json!([])),
        ("completes", plain("event"), item, json!(["actor"])),
    ] {
        let rules = client.ok("relationship", json!({"edge_type":label}));
        assert_eq!(
            rules["anchored_pairs"],
            json!([{"source":source,"target":target}])
        );
        assert_eq!(
            rules["definition"]["anchor_only"] == true,
            label == "targets"
        );
        assert_eq!(
            client.ok(
                "targets",
                json!({"source_type":source["object_type"],"edge_type":label})
            )["items"],
            plain_targets
        );
    }
    client.finish();
    Ok(())
}

#[test]
fn both_selectors_are_part_of_the_guarded_key() -> Result<()> {
    let tmp = tempdir()?;
    let (mut client, rev) = world(&tmp.path().join("trial"));
    let props = json!({"objectives":[{"id":"first"},{"id":"second"}]});
    let from = insert(&mut client, &rev, "actor", "Siv", props.clone());
    let to = insert(&mut client, &rev, "actor", "Venn", props);
    for key in ["first", "second"] {
        let mut edge = link(&rev, &from, &to, "supports");
        edge["from_anchor"] = goal(key);
        edge["to_anchor"] = goal("first");
        client.ok("connect", edge);
    }
    let before = edges(&mut client, &from);
    let old = &before[0];
    let mut swap = json!({"request_id":Uuid::new_v4(),"expected_revision":rev,
        "expected_fact_version":old["fact_version"],"from":from,"edge_type":"supports",
        "old_to":to,"new_to":to,"from_anchor":old["from_anchor"],
        "old_to_anchor":old["to_anchor"],"new_to_anchor":goal("second")});
    let saved = client.ok("replace_relationship", swap.clone());
    assert_eq!(
        saved["committed"]["added"]["from_anchor"],
        old["from_anchor"]
    );
    swap["from_anchor"] = before[1]["from_anchor"].clone();
    client.reject("replace_relationship", swap, "request_conflict");
    let after = edges(&mut client, &to);
    assert_eq!(after.as_array().unwrap().len(), 2);
    assert!(after.as_array().unwrap().contains(&before[1]));
    assert!(
        after
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["from_anchor"] == old["from_anchor"] && e["to_anchor"] == goal("second"))
    );
    client.finish();
    Ok(())
}

fn completion(rows: &Value, selector: Value) -> &Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|e| e["edge_type"] == "completes" && e["to_anchor"] == selector)
        .unwrap()
}

#[test]
fn parallel_evidence_survives_reorder_reopen_and_exact_retarget() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("trial");
    let (mut client, rev) = world(&root);
    let mut goals = json!([{"id":"toll","progress":1},{"id":"seal","progress":0},{"id":"gate"},{"id":"past","retired":true}]);
    let actor = insert(
        &mut client,
        &rev,
        "actor",
        "Siv",
        json!({"objectives":goals}),
    );
    let other = insert(&mut client, &rev, "actor", "Venn", json!({}));
    let event = insert(&mut client, &rev, "event", "Hearing", json!({}));
    let place = insert(&mut client, &rev, "place", "Ford", json!({}));
    let mut target = link(&rev, &actor, &place, "targets");
    client.reject("connect", target.clone(), "invalid_edge");
    target["from_anchor"] = goal("toll");
    assert_eq!(
        client.ok("connect", target)["committed"]["from_anchor"],
        goal("toll")
    );
    let plain = link(&rev, &event, &actor, "completes");
    for selector in [
        goal("past"),
        goal("missing"),
        json!({"collection":"wrong","key":"seal"}),
    ] {
        let mut bad = plain.clone();
        bad["to_anchor"] = selector;
        client.reject("connect", bad, "invalid_edge");
    }
    assert_eq!(edges(&mut client, &event), json!([]));
    client.ok("connect", plain.clone());
    for key in ["toll", "seal"] {
        let mut evidence = plain.clone();
        evidence["to_anchor"] = goal(key);
        assert_eq!(
            client.ok("connect", evidence.clone())["committed"]["to_anchor"],
            goal(key)
        );
        client.reject("connect", evidence, "duplicate_edge");
    }
    let before = edges(&mut client, &event);
    assert_eq!(before.as_array().unwrap().len(), 3);
    let outgoing = edges(&mut client, &place);
    assert_eq!(outgoing[0]["from_anchor"], goal("toll"));
    let original = node(&mut client, &actor);
    assert_eq!(original["properties"]["objectives"], goals);
    goals.as_array_mut().unwrap().reverse();
    client.ok(
        "update_properties",
        json!({"request_id":Uuid::new_v4(),"expected_revision":rev,
        "expected_fact_version":original["fact_version"],"id":actor,
        "change":{"kind":"patch","path":"/objectives","value":goals}}),
    );
    client.finish();

    let mut client = Client::start(&root);
    assert_eq!(edges(&mut client, &event), before);
    assert_eq!(edges(&mut client, &place), outgoing);
    let incident = edges(&mut client, &actor);
    assert_eq!(incident.as_array().unwrap().len(), 4);
    for row in before
        .as_array()
        .unwrap()
        .iter()
        .chain(outgoing.as_array().unwrap())
    {
        assert!(incident.as_array().unwrap().contains(row));
    }
    let swap = json!({"request_id":Uuid::new_v4(),"expected_revision":rev,
        "expected_fact_version":completion(&before,goal("seal"))["fact_version"],
        "from":event,"edge_type":"completes","old_to":actor,"new_to":actor,
        "old_to_anchor":goal("seal"),"new_to_anchor":goal("gate")});
    for (field, value, code) in [
        ("expected_revision", json!("wrong"), "stale_revision"),
        ("expected_fact_version", json!("wrong"), "stale_fact"),
        ("old_to_anchor", goal("missing"), "stale_fact"),
        ("new_to_anchor", goal("seal"), "invalid_request"),
        ("new_to_anchor", goal("toll"), "duplicate_edge"),
        ("new_to_anchor", goal("past"), "invalid_edge"),
        ("new_to_anchor", goal("missing"), "invalid_edge"),
        (
            "new_to_anchor",
            json!({"collection":"wrong","key":"gate"}),
            "invalid_edge",
        ),
    ] {
        let mut bad = swap.clone();
        bad[field] = value;
        client.reject("replace_relationship", bad, code);
        assert_eq!(edges(&mut client, &actor), incident);
    }
    let mut receipt = client.ok("replace_relationship", swap.clone());
    assert_eq!(receipt["committed"]["removed"]["to_anchor"], goal("seal"));
    assert_eq!(receipt["committed"]["added"]["to_anchor"], goal("gate"));
    let after = edges(&mut client, &event);
    assert_eq!(after.as_array().unwrap().len(), 3);
    for selector in [Value::Null, goal("toll")] {
        assert_eq!(
            completion(&after, selector.clone()),
            completion(&before, selector)
        );
    }
    assert_eq!(completion(&after, goal("gate"))["to"], actor);
    client.finish();

    let mut client = Client::start(&root);
    receipt["replayed"] = json!(true);
    assert_eq!(client.ok("replace_relationship", swap.clone()), receipt);
    let mut changed = swap;
    changed["new_to_anchor"] = goal("different");
    client.reject("replace_relationship", changed.clone(), "request_conflict");
    changed["request_id"] = json!(Uuid::new_v4());
    client.reject("replace_relationship", changed, "stale_fact");
    assert_eq!(edges(&mut client, &event), after);
    let move_plain = json!({"request_id":Uuid::new_v4(),"expected_revision":rev,
        "expected_fact_version":completion(&after,Value::Null)["fact_version"],
        "from":event,"edge_type":"completes","old_to":actor,"new_to":other});
    client.ok("replace_relationship", move_plain.clone());
    let mut missing_plain = move_plain;
    missing_plain["request_id"] = json!(Uuid::new_v4());
    missing_plain["expected_fact_version"] =
        completion(&after, goal("gate"))["fact_version"].clone();
    client.reject("replace_relationship", missing_plain, "stale_fact");
    let moved = edges(&mut client, &event);
    assert_eq!(completion(&moved, Value::Null)["to"], other);
    for key in ["gate", "toll"] {
        assert_eq!(completion(&moved, goal(key)), completion(&after, goal(key)));
    }
    assert_eq!(node(&mut client, &actor)["properties"]["objectives"], goals);
    client.finish();
    Ok(())
}
