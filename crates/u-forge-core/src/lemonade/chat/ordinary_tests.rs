//! Drive real providers against an ordinary service, not the private CPU adapter.
use super::*;
use crate::{
    lemonade::{
        BuiltProvider, Capability, CoordinatedChatProvider, LemonadeRuntime,
        LemonadeRuntimeProfile, ProviderFactory, ProviderSlot, QualityTier, SelectedModel,
        serving_admission::SHARED_OWNER_TEST,
    },
    queue::{InferenceError, InferenceQueueBuilder, admission::EmbeddingOrigin},
};
use futures::poll;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

const WAIT: Duration = Duration::from_secs(5);
const DELTA: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n";
const FINAL: &str = "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
const WARM: &str =
    r#"{"status":"ok","all_models_loaded":[{"model_name":"model","recipe":"gufo"}]}"#;

fn provider(listener: &TcpListener) -> CoordinatedChatProvider {
    let connection = Arc::new(
        LemonadeConnection::external(&format!("http://{}/v1", listener.local_addr().unwrap()))
            .unwrap(),
    );
    CoordinatedChatProvider {
        provider: LemonadeChatProvider::from_connection(connection.clone(), "model"),
        runtime: Arc::new(LemonadeRuntime::from_connection(connection)),
        profile: LemonadeRuntimeProfile::new("model", false, Default::default())
            .with_backend_profile("gufo", None, None),
    }
}

async fn request(listener: &TcpListener, path: &str) -> TcpStream {
    use crate::lemonade::model_fixture;
    let mut socket = model_fixture::accept(listener, |request| {
        if request.eq_ignore_ascii_case(path) {
            return None;
        }
        let id = request
            .strip_prefix("/v1/models/")?
            .trim_start_matches("user.");
        let (recipe, label) = match id {
            "whispercpp" | "flm" => (id, "transcription"),
            "kokoro" => (id, "tts"),
            "model" | "replacement" => ("gufo", "chat"),
            _ => panic!("unexpected model {id}"),
        };
        model_fixture::direct(request, recipe, label)
    })
    .await;
    let mut bytes = Vec::new();
    loop {
        assert_ne!(socket.read_buf(&mut bytes).await.unwrap(), 0);
        if let Some(end) = bytes.windows(4).position(|line| line == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..end]).to_lowercase();
            assert_eq!(headers.split_whitespace().nth(1).unwrap(), path);
            let length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length: "))
                .map(|size| size.parse::<usize>().unwrap())
                .unwrap_or_default();
            if bytes.len() >= end + 4 + length {
                return socket;
            }
        }
    }
}

async fn json(listener: &TcpListener, path: &str, body: &str) {
    let mut socket = request(listener, path).await;
    socket.write_all(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ).as_bytes()).await.unwrap();
}

// Leave the HTTP message incomplete even when the SSE terminator has arrived.
async fn streaming(listener: &TcpListener, first: &str, tail: &str) -> TcpStream {
    stream_on(listener, WARM, first, tail).await
}

async fn stream_on(listener: &TcpListener, health: &str, first: &str, tail: &str) -> TcpStream {
    json(listener, "/v1/health", health).await;
    let mut socket = request(listener, "/v1/chat/completions").await;
    socket.write_all(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{first}",
        first.len() + tail.len()
    ).as_bytes()).await.unwrap();
    socket
}

fn prompt() -> ChatRequest {
    ChatRequest::new(vec![ChatMessage::user("hello")])
}

async fn reject<T>(
    listener: &TcpListener,
    operation: impl Future<Output = Result<T>>,
    row: serde_json::Value,
) {
    let body = row.to_string();
    let (result, ()) = tokio::join!(operation, json(listener, "/v1/models/user.denied", &body));
    let error = result.err().expect("model policy should reject request");
    assert!(
        matches!(
            error.downcast_ref::<InferenceError>(),
            Some(InferenceError::CapabilityUnavailable { .. })
        ),
        "{error}"
    );
    assert!(!format!("{error:#}").contains("private"));
    assert!(poll!(Box::pin(listener.accept())).is_pending());
}

