//! A GM asks where to take people and how to call the rescue boats. Script
//! the wire, not Pi dispatch, service admission, indexes or tool delivery.
use super::*;
use crate::tests::ordinary::{WAIT, profile};
use tokio::net::TcpStream;
use u_forge_core::{
    KnowledgeGraph, ObjectBuilder,
    lemonade::{
        Capability, LemonadeRuntime, ModelLoadOptions, ProviderFactory, QualityTier, SelectedModel,
        model_fixture,
    },
    queue::{CancellationToken, InferenceQueue},
};
use u_forge_documents::{Bounds, CancelToken, Import, Library, Passage, Region, Retrieval, Source};

const SITES: [(&str, &str); 3] = [
    (
        "Chain Ferry",
        "The ferryman takes six passengers per crossing. At high tide the chain jams; ask Nessa for her skiff.",
    ),
    (
        "Sailmakers' Hall",
        "When the river bursts its banks, the guild opens its loft. Forty neighbors can sleep there on spare canvas.",
    ),
    (
        "Watch House",
        "The watch keeps dry blankets and lamp oil upstairs. Its cellar holds the only keys to the east sluice.",
    ),
];
const ORDERS: [(&str, &str); 3] = [
    (
        "Night patrol",
        "One long blast on the quay horn sends the watch to inspect the sea wall.",
    ),
    (
        "Stranded residents",
        "Hang two red lanterns from the highest window. The coxswain will send a skiff to collect everyone on the roof.",
    ),
    (
        "Safe crossing",
        "A green flag on the west pier means the ferry chain is clear. Wait for the deckhand before boarding.",
    ),
];
const QUARTERS: &str = "overnight shelter after flooding";
const SIGNAL: &str = "distress signal summoning rescue boats";
const STANDARD: &str = "user.quay";
const HQ: &str = "Qwen3-Embedding-4B-GGUF";
const RANK: &str = "rank";

fn selected(id: &str) -> SelectedModel {
    let (checkpoint, context) = match id {
        STANDARD => ("ggml-org/embeddinggemma-300M-GGUF:Q8_0", 2048),
        HQ => (
            "Qwen/Qwen3-Embedding-4B-GGUF:Qwen3-Embedding-4B-Q8_0.gguf",
            16384,
        ),
        RANK => ("weights", 2048),
        _ => panic!("unexpected model {id}"),
    };
    SelectedModel {
        model_id: id.into(),
        recipe: "llamacpp".into(),
        backend: Some("vulkan".into()),
        checkpoint: checkpoint.into(),
        quality_tier: if id == HQ {
            QualityTier::High
        } else {
            QualityTier::Standard
        },
        load_opts: ModelLoadOptions {
            ctx_size: Some(context),
            ..Default::default()
        },
        tool_capable: false,
        reasoning_capable: false,
        max_context_window: None,
        diagnostics: vec![],
    }
}

// All registrations share the same server, GPU and ordinary admission owner.
async fn post(listener: &TcpListener, path: &str) -> (TcpStream, Value) {
    let socket = model_fixture::accept(listener, |request| {
        if request == "/v1/health" {
            let mut rows = vec![json!({
                "model_name":"model", "type":"llm", "recipe":"llamacpp", "device":"gpu",
                "recipe_options":{"llamacpp_backend":"vulkan"}
            })];
            for id in [STANDARD, HQ, RANK] {
                let spec = selected(id);
                let ctx = spec.load_opts.ctx_size.unwrap();
                rows.push(json!({
                    "model_name": id,
                    "type": if id == RANK { "reranking" } else { "embedding" },
                    "checkpoint": spec.checkpoint, "recipe":"llamacpp", "device":"gpu",
                    "recipe_options":{
                        "llamacpp_backend":"vulkan", "ctx_size":ctx,
                        "llamacpp_args":format!("--ubatch-size {ctx}")
                    }
                }));
            }
            return Some(json!({
                "status":"ok", "max_models":{"embedding":2}, "all_models_loaded":rows
            }));
        }
        let id = request
            .strip_prefix("/v1/models/")?
            .trim_start_matches("user.");
        if id == "model" {
            return model_fixture::direct(request, "llamacpp", "chat");
        }
        let checkpoint = selected(if id == "quay" { STANDARD } else { id }).checkpoint;
        let label = if id == RANK {
            "reranking"
        } else {
            "embeddings"
        };
        Some(model_fixture::row(id, "llamacpp", label, &checkpoint))
    })
    .await;
    model_fixture::read_request(socket, path).await
}

