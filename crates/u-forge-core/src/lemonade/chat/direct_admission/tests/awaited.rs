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

type Bulk = JoinHandle<InferenceResult<Vec<Vec<f32>>>>;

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

    fn bulk(&self) -> Bulk {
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

async fn start_tool_turn(http: &Http) -> Request {
    http.health(Some("chat")).await;
    let mut stream = http.next("POST /v1/chat/completions HTTP/1.1").await;
    assert_eq!(stream.body["tools"][0]["function"]["name"], "search_hybrid");
    assert_eq!(stream.body["tool_choice"], "required");
    stream.start_sse().await;
    stream
}

fn tool_choice(delta: Value, finish: Option<&str>) -> String {
    choice_at(0, delta, finish)
}

fn choice_at(index: usize, delta: Value, finish: Option<&str>) -> String {
    // Set the index structurally. The workspace (via GPUI) enables
    // serde_json/preserve_order, unlike the default core-only test build.
    format!(
        "data: {}\n\n",
        json!({
            "id":"chatcmpl-fixture", "object":"chat.completion.chunk", "model":"chat",
            "choices":[{"index":index,"delta":delta,"finish_reason":finish}]
        })
    )
}

fn fragment(id: &str, name: &str, arguments: &str) -> String {
    fragment_at(0, id, name, arguments)
}

fn fragment_at(choice: usize, id: &str, name: &str, arguments: &str) -> String {
    choice_at(
        choice,
        json!({"tool_calls":[{"index":0,"type":"function","id":id,
        "function":{"name":name,"arguments":arguments}}]}),
        None,
    )
}

async fn call_and_done(stream: &mut Request) {
    let first = fragment("call_reef", "search_hybrid", "");
    // Split SSE framing independently from the argument deltas. The child
    // emits a complete identity once, never separate ID/name fragments.
    stream.chunk(&first[..17]).await;
    stream.chunk(&first[17..]).await;
    for arguments in ["{\"que", "ry\":\"coral\"}"] {
        stream
            .chunk(&tool_choice(
                json!({"tool_calls":[{"index":0,"function":{"arguments":arguments}}]}),
                None,
            ))
            .await;
    }
    stream
        .chunk(&tool_choice(json!({}), Some("tool_calls")))
        .await;
    stream.chunk(DONE).await;
}

async fn send_answer(stream: &mut Request) {
    stream.start_sse().await;
    stream
        .chunk(&tool_choice(json!({"content":"Port"}), None))
        .await;
    stream.chunk(&tool_choice(json!({}), Some("stop"))).await;
    stream.chunk(DONE).await;
    stream.end_sse().await;
}

fn assert_continuation(request: &Request, semantic: &str) {
    assert_eq!(request.body["tool_choice"], "none");
    let msgs = request.body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[1]["role"], "assistant");
    assert_eq!(
        msgs[1]["tool_calls"],
        json!([{
            "id":"call_reef", "type":"function",
            "function":{"name":"search_hybrid", "arguments":"{\"query\":\"coral\"}"}
        }])
    );
    assert_eq!(msgs[2]["role"], "tool");
    assert_eq!(msgs[2]["tool_call_id"], "call_reef");
    let result: Value = serde_json::from_str(msgs[2]["content"].as_str().unwrap()).unwrap();
    assert_eq!(result["matches"][0]["name"], "Port");
    assert_eq!(result["matches"][0]["excerpt"], "Coral reef");
    assert_eq!(result["keyword_search"], "applied");
    assert_eq!(result["standard_semantic"], semantic);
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
    let mut first = start_tool_turn(&http).await;
    let bulk = fixture.bulk();
    http.contender_waiting().await;
    call_and_done(&mut first).await;
    // Lemonade may append its own marker if the upstream marker straddled
    // write callbacks. Neither marker ends HTTP framing.
    first.chunk("data: [DO").await;
    first.chunk("NE]\n\n").await;
    tokio::select! {
        biased;
        _ = http.listener.accept() => panic!("search touched HTTP before the final framing"),
        result = fixture.queue.submit_search_embedding("unrelated", CancellationToken::new(), SearchCaller::User) => {
            assert!(matches!(result, Err(InferenceError::TimedOut { class: TimeoutClass::QueueWait })));
        }
    }
    assert!(poll!(&mut search).is_pending());
    first.end_sse().await;
    tokio::select! {
        result = &mut run.completion => panic!("tool call did not reach its awaited search: {result:?}"),
        () = residency(&http, true) => (),
    }
    let query = embedding(&http, "coral").await;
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
    let mut second = http.next("POST /v1/chat/completions HTTP/1.1").await;
    assert_continuation(&second, "applied");
    http.contender_waiting().await;
    send_answer(&mut second).await;
    assert_eq!(
        run.events.recv().await,
        Some(ChatEvent::TextDelta("Port".into()))
    );
    assert!(run.completion.await.is_ok());
    let result = search.await.unwrap();
    assert_eq!(result.results[0].sources.label(), "[FTS+SEM]");
    assert_eq!(
        result.outcomes.standard_semantic.status,
        SearchStageStatus::Applied
    );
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
        let mut turn = start_tool_turn(&http).await;
        let bulk = fixture.bulk();
        http.contender_waiting().await;
        call_and_done(&mut turn).await;
        turn.end_sse().await;
        residency(&http, false).await;
        // No /load, /unload, semantic POST, or waiting behind bulk when
        // the chat model is the only resident model on this fixture. Even
        // the same model with stale effective options must not resume.
        let mut profile = health(Some("chat"));
        if changed {
            profile["all_models_loaded"][0]["recipe_options"]["ctx_size"] = json!(8192);
        }
        http.next("GET /v1/health HTTP/1.1")
            .await
            .json(profile)
            .await;
        if changed {
            assert!(
                matches!(run.completion.await, Err(ChatRunError::Provider(error)) if error.contains("profile changed"))
            );
            assert!(search.await.is_err());
        } else {
            let mut second = http.next("POST /v1/chat/completions HTTP/1.1").await;
            assert_continuation(&second, "unavailable");
            send_answer(&mut second).await;
            assert!(run.completion.await.is_ok());
            let result = search.await.unwrap();
            assert_eq!(result.results[0].sources.label(), "[FTS]");
            assert_eq!(
                result.outcomes.standard_semantic.status,
                SearchStageStatus::Unavailable
            );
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
        let mut turn = start_tool_turn(&http).await;
        call_and_done(&mut turn).await;
        turn.end_sse().await;
        residency(&http, true).await;
        let query = embedding(&http, "coral").await;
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
    let mut first = start_tool_turn(&http).await;
    call_and_done(&mut first).await;
    first.end_sse().await;
    residency(&http, true).await;
    let mut query = embedding(&http, "coral").await;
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
async fn cancelled_tool_turn_drains_without_dispatching_its_search() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let http = Http::new().await;
    let route = http.route(http.runtime(), "chat");
    let fixture = GraphFixture::new(&route);
    let (mut run, search) = fixture.start(&route);
    let mut first = start_tool_turn(&http).await;
    call_and_done(&mut first).await;
    let bulk = fixture.bulk();
    http.contender_waiting().await;
    run.cancellation.cancel();
    assert!(run.completion.await.is_err());
    assert!(run.events.recv().await.is_none());
    http.contender_waiting().await;
    first.end_sse().await;
    // A clean, cancelled tool turn retires the wire attempt, not its logical
    // result. The next request belongs to bulk; no search health or POST.
    vector(embedding(&http, "bulk").await).await;
    assert!(bulk.await.unwrap().is_ok());
    assert!(search.await.is_err());
}

// Fail on *any* accepted connection, including one that closed without a
// request. Identify safe, fixed wire routes without logging auth or payloads.
async fn unexpected_wire(
    http: &Http,
    accepted: std::io::Result<(TcpStream, std::net::SocketAddr)>,
    case: &str,
) -> ! {
    let local = http.listener.local_addr().unwrap();
    let (stream, peer) = accepted.unwrap_or_else(|err| panic!("{case}: accept on {local}: {err}"));
    let mut line = Vec::new();
    let mut socket = BufReader::new(stream.take(256));
    let first_line =
        tokio::time::timeout(Duration::from_secs(1), socket.read_until(b'\n', &mut line)).await;
    let request = match (first_line, line.as_slice()) {
        (Ok(Ok(0)), _) => "EOF before request",
        (Ok(Err(_)), _) => "error reading request line",
        (Err(_), _) => "timeout reading request line",
        (_, b"GET /v1/health HTTP/1.1\r\n") => "health GET",
        (_, b"POST /v1/embeddings HTTP/1.1\r\n") => "embedding POST",
        (_, b"POST /v1/chat/completions HTTP/1.1\r\n") => "chat POST",
        _ => "unrecognized request line",
    };
    panic!("{case}: unexpected connection {peer} -> {local}: {request}");
}

async fn finish_negative_response(response: &mut Request, data: &str, framed: bool) {
    if framed {
        // Write the body and zero chunk together, before the parser can abort.
        response
            .stream
            .write_all(format!("{:x}\r\n{data}\r\n0\r\n\r\n", data.len()).as_bytes())
            .await
            .unwrap();
    } else {
        response.chunk(data).await;
    }
    response.stream.shutdown().await.unwrap();
}

async fn assert_no_wire(http: &Http, case: &str) {
    if let std::task::Poll::Ready(accepted) = poll!(Box::pin(http.listener.accept())) {
        unexpected_wire(http, accepted, case).await;
    }
}

async fn assert_rejected_turn(
    http: &Http,
    mut run: ChatRunHandle,
    search: oneshot::Receiver<SearchResponse>,
    mut bulk: Bulk,
    case: &str,
    diagnostic: &str,
    trusted: bool,
) {
    if trusted {
        // The first request after a clean rejection must belong to the exact
        // queued bulk job: no tool health, semantic POST or chat continuation.
        let request = tokio::select! {
            result = &mut bulk => panic!("{case}: bulk ended without its wire request: {result:?}"),
            request = embedding(http, "bulk") => request,
        };
        vector(request).await;
    }
    let (result, events, search, bulk) = tokio::select! {
        biased;
        accepted = http.listener.accept() => unexpected_wire(http, accepted, case).await,
        result = tokio::time::timeout(WATCHDOG, async {
            tokio::join!(&mut run.completion, run.events.recv(), search, bulk)
        }) => result.unwrap_or_else(|_| panic!("{case}: chat and contender did not settle")),
    };
    assert!(
        matches!(&result, Err(ChatRunError::Provider(error)) if error.contains(diagnostic)),
        "{case}: {result:?}"
    );
    assert!(events.is_none(), "{case}");
    assert!(search.is_err(), "{case}");
    let bulk = bulk.unwrap();
    if trusted {
        assert_eq!(bulk.unwrap(), vec![vec![1.0]], "{case}");
    } else {
        assert!(
            matches!(bulk, Err(InferenceError::FabricUncertain)),
            "{case}"
        );
    }
    assert_no_wire(http, case).await;
}

#[tokio::test]
async fn unsafe_tool_turn_frames_fence_before_any_search_or_continuation() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let args = r#"{"query":"coral"}"#;
    let valid = fragment("call_valid", "search_hybrid", args);
    let finish = tool_choice(json!({}), Some("tool_calls"));
    let extra = tool_choice(json!({"content":"late"}), None);
    let cases = [
        (
            "empty ID",
            format!("{}{finish}{DONE}", fragment("", "search_hybrid", args)),
            true,
            "missing native tool call ID",
        ),
        (
            "invalid ID",
            format!(
                "{}{finish}{DONE}",
                fragment("bad id", "search_hybrid", args)
            ),
            true,
            "invalid native tool call ID",
        ),
        (
            "oversized ID",
            format!(
                "{}{finish}{DONE}",
                fragment(&"a".repeat(65), "search_hybrid", args)
            ),
            true,
            "invalid native tool call ID",
        ),
        (
            "unknown tool",
            format!("{}{finish}{DONE}", fragment("call_other", "delete", args)),
            true,
            "unsupported native tool name",
        ),
        (
            "unknown choice index",
            format!(
                "{}{finish}{DONE}",
                fragment_at(1, "call_valid", "search_hybrid", args)
            ),
            true,
            "choice index",
        ),
        (
            "changed full identity after arguments",
            format!(
                "{valid}{}{finish}{DONE}",
                tool_choice(
                    json!({"tool_calls":[{"index":0,"type":"function","id":"call_other","function":{}}]}),
                    None
                )
            ),
            true,
            "repeated native tool call identity",
        ),
        (
            "repeated same full identity after arguments",
            format!(
                "{valid}{}{finish}{DONE}",
                fragment("call_valid", "search_hybrid", "")
            ),
            true,
            "repeated native tool call identity",
        ),
        (
            "arguments before identity",
            format!(
                "{}{}{finish}{DONE}",
                tool_choice(
                    json!({"tool_calls":[{"index":0,"function":{"arguments":args}}]}),
                    None
                ),
                fragment("call_valid", "search_hybrid", "")
            ),
            true,
            "missing native tool call ID",
        ),
        (
            "arguments before name",
            format!(
                "{}{finish}{DONE}",
                tool_choice(
                    json!({"tool_calls":[{"index":0,"type":"function","id":"call_valid","function":{"arguments":args}}]}),
                    None
                )
            ),
            true,
            "missing native tool name",
        ),
        (
            "late name after identity",
            format!(
                "{valid}{}{finish}{DONE}",
                tool_choice(
                    json!({"tool_calls":[{"index":0,"function":{"name":"search_hybrid"}}]}),
                    None
                )
            ),
            true,
            "repeated native tool call identity",
        ),
        (
            "multiple calls",
            format!(
                "{}{finish}{DONE}",
                tool_choice(json!({"tool_calls":[{"index":0},{"index":1}]}), None)
            ),
            true,
            "tool call count",
        ),
        (
            "tool index changed",
            format!(
                "{valid}{}{finish}{DONE}",
                tool_choice(json!({"tool_calls":[{"index":1}]}), None)
            ),
            true,
            "tool call index",
        ),
        (
            "mismatched completion ID",
            format!(
                "{valid}{}{DONE}",
                finish.replacen("chatcmpl-fixture", "chatcmpl-other", 1)
            ),
            true,
            "completion ID changed",
        ),
        (
            "stop isn't a call terminal",
            format!("{valid}{}{DONE}", tool_choice(json!({}), Some("stop"))),
            true,
            "finish reason",
        ),
        (
            "nonempty final delta",
            format!(
                "{valid}{}{DONE}",
                tool_choice(json!({"tool_calls":null}), Some("tool_calls"))
            ),
            true,
            "must have an empty delta",
        ),
        (
            "non-object final delta",
            format!(
                "{valid}{}{DONE}",
                tool_choice(json!([]), Some("tool_calls"))
            ),
            true,
            "invalid native chat SSE envelope",
        ),
        (
            "truncated HTTP body",
            format!("{valid}{finish}{DONE}"),
            false,
            "Stream read error",
        ),
        (
            "length without SSE terminal",
            format!("{valid}{}", tool_choice(json!({}), Some("length"))),
            true,
            "complete framed terminal",
        ),
        (
            "extra delta before DONE",
            format!("{valid}{finish}{extra}{DONE}"),
            true,
            "output after final choice",
        ),
        (
            "extra delta after DONE",
            format!("{valid}{finish}{DONE}{extra}"),
            true,
            "bytes after [DONE]",
        ),
        (
            "partial duplicate DONE",
            format!("{valid}{finish}{DONE}data: [DON"),
            true,
            "complete framed terminal",
        ),
    ];
    // Keep each case's listener bound and its response socket alive until
    // both owners have settled. A later case cannot reuse an earlier port.
    let mut retired = Vec::new();
    for (case, data, framed, diagnostic) in cases {
        let http = Http::new().await;
        let route = http.route(http.runtime(), "chat");
        let fixture = GraphFixture::new(&route);
        let (run, search) = fixture.start(&route);
        let mut first = start_tool_turn(&http).await;
        let bulk = fixture.bulk();
        http.contender_waiting().await;
        finish_negative_response(&mut first, &data, framed).await;
        assert_rejected_turn(&http, run, search, bulk, case, diagnostic, false).await;
        retired.push((case, http));
    }
    for (case, http) in retired {
        assert_no_wire(&http, case).await;
    }
}

