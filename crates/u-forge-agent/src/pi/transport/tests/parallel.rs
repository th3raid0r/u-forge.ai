//! Two Pi tool loops and a queued stream share one warm Auto registration.
use super::*;
use crate::tests::ordinary::WAIT;
use u_forge_core::{
    ChatMessage, ChatRequest,
    lemonade::{
        BuiltProvider, Capability, CoordinatedChatProvider, LemonadeChatProvider,
        LemonadeConnection, LemonadeRuntime, LemonadeRuntimeProfile, ProviderSlot, model_fixture,
    },
    queue::InferenceError,
};

async fn post(listener: &TcpListener) -> (tokio::net::TcpStream, Value) {
    let socket = model_fixture::accept(listener, |path| {
        if path == "/v1/health" {
            return Some(json!({"status":"ok","all_models_loaded":[{
                "model_name":"model","recipe":"gufo",
                "parallel":{"requests":3,"kv":"per_request","context_tokens":65536}
            }]}));
        }
        model_fixture::direct(path, "gufo", "chat")
    })
    .await;
    model_fixture::read_request(socket, "/v1/chat/completions").await
}

#[tokio::test]
async fn auto_assistants_keep_distinct_results_while_a_queued_chat_drains() -> Result<()> {
    timeout(WAIT, overlap()).await?
}

async fn overlap() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let connection = Arc::new(LemonadeConnection::external(&url)?);
    let runtime = Arc::new(LemonadeRuntime::from_connection(connection.clone()));
    let profile = LemonadeRuntimeProfile::new("model", false, Default::default())
        .with_backend_profile("gufo", None, None);
    let queue = Arc::new(
        InferenceQueueBuilder::new()
            .with_provider(BuiltProvider {
                name: "chat".into(),
                weight: 1,
                capability: Capability::TextGeneration,
                provider: ProviderSlot::Chat(Box::new(CoordinatedChatProvider {
                    profile: profile.clone(),
                    runtime: runtime.clone(),
                    provider: LemonadeChatProvider::from_connection(connection.clone(), "model"),
                })),
            })
            .build(),
    );
    let (graph, _root, guardian, ..) = crate::tests::graph_with_edge_contract();
    graph.add_text_chunk(
        guardian,
        "The ferryman owes the guild three crossings.".into(),
        ChunkType::UserNote,
    )?;
    graph.add_text_chunk(
        guardian,
        "The lighthouse keeper silences the bell at dusk.".into(),
        ChunkType::UserNote,
    )?;
    let agent = Arc::new(GraphAgent::new_with_connection(
        connection.clone(),
        graph.clone(),
        queue.clone(),
        None,
        "system",
    )?);
    let queued = queue.submit_generate_stream(ChatRequest::new(vec![ChatMessage::user(
        "Who rules the port?",
    )]))?;
    let (mut peer, _) = post(&listener).await;
    let mut open = Vec::new();
    for query in ["ferryman", "lighthouse"] {
        let request = AgentRunRequest {
            model_id: "model".into(),
            prompt: format!("Look up the {query}."),
            history: vec![],
            reasoning: ReasoningPolicy::Default,
            params: AgentParams {
                assistant_mode: AssistantMode::Tool,
                ..Default::default()
            },
            context: ChatRunContext {
                profile: Some((runtime.clone(), profile.clone())),
                cancellation: Default::default(),
            },
        };
        let run = agent
            .clone()
            .start_bound_reported(request, None, graph.begin_mutation_run(None, false)?)
            .0;
        let (socket, _) = post(&listener).await;
        open.push((query, run, socket));
    }

    // Hold the cancelled HTTP exchange open through both real continuations.
    queued.cancel();
    assert!(matches!(
        queued.completion.await,
        Err(InferenceError::Cancelled)
    ));
    for (query, mut run, mut socket) in open.into_iter().rev() {
        let id = format!("lookup-{query}");
        let mut tool = call(0, "search_fts", json!({"query":query}));
        tool["id"] = json!(id);
        let body = delta(json!({"tool_calls":[tool]}), json!("tool_calls")) + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &body, 0).await;
        let (mut next, request) = post(&listener).await;
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages[messages.len() - 2]["tool_calls"][0]["id"], id);
        let result = messages.last().unwrap();
        assert_eq!(result["role"], "tool");
        assert_eq!(result["tool_call_id"], id);
        let content = result["content"].as_str().unwrap();
        assert!(content.contains(query), "{content}");
        let other = if query == "ferryman" {
            "lighthouse"
        } else {
            "ferryman"
        };
        assert!(!request.to_string().contains(other));
        let answer = delta(json!({"content":query}), json!("stop")) + "data: [DONE]\n\n";
        reply(&mut next, "text/event-stream", &answer, 0).await;
        let mut results = vec![];
        while let Some(event) = run.events.recv().await {
            if let ChatEvent::ToolResult {
                internal_id,
                content,
            } = event
            {
                results.push((internal_id, content));
            }
        }
        assert_eq!(results, [(id, content.to_owned())]);
        assert_eq!(run.completion.await.unwrap().as_deref(), Some(query));
    }
    let end = delta(json!({"content":"The council."}), json!("stop")) + "data: [DONE]\n\n";
    reply(&mut peer, "text/event-stream", &end, 0).await;
    connection.wait_for_serving_drain().await?;
    Ok(())
}
