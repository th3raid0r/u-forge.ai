//! No direct calls to the second provider: the producer must discover,
//! activate, admit and join both jobs before the graph may publish.
use super::*;
use crate::{
    ChunkType, EmbeddingTarget, KnowledgeGraph, ObjectBuilder,
    ingest::embed_all_chunks_with_cancellation, lemonade::BuiltProvider,
};

const CPU: &str = "user.gemma-cpu";
const GPU: &str = "user.gemma-gpu";
const POST: &str = "POST /v1/embeddings";

async fn queue(
    service: &Service,
    other: &SelectedModel,
    probe: Option<Arc<dyn PlacementProbe>>,
    slots: usize,
) -> InferenceQueue {
    let mut connection = (*service.connection()).clone();
    if let Some(probe) = probe {
        connection = connection.with_placement_probe(probe);
    }
    let mut rows = Vec::new();
    let primary = build(
        service,
        Arc::new(connection),
        &candidate(CPU, Some("cpu")),
        &mut rows,
        None,
    )
    .await;
    service.bare_registration(
        other.model_id.trim_start_matches("user."),
        "user",
        &other.recipe,
        &other.checkpoint,
    );
    if slots > 1 {
        rows.push(resident(other));
    }
    let mut live = health(&rows);
    live["max_models"]["embedding"] = json!(slots);
    service.1.lock().insert("/v1/health".into(), live);
    with_companion(primary, other)
}

fn with_companion(primary: crate::LemonadeProvider, other: &SelectedModel) -> InferenceQueue {
    InferenceQueueBuilder::new()
        .with_provider(BuiltProvider {
            name: CPU.into(),
            capability: Capability::Embedding,
            provider: ProviderSlot::Embedding(Arc::new(primary)),
            weight: 1,
        })
        .with_standard_companion(Some(other.clone()))
        .build()
}

pub(super) async fn cpu_during_stream(service: &Service, primary: crate::LemonadeProvider) {
    let queue = with_companion(primary, &candidate(GPU, Some("vulkan")));
    let mut bulk = Box::pin(queue.embed_many((0..33).map(|i| format!("chunk {i}")).collect()));
    for count in [32, 1] {
        let request = drive_bulk_until(&mut bulk, service.next(POST)).await;
        assert_eq!(request.body["model"], CPU);
        assert_eq!(request.body["input"].as_array().unwrap().len(), count);
        answer(request).await;
    }
    assert_eq!(bulk.await.unwrap(), (0..33).map(vector).collect::<Vec<_>>());
}

fn vector(id: usize) -> Vec<f32> {
    let mut values = vec![0.; 768];
    values[id] = 1.;
    values
}

