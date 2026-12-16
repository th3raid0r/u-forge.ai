//! Exercise the ordinary factory and queue through actual loopback HTTP. No
//! embedded runtime, credentials, user settings or model cache required.

use std::{sync::Arc, time::Duration};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

use super::*;
mod binding;
use crate::lemonade::{
    Capability, LemonadeConnection, LemonadeOwnership, LemonadeTimeouts, ModelLoadOptions,
    ProviderFactory, QualityTier, SelectedModel, serving_admission::SHARED_OWNER_TEST,
};

use crate::lemonade::model_fixture;
struct Service(
    TcpListener,
    parking_lot::Mutex<std::collections::HashMap<String, Value>>,
);

#[tokio::test]
async fn standard_gemma_mixed_device_backfill_and_bidirectional_ann() {
    use crate::{
        ChunkType, EmbeddingTarget, KnowledgeGraph, ObjectBuilder, ingest::embed_all_chunks,
    };
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let node = ObjectBuilder::character("Hardin".into())
        .add_to_graph(&graph)
        .unwrap();
    let standard = EmbeddingTarget::Standard;
    let mut queues = Vec::new();
    for (model, recipe, checkpoint, backend) in [
        ("embed-gemma-300m-FLM", "flm", "embed-gemma:300m", None),
        (
            "ggml-org/embeddinggemma-300M-GGUF",
            "llamacpp",
            "ggml-org/embeddinggemma-300M-GGUF:Q8_0",
            Some("vulkan"),
        ),
        (
            "ggml-org/embeddinggemma-300M-GGUF",
            "llamacpp",
            "ggml-org/embeddinggemma-300M-GGUF:Q8_0",
            Some("cpu"),
        ),
    ] {
        let selected = SelectedModel {
            model_id: model.into(),
            recipe: recipe.into(),
            backend: backend.map(str::to_owned),
            checkpoint: checkpoint.into(),
            quality_tier: QualityTier::Standard,
            load_opts: ModelLoadOptions {
                ctx_size: Some(2048),
                ..Default::default()
            },
            tool_capable: false,
            reasoning_capable: false,
            max_context_window: None,
            diagnostics: Vec::new(),
        };
        let service = &service;
        let respond = async move |axis: usize| {
            service
                .next("GET /v1/health")
                .await
                .reply(json!({"all_models_loaded":[{"model_name":model}]}))
                .await;
            service
                .next("POST /v1/load")
                .await
                .selected_load(service, model, model, recipe, checkpoint)
                .await;
            let mut values = vec![0.; 768];
            values[axis] = 1.;
            service
                .next("POST /v1/embeddings")
                .await
                .vector_values(if recipe == "flm" { checkpoint } else { model }, values)
                .await;
        };
        let (provider, ()) = tokio::join!(
            ProviderFactory::build_with_connection(
                &selected,
                Capability::Embedding,
                service.connection(),
                1,
                &[]
            ),
            respond(0)
        );
        let queue = InferenceQueueBuilder::new()
            .with_provider(provider.unwrap())
            .build();
        let space = queue.embedding_space().unwrap();
        let i = queues.len();
        if i < 2 {
            let chunk = graph
                .add_text_chunk(
                    node,
                    ["Seldon Vault", "Terminus"][i].into(),
                    ChunkType::UserNote,
                )
                .unwrap()[0];
            if i == 0 {
                // Complete before startup: ordinary missing-count logic alone
                // would never schedule the required legacy replacement.
                let old = crate::EmbeddingSpace::old_cpu_fixture();
                graph
                    .upsert_chunk_embedding(&old, chunk, &[0.25; 768])
                    .unwrap();
                assert!(graph.needs_standard_rebuild(space).unwrap());
                assert!(graph.check_embedding_space(standard, space).is_err());
            }
            let (sweep, ()) = tokio::join!(embed_all_chunks(&graph, &queue, standard), respond(i));
            assert_eq!(sweep.unwrap().stored, 1);
        }
        assert_eq!(
            embed_all_chunks(&graph, &queue, standard)
                .await
                .unwrap()
                .total,
            0
        );
        graph.check_embedding_space(standard, space).unwrap();
        queues.push((queue, respond));
    }
    for (i, (queue, respond)) in queues.iter().enumerate() {
        let axis = usize::from(i == 0);
        let (query, ()) = tokio::join!(queue.embed("where?"), respond(axis));
        let hits = graph
            .search_chunks_semantic(queue.embedding_space().unwrap(), &query.unwrap(), 1)
            .unwrap();
        assert_eq!(hits[0].2, ["Seldon Vault", "Terminus"][axis]);
    }
}

// A first poll can stop at process-wide bulk admission, before any job is
// submitted. Keep driving the producer until the fixture sees it.
async fn drive_bulk_until<T>(
    bulk: &mut (impl Future + Unpin),
    fixture: impl Future<Output = T>,
) -> T {
    tokio::select! {
        biased;
        _ = bulk => panic!("bulk completed before reaching the fixture"),
        value = fixture => value,
    }
}

impl Service {
    async fn new() -> Self {
        Self(
            TcpListener::bind("127.0.0.1:0").await.unwrap(),
            Default::default(),
        )
    }

    fn connection(&self) -> Arc<LemonadeConnection> {
        Arc::new(
            LemonadeConnection::with_credentials(
                &format!("http://{}/v1", self.0.local_addr().unwrap()),
                LemonadeOwnership::External,
                Some("inference-only".into()),
                None,
                LemonadeTimeouts::default(),
            )
            .unwrap(),
        )
    }

    async fn queue(&self, capability: Capability, model: &str, recipe: &str) -> InferenceQueue {
        self.queue_with_options(
            capability,
            model,
            recipe,
            ModelLoadOptions {
                ctx_size: Some(2048),
                batch_size: Some(128),
                ubatch_size: Some(16),
                llamacpp_args: Some("--threads 6 --ubatch-size 8".into()),
                ..Default::default()
            },
        )
        .await
    }

    async fn queue_with_options(
        &self,
        capability: Capability,
        model: &str,
        recipe: &str,
        load_opts: ModelLoadOptions,
    ) -> InferenceQueue {
        let selected = SelectedModel {
            model_id: model.into(),
            recipe: recipe.into(),
            backend: (recipe == "llamacpp").then(|| "vulkan".into()),
            checkpoint: "weights".into(),
            quality_tier: QualityTier::Standard,
            load_opts,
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
            &[model.into()],
        )
        .await
        .unwrap();
        InferenceQueueBuilder::new().with_provider(provider).build()
    }

    async fn embedding(&self, model: &str) -> crate::lemonade::BuiltProvider {
        self.embedding_with_trace(model, None).await
    }

    async fn embedding_with_trace(
        &self,
        model: &str,
        trace: Option<crate::lemonade::embedding::EmbeddingTrace>,
    ) -> crate::lemonade::BuiltProvider {
        let mut build = Box::pin(crate::LemonadeProvider::from_connection(
            self.connection(),
            model,
        ));
        assert!(futures::poll!(&mut build).is_pending());
        self.next("POST /v1/embeddings")
            .await
            .vector(model, 1.0)
            .await;
        let mut provider = build.await.unwrap();
        if let Some(trace) = trace {
            provider = provider.with_trace(trace);
        }
        crate::lemonade::BuiltProvider {
            name: model.into(),
            capability: Capability::Embedding,
            provider: crate::lemonade::ProviderSlot::Embedding(Arc::new(provider)),
            weight: 1,
        }
    }

    fn metadata(&self, path: &str) -> Option<Value> {
        if let Some(row) = self.1.lock().get(path) {
            return Some(row.clone());
        }
        let id = path
            .strip_prefix("/v1/models/")?
            .trim_start_matches("user.")
            .replace("%2F", "/");
        let (recipe, label, checkpoint) = match id.as_str() {
            "writer" => ("gufo", "chat", "weights"),
            "rank" | "bge-reranker-v2-m3-GGUF" => ("llamacpp", "reranking", "weights"),
            "embed-gemma-300m-FLM" => ("flm", "embeddings", "embed-gemma:300m"),
            "ggml-org/embeddinggemma-300M-GGUF" => (
                "llamacpp",
                "embeddings",
                "ggml-org/embeddinggemma-300M-GGUF:Q8_0",
            ),
            "hq" | "embed" | "old" => ("flm", "embeddings", "weights"),
            _ => ("llamacpp", "embeddings", "weights"),
        };
        Some(model_fixture::row(&id, recipe, label, checkpoint))
    }

    fn alias(&self, name: &str, target: &str, recipe: &str, checkpoint: &str) {
        let mut rows = self.1.lock();
        for prefix in ["user", "extra", "builtin"] {
            rows.insert(format!("/v1/models/{prefix}.{name}"), Value::Null);
        }
        let label = if name == "rank" {
            "reranking"
        } else {
            "embeddings"
        };
        rows.insert(
            format!("/v1/models/{name}"),
            model_fixture::row(name, recipe, label, checkpoint),
        );
        rows.insert(
            "/internal/aliases".into(),
            json!({"aliases":[
                {"alias":name,"target":target,"recipe":recipe,"downloaded":true}
            ]}),
        );
    }

    fn registration(&self, lookup: &str, public: &str, source: &str) {
        let mut row = model_fixture::row(public, "llamacpp", "reranking", "weights");
        row["source"] = source.into();
        self.1.lock().insert(format!("/v1/models/{lookup}"), row);
    }

    fn bare_registration(&self, name: &str, source: &str, recipe: &str, checkpoint: &str) {
        let mut rows = self.1.lock();
        let mut row = model_fixture::row(name, recipe, "embeddings", checkpoint);
        if source == "extra" {
            row["source"] = "extra_models_dir".into();
        }
        rows.insert(format!("/v1/models/{name}"), row.clone());
        for prefix in ["user", "extra", "builtin"] {
            rows.insert(
                format!("/v1/models/{prefix}.{name}"),
                if prefix == source {
                    row.clone()
                } else {
                    Value::Null
                },
            );
        }
    }

    async fn unrelated_batch(&self) {
        let queue = InferenceQueueBuilder::new()
            .with_provider(self.embedding("standard").await)
            .build();
        let (batch, ()) = tokio::join!(queue.embed_many(vec!["next".into()]), async {
            let request = self.next("POST /v1/embeddings").await;
            assert_eq!(request.body, json!({"model":"standard", "input":["next"]}));
            request.vector("standard", 2.0).await;
        });
        assert_eq!(batch.unwrap(), vec![vec![2.0]]);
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
        let socket = tokio::time::timeout(
            Duration::from_secs(5),
            model_fixture::accept(&self.0, |path| {
                if method_path == format!("GET {path}") {
                    None
                } else {
                    self.metadata(path)
                }
            }),
        )
        .await
        .expect("missing service request");
        let mut reader = BufReader::new(socket);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim(), format!("{method_path} HTTP/1.1"));
        let mut length = 0;
        let mut inference_key = false;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            inference_key |= line
                .trim()
                .eq_ignore_ascii_case("authorization: Bearer inference-only");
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
            inference_key,
        }
    }
}

struct Request {
    socket: TcpStream,
    body: Value,
    inference_key: bool,
}

impl Request {
    async fn reply(self, body: Value) {
        self.reply_status("200 OK", body).await;
    }

