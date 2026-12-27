use super::*;
use rpi_agent::async_stream_fn;
use rpi_ai::{
    Provider,
    providers::faux::{FauxProvider, FauxScript, FauxStep},
};
use serde_json::json;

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
            scripted(steps),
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
        scripted(vec![execute]),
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
            scripted(steps).messages(history.clone()),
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
        scripted(vec![]),
        AssistantMode::Tool,
        vec![],
        || panic!("Tool probed the plugin"),
        "read",
    )
    .await?;
    prompt(
        scripted(vec![]),
        AssistantMode::Hybrid,
        vec![],
        missing,
        "read",
    )
    .await?;
    assert!(
        prompt(
            scripted(vec![]),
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