#[tokio::test]
async fn local_policy_rejects_chat_overrides_and_wired_speech_without_dispatch_or_fence() {
    use crate::ai::transcription::TranscriptionProvider;
    use crate::lemonade::{
        LemonadeSttProvider, LemonadeTranscriptionProvider, LemonadeTtsProvider, model_fixture::row,
    };
    use serde_json::json;
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let chat = LemonadeChatProvider::new(&url, "model");
        for (field, value) in [
            ("id",json!("different")), ("recipe",json!("cloud")), ("recipe",json!("unknown")),
            ("cloud_provider",json!("private")), ("provider",json!("private")),
            ("downloaded",json!(false)), ("labels",json!(["embeddings"])),
            ("components",json!(["local","cloud"])), ("routing",json!({"default":"unknown"})),
            ("classifier",json!("cloud")), ("fallback",json!("cloud")),
        ] {
            let mut registration = row("denied", "llamacpp", "chat", "private");
            registration[field] = value;
            reject(&listener, chat.complete(prompt().with_model("user.denied")), registration).await;
        }
        let mut stream = chat.complete_stream(prompt().with_model("user.denied"));
        reject(&listener, async { stream.recv().await.unwrap().map(|_| ()) }, row("denied", "router", "chat", "private")).await;

        let mut omni = row("denied", "flm", "transcription", "private");
        omni["labels"] = json!(["audio","chat","transcription"]);
        let stt = LemonadeSttProvider::new(&url, "user.denied");
        reject(&listener, stt.transcribe(vec![1], "fixture.wav"), omni.clone()).await;
        let speech = LemonadeTranscriptionProvider::new(&url, "user.denied");
        reject(&listener, speech.transcribe(vec![1], "fixture.wav"), omni).await;
        let tts = LemonadeTtsProvider::new(&url, "user.denied");
        reject(&listener, tts.synthesize_default("fixture"), row("denied", "cloud", "tts", "private")).await;

        let (result, ()) = tokio::join!(chat.complete(prompt()), json(&listener, "/v1/chat/completions", r#"{"id":"ok","choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#));
        assert_eq!(result.unwrap().id, "ok");
    }).await.unwrap();
}

#[tokio::test]
async fn exact_dynamic_flm_needs_current_public_evidence_and_cannot_follow_redirects() {
    use crate::lemonade::model_fixture::row;
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let chat = LemonadeChatProvider::new(&url, "dynamic-FLM");
        for status in ["404 Not Found", "503 Service Unavailable", "307 Temporary Redirect", "200 OK"] {
            let (result, ()) = tokio::join!(chat.complete(prompt()), async {
                for prefix in ["user", "extra", "builtin"] {
                    let mut peer = request(&listener, &format!("/v1/models/{prefix}.dynamic-flm")).await;
                    peer.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").await.unwrap();
                }
                let mut peer = request(&listener, "/v1/models/dynamic-flm").await;
                let body = row("dynamic-FLM", "flm", "chat", "tag").to_string();
                peer.write_all(format!("HTTP/1.1 {status}\r\nLocation: {url}/redirect\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                if status == "200 OK" {
                    let mut peer = request(&listener, "/internal/aliases").await;
                    peer.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n").await.unwrap();
                    json(&listener,"/v1/chat/completions", r#"{"id":"ok","choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#).await;
                }
            });
            if status == "200 OK" {
                assert_eq!(result.unwrap().id, "ok");
            } else {
                assert!(matches!(result.unwrap_err().downcast_ref::<InferenceError>(), Some(InferenceError::CapabilityUnavailable { .. })));
            }
        }
    }).await.unwrap();
}

#[tokio::test]
async fn stopped_direct_run_drains_before_replacement_activation_or_bulk() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let old = provider(&listener);
        let replacement = provider(&listener);
        let serving = replacement.runtime.connection().serving_admission();
        let mut run = old.provider.start_run(
            prompt(),
            ChatRunContext {
                profile: Some((old.runtime, old.profile)),
                cancellation: Default::default(),
            },
        );
        let mut socket = streaming(&listener, DELTA, FINAL).await;
        assert_eq!(
            run.events.recv().await,
            Some(ChatEvent::TextDelta("first".into()))
        );
        let token = CancellationToken::new();
        let bulk = serving
            .owner()
            .admit_embedding(serving.claim(), EmbeddingOrigin::Bulk, &token);
        tokio::pin!(bulk);
        assert!(poll!(&mut bulk).is_pending());
        let activate = replacement.runtime.activate(&replacement.profile);
        tokio::pin!(activate);
        assert!(poll!(&mut activate).is_pending());
        assert_eq!(serving.owner().pending_count(), 2);
        run.cancellation.cancel();
        assert!(matches!(
            run.completion.await,
            Err(ChatRunError::Interrupted(InferenceError::Cancelled))
        ));
        assert!(run.events.recv().await.is_none());
        assert!(poll!(&mut activate).is_pending());
        assert!(poll!(&mut bulk).is_pending());
        assert!(poll!(Box::pin(listener.accept())).is_pending());
        socket.write_all(FINAL.as_bytes()).await.unwrap();
        // Generation bypasses the older bulk waiter once, and discovers
        // changed live state only after the drain.
        let (loaded, ()) = tokio::join!(activate, async {
            json(&listener, "/v1/health", r#"{"all_models_loaded":[]}"#).await;
            json(
                &listener,
                "/v1/load",
                r#"{"status":"success","model_name":"model"}"#,
            )
            .await;
            json(&listener, "/v1/health", WARM).await;
        });
        assert!(loaded.unwrap());
        drop(bulk.await.unwrap());
    })
    .await
    .unwrap();
}

