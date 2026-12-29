//! Scripted SSE through the production Pi Assistant and graph-only saved programs.
mod authoring;
mod batch;
mod bindings;
mod execution;
mod inventory;
mod precise;
mod progress;
mod receipt_overflow;
mod search;
use crate::{
    AgentParams, AgentRunRequest, GraphAgent, WriteAttempt, WriteOperation, WriteStatus,
    tests::{
        discovery, graph_with_edge_contract,
        ordinary::{
            WAIT, WARM, assert_graph_tools, call, delta, health, profile, receive, reply,
            reply_search,
        },
    },
};
use serde_json::{Value, json};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::{
    net::{TcpListener, TcpStream},
    time::timeout,
};
use u_forge_core::{
    AssistantMode, KnowledgeGraph, MutationRun, ObjectId, ObjectMetadata, PropertySchema,
    ReasoningPolicy,
    lemonade::{ChatEvent, ChatRunContext, ChatRunError, ChatRunHandle, LemonadeRuntime},
    queue::{CancellationToken, InferenceError, InferenceQueueBuilder},
};

fn script_agent(url: &str, graph: Arc<KnowledgeGraph>) -> Arc<GraphAgent> {
    let agent = GraphAgent::new(
        url,
        graph,
        Arc::new(InferenceQueueBuilder::new().build()),
        None,
        "system",
    )
    .unwrap();
    Arc::new(agent)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn macro_report_ignores_script_claims_and_keeps_caught_refusals() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let agent = script_agent("http://127.0.0.1:1/v1", graph);
    let (run, report) = agent.start_macro_reported(
        ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
        binding,
        crate::ScriptMacro {
            name: "mixed".into(),
            description: String::new(),
            params: Default::default(),
            code: partial_write("return {committed:[]};"),
        },
    );
    run.completion.await.unwrap();
    assert!(matches!(report.resolve().as_slice(), [
        WriteAttempt { script_call: Some(1), status: WriteStatus::Saved { replayed: Some(false), .. }, .. },
        WriteAttempt { script_call: Some(2), status: WriteStatus::Refused(reason), .. },
    ] if reason.contains("source")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn tool_mode_keeps_only_graph_tools_even_with_a_ready_plugin() {
    timeout(WAIT, async {
        let (graph, _dir, ..) = graph_with_edge_contract();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let agent = script_agent(
            &format!("http://{}/v1", listener.local_addr().unwrap()),
            graph,
        );
        let run = agent.start_run(AgentRunRequest {
            model_id: "model".into(),
            prompt: "search for bell".into(),
            history: vec![],
            reasoning: ReasoningPolicy::Default,
            params: AgentParams {
                assistant_mode: AssistantMode::Tool,
                ..Default::default()
            },
            context: ChatRunContext {
                profile: None,
                cancellation: Default::default(),
            },
        });
        let (mut socket, first) = receive(&listener, "/v1/chat/completions").await;
        assert_graph_tools(&first, false);
        assert!(!first["messages"].to_string().contains("characterBrief"));
        reply_search(&mut socket, 1, "bell").await;
        let (mut socket, next) = receive(&listener, "/v1/chat/completions").await;
        assert_graph_tools(&next, false);
        let done = delta(json!({"role":"assistant","content":"done"}), Value::Null)
            + &delta(json!({}), json!("stop"))
            + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &done, 0).await;
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("done"));
    })
    .await
    .unwrap();
}

async fn begin(
    graph: Arc<KnowledgeGraph>,
    binding: MutationRun,
    code: &str,
    assistant_mode: AssistantMode,
) -> (ChatRunHandle, TcpListener, crate::WriteReportHandle, Value) {
    begin_with_params(
        graph,
        binding,
        code,
        AgentParams {
            assistant_mode,
            ..Default::default()
        },
    )
    .await
}

async fn begin_with_params(
    graph: Arc<KnowledgeGraph>,
    binding: MutationRun,
    code: &str,
    params: AgentParams,
) -> (ChatRunHandle, TcpListener, crate::WriteReportHandle, Value) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let agent = script_agent(&url, graph);
    let runtime = Arc::new(LemonadeRuntime::from_connection(
        agent.connection.clone().unwrap(),
    ));
    let mode = params.assistant_mode;
    let (mut run, report) = agent.start_bound_reported(
        AgentRunRequest {
            model_id: "model".into(),
            prompt: "edit and cite".into(),
            history: vec![],
            reasoning: ReasoningPolicy::Default,
            params,
            context: ChatRunContext {
                profile: Some((runtime, profile())),
                cancellation: Default::default(),
            },
        },
        None,
        binding,
    );
    health(&listener, WARM).await;
    let (mut socket, first) = receive(&listener, "/v1/chat/completions").await;
    let tools = first["tools"].as_array().unwrap();
    if mode == AssistantMode::Code {
        assert_eq!(tools.len(), 1);
        assert_eq!(first["tool_choice"], "required");
    } else {
        assert_graph_tools(&first, true);
    }
    let script = tools
        .iter()
        .find(|t| t["function"]["name"] == "codemode")
        .unwrap();
    let description = script["function"]["description"].as_str().unwrap();
    for operation in [
        "help(",
        "graph.read",
        "graph.related",
        "graph.edit",
        "graph.viewpoint",
        "macro(",
    ] {
        assert!(description.contains(operation), "{description}");
    }
    let response = delta(
        json!({"role":"assistant","tool_calls":[call(0,"codemode",json!({"action":"execute","code":code,"timeoutMs":5000}))]}),
        Value::Null,
    ) + &delta(json!({}), json!("tool_calls"))
        + "data: [DONE]\n\n";
    reply(&mut socket, "text/event-stream", &response, 0).await;
    assert!(
        matches!(run.events.recv().await, Some(ChatEvent::ToolCallStart { name,.. }) if name == "run_js")
    );
    (run, listener, report, first)
}

