//! Rig-based agent tools for the u-forge knowledge graph.
//!
//! The crate exposes three searches, viewpoint and two mutations, plus
//! [`GraphAgent`] for running them through Lemonade's OpenAI-compatible API.
//! Tool metadata and argument validation are defined once in the internal tool
//! catalog so prompt-visible definitions, budget accounting, and Rig
//! registration cannot drift independently.

mod agent;
mod budget;
mod macros;
pub use macros::ScriptMacro;
#[cfg(target_os = "linux")]
mod native_search;
#[cfg(all(test, target_os = "linux"))]
mod pi;
mod report;
pub use report::{WriteAttempt, WriteOperation, WriteReportHandle, WriteStatus};
mod stream;
mod tools;

pub use agent::{AgentParams, GraphAgent, HistoryMessage, select_history_window};
pub use budget::{
    BoundedSchemaSummary, SchemaPriorityContext, TokenEstimate, bounded_schema_summary,
    count_tokens, estimate_tokens,
};
pub use stream::{AgentRunRequest, MutationDelivery, ScriptSources, script_sources};
pub use tools::{
    FtsSearchArgs, FtsSearchTool, HybridSearchArgs, HybridSearchTool, SemanticSearchArgs,
    SemanticSearchTool, ToolError, UpsertEdgeArgs, UpsertEdgeTool, UpsertNodeArgs, UpsertNodeTool,
    ViewpointArgs, ViewpointTool,
};

#[cfg(test)]
mod tests;