#[tokio::test]
async fn framed_rejections_never_lend_and_only_release_with_matching_child() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    let oversized = json!({"query":"x".repeat(8192)}).to_string();
    let cases = [
        (
            r#"{"query":"coral","query":"reef"}"#,
            "tool_calls",
            true,
            "invalid native search tool arguments",
        ),
        (
            r#"{"query":17}"#,
            "tool_calls",
            true,
            "invalid native search tool arguments",
        ),
        (
            r#"["coral"]"#,
            "tool_calls",
            true,
            "invalid native search tool arguments",
        ),
        (
            r#"{"query":"coral","rerank":true}"#,
            "tool_calls",
            true,
            "invalid native search tool arguments",
        ),
        (
            r#"{"query":"coral"#,
            "tool_calls",
            true,
            "invalid native search tool arguments",
        ),
        (
            r#"{"query":"  "}"#,
            "tool_calls",
            true,
            "invalid native search query",
        ),
        (
            &oversized,
            "tool_calls",
            true,
            "arguments exceed their wire bound",
        ),
        (r#"{"query":"coral"}"#, "length", true, "truncated"),
        (
            r#"{"query":17}"#,
            "tool_calls",
            false,
            "fixture router evidence lost",
        ),
    ];
    for (args, reason, child_matches, diagnostic) in cases {
        let http = Http::new().await;
        let route = http.route(http.runtime(), "chat");
        let fixture = GraphFixture::new(&route);
        let (mut run, search) = fixture.start(&route);
        let mut first = start_tool_turn(&http).await;
        let bulk = fixture.bulk();
        http.contender_waiting().await;
        first
            .chunk(&fragment("call_valid", "search_hybrid", args))
            .await;
        first.chunk(&tool_choice(json!({}), Some(reason))).await;
        first.chunk(DONE).await;
        if !child_matches {
            let DirectTrust::Fixture(alive) = &route.trust else {
                unreachable!()
            };
            alive.store(false, Ordering::Release);
        }
        assert!(poll!(&mut run.completion).is_pending());
        http.contender_waiting().await;
        first.end_sse().await;
        assert_rejected_turn(&http, run, search, bulk, reason, diagnostic, child_matches).await;
    }
}