fn queue(listener: &TcpListener) -> crate::queue::InferenceQueue {
    InferenceQueueBuilder::new()
        .with_provider(BuiltProvider {
            provider: ProviderSlot::Chat(Box::new(provider(listener))),
            name: "chat".into(),
            capability: Capability::TextGeneration,
            weight: 1,
        })
        .build()
}

#[tokio::test]
async fn parallel_queued_streams_share_one_residency_and_drain_independently() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        for (reported, admitted) in [(8, 3), (2, 2), (1, 1)] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let queue = queue(&listener);
            let mut health: serde_json::Value = serde_json::from_str(WARM).unwrap();
            health["all_models_loaded"][0]["parallel"] = serde_json::json!({
                "requests":reported, "kv":"per_request", "context_tokens":8192
            });
            let health = health.to_string();
            let mut open = Vec::new();
            for name in ["Bell", "Ferry", "Pier"].into_iter().take(admitted) {
                let mut job = queue.submit_generate_stream(prompt()).unwrap();
                let socket =
                    stream_on(&listener, &health, &DELTA.replace("first", name), FINAL).await;
                assert_eq!(
                    job.stream.recv().await.unwrap().unwrap(),
                    StreamToken::Content(name.into())
                );
                open.push((job, socket));
            }
            let mut next = queue.submit_generate_stream(prompt()).unwrap();
            let (cancelled, mut draining) = open.remove(0);
            cancelled.cancel();
            let result = cancelled.completion.await;
            assert!(
                matches!(result, Err(InferenceError::Cancelled)),
                "{result:?} at {reported}"
            );
            let serving = provider(&listener).runtime.connection().serving_admission();
            while serving.owner().pending_count() == 0 {
                tokio::task::yield_now().await;
            }
            assert!(poll!(Box::pin(listener.accept())).is_pending());
            draining.write_all(FINAL.as_bytes()).await.unwrap();
            let _replacement = stream_on(&listener, &health, FINAL, "").await;
            assert_eq!(
                next.stream.recv().await.unwrap().unwrap(),
                StreamToken::FinishReason("stop".into())
            );
            next.completion.await.unwrap();
            for (mut job, mut socket) in open {
                socket.write_all(FINAL.as_bytes()).await.unwrap();
                assert_eq!(
                    job.stream.recv().await.unwrap().unwrap(),
                    StreamToken::FinishReason("stop".into())
                );
                job.completion.await.unwrap();
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn auto_assistant_waits_for_small_window_then_shares_the_raised_context() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chat = provider(&listener);
        let small = r#"{"status":"ok","all_models_loaded":[{"model_name":"model","recipe":"gufo","recipe_options":{"ctx_size":8192},"parallel":{"requests":3,"kv":"per_request","context_tokens":8192}}]}"#;
        let raised = small.replace("8192", "65536");
        let (lease, ()) = tokio::join!(
            chat.runtime.acquire(&chat.profile),
            json(&listener, "/v1/health", small)
        );
        let lease = lease.unwrap();
        let cancellation = CancellationToken::new();
        let assistant = chat.runtime.acquire_assistant(&chat.profile, &cancellation);
        tokio::pin!(assistant);
        assert!(poll!(&mut assistant).is_pending());
        assert_eq!(chat.runtime.connection().serving_admission().owner().pending_count(), 1);
        drop(lease);
        let (lease, ()) = tokio::join!(assistant, async {
            json(&listener, "/v1/health", small).await;
            json(&listener, "/v1/load", r#"{"status":"success","model_name":"model"}"#).await;
            json(&listener, "/v1/health", &raised).await;
        });
        let assistant = lease.unwrap();
        assert!(assistant.reload_performed);
        let (direct, ()) = tokio::join!(
            chat.runtime.acquire(&chat.profile),
            json(&listener, "/v1/health", &raised)
        );
        assert!(!direct.unwrap().reload_performed);
    }).await.unwrap();
}