fn vector(id: &str, axis: usize) -> Vec<f32> {
    let mut values = vec![0.; if id == HQ { 2560 } else { 768 }];
    values[axis] = 1.;
    values
}

async fn embed(listener: &TcpListener, id: &str, inputs: &[&str]) {
    let (mut socket, body) = post(listener, "/v1/embeddings").await;
    assert_eq!(body["model"], id);
    let texts = body["input"].as_array().unwrap();
    assert_eq!(texts.len(), inputs.len());
    let data: Vec<_> = inputs
        .iter()
        .enumerate()
        .map(|(index, text)| {
            if inputs.len() == 1 {
                assert_eq!(texts[index], *text);
            } else {
                assert!(texts[index].as_str().unwrap().contains(text));
            }
            let axis = if inputs.len() == 1 { 1 } else { index };
            json!({"index":index,"object":"embedding","embedding":vector(id,axis)})
        })
        .collect();
    let body = json!({"model":id,"object":"list","data":data,"usage":{"prompt_tokens":1,"total_tokens":1}});
    reply(&mut socket, "application/json", &body.to_string(), 0).await;
}

async fn queue(listener: &TcpListener, url: &str, id: &str) -> Result<Arc<InferenceQueue>> {
    let spec = selected(id);
    let (built, ()) = tokio::join!(
        ProviderFactory::build(&spec, Capability::Embedding, url, 1, &[]),
        embed(listener, id, &["dimension probe"])
    );
    let mut builder = InferenceQueueBuilder::new().with_provider(built?);
    if id == STANDARD {
        builder = builder.with_provider(
            ProviderFactory::build(&selected(RANK), Capability::Reranking, url, 1, &[]).await?,
        );
    }
    Ok(Arc::new(builder.build()))
}

fn handbook(root: &std::path::Path) -> Result<(Retrieval, Source)> {
    let mut library = Library::open_in(root)?;
    let source = library.stage("Quay Watch: Storm Orders", &serde_json::to_vec(&ORDERS)?)?;
    let passages = ORDERS
        .iter()
        .enumerate()
        .map(|(i, (heading, text))| Passage {
            source: source.clone(),
            item_ref: format!("#/texts/{i}"),
            location: None,
            regions: vec![Region {
                page_no: i + 1,
                bbox: Bounds {
                    l: 32.,
                    t: 48.,
                    r: 500.,
                    b: 128.,
                    coord_origin: "TOPLEFT".into(),
                },
                charspan: [0, text.len()],
            }],
            headings: vec![heading.to_string()],
            text: text.to_string(),
            table: None,
        })
        .collect();
    let token = CancelToken::new();
    library.publish(
        &Import {
            conversion: None,
            format: u_forge_documents::Format::PDF,
            source: source.clone(),
            pages_done: 3,
            pages_selected: 3,
            issues: vec![],
            passages,
        },
        &token,
    )?;
    assert!(
        library
            .words(SIGNAL, None, 3, &CancellationToken::new())?
            .hits
            .is_empty()
    );
    Ok((library.into(), source))
}

