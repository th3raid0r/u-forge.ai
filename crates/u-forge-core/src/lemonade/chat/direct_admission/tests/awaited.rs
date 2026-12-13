//! Source proof, not a mock turn scheduler: real HTTP parsers, owned drain,
//! shared admission, admitted bulk submission and SQLite FTS/ANN. Only the
//! router/backend replies and process attestation are fixtures.

use super::*;
use crate::{
    ChunkType, KnowledgeGraph, ObjectBuilder,
    ai::embeddings::EmbeddingProvider,
    config::StorageConfig,
    lemonade::{embedding::admitted::AdmittedEmbedding, serving_admission::SHARED_OWNER_TEST},
    queue::{InferenceQueue, InferenceQueueBuilder},
    search::{SearchCaller, SearchResponse, SearchStageStatus},
};
use tokio::sync::oneshot;

struct GraphFixture {
    _dir: tempfile::TempDir,
    graph: Arc<KnowledgeGraph>,
    standard: AdmittedEmbedding,
    queue: InferenceQueue,
}

impl GraphFixture {
    fn new(route: &StagedDirectChat) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let graph = Arc::new(
            KnowledgeGraph::with_storage_config(&StorageConfig {
                db_path: dir.path().into(),
                embedding_dimensions: 1,
                ..Default::default()
            })
            .unwrap(),
        );
        let node = ObjectBuilder::location("Port".into())
            .add_to_graph(&graph)
            .unwrap();
        graph
            .add_text_chunk(node, "Coral reef".into(), ChunkType::UserNote)
            .unwrap();
        let standard = AdmittedEmbedding::fixture(
            route.runtime.connection().clone(),
            route.serving.clone(),
            "embed",
        );
        let chunk = graph.get_unembedded_chunks().unwrap()[0].id;
        graph
            .upsert_chunk_embedding(&standard.embedding_space().unwrap(), chunk, &[1.0])
            .unwrap();
        let queue =
            InferenceQueueBuilder::admitted_embedding_lane("standard".into(), 1, standard.clone());
        Self {
            _dir: dir,
            graph,
            standard,
            queue,
        }
    }

    fn bulk(&self) -> JoinHandle<InferenceResult<Vec<Vec<f32>>>> {
        let queue = self.queue.clone();
        tokio::spawn(async move {
            queue
                .embed_bulk_with_cancellation(["bulk".into()].into_iter(), CancellationToken::new())
                .await
        })
    }

    fn start(
        &self,
        route: &StagedDirectChat,
    ) -> (ChatRunHandle, oneshot::Receiver<SearchResponse>) {
        route.start_search_proof(self.graph.clone(), Some(self.standard.clone()))
    }
}

async fn start_turn(http: &Http) -> Request {
    http.health(Some("chat")).await;
    let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
    stream.start_sse().await;
    stream.chunk(DELTA).await;
    stream
}

async fn send_terminal(stream: &mut Request) {
    stream.chunk(FINISH).await;
    stream.chunk(DONE).await;
    stream.end_sse().await;
}

async fn residency(http: &Http, embed: bool) {
    let mut request = http.next("GET /v1/health HTTP/1.1").await;
    let mut health = health(Some("chat"));
    if embed {
        health["all_models_loaded"]
            .as_array_mut()
            .unwrap()
            .push(json!({"model_name":"embed", "type":"embedding"}));
    }
    request.json(health).await;
}

async fn embedding(http: &Http, input: &str) -> Request {
    let request = http.next("POST /v1/embeddings HTTP/1.1").await;
    assert!(
        request
            .headers
            .contains("authorization: bearer inference-fixture\r\n")
    );
    assert_eq!(request.body["model"], "embed");
    assert_eq!(request.body["input"], json!([input]));
    request
}

async fn vector(mut request: Request) {
    request.json(json!({"model":"embed", "object":"list", "data":[{"index":0,"object":"embedding","embedding":[1.0]}], "usage":{"total_tokens":0,"prompt_tokens":0}})).await;
}

#[tokio::test]
async fn acknowledged_turn_lends_to_real_search_ahead_of_its_blocked_bulk() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let http = Http::new().await;
    let route = http.route(http.runtime(), "chat");
    let fixture = GraphFixture::new(&route);
    let (mut run, mut search) = fixture.start(&route);
    let mut first = start_turn(&http).await;
    let bulk = fixture.bulk();
    http.contender_waiting().await;
    first.chunk(FINISH).await;
    first.chunk(DONE).await;
    assert_eq!(
        run.events.recv().await,
        Some(ChatEvent::TextDelta("hi".into()))
    );
    http.contender_waiting().await;
    assert!(
        poll!(&mut search).is_pending(),
        "a choice and [DONE] without final HTTP framing are not an acknowledgement"
    );
    first.end_sse().await;
    residency(&http, true).await;
    let query = embedding(&http, "reef").await;
    let picker_token = CancellationToken::new();
    let mut picker = Box::pin(route.runtime.lock_direct_profile(&picker_token));
    assert!(
        poll!(picker.as_mut()).is_pending(),
        "profile guard must span the tool"
    );
    http.contender_waiting().await;
    assert!(poll!(&mut search).is_pending());
    vector(query).await;
    // The second health is the mandatory resume check, not proof of idle.
    let mut resume = http.next("GET /v1/health HTTP/1.1").await;
    http.contender_waiting().await;
    assert!(poll!(&mut search).is_pending());
    resume.json(health(Some("chat"))).await;
    let result = search.await.unwrap();
    assert_eq!(result.results[0].sources.label(), "[FTS+SEM]");
    assert_eq!(
        result.outcomes.standard_semantic.status,
        SearchStageStatus::Applied
    );
    let mut second = http.next("POST /v1/chat/completions HTTP/1.1").await;
    assert_eq!(second.body["messages"][0]["content"], "Port");
    second.start_sse().await;
    send_terminal(&mut second).await;
    assert!(run.completion.await.is_ok());
    vector(embedding(&http, "bulk").await).await;
    assert_eq!(bulk.await.unwrap().unwrap(), vec![vec![1.0]]);
}