#[tokio::test]
async fn chat_context_and_post_commit_together_across_stop() {
    use crate::lemonade::{model_fixture, serving_admission::transport::StopAtArm};
    use crate::search::{ChatContext, ChatExcerpt};
    use crate::types::{ChunkId, ObjectId};

    let _serial = SHARED_OWNER_TEST.lock().await;
    for stop in [StopAtArm::Before, StopAtArm::After] {
        timeout(WAIT, async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let connection = provider(&listener).runtime.connection().clone();
            let target = connection.clone();
            let context = ChatContext {
                world: uuid::Uuid::new_v4(),
                coverage: "Words: 1".into(),
                omitted: 1,
                excerpts: vec![ChatExcerpt {
                    id: ObjectId::new_v4(),
                    name: "Grey Gull".into(),
                    object_type: "ship".into(),
                    handle: "ship:grey-gull".into(),
                    chunk: ChunkId::new_v4(),
                    signal: "Words".into(),
                    text: "Her crew refuses to sail until the baron pays their wages.".into(),
                }],
            };
            let fitted = context.clone();
            let mut run = ChatRunContext {
                profile: None,
                cancellation: CancellationToken::new(),
            }
            .start(move |mut sink| async move {
                let mut session =
                    ServiceSession::generation(&target.serving_admission(), &sink.cancellation)
                        .await
                        .unwrap();
                session.stop_at_arm = Some(stop);
                sink.session = Some(session);
                let agent = sink.agent_chat(target, "user.model").await.unwrap();
                let body = serde_json::json!({
                    "model": "user.model", "stream": true,
                    "messages": [{"role": "system", "content": fitted.excerpts[0].text}]
                });
                let stream = agent.stream_fitted(body, 0, Some(fitted));
                tokio::pin!(stream);
                assert!(!matches!(stream.next().await, Some(Ok(_))));
                Ok(None)
            });
            let model = model_fixture::row("model", "gufo", "chat", "weights");
            json(&listener, "/v1/models/user.model", &model.to_string()).await;
            assert!(matches!(
                run.completion.await,
                Err(ChatRunError::Interrupted(InferenceError::Cancelled))
            ));
            // The logical event channel must close even with the POST still draining.
            let retained = run.events.recv().await;
            assert!(run.events.recv().await.is_none());
            if matches!(stop, StopAtArm::After) {
                let (socket, _) = listener.accept().await.unwrap();
                let (mut socket, body) =
                    model_fixture::read_request(socket, "/v1/chat/completions").await;
                let reply = format!("{DELTA}{FINAL}");
                socket.write_all(format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                ).as_bytes()).await.unwrap();
                assert_eq!(body["messages"][0]["content"], context.excerpts[0].text);
                assert_eq!(retained, Some(ChatEvent::ContextUsed(context)));
            } else {
                assert_eq!(retained, None);
            }
            connection.wait_for_serving_drain().await.unwrap();
            assert!(poll!(Box::pin(listener.accept())).is_pending());
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn parallel_agent_tool_delta_isolation_and_transport_drain() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chat = provider(&listener);
        let health = r#"{"status":"ok","all_models_loaded":[{"model_name":"model","recipe":"gufo","parallel":{"requests":2,"kv":"per_request","context_tokens":8192}}]}"#;
        let start = || {
            let connection = chat.runtime.connection().clone();
            ChatRunContext {
                profile: Some((chat.runtime.clone(), chat.profile.clone())),
                cancellation: CancellationToken::new(),
            }.start(move |mut sink| async move {
                let agent = sink.agent_chat(connection, "model").await.unwrap();
                let body = serde_json::json!({"model":"model","stream":true});
                let stream = agent.stream(body.clone());
                tokio::pin!(stream);
                while let Some(chunk) = stream.next().await {
                    let chunk = chunk.unwrap();
                    if let Some(data) = chunk.strip_prefix(b"data: ")
                        && let Ok(event) = serde_json::from_slice::<serde_json::Value>(data)
                        && let Some(id) = event["choices"][0]["delta"]["tool_calls"][0]["id"].as_str()
                    {
                        sink.send(ChatEvent::TextDelta(id.to_owned())).await?;
                    }
                }
                let continuation = agent.stream(body);
                tokio::pin!(continuation);
                while let Some(chunk) = continuation.next().await {
                    chunk.unwrap();
                }
                Ok(None)
            })
        };
        let tool = |id: &str| {
            let call = serde_json::json!({"index":0,"id":id,"function":{"name":"lookup","arguments":"{}"}});
            let event = serde_json::json!({"choices":[{"delta":{"tool_calls":[call]}}]});
            format!("data: {event}\n\n")
        };
        let end = FINAL.replace("stop", "tool_calls");
        let mut a = start();
        let mut first = stream_on(&listener, health, &tool("bell"), &end).await;
        assert_eq!(a.events.recv().await, Some(ChatEvent::TextDelta("bell".into())));
        let mut b = start();
        let mut second = stream_on(&listener, health, &tool("mill"), &end).await;
        assert_eq!(b.events.recv().await, Some(ChatEvent::TextDelta("mill".into())));
        a.cancellation.cancel();
        assert!(matches!(a.completion.await, Err(ChatRunError::Interrupted(InferenceError::Cancelled))));
        second.write_all(end.as_bytes()).await.unwrap();
        let _reply = stream_on(&listener, health, FINAL, "").await;
        b.completion.await.unwrap();
        first.write_all(end.as_bytes()).await.unwrap();
        chat.runtime.connection().wait_for_serving_drain().await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn cancelled_queued_first_token_wait_does_not_release_to_a_new_queue() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let old = queue(&listener);
        let mut job = old.submit_generate_stream(prompt()).unwrap();
        let mut socket = streaming(&listener, "", FINAL).await;
        job.cancel();
        assert!(matches!(
            job.completion.await,
            Err(InferenceError::Cancelled)
        ));
        assert!(job.stream.recv().await.is_none());
        drop(old);

        let new = queue(&listener);
        let mut next = new.submit_generate_stream(prompt()).unwrap();
        let serving = provider(&listener).runtime.connection().serving_admission();
        while serving.owner().pending_count() == 0 {
            tokio::task::yield_now().await;
        }
        assert!(poll!(Box::pin(listener.accept())).is_pending());
        socket.write_all(FINAL.as_bytes()).await.unwrap();
        let _second = streaming(&listener, FINAL, "").await;
        assert_eq!(
            next.stream.recv().await.unwrap().unwrap(),
            StreamToken::FinishReason("stop".into())
        );
        next.completion.await.unwrap();
    })
    .await
    .unwrap();
}

