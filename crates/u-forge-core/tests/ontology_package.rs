use anyhow::Result;
use serde_json::json;
use std::{fs, path::Path, process::Command};
use u_forge_core::schema::package::{Candidate, Origin, Release, Rule};
use u_forge_core::schema::{SchemaIngestion, package::load_chain};

fn initial() -> Result<Release> {
    let mut candidate = Candidate::initial("loom");
    candidate.definitions.insert("thread".into(), json!({
        "name":"add_thread", "description":"Fiber", "additionalProperties":false,
        "properties":{
            "shade":{"type":"string", "enum":["red","blue"]},
            "weave":{"type":"string", "relationship":{"edgeType":"joins","targetType":"cloth","description":"Warp"}},
            "knots":{"type":"array","items":{"type":"object","properties":{
                "size":{"type":"number","required":true,"validation":{"min_value":1}}
            }}}
        }
    }));
    candidate.definitions.insert("cloth".into(), json!({
        "name":"cloth", "properties":{
            "trim":{"type":"string", "relationship":{"edgeType":"joins","targetType":"thread","description":"Hem"}}
        }
    }));
    candidate.validate(None)
}

fn edit(root: &Release) -> Result<Candidate> {
    let mut draft = root.successor()?;
    let fields = draft.definitions.get_mut("thread").unwrap()["properties"]
        .as_object_mut()
        .unwrap();
    let old = fields.remove("shade").unwrap();
    fields.insert("color".into(), old);
    fields.insert(
        "count".into(),
        json!({"type":"number","required":true,"validation":{"min_value":0}}),
    );
    let Origin::Upgrade { rules, .. } = &mut draft.origin else {
        unreachable!()
    };
    rules.push(Rule::Rename {
        object: "thread".into(),
        from: "shade".into(),
        to: "color".into(),
    });
    rules.push(Rule::DefaultIfAbsent {
        object: "thread".into(),
        field: "count".into(),
        value: json!(0),
    });
    draft.assets.icons.insert("cloth".into(), "fold".into());
    draft
        .assets
        .polygons
        .insert("fold".into(), vec![[0, 0], [255, 0], [0, 255]]);
    Ok(draft)
}

#[test]
fn fresh_process_round_trip() -> Result<()> {
    const CHILD: &str = "UFORGE_PACKAGE_ROUND_TRIP_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let exported = Path::new("copy");
        fs::create_dir(exported)?;
        for id in ["loom", "harbor"] {
            let chain = load_chain(Path::new("."), id, 2)?;
            for release in &chain {
                release.publish(exported)?;
            }
            let edited = &chain[1];
            if id == "loom" {
                let source = edited.source();
                assert_eq!(
                    source.assets.polygons[&source.assets.icons["cloth"]][1],
                    [255, 0]
                );
                assert_eq!(
                    source.definitions["thread"]["properties"]["color"]["enum"],
                    json!(["red", "blue"])
                );
                assert_eq!(
                    source.definitions["thread"]["properties"]["weave"]["relationship"]["description"],
                    "Warp"
                );
                assert_eq!(
                    source.definitions["cloth"]["properties"]["trim"]["relationship"]["description"],
                    "Hem"
                );
                assert_eq!(
                    edited.definition().edge_types["joins"].allowed_source_types,
                    ["cloth", "thread"]
                );
                assert!(
                    matches!(&source.origin, Origin::Upgrade { rules, .. } if matches!(&rules[1], Rule::DefaultIfAbsent {value, ..} if value == &json!(0)))
                );
            } else {
                assert_eq!(
                    edited.definition().object_types["boat"].description,
                    "Edited locally"
                );
            }
        }
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let legacy = dir.path().join("loose");
    fs::create_dir(&legacy)?;
    fs::write(
        legacy.join("boat.schema.json"),
        r#"{"name":"add_boat","properties":{"name":{"type":"string","required":true}}}"#,
    )?;
    let baseline = Candidate::legacy("harbor", &legacy)?;
    let mut installed =
        SchemaIngestion::load_schemas_from_directory(&legacy, "imported_schemas", "arbitrary")?;
    assert!(baseline.matches_legacy(&installed));
    installed.object_types.remove("boat");
    assert!(!baseline.matches_legacy(&installed));
    let mut changed = baseline.successor()?;
    changed.definitions.get_mut("boat").unwrap()["description"] = json!("Edited locally");
    let root = initial()?;
    let releases = [
        &root,
        &edit(&root)?.validate(Some(&root))?,
        &baseline,
        &changed.validate(Some(&baseline))?,
    ];
    for release in releases {
        release.publish(dir.path())?;
    }
    let status = Command::new(std::env::current_exe()?)
        .env_clear()
        .env(CHILD, "1")
        .current_dir(dir.path())
        .args(["--exact", "fresh_process_round_trip"])
        .status()?;
    assert!(status.success());
    for release in releases {
        let id = release.identity();
        let copy = dir.path().join("copy");
        let loaded = load_chain(&copy, &id.ontology, id.version)?.pop().unwrap();
        assert_eq!(loaded.identity(), id);
        assert_eq!(
            loaded.definition().object_types,
            release.definition().object_types
        );
        assert_eq!(
            loaded.definition().edge_types,
            release.definition().edge_types
        );
        assert_eq!(fs::read(release.publish(&copy)?)?, release.render()?);
    }
    Ok(())
}

