//! Embedded migration seam. Keep it out of the desktop until the Forge tools
//! and conversation contract have been ported and compared with the RC.

use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context, Result, ensure};
use rpi_agent::{AgentBuilder, AgentMessage, AgentTool, ToolExecutionMode};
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

/// A fresh execution witness for each send or retry. Never infer execution
/// from tool availability, a previous transcript, or text emitted by the model.
async fn prompt(
    builder: impl FnOnce(Arc<AtomicBool>) -> AgentBuilder,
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
    let agent = builder(executed.clone())
        .tools(tools)
        .tool_execution(ToolExecutionMode::Sequential)
        .after_tool_call(Arc::new(move |call, _| {
            if call.tool_call.name == "codemode"
                && !call.is_error
                && call
                    .args
                    .get("action")
                    .is_none_or(|action| action == "execute")
                && call.args["code"].is_string()
            {
                witness.store(true, Ordering::Release);
            }
            Box::pin(async { None })
        }))
        .build()?;
    // ChatRunContext drops this future on Stop or receiver loss.
    struct Abort(rpi_agent::Agent);
    impl Drop for Abort {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let _abort = Abort(agent.clone());
    agent.prompt(text).await?;
    let state = agent.state();
    if let Some(error) = state.error_message {
        anyhow::bail!("{error}");
    }
    ensure!(
        mode != AssistantMode::Code || executed.load(Ordering::Acquire),
        "Code requires successful script execution for this message"
    );
    Ok(state.messages)
}

mod live;
mod read;
#[cfg(target_arch = "x86_64")]
pub(crate) mod saved;
mod staged;
mod tests;
mod transport;

fn world() -> Result<(tempfile::TempDir, Arc<u_forge_core::KnowledgeGraph>)> {
    use u_forge_core::{ChunkType, KnowledgeGraph, ObjectBuilder};
    let dir = tempfile::tempdir()?;
    let graph = Arc::new(KnowledgeGraph::new(dir.path())?);
    let node = ObjectBuilder::location(LOCATION.into()).add_to_graph(&graph)?;
    graph.add_text_chunk(node, "Coral reef".into(), ChunkType::UserNote)?;
    Ok((dir, graph))
}

const LOCATION: &str = "Quartz Petrel Observatory";
const SCRIPT: &str = "return await tools.search_fts({query:'coral'});";
