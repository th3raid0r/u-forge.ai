use super::*;
use crate::{FtsSearchTool, ViewpointTool};
use std::path::Path;
use u_forge_core::{
    Edge, EdgeAnchor, EdgeEdit, EdgeKey, EdgeType, GraphMutation, ObjectMetadata, SchemaIngestion,
    graph::viewpoint::Availability,
};

const TIP: &str = "Look beneath the mill’s third floorboard.";
const WHEN: &str = "During the siege.";

struct World {
    graph: Arc<KnowledgeGraph>,
    link: Edge,
    stranger: ObjectId,
    _dir: TempDir,
}

impl World {
    fn new() -> anyhow::Result<Self> {
        let dir = TempDir::new()?;
        let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
        let schema = SchemaIngestion::load_import_directory(
            &Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../defaults/example_data/asterion/ontology"),
        )?;
        let preview = graph.preview_imported_schemas(schema)?;
        graph.activate_schemas(&preview, &CancellationToken::new())?;
        let mut mara = ObjectMetadata::new("actor".into(), "Mara".into());
        mara.properties = json!({"role":"miller", "background":"Lost heir", "secrets":[
            {"id":"entrance","title":"Tunnel entrance","fact":"The third floorboard lifts a latch leading to the west bank."},
            {"id":"password","title":"Passphrase","fact":"Nine crows."}
        ]});
        let mara = graph.add_object(mara)?;
        let ivo = || graph.add_object(ObjectMetadata::new("actor".into(), "Ivo".into()));
        let link = Edge::new(mara, ivo()?, EdgeType::new("shared_with"))
            .with_from_anchor(EdgeAnchor::new("secrets", "entrance"))
            .with_metadata("message".into(), TIP.into())
            .with_metadata("when".into(), WHEN.into());
        let stranger = ivo()?;
        graph.apply_mutation(GraphMutation::UpsertEdge(link.clone()))?;
        Ok(Self {
            graph,
            link,
            stranger,
            _dir: dir,
        })
    }

    fn args(&self, id: ObjectId) -> Value {
        json!({"viewpoint_id":id, "subject_id":self.link.from})
    }

    async fn read(&self, args: Value) -> anyhow::Result<Value> {
        let tool = ViewpointTool::new(self.graph.clone(), CancellationToken::new());
        let result = tool.call(args).await?;
        Ok(serde_json::from_str(&result)?)
    }

    async fn compare_canvas(&self, viewer: ObjectId, linked: bool) -> anyhow::Result<Value> {
        let page = self.read(self.args(viewer)).await?;
        let records = page["records"].as_array().unwrap();
        let (_, cues) = self.graph.viewpoint_canvas(Some(viewer))?;
        let mara = self.link.from;
        let node = &cues.nodes[&mara];
        let identity = records.iter().find(|r| r["kind"] == "identity").unwrap();
        assert_eq!(identity["subject"]["id"], json!(mara));
        assert_eq!(identity["subject"]["handle"], "actor:mara");
        assert_eq!(identity["cue"], json!(node.identity));
        let role = records.iter().find(|r| r["field"] == "role").unwrap();
        assert_eq!(role["subject"]["id"], json!(mara));
        assert_eq!(role["value"], "miller");
        assert_eq!(role["cue"], json!(node.properties["role"]));
        assert_eq!(role["cue"]["basis"], "public");
        for field in ["secrets", "background"] {
            assert_eq!(
                node.properties[field].availability,
                Availability::Unavailable
            );
        }
        let edge = cues.edges.get(&EdgeKey::from(&self.link));
        assert_eq!(edge.is_some(), linked);
        let heard = linked && viewer == self.link.to;
        assert_eq!(records.len(), if heard { 3 } else { 2 });
        if let Some(edge) = edge {
            assert_eq!(edge.row.availability, Availability::Unavailable);
            assert_eq!(edge.speech.is_some(), heard);
            if heard {
                let speech = records.iter().find(|r| r["kind"] == "speech").unwrap();
                assert_eq!(speech["sender"]["id"], json!(mara));
                assert_eq!(speech["recipient"]["id"], json!(viewer));
                assert_eq!(speech["sender"]["handle"], "actor:mara");
                assert_eq!(speech["recipient"]["handle"], "actor:ivo");
                assert_eq!(speech["cue"], json!(edge.speech));
                assert_eq!(speech["cue"]["basis"], "disclosure");
                assert_eq!(speech["message"], TIP);
                assert_eq!(speech["when"], WHEN);
            }
        }
        let wire = page.to_string();
        for private in [
            "west bank",
            "entrance",
            "password",
            "Nine crows",
            "secrets",
            "Lost heir",
            "shared_with",
        ] {
            assert!(!wire.contains(private));
        }
        assert_eq!(wire.contains(TIP), heard);
        assert_eq!(wire.contains("disclosure"), heard);
        Ok(page)
    }
}

