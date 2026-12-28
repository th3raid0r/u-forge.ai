//! Native Code uses the validated tools' evidence, never display text.
use super::*;
use crate::{GraphAgent, tools::code_mode::Stop};
use rpi_agent::AgentError;
use serde_json::Value;

pub(crate) struct ScriptSearch {
    fts: FtsSearchTool,
    hybrid: HybridSearchTool,
    semantic: SemanticSearchTool,
    cancellation: CancellationToken,
}

impl ScriptSearch {
    pub(crate) fn new(
        agent: &GraphAgent,
        cancellation: CancellationToken,
        generation_reserved: bool,
    ) -> Self {
        let (mut hybrid, mut semantic) = agent.search_tools();
        hybrid.context.generation_reserved = generation_reserved;
        semantic.context.generation_reserved = generation_reserved;
        Self {
            fts: FtsSearchTool::new(agent.graph.clone()),
            hybrid,
            semantic,
            cancellation,
        }
    }

    pub(crate) async fn call(&self, mut raw: Value) -> Result<String, AgentError> {
        // Drop the child on Pi interruption without cancelling a sibling read.
        let stop = Stop(self.cancellation.child_token());
        let mode = raw.as_object_mut().and_then(|args| args.remove("mode"));
        let operation = async {
            let evidence = match mode.as_ref().and_then(Value::as_str) {
                Some("fts") => {
                    let tool = self.fts.clone();
                    tokio::task::spawn_blocking(move || tool.evidence(raw))
                        .await
                        .map_err(|e| ToolError::Diagnostic(e.to_string()))??
                }
                Some("semantic") => {
                    let mut tool = self.semantic.clone();
                    tool.context.cancellation = stop.0.clone();
                    tool.evidence(raw).await.map_err(search_error)?
                }
                Some("hybrid") => {
                    let mut tool = self.hybrid.clone();
                    tool.context.cancellation = stop.0.clone();
                    tool.evidence(raw).await.map_err(search_error)?
                }
                _ => {
                    return Err(ToolError::Input(
                        "Use mode 'fts', 'semantic' or 'hybrid'.".into(),
                    ));
                }
            };
            serde_json::to_string(&evidence).map_err(|e| ToolError::Diagnostic(e.to_string()))
        };
        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => Err(AgentError::Abort),
            result = operation => result.map_err(AgentError::from),
        }
    }
}

// Keep validation feedback; transport and storage errors remain diagnostics.
fn search_error(error: anyhow::Error) -> ToolError {
    error
        .downcast::<ToolError>()
        .unwrap_or_else(ToolError::from)
}
