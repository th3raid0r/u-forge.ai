#[path = "anchors.rs"]
mod anchors;
use super::*;
use u_forge_core::EdgeEdit;
use uuid::Uuid;

fn campaign(root: &Path) -> (Client, Value) {
    let mut client = Client::create(root);
    let validated = client.ok(
        "validate_world",
        json!({"ontology":"trial-coast","definitions":{
            "actor":{"name":"add_actor","properties":{
                "status":{"type":"string"},
                "objectives":{"type":"array","required":true,"items":{"type":"object","properties":{
                    "aim":{"type":"string","required":true},
                    "progress":{"type":"number","validation":{"min_value":0}},
                    "threshold":{"type":"number"}
                }}}
            }},
            "asset":{"name":"add_asset","properties":{
                "carrier":{"type":"string","relationship":{"edgeType":"carried_by","targetType":"actor","idField":{"cardinality":"many","inverseLabel":"carries"}}},
                "owner":{"type":"string","relationship":{"edgeType":"owned_by","targetType":"actor"}}
            }},
            "event":{"name":"add_event","properties":{
                "record":{"type":"string","required":true},
                "participants":{"type":"string","relationship":{"edgeType":"participants","targetType":"actor"}},
                "evidence":{"type":"string","relationship":{"edgeType":"involved_assets","targetType":"asset"}}
            }}
        }}),
    );
    let created = client.ok(
        "create_world",
        json!({"sha256":validated["package"]["sha256"]}),
    );
    (client, created["revision"].clone())
}

pub(super) fn insert(
    client: &mut Client,
    rev: &Value,
    kind: &str,
    name: &str,
    properties: Value,
) -> Value {
    client.ok(
        "insert",
        json!({"expected_revision":rev,"object_type":kind,"name":name,"properties":properties}),
    )["committed"]
        .clone()
}

fn link(rev: &Value, from: &Value, to: &Value, label: &str) -> Value {
    json!({"expected_revision":rev,"from":from,"to":to,"edge_type":label})
}

pub(super) fn node(client: &mut Client, id: &Value) -> Value {
    client.ok("node", json!({"id":id}))
}

pub(super) fn edges(client: &mut Client, id: &Value) -> Value {
    client.ok("edges", json!({"id":id}))["items"].clone()
}

#[test]
fn nested_progress_is_guarded_and_replay_does_not_overwrite_new_facts() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("trial");
    let (mut client, revision) = campaign(&root);
    let actor = insert(
        &mut client,
        &revision,
        "actor",
        "Siv",
        json!({
            "status":"at the harbor",
            "objectives":[{"aim":"document the voyage","progress":1,"threshold":2},{"aim":"return the shell"}]
        }),
    );
    let departure = insert(
        &mut client,
        &revision,
        "event",
        "Departure",
        json!({"record":"Siv had one of two proofs."}),
    );
    let hearing = insert(
        &mut client,
        &revision,
        "event",
        "Hearing",
        json!({"record":"Siv presented the second proof."}),
    );
    for event in [&departure, &hearing] {
        client.ok("connect", link(&revision, event, &actor, "participants"));
    }
    let history = edges(&mut client, &actor);
    let before = node(&mut client, &actor);
    let patch = json!({"request_id":Uuid::new_v4(),"expected_revision":revision,
        "id":actor,"expected_fact_version":before["fact_version"],
        "change":{"kind":"patch","path":"/objectives/0/progress","value":2}});
    let mut bad = patch.clone();
    bad["expected_revision"] = json!("wrong");
    client.reject("update_properties", bad, "stale_revision");
    let mut malformed = patch.clone();
    for path in ["", "/objectives/0/progress~2", "/objectives/2/progress"] {
        malformed["change"]["path"] = json!(path);
        client.reject("update_properties", malformed.clone(), "invalid_patch");
    }
    malformed["change"] = json!({"kind":"patch","path":"/objectives/0/progress","value":"2"});
    let error = client.reject("update_properties", malformed, "invalid_node");
    assert!(error["fields"].as_array().is_some_and(|v| !v.is_empty()));
    assert_eq!(node(&mut client, &actor), before);
    let saved = client.ok("update_properties", patch.clone());
    assert_eq!(
        saved,
        json!({"request_id":patch["request_id"],"committed":actor,"replayed":false})
    );
    let after = node(&mut client, &actor);
    let mut properties = before["properties"].clone();
    properties["objectives"][0]["progress"] = json!(2);
    assert_eq!(after["properties"], properties);
    assert_ne!(after["fact_version"], before["fact_version"]);
    for key in ["id", "name", "object_type", "schema_name", "created_at"] {
        assert_eq!(after[key], before[key], "{key}");
    }
    // An edit outside objectives must also invalidate a token for the next patch.
    let change_status = json!({"request_id":Uuid::new_v4(),"expected_revision":revision,
        "id":actor,"expected_fact_version":after["fact_version"],
        "change":{"kind":"patch","path":"/status","value":"returned"}});
    client.ok("update_properties", change_status);
    let current = node(&mut client, &actor);
    let stale = json!({"request_id":Uuid::new_v4(),"expected_revision":revision,
        "id":actor,"expected_fact_version":after["fact_version"],
        "change":{"kind":"patch","path":"/objectives/0/progress","value":3}});
    client.reject("update_properties", stale, "stale_fact");

    // Replace is explicit: omitting status removes it; omitting required objectives fails.
    let mut replace = json!({"request_id":Uuid::new_v4(),"expected_revision":revision,
        "id":actor,"expected_fact_version":current["fact_version"],
        "change":{"kind":"replace","properties":{}}});
    client.reject("update_properties", replace.clone(), "invalid_node");
    assert_eq!(node(&mut client, &actor), current);
    replace["change"]["properties"] = json!({"objectives":properties["objectives"]});
    client.ok("update_properties", replace.clone());
    let latest = node(&mut client, &actor);
    assert_eq!(latest["properties"], replace["change"]["properties"]);
    client.ok("refresh_search", json!({}));
    client.finish();

    let mut reopened = Client::start(&root);
    let replay = reopened.ok("update_properties", patch.clone());
    assert_eq!(
        replay,
        json!({"request_id":saved["request_id"],"committed":saved["committed"],"replayed":true})
    );
    let mut different = patch.clone();
    different["change"]["value"] = json!(3);
    reopened.reject("update_properties", different, "request_conflict");
    let mut different_guard = patch;
    different_guard["expected_fact_version"] = latest["fact_version"].clone();
    reopened.reject("update_properties", different_guard, "request_conflict");
    assert_eq!(node(&mut reopened, &actor), latest);
    assert_eq!(edges(&mut reopened, &actor), history);
    assert_eq!(
        node(&mut reopened, &departure)["properties"]["record"],
        "Siv had one of two proofs."
    );
    assert_eq!(
        node(&mut reopened, &hearing)["properties"]["record"],
        "Siv presented the second proof."
    );
    assert_eq!(
        reopened.ok("search_status", json!({}))["projection_pending"],
        false
    );
    assert_eq!(
        reopened.ok("find", json!({"name":"Siv"}))["outcome"],
        "unique"
    );
    reopened.finish();
    Ok(())
}

