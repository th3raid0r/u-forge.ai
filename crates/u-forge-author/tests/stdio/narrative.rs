use super::fact_edits::{edges, insert, node};
use super::*;
use uuid::Uuid;

fn exact(revision: &Value, edge: &Value) -> Value {
    json!({"request_id":Uuid::new_v4(),"expected_revision":revision,
        "expected_fact_version":edge["fact_version"], "from":edge["from"],"to":edge["to"],
        "edge_type":edge["edge_type"], "from_anchor":edge["from_anchor"],"to_anchor":edge["to_anchor"]})
}

#[test]
fn speech_is_not_the_source_fact() -> Result<()> {
    for cli in [false, true] {
        let tmp = tempdir()?;
        let root = tmp.path().join("yard");
        let (creator, rev) = proposal(&root)?;
        creator.finish();
        let launch = || Client::launch(&root, cli, None);
        let mut c = launch();
        let entrance = json!({"id":"entrance","fact":"Latch opens to the west bank."});
        let password = json!({"id":"password","fact":"Nine crows."});
        let mara = insert(
            &mut c,
            &rev,
            "actor",
            "Mara",
            json!({"role":"miller","kind":"hidden nature","secrets":[entrance,password]}),
        );
        let ivo = insert(&mut c, &rev, "actor", "Ivo", json!({}));
        let stranger = insert(&mut c, &rev, "actor", "Stranger", json!({}));
        let connect = json!({"from":mara,"to":ivo,"edge_type":"shared_with",
            "request_id":Uuid::new_v4(),"expected_revision":rev,
            "from_anchor":{"collection":"secrets","key":"entrance"},
            "metadata":{"message":"Look below.","when":"During the siege."}});
        assert_eq!(c.ok("connect", connect.clone())["replayed"], false);
        let before = edges(&mut c, &ivo);
        let mut edit = exact(&rev, &before[0]);
        for (payload, path) in [
            (json!({}), "metadata.message"),
            (json!({"message":42}), "metadata.message"),
            (json!({"message":"  "}), "metadata.message"),
            (
                json!({"message":"test","note":"unexpected"}),
                "metadata.note",
            ),
        ] {
            edit["metadata"] = payload;
            let err = c.reject("update_relationship", edit.clone(), "invalid_edge");
            assert!(err["message"].as_str().unwrap().contains(path), "{err}");
            assert_eq!(edges(&mut c, &mara), before);
        }
        let message = "Look beneath the mill’s third floorboard.";
        edit["metadata"] = json!({"message":message,"when":"During the siege."});
        let mut stale = edit.clone();
        stale["expected_revision"] = json!("stale");
        c.reject("update_relationship", stale, "stale_revision");
        assert_eq!(c.ok("update_relationship", edit.clone())["replayed"], false);
        c.reject("unlink", exact(&rev, &before[0]), "stale_fact");
        let mut swap = json!({"request_id":Uuid::new_v4(),"expected_revision":rev,
            "expected_fact_version":edges(&mut c,&ivo)[0]["fact_version"],"from":mara,
            "edge_type":"shared_with","from_anchor":connect["from_anchor"],"old_to":ivo,"new_to":stranger});
        c.reject("replace_relationship", swap.clone(), "review_required");
        swap["metadata"] = json!({"message":""});
        c.reject("replace_relationship", swap, "invalid_edge");
        assert_eq!(edges(&mut c, &stranger), json!([]));
        let reorder = json!({"request_id":Uuid::new_v4(),"expected_revision":rev,"id":mara,
            "expected_fact_version":node(&mut c,&mara)["fact_version"],
            "change":{"kind":"patch","path":"/secrets","value":[password,entrance]}});
        c.ok("update_properties", reorder);
        c.finish();

        let mut c = launch();
        for (tool, args) in [("connect", &connect), ("update_relationship", &edit)] {
            assert_eq!(c.ok(tool, args.clone())["replayed"], true);
            let mut changed = args.clone();
            changed["metadata"]["message"] = json!("other");
            c.reject(tool, changed, "request_conflict");
            let mut changed = args.clone();
            changed["from_anchor"]["key"] = json!("password");
            c.reject(tool, changed, "request_conflict");
        }
        let gm = edges(&mut c, &mara);
        assert_eq!(gm, edges(&mut c, &ivo));
        assert_eq!(gm[0]["metadata"], edit["metadata"]);
        assert_eq!(gm[0]["from_anchor"], connect["from_anchor"]);
        assert_eq!(
            node(&mut c, &mara)["properties"]["secrets"],
            json!([password, entrance])
        );
        let query = |c: &mut Client, id: &Value| {
            c.ok("viewpoint", json!({"viewpoint_id":id,"subject_id":mara}))
        };
        let heard = query(&mut c, &ivo);
        let speech = heard["records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["kind"] == "speech")
            .unwrap();
        assert_eq!(speech["sender"]["id"], mara);
        assert_eq!(speech["recipient"]["id"], ivo);
        assert_eq!(speech["message"], message);
        assert_eq!(speech["when"], "During the siege.");
        let public = query(&mut c, &stranger);
        assert!(public.to_string().contains("miller"));
        assert!(!public.to_string().contains("speech"));
        for context in [&heard, &public] {
            for hidden in [
                "secrets",
                "entrance",
                "Nine crows",
                "west bank",
                "hidden nature",
                "shared_with",
            ] {
                assert!(!context.to_string().contains(hidden), "{context}");
            }
        }
        let current = node(&mut c, &mara);
        c.ok(
            "update_properties",
            json!({"request_id":Uuid::new_v4(),"expected_revision":rev,"id":mara,
            "expected_fact_version":current["fact_version"],
            "change":{"kind":"patch","path":"/secrets/0/fact","value":"Another password."}}),
        );
        assert_eq!(query(&mut c, &ivo), heard);
        let mut sibling = connect;
        sibling["request_id"] = json!(Uuid::new_v4());
        sibling["from_anchor"]["key"] = json!("password");
        sibling["metadata"] = json!({"message":"Ask again tomorrow."});
        c.ok("connect", sibling);
        let unlink = exact(&rev, &gm[0]);
        c.ok("unlink", unlink.clone());
        c.finish();
        let mut c = launch();
        assert_eq!(c.ok("unlink", unlink)["replayed"], true);
        let left = edges(&mut c, &ivo);
        assert_eq!(left.as_array().unwrap().len(), 1);
        assert_eq!(left[0]["from_anchor"]["key"], "password");
        assert_eq!(node(&mut c, &mara)["properties"]["secrets"][1], entrance);
        assert!(!query(&mut c, &ivo).to_string().contains(message));
        assert_eq!(query(&mut c, &stranger), public);

        // A new audience is a new, explicitly reviewed account, never an
        // automatic transfer of what the first recipient heard.
        let mut reviewed = json!({"request_id":Uuid::new_v4(),"expected_revision":rev,
            "expected_fact_version":left[0]["fact_version"],"from":mara,"old_to":ivo,
            "new_to":stranger,"edge_type":"shared_with","from_anchor":left[0]["from_anchor"],
            "metadata":{"message":"Come back at dawn."}});
        c.ok("replace_relationship", reviewed.clone());
        assert_eq!(edges(&mut c, &ivo), json!([]));
        assert_eq!(
            edges(&mut c, &stranger)[0]["metadata"],
            reviewed["metadata"]
        );
        reviewed["metadata"]["message"] = json!("Something else");
        c.reject("replace_relationship", reviewed, "request_conflict");
        c.finish();
    }
    Ok(())
}

#[test]
fn plume_yard_parallel_completions_and_local_exception() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("plume");
    let (mut c, rev) = proposal(&root)?;
    let rua = insert(
        &mut c,
        &rev,
        "actor",
        "Rua",
        json!({"objectives":[
        {"id":"seal","aim":"Open the yard"},{"id":"gate","aim":"Open the yard"},
        {"id":"past","aim":"Old aim","retired":true},{"id":"third","aim":"Open the yard"}]}),
    );
    let muster = insert(&mut c, &rev, "event", "Shade muster", json!({}));
    let goal = |key: &str| json!({"collection":"objectives","key":key});
    let completion = |key: &str| {
        json!({"from":muster,"to":rua,"edge_type":"completes",
        "expected_revision":rev,"to_anchor":goal(key),"metadata":{"outcome":key}})
    };
    for key in ["seal", "gate"] {
        c.ok("connect", completion(key));
    }
    let both = edges(&mut c, &rua);
    assert_eq!(both, edges(&mut c, &muster));
    assert_eq!(both.as_array().unwrap().len(), 2);
    let old = &both[0];
    let sibling = &both[1];
    let mut swap = json!({"request_id":Uuid::new_v4(),"expected_revision":rev,"expected_fact_version":old["fact_version"],
        "from":muster,"old_to":rua,"new_to":rua,"edge_type":"completes","old_to_anchor":old["to_anchor"]});
    swap["new_to_anchor"] = sibling["to_anchor"].clone();
    c.reject("replace_relationship", swap.clone(), "duplicate_edge");
    for (anchor, why) in [
        (goal("past"), "retired anchor"),
        (goal("absent"), "Missing anchor"),
        (
            json!({"collection":"secrets","key":"seal"}),
            "endpoint pair",
        ),
    ] {
        swap["new_to_anchor"] = anchor;
        let err = c.reject("replace_relationship", swap.clone(), "invalid_edge");
        assert!(err["message"].as_str().unwrap().contains(why), "{err}");
        assert_eq!(edges(&mut c, &rua), both);
    }
    swap["new_to_anchor"] = goal("third");
    c.ok("replace_relationship", swap);
    let links = edges(&mut c, &muster);
    let rows = links.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.contains(sibling));
    assert!(
        rows.iter()
            .any(|e| e["to_anchor"] == goal("third") && e["metadata"] == old["metadata"])
    );

    let rule = insert(
        &mut c,
        &rev,
        "rule",
        "Ink Lift",
        json!({"kind":"ability","cost":"one wick","effect":"Two impressions",
        "source":{"publication":"Ash Tables","page":"16","section":"Prints"}}),
    );
    let original = node(&mut c, &rule);
    let local = insert(
        &mut c,
        &rev,
        "homebrew",
        "Clogged die",
        json!({"operation":"override","effect":"One impression","scope":["place","temporal"]}),
    );
    let yard = insert(&mut c, &rev, "place", "Plume Yard", json!({}));
    let era = insert(&mut c, &rev, "temporal", "Wheel", json!({}));
    for (label, to) in [
        ("modifies_rule", &rule),
        ("applies_to", &yard),
        ("applies_to", &era),
    ] {
        c.ok(
            "connect",
            json!({"expected_revision":rev,"from":local,"to":to,"edge_type":label}),
        );
    }
    let base = edges(&mut c, &rule);
    let mut change = exact(&rev, &base[0]);
    change["metadata"] = json!({"clause":"Only impression count changes"});
    c.ok("update_relationship", change);
    c.finish();
    let mut c = Client::start(&root);
    assert_eq!(edges(&mut c, &rua), links);
    assert_eq!(node(&mut c, &rule), original);
    assert_eq!(
        node(&mut c, &local)["properties"]["effect"],
        "One impression"
    );
    let scope = edges(&mut c, &local);
    assert_eq!(scope.as_array().unwrap().len(), 3);
    for id in [yard, era] {
        assert!(
            scope
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["edge_type"] == "applies_to" && e["to"] == id)
        );
    }
    assert_eq!(
        edges(&mut c, &rule)[0]["metadata"]["clause"],
        "Only impression count changes"
    );
    c.finish();
    Ok(())
}