async fn answer(request: Request) {
    let data = request.body["input"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .rev()
        .map(|(i, text)| {
            let id = text
                .as_str()
                .unwrap()
                .strip_prefix("chunk ")
                .unwrap()
                .parse()
                .unwrap();
            json!({"index":i,"object":"embedding","embedding":vector(id)})
        })
        .collect::<Vec<_>>();
    let model = request.body["model"].clone();
    request
        .reply(json!({"model":model,"object":"list","data":data,
        "usage":{"prompt_tokens":1,"total_tokens":1}}))
        .await;
}

async fn pair(service: &Service, name: &str) -> (Request, Request) {
    let probe = service.next(POST).await;
    assert_eq!(
        probe.body,
        json!({"model":name,"input":["dimension probe"]})
    );
    probe.vector_values(name, vector(0)).await;
    let a = service.next(POST).await;
    let b = service.next(POST).await;
    let (left, right) = if a.body["model"] == CPU {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(left.body["model"], CPU);
    assert_eq!(right.body["model"], name);
    assert_eq!(left.body["input"].as_array().unwrap().len(), 32);
    (left, right)
}

struct Unified;
impl PlacementProbe for Unified {
    fn observe(&self, name: &str, row: &LoadedModelEntry) -> Option<WorkerPlacement> {
        let mut placement = Probe.observe(name, row)?;
        placement.gpu.fill(MemoryFabric::HostRam);
        Some(placement)
    }
}

#[tokio::test]
async fn unproven_pools_never_submit_a_second_job_while_the_first_runs() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let gpu = candidate(GPU, Some("vulkan"));
    let mut incompatible = gpu.clone();
    incompatible.checkpoint = "unrelated".into();
    let dedicated: Option<Arc<dyn PlacementProbe>> = Some(Arc::new(Probe));
    for (probe, slots, other, expect_probe) in [
        (None, 2, &gpu, false),
        (dedicated.clone(), 1, &gpu, false),
        (dedicated, 2, &incompatible, false),
        (Some(Arc::new(Unified)), 2, &gpu, true),
    ] {
        let service = Service::new().await;
        let queue = queue(&service, other, probe, slots).await;
        let mut bulk = Box::pin(queue.embed_many((0..33).map(|i| format!("chunk {i}")).collect()));
        if expect_probe {
            let request = drive_bulk_until(&mut bulk, service.next(POST)).await;
            assert_eq!(
                request.body,
                json!({"model":GPU,"input":["dimension probe"]})
            );
            request.vector_values(GPU, vector(0)).await;
        }
        let first = drive_bulk_until(&mut bulk, service.next(POST)).await;
        assert_eq!(first.body["model"], CPU);
        assert_eq!(queue.stats().counters.submitted, 1);
        answer(first).await;
        let tail = drive_bulk_until(&mut bulk, service.next(POST)).await;
        assert_eq!(tail.body, json!({"model":CPU,"input":["chunk 32"]}));
        answer(tail).await;
        assert_eq!(bulk.await.unwrap(), (0..33).map(vector).collect::<Vec<_>>());
    }
}

#[tokio::test]
async fn losing_a_worker_narrows_the_next_window_without_reload() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let other = candidate(GPU, Some("vulkan"));
    let queue = queue(&service, &other, Some(Arc::new(Probe)), 2).await;
    // One input never probes the alternate.
    let mut tiny = Box::pin(queue.embed_many(vec!["chunk 0".into()]));
    let only = drive_bulk_until(&mut tiny, service.next(POST)).await;
    assert_eq!(only.body, json!({"model":CPU,"input":["chunk 0"]}));
    answer(only).await;
    tiny.await.unwrap();

    let mut bulk = Box::pin(queue.embed_many((0..97).map(|i| format!("chunk {i}")).collect()));
    let (left, right) = drive_bulk_until(&mut bulk, pair(&service, GPU)).await;
    service.1.lock().insert(
        "/v1/health".into(),
        health(&[resident(&candidate(CPU, Some("cpu")))]),
    );
    answer(right).await;
    answer(left).await;
    for (start, end) in [(64, 96), (96, 97)] {
        let next = drive_bulk_until(&mut bulk, service.next(POST)).await;
        let inputs = (start..end)
            .map(|i| format!("chunk {i}"))
            .collect::<Vec<_>>();
        assert_eq!(next.body, json!({"model":CPU,"input":inputs}));
        answer(next).await;
    }
    assert_eq!(bulk.await.unwrap(), (0..97).map(vector).collect::<Vec<_>>());
}

#[tokio::test]
async fn superseding_rechunk_preserves_old_projection_during_pair_drain() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    let service = Service::new().await;
    let queue = queue(
        &service,
        &candidate(GPU, Some("vulkan")),
        Some(Arc::new(Probe)),
        2,
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let node = ObjectBuilder::location("Harbor".into())
        .with_description("reef ".repeat(50_000))
        .add_to_graph(&graph)
        .unwrap();
    let old = graph
        .add_text_chunk(node, "Original beacon".into(), ChunkType::Description)
        .unwrap()[0];
    graph
        .upsert_chunk_embedding(queue.embedding_space().unwrap(), old, &vector(0))
        .unwrap();
    let token = CancellationToken::new();
    let mut bulk = Box::pin(crate::ingest::rechunk_and_embed_with_cancellation(
        &graph,
        &queue,
        None,
        node,
        token.clone(),
    ));
    let (left, right) = drive_bulk_until(&mut bulk, pair(&service, GPU)).await;
    token.supersede();
    assert!(matches!(
        bulk.await.unwrap_err().downcast_ref(),
        Some(InferenceError::Superseded)
    ));
    right.vector_values(GPU, vector(1)).await;
    left.vector_values(CPU, vector(2)).await;
    service.connection().wait_for_serving_drain().await.unwrap();
    assert_eq!(graph.get_stats().unwrap().embedded_count, 1);
    assert_eq!(graph.search_chunks_fts("beacon", 1).unwrap()[0].0, old);
    assert!(graph.search_chunks_fts("reef", 1).unwrap().is_empty());
}