    async fn reply_status(mut self, status: &str, body: Value) {
        let body = body.to_string();
        self.socket.write_all(format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()
        ).as_bytes()).await.unwrap();
    }

    async fn vector(self, model: &str, value: f32) {
        self.vector_values(model, vec![value]).await;
    }

    async fn vector_values(self, model: &str, values: Vec<f32>) {
        self.reply(json!({"model": model, "object": "list",
            "data":[{"index":0, "object":"embedding", "embedding":values}],
            "usage":{"prompt_tokens":1, "total_tokens":1}}))
            .await;
    }

    async fn pinned(self, model: &str) {
        self.reply_status(
            "409 Conflict",
            json!({"error":{
                "message":"All loaded models are pinned", "param":"model", "requested_model":model,
                "type":"slots_pinned_error", "code":"slots_pinned_error"
            }}),
        )
        .await;
    }

    // A successful load reply proves identity, not effective options. Require
    // the separate health read before accepting any probe or inference.
    async fn selected_load(
        self,
        service: &Service,
        wire: &str,
        public: &str,
        recipe: &str,
        checkpoint: &str,
    ) {
        let mut options = self.body.clone();
        options.as_object_mut().unwrap().remove("model_name");
        let device = match (recipe, options["llamacpp_backend"].as_str()) {
            ("flm", None) => "npu",
            ("llamacpp", Some("cpu")) => "cpu",
            ("llamacpp", Some("vulkan")) => "gpu",
            _ => panic!("unexpected selected options: {options}"),
        };
        self.reply(
            json!({"status":"success","model_name":wire,"recipe":recipe,"checkpoint":checkpoint}),
        )
        .await;
        service.next("GET /v1/health").await.reply(json!({"status":"ok","all_models_loaded":[{
            "model_name":public,"checkpoint":checkpoint,"recipe":recipe,"device":device,"recipe_options":options
        }]})).await;
    }

    async fn loaded(self, model: &str, recipe: &str) {
        self.reply(json!({"status":"success", "model_name":model, "recipe":recipe, "checkpoint":"weights"})).await;
    }
}

#[tokio::test]
async fn retained_claim_degrades_both_search_callers_once_without_losing_fts() {
    use crate::{
        ChunkType, EmbeddingSpace, KnowledgeGraph, ObjectBuilder,
        config::StorageConfig,
        lemonade::{BuiltProvider, LemonadeRerankProvider, ProviderSlot},
        search::{
            HybridSearchConfig, SearchStageStatus, search_hybrid_response_with_cancellation,
            search_user_hybrid_response_with_cancellation,
        },
    };
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let mut app = crate::AppConfig::default();
    app.workload.search_admission = crate::config::SearchAdmission::Immediate;
    let mut queue = InferenceQueueBuilder::new()
        .with_config(app)
        .with_provider(service.embedding("standard").await)
        .with_provider(BuiltProvider {
            capability: Capability::Reranking,
            name: "rank".into(),
            weight: 1,
            provider: ProviderSlot::Rerank(Arc::new(LemonadeRerankProvider::from_connection(
                service.connection(),
                "rank",
            ))),
        })
        .build();
    // Give the loopback fixture a matching one-dimensional storage lane.
    assert!(queue.embedding_space().is_none());
    queue.embedding_space = Some(Arc::new(EmbeddingSpace::fixture("standard", 1)));
    let dir = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::with_storage_config(&StorageConfig {
        db_path: dir.path().to_owned(),
        embedding_dimensions: 1,
        ..Default::default()
    })
    .unwrap();
    let id = ObjectBuilder::location("Vault".into())
        .add_to_graph(&graph)
        .unwrap();
    let chunk = graph
        .add_text_chunk(id, "Vault".into(), ChunkType::Description)
        .unwrap()[0];
    graph
        .upsert_chunk_embedding(queue.embedding_space().unwrap(), chunk, &[1.0])
        .unwrap();
    let serving = service.connection().serving_admission();
    let mut chat = serving
        .owner()
        .reserve_generation(serving.claim(), &CancellationToken::new())
        .await
        .unwrap();
    chat.run_turn(|_| async { admission::AttemptOutcome::Quiescent(Ok(())) })
        .await
        .unwrap();
    tokio::time::pause();
    use crate::search::SearchCaller::{Unbound, User};
    for (caller, alpha) in [
        (User, 0.5),
        (User, 0.0),
        (User, 1.0),
        (Unbound, 0.5),
        (Unbound, 0.0),
    ] {
        let before = queue.stats().counters;
        let start = tokio::time::Instant::now();
        let config = HybridSearchConfig {
            alpha,
            ..Default::default()
        };
        let response = if matches!(caller, User) {
            search_user_hybrid_response_with_cancellation(
                &graph,
                &queue,
                Some(&queue),
                "Vault",
                &config,
                CancellationToken::new(),
            )
            .await
        } else {
            search_hybrid_response_with_cancellation(
                &graph,
                &queue,
                Some(&queue),
                "Vault",
                &config,
                CancellationToken::new(),
            )
            .await
        }
        .unwrap();
        if alpha == 1.0 {
            assert!(response.results.is_empty());
            assert_eq!(
                response.outcomes.fts.status,
                SearchStageStatus::IntentionallySkipped
            );
        } else {
            assert_eq!(response.results[0].node.name, "Vault");
            assert_eq!(response.outcomes.fts.status, SearchStageStatus::Applied);
        }
        if alpha > 0.0 {
            assert_eq!(
                response.outcomes.standard_semantic.status,
                SearchStageStatus::Unavailable
            );
            assert_eq!(
                response.outcomes.high_quality_semantic.status,
                SearchStageStatus::Unavailable
            );
        }
        if alpha != 1.0 {
            assert_eq!(
                response.outcomes.reranking.status,
                SearchStageStatus::Unavailable
            );
        }
        let after = queue.stats().counters;
        match caller {
            User | crate::search::SearchCaller::UserHighQuality => {
                assert_eq!(start.elapsed(), Duration::ZERO);
                assert_eq!(after.unavailable, before.unavailable + 1);
            }
            Unbound => {
                assert!(start.elapsed() >= Duration::from_millis(250));
                assert_eq!(after.timed_out, before.timed_out + 1);
            }
        }
        assert_eq!(after.submitted, before.submitted + 1);
        assert!(futures::poll!(Box::pin(service.0.accept())).is_pending());
    }
    tokio::time::resume();
    drop(chat);

    // Let the query enter, but place a conflicting waiter before its
    // response. Rerank must not jump the line or erase the ANN evidence.
    let config = HybridSearchConfig::default();
    let user = || {
        search_user_hybrid_response_with_cancellation(
            &graph,
            &queue,
            None,
            "Vault",
            &config,
            CancellationToken::new(),
        )
    };
    let token = CancellationToken::new();
    let mut waiting = Box::pin(serving.owner().admit_exclusive(serving.claim(), &token));
    let (response, ()) = tokio::join!(user(), async {
        let post = service.next("POST /v1/embeddings").await;
        assert!(futures::poll!(&mut waiting).is_pending());
        post.vector("standard", 1.0).await;
    });
    let response = response.unwrap();
    assert_eq!(
        response.outcomes.standard_semantic.status,
        SearchStageStatus::Applied
    );
    assert_eq!(
        response.outcomes.reranking.status,
        SearchStageStatus::Unavailable
    );
    let sources = &response.results[0].sources;
    assert!(sources.fts_rank.is_some() && sources.semantic_distance.is_some());
    assert!(sources.rerank_score.is_none());
    assert_eq!(queue.stats().counters.timed_out, 2);
    drop(waiting);

    let (response, ()) = tokio::join!(user(), async {
        service
            .next("POST /v1/embeddings")
            .await
            .vector("standard", 1.0)
            .await;
        service
            .next("POST /v1/rerank")
            .await
            .reply(json!({"results":[{"index":0,"relevance_score":0.75}]}))
            .await;
    });
    assert_eq!(
        response.unwrap().results[0].sources.rerank_score,
        Some(0.75)
    );
}

#[test]
fn ordinary_routes_retire_before_first_poll_even_without_a_receiver() {
    use crate::lemonade::{BuiltProvider, LemonadeRerankProvider, ProviderSlot};
    let _guard = SHARED_OWNER_TEST.blocking_lock();
    let driver = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let service = driver.block_on(Service::new());
    let embedding = driver.block_on(service.embedding("standard"));
    let executor = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let queue = {
        let _entered = executor.enter();
        InferenceQueueBuilder::new()
            .with_provider(embedding)
            .with_provider(BuiltProvider {
                name: "rank".into(),
                capability: Capability::Reranking,
                weight: 1,
                provider: ProviderSlot::Rerank(Arc::new(LemonadeRerankProvider::from_connection(
                    service.connection(),
                    "rank",
                ))),
            })
            .build()
    };
    let superseded = queue.submit_embed("obsolete");
    superseded.supersede();
    let (abandoned, receiver) = queue
        .submit_rerank("term", vec!["doc".into()], None)
        .into_parts();
    drop(receiver);
    let mut batch = Box::pin(queue.embed_many(vec!["tail".into()]));
    driver.block_on(async {
        // Another parallel test may hold the shared bulk slot until it completes.
        tokio::time::timeout(
            Duration::from_secs(5),
            std::future::poll_fn(|cx| {
                assert!(batch.as_mut().poll(cx).is_pending());
                if queue.stats().counters.submitted == 3 {
                    std::task::Poll::Ready(())
                } else {
                    std::task::Poll::Pending
                }
            }),
        )
        .await
        .unwrap();
    });
    // The queue and receivers outlive their executor, which never ran.
    drop(executor);
    let retired = queue.stats().counters;
    assert!(matches!(
        driver.block_on(superseded),
        Err(InferenceError::Superseded)
    ));
    assert!(matches!(
        driver.block_on(batch),
        Err(InferenceError::WorkerDropped)
    ));
    assert!(abandoned.is_cancelled());
    assert_eq!(
        retired,
        QueueCounters {
            submitted: 3,
            worker_dropped: 1,
            cancelled_pending: 2,
            superseded: 1,
            ..Default::default()
        }
    );
    assert_eq!(queue.stats().counters, retired);
}

#[tokio::test]
async fn pending_rerank_cancellation_and_input_limits_do_not_reach_service() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let queue = service
        .queue(Capability::Reranking, "rank", "llamacpp")
        .await;
    let serving = service.connection().serving_admission();
    let chat = serving
        .owner()
        .admit_exclusive(serving.claim(), &CancellationToken::new())
        .await
        .unwrap();
    let job = queue.submit_rerank("term", vec!["doc".into()], None);
    service.waiting().await;
    job.cancel();
    assert!(matches!(job.await, Err(InferenceError::Cancelled)));
    drop(chat);
    assert!(matches!(
        queue.rerank("term", vec!["x".into(); 129], None).await,
        Err(InferenceError::CapabilityUnavailable { .. })
    ));
    assert!(matches!(
        queue
            .rerank("x".repeat(65537), vec!["doc".into()], None)
            .await,
        Err(InferenceError::CapabilityUnavailable { .. })
    ));
    tokio::task::yield_now().await;
    assert!(futures::poll!(Box::pin(service.0.accept())).is_pending());
}

