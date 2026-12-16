use anyhow::Result;
use serde_json::json;
use u_forge_core::schema::package::{Candidate, Origin, Release, Rule};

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
    other.definitions.remove("cloth");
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
