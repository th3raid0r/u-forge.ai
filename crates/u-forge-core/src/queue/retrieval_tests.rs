//! Exercise the ordinary factory and queue through actual loopback HTTP. No
//! embedded runtime, credentials, user settings or model cache required.

use std::{sync::Arc, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

use super::*;
use crate::lemonade::{
    Capability, LemonadeConnection, LemonadeOwnership, LemonadeTimeouts, ModelLoadOptions,
    ProviderFactory, QualityTier, SelectedModel, serving_admission::SHARED_OWNER_TEST,
};

struct Service(TcpListener);

impl Service {
    async fn new() -> Self {
        Self(TcpListener::bind("127.0.0.1:0").await.unwrap())
    }

    fn connection(&self) -> Arc<LemonadeConnection> {
        Arc::new(
            LemonadeConnection::with_credentials(
                &format!("http://{}/v1", self.0.local_addr().unwrap()),
                LemonadeOwnership::External,
                None,
                None,
                LemonadeTimeouts::default(),
            )
            .unwrap(),
        )
    }

    async fn queue(&self, capability: Capability, model: &str, recipe: &str) -> InferenceQueue {
        let selected = SelectedModel {
            model_id: model.into(),
            recipe: recipe.into(),
            backend: (recipe == "llamacpp").then(|| "vulkan".into()),
            checkpoint: "weights".into(),
            quality_tier: QualityTier::Standard,
            load_opts: ModelLoadOptions {
                ctx_size: Some(2048),
                batch_size: Some(128),
                ubatch_size: Some(16),
                llamacpp_args: Some("--threads 6 --ubatch-size 8".into()),
                ..Default::default()
            },
            tool_capable: false,
            reasoning_capable: false,
            max_context_window: None,
            diagnostics: Vec::new(),
        };
        let provider = ProviderFactory::build_with_connection(
            &selected,
            capability,
            self.connection(),
            1,
            None,
            &[model.into()],
        )
        .await
        .unwrap();
        InferenceQueueBuilder::new().with_provider(provider).build()
    }

    async fn waiting(&self) {
        let serving = self.connection().serving_admission();
        tokio::time::timeout(Duration::from_secs(5), async {
            while serving.owner().pending_count() == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("no contender reached the serving owner");
        assert!(futures::poll!(Box::pin(self.0.accept())).is_pending());
    }

    async fn next(&self, method_path: &str) -> Request {
        let (socket, _) = tokio::time::timeout(Duration::from_secs(5), self.0.accept())
            .await
            .expect("missing service request")
            .unwrap();
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim(), format!("{method_path} HTTP/1.1"));
        let mut length = 0;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = n.trim().parse().unwrap();
            }
        }
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).await.unwrap();
        let body = if length == 0 {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        Request {
            socket: reader.into_inner(),
            body,
        }
    }
}

struct Request {
    socket: TcpStream,
    body: Value,
}

impl Request {
    async fn reply(mut self, body: Value) {
        let body = body.to_string();
        self.socket.write_all(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()
        ).as_bytes()).await.unwrap();
    }

    async fn vector(self, model: &str, value: f32) {
        self.reply(json!({"model": model, "object": "list",
            "data":[{"index":0, "object":"embedding", "embedding":[value]}],
            "usage":{"prompt_tokens":1, "total_tokens":1}}))
            .await;
    }

    async fn loaded(self, model: &str, recipe: &str) {
        self.reply(json!({"status":"success", "model_name":model, "recipe":recipe, "checkpoint":"weights"})).await;
    }
}