#[tokio::test]
async fn query_waits_at_owner_not_behind_bulk_and_burst_demand_is_shared() {
    use crate::search::SearchCaller;
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let mut alternate = service.embedding("alternate").await;
    alternate.weight = 1000;
    let queue = InferenceQueueBuilder::new()
        .with_providers(vec![service.embedding("preferred").await, alternate])
        .build();
    let other = service.queue(Capability::Reranking, "rank", "flm").await;
    let mut config = crate::AppConfig::default();
    config.workload.search_admission = crate::config::SearchAdmission::Immediate;
    let replacement = InferenceQueueBuilder::new()
        .with_config(config)
        .with_provider(service.embedding("replacement").await)
        .build();
    assert_eq!(queue.embedding_worker_count(), 1);
    assert_eq!(queue.embed_dispatcher.worker_count(), 0);
    let mut bulk = Box::pin(queue.embed_many(vec!["tail".into()]));
    let held = drive_bulk_until(&mut bulk, service.next("POST /v1/embeddings")).await;
    assert_eq!(held.body["model"], "preferred");
    assert_eq!(held.body["input"], json!(["tail"]));

    // A new queue can't change a surviving generation's policy or borrow
    // its service claim.
    tokio::time::pause();
    let start = tokio::time::Instant::now();
    assert!(matches!(
        replacement
            .submit_search_embedding("busy", CancellationToken::new(), SearchCaller::User)
            .await,
        Err(InferenceError::FabricBusy)
    ));
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert_eq!(replacement.stats().counters.unavailable, 1);
    assert_eq!(
        service
            .connection()
            .serving_admission()
            .owner()
            .pending_count(),
        0
    );
    tokio::time::resume();
    let token = CancellationToken::new();
    token.cancel();
    assert!(matches!(
        replacement
            .submit_search_embedding("cancel", token, SearchCaller::User)
            .await,
        Err(InferenceError::Cancelled)
    ));
    // The caller can observe cancellation before the spawned job retires.
    tokio::time::timeout(Duration::from_secs(5), async {
        while replacement.stats().counters.cancelled_pending == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let query =
        queue.submit_search_embedding("query", CancellationToken::new(), SearchCaller::User);
    service.waiting().await;
    assert_eq!(queue.stats().pending_embeddings, 0);
    for _ in 0..4 {
        assert!(matches!(
            other.rerank("query", vec!["text".into()], None).await,
            Err(InferenceError::FabricBusy)
        ));
    }
    assert_eq!(other.stats().counters.unavailable, 4);
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(251)).await;
    assert!(matches!(
        query.await,
        Err(InferenceError::TimedOut {
            class: TimeoutClass::QueueWait
        })
    ));
    tokio::time::resume();
    let cancelled =
        queue.submit_search_embedding("never", CancellationToken::new(), SearchCaller::Unbound);
    service.waiting().await;
    cancelled.supersede();
    assert!(matches!(cancelled.await, Err(InferenceError::Superseded)));
    held.vector("preferred", 2.0).await;
    assert_eq!(bulk.await.unwrap(), vec![vec![2.0]]);
    let next = queue.submit_search_embedding("next", CancellationToken::new(), SearchCaller::User);
    let request = service.next("POST /v1/embeddings").await;
    assert_eq!(request.body["input"], json!(["next"]));
    request.vector("preferred", 3.0).await;
    assert_eq!(next.await.unwrap(), vec![3.0]);
    let stats = queue.stats().counters;
    assert_eq!(
        (
            stats.submitted,
            stats.succeeded,
            stats.superseded,
            stats.timed_out
        ),
        (4, 2, 1, 1)
    );
    assert_eq!(stats.retries, 0);
}

fn writer_queue(connection: Arc<LemonadeConnection>) -> InferenceQueue {
    use crate::lemonade::{
        BuiltProvider, CoordinatedChatProvider, LemonadeChatProvider, LemonadeRuntime,
        LemonadeRuntimeProfile, ProviderSlot,
    };
    InferenceQueueBuilder::new()
        .with_provider(BuiltProvider {
            name: "writer".into(),
            capability: Capability::TextGeneration,
            weight: 1,
            provider: ProviderSlot::Chat(Box::new(CoordinatedChatProvider {
                provider: LemonadeChatProvider::from_connection(connection.clone(), "writer"),
                runtime: Arc::new(LemonadeRuntime::from_connection(connection)),
                profile: LemonadeRuntimeProfile::new("writer", false, Default::default())
                    .with_backend_profile("gufo", None, None),
            })),
        })
        .build()
}

fn warm_estimate(stage: admission::SearchStage, millis: u64) -> admission::WarmEstimate {
    use admission::{SearchShape, SearchStage, WarmEstimate};
    let rank = stage == SearchStage::Rerank;
    WarmEstimate {
        envelope: SearchShape {
            stage,
            profile: crate::lemonade::LoadedProfileKey {
                model_id: if rank { "rank" } else { "embed" }.into(),
                recipe: if rank { "llamacpp" } else { "flm" }.into(),
                device: Some(if rank { "gpu" } else { "npu" }.into()),
                checkpoint: Some("weights".into()),
                backend: rank.then(|| "vulkan".into()),
                reasoning: None,
                load_options: ModelLoadOptions {
                    ctx_size: Some(2048),
                    batch_size: Some(128),
                    ubatch_size: Some(16),
                    llamacpp_backend: rank.then(|| "vulkan".into()),
                    llamacpp_device: None,
                    llamacpp_args: rank
                        .then(|| "--threads 6 --ubatch-size 8 --batch-size 128".into()),
                },
            },
            query_bytes: 32,
            documents: usize::from(rank),
            document_bytes: if rank { 64 } else { 0 },
        },
        added_stall: Duration::from_millis(millis),
        expires: tokio::time::Instant::now() + Duration::from_secs(60),
        invalidated: CancellationToken::new(),
    }
}

#[tokio::test]
async fn competing_search_enters_held_stream_without_load_or_fresh_allowances() {
    use crate::{
        lemonade::{ChatMessage, ChatRequest, StreamToken},
        search::SearchCaller,
    };
    use admission::SearchStage::{Rerank, Semantic};
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let serving = service.connection().serving_admission();
    let warm = json!({"status":"ok","all_models_loaded":[
        {"model_name":"writer","recipe":"gufo"},
        {"model_name":"embed","checkpoint":"weights","recipe":"flm","device":"npu","recipe_options":{"ctx_size":2048}},
        {"model_name":"rank","checkpoint":"weights","recipe":"llamacpp","device":"gpu",
            "recipe_options":{"ctx_size":2048,"llamacpp_backend":"vulkan","llamacpp_args":"--threads 6 --ubatch-size 8 --batch-size 128"}}
    ]});
    let mut build = Box::pin(service.queue(Capability::Embedding, "embed", "flm"));
    assert!(futures::poll!(&mut build).is_pending());
    service
        .next("GET /v1/health")
        .await
        .reply(warm.clone())
        .await;
    service
        .next("POST /v1/embeddings")
        .await
        .vector("embed", 1.0)
        .await;
    let embeddings = build.await;
    let rank = service
        .queue(Capability::Reranking, "rank", "llamacpp")
        .await;
    let chat = writer_queue(service.connection());
    let mut job = chat
        .submit_generate_stream(ChatRequest::new(vec![ChatMessage::user("hello")]))
        .unwrap();
    service
        .next("GET /v1/health")
        .await
        .reply(warm.clone())
        .await;
    let mut stream = service.next("POST /v1/chat/completions").await;
    let first = "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n";
    let end = "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    stream.socket.write_all(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{first}",
        first.len() + end.len()
    ).as_bytes()).await.unwrap();
    assert_eq!(
        job.stream.recv().await.unwrap().unwrap(),
        StreamToken::Content("first".into())
    );
    let turn = serving
        .owner()
        .streaming_turn(&serving.claim(), "writer")
        .unwrap();
    let bind = |ms| {
        assert!(turn.bind_estimates(vec![warm_estimate(Semantic, ms), warm_estimate(Rerank, 25)]))
    };
    let query =
        |text, caller| embeddings.submit_search_embedding(text, CancellationToken::new(), caller);
    let rerank = || {
        rank.submit_search_rerank(
            "term",
            vec!["doc".into()],
            Some(1),
            CancellationToken::new(),
            SearchCaller::User,
        )
    };
    let denied = async |job: InferenceJob<Vec<f32>>| {
        tokio::time::pause();
        tokio::select! {
            _ = service.0.accept() => panic!("ineligible search entered service"),
            result = job => assert!(matches!(result, Err(InferenceError::TimedOut { class: TimeoutClass::QueueWait }))),
        }
        tokio::time::resume();
    };
    bind(26);
    denied(query("term", SearchCaller::User)).await;
    bind(5);
    denied(query("term", SearchCaller::UserHighQuality)).await;
    denied(query("term", SearchCaller::Unbound)).await;
    denied(query(
        "012345678901234567890123456789012",
        SearchCaller::User,
    ))
    .await;
    // A one-item indexing batch cannot use the matching shape. The older
    // ticket does not stop a bounded stage during the held stream.
    let bulk_token = CancellationToken::new();
    let mut singleton = Box::pin(
        embeddings
            .embed_bulk_with_cancellation(std::iter::once("term".to_owned()), bulk_token.clone()),
    );
    drive_bulk_until(&mut singleton, service.waiting()).await;

    // Losing residency after the grant spends 5 ms but cannot trigger a load.
    let cold = query("term", SearchCaller::User);
    service
        .next("GET /v1/health")
        .await
        .reply(json!({"status":"ok","all_models_loaded":[]}))
        .await;
    tokio::select! {
        result = cold => assert!(matches!(result, Err(InferenceError::FabricBusy))),
        _ = model_fixture::accept(&service.0, |path| service.metadata(path)) => panic!("cold search dispatched"),
    }
    bind(20);
    let semantic = query("term", SearchCaller::User);
    service
        .next("GET /v1/health")
        .await
        .reply(warm.clone())
        .await;
    let post = service.next("POST /v1/embeddings").await;
    assert_eq!(post.body["input"], json!(["term"]));
    assert!(matches!(rerank().await, Err(InferenceError::FabricBusy)));
    assert!(futures::poll!(&mut job.completion).is_pending());
    post.vector("embed", 2.0).await;
    assert_eq!(semantic.await.unwrap(), vec![2.0]);
    bulk_token.cancel();
    assert!(matches!(singleton.await, Err(InferenceError::Cancelled)));
    let ranked = rerank();
    service.next("GET /v1/health").await.reply(warm).await;
    let post = service.next("POST /v1/rerank").await;
    assert_eq!(post.body["documents"], json!(["doc"]));
    post.reply(json!({"results":[{"index":0,"relevance_score":0.75}]}))
        .await;
    assert_eq!(ranked.await.unwrap()[0].score, 0.75);
    assert!(futures::poll!(&mut job.completion).is_pending());
    bind(1);
    for _ in 0..4 {
        denied(query("one too many", SearchCaller::User)).await;
    }
    stream.socket.write_all(end.as_bytes()).await.unwrap();
    job.completion.await.unwrap();
    assert_eq!(embeddings.stats().counters.retries, 0);
    assert_eq!(serving.owner().pending_count(), 0);
}