async fn transcription(listener: &TcpListener, recipe: &str) -> BuiltProvider {
    let selected = SelectedModel {
        model_id: recipe.into(),
        recipe: recipe.into(),
        backend: None,
        load_opts: Default::default(),
        quality_tier: QualityTier::NotApplicable,
        checkpoint: String::new(),
        max_context_window: None,
        tool_capable: false,
        reasoning_capable: false,
        diagnostics: Vec::new(),
    };
    ProviderFactory::build_with_connection(
        &selected,
        Capability::Transcription,
        provider(listener).runtime.connection().clone(),
        1,
        &[],
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn raw_stream_interruption_stops_publication_but_waits_for_transport() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    for (first, drop_receiver) in [("", false), (DELTA, false), (DELTA, true)] {
        timeout(WAIT, async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let chat = provider(&listener).provider;
            let token = CancellationToken::new();
            let mut stream = chat.complete_stream_with_cancellation(prompt(), token.clone());
            let mut socket = request(&listener, "/v1/chat/completions").await;
            socket.write_all(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{first}",
                first.len() + FINAL.len()
            ).as_bytes()).await.unwrap();
            if !first.is_empty() {
                assert_eq!(stream.recv().await.unwrap().unwrap(), StreamToken::Content("first".into()));
            }
            if drop_receiver {
                drop(stream);
            } else {
                token.cancel();
                assert!(stream.recv().await.is_none());
            }
            let replacement = chat.complete(prompt());
            tokio::pin!(replacement);
            assert!(poll!(&mut replacement).is_pending());
            assert_eq!(chat.serving.owner().pending_count(), 1);
            assert!(poll!(Box::pin(listener.accept())).is_pending());
            socket.write_all(FINAL.as_bytes()).await.unwrap();
            let (result, ()) = tokio::join!(replacement, json(&listener, "/v1/chat/completions",
                r#"{"id":"done","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"second"}}]}"#));
            assert_eq!(result.unwrap().first_content(), Some("second"));
        }).await.unwrap();
    }
}

#[tokio::test]
async fn queued_stream_holds_through_http_end_then_allows_queued_completion() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let queue = queue(&listener);
        let mut job = queue.submit_generate_stream(prompt()).unwrap();
        let mut socket = streaming(&listener, &format!("{DELTA}{FINAL}"), "\n").await;
        assert_eq!(job.stream.recv().await.unwrap().unwrap(), StreamToken::Content("first".into()));
        assert_eq!(job.stream.recv().await.unwrap().unwrap(), StreamToken::FinishReason("stop".into()));
        assert!(poll!(&mut job.completion).is_pending());
        let whisper = transcription(&listener, "whispercpp").await;
        let ProviderSlot::Transcription(stt) = &whisper.provider else { panic!("expected speech") };
        let error = stt.transcribe(vec![1], "test.wav").await.unwrap_err();
        assert!(matches!(error.downcast_ref::<InferenceError>(), Some(InferenceError::FabricBusy)));
        let speech = InferenceQueueBuilder::new().with_provider(whisper).build();
        assert!(matches!(speech.submit_transcribe(vec![1], "test.wav").await, Err(InferenceError::FabricBusy)));
        let waiting = transcription(&listener, "flm").await;
        let ProviderSlot::Transcription(flm) = waiting.provider else { panic!("expected speech") };
        let transcription = flm.transcribe(vec![1], "test.wav");
        tokio::pin!(transcription);
        assert!(poll!(&mut transcription).is_pending());
        assert!(poll!(Box::pin(listener.accept())).is_pending());
        let next = queue.submit_generate(prompt());
        socket.write_all(b"\n").await.unwrap();
        job.completion.await.unwrap();
        assert!(job.stream.recv().await.is_none());
        let (text, ()) = tokio::join!(transcription, json(&listener, "/v1/audio/transcriptions", r#"{"text":"waiting"}"#));
        assert_eq!(text.unwrap(), "waiting");
        json(&listener, "/v1/health", WARM).await;
        json(&listener, "/v1/chat/completions",
            r#"{"id":"done","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"second"}}]}"#).await;
        assert_eq!(next.await.unwrap().first_content(), Some("second"));
    }).await.unwrap();
}

#[tokio::test]
async fn switching_slots_waits_for_a_peer_stream_before_retiring_the_old_model() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chat = provider(&listener);
        let connection = chat.runtime.connection().clone();
        let (first, ()) = tokio::join!(
            chat.runtime.activate(&chat.profile),
            json(&listener, "/v1/health", WARM)
        );
        assert!(!first.unwrap());

        let mut target = chat.profile.clone();
        target.model_id = "replacement".into();
        let peer = Arc::new(LemonadeRuntime::from_connection(connection.clone()));
        let mut run = LemonadeChatProvider::from_connection(connection.clone(), "replacement")
            .start_run(prompt(), ChatRunContext {
                profile: Some((peer, target.clone())),
                cancellation: CancellationToken::new(),
            });
        let both = r#"{"status":"ok","all_models_loaded":[{"model_name":"model","recipe":"gufo"},{"model_name":"replacement","recipe":"gufo","parallel":{"requests":3,"kv":"per_request","context_tokens":8192}}]}"#;
        let mut open = stream_on(&listener, both, DELTA, FINAL).await;
        assert_eq!(run.events.recv().await, Some(ChatEvent::TextDelta("first".into())));

        let switch = chat.runtime.activate(&target);
        tokio::pin!(switch);
        assert!(poll!(&mut switch).is_pending());
        assert_eq!(connection.serving_admission().owner().pending_count(), 1);
        open.write_all(FINAL.as_bytes()).await.unwrap();
        run.completion.await.unwrap();
        let (reloaded, ()) = tokio::join!(switch, async {
            json(&listener, "/v1/health", both).await;
            json(&listener, "/v1/unload", r#"{"status":"success","model_name":"model"}"#).await;
            json(&listener, "/v1/health", &WARM.replace("\"model\"", "\"replacement\"")).await;
        });
        assert!(!reloaded.unwrap());
    }).await.unwrap();
}

