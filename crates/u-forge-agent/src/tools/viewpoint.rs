use std::sync::Arc;

use rig::tool::{Tool, ToolContext};
use schemars::JsonSchema;
use serde::Deserialize;
use u_forge_core::{KnowledgeGraph, ObjectId, queue::CancellationToken};

use super::{ReadFormat, ToolError, validation};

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
    format: ReadFormat,
}

impl ViewpointTool {
    pub fn new(graph: Arc<KnowledgeGraph>, cancellation: CancellationToken) -> Self {
        Self {
            graph,
            cancellation,
            format: ReadFormat::Ordinary,
        }
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
    pub(crate) fn for_script(mut self) -> Self {
        self.format = ReadFormat::Script;
        self
    }
}

fn parse_id(field: &str, value: &str) -> Result<ObjectId, ToolError> {
    ObjectId::parse_str(value)
        .map_err(|_| ToolError::Input(format!("{field} must be a UUID, not a name")))
}

impl Tool for ViewpointTool {
    const NAME: &'static str = validation::VIEWPOINT_NAME;
    type Error = ToolError;
    type Args = serde_json::Value;
    type Output = String;

    fn map_error(&self, error: Self::Error) -> rig::tool::ToolExecutionError {
        error.into_rig()
    }

    fn description(&self) -> String {
        validation::find(Self::NAME)
            .expect("registered viewpoint")
            .description
            .into()
    }

    fn parameters(&self) -> serde_json::Value {
        validation::find(Self::NAME)
            .expect("registered viewpoint")
            .parameters()
    }

    async fn call(&self, _: &mut ToolContext, raw: Self::Args) -> Result<String, ToolError> {
        let format = self.format;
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
                let limit = args.limit.unwrap_or(PAGE_SIZE);
                let page = match format {
                    ReadFormat::Ordinary => graph.cited_viewpoint(viewpoint, subject, args.offset, limit),
                    ReadFormat::Script => graph.viewpoint(Some(viewpoint), subject, args.offset, limit),
                }?;
                serde_json::to_string(&page).map_err(|e| ToolError::Diagnostic(format!("Viewpoint serialization failed: {e}")))
            }) => result.map_err(|e| ToolError::Diagnostic(format!("Viewpoint read failed: {e}")))?,
        }
    }
}