#[tokio::test]
async fn ordinary_chat_holds_the_batch_boundary_through_http_end_and_bounds_user_search() {
    use crate::{
        lemonade::{ChatMessage, ChatRequest, StreamToken},
        search::SearchCaller,
    };
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let embeddings = InferenceQueueBuilder::new()
        .with_provider(service.embedding("standard").await)
        .build();
    let connection = service.connection();
    let serving = connection.serving_admission();
    let chat = writer_queue(connection);
    let query = |text| {
        embeddings.submit_search_embedding(text, CancellationToken::new(), SearchCaller::User)
    };
    let texts: Vec<_> = (0..33).map(|i| format!("item {i}")).collect();
    let serve = async {
        // Hold a real 32-item provider call. Even chat health must wait.
        let batch = service.next("POST /v1/embeddings").await;
        assert_eq!(batch.body["input"], json!(&texts[..32]));
        let mut job = chat
            .submit_generate_stream(ChatRequest::new(vec![ChatMessage::user("hello")]))
            .unwrap();
        service.waiting().await;
        let data: Vec<_> = (0..32)
            .map(|i| json!({"index":i,"object":"embedding","embedding":[i]}))
            .collect();
        batch
            .reply(json!({"object":"list","model":"standard","data":data,
            "usage":{"prompt_tokens":32,"total_tokens":32}}))
            .await;
        service
            .next("GET /v1/health")
            .await
            .reply(json!({"status":"ok","all_models_loaded":[
                {"model_name":"writer","recipe":"gufo"}
            ]}))
            .await;
        let mut stream = service.next("POST /v1/chat/completions").await;
        assert_eq!(stream.body["model"], "writer");
        assert_eq!(stream.body["stream"], true);
        let first = "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n";
        let end = "data: {\"choices\":[{\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        stream.socket.write_all(format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{first}",
            first.len() + end.len() + 1
        ).as_bytes()).await.unwrap();
        assert_eq!(
            job.stream.recv().await.unwrap().unwrap(),
            StreamToken::Content("first".into())
        );
        service.waiting().await; // bulk tail at the same owner, not a second POST

        let expect_degradation = async |text| {
            // Bound the simulated 250 ms admission wait, not provider execution.
            tokio::time::pause();
            tokio::select! {
                _ = service.0.accept() => panic!("retrieval entered during generation"),
                result = tokio::time::timeout(Duration::from_millis(300), query(text)) => {
                    assert!(matches!(result, Ok(Err(InferenceError::TimedOut { class: TimeoutClass::QueueWait }))));
                }
            }
            tokio::time::resume();
            assert_eq!(serving.owner().pending_count(), 1);
        };
        expect_degradation("independent").await;
        stream.socket.write_all(end.as_bytes()).await.unwrap();
        assert_eq!(
            job.stream.recv().await.unwrap().unwrap(),
            StreamToken::FinishReason("stop".into())
        );
        // Neither a logical finish nor [DONE] settles the outstanding body.
        expect_degradation("before HTTP end").await;
        assert!(futures::poll!(&mut job.completion).is_pending());
        assert!(futures::poll!(Box::pin(service.0.accept())).is_pending());
        stream.socket.write_all(b"\n").await.unwrap();
        job.completion.await.unwrap();
        assert!(job.stream.recv().await.is_none());

        let tail = service.next("POST /v1/embeddings").await;
        assert_eq!(tail.body["input"], json!(["item 32"]));
        let after = query("after");
        service.waiting().await;
        tail.vector("standard", 32.0).await;
        let request = service.next("POST /v1/embeddings").await;
        assert_eq!(request.body["input"], json!(["after"]));
        request.vector("standard", 33.0).await;
        assert_eq!(after.await.unwrap(), vec![33.0]);
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        let (bulk, ()) = tokio::join!(embeddings.embed_many(texts.clone()), serve);
        assert_eq!(
            bulk.unwrap(),
            (0..33).map(|i| vec![i as f32]).collect::<Vec<_>>()
        );
        // A fresh grant must still be usable after both queues report terminal.
        serving
            .owner()
            .admit_exclusive(serving.claim(), &CancellationToken::new())
            .await
            .unwrap();
    })
    .await
    .unwrap();
    assert_eq!(serving.owner().pending_count(), 0);
    assert_eq!(chat.stats().counters.succeeded, 1);
    let counts = embeddings.stats().counters;
    assert_eq!(
        (
            counts.submitted,
            counts.succeeded,
            counts.timed_out,
            counts.retries
        ),
        (5, 3, 2, 0)
    );
    assert!(futures::poll!(Box::pin(service.0.accept())).is_pending());
}

#[tokio::test]
async fn a_waiting_generation_can_overtake_an_ordinary_singleton_tail_only_once() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let queue = InferenceQueueBuilder::new()
        .with_provider(service.embedding("bulk").await)
        .build();
    let serving = service.connection().serving_admission();
    let token = CancellationToken::new();
    let previous = serving
        .owner()
        .admit_exclusive(serving.claim(), &token)
        .await
        .unwrap();
    let mut bulk = Box::pin(queue.embed_many(vec!["tail".into()]));
    drive_bulk_until(&mut bulk, service.waiting()).await;
    let generation = || Box::pin(serving.owner().reserve_generation(serving.claim(), &token));
    let mut first = generation();
    assert!(futures::poll!(&mut first).is_pending());
    drop(previous);
    let first = tokio::time::timeout(Duration::from_secs(2), first)
        .await
        .expect("singleton tail must yield at a bulk boundary")
        .unwrap();
    service.waiting().await;
    let mut second = generation();
    assert!(futures::poll!(&mut second).is_pending());
    drop(first);
    assert!(futures::poll!(&mut second).is_pending());
    let request = service.next("POST /v1/embeddings").await;
    assert_eq!(request.body["input"], json!(["tail"]));
    assert!(futures::poll!(&mut second).is_pending());
    request.vector("bulk", 1.0).await;
    assert_eq!(bulk.await.unwrap(), vec![vec![1.0]]);
    second.await.unwrap();
}

#[tokio::test]
async fn malformed_bulk_yields_to_generation_before_each_fallback_post() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let warm = async || {
        service
            .next("GET /v1/health")
            .await
            .reply(json!({"all_models_loaded":[{
                "model_name":"embed", "checkpoint":"weights", "device":"npu",
                "recipe":"flm", "recipe_options":{"ctx_size":2048}
            }]}))
            .await;
    };
    let (queue, ()) = tokio::join!(
        service.queue(Capability::Embedding, "embed", "flm"),
        async {
            warm().await;
            service
                .next("POST /v1/embeddings")
                .await
                .vector("embed", 1.0)
                .await;
        }
    );
    let serving = service.connection().serving_admission();
    let token = CancellationToken::new();
    let mut bulk = Box::pin(queue.embed_many(vec!["a".into(), "b".into()]));
    drive_bulk_until(&mut bulk, warm()).await;
    let mut held = service.next("POST /v1/embeddings").await;
    assert_eq!(held.body["input"], json!(["a", "b"]));
    for (value, next) in [(0.0, "a"), (1.0, "b")] {
        let mut generation = Box::pin(serving.owner().admit_generation(serving.claim(), &token));
        assert!(futures::poll!(&mut generation).is_pending());
        service.waiting().await;
        held.vector("embed", value).await;
        let grant = tokio::time::timeout(Duration::from_secs(2), generation)
            .await
            .expect("generation must enter before the next singleton")
            .unwrap();
        service.waiting().await;
        drop(grant);
        if next == "a" {
            // The generation displaced the embedding model. Reconcile under
            // this new claim before sending any input.
            service
                .next("GET /v1/health")
                .await
                .reply(json!({"all_models_loaded":[]}))
                .await;
            service
                .next("POST /v1/load")
                .await
                .selected_load(&service, "embed", "embed", "flm", "weights")
                .await;
        } else {
            warm().await;
        }
        held = service.next("POST /v1/embeddings").await;
        assert_eq!(held.body["input"], json!([next]));
    }
    held.vector("embed", 2.0).await;
    assert_eq!(bulk.await.unwrap(), vec![vec![1.0], vec![2.0]]);
    let counts = queue.stats().counters;
    assert_eq!(
        (counts.submitted, counts.succeeded, counts.retries),
        (1, 1, 0)
    );
}

#[tokio::test]
async fn cancellation_while_fallback_waits_for_generation_stops_all_sends() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let queue = InferenceQueueBuilder::new()
        .with_provider(service.embedding("bulk").await)
        .build();
    let token = CancellationToken::new();
    let mut bulk =
        Box::pin(queue.embed_many_with_cancellation(vec!["a".into(), "b".into()], token.clone()));
    let held = drive_bulk_until(&mut bulk, service.next("POST /v1/embeddings")).await;
    let serving = service.connection().serving_admission();
    let chat = CancellationToken::new();
    let mut generation = Box::pin(serving.owner().admit_generation(serving.claim(), &chat));
    assert!(futures::poll!(&mut generation).is_pending());
    service.waiting().await;
    held.vector("bulk", 0.0).await;
    let grant = tokio::time::timeout(Duration::from_secs(2), generation)
        .await
        .unwrap()
        .unwrap();
    service.waiting().await;
    token.cancel();
    assert!(matches!(bulk.await, Err(InferenceError::Cancelled)));
    drop(grant);
    service.unrelated_batch().await;
    let counts = queue.stats().counters;
    assert_eq!(
        (counts.submitted, counts.cancelled_active, counts.retries),
        (1, 1, 0)
    );
}

#[tokio::test]
async fn replacement_between_bulk_items_and_cloud_rerank_stop_before_content() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let queue = InferenceQueueBuilder::new()
        .with_provider(service.embedding("old").await)
        .build();
    let (result, ()) = tokio::join!(
        queue.embed_many(vec!["first".into(), "second".into()]),
        async {
            service
                .next("POST /v1/embeddings")
                .await
                .vector("old", 0.0)
                .await;
            let first = service.next("POST /v1/embeddings").await;
            assert_eq!(first.body["input"], json!(["first"]));
            first.vector("old", 1.0).await;
            let mut row = model_fixture::row("old", "flm", "embeddings", "weights");
            row["routing"] = json!({"default":"unknown"});
            service.next("GET /v1/models/old").await.reply(row).await;
        }
    );
    assert!(matches!(
        result,
        Err(InferenceError::CapabilityUnavailable { .. })
    ));
    let rank =
        crate::lemonade::LemonadeRerankProvider::from_connection(service.connection(), "rank");
    let (result, ()) = tokio::join!(rank.rerank("query", vec!["document".into()], None), async {
        let mut row = model_fixture::row("rank", "llamacpp", "reranking", "weights");
        row["cloud_provider"] = "external".into();
        service
            .next("GET /v1/models/user.rank")
            .await
            .reply(row)
            .await;
    });
    assert!(matches!(
        result.unwrap_err().downcast_ref::<InferenceError>(),
        Some(InferenceError::CapabilityUnavailable { .. })
    ));
    service.unrelated_batch().await;
}

