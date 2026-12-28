//! Embedded Pi host for Forge graph tools and saved programs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::{path::Path, sync::Arc};

use anyhow::{Context, Result, ensure};
use rpi_agent::{AgentContext, AgentLoopConfig, AgentMessage, AgentTool, ToolExecutionMode};
use rpi_extensions::{
    ActionBridge, NullDiagnostics, PluginToolAdapter, RuntimeActionHost, load_session_mixed,
};
use serde_json::Value;
use u_forge_core::AssistantMode;

// The default RuntimeActionHost::tool_program drives Pi's native nested calls.
// This embedder has no Pi CLI, editor or session manager.
struct ForgeHost;
macro_rules! host {
    ($($method:ident),*) => {
        #[async_trait::async_trait]
        impl RuntimeActionHost for ForgeHost {
            $(async fn $method(&self, _: Value) -> Result<Value, String> {
                Err(concat!(stringify!($method), " is not available in Forge").into())
            })*
        }
    };
}
host!(
    send_message,
    send_user_message,
    append_entry,
    set_session_name,
    get_active_tools,
    set_active_tools,
    set_model,
    get_thinking_level,
    set_thinking_level,
    compact,
    get_system_prompt,
    new_session,
    fork,
    navigate_tree,
    switch_session,
    reload
);

fn plugin(path: &Path) -> Result<Arc<dyn AgentTool>> {
    let bridge = ActionBridge::new(tokio::runtime::Handle::current(), Arc::new(ForgeHost));
    let session = load_session_mixed(&[], &[path.into()], Arc::new(NullDiagnostics), Some(bridge));
    let tool = session
        .tools()
        .into_iter()
        .find(|t| t.tool.name == "codemode")
        .context("native Pi Code Mode unavailable")?;
    Ok(Arc::new(PluginToolAdapter::from_registration(
        &tool,
        session.keepalive(),
    )))
}

pub(crate) fn code_plugin() -> Result<Arc<dyn AgentTool>> {
    #[cfg(test)]
    return plugin(Path::new(
        &std::env::var_os("UFORGE_TEST_PI_PLUGIN").context("native Pi Code Mode unavailable")?,
    ));
    #[cfg(not(test))]
    plugin(&asset::path()?)
}

fn loop_config(model: rpi_ai::Model) -> AgentLoopConfig {
    AgentLoopConfig {
        model,
        should_stop_after_turn: None,
        convert_to_llm: rpi_agent::hooks::default_convert_to_llm_fn(),
        convert_to_llm_incremental: None,
        transform_context: None,
        get_api_key: None,
        prepare_next_turn: None,
        after_tool_results: None,
        get_steering_messages: None,
        get_follow_up_messages: None,
        pending_message_count: None,
        before_tool_call: None,
        after_tool_call: None,
        provider_hooks: None,
        tool_execution: ToolExecutionMode::Sequential,
        thinking_level: rpi_ai::types::ThinkingLevel::Off,
        api_key: None,
        timeout: None,
        stream_idle_timeout: None,
        max_retries: None,
        max_retry_delay: None,
        cache_retention: Default::default(),
        session_id: None,
        signal: Default::default(),
    }
}

// The lower-level Pi loop takes our ToolProgram observer, unlike AgentBuilder.
struct Turn {
    context: AgentContext,
    config: AgentLoopConfig,
    emitter: Arc<dyn rpi_agent::AgentEmitter>,
    stream: rpi_agent::AsyncStreamFn,
}

impl Turn {
    fn new(model: rpi_ai::Model, stream: rpi_agent::AsyncStreamFn) -> Self {
        Self {
            context: AgentContext::new(vec![]),
            config: loop_config(model),
            emitter: Arc::new(rpi_agent::events::BroadcastEmitter::new(1).0),
            stream,
        }
    }
}

fn executes(name: &str, args: &Value) -> bool {
    name == "codemode"
        && args.get("action").is_none_or(|action| action == "execute")
        && args["code"].is_string()
}

/// A fresh execution witness for each send or retry. Never infer execution
/// from tool availability, a previous transcript, or text emitted by the model.
async fn prompt(
    builder: impl FnOnce(Arc<AtomicBool>) -> Turn,
    mode: AssistantMode,
    mut tools: Vec<Arc<dyn AgentTool>>,
    load: impl FnOnce() -> Result<Arc<dyn AgentTool>>,
    text: &str,
) -> Result<Vec<AgentMessage>> {
    match mode {
        AssistantMode::Tool => (),
        AssistantMode::Hybrid => tools.extend(load().ok()),
        AssistantMode::Code => tools.push(load()?),
    }
    let executed = Arc::new(AtomicBool::new(false));
    let witness = executed.clone();
    let mut turn = builder(executed.clone());
    turn.context.tools.extend(tools);
    let after = turn.config.after_tool_call.take();
    turn.config.after_tool_call = Some(Arc::new(move |call, signal| {
        let success = !call.is_error && executes(&call.tool_call.name, call.args);
        let update = after.as_ref().map(|hook| hook(call, signal));
        let witness = witness.clone();
        Box::pin(async move {
            let result = match update {
                Some(f) => f.await,
                None => None,
            };
            if success && !result.as_ref().is_some_and(|r| r.is_error == Some(true)) {
                witness.store(true, Ordering::Release);
            }
            result
        })
    }));
    // Dropping the ChatRunContext future also cancels Pi's nested tools.
    let _abort = turn.config.signal.clone().drop_guard();
    let messages = rpi_agent::run_agent_loop_with_stream(
        vec![AgentMessage::User(rpi_ai::UserMessage::new(
            text.to_owned(),
            0,
        ))],
        turn.context,
        turn.config,
        turn.emitter,
        turn.stream.into(),
    )
    .await?;
    ensure!(
        mode != AssistantMode::Code || executed.load(Ordering::Acquire),
        "Code requires successful script execution for this message"
    );
    Ok(messages)
}

#[cfg(not(test))]
mod asset;
#[cfg(test)]
mod live;
pub(crate) mod ordinary;
mod read;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod saved;
#[cfg(target_os = "linux")]
pub(crate) mod staged;
#[cfg(test)]
mod tests;
pub(crate) mod transport;

#[cfg(test)]
fn world() -> Result<(tempfile::TempDir, Arc<u_forge_core::KnowledgeGraph>)> {
    use u_forge_core::{ChunkType, KnowledgeGraph, ObjectBuilder};
    let dir = tempfile::tempdir()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let node = ObjectBuilder::location(LOCATION.into()).add_to_graph(&graph)?;
    graph.add_text_chunk(node, "Coral reef".into(), ChunkType::UserNote)?;
    Ok((dir, graph))
}

#[cfg(test)]
const LOCATION: &str = "Quartz Petrel Observatory";
#[cfg(test)]
const SCRIPT: &str = "return await tools.search_fts({query:'coral'});";
