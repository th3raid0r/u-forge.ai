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

    async fn loaded(self, model: &str, recipe: &str) {
        self.reply(json!({"status":"success", "model_name":model, "recipe":recipe, "checkpoint":"weights"})).await;
    }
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
