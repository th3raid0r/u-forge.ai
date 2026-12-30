use super::*;
use crate::{
    AgentRunRequest, WriteAttempt,
    tests::ordinary::{call, delta, receive, reply},
};
use tokio::{net::TcpListener, time::timeout};
use u_forge_core::{
    ChunkType,
    lemonade::{ChatRunContext, ChatRunOutcome},
    queue::InferenceQueueBuilder,
};

mod awaited;
mod chat_mode;
mod documents;
mod parallel;

struct Exchange {
    requests: Vec<Value>,
    events: Vec<ChatEvent>,
    attempts: Vec<WriteAttempt>,
    outcome: ChatRunOutcome,
}

/// Drive production dispatch against a scripted provider, retaining both sides
/// of the transport so we can check desktop events against fitted requests.
async fn exchange(mode: AssistantMode, responses: &[String]) -> Result<Exchange> {
    configured_exchange(mode, responses, |agent| agent).await
}

async fn configured_exchange(
    mode: AssistantMode,
    responses: &[String],
    configure: impl FnOnce(GraphAgent) -> GraphAgent,
) -> Result<Exchange> {
    let (graph, _dir, guardian, ..) = crate::tests::graph_with_edge_contract();
    graph.add_text_chunk(guardian, "Coral reef".into(), ChunkType::UserNote)?;
    let params = AgentParams {
        assistant_mode: mode,
        ..Default::default()
    };
    exchange_on(graph, params, "Search.", responses, configure).await
}

async fn exchange_on(
    graph: Arc<u_forge_core::KnowledgeGraph>,
    params: AgentParams,
    prompt: &str,
    responses: &[String],
    configure: impl FnOnce(GraphAgent) -> GraphAgent,
) -> Result<Exchange> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let binding = graph.begin_mutation_run(None, true)?;
    let agent = Arc::new(configure(GraphAgent::new(
        &url,
        graph,
        Arc::new(InferenceQueueBuilder::new().build()),
        None,
        "system",
    )?));
    let request = AgentRunRequest {
        model_id: "model".into(),
        prompt: prompt.into(),
        history: vec![],
        reasoning: ReasoningPolicy::Default,
        params,
        context: ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
    };
    let (mut run, report) = agent.start_bound_reported(request, None, binding);
    timeout(std::time::Duration::from_secs(10), async {
        let mut requests = vec![];
        for body in responses {
            let (mut socket, request) = tokio::select! {
                request = receive(&listener, "/v1/chat/completions") => request,
                result = run.completion.clone() => panic!("missing request: {result:?}"),
            };
            requests.push(request);
            let body = format!("{body}data: [DONE]\n\n");
            reply(&mut socket, "text/event-stream", &body, 0).await;
        }
        let mut events = vec![];
        while let Some(event) = run.events.recv().await {
            events.push(event);
        }
        let outcome = run.completion.await;
        Ok(Exchange {
            requests,
            events,
            attempts: report.resolve(),
            outcome,
        })
    })
    .await?
}

async fn run(
    mode: AssistantMode,
    responses: &[String],
) -> Result<(Vec<Value>, Vec<ChatEvent>, Vec<WriteAttempt>)> {
    let exchange = exchange(mode, responses).await?;
    let answer = exchange.outcome.unwrap().unwrap();
    assert!(answer.starts_with("Done."), "{answer}");
    Ok((exchange.requests, exchange.events, exchange.attempts))
}

fn malformed(index: usize, name: &str, text: &str) -> Value {
    let mut tool = call(index, name, Value::Null);
    tool["function"]["arguments"] = json!(text);
    tool
}