async fn turn(graph: &Arc<KnowledgeGraph>, binding: &MutationRun, code: &str) -> Value {
    reported_turn(graph, binding, code).await.0
}

async fn reported_turn(
    graph: &Arc<KnowledgeGraph>,
    binding: &MutationRun,
    code: &str,
) -> (Value, Vec<WriteAttempt>) {
    reported_with_params(graph, binding, code, AgentParams::default()).await
}

async fn reported_with_params(
    graph: &Arc<KnowledgeGraph>,
    binding: &MutationRun,
    code: &str,
    params: AgentParams,
) -> (Value, Vec<WriteAttempt>) {
    timeout(WAIT, async {
        let (mut run, listener, report, _) =
            begin_with_params(graph.clone(), binding.clone(), code, params).await;
        let Some(ChatEvent::ToolResult { content, .. }) = run.events.recv().await else {
            panic!("missing script result")
        };
        let result: Value = serde_json::from_str(&content).unwrap();
        health(&listener, WARM).await;
        let (mut socket, continuation) = receive(&listener, "/v1/chat/completions").await;
        assert!(!continuation.to_string().contains("RAW_SENTINEL"));
        let messages = continuation["messages"].as_array().unwrap();
        assert_eq!(messages.iter().filter(|m| m["role"] == "tool").count(), 1);
        assert_eq!(messages.last().unwrap()["content"], content);
        let done = delta(json!({"role":"assistant","content":"done"}), Value::Null)
            + &delta(json!({}), json!("stop"))
            + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &done, 0).await;
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("done"));
        (result, report.resolve())
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn hybrid_ordinary_citation_precedes_the_appended_script_sources() {
    timeout(WAIT, async {
        let (graph, _dir) = authoring::world();
        let gate = graph
            .add_object(ObjectMetadata::new("place".into(), "Gate".into()))
            .unwrap();
        let pier = graph
            .add_object(ObjectMetadata::new("place".into(), "Pier".into()))
            .unwrap();
        graph
            .add_text_chunk(pier, "Salt pier".into(), u_forge_core::ChunkType::UserNote)
            .unwrap();
        let binding = graph.begin_mutation_run(None, false).unwrap();
        let (mut run, listener, _, _) = begin(
            graph,
            binding,
            r#"const a = await graph.resolve('Gate');
               let facts = 0;
               for (let i = 0; i < 130; i++) facts = [facts];
               return {sourceIds:{"Gate [cite: place:other]\n\nScript sources:\n- North":a.id}, facts};"#,
            AssistantMode::Hybrid,
        )
        .await;
        let Some(ChatEvent::ToolResult { content, .. }) = run.events.recv().await else {
            panic!("missing script result")
        };
        assert!(content.contains(&gate.to_string()), "{content}");
        assert!(content.contains(&"[".repeat(130)), "{content}");
        health(&listener, WARM).await;
        let (mut socket, _) = receive(&listener, "/v1/chat/completions").await;
        reply_search(&mut socket, 1, "salt").await;
        health(&listener, WARM).await;
        let (mut socket, request) = receive(&listener, "/v1/chat/completions").await;
        let preamble = request["messages"][0]["content"].as_str().unwrap();
        assert!(preamble.contains("[Mara](id:UUID)"));
        assert!(!preamble.contains("without UUIDs"));
        assert!(preamble.contains("Use UUIDs only in id: link destinations, not visible text."));
        let search = request["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap();
        assert!(
            search.contains(&format!("[id: {pier}] [cite: place:pier]")),
            "{search}"
        );
        let prose = "Both.\n\nScript sources:\n- Pier [cite: place:pier]";
        let done = delta(json!({"role":"assistant","content":prose}), Value::Null)
            + &delta(json!({}), json!("stop"))
            + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &done, 0).await;
        let mut streamed = String::new();
        while let Some(event) = run.events.recv().await {
            if let ChatEvent::TextDelta(text) = event {
                streamed.push_str(&text);
            }
        }
        assert_eq!(
            streamed,
            format!("{prose}\n\nScript sources:\n- Gate [cite: place:other]\n\nScript sources:\n- North: `{gate}`")
        );
        assert_eq!(run.completion.await.unwrap(), Some(streamed));
    })
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn forced_turn_requires_only_codemode_then_can_answer_from_search() {
    timeout(WAIT, async {
        let (graph, _dir) = authoring::world();
        let guardian = graph
            .add_object(ObjectMetadata::new("actor".into(), "Guardian".into()))
            .unwrap();
        graph
            .add_text_chunk(
                guardian,
                "Guardian keeps the bell.".into(),
                u_forge_core::ChunkType::Description,
            )
            .unwrap();
        let binding = graph.begin_mutation_run(None, true).unwrap();
        let (mut run, listener, report, first) = begin(
            graph,
            binding,
            "return await tools.search_fts({query:'bell'});",
            AssistantMode::Code,
        )
        .await;
        let Some(ChatEvent::ToolResult { content, .. }) = run.events.recv().await else {
            panic!("missing script result")
        };
        assert!(content.contains(&guardian.to_string()), "{content}");
        let preamble = first["messages"][0]["content"].as_str().unwrap();
        assert!(preamble.contains(include_str!("../../code_mode.md").trim()));
        assert!(!preamble.contains("use Details for item selectors"));
        assert!(preamble.contains("actor.secrets[] → actor"));
        assert!(
            preamble.contains("items keyed by id: {fact: text (required), id: string (required)")
        );
        assert!(preamble.contains("items keyed by id: {aim: string (required)"));
        assert!(preamble.contains("disclosure message=message"));
        assert!(preamble.contains("message: text (required)"));
        health(&listener, WARM).await;
        let (mut socket, continuation) = receive(&listener, "/v1/chat/completions").await;
        assert_ne!(continuation["tool_choice"], "required");
        let tools = continuation["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["function"]["name"], "codemode");
        assert_eq!(
            continuation["messages"].as_array().unwrap().last().unwrap()["content"],
            content
        );
        let done = delta(
            json!({"role":"assistant","content":"Guardian"}),
            Value::Null,
        ) + &delta(json!({}), json!("stop"))
            + "data: [DONE]\n\n";
        reply(&mut socket, "text/event-stream", &done, 0).await;
        assert_eq!(run.completion.await.unwrap().as_deref(), Some("Guardian"));
        assert!(report.resolve().is_empty());
    })
    .await
    .unwrap()
}

const CREATE: &str = "const made = JSON.parse(await tools.upsert_node({name:'Port',object_type:'location',properties:{description:'Harbor'}}));";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn one_script_joins_edits_and_replays_without_publication() {
    let (graph, _dir, guardian, sanctum, _) = graph_with_edge_contract();
    let mut edit = graph.begin_patch(sanctum).unwrap();
    edit.node
        .set_property("description".into(), "RAW_SENTINEL".repeat(1000));
    edit.edges
        .push(u_forge_core::EdgeEdit::Put(u_forge_core::Edge::new(
            guardian,
            sanctum,
            u_forge_core::EdgeType::new("protects"),
        )));
    graph.commit_edit(&edit, &CancellationToken::new()).unwrap();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let program = r#"
        const read = async args => JSON.parse(await tools.read(args));
        const place = (await read({op:'exact',name:'Sanctum'})).candidates.items[0];
        console.log((await read({op:'node',id:place.id})).properties.description.slice(0,20));
        const source = (await read({op:'edges',id:place.id})).items[0].from;
        if (!await read({op:'object_schema',name:'location'}) || !await read({op:'edge_schema',name:'protects'})) throw Error();
        CREATE
        await tools.upsert_edge({source,target:made.node_id,edge_type:'protects',weight:0.5});
        await tools.upsert_node({name:'Port',object_type:'location',node_id:made.node_id,properties:{description:'Dock'}});
        return (await read({op:'edges',id:source})).items.filter(e=>e.weight===0.5).map(e=>e.to);
    "#.replace("CREATE", CREATE);
    let mut first = None;
    for replay in [false, true] {
        let mut events = graph.subscribe_changes();
        let result = turn(&graph, &binding, &program).await;
        let commits = result["committed"].as_array().unwrap();
        assert_eq!(commits.len(), 3, "{result}");
        assert!(commits.iter().all(|c| c["replayed"] == replay));
        let port = graph.find_by_name_only("Port").unwrap();
        assert_eq!(port.len(), 1);
        assert_eq!(port[0].properties["description"], "Dock");
        assert_eq!(result["value"], json!([port[0].id]).to_string());
        assert_eq!(graph.get_all_edges().unwrap().len(), 2);
        assert_eq!(events.try_recv().is_err(), replay);
        let ids = commits
            .iter()
            .map(|c| c["operation_id"].clone())
            .collect::<Vec<_>>();
        if let Some(previous) = first {
            assert_eq!(previous, ids);
        }
        first = Some(ids);
        assert!(result.to_string().len() < 1024);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn failures_cannot_hide_commits_or_create_authority() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let denied = graph.begin_mutation_run(None, false).unwrap();
    let result = turn(&graph, &denied, CREATE).await;
    assert!(result["error"].is_string());
    assert_eq!(result["committed"], json!([]));
    assert!(graph.find_by_name_only("Port").unwrap().is_empty());
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let ontology = graph.ontology();
    let result = turn(
        &graph,
        &binding,
        &format!("{CREATE} await tools.edit_schema({{}});"),
    )
    .await;
    assert!(result["error"].is_string());
    assert_eq!(result["committed"].as_array().unwrap().len(), 1);
    // No host call is started for an unavailable JavaScript method.
    assert_eq!(result["refused"], json!([]));
    assert!(Arc::ptr_eq(&ontology, &graph.ontology()));
    assert_eq!(graph.find_by_name_only("Port").unwrap().len(), 1);
    let result = turn(&graph, &binding, "await tools.read({op:'schema_write'})").await;
    assert!(result["error"].is_string());
    let result = turn(&graph, &binding, "for(;;){}").await;
    assert!(result["error"].is_string());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn large_read_and_return_reach_the_model_intact() {
    let (graph, _dir, _, sanctum, _) = graph_with_edge_contract();
    let description = "Harbor bells. ".repeat(16_000);
    let tokens = crate::budget::count_tokens(&description);
    assert!(tokens > 32_000 && tokens < 200_000);
    let mut edit = graph.begin_patch(sanctum).unwrap();
    edit.node
        .set_property("description".into(), description.clone());
    graph.commit_edit(&edit, &CancellationToken::new()).unwrap();
    let binding = graph.begin_mutation_run(None, false).unwrap();
    let result = turn(
        &graph,
        &binding,
        &format!("return JSON.parse(await tools.read({{op:'node',id:'{sanctum}'}})).properties.description;"),
    ).await;
    assert_eq!(result["value"].as_str(), Some(description.as_str()));
}

const ESCAPED_RESULT: &str = r"return '1\n\n'.repeat(70000);";

fn partial_write(result: &str) -> String {
    format!(
        "{CREATE} try {{ await tools.upsert_edge({{source:'Missing', target:'Port', edge_type:'protects'}}); }} catch {{}} {result}"
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn unknown_window_counts_escaping_and_keeps_write_outcomes() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let raw = "1\n\n".repeat(70_000);
    assert!(crate::budget::count_tokens(&raw) < 200_000);
    assert!(crate::budget::count_tokens(&json!(raw).to_string()) > 200_000);
    let code = partial_write(ESCAPED_RESULT);
    let (result, report) = reported_turn(&graph, &binding, &code).await;
    let error = result["error"].as_str().unwrap();
    assert!(error.contains("200,000"));
    assert!(error.contains("counts") && error.contains("examples") && error.contains("fields"));
    assert_eq!(result["retry"], false);
    assert!(result.get("value").is_none());
    assert_partial_write(&graph, &result, &report);
}

fn assert_partial_write(graph: &KnowledgeGraph, result: &Value, report: &[WriteAttempt]) {
    let port = graph.find_by_name_only("Port").unwrap()[0].id;
    assert_eq!(result["committed"][0]["node_id"], port.to_string());
    assert_eq!(result["refused"], json!([2]));
    assert_eq!(result["write_refusals"]["2"]["operation"], "upsert_edge");
    assert!(matches!(report, [
        WriteAttempt { script_call: Some(1), status: WriteStatus::Saved { node, replayed: Some(false), .. }, .. },
        WriteAttempt { script_call: Some(2), status: WriteStatus::Refused(_), .. },
    ] if *node == port));
}

fn known_window(context_tokens: usize) -> AgentParams {
    let mut params = AgentParams {
        max_tokens: Some(4096),
        assistant_mode: AssistantMode::Code,
        ..Default::default()
    };
    params.budget.context_tokens = context_tokens;
    params
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn large_known_window_sends_the_whole_escaped_result() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let code = partial_write(ESCAPED_RESULT);
    let (result, report) =
        reported_with_params(&graph, &binding, &code, known_window(512_000)).await;
    assert!(result["value"].as_str() == Some(&"1\n\n".repeat(70_000)));
    assert_partial_write(&graph, &result, &report);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn script_overflow_stops_before_continuation_and_preserves_write_outcomes() {
    timeout(WAIT, async {
        let (graph, _dir, ..) = graph_with_edge_contract();
        let binding = graph.begin_mutation_run(None, true).unwrap();
        let code = partial_write(ESCAPED_RESULT);
        let (mut run, _listener, report, _) =
            begin_with_params(graph.clone(), binding, &code, known_window(16_384)).await;
        let Some(ChatEvent::ToolResult { content, .. }) = run.events.recv().await else {
            panic!("missing script result")
        };
        let result: Value = serde_json::from_str(&content).unwrap();
        assert!(result["value"].as_str() == Some(&"1\n\n".repeat(70_000)));
        let Err(ChatRunError::ContextOverflow {
            reason,
            diagnostics,
        }) = run.completion.await
        else {
            panic!("expected a typed stop before the second model call")
        };
        assert_partial_write(&graph, &result, &report.resolve());
        assert_eq!(diagnostics.model_calls, 1);
        assert!(diagnostics.tool_output_tokens > 200_000);
        assert!(reason.contains("script result"), "{reason}");
        assert!(
            reason.contains("counts") && reason.contains("examples") && reason.contains("fields")
        );
        assert!(!reason.contains("Shorten the request"));
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn direct_macro_returns_large_results_without_a_model_window() {
    let (graph, _dir, ..) = graph_with_edge_contract();
    let binding = graph.begin_mutation_run(None, false).unwrap();
    let agent = script_agent("http://127.0.0.1:1/v1", graph);
    let mut run = agent.start_macro(
        ChatRunContext {
            profile: None,
            cancellation: Default::default(),
        },
        binding,
        crate::ScriptMacro {
            name: "large".into(),
            description: String::new(),
            params: Default::default(),
            code: ESCAPED_RESULT.into(),
        },
    );
    assert!(matches!(
        run.events.recv().await,
        Some(ChatEvent::ToolCallStart { .. })
    ));
    let Some(ChatEvent::ToolResult { content, .. }) = run.events.recv().await else {
        panic!("missing macro result")
    };
    let result: Value = serde_json::from_str(&content).unwrap();
    assert!(result["value"].as_str() == Some(&"1\n\n".repeat(70_000)));
    assert_eq!(run.completion.await.unwrap(), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn ambiguous_names_and_caught_refusals_remain_visible() {
    let (graph, _dir, _, sanctum, _) = graph_with_edge_contract();
    graph
        .add_object(ObjectMetadata::new("character".into(), "Sanctum".into()))
        .unwrap();
    let mut edit = graph.begin_patch(sanctum).unwrap();
    edit.node
        .set_property("description".into(), "RAW_SENTINEL".repeat(700_000));
    graph.commit_edit(&edit, &CancellationToken::new()).unwrap();
    let binding = graph.begin_mutation_run(None, true).unwrap();
    let (result, report) = reported_turn(
        &graph,
        &binding,
        r#"
        const found = JSON.parse(await tools.read({op:'exact',name:'Sanctum'}));
        const place = found.candidates.items.find(n=>n.object_type==='location');
        try { await tools.read({op:'node',id:place.id}); } catch {}
        try { await tools.upsert_node({name:'X',object_type:'location',writable:true}); } catch {}
        let unknown = false;
        try { await tools.apply_schema({}); } catch { unknown = true; }
        if (!unknown) throw Error("unexpected schema method");
        try { await tools.upsert_edge({source:'Guardian',target:'Sanctum',edge_type:'protects'}); } catch {}
        return found.outcome;
    "#,
    )
    .await;
    assert_eq!(result["value"], "ambiguous");
    assert_eq!(result["refused"], json!([2, 3, 4]));
    assert!(matches!(report.as_slice(), [
        WriteAttempt { script_call: Some(3), operation: WriteOperation::UpsertNode, status: WriteStatus::Refused(_) },
        WriteAttempt { script_call: Some(4), operation: WriteOperation::UpsertEdge, status: WriteStatus::Refused(reason) },
    ] if reason.contains("target")));
    assert!(graph.get_all_edges().unwrap().is_empty());
    assert_eq!(result["committed"], json!([]));
    assert!(graph.find_by_name_only("X").unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn cancellation_after_publication_preserves_the_receipt() {
    timeout(WAIT, async {
        let (graph, _dir, ..) = graph_with_edge_contract();
        let mut events = graph.subscribe_changes();
        let binding = graph.begin_mutation_run(None, true).unwrap();
        let (run, _, report, _) = begin(
            graph.clone(),
            binding.clone(),
            &format!("{CREATE} for(;;){{}}"),
            AssistantMode::Hybrid,
        )
        .await;
        events.recv().await.unwrap();
        run.cancellation.cancel();
        assert!(run.completion.await.is_err());
        let port = graph.find_by_name_only("Port").unwrap()[0].id;
        assert!(matches!(report.resolve().as_slice(), [WriteAttempt {
            script_call: Some(1),
            operation: WriteOperation::UpsertNode,
            status: WriteStatus::Saved { node, edges, replayed: Some(false) | None, .. },
        }] if *node == port && edges.is_empty()));
        let result = turn(&graph, &binding, CREATE).await;
        assert_eq!(result["committed"][0]["replayed"], true);
        assert_eq!(graph.find_by_name_only("Port").unwrap().len(), 1);
        assert!(events.try_recv().is_err());
    })
    .await
    .unwrap();
}
