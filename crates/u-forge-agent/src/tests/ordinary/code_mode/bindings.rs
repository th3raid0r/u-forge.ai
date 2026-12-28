use super::*;
use inventory::run_saved;

const SOURCE: &str = include_str!("../../../../../../docs/examples/rank-actors.js");
const SITUATIONS: &str = include_str!("../../../../../../docs/examples/situations.json");
const THREADS: &str = include_str!("../../../../../../docs/examples/threads.json");

fn defaults() -> Value {
    serde_json::from_str(SITUATIONS).unwrap()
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
    assert_eq!(valid["complete"], true, "{valid}");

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

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn saved_bindings_transfer_the_same_unseeded_top_five() -> anyhow::Result<()> {
    let original = json!([
        {"issue":"Blackout","status":"live"},
        {"issue":"Old alarm","status":"retired"}
    ]);
    let renamed = json!([
        {"subject":"Blackout","state":"open"},
        {"subject":"Old alarm","state":"closed"}
    ]);
    let mut script = rank_actors(defaults());
    for (renamed, pressures, params) in [(false, original, SITUATIONS), (true, renamed, THREADS)] {
        let dir = TempDir::new()?;
        let graph = Arc::new(discovery::with_pressures(dir.path(), renamed, pressures)?);
        // Round-trip the saved library JSON. Change only the defaults; no run inputs.
        script.params = serde_json::from_str(params)?;
        let saved = serde_json::to_string(&[&script])?;
        let [loaded]: [crate::ScriptMacro; 1] = serde_json::from_str(&saved)?;
        assert_eq!(loaded.code, SOURCE);
        let report = run_saved(&graph, loaded).await;
        assert_eq!(report["complete"], true, "{report}");
        assert_eq!(
            report["counts"],
            json!({"enumerated":41,"read":41,"eligible":40,"scored":40,"absent":38,"empty":1})
        );

        let top = report["top"].as_array().unwrap();
        assert_eq!(top.len(), 5);
        // Both Echo records survive, ordered by UUID; Sailor 1 wins the next tie by name.
        assert!(top[2]["id"].as_str().unwrap() < top[3]["id"].as_str().unwrap());
        for (row, (name, neighbors, stances, live, score)) in top.iter().zip([
            ("Admiral", 35, 35, 0, 105),
            ("Lantern A", 2, 3, 1, 11),
            ("Echo [B]", 1, 1, 0, 3),
            ("Echo [B]", 1, 1, 0, 3),
            ("Sailor 1", 1, 1, 0, 3),
        ]) {
            assert_eq!(row["name"], name);
            assert_eq!(row["distinctNeighbors"], neighbors);
            assert_eq!(row["stanceLinks"], stances);
            assert_eq!(row["liveSituations"], live);
            assert_eq!(row["score"], score);
        }

        let mut wrong = script.clone();
        wrong.params.insert("retired".into(), json!("obsolete"));
        let result = run_saved(&graph, wrong).await;
        // Free text needs a data check; the renamed enum rejects it at preflight.
        assert_eq!(
            result["concept"],
            if renamed { "retired" } else { "lifecycle" }
        );
        assert_eq!(result["complete"], false);
        assert!(result.get("top").is_none());
    }
    Ok(())
}
