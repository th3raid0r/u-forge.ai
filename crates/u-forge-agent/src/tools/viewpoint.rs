use std::sync::Arc;

use schemars::JsonSchema;
use serde::Deserialize;
use u_forge_core::{KnowledgeGraph, ObjectId, queue::CancellationToken};

use super::{ToolError, validation};

const UUID_PATTERN: &str = "^[0-9a-fA-F]{8}(-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}$";
const PAGE_SIZE: usize = 16;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ViewpointArgs {
    /// UUID of the person whose evidence to consider.
    #[schemars(regex(pattern = UUID_PATTERN))]
    pub viewpoint_id: String,
    /// Subject UUID. Omit for the immediate neighborhood.
    #[schemars(regex(pattern = UUID_PATTERN))]
    pub subject_id: Option<String>,
    /// Resume at next_offset from the same question. Default 0.
    #[serde(default)]
    pub offset: usize,
    /// Complete records per page. Default 16.
    #[schemars(range(min = 1, max = PAGE_SIZE))]
    pub limit: Option<usize>,
}

#[derive(Clone)]
pub struct ViewpointTool {
    graph: Arc<KnowledgeGraph>,
    cancellation: CancellationToken,
}

impl ViewpointTool {
    pub fn new(graph: Arc<KnowledgeGraph>, cancellation: CancellationToken) -> Self {
        Self {
            graph,
            cancellation,
        }
    }
}

fn parse_id(field: &str, value: &str) -> Result<ObjectId, ToolError> {
    ObjectId::parse_str(value)
        .map_err(|_| ToolError::Input(format!("{field} must be a UUID, not a name")))
}

impl ViewpointTool {
    pub(crate) const NAME: &'static str = validation::VIEWPOINT_NAME;

    pub async fn call(&self, raw: serde_json::Value) -> Result<String, ToolError> {
        let args: ViewpointArgs = validation::decode(Self::NAME, raw)?;
        let viewpoint = parse_id("viewpoint_id", &args.viewpoint_id)?;
        let subject = args
            .subject_id
            .as_deref()
            .map(|id| parse_id("subject_id", id))
            .transpose()?;
        let graph = self.graph.clone();
        let cancellation = self.cancellation.clone();
        tokio::select! {
            biased;
            _ = self.cancellation.cancelled() => Err(ToolError::Diagnostic("Viewpoint cancelled".into())),
            result = tokio::task::spawn_blocking(move || {
                if cancellation.is_cancelled() {
                    return Err(ToolError::Diagnostic("Viewpoint cancelled".into()));
                }
                let page = graph.viewpoint(Some(viewpoint), subject, args.offset, args.limit.unwrap_or(PAGE_SIZE))?;
                serde_json::to_string(&page).map_err(|e| ToolError::Diagnostic(format!("Viewpoint serialization failed: {e}")))
            }) => result.map_err(|e| ToolError::Diagnostic(format!("Viewpoint read failed: {e}")))?,
        }
    }
}