#[test]
fn carrier_swap_is_atomic_and_does_not_rewrite_other_relationships() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("trial");
    let (mut client, revision) = campaign(&root);
    let asset = insert(&mut client, &revision, "asset", "Shell", json!({}));
    let other_asset = insert(&mut client, &revision, "asset", "Basket", json!({}));
    let hearing = insert(
        &mut client,
        &revision,
        "event",
        "Hearing",
        json!({"record":"Siv used the shell."}),
    );
    let actor = |client: &mut Client, name| {
        insert(client, &revision, "actor", name, json!({"objectives":[]}))
    };
    let old = actor(&mut client, "Siv");
    let new = actor(&mut client, "Orra");
    let companion = actor(&mut client, "Venn");
    for (from, to, label) in [
        (&asset, &old, "carried_by"),
        (&asset, &companion, "carried_by"),
        (&other_asset, &old, "carried_by"),
        (&asset, &old, "owned_by"),
        (&hearing, &asset, "involved_assets"),
        (&hearing, &old, "participants"),
    ] {
        client.ok("connect", link(&revision, from, to, label));
    }
    let history = edges(&mut client, &hearing);
    let asset_node = node(&mut client, &asset);
    let other_asset_links = edges(&mut client, &other_asset);
    let before = edges(&mut client, &asset);
    let find_old = |links: &Value| -> Value {
        links
            .as_array()
            .unwrap()
            .iter()
            .find(|edge| edge["edge_type"] == "carried_by" && edge["to"] == old)
            .unwrap()
            .clone()
    };
    let mut swap = json!({"request_id":Uuid::new_v4(),"expected_revision":revision,
        "from":asset,"old_to":old,"new_to":new,"edge_type":"carried_by",
        "expected_fact_version":find_old(&before)["fact_version"]});
    for (target, code) in [
        (&asset, "invalid_edge"),
        (&companion, "duplicate_edge"),
        (&old, "invalid_request"),
    ] {
        let mut bad = swap.clone();
        bad["new_to"] = target.clone();
        client.reject("replace_relationship", bad, code);
        assert_eq!(edges(&mut client, &asset), before);
    }
    // Change the row without changing its directed key or the ontology revision.
    let graph = KnowledgeGraph::new(&root)?;
    let source = from_value(asset.clone())?;
    let target = from_value(old.clone())?;
    let old_row = graph
        .get_relationships(source)?
        .into_iter()
        .find(|e| e.to == target && e.edge_type.as_str() == "carried_by")
        .unwrap();
    let mut edit = graph.begin_patch(source)?;
    edit.edges.push(EdgeEdit::Put(old_row.with_weight(0.5)));
    graph.commit_edit(&edit, &CancellationToken::new())?;
    let fresh = edges(&mut client, &asset);
    client.reject("replace_relationship", swap.clone(), "stale_fact");
    assert_eq!(edges(&mut client, &asset), fresh);
    swap["expected_fact_version"] = find_old(&fresh)["fact_version"].clone();
    let saved = client.ok("replace_relationship", swap.clone());
    // The pre-anchor receipt hashed exactly these seven fields. A new
    // serializer adding null selectors would conflict with that intent.
    let legacy = graph.explicit_mutation_request(
        from_value(swap["request_id"].clone())?,
        "replace_relationship",
        &swap,
    )?;
    assert!(graph.lookup_mutation(&legacy)?.is_some());
    assert_eq!(
        saved,
        json!({"request_id":swap["request_id"],"replayed":false,"committed":{
            "removed":{"from":asset,"to":old,"edge_type":"carried_by"},
            "added":{"from":asset,"to":new,"edge_type":"carried_by"}
        }})
    );
    let current = edges(&mut client, &asset);
    let current = current.as_array().unwrap();
    assert_eq!(current.len(), fresh.as_array().unwrap().len());
    let removed = find_old(&fresh);
    assert!(!current.contains(&removed));
    assert!(
        !current
            .iter()
            .any(|e| e["edge_type"] == "carried_by" && e["to"] == old)
    );
    assert!(current.iter().any(|e| e["edge_type"] == "carried_by"
        && e["to"] == new
        && e["weight"].as_f64() == Some(1.0)));
    for retained in fresh.as_array().unwrap().iter().filter(|e| **e != removed) {
        assert!(
            current.contains(retained),
            "Changed unrelated edge: {retained}"
        );
    }
    assert_eq!(node(&mut client, &asset), asset_node);
    assert_eq!(edges(&mut client, &hearing), history);
    client.ok("refresh_search", json!({}));
    client.finish();

    let mut reopened = Client::start(&root);
    let mut replay = saved;
    replay["replayed"] = json!(true);
    assert_eq!(reopened.ok("replace_relationship", swap.clone()), replay);
    // Reusing a committed ID across edit tools also conflicts, even with valid guards.
    let cross_tool = json!({"request_id":swap["request_id"],"expected_revision":revision,
        "id":new,"expected_fact_version":node(&mut reopened, &new)["fact_version"],
        "change":{"kind":"replace","properties":{"objectives":[],"status":"here"}}});
    reopened.reject("update_properties", cross_tool, "request_conflict");
    let mut different = swap.clone();
    different["new_to"] = companion;
    reopened.reject("replace_relationship", different, "request_conflict");
    swap["request_id"] = json!(Uuid::new_v4());
    reopened.reject("replace_relationship", swap, "stale_fact");
    assert_eq!(edges(&mut reopened, &asset), json!(current));
    assert_eq!(edges(&mut reopened, &other_asset), other_asset_links);
    assert_eq!(edges(&mut reopened, &hearing), history);
    assert_eq!(
        reopened.ok("search_status", json!({}))["projection_pending"],
        false
    );
    reopened.finish();
    Ok(())
}

