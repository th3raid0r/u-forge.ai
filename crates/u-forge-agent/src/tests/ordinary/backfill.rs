use super::*;
use u_forge_core::{
    AppConfig, ChunkType,
    config::SearchAdmission,
    lemonade::{ProviderFactory, QualityTier, SelectedModel, model_fixture},
    search::{
        HybridSearchConfig, search_hybrid_response, search_user_hybrid_response_with_cancellation,
    },
};

const MODEL: &str = "embed-gemma-300m-FLM";
const CHECKPOINT: &str = "embed-gemma:300m";

// Each batch reconciles the registered profile before the POST, including
// the dimension probe. Keep these exchanges on the same listener as Pi.
async fn batch(listener: &TcpListener) -> (TcpStream, Value) {
    health(
        listener,
        r#"{"all_models_loaded":[{"model_name":"embed-gemma-300m-FLM"}]}"#,
    )
    .await;
    let next = async |path| {
        let socket = model_fixture::accept(listener, |request| {
            request
                .strip_prefix("/v1/models/")
                .map(|_| model_fixture::row(MODEL, "flm", "embeddings", CHECKPOINT))
        })
        .await;
        read_request(socket, path).await
    };
    let (mut load, body) = next("/v1/load").await;
    assert_eq!(body["model_name"], MODEL);
    let loaded =
        json!({"status":"success","model_name":MODEL,"recipe":"flm","checkpoint":CHECKPOINT});
    reply(&mut load, "application/json", &loaded.to_string(), 0).await;
    assert_eq!(body["ctx_size"], 2048);
    let effective = json!({"status":"ok","all_models_loaded":[{
        "model_name":MODEL,"recipe":"flm","checkpoint":CHECKPOINT,
        "device":"npu","recipe_options":{"ctx_size":2048}
    }]});
    health(listener, &effective.to_string()).await;
    let (socket, body) = next("/v1/embeddings").await;
    assert_eq!(body["model"], MODEL);
    (socket, body["input"].clone())
}

async fn vectors(mut socket: TcpStream, count: usize) {
    let data: Vec<_> = (0..count)
        .map(|index| json!({"index":index,"object":"embedding","embedding":vec![1.;768]}))
        .collect();
    let body = json!({"object":"list","model":CHECKPOINT,"data":data,"usage":{"prompt_tokens":count,"total_tokens":count}});
    reply(&mut socket, "application/json", &body.to_string(), 0).await;
}

async fn registered_queue(listener: &TcpListener, url: &str) -> Arc<InferenceQueue> {
    let selected = SelectedModel {
        model_id: MODEL.into(),
        recipe: "flm".into(),
        backend: None,
        checkpoint: CHECKPOINT.into(),
        quality_tier: QualityTier::Standard,
        load_opts: Default::default(),
        tool_capable: false,
        reasoning_capable: false,
        max_context_window: None,
        diagnostics: vec![],
    };
    let (provider, ()) = tokio::join!(
        ProviderFactory::build(&selected, Capability::Embedding, url, 1, &[]),
        async {
            let (probe, input) = batch(listener).await;
            assert_eq!(input, json!(["dimension probe"]));
            vectors(probe, 1).await;
        }
    );
    let mut config = AppConfig::default();
    config.workload.search_admission = SearchAdmission::Immediate;
    Arc::new(
        InferenceQueueBuilder::new()
            .with_config(config)
            .with_provider(provider.unwrap())
            .build(),
    )
}

