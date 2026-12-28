//! Synthetic provider replay only. Never record the agent's tool effects.
use super::*;
use crate::{
    budget::{SchemaPriorityContext, bounded_schema_summary},
    tools::{UpsertNodeArgs, validation},
};
use u_forge_core::lemonade::model_fixture;

async fn completion(listener: &TcpListener) -> (TcpStream, Value) {
    // Each completion revalidates the model before and after the health check.
    let models = ["/v1/models/user.model", "/v1/models/model"];
    let admission = std::cell::RefCell::new(models.into_iter().chain(["/v1/health"]).chain(models));
    let socket = model_fixture::accept(listener, |path| {
        assert_eq!(admission.borrow_mut().next(), Some(path));
        if path == "/v1/health" {
            Some(serde_json::from_str(WARM).unwrap())
        } else {
            model_fixture::direct(path, "llamacpp", "chat")
        }
    })
    .await;
    assert_eq!(admission.into_inner().next(), None);
    assert!(matches_completion(&socket).await);
    read_request(socket, "/v1/chat/completions").await
}

async fn matches_completion(socket: &TcpStream) -> bool {
    // accept already peeked through the newline. Check the original target
    // before read_request lowercases the headers, including the request line.
    const PREFIX: &[u8] = b"POST /v1/chat/completions ";
    let mut bytes = [0; PREFIX.len()];
    let n = socket.peek(&mut bytes).await.unwrap();
    &bytes[..n] == PREFIX
}

#[tokio::test]
async fn replay_rejects_wrong_case_in_completion_path() -> anyhow::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let mut client = TcpStream::connect(listener.local_addr()?).await?;
    client
        .write_all(b"POST /v1/CHAT/completions HTTP/1.1\r\nContent-Length: 0\r\n\r\n")
        .await?;
    let socket = model_fixture::accept(&listener, |_| None).await;
    assert!(!matches_completion(&socket).await);
    Ok(())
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
        json!({"role":"system","content":system}),
        json!({"role":"user","content":"search"}),
    ];
    if let Some((mut tool, result)) = continuation {
        tool.as_object_mut().unwrap().remove("index");
        messages.push(json!({"role":"assistant","content":"","tool_calls":[tool]}));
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
    // Exercise durable replay across restarts, not just within one chat.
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
    let graph = Arc::new(KnowledgeGraph::new(std::env::current_dir()?)?);
    let committed = graph
        .lookup_mutation(&slot)?
        .map(|r| (r.operation_id, r.node));
    assert_eq!(committed.is_some(), id != "interrupted");
    graph.refresh_search(&CancellationToken::new())?;
    let mut changes = graph.subscribe_changes();
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let agent = GraphAgent::new(&url, graph.clone(), queue.clone(), None, "system")?;
    let mut tool = call(0, "upsert_node", args.clone());
    tool["id"] = json!(id);
    let response = delta(json!({"role":"assistant","tool_calls":[tool]}), Value::Null)
        + &delta(json!({}), json!("tool_calls"))
        + "data: [DONE]\n\n";
    let mut run = start_bound(
        LemonadeConnection::external(&url)?,
        graph.clone(),
        queue,
        binding,
    );
    let (mut socket, first) = completion(&listener).await;
    assert_eq!(first, request(&agent, &graph, None));
    reply(&mut socket, "text/event-stream", &response, 0).await;
    let (mut socket, continuation) = completion(&listener).await;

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
    let (op, node) = (receipt.operation_id, receipt.node);
    let nodes = graph.find_by_name_only("Moonhaven")?;
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].id, receipt.node);
    assert_eq!(nodes[0].object_type, "location");
    // Build both expected results from SQLite, never from an observed request.
    let result = if let Some(original) = committed {
        assert_eq!((op, node), original);
        format!(
            "Committed {op} (replay). node_id: {node}. Fields: /name /object_type Do not repeat the write. Keyword search current. Semantic indexing unavailable (no verified provider)."
        )
    } else {
        format!(
            "Committed {op}. Created node \"Moonhaven\" (location). node_id: {node}. Fields: /name /object_type Affected: [{node}]. Do not repeat the write. Keyword search current. Semantic indexing unavailable (no provider)."
        )
    };
    assert_eq!(content, result);
    let mut expected = request(&agent, &graph, Some((tool, &result)));
    assert_eq!(continuation, expected);
    // No reply on the first delivery. The negative replay differs only by ID.
    if id == "wrong-result-id" {
        expected["messages"][3]["tool_call_id"] = json!("stale-id");
    }
    if committed.is_some() && continuation == expected {
        let done = delta(json!({"role":"assistant","content":"saved"}), Value::Null)
            + &delta(json!({}), json!("stop"))
            + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &done, 0).await;
    } else {
        socket
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
    }
    let outcome = run.completion.await;
    if committed.is_none() {
        changes.try_recv()?;
    }
    assert!(matches!(
        changes.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));
    if id == "retried" {
        assert!(
            matches!(run.events.recv().await,Some(ChatEvent::TextDelta(text)) if text=="saved")
        );
        assert_eq!(outcome.unwrap().as_deref(), Some("saved"));
    } else {
        assert!(
            matches!(outcome, Err(ChatRunError::Provider(ref message)) if message.contains("404")),
            "{outcome:?}"
        );
    }
    Ok(())
}