#[test]
fn replacement_of_a_single_link_checks_final_cardinality() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("trial");
    drop(harbor(&root)?);
    let mut client = Client::start(&root);
    let rev = client.ok("status", json!({}))["revision"].clone();
    let ship = insert(&mut client, &rev, "ship", "Wren", json!({"crew":3}));
    let bay = insert(&mut client, &rev, "port", "Bay", json!({}));
    let lake = insert(&mut client, &rev, "port", "Lake", json!({}));
    client.ok("connect", link(&rev, &ship, &bay, "visits"));
    client.reject(
        "connect",
        link(&rev, &ship, &lake, "visits"),
        "invalid_edge",
    );
    let old_link = edges(&mut client, &ship)[0].clone();
    let swap = json!({"expected_revision":rev,"request_id":Uuid::new_v4(),
        "expected_fact_version":old_link["fact_version"],"from":ship,"old_to":bay,"new_to":lake,"edge_type":"visits"});
    let mut receipt = client.ok("replace_relationship", swap.clone());
    assert_eq!(edges(&mut client, &bay), json!([]));
    let updated = edges(&mut client, &ship);
    assert_eq!(updated, edges(&mut client, &lake));
    assert_eq!(updated[0]["to"], lake);
    client.finish();

    let graph = KnowledgeGraph::new(&root)?;
    let packages = root.join("packages");
    let base = graph.installed_release(&packages)?.unwrap();
    let mut draft = base.successor()?;
    draft.definitions.get_mut("ship").unwrap()["properties"]["flag"] = json!({"type":"string"});
    let next = draft.validate(Some(&base))?;
    next.publish(&packages)?;
    let preview = graph.preview_migration(&packages, next.identity(), None)?;
    graph.apply_migration(&preview, &CancellationToken::new())?;

    let mut reopened = Client::start(&root);
    assert_ne!(reopened.ok("status", json!({}))["revision"], rev);
    receipt["replayed"] = json!(true);
    assert_eq!(reopened.ok("replace_relationship", swap.clone()), receipt);
    let mut new_request = swap;
    new_request["request_id"] = json!(Uuid::new_v4());
    reopened.reject("replace_relationship", new_request, "stale_revision");
    assert_eq!(edges(&mut reopened, &ship), updated);
    reopened.finish();
    Ok(())
}