#[tokio::test]
async fn cancelled_fallback_drains_before_replacement_and_sends_no_later_singleton() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let queue = InferenceQueueBuilder::new()
        .with_provider(service.embedding("old").await)
        .build();
    let replacement = InferenceQueueBuilder::new()
        .with_provider(service.embedding("new").await)
        .build();
    let token = CancellationToken::new();
    let mut bulk = Box::pin(
        queue.embed_many_with_cancellation(vec!["first".into(), "never".into()], token.clone()),
    );
    let malformed = drive_bulk_until(&mut bulk, service.next("POST /v1/embeddings")).await;
    assert_eq!(malformed.body["input"], json!(["first", "never"]));
    malformed.vector("old", 0.0).await;
    let held = service.next("POST /v1/embeddings").await;
    assert_eq!(held.body["input"], json!(["first"]));
    token.cancel();
    assert!(matches!(bulk.await, Err(InferenceError::Cancelled)));
    drop(queue);
    let next = replacement.submit_embed("replacement");
    service.waiting().await;
    held.vector("old", 1.0).await;
    let next_request = service.next("POST /v1/embeddings").await;
    assert_eq!(next_request.body["model"], "new");
    assert_eq!(next_request.body["input"], json!(["replacement"]));
    next_request.vector("new", 2.0).await;
    assert_eq!(next.await.unwrap(), vec![2.0]);
}

#[tokio::test]
async fn wrong_width_fallback_retries_bulk_before_sending_another_singleton() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let trace = crate::lemonade::embedding::EmbeddingTrace::default();
    let queue = InferenceQueueBuilder::new()
        .with_provider(
            service
                .embedding_with_trace("embed", Some(trace.clone()))
                .await,
        )
        .build();
    let mut bulk = Box::pin(queue.embed_many(vec!["a".into(), "b".into()]));
    let batch = drive_bulk_until(&mut bulk, service.next("POST /v1/embeddings")).await;
    assert_eq!(batch.body["input"], json!(["a", "b"]));
    batch.vector("embed", 0.0).await;
    let first = service.next("POST /v1/embeddings").await;
    assert_eq!(first.body["input"], json!(["a"]));
    first.vector_values("embed", vec![1.0, 2.0]).await;

    let retry = service.next("POST /v1/embeddings").await;
    assert_eq!(retry.body["input"], json!(["a", "b"]));
    retry
        .reply(json!({"model":"embed","object":"list","data":[
            {"index":1,"object":"embedding","embedding":[2.0]},
            {"index":0,"object":"embedding","embedding":[1.0]}
        ],"usage":{"prompt_tokens":2,"total_tokens":2}}))
        .await;
    let result = tokio::time::timeout(Duration::from_secs(5), bulk)
        .await
        .expect("retry must finish without another request")
        .unwrap();
    assert_eq!(result, vec![vec![1.0], vec![2.0]]);
    let counts = queue.stats().counters;
    assert_eq!(
        (counts.submitted, counts.started, counts.succeeded),
        (1, 1, 1)
    );
    assert_eq!((counts.retries, counts.provider_failed), (1, 0));
    let measured = trace.take();
    assert_eq!(measured.request_items, [2, 1, 2]);
    assert_eq!(measured.calls.len(), 2);
    assert!(
        measured
            .calls
            .iter()
            .all(|call| call.bulk && call.items == 2)
    );
    assert!(!measured.calls[0].succeeded);
    assert!(measured.calls[1].succeeded);
}

#[tokio::test]
async fn settled_retry_releases_execution_during_backoff_and_reenters_as_bulk() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let queue = InferenceQueueBuilder::new()
        .with_provider(service.embedding("old").await)
        .build();
    let replacement = InferenceQueueBuilder::new()
        .with_provider(service.embedding("new").await)
        .build();
    let mut bulk = Box::pin(queue.embed_many(vec!["tail".into()]));
    let bad = drive_bulk_until(&mut bulk, service.next("POST /v1/embeddings")).await;
    let contender = replacement.submit_embed("between");
    service.waiting().await;
    bad.reply(json!({"model":"old","object":"list",
        "data":[{"index":0, "object":"embedding","embedding":[1.0,2.0]}],
        "usage":{"prompt_tokens":1, "total_tokens":1}}))
        .await;
    let held = service.next("POST /v1/embeddings").await;
    assert_eq!(held.body["model"], "new");
    service.waiting().await;
    assert_eq!(queue.stats().counters.retries, 1);
    held.vector("new", 1.0).await;
    contender.await.unwrap();
    let retry = service.next("POST /v1/embeddings").await;
    assert_eq!(retry.body, json!({"model":"old", "input":["tail"]}));
    retry.vector("old", 2.0).await;
    assert_eq!(bulk.await.unwrap(), vec![vec![2.0]]);
    let counts = queue.stats().counters;
    assert_eq!(
        (counts.submitted, counts.succeeded, counts.retries),
        (1, 1, 1)
    );
}