#[tokio::test]
async fn superseded_unload_drains_without_loading_or_unloading_twice() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chat = provider(&listener);
        let (first, ()) = tokio::join!(
            chat.runtime.activate(&chat.profile),
            json(&listener, "/v1/health", WARM)
        );
        assert!(!first.unwrap());
        let mut replacement = chat.profile.clone();
        replacement.model_id = "replacement".into();
        let cancellation = CancellationToken::new();
        let attempt = tokio::spawn({
            let runtime = chat.runtime.clone();
            let cancellation = cancellation.clone();
            let profile = replacement.clone();
            async move { runtime.acquire_with_cancellation(&profile, &cancellation).await }
        });
        json(&listener, "/v1/health", WARM).await;
        let mut unload = request(&listener, "/v1/unload").await;
        cancellation.supersede();
        assert!(matches!(attempt.await.unwrap(), Err(InferenceError::Superseded)));
        let next = chat.runtime.activate(&replacement);
        tokio::pin!(next);
        assert!(poll!(&mut next).is_pending());
        let ack = r#"{"status":"success","model_name":"model"}"#;
        unload.write_all(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ack}",
            ack.len()
        ).as_bytes()).await.unwrap();
        let (loaded, ()) = tokio::join!(next, async {
            json(&listener, "/v1/health", r#"{"all_models_loaded":[]}"#).await;
            json(&listener, "/v1/load", r#"{"status":"success","model_name":"replacement"}"#).await;
            json(&listener, "/v1/health", &WARM.replace("\"model\"", "\"replacement\"")).await;
        });
        assert!(loaded.unwrap());
    }).await.unwrap();
}

