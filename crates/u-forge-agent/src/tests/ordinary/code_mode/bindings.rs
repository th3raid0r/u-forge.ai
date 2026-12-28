use super::*;
use inventory::run_saved;

const SOURCE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../docs/examples/rank-actors.js"
));

fn defaults() -> Value {
    json!({
        "collection":"situations", "topic":"issue", "lifecycle":"status",
        "live":"live", "retired":"retired", "stance":"stance_toward"
    })
}

fn rank_actors(params: Value) -> crate::ScriptMacro {
    serde_json::from_value(json!({
        "name":"rankActors", "description":"Example GM ranking", "params":params, "code":SOURCE
    }))
    .unwrap()
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn preflight_requests_one_compatible_mapping_per_concept() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    let valid = run_saved(&graph, rank_actors(defaults())).await;
    assert_eq!(valid["preflight"], true, "{valid}");

    for (concept, value) in [
        ("collection", json!("tags")),
        ("collection", json!("threads")),
        ("topic", json!("missing")),
        ("lifecycle", json!("state")),
        ("retired", json!("live")),
        ("stance", json!("feels")),
        ("stance", json!("shared_with")),
        ("stance", json!(["stance_toward", "shared_with"])),
        ("live", Value::Null),
    ] {
        let mut params = defaults();
        params[concept] = value;
        let result = run_saved(&graph, rank_actors(params)).await;
        assert_eq!(result["concept"], concept, "{result}");
        assert_eq!(result["complete"], false);
        assert!(result["request"].as_str().unwrap().contains(concept));
        assert!(result.get("top").is_none());
    }
    Ok(())
}
