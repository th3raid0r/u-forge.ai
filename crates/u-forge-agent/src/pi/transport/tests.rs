use super::*;
use crate::{
    AgentRunRequest,
    tests::ordinary::{delta, receive, reply},
};
use tokio::{net::TcpListener, time::timeout};
use u_forge_core::{lemonade::ChatRunContext, queue::InferenceQueueBuilder};

/// Drive production dispatch against a scripted provider, retaining both sides
/// of the transport so we can check desktop events against fitted requests.
async fn run(mode: AssistantMode, responses: &[String]) -> Result<(Vec<Value>, Vec<ChatEvent>)> {
    let (_dir, graph) = world()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let binding = graph.begin_mutation_run(None, true)?;
    let agent = Arc::new(GraphAgent::new(
        &url,
        graph,
        Arc::new(InferenceQueueBuilder::new().build()),
        None,
        "system",
    )?);
    let request = AgentRunRequest {
        model_id: "model".into(),
        prompt: "Search.".into(),
        history: vec![],
        reasoning: ReasoningPolicy::Default,
        params: AgentParams {
            assistant_mode: mode,
            ..Default::default()
        },
        context: ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
    };
    let (mut run, _) = agent.start_bound_reported(request, None, binding);
    timeout(std::time::Duration::from_secs(10), async {
        let mut requests = vec![];
        for body in responses {
            let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
            requests.push(request);
            let body = format!("{body}data: [DONE]\n\n");
            reply(&mut socket, "text/event-stream", &body, 0).await;
        }
        let mut events = vec![];
        while let Some(event) = run.events.recv().await {
            events.push(event);
        }
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("Done."));
        Ok((requests, events))
    })
    .await?
}

#[tokio::test]
async fn repeated_or_fragmented_metadata_delivers_one_search() -> Result<()> {
    let part = |id, name, args| {
        let call = json!({"index":0,"type":"function","id":id,
            "function":{"name":name,"arguments":args}});
        delta(json!({"tool_calls":[call]}), Value::Null)
    };
    for [(id, name), (next_id, next_name)] in [
        [("c1", "search_fts"), ("c1", "search_fts")],
        [("c", "search_"), ("1", "fts")],
    ] {
        let body = part(id, name, r#"{"query":"co"#)
            + &part(next_id, next_name, r#"ral"}"#)
            + &delta(json!({}), json!("tool_calls"));
        let answer = delta(json!({"content":"Done."}), json!("stop"));
        let (requests, events) = run(AssistantMode::Tool, &[body, answer]).await?;
        let messages = requests[1]["messages"].as_array().unwrap();
        let result = messages.last().unwrap();
        assert_eq!(result["tool_call_id"], "c1");
        let content = result["content"].as_str().unwrap();
        assert!(content.contains(LOCATION), "{content}");
        assert!(
            matches!(&events[..], [
            ChatEvent::ToolCallStart { internal_id, name, args_display },
            ChatEvent::ToolResult { internal_id: paired, content: delivered },
            ..
        ] if internal_id == "c1" && paired == internal_id && name == "search_fts"
            && args_display == r#"{"query":"coral"}"# && delivered == content),
            "{events:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn usage_is_the_latest_report_once_or_absent() -> Result<()> {
    let usage = json!({"prompt_tokens":7,"completion_tokens":3,"total_tokens":10});
    let expected = ChatUsage {
        prompt_tokens: 7,
        completion_tokens: 3,
        total_tokens: 10,
    };
    let early = json!({"prompt_tokens":7,"completion_tokens":1,"total_tokens":8});
    let trailer = format!("data: {}\n\n", json!({"choices":[],"usage":usage}));
    for (snapshot, suffix, reported) in [
        (&usage, trailer.as_str(), true),
        (&early, trailer.as_str(), true),
        (&Value::Null, trailer.as_str(), true),
        (&usage, "", true),
        (&Value::Null, "", false),
    ] {
        let finish = json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":snapshot});
        let body =
            delta(json!({"content":"Done."}), Value::Null) + &format!("data: {finish}\n\n{suffix}");
        let (_, events) = run(AssistantMode::Tool, &[body]).await?;
        let reports = events
            .into_iter()
            .filter_map(|event| match event {
                ChatEvent::Usage(usage) => Some(usage),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(reports, reported.then_some(expected.clone()).as_slice());
    }
    Ok(())
}
