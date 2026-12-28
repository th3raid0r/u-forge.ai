#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod code_mode;
pub(crate) mod documents;
pub(crate) mod mutation;
mod search;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) use search::script::ScriptSearch;
mod viewpoint;
pub use viewpoint::{ViewpointArgs, ViewpointTool};
pub(crate) mod validation;

pub use mutation::{UpsertEdgeArgs, UpsertEdgeTool, UpsertNodeArgs, UpsertNodeTool};
pub use search::{
    FtsSearchArgs, FtsSearchTool, HybridSearchArgs, HybridSearchTool, SemanticSearchArgs,
    SemanticSearchTool,
};

#[cfg(test)]
pub(crate) use mutation::{preflight_edge_contract, preflight_node_properties, resolve_node};
#[cfg(test)]
pub(crate) use search::append_evidence;
#[cfg(any(test, target_os = "linux"))]
pub(crate) use search::format_search_response;

/// Cancel outstanding work if Pi drops this tool's future. Use a child
/// token so a dropped queue receiver cannot cancel the enclosing run.
pub(crate) struct Stop(pub(crate) u_forge_core::queue::CancellationToken);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// The script bridge reuses ordinary reads but has its own sourceIds protocol.
#[derive(Clone, Copy)]
pub(crate) enum ReadFormat {
    Ordinary,
    Script,
}

/// Error returned by all agent tools (reads and writes).
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// Validation feedback the caller can act on.
    #[error("{0}")]
    Input(String),
    /// Storage and provider details must not cross the model boundary.
    #[error("{0}")]
    Diagnostic(String),
}

impl From<ToolError> for rpi_agent::AgentError {
    fn from(error: ToolError) -> Self {
        match error {
            ToolError::Input(message) => Self::Tool(message),
            ToolError::Diagnostic(_) => Self::Tool("Graph operation failed".into()),
        }
    }
}

impl From<anyhow::Error> for ToolError {
    fn from(error: anyhow::Error) -> Self {
        Self::Diagnostic(format!("{error:#}"))
    }
}
