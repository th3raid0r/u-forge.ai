use super::*;
use crate::stream::{AgentTools, drive_turns};
use rig::{
    AgentBuilder,
    agent::{AgentHook, HookContext, OutcomeAction, OutcomeEvent},
    http_client as http,
    providers::openai::OpenAIConfig,
    tool::ToolOutput,
};

struct ScriptCall(String);

impl http::HttpClientExt for ScriptCall {
    fn send(
        &self,
        request: http::Request<http::RequestBody>,
    ) -> impl Future<Output = http::Result<http::Response<http::BoxedStream>>> + 'static {
        let request = crate::stream::http::chat_body(request).unwrap();
        let last = request["messages"].as_array().unwrap().last().unwrap();
        let (message, reason) = if last["role"] == "tool" {
            (
                json!({"role":"assistant","content":"unexpected continuation"}),
                "stop",
            )
        } else {
            let script = call(0, "run_js", json!({"code": self.0}));
            (
                json!({"role":"assistant","tool_calls":[script]}),
                "tool_calls",
            )
        };
        let body =
            delta(message, Value::Null) + &delta(json!({}), json!(reason)) + "data: [DONE]\n\n";
        async move {
            let stream = futures::stream::once(async move { Ok(http::Bytes::from(body)) });
            Ok(http::Response::builder()
                .header("content-type", "text/event-stream")
                .body(Box::pin(stream) as http::BoxedStream)
                .unwrap())
        }
    }
}

// Expand one real move at the tool boundary. Timing 400 SQLite commits against
// the worker deadline would test machine speed instead of the continuation.
struct MoveBatch;

impl AgentHook for MoveBatch {
    async fn on_outcome(&self, _: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        let Some(result) = event.tool_result() else {
            return OutcomeAction::proceed();
        };
        let mut reply = result.output().as_json().unwrap().clone();
        let mut receipt = reply["committed"][0].clone();
        for edge in receipt["edges"].as_array_mut().unwrap() {
            edge["from_anchor"]["key"] = json!("a1".repeat(128));
        }
        let commits = reply["committed"].as_array_mut().unwrap();
        for _ in 1..400 {
            receipt["operation_id"] = json!(ObjectId::new_v4());
            receipt["edges"].as_array_mut().unwrap().reverse();
            commits.push(receipt.clone());
        }
        OutcomeAction::rewrite_tool_output(&event, ToolOutput::json(reply))
    }
}

async fn oversized_move_receipts(finish: &str) {
    let (graph, _dir, from, to) = world();
    let agent = script_agent("http://127.0.0.1:1/v1", graph.clone());
    let tools = AgentTools::new(
        graph.begin_mutation_run(None, true).unwrap(),
        graph.ontology(),
        CancellationToken::new(),
    );
    let report = tools.writes.handle(graph);
    let program = setup(from, to)
        + r#"
        const {version} = await row('a', 'a');
        await edit({op:'move', edge:key('a','a'), version, to:end(to,'b')});
        try { await edit({op:'link', edge:key('a','missing')}); } catch {}
    "# + finish;
    let params = AgentParams {
        assistant_mode: AssistantMode::Code,
        ..Default::default()
    };
    let budget = agent.prepare_budget("edit", &params);
    let host = agent.code_host(agent.worker.as_ref().unwrap(), &tools);
    let model = OpenAIConfig::new("unused")
        .connect(ScriptCall(program))
        .chat("model");
    let rig = AgentBuilder::new(model)
        .tool(host)
        .add_hook(MoveBatch)
        .add_hook(budget.clone())
        .build();
    let mut run = ChatRunContext {
        profile: None,
        cancellation: tools.cancellation,
    }
    .start(move |sink| async move {
        drive_turns(rig.prompt("edit").max_turns(2).stream(), &sink, &budget).await
    });
    let Some(ChatEvent::ToolCallStart { .. }) = run.events.recv().await else {
        panic!("expected script call: {:?}", run.completion.await)
    };
    let Some(ChatEvent::ToolResult { content, .. }) = run.events.recv().await else {
        panic!("missing script result")
    };
    let reply: Value = serde_json::from_str(&content).unwrap();
    assert_eq!(reply["committed"].as_array().unwrap().len(), 400);
    assert_eq!(reply["refused"], json!([3]));
    let tokens = crate::budget::count_tokens(&content);
    assert!(tokens > 200_000);
    let outcome = run.completion.await;
    let Err(ChatRunError::ContextOverflow {
        diagnostics,
        reason,
    }) = outcome
    else {
        panic!("expected a context stop for {tokens} tokens: {outcome:?}")
    };
    assert_eq!(diagnostics.model_calls, 1);
    assert_eq!(diagnostics.tool_output_tokens, tokens);
    assert!(
        reason.contains("receipts") && reason.contains("saved edits"),
        "{reason}"
    );
    assert!(!reason.contains("fields") && !content.contains("relevant fields"));
    assert!(matches!(report.resolve().as_slice(), [
        WriteAttempt { status: WriteStatus::Saved { operation_id, edges, .. }, .. },
        WriteAttempt { status: WriteStatus::Refused(reason), .. },
    ] if reply["committed"][0]["operation_id"] == *operation_id
        && reply["committed"][0]["edges"] == json!(edges)
        && reply["write_refusals"]["3"]["reason"] == *reason));
    if finish.starts_with("throw") {
        assert!(
            reply["error"]
                .as_str()
                .unwrap()
                .contains("JavaScript failed")
        );
        assert_eq!(reply["retry"], false);
    } else {
        assert_eq!(reply["value"], "400");
    }
    eprintln!("{finish} 400 move receipts, one refusal, {tokens} estimated tokens, one model call");
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn unknown_window_stops_on_receipts_after_return() {
    timeout(WAIT, oversized_move_receipts("return 400;"))
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "make test-rig-code-mode builds the trusted sibling"]
async fn unknown_window_stops_on_receipts_after_throw() {
    timeout(WAIT, oversized_move_receipts("throw Error();"))
        .await
        .unwrap();
}