fn start(
    agent: Arc<GraphAgent>,
    mode: AssistantMode,
) -> Result<u_forge_core::lemonade::ChatRunHandle> {
    let runtime = LemonadeRuntime::from_connection(agent.connection.clone().unwrap());
    let binding = agent.graph.begin_mutation_run(None, false)?;
    let request = AgentRunRequest {
        model_id: "model".into(),
        prompt: "The river is rising. Where can evacuees stay tonight, and how do people trapped upstairs get help? Check the town and the storm orders.".into(),
        history: vec![],
        reasoning: ReasoningPolicy::Default,
        params: AgentParams { assistant_mode: mode, ..Default::default() },
        context: ChatRunContext {
            profile: Some((Arc::new(runtime), profile())),
            cancellation: CancellationToken::new(),
        },
    };
    Ok(agent.start_bound_reported(request, None, binding).0)
}

#[tokio::test]
async fn tool_searches_reach_the_next_request() -> Result<()> {
    timeout(WAIT, evacuation(AssistantMode::Tool)).await?
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn native_searches_reach_the_next_request() -> Result<()> {
    for mode in [AssistantMode::Hybrid, AssistantMode::Code] {
        timeout(WAIT, evacuation(mode)).await??;
    }
    Ok(())
}

async fn evacuation(mode: AssistantMode) -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let standard = queue(&listener, &url, STANDARD).await?;
    let hq = queue(&listener, &url, HQ).await?;
    let root = tempfile::tempdir()?;
    let graph = Arc::new(KnowledgeGraph::new(root.path())?);
    for (i, (name, text)) in SITES.iter().enumerate() {
        let id = ObjectBuilder::location(name.to_string()).add_to_graph(&graph)?;
        let chunk = graph.add_text_chunk(id, text.to_string(), ChunkType::UserNote)?[0];
        graph.upsert_chunk_embedding(
            standard.embedding_space().unwrap(),
            chunk,
            &vector(STANDARD, i),
        )?;
        graph.upsert_chunk_embedding_hq(hq.embedding_space().unwrap(), chunk, &vector(HQ, i))?;
    }
    assert!(graph.search_chunks_fts(QUARTERS, 3)?.is_empty());
    let (library, source) = handbook(root.path())?;
    let token = CancellationToken::new();
    let inputs = ORDERS.map(|(_, text)| text);
    let (indexed, ()) = tokio::join!(
        library.index(&source, &standard, &token),
        embed(&listener, STANDARD, &inputs)
    );
    assert_eq!(indexed?, 3);
    let before = standard.stats().counters;
    let mut agent = GraphAgent::new(
        &url,
        graph.clone(),
        standard.clone(),
        Some(hq.clone()),
        "system",
    )?
    .with_documents(root.path());
    agent.set_search_config(u_forge_core::HybridSearchConfig {
        alpha: 0.7,
        fts_limit: 15,
        semantic_limit: 25,
        limit: 4,
        hq_semantic_boost: 3.5,
        rerank: false,
    });
    let mut run = start(Arc::new(agent), mode)?;
    let (mut first, _) = post(&listener, "/v1/chat/completions").await;
    let direct = mode == AssistantMode::Tool;
    let calls = if direct {
        vec![
            call(0, "search_semantic", json!({"query":QUARTERS,"limit":1})),
            call(1, "search_hybrid", json!({"query":QUARTERS,"rerank":true})),
            call(2, "search_documents", json!({"query":SIGNAL,"mode":"fts"})),
            call(
                3,
                "search_documents",
                json!({"query":SIGNAL,"mode":"semantic","limit":1}),
            ),
        ]
    } else {
        let code = format!(
            r#"const query = '{QUARTERS}';
            const request = {{query:'{SIGNAL}',document_id:'{}',limit:1}};
            return [await tools.search_semantic({{query,limit:1}}),
                await graph.search({{mode:'hybrid',query,rerank:true}}),
                await documents.fts(request), await documents.semantic(request)];"#,
            source.document_id
        );
        vec![call(0, "codemode", json!({"action":"execute","code":code}))]
    };
    let body = delta(json!({"tool_calls":calls}), json!("tool_calls")) + "data: [DONE]\n\n";
    reply(&mut first, "text/event-stream", &body, 0).await;
    // Setup probes and the handbook index are complete. Two graph calls,
    // each with both lanes, then just the requested hybrid rerank.
    for _ in 0..2 {
        embed(&listener, STANDARD, &[QUARTERS]).await;
        embed(&listener, HQ, &[QUARTERS]).await;
    }
    let (mut rank, body) = post(&listener, "/v1/rerank").await;
    assert_eq!(body["model"], RANK);
    assert_eq!(body["query"], QUARTERS);
    let docs = body["documents"].as_array().unwrap();
    assert_eq!(docs.len(), 3);
    assert!(docs[0].as_str().unwrap().contains(SITES[1].1));
    let ranked = json!({"results":[
        {"index":0,"relevance_score":0.95},
        {"index":1,"relevance_score":0.4},
        {"index":2,"relevance_score":0.2}
    ]});
    reply(&mut rank, "application/json", &ranked.to_string(), 0).await;
    embed(&listener, STANDARD, &[SIGNAL]).await;
    let (mut next, continuation) = post(&listener, "/v1/chat/completions").await;
    let answer = delta(json!({"content":"Done."}), json!("stop")) + "data: [DONE]\n\n";
    reply(&mut next, "text/event-stream", &answer, 0).await;
    let mut delivered = Vec::new();
    while let Some(event) = run.events.recv().await {
        if let ChatEvent::ToolResult { content, .. } = event {
            delivered.push(content);
        }
    }
    assert_eq!(run.completion.await.unwrap().as_deref(), Some("Done."));
    let replies: Vec<_> = continuation["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap())
        .collect();
    assert_eq!(replies.len(), calls.len());
    assert_eq!(replies, delivered);
    let results: Value = if direct {
        json!([
            replies[0],
            replies[1],
            serde_json::from_str::<Value>(replies[2])?,
            serde_json::from_str::<Value>(replies[3])?
        ])
    } else {
        let script: Value = serde_json::from_str(replies[0])?;
        serde_json::from_str(
            script["value"]
                .as_str()
                .unwrap_or_else(|| panic!("{script}")),
        )?
    };
    let semantic = results[0].as_str().unwrap();
    assert!(
        semantic.contains("[SEM+HQ]") && semantic.contains(SITES[1].1),
        "{semantic}"
    );
    let hybrid = &results[1];
    if direct {
        assert!(hybrid.as_str().unwrap().contains("[SEM+HQ+RR]"), "{hybrid}");
    } else {
        for stage in ["standard_semantic", "high_quality_semantic", "reranking"] {
            assert_eq!(hybrid["outcomes"][stage]["status"], "applied");
        }
        assert_eq!(
            hybrid["requested"],
            json!({"mode":"hybrid","alpha":0.7,"rerank":true})
        );
        assert_eq!(hybrid["coverage"]["fts"]["count"], 0);
        assert_eq!(hybrid["coverage"]["fts"]["limit"], 15);
        assert_eq!(hybrid["coverage"]["standard_semantic"]["limit"], 25);
        assert_eq!(hybrid["coverage"]["high_quality_semantic"]["limit"], 25);
        assert_eq!(hybrid["coverage"]["nodes"]["limit"], 4);
        assert_eq!(hybrid["hits"][0]["name"], SITES[1].0);
        assert!(hybrid["hits"][0]["rerank_score"].is_number());
    }
    assert_eq!(results[2]["fts"]["count"], 0);
    let page = &results[3];
    assert_eq!(page["outcomes"]["standard_semantic"]["status"], "applied");
    assert!(page["fts"].is_null());
    assert_eq!(page["semantic_coverage"][0]["indexed"], 3);
    assert_eq!(page["hits"][0]["passage"]["text"], ORDERS[1].1);
    assert_eq!(page["hits"][0]["passage"]["source"], json!(source));
    assert_eq!(standard.stats().counters.succeeded - before.succeeded, 4);
    assert_eq!(hq.stats().counters.succeeded, 2);
    Ok(())
}

// Publish the JSON but withhold one last byte of the HTTP body.
async fn hold_embedding(wire: &mut TcpStream) {
    let body = json!({"model":STANDARD,"object":"list","data":[
        {"index":0,"object":"embedding","embedding":vector(STANDARD,1)}
    ],"usage":{"prompt_tokens":1,"total_tokens":1}})
    .to_string();
    reply(wire, "application/json", &body, 1).await;
}

#[tokio::test]
async fn tool_abort_does_not_stop_chat_or_resume_before_the_search_drains() -> Result<()> {
    timeout(WAIT, abort_ranked_tools()).await?
}

async fn abort_ranked_tools() -> Result<()> {
    use crate::{pi::ordinary, stream::AgentTools};
    use tokio::{io::AsyncWriteExt, sync::oneshot};

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/v1", listener.local_addr()?);
    let standard = queue(&listener, &url, STANDARD).await?;
    let root = tempfile::tempdir()?;
    let graph = Arc::new(KnowledgeGraph::new(root.path())?);
    let agent = GraphAgent::new(&url, graph.clone(), standard.clone(), None, "system")?;
    let connection = agent.connection.clone().unwrap();
    let parent = CancellationToken::new();
    let tools = AgentTools::new(
        graph.begin_mutation_run(None, false)?,
        graph.ontology(),
        parent.clone(),
    );
    // Drive the installed tools at Pi's execute boundary so we can abort
    // just one tool, independently of Stop or losing the desktop receiver.
    let (started, chat) = oneshot::channel();
    let (finish, finished) = oneshot::channel();
    let context = ChatRunContext {
        profile: None,
        cancellation: parent.clone(),
    };
    let run = context.start_assistant(move |mut sink| async move {
        let chat = sink.agent_chat(connection, "model").await.unwrap();
        assert!(started.send(chat).is_ok());
        finished.await.unwrap();
        Ok(None)
    });
    let chat = chat.await?;
    let mut catalog = Vec::new();
    ordinary::install(
        &mut catalog,
        &agent.with_chat_search(&chat),
        &tools,
        ordinary::Invocation::Tool,
    );
    let turn = || {
        chat.stream(json!({"model":"model","stream":true,"messages":[]}))
            .try_collect::<Vec<_>>()
    };
    let answer = async || {
        let (mut socket, _) = post(&listener, "/v1/chat/completions").await;
        let body = delta(json!({"content":"Done."}), json!("stop")) + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &body, 0).await;
    };
    let (first, ()) = tokio::join!(turn(), answer());
    first?;
    for name in ["search_hybrid", "search_semantic"] {
        let tool = catalog
            .iter()
            .find(|tool| tool.schema().name == name)
            .unwrap();
        let signal = tokio_util::sync::CancellationToken::new();
        let cancelled = standard.stats().counters.cancelled_active;
        let execute = tool.execute(
            "call",
            json!({"query": QUARTERS}),
            signal.clone(),
            Arc::new(|_| {}),
        );
        let hold = async {
            let (mut wire, query) = post(&listener, "/v1/embeddings").await;
            assert_eq!(query["input"], json!([QUARTERS]));
            hold_embedding(&mut wire).await;
            signal.cancel();
            wire
        };
        let (result, mut wire) = tokio::join!(execute, hold);
        assert!(matches!(result, Err(rpi_agent::AgentError::Abort)));
        while standard.stats().counters.cancelled_active == cancelled {
            tokio::task::yield_now().await;
        }
        assert!(!parent.is_cancelled(), "{name} cancelled its parent");
        // Even provider validation for the same chat must wait for EOF.
        let mut next = Box::pin(turn());
        tokio::select! {
            biased;
            result = &mut next => panic!("early continuation: {result:?}"),
            _ = listener.accept() => panic!("continuation reached the server before drain"),
            _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
        }
        wire.write_all(b" ").await?;
        let (resumed, ()) = tokio::join!(next, answer());
        resumed?;
    }
    finish.send(()).unwrap();
    assert!(matches!(run.completion.await, Ok(None)));
    Ok(())
}

