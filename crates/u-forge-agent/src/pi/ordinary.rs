//! One catalog and one bound graph authority for direct tools and Pi children.
use super::*;
use crate::{GraphAgent, ToolError, stream::AgentTools, tools::validation};
use rpi_agent::{AgentError, AgentToolResult, LiveToolExposure, ToolResultPartial};
use rpi_ai::Tool;
use tokio_util::sync::CancellationToken;

// Direct-only Tool (also Hybrid without a plugin), Hybrid or Code with
// native bindings, and standalone scripts without a generation grant.
#[derive(Clone, Copy)]
pub(crate) enum Invocation {
    Tool,
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Assistant {
        direct: bool,
    },
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    Saved,
}

struct Ordinary {
    schema: Tool,
    agent: GraphAgent,
    tools: AgentTools,
    invocation: Invocation,
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    nested: Option<Arc<dyn AgentTool>>,
}

pub(crate) fn install(
    target: &mut Vec<Arc<dyn AgentTool>>,
    agent: &GraphAgent,
    tools: &AgentTools,
    invocation: Invocation,
) {
    let documents = agent
        .documents
        .as_ref()
        .map_or(&[][..], |_| validation::DOCUMENT_TOOLS);
    for spec in validation::catalog().iter().chain(documents) {
        let mut schema = read::schema(spec.name);
        // Pi coerces typed properties before execution. Keep the raw object
        // for Forge validation and repeat detection (and nested writes' {input}
        // wrapper). The provider receives the exact catalog schema separately.
        schema.parameters = rpi_ai::Schema::new(serde_json::json!({"type":"object"}));
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        let nested = target
            .iter()
            .position(|tool| tool.schema().name == spec.name)
            .map(|index| target.remove(index));
        target.push(Arc::new(Ordinary {
            schema,
            agent: agent.clone(),
            tools: tools.clone(),
            invocation,
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            nested,
        }));
    }
}

impl Ordinary {
    async fn dispatch(&self, args: Value) -> Result<String, ToolError> {
        // Hybrid exposes the same registered searches both directly and
        // inside a script. Only direct evidence gets symbolic cite markers.
        let script = rpi_agent::tool_program_observation::current_observation().is_some();
        let agent = &self.agent;
        let token = self.tools.cancellation.clone();
        match self.schema.name.as_str() {
            validation::LIST_DOCUMENTS | validation::SEARCH_DOCUMENTS => {
                let library = agent.documents.as_ref().expect("installed with library");
                use crate::tools::documents::{Caller, dispatch};
                let caller = match self.invocation {
                    Invocation::Tool => Caller::Direct,
                    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
                    Invocation::Assistant { .. } | Invocation::Saved => Caller::Script,
                };
                #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
                let stop = crate::tools::code_mode::Stop(token.child_token());
                #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
                let token = stop.0.clone();
                dispatch(
                    library,
                    &self.schema.name,
                    args,
                    caller,
                    agent.document_standard.as_deref(),
                    &token,
                )
                .await
            }
            validation::FTS_NAME => {
                let search = crate::FtsSearchTool::new(agent.graph.clone());
                let search = if script { search.for_script() } else { search };
                let progress = self.tools.progress.clone();
                tokio::task::spawn_blocking(move || search.search_for_turn(args, progress.as_ref()))
                    .await
                    .map_err(|e| ToolError::Diagnostic(e.to_string()))?
            }
            validation::VIEWPOINT_NAME => {
                crate::ViewpointTool::new(agent.graph.clone(), token)
                    .call(args)
                    .await
            }
            validation::HYBRID_NAME => {
                let search = agent.search_tools().0;
                let search = if script { search.for_script() } else { search };
                search
                    .observe(self.tools.progress.clone())
                    .with_cancellation(token)
                    .call(args)
                    .await
            }
            validation::SEMANTIC_NAME => {
                let search = agent.search_tools().1;
                let search = if script { search.for_script() } else { search };
                search
                    .observe(self.tools.progress.clone())
                    .with_cancellation(token)
                    .call(args)
                    .await
            }
            validation::UPSERT_NODE_NAME => agent.mutation_tools(&self.tools).0.call(args).await,
            validation::UPSERT_EDGE_NAME => agent.mutation_tools(&self.tools).1.call(args).await,
            _ => unreachable!("catalog tool"),
        }
    }
}

#[async_trait::async_trait]
impl AgentTool for Ordinary {
    fn schema(&self) -> &Tool {
        &self.schema
    }
    fn label(&self) -> &str {
        &self.schema.name
    }
    fn exposure(&self) -> LiveToolExposure {
        match self.invocation {
            Invocation::Tool => LiveToolExposure::Direct,
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            Invocation::Assistant { direct: true }
                if !validation::DOCUMENT_TOOLS
                    .iter()
                    .any(|s| s.name == self.schema.name) =>
            {
                LiveToolExposure::Direct
            }
            #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
            _ => LiveToolExposure::CodeMode,
        }
    }
    async fn execute(
        &self,
        id: &str,
        args: Value,
        signal: CancellationToken,
        update: Arc<dyn Fn(ToolResultPartial) + Send + Sync>,
    ) -> Result<AgentToolResult, AgentError> {
        if signal.is_cancelled() || self.tools.cancellation.is_cancelled() {
            return Err(AgentError::Abort);
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if let Some(child) = &self.nested
            && rpi_agent::tool_program_observation::current_observation().is_some()
        {
            return child.execute(id, args, signal, update).await;
        }
        tokio::select! {
            biased;
            _ = signal.cancelled() => Err(AgentError::Abort),
            result = self.dispatch(args) => result.map(AgentToolResult::text).map_err(AgentError::from),
        }
    }
}