#[test]
fn store_is_append_only_and_fails_closed() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let dir = dir.path();
    let root = initial()?;
    let next = edit(&root)?.validate(Some(&root))?;
    assert!(next.publish(dir).is_err());
    assert_eq!(fs::read_dir(dir)?.count(), 0);
    let file = root.publish(dir)?;
    let mut conflict = root.source().clone();
    conflict.definitions.get_mut("thread").unwrap()["description"] = json!("Other");
    let conflict = conflict.validate(None)?;
    assert!(
        conflict
            .publish(dir)
            .unwrap_err()
            .to_string()
            .contains("Conflicting")
    );
    assert_eq!(fs::read(&file)?, root.render()?);
    let head = next.publish(dir)?;
    assert_eq!(next.publish(dir)?, head);
    assert_eq!(fs::read_dir(dir)?.count(), 2);
    fs::write(&file, conflict.render()?)?;
    assert!(format!("{:#}", load_chain(dir, "loom", 2).unwrap_err()).contains("predecessor"));
    fs::write(&file, root.render()?)?;
    for (key, value, diagnostic) in [
        ("format", json!(42), "Unsupported ontology package format"),
        ("definitions", json!({}), "no definitions"),
        ("origin", json!("initial"), "Root release must be version 1"),
        ("assets", json!({"icons": {}, "polygons": {}}), "SHA-256"),
    ] {
        let mut corrupt: serde_json::Value = serde_json::from_slice(&next.render()?)?;
        corrupt["release"][key] = value;
        fs::write(&head, serde_json::to_vec(&corrupt)?)?;
        let message = format!("{:#}", load_chain(dir, "loom", 2).unwrap_err());
        assert!(message.contains(diagnostic), "{message}");
    }
    fs::write(&head, next.render()?)?;
    fs::remove_file(file)?;
    assert!(load_chain(dir, "loom", 2).is_err());
    assert!(load_chain(dir, "../loom", 1).is_err());
    Ok(())
}

#[test]
fn both_legacy_readers_reject_duplicate_properties() -> Result<()> {
    let loose = tempfile::tempdir()?;
    fs::write(
        loose.path().join("town.json"),
        r#"{"name":"add_town","properties":{"population":{"type":"number","required":true}},"properties":{}}"#,
    )?;
    for error in [
        SchemaIngestion::load_schemas_from_directory(loose.path(), "loom", "1").unwrap_err(),
        Candidate::legacy("loom", loose.path()).unwrap_err(),
    ] {
        assert!(format!("{error:#}").contains("duplicate field `properties`"));
    }
    Ok(())
}

#[test]
fn reject_ambiguous_sources_and_rule_destinations() -> Result<()> {
    let loose = tempfile::tempdir()?;
    for name in ["thread", "add_thread"] {
        fs::write(
            loose.path().join(format!("{name}.schema.json")),
            json!({"name":name, "properties":{}}).to_string(),
        )?;
    }
    let error = Candidate::legacy("loom", loose.path()).unwrap_err();
    assert!(format!("{error:#}").contains("Duplicate object type 'thread'"));

    let root = initial()?;
    let mut missing = root.source().clone();
    missing.definitions.remove("cloth");
    assert!(
        format!("{:#}", missing.validate(None).unwrap_err())
            .contains("Unknown relationship target 'cloth'")
    );
    let mut draft = edit(&root)?;
    let Origin::Upgrade { rules, .. } = &mut draft.origin else {
        unreachable!()
    };
    rules.push(Rule::DefaultIfAbsent {
        object: "thread".into(),
        field: "color".into(),
        value: json!("red"),
    });
    assert!(
        draft
            .validate(Some(&root))
            .unwrap_err()
            .to_string()
            .contains("repeated target thread.color")
    );
    Ok(())
}

#[test]
fn candidate_checks_exact_base_rules_and_assets() -> Result<()> {
    let root = initial()?;
    let draft = edit(&root)?;
    let release = draft.clone().validate(Some(&root))?;
    assert!(
        release.definition().object_types["thread"]
            .required_properties
            .contains(&"count".into())
    );
    assert!(draft.clone().validate(None).is_err());
    let mut other = root.source().clone();
    other.definitions.get_mut("cloth").unwrap()["description"] = json!("Different");
    let other = other.validate(None)?;
    assert!(
        draft
            .clone()
            .validate(Some(&other))
            .unwrap_err()
            .to_string()
            .contains("predecessor")
    );
    for bad in [json!("0"), json!(-1), json!(null), json!(false)] {
        let mut invalid = draft.clone();
        let Origin::Upgrade { rules, .. } = &mut invalid.origin else {
            unreachable!()
        };
        let Rule::DefaultIfAbsent { value, .. } = &mut rules[1] else {
            unreachable!()
        };
        *value = bad;
        assert!(
            invalid
                .validate(Some(&root))
                .unwrap_err()
                .to_string()
                .contains("thread.count")
        );
    }
    let mut invalid = draft.clone();
    invalid.assets.polygons.clear();
    assert!(
        invalid
            .validate(Some(&root))
            .unwrap_err()
            .to_string()
            .contains("fold")
    );
    let mut invalid = draft;
    invalid.version += 1;
    assert!(invalid.validate(Some(&root)).is_err());
    Ok(())
}
