use super::*;
use futures::stream;
use rig::{
    completion::message::{
        CallId, ToolCall, ToolFunction, ToolName, ToolResult, ToolResultContent,
    },
    streaming::Part,
};
use u_forge_core::queue::{CancellationToken, InferenceError};

type Item = MultiTurnStreamItem;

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
async fn code_mode_rejects_text_only_completion_without_streaming_it() {
    let items = [
        Item::StreamAssistantItem(rig::streaming::Item::Event(StreamEvent::Text {
            part: Part::new(0),
            text: "direct".into(),
        })),
        Item::FinalResponse(rig::agent::PromptResponse::new(
            "direct",
            Default::default(),
        )),
    ];
    let mut handle = context().start(move |sink| async move {
        let budget = ContextHook::new(
            &AgentParams {
                assistant_mode: AssistantMode::Code,
                ..Default::default()
            },
            Default::default(),
            "system".into(),
            "",
            crate::estimate_tokens(""),
        );
        drive_turns(
            Box::pin(stream::iter(items.into_iter().map(Ok))),
            &sink,
            &budget,
        )
        .await
    });
    assert!(handle.events.recv().await.is_none());
    assert!(
        matches!(handle.completion.await, Err(ChatRunError::Agent(message)) if message.contains("run_js"))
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
async fn unchanged_tool_call_ends_with_repeat_not_rig_failure() {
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

#[test]
fn pending_repeat_observation_does_not_mask_completion_error() {
    let error = PromptError::Provider(rig::error::ProviderError::from_transport_error(
        rig::http_client::Error::Permanent("upstream unavailable".into()),
    ));
    let result = agent_error(
        error,
        Some(BudgetTermination::Repeat("repeat".into())),
        Default::default(),
    );
    assert!(
        matches!(result, ChatRunError::Provider(message) if message.contains("upstream unavailable"))
    );
}

fn context() -> ChatRunContext {
    ChatRunContext {
        profile: None,
        cancellation: CancellationToken::new(),
    }
}

fn run(stream: StreamingResult) -> ChatRunHandle {
    context().start(move |sink| async move {
        let budget = ContextHook::new(
            &Default::default(),
            Default::default(),
            "system".into(),
            "",
            crate::estimate_tokens(""),
        );
        drive_turns(stream, &sink, &budget).await
    })
}

fn call(id: &str) -> Item {
    Item::ToolCall {
        tool_call: ToolCall::from_wire(
            id,
            ToolFunction::new(ToolName::new("upsert_node").unwrap(), serde_json::json!({})),
        ),
    }
}

fn result(id: &str) -> Item {
    Item::ToolResult {
        tool_result: ToolResult {
            call: CallId::from_wire(id),
            name: ToolName::new("upsert_node").unwrap(),
            content: vec![ToolResultContent::text("ok")],
            is_error: false,
        },
    }
}

#[tokio::test]
async fn batch_preserves_correlation_and_chronology() {
    let items = [
        Item::StreamAssistantItem(rig::streaming::Item::Event(StreamEvent::Reasoning {
            part: Part::new(0),
            text: "plan".into(),
        })),
        Item::StreamAssistantItem(rig::streaming::Item::Event(StreamEvent::Text {
            part: Part::new(1),
            text: "before".into(),
        })),
        call("1"),
        call("2"),
        result("1"),
        result("2"),
        Item::FinalResponse(rig::agent::PromptResponse::new(
            "fallback",
            Default::default(),
        )),
    ];
    let stream = stream::iter(items.into_iter().map(Ok));
    let mut handle = run(Box::pin(stream));
    let mut events = vec![];
    while let Some(event) = handle.events.recv().await {
        events.push(event);
    }
    assert!(
        matches!(events.as_slice(), [ChatEvent::ReasoningDelta(r), ChatEvent::TextDelta(t), ChatEvent::ToolCallStart {internal_id: a,..}, ChatEvent::ToolCallStart {internal_id:b,..}, ChatEvent::ToolResult {internal_id:c,..}, ChatEvent::ToolResult {internal_id:d,..}, ChatEvent::AgentDiagnostics(_)] if r == "plan" && t == "before" && a == c && b == d && a != b)
    );
    assert_eq!(
        handle.completion.await.unwrap().as_deref(),
        Some("fallback")
    );
}

#[tokio::test]
async fn supersession_interrupts_pending_turn_after_tool_result() {
    let tools = stream::once(async { Ok(call("1")) })
        .chain(stream::once(async move { Ok(result("1")) }))
        .chain(stream::once(async { std::future::pending().await }));
    let mut handle = run(Box::pin(tools));
    assert!(matches!(
        handle.events.recv().await,
        Some(ChatEvent::ToolCallStart { .. })
    ));
    assert!(matches!(
        handle.events.recv().await,
        Some(ChatEvent::ToolResult { .. })
    ));
    handle.cancellation.supersede();
    assert!(matches!(
        handle.completion.await,
        Err(ChatRunError::Interrupted(InferenceError::Superseded))
    ));
}

#[tokio::test]
async fn receiver_drop_interrupts_pending_tool_and_cancels_child_token() {
    let (resume, waiting) = tokio::sync::oneshot::channel::<()>();
    let stream = stream::once(async { Ok(call("write")) }).chain(stream::once(async {
        let _ = waiting.await;
        panic!("unobserved tool committed")
    }));
    let mut handle = run(Box::pin(stream));
    assert!(matches!(
        handle.events.recv().await,
        Some(ChatEvent::ToolCallStart { .. })
    ));
    drop(handle.events);
    let _ = resume.send(());
    assert!(matches!(
        handle.completion.await,
        Err(ChatRunError::ReceiverClosed)
    ));
    assert!(handle.cancellation.is_cancelled());
}
