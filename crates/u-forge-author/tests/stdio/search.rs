use super::*;
#[path = "search/lemonade.rs"]
mod lemonade;

#[test]
fn independent_vector_queries_and_caller_rerank() -> Result<()> {
    use lemonade::{Fixture, HQ, RANK, STANDARD};
    let server = Fixture::start();
    let tmp = tempdir()?;
    let root = tmp.path().join("world");
    let config = tmp.path().join("profile.toml");
    // The desktop's hybrid scoring preferences do not disable an explicit request.
    let profile = "[embedding]\nhigh_quality_embedding = true\n[models]\ndefault_gpu_runtime = \"vulkan\"\n[chat]\nrerank = false\n";
    std::fs::write(&config, profile)?;
    let mut client = server.client(&root, &config, true);
    let (safe, other) = fixture(&mut client);
    client.reject(
        "backfill_embeddings",
        json!({"lane":"standard"}),
        "projection_pending",
    );
    client.ok("refresh_search", json!({}));
    assert!(server.take().is_empty());

    let candidates = json!([{"id":"external/9","text":"red"},{"id":"external/1","text":"green"}]);
    let scores = client.ok("rerank", json!({"query":"grass","candidates":candidates}));
    let results = scores["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    for (i, (id, score)) in [("external/1", 0.9), ("external/9", 0.1)]
        .into_iter()
        .enumerate()
    {
        assert_eq!(results[i]["id"], id);
        assert_eq!(results[i]["rank"], i + 1);
        assert!((results[i]["score"].as_f64().unwrap() - score).abs() < 1e-6);
    }
    client.reject(
        "rerank",
        json!({"query":"malformed","candidates":candidates}),
        "operation_failed",
    );
    assert_eq!(server.take(), [RANK, RANK]);

    let embed = |lane| json!({"lane":lane,"query":"hide"});
    let request =
        |lane, handle: &Value| json!({"lane":lane,"embedding_id":handle["embedding_id"],"limit":1});
    let standard = client.ok("embed_query", embed("standard"));
    for extra in ["model", "space", "vector", "url"] {
        let mut args = request("standard", &standard);
        args[extra] = json!("untrusted");
        let rejected = client.request(
            "tools/call",
            json!({"name":"search_semantic","arguments":args}),
        );
        assert_eq!(rejected["result"]["isError"], true);
    }
    assert_eq!(standard["dimensions"], 768);
    let query = request("standard", &standard);
    assert_eq!(
        client.ok("search_semantic", query.clone())["hits"],
        json!([])
    );
    client.reject(
        "search_semantic",
        request("hq", &standard),
        "incompatible_space",
    );
    client.reject(
        "backfill_embeddings",
        json!({"lane":"hq"}),
        "standard_incomplete",
    );
    let filled = client.ok("backfill_embeddings", json!({"lane":"standard"}));
    assert_eq!(filled["stored"], 2);
    assert_eq!(filled["rebuilt"], false);
    assert_eq!(filled["index"]["hq"], 0);
    let sailors = client.ok("embed_query", json!({"lane":"standard","query":"sailors"}));
    let second = request("standard", &sailors);
    assert_ne!(sailors["embedding_id"], standard["embedding_id"]);
    let standard_calls = server.take();
    assert!(!standard_calls.is_empty() && standard_calls.iter().all(|id| id == STANDARD));
    let hq = client.ok("embed_query", embed("hq"));
    assert_eq!(
        hq["dimensions"],
        u_forge_core::HIGH_QUALITY_EMBEDDING_DIMENSIONS
    );
    let hq_query = request("hq", &hq);
    assert_eq!(
        client.ok("search_semantic", hq_query.clone())["hits"],
        json!([])
    );
    assert_eq!(
        client.ok("backfill_embeddings", json!({"lane":"hq"}))["stored"],
        2
    );
    let hq_calls = server.take();
    assert!(!hq_calls.is_empty() && hq_calls.iter().all(|id| id == HQ));

    for (args, id) in [
        (second, &other),
        (query.clone(), &safe),
        (hq_query, &other),
        (query.clone(), &safe),
    ] {
        let result = client.ok("search_semantic", args);
        let hits = result["hits"].as_array().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0]["rank"], 1);
        assert_eq!(&hits[0]["object_id"], id);
        assert!(hits[0]["text"].is_string() && hits[0]["chunk_id"].is_string());
        assert_eq!(hits[0]["distance"], 0.0);
    }
    assert_eq!(
        client.ok("backfill_embeddings", json!({"lane":"hq"}))["stored"],
        0
    );
    assert!(server.take().is_empty(), "index reads must not infer");
    client.finish();

    std::fs::write(
        &config,
        format!("{profile}[storage]\nembedding_dimensions=512\n"),
    )?;
    let mut client = server.client(&root, &config, false);
    client.reject("search_semantic", query, "unknown_embedding");
    assert_eq!(
        client.ok("embed_query", embed("standard"))["dimensions"],
        768
    );
    assert_eq!(
        client.ok("search_fts", json!({"query":"fugit*","limit":1}))["hits"][0]["rank"],
        1
    );
    client.finish();

    // An explicit indexing call can migrate a full index. Query requests cannot.
    let switched = profile.replace(
        "[models]",
        &format!(
            "[models]\nhigh_quality_embedding_models = [\"{}\"]",
            lemonade::HQ_8B
        ),
    );
    std::fs::write(&config, switched)?;
    let server = Fixture::start();
    let mut client = server.client(&root, &config, false);
    client.reject("embed_query", embed("hq"), "incompatible_space");
    let rebuilt = client.ok("backfill_embeddings", json!({"lane":"hq"}));
    assert_eq!(rebuilt["rebuilt"], true);
    assert_eq!(rebuilt["stored"], 2);
    assert_eq!(client.ok("embed_query", embed("hq"))["dimensions"], 4096);
    let repeated = client.ok("backfill_embeddings", json!({"lane":"hq"}));
    assert_eq!(repeated["rebuilt"], false);
    assert_eq!(repeated["stored"], 0);
    assert!(server.take().iter().all(|id| id == lemonade::HQ_8B));
    client.finish();
    Ok(())
}

