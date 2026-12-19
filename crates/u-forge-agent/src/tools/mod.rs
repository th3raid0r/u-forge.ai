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

/// Error returned by all agent tools (reads and writes).
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ToolError(String);

impl From<anyhow::Error> for ToolError {
    fn from(error: anyhow::Error) -> Self {
        Self(format!("{error:#}"))
    }
}
