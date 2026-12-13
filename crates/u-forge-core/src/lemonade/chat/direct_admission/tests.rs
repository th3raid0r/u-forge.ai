use std::{sync::atomic::AtomicBool, time::Duration};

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

#[cfg(target_os = "linux")]
mod awaited;
mod policy;

const DELTA: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
const FINISH: &str = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
const USAGE: &str = "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":2,\"completion_tokens\":1,\"total_tokens\":3}}\n\n";
const DONE: &str = "data: [DONE]\n\n";
const WATCHDOG: Duration = Duration::from_secs(12);

fn fixture_route(
    provider: LemonadeChatProvider,
    runtime: Arc<LemonadeRuntime>,
    profile: &LemonadeRuntimeProfile,
) -> StagedDirectChat {
    StagedDirectChat::with_trust(
        provider,
        runtime,
        DirectProfile::new(profile).unwrap(),
        DirectTrust::Fixture(Arc::new(AtomicBool::new(true))),
    )
    .unwrap()
}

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
        self.route_with_options(
            runtime,
            model,
            ModelLoadOptions {
                ctx_size: Some(4096),
                ..Default::default()
            },
        )
    }

    fn route_with_options(
        &self,
        runtime: Arc<LemonadeRuntime>,
        model: &str,
        options: ModelLoadOptions,
    ) -> StagedDirectChat {
        let provider = LemonadeChatProvider::from_connection(
            runtime.connection().clone(),
            "picker-default",
            None,
        );
        let profile = LemonadeRuntimeProfile::new(model, false, options)
            .with_backend_profile("llamacpp", Some("cpu".into()), Some("cpu".into()))
            .with_checkpoint("fixture/weights.gguf");
        let serving = ServingAdmission::fixture(runtime.connection(), self.owner.clone());
        let mut route = fixture_route(provider, runtime, &profile);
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
        self.json_status("200 OK", body).await;
    }

    async fn json_status(&mut self, status: &str, body: Value) {
        let body = body.to_string();
        self.stream.write_all(format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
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
    let mut route = fixture_route(root.provider, root.runtime, &root.profile);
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
    // The pinned proxy forwards the split upstream callbacks verbatim, misses
    // the marker in both, then writes its own canonical [DONE] before HTTP end.
    stream.chunk("data: [DO").await;
    stream.chunk("NE]\n\n").await;
    stream.chunk(DONE).await;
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
    let route = http.route_with_options(
        runtime,
        "one",
        ModelLoadOptions {
            ctx_size: Some(4096),
            batch_size: Some(512),
            ..Default::default()
        },
    );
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
    assert!(route.runtime.active_profile().is_none());

    // Even though verification was never sent, the completed load still owns
    // the model for a later picker switch on this same runtime.
    switch_from_acknowledged_one(&http, route.runtime.clone()).await;
}

async fn switch_from_acknowledged_one(http: &Http, runtime: Arc<LemonadeRuntime>) {
    let picker = activation(&http.route(runtime, "two"), CancellationToken::new());
    http.health(Some("one")).await;
    let mut unload = http.next("POST /v1/unload HTTP/1.1").await;
    assert_eq!(unload.body, json!({"model_name":"one"}));
    unload
        .json(json!({"status":"success", "model_name":"one"}))
        .await;
    load_and_verify(http, "two").await;
    assert!(picker.await.unwrap().unwrap());
}

async fn load_and_verify(http: &Http, model: &str) {
    let mut load = http.next("POST /v1/load HTTP/1.1").await;
    assert_eq!(load.body["model_name"], model);
    load.json(load_ack(model)).await;
    http.health(Some(model)).await;
}

#[tokio::test]
async fn evicted_previous_profile_is_not_unloaded_on_picker_switch() {
    let http = Http::new().await;
    let runtime = http.runtime();
    let startup = activation(
        &http.route(runtime.clone(), "one"),
        CancellationToken::new(),
    );
    http.health(None).await;
    load_and_verify(&http, "one").await;
    assert!(startup.await.unwrap().unwrap());

    // An independent slot loads at capacity and the router evicts `one`.
    let other = activation(&http.route(http.runtime(), "two"), CancellationToken::new());
    http.health(Some("one")).await;
    load_and_verify(&http, "two").await;
    assert!(other.await.unwrap().unwrap());

    let picker = http.route(runtime.clone(), "three");
    let incomplete = activation(&picker, CancellationToken::new());
    http.next("GET /v1/health HTTP/1.1")
        .await
        .json(json!({"status":"ok", "version":"2026.50.10"}))
        .await;
    assert!(matches!(
        incomplete.await.unwrap(),
        Err(InferenceError::ProviderFailed { .. })
    ));
    assert_eq!(runtime.active_profile().unwrap().model_id, "one");

    let picker = activation(&picker, CancellationToken::new());
    http.health(Some("two")).await;
    load_and_verify(&http, "three").await; // Must not unload `one` or `two`.
    assert!(picker.await.unwrap().unwrap());
    assert_eq!(runtime.active_profile().unwrap().model_id, "three");
}

#[tokio::test]
async fn raced_unload_accepts_only_the_pinned_correlated_not_loaded_response() {
    for (status, body, trusted) in [
        (
            "404 Not Found",
            json!({"error":"Model not loaded: one"}),
            true,
        ),
        (
            "404 Not Found",
            json!({"error":"Model not loaded: other"}),
            false,
        ),
        (
            "404 Not Found",
            json!({"error":"Model not loaded: one", "status":"success"}),
            false,
        ),
        (
            "404 Not Found",
            json!({"message":"Model not loaded: one"}),
            false,
        ),
        (
            "500 Internal Server Error",
            json!({"error":"Model not loaded: one"}),
            false,
        ),
        ("200 OK", json!({"error":"Model not loaded: one"}), false),
    ] {
        let http = Http::new().await;
        let runtime = http.runtime();
        let startup = activation(
            &http.route(runtime.clone(), "one"),
            CancellationToken::new(),
        );
        http.health(Some("one")).await;
        assert!(!startup.await.unwrap().unwrap());

        let picker = activation(&http.route(runtime, "two"), CancellationToken::new());
        http.health(Some("one")).await;
        let mut unload = http.next("POST /v1/unload HTTP/1.1").await;
        assert_eq!(unload.body, json!({"model_name":"one"}));
        let contender = activation(&http.route(http.runtime(), "two"), CancellationToken::new());
        http.contender_waiting().await;
        unload.json_status(status, body).await;
        if trusted {
            load_and_verify(&http, "two").await;
            assert!(picker.await.unwrap().unwrap());
            http.health(Some("two")).await;
            assert!(!contender.await.unwrap().unwrap());
        } else {
            assert!(matches!(
                picker.await.unwrap(),
                Err(InferenceError::ProviderFailed { .. })
            ));
            assert!(matches!(
                contender.await.unwrap(),
                Err(InferenceError::FabricUncertain)
            ));
            assert!(poll!(Box::pin(http.listener.accept())).is_pending());
        }
    }
}

#[tokio::test]
async fn removing_overrides_reconciles_defaults_before_streaming() {
    let http = Http::new().await;
    let runtime = http.runtime();
    let explicit = http.route_with_options(
        runtime.clone(),
        "one",
        ModelLoadOptions {
            ctx_size: Some(4096),
            batch_size: Some(512),
            llamacpp_args: Some("--threads 2".into()),
            ..Default::default()
        },
    );
    let startup = activation(&explicit, CancellationToken::new());
    http.health(None).await;
    let mut load = http.next("POST /v1/load HTTP/1.1").await;
    assert_eq!(
        load.body,
        json!({"model_name":"one", "ctx_size":4096, "llamacpp_backend":"cpu", "llamacpp_args":"--threads 2 --ubatch-size 4096 --batch-size 512"})
    );
    load.json(load_ack("one")).await;
    let mut explicit_health = health(Some("one"));
    explicit_health["all_models_loaded"][0]["recipe_options"]["llamacpp_args"] =
        json!("--threads 2 --ubatch-size 4096 --batch-size 512");
    http.next("GET /v1/health HTTP/1.1")
        .await
        .json(explicit_health.clone())
        .await;
    assert!(startup.await.unwrap().unwrap());

    let defaults = http.route_with_options(runtime.clone(), "one", ModelLoadOptions::default());
    let run = chat(&defaults, None);
    http.next("GET /v1/health HTTP/1.1")
        .await
        .json(explicit_health)
        .await;
    let mut load = http.next("POST /v1/load HTTP/1.1").await;
    assert_eq!(
        load.body,
        json!({"model_name":"one", "llamacpp_backend":"cpu"})
    );
    load.json(load_ack("one")).await;
    let mut verify = http.next("GET /v1/health HTTP/1.1").await;
    assert!(
        runtime.active_profile().is_none(),
        "ack is not profile verification"
    );
    let mut default_health = health(Some("one"));
    default_health["all_models_loaded"][0]["recipe_options"] =
        json!({"ctx_size":2048, "llamacpp_backend":"cpu", "llamacpp_args":"--threads 8"});
    verify.json(default_health).await;
    let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
    assert_eq!(
        runtime.active_profile().unwrap().load_options.ctx_size,
        None
    );
    stream.start_sse().await;
    stream.chunk(FINISH).await;
    stream.chunk(DONE).await;
    stream.end_sse().await;
    assert!(matches!(run.completion.await, Ok(None)));
}

#[tokio::test]
async fn unverified_load_is_not_published_and_still_owns_its_model() {
    for cancel_verify in [false, true] {
        let http = Http::new().await;
        let runtime = http.runtime();
        let route = http.route(runtime.clone(), "one");
        let token = CancellationToken::new();
        let run = activation(&route, token.clone());
        http.health(None).await;
        http.next("POST /v1/load HTTP/1.1")
            .await
            .json(load_ack("one"))
            .await;
        let mut verify = http.next("GET /v1/health HTTP/1.1").await;
        assert!(runtime.active_profile().is_none());
        if cancel_verify {
            token.cancel();
            assert!(matches!(run.await.unwrap(), Err(InferenceError::Cancelled)));
            assert_eq!(
                tokio::time::timeout(WATCHDOG, verify.stream.read(&mut [0]))
                    .await
                    .unwrap()
                    .unwrap(),
                0
            );
        } else {
            let mut mismatched = health(Some("one"));
            mismatched["all_models_loaded"][0]["recipe_options"]["ctx_size"] = json!(2048);
            verify.json(mismatched).await;
            assert!(matches!(
                run.await.unwrap(),
                Err(InferenceError::ProviderFailed { .. })
            ));
        }
        assert!(runtime.active_profile().is_none());
        switch_from_acknowledged_one(&http, runtime.clone()).await;
        assert_eq!(runtime.active_profile().unwrap().model_id, "two");
    }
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
        (format!("{DELTA}{DONE}{DONE}"), true),
        (format!("{FINISH}{DONE}{DONE}"), false),
        (format!("{FINISH}{DONE}{DONE}{DONE}"), true),
        (format!("{FINISH}{DONE}{DELTA}{DONE}"), true),
        (format!("{FINISH}{DONE}: heartbeat\n\n{DONE}"), true),
        (format!("{FINISH}{DONE}data: [DO"), true),
        (format!("{FINISH}{DONE}data: [DONE]\r\n\r\n"), true),
        (format!("{FINISH}data:[DONE]\n\n{DONE}"), true),
        (format!("{FINISH}{DONE}{DONE}{DELTA}"), true),
        (
            format!("{FINISH}data: {{\"error\":\"failed\"}}\n\n{DONE}"),
            true,
        ),
        (
            format!("{FINISH}{DONE}{DONE}event: error\ndata: failed\n\n"),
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
async fn ambiguous_http_response_framing_never_releases_the_claim() {
    let events = format!("{FINISH}{DONE}{DONE}");
    for (other_header, body) in [
        ("Transfer-Encoding: identity".into(), events.clone()),
        (
            format!("Content-Length: {}", events.len()),
            format!("{:x}\r\n{events}\r\n0\r\n\r\n", events.len()),
        ),
    ] {
        let http = Http::new().await;
        let route = http.route(http.runtime(), "one");
        let run = chat(&route, None);
        http.health(Some("one")).await;
        let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
        let replacement = activation(&http.route(http.runtime(), "one"), CancellationToken::new());
        http.contender_waiting().await;
        stream.stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n{other_header}\r\nConnection: close\r\n\r\n{body}").as_bytes()).await.unwrap();
        stream.stream.shutdown().await.unwrap();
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
}

#[tokio::test]
async fn failed_first_output_proof_fences_without_publishing() {
    let http = Http::new().await;
    let runtime = http.runtime();
    let client = LemonadeHttpClient::from_connection(runtime.connection().clone());
    let serving = ServingAdmission::fixture(runtime.connection(), http.owner.clone());
    let cancellation = CancellationToken::new();
    let token = cancellation.clone();
    let mut run = ChatRunContext {
        gpu: None,
        profile: None,
        cancellation,
    }
    .start(move |sink, _| async move {
        serving
            .run_owned_exclusive(&token, move |session| {
                Box::pin(async move {
                    session
                        .exchange(|wire| async move {
                            stream_exchange(
                                &client,
                                json!({}),
                                sink.downgrade(),
                                wire.discard_output,
                                || anyhow::bail!("executing child changed before output"),
                            )
                            .await
                        })
                        .await
                })
            })
            .await
            .map_err(|e| ChatRunError::Provider(e.to_string()))?;
        Ok(None)
    });
    let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
    stream.start_sse().await;
    let events = format!("{DELTA}{FINISH}{DONE}");
    stream
        .stream
        .write_all(format!("{:x}\r\n{events}\r\n0\r\n\r\n", events.len()).as_bytes())
        .await
        .unwrap();
    assert!(
        matches!(run.completion.await, Err(ChatRunError::Provider(message)) if message.contains("executing child changed before output"))
    );
    assert!(run.events.recv().await.is_none());
    assert!(matches!(
        http.route(runtime, "one")
            .activate(&CancellationToken::new())
            .await,
        Err(InferenceError::FabricUncertain)
    ));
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
