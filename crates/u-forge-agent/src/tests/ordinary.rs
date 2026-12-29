//! Ordinary GraphAgent through Pi, Forge HTTP and real graph tools.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod asterion;
mod backfill;
mod cassette;
mod remote;
mod viewpoint;
use super::*;
use crate::AgentRunRequest;
use serde_json::Value;
use std::time::Duration;
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    time::timeout,
};
use u_forge_core::lemonade::model_fixture::read_request;
use u_forge_core::{
    ReasoningPolicy,
    lemonade::{
        ChatEvent, ChatRunContext, ChatRunError, ChatRunHandle, LemonadeConnection,
        LemonadeOwnership, LemonadeRuntime, LemonadeRuntimeProfile, LemonadeSttProvider,
        LemonadeTimeouts,
    },
    queue::InferenceError,
};

pub(crate) const WAIT: Duration = Duration::from_secs(10);
pub(crate) const WARM: &str = r#"{"status":"ok","all_models_loaded":[{"model_name":"model","recipe":"llamacpp","device":"gpu","recipe_options":{"llamacpp_backend":"vulkan"}}]}"#;

pub(crate) fn profile() -> LemonadeRuntimeProfile {
    let options = u_forge_core::lemonade::ModelLoadOptions {
        llamacpp_backend: Some("vulkan".into()),
        ..Default::default()
    };
    LemonadeRuntimeProfile::new("model", false, options).with_backend_profile(
        "llamacpp",
        Some("vulkan".into()),
        Some("gpu".into()),
    )
}

pub(crate) async fn receive(listener: &TcpListener, path: &str) -> (TcpStream, Value) {
    use u_forge_core::lemonade::model_fixture;
    let socket = model_fixture::accept(listener, |request| {
        if request.eq_ignore_ascii_case(path) {
            return None;
        }
        model_fixture::direct(request, "llamacpp", "chat")
    })
    .await;
    read_request(socket, path).await
}

pub(crate) async fn reply(socket: &mut TcpStream, kind: &str, body: &str, remaining: usize) {
    socket.write_all(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len() + remaining
    ).as_bytes()).await.unwrap();
}

pub(crate) async fn health(listener: &TcpListener, body: &str) {
    let (mut socket, _) = receive(listener, "/v1/health").await;
    reply(&mut socket, "application/json", body, 0).await;
}

pub(crate) fn delta(content: Value, finish: Value) -> String {
    let chunk = json!({
        "id":"chat","object":"chat.completion.chunk","created":0,"model":"model",
        "choices":[{"index":0,"delta":content,"finish_reason":finish}],
    });
    format!("data: {chunk}\n\n")
}

pub(crate) fn call(index: usize, tool: &str, arguments: Value) -> Value {
    json!({"index": index,"id":format!("call-{index}"),"type":"function",
        "function":{"name":tool,"arguments":arguments.to_string()}})
}

fn start(url: &str, graph: Arc<KnowledgeGraph>, queue: Arc<InferenceQueue>) -> ChatRunHandle {
    start_with_connection(LemonadeConnection::external(url).unwrap(), graph, queue)
}

fn start_with_connection(
    connection: LemonadeConnection,
    graph: Arc<KnowledgeGraph>,
    queue: Arc<InferenceQueue>,
) -> ChatRunHandle {
    let binding = graph.begin_mutation_run(None, true).unwrap();
    start_bound(connection, graph, queue, binding)
}

fn start_bound(
    connection: LemonadeConnection,
    graph: Arc<KnowledgeGraph>,
    queue: Arc<InferenceQueue>,
    binding: u_forge_core::MutationRun,
) -> ChatRunHandle {
    start_reported(connection, graph, queue, binding).0
}

fn start_reported(
    connection: LemonadeConnection,
    graph: Arc<KnowledgeGraph>,
    queue: Arc<InferenceQueue>,
    binding: u_forge_core::MutationRun,
) -> (ChatRunHandle, crate::WriteReportHandle) {
    let connection = Arc::new(connection);
    let agent =
        GraphAgent::new_with_connection(connection.clone(), graph, queue, None, "system").unwrap();
    Arc::new(agent).start_bound_reported(
        AgentRunRequest {
            model_id: "model".into(),
            prompt: "search".into(),
            history: vec![],
            reasoning: ReasoningPolicy::Enabled,
            params: AgentParams {
                top_k: Some(13),
                ..Default::default()
            },
            context: ChatRunContext {
                profile: Some((
                    Arc::new(LemonadeRuntime::from_connection(connection)),
                    profile(),
                )),
                cancellation: Default::default(),
            },
        },
        None,
        binding,
    )
}

