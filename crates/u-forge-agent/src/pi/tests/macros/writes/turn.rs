//! Scripted SSE, real Pi loop, native extension and SQLite graph.
use super::*;
use crate::{
    AgentRunRequest,
    tests::ordinary::{WARM, call, delta, health, profile, receive, reply},
};
use tokio::{
    net::TcpListener,
    time::{Duration, timeout},
};
use u_forge_core::{
    MutationRun,
    lemonade::{ChatRunError, ChatRunHandle, LemonadeRuntime},
};

struct Provider {
    listener: TcpListener,
    agent: Arc<GraphAgent>,
    schema: Value,
    warm: String,
}

impl Provider {
    async fn new(graph: Arc<KnowledgeGraph>) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/v1", listener.local_addr()?);
        let agent = GraphAgent::new(
            &url,
            graph,
            Arc::new(InferenceQueueBuilder::new().build()),
            None,
            "system",
        )?;
        let mut warm: Value = serde_json::from_str(WARM)?;
        warm["all_models_loaded"][0]["recipe_options"]["ctx_size"] = json!(65_536);
        Ok(Self {
            listener,
            agent: Arc::new(agent),
            schema: json!([{"type":"function","function":native()?.schema()}]),
            warm: warm.to_string(),
        })
    }

    fn start(&self, binding: MutationRun) -> (ChatRunHandle, crate::WriteReportHandle) {
        let request = snapshot(&self.agent.graph);
        let mut params = request.params;
        params.max_tokens = Some(262_144);
        params.budget.context_tokens = 262_144;
        self.agent.clone().start_pi_code_reported(
            AgentRunRequest {
                model_id: request.model,
                params,
                reasoning: request.reasoning,
                prompt: "Record the disclosure.".into(),
                history: vec![],
                context: ChatRunContext {
                    profile: Some((
                        Arc::new(LemonadeRuntime::from_connection(
                            self.agent.connection.clone(),
                        )),
                        profile(),
                    )),
                    cancellation: Default::default(),
                },
            },
            binding,
        )
    }

    async fn respond(&self, index: usize, code: Option<&str>, previous: &mut u64) -> Value {
        health(&self.listener, &self.warm).await;
        let (mut socket, request) = receive(&self.listener, "/v1/chat/completions").await;
        assert_snapshot(&request, &self.schema);
        let reserve = request["max_tokens"].as_u64().unwrap();
        assert!(
            (40_000..*previous).contains(&reserve),
            "{reserve} vs {previous}"
        );
        *previous = reserve;
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages[1]["content"], "Record the disclosure.");
        assert_eq!(messages.len(), 2 + index * 2);
        if index == 0 {
            assert_eq!(request["tool_choice"], "required");
        } else {
            assert!(request.get("tool_choice").is_none());
        }
        let (body, finish) = if let Some(code) = code {
            let mut tool = call(0, "codemode", json!({"action":"execute","code":code}));
            tool["id"] = json!(format!("script-{index}"));
            (
                json!({"role":"assistant","tool_calls":[tool]}),
                "tool_calls",
            )
        } else {
            (json!({"role":"assistant","content":"Recorded."}), "stop")
        };
        let data = delta(body, Value::Null) + &delta(json!({}), json!(finish)) + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &data, 0).await;
        request
    }
}

fn continuation(body: &Value, index: usize, code: &str) -> Result<Value> {
    let messages = &body["messages"];
    let tool = &messages[2 + 2 * index]["tool_calls"][0];
    assert_eq!(tool["function"]["name"], "codemode");
    let args: Value = serde_json::from_str(tool["function"]["arguments"].as_str().unwrap())?;
    assert_eq!(args, json!({"action":"execute","code":code}));
    let result = &messages[3 + 2 * index];
    assert_eq!(result["role"], "tool");
    assert_eq!(result["tool_call_id"], format!("script-{index}"));
    assert_eq!(tool["id"], result["tool_call_id"]);
    Ok(serde_json::from_str(result["content"].as_str().unwrap())?)
}

async fn finish(mut run: ChatRunHandle, results: &[Value], success: bool) -> Result<()> {
    let mut text = String::new();
    let mut delivered = vec![];
    while let Some(event) = run.events.recv().await {
        match event {
            ChatEvent::TextDelta(s) => text.push_str(&s),
            ChatEvent::ToolResult {
                internal_id,
                content,
            } => {
                assert_eq!(internal_id, format!("script-{}", delivered.len()));
                delivered.push(serde_json::from_str::<Value>(&content)?);
            }
            _ => (),
        }
    }
    assert_eq!(delivered, results);
    let outcome = run.completion.await;
    if success {
        assert_eq!(text, "Recorded.");
        assert_eq!(outcome.unwrap().as_deref(), Some("Recorded."));
    } else {
        assert_eq!(text, "");
        ensure!(
            matches!(&outcome,Err(ChatRunError::Agent(e)) if e.contains("requires successful script")),
            "{outcome:?}"
        );
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn provider_issued_keyed_edit_refits_and_answers_from_host_receipts() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let (_dir, graph) = authoring()?;
        let host = Provider::new(graph.clone()).await?;
        let (run, report) = host.start(graph.begin_mutation_run(None, true)?);
        let mut reserve = 65_536;
        host.respond(0, Some(AUTHOR), &mut reserve).await;
        let body = host.respond(1, None, &mut reserve).await;
        let result = continuation(&body, 0, AUTHOR)?;
        finish(run, std::slice::from_ref(&result), true).await?;
        check_author(&graph, &result, &report.resolve())
    })
    .await?
}
