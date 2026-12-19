//! Synthetic provider replay only. Never record the agent's tool effects.
use super::*;
use crate::{
    budget::{SchemaPriorityContext, bounded_schema_summary},
    tools::{UpsertNodeArgs, validation},
};
use rig_cassette::http::{CassetteError, CassetteMode, CassetteSpec, ProviderCassette, RecordVia};
use u_forge_core::lemonade::model_fixture;

fn exchange(path: &str, request: Option<Value>, response: &str) -> String {
    let (method, kind) = if request.is_some() {
        ("POST", "text/event-stream")
    } else {
        ("GET", "application/json")
    };
    // One JSON document per YAML interaction, not a recording.
    let document = json!({
        "when":{"path":path,"method":method,"body":request.map(|v|v.to_string())},
        "then":{"status":200,"header":[{"name":"content-type","value":kind}],"body":response}
    });
    format!("---\n{document}\n")
}

fn admission() -> String {
    let models = ["/v1/models/user.model", "/v1/models/model"]
        .map(|path| {
            exchange(
                path,
                None,
                &model_fixture::direct(path, "llamacpp", "chat")
                    .unwrap()
                    .to_string(),
            )
        })
        .concat();
    format!("{models}{}{models}", exchange("/v1/health", None, WARM))
}

// Pin the envelope and conversation independently; share the catalog and schema
// renderer rather than copying generated tool schemas into a golden file.
fn request(
    agent: &GraphAgent,
    graph: &KnowledgeGraph,
    continuation: Option<(Value, &str)>,
) -> Value {
    let budget = agent.prepare_budget("search", &AgentParams::default());
    let schema = bounded_schema_summary(
        &graph.ontology(),
        SchemaPriorityContext {
            current_request: "search",
            retained_history: if continuation.is_some() {
                "location"
            } else {
                ""
            },
            recent_tool_results: "",
        },
        usize::MAX,
    );
    let system = format!("{}\n\n{}", budget.base_preamble(), schema.text);
    let mut messages = vec![
        json!({"role":"system","content":[{"type":"text","text":system}]}),
        json!({"role":"user","content":"search"}),
    ];
    if let Some((mut tool, result)) = continuation {
        tool.as_object_mut().unwrap().remove("index");
        messages.push(json!({"role":"assistant","tool_calls":[tool]}));
        messages.push(json!({"role":"tool","tool_call_id":tool["id"],"content":result}));
    }
    let tools: Vec<_> = validation::tool_definitions()
        .into_iter()
        .map(|t| json!({"type":"function","function":t}))
        .collect();
    json!({"model":"model","messages":messages,"tools":tools,"top_k":13,"enable_thinking":true,"stream_options":{"include_usage":true},"stream":true})
}

#[tokio::test]
async fn cassette_replays_provider_but_dispatches_real_mutation() -> anyhow::Result<()> {
    // A rejected POST leaves the serving owner fenced for the process lifetime.
    // Simulate restart instead of resetting admission or forging quiescence.
    const BINDING: &str = "synthetic-cassette-binding.json";
    if let Ok(attempt) = std::env::var("UFORGE_CASSETTE_ATTEMPT") {
        let binding = serde_json::from_slice(&std::fs::read(BINDING)?)?;
        return timeout(WAIT, replay(&attempt, binding)).await?;
    }
    let (graph, dir, ..) = graph_with_edge_contract();
    let binding = graph.begin_mutation_run(None, true)?;
    drop(graph);
    std::fs::write(dir.path().join(BINDING), serde_json::to_vec(&binding)?)?;
    for attempt in ["interrupted", "wrong-result-id", "retried"] {
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                std::thread::current().name().unwrap(),
                "--nocapture",
            ])
            .current_dir(dir.path())
            .env_clear()
            .env("UFORGE_CASSETTE_ATTEMPT", attempt)
            .output()?;
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{attempt}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}

