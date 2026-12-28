//! Scripted completions through the real Pi loop, host graph and native plugin.
mod feedback;
mod membership;

use super::*;
use std::time::Duration;

struct Session {
    listener: TcpListener,
    run: ChatRunHandle,
    report: crate::WriteReportHandle,
    index: usize,
    mode: AssistantMode,
}

impl Session {
    async fn start(graph: &Arc<KnowledgeGraph>, binding: MutationRun, mode: AssistantMode) -> Self {
        Self::with_params(
            graph,
            binding,
            AgentParams {
                assistant_mode: mode,
                ..Default::default()
            },
        )
        .await
    }

    async fn with_params(
        graph: &Arc<KnowledgeGraph>,
        binding: MutationRun,
        params: AgentParams,
    ) -> Self {
        let mode = params.assistant_mode;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let agent = script_agent(
            &format!("http://{}/v1", listener.local_addr().unwrap()),
            graph.clone(),
        );
        let (run, report) = agent.start_bound_reported(
            AgentRunRequest {
                model_id: "model".into(),
                prompt: "Build and verify the world".into(),
                history: vec![],
                reasoning: ReasoningPolicy::Default,
                params,
                context: ChatRunContext {
                    profile: None,
                    cancellation: Default::default(),
                },
            },
            None,
            binding,
        );
        Self {
            listener,
            run,
            report,
            index: 0,
            mode,
        }
    }

