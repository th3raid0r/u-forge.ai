use std::{future::Future, time::Duration};

use futures::poll;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    task::JoinHandle,
    time::timeout,
};
use u_forge_core::{
    ChunkType, KnowledgeGraph, ObjectBuilder, ReasoningPolicy,
    config::StorageConfig,
    lemonade::{ChatEvent, ChatRunContext, NativeSearchFixture},
    queue::{CancellationToken, InferenceError, InferenceResult},
};

use super::*;
use crate::{AgentParams, agent::HistoryMessage};

const DONE: &str = "data: [DONE]\n\n";
const QUERY: &str = r#"{"query":"coral","limit":1,"rerank":false}"#;
const LOCATION: &str = "Quartz Petrel Observatory";

struct Fixture {
    _dir: tempfile::TempDir,
    graph: Arc<KnowledgeGraph>,
    native: NativeSearchFixture,
}

fn graph() -> (tempfile::TempDir, Arc<KnowledgeGraph>) {
    let dir = tempfile::tempdir().unwrap();
    let graph = Arc::new(
        KnowledgeGraph::with_storage_config(&StorageConfig {
            db_path: dir.path().into(),
            embedding_dimensions: 1,
            ..Default::default()
        })
        .unwrap(),
    );
    let node = ObjectBuilder::location(LOCATION.into())
        .add_to_graph(&graph)
        .unwrap();
    graph
        .add_text_chunk(node, "Coral reef".into(), ChunkType::UserNote)
        .unwrap();
    (dir, graph)
}

fn start(
    graph: Arc<KnowledgeGraph>,
    stage: StagedNativeSearch,
    params: AgentParams,
    history: Vec<HistoryMessage>,
) -> ChatRunHandle {
    let model_id = stage.model().into();
    GraphAgent::start_native_search(graph, stage, "You help explore a world graph.".into(), AgentRunRequest {
        model_id,
        prompt: "Use search_hybrid with the query coral. Then answer only with the location name you found.".into(),
        history,
        reasoning: ReasoningPolicy::Disabled,
        params,
        context: ChatRunContext { cancellation: CancellationToken::new(), profile: None },
    }).unwrap()
}

impl Fixture {
    async fn new() -> Self {
        let (_dir, graph) = graph();
        let native = NativeSearchFixture::new(&graph).await.unwrap();
        Self {
            _dir,
            graph,
            native,
        }
    }

    fn start(&self, params: AgentParams) -> ChatRunHandle {
        start(self.graph.clone(), self.native.stage(), params, vec![])
    }

    async fn next(&self, expected: &str) -> Http {
        let (stream, _) = watch(self.native.listener.accept()).await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim(), expected);
        let mut size = 0;
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                size = n.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; size];
        reader.read_exact(&mut body).await.unwrap();
        let body = if size == 0 {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        Http {
            stream: reader.into_inner(),
            body,
        }
    }

    async fn health(&self, context: usize, embed: bool) {
        let mut loaded = vec![json!({
            "model_name":"chat", "type":"llm", "recipe":"llamacpp", "device":"cpu",
            "checkpoint":"fixture/weights.gguf", "recipe_options":{"ctx_size": context, "llamacpp_backend":"cpu", "llamacpp_args":"--ubatch-size 4096"}
        })];
        if embed {
            loaded.push(json!({"model_name":"embed","type":"embedding"}));
        }
        self.next("GET /v1/health HTTP/1.1")
            .await
            .json(json!({"status":"ok","version":"2026.51.5","all_models_loaded":loaded}))
            .await;
    }

    async fn first(&self, run: &ChatRunHandle) -> Http {
        let mut first = tokio::select! {
            outcome = run.completion.clone() => panic!("Pi ended before the first turn: {outcome:?}"),
            wire = async {
                self.health(4096, false).await;
                self.next("POST /v1/chat/completions HTTP/1.1").await
            } => wire,
        };
        assert_eq!(first.body["tool_choice"], "required");
        assert_eq!(
            first.body["tools"],
            json!([{"type":"function","function":validation::find(validation::HYBRID_NAME).unwrap().definition()}])
        );
        first.start_sse().await;
        first
    }

    async fn child(&self) -> Http {
        self.health(4096, true).await; // unchanged chat before lending
        self.health(4096, true).await; // both profiles must be resident
        let child = self.next("POST /v1/embeddings HTTP/1.1").await;
        assert_eq!(child.body["input"], json!(["coral"]));
        child
    }

    async fn answer(&self) -> Http {
        self.answer_with_residency(true).await
    }

    async fn answer_with_residency(&self, embed: bool) -> Http {
        self.health(4096, embed).await;
        let answer = self.next("POST /v1/chat/completions HTTP/1.1").await;
        assert_eq!(answer.body["tool_choice"], "none");
        let history = answer.body["messages"].as_array().unwrap();
        let [.., assistant, tool] = history.as_slice() else {
            panic!("missing exact tool history")
        };
        let call = &assistant["tool_calls"][0];
        assert_eq!(call["id"], "call_coral");
        assert_eq!(call["function"]["name"], "search_hybrid");
        assert_eq!(
            serde_json::from_str::<Value>(call["function"]["arguments"].as_str().unwrap()).unwrap(),
            serde_json::from_str::<Value>(QUERY).unwrap()
        );
        assert_eq!(tool["tool_call_id"], "call_coral");
        assert!(tool["content"].as_str().unwrap().contains(LOCATION));
        answer
    }

    async fn bulk(&self) -> JoinHandle<InferenceResult<Vec<Vec<f32>>>> {
        let bulk = self.native.submit_bulk();
        watch(async {
            while !self.native.bulk_is_pending() {
                tokio::task::yield_now().await;
            }
        })
        .await;
        self.no_new_wire().await;
        bulk
    }

    async fn settle_bulk(&self, mut bulk: JoinHandle<InferenceResult<Vec<Vec<f32>>>>) {
        let wire = tokio::select! {
            result = &mut bulk => panic!("bulk ended before its POST: {result:?}"),
            wire = self.next("POST /v1/embeddings HTTP/1.1") => wire,
        };
        assert_eq!(wire.body["input"], json!(["bulk"]));
        wire.vector().await;
        assert_eq!(watch(bulk).await.unwrap().unwrap(), vec![vec![1.0]]);
    }

    async fn no_new_wire(&self) {
        assert!(poll!(Box::pin(self.native.listener.accept())).is_pending());
    }
}