async fn replay(id: &str, binding: u_forge_core::MutationRun) -> anyhow::Result<()> {
    let args = json!({"object_type":"location","name":"Moonhaven"});
    let slot = binding.request(
        0,
        "upsert_node",
        serde_json::from_value::<UpsertNodeArgs>(args.clone())?,
    )?;
    let fixtures = TempDir::new()?;
    let graph = Arc::new(KnowledgeGraph::new(std::env::current_dir()?)?);
    let committed = graph
        .lookup_mutation(&slot)?
        .map(|r| (r.operation_id, r.node));
    assert_eq!(committed.is_some(), id != "interrupted");
    graph.refresh_search(&CancellationToken::new())?;
    let mut changes = graph.subscribe_changes();
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let dummy = "http://127.0.0.1:0/v1";
    let agent = GraphAgent::new_with_connection(
        Arc::new(LemonadeConnection::external(dummy)?),
        graph.clone(),
        queue.clone(),
        None,
        "system",
    )?;
    let mut tool = call(0, "upsert_node", args.clone());
    tool["id"] = json!(id);
    let response = delta(json!({"role":"assistant","tool_calls":[tool]}), Value::Null)
        + &delta(json!({}), json!("tool_calls"))
        + "data: [DONE]\n\n";
    let chat = "/v1/chat/completions";
    let mut script = admission()
        + &exchange(chat, Some(request(&agent, &graph, None)), &response)
        + &admission();
    // Withhold only the continuation on the first delivery. The generated
    // identities for retry come from SQLite, not an observed HTTP request.
    if let Some((op, node)) = committed {
        let result = format!(
            "Committed {op} (replay). node_id: {node}. Fields: /name /object_type Do not repeat the write. Keyword search current. Semantic indexing unavailable (no verified provider)."
        );
        let done = delta(json!({"role":"assistant","content":"saved"}), Value::Null)
            + &delta(json!({}), json!("stop"))
            + "data: [DONE]\n\n";
        let mut continuation = request(&agent, &graph, Some((tool, &result)));
        if id == "wrong-result-id" {
            continuation["messages"][3]["tool_call_id"] = json!("stale-id");
        }
        script += &exchange(chat, Some(continuation), &done);
    }
    let path = fixtures.path().join(format!("{id}.yaml"));
    std::fs::write(&path, script)?;
    let tape = ProviderCassette::try_start_at(
        RecordVia::Proxy,
        "synthetic",
        CassetteSpec::new("mutation").exact_matched(),
        dummy,
        CassetteMode::Replay,
        path,
    )
    .await?;
    let mut run = start_bound(
        LemonadeConnection::external(&tape.base_url())?,
        graph.clone(),
        queue,
        binding,
    );
    let outcome = run.completion.await;
    let verdict = tape.try_finish().await;

    let Some(ChatEvent::ToolCallStart {
        internal_id,
        name,
        args_display,
    }) = run.events.recv().await
    else {
        panic!("expected call")
    };
    assert_eq!(name, "upsert_node");
    assert_eq!(serde_json::from_str::<Value>(&args_display)?, args);
    let Some(ChatEvent::ToolResult {
        internal_id: result_id,
        content,
    }) = run.events.recv().await
    else {
        panic!("expected result")
    };
    assert_eq!(internal_id, result_id);
    assert_eq!(internal_id, id);
    let receipt = graph.lookup_mutation(&slot)?.unwrap();
    let identity = (receipt.operation_id, receipt.node);
    let nodes = graph.find_by_name_only("Moonhaven")?;
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].id, receipt.node);
    assert_eq!(nodes[0].object_type, "location");
    assert!(
        content.contains(&receipt.node.to_string())
            && content.contains(&receipt.operation_id.to_string())
    );
    if let Some(original) = committed {
        assert_eq!(identity, original);
        assert!(content.contains("(replay)"));
        assert!(matches!(
            changes.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
        ));
    } else {
        assert!(!content.contains("(replay)"));
        changes.try_recv()?;
    }

    if id == "retried" {
        verdict?;
        assert!(
            matches!(run.events.recv().await,Some(ChatEvent::TextDelta(text)) if text=="saved")
        );
        assert_eq!(outcome.unwrap().as_deref(), Some("saved"));
    } else {
        assert!(
            matches!(outcome, Err(ChatRunError::Provider(ref message)) if message.contains("404")),
            "{outcome:?}"
        );
        let Err(CassetteError::ReplayMismatch {
            unused_interactions,
            unexpected_requests,
            ..
        }) = verdict
        else {
            panic!("expected refused continuation: {verdict:?}")
        };
        assert_eq!(
            unused_interactions.len(),
            usize::from(id == "wrong-result-id")
        );
        assert_eq!(unexpected_requests.len(), 1);
        let miss: Value = serde_json::from_str(&unexpected_requests[0])?;
        assert_eq!(miss["actual_method"], "POST");
        assert_eq!(miss["actual_path"], chat);
    }
    Ok(())
}
