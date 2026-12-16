//! Development-only MCP transport. The host selects one existing world.
use clap::{Arg, Command, value_parser};
use rmcp::{
    ServerHandler, ServiceExt, handler::server::wrapper::Parameters, model::CallToolResult, tool,
    tool_handler, tool_router, transport::stdio,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;
use u_forge_author::{
    Connect, Describe, Edges, Find, Insert, Issue, Node, Relationship, Targets, Types, Workspace,
    WorkspaceBinding,
};

struct Author(WorkspaceBinding);

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

impl Author {
    // SQLite and package verification are synchronous. Do not block the
    // protocol loop or keep an ontology snapshot between tool calls.
    async fn run<T: Serialize>(
        &self,
        operation: impl FnOnce(&Workspace) -> Result<T, Issue> + Send + 'static,
    ) -> CallToolResult {
        let binding = self.0.clone();
        let result = tokio::task::spawn_blocking(move || {
            let value = operation(&binding.reopen()?)?;
            serde_json::to_value(value).map_err(|e| Issue::new("serialization", e.to_string()))
        })
        .await
        .unwrap_or_else(|e| Err(Issue::new("internal", e.to_string())));
        match result {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::structured_error(json!({ "error": error })),
        }
    }
}

#[tool_router]
impl Author {
    /// Read active package and revision. Rediscover definitions after a revision change.
    #[tool]
    async fn status(&self, Parameters(_): Parameters<Empty>) -> CallToolResult {
        self.run(|w| Ok(json!(w.status()?))).await
    }

    /// List object and edge types with icon keys. Page with next_offset.
    #[tool]
    async fn types(&self, Parameters(input): Parameters<Types>) -> CallToolResult {
        self.run(move |w| Ok(w.types(input))).await
    }

    /// Inspect one object definition, required properties and resolved icon.
    #[tool]
    async fn describe(&self, Parameters(input): Parameters<Describe>) -> CallToolResult {
        self.run(move |w| w.describe(input)).await
    }

    /// Inspect one edge definition and its directed ID pairs.
    #[tool]
    async fn relationship(&self, Parameters(input): Parameters<Relationship>) -> CallToolResult {
        self.run(move |w| w.relationship(input)).await
    }

    /// List legal target types for a directed edge from a source type.
    #[tool]
    async fn targets(&self, Parameters(input): Parameters<Targets>) -> CallToolResult {
        self.run(move |w| w.targets(input)).await
    }

    /// Find candidate IDs by exact name; check outcome before choosing.
    #[tool]
    async fn find(&self, Parameters(input): Parameters<Find>) -> CallToolResult {
        self.run(move |w| w.find(input)).await
    }

    /// Read one node by ID.
    #[tool]
    async fn node(&self, Parameters(input): Parameters<Node>) -> CallToolResult {
        self.run(move |w| w.node(input)).await
    }

    /// List incident edges in their original direction.
    #[tool]
    async fn edges(&self, Parameters(input): Parameters<Edges>) -> CallToolResult {
        self.run(move |w| w.edges(input)).await
    }

    /// Create a new node at the expected revision. Returns committed ID; not idempotent.
    #[tool]
    async fn insert(&self, Parameters(input): Parameters<Insert>) -> CallToolResult {
        self.run(move |w| w.insert(input)).await
    }

    /// Create one directed edge between existing IDs at the expected revision.
    #[tool]
    async fn connect(&self, Parameters(input): Parameters<Connect>) -> CallToolResult {
        self.run(move |w| w.connect(input)).await
    }
}

#[tool_handler(name = "u-forge-author-mcp")]
impl ServerHandler for Author {}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let mut args = Command::new("u-forge-author-mcp")
        .arg(
            Arg::new("workspace")
                .long("workspace")
                .required(true)
                .value_parser(value_parser!(PathBuf)),
        )
        .get_matches();
    let root = args
        .remove_one::<PathBuf>("workspace")
        .expect("required workspace");
    let service = Author(WorkspaceBinding::bind(root)?).serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}