    async fn respond(&mut self, tool: Option<(&str, Value)>) {
        let (mut socket, request) = tokio::select! {
            request = receive(&self.listener, "/v1/chat/completions") => request,
            result = self.run.completion.clone() => panic!("stopped after {} calls: {result:?}", self.index),
        };
        if self.mode == AssistantMode::Code {
            let tools = request["tools"].as_array().unwrap();
            assert_eq!(tools.len(), 1);
            assert_eq!(tools[0]["function"]["name"], "codemode");
        } else {
            assert_graph_tools(&request, self.mode == AssistantMode::Hybrid);
        }
        if self.index > 0 {
            let last = request["messages"].as_array().unwrap().last().unwrap();
            assert_eq!(last["tool_call_id"], format!("progress-{}", self.index - 1));
        }
        let (message, finish) = if let Some((name, args)) = tool {
            let mut call = call(0, name, args);
            call["id"] = json!(format!("progress-{}", self.index));
            (
                json!({"role":"assistant","tool_calls":[call]}),
                "tool_calls",
            )
        } else {
            (json!({"role":"assistant","content":"Done."}), "stop")
        };
        self.index += 1;
        let data =
            delta(message, Value::Null) + &delta(json!({}), json!(finish)) + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &data, 0).await;
    }

    async fn tool(&mut self, name: &str, args: Value) -> String {
        self.respond(Some((name, args))).await;
        assert!(matches!(
            self.run.events.recv().await,
            Some(ChatEvent::ToolCallStart { .. })
        ));
        let Some(ChatEvent::ToolResult { content, .. }) = self.run.events.recv().await else {
            panic!("lost tool result at {}", self.index);
        };
        content
    }

    async fn script(&mut self, code: &str) -> Value {
        let text = self
            .tool("codemode", json!({"action":"execute", "code":code}))
            .await;
        serde_json::from_str(&text).unwrap()
    }

    async fn answer(mut self) -> Vec<WriteAttempt> {
        self.respond(None).await;
        let mut calls = None;
        while let Some(event) = self.run.events.recv().await {
            if let ChatEvent::AgentDiagnostics(diagnostics) = event {
                calls = Some(diagnostics.model_calls);
            }
        }
        assert_eq!(self.run.completion.await.unwrap().as_deref(), Some("Done."));
        assert_eq!(calls, Some(self.index));
        self.report.resolve()
    }

    async fn stopped(self, expected: &str) -> Vec<WriteAttempt> {
        let Err(ChatRunError::RepeatStop {
            reason,
            diagnostics,
        }) = (tokio::select! {
            result = self.run.completion => result,
            _ = self.listener.accept() => panic!("unexpected model call {}", self.index + 1),
        })
        else {
            panic!("expected frustration stop after {} calls", self.index);
        };
        assert_eq!(diagnostics.model_calls, self.index);
        assert!(reason.contains(expected), "{reason}");
        self.report.resolve()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn automatic_turns_reach_answer_after_25_productive_continuations_in_each_mode() {
    timeout(Duration::from_secs(90), async {
        let (graph, _dir, ..) = graph_with_edge_contract();
        let mut rows = Vec::new();
        for i in 0..25 {
            let name = format!("Agent{i:02}");
            let id = graph
                .add_object(ObjectMetadata::new("character".into(), name.clone()))
                .unwrap();
            rows.push((id, name));
        }
        graph.refresh_search(&CancellationToken::new()).unwrap();
        for mode in [
            AssistantMode::Tool,
            AssistantMode::Hybrid,
            AssistantMode::Code,
        ] {
            let mut session =
                Session::start(&graph, graph.begin_mutation_run(None, false).unwrap(), mode).await;
            for (i, (id, name)) in rows.iter().enumerate() {
                if mode == AssistantMode::Tool || (mode == AssistantMode::Hybrid && i % 2 == 0) {
                    let result = session.tool("search_fts", json!({"query":name})).await;
                    assert!(result.contains(&id.to_string()), "{result}");
                } else {
                    let script = format!("return (await graph.node('{id}')).name;");
                    let result = session.script(&script).await;
                    assert_eq!(&result["value"], name, "{result}");
                }
            }
            assert_eq!(session.index, 25);
            assert!(session.answer().await.is_empty());
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn frustration_uses_facts_not_query_echo_and_resets_on_changed_world() {
    timeout(WAIT, async {
        let (graph, _dir, guardian, ..) = graph_with_edge_contract();
        let mut session = Session::start(
            &graph,
            graph.begin_mutation_run(None, false).unwrap(),
            AssistantMode::Tool,
        )
        .await;
        assert!(
            session
                .tool("search_fts", json!({"query":"amber"}))
                .await
                .contains("no results")
        );
        graph
            .add_text_chunk(
                guardian,
                "Guardian keeps amber and jade.".into(),
                u_forge_core::ChunkType::Description,
            )
            .unwrap();
        for query in ["amber", "jade"] {
            assert!(
                session
                    .tool("search_fts", json!({"query":query}))
                    .await
                    .contains("keeps amber")
            );
        }
        assert!(session.stopped("No new graph evidence").await.is_empty());
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn frustration_ignores_script_claims_reordered_reads_and_caught_refusals() {
    timeout(Duration::from_secs(25), async {
        let (graph, _dir, a, b, _) = graph_with_edge_contract();
        for mode in [AssistantMode::Code, AssistantMode::Hybrid] {
            for scenario in ["claim", "read", "refusal", "failure"] {
                let mut session = Session::start(&graph, graph.begin_mutation_run(None, true).unwrap(), mode).await;
                for i in 0..if scenario == "read" { 3 } else { 2 } {
                    let code = match scenario {
                        "claim" => format!("return {{committed:[{i}], facts:{i}}};"),
                        "read" => {
                            let ids = if i == 1 { [b,a] } else { [a,b] };
                            format!("await graph.nodes({}); return {i};", json!(ids))
                        }
                        "refusal" => format!("try {{await graph.upsert_node({{name:'bad{i}'}})}} catch {{}} return {i};"),
                        _ => format!("throw Error('changed message {i}');"),
                    };
                    let reply = session.script(&code).await;
                    assert_eq!(reply["committed"], json!([]));
                    if scenario == "refusal" { assert_eq!(reply["refused"], json!([1])); }
                    assert_eq!(reply["error"].is_string(), scenario == "failure");
                }
                let attempts = session.stopped(match scenario {
                    "refusal" => "upsert_node", "failure" => "script failed", _ => "no new graph evidence",
                }).await;
                assert_eq!(attempts.len(), if scenario == "refusal" { 2 } else { 0 });
            }
        }
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn schema_feedback_then_discovery_allows_the_corrected_write() {
    timeout(WAIT, async {
        let (graph, _dir, ..) = graph_with_edge_contract();
        let mut session = Session::start(
            &graph, graph.begin_mutation_run(None, true).unwrap(), AssistantMode::Code,
        ).await;
        let miss = session.script("return await graph.upsert_node({name:'Port',object_type:'location',properties:{bio:'Harbor'}});").await;
        assert_eq!(miss["refused"], json!([1]));
        assert!(miss["write_refusals"]["1"]["reason"].as_str().unwrap().contains("property"));
        let schema = session.script("return await graph.read({op:'object_schema',name:'location'});").await;
        assert!(schema["value"].as_str().unwrap().contains("description"));
        // Without real discovery this second same-class refusal would stop here.
        let second = session.script("return await graph.upsert_node({name:'Port',object_type:'location',properties:{summary:'Harbor'}});").await;
        assert_eq!(second["refused"], json!([1]));
        let fixed = session.script(CREATE).await;
        assert_eq!(fixed["committed"].as_array().unwrap().len(), 1);
        let attempts = session.answer().await;
        assert!(matches!(attempts.as_slice(), [
            WriteAttempt {status:WriteStatus::Refused(_),..},
            WriteAttempt {status:WriteStatus::Refused(_),..},
            WriteAttempt {status:WriteStatus::Saved{replayed:Some(false),..},..}
        ]));
        let port = graph.find_by_name_only("Port").unwrap();
        assert_eq!(port.len(), 1);
        assert_eq!(port[0].properties["description"], "Harbor");
    }).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn stop_reopen_retry_replays_two_creates_and_adds_only_the_missing_link() {
    const ACTOR: &str = "return await graph.upsert_node({name:'Siv',object_type:'character'});";
    const BAD: &str =
        "return await graph.upsert_edge({source:'Port',target:'Siv',edge_type:'protects'});";
    timeout(Duration::from_secs(20), async {
        let (graph, dir, ..) = graph_with_edge_contract();
        let binding = serde_json::to_string(&graph.begin_mutation_run(None, true).unwrap()).unwrap();
        drop(graph);
        let mut receipts = Vec::new();
        for retry in [false, true] {
            let graph = Arc::new(KnowledgeGraph::new(dir.path()).unwrap());
            let mut changes = graph.subscribe_changes();
            let mut session = Session::start(
                &graph, serde_json::from_str(&binding).unwrap(), AssistantMode::Hybrid,
            ).await;
            for (index, code) in [ACTOR, CREATE].into_iter().enumerate() {
                let result = session.script(code).await;
                let receipt = &result["committed"][0];
                assert_eq!(receipt["replayed"], retry);
                if retry {
                    assert_eq!(receipt["operation_id"], receipts[index]);
                } else {
                    receipts.push(receipt["operation_id"].clone());
                    changes.try_recv().unwrap();
                }
            }
            assert!(changes.is_empty());
            let failed = session.script(BAD).await;
            assert_eq!(failed["refused"], json!([1]));
            assert_eq!(failed["write_refusals"]["1"]["operation"], "upsert_edge");
            assert!(graph.get_all_edges().unwrap().is_empty());
            let attempts = if !retry {
                // Stop while Pi is waiting for the correction, not at a limit.
                let (_socket, _) = receive(&session.listener, "/v1/chat/completions").await;
                session.run.cancellation.cancel();
                assert!(matches!(session.run.completion.await,
                    Err(ChatRunError::Interrupted(InferenceError::Cancelled))));
                session.report.resolve()
            } else {
                let fixed = session.script("return await graph.upsert_edge({source:'Siv',target:'Port',edge_type:'protects'});").await;
                assert_eq!(fixed["committed"][0]["replayed"], false);
                let attempts = session.answer().await;
                assert!(matches!(changes.try_recv().unwrap(), u_forge_core::GraphChange::EdgeUpserted(_)));
                assert!(changes.is_empty());
                attempts
            };
            assert_eq!(attempts.len(), if retry { 4 } else { 3 });
            assert!(matches!(attempts[2].status, WriteStatus::Refused(_)));
        }
        let graph = KnowledgeGraph::new(dir.path()).unwrap();
        let siv = graph.find_by_name_only("Siv").unwrap();
        let port = graph.find_by_name_only("Port").unwrap();
        assert_eq!((siv.len(), port.len()), (1, 1));
        let edges = graph.get_all_edges().unwrap();
        assert_eq!(edges.len(), 1);
        assert_eq!((edges[0].from, edges[0].to), (siv[0].id, port[0].id));
        assert_eq!(edges[0].edge_type.to_string(), "protects");
    }).await.unwrap();
}

#[tokio::test]
async fn frustration_does_not_count_noop_receipts_as_edits() {
    timeout(WAIT, async {
        let (graph, _dir, _, id, _) = graph_with_edge_contract();
        let mut session = Session::start(&graph, graph.begin_mutation_run(None, true).unwrap(), AssistantMode::Tool).await;
        for description in ["old", "old", "new", "new", "new"] {
            let result = session.tool("upsert_node", json!({"node_id":id,"name":"Sanctum","object_type":"location","properties":{"description":description}})).await;
            assert!(result.contains("Committed"), "{result}");
        }
        let attempts = session.stopped("No new changes").await;
        assert_eq!(attempts.len(), 5);
        assert!(attempts.iter().all(|a| matches!(a.status, WriteStatus::Saved{replayed:Some(false),..})));
        assert_eq!(graph.get_object(id).unwrap().unwrap().properties["description"], "new");
    }).await.unwrap();
}
