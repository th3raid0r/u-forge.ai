//! Feed a large batch through the native tool hook before the continuation fit.
use super::*;
use crate::{
    GraphAgent, WriteAttempt, WriteStatus,
    stream::AgentTools,
    tests::ordinary::{
        call,
        code_mode::precise::{setup, world},
        delta, receive, reply,
    },
};
use rpi_agent::TextContentOrImage;
use tokio::{
    net::TcpListener,
    time::{Duration, timeout},
};
use u_forge_core::{
    ObjectId,
    lemonade::{ChatEvent, ChatRunContext, ChatRunError},
    queue::{CancellationToken, InferenceQueueBuilder},
};

// Expand one real move after Forge supplies the authoritative result. The
// native tree cannot issue 400 writes; this exercises the reply boundary.
fn expand_receipts(turn: &mut Turn) {
    let after = turn.config.after_tool_call.take().unwrap();
    turn.config.after_tool_call = Some(Arc::new(move |call, signal| {
        let update = after(call, signal);
        Box::pin(async move {
            let mut update = update.await?;
            let [TextContentOrImage::Text(content)] = update.content.as_deref_mut().unwrap() else {
                panic!("expected a single script result")
            };
            let mut reply: Value = serde_json::from_str(&content.text).unwrap();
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
            content.text = reply.to_string();
            Some(update)
        })
    }));
}

async fn oversized_move_receipts(finish: &str) {
    let (graph, _dir, from, to) = world();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let agent = GraphAgent::new(
        &format!("http://{}/v1", listener.local_addr().unwrap()),
        graph.clone(),
        Arc::new(InferenceQueueBuilder::new().build()),
        None,
        "system",
    )
    .unwrap();
    let request = snapshot(&graph);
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
    let mut run = ChatRunContext {
        profile: None,
        cancellation: tools.cancellation.clone(),
    }
    .start_assistant(move |mut sink| async move {
        let budget = agent.prepare_budget(&request.prompt, &request.params);
        let chat = sink
            .agent_chat(agent.connection.clone().unwrap(), &request.model)
            .await
            .unwrap();
        let result = transport::drive_with(
            request,
            transport::Route::Ordinary(Box::new(chat), None),
            &sink,
            &budget,
            Some(native().unwrap()),
            |turn| {
                saved::install(turn, &agent, &tools, budget.clone());
                expand_receipts(turn);
            },
        )
        .await;
        transport::finish(result, &budget, &sink).await
    });
    let (mut socket, _) = receive(&listener, "/v1/chat/completions").await;
    let script = call(0, "codemode", json!({"action":"execute","code":program}));
    let response = delta(
        json!({"role":"assistant","tool_calls":[script]}),
        Value::Null,
    ) + &delta(json!({}), json!("tool_calls"))
        + "data: [DONE]\n\n";
    reply(&mut socket, "text/event-stream", &response, 0).await;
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
            reply["error"].as_str().unwrap().contains("after move"),
            "{:?}",
            reply["error"]
        );
        assert_eq!(reply["retry"], false);
    } else {
        assert_eq!(reply["value"], "400");
    }
    eprintln!("{finish} 400 move receipts, one refusal, {tokens} estimated tokens, one model call");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn unknown_window_stops_on_receipts_after_return() {
    timeout(
        Duration::from_secs(30),
        oversized_move_receipts("return 400;"),
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn unknown_window_stops_on_receipts_after_throw() {
    timeout(
        Duration::from_secs(30),
        oversized_move_receipts("throw Error(\"after move\");"),
    )
    .await
    .unwrap();
}
