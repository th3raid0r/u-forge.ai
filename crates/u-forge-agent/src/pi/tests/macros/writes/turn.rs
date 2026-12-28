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

mod feedback;
mod recovery;

struct Provider {
    prompt: String,
    listener: TcpListener,
    agent: Arc<GraphAgent>,
    schema: Value,
    warm: String,
    embeddings: Arc<std::sync::atomic::AtomicUsize>,
}

impl Provider {
    async fn new(graph: Arc<KnowledgeGraph>) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/v1", listener.local_addr()?);
        let (queue, embeddings) = crate::tests::counting_embedding_queue();
        let agent = GraphAgent::new(&url, graph, queue, None, "system")?;
        let mut warm: Value = serde_json::from_str(WARM)?;
        warm["all_models_loaded"][0]["recipe_options"]["ctx_size"] = json!(65_536);
        let mut code = native()?.schema().clone();
        code.description = transport::GRAPH_CODE.into();
        Ok(Self {
            prompt: "Record the disclosure.".into(),
            listener,
            embeddings,
            agent: Arc::new(agent),
            schema: json!([{"type":"function","function":code}]),
            warm: warm.to_string(),
        })
    }

    fn start(&self, binding: MutationRun) -> (ChatRunHandle, crate::WriteReportHandle) {
        let request = snapshot(&self.agent.graph);
        let mut params = request.params;
        params.max_tokens = Some(262_144);
        params.budget.context_tokens = 262_144;
        self.agent.clone().start_bound_reported(
            AgentRunRequest {
                model_id: request.model,
                params,
                reasoning: request.reasoning,
                prompt: self.prompt.clone(),
                history: vec![],
                context: ChatRunContext {
                    profile: Some((
                        Arc::new(LemonadeRuntime::from_connection(
                            self.agent.connection.clone().unwrap(),
                        )),
                        profile(),
                    )),
                    cancellation: Default::default(),
                },
            },
            None,
            binding,
        )
    }

    async fn respond(&self, index: usize, code: Option<&str>, previous: &mut u64) -> Value {
        let (socket, request) = self.request(index, previous).await;
        send(socket, index, code).await;
        request
    }

    async fn request(&self, index: usize, previous: &mut u64) -> (tokio::net::TcpStream, Value) {
        health(&self.listener, &self.warm).await;
        let (socket, request) = receive(&self.listener, "/v1/chat/completions").await;
        assert_snapshot(&request, &self.schema);
        let reserve = request["max_tokens"].as_u64().unwrap();
        assert!(
            (40_000..*previous).contains(&reserve),
            "{reserve} vs {previous}"
        );
        *previous = reserve;
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(messages[1]["content"], self.prompt);
        assert_eq!(messages.len(), 2 + index * 2);
        if index == 0 {
            assert_eq!(request["tool_choice"], "required");
        } else {
            assert!(request.get("tool_choice").is_none());
        }
        (socket, request)
    }
}