#[derive(Clone, Copy)]
enum End {
    Commit,
    Fail,
    Cancel,
    Supersede,
    Drain,
}

async fn sweep(other: SelectedModel, end: End) {
    let service = Service::new().await;
    let queue = queue(&service, &other, Some(Arc::new(Probe)), 2).await;
    let tmp = tempfile::tempdir().unwrap();
    let graph = KnowledgeGraph::new(tmp.path()).unwrap();
    let node = ObjectBuilder::character("Hardin".into())
        .add_to_graph(&graph)
        .unwrap();
    let ids = (0..35)
        .map(|i| {
            graph
                .add_text_chunk(node, format!("chunk {i}"), ChunkType::UserNote)
                .unwrap()[0]
        })
        .collect::<Vec<_>>();
    let target = EmbeddingTarget::Standard;
    let token = CancellationToken::new();
    let mut bulk = Box::pin(embed_all_chunks_with_cancellation(
        &graph,
        &queue,
        target,
        token.clone(),
    ));
    let (left, right) = drive_bulk_until(&mut bulk, pair(&service, &other.model_id)).await;
    assert_eq!(right.body["input"].as_array().unwrap().len(), 3);
    assert_eq!(queue.stats().counters.started, 2);
    match end {
        End::Commit | End::Drain => {
            if matches!(end, End::Drain) {
                token.drain_bulk();
            }
            answer(right).await;
            while queue.stats().counters.succeeded == 0 {
                tokio::task::yield_now().await;
            }
            assert_eq!(graph.get_stats().unwrap().embedded_count, 0);
            answer(left).await;
            let result = bulk.await;
            if matches!(end, End::Commit) {
                assert_eq!(result.unwrap().stored, ids.len());
                for (i, id) in ids.iter().enumerate() {
                    let hits = graph
                        .search_chunks_semantic(queue.embedding_space().unwrap(), &vector(i), 1)
                        .unwrap();
                    assert_eq!(hits[0].0, *id);
                    assert_eq!(hits[0].2, format!("chunk {i}"));
                }
                assert_eq!(
                    crate::ingest::embed_all_chunks(&graph, &queue, target)
                        .await
                        .unwrap()
                        .total,
                    0
                );
                return;
            }
            assert!(matches!(
                result.unwrap_err().downcast_ref(),
                Some(InferenceError::Superseded)
            ));
        }
        End::Fail | End::Cancel | End::Supersede => {
            let held = match end {
                End::Fail => {
                    right.vector_values("other-registration", vector(0)).await;
                    assert_eq!(bulk.await.unwrap().skipped, ids.len());
                    assert!(!token.is_cancelled());
                    None
                }
                _ => {
                    if matches!(end, End::Cancel) {
                        token.cancel();
                    } else {
                        token.supersede();
                    }
                    let error = bulk.await.unwrap_err();
                    assert_eq!(error.to_string(), token.error().to_string());
                    Some(right)
                }
            };
            // Local cancellation is not proof of physical settlement.
            let connection = service.connection();
            let mut drain = Box::pin(connection.wait_for_serving_drain());
            assert!(futures::poll!(&mut drain).is_pending());
            if let Some(right) = held {
                answer(right).await;
            }
            answer(left).await;
            drain.await.unwrap();
        }
    }
    assert_eq!(graph.get_stats().unwrap().embedded_count, 0);
    assert_eq!(graph.get_unembedded_chunks().unwrap().len(), ids.len());
}

#[tokio::test]
async fn ordinary_sweep_joins_disjoint_reverse_completions_and_fences_publication() {
    let _guard = SHARED_OWNER_TEST.lock().await;
    for end in [
        End::Commit,
        End::Fail,
        End::Cancel,
        End::Supersede,
        End::Drain,
    ] {
        tokio::time::timeout(
            Duration::from_secs(15),
            sweep(candidate(GPU, Some("vulkan")), end),
        )
        .await
        .unwrap();
    }
    tokio::time::timeout(
        Duration::from_secs(15),
        sweep(candidate(FLM, None), End::Commit),
    )
    .await
    .unwrap();
}
