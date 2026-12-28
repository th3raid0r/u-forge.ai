#[cfg(test)]
use super::*;
use crate::tools::validation;
#[cfg(test)]
use crate::{FtsSearchTool, ToolError};
#[cfg(test)]
use rpi_agent::{AgentError, AgentToolResult, LiveToolExposure, ToolResultPartial};
use rpi_ai::Tool;
#[cfg(test)]
use tokio_util::sync::CancellationToken;
#[cfg(test)]
use u_forge_core::{KnowledgeGraph, queue};

pub(super) fn schema(name: &str) -> Tool {
    let spec = validation::find(name).expect("registered Forge tool");
    Tool {
        name: spec.name.into(),
        description: spec.description.into(),
        parameters: rpi_ai::Schema::new(spec.parameters()),
        constrained_sampling: None,
    }
}

#[cfg(test)]
pub(super) struct Search {
    schema: Tool,
    tool: FtsSearchTool,
    mode: AssistantMode,
    parent: queue::CancellationToken,
    // Optional rendezvous for stopping a real nested read before Pi receives it.
    pub(super) pause: Option<tokio::sync::mpsc::Sender<CancellationToken>>,
}

#[cfg(test)]
impl Search {
    pub(super) fn new(
        graph: Arc<KnowledgeGraph>,
        mode: AssistantMode,
        parent: queue::CancellationToken,
    ) -> Self {
        Self {
            schema: schema(validation::FTS_NAME),
            tool: FtsSearchTool::new(graph),
            mode,
            parent,
            pause: None,
        }
    }
}

#[cfg(test)]
#[async_trait::async_trait]
impl AgentTool for Search {
    fn schema(&self) -> &Tool {
        &self.schema
    }
    fn label(&self) -> &str {
        &self.schema.name
    }
    fn exposure(&self) -> LiveToolExposure {
        if self.mode == AssistantMode::Code {
            LiveToolExposure::CodeMode
        } else {
            LiveToolExposure::Direct
        }
    }
    async fn execute(
        &self,
        _: &str,
        args: Value,
        signal: CancellationToken,
        _: Arc<dyn Fn(ToolResultPartial) + Send + Sync>,
    ) -> Result<AgentToolResult, AgentError> {
        if signal.is_cancelled() || self.parent.is_cancelled() {
            return Err(AgentError::Abort);
        }
        let search = self.tool.clone();
        let result = tokio::task::spawn_blocking(move || search.search(args))
            .await
            .map_err(|_| AgentError::Tool("Search worker failed".into()))?;
        if signal.is_cancelled() || self.parent.is_cancelled() {
            return Err(AgentError::Abort);
        }
        if let Some(pause) = &self.pause
            && result.is_ok()
        {
            pause
                .send(signal.clone())
                .await
                .map_err(|_| AgentError::Abort)?;
            signal.cancelled().await;
            return Err(AgentError::Abort);
        }
        result
            .map(AgentToolResult::text)
            .map_err(|error| match error {
                ToolError::Input(message) => AgentError::Tool(message),
                ToolError::Diagnostic(_) => AgentError::Tool("Keyword search failed".into()),
            })
    }
}
