use super::*;
use crate::{
    AgentRunRequest, WriteAttempt,
    tests::ordinary::{call, delta, receive, reply},
};
use tokio::{net::TcpListener, time::timeout};
use u_forge_core::{lemonade::ChatRunContext, queue::InferenceQueueBuilder};

/// Drive production dispatch against a scripted provider, retaining both sides
/// of the transport so we can check desktop events against fitted requests.
async fn run(
    mode: AssistantMode,
    responses: &[String],
) -> Result<(Vec<Value>, Vec<ChatEvent>, Vec<WriteAttempt>)> {
    let (graph, _dir, ..) = crate::tests::graph_with_edge_contract();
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
    let (mut run, report) = agent.start_bound_reported(request, None, binding);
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
        let answer = run.completion.await.unwrap().unwrap();
        assert!(answer.starts_with("Done."), "{answer}");
        Ok((requests, events, report.resolve()))
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires UFORGE_TEST_PI_PLUGIN from the Makefile's PI_PLUGIN"]
async fn desktop_script_events_pair_with_native_codemode_results() -> Result<()> {
    use crate::{WriteOperation, tests::saved_writes::saved_receipt};

    let args = [
        json!({"action":"list"}),
        json!({"action":"help"}),
        json!({"action":"execute","code":
            "await graph.upsert_node({name:'Dusk',object_type:'location'}); await graph.upsert_node({name:'Missing type'});"}),
        json!({"code":"return {sourceIds:{Dusk:(await graph.resolve('Dusk')).id}};"}),
    ];
    let calls = args
        .iter()
        .enumerate()
        .map(|(i, a)| call(i, "codemode", a.clone()))
        .collect::<Vec<_>>();
    let body = delta(json!({"tool_calls":calls}), json!("tool_calls"));
    let answer = delta(json!({"content":"Done."}), json!("stop"));
    let (requests, events, attempts) = run(AssistantMode::Code, &[body, answer]).await?;
    let messages = requests[1]["messages"].as_array().unwrap();
    let (previous, results) = messages.split_at(messages.len() - args.len());
    let wire_calls = previous.last().unwrap()["tool_calls"].as_array().unwrap();
    assert_eq!(wire_calls.len(), args.len());
    let mut envelopes = vec![];
    for (i, name) in ["codemode", "codemode", "run_js", "run_js"]
        .into_iter()
        .enumerate()
    {
        let id = format!("call-{i}");
        let wire = &wire_calls[i];
        assert_eq!(wire["id"], id);
        assert_eq!(wire["function"]["name"], "codemode");
        assert_eq!(wire["function"]["arguments"], args[i].to_string());
        assert_eq!(results[i]["tool_call_id"], id);
        let content = results[i]["content"].as_str().unwrap();
        assert_eq!(
            events[i],
            ChatEvent::ToolCallStart {
                internal_id: id.clone(),
                name: name.into(),
                args_display: args[i].to_string(),
            }
        );
        assert_eq!(
            events[i + args.len()],
            ChatEvent::ToolResult {
                internal_id: id,
                content: content.into(),
            }
        );
        if name == "run_js" {
            envelopes.push(serde_json::from_str::<Value>(content)?);
        }
    }
    let receipt = saved_receipt(&attempts[0], 1, WriteOperation::UpsertNode, false);
    let failed = &envelopes[0];
    assert!(failed["error"].is_string() && !failed["value"].is_string());
    assert_eq!(failed["committed"], json!([receipt]));
    assert_eq!(failed["refused"], json!([2]));
    let success = &envelopes[1];
    assert_eq!(success["refused"], json!([]));
    let value: Value = serde_json::from_str(success["value"].as_str().unwrap())?;
    assert_eq!(value["sourceIds"]["Dusk"], receipt["node_id"]);
    Ok(())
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
        let body = part(id, name, r#"{"query":"guar"#)
            + &part(next_id, next_name, r#"dian"}"#)
            + &delta(json!({}), json!("tool_calls"));
        let answer = delta(json!({"content":"Done."}), json!("stop"));
        let (requests, events, _) = run(AssistantMode::Tool, &[body, answer]).await?;
        let messages = requests[1]["messages"].as_array().unwrap();
        let result = messages.last().unwrap();
        assert_eq!(result["tool_call_id"], "c1");
        let content = result["content"].as_str().unwrap();
        assert!(content.contains("Guardian"), "{content}");
        assert_eq!(
            &events[..2],
            &[
                ChatEvent::ToolCallStart {
                    internal_id: "c1".into(),
                    name: "search_fts".into(),
                    args_display: r#"{"query":"guardian"}"#.into(),
                },
                ChatEvent::ToolResult {
                    internal_id: "c1".into(),
                    content: content.into(),
                },
            ]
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
        let (_, events, _) = run(AssistantMode::Tool, &[body]).await?;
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