#[tokio::test]
async fn stopped_search_drains_before_another_send_and_refusal_retains_keywords() -> Result<()> {
    use tokio::io::AsyncWriteExt;
    use u_forge_core::queue::InferenceError;

    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/v1", listener.local_addr()?);
        let standard = queue(&listener, &url, STANDARD).await?;
        let root = tempfile::tempdir()?;
        let graph = Arc::new(KnowledgeGraph::new(root.path())?);
        let id = ObjectBuilder::location(SITES[1].0.into()).add_to_graph(&graph)?;
        let chunk = graph.add_text_chunk(id, SITES[1].1.into(), ChunkType::UserNote)?[0];
        graph.upsert_chunk_embedding(standard.embedding_space().unwrap(), chunk, &vector(STANDARD, 1))?;
        let agent = Arc::new(GraphAgent::new(&url, graph, standard.clone(), None, "system")?);
        let ask = async || {
            let (mut socket, _) = post(&listener, "/v1/chat/completions").await;
            let search = call(0, "search_hybrid", json!({"query":"canvas", "rerank":false}));
            let body = delta(json!({"tool_calls":[search]}), json!("tool_calls")) + "data: [DONE]\n\n";
            reply(&mut socket, "text/event-stream", &body, 0).await;
            let (wire, query) = post(&listener, "/v1/embeddings").await;
            assert_eq!(query["input"], json!(["canvas"]));
            wire
        };
        let mut run = start(agent.clone(), AssistantMode::Tool)?;
        for lost_receiver in [false, true] {
            let mut wire = ask().await;
            assert!(matches!(run.events.recv().await, Some(ChatEvent::ToolCallStart { .. })));
            hold_embedding(&mut wire).await;
            if lost_receiver {
                drop(run.events);
                assert!(matches!(run.completion.await, Err(ChatRunError::ReceiverClosed)));
            } else {
                run.cancellation.cancel();
                assert!(matches!(run.completion.await, Err(ChatRunError::Interrupted(InferenceError::Cancelled))));
                assert!(run.events.recv().await.is_none());
            }
            // Logical completion doesn't free the service. The following
            // send must wait until the held retrieval body is complete.
            let connection = agent.connection.as_ref().unwrap();
            let mut drain = Box::pin(connection.wait_for_serving_drain());
            assert!(futures::poll!(&mut drain).is_pending());
            run = start(agent.clone(), AssistantMode::Tool)?;
            wire.write_all(b" ").await?;
            drain.await?;
        }

        let mut wire = ask().await;
        let refusal = json!({"error":{
            "message":"All loaded models are pinned", "param":"model", "requested_model":STANDARD,
            "type":"slots_pinned_error", "code":"slots_pinned_error"
        }}).to_string();
        wire.write_all(format!("HTTP/1.1 409 Conflict\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{refusal}", refusal.len()).as_bytes()).await?;
        let (mut answer, request) = post(&listener, "/v1/chat/completions").await;
        let messages = request["messages"].as_array().unwrap();
        let evidence = messages.last().unwrap()["content"].as_str().unwrap();
        assert!(evidence.contains("[FTS]") && evidence.contains(SITES[1].1), "{evidence}");
        assert!(evidence.contains("query embedding unavailable"), "{evidence}");
        let body = delta(json!({"content":"Done."}),json!("stop")) + "data: [DONE]\n\n";
        reply(&mut answer, "text/event-stream", &body, 0).await;
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("Done."));
        let counts = standard.stats().counters;
        assert_eq!((counts.submitted, counts.cancelled_active, counts.unavailable), (3,2,1), "{counts:?}");
        Ok(())
    }).await?
}
