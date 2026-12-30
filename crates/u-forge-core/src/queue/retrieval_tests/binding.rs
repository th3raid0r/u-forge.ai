//! Real factory, registration lookups, admission and HTTP transports.
use super::*;
mod bulk;
use crate::ai::embeddings::EmbeddingProvider;
use crate::lemonade::{
    LoadedModelEntry, ProviderSlot,
    topology::{AdapterId, FabricClaim, MemoryFabric, PlacementProbe, WorkerPlacement},
};

const GGUF: &str = "ggml-org/embeddinggemma-300M-GGUF:Q8_0";
const FLM: &str = "embed-gemma-300m-FLM";

struct Probe;
impl PlacementProbe for Probe {
    fn observe(&self, _: &str, row: &LoadedModelEntry) -> Option<WorkerPlacement> {
        let card = |bus: &str| MemoryFabric::DedicatedVram(AdapterId::PciBus(bus.into()));
        Some(WorkerPlacement {
            incarnation: row.model_name.clone(),
            gpu: if row.device == "gpu" {
                vec![card("0000:01:00.0")]
            } else {
                vec![]
            },
            npu: if row.device == "npu" {
                vec![card("0000:02:00.0")]
            } else {
                vec![]
            },
            host_staging: false,
        })
    }
}

fn candidate(name: &str, backend: Option<&str>) -> SelectedModel {
    SelectedModel {
        model_id: name.into(),
        recipe: if backend.is_some() { "llamacpp" } else { "flm" }.into(),
        checkpoint: if backend.is_some() {
            GGUF
        } else {
            "embed-gemma:300m"
        }
        .into(),
        backend: backend.map(str::to_owned),
        load_opts: ModelLoadOptions {
            llamacpp_device: (backend == Some("vulkan")).then(|| "Vulkan0".into()),
            ..Default::default()
        },
        quality_tier: QualityTier::Standard,
        max_context_window: None,
        tool_capable: false,
        reasoning_capable: false,
        diagnostics: vec![],
    }
}

fn resident(sel: &SelectedModel) -> Value {
    let name = sel.model_id.trim_start_matches("user.");
    let mut options = json!({"ctx_size":2048});
    if let Some(backend) = &sel.backend {
        options["llamacpp_backend"] = json!(backend);
        options["llamacpp_args"] = json!("--ubatch-size 2048");
        if let Some(device) = &sel.load_opts.llamacpp_device {
            options["llamacpp_device"] = json!(device);
        }
    }
    json!({"model_name":name,"recipe":sel.recipe,"checkpoint":sel.checkpoint,"type":"embedding",
        "backend_url":format!("http://localhost/{name}"),"recipe_options":options,
        "device":match sel.backend.as_deref() {None=>"npu",Some("cpu")=>"cpu",_=>"gpu"}})
}

fn health(rows: &[Value]) -> Value {
    json!({"status":"ok","version":"2026.52.0","max_models":{"embedding":2},"all_models_loaded":rows})
}

async fn build(
    service: &Service,
    connection: Arc<LemonadeConnection>,
    selected: &SelectedModel,
    rows: &mut Vec<Value>,
    primary: Option<&crate::LemonadeProvider>,
) -> crate::LemonadeProvider {
    let name = &selected.model_id;
    let row = resident(selected);
    service.bare_registration(
        row["model_name"].as_str().unwrap(),
        "user",
        &selected.recipe,
        &selected.checkpoint,
    );
    let (built, ()) = tokio::join!(
        async {
            if let Some(primary) = primary {
                return primary
                    .activate_companion(selected, &CancellationToken::new())
                    .await
                    .unwrap();
            }
            let built = ProviderFactory::build_with_connection(
                selected,
                Capability::Embedding,
                connection,
                1,
                &[],
            )
            .await
            .unwrap();
            let ProviderSlot::Embedding(provider) = built.provider else {
                panic!()
            };
            provider.as_lemonade().unwrap().clone()
        },
        async {
            if primary.is_some() {
                service
                    .next("GET /v1/health")
                    .await
                    .reply(health(rows))
                    .await;
            }
            service
                .next("GET /v1/health")
                .await
                .reply(health(rows))
                .await;
            let load = service.next("POST /v1/load").await;
            let mut exact = row["recipe_options"].clone();
            exact["model_name"] = json!(name);
            assert_eq!(load.body, exact);
            load.reply(json!({"status":"success","model_name":name,"recipe":selected.recipe,"checkpoint":selected.checkpoint})).await;
            rows.push(row);
            service
                .next("GET /v1/health")
                .await
                .reply(health(rows))
                .await;
            let probe = service.next("POST /v1/embeddings").await;
            assert_eq!(
                probe.body,
                json!({"model":name,"input":["dimension probe"]})
            );
            probe.vector_values(name, vec![1.; 768]).await;
            if primary.is_some() {
                for _ in 0..2 {
                    service
                        .next("GET /v1/health")
                        .await
                        .reply(health(rows))
                        .await;
                }
            }
        }
    );
    built
}

