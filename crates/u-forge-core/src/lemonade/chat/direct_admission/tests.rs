use std::time::Duration;

use futures::poll;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

use super::*;
use crate::{
    lemonade::{
        ChatEvent, ChatMessage, ChatUsage, GpuWorkload, LemonadeConnection, LemonadeOwnership,
        LemonadeTimeouts, ModelLoadOptions, ProviderFactory, QualityTier, SelectedModel,
    },
    queue::admission::FabricAdmission,
};

const DELTA: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
const FINISH: &str = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
const USAGE: &str = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1,\"total_tokens\":3}}\n\n";
const DONE: &str = "data: [DONE]\n\n";
const WATCHDOG: Duration = Duration::from_secs(12);

struct Http {
    listener: TcpListener,
    owner: FabricAdmission,
}

impl Http {
    async fn new() -> Self {
        Self {
            listener: TcpListener::bind("127.0.0.1:0").await.unwrap(),
            owner: FabricAdmission::default(),
        }
    }

    fn runtime(&self) -> Arc<LemonadeRuntime> {
        let connection = LemonadeConnection::with_credentials(
            &format!("http://{}/v1", self.listener.local_addr().unwrap()),
            LemonadeOwnership::Embedded,
            Some("inference-fixture".into()),
            Some("admin-fixture".into()),
            LemonadeTimeouts::default(),
        )
        .unwrap();
        Arc::new(LemonadeRuntime::from_connection(Arc::new(connection)))
    }

    fn route(&self, runtime: Arc<LemonadeRuntime>, model: &str) -> StagedDirectChat {
        let provider = LemonadeChatProvider::from_connection(
            runtime.connection().clone(),
            "picker-default",
            None,
        );
        let profile = LemonadeRuntimeProfile::new(
            model,
            false,
            ModelLoadOptions {
                ctx_size: Some(4096),
                ..Default::default()
            },
        )
        .with_backend_profile("llamacpp", Some("cpu".into()), Some("cpu".into()))
        .with_checkpoint("fixture/weights.gguf");
        let serving = ServingAdmission::fixture(runtime.connection(), self.owner.clone());
        let mut route = StagedDirectChat::new(provider, runtime, &profile).unwrap();
        route.serving = serving;
        route
    }