async fn send(mut socket: tokio::net::TcpStream, index: usize, code: Option<&str>) {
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

async fn finish(mut run: ChatRunHandle, results: &[Value], expected: Option<&str>) -> Result<()> {
    let mut text = String::new();
    let mut delivered = vec![];
    while let Some(event) = run.events.recv().await {
        match event {
            ChatEvent::TextDelta(s) => {
                ensure!(
                    expected.is_some(),
                    "answer before successful Code execution: {s}"
                );
                text.push_str(&s);
            }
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
    if let Some(answer) = expected {
        assert_eq!(text, answer);
        assert_eq!(outcome.unwrap().as_deref(), Some(answer));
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
        finish(run, std::slice::from_ref(&result), Some("Recorded.")).await?;
        check_author(&graph, &result, &report.resolve())
    })
    .await?
}

const PARTIAL: &str = r#"
    await graph.upsert_node({name:"Mara",object_type:"actor"});
    await graph.upsert_node({name:"Missing type"});
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn provider_cannot_authorize_writes_or_answer_after_a_failed_script() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let (_dir, graph) = authoring()?;
        let host = Provider::new(graph.clone()).await?;
        let (run, report) = host.start(graph.begin_mutation_run(None, false)?);
        let mut reserve = 65_536;
        host.respond(0, Some(PARTIAL), &mut reserve).await;
        let result = continuation(&host.respond(1, None, &mut reserve).await, 0, PARTIAL)?;
        finish(run, std::slice::from_ref(&result), None).await?;
        let attempts = report.resolve();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].script_call, Some(1));
        let WriteStatus::Refused(reason) = attempts[0].status else {
            panic!("{attempts:?}")
        };
        assert_eq!(result["write_refusals"]["1"]["reason"], reason);
        assert_eq!(result["committed"], json!([]));
        assert_eq!(result["refused"], json!([1]));
        assert!(graph.get_all_objects()?.is_empty());
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn provider_retries_partial_turn_and_recovers_with_a_second_script() -> Result<()> {
    use u_forge_core::GraphChange;
    timeout(Duration::from_secs(20), async {
        let (_dir, graph) = authoring()?;
        let host = Provider::new(graph.clone()).await?;
        let binding = graph.begin_mutation_run(None, true)?;
        let (run, report) = host.start(binding.clone());
        let mut reserve = 65_536;
        host.respond(0, Some(PARTIAL), &mut reserve).await;
        let partial = continuation(&host.respond(1, None, &mut reserve).await, 0, PARTIAL)?;
        finish(run, std::slice::from_ref(&partial), None).await?;
        let attempts = report.resolve();
        assert_eq!(attempts.len(), 2);
        let mut mara = saved_receipt(&attempts[0], 1, WriteOperation::UpsertNode, false);
        assert_eq!(partial["committed"], json!([mara]));
        assert_eq!(partial["refused"], json!([2]));
        assert_eq!(partial["retry"], false);
        assert!(partial.get("feedback").is_none());
        assert!(partial["error"].as_str().unwrap().contains("invalid node"));
        assert_eq!(graph.get_all_objects()?.len(), 1);
        assert_eq!(
            mara["node_id"],
            json!(graph.find_by_name_only("Mara")?[0].id)
        );

        let initial_embeddings = host.embeddings.load(Ordering::SeqCst);
        mara["replayed"] = json!(true);
        let mut events = graph.subscribe_changes();
        let revision = graph.canvas_revision();
        let mut expected = None;
        for replay in [false, true] {
            let (run, report) = host.start(binding.clone());
            let mut reserve = 65_536;
            host.respond(0, Some(PARTIAL), &mut reserve).await;
            let (socket, body) = host.request(1, &mut reserve).await;
            let failed = continuation(&body, 0, PARTIAL)?;
            // Read the identity off this continuation, not the fixture or SQLite.
            let repair = format!(
                r#"
            const saved = await graph.node({});
            if(saved.name !== "Mara") throw Error("wrong node");
            return await graph.upsert_node({{name:"Siv",object_type:"actor"}});
        "#,
                failed["committed"][0]["node_id"]
            );

            send(socket, 1, Some(&repair)).await;
            let answer = host.respond(2, None, &mut reserve).await;
            assert_eq!(continuation(&answer, 0, PARTIAL)?, failed);
            let fixed = continuation(&answer, 1, &repair)?;
            finish(run, &[failed.clone(), fixed.clone()], Some("Recorded.")).await?;
            let attempts = report.resolve();
            assert_eq!(attempts.len(), 3);
            assert_eq!(
                saved_receipt(&attempts[0], 1, WriteOperation::UpsertNode, true),
                mara
            );
            assert_eq!(failed["committed"], json!([mara]));
            assert_eq!(failed["refused"], json!([2]));
            let WriteStatus::Refused(reason) = attempts[1].status else {
                panic!("{attempts:?}")
            };
            assert_eq!(failed["write_refusals"]["2"]["reason"], reason);
            let mut siv = saved_receipt(&attempts[2], 2, WriteOperation::UpsertNode, replay);
            assert_eq!(fixed["committed"], json!([siv]));
            assert_eq!(fixed["refused"], json!([]));
            assert!(fixed.get("write_refusals").is_none());
            assert_eq!(
                serde_json::from_str::<Value>(fixed["value"].as_str().unwrap())?,
                siv
            );
            assert_eq!(graph.get_all_objects()?.len(), 2);
            let id = graph.find_by_name_only("Siv")?[0].id;
            assert_eq!(siv["node_id"], json!(id));
            if let Some((prior, count)) = &expected {
                assert_eq!(&siv, prior);
                assert_eq!(host.embeddings.load(Ordering::SeqCst), *count);
            } else {
                assert_eq!(
                    events.try_recv()?,
                    GraphChange::ObjectUpserted { id, created: true }
                );
                siv["replayed"] = json!(true);
                let count = host.embeddings.load(Ordering::SeqCst);
                assert!(count > initial_embeddings);
                expected = Some((siv, count));
            }
            assert!(matches!(
                events.try_recv(),
                Err(tokio::sync::broadcast::error::TryRecvError::Empty)
            ));
            assert_eq!(graph.canvas_revision(), revision + 1);
        }

        // The last successful execution cannot satisfy a new retry.
        let (run, report) = host.start(binding);
        let mut reserve = 65_536;
        host.respond(0, None, &mut reserve).await;
        finish(run, &[], None).await?;
        assert!(!report.has_attempts());
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn provider_stop_after_keyed_publication_preserves_the_report() -> Result<()> {
    let (_dir, graph) = authoring()?;
    let mut host = Provider::new(graph.clone()).await?;
    let ms = host.schema[0]["function"]["parameters"]["properties"]["timeoutMs"]["default"]
        .as_u64()
        .context("missing native deadline")?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    Arc::get_mut(&mut host.agent).unwrap().pause_write = Some((8, tx));
    timeout(Duration::from_millis(ms) / 2, async {
        let (run, report) = host.start(graph.begin_mutation_run(None, true)?);
        let mut reserve = 65_536;
        host.respond(0, Some(AUTHOR), &mut reserve).await;
        let child = rx.recv().await.context("no publication")?;
        assert!(!child.is_cancelled());
        run.cancellation.cancel();
        child.cancelled().await;
        live::interrupted(run).await?;
        let receipts = author_receipts(&report.resolve(), false);
        let edges = graph.get_all_edges()?;
        let keyed = edges
            .iter()
            .find(|edge| edge.from_anchor.is_some())
            .context("keyed edge")?;
        assert_eq!(receipts[4]["edges"], json!([EdgeKey::from(keyed)]));
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn advertised_discovery_and_read_work_after_a_commit() -> Result<()> {
    timeout(Duration::from_secs(15), async {
        let (_dir, graph) = authoring()?;
        let host = Provider::new(graph.clone()).await?;
        let (run, report) = host.start(graph.begin_mutation_run(None, true)?);
        let mut reserve = 65_536;
        let (socket, request) = host.request(0, &mut reserve).await;
        let description = request["tools"][0]["function"]["description"]
            .as_str()
            .unwrap();
        assert!(!description.contains("tools.call") && !description.contains("tools.list"));
        for example in [
            "help()",
            "help('graph.read')",
            "await graph.read({op:'stats'})",
        ] {
            assert!(description.contains(example), "{description}");
        }
        let search = description.split('`').find(|s| s.starts_with("const r=await graph.search")).unwrap();
        let code = r#"
            const receipt = await graph.upsert_node({name:'Mara',object_type:'actor'});
            let hint;
            try { await graph.node(receipt); } catch (error) { hint = String(error); }
            async function lookup() { SEARCH }
            return {catalog:help(), keyed:help('keyed collection'), array:help('node array'),
                doc:help('graph.read'), stats:await graph.read({op:'stats'}), hint, result:await lookup()};
        "#.replace("SEARCH", search);
        send(socket, 0, Some(&code)).await;
        let result = continuation(&host.respond(1, None, &mut reserve).await, 0, &code)?;
        finish(run, std::slice::from_ref(&result), Some("Recorded.")).await?;
        let returned: Value =
            serde_json::from_str(result["value"].as_str().context("discovery failed")?)?;
        assert!(returned["catalog"]["graph.read"].is_string());
        assert!(returned["hint"].as_str().unwrap().contains("receipt.node_id"));
        assert_eq!(returned["result"]["fts"]["status"], "applied");
        assert_eq!(returned["result"]["matches"], json!([["Mara", "actor"]]));
        for query in ["keyed", "array"] {
            assert!(
                returned[query]["graph.items"].is_string(),
                "{}",
                returned[query]
            );
        }
        assert!(
            returned["doc"]["signature"]
                .as_str()
                .unwrap()
                .starts_with("graph.read(")
        );
        assert_eq!(returned["stats"], json!({"nodes":1,"relationships":0}));
        let attempts = report.resolve();
        assert_eq!(attempts.len(), 1);
        let receipt = saved_receipt(&attempts[0], 1, WriteOperation::UpsertNode, false);
        assert_eq!(
            receipt["node_id"],
            json!(graph.find_by_name_only("Mara")?[0].id)
        );
        assert_eq!(result["committed"], json!([receipt]));
        Ok(())
    })
    .await?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn latest_explicit_script_sources_reach_both_answers_once() -> Result<()> {
    const CREATE: &str = r#"
        const receipt=await graph.upsert_node({name:"Mara",object_type:"actor"});
        return {sourceIds:{Mara:receipt.node_id}};
    "#;
    const READ: &str = "return await graph.read({op:'stats'});";
    const FAILED: &str = r#"throw Error('{"sourceIds":{}}');"#;
    const REPLACE: &str = "return {sourceIds:{Sender:(await graph.resolve('Mara')).id}};";
    const CLEAR: &str = "return {sourceIds:{}};";
    timeout(Duration::from_secs(30), async {
        for (steps, label) in [
            (vec![CREATE], Some("Mara")),
            (vec![CREATE, READ, FAILED, "return [{}];"], Some("Mara")),
            (vec![CREATE, REPLACE, READ], Some("Sender")),
            (vec![CREATE, CLEAR, READ], None),
        ] {
            let (_dir, graph) = authoring()?;
            let host = Provider::new(graph.clone()).await?;
            let (run, report) = host.start(graph.begin_mutation_run(None, true)?);
            let mut reserve = 65_536;
            let initial = host.respond(0, Some(CREATE), &mut reserve).await;
            let reminders = |body: &Value| {
                let system = &body["messages"][0];
                assert_eq!(system["role"], "system");
                system["content"]
                    .as_str()
                    .unwrap()
                    .matches("Source IDs captured for this answer.")
                    .count()
            };
            assert_eq!(reminders(&initial), 0);
            let mut results = vec![];
            for (i, code) in steps.iter().enumerate() {
                let body = host
                    .respond(i + 1, steps.get(i + 1).copied(), &mut reserve)
                    .await;
                let citing = !steps[..=i].contains(&CLEAR);
                assert_eq!(reminders(&body), usize::from(citing), "after {code}");
                let result = continuation(&body, i, code)?;
                assert_eq!(result["error"].is_string(), *code == FAILED, "{result}");
                results.push(result);
            }
            let id = graph.find_by_name_only("Mara")?[0].id;
            let mut expected = "Recorded.".to_owned();
            if let Some(label) = label {
                expected.push_str(&format!("\n\nScript sources:\n- {label}: `{id}`"));
            }
            finish(run, &results, Some(&expected)).await?;
            let attempts = report.resolve();
            assert_eq!(attempts.len(), 1);
            let receipt = saved_receipt(&attempts[0], 1, WriteOperation::UpsertNode, false);
            assert_eq!(receipt["node_id"], json!(id));
            assert_eq!(results[0]["committed"], json!([receipt]));
            assert!(
                results
                    .iter()
                    .skip(1)
                    .all(|result| result["committed"] == json!([]))
            );
        }
        Ok(())
    })
    .await?
}