#[tokio::test]
async fn bare_selected_load_requires_effective_health_before_probe() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    for (name, backend) in [
        ("ggml-org/embeddinggemma-300M-GGUF", Some("cpu")),
        ("ggml-org/embeddinggemma-300M-GGUF", Some("vulkan")),
        (FLM, None),
    ] {
        let service = Service::new().await;
        let mut selected = candidate(name, backend);
        selected.load_opts.llamacpp_device = None;
        let mut stale = resident(&selected);
        stale["device"] = json!(if backend == Some("cpu") { "gpu" } else { "cpu" });
        if backend.is_some() {
            stale["recipe_options"]["llamacpp_backend"] = json!(if backend == Some("cpu") {
                "vulkan"
            } else {
                "cpu"
            });
        }
        let stale = health(&[stale]);
        let build = ProviderFactory::build_with_connection(
            &selected,
            Capability::Embedding,
            service.connection(),
            1,
            &[],
        );
        let (result, ()) = tokio::join!(build, async {
            service
                .next("GET /v1/health")
                .await
                .reply(stale.clone())
                .await;
            let load = service.next("POST /v1/load").await;
            assert_eq!(load.body["model_name"], name);
            assert_eq!(load.body["llamacpp_backend"], json!(backend));
            load.reply(json!({"status":"success","model_name":name,"recipe":selected.recipe,"checkpoint":selected.checkpoint})).await;
            service.next("GET /v1/health").await.reply(stale).await;
        });
        assert!(
            result
                .err()
                .unwrap()
                .to_string()
                .contains("verified effective retrieval load")
        );
        assert!(futures::poll!(Box::pin(service.0.accept())).is_pending());
    }
}

#[tokio::test]
async fn rediscovery_during_final_registration_get_revokes_batch_and_fallback() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    for fallback in [false, true] {
        let service = Service::new().await;
        let connection = Arc::new(
            (*service.connection())
                .clone()
                .with_placement_probe(Arc::new(Probe)),
        );
        let mut rows = Vec::new();
        let provider = build(
            &service,
            connection.clone(),
            &candidate("user.gemma-cpu", Some("cpu")),
            &mut rows,
            None,
        )
        .await;
        {
            let mut metadata = service.1.lock();
            metadata.insert("/v1/health".into(), health(&rows));
            metadata.insert("/v1/models?show_all=true".into(), json!({"data":[]}));
            metadata.insert("/v1/system-info".into(), json!({}));
        }
        let mut batch = Box::pin(provider.embed_batch(vec!["one".into(), "two".into()]));
        let revoke = async {
            if fallback {
                let post = service.next("POST /v1/embeddings").await;
                assert_eq!(post.body["input"], json!(["one", "two"]));
                post.vector_values(&provider.model, vec![1.; 768]).await;
            }
            // The initial batch also discovers its claim. Each dispatch has
            // two lookups: request preparation and binding verification.
            let path = "/v1/models/user.gemma-cpu";
            let row = service.metadata(path).unwrap();
            for _ in 0..if fallback { 1 } else { 2 } {
                service
                    .next(&format!("GET {path}"))
                    .await
                    .reply(row.clone())
                    .await;
            }
            let held = service.next(&format!("GET {path}")).await;
            tokio::select! {
                result = crate::lemonade::LemonadeServerCatalog::discover_with_connection(connection) => { result.unwrap(); },
                _ = service.next("POST /v1/load") => panic!("unexpected dispatch during discovery"),
            }
            held.reply(row).await;
        };
        tokio::select! {
            result = &mut batch => panic!("completed before revocation: {result:?}"),
            _ = revoke => {}
        }
        tokio::select! {
            result = batch => assert!(result.unwrap_err().to_string().contains("unchanged resident")),
            _ = model_fixture::accept(&service.0, |path| service.metadata(path)) => panic!("revoked grant reached load or inference"),
        }
    }
}