#[tokio::test]
async fn gpu_hq_qwen_backfill_query_and_live_revalidation() {
    use crate::{
        AppConfig, ChunkType, EmbeddingSpace, EmbeddingTarget, GpuRuntimePreference,
        KnowledgeGraph, LlamaCppDevice, ObjectBuilder, build_hq_embed_queue_with_connection,
        ingest::embed_all_chunks,
        lemonade::{
            CatalogModel, InstalledBackend, LemonadeServerCatalog,
            selector::retrieval::RetrievalPlan,
        },
    };
    const ID: &str = "Qwen3-Embedding-4B-GGUF";
    const CHECKPOINT: &str = "Qwen/Qwen3-Embedding-4B-GGUF:Qwen3-Embedding-4B-Q8_0.gguf";
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    service.bare_registration(ID, "user", "llamacpp", CHECKPOINT);
    let mut config: AppConfig =
        toml::from_str(include_str!("../../../../defaults/config/u-forge.toml")).unwrap();
    config.embedding.high_quality_embedding = true;
    config.workload.search_admission = crate::config::SearchAdmission::Immediate;
    config.embedding.high_quality.llamacpp_device = LlamaCppDevice::Gpu;
    config.models.default_gpu_runtime = GpuRuntimePreference::Vulkan;
    config
        .models
        .high_quality_embedding_models
        .insert(0, "decoy".into());
    config
        .models
        .embedding_model_preferences
        .insert(0, "decoy".into());
    let mut catalog = LemonadeServerCatalog {
        models: ["decoy", ID]
            .into_iter()
            .map(|id| CatalogModel {
                id: id.into(),
                recipe: "llamacpp".into(),
                downloaded: true,
                labels: ["embeddings".to_owned()].into(),
                checkpoint: CHECKPOINT.into(),
                ..Default::default()
            })
            .collect(),
        backends: vec![InstalledBackend {
            recipe: "llamacpp".into(),
            backend: "vulkan".into(),
            devices: vec!["amd_gpu".into()],
            state: "installed".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    catalog.set_devices_for_test(json!({"amd_gpu":[{"available":true,"family":"gfx1151"}]}));
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let target = EmbeddingTarget::HighQuality;
    let plan = RetrievalPlan::for_startup(&catalog, &config, &graph).unwrap();
    assert_eq!(plan.hq.as_ref().unwrap().model_id, ID);
    catalog.max_models.insert("embedding".into(), 1);
    assert!(matches!(
        futures::poll!(Box::pin(build_hq_embed_queue_with_connection(
            &catalog,
            &config,
            service.connection()
        ))),
        std::task::Poll::Ready(None)
    ));
    catalog.max_models.insert("embedding".into(), 2);
    let build = || build_hq_embed_queue_with_connection(&catalog, &config, service.connection());
    let health = json!({"status":"ok", "max_models":{"embedding":2}, "all_models_loaded":[
        {"model_name":"standard","type":"embedding","recipe":"llamacpp"}
    ]});
    let respond = async |reported: &str, width: usize| {
        service
            .next("GET /v1/health")
            .await
            .reply(health.clone())
            .await;
        let load = service.next("POST /v1/load").await;
        assert_eq!(load.body["model_name"], ID);
        assert_eq!(load.body["llamacpp_backend"], "vulkan");
        assert_eq!(load.body["ctx_size"], 16384);
        load.selected_load(&service, ID, ID, "llamacpp", CHECKPOINT)
            .await;
        let post = service.next("POST /v1/embeddings").await;
        assert_eq!(post.body["model"], ID);
        post.vector_values(reported, vec![1.; width]).await;
    };
    for (reported, width) in [("decoy", 2560), (ID, 768), (ID, 2048), (ID, 4096)] {
        let (invalid, ()) = tokio::join!(build(), respond(reported, width));
        assert!(invalid.is_none());
    }
    let (queue, ()) = tokio::join!(build(), respond(ID, 2560));
    let queue = queue.unwrap();
    plan.confirm_embedding(&graph, target, queue.embedding_space())
        .unwrap();
    let node = ObjectBuilder::character("Hardin".into())
        .add_to_graph(&graph)
        .unwrap();
    let chunk = graph
        .add_text_chunk(node, "Seldon Vault".into(), ChunkType::UserNote)
        .unwrap()[0];
    assert!(embed_all_chunks(&graph, &queue, target).await.is_err());
    graph
        .upsert_chunk_embedding(&EmbeddingSpace::standard_gemma(), chunk, &[1.; 768])
        .unwrap();
    let (sweep, ()) = tokio::join!(embed_all_chunks(&graph, &queue, target), respond(ID, 2560));
    assert_eq!(sweep.unwrap().stored, 1);
    assert_eq!(
        embed_all_chunks(&graph, &queue, target)
            .await
            .unwrap()
            .total,
        0
    );
    let search = || {
        queue.submit_search_embedding(
            "where?",
            CancellationToken::new(),
            crate::search::SearchCaller::User,
        )
    };
    let serving = service.connection().serving_admission();
    let held = serving
        .owner()
        .admit_exclusive(serving.claim(), &CancellationToken::new())
        .await
        .unwrap();
    assert!(matches!(search().await, Err(InferenceError::FabricBusy)));
    assert!(futures::poll!(Box::pin(service.0.accept())).is_pending());
    drop(held);
    let (query, ()) = tokio::join!(search(), respond(ID, 2560));
    let hits = graph
        .search_chunks_semantic_hq(queue.embedding_space().unwrap(), &query.unwrap(), 1)
        .unwrap();
    assert_eq!(hits[0].2, "Seldon Vault");
    let (wrong, ()) = tokio::join!(queue.embed("where?"), respond("decoy", 2560));
    assert!(wrong.is_err());
    service.bare_registration(ID, "user", "llamacpp", "replaced");
    let job = queue.submit_embed("never sent");
    service.next("GET /v1/health").await.reply(health).await;
    tokio::select! {
        result = job => assert!(matches!(result, Err(InferenceError::CapabilityUnavailable { .. }))),
        _ = model_fixture::accept(&service.0, |path| service.metadata(path)) => panic!("changed HQ checkpoint reached inference"),
    }
    assert_eq!(graph.get_stats().unwrap().embedded_hq_count, 1);
}

#[tokio::test]
async fn hq_probe_needs_an_additional_residency_slot_and_waits_for_standard() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    // Exercise low-level FLM slot accounting independently of ordinary HQ
    // selection, which does not publish an FLM vector space.
    let build = || async {
        let model = SelectedModel {
            model_id: "hq".into(),
            recipe: "flm".into(),
            backend: None,
            checkpoint: "weights".into(),
            quality_tier: QualityTier::High,
            load_opts: Default::default(),
            tool_capable: false,
            reasoning_capable: false,
            max_context_window: None,
            diagnostics: Vec::new(),
        };
        let provider = ProviderFactory::build_with_connection(
            &model,
            Capability::Embedding,
            service.connection(),
            1,
            &[],
        )
        .await
        .ok()?;
        Some(InferenceQueueBuilder::new().with_provider(provider).build())
    };
    let mut standard = Box::pin(crate::LemonadeProvider::from_connection(
        service.connection(),
        "standard",
    ));
    assert!(futures::poll!(&mut standard).is_pending());
    let probe = service.next("POST /v1/embeddings").await;
    let mut hq = Box::pin(build());
    assert!(futures::poll!(&mut hq).is_pending());
    service.waiting().await;
    probe.vector("standard", 1.0).await;
    standard.await.unwrap();
    // The catalog advertised two slots. By the time HQ owns the claim,
    // standard is the only evictable embedding. Never ask the router to pick.
    let standard =
        json!({"model_name":"standard", "type":"embedding", "recipe":"llamacpp", "pinned":false});
    let full = json!({"status":"ok", "max_models":{"embedding":2}, "all_models_loaded":[
        {"model_name":"other", "type":"embedding", "recipe":"llamacpp", "pinned":true},
        standard
    ]});
    service
        .next("GET /v1/health")
        .await
        .reply(full.clone())
        .await;
    tokio::select! {
        result = hq => assert!(result.is_none()),
        _ = model_fixture::accept(&service.0, |path| service.metadata(path)) => panic!("HQ tried to displace standard"),
    }

    // Removing the pinned occupant leaves a genuine free slot.
    let mut hq = Box::pin(build());
    assert!(futures::poll!(&mut hq).is_pending());
    service
        .next("GET /v1/health")
        .await
        .reply(json!({
            "status":"ok", "max_models":{"embedding":2}, "all_models_loaded":[standard]
        }))
        .await;
    service
        .next("POST /v1/load")
        .await
        .selected_load(&service, "hq", "hq", "flm", "weights")
        .await;
    let probe = service.next("POST /v1/embeddings").await;
    assert_eq!(probe.body["model"], "hq");
    probe
        .vector_values("hq", vec![1.0; crate::HIGH_QUALITY_EMBEDDING_DIMENSIONS])
        .await;
    let hq = hq.await.unwrap();
    assert!(hq.has_embedding());

    // When HQ itself occupies the second slot, reconciling defaults for
    // that same model needs no third slot. Still require its load ack.
    let job = hq.submit_embed("resident");
    service
        .next("GET /v1/health")
        .await
        .reply(json!({
            "status":"ok", "max_models":{"embedding":2}, "all_models_loaded":[
                standard, {"model_name":"hq", "type":"embedding", "recipe":"flm"}
            ]
        }))
        .await;
    service
        .next("POST /v1/load")
        .await
        .selected_load(&service, "hq", "hq", "flm", "weights")
        .await;
    let request = service.next("POST /v1/embeddings").await;
    assert_eq!(request.body["input"], json!(["resident"]));
    request
        .vector_values("hq", vec![1.0; crate::HIGH_QUALITY_EMBEDDING_DIMENSIONS])
        .await;
    assert_eq!(
        job.await.unwrap().len(),
        crate::HIGH_QUALITY_EMBEDDING_DIMENSIONS
    );

    // An evicted HQ model must pass the same check again, including when
    // health omits occupancy or the only FLM embedding slot is in use.
    for health in [
        full,
        json!({"status":"ok", "max_models":{"embedding":2}}),
        json!({"status":"ok", "max_models":{"embedding":2}, "all_models_loaded":[
            {"model_name":"standard", "type":"embedding", "recipe":"flm"}
        ]}),
    ] {
        let job = hq.submit_embed("later");
        service.next("GET /v1/health").await.reply(health).await;
        tokio::select! {
            result = job => assert!(matches!(result, Err(InferenceError::CapabilityUnavailable { .. }))),
            _ = model_fixture::accept(&service.0, |path| service.metadata(path)) => panic!("cold HQ reload would risk standard"),
        }
    }
    assert_eq!(hq.stats().counters.retries, 0);
}

#[tokio::test]
async fn selected_embedding_keeps_explicit_engine_args_separate_from_request_batch() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let args = "--threads 4 -ub 8 -b 64";
    let options = ModelLoadOptions {
        ctx_size: Some(2048),
        batch_size: Some(128),
        ubatch_size: Some(16),
        llamacpp_args: Some(args.into()),
        ..Default::default()
    };
    let infer = async {
        let queue = service
            .queue_with_options(Capability::Embedding, "standard", "llamacpp", options)
            .await;
        let batch = queue.embed_many(vec!["one".into(), "two".into()]).await;
        assert_eq!(batch.unwrap(), vec![vec![1.0], vec![2.0]]);
    };
    let serve = async {
        for input in [vec!["dimension probe"], vec!["one", "two"]] {
            service
                .next("GET /v1/health")
                .await
                .reply(json!({"all_models_loaded":[]}))
                .await;
            let load = service.next("POST /v1/load").await;
            assert_eq!(
                load.body,
                json!({"model_name":"standard", "ctx_size":2048,
                    "llamacpp_backend":"vulkan", "llamacpp_args":args})
            );
            load.selected_load(&service, "standard", "standard", "llamacpp", "weights")
                .await;
            let request = service.next("POST /v1/embeddings").await;
            assert_eq!(request.body, json!({"model":"standard", "input":input}));
            let data: Vec<_> = (0..input.len())
                .map(|i| json!({"index":i, "object":"embedding", "embedding":[i + 1]}))
                .collect();
            request
                .reply(json!({"model":"standard", "object":"list", "data":data,
                    "usage":{"prompt_tokens":2, "total_tokens":2}}))
                .await;
        }
    };
    tokio::join!(infer, serve);
}

#[tokio::test]
async fn downloaded_queue_embedding_delivers_the_request_after_the_probe() {
    use crate::lemonade::{CatalogModel, LemonadeServerCatalog};
    use crate::test_helpers::{exercise_embedding_queue, queue_embedding_model};

    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let catalog = LemonadeServerCatalog {
        models: vec![CatalogModel {
            id: "standard".into(),
            recipe: "llamacpp".into(),
            checkpoint: "weights".into(),
            labels: ["embeddings".into()].into(),
            downloaded: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    let selected = queue_embedding_model(&catalog).unwrap();
    let serve = async {
        for (input, value) in [
            ("dimension probe", 1.0),
            ("The foundation stood for a thousand years", 2.0),
        ] {
            let load = service.next("POST /v1/load").await;
            assert_eq!(load.body["model_name"], "standard");
            load.selected_load(&service, "standard", "standard", "llamacpp", "weights")
                .await;
            let request = service.next("POST /v1/embeddings").await;
            assert_eq!(request.body, json!({"model":"standard", "input":[input]}));
            request.vector("standard", value).await;
        }
    };
    let (vector, ()) = tokio::join!(
        exercise_embedding_queue(service.connection(), &selected),
        serve
    );
    assert_eq!(vector, vec![2.0]);
}

#[tokio::test]
async fn factory_load_and_probe_keep_one_grant_across_connections() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let mut build = Box::pin(service.queue(Capability::Embedding, "embed", "flm"));
    assert!(futures::poll!(&mut build).is_pending());
    service
        .next("GET /v1/health")
        .await
        .reply(json!({"all_models_loaded":[]}))
        .await;
    let load = service.next("POST /v1/load").await;
    assert_eq!(load.body, json!({"model_name":"embed", "ctx_size":2048}));
    let mut other = Box::pin(crate::LemonadeProvider::from_connection(
        service.connection(),
        "other",
    ));
    assert!(futures::poll!(&mut other).is_pending());
    service.waiting().await;
    load.selected_load(&service, "embed", "embed", "flm", "weights")
        .await;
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

    let job = queue.submit_embed("warm");
    service
        .next("GET /v1/health")
        .await
        .reply(json!({"all_models_loaded":[{
            "model_name":"embed", "checkpoint":"weights", "device":"npu",
            "recipe":"flm", "recipe_options":{"ctx_size":2048}
        }]}))
        .await;
    let warm = service.next("POST /v1/embeddings").await;
    assert_eq!(warm.body["input"], json!(["warm"]));
    warm.vector("embed", 3.0).await;
    assert_eq!(job.await.unwrap(), vec![3.0]);
}

#[tokio::test]
async fn abandoned_load_drains_without_issuing_a_probe() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let mut build = Box::pin(service.queue(Capability::Embedding, "old", "flm"));
    assert!(futures::poll!(&mut build).is_pending());
    service
        .next("GET /v1/health")
        .await
        .reply(json!({"all_models_loaded":[]}))
        .await;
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
async fn refused_automatic_load_on_model_routes_never_runs_bulk_fallback_or_fences() {
    use crate::lemonade::LemonadeRerankProvider;
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let queue = InferenceQueueBuilder::new()
        .with_provider(service.embedding("user.old").await)
        .build();
    let rank = LemonadeRerankProvider::from_connection(service.connection(), "user.rank");
    let missing = async |path, model: &str| {
        let request = service.next(path).await;
        assert_eq!(request.body["model"], model);
        request
            .reply_status(
                "404 Not Found",
                json!({"error":{
                    "message":format!("Model '{model}' was not found."), "param":"model",
                    "type":"model_not_found", "code":"model_not_found", "requested_model":model
                }}),
            )
            .await;
    };
    let mut batch = Box::pin(queue.embed_many(vec!["a".into(), "b".into()]));
    drive_bulk_until(&mut batch, missing("POST /v1/embeddings", "user.old")).await;
    tokio::select! {
        result = batch => assert!(matches!(result, Err(InferenceError::CapabilityUnavailable { .. }))),
        _ = service.0.accept() => panic!("retried a refused automatic load"),
    }
    assert_eq!(queue.stats().counters.retries, 0);
    let token = CancellationToken::new();
    let mut rerank = Box::pin(rank.rerank_cancellable(
        "term",
        vec!["doc".into()],
        None,
        &token,
        super::admission::SearchPolicy::UNBOUND,
    ));
    assert!(futures::poll!(&mut rerank).is_pending());
    missing("POST /v1/rerank", "user.rank").await;
    assert!(matches!(
        rerank.await,
        Err(InferenceError::CapabilityUnavailable { .. })
    ));
    service.embedding("standard").await;
}

#[tokio::test]
async fn admin_denial_of_cold_rerank_does_not_disable_plain_embedding_batches() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let standard = service.embedding("standard").await;
    let model = "bge-reranker-v2-m3-GGUF";
    let config: crate::config::AppConfig =
        toml::from_str(include_str!("../../../../defaults/config/u-forge.toml")).unwrap();
    let rank = service
        .queue_with_options(
            Capability::Reranking,
            model,
            "llamacpp",
            config.models.load_options_for(model),
        )
        .await;
    let job = rank.submit_rerank("query", vec!["doc".into()], None);
    service
        .next("GET /v1/health")
        .await
        .reply(json!({"all_models_loaded":[]}))
        .await;
    // A direct registration needs no admin metadata.
    let load = service.next("POST /v1/load").await;
    assert!(load.inference_key);
    assert_eq!(load.body["model_name"], model);
    assert_eq!(
        load.body["llamacpp_args"],
        "--ubatch-size 2048 --batch-size 2048"
    );
    load.reply_status("403 Forbidden", json!({"error":{
        "message":"Admin authorization is required to change backend arguments or collection manifest sources",
        "type":"invalid_request_error", "code":"admin_required"
    }})).await;
    let result = job.await;
    assert!(
        matches!(result, Err(InferenceError::CapabilityUnavailable { .. })),
        "{result:?}"
    );
    assert_eq!(rank.stats().counters.unavailable, 1);
    assert_eq!(rank.stats().counters.retries, 0);
    drop(rank);

    let queue = InferenceQueueBuilder::new().with_provider(standard).build();
    let mut bulk = Box::pin(queue.embed_many(vec!["a".into(), "b".into()]));
    let batch = drive_bulk_until(&mut bulk, service.next("POST /v1/embeddings")).await;
    assert!(batch.inference_key);
    assert_eq!(batch.body, json!({"model":"standard", "input":["a","b"]}));
    batch
        .reply(json!({"model":"standard", "object":"list", "data":[
        {"index":1,"object":"embedding","embedding":[2.0]},
        {"index":0,"object":"embedding","embedding":[1.0]}
    ], "usage":{"prompt_tokens":2,"total_tokens":2}}))
        .await;
    assert_eq!(bulk.await.unwrap(), vec![vec![1.0], vec![2.0]]);
}

#[tokio::test]
async fn missing_registration_retires_the_load_without_fencing_other_work_or_retrying() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let rank = service
        .queue(Capability::Reranking, "user.rank", "llamacpp")
        .await;
    let refuse = async |model: &str, status: &str, code: &str, message: &str| {
        service
            .next("GET /v1/health")
            .await
            .reply(json!({"all_models_loaded":[]}))
            .await;
        let load = service.next("POST /v1/load").await;
        assert_eq!(load.body["model_name"], model);
        load.reply_status(
            status,
            json!({"error":{
                "message":message, "param":"model",
                "type":code, "code":code, "requested_model":model
            }}),
        )
        .await;
    };
    let refusals = [
        (
            "409 Conflict",
            "slots_pinned_error",
            "All loaded models are pinned",
        ),
        (
            "409 Conflict",
            "router_residency_conflict",
            "Routing residency conflict: NPU occupied",
        ),
        (
            "400 Bad Request",
            "model_load_refused",
            "Model load refused: unsupported GGUF type",
        ),
        (
            "404 Not Found",
            "model_not_supported",
            "Model 'user.rank' is not available on this system.",
        ),
        (
            "404 Not Found",
            "model_not_found",
            "Model 'user.rank' was not found.",
        ),
    ];
    for (status, code, message) in refusals {
        let job = rank.submit_rerank("query", vec!["doc".into()], None);
        refuse("user.rank", status, code, message).await;
        assert!(matches!(
            job.await,
            Err(InferenceError::CapabilityUnavailable { .. })
        ));
    }
    assert_eq!(rank.stats().counters.unavailable, refusals.len() as u64);

    // A replacement standard queue must actually dispatch a healthy batch.
    service.1.lock().insert(
        "/v1/models/user.standard".into(),
        model_fixture::row("standard", "flm", "embeddings", "weights"),
    );
    let mut build = Box::pin(service.queue(Capability::Embedding, "user.standard", "flm"));
    assert!(futures::poll!(&mut build).is_pending());
    service
        .next("GET /v1/health")
        .await
        .reply(json!({"all_models_loaded":[]}))
        .await;
    service
        .next("POST /v1/load")
        .await
        .selected_load(&service, "user.standard", "standard", "flm", "weights")
        .await;
    service
        .next("POST /v1/embeddings")
        .await
        .vector("user.standard", 1.0)
        .await;
    let queue = build.await;
    let mut batch = Box::pin(queue.embed_many(vec!["tail".into()]));
    drive_bulk_until(&mut batch, service.next("GET /v1/health"))
        .await
        .reply(json!({"all_models_loaded":[{
            "model_name":"user.standard", "checkpoint":"weights", "device":"npu",
            "recipe":"flm", "recipe_options":{"ctx_size":2048}
        }]}))
        .await;
    service
        .next("POST /v1/embeddings")
        .await
        .vector("user.standard", 2.0)
        .await;
    assert_eq!(batch.await.unwrap(), vec![vec![2.0]]);

    // Unlike rerank, bulk normally retries provider failures. Removing
    // this registration must not schedule a retry or singleton fallback.
    let mut removed = Box::pin(queue.embed_many(vec!["first".into(), "second".into()]));
    drive_bulk_until(
        &mut removed,
        refuse(
            "user.standard",
            "404 Not Found",
            "model_not_found",
            "Model 'user.standard' was not found.",
        ),
    )
    .await;
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(2), removed)
            .await
            .unwrap(),
        Err(InferenceError::CapabilityUnavailable { .. })
    ));
    assert_eq!(queue.stats().counters.retries, 0);
    assert_eq!(queue.stats().counters.unavailable, 1);
    assert!(futures::poll!(Box::pin(service.0.accept())).is_pending());
}