#[tokio::test]
async fn stopped_backpressured_direct_stream_discards_until_terminal() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    for superseded in [false, true] {
        interrupt_backpressured_stream(superseded).await;
    }
}

async fn interrupt_backpressured_stream(superseded: bool) {
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chat = provider(&listener);
        let serving = chat.runtime.connection().serving_admission();
        let mut run = chat.provider.start_run(
            prompt(),
            ChatRunContext {
                profile: Some((chat.runtime, chat.profile)),
                cancellation: Default::default(),
            },
        );
        let mut socket = streaming(&listener, &DELTA.repeat(70), FINAL).await;
        while run.events.len() < 64 {
            tokio::task::yield_now().await;
        }
        if superseded {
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
        let token = CancellationToken::new();
        let waiter = serving.owner().admit_exclusive(serving.claim(), &token);
        tokio::pin!(waiter);
        assert!(poll!(&mut waiter).is_pending());
        socket.write_all(FINAL.as_bytes()).await.unwrap();
        drop(waiter.await.unwrap());
        assert_eq!(run.events.len(), 64);
        for _ in 0..64 {
            assert_eq!(
                run.events.recv().await,
                Some(ChatEvent::TextDelta("first".into()))
            );
        }
        assert!(run.events.recv().await.is_none());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn queued_whisper_blocks_generation_and_rejects_other_whisper_until_body_end() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let speech = InferenceQueueBuilder::new()
            .with_provider(transcription(&listener, "whispercpp").await).build();
        let job = speech.submit_transcribe(vec![1], "test.wav");
        let mut socket = request(&listener, "/v1/audio/transcriptions").await;
        let response = r#"{"text":"heard"}"#;
        socket.write_all(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            response.len()
        ).as_bytes()).await.unwrap();
        let ProviderSlot::Transcription(other) = transcription(&listener, "whispercpp").await.provider else { panic!("expected speech") };
        let busy = other.transcribe(vec![2], "test.wav").await.unwrap_err();
        assert!(matches!(busy.downcast_ref::<InferenceError>(), Some(InferenceError::FabricBusy)));
        let generation = queue(&listener);
        let mut next = generation.submit_generate_stream(prompt()).unwrap();
        let serving = provider(&listener).runtime.connection().serving_admission();
        while serving.owner().pending_count() == 0 {
            tokio::task::yield_now().await;
        }
        assert!(poll!(Box::pin(listener.accept())).is_pending());
        socket.write_all(response.as_bytes()).await.unwrap();
        assert_eq!(job.await.unwrap(), "heard");
        let _stream = streaming(&listener, FINAL, "").await;
        assert_eq!(next.stream.recv().await.unwrap().unwrap(), StreamToken::FinishReason("stop".into()));
        next.completion.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn abandoned_whisper_transcription_holds_off_speech_and_generation_until_body_end() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chat = provider(&listener);
        let connection = chat.runtime.connection().clone();
        let ProviderSlot::Transcription(stt) = transcription(&listener, "whispercpp").await.provider else { panic!("expected speech") };
        let job = tokio::spawn(async move { stt.transcribe(vec![1], "test.wav").await });
        let mut socket = request(&listener, "/v1/audio/transcriptions").await;
        job.abort();
        assert!(job.await.unwrap_err().is_cancelled());
        let tts = crate::lemonade::LemonadeTtsProvider::from_connection(connection, "kokoro");
        let speech = tts.synthesize_default("test");
        let activate = chat.runtime.activate(&chat.profile);
        tokio::pin!(speech, activate);
        assert!(poll!(&mut speech).is_pending());
        assert!(poll!(&mut activate).is_pending());
        assert!(poll!(Box::pin(listener.accept())).is_pending());
        let response = r#"{"text":"discard"}"#;
        socket.write_all(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        ).as_bytes()).await.unwrap();
        let (bytes, ()) = tokio::join!(speech, async {
            let mut socket = request(&listener, "/v1/audio/speech").await;
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nContent-Length: 4\r\nConnection: close\r\n\r\nRIFF").await.unwrap();
        });
        assert_eq!(bytes.unwrap(), b"RIFF");
        let (loaded, ()) = tokio::join!(activate, json(&listener, "/v1/health", WARM));
        assert!(!loaded.unwrap());
    }).await.unwrap();
}