fn chat_profile(
    service: &Service,
    mut rows: Vec<Value>,
) -> crate::lemonade::LemonadeRuntimeProfile {
    use crate::lemonade::LemonadeRuntimeProfile;
    let name = "user.gemma-chat";
    let profile = LemonadeRuntimeProfile::new(name, false, Default::default())
        .with_checkpoint("org/Gemma:Q4")
        .with_backend_profile("llamacpp", Some("cuda".into()), Some("gpu".into()));
    rows.push(json!({"model_name":"gemma-chat","recipe":"llamacpp","checkpoint":"org/Gemma:Q4","type":"llm",
        "backend_url":"http://localhost/chat","device":"gpu","recipe_options":{"llamacpp_backend":"cuda"}}));
    let mut live = health(&rows);
    live["max_models"]["llm"] = json!(1);
    {
        let mut metadata = service.1.lock();
        metadata.insert("/v1/health".into(), live);
        metadata.insert(
            "/v1/models/user.gemma-chat".into(),
            model_fixture::row("gemma-chat", "llamacpp", "chat", "org/Gemma:Q4"),
        );
        metadata.insert("/v1/models?show_all=true".into(), json!({"data":[]}));
        metadata.insert("/v1/system-info".into(), json!({}));
    }
    profile
}

#[tokio::test]
async fn warm_chat_reports_the_per_request_window_for_direct_and_assistant_runs() {
    use crate::lemonade::{ChatEventSink, ChatRunContext, LemonadeRuntime};
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let connection = Arc::new(
        (*service.connection())
            .clone()
            .with_placement_probe(Arc::new(Probe)),
    );
    let runtime = Arc::new(LemonadeRuntime::from_connection(connection));
    let mut windows = Vec::new();
    for (assistant, size) in [(false, 8192), (true, 65_536)] {
        for aggregate in [false, true] {
            let profile = chat_profile(&service, vec![]);
            {
                let mut metadata = service.1.lock();
                let row = &mut metadata.get_mut("/v1/health").unwrap()["all_models_loaded"][0];
                row["parallel"] = json!({"requests":3,"kv":"per_request","context_tokens":size});
                if aggregate {
                    row["recipe_options"]["ctx_size"] = json!(size * 3);
                }
            }
            let context = ChatRunContext {
                profile: Some((runtime.clone(), profile)),
                cancellation: CancellationToken::new(),
            };
            let report = |sink: ChatEventSink| async move {
                Ok(sink.loaded_context().map(|n| n.to_string()))
            };
            let run = if assistant {
                context.start_assistant(report)
            } else {
                context.start(report)
            };
            tokio::select! {
                result = run.completion => windows.push(result.unwrap()),
                _ = service.next("POST /v1/load") => panic!("warm chat tried to load"),
            }
        }
    }
    assert_eq!(
        windows.iter().map(Option::as_deref).collect::<Vec<_>>(),
        [Some("8192"), Some("8192"), Some("65536"), Some("65536")]
    );
}