#[tokio::test]
async fn chat_mode_search_precedes_generation_and_stop_spans_both() {
    timeout(WAIT, async {
        for stop_search in [true, false] {
            let (graph, _dir, guardian, ..) = graph_with_edge_contract();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            let queue = registered_queue(&listener, &url).await;
            let note = "The ferrymen refuse to sail until the baron pays them.";
            let chunk = graph
                .add_text_chunk(guardian, note.into(), ChunkType::UserNote)
                .unwrap()[0];
            graph
                .upsert_chunk_embedding(queue.embedding_space().unwrap(), chunk, &[1.; 768])
                .unwrap();
            let agent = Arc::new(GraphAgent::new(&url, graph, queue, None, "system").unwrap());
            let question = "Why is the Grey Gull still tied up?";
            let mut run = agent.start_run(AgentRunRequest {
                model_id: "model".into(),
                prompt: question.into(),
                history: vec![],
                reasoning: ReasoningPolicy::Default,
                params: AgentParams {
                    assistant_mode: u_forge_core::AssistantMode::Chat,
                    max_tokens: Some(8192),
                    ..Default::default()
                },
                context: ChatRunContext {
                    profile: Some((Arc::new(LemonadeRuntime::new(&url)), profile())),
                    cancellation: Default::default(),
                },
            });
            let (socket, input) = batch(&listener).await;
            assert_eq!(input, json!([question]));
            if stop_search {
                run.cancellation.cancel();
                vectors(socket, 1).await;
            } else {
                vectors(socket, 1).await;
                let mut warm: Value = serde_json::from_str(WARM).unwrap();
                warm["all_models_loaded"][0]["recipe_options"]["ctx_size"] = json!(1024);
                health(&listener, &warm.to_string()).await;
                let (mut socket, wire) = receive(&listener, "/v1/chat/completions").await;
                assert!(
                    wire["messages"][0]["content"]
                        .as_str()
                        .unwrap()
                        .contains(note)
                );
                assert!((1..1024).contains(&wire["max_tokens"].as_u64().unwrap()));
                assert!(wire.get("tools").is_none());
                // No response headers or SSE data yet.
                assert!(matches!(
                    run.events.recv().await,
                    Some(ChatEvent::ContextUsed(_))
                ));
                let late =
                    delta(json!({"content":"the crew."}), json!("stop")) + "data: [DONE]\\n\\n";
                reply(
                    &mut socket,
                    "text/event-stream",
                    &delta(json!({"content":"Ask "}), Value::Null),
                    late.len(),
                )
                .await;
                assert_eq!(
                    run.events.recv().await,
                    Some(ChatEvent::TextDelta("Ask ".into()))
                );
                run.cancellation.cancel();
                let _ = socket.write_all(late.as_bytes()).await;
            }
            assert!(matches!(
                run.completion.await,
                Err(ChatRunError::Interrupted(InferenceError::Cancelled))
            ));
            assert!(run.events.recv().await.is_none());
        }
    })
    .await
    .unwrap();
}

// Give the waiting peer a chance to dispatch. Race the wire against a real
// bounded admission decision, not a sleep or a single poll of accept.
async fn assert_occupied(listener: &TcpListener, graph: &KnowledgeGraph, queue: &InferenceQueue) {
    let before = queue.stats().counters;
    let config = HybridSearchConfig::default();
    tokio::select! {
        biased;
        _ = listener.accept() => panic!("provider entered before held HTTP settled"),
        probe = search_hybrid_response(graph, queue, None, "bell", &config) => {
            assert_eq!(probe.unwrap().outcomes.standard_semantic.status, SearchStageStatus::Unavailable);
            assert_eq!(queue.stats().counters.timed_out, before.timed_out + 1);
        }
    }
}

#[tokio::test]
async fn pi_and_user_search_during_backfill_hold_the_tail_until_cancelled_http_settles() {
    timeout(WAIT, exercise_backfill()).await.unwrap();
}

