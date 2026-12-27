use super::*;
use rpi_agent::async_stream_fn;
use rpi_ai::{
    Provider,
    providers::faux::{FauxProvider, FauxScript, FauxStep},
};
use serde_json::json;

#[test]
fn continuation_refits_the_loaded_window_and_keeps_the_snapshot() -> Result<()> {
    use rpi_ai::{Context, Message, UserMessage};
    let (_dir, graph) = world()?;
    let snapshot = transport::Snapshot {
        model: "selected-model".into(),
        ontology: graph.ontology(),
        reasoning: u_forge_core::ReasoningPolicy::Disabled,
        params: crate::AgentParams {
            seed: Some(7),
            temperature: Some(0.25),
            max_tokens: Some(8192),
            assistant_mode: AssistantMode::Code,
            ..Default::default()
        },
        prompt: "coral".into(),
    };
    let mut context = Context::new(vec![Message::User(UserMessage::new("coral", 0))]);
    let (first, initial) = snapshot.fit(&context, Some(2048))?;
    context.messages.extend(serde_json::from_value::<Vec<Message>>(json!([
        {"role":"assistant","api":"openai-completions","provider":"lemonade","model":"selected-model","timestamp":0,
          "content":[{"type":"toolCall","id":"c1","name":"codemode","arguments":{"code":SCRIPT}}],
          "usage":rpi_ai::Usage::zero(),"stopReason":"tooluse"},
        {"role":"toolResult","toolCallId":"c1","toolName":"codemode","content":[{"type":"text","text":LOCATION.repeat(30)}],"isError":false,"timestamp":0}
    ]))?);
    let (next, continued) = snapshot.fit(&context, Some(2048))?;
    assert!(continued > initial && next["max_tokens"].as_u64() < first["max_tokens"].as_u64());
    assert!(continued + next["max_tokens"].as_u64().unwrap() as usize <= 2048);
    assert_eq!(next["messages"][2]["tool_call_id"], "c1");
    assert_eq!(next["messages"][2]["content"], LOCATION.repeat(30));
    for key in ["temperature", "seed", "model", "enable_thinking", "tools"] {
        assert_eq!(next[key], first[key]);
    }
    assert_eq!(first["tool_choice"], "required");
    assert!(next.get("tool_choice").is_none());
    assert!(snapshot.fit(&context, Some(continued - 1)).is_err());
    Ok(())
}

fn scripted(mut steps: Vec<FauxStep>) -> AgentBuilder {
    steps.push(FauxStep::text("answer"));
    let script = FauxScript::new();
    script.set_responses(steps);
    let provider = FauxProvider::new(script);
    AgentBuilder::new()
        .model(provider.default_model().clone())
        .async_stream_fn(async_stream_fn(move |model, context, opts| {
            let provider = provider.clone();
            Box::pin(async move { provider.stream_simple(model, context, opts).await })
        }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn nested_read_reaches_sqlite_and_hybrid_keeps_direct_search() -> Result<()> {
    let (_dir, graph) = world()?;
    for mode in [
        AssistantMode::Code,
        AssistantMode::Hybrid,
        AssistantMode::Tool,
    ] {
        let search = Arc::new(read::Search::new(
            graph.clone(),
            mode,
            u_forge_core::queue::CancellationToken::new(),
        ));
        let steps = if mode == AssistantMode::Code {
            vec![
                FauxStep::tool_call("codemode", json!({"action":"list"})),
                FauxStep::tool_call("codemode", json!({"action":"execute","code":SCRIPT})),
            ]
        } else {
            vec![FauxStep::tool_call("search_fts", json!({"query":"coral"}))]
        };
        let history = prompt(
            |_| scripted(steps),
            mode,
            vec![search],
            || {
                if mode == AssistantMode::Code {
                    native()
                } else {
                    anyhow::bail!("unavailable")
                }
            },
            "read",
        )
        .await?;
        assert!(
            history.iter().any(
                |msg| matches!(msg,AgentMessage::ToolResult(r) if !r.is_error &&
            rpi_ai::Content::text_only(&r.content, "").contains(LOCATION))
            ),
            "{history:?}"
        );
    }
    Ok(())
}

fn native() -> Result<Arc<dyn AgentTool>> {
    plugin(Path::new(&std::env::var("UFORGE_TEST_PI_PLUGIN")?))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "make test-pi-code-mode builds the native plugin"]
async fn code_requires_execution_not_listing_failure_or_a_previous_message() -> Result<()> {
    let execute = FauxStep::tool_call("codemode", json!({"code":"return 6 * 7;"}));
    let history = prompt(
        |_| scripted(vec![execute]),
        AssistantMode::Code,
        vec![],
        native,
        "compute",
    )
    .await?;
    assert!(
        history
            .iter()
            .any(|m| matches!(m, AgentMessage::ToolResult(r)
        if !r.is_error && r.details.as_ref().unwrap()["result"] == 42)),
        "{history:?}"
    );
    for steps in [
        vec![],
        vec![FauxStep::tool_call("codemode", json!({"action":"list"}))],
        vec![FauxStep::tool_call(
            "codemode",
            json!({"code":"throw Error('failed');"}),
        )],
    ] {
        let error = prompt(
            |_| scripted(steps).messages(history.clone()),
            AssistantMode::Code,
            vec![],
            native,
            "retry",
        )
        .await
        .unwrap_err();
        assert!(
            error.to_string().contains("requires successful script"),
            "{error:#}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn only_code_depends_on_script_readiness() -> Result<()> {
    let missing = || plugin(Path::new("/missing/rpi-codemode.so"));
    prompt(
        |_| scripted(vec![]),
        AssistantMode::Tool,
        vec![],
        || panic!("Tool probed the plugin"),
        "read",
    )
    .await?;
    prompt(
        |_| scripted(vec![]),
        AssistantMode::Hybrid,
        vec![],
        missing,
        "read",
    )
    .await?;
    assert!(
        prompt(
            |_| scripted(vec![]),
            AssistantMode::Code,
            vec![],
            missing,
            "read"
        )
        .await
        .is_err()
    );
    Ok(())
}