#[tokio::test]
async fn loaded_window_caps_generation_before_and_after_tool_calls() {
    for initially_known in [true, false] {
        timeout(WAIT, async {
            let (graph, _dir, guardian, ..) = graph_with_edge_contract();
            // Keep both continuations productive while exercising window changes.
            for material in ["amber", "bronze"] {
                graph
                    .add_text_chunk(
                        guardian,
                        format!("Guardian keeps {material}."),
                        u_forge_core::ChunkType::Description,
                    )
                    .unwrap();
            }
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let queue = Arc::new(InferenceQueueBuilder::new().build());
            let agent = Arc::new(GraphAgent::new(&url, graph, queue, None, "system").unwrap());
            let mut params = AgentParams {
                assistant_mode: u_forge_core::AssistantMode::Tool,
                max_tokens: Some(262_144),
                ..Default::default()
            };
            params.budget.context_tokens = 262_144;
            let run = agent.start_run(AgentRunRequest {
                model_id: "model".into(),
                prompt: "Find amber and bronze".into(),
                history: vec![],
                reasoning: ReasoningPolicy::Default,
                params,
                context: ChatRunContext {
                    profile: Some((Arc::new(LemonadeRuntime::new(&url)), profile())),
                    cancellation: Default::default(),
                },
            });
            let mut warm: Value = serde_json::from_str(WARM).unwrap();
            warm["all_models_loaded"][0]["recipe_options"]["ctx_size"] = json!(65_536);
            let warm = warm.to_string();
            let mut previous = 65_536;
            for turn in 0..3 {
                if turn == 2 {
                    // Restore the window even when first reported mid-run.
                    health(&listener, r#"{"status":"ok","all_models_loaded":[]}"#).await;
                    let (mut load, body) = receive(&listener, "/v1/load").await;
                    assert_eq!(body["ctx_size"], 65_536);
                    assert!(body.get("llamacpp_args").is_none());
                    reply(
                        &mut load,
                        "application/json",
                        r#"{"status":"success","model_name":"model"}"#,
                        0,
                    )
                    .await;
                }
                let unknown = turn == 0 && !initially_known;
                health(&listener, if unknown { WARM } else { &warm }).await;
                let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
                assert_graph_tools(&request, false);
                let prompt = request["messages"][0]["content"].as_str().unwrap();
                assert!(
                    prompt.contains("[Port](cite:place:port-2)") && prompt.contains("never guess")
                );
                assert!(prompt.contains("[Name](id:UUID)"));
                let reserve = request["max_tokens"].as_u64().unwrap();
                if unknown {
                    assert!(reserve > 65_536);
                } else {
                    assert!(
                        (50_000..previous).contains(&reserve),
                        "turn {turn}: {reserve}"
                    );
                    previous = reserve;
                }
                if turn < 2 {
                    reply_search(&mut socket, turn, ["amber", "bronze"][turn]).await;
                } else {
                    let done = delta(json!({"role":"assistant","content":"Done."}), Value::Null)
                        + &delta(json!({}), json!("stop"))
                        + "data: [DONE]\n\n";
                    reply(&mut socket, "text/event-stream", &done, 0).await;
                }
            }
            assert_eq!(run.completion.await.unwrap().as_deref(), Some("Done."));
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn pi_sampling_overrides_follow_each_request_through_tool_continuation() {
    let (graph, _temp, ..) = graph_with_edge_contract();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let queue = Arc::new(InferenceQueueBuilder::new().build());
    let agent = Arc::new(GraphAgent::new(&url, graph, queue, None, "system").unwrap());

    for temperature in [None, Some(0.25), Some(0.0), None] {
        timeout(WAIT, async {
            let run = agent.clone().start_run(AgentRunRequest {
                model_id: "model".into(),
                prompt: "Search for amber".into(),
                history: vec![],
                reasoning: ReasoningPolicy::Disabled,
                params: AgentParams {
                    temperature,
                    ..Default::default()
                },
                context: ChatRunContext {
                    profile: None,
                    cancellation: Default::default(),
                },
            });

            let tool = call(0, "search_fts", json!({"query":"amber"}));
            for (message, finish) in [
                (
                    json!({"role":"assistant","tool_calls":[tool]}),
                    "tool_calls",
                ),
                (json!({"role":"assistant","content":"Done."}), "stop"),
            ] {
                let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
                if finish == "stop" {
                    assert_eq!(
                        request["messages"].as_array().unwrap().last().unwrap()["tool_call_id"],
                        "call-0"
                    );
                }
                assert_eq!(request["enable_thinking"], false);
                assert_eq!(
                    request.get("temperature"),
                    temperature.map(Value::from).as_ref()
                );
                for key in [
                    "top_p",
                    "top_k",
                    "min_p",
                    "frequency_penalty",
                    "presence_penalty",
                    "repeat_penalty",
                    "seed",
                    "stop",
                ] {
                    assert!(request.get(key).is_none(), "unexpected field {key}");
                }
                let body = delta(message, Value::Null)
                    + &delta(json!({}), json!(finish))
                    + "data: [DONE]\n\n";
                reply(&mut socket, "text/event-stream", &body, 0).await;
            }
            assert_eq!(run.completion.await.unwrap().as_deref(), Some("Done."));
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn pi_preserves_raw_search_arguments_and_stops_valid_repeats() {
    timeout(WAIT, async {
        let (graph, _temp, ..) = graph_with_edge_contract();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let queue = Arc::new(InferenceQueueBuilder::new().build());
        let agent = Arc::new(GraphAgent::new(&url, graph, queue, None, "").unwrap());
        let mut params = AgentParams {
            assistant_mode: u_forge_core::AssistantMode::Tool,
            ..Default::default()
        };
        params.budget.repeated_call_limit = 0;
        let run = agent.start_run(AgentRunRequest {
            model_id: "model".into(),
            prompt: "Look up 123.".into(),
            history: vec![],
            reasoning: ReasoningPolicy::Default,
            params,
            context: ChatRunContext {
                profile: None,
                cancellation: Default::default(),
            },
        });
        for (index, query) in [json!(123), json!("123"), json!("123")]
            .into_iter()
            .enumerate()
        {
            let (mut socket, body) = receive(&listener, "/v1/chat/completions").await;
            let tool = body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["function"]["name"] == "search_fts")
                .unwrap();
            assert_eq!(
                tool["function"]["parameters"]["properties"]["query"]["type"],
                "string"
            );
            if index > 0 {
                let result = body["messages"].as_array().unwrap().last().unwrap();
                let text = result["content"].as_str().unwrap();
                if index == 1 {
                    assert!(
                        text.contains("Tool args invalid for search_fts")
                            && text.contains("/query"),
                        "{text}"
                    );
                } else {
                    assert!(text.contains("FTS search found no results"), "{text}");
                }
            }
            let mut tool = call(0, "search_fts", json!({"query":query}));
            tool["id"] = json!(format!("lookup-{index}"));
            let data = delta(json!({"role":"assistant","tool_calls":[tool]}), Value::Null)
                + &delta(json!({}), json!("tool_calls"))
                + "data: [DONE]\n\n";
            reply(&mut socket, "text/event-stream", &data, 0).await;
        }
        assert!(matches!(
            run.completion.await,
            Err(ChatRunError::RepeatStop { .. })
        ));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn frustration_counts_failed_batches_not_changed_invalid_arguments() {
    timeout(WAIT, async {
        let (graph, _temp, ..) = graph_with_edge_contract();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let queue = Arc::new(InferenceQueueBuilder::new().build());
        let agent = Arc::new(GraphAgent::new(&url, graph, queue, None, "").unwrap());
        let mut run = agent.start_run(AgentRunRequest {
            model_id: "model".into(),
            prompt: "Look up the Guardian.".into(),
            history: vec![],
            reasoning: ReasoningPolicy::Default,
            params: AgentParams {
                assistant_mode: u_forge_core::AssistantMode::Tool,
                ..Default::default()
            },
            context: ChatRunContext {
                profile: None,
                cancellation: Default::default(),
            },
        });
        for round in 0..2 {
            let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
            if round == 1 {
                assert!(request["messages"].to_string().contains("/query"));
            }
            let calls = [0, 1].map(|index| {
                let mut tool = call(index, "search_fts", json!({"query":round * 2 + index}));
                tool["id"] = json!(format!("lookup-{round}-{index}"));
                tool
            });
            let data = delta(json!({"role":"assistant","tool_calls":calls}), Value::Null)
                + &delta(json!({}), json!("tool_calls"))
                + "data: [DONE]\n\n";
            reply(&mut socket, "text/event-stream", &data, 0).await;
        }
        let mut failures = 0;
        while let Some(event) = run.events.recv().await {
            if let ChatEvent::ToolResult { content, .. } = event {
                assert!(content.contains("/query"), "{content}");
                failures += 1;
            }
        }
        assert_eq!(failures, 4);
        let Err(ChatRunError::RepeatStop {
            reason,
            diagnostics,
        }) = run.completion.await
        else {
            panic!("expected frustration stop");
        };
        assert_eq!(diagnostics.model_calls, 2);
        assert!(
            reason.contains("search_fts") && reason.contains("arguments"),
            "{reason}"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tool_turns_count_model_calls_including_the_final_answer() {
    for limit in [None, Some(5), Some(7)] {
        timeout(WAIT, async {
            let (graph, _temp, guardian, _, _) = graph_with_edge_contract();
            let queries = ["amber", "bronze", "coral", "diamond", "emerald", "flint"];
            for query in queries {
                graph
                    .add_text_chunk(
                        guardian,
                        format!("Guardian keeps {query}."),
                        u_forge_core::ChunkType::Description,
                    )
                    .unwrap();
            }
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let queue = Arc::new(InferenceQueueBuilder::new().build());
            let agent = GraphAgent::new(&url, graph, queue, None, "system").unwrap();
            let mut params = AgentParams::default();
            assert_eq!(
                params.max_tool_turns,
                u_forge_core::ChatConfig::default().max_tool_turns
            );
            if let Some(limit) = limit {
                params.max_tool_turns = limit;
            }
            // Exercise the real request patch, not just a standalone estimate.
            let history = if limit == Some(7) {
                params.budget.context_tokens = 16_384;
                params.max_tokens = Some(512);
                vec![
                    crate::HistoryMessage {
                        role: "user".into(),
                        content: "obsolete ".repeat(20_000),
                    },
                    crate::HistoryMessage {
                        role: "assistant".into(),
                        content: "Noted".into(),
                    },
                    crate::HistoryMessage {
                        role: "user".into(),
                        content: "Decision: use Guardian".into(),
                    },
                    crate::HistoryMessage {
                        role: "assistant".into(),
                        content: "Understood".into(),
                    },
                ]
            } else {
                vec![]
            };
            let mut run = Arc::new(agent).start_run(AgentRunRequest {
                model_id: "model".into(),
                prompt: "Find the stones".into(),
                history,
                reasoning: ReasoningPolicy::Default,
                params,
                context: ChatRunContext {
                    profile: None,
                    cancellation: Default::default(),
                },
            });

            for (round, query) in queries
                .iter()
                .take(limit.unwrap_or(queries.len()))
                .enumerate()
            {
                let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
                if limit == Some(7) {
                    let messages = request["messages"].to_string();
                    assert!(!messages.contains("obsolete"));
                    assert!(messages.contains("earlier messages were omitted"));
                    assert!(messages.contains("Decision: use Guardian"));
                    if round > 0 {
                        let last = request["messages"].as_array().unwrap().last().unwrap();
                        assert_eq!(last["tool_call_id"], format!("search-{}", round - 1));
                        assert!(last["content"].to_string().contains(queries[round - 1]));
                    }
                }
                let mut tool = call(0, "search_fts", json!({"query":query}));
                tool["id"] = json!(format!("search-{round}"));
                let body = delta(json!({"role":"assistant","tool_calls":[tool]}), Value::Null)
                    + &delta(json!({}), json!("tool_calls"))
                    + "data: [DONE]\n\n";
                reply(&mut socket, "text/event-stream", &body, 0).await;
                assert!(matches!(
                    run.events.recv().await,
                    Some(ChatEvent::ToolCallStart { .. })
                ));
                let Some(ChatEvent::ToolResult { content, .. }) = run.events.recv().await else {
                    panic!("missing search result for {query}");
                };
                assert!(
                    content.contains(&format!("Guardian keeps {query}.")),
                    "{content}"
                );
            }
            if limit == Some(5) {
                assert!(matches!(
                    run.completion.await,
                    Err(ChatRunError::TurnLimit { max_turns: 5 })
                ));
            } else {
                let (mut socket, _) = receive(&listener, "/v1/chat/completions").await;
                let body = delta(
                    json!({"role":"assistant","content":"Found six."}),
                    Value::Null,
                ) + &delta(json!({}), json!("stop"))
                    + "data: [DONE]\n\n";
                reply(&mut socket, "text/event-stream", &body, 0).await;
                assert_eq!(run.completion.await.unwrap().as_deref(), Some("Found six."));
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn per_run_prompt_and_tool_limits_stay_with_pi_continuations() {
    timeout(WAIT, async {
        let (graph, _temp, _, _, _) = graph_with_edge_contract();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let queue = Arc::new(InferenceQueueBuilder::new().build());
        let agent = Arc::new(GraphAgent::new(&url, graph, queue, None, "Default prompt").unwrap());

        let start = |params, history| {
            agent.clone().start_run(AgentRunRequest {
                model_id: "model".into(),
                prompt: "Search the world".into(),
                history,
                reasoning: ReasoningPolicy::Default,
                params,
                context: ChatRunContext {
                    profile: None,
                    cancellation: Default::default(),
                },
            })
        };
        let mut params = AgentParams {
            max_tool_turns: 3,
            ..Default::default()
        };
        params.budget.repeated_call_limit = 2;
        let mut first = start(params.clone(), vec![]);
        let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
        assert_system_prompt(&request, "Default prompt\n\n## Tool-use guidelines");

        // Prepare the next run's settings after the first request is on the wire.
        params.system_prompt = Some("Updated prompt".into());
        params.max_tool_turns = 2;
        params.budget.repeated_call_limit = 0;

        reply_search(&mut socket, 0, "amber").await;
        for round in [1, 2] {
            let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
            assert_system_prompt(&request, "Default prompt\n\n## Tool-use guidelines");
            let last = request["messages"].as_array().unwrap().last().unwrap();
            assert_eq!(last["tool_call_id"], format!("search-{}", round - 1));
            if round == 1 {
                reply_search(&mut socket, round, "amber").await;
            } else {
                let body = delta(
                    json!({"role":"assistant","content":"Searched the world."}),
                    Value::Null,
                ) + &delta(json!({}), json!("stop"))
                    + "data: [DONE]\n\n";
                reply(&mut socket, "text/event-stream", &body, 0).await;
            }
        }
        while first.events.recv().await.is_some() {}
        assert_eq!(
            first.completion.await.unwrap().as_deref(),
            Some("Searched the world.")
        );

        let history = vec![crate::HistoryMessage {
            role: "assistant".into(),
            content: "Searched the world.".into(),
        }];
        // With the new prompt and repeat limit, the same unchanged call stops
        // the next run, before it would ask the model a third time.
        let mut second = start(params.clone(), history.clone());
        for round in 0..2 {
            let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
            assert_system_prompt(&request, "Updated prompt\n\n## Tool-use guidelines");
            assert!(
                request["messages"]
                    .to_string()
                    .contains("Searched the world.")
            );
            reply_search(&mut socket, round, "amber").await;
        }
        while second.events.recv().await.is_some() {}
        assert!(matches!(
            second.completion.await,
            Err(ChatRunError::RepeatStop { .. })
        ));

        // An empty prompt still leaves graph/tool guidance. Use a different
        // search on the second call so the max-turn limit, not repeat, stops it.
        params.system_prompt = Some(String::new());
        let mut third = start(params, history);
        for round in 0..2 {
            let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
            assert_system_prompt(&request, "## Tool-use guidelines");
            reply_search(&mut socket, round, ["amber", "bronze"][round]).await;
        }
        while third.events.recv().await.is_some() {}
        assert!(matches!(
            third.completion.await,
            Err(ChatRunError::TurnLimit { max_turns: 2 })
        ));
    })
    .await
    .unwrap();
}

pub(crate) fn assert_graph_tools(request: &Value, with_script: bool) {
    let mut names: Vec<_> = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    let ordinary = [
        "search_fts",
        "search_hybrid",
        "search_semantic",
        "upsert_edge",
        "upsert_node",
        "viewpoint",
    ];
    if with_script {
        assert_eq!(names.remove(0), "codemode");
    }
    assert_eq!(names, ordinary);
    assert_ne!(request["tool_choice"], "required");
}

fn assert_system_prompt(request: &Value, expected_prefix: &str) {
    let message = &request["messages"][0];
    assert_eq!(message["role"], "system");
    let content = message["content"].as_str().unwrap();
    assert!(
        content.starts_with(expected_prefix),
        "expected preamble starting with {expected_prefix:?}, got {:?}",
        content.lines().next(),
    );
}

pub(crate) async fn reply_search(socket: &mut TcpStream, round: usize, query: &str) {
    let mut tool = call(0, "search_fts", json!({"query":query}));
    tool["id"] = json!(format!("search-{round}"));
    let body = delta(json!({"role":"assistant","tool_calls":[tool]}), Value::Null)
        + &delta(json!({}), json!("tool_calls"))
        + "data: [DONE]\n\n";
    reply(socket, "text/event-stream", &body, 0).await;
}

#[tokio::test]
async fn lost_pi_delivery_replays_after_restart_with_new_provider_correlation() {
    timeout(WAIT, async {
        let (graph, dir, guardian, _, _) = graph_with_edge_contract();
        let mut edit = graph.begin_patch(guardian).unwrap();
        edit.node.name = "DoNotInline".repeat(4096);
        graph.commit_edit(&edit, &CancellationToken::new()).unwrap();
        let binding =
            serde_json::to_string(&graph.begin_mutation_run(Some(guardian), true).unwrap())
                .unwrap();
        assert!(binding.len() < 512);
        drop(graph);
        let mut committed = None;
        for provider_id in ["first-delivery", "new-provider-id"] {
            let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
            let mut events = graph.subscribe_changes();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let (mut run, report) = start_reported(
                LemonadeConnection::external(&url).unwrap(),
                graph.clone(),
                Arc::new(InferenceQueueBuilder::new().build()),
                serde_json::from_str(&binding).unwrap(),
            );
            health(&listener, WARM).await;
            let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
            assert!(
                request["messages"]
                    .to_string()
                    .contains(&guardian.to_string())
            );
            assert!(!request.to_string().contains("DoNotInline"));
            let mut tool = call(
                0,
                "upsert_node",
                json!({"object_type":"location","name":"Moonhaven"}),
            );
            tool["id"] = json!(provider_id);
            let response = delta(json!({"role":"assistant","tool_calls":[tool]}), Value::Null)
                + &delta(json!({}), json!("tool_calls"))
                + "data: [DONE]\n\n";
            reply(&mut socket, "text/event-stream", &response, 0).await;
            let Some(ChatEvent::ToolCallStart { internal_id, .. }) = run.events.recv().await else {
                panic!("missing tool start")
            };
            if let Some(id) = committed {
                let Some(ChatEvent::ToolResult {
                    internal_id: result_id,
                    content,
                }) = run.events.recv().await
                else {
                    panic!("missing replay")
                };
                assert_eq!(internal_id, result_id);
                assert!(
                    content.contains("replay") && content.contains(&format!("{id}")),
                    "{content}"
                );
                assert!(events.try_recv().is_err());
                assert_eq!(graph.find_by_name_only("Moonhaven").unwrap().len(), 1);
                health(&listener, WARM).await;
                let (mut answer, request) = receive(&listener, "/v1/chat/completions").await;
                let last = request["messages"].as_array().unwrap().last().unwrap();
                assert_eq!(last["tool_call_id"], provider_id);
                let done = delta(json!({"role":"assistant","content":"saved"}), Value::Null)
                    + &delta(json!({}), json!("stop"))
                    + "data: [DONE]\n\n";
                reply(&mut answer, "text/event-stream", &done, 0).await;
                assert_eq!(run.completion.await.unwrap().as_deref(), Some("saved"));
            } else {
                // Cancel on graph publication, without accepting a tool result.
                events.recv().await.unwrap();
                run.cancellation.cancel();
                drop(run.events);
                assert!(run.completion.await.is_err());
                committed = Some(resolve_node(&graph, "Moonhaven").unwrap());
            }
            assert!(matches!(report.resolve().as_slice(), [crate::WriteAttempt {
                script_call: None,
                operation: crate::WriteOperation::UpsertNode,
                status: crate::WriteStatus::Saved { node, edges, replayed: Some(replayed), .. },
            }] if Some(*node) == committed && edges.is_empty() && *replayed == (provider_id == "new-provider-id")));
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn interrupted_answer_after_partial_write_replays_only_the_committed_slot() {
    timeout(WAIT, async {
        let (graph, dir, guardian, _, _) = graph_with_edge_contract();
        let binding =
            serde_json::to_string(&graph.begin_mutation_run(None, true).unwrap()).unwrap();
        drop(graph);
        let mut committed = None;
        for attempt in 0..2 {
            let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
            let mut changes = graph.subscribe_changes();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let mut run = start_bound(
                LemonadeConnection::external(&url).unwrap(),
                graph.clone(),
                Arc::new(InferenceQueueBuilder::new().build()),
                serde_json::from_str(&binding).unwrap(),
            );
            health(&listener, WARM).await;
            let (mut socket, _) = receive(&listener, "/v1/chat/completions").await;
            let mut create = call(
                0,
                "upsert_node",
                json!({"object_type":"location","name":"Moonhaven"}),
            );
            create["id"] = json!(format!("create-{attempt}"));
            let invalid = call(
                1,
                "upsert_edge",
                json!({"source":"Moonhaven","target":guardian,"edge_type":"protects"}),
            );
            let body = delta(
                json!({"role":"assistant","tool_calls":[create,invalid]}),
                Value::Null,
            ) + &delta(json!({}), json!("tool_calls"))
                + "data: [DONE]\n\n";
            reply(&mut socket, "text/event-stream", &body, 0).await;
            health(&listener, WARM).await;
            let (mut answer, request) = receive(&listener, "/v1/chat/completions").await;
            let results: Vec<_> = request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|m| m["role"] == "tool")
                .collect();
            assert_eq!(results.len(), 2);
            assert_eq!(results[0]["tool_call_id"], create["id"]);
            let nodes = graph.find_by_name_only("Moonhaven").unwrap();
            assert_eq!(nodes.len(), 1);
            let id = nodes[0].id;
            assert!(results[0]["content"].to_string().contains(&id.to_string()));
            assert!(graph.get_all_edges().unwrap().is_empty());
            let terminal = delta(json!({}), json!("stop")) + "data: [DONE]\n\n";
            let text = delta(
                json!({"role":"assistant","content":"Saved node only"}),
                Value::Null,
            );
            reply(&mut answer, "text/event-stream", &text, terminal.len()).await;
            while !matches!(run.events.recv().await.unwrap(), ChatEvent::TextDelta(_)) {}
            if let Some(original) = committed {
                assert_eq!(id, original);
                assert!(results[0]["content"].to_string().contains("replay"));
                assert!(changes.try_recv().is_err());
                answer.write_all(terminal.as_bytes()).await.unwrap();
                assert_eq!(
                    run.completion.await.unwrap().as_deref(),
                    Some("Saved node only")
                );
            } else {
                committed = Some(id);
                run.cancellation.cancel();
                assert!(matches!(
                    run.completion.await,
                    Err(ChatRunError::Interrupted(InferenceError::Cancelled))
                ));
                let runtime = Arc::new(LemonadeRuntime::new(&url));
                let next_profile = profile();
                let activate = runtime.activate(&next_profile);
                tokio::pin!(activate);
                assert!(futures::poll!(&mut activate).is_pending());
                assert!(futures::poll!(Box::pin(listener.accept())).is_pending());
                answer.write_all(terminal.as_bytes()).await.unwrap();
                let (result, ()) = tokio::join!(activate, health(&listener, WARM));
                assert!(!result.unwrap());
            }
            assert!(
                results[1]["content"].to_string().contains("endpoint pair"),
                "{}",
                results[1]
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn pi_creates_nodes_and_links_them_with_metadata_in_one_write() {
    timeout(WAIT, async {
        let (graph, _temp, ..) = graph_with_edge_contract();
        graph
            .get_schema_manager()
            .register_edge_type(
                "imported_schemas",
                "watches",
                u_forge_core::EdgeTypeSchema::new(
                    "watches".into(),
                    "Keeps watch over a place".into(),
                )
                .with_source_types(vec!["character".into()])
                .with_target_types(vec!["location".into()])
                .with_property(
                    "shift".into(),
                    PropertySchema::string("Shift").with_validation(ValidationRule::required()),
                )
                .with_property("since".into(), PropertySchema::string("Since")),
            )
            .await
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let queue = Arc::new(InferenceQueueBuilder::new().build());
        let run = start(&url, graph.clone(), queue);
        health(&listener, WARM).await;
        let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
        let metadata = json!({"shift":"Night", "since":"Founders' Day"});
        let tools = delta(
            json!({"role":"assistant","tool_calls":[
                call(0,"upsert_node",json!({"name":"Mara","object_type":"character"})),
                call(1,"upsert_node",json!({"name":"North Gate","object_type":"location"})),
                call(2,"upsert_edge",json!({"source":"Mara","target":"North Gate",
                    "edge_type":"watches","weight":0.75,"metadata":metadata})),
            ]}),
            Value::Null,
        ) + &delta(json!({}), json!("tool_calls"))
            + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &tools, 0).await;
        health(&listener, WARM).await;
        let (mut socket, continuation) = receive(&listener, "/v1/chat/completions").await;
        let tool_result = &continuation["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(tool_result["tool_call_id"], "call-2");
        assert!(
            tool_result["content"]
                .as_str()
                .unwrap()
                .contains("Edge upserted"),
            "{tool_result}"
        );
        let mara = graph.find_by_name_only("Mara").unwrap()[0].id;
        let gate = graph.find_by_name_only("North Gate").unwrap()[0].id;
        let edges = graph.get_all_edges().unwrap();
        assert_eq!(edges.len(), 1);
        let edge = &edges[0];
        assert_eq!((edge.from, edge.to), (mara, gate));
        assert_eq!(edge.edge_type.as_str(), "watches");
        assert_eq!(edge.weight, 0.75);
        assert_eq!(json!(edge.metadata), metadata);
        let edge_tool = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["function"]["name"] == "upsert_edge")
            .unwrap();
        let parameters = &edge_tool["function"]["parameters"];
        assert!(parameters["properties"]["weight"].is_object());
        assert_eq!(
            parameters["properties"]["metadata"]["additionalProperties"]["type"],
            "string"
        );
        assert_eq!(
            parameters["required"],
            json!(["source", "target", "edge_type"])
        );
        let done = delta(json!({"role":"assistant","content":"Saved"}), Value::Null)
            + &delta(json!({}), json!("stop"))
            + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &done, 0).await;
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("Saved"));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn pi_retains_the_slot_across_tools_and_revalidates_before_resuming() {
    timeout(WAIT, async {
        let (graph, _temp, guardian, sanctum, _) = graph_with_edge_contract();
        let (queue, calls) = embedding_queue(EmbeddingBehavior::Slow);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let mut run = start(&url, graph.clone(), queue);
        health(&listener, WARM).await;
        let (mut socket, first) = receive(&listener, "/v1/chat/completions").await;
        graph.add_text_chunk(guardian, "Guardian keeps the bell.".into(), u_forge_core::ChunkType::Description).unwrap();
        assert_graph_tools(&first, false);
        assert_eq!(first["top_k"], 13);
        assert_eq!(first["stream_options"]["include_usage"], true);
        assert_eq!(first["enable_thinking"], true);
        let text = delta(json!({"role":"assistant","content":"checking"}), Value::Null);
        let tools = delta(json!({"tool_calls":[
            // Name alone may rank the generated document ahead of the
            // authored evidence, especially during the concurrent edge put.
            call(0,"search_hybrid",json!({"query":"Guardian bell"})),
            call(1,"search_semantic",json!({"query":"Sanctum"})),
            call(2,"upsert_edge",json!({"source":guardian.to_string(),"target":sanctum.to_string(),"edge_type":"protects"})),
        ]}), Value::Null) + &delta(json!({}),json!("tool_calls")) + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &text, tools.len()).await;
        assert_eq!(run.events.recv().await, Some(ChatEvent::TextDelta("checking".into())));
        let start = std::time::Instant::now();
        socket.write_all(tools.as_bytes()).await.unwrap();

        let mut ids = HashSet::new();
        let mut results = Vec::new();
        while results.len() != 3 {
            match run.events.recv().await.unwrap() {
                ChatEvent::ToolCallStart {internal_id,..} => { assert!(ids.insert(internal_id)); }
                ChatEvent::ToolResult {internal_id,content} => {
                    assert!(ids.remove(&internal_id));
                    results.push(content);
                }
                other => panic!("unexpected event {other:?}"),
            }
        }
        assert!(results.iter().any(|s| s.starts_with("Semantic search found no results")), "{results:?}");
        assert!(results.iter().any(|s| s.contains("Guardian keeps the bell.") && s.contains(&guardian.to_string())));
        let returned = start.elapsed();
        assert!(results.iter().any(|s| s.contains("Committed ") && s.contains("Semantic indexing pending") && s.contains("Indexing deferred")));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(graph.get_relationships(guardian).unwrap().len(), 1);
        assert_eq!(graph.search_chunks_fts("protects", 5).unwrap().len(), 2);

        // No parent release or self-acquire while waiting for live health.
        let stt = LemonadeSttProvider::new(&url, "whisper");
        let error = stt.transcribe(vec![1], "test.wav").await.unwrap_err();
        assert!(matches!(error.downcast_ref::<InferenceError>(), Some(InferenceError::FabricBusy)));
        // Same name, wrong device: the next call must reload, not send a
        // per-request device override or reuse catalog identity.
        health(&listener, &WARM.replace("vulkan", "cpu").replace("gpu", "cpu")).await;
        let (mut load, body) = receive(&listener, "/v1/load").await;
        assert_eq!(body["model_name"], "model");
        assert_eq!(body["llamacpp_backend"], "vulkan");
        reply(&mut load,"application/json",r#"{"status":"success","model_name":"model"}"#,0).await;
        // Acknowledgement alone is not permission to resume Pi.
        health(&listener, WARM).await;
        let (mut answer, request) = receive(&listener, "/v1/chat/completions").await;
        assert!(request["messages"].to_string().contains("Semantic search found no results"));
        // Search in a subsequent model turn, not concurrently with the link.
        let mut lookup = call(0, "search_fts", json!({"query":"protects"}));
        lookup["id"] = json!("lookup");
        let followup = delta(json!({"role":"assistant","tool_calls":[lookup]}), Value::Null)
            + &delta(json!({}),json!("tool_calls")) + "data: [DONE]\n\n";
        reply(&mut answer, "text/event-stream", &followup, 0).await;
        assert!(matches!(run.events.recv().await, Some(ChatEvent::ToolCallStart {name,..}) if name == "search_fts"));
        let Some(ChatEvent::ToolResult {content,..}) = run.events.recv().await else {
            panic!("expected follow-up FTS result");
        };
        eprintln!("Pi link batch: return {returned:?}, next-turn FTS {:?}", start.elapsed());
        assert!(content.contains(&guardian.to_string()) && content.contains(&sanctum.to_string()), "{content}");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        health(&listener, WARM).await;
        let (mut answer, _) = receive(&listener, "/v1/chat/completions").await;
        let usage = json!({"id":"chat","object":"chat.completion.chunk","created":0,"model":"model",
            "choices":[],"usage":{"prompt_tokens":11,"completion_tokens":5,"total_tokens":16}});
        let result = delta(json!({"role":"assistant","content":"ready"}), Value::Null)
            + &delta(json!({}), json!("stop")) + &format!("data: {usage}\n\ndata: [DONE]\n\n");
        reply(&mut answer,"text/event-stream",&result,0).await;
        assert_eq!(run.events.recv().await, Some(ChatEvent::TextDelta("ready".into())));
        assert_eq!(run.events.recv().await, Some(ChatEvent::Usage(u_forge_core::lemonade::ChatUsage {
            prompt_tokens: 11, completion_tokens: 5, total_tokens: 16,
        })));
        assert!(matches!(run.events.recv().await, Some(ChatEvent::AgentDiagnostics(d))
            if d.model_calls == 3 && d.assistant_output_tokens > 0 && d.tool_output_tokens > 0));
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("ready"));
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }).await.unwrap();
}

#[tokio::test]
async fn pi_rejects_replacement_after_tool_reconciliation_before_resending_history() {
    timeout(WAIT, async {
        let (graph, _temp, ..) = graph_with_edge_contract();
        let (queue, _) = counting_embedding_queue();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let mut run = start(&url, graph, queue);
        health(&listener, WARM).await;
        let (mut socket, _) = receive(&listener, "/v1/chat/completions").await;
        let tools = delta(json!({"role":"assistant","tool_calls":[
            call(0,"search_fts",json!({"query":"fixture"})),
        ]}), Value::Null) + &delta(json!({}),json!("tool_calls")) + "data: [DONE]\n\n";
        reply(&mut socket,"text/event-stream",&tools,0).await;
        while !matches!(run.events.recv().await.unwrap(), ChatEvent::ToolResult { .. }) {}
        // The profile still looked local at reconciliation. Only a new
        // preflight at the Pi send sees this subsequent replacement.
        health(&listener, WARM).await;
        let (mut metadata, _) = receive(&listener, "/v1/models/user.model").await;
        reply(&mut metadata, "application/json", r#"{"id":"model","downloaded":true,"recipe":"cloud","labels":["chat"],"checkpoint":"weights"}"#, 0).await;
        tokio::select! {
            outcome = run.completion => assert!(matches!(outcome,Err(ChatRunError::Provider(_))),"{outcome:?}"),
            _ = listener.accept() => panic!("dispatched after model replacement"),
        }
    }).await.unwrap();
}

#[tokio::test]
async fn interrupted_pi_batch_never_resumes_after_results() {
    for (drop_receiver, supersede) in [(false, false), (false, true), (true, false)] {
        timeout(WAIT, async {
            let (graph, _temp, ..) = graph_with_edge_contract();
            let (queue, calls) = counting_embedding_queue();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let mut run = start(&url, graph, queue);
            health(&listener, WARM).await;
            let (mut socket, _) = receive(&listener, "/v1/chat/completions").await;
            // Fill the bounded event channel through the first tool result.
            // Pi cannot poll into resume while the second result is blocked.
            let prefix = run.events.max_capacity() - 3;
            let body = delta(json!({"content":"x"}), Value::Null).repeat(prefix)
                + &delta(
                    json!({"tool_calls":[
                        call(0,"search_hybrid",json!({"query":"Guardian"})),
                        call(1,"search_semantic",json!({"query":"Sanctum"})),
                    ]}),
                    Value::Null,
                )
                + &delta(json!({}), json!("tool_calls"))
                + "data: [DONE]\n\n";
            reply(&mut socket, "text/event-stream", &body, 0).await;
            while run.events.capacity() != 0 {
                tokio::task::yield_now().await;
            }
            let stt = LemonadeSttProvider::new(&url, "whisper");
            let error = stt.transcribe(vec![1], "test.wav").await.unwrap_err();
            assert!(matches!(
                error.downcast_ref::<InferenceError>(),
                Some(InferenceError::FabricBusy)
            ));
            assert!(futures::poll!(Box::pin(listener.accept())).is_pending());
            if drop_receiver {
                drop(run.events);
                assert!(matches!(
                    run.completion.await,
                    Err(ChatRunError::ReceiverClosed)
                ));
                assert!(run.cancellation.is_cancelled());
            } else {
                if supersede {
                    run.cancellation.supersede();
                    assert!(matches!(
                        run.completion.await,
                        Err(ChatRunError::Interrupted(InferenceError::Superseded))
                    ));
                } else {
                    run.cancellation.cancel();
                    assert!(matches!(
                        run.completion.await,
                        Err(ChatRunError::Interrupted(InferenceError::Cancelled))
                    ));
                }
                for _ in 0..prefix {
                    assert!(matches!(
                        run.events.recv().await,
                        Some(ChatEvent::TextDelta(_))
                    ));
                }
                for _ in 0..2 {
                    assert!(matches!(
                        run.events.recv().await,
                        Some(ChatEvent::ToolCallStart { .. })
                    ));
                }
                assert!(matches!(
                    run.events.recv().await,
                    Some(ChatEvent::ToolResult { .. })
                ));
                assert!(run.events.recv().await.is_none());
            }
            assert_eq!(calls.load(Ordering::SeqCst), 2);
            assert!(futures::poll!(Box::pin(listener.accept())).is_pending());
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn streamed_tool_only_turn_outlives_first_token_deadline_and_resumes() {
    timeout(WAIT, async {
        let (graph, _temp, guardian, _, _) = graph_with_edge_contract();
        let (queue, calls) = counting_embedding_queue();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connection = LemonadeConnection::with_credentials(
            &format!("http://{}/v1", listener.local_addr().unwrap()),
            LemonadeOwnership::External, None, None,
            LemonadeTimeouts {
                first_token: Duration::from_millis(200),
                stream_idle: Duration::from_secs(2),
                ..Default::default()
            },
        ).unwrap();
        let mut run = start_with_connection(connection, graph.clone(), queue);
        health(&listener, WARM).await;
        let (mut socket, _) = receive(&listener, "/v1/chat/completions").await;
        let first = delta(json!({"role":"assistant","tool_calls":[{
            "index":0,"id":"call-0","type":"function","function":{"name":"upsert_node","arguments":""}
        }]}), Value::Null);
        let args = json!({"node_id": guardian.to_string(), "object_type":"character","name":"Keeper"}).to_string();
        let fragments: Vec<_> = args.as_bytes().chunks(10).map(|part| {
            delta(json!({"tool_calls":[{"index":0,"function":{"arguments":std::str::from_utf8(part).unwrap()}}]}), Value::Null)
        }).collect();
        let end = delta(json!({}), json!("tool_calls")) + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &first, end.len() + fragments.iter().map(String::len).sum::<usize>()).await;
        // The tool call alone takes longer than the absolute first-token
        // deadline. No individual gap is anywhere near the idle timeout.
        for fragment in fragments {
            tokio::time::sleep(Duration::from_millis(40)).await;
            socket.write_all(fragment.as_bytes()).await.unwrap();
        }
        socket.write_all(end.as_bytes()).await.unwrap();
        let Some(ChatEvent::ToolCallStart {internal_id, name, ..}) = run.events.recv().await else {
            panic!("expected tool start");
        };
        assert_eq!(name, "upsert_node");
        assert!(matches!(run.events.recv().await, Some(ChatEvent::ToolResult {internal_id: id, content})
            if id == internal_id && content.contains("Indexing deferred")));
        assert_eq!(graph.get_object(guardian).unwrap().unwrap().name, "Keeper");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        health(&listener, WARM).await;
        let (mut answer, request) = receive(&listener, "/v1/chat/completions").await;
        let result = request["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(result["tool_call_id"], "call-0");
        assert!(result["content"].to_string().contains("Keeper"));
        let response = delta(json!({"role":"assistant","content":"updated"}), Value::Null)
            + &delta(json!({}), json!("stop")) + "data: [DONE]\n\n";
        reply(&mut answer, "text/event-stream", &response, 0).await;
        assert_eq!(run.events.recv().await, Some(ChatEvent::TextDelta("updated".into())));
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("updated"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }).await.unwrap();
}

#[tokio::test]
async fn stop_after_tool_delta_does_not_dispatch_mutation_or_release_the_wire() {
    timeout(WAIT, async {
        let (graph, _temp, guardian, sanctum, _) = graph_with_edge_contract();
        let (queue, calls) = counting_embedding_queue();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let mut run = start(&url, graph.clone(), queue);
        health(&listener, WARM).await;
        let (mut socket, _) = receive(&listener, "/v1/chat/completions").await;
        let event = delta(json!({"role":"assistant","tool_calls":[
            call(0,"upsert_edge",json!({"source":guardian.to_string(),"target":sanctum.to_string(),"edge_type":"protects"}))
        ]}), Value::Null) + &delta(json!({"content":"waiting"}), Value::Null)
            + &delta(json!({}),json!("tool_calls"));
        let end = "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &event, end.len()).await;
        // Rig buffers executable calls until turn end. Observe the text
        // following the tool delta, not a fabricated early tool boundary.
        assert_eq!(run.events.recv().await, Some(ChatEvent::TextDelta("waiting".into())));
        run.cancellation.cancel();
        assert!(matches!(run.completion.await, Err(ChatRunError::Interrupted(InferenceError::Cancelled))));
        assert!(run.events.recv().await.is_none());
        let runtime = Arc::new(LemonadeRuntime::new(&url));
        let profile = profile();
        let activate = runtime.activate(&profile);
        tokio::pin!(activate);
        assert!(futures::poll!(&mut activate).is_pending());
        assert!(futures::poll!(Box::pin(listener.accept())).is_pending());
        socket.write_all(end.as_bytes()).await.unwrap();
        let (result, ()) = tokio::join!(activate, health(&listener, WARM));
        assert!(!result.unwrap());
        assert!(graph.get_relationships(guardian).unwrap().is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }).await.unwrap();
}
