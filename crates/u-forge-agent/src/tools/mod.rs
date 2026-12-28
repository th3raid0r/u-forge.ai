#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod code_mode;
pub(crate) mod mutation;
mod search;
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

/// The script bridge reuses ordinary reads but has its own sourceIds protocol.
pub(crate) struct ScriptRead;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadFormat {
    Ordinary,
    Script,
}

impl ReadFormat {
    fn from_context(context: &rig::tool::ToolContext) -> Self {
        if context.scope::<ScriptRead>().is_some() {
            Self::Script
        } else {
            Self::Ordinary
        }
    }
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

impl ToolError {
    fn into_rig(self) -> rig::tool::ToolExecutionError {
        match self {
            Self::Input(message) => rig::tool::ToolExecutionError::invalid_args(message),
            Self::Diagnostic(_) => rig::tool::ToolExecutionError::from_error(self),
        }
    }
}

impl From<anyhow::Error> for ToolError {
    fn from(error: anyhow::Error) -> Self {
        Self::Diagnostic(format!("{error:#}"))
    }
}