#[tokio::test]
async fn pi_sends_only_projected_evidence_back_to_the_model() {
    timeout(WAIT, async {
        let w = World::new().unwrap();
        let (queue, calls) = counting_embedding_queue();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let mut run = start(&url, w.graph.clone(), queue);
        health(&listener, WARM).await;
        let (mut socket, first) = receive(&listener, "/v1/chat/completions").await;
        let guidance = first["messages"][0]["content"].to_string();
        for rule in ["call viewpoint", "prior answers", "Mara told Ivo", "unknown, not false"] {
            assert!(guidance.contains(rule), "{guidance}");
        }
        let args = json!({"viewpoint_id":w.link.to});
        let expected = w.read(args.clone()).await.unwrap();
        assert!(expected.to_string().contains("actor:ivo-2"));
        assert!(expected.to_string().contains(TIP));
        assert!(!expected.to_string().contains("west bank"));
        let response = delta(json!({"role":"assistant","tool_calls":[call(0, "viewpoint", args)]}), Value::Null)
            + &delta(json!({}), json!("tool_calls")) + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &response, 0).await;
        assert!(matches!(run.events.recv().await, Some(ChatEvent::ToolCallStart {name,..}) if name == "viewpoint"));
        let Some(ChatEvent::ToolResult {content,..}) = run.events.recv().await else {
            panic!("missing viewpoint result");
        };
        assert_eq!(serde_json::from_str::<Value>(&content).unwrap(), expected);
        health(&listener, WARM).await;
        let (mut answer, request) = receive(&listener, "/v1/chat/completions").await;
        let result = request["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(result["tool_call_id"], "call-0");
        assert_eq!(result["content"], content);
        let response = delta(json!({"role":"assistant","content":"Mara told Ivo …"}), Value::Null)
            + &delta(json!({}), json!("stop")) + "data: [DONE]\n\n";
        reply(&mut answer, "text/event-stream", &response, 0).await;
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("Mara told Ivo …"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }).await.unwrap();
}

#[tokio::test]
async fn switches_by_id_and_tracks_canvas_without_changing_gm_search() -> anyhow::Result<()> {
    let w = World::new()?;
    let (mara, ivo) = (w.link.from, w.link.to);
    let heard = w.compare_canvas(ivo, true).await?;
    w.compare_canvas(w.stranger, true).await?;
    let own = w.read(w.args(mara)).await?.to_string();
    for text in [
        "Lost heir",
        "Nine crows",
        "west bank",
        "own_private",
        "shared_with",
    ] {
        assert!(own.contains(text));
    }
    let token = CancellationToken::new();
    w.graph.refresh_search(&token)?;
    let gm = FtsSearchTool::new(w.graph.clone());
    for query in ["crows", "latch"] {
        let result = gm.call(json!({"query":query})).await?;
        assert!(
            result.contains(&mara.to_string()) && result.contains(query),
            "{result}"
        );
    }
    let mut node = w.graph.get_object(mara)?.unwrap();
    node.properties["secrets"][1]["fact"] = json!("Changed password");
    w.graph.update_object(node)?;
    assert_eq!(w.compare_canvas(ivo, true).await?, heard);
    let mut edit = w.graph.begin_patch(ivo)?;
    edit.edges.push(EdgeEdit::Remove(EdgeKey::from(&w.link)));
    w.graph.commit_edit(&edit, &token)?;
    assert_eq!(
        w.compare_canvas(ivo, false).await?,
        w.compare_canvas(w.stranger, false).await?
    );
    let own = w.read(w.args(mara)).await?.to_string();
    assert!(own.contains("west bank") && own.contains("Changed password"));
    Ok(())
}

#[tokio::test]
async fn pages_all_available_records_and_rejects_invalid_calls() -> anyhow::Result<()> {
    let w = World::new()?;
    let id = w.link.to;
    let page = w.read(json!({"viewpoint_id":id})).await?;
    let records = page["records"].as_array().unwrap();
    let stranger = records
        .iter()
        .find(|r| r["kind"] == "identity" && r["subject"]["id"] == json!(w.stranger))
        .unwrap();
    assert_eq!(stranger["subject"]["handle"], "actor:ivo-2");
    assert_eq!(stranger["cue"]["basis"], "public");
    let tool = ViewpointTool::new(w.graph.clone(), CancellationToken::new()).for_script();
    let plain = tool.call(json!({"viewpoint_id":id})).await?;
    assert!(!plain.contains("\"handle\"") && plain.contains(TIP));
    assert!(plain.contains(&w.stranger.to_string()));
    assert!(page.to_string().contains(TIP));
    for (offset, expected) in records.iter().enumerate() {
        let part = w
            .read(json!({"viewpoint_id":id,"limit":1,"offset":offset}))
            .await?;
        assert_eq!(part["records"], json!([expected]));
        assert_eq!(
            part["next_offset"],
            json!((offset + 1 < records.len()).then_some(offset + 1))
        );
    }
    for (args, reason) in [
        (json!({}), "viewpoint_id"),
        (json!({"viewpoint_id":"Ivo"}), "viewpoint_id"),
        (json!({"viewpoint_id":id,"subject_id":"Mara"}), "subject_id"),
        (json!({"viewpoint_id":id,"limit":0}), "limit"),
        (json!({"viewpoint_id":id,"limit":17}), "limit"),
        (json!({"viewpoint_id":id,"offset":-1}), "offset"),
        (json!({"viewpoint_id":id,"private":true}), "private"),
        (w.args(ObjectId::new_v4()), "Unknown viewpoint"),
        (
            json!({"viewpoint_id":id,"subject_id":ObjectId::new_v4()}),
            "Unknown subject",
        ),
    ] {
        let error = w.read(args).await.unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
    }
    let token = CancellationToken::new();
    token.cancel();
    let tool = ViewpointTool::new(w.graph.clone(), token);
    assert!(
        tool.call(w.args(id))
            .await
            .unwrap_err()
            .to_string()
            .contains("cancelled")
    );
    let (graph, _temp, guardian, _, _) = graph_with_edge_contract();
    let tool = ViewpointTool::new(graph, CancellationToken::new());
    let error = tool
        .call(json!({"viewpoint_id":guardian}))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("visibility"), "{error}");
    Ok(())
}
