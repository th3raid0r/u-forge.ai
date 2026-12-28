use super::*;
use u_forge_core::{Edge, EdgeAnchor, EdgeEdit, EdgeType, schema::Visibility};

async fn session(graph: &Arc<KnowledgeGraph>, mode: AssistantMode) -> Session {
    Session::start(graph, graph.begin_mutation_run(None, false).unwrap(), mode).await
}

async fn hub(many: bool) {
    let (graph, _dir, guardian, sanctum, intruder) = graph_with_edge_contract();
    let mut edit = graph.begin_patch(sanctum).unwrap();
    for owner in [guardian, intruder] {
        edit.edges.push(EdgeEdit::Put(Edge::new(
            owner,
            sanctum,
            EdgeType::new("protects"),
        )));
    }
    graph.commit_edit(&edit, &CancellationToken::new()).unwrap();
    let lookup = |id: &str| {
        if many {
            format!("return (await graph.relatedMany(['{id}']))[0].value;")
        } else {
            format!("return await graph.related('{id}');")
        }
    };
    let mut run = session(&graph, AssistantMode::Code).await;
    for id in [sanctum, guardian, intruder] {
        let reply = run.script(&lookup(&id.to_string())).await;
        let page: Value = serde_json::from_str(reply["value"].as_str().unwrap()).unwrap();
        assert_eq!(
            page["items"].as_array().unwrap().len(),
            if id == sanctum { 2 } else { 1 }
        );
        assert!(page["next_offset"].is_null());
    }
    run.answer().await;
    let mut repeat = session(&graph, AssistantMode::Code).await;
    for id in [
        guardian.to_string(),
        guardian.to_string().to_uppercase(),
        guardian.to_string(),
    ] {
        repeat.script(&lookup(&id)).await;
    }
    repeat.stopped("no new graph evidence").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn related_completes_each_owner_even_when_edges_overlap() {
    hub(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn related_many_completes_each_owner_even_when_edges_overlap() {
    hub(true).await;
}

fn actor(graph: &KnowledgeGraph, name: &str) -> ObjectId {
    graph
        .add_object(ObjectMetadata::new("actor".into(), name.into()))
        .unwrap()
}

async fn page(
    run: &mut Session,
    viewer: ObjectId,
    subject: ObjectId,
    offset: usize,
    limit: usize,
) -> Value {
    let text = run
        .tool(
            "viewpoint",
            json!({"viewpoint_id":viewer,"subject_id":subject,"offset":offset,"limit":limit}),
        )
        .await;
    serde_json::from_str(&text).unwrap_or_else(|_| panic!("{text}"))
}

#[tokio::test]
async fn viewpoint_can_answer_after_a_visible_field_disappears() {
    let (graph, _dir) = authoring::world();
    let viewer = actor(&graph, "A");
    let subject = graph
        .add_object(
            ObjectMetadata::new("actor".into(), "C".into())
                .with_property("role".into(), "miller".into()),
        )
        .unwrap();
    let mut run = session(&graph, AssistantMode::Tool).await;
    let visible = page(&mut run, viewer, subject, 0, 16).await;
    assert!(visible.to_string().contains("miller"));
    let mut edit = graph.begin_patch(subject).unwrap();
    edit.node
        .visibility_overrides
        .insert("role".into(), Visibility::Private);
    graph.commit_edit(&edit, &CancellationToken::new()).unwrap();
    let hidden = page(&mut run, viewer, subject, 0, 16).await;
    assert!(!hidden.to_string().contains("miller"));
    assert_eq!(hidden["records"].as_array().unwrap().len(), 1);
    run.answer().await;
    let mut repeat = session(&graph, AssistantMode::Tool).await;
    for limit in [16, 1] {
        assert_eq!(page(&mut repeat, viewer, subject, 0, limit).await, hidden);
    }
    repeat.stopped("No new graph evidence").await;
}

#[tokio::test]
async fn viewpoint_exhaustion_is_specific_to_viewer_and_private_subject() {
    let (graph, _dir) = authoring::world();
    let [a, b] = ["A", "B"].map(|name| actor(&graph, name));
    let mut node = ObjectMetadata::new("actor".into(), "Hidden".into());
    node.visibility_overrides
        .insert("name".into(), Visibility::Private);
    let hidden = graph.add_object(node).unwrap();
    let mut run = session(&graph, AssistantMode::Tool).await;
    for viewer in [a, b] {
        assert_eq!(
            page(&mut run, viewer, hidden, 0, 16).await,
            json!({"records":[],"next_offset":null})
        );
    }
    run.answer().await;
    let mut repeat = session(&graph, AssistantMode::Tool).await;
    for _ in 0..2 {
        page(&mut repeat, a, hidden, 0, 16).await;
    }
    repeat.stopped("No new graph evidence").await;
}

fn disclosures() -> (Arc<KnowledgeGraph>, TempDir, ObjectId, ObjectId) {
    let (graph, _dir) = authoring::world();
    let viewer = actor(&graph, "Ivo");
    let mut node = ObjectMetadata::new("actor".into(), "Mara".into());
    node.properties =
        json!({"secrets":[{"id":"entrance","fact":"latch"},{"id":"password","fact":"crows"}]});
    let subject = graph.add_object(node).unwrap();
    let mut edit = graph.begin_patch(subject).unwrap();
    for key in ["entrance", "password"] {
        edit.edges.push(EdgeEdit::Put(
            Edge::new(subject, viewer, EdgeType::new("shared_with"))
                .with_from_anchor(EdgeAnchor::new("secrets", key))
                .with_metadata("message".into(), "Look beneath the mill".into()),
        ));
    }
    graph.commit_edit(&edit, &CancellationToken::new()).unwrap();
    (graph, _dir, viewer, subject)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn hybrid_viewpoint_splits_do_not_refresh_known_membership() {
    let (graph, _dir, viewer, subject) = disclosures();
    let script = |limit| {
        format!(
            "return await graph.viewpoint({{viewpoint_id:'{viewer}',subject_id:'{subject}',offset:0,limit:{limit}}});"
        )
    };
    let mut params = AgentParams {
        assistant_mode: AssistantMode::Hybrid,
        ..Default::default()
    };
    // First stalled script gets feedback. The next four known pages must
    // spend four repeats, even when the citation format changes mid-scan.
    params.budget.repeated_call_limit = 4;
    let mut run = Session::with_params(
        &graph,
        graph.begin_mutation_run(None, false).unwrap(),
        params,
    )
    .await;
    let cited = page(&mut run, viewer, subject, 0, 16).await;
    let body = run.script(&script(16)).await;
    let plain: Value = serde_json::from_str(body["value"].as_str().unwrap()).unwrap();
    let records = plain["records"].as_array().unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(records[1], records[2]);
    assert!(cited["records"][0]["subject"]["handle"].is_string());
    assert!(cited["records"][1]["sender"]["handle"].is_string());
    assert!(cited["records"][1]["recipient"]["handle"].is_string());
    assert!(!plain.to_string().contains("\"handle\""));
    for split in [1, 2] {
        let body = run.script(&script(split)).await;
        let first: Value = serde_json::from_str(body["value"].as_str().unwrap()).unwrap();
        assert_eq!(first["next_offset"], split);
        assert_eq!(first["records"], json!(&records[..split]));
        let tail = page(&mut run, viewer, subject, split, 16).await;
        assert_eq!(
            tail["records"],
            json!(&cited["records"].as_array().unwrap()[split..])
        );
        assert!(tail["next_offset"].is_null());
    }
    run.stopped("4 repeat(s)").await;

    // A real continuation still learns the second identical speech.
    let mut fresh = session(&graph, AssistantMode::Hybrid).await;
    let body = fresh.script(&script(2)).await;
    let first: Value = serde_json::from_str(body["value"].as_str().unwrap()).unwrap();
    assert_eq!(first["next_offset"], 2);
    let tail = page(&mut fresh, viewer, subject, 2, 16).await;
    assert_eq!(tail["records"][0], cited["records"][2]);
    fresh.answer().await;
}

#[tokio::test]
async fn identical_projected_speech_advances_only_on_a_real_continuation() {
    let (graph, _dir, viewer, subject) = disclosures();
    let mut run = session(&graph, AssistantMode::Tool).await;
    let mut offset = 0;
    let mut speech = vec![];
    loop {
        let result = page(&mut run, viewer, subject, offset, 1).await;
        let row = &result["records"][0];
        if row["kind"] == "speech" {
            assert!(!row.to_string().contains("anchor"));
            speech.push(row.clone());
        }
        let Some(next) = result["next_offset"].as_u64() else {
            break;
        };
        assert_eq!(next as usize, offset + 1);
        offset = next as usize;
    }
    assert_eq!(speech.len(), 2);
    assert_eq!(speech[0], speech[1]);
    run.answer().await;

    // A new limit, replaying a known suffix, or skipping past the end
    // cannot turn the same projected facts into more occurrences.
    for (offset, limit) in [(0, 1), (2, 1), (50, 16)] {
        let mut repeated = session(&graph, AssistantMode::Tool).await;
        let all = page(&mut repeated, viewer, subject, 0, 16).await;
        assert_eq!(all["records"].as_array().unwrap().len(), 3);
        page(&mut repeated, viewer, subject, offset, limit).await;
        if offset == 50 {
            // First empty offset permits one correction, but is not evidence.
            page(&mut repeated, viewer, subject, offset + 1, limit).await;
        }
        repeated.stopped("No new graph evidence").await;
    }
}