#[tokio::test]
async fn rig_rechecks_residency_after_a_dropped_turn_drains() {
    use crate::lemonade::{ChatRunContext, LemonadeRuntime, LemonadeServerCatalog};
    use futures::StreamExt;
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let connection = Arc::new(
        (*service.connection())
            .clone()
            .with_placement_probe(Arc::new(Probe)),
    );
    let profile = chat_profile(&service, vec![]);
    let model = profile.model_id.clone();
    let context = ChatRunContext {
        profile: Some((
            Arc::new(LemonadeRuntime::from_connection(connection.clone())),
            profile,
        )),
        cancellation: CancellationToken::new(),
    };
    let (queued, waiting) = tokio::sync::oneshot::channel();
    let route = connection.clone();
    let run = context.start(move |mut sink| async move {
        let agent = sink.agent_chat(route, &model).await.unwrap();
        let body = json!({"model":model,"stream":true,"messages":[]});
        let mut first = Box::pin(agent.stream(body.clone()));
        first.next().await.unwrap().unwrap();
        drop(first); // The transport still owns the unfinished HTTP body.
        agent.wait_for_exchange().await;
        let mut next = Box::pin(agent.stream(body));
        tokio::select! {
            _ = agent.wait_for_exchange() => queued.send(()).unwrap(),
            result = next.next() => panic!("turn did not queue: {result:?}"),
        }
        let error = next.next().await.unwrap().unwrap_err();
        assert!(error.to_string().contains("unchanged resident"), "{error}");
        Ok(None)
    });
    let mut first = service.next("POST /v1/chat/completions").await;
    let start = "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n";
    let end = "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    first.socket.write_all(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{start}",
        start.len() + end.len()
    ).as_bytes()).await.unwrap();
    tokio::select! {
        _ = service.next("POST /v1/chat/completions") => panic!("revoked turn dispatched"),
        () = async {
            waiting.await.unwrap();
            LemonadeServerCatalog::discover_with_connection(connection).await.unwrap();
            first.socket.write_all(end.as_bytes()).await.unwrap();
            run.completion.await.unwrap();
        } => {}
    }
}