#[test]
fn plume_yard_same_words_different_selectors() -> Result<()> {
    for swapped in [false, true] {
        let tmp = tempdir()?;
        let root = tmp.path().join("yard");
        let (mut c, rev) = proposal(&root)?;
        let yard = insert(
            &mut c,
            &rev,
            "place",
            "Plume Yard",
            json!({
                "encounters":[{"id":"k1","scene":"Flare"},{"id":"k2","scene":"Flare"},{"id":"k3","scene":"Flare"}],
                "rumors":[{"id":"k1","claim":"Vent"},{"id":"k2","claim":"Vent"},{"id":"k3","claim":"Vent"}]
            }),
        );
        let mut events = Vec::new();
        for second in [false, true] {
            let event = insert(&mut c, &rev, "event", "Shade muster", json!({}));
            for right in [false, true] {
                let key = if right ^ swapped { "k2" } else { "k1" };
                let occurred = right ^ second;
                for (label, collection, payload) in [
                    (
                        "scene_result",
                        "encounters",
                        json!({"result":if occurred {"occurred"} else {"skipped"}}),
                    ),
                    (
                        "evidence",
                        "rumors",
                        json!({"direction":if occurred {"against"} else {"for"}}),
                    ),
                ] {
                    c.ok(
                        "connect",
                        json!({"expected_revision":rev,"from":event,"to":yard,"edge_type":label,
                        "to_anchor":{"collection":collection,"key":key},"metadata":payload}),
                    );
                }
            }
            events.push(event);
        }
        c.ok(
            "connect",
            json!({"expected_revision":rev,"from":events[1],"to":yard,"edge_type":"adjudicates",
            "to_anchor":{"collection":"rumors","key":"k1"},"metadata":{"verdict":"mixed"}}),
        );
        c.finish();
        let mut c = Client::start(&root);
        let rows = edges(&mut c, &yard);
        let rows = rows.as_array().unwrap();
        assert_eq!(rows.len(), 9);
        assert!(!rows.iter().any(|e| e["to_anchor"]["key"] == "k3"));
        let ruling = rows
            .iter()
            .find(|e| e["edge_type"] == "adjudicates")
            .unwrap();
        assert_eq!(ruling["to_anchor"]["key"], "k1");
        assert_eq!(ruling["metadata"]["verdict"], "mixed");
        for (index, event) in events.iter().enumerate() {
            let answer = |label: &str, key: &str| {
                &rows
                    .iter()
                    .find(|e| {
                        e["from"] == *event
                            && e["edge_type"] == label
                            && e["to_anchor"]["key"] == key
                    })
                    .unwrap()["metadata"]
            };
            let first = (index == 0) != swapped;
            for (key, skip) in [("k1", first), ("k2", !first)] {
                assert_eq!(
                    answer("scene_result", key)["result"],
                    if skip { "skipped" } else { "occurred" }
                );
                assert_eq!(
                    answer("evidence", key)["direction"],
                    if skip { "for" } else { "against" }
                );
            }
        }
        c.finish();
    }
    Ok(())
}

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
    let person = insert(
        &mut client,
        &revision,
        "actor",
        "Rua",
        json!({"stats":[{"name":"speed","value":7}]}),
    );
    let group = insert(&mut client, &revision, "faction", "Union", json!({}));
    client.ok("connect",json!({"from":person,"to":group,"expected_revision":revision,"edge_type":"member_of","metadata":{"role":"scribe"}}));
    let saved = edges(&mut client, &person);
    let stale = exact(&revision, &saved[0]);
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
    client.reject("unlink", stale, "stale_revision");
    assert_eq!(edges(&mut client, &person), saved);
    let context = client.ok(
        "viewpoint",
        json!({"viewpoint_id":group,"subject_id":person}),
    );
    assert!(context.to_string().contains("speed"));
    assert!(!context.to_string().contains("scribe"));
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