#[tokio::test]
async fn hq_probe_needs_an_additional_residency_slot_and_waits_for_standard() {
    use crate::{
        config::AppConfig,
        lemonade::catalog::{CatalogModel, LemonadeServerCatalog},
    };
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let mut config = AppConfig::default();
    config.embedding.high_quality_embedding = true;
    config.embedding.high_quality.npu_enabled = true;
    config.models.high_quality_embedding_models = vec!["hq".into()];
    let mut catalog = LemonadeServerCatalog {
        models: vec![CatalogModel {
            id: "hq".into(),
            recipe: "flm".into(),
            downloaded: true,
            labels: ["embeddings".to_owned()].into_iter().collect(),
            ..Default::default()
        }],
        ..Default::default()
    };
    catalog.max_models.insert("embedding".into(), 1);
    let build = |catalog: &LemonadeServerCatalog| {
        let config = config.clone();
        let connection = service.connection();
        let catalog = catalog.clone();
        async move { crate::build_hq_embed_queue_with_connection(&catalog, &config, connection).await }
    };
    assert!(matches!(
        futures::poll!(Box::pin(build(&catalog))),
        std::task::Poll::Ready(None)
    ));

    catalog.max_models.insert("embedding".into(), 2);
    let mut standard = Box::pin(crate::LemonadeProvider::from_connection(
        service.connection(),
        "standard",
    ));
    assert!(futures::poll!(&mut standard).is_pending());
    let probe = service.next("POST /v1/embeddings").await;
    let mut hq = Box::pin(build(&catalog));
    assert!(futures::poll!(&mut hq).is_pending());
    service.waiting().await;
    probe.vector("standard", 1.0).await;
    standard.await.unwrap();
    service
        .next("POST /v1/load")
        .await
        .loaded("hq", "flm")
        .await;
    let probe = service.next("POST /v1/embeddings").await;
    assert_eq!(probe.body["model"], "hq");
    probe.reply(json!({"model":"hq", "object":"list",
        "data":[{"index":0, "object":"embedding", "embedding":vec![1.0;crate::HIGH_QUALITY_EMBEDDING_DIMENSIONS]}],
        "usage":{"prompt_tokens":1,"total_tokens":1}})).await;
    assert!(hq.await.unwrap().has_embedding());
}

#[tokio::test]
async fn factory_load_and_probe_keep_one_grant_across_connections() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let mut build = Box::pin(service.queue(Capability::Embedding, "embed", "flm"));
    assert!(futures::poll!(&mut build).is_pending());
    let load = service.next("POST /v1/load").await;
    assert_eq!(load.body, json!({"model_name":"embed", "ctx_size":2048}));
    let mut other = Box::pin(crate::LemonadeProvider::from_connection(
        service.connection(),
        "other",
    ));
    assert!(futures::poll!(&mut other).is_pending());
    service.waiting().await;
    load.loaded("embed", "flm").await;
    let probe = service.next("POST /v1/embeddings").await;
    assert_eq!(
        probe.body,
        json!({"model":"embed","input":["dimension probe"]})
    );
    service.waiting().await;
    probe.vector("embed", 1.0).await;
    let queue = build.await;
    assert!(queue.has_embedding());
    assert!(
        queue.embedding_space().is_none(),
        "HTTP alone cannot attest a space"
    );
    let next = service.next("POST /v1/embeddings").await;
    assert_eq!(next.body["model"], "other");
    next.vector("other", 2.0).await;
    other.await.unwrap();
}

#[tokio::test]
async fn abandoned_load_drains_without_issuing_a_probe() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let mut build = Box::pin(service.queue(Capability::Embedding, "old", "flm"));
    assert!(futures::poll!(&mut build).is_pending());
    let load = service.next("POST /v1/load").await;
    drop(build);
    let mut replacement = Box::pin(crate::LemonadeProvider::from_connection(
        service.connection(),
        "new",
    ));
    assert!(futures::poll!(&mut replacement).is_pending());
    service.waiting().await;
    load.loaded("old", "flm").await;
    let probe = service.next("POST /v1/embeddings").await;
    assert_eq!(probe.body["model"], "new");
    probe.vector("new", 2.0).await;
    replacement.await.unwrap();
}

#[tokio::test]
async fn reranking_defers_load_and_checks_effective_profile_before_reuse() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let queue = service
        .queue(Capability::Reranking, "rank", "llamacpp")
        .await;
    for backend in ["rocm", "vulkan"] {
        let job = queue.submit_rerank("term", vec!["doc".into()], Some(1));
        let args = "--threads 6 --ubatch-size 8 --batch-size 128";
        service
            .next("GET /v1/health")
            .await
            .reply(json!({"all_models_loaded":[{
                "model_name":"rank", "checkpoint":"weights", "recipe":"llamacpp", "device":"gpu",
                "recipe_options":{"ctx_size":2048, "llamacpp_backend":backend, "llamacpp_args":args}
            }]}))
            .await;
        if backend != "vulkan" {
            let load = service.next("POST /v1/load").await;
            assert_eq!(
                load.body,
                json!({"model_name":"rank", "ctx_size":2048,
                "llamacpp_backend":"vulkan", "llamacpp_args":args})
            );
            load.loaded("rank", "llamacpp").await;
        }
        let request = service.next("POST /v1/rerank").await;
        assert_eq!(request.body["documents"], json!(["doc"]));
        request
            .reply(json!({"results":[{"index":0, "relevance_score":0.75}]}))
            .await;
        assert_eq!(job.await.unwrap()[0].score, 0.75);
    }
    assert_eq!(queue.stats().counters.succeeded, 2);
}