    async fn next(&self, request_line: &str) -> Request {
        let (stream, _) = tokio::time::timeout(WATCHDOG, self.listener.accept())
            .await
            .expect("expected HTTP request did not arrive")
            .unwrap();
        let mut b = BufReader::new(stream);
        let mut line = String::new();
        b.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim(), request_line);
        let mut headers = String::new();
        let mut len = 0;
        loop {
            line.clear();
            assert_ne!(b.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line.to_ascii_lowercase());
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                len = n.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; len];
        b.read_exact(&mut body).await.unwrap();
        let body = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        Request {
            stream: b.into_inner(),
            body,
            headers,
        }
    }

    async fn health(&self, model: Option<&str>) {
        let mut request = self.next("GET /v1/health HTTP/1.1").await;
        request.json(health(model)).await;
    }

    async fn contender_waiting(&self) {
        tokio::time::timeout(WATCHDOG, async {
            while self.owner.pending_count() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("new entrant did not reach the shared owner");
        assert!(
            poll!(Box::pin(self.listener.accept())).is_pending(),
            "entrant touched the wire before admission"
        );
    }
}

struct Request {
    stream: TcpStream,
    body: Value,
    headers: String,
}

impl Request {
    async fn json(&mut self, body: Value) {
        let body = body.to_string();
        self.stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        self.stream.shutdown().await.unwrap();
    }

    async fn start_sse(&mut self) {
        self.stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").await.unwrap();
    }

    async fn chunk(&mut self, data: &str) {
        self.stream
            .write_all(format!("{:x}\r\n{data}\r\n", data.len()).as_bytes())
            .await
            .unwrap();
    }

    async fn end_sse(&mut self) {
        self.stream.write_all(b"0\r\n\r\n").await.unwrap();
        self.stream.shutdown().await.unwrap();
    }
}

fn health(model: Option<&str>) -> Value {
    let loaded = model.into_iter().map(|model_name| json!({
        "model_name":model_name, "type":"llm", "recipe":"llamacpp", "device":"cpu",
        "checkpoint":"fixture/weights.gguf", "recipe_options":{"ctx_size":4096, "llamacpp_backend":"cpu", "llamacpp_args":"--ubatch-size 4096"}
    })).collect::<Vec<_>>();
    json!({"status":"ok", "version":"2026.50.10", "all_models_loaded":loaded})
}

fn load_ack(model: &str) -> Value {
    json!({"status":"success", "model_name":model, "recipe":"llamacpp", "checkpoint":"fixture/weights.gguf"})
}

fn activation(
    route: &StagedDirectChat,
    token: CancellationToken,
) -> JoinHandle<InferenceResult<bool>> {
    let route = route.clone();
    tokio::spawn(async move { route.activate(&token).await })
}

fn chat(route: &StagedDirectChat, gpu: Option<Arc<GpuResourceManager>>) -> ChatRunHandle {
    route.start_run(
        ChatRequest::new(vec![ChatMessage::user("fixture")]),
        gpu,
        CancellationToken::new(),
    )
}

#[tokio::test]
async fn startup_activation_warms_once_and_picker_waits_for_framed_terminal() {
    let http = Http::new().await;
    let root = ProviderFactory::prepare_llm(
        http.runtime().connection(),
        &SelectedModel {
            model_id: "one".into(),
            recipe: "llamacpp".into(),
            backend: Some("cpu".into()),
            load_opts: ModelLoadOptions {
                ctx_size: Some(4096),
                ..Default::default()
            },
            quality_tier: QualityTier::NotApplicable,
            checkpoint: "fixture/weights.gguf".into(),
            max_context_window: None,
            tool_capable: false,
            reasoning_capable: false,
            diagnostics: Vec::new(),
        },
        None,
    );
    let runtime = root.runtime.clone();
    let mut route = root.staged_direct().unwrap();
    route.serving = ServingAdmission::fixture(runtime.connection(), http.owner.clone());
    let startup = activation(&route, CancellationToken::new());
    http.health(None).await;
    let mut load = http.next("POST /v1/load HTTP/1.1").await;
    assert_eq!(
        load.body,
        json!({"model_name":"one", "ctx_size":4096, "llamacpp_backend":"cpu", "llamacpp_args":"--ubatch-size 4096"})
    );
    assert!(
        load.headers
            .contains("authorization: bearer admin-fixture\r\n")
    );
    load.json(load_ack("one")).await;
    http.health(Some("one")).await;
    assert!(startup.await.unwrap().unwrap());

    let mut run = chat(&route, None);
    http.health(Some("one")).await;
    let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
    assert_eq!(stream.body["model"], "one");
    assert_eq!(stream.body["stream_options"]["include_usage"], true);
    assert!(
        stream
            .headers
            .contains("authorization: bearer inference-fixture\r\n")
    );
    stream.start_sse().await;
    stream.chunk(DELTA).await;
    stream.chunk(FINISH).await;
    stream.chunk(USAGE).await;
    // Split the sentinel across actual response chunks.
    stream.chunk("data: [DO").await;
    stream.chunk("NE]\n\n").await;
    assert_eq!(
        run.events.recv().await,
        Some(ChatEvent::TextDelta("hi".into()))
    );
    assert_eq!(
        run.events.recv().await,
        Some(ChatEvent::Usage(ChatUsage {
            prompt_tokens: 2,
            completion_tokens: 1,
            total_tokens: 3
        }))
    );
    assert!(poll!(Box::pin(run.completion.clone())).is_pending());

    let picker = activation(&http.route(runtime, "two"), CancellationToken::new());
    // A fresh connection has a different profile gate but the same admission
    // owner. It must also be blocked while the final wire chunk is withheld.
    let replacement = activation(&http.route(http.runtime(), "one"), CancellationToken::new());
    http.contender_waiting().await;
    stream.end_sse().await;
    assert!(matches!(run.completion.await, Ok(None)));
    assert!(run.events.recv().await.is_none());

    // The replacement already queued at admission; the picker only enters
    // after the old profile guard and claim are released.
    http.health(Some("one")).await;
    assert!(!replacement.await.unwrap().unwrap());
    http.health(Some("one")).await;
    let mut unload = http.next("POST /v1/unload HTTP/1.1").await;
    assert_eq!(unload.body["model_name"], "one");
    unload
        .json(json!({"status":"success", "model_name":"one"}))
        .await;
    let mut load = http.next("POST /v1/load HTTP/1.1").await;
    assert_eq!(load.body["model_name"], "two");
    load.json(load_ack("two")).await;
    http.health(Some("two")).await;
    assert!(picker.await.unwrap().unwrap());
}

#[tokio::test]
async fn a_changed_load_profile_and_its_first_stream_share_one_claim() {
    let http = Http::new().await;
    let runtime = http.runtime();
    let legacy = http.route(runtime.clone(), "one");
    let profile = LemonadeRuntimeProfile::new(
        "one",
        false,
        ModelLoadOptions {
            ctx_size: Some(4096),
            batch_size: Some(512),
            ..Default::default()
        },
    )
    .with_backend_profile("llamacpp", Some("cpu".into()), Some("cpu".into()))
    .with_checkpoint("fixture/weights.gguf");
    let mut route = StagedDirectChat::new(legacy.provider, runtime, &profile).unwrap();
    route.serving = legacy.serving;
    let run = chat(&route, None);
    http.health(Some("one")).await; // same model and context, wrong batch size
    let mut load = http.next("POST /v1/load HTTP/1.1").await;
    assert_eq!(
        load.body["llamacpp_args"],
        "--ubatch-size 4096 --batch-size 512"
    );
    let replacement_token = CancellationToken::new();
    let replacement = activation(
        &http.route(http.runtime(), "one"),
        replacement_token.clone(),
    );
    http.contender_waiting().await;
    load.json(load_ack("one")).await;
    let mut verify = http.next("GET /v1/health HTTP/1.1").await;
    assert_eq!(http.owner.pending_count(), 1);
    let mut loaded = health(Some("one"));
    loaded["all_models_loaded"][0]["recipe_options"]["llamacpp_args"] =
        json!("--ubatch-size 4096 --batch-size 512");
    verify.json(loaded).await;
    let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
    assert_eq!(http.owner.pending_count(), 1);
    replacement_token.cancel();
    assert!(matches!(
        replacement.await.unwrap(),
        Err(InferenceError::Cancelled)
    ));
    stream.start_sse().await;
    stream.chunk(FINISH).await;
    stream.chunk(DONE).await;
    stream.end_sse().await;
    assert!(matches!(run.completion.await, Ok(None)));
    assert!(poll!(Box::pin(http.listener.accept())).is_pending());
}

#[tokio::test]
async fn cancelling_read_only_preparation_never_dispatches_load_or_chat() {
    let http = Http::new().await;
    let route = http.route(http.runtime(), "one");
    let mut run = chat(&route, None);
    let waiting_health = http.next("GET /v1/health HTTP/1.1").await;
    run.cancellation.cancel();
    assert!(matches!(
        run.completion.await,
        Err(ChatRunError::Interrupted(InferenceError::Cancelled))
    ));
    assert!(run.events.recv().await.is_none());
    let mut waiting_health = waiting_health.stream;
    let mut byte = [0];
    assert_eq!(
        tokio::time::timeout(WATCHDOG, waiting_health.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    let next = activation(&route, CancellationToken::new());
    http.health(Some("one")).await;
    assert!(!next.await.unwrap().unwrap());
}

#[tokio::test]
async fn cancelled_load_drains_without_sending_chat_or_loading_twice() {
    let http = Http::new().await;
    let route = http.route(http.runtime(), "one");
    let mut run = chat(&route, None);
    http.health(None).await;
    let mut load = http.next("POST /v1/load HTTP/1.1").await;
    run.cancellation.cancel();
    assert!(matches!(
        run.completion.await,
        Err(ChatRunError::Interrupted(InferenceError::Cancelled))
    ));
    let waiter = activation(&http.route(http.runtime(), "one"), CancellationToken::new());
    http.contender_waiting().await;
    assert!(run.events.recv().await.is_none());
    load.json(load_ack("one")).await;
    http.health(Some("one")).await;
    assert!(!waiter.await.unwrap().unwrap());
    assert_eq!(route.runtime.active_profile().unwrap().model_id, "one");
}

#[tokio::test]
async fn cancel_under_stream_backpressure_drains_without_publishing_late_output() {
    let http = Http::new().await;
    let route = http.route(http.runtime(), "one");
    let gpu = GpuResourceManager::new();
    let mut run = chat(&route, Some(gpu.clone()));
    http.health(Some("one")).await;
    let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
    stream.start_sse().await;
    stream.chunk(&DELTA.repeat(66)).await;
    tokio::time::timeout(WATCHDOG, async {
        while run.events.len() != run.events.max_capacity() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("fixture did not backpressure the producer");
    run.cancellation.cancel();
    assert!(matches!(
        run.completion.await,
        Err(ChatRunError::Interrupted(InferenceError::Cancelled))
    ));
    assert!(
        gpu.begin_stt().is_err(),
        "GPU released on logical cancellation"
    );
    let probe_token = CancellationToken::new();
    let profile = route.runtime.lock_direct_profile(&probe_token);
    assert!(
        poll!(Box::pin(profile)).is_pending(),
        "profile released on logical cancellation"
    );
    let replacement = activation(&http.route(http.runtime(), "one"), CancellationToken::new());
    http.contender_waiting().await;
    for _ in 0..run.events.max_capacity() {
        assert_eq!(
            run.events.recv().await,
            Some(ChatEvent::TextDelta("hi".into()))
        );
    }
    assert!(
        tokio::time::timeout(Duration::from_secs(1), run.events.recv())
            .await
            .unwrap()
            .is_none(),
        "logical event channel must close while the socket is still held"
    );
    stream.chunk(FINISH).await;
    stream.chunk(USAGE).await;
    stream.chunk(DONE).await;
    stream.end_sse().await;
    http.health(Some("one")).await;
    assert!(!replacement.await.unwrap().unwrap());
    assert_eq!(gpu.current_workload(), GpuWorkload::Idle);
}

#[tokio::test]
async fn incomplete_response_fences_replacement_even_with_finish_reason_or_done() {
    for (events, close_cleanly) in [
        (FINISH.to_owned(), true),
        (format!("{DELTA}{DONE}"), true), // proxy may synthesize [DONE]
        (format!("{FINISH}{DONE}"), false), // HTTP termination itself was truncated
        (
            format!("{FINISH}data: {{\"error\":\"failed\"}}\n\n{DONE}"),
            true,
        ),
    ] {
        let http = Http::new().await;
        let route = http.route(http.runtime(), "one");
        let run = chat(&route, None);
        http.health(Some("one")).await;
        let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
        stream.start_sse().await;
        let replacement = activation(&http.route(http.runtime(), "one"), CancellationToken::new());
        http.contender_waiting().await;
        stream.chunk(&events).await;
        if close_cleanly {
            stream.end_sse().await;
        }
        drop(stream);
        assert!(matches!(
            run.completion.await,
            Err(ChatRunError::Provider(_))
        ));
        assert!(matches!(
            replacement.await.unwrap(),
            Err(InferenceError::FabricUncertain)
        ));
        drop(route);
        let fresh = http.route(http.runtime(), "one");
        assert!(matches!(
            fresh.activate(&CancellationToken::new()).await,
            Err(InferenceError::FabricUncertain)
        ));
        assert!(poll!(Box::pin(http.listener.accept())).is_pending());
    }
}

#[tokio::test]
async fn incorrect_load_ack_fences_before_a_health_recheck_or_chat_send() {
    let http = Http::new().await;
    let route = http.route(http.runtime(), "one");
    let run = chat(&route, None);
    http.health(None).await;
    let mut load = http.next("POST /v1/load HTTP/1.1").await;
    let replacement = activation(&http.route(http.runtime(), "one"), CancellationToken::new());
    http.contender_waiting().await;
    load.json(load_ack("unrelated")).await;
    assert!(matches!(
        run.completion.await,
        Err(ChatRunError::Provider(_))
    ));
    assert!(matches!(
        replacement.await.unwrap(),
        Err(InferenceError::FabricUncertain)
    ));
    assert!(poll!(Box::pin(http.listener.accept())).is_pending());
}

#[tokio::test]
async fn dropped_sink_and_stalled_wire_fence_on_cleanup_expiry() {
    let http = Http::new().await;
    let route = http.route(http.runtime(), "one");
    let mut run = chat(&route, None);
    http.health(Some("one")).await;
    let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
    stream.start_sse().await;
    stream.chunk(DELTA).await;
    assert_eq!(
        run.events.recv().await,
        Some(ChatEvent::TextDelta("hi".into()))
    );
    drop(run.events);
    assert!(matches!(
        run.completion.await,
        Err(ChatRunError::ReceiverClosed)
    ));
    let waiter = activation(&http.route(http.runtime(), "one"), CancellationToken::new());
    http.contender_waiting().await;
    // Keep the actual socket open and silent. The bounded cleanup is the
    // only deadline that can expire, and it must fence rather than release.
    assert!(matches!(
        tokio::time::timeout(WATCHDOG, waiter)
            .await
            .unwrap()
            .unwrap(),
        Err(InferenceError::FabricUncertain)
    ));
    drop(stream);
    assert!(poll!(Box::pin(http.listener.accept())).is_pending());
}