#[tokio::test]
async fn answer_rejects_truncation_without_fencing_and_fences_a_second_call() {
    let _isolated = SHARED_OWNER_TEST.lock().await;
    for (delta, reason, diagnostic, trusted) in [
        (
            tool_choice(json!({"content":"Port"}), None),
            "length",
            "truncated",
            true,
        ),
        (
            tool_choice(json!({}), None),
            "stop",
            "missing native chat answer",
            true,
        ),
        (
            fragment("call_second", "search_hybrid", r#"{"query":"reef"}"#),
            "tool_calls",
            "tool call count",
            false,
        ),
    ] {
        let http = Http::new().await;
        let route = http.route(http.runtime(), "chat");
        let fixture = GraphFixture::new(&route);
        let (run, search) = fixture.start(&route);
        let mut first = start_tool_turn(&http).await;
        call_and_done(&mut first).await;
        first.end_sse().await;
        residency(&http, false).await;
        residency(&http, false).await;
        let mut answer = http.next("POST /v1/chat/completions HTTP/1.1").await;
        assert_continuation(&answer, "unavailable");
        let bulk = fixture.bulk();
        http.contender_waiting().await;
        answer.start_sse().await;
        let data = format!("{delta}{}{DONE}", tool_choice(json!({}), Some(reason)));
        finish_negative_response(&mut answer, &data, true).await;
        assert_rejected_turn(&http, run, search, bulk, reason, diagnostic, trusted).await;
    }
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
