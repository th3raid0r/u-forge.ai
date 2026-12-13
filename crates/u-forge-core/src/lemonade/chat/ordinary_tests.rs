//! Drive real providers against an ordinary service, not the private CPU adapter.
use super::*;
use crate::{
    lemonade::{
        BuiltProvider, Capability, CoordinatedChatProvider, LemonadeRuntime,
        LemonadeRuntimeProfile, LemonadeSttProvider, ProviderSlot,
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
        provider: LemonadeChatProvider::from_connection(connection.clone(), "model", None),
        runtime: Arc::new(LemonadeRuntime::from_connection(connection)),
        profile: LemonadeRuntimeProfile::new("model", false, Default::default())
            .with_backend_profile("gufo", None, None),
    }
}

async fn request(listener: &TcpListener, path: &str) -> TcpStream {
    let (mut socket, _) = listener.accept().await.unwrap();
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
    json(listener, "/v1/health", WARM).await;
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
                gpu: None,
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
        });
        assert!(loaded.unwrap());
        drop(bulk.await.unwrap());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn queued_stream_holds_through_http_end_then_allows_queued_completion() {
    let _serial = SHARED_OWNER_TEST.lock().await;
    timeout(WAIT, async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let queue = InferenceQueueBuilder::new().with_provider(BuiltProvider {
            provider: ProviderSlot::Chat(Box::new(provider(&listener))),
            name: "chat".into(),
            capability: Capability::TextGeneration,
            weight: 1,
        }).build();
        let mut job = queue.submit_generate_stream(prompt()).unwrap();
        let mut socket = streaming(&listener, &format!("{DELTA}{FINAL}"), "\n").await;
        assert_eq!(job.stream.recv().await.unwrap().unwrap(), StreamToken::Content("first".into()));
        assert_eq!(job.stream.recv().await.unwrap().unwrap(), StreamToken::FinishReason("stop".into()));
        assert!(poll!(&mut job.completion).is_pending());
        let stt = LemonadeSttProvider::new("http://127.0.0.1:1", "whisper", GpuResourceManager::new());
        let error = stt.transcribe(vec![1], "test.wav").await.unwrap_err();
        assert!(matches!(error.downcast_ref::<InferenceError>(), Some(InferenceError::FabricBusy)));
        let next = queue.submit_generate(prompt());
        socket.write_all(b"\n").await.unwrap();
        job.completion.await.unwrap();
        assert!(job.stream.recv().await.is_none());
        json(&listener, "/v1/health", WARM).await;
        json(&listener, "/v1/chat/completions",
            r#"{"id":"done","choices":[{"finish_reason":"stop","message":{"role":"assistant","content":"second"}}]}"#).await;
        assert_eq!(next.await.unwrap().first_content(), Some("second"));
    }).await.unwrap();
}

#[tokio::test]
async fn truncated_stream_fences_the_exact_fixture_instead_of_admitting_a_retry() {
    let (provider, server) = super::tests::mock_stream_provider(
        vec![(Duration::ZERO, DELTA.as_bytes())],
        Default::default(),
        None,
    )
    .await;
    let mut stream = provider.complete_stream(prompt());
    assert!(stream.recv().await.unwrap().is_ok());
    assert!(stream.recv().await.unwrap().is_err());
    server.await.unwrap();
    let error = provider.complete(prompt()).await.unwrap_err();
    assert!(matches!(
        error.downcast_ref::<InferenceError>(),
        Some(InferenceError::FabricUncertain)
    ));
}