async fn exercise_backfill() {
    let (graph, _dir, guardian, ..) = graph_with_edge_contract();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let queue = registered_queue(&listener, &url).await;
    let chunk = graph
        .add_text_chunk(
            guardian,
            "Guardian keeps the bell.".into(),
            ChunkType::Description,
        )
        .unwrap()[0];
    graph
        .upsert_chunk_embedding(queue.embedding_space().unwrap(), chunk, &[1.; 768])
        .unwrap();
    let texts: Vec<_> = (0..33).map(|i| format!("item {i}")).collect();
    let serve = async {
        let (first, input) = batch(&listener).await;
        assert_eq!(input, json!(&texts[..32]));
        let mut run = start(&url, graph.clone(), queue.clone());
        // Even chat health waits for the first batch to finish.
        assert_occupied(&listener, &graph, &queue).await;
        vectors(first, 32).await;
        health(&listener, WARM).await;
        let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
        let tools = request["tools"].as_array().unwrap();
        assert_eq!(
            tools
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap())
                .collect::<HashSet<_>>(),
            HashSet::from([
                "search_fts",
                "search_hybrid",
                "search_semantic",
                "upsert_node",
                "upsert_edge",
                "viewpoint"
            ])
        );
        let query = "chime";
        assert!(graph.search_chunks_fts(query, 5).unwrap().is_empty());
        let search = call(0, "search_semantic", json!({"query":query}));
        let body = delta(
            json!({"role":"assistant","tool_calls":[search]}),
            Value::Null,
        ) + &delta(json!({}), json!("tool_calls"))
            + "data: [DONE]\n\n";
        // A complete tool delta and [DONE] still aren't a settled HTTP body.
        reply(&mut socket, "text/event-stream", &body, 1).await;
        assert_occupied(&listener, &graph, &queue).await;
        assert!(run.events.is_empty());
        socket.write_all(b"\n").await.unwrap();
        assert!(
            matches!(run.events.recv().await, Some(ChatEvent::ToolCallStart {name,..}) if name == "search_semantic")
        );
        let (stage, input) = batch(&listener).await;
        assert_eq!(input, json!([query]));
        vectors(stage, 1).await;
        let Some(ChatEvent::ToolResult { content, .. }) = run.events.recv().await else {
            panic!("missing awaited evidence")
        };
        assert!(
            content.contains("Semantic search results")
                && content.contains("[SEM]")
                && content.contains("Guardian keeps the bell.")
                && content.contains(&guardian.to_string()),
            "{content}"
        );
        health(&listener, WARM).await;
        let (mut answer, continuation) = receive(&listener, "/v1/chat/completions").await;
        let last = continuation["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(last["tool_call_id"], "call-0");
        assert_eq!(last["content"], content);
        assert!(
            last["content"]
                .to_string()
                .contains("Guardian keeps the bell.")
        );
        let prefix = delta(
            json!({"role":"assistant","content":"checking"}),
            Value::Null,
        );
        let late = delta(json!({"content":"obsolete"}), Value::Null)
            + &delta(json!({}), json!("stop"))
            + "data: [DONE]\n\n";
        reply(&mut answer, "text/event-stream", &prefix, late.len()).await;
        assert_eq!(
            run.events.recv().await,
            Some(ChatEvent::TextDelta("checking".into()))
        );

        // Pi's delta doesn't synchronize with the bulk producer. The outer
        // timeout bounds this wait; join! keeps driving embed_many until the
        // tail starts behind chat (first batch + two probes + search + tail).
        tokio::select! {
            biased;
            _ = listener.accept() => panic!("tail dispatched before chat HTTP settled"),
            () = async {
                while queue.stats().counters.started < 5 {
                    tokio::task::yield_now().await;
                }
            } => {}
        }
        // The independent search must reach admission, not silently skip an
        // absent or incompatible lane.
        let before = queue.stats().counters;
        assert_eq!(
            (before.started, before.succeeded, before.timed_out),
            (5, 2, 2)
        );
        let response = search_user_hybrid_response_with_cancellation(
            &graph,
            &queue,
            None,
            "bell",
            &HybridSearchConfig::default(),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(response.outcomes.fts.status, SearchStageStatus::Applied);
        assert_eq!(
            response.outcomes.standard_semantic.status,
            SearchStageStatus::Unavailable
        );
        assert_eq!(response.results[0].node.id, guardian);
        let after = queue.stats().counters;
        assert_eq!(after.started, before.started + 1);
        assert_eq!(after.unavailable, before.unavailable + 1);

        run.cancellation.cancel();
        assert!(matches!(
            run.completion.await,
            Err(ChatRunError::Interrupted(InferenceError::Cancelled))
        ));
        // Logical Stop cannot release the tail while the body is outstanding.
        assert_occupied(&listener, &graph, &queue).await;
        answer.write_all(late.as_bytes()).await.unwrap();
        let (tail, input) = batch(&listener).await;
        assert_eq!(input, json!(["item 32"]));
        vectors(tail, 1).await;
        assert!(run.events.recv().await.is_none());
    };
    let (bulk, ()) = tokio::join!(queue.embed_many(texts.clone()), serve);
    assert_eq!(bulk.unwrap().len(), texts.len());
}