struct Http {
    stream: TcpStream,
    body: Value,
}

impl Http {
    async fn json(mut self, body: Value) {
        let body = body.to_string();
        self.stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
        self.stream.shutdown().await.unwrap();
    }

    async fn vector(self) {
        self.json(json!({"model":"embed","object":"list","data":[{"index":0,"object":"embedding","embedding":[1.0]}],"usage":{"total_tokens":0,"prompt_tokens":0}})).await;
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

    async fn call(&mut self, raw: &str) {
        let midpoint = raw.len() / 2;
        let initial = choice(
            json!({"tool_calls":[{"index":0,"id":"call_coral","type":"function","function":{"name":"search_hybrid","arguments":&raw[..midpoint]}}]}),
            None,
        );
        self.chunk(&initial[..17]).await;
        self.chunk(&initial[17..]).await;
        self.chunk(&choice(
            json!({"tool_calls":[{"index":0,"function":{"arguments":&raw[midpoint..]}}]}),
            None,
        ))
        .await;
        self.chunk(&choice(json!({}), Some("tool_calls"))).await;
        self.chunk(DONE).await;
    }

    async fn final_text(&mut self) {
        self.start_sse().await;
        self.chunk(&choice(json!({"content":LOCATION}), None)).await;
        self.chunk(&choice(json!({}), Some("stop"))).await;
        self.chunk(DONE).await;
    }

    async fn end(mut self) {
        self.stream.write_all(b"0\r\n\r\n").await.unwrap();
        self.stream.shutdown().await.unwrap();
    }
}

fn choice(delta: Value, finish: Option<&str>) -> String {
    format!(
        "data: {}\n\n",
        json!({"id":"chatcmpl-fixture","object":"chat.completion.chunk","model":"chat","choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
    )
}

async fn watch<T>(f: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(12), f)
        .await
        .expect("private Rig test barrier expired")
}

#[tokio::test]
async fn actual_agent_keeps_bulk_pending_through_both_framed_turns_and_its_child() {
    let f = Fixture::new().await;
    let mut run = start(
        f.graph.clone(),
        f.native.stage(),
        AgentParams::default(),
        vec![
            HistoryMessage {
                role: "user".into(),
                content: "Decision: keep the lighthouse".into(),
            },
            HistoryMessage {
                role: "user".into(),
                content: "old context ".repeat(6000),
            },
            HistoryMessage {
                role: "user".into(),
                content: "Recent context".into(),
            },
        ],
    );
    let mut first = f.first(&run).await;
    let check_history = |body: &Value| {
        let messages = &body["messages"];
        assert!(
            messages[0]["content"]
                .as_str()
                .unwrap()
                .contains("earlier messages were omitted")
        );
        assert_eq!(
            messages[1],
            json!({"role":"user","content":"Decision: keep the lighthouse"})
        );
        assert_eq!(
            messages[2],
            json!({"role":"user","content":"Recent context"})
        );
        assert!(!messages.to_string().contains("old context"));
    };
    check_history(&first.body);
    let bulk = f.bulk().await;
    first.call(QUERY).await;
    assert!(poll!(Box::pin(run.events.recv())).is_pending());
    f.no_new_wire().await;
    first.end().await;
    let child = f.child().await;
    let Some(ChatEvent::ToolCallStart {
        internal_id, name, ..
    }) = watch(run.events.recv()).await
    else {
        panic!("missing Pi tool call")
    };
    assert_eq!(name, "search_hybrid");
    assert!(!internal_id.is_empty());
    assert!(!bulk.is_finished());
    child.vector().await;
    let mut answer = f.answer().await;
    check_history(&answer.body);
    let Some(ChatEvent::ToolResult {
        internal_id: result_id,
        content,
    }) = watch(run.events.recv()).await
    else {
        panic!("missing Pi tool result")
    };
    assert_eq!(result_id, internal_id);
    assert!(content.contains(LOCATION));
    answer.final_text().await;
    assert!(poll!(Box::pin(run.events.recv())).is_pending());
    f.no_new_wire().await;
    assert!(!bulk.is_finished());
    answer.end().await;
    assert!(matches!(watch(run.completion).await, Ok(Some(text)) if text == LOCATION));
    assert!(
        matches!(run.events.recv().await, Some(ChatEvent::TextDelta(text)) if text == LOCATION)
    );
    assert!(
        matches!(run.events.recv().await, Some(ChatEvent::AgentDiagnostics(d)) if d.model_calls == 2 && d.tool_argument_tokens > 0 && d.tool_output_tokens > 0)
    );
    f.settle_bulk(bulk).await;
}

#[tokio::test]
async fn actual_agent_cancel_drains_first_and_child_without_result_or_resume() {
    for cancel_child in [false, true] {
        let f = Fixture::new().await;
        let mut run = f.start(AgentParams::default());
        let mut first = f.first(&run).await;
        let bulk = f.bulk().await;
        first.call(QUERY).await;
        let (first, child) = if cancel_child {
            first.end().await;
            (None, Some(f.child().await))
        } else {
            (Some(first), None)
        };
        run.cancellation.cancel();
        assert!(matches!(
            watch(run.completion).await,
            Err(ChatRunError::Interrupted(InferenceError::Cancelled))
        ));
        while let Some(event) = run.events.recv().await {
            assert!(
                cancel_child && matches!(event, ChatEvent::ToolCallStart { .. }),
                "late event: {event:?}"
            );
        }
        assert!(!bulk.is_finished());
        f.no_new_wire().await;
        if let Some(first) = first {
            first.end().await;
        }
        if let Some(child) = child {
            child.vector().await;
        }
        f.settle_bulk(bulk).await;
    }
}

#[tokio::test]
async fn actual_agent_schema_rejection_settles_without_lending() {
    let f = Fixture::new().await;
    let mut run = f.start(AgentParams::default());
    let mut first = f.first(&run).await;
    let bulk = f.bulk().await;
    first.call(r#"{"query":"coral","alpha":"invalid"}"#).await;
    first.end().await;
    assert!(
        matches!(watch(run.completion).await, Err(ChatRunError::Provider(error)) if error.contains("Tool args invalid") && error.contains("/alpha"))
    );
    assert!(run.events.recv().await.is_none());
    f.settle_bulk(bulk).await;
}

#[tokio::test]
async fn owner_rejects_out_of_bounds_policy_before_offering_a_search() {
    let f = Fixture::new().await;
    let mut run = f.native.stage().start(
        f.graph.clone(),
        NativeSearchPolicy {
            validate: |_| {
                Ok(NativeSearchOptions {
                    limit: 9,
                    ..validate(&json!({"query":"coral"}))?
                })
            },
            present: |_| panic!("out-of-bounds policy reached retrieval and presentation"),
        },
        CancellationToken::new(),
        |run, _| async move {
            assert!(
                raw_first(&run).await.is_err(),
                "out-of-bounds policy received a search offer"
            );
            std::future::pending().await
        },
    );
    let mut first = f.first(&run).await;
    let bulk = f.bulk().await;
    first.call(QUERY).await;
    first.end().await;
    assert!(
        matches!(watch(run.completion).await, Err(ChatRunError::Provider(error)) if error.contains("at most eight results"))
    );
    assert!(run.events.recv().await.is_none());
    f.settle_bulk(bulk).await;
    f.no_new_wire().await;
}

fn raw_first_body() -> Value {
    json!({
        "messages": [{"role":"user","content":"Find coral"}],
        "tools": [{"type":"function","function":validation::find(validation::HYBRID_NAME).unwrap().definition()}]
    })
}

async fn raw_first(run: &NativeSearchRun) -> InferenceResult<NativeCall> {
    let body = raw_first_body();
    let history = body["messages"].as_array().unwrap().clone();
    Ok(run.first(body, history).await?.call.unwrap())
}

fn raw_answer_body() -> Value {
    let mut body = raw_first_body();
    body["messages"].as_array_mut().unwrap().extend([
        json!({"role":"assistant", "tool_calls":[{
            "id":"call_coral", "type":"function", "function":{"name":"search_hybrid", "arguments":QUERY}
        }]}),
        json!({"role":"tool", "tool_call_id":"call_coral", "content":LOCATION}),
    ]);
    body
}

const PREDICTABLE_POLICY: NativeSearchPolicy = NativeSearchPolicy {
    validate,
    present: |_| Ok(LOCATION.into()),
};

#[tokio::test]
async fn owner_rejects_forged_or_incomplete_compaction_before_dispatch() {
    use u_forge_core::lemonade::chat::HISTORY_OMISSION_NOTICE;

    let source = [
        json!({"role":"user","content":"Keep this?"}),
        json!({"role":"assistant","content":"Agreed: keep the lighthouse"}),
        json!({"role":"user","content":"Old context"}),
        json!({"role":"assistant","content":"Old reply"}),
        json!({"role":"user","content":"Recent context"}),
        json!({"role":"user","content":"Find coral"}),
    ];
    let notice = json!({"role":"system","content":format!("Search\n\n{HISTORY_OMISSION_NOTICE}")});
    let [question, decision, old, reply, recent, prompt] = &source;
    let injected = json!({"role":"user","content":"Injected context"});
    for messages in [
        json!([notice, recent, prompt]), // missing protected exchange
        json!([notice, question, decision, reply, recent, prompt]), // split turn
        json!([notice, question, decision, old, reply, prompt]), // skipped newer first
        json!([notice, recent, question, decision, prompt]), // reordered
        json!([notice, question, decision, recent, recent, prompt]), // duplicated
        json!([notice, question, decision, injected, prompt]),
        json!([{"role":"system","content":"Search"}, question, decision, recent, prompt]), // no notice
    ] {
        let f = Fixture::new().await;
        let history = source.to_vec();
        let run = f.native.stage().start(
            f.graph.clone(),
            PREDICTABLE_POLICY,
            CancellationToken::new(),
            move |run, _| async move {
                let mut body = raw_first_body();
                body["messages"] = messages;
                let _ = run.first(body, history).await;
                std::future::pending().await
            },
        );
        assert!(matches!(watch(run.completion).await,
            Err(ChatRunError::Provider(error)) if error.contains("uncorrelated initial native search history")));
        f.no_new_wire().await;
    }
}

#[tokio::test]
async fn matching_visible_history_cannot_prequeue_or_swap_an_owned_answer() {
    let a = Fixture::new().await;
    let b = Fixture::new().await;
    let (offer, offered) = tokio::sync::oneshot::channel();
    let a_run = a.native.stage().start(
        a.graph.clone(),
        PREDICTABLE_POLICY,
        CancellationToken::new(),
        |run, _| async move {
            let (result, answer) = raw_first(&run).await.unwrap().search().await.unwrap();
            assert_eq!(result, LOCATION);
            assert!(offer.send(answer).is_ok());
            std::future::pending().await
        },
    );
    let mut first = a.first(&a_run).await;
    let bulk = a.bulk().await;
    first.call(QUERY).await;
    first.end().await;
    a.child().await.vector().await;
    let foreign = watch(offered).await.unwrap();

    let b_run = b.native.stage().start(
        b.graph.clone(),
        PREDICTABLE_POLICY,
        CancellationToken::new(),
        |run, _| async move {
            let call = raw_first(&run).await.unwrap();
            let forged = raw_answer_body();
            // The forged body already contains the exact call ID, argument
            // JSON and result B will receive. The initial endpoint is closed.
            let clone = run.clone();
            let history = raw_first_body()["messages"].as_array().unwrap().clone();
            assert!(matches!(
                clone.first(forged.clone(), history).await,
                Err(InferenceError::WorkerDropped)
            ));
            assert!(matches!(foreign.complete(&run, forged.clone()).await,
                Err(error) if error.to_string().contains("different run")));
            let (result, answer) = call.search().await.unwrap();
            assert_eq!(forged["messages"][2]["content"], result);
            let answer = answer.complete(&run, forged).await.unwrap();
            Ok(Some(answer.text))
        },
    );
    let mut first = b.first(&b_run).await;
    first.call(QUERY).await;
    first.end().await;
    b.child().await.vector().await;
    // The rejected foreign capability cannot send on either driver. A
    // releases its reservation without any resume/answer request.
    assert!(watch(a_run.completion).await.is_err());
    a.settle_bulk(bulk).await;
    a.no_new_wire().await;
    let mut answer = b.answer().await;
    answer.final_text().await;
    answer.end().await;
    assert!(matches!(watch(b_run.completion).await, Ok(Some(text)) if text == LOCATION));
}

#[tokio::test]
async fn dropping_the_event_receiver_retires_an_unspent_answer_capability() {
    let f = Fixture::new().await;
    let (offer, offered) = tokio::sync::oneshot::channel();
    let run = f.native.stage().start(
        f.graph.clone(),
        PREDICTABLE_POLICY,
        CancellationToken::new(),
        |run, _sink| async move {
            let (_, answer) = raw_first(&run).await.unwrap().search().await.unwrap();
            assert!(offer.send((run, answer)).is_ok());
            std::future::pending().await
        },
    );
    let mut first = f.first(&run).await;
    let bulk = f.bulk().await;
    first.call(QUERY).await;
    first.end().await;
    f.child().await.vector().await;
    let (owner, stale) = watch(offered).await.unwrap();
    drop(run.events);
    assert!(matches!(
        watch(run.completion).await,
        Err(ChatRunError::ReceiverClosed)
    ));
    f.settle_bulk(bulk).await;
    assert!(matches!(
        stale.complete(&owner, raw_answer_body()).await,
        Err(InferenceError::WorkerDropped)
    ));
    f.no_new_wire().await;
}

#[tokio::test]
async fn owned_answer_rejects_rewritten_history_before_dispatch() {
    for (pointer, replacement) in [
        ("/messages/0", Value::Null), // remove the prompt entirely
        ("/messages/0/content", json!("A different user prompt")),
        (
            "/messages/1/reasoning_content",
            json!("An unmatched assistant field"),
        ),
        (
            "/messages/1/tool_calls/0/function/arguments",
            json!(r#"{"query":"wrong","query":"coral","limit":1,"rerank":false}"#),
        ),
        ("/messages/2/content", json!("A different result")),
    ] {
        let f = Fixture::new().await;
        let run = f.native.stage().start(
            f.graph.clone(),
            PREDICTABLE_POLICY,
            CancellationToken::new(),
            move |run, _| async move {
                let (_, answer) = raw_first(&run).await.unwrap().search().await.unwrap();
                let mut body = raw_answer_body();
                if pointer == "/messages/0" {
                    body["messages"].as_array_mut().unwrap().remove(0);
                } else if pointer.ends_with("reasoning_content") {
                    body["messages"][1]["reasoning_content"] = replacement;
                } else {
                    *body.pointer_mut(pointer).unwrap() = replacement;
                }
                assert!(answer.complete(&run, body).await.is_err());
                std::future::pending().await
            },
        );
        let mut first = f.first(&run).await;
        let bulk = f.bulk().await;
        first.call(QUERY).await;
        first.end().await;
        f.child().await.vector().await;
        assert!(matches!(watch(run.completion).await,
            Err(ChatRunError::Provider(error)) if error.contains("uncorrelated native search continuation")));
        f.settle_bulk(bulk).await;
        f.no_new_wire().await;
    }
}

#[tokio::test]
async fn actual_agent_repeated_tool_on_final_turn_fences_without_running_again() {
    let f = Fixture::new().await;
    let mut run = f.start(AgentParams::default());
    let mut first = f.first(&run).await;
    let bulk = f.bulk().await;
    first.call(QUERY).await;
    first.end().await;
    f.child().await.vector().await;
    let mut answer = f.answer().await;
    answer.start_sse().await;
    // The second turn is answer-only on the wire. An unexpected repeated
    // call is not a valid terminal or another opportunity for borrowing.
    answer.call(QUERY).await;
    assert!(
        matches!(watch(run.completion).await, Err(ChatRunError::Provider(error)) if error.contains("unexpected native chat tool call"))
    );
    assert!(matches!(
        watch(bulk).await.unwrap(),
        Err(InferenceError::FabricUncertain)
    ));
    assert!(matches!(
        run.events.recv().await,
        Some(ChatEvent::ToolCallStart { .. })
    ));
    assert!(matches!(
        run.events.recv().await,
        Some(ChatEvent::ToolResult { .. })
    ));
    assert!(run.events.recv().await.is_none());
    f.no_new_wire().await;
}

#[tokio::test]
async fn actual_agent_replaced_child_cannot_lend_and_stale_profile_cannot_resume() {
    for replace in [true, false] {
        let f = Fixture::new().await;
        let mut run = f.start(AgentParams::default());
        let mut first = f.first(&run).await;
        let bulk = f.bulk().await;
        first.call(QUERY).await;
        if replace {
            f.native.replace_child();
        }
        first.end().await;
        if !replace {
            f.child().await.vector().await;
            f.health(2048, true).await; // same model, different effective profile
        }
        let outcome = watch(run.completion).await;
        assert!(
            matches!(outcome, Err(ChatRunError::Provider(error)) if if replace { error.contains("child changed") } else { error.contains("profile changed") })
        );
        if replace {
            assert!(matches!(
                watch(bulk).await.unwrap(),
                Err(InferenceError::FabricUncertain)
            ));
            assert!(run.events.recv().await.is_none());
        } else {
            assert!(matches!(
                run.events.recv().await,
                Some(ChatEvent::ToolCallStart { .. })
            ));
            assert!(matches!(
                run.events.recv().await,
                Some(ChatEvent::ToolResult { .. })
            ));
            assert!(run.events.recv().await.is_none());
            f.settle_bulk(bulk).await;
        }
        f.no_new_wire().await;
    }
}

#[tokio::test]
async fn actual_agent_one_slot_returns_fts_without_loading_a_companion() {
    let f = Fixture::new().await;
    let run = f.start(AgentParams::default());
    let mut first = f.first(&run).await;
    let bulk = f.bulk().await;
    first.call(QUERY).await;
    first.end().await;
    f.health(4096, false).await; // retained chat only
    f.health(4096, false).await; // companion unavailable: must not load it
    let mut answer = f.answer_with_residency(false).await;
    let tool_content = answer.body["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(tool_content.contains("standard semantic: standard semantic search requires a compatible resident embedding alongside chat"));
    assert!(tool_content.contains("[FTS]"));
    assert!(!bulk.is_finished());
    answer.final_text().await;
    answer.end().await;
    assert!(watch(run.completion).await.is_ok());
    f.settle_bulk(bulk).await;
}

#[tokio::test]
async fn actual_agent_final_marker_without_http_terminal_fences_both_turns() {
    for truncate_final in [false, true] {
        let f = Fixture::new().await;
        let mut run = f.start(AgentParams::default());
        let mut first = f.first(&run).await;
        let bulk = f.bulk().await;
        first.call(QUERY).await;
        if truncate_final {
            first.end().await;
            f.child().await.vector().await;
            let mut answer = f.answer().await;
            answer.final_text().await;
            drop(answer); // no terminating HTTP chunk
        } else {
            drop(first); // no terminating HTTP chunk
        }
        assert!(matches!(
            watch(run.completion).await,
            Err(ChatRunError::Provider(_))
        ));
        assert!(matches!(
            watch(bulk).await.unwrap(),
            Err(InferenceError::FabricUncertain)
        ));
        while let Some(event) = run.events.recv().await {
            assert!(
                truncate_final
                    && matches!(
                        event,
                        ChatEvent::ToolCallStart { .. } | ChatEvent::ToolResult { .. }
                    ),
                "late event: {event:?}"
            );
        }
        f.no_new_wire().await;
    }
}

#[tokio::test]
async fn actual_agent_budget_stops_before_first_wire_request() {
    let f = Fixture::new().await;
    let mut params = AgentParams::default();
    params.budget.context_tokens = 32;
    let run = f.start(params);
    assert!(matches!(
        watch(run.completion).await,
        Err(ChatRunError::ContextOverflow { .. })
    ));
    f.no_new_wire().await;
}

#[tokio::test]
async fn oversized_protected_turn_overflows_instead_of_disappearing() {
    let f = Fixture::new().await;
    let run = start(
        f.graph.clone(),
        f.native.stage(),
        AgentParams::default(),
        vec![HistoryMessage {
            role: "user".into(),
            content: format!("Decision: {}", "keep the lighthouse ".repeat(6000)),
        }],
    );
    assert!(matches!(
        watch(run.completion).await,
        Err(ChatRunError::ContextOverflow { .. })
    ));
    f.no_new_wire().await;
}

#[tokio::test]
async fn actual_agent_turn_budget_prevents_native_continuation() {
    let f = Fixture::new().await;
    let run = f.start(AgentParams {
        max_tool_turns: 1,
        ..Default::default()
    });
    let mut first = f.first(&run).await;
    let bulk = f.bulk().await;
    first.call(QUERY).await;
    first.end().await;
    f.child().await.vector().await;
    let outcome = watch(run.completion).await;
    assert!(
        matches!(&outcome, Err(ChatRunError::Agent(error)) if error == "Native search reached its turn limit (1)."),
        "{outcome:?}"
    );
    f.settle_bulk(bulk).await;
}

async fn activate_cpu(f: &Fixture) -> u_forge_core::lemonade::NativeCpuRoutingFixture {
    watch(async {
        let (cpu, ()) = tokio::join!(f.native.activate_cpu(), f.health(4096, true));
        cpu.unwrap()
    })
    .await
}

#[tokio::test]
async fn desktop_route_shares_the_first_send_gate_and_releases_only_after_both_turns() {
    use u_forge_core::{
        lemonade::ChatRequest,
        routing_activation::{RoutingMode, RoutingPhase},
    };

    let f = Fixture::new().await;
    let cpu = activate_cpu(&f).await;
    let stage = cpu.prepare().unwrap();
    assert!(matches!(
        cpu.start_direct(ChatRequest::new(vec![])),
        Err(InferenceError::FabricBusy)
    ));
    let mut run = start(f.graph.clone(), stage, AgentParams::default(), vec![]);
    let mut first = f.first(&run).await;
    let bulk = f.bulk().await;
    cpu.request_mode(RoutingMode::PowerSaver);
    assert_eq!(cpu.control().status().phase, RoutingPhase::Draining);
    first.call(QUERY).await;
    f.no_new_wire().await; // [DONE] isn't enough to lend or release admission
    first.end().await;
    f.health(4096, true).await; // retained chat before lending, no semantic loan
    let mut answer = f.answer_with_residency(true).await;
    let tool = answer.body["messages"].as_array().unwrap().last().unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(tool.contains("[FTS]") && tool.contains("standard semantic:"));
    answer.final_text().await;
    assert!(!bulk.is_finished());
    assert_eq!(cpu.control().status().phase, RoutingPhase::Draining);
    answer.end().await;
    assert!(matches!(watch(run.completion).await, Ok(Some(text)) if text == LOCATION));
    assert!(
        std::iter::from_fn(|| run.events.try_recv().ok())
            .any(|event| matches!(event, ChatEvent::TextDelta(text) if text == LOCATION))
    );
    f.settle_bulk(bulk).await;
    let mut changes = cpu.control().changes();
    watch(changes.wait_for(|status| {
        status
            .effective()
            .is_some_and(|active| active.mode == RoutingMode::PowerSaver)
    }))
    .await
    .unwrap();
    assert!(cpu.prepare().is_ok());
    f.no_new_wire().await;
}

#[tokio::test]
async fn desktop_route_refuses_revoked_or_stale_preparation_without_posting() {
    use u_forge_core::routing_activation::RoutingMode;

    for revoke in [true, false] {
        let f = Fixture::new().await;
        let cpu = activate_cpu(&f).await;
        let mut run = start(
            f.graph.clone(),
            cpu.prepare().unwrap(),
            AgentParams::default(),
            vec![],
        );
        let health = f.next("GET /v1/health HTTP/1.1").await;
        if revoke {
            cpu.request_mode(RoutingMode::PowerSaver);
        }
        health.json(json!({"status":"ok","version":"2026.51.5","all_models_loaded":[{
            "model_name":"chat", "type":"llm", "recipe":"llamacpp", "device":"cpu",
            "checkpoint":"fixture/weights.gguf", "recipe_options":{"ctx_size": if revoke {4096} else {2048}, "llamacpp_backend":"cpu", "llamacpp_args":"--ubatch-size 4096"}
        }]})).await;
        let outcome = watch(run.completion).await;
        assert!(
            matches!(outcome, Err(ChatRunError::Provider(_))),
            "{outcome:?}"
        );
        assert!(run.events.recv().await.is_none());
        f.no_new_wire().await;
    }
}

#[tokio::test]
async fn desktop_route_does_not_lend_for_unsupported_semantic_only_turn() {
    let f = Fixture::new().await;
    let cpu = activate_cpu(&f).await;
    let mut run = start(
        f.graph.clone(),
        cpu.prepare().unwrap(),
        AgentParams::default(),
        vec![],
    );
    let mut first = f.first(&run).await;
    let bulk = f.bulk().await;
    first
        .call(r#"{"query":"coral","limit":1,"alpha":1,"rerank":false}"#)
        .await;
    first.end().await;
    assert!(
        matches!(watch(run.completion).await, Err(ChatRunError::Provider(error)) if error.contains("requires keyword retrieval"))
    );
    assert!(run.events.recv().await.is_none());
    assert!(cpu.prepare().is_ok());
    f.settle_bulk(bulk).await;
    f.no_new_wire().await;
}

#[tokio::test]
async fn desktop_route_cancel_drop_and_exit_discard_inflight_tool_and_drain() {
    #[derive(Clone, Copy)]
    enum Stop {
        Retire,
        Drop,
        Cancel,
    }

    for stop in [Stop::Retire, Stop::Drop, Stop::Cancel] {
        let f = Fixture::new().await;
        let cpu = activate_cpu(&f).await;
        let run = start(
            f.graph.clone(),
            cpu.prepare().unwrap(),
            AgentParams::default(),
            vec![],
        );
        let mut first = f.first(&run).await;
        let bulk = f.bulk().await;
        let (events, cancellation, completion) = (run.events, run.cancellation, run.completion);
        let retained = match stop {
            Stop::Retire => {
                cpu.detach();
                Some(events)
            }
            Stop::Drop => {
                drop(events);
                None
            }
            Stop::Cancel => {
                cancellation.cancel();
                Some(events)
            }
        };
        let outcome = watch(completion).await;
        if let Some(mut events) = retained {
            assert!(matches!(
                outcome,
                Err(ChatRunError::Interrupted(InferenceError::Cancelled))
            ));
            assert!(events.recv().await.is_none());
        } else {
            assert!(matches!(outcome, Err(ChatRunError::ReceiverClosed)));
        }
        assert!(cpu.prepare().is_err());
        assert!(!bulk.is_finished());
        first.call(QUERY).await;
        first.end().await;
        f.settle_bulk(bulk).await;
        assert_eq!(cpu.prepare().is_err(), matches!(stop, Stop::Retire));
        f.no_new_wire().await;
    }
}

#[tokio::test]
async fn desktop_route_ambiguous_answer_fences_the_shared_gate_without_replay() {
    use u_forge_core::{lemonade::ChatRequest, routing_activation::RoutingPhase};

    let f = Fixture::new().await;
    let cpu = activate_cpu(&f).await;
    let mut run = start(
        f.graph.clone(),
        cpu.prepare().unwrap(),
        AgentParams::default(),
        vec![],
    );
    let mut first = f.first(&run).await;
    let bulk = f.bulk().await;
    first.call(QUERY).await;
    first.end().await;
    f.health(4096, false).await;
    let mut answer = f.answer_with_residency(false).await;
    answer.final_text().await;
    drop(answer); // Canonical SSE markers, but no terminating HTTP chunk.
    assert!(matches!(
        watch(run.completion).await,
        Err(ChatRunError::Provider(_))
    ));
    assert!(matches!(
        watch(bulk).await.unwrap(),
        Err(InferenceError::FabricUncertain)
    ));
    assert_eq!(cpu.control().status().phase, RoutingPhase::RecoveryRequired);
    assert!(matches!(
        cpu.prepare(),
        Err(InferenceError::FabricUncertain)
    ));
    assert!(matches!(
        cpu.start_direct(ChatRequest::new(vec![])),
        Err(InferenceError::FabricUncertain)
    ));
    while let Some(event) = run.events.recv().await {
        assert!(matches!(
            event,
            ChatEvent::ToolCallStart { .. } | ChatEvent::ToolResult { .. }
        ));
    }
    f.no_new_wire().await;
}

#[tokio::test]
#[ignore = "requires the private cached CPU desktop fixture"]
async fn private_cached_pi_search() {
    let (stage, launcher) = NativeSearchFixture::launch_cached().await.unwrap();
    let (_dir, graph) = graph();
    let params = AgentParams {
        max_tokens: Some(96),
        temperature: Some(0.0),
        ..Default::default()
    };
    let mut run = start(graph, stage, params, vec![]);
    let result = timeout(Duration::from_secs(90), async {
        let mut tool_content = String::new();
        let mut final_text = String::new();
        while let Some(event) = run.events.recv().await {
            match event {
                ChatEvent::ToolResult { content, .. } => tool_content = content,
                ChatEvent::TextDelta(text) => final_text.push_str(&text),
                _ => (),
            }
        }
        (run.completion.await, tool_content, final_text)
    })
    .await;
    run.cancellation.cancel();
    NativeSearchFixture::retire_cached(&launcher).await.unwrap();
    let (outcome, tool, text) = result.unwrap();
    assert!(
        matches!(outcome, Ok(Some(answer)) if answer.contains(LOCATION) && answer == text),
        "expected exact graph-derived location; tool={tool:?}, answer={text:?}"
    );
    assert!(
        tool.contains(LOCATION) && tool.contains("standard semantic:") && tool.contains("[FTS]")
    );
}