#[tokio::test]
async fn verified_alias_correlates_explicit_and_automatic_loads_without_changing_requests() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let rank = service
        .queue(Capability::Reranking, "rank", "llamacpp")
        .await;
    let denied = json!({"error":{
        "message":"All loaded models are pinned", "param":"model", "requested_model":"user.Ranker",
        "type":"slots_pinned_error", "code":"slots_pinned_error"
    }});
    let resolve = async |models: Value| {
        let job = rank.submit_rerank("term", vec!["doc".into()], None);
        service
            .next("GET /v1/health")
            .await
            .reply(json!({"all_models_loaded":models}))
            .await;
        service.alias("rank", "Ranker", "llamacpp", "weights");
        service.registration("user.Ranker", "Ranker", "huggingface");
        job
    };

    let explicit = resolve(json!([])).await;
    let load = service.next("POST /v1/load").await;
    assert_eq!(load.body["model_name"], "rank");
    load.reply_status("409 Conflict", denied.clone()).await;
    assert!(matches!(
        explicit.await,
        Err(InferenceError::CapabilityUnavailable { .. })
    ));

    let automatic = resolve(json!([])).await;
    service
        .next("POST /v1/load")
        .await
        .selected_load(&service, "user.Ranker", "Ranker", "llamacpp", "weights")
        .await;
    let inference = service.next("POST /v1/rerank").await;
    assert_eq!(inference.body["model"], "rank");
    inference.reply_status("409 Conflict", denied).await;
    assert!(matches!(
        automatic.await,
        Err(InferenceError::CapabilityUnavailable { .. })
    ));

    // Reuse the same public health row, not a second cold load.
    let warm = resolve(json!([{
        "model_name":"Ranker", "recipe":"llamacpp", "checkpoint":"weights", "device":"gpu",
        "recipe_options":{"ctx_size":2048,"llamacpp_backend":"vulkan",
            "llamacpp_args":"--threads 6 --ubatch-size 8 --batch-size 128"}
    }]))
    .await;
    let inference = service.next("POST /v1/rerank").await;
    assert_eq!(inference.body["model"], "rank");
    inference
        .reply(json!({"results":[{"index":0,"relevance_score":0.75}]}))
        .await;
    assert_eq!(warm.await.unwrap()[0].score, 0.75);
    assert_eq!(rank.stats().counters.unavailable, 2);
    assert_eq!(rank.stats().counters.succeeded, 1);
}

#[tokio::test]
async fn qualified_alias_uses_the_exact_registration_and_its_public_health_row() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let rank = service
        .queue(Capability::Reranking, "rank", "llamacpp")
        .await;
    let bare = "bge-reranker-v2-m3-GGUF";
    // A shadowed import keeps its qualification in health and on the wire.
    // Only a winning built-in is addressable by alias.
    let builtin = format!("builtin.{bare}");
    let extra = format!("extra.{bare}");
    let user = format!("user.{bare}");
    for (target, public, wire, source) in [
        (&builtin, bare, bare, "huggingface"),
        (&extra, bare, extra.as_str(), "extra_models_dir"),
        (&extra, extra.as_str(), extra.as_str(), "extra_models_dir"),
        (&user, bare, user.as_str(), "huggingface"),
    ] {
        for warm in [false, true] {
            let job = rank.submit_rerank("term", vec!["doc".into()], None);
            let models = if warm {
                json!([{
                    "model_name":public, "recipe":"llamacpp", "checkpoint":"weights", "device":"gpu",
                    "recipe_options":{"ctx_size":2048,"llamacpp_backend":"vulkan",
                        "llamacpp_args":"--threads 6 --ubatch-size 8 --batch-size 128"}
                }])
            } else {
                json!([])
            };
            service
                .next("GET /v1/health")
                .await
                .reply(json!({"all_models_loaded":models}))
                .await;
            service.alias("rank", target, "llamacpp", "weights");
            service.registration(target, public, source);
            if !warm {
                let load = service.next("POST /v1/load").await;
                assert_eq!(load.body["model_name"], "rank");
                load.selected_load(&service, wire, public, "llamacpp", "weights")
                    .await;
            }
            let request = service.next("POST /v1/rerank").await;
            assert_eq!(request.body["model"], "rank");
            if warm {
                request.pinned(wire).await;
                assert!(matches!(
                    job.await,
                    Err(InferenceError::CapabilityUnavailable { .. })
                ));
            } else {
                request
                    .reply(json!({"results":[{"index":0,"relevance_score":0.75}]}))
                    .await;
                assert_eq!(job.await.unwrap()[0].score, 0.75);
            }
            service.unrelated_batch().await;
        }
    }
}

#[tokio::test]
async fn direct_embedding_rejects_shadowed_builtin_alias_before_load_or_probe() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    // The alias listing checks the downloaded import at the bare name, not
    // the qualified built-in. Its answer stays true in both cases.
    for downloaded in [true, false] {
        let service = Service::new().await;
        let url = format!("http://{}/v1", service.0.local_addr().unwrap());
        let options = ModelLoadOptions::default();
        let mut build = Box::pin(crate::LemonadeProvider::new_with_load(
            &url,
            "embed",
            &options,
            &[],
        ));
        assert!(futures::poll!(&mut build).is_pending());
        let target = "builtin.nomic-embed-text-v1-GGUF";
        service.alias(
            "embed",
            target,
            "llamacpp",
            "nomic-ai/nomic-embed-text-v1-GGUF:Q8_0",
        );
        // The import /models/embeddings/nomic-embed-text-v1-GGUF.gguf owns the
        // bare id. The built-in's public id therefore retains its prefix.
        service
            .next(&format!("GET /v1/models/{target}"))
            .await
            .reply(json!({
                "id":target, "labels":["embeddings"], "recipe":"llamacpp", "downloaded":downloaded, "source":"huggingface",
                "checkpoint":"nomic-ai/nomic-embed-text-v1-GGUF:Q8_0"
            }))
            .await;
        tokio::select! {
            result = build => assert!(matches!(
                result.err().unwrap().downcast_ref::<InferenceError>(),
                Some(InferenceError::CapabilityUnavailable { .. })
            )),
            _ = service.0.accept() => panic!("unexpected dispatch after ambiguous alias lookup"),
        }
        service.unrelated_batch().await;
    }
}

