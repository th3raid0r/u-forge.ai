use super::*;
use u_forge_core::{AssistantMode, queue::CancellationToken};

async fn run_request(url: &str, params: AgentParams) -> ChatRunOutcome {
    let temp = tempfile::tempdir().unwrap();
    let graph = Arc::new(u_forge_core::KnowledgeGraph::new(temp.path()).unwrap());
    let queue = Arc::new(u_forge_core::queue::InferenceQueueBuilder::new().build());
    let agent = GraphAgent::new(url, graph, queue, None, "system").unwrap();
    let mut run = Arc::new(agent).start_run(AgentRunRequest {
        model_id: "model".into(),
        prompt: "search".into(),
        history: vec![],
        reasoning: ReasoningPolicy::Default,
        params,
        context: context(),
    });
    while run.events.recv().await.is_some() {}
    run.completion.await
}

#[tokio::test]
async fn code_mode_without_sibling_stops_before_provider_admission() {
    let params = AgentParams {
        assistant_mode: AssistantMode::Code,
        ..Default::default()
    };
    let result = run_request("http://127.0.0.1:1/v1", params).await;
    assert!(
        matches!(result, Err(ChatRunError::Agent(message)) if message.contains("native Pi Code Mode unavailable"))
    );
}

#[tokio::test]

async fn irreducible_context_is_not_a_provider_failure() {
    let mut params = AgentParams::default();
    params.budget.context_tokens = 1;
    let result = run_request("http://127.0.0.1:1/v1", params).await;
    assert!(
        matches!(result, Err(ChatRunError::ContextOverflow { diagnostics, .. }) if diagnostics.model_calls == 0)
    );
}

#[tokio::test]
async fn per_run_prompt_counts_against_the_context_window() {
    let mut params = AgentParams {
        system_prompt: Some("override ".repeat(20_000)),
        max_tokens: Some(64),
        ..Default::default()
    };
    params.budget.context_tokens = 16_384;
    let result = run_request("http://127.0.0.1:1/v1", params).await;
    assert!(
        matches!(result, Err(ChatRunError::ContextOverflow { diagnostics, .. }) if diagnostics.model_calls == 0)
    );
}

#[tokio::test]
async fn oversized_ceiling_still_stops_when_no_generation_space_remains() {
    let mut params = AgentParams {
        max_tokens: Some(32_768),
        ..Default::default()
    };
    params.budget.context_tokens = 128;
    let result = run_request("http://127.0.0.1:1/v1", params).await;
    assert!(
        matches!(result, Err(ChatRunError::ContextOverflow { diagnostics, reason })
        if diagnostics.model_calls == 0 && reason.contains("1 response token exceeds"))
    );
}

#[tokio::test]
async fn unchanged_tool_call_ends_with_repeat_stop() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            use u_forge_core::lemonade::model_fixture;
            let mut socket = model_fixture::accept(&listener, |path| {
                model_fixture::direct(path, "llamacpp", "chat")
            })
            .await;
            let mut bytes = [0; 8192];
            assert!(socket.read(&mut bytes).await.unwrap() > 0);
            let body = concat!(
                "data: {\"id\":\"chat\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"s\",\"type\":\"function\",\"function\":{\"name\":\"search_fts\",\"arguments\":\"{\\\"query\\\":\\\"lore\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"chat\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
                "data: [DONE]\n\n",
            );
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let mut params = AgentParams::default();
    params.budget.repeated_call_limit = 0;
    let outcome =
        tokio::time::timeout(std::time::Duration::from_secs(5), run_request(&url, params))
            .await
            .unwrap();
    assert!(
        matches!(outcome, Err(ChatRunError::RepeatStop { .. })),
        "{outcome:?}"
    );
    server.await.unwrap();
}

fn context() -> ChatRunContext {
    ChatRunContext {
        profile: None,
        cancellation: CancellationToken::new(),
    }
}