fn fixture(client: &mut Client) -> (Value, Value) {
    let package = client.ok(
        "validate_world",
        json!({"ontology":"refuges","definitions":{
            "place":{"name":"add_place","properties":{"service":{"type":"string"}}}
        }}),
    );
    let created = client.ok(
        "create_world",
        json!({"sha256":package["package"]["sha256"]}),
    );
    let mut place = |name, service| {
        client.ok(
            "insert",
            json!({
                "expected_revision":created["revision"], "object_type":"place", "name":name,
                "properties":{"service":service}
            }),
        )["committed"]
            .clone()
    };
    (
        place("Lantern", "A safe house shelters fugitives"),
        place("Anchor", "A safe lodging house for sailors"),
    )
}

#[test]
fn explicit_offline_projection_and_fts() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("world");
    let mut client = Client::create(&root);
    client.reject("search_status", json!({}), "not_created");
    let (safe, _) = fixture(&mut client);
    let phrase = json!({"query":"\"safe house\"","limit":5});
    let pending = client.ok("search_fts", phrase.clone());
    assert_eq!(pending["hits"], json!([]));
    assert_eq!(pending["projection_pending"], true);
    client.finish();

    let mut client = Client::start(&root);
    let status = client.ok("refresh_search", json!({}));
    assert_eq!(
        status["index"],
        json!({"projection_pending":false,"chunks":2,"standard":0,"hq":0})
    );
    assert_eq!(client.ok("refresh_search", json!({}))["published"], 0);
    let found = client.ok("search_fts", phrase);
    let hits = found["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["object_id"], safe);
    assert_eq!(hits[0]["rank"], 1);
    assert!(hits[0]["score"].is_number());
    assert!(
        hits[0]["text"]
            .as_str()
            .unwrap()
            .contains("shelters fugitives")
    );
    let mut search = |query, limit| {
        client.ok("search_fts", json!({"query":query,"limit":limit}))["hits"].clone()
    };
    assert_eq!(search("fugit*", 2)[0]["chunk_id"], hits[0]["chunk_id"]);
    assert_eq!(search("safe house", 5).as_array().unwrap().len(), 2);
    assert_eq!(search("safe", 1).as_array().unwrap().len(), 1);
    assert_eq!(search("absent", 1), json!([]));
    client.reject(
        "search_fts",
        json!({"query":"\"broken","limit":1}),
        "fts_failed",
    );
    for limit in [0, 51] {
        client.reject(
            "search_fts",
            json!({"query":"safe","limit":limit}),
            "invalid_limit",
        );
    }
    for lane in ["standard", "hq"] {
        client.reject(
            "embed_query",
            json!({"query":"hide","lane":lane}),
            "model_unavailable",
        );
    }
    client.reject(
        "backfill_embeddings",
        json!({"lane":"standard"}),
        "model_unavailable",
    );
    client.reject(
        "backfill_embeddings",
        json!({"lane":"hq"}),
        "standard_incomplete",
    );
    let candidate = json!({"id":"a","text":"unrelated"});
    client.reject(
        "rerank",
        json!({"query":"hide","candidates":[candidate]}),
        "model_unavailable",
    );
    for candidates in [vec![], vec![candidate.clone(); 2], vec![candidate; 33]] {
        client.reject(
            "rerank",
            json!({"query":"hide","candidates":candidates}),
            "invalid_candidates",
        );
    }
    assert_eq!(client.ok("node", json!({"id":safe}))["name"], "Lantern");
    client.finish();
    Ok(())
}
