use std::time::Duration;

use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};

use super::*;
use crate::{
    lemonade::{LemonadeTimeouts, serving_admission::SHARED_OWNER_TEST},
    queue::{InferenceQueue, InferenceQueueBuilder},
    search::SearchCaller,
};

const DEADLINE: Duration = Duration::from_secs(4);

struct Fixture {
    listener: TcpListener,
    connection: Arc<LemonadeConnection>,
}

impl Fixture {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let connection = Arc::new(
            LemonadeConnection::with_credentials(
                &format!("http://{addr}/v1"),
                LemonadeOwnership::External,
                Some("fixture-api".into()),
                Some("fixture-admin".into()),
                LemonadeTimeouts::default(),
            )
            .unwrap(),
        );
        Self {
            listener,
            connection,
        }
    }

    fn target(&self, model: &str) -> Target {
        Target {
            connection: self.connection.clone(),
            serving: self.connection.serving_admission(),
            client: dedicated_client(&self.connection).unwrap(),
            model: model.to_owned(),
            checkpoint: "private/fixture".into(),
            options: ModelLoadOptions::default(),
            router: None,
        }
    }

    fn queue(&self, name: &str) -> InferenceQueue {
        InferenceQueueBuilder::admitted_embedding_lane(
            name.into(),
            100,
            AdmittedEmbedding {
                target: Arc::new(self.target(name)),
                dimensions: 1,
                identity: None,
            },
        )
    }

    async fn request(&self, path: &str, auth: &str) -> (TcpStream, Value) {
        let (stream, _) = timeout(DEADLINE, self.listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut stream = BufReader::new(stream);
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        assert_eq!(line, format!("POST /v1/{path} HTTP/1.1\r\n"));
        let mut content_length = None;
        let mut authorization = None;
        loop {
            line.clear();
            assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (key, value) = line.split_once(':').unwrap();
            match key.to_ascii_lowercase().as_str() {
                "content-length" => content_length = Some(value.trim().parse().unwrap()),
                "authorization" => authorization = Some(value.trim().to_string()),
                _ => {}
            }
        }
        assert_eq!(authorization.as_deref(), Some(auth));
        let mut body = vec![0; content_length.unwrap()];
        stream.read_exact(&mut body).await.unwrap();
        (stream.into_inner(), serde_json::from_slice(&body).unwrap())
    }

    async fn embedding(&self, model: &str, input: &[String]) -> TcpStream {
        let (socket, body) = self.request("embeddings", "Bearer fixture-api").await;
        assert_eq!(body["model"], model);
        assert_eq!(body["input"], json!(input));
        socket
    }

    async fn no_dispatch(&self) {
        assert!(
            timeout(Duration::from_millis(30), self.listener.accept())
                .await
                .is_err(),
            "conflicting, cancelled, or unadmitted work reached the socket"
        );
    }
}

fn vectors(model: &str, data: &[(usize, f32)]) -> String {
    let data: Vec<_> = data
        .iter()
        .map(|(index, value)| json!({"index": index, "object": "embedding", "embedding": [value]}))
        .collect();
    json!({"model": model, "object": "list", "data": data, "usage": {"total_tokens": 0, "prompt_tokens": 0}}).to_string()
}

async fn headers(stream: &mut TcpStream, length: usize) {
    stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
}