#[tokio::test]
async fn ordinary_terminal_accepts_one_split_proxy_duplicate_but_no_late_tool_data() {
    const FIRST: &[u8] = b"data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DO";
    for (tail, valid) in [
        ("NE]\n\ndata: [DONE]\n\n", true),
        ("NE]\n\ndata: [DONE]\n", false),
        ("NE]\n\ndata: [DONE]\r\n\r\n", false),
        ("NE]\n\n: keepalive\n\n", false),
        ("NE]\n\ndata: [DONE]\n\ndata: partial", false),
        ("NE]\n\ndata: [DONE]\n\ndata: [DONE]\n\n", false),
        (
            "NE]\n\ndata: {\"choices\":[{\"delta\":{\"tool_calls\":[]}}]}\n\n",
            false,
        ),
    ] {
        let (provider, server) = super::tests::mock_stream_provider(
            vec![(Duration::ZERO, FIRST), (Duration::ZERO, tail.as_bytes())],
            Default::default(),
        )
        .await;
        let mut stream = provider.complete_stream(prompt());
        assert!(matches!(
            stream.recv().await,
            Some(Ok(StreamToken::FinishReason(_)))
        ));
        match (valid, stream.recv().await) {
            (true, None) | (false, Some(Err(_))) => {}
            (_, other) => panic!("unexpected stream disposition: {other:?}"),
        }
        server.await.unwrap();
    }
}

#[tokio::test]
async fn remote_chat_sse_error_fails_only_the_request_even_on_http_success() {
    use crate::lemonade::{LemonadeServerCatalog, model_fixture};
    use serde_json::json;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let connection = Arc::new(
        LemonadeConnection::external(&format!("http://{}/v1", listener.local_addr().unwrap()))
            .unwrap(),
    );
    let server = async {
        let detail = json!({"id":"relay","cloud_provider":"lab","checkpoint":"fixture","recipe":"cloud","labels":["chat","cloud"],"downloaded":true});
        let mut socket=model_fixture::accept(&listener,|path|Some(match path {
            "/v1/models?show_all=true"=>json!({"data":[detail]}),
            "/v1/models/relay"=>detail.clone(),
            "/v1/system-info"=>json!({"cloud":{"providers":[{"name":"lab","wire_format":"openai","runtime_key_set":true}]}}),
            "/internal/aliases"=>json!({"aliases":[]}),
            "/v1/health"=>json!({"status":"ok"}),
            _=>panic!("unexpected metadata request"),
        })).await;
        let mut bytes = vec![];
        while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
            assert_ne!(socket.read_buf(&mut bytes).await.unwrap(), 0);
        }
        assert!(bytes.starts_with(b"POST /v1/chat/completions "));
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {\"error\":{\"message\":\"denied\"}}\n\n").await.unwrap();
    };
    let client = async {
        let catalog = LemonadeServerCatalog::discover_with_connection(connection.clone())
            .await
            .unwrap();
        let chat = crate::ChatConfig {
            local_models_only: false,
            remote_chat: Some(catalog.remote_chats[0].pin().clone()),
            ..Default::default()
        };
        let mut provider =
            LemonadeChatProvider::remote(connection.clone(), &catalog, &chat).unwrap();
        provider.serving = ServingAdmission::fixture(&connection, Default::default());
        let mut stream = provider.complete_stream(prompt());
        assert!(stream.recv().await.unwrap().is_err());
        let serving = &provider.serving;
        serving
            .owner()
            .admit_generation(serving.claim(), &CancellationToken::new())
            .await
            .unwrap();
    };
    timeout(WAIT, async { tokio::join!(client, server) })
        .await
        .unwrap();
}

#[tokio::test]
async fn truncated_stream_and_busy_response_do_not_block_the_next_send() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chat = provider(&listener).provider;
        let mut stream = chat.complete_stream(prompt());
        let mut socket = request(&listener, "/v1/chat/completions").await;
        socket.write_all(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{DELTA}"
        ).as_bytes()).await.unwrap();
        drop(socket);
        assert!(stream.recv().await.unwrap().is_ok());
        assert!(stream.recv().await.unwrap().is_err());

        let mut next = chat.complete_stream(prompt());
        let mut socket = request(&listener, "/v1/chat/completions").await;
        socket.write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        let error = next.recv().await.unwrap().unwrap_err();
        assert!(format!("{error:#}").contains("429"), "{error:#}");
        let (reply, ()) = tokio::join!(chat.ask("new question"), json(&listener, "/v1/chat/completions",
            r#"{"id":"ok","choices":[{"message":{"role":"assistant","content":"answered"},"finish_reason":"stop"}]}"#));
        assert_eq!(reply.unwrap(), "answered");
    }).await.unwrap();
}