#[tokio::test]
async fn malformed_arguments_get_paired_errors_without_losing_siblings() -> Result<()> {
    let calls = [
        call(0, "search_fts", json!({"query":"coral"})),
        malformed(1, "search_fts", r#"{"query":"#),
        malformed(
            2,
            "upsert_node",
            r#"{"name":"Dusk","object_type":"location""#,
        ),
    ];
    let body = delta(json!({"tool_calls":calls}), json!("tool_calls"));
    let answer = delta(json!({"content":"Done."}), json!("stop"));
    let (requests, events, attempts) = run(AssistantMode::Tool, &[body, answer]).await?;
    assert!(attempts.is_empty(), "{attempts:?}");
    let messages = requests[1]["messages"].as_array().unwrap();
    let results = &messages[messages.len() - calls.len()..];
    for (i, result) in results.iter().enumerate() {
        let id = format!("call-{i}");
        assert_eq!(result["tool_call_id"], id);
        let content = result["content"].as_str().unwrap();
        let expected = if i == 0 {
            "Guardian"
        } else {
            "Validation failed"
        };
        assert!(content.contains(expected), "{result}");
        assert_eq!(
            events[i + calls.len()],
            ChatEvent::ToolResult {
                internal_id: id,
                content: content.into(),
            }
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires UFORGE_TEST_PI_PLUGIN from the Makefile's PI_PLUGIN"]
async fn malformed_code_does_not_satisfy_required_execution() -> Result<()> {
    let code = malformed(0, "codemode", r#"{"code":"return 42;""#);
    let body = delta(json!({"tool_calls":[code]}), json!("tool_calls"));
    let answer = delta(json!({"content":"Done."}), json!("stop"));
    let exchange = exchange(AssistantMode::Code, &[body, answer]).await?;
    let messages = exchange.requests[1]["messages"].as_array().unwrap();
    let result = messages.last().unwrap();
    assert_eq!(result["tool_call_id"], "call-0");
    assert!(
        result["content"]
            .as_str()
            .unwrap()
            .contains("Validation failed"),
        "{result}"
    );
    assert!(
        matches!(&exchange.outcome, Err(ChatRunError::Agent(reason))
        if reason.contains("requires successful script")),
        "{:?}",
        exchange.outcome
    );
    assert!(
        !exchange
            .events
            .iter()
            .any(|e| matches!(e, ChatEvent::TextDelta(_)))
    );
    Ok(())
}

#[tokio::test]
async fn malformed_sse_chunk_is_still_a_provider_failure() -> Result<()> {
    let write = call(
        0,
        "upsert_node",
        json!({"name":"Dusk","object_type":"location"}),
    );
    let body = delta(json!({"tool_calls":[write]}), json!("tool_calls")) + "data: {\n\n";
    let exchange = exchange(AssistantMode::Tool, &[body]).await?;
    assert!(matches!(exchange.outcome, Err(ChatRunError::Provider(_))));
    assert!(exchange.attempts.is_empty());
    assert!(exchange.events.is_empty(), "{:?}", exchange.events);
    Ok(())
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
async fn equal_id_fragments_keep_sibling_results_distinct() -> Result<()> {
    let mut first = call(0, "search_fts", json!({"query":"coral"}));
    first["id"] = json!("1");
    let part = |name, args| json!({"index":1,"id":"1","type":"function","function":{"name":name,"arguments":args}});
    let start = part("search_", r#"{"query":"sanc"#);
    let end = part("fts", r#"tum"}"#);
    let body = delta(json!({"tool_calls":[first, start]}), Value::Null)
        + &delta(json!({"tool_calls":[end]}), json!("tool_calls"));
    let answer = delta(json!({"content":"Done."}), json!("stop"));
    let (requests, events, _) = run(AssistantMode::Tool, &[body, answer]).await?;
    let messages = requests[1]["messages"].as_array().unwrap();
    let (previous, results) = messages.split_at(messages.len() - 2);
    let calls = &previous.last().unwrap()["tool_calls"];
    for (i, (id, query, hit)) in [("1", "coral", "Guardian"), ("11", "sanctum", "Sanctum")]
        .into_iter()
        .enumerate()
    {
        assert_eq!(calls[i]["id"], id);
        assert_eq!(results[i]["tool_call_id"], id);
        let content = results[i]["content"].as_str().unwrap();
        assert!(content.contains(hit), "{content}");
        assert_eq!(
            events[i],
            ChatEvent::ToolCallStart {
                internal_id: id.into(),
                name: "search_fts".into(),
                args_display: json!({"query":query}).to_string(),
            }
        );
        assert_eq!(
            events[2 + i],
            ChatEvent::ToolResult {
                internal_id: id.into(),
                content: content.into(),
            }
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
