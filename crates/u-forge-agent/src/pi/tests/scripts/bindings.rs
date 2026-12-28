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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn preflight_requests_one_compatible_mapping_per_concept() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    let valid = run_saved(&graph, rank_actors(defaults())).await;
    assert_eq!(valid["complete"], true, "{valid}");

    let mut missing = rank_actors(defaults());
    missing.params.remove("collection");
    let unresolved = run_saved(&graph, missing).await;
    assert_eq!(unresolved["concept"], "collection");
    assert!(unresolved.get("top").is_none());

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
        params[concept] = value.clone();
        let result = run_saved(&graph, rank_actors(params)).await;
        assert_eq!(result["concept"], concept, "{result}");
        if value.is_array() {
            assert_eq!(result["reason"], "ambiguous");
        }
        assert_eq!(result["complete"], false);
        assert!(result["request"].as_str().unwrap().contains(concept));
        assert!(result.get("top").is_none());
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn saved_bindings_transfer_the_same_unseeded_top_five() -> anyhow::Result<()> {
    let original = json!([
        {"issue":"Blackout","status":"live"},
        {"issue":"Old alarm","status":"retired"},
        {"issue":"Past outage","status":"retired"}
    ]);
    let renamed = json!([
        {"subject":"Blackout","state":"open"},
        {"subject":"Old alarm","state":"closed"},
        {"subject":"Past outage","state":"closed"}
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
        assert_eq!(top[0]["incidentEdges"], 35);
        assert_eq!(top[1]["incidentEdges"], 5);
        // The two names tie, but only one received both anchored disclosures.
        for echo in &top[2..4] {
            let incidents = if echo["recorded"] == "empty" { 1 } else { 3 };
            assert_eq!(echo["incidentEdges"], incidents);
        }
        assert_eq!(top[4]["incidentEdges"], 1);
        assert_eq!(top[0]["recorded"], "absent");
        assert_eq!(top[1]["recorded"], "present");
        let mut echoes = [top[2]["recorded"].as_str(), top[3]["recorded"].as_str()];
        echoes.sort();
        assert_eq!(echoes, [Some("absent"), Some("empty")]);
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn saved_ranking_counts_only_matching_incidents_and_other_ids() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    for (filters, [neighbors, incidents, stances, score]) in [
        (json!({"direction":"out"}), [2, 3, 1, 7]),
        (json!({"direction":"in"}), [1, 1, 1, 6]),
        (json!({"direction":"self"}), [0, 1, 1, 5]),
        (json!({"edge_type":"stance_toward"}), [2, 3, 3, 11]),
        (
            json!({"edge_type":"shared_with","direction":"out"}),
            [1, 2, 0, 4],
        ),
        (
            json!({"edge_type":"shared_with","direction":"in"}),
            [0, 0, 0, 3],
        ),
    ] {
        let mut params = defaults();
        params["filters"] = filters.clone();
        let report = run_saved(&graph, rank_actors(params)).await;
        assert_eq!(report["complete"], true, "{report}");
        assert_eq!(report["filters"], filters);
        assert_eq!(report["counts"]["scored"], 40);
        let a = report["top"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "Lantern A")
            .unwrap();
        assert_eq!(a["distinctNeighbors"], neighbors);
        assert_eq!(a["incidentEdges"], incidents);
        assert_eq!(a["stanceLinks"], stances);
        assert_eq!(a["liveSituations"], 1);
        assert_eq!(a["score"], score);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn saved_ranking_deduplicates_neighbors_across_pages() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    let mut script = rank_actors(defaults());
    let expected = run_saved(&graph, script.clone()).await;
    // Shorten Lantern's actual replies to one edge. Request the rest from
    // the host so both anchors and the reciprocal land on separate pages.
    let split = r#"
        const read = graph.relatedMany;
        let lantern;
        graph.relatedMany = async (refs, filters) => {
          const rows = await read(refs, filters);
          for (const [i, {id, value}] of rows.entries()) {
            if (value.items.length === 5) lantern = id;
            if (id === lantern && value.items.length > 1) {
              value.items.length = 1;
              value.next_offset = refs[i].offset + 1;
            }
          }
          return rows;
        };
    "#;
    script.code = format!("{split}\n{SOURCE}");
    let split = run_saved(&graph, script).await;
    assert_eq!(split["complete"], true, "{split}");
    assert_eq!(split, expected);
    Ok(())
}

fn actor_schema(graph: &KnowledgeGraph, namespace: &str, collection: &str) -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let schema = json!({
        "name":"add_actor",
        "properties":{(collection):{"type":"array","items":{"type":"object","properties":{
            "subject":{"type":"string"}, "state":{"type":"string"}
        }}}},
        "edgeRules":{"feels":{"endpoints":[{"targetType":"actor"}]}}
    });
    std::fs::write(dir.path().join("actor.json"), schema.to_string())?;
    let rules =
        u_forge_core::SchemaIngestion::load_schemas_from_directory(dir.path(), namespace, "1")?;
    graph.get_schema_manager().save_schema(&rules)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn preflight_uses_encountered_bindings_and_checks_the_default_without_actors()
-> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    actor_schema(&graph, "archive", "threads")?;
    actor_schema(&graph, "imported_schemas", "notes")?;
    let script = rank_actors(serde_json::from_str(THREADS)?);
    let empty = run_saved(&graph, script.clone()).await;
    assert_eq!(empty["concept"], "collection", "{empty}");

    graph.add_object(
        ObjectMetadata::new("actor".into(), "Bound".into())
            .with_schema("archive".into())
            .with_json_property("threads".into(), json!([{"subject":"Fire","state":"open"}])),
    )?;
    let mut probe = script.clone();
    probe.code = "const page = await graph.inventory();
        return await graph.node(page.items[0]);"
        .into();
    assert_eq!(run_saved(&graph, probe).await["schema_name"], "archive");
    let bound = run_saved(&graph, script.clone()).await;
    assert_eq!(bound["complete"], true, "{bound}");
    assert_eq!(bound["top"][0]["liveSituations"], 1);

    let id = graph.add_object(ObjectMetadata::new("actor".into(), "Unbound".into()))?;
    let mixed = run_saved(&graph, script).await;
    assert_eq!(mixed["concept"], "collection", "{mixed}");
    assert_eq!(mixed["id"], json!(id));
    assert!(mixed.get("top").is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn inherited_constructor_is_not_a_recorded_collection() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    actor_schema(&graph, "imported_schemas", "constructor")?;
    graph.add_object(ObjectMetadata::new("actor".into(), "Absent".into()))?;
    graph.add_object(
        ObjectMetadata::new("actor".into(), "Empty".into())
            .with_json_property("constructor".into(), json!([])),
    )?;
    let mut params: Value = serde_json::from_str(THREADS)?;
    params["collection"] = json!("constructor");
    let result = run_saved(&graph, rank_actors(params)).await;
    assert_eq!(result["complete"], true, "{result}");
    assert_eq!(result["top"][0]["recorded"], "absent");
    assert_eq!(result["top"][1]["recorded"], "empty");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn missing_state_is_not_a_live_or_empty_collection() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::with_pressures(
        dir.path(),
        false,
        json!([{"issue":"Unresolved"}]),
    )?);
    let result = run_saved(&graph, rank_actors(defaults())).await;
    assert_eq!(result["complete"], false);
    assert_eq!(result["concept"], "lifecycle");
    assert!(result["id"].is_string());
    assert!(result.get("top").is_none());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn interrupted_admiral_tail_retains_finished_scores_but_no_top_five() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    let mut script = rank_actors(defaults());
    // No supplied IDs: interrupt before dispatching the only continuation.
    let interrupt = r#"
        const read = graph.relatedMany;
        graph.relatedMany = (inputs, filters) => {
          if (inputs.some(input => input.offset === 32)) throw Error('interrupted');
          return read(inputs, filters);
        };
    "#;
    script.code = format!("{interrupt}\n{SOURCE}");
    let report = run_saved(&graph, script).await;
    assert_eq!(report["complete"], false, "{report}");
    assert_eq!(report["stage"], "links");
    assert!(report.get("top").is_none());
    assert_eq!(
        report["counts"],
        json!({"enumerated":41,"read":41,"eligible":40,"scored":39,"absent":38,"empty":1})
    );
    let incomplete = report["incomplete"].as_array().unwrap();
    assert_eq!(incomplete.len(), 1);
    assert_eq!(incomplete[0]["name"], "Admiral");
    assert_eq!(incomplete[0]["offset"], 32);
    assert_eq!(incomplete[0]["error"], "Error: interrupted");
    let sample = report["sample"].as_array().unwrap();
    assert_eq!(sample.len(), 3);
    for row in sample {
        let expected = match row["name"].as_str().unwrap() {
            "Hidden isolate" => 0,
            "Lantern A" => 11,
            "Echo [B]" => 3,
            name if name.starts_with("Sailor ") => 3,
            other => panic!("unexpected completed actor {other}"),
        };
        assert_eq!(row["score"], expected);
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn interrupted_ranking_withholds_winners_and_identifies_the_read() -> anyhow::Result<()> {
    let dir = TempDir::new()?;
    let graph = Arc::new(discovery::world(dir.path())?);
    for (stage, fault) in [
        ("schema", "graph.read = () => { throw Error('offline'); };"),
        (
            "node",
            "graph.nodes = refs => [{id:refs[0].id, value:null}];",
        ),
        (
            "links",
            // Only the disconnected Admiral needs a second page.
            "const read = graph.relatedMany;
             graph.relatedMany = (refs, filters) => refs[0].offset
               ? [{id:refs[0].id, error:'interrupted'}] : read(refs, filters);",
        ),
        (
            "inventory",
            "const read = graph.inventory;
             graph.inventory = cursor => {
               if (cursor) throw Error('interrupted');
               return read(cursor);
             };",
        ),
    ] {
        let mut script = rank_actors(defaults());
        if stage == "links" {
            // Even an empty filtered first page must request Admiral's tail.
            script
                .params
                .insert("filters".into(), json!({"direction":"self"}));
        }
        script.code = format!("{fault}\n{SOURCE}");
        let result = run_saved(&graph, script).await;
        assert_eq!(result["complete"], false, "{result}");
        assert_eq!(result["stage"], stage);
        assert!(result["restart"].is_string());
        assert!(result.get("top").is_none());
        if stage == "inventory" {
            assert_eq!(result["counts"]["enumerated"], 32);
        }
        if stage == "links" {
            let counts = &result["counts"];
            assert_eq!(
                counts["scored"].as_u64().unwrap() + 1,
                counts["eligible"].as_u64().unwrap()
            );
        }
    }
    Ok(())
}
