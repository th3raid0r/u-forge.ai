//! Recover through the fitted Code conversation. Only the provider is scripted.
use super::*;

fn value(reply: &Value) -> Result<Value> {
    let text = reply["value"]
        .as_str()
        .with_context(|| format!("{reply}"))?;
    Ok(serde_json::from_str(text)?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn recover_only_the_refused_membership_after_both_creates() -> Result<()> {
    timeout(Duration::from_secs(20), async {
        let (_dir, graph) = authoring()?;
        let mut host = Provider::new(graph.clone()).await?;
        host.prompt = "Create faction Guild with agenda 'Save the mill' and actor Mara, a pilot. Link Mara to Guild as Archivist with weight 0.75 and verify.".into();
        let (run, report) = host.start(graph.begin_mutation_run(None, true)?);
        let mut reserve = 65_536;
        let wrong = r#"
            const f = await graph.upsert_node({name:'Guild',object_type:'faction',properties:{agenda:'Save the mill'}});
            const a = await graph.upsert_node({name:'Mara',object_type:'actor',properties:{role:'Pilot'}});
            await graph.upsert_edge({source:a.name,target:f.name,edge_type:'member_of',weight:0.75,metadata:{role:'Archivist'}});
        "#;
        let help = "return help('graph.upsert_edge');";
        host.respond(0, Some(wrong), &mut reserve).await;
        let failed = continuation(&host.respond(1, Some(help), &mut reserve).await, 0, wrong)?;
        assert_eq!(failed["refused"], json!([3]));
        assert_eq!(failed["retry"], false);
        assert!(failed["error"].as_str().unwrap().contains("receipt.node_id"));
        assert_eq!(failed["committed"].as_array().unwrap().len(), 2);
        assert!(graph.get_all_edges()?.is_empty());
        let (socket, request) = host.request(2, &mut reserve).await;
        let docs = continuation(&request, 1, help)?;
        let doc = value(&docs)?;
        let repair = doc["example"].as_str().unwrap();
        send(socket, 2, Some(repair)).await;
        let answer = host.respond(3, None, &mut reserve).await;
        assert_eq!(continuation(&answer, 0, wrong)?, failed);
        let fixed = continuation(&answer, 2, repair)?;
        finish(run, &[failed.clone(), docs, fixed.clone()], Some("Recorded.")).await?;

        let attempts = report.resolve();
        assert_eq!(attempts.len(), 4);
        let faction = saved_receipt(&attempts[0], 1, WriteOperation::UpsertNode, false);
        let actor = saved_receipt(&attempts[1], 2, WriteOperation::UpsertNode, false);
        assert_eq!(failed["committed"], json!([faction, actor]));
        assert_eq!(attempts[2].script_call, Some(3));
        let WriteStatus::Refused(reason) = attempts[2].status else { panic!("{attempts:?}") };
        assert_eq!(failed["write_refusals"]["3"]["reason"], reason);
        let link = saved_receipt(&attempts[3], 4, WriteOperation::UpsertEdge, false);
        assert_eq!(fixed["committed"], json!([link]));
        assert_eq!(fixed["refused"], json!([]));
        assert_eq!(graph.get_all_objects()?.len(), 2);
        let edges = graph.get_all_edges()?;
        assert_eq!(edges.len(), 1);
        let edge = &edges[0];
        assert_eq!(link["edges"], json!([EdgeKey::from(edge)]));
        assert_eq!(actor["node_id"], json!(edge.from));
        assert_eq!(faction["node_id"], json!(edge.to));
        assert_eq!(graph.get_object(edge.from)?.unwrap().properties["role"], "Pilot");
        assert_eq!(graph.get_object(edge.to)?.unwrap().properties["agenda"], "Save the mill");
        assert_eq!(edge.edge_type.as_str(), "member_of");
        assert_eq!(edge.weight, 0.75);
        assert_eq!(json!(edge.metadata), json!({"role":"Archivist"}));
        let readback = value(&fixed)?;
        assert_eq!(readback["saved"]["metadata"], json!(edge.metadata));
        assert_eq!(readback["saved"]["direction"], "out");
        assert_eq!(readback["saved"]["to"], json!(edge.to));
        Ok(())
    }).await?
}

fn check_warning(page: &Value, sender: ObjectId, viewer: ObjectId) {
    assert_eq!(page["next_offset"], Value::Null);
    let speech: Vec<_> = page["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["kind"] == "speech")
        .collect();
    assert_eq!(speech.len(), 1);
    assert_eq!(speech[0]["sender"]["id"], json!(sender));
    assert_eq!(speech[0]["recipient"]["id"], json!(viewer));
    assert_eq!(speech[0]["message"], "Someone is listening.");
    assert!(!page.to_string().contains("pocketed-bug"));
    assert!(!page.to_string().contains("Meridian listening device"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn recover_disclosure_and_repeat_personal_question_without_history() -> Result<()> {
    for (sender, viewer) in [("Rhea Olos", "Bren Kada"), ("Iris West", "Tavi Vale")] {
        timeout(Duration::from_secs(20), disclosure(sender, viewer)).await??;
    }
    Ok(())
}

async fn disclosure(sender: &str, viewer: &str) -> Result<()> {
    let (_dir, graph) = asterion().await?;
    let owner = graph.find_exact("Rhea Olos", 0)?.candidates.items[0].id;
    let recipient = graph.find_exact("Bren Kada", 0)?.candidates.items[0].id;
    for (id, name) in [(owner, sender), (recipient, viewer)] {
        let mut edit = graph.begin_patch(id)?;
        if edit.node.name != name {
            edit.node.name = name.into();
            graph.commit_edit(&edit, &Default::default())?;
        }
    }
    graph.refresh_search(&Default::default())?;
    let mut host = Provider::new(graph.clone()).await?;
    host.prompt = format!(
        "Which secret did {sender} reference in the warning to {viewer}? What was said and what does {viewer} know? Check the records. Don't change anything."
    );
    let (run, report) = host.start(graph.begin_mutation_run(None, false)?);
    let mut reserve = 65_536;
    let wrong = format!(
        "const a=await graph.resolve('{sender}'); return await graph.related(a,'shared_with');"
    );
    host.respond(0, Some(&wrong), &mut reserve).await;
    let help = "return [help('graph.resolve').example,help('graph.related').example,help('graph.viewpoint').example];";
    let failure = continuation(&host.respond(1, Some(help), &mut reserve).await, 0, &wrong)?;
    assert_eq!(failure["refused"], json!([2]));
    assert!(
        failure["error"]
            .as_str()
            .unwrap()
            .contains("numeric offset")
    );
    let (socket, request) = host.request(2, &mut reserve).await;
    let docs = continuation(&request, 1, help)?;
    let examples = value(&docs)?;
    let short = viewer.split_once(' ').unwrap().0;
    let search = examples[0]
        .as_str()
        .unwrap()
        .replace("'Mara'", &format!("'{short}'"));
    send(socket, 2, Some(&search)).await;
    let (socket, request) = host.request(3, &mut reserve).await;
    let suggestions = continuation(&request, 2, &search)?;
    let found = value(&suggestions)?;
    assert_eq!(found["exact"]["outcome"], "missing");
    assert_eq!(found["fts"], "applied");
    let hit = found["candidates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["name"] == viewer && h["object_type"] == "actor")
        .context("missing full name")?;
    assert_eq!(hit["id"], json!(recipient));
    // Substitute only names from the question and search, never IDs or the secret key.
    let adapt = |example: &Value| {
        example
            .as_str()
            .unwrap()
            .replace("Rhea Olos", sender)
            .replace("Bren Kada", hit["name"].as_str().unwrap())
    };
    let gm = adapt(&examples[1]);
    let personal = adapt(&examples[2]);
    send(socket, 3, Some(&gm)).await;
    let answered = host.respond(4, Some(&personal), &mut reserve).await;
    let facts = continuation(&answered, 3, &gm)?;
    let rows = value(&facts)?;
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["actor"], json!(owner));
    assert_eq!(rows[0]["target"], json!(recipient));
    assert_eq!(rows[0]["key"], "pocketed-bug");
    assert!(
        rows[0]["fact"]
            .as_str()
            .unwrap()
            .contains("Meridian listening device in the union office")
    );
    assert_eq!(rows[0]["message"], "Someone is listening.");
    let answer = host.respond(5, None, &mut reserve).await;
    let projected = continuation(&answer, 4, &personal)?;
    check_warning(&value(&projected)?, owner, recipient);
    finish(
        run,
        &[failure, docs, suggestions, facts, projected.clone()],
        Some("Recorded."),
    )
    .await?;
    assert!(report.resolve().is_empty());

    let mut fresh = Provider::new(graph.clone()).await?;
    fresh.prompt = format!(
        "What does {viewer} know from {sender}'s warning? Check only {viewer}'s perspective."
    );
    let (run, report) = fresh.start(graph.begin_mutation_run(None, false)?);
    reserve = 65_536;
    let first = fresh.respond(0, Some(&personal), &mut reserve).await;
    assert!(!first.to_string().contains("Someone is listening."));
    let answer = fresh.respond(1, None, &mut reserve).await;
    let repeated = continuation(&answer, 0, &personal)?;
    assert_eq!(repeated, projected);
    finish(run, &[repeated], Some("Recorded.")).await?;
    assert!(report.resolve().is_empty());
    Ok(())
}