#[tokio::test]
async fn one_slot_degrades_to_fts_and_changed_profile_prevents_resume() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    for changed in [false, true] {
        let http = Http::new().await;
        let route = http.route(http.runtime(), "chat");
        let fixture = GraphFixture::new(&route);
        let (run, search) = fixture.start(&route);
        let mut turn = start_turn(&http).await;
        let bulk = fixture.bulk();
        http.contender_waiting().await;
        send_terminal(&mut turn).await;
        residency(&http, false).await;
        // No /load, /unload, semantic POST, or waiting behind bulk when
        // the chat model is the only resident model on this fixture.
        http.health(Some(if changed { "different" } else { "chat" }))
            .await;
        if changed {
            assert!(
                matches!(run.completion.await, Err(ChatRunError::Provider(error)) if error.contains("profile changed"))
            );
            assert!(search.await.is_err());
        } else {
            let result = search.await.unwrap();
            assert_eq!(result.results[0].sources.label(), "[FTS]");
            assert_eq!(
                result.outcomes.standard_semantic.status,
                SearchStageStatus::Unavailable
            );
            let mut second = http.next("POST /v1/chat/completions HTTP/1.1").await;
            second.start_sse().await;
            send_terminal(&mut second).await;
            assert!(run.completion.await.is_ok());
        }
        vector(embedding(&http, "bulk").await).await;
        assert!(bulk.await.unwrap().is_ok());
    }
}

#[tokio::test]
async fn cancel_or_drop_during_awaited_query_drains_child_before_releasing_bulk() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    for disconnect in [false, true] {
        let http = Http::new().await;
        let route = http.route(http.runtime(), "chat");
        let fixture = GraphFixture::new(&route);
        let (run, search) = fixture.start(&route);
        let mut turn = start_turn(&http).await;
        send_terminal(&mut turn).await;
        residency(&http, true).await;
        let query = embedding(&http, "reef").await;
        let bulk = fixture.bulk();
        http.contender_waiting().await;
        if disconnect {
            drop(run.events);
        } else {
            run.cancellation.cancel();
        }
        assert!(run.completion.await.is_err());
        http.contender_waiting().await;
        vector(query).await;
        // The next wire request belongs to the waiting bulk, never to the
        // cancelled parent (including a late tool-result resume).
        vector(embedding(&http, "bulk").await).await;
        assert!(bulk.await.unwrap().is_ok());
        assert!(search.await.is_err());
    }
}

#[tokio::test]
async fn uncertain_child_cannot_resume_even_with_keyword_results() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let http = Http::new().await;
    let route = http.route(http.runtime(), "chat");
    let fixture = GraphFixture::new(&route);
    let (run, search) = fixture.start(&route);
    let mut first = start_turn(&http).await;
    send_terminal(&mut first).await;
    residency(&http, true).await;
    let mut query = embedding(&http, "reef").await;
    let bulk = fixture.bulk();
    http.contender_waiting().await;
    query
        .json_status("503 Service Unavailable", json!({"error":"uncorrelated"}))
        .await;
    assert!(
        matches!(run.completion.await, Err(ChatRunError::Provider(error)) if error.contains("quiescent"))
    );
    assert!(search.await.is_err());
    assert!(matches!(
        bulk.await.unwrap(),
        Err(InferenceError::FabricUncertain)
    ));
    assert_eq!(fixture.graph.get_stats().unwrap().embedded_count, 1);
    assert!(poll!(Box::pin(http.listener.accept())).is_pending());
}

#[tokio::test]
async fn unrelated_stream_excludes_search_and_truncated_terminal_cannot_lend() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let http = Http::new().await;
    let route = http.route(http.runtime(), "chat");
    let fixture = GraphFixture::new(&route);
    let mut unrelated = chat(&route, None);
    let mut live = start_turn(&http).await;
    assert_eq!(
        unrelated.events.recv().await,
        Some(ChatEvent::TextDelta("hi".into()))
    );
    // A second proof run uses a distinct profile lock and cannot join or
    // borrow the active stream, even with a real graph query ready to go.
    let (run, search) = fixture.start(&http.route(http.runtime(), "chat"));
    http.contender_waiting().await;
    for caller in [SearchCaller::Unbound, SearchCaller::User] {
        assert!(matches!(
            fixture
                .queue
                .submit_search_embedding("reef", CancellationToken::new(), caller)
                .await,
            Err(InferenceError::FabricBusy
                | InferenceError::TimedOut {
                    class: TimeoutClass::QueueWait
                }),
        ));
    }
    let bulk = fixture.bulk();
    http.contender_waiting().await;
    live.chunk(FINISH).await;
    live.chunk(DONE).await;
    drop(live); // No terminating chunk: not an acknowledged response.
    assert!(unrelated.completion.await.is_err());
    assert!(
        matches!(run.completion.await, Err(ChatRunError::Provider(error)) if error.contains("quiescent"))
    );
    assert!(search.await.is_err());
    assert!(matches!(
        bulk.await.unwrap(),
        Err(InferenceError::FabricUncertain)
    ));
    assert!(poll!(Box::pin(http.listener.accept())).is_pending());
}