async fn respond(mut stream: TcpStream, body: String) {
    headers(&mut stream, body.len()).await;
    stream.write_all(body.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
}

#[tokio::test]
async fn owned_http_batch_is_ordered_and_fallback_is_one_bulk_attempt() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let fixture = Fixture::new().await;
    let queue = fixture.queue("standard");
    let texts = (0..34).map(|i| i.to_string()).collect::<Vec<_>>();
    let server = async {
        let batch = fixture.embedding("standard", &texts[..32]).await;
        let data = (0..32).rev().map(|i| (i, i as f32)).collect::<Vec<_>>();
        respond(batch, vectors("standard", &data)).await;
        let tail = fixture.embedding("standard", &texts[32..]).await;
        respond(tail, vectors("standard", &[(0, 32.0), (0, 33.0)])).await;
        for i in 32..34 {
            let single = fixture.embedding("standard", &texts[i..=i]).await;
            respond(single, vectors("standard", &[(0, i as f32)])).await;
        }
        let bad = fixture
            .embedding("standard", &["bad singleton".into()])
            .await;
        respond(bad, vectors("standard", &[(1, 0.0)])).await;
        fixture.no_dispatch().await; // not retried by the legacy worker loop
    };
    let client = async {
        let result = queue
            .embed_bulk_with_cancellation(texts.iter().cloned(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(result, (0..34).map(|i| vec![i as f32]).collect::<Vec<_>>());
        assert!(matches!(
            queue.embed("bad singleton").await,
            Err(InferenceError::ProviderFailed { .. })
        ));
        assert_eq!(queue.stats().counters.succeeded, 2);
        assert_eq!(queue.stats().counters.provider_failed, 1);
        assert_eq!(queue.stats().counters.retries, 0);
    };
    timeout(DEADLINE, async {
        tokio::join!(server, client);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn http_body_drains_across_standard_hq_and_replacement_queue() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let standard = Fixture::new().await;
    let hq = Fixture::new().await;
    let old = standard.queue("standard");
    let hq_queue = hq.queue("hq");
    let rebuilt = hq.queue("rebuilt");
    let token = CancellationToken::new();
    let bulk = tokio::spawn({
        let old = old.clone();
        let token = token.clone();
        async move {
            old.embed_bulk_with_cancellation(["a".into(), "b".into()].into_iter(), token)
                .await
        }
    });
    let mut upstream = standard
        .embedding("standard", &["a".into(), "b".into()])
        .await;
    // Valid framing, malformed indexes; it must not start the singleton
    // fallback while draining a cancelled job.
    let body = vectors("standard", &[(0, 2.0), (0, 2.0)]);
    headers(&mut upstream, body.len()).await;
    token.supersede();
    assert!(matches!(
        timeout(DEADLINE, bulk).await.unwrap().unwrap(),
        Err(InferenceError::Superseded)
    ));
    let pending_hq = hq_queue.submit_search_embedding(
        "bounded HQ search",
        CancellationToken::new(),
        SearchCaller::User,
    );
    assert!(matches!(
        timeout(DEADLINE, pending_hq).await.unwrap(),
        Err(InferenceError::TimedOut {
            class: TimeoutClass::QueueWait
        })
    ));
    let pending_cancel = hq_queue.submit_embed("must never send");
    pending_cancel.cancel();
    assert!(matches!(
        pending_cancel.await,
        Err(InferenceError::Cancelled)
    ));
    let next = rebuilt.submit_embed("new generation");
    drop(old);
    hq.no_dispatch().await;
    upstream.write_all(body.as_bytes()).await.unwrap();
    upstream.shutdown().await.unwrap();
    let after = hq.embedding("rebuilt", &["new generation".into()]).await;
    respond(after, vectors("rebuilt", &[(0, 42.0)])).await;
    assert_eq!(timeout(DEADLINE, next).await.unwrap().unwrap(), vec![42.0]);
    standard.no_dispatch().await;
}

#[tokio::test]
async fn truncated_http_success_installs_exact_fence_for_fresh_connections() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let old = Fixture::new().await;
    let queue = old.queue("old");
    let request = queue.submit_embed("truncated");
    let mut socket = old.embedding("old", &["truncated".into()]).await;
    let body = vectors("old", &[(0, 42.0)]);
    headers(&mut socket, body.len() + 1).await;
    // Even complete-looking JSON must not discharge an incomplete HTTP body.
    socket.write_all(body.as_bytes()).await.unwrap();
    socket.shutdown().await.unwrap();
    assert!(matches!(
        timeout(DEADLINE, request).await.unwrap(),
        Err(InferenceError::ProviderFailed { .. })
    ));
    assert_eq!(queue.stats().counters.provider_failed, 1);
    drop(queue);
    let replacement = Fixture::new().await;
    let queue = replacement.queue("hq");
    assert!(matches!(
        timeout(DEADLINE, queue.embed("fenced")).await.unwrap(),
        Err(InferenceError::FabricUncertain)
    ));
    replacement.no_dispatch().await;
    let record = RECOVERY.lock().take().unwrap();
    assert_eq!(record.api_base, old.connection.api_base());
    assert!(matches!(record.route, ExchangeRoute::Embeddings));
    assert!(record.router.is_none());
    // Test authority: this exact synthetic exchange stopped and has no real
    // backend. There is intentionally no production HTTP recovery fallback.
    assert!(record.attempt.confirm_quiescent());
    assert!(!record.attempt.confirm_quiescent());
    let next = queue.submit_embed("safe after correlated proof");
    respond(
        replacement
            .embedding("hq", &["safe after correlated proof".into()])
            .await,
        vectors("hq", &[(0, 1.0)]),
    )
    .await;
    assert_eq!(next.await.unwrap(), vec![1.0]);
}

#[tokio::test]
async fn embedding_load_uses_admin_and_drains_without_starting_probe() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let fixture = Fixture::new().await;
    let mut target = fixture.target("standard");
    target.options = ModelLoadOptions {
        ctx_size: Some(4096),
        batch_size: Some(64),
        ubatch_size: Some(32),
        llamacpp_backend: Some("cpu".into()),
        llamacpp_args: Some("--threads 4 --ubatch-size 16".into()),
    };
    let token = CancellationToken::new();
    let load = tokio::spawn({
        let token = token.clone();
        async move {
            target
                .serving
                .clone()
                .run_embedding_sequence(
                    EmbeddingOrigin::AdHoc,
                    &token,
                    move |mut sequence| async move {
                        target.load(&mut sequence).await?;
                        target
                            .vectors(
                                &mut sequence,
                                ExchangeRoute::Probe,
                                vec!["dimension probe".into()],
                                None,
                            )
                            .await
                    },
                )
                .await
        }
    });
    let (mut socket, body) = fixture.request("load", "Bearer fixture-admin").await;
    assert_eq!(
        body,
        json!({"model_name": "standard", "ctx_size": 4096, "llamacpp_backend": "cpu",
        "llamacpp_args": "--threads 4 --ubatch-size 16 --batch-size 64"})
    );
    let ack = json!({"status": "success", "model_name": "standard", "recipe": "llamacpp", "checkpoint": "private/fixture"}).to_string();
    headers(&mut socket, ack.len()).await;
    token.cancel();
    assert!(matches!(
        timeout(DEADLINE, load).await.unwrap().unwrap(),
        Err(InferenceError::Cancelled)
    ));
    let queue = fixture.queue("hq");
    let next = queue.submit_embed("after activation drain");
    fixture.no_dispatch().await;
    socket.write_all(ack.as_bytes()).await.unwrap();
    socket.shutdown().await.unwrap();
    respond(
        fixture
            .embedding("hq", &["after activation drain".into()])
            .await,
        vectors("hq", &[(0, 9.0)]),
    )
    .await;
    assert_eq!(next.await.unwrap(), vec![9.0]);
    fixture.no_dispatch().await;
}
