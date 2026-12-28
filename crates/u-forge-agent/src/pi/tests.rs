use super::*;
use rpi_agent::async_stream_fn;
use rpi_ai::{
    Provider,
    providers::faux::{FauxProvider, FauxScript, FauxStep},
};
use serde_json::json;

fn snapshot(graph: &u_forge_core::KnowledgeGraph) -> transport::Snapshot {
    transport::Snapshot {
        history: vec![],
        model: "model".into(),
        ontology: graph.ontology(),
        reasoning: u_forge_core::ReasoningPolicy::Disabled,
        params: crate::AgentParams {
            seed: Some(7),
            temperature: Some(0.25),
            max_tokens: Some(8192),
            assistant_mode: AssistantMode::Code,
            ..Default::default()
        },
        prompt: "coral".into(),
    }
}

fn assert_snapshot(body: &Value, tools: &Value) {
    assert_eq!(body["temperature"], 0.25);
    assert_eq!(body["seed"], 7);
    assert_eq!(body["model"], "model");
    assert_eq!(body["enable_thinking"], false);
    assert_eq!(&body["tools"], tools);
}

#[test]
fn continuation_refits_the_loaded_window() -> Result<()> {
    check_fit(vec![])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn continuation_refits_the_loaded_window_and_keeps_the_snapshot() -> Result<()> {
    let code = native()?;
    assert_eq!(code.schema().name, "codemode");
    check_fit(vec![code.schema().clone()])
}

fn check_fit(tools: Vec<rpi_ai::Tool>) -> Result<()> {
    use rpi_ai::{Context, Message, UserMessage};
    let (_dir, graph) = world()?;
    let snapshot = snapshot(&graph);
    let expected = tools
        .iter()
        .map(|tool| json!({"type":"function", "function":tool}))
        .collect::<Value>();
    let mut context = Context::new(vec![Message::User(UserMessage::new("coral", 0))]);
    context.tools = tools;
    let (first, initial) = snapshot.fit(&context, Some(2048), false)?;
    context.messages.extend(serde_json::from_value::<Vec<Message>>(json!([
        {"role":"assistant","api":"openai-completions","provider":"lemonade","model":"model","timestamp":0,
          "content":[{"type":"toolCall","id":"c1","name":"codemode","arguments":{"code":SCRIPT}}],
          "usage":rpi_ai::Usage::zero(),"stopReason":"tooluse"},
        {"role":"toolResult","toolCallId":"c1","toolName":"codemode","content":[{"type":"text","text":LOCATION.repeat(30)}],"isError":false,"timestamp":0}
    ]))?);
    let (next, continued) = snapshot.fit(&context, Some(2048), false)?;
    assert!(continued > initial && next["max_tokens"].as_u64() < first["max_tokens"].as_u64());
    assert!(continued + next["max_tokens"].as_u64().unwrap() as usize <= 2048);
    assert_eq!(next["messages"][2]["tool_call_id"], "c1");
    assert_eq!(next["messages"][2]["content"], LOCATION.repeat(30));
    assert_snapshot(&first, &expected);
    assert_snapshot(&next, &expected);
    assert_eq!(first["tool_choice"], "required");
    assert!(next.get("tool_choice").is_none());
    // With identical messages and tools, the reminder is the only system
    // text in this world. Its entire cost must come out of generation.
    let (cited, input) = snapshot.fit(&context, Some(2048), true)?;
    let reminder = &cited["messages"][0];
    assert_eq!(reminder["role"], "system");
    let cost = crate::budget::estimate_tokens(reminder["content"].as_str().unwrap()).tokens;
    assert!(cost > 0);
    assert_eq!(input, continued + cost);
    assert_eq!(
        cited["max_tokens"].as_u64().unwrap() + cost as u64,
        next["max_tokens"].as_u64().unwrap()
    );
    assert!(snapshot.fit(&context, Some(continued - 1), false).is_err());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn rejected_code_continuation_never_publishes_answer_deltas() -> Result<()> {
    use crate::tests::ordinary::{call, delta, receive, reply};
    use u_forge_core::lemonade::{ChatEvent, ChatRunContext, ChatRunError, LemonadeConnection};

    let (_dir, graph) = world()?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let connection = Arc::new(LemonadeConnection::external(&url)?);
    let context = ChatRunContext {
        profile: None,
        cancellation: Default::default(),
    };
    let tool = read::Search::new(
        graph.clone(),
        AssistantMode::Code,
        context.cancellation.clone(),
    );
    let expected = json!([{"type":"function","function":native()?.schema()}]);
    let mut run = context.start_assistant(move |mut sink| async move {
        let request = snapshot(&graph);
        let chat = sink.agent_chat(connection, &request.model).await.unwrap();
        transport::drive(
            request,
            transport::Route::Ordinary(Box::new(chat), None),
            sink,
            Arc::new(tool),
        )
        .await
        .map(Some)
        .map_err(|err| ChatRunError::Agent(err.to_string()))
    });

    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let list = call(0, "codemode", json!({"action":"list"}));
        for (message, finish) in [
            (json!({"role":"assistant","tool_calls":[list]}), "tool_calls"),
            (json!({"role":"assistant","content":"must not escape"}), "stop"),
        ] {
            let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
            assert_snapshot(&request, &expected);
            if finish == "stop" {
                assert_eq!(request["messages"][2]["tool_call_id"], "call-0");
            }
            let body = delta(message, Value::Null) + &delta(json!({}), json!(finish)) + "data: [DONE]\n\n";
            reply(&mut socket, "text/event-stream", &body, 0).await;
        }
        let mut listed = false;
        while let Some(event) = run.events.recv().await {
            match event {
                ChatEvent::TextDelta(text) => anyhow::bail!("leaked answer delta: {text}"),
                ChatEvent::ToolResult {content, ..} => listed = content.contains("search_fts"),
                _ => (),
            }
        }
        ensure!(listed, "expected the real nested tool catalog");
        let outcome = run.completion.await;
        ensure!(matches!(&outcome, Err(ChatRunError::Agent(reason)) if reason.contains("requires successful script")), "{outcome:?}");
        Ok(())
    }).await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn hybrid_shares_bound_writes_across_direct_tools_and_scripts() -> Result<()> {
    use crate::{
        AgentRunRequest, GraphAgent,
        tests::ordinary::{call, delta, receive, reply},
    };
    use u_forge_core::{lemonade::ChatRunContext, queue::InferenceQueueBuilder};

    let (graph, _dir, ..) = crate::tests::graph_with_edge_contract();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let agent = Arc::new(GraphAgent::new(
        &url,
        graph.clone(),
        Arc::new(InferenceQueueBuilder::new().build()),
        None,
        "",
    )?);
    let binding = graph.begin_mutation_run(None, true)?;
    let request = AgentRunRequest {
        model_id: "model".into(),
        prompt: "Record both.".into(),
        history: vec![],
        reasoning: u_forge_core::ReasoningPolicy::Default,
        params: crate::AgentParams {
            assistant_mode: AssistantMode::Hybrid,
            ..Default::default()
        },
        context: ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
    };
    let (run, report) = agent.start_bound_reported(request, None, binding);
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let write = call(0, "upsert_node", json!({"name":"Dawn","object_type":"location"}));
        let script = call(1, "codemode", json!({"code":
            "await graph.upsert_node({name:'Dusk',object_type:'location'});
             const input = {query:'Dawn'};
             return [await tools.search_fts(input), await tools.search_hybrid(input), await tools.search_semantic(input)];"}));
        let search = call(2, "search_fts", json!({"query":"Dawn"}));
        for (message, finish) in [
            (json!({"role":"assistant","tool_calls":[write,script,search]}), "tool_calls"),
            (json!({"role":"assistant","content":"Recorded."}), "stop"),
        ] {
            let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
            assert_eq!(request["tools"].as_array().unwrap().len(), 7);
            assert!(request.get("tool_choice").is_none());
            if finish == "stop" {
                let messages = request["messages"].as_array().unwrap();
                let direct = &messages[messages.len()-3];
                assert_eq!(direct["tool_call_id"], "call-0");
                assert!(direct["content"].as_str().unwrap().contains("Committed"), "{direct}");
                let nested = &messages[messages.len()-2];
                assert_eq!(nested["tool_call_id"], "call-1");
                let result: Value = serde_json::from_str(nested["content"].as_str().unwrap())?;
                assert_eq!(result["committed"].as_array().unwrap().len(), 1, "{result}");
                let evidence: Vec<String> = serde_json::from_str(result["value"].as_str().unwrap())?;
                assert_eq!(evidence.len(), 3);
                for hit in &evidence[..2] {
                    assert!(hit.contains("Dawn (location) [id: ") && !hit.contains("[cite: "), "{hit}");
                }
                assert!(evidence[2].starts_with("Semantic search is unavailable"), "{evidence:?}");
                let ordinary = messages.last().unwrap();
                assert_eq!(ordinary["tool_call_id"], "call-2");
                assert!(ordinary["content"].as_str().unwrap().contains("[cite: location:dawn]"), "{ordinary}");
            }
            let body = delta(message, Value::Null) + &delta(json!({}), json!(finish)) + "data: [DONE]\n\n";
            reply(&mut socket, "text/event-stream", &body, 0).await;
        }
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("Recorded."));
        let attempts = report.resolve();
        assert_eq!(attempts.len(), 2);
        assert_eq!(attempts[0].script_call, None);
        assert_eq!(attempts[1].script_call, Some(1));
        Ok(())
    }).await?
}

fn scripted(mut steps: Vec<FauxStep>) -> Turn {
    steps.push(FauxStep::text("answer"));
    let script = FauxScript::new();
    script.set_responses(steps);
    let provider = FauxProvider::new(script);
    Turn::new(
        provider.default_model().clone(),
        async_stream_fn(move |model, context, opts| {
            let provider = provider.clone();
            Box::pin(async move { provider.stream_simple(model, context, opts).await })
        }),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn nested_read_reaches_sqlite_and_hybrid_keeps_direct_search() -> Result<()> {
    let (_dir, graph) = world()?;
    for mode in [
        AssistantMode::Code,
        AssistantMode::Hybrid,
        AssistantMode::Tool,
    ] {
        let search = Arc::new(read::Search::new(
            graph.clone(),
            mode,
            u_forge_core::queue::CancellationToken::new(),
        ));
        let steps = if mode == AssistantMode::Code {
            vec![
                FauxStep::tool_call("codemode", json!({"action":"list"})),
                FauxStep::tool_call("codemode", json!({"action":"execute","code":SCRIPT})),
            ]
        } else {
            vec![FauxStep::tool_call("search_fts", json!({"query":"coral"}))]
        };
        let history = prompt(
            |_| scripted(steps),
            mode,
            vec![search],
            || {
                if mode == AssistantMode::Code {
                    native()
                } else {
                    anyhow::bail!("unavailable")
                }
            },
            "read",
        )
        .await?;
        assert!(
            history.iter().any(
                |msg| matches!(msg,AgentMessage::ToolResult(r) if !r.is_error &&
            rpi_ai::Content::text_only(&r.content, "").contains(LOCATION))
            ),
            "{history:?}"
        );
    }
    Ok(())
}

#[cfg(target_arch = "x86_64")]
mod macros;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod scripts;

#[cfg(target_arch = "x86_64")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn asterion_scripted_comparison() -> Result<()> {
    super::live::ASTERION.scripted().await
}

fn native() -> Result<Arc<dyn AgentTool>> {
    plugin(Path::new(&std::env::var("UFORGE_TEST_PI_PLUGIN")?))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn code_requires_execution_not_listing_failure_or_a_previous_message() -> Result<()> {
    let execute = FauxStep::tool_call("codemode", json!({"code":"return 6 * 7;"}));
    let history = prompt(
        |_| scripted(vec![execute]),
        AssistantMode::Code,
        vec![],
        native,
        "compute",
    )
    .await?;
    assert!(
        history
            .iter()
            .any(|m| matches!(m, AgentMessage::ToolResult(r)
        if !r.is_error && r.details.as_ref().unwrap()["result"] == 42)),
        "{history:?}"
    );
    for steps in [
        vec![],
        vec![FauxStep::tool_call("codemode", json!({"action":"list"}))],
        vec![FauxStep::tool_call(
            "codemode",
            json!({"code":"throw Error('failed');"}),
        )],
    ] {
        let error = prompt(
            |_| {
                let mut turn = scripted(steps);
                turn.context.messages = history.clone();
                turn
            },
            AssistantMode::Code,
            vec![],
            native,
            "retry",
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("requires successful script"),
            "{error:#}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn only_code_depends_on_script_readiness() -> Result<()> {
    let missing = || plugin(Path::new("/missing/rpi-codemode.so"));
    prompt(
        |_| scripted(vec![]),
        AssistantMode::Tool,
        vec![],
        || panic!("Tool probed the plugin"),
        "read",
    )
    .await?;
    prompt(
        |_| scripted(vec![]),
        AssistantMode::Hybrid,
        vec![],
        missing,
        "read",
    )
    .await?;
    assert!(
        prompt(
            |_| scripted(vec![]),
            AssistantMode::Code,
            vec![],
            missing,
            "read"
        )
        .await
        .is_err()
    );
    Ok(())
}