#[tokio::test]
async fn selected_rerank_rejects_shadowed_builtin_alias_before_reuse_or_load() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let rank = service
        .queue(Capability::Reranking, "rank", "llamacpp")
        .await;
    let target = "builtin.bge-reranker-v2-m3-GGUF";
    for warm in [false, true] {
        let job = rank.submit_rerank("term", vec!["doc".into()], None);
        let mut models = vec![json!({
            "model_name":"bge-reranker-v2-m3-GGUF", "recipe":"llamacpp",
            "checkpoint":"/models/reranking/bge-reranker-v2-m3-GGUF.gguf"
        })];
        if warm {
            models.push(json!({
                "model_name":target, "recipe":"llamacpp", "checkpoint":"weights", "device":"gpu",
                "recipe_options":{"ctx_size":2048,"llamacpp_backend":"vulkan",
                    "llamacpp_args":"--threads 6 --ubatch-size 8 --batch-size 128"}
            }));
        }
        service
            .next("GET /v1/health")
            .await
            .reply(json!({"all_models_loaded":models}))
            .await;
        service.alias("rank", target, "llamacpp", "weights");
        service
            .next(&format!("GET /v1/models/{target}"))
            .await
            .reply(model_fixture::row(
                target,
                "llamacpp",
                "reranking",
                "weights",
            ))
            .await;
        tokio::select! {
            result = job => assert!(matches!(result, Err(InferenceError::CapabilityUnavailable { .. }))),
            _ = service.0.accept() => panic!("unexpected load or rerank (warm={warm})"),
        }
        service.unrelated_batch().await;
    }
}

#[tokio::test]
async fn selected_embedding_does_not_follow_alias_to_another_recipe() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let selected = SelectedModel {
        model_id: "embed".into(),
        recipe: "llamacpp".into(),
        backend: Some("cpu".into()),
        checkpoint: "weights".into(),
        quality_tier: QualityTier::Standard,
        load_opts: ModelLoadOptions {
            ctx_size: Some(2048),
            ..Default::default()
        },
        tool_capable: false,
        reasoning_capable: false,
        max_context_window: None,
        diagnostics: Vec::new(),
    };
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
            .reply(json!({"all_models_loaded":[]}))
            .await;
        service.alias("embed", "user.Embed", "flm", "weights");
        service
            .next("GET /v1/models/user.Embed")
            .await
            .reply(json!({
                "id":"Embed","labels":["embeddings"],"recipe":"flm","checkpoint":"weights","downloaded":true
            }))
            .await;
    });
    assert!(matches!(
        result.err().unwrap().downcast_ref::<InferenceError>(),
        Some(InferenceError::CapabilityUnavailable { .. })
    ));
    service.unrelated_batch().await;
}

#[tokio::test]
async fn direct_embedding_alias_correlates_load_probe_and_later_automatic_refusal() {
    direct_alias_round_trip(
        "nomic-embed-text-v1-GGUF",
        "llamacpp",
        "builtin",
        "nomic-embed-text-v1-GGUF",
        "nomic-ai/nomic-embed-text-v1-GGUF:Q8_0",
    )
    .await;
}

#[tokio::test]
async fn direct_alias_flm_load_and_automatic_refusal_settle() {
    direct_alias_round_trip(
        "embed-gemma-300m-FLM",
        "flm",
        "builtin",
        "embed-gemma-300m-FLM",
        "embed-gemma:300m",
    )
    .await;
}

#[tokio::test]
async fn direct_alias_import_load_and_automatic_refusal_settle() {
    direct_alias_round_trip(
        "LocalEmbed",
        "llamacpp",
        "extra",
        "extra.LocalEmbed",
        "/models/embeddings/LocalEmbed.gguf",
    )
    .await;
}

async fn direct_alias_round_trip(
    target: &str,
    recipe: &str,
    source: &str,
    wire: &str,
    checkpoint: &str,
) {
    use crate::{EmbeddingProvider, LemonadeProvider};
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let url = format!("http://{}/v1", service.0.local_addr().unwrap());
    let metadata = |alias: &str| {
        service.alias(alias, target, recipe, checkpoint);
        service.bare_registration(target, source, recipe, checkpoint);
    };
    // Reproduce the cold loads, then force the suffix to disagree with the
    // target in both directions, with options that affect the request.
    let options = ModelLoadOptions {
        ctx_size: Some(2048),
        llamacpp_backend: Some("cpu".into()),
        llamacpp_args: Some("--threads 4".into()),
        ..Default::default()
    };
    let (alias, expected) = if recipe == "flm" {
        ("embed", json!({"model_name":"embed", "ctx_size":2048}))
    } else {
        (
            "embed-FLM",
            json!({"model_name":"embed-FLM","ctx_size":2048,
            "llamacpp_backend":"cpu","llamacpp_args":"--threads 4 --ubatch-size 2048"}),
        )
    };
    for (name, opts, payload) in [
        (
            "embed",
            ModelLoadOptions::default(),
            json!({"model_name":"embed"}),
        ),
        (alias, options, expected),
    ] {
        let infer = async {
            let provider = LemonadeProvider::new_with_load(&url, name, &opts, &[])
                .await
                .unwrap();
            assert_eq!(provider.dimensions().unwrap(), 1);
            assert_eq!(
                provider.embed_batch(vec!["tail".into()]).await.unwrap(),
                vec![vec![1.0]]
            );
        };
        let serve = async {
            metadata(name);
            for text in ["dimension probe", "tail"] {
                let load = service.next("POST /v1/load").await;
                assert_eq!(load.body, payload);
                load.reply(json!({
                    "status":"success", "model_name":wire, "recipe":recipe, "checkpoint":checkpoint
                }))
                .await;
                let request = service.next("POST /v1/embeddings").await;
                assert_eq!(request.body, json!({"model":name,"input":[text]}));
                request.vector(wire, 1.0).await;
            }
        };
        tokio::join!(infer, serve);
        service.unrelated_batch().await;
    }

    metadata("embed");
    let (failed, ()) = tokio::join!(LemonadeProvider::new(&url, "embed"), async {
        let probe = service.next("POST /v1/embeddings").await;
        assert_eq!(probe.body["model"], "embed");
        probe.pinned(wire).await;
    });
    assert!(matches!(
        failed.err().unwrap().downcast_ref::<InferenceError>(),
        Some(InferenceError::CapabilityUnavailable { .. })
    ));
    service.unrelated_batch().await;

    let (provider, ()) = tokio::join!(LemonadeProvider::new(&url, "embed"), async {
        service
            .next("POST /v1/embeddings")
            .await
            .vector(wire, 1.0)
            .await;
    });
    let provider = provider.unwrap();
    let (failed, ()) = tokio::join!(provider.embed_batch(vec!["next".into()]), async {
        service.next("POST /v1/embeddings").await.pinned(wire).await;
    });
    assert!(matches!(
        failed.unwrap_err().downcast_ref::<InferenceError>(),
        Some(InferenceError::CapabilityUnavailable { .. })
    ));
    service.unrelated_batch().await;
}

#[tokio::test]
async fn shadowed_embedding_alias_uses_the_requested_registration() {
    use crate::{EmbeddingProvider, LemonadeProvider};
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let url = format!("http://{}/v1", service.0.local_addr().unwrap());
    let options = ModelLoadOptions {
        llamacpp_backend: Some("cpu".into()),
        llamacpp_args: Some("--threads 4".into()),
        ..Default::default()
    };
    // The same alias is still listed after a new model appears. Exercise
    // every local source, including disagreement with the alias and suffix.
    for (name, source, recipe, checkpoint, opts, payload) in [
        (
            "embed",
            "extra",
            "llamacpp",
            "/models/embeddings/embed.gguf",
            ModelLoadOptions::default(),
            json!({"model_name":"embed"}),
        ),
        (
            "embed-FLM",
            "user",
            "llamacpp",
            "org/embed:Q8_0",
            options.clone(),
            json!({"model_name":"embed-FLM","llamacpp_backend":"cpu","llamacpp_args":"--threads 4"}),
        ),
        (
            "embed-gemma-300m-FLM",
            "builtin",
            "flm",
            "embed-gemma:300m",
            options,
            json!({"model_name":"embed-gemma-300m-FLM"}),
        ),
    ] {
        let infer = async {
            let provider = LemonadeProvider::new_with_load(&url, name, &opts, &[])
                .await
                .unwrap();
            assert_eq!(provider.dimensions().unwrap(), 1);
            assert_eq!(
                provider.embed_batch(vec!["tail".into()]).await.unwrap(),
                vec![vec![1.0]]
            );
        };
        let serve = async {
            service.alias(name, "nomic-embed-text-v1-GGUF", recipe, checkpoint);
            service.bare_registration(name, source, recipe, checkpoint);
            // Neither the cache key nor the stale alias target belongs on
            // either POST, including subsequent batches.
            for text in ["dimension probe", "tail"] {
                let load = service.next("POST /v1/load").await;
                assert_eq!(load.body, payload);
                load.reply(json!({
                    "status":"success","model_name":name,"recipe":recipe,"checkpoint":checkpoint
                }))
                .await;
                let probe = service.next("POST /v1/embeddings").await;
                assert_eq!(probe.body, json!({"model":name,"input":[text]}));
                probe.vector(name, 1.0).await;
            }
        };
        tokio::join!(infer, serve);
        service.unrelated_batch().await;
    }
}

#[tokio::test]
async fn exact_direct_loads_need_no_alias_round_trip_per_batch() {
    use crate::{EmbeddingProvider, LemonadeProvider};
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let infer = async {
        let provider = LemonadeProvider::from_connection_with_load(
            service.connection(),
            "standard",
            &Default::default(),
            &[],
        )
        .await
        .unwrap();
        for _ in 0..2 {
            assert_eq!(
                provider.embed_batch(vec!["tail".into()]).await.unwrap(),
                vec![vec![1.0]]
            );
        }
    };
    let serve = async {
        for text in ["dimension probe", "tail", "tail"] {
            service
                .next("POST /v1/load")
                .await
                .loaded("standard", "llamacpp")
                .await;
            let request = service.next("POST /v1/embeddings").await;
            assert_eq!(request.body["input"], json!([text]));
            request.vector("standard", 1.0).await;
        }
    };
    tokio::join!(infer, serve);
}

#[tokio::test]
async fn direct_rerank_alias_correlates_explicit_and_automatic_activation() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let rank =
        crate::lemonade::LemonadeRerankProvider::from_connection(service.connection(), "rank");
    let resolve = async || {
        service.alias("rank", "Ranker", "llamacpp", "weights");
        service.registration("user.Ranker", "Ranker", "huggingface");
    };
    let opts = ModelLoadOptions::default();
    let (loaded, ()) = tokio::join!(rank.load(&opts, &[]), async {
        resolve().await;
        let request = service.next("POST /v1/load").await;
        assert_eq!(request.body["model_name"], "rank");
        request.loaded("user.Ranker", "llamacpp").await;
    });
    loaded.unwrap();
    service.unrelated_batch().await;
    let (refused, ()) = tokio::join!(rank.load(&opts, &[]), async {
        resolve().await;
        service
            .next("POST /v1/load")
            .await
            .pinned("user.Ranker")
            .await;
    });
    assert!(matches!(
        refused.unwrap_err().downcast_ref::<InferenceError>(),
        Some(InferenceError::CapabilityUnavailable { .. })
    ));
    service.unrelated_batch().await;
    let (refused, ()) = tokio::join!(rank.rerank("term", vec!["doc".into()], None), async {
        let request = service.next("POST /v1/rerank").await;
        assert_eq!(request.body["model"], "rank");
        request.pinned("user.Ranker").await;
        resolve().await;
    });
    assert!(matches!(
        refused.unwrap_err().downcast_ref::<InferenceError>(),
        Some(InferenceError::CapabilityUnavailable { .. })
    ));
    service.unrelated_batch().await;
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
            load.selected_load(&service, "rank", "rank", "llamacpp", "weights")
                .await;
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