#[tokio::test]
async fn warm_chat_uses_its_claim_until_completion_and_rejects_a_rediscovered_lease() {
    use crate::lemonade::{
        ChatMessage, ChatRequest, LemonadeChatProvider, LemonadeRuntime, LemonadeServerCatalog,
    };
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let connection = Arc::new(
        (*service.connection())
            .clone()
            .with_placement_probe(Arc::new(Probe)),
    );
    let mut rows = Vec::new();
    let cpu = build(
        &service,
        connection.clone(),
        &candidate("user.gemma-cpu", Some("cpu")),
        &mut rows,
        None,
    )
    .await;
    let profile = chat_profile(&service, rows);
    let name = profile.model_id.as_str();
    let runtime = Arc::new(LemonadeRuntime::from_connection(connection.clone()));
    let provider = LemonadeChatProvider::from_connection(connection.clone(), name);
    let acquire = async || {
        tokio::select! {
            result = runtime.acquire(&profile) => result.unwrap(),
            _ = service.next("POST /v1/load") => panic!("warm acquisition attempted a reload"),
        }
    };
    let prompt = || ChatRequest::new(vec![ChatMessage::user("fixture")]);
    let lease = acquire().await;
    let (result, ()) = tokio::join!(provider.complete_with_lease(prompt(), lease), async {
        let chat = service.next("POST /v1/chat/completions").await;
        assert_eq!(chat.body["model"], name);
        assert!(chat.body.get("llamacpp_backend").is_none());
        let (embedded, ()) = tokio::join!(cpu.embed("fixture"), async {
            service
                .next("POST /v1/embeddings")
                .await
                .vector_values(&cpu.model, vec![1.; 768])
                .await;
        });
        embedded.unwrap();
        chat.reply(json!({"id":"1","choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]})).await;
    });
    result.unwrap();

    // Even with enough work for two batches, optional activation must
    // not serialize an independent CPU lane behind this retained GPU turn.
    let mut stream = provider.complete_stream_with_lease(prompt(), acquire().await);
    let mut chat = service.next("POST /v1/chat/completions").await;
    let first = "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n";
    let end = "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    chat.socket.write_all(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{first}",
        first.len() + end.len()
    ).as_bytes()).await.unwrap();
    assert_eq!(
        stream.recv().await.unwrap().unwrap(),
        crate::lemonade::StreamToken::Content("first".into())
    );
    bulk::cpu_during_stream(&service, cpu).await;
    chat.socket.write_all(end.as_bytes()).await.unwrap();
    while let Some(item) = stream.recv().await {
        item.unwrap();
    }

    // A changed per-request window invalidates a fitted turn even when
    // recipe options, registration and placement still match.
    let stale = acquire().await;
    {
        let mut metadata = service.1.lock();
        let rows = &mut metadata.get_mut("/v1/health").unwrap()["all_models_loaded"];
        let chat = rows.as_array_mut().unwrap().last_mut().unwrap();
        chat["parallel"] = json!({"requests":3,"kv":"per_request","context_tokens":8192});
    }
    tokio::select! {
        result = provider.complete_with_lease(prompt(), stale) => assert!(result.unwrap_err().to_string().contains("unchanged resident")),
        _ = service.next("POST /v1/chat/completions") => panic!("stale window reached inference"),
    }

    // Cancellation during the direct stream's serialized verification must
    // release the attempt without waiting for the GET or arming a POST.
    let token = CancellationToken::new();
    let mut stream = provider.complete_stream_with_lease_and_cancellation(
        prompt(),
        acquire().await,
        token.clone(),
    );
    let held = service.next("GET /v1/health").await;
    token.cancel();
    assert!(stream.recv().await.is_none());
    let lease = acquire().await;
    drop(held);
    tokio::select! {
        result = LemonadeServerCatalog::discover_with_connection(connection) => {result.unwrap();},
        _ = service.next("POST /v1/load") => panic!("discovery loaded a model"),
    }
    tokio::select! {
        result = provider.complete_with_lease(prompt(),lease) => assert!(result.unwrap_err().to_string().contains("unchanged resident")),
        _ = service.next("POST /v1/chat/completions") => panic!("stale lease reached inference"),
    }
}

#[tokio::test]
async fn two_warm_registrations_reach_the_wire_without_a_handoff_load() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    for other in [
        candidate("user.gemma-gpu", Some("vulkan")),
        candidate(FLM, None),
    ] {
        let service = Service::new().await;
        let connection = Arc::new(
            (*service.connection())
                .clone()
                .with_placement_probe(Arc::new(Probe)),
        );
        let mut rows = Vec::new();
        let a = build(
            &service,
            connection.clone(),
            &candidate("user.gemma-cpu", Some("cpu")),
            &mut rows,
            None,
        )
        .await;
        let b = build(&service, connection.clone(), &other, &mut rows, Some(&a)).await;
        service.1.lock().insert("/v1/health".into(), health(&rows));
        let (left, right, ()) = tokio::join!(a.embed("left"), b.embed("right"), async {
            // Neither request receives a byte until both are inside the service.
            let first = service.next("POST /v1/embeddings").await;
            let second = service.next("POST /v1/embeddings").await;
            assert_ne!(first.body["model"], second.body["model"]);
            for request in [second, first] {
                let (model, input) = if request.body["model"] == a.model {
                    (&a.model, "left")
                } else {
                    (&b.model, "right")
                };
                assert_eq!(request.body, json!({"model":model,"input":[input]}));
                request.vector_values(model, vec![1.; 768]).await;
            }
        });
        left.unwrap();
        right.unwrap();
        // Health can describe an evicted worker, a replacement at a new port,
        // or two names fronting the same process. None can keep a partial grant.
        let check = async |snapshot: Value| {
            let (claim, ()) = tokio::join!(b.resident_claim(), async {
                service.next("GET /v1/health").await.reply(snapshot).await;
            });
            claim
        };
        let FabricClaim::Resident(binding) = check(health(&rows)).await else {
            panic!()
        };
        let mut replacement = rows.clone();
        replacement[1]["backend_url"] = json!("http://localhost/replaced");
        let client = crate::lemonade::LemonadeHttpClient::from_connection(connection.clone());
        for stale in [health(&replacement), health(&rows[..1])] {
            let (result, ()) = tokio::join!(binding.verify(&client), async {
                service.next("GET /v1/health").await.reply(stale).await;
            });
            assert!(result.is_err());
        }
        replacement[1]["backend_url"] = rows[0]["backend_url"].clone();
        assert!(matches!(
            check(health(&replacement)).await,
            FabricClaim::ServerExclusive { .. }
        ));
        let mut single = health(&rows);
        single["max_models"]["embedding"] = json!(1);
        assert!(matches!(
            check(single).await,
            FabricClaim::ServerExclusive { .. }
        ));
        let mut full = health(&rows[..1]);
        full["max_models"]["embedding"] = json!(1);
        let token = CancellationToken::new();
        service.1.lock().insert("/v1/health".into(), full);
        let rejected = tokio::select! {
            result = a.activate_companion(&other, &token) => result,
            _ = service.next("POST /v1/load") => panic!("one slot must not trigger a companion load"),
        };
        assert!(matches!(
            rejected,
            Err(InferenceError::CapabilityUnavailable {
                capability: "spare companion embedding residency"
            })
        ));
    }
}
