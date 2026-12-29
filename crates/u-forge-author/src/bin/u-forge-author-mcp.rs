//! Development-only MCP transport. The host selects one scratch destination.
use clap::{Arg, ArgAction, Command, value_parser};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::{RoleServer, service::RequestContext};
use rmcp::{
    ServerHandler, ServiceExt, handler::server::wrapper::Parameters, model::CallToolResult, tool,
    tool_handler, tool_router, transport::stdio,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use u_forge_author::{
    Approval, Backfill, Connect, CreateWorld, Creation, Describe, DraftId, Edges, Edit, EmbedQuery,
    ExactRelationship, Export, Find, Fts, ImportWorld, Insert, Inspect, Issue, Node, Relationship,
    ReplaceRelationship, Rerank, SchemaOperation, SearchSession, Semantic, Session, Start, Targets,
    Types, UpdateProperties, UpdateRelationship, ValidateWorld, Viewpoint, Workspace,
    WorkspaceBinding,
};
use u_forge_core::{AppConfig, queue::CancellationToken};

enum Destination {
    New(Creation),
    Bound(WorkspaceBinding),
}

impl Destination {
    fn pending(&mut self) -> Result<&mut Creation, Issue> {
        match self {
            Self::New(creation) => Ok(creation),
            Self::Bound(_) => Err(Issue::new(
                "already_created",
                "Universe already created; check status",
            )),
        }
    }
}

struct Author {
    destination: Arc<Mutex<Destination>>,
    session: Option<Arc<Mutex<Session>>>,
    handoff: Option<PathBuf>,
    search: Arc<SearchSession>,
    router: ToolRouter<Self>,
}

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
        let destination = self.destination.clone();
        Self::blocking(move || {
            let binding = match &*lock(&destination)? {
                Destination::Bound(binding) => binding.clone(),
                Destination::New(_) => {
                    return Err(Issue::new(
                        "not_created",
                        "Create or import the host-selected universe first",
                    ));
                }
            };
            let value = operation(&binding.reopen()?)?;
            serde_json::to_value(value).map_err(|e| Issue::new("serialization", e.to_string()))
        })
        .await
    }

    // A cancelled or dropped MCP request revokes core's commit permit even
    // when the blocking worker is still running.
    async fn cancellable<T: Serialize>(
        &self,
        context: RequestContext<RoleServer>,
        operation: impl FnOnce(&Workspace, CancellationToken) -> Result<T, Issue> + Send + 'static,
    ) -> CallToolResult {
        Self::with_cancel(context, |token| {
            self.run(move |world| operation(world, token))
        })
        .await
    }

    async fn with_cancel<F: Future<Output = CallToolResult>>(
        context: RequestContext<RoleServer>,
        run: impl FnOnce(CancellationToken) -> F,
    ) -> CallToolResult {
        struct Cancel(CancellationToken);
        impl Drop for Cancel {
            fn drop(&mut self) {
                self.0.cancel();
            }
        }
        let cancel = Cancel(CancellationToken::new());
        let token = cancel.0.clone();
        let job = run(token);
        tokio::pin!(job);
        tokio::select! {
            biased;
            _ = context.ct.cancelled() => {
                cancel.0.cancel();
                job.await
            }
            result = &mut job => result,
        }
    }

    // Keep SQLite and projection on the blocking worker, even when the
    // operation also awaits a provider.
    async fn search_job(
        &self,
        context: RequestContext<RoleServer>,
        operation: impl AsyncFnOnce(
            &SearchSession,
            &Workspace,
            CancellationToken,
        ) -> Result<serde_json::Value, Issue>
        + Send
        + 'static,
    ) -> CallToolResult {
        let search = self.search.clone();
        self.cancellable(context, move |world, token| {
            tokio::runtime::Handle::current().block_on(operation(&search, world, token))
        })
        .await
    }

    async fn schema(&self, operation: SchemaOperation) -> CallToolResult {
        let session = self.session.clone();
        Self::blocking(move || {
            let session = session
                .ok_or_else(|| Issue::new("denied", "Schema authoring disabled at launch"))?;
            lock(&session)?.execute(operation)
        })
        .await
    }

    async fn blocking(
        operation: impl FnOnce() -> Result<serde_json::Value, Issue> + Send + 'static,
    ) -> CallToolResult {
        let result = tokio::task::spawn_blocking(operation)
            .await
            .unwrap_or_else(|e| Err(Issue::new("internal", e.to_string())));
        match result {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::structured_error(json!({ "error": error })),
        }
    }
}

fn lock<T>(state: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>, Issue> {
    state
        .lock()
        .map_err(|_| Issue::new("internal", "Session unavailable"))
}

#[tool_router(router = export_router)]
impl Author {
    /// Export all GM facts, including secrets, to the host's new directory. Includes the current editable schema.
    #[tool]
    async fn export_world(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(_): Parameters<Empty>,
    ) -> CallToolResult {
        let output = self.handoff.clone();
        self.cancellable(context, move |world, cancel| {
            let path = output.ok_or_else(|| Issue::new("denied", "No export grant"))?;
            world.export_world(&path, &cancel)
        })
        .await
    }
}

#[tool_router(router = import_router)]
impl Author {
    /// Import the host-selected GM handoff into a new workspace. No digest required. Never merges.
    #[tool]
    async fn import_world(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(input): Parameters<ImportWorld>,
    ) -> CallToolResult {
        let source = self.handoff.clone();
        let destination = self.destination.clone();
        Self::with_cancel(context, move |cancel| {
            Self::blocking(move || {
                let path = source.ok_or_else(|| Issue::new("denied", "No import grant"))?;
                let mut destination = lock(&destination)?;
                let (binding, result) =
                    destination.pending()?.import_world(&path, input, &cancel)?;
                *destination = Destination::Bound(binding);
                Ok(result)
            })
        })
        .await
    }
}

#[tool_router(router = creation_router)]
impl Author {
    /// Compile an original v1 ontology without writing files. Replaces the previous validation.
    #[tool]
    async fn validate_world(&self, Parameters(input): Parameters<ValidateWorld>) -> CallToolResult {
        let destination = self.destination.clone();
        Self::blocking(move || lock(&destination)?.pending()?.validate(input)).await
    }

    /// Create an empty universe at the host-selected new destination using the validated package.
    #[tool]
    async fn create_world(&self, Parameters(input): Parameters<CreateWorld>) -> CallToolResult {
        let destination = self.destination.clone();
        Self::blocking(move || {
            let mut destination = lock(&destination)?;
            let (binding, result) = destination.pending()?.create(input)?;
            *destination = Destination::Bound(binding);
            Ok(result)
        })
        .await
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

    /// Inspect property visibility, required fields, incoming/outgoing exact rules and icon.
    #[tool]
    async fn describe(&self, Parameters(input): Parameters<Describe>) -> CallToolResult {
        self.run(move |w| w.describe(input)).await
    }

    /// Inspect directed endpoint combinations, selectors, metadata fields, cardinality and disclosure.
    #[tool]
    async fn relationship(&self, Parameters(input): Parameters<Relationship>) -> CallToolResult {
        self.run(move |w| w.relationship(input)).await
    }

    /// List plain node targets only. For anchored endpoints use relationship.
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

    /// Read available context by ID, not beliefs. Speech is attributed, not the private source.
    /// Omit subject for all available evidence, including public background.
    #[tool]
    async fn viewpoint(&self, Parameters(input): Parameters<Viewpoint>) -> CallToolResult {
        self.run(move |w| w.viewpoint(input)).await
    }

    /// Create a directed edge. Inspect relationship for selectors and declared metadata. Supply request_id for retries.
    #[tool]
    async fn connect(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(input): Parameters<Connect>,
    ) -> CallToolResult {
        self.cancellable(context, move |w, token| w.connect(input, &token))
            .await
    }

    /// Replace metadata only. Copy the directed key including selectors and fact_version from edges. Retry with identical arguments.
    #[tool]
    async fn update_relationship(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(input): Parameters<UpdateRelationship>,
    ) -> CallToolResult {
        self.cancellable(context, move |w, token| {
            w.update_relationship(input, &token)
        })
        .await
    }

    /// Remove only this directed key including selectors. Read edges and status for guards; retry with identical arguments.
    #[tool]
    async fn unlink(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(input): Parameters<ExactRelationship>,
    ) -> CallToolResult {
        self.cancellable(context, move |w, token| w.unlink(input, &token))
            .await
    }

    /// Patch one existing property value or replace the full properties object without changing identity.
    /// Read node and status for the guards. Retry lost replies with the same request_id and input.
    #[tool]
    async fn update_properties(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(input): Parameters<UpdateProperties>,
    ) -> CallToolResult {
        self.cancellable(context, move |w, token| w.update_properties(input, &token))
            .await
    }

    /// Replace one exact target owner or selector. Keep from_anchor fixed; specify old_to_anchor and new_to_anchor for items.
    /// Read edges and status for the guards. Retry lost replies with the same request_id and input.
    #[tool]
    async fn replace_relationship(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(input): Parameters<ReplaceRelationship>,
    ) -> CallToolResult {
        self.cancellable(context, move |w, token| {
            w.replace_relationship(input, &token)
        })
        .await
    }
}

#[tool_router(router = search_router)]
impl Author {
    /// Inspect projection_pending and counts of chunks, standard and HQ vectors. No inference.
    #[tool]
    async fn search_status(&self, Parameters(_): Parameters<Empty>) -> CallToolResult {
        self.run(Workspace::search_status).await
    }

    /// Project committed edits into searchable chunks and FTS5 offline. Does not embed.
    #[tool]
    async fn refresh_search(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(_): Parameters<Empty>,
    ) -> CallToolResult {
        self.search_job(context, async |_, w, token| w.refresh_search(&token))
            .await
    }

    /// Search indexed text with FTS5 terms, quoted phrases or prefixes. Lower score is better.
    #[tool]
    async fn search_fts(&self, Parameters(input): Parameters<Fts>) -> CallToolResult {
        self.run(move |w| w.search_fts(input)).await
    }

    /// Index one lane: fill gaps or atomically rebuild it when the verified model changes.
    /// Refresh first; HQ requires complete standard coverage.
    #[tool]
    async fn backfill_embeddings(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(input): Parameters<Backfill>,
    ) -> CallToolResult {
        self.search_job(context, async move |s, w, t| s.backfill(w, input, t).await)
            .await
    }

    /// Embed one query without searching. Reuse embedding_id on this connection (last 32 handles).
    #[tool]
    async fn embed_query(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(input): Parameters<EmbedQuery>,
    ) -> CallToolResult {
        self.search_job(context, async move |s, w, t| {
            s.embed_query(w, input, t).await
        })
        .await
    }

    /// Search only the selected vector lane with a matching handle. Lower cosine distance is better.
    #[tool]
    async fn search_semantic(&self, Parameters(input): Parameters<Semantic>) -> CallToolResult {
        let search = self.search.clone();
        self.run(move |w| tokio::runtime::Handle::current().block_on(search.semantic(w, input)))
            .await
    }

    /// Score 1–32 caller-provided {id,text} pairs without retrieval. Higher score is better.
    #[tool]
    async fn rerank(
        &self,
        context: RequestContext<RoleServer>,
        Parameters(input): Parameters<Rerank>,
    ) -> CallToolResult {
        self.search_job(context, async move |s, w, t| s.rerank(w, input, t).await)
            .await
    }
}

#[tool_router(router = schema_router)]
impl Author {
    /// Pin the active revision and assign its next consecutive version.
    #[tool]
    async fn start_draft(&self, Parameters(input): Parameters<Start>) -> CallToolResult {
        self.schema(SchemaOperation::StartDraft(input)).await
    }

    /// Compare external source, rules and assets. Omit draft to recover the current ID.
    #[tool]
    async fn inspect_draft(&self, Parameters(input): Parameters<Inspect>) -> CallToolResult {
        self.schema(SchemaOperation::InspectDraft(input)).await
    }

    /// Edit one declaration, icon or rule list. Use the returned draft ID for all further calls.
    #[tool]
    async fn edit_draft(&self, Parameters(input): Parameters<Edit>) -> CallToolResult {
        self.schema(SchemaOperation::EditDraft(input)).await
    }

    /// Compile the draft and check typed migration rules without activation.
    #[tool]
    async fn validate_draft(&self, Parameters(input): Parameters<DraftId>) -> CallToolResult {
        self.schema(SchemaOperation::ValidateDraft(input)).await
    }

    /// Review exact base, target, affected facts and conflicts. Supersedes earlier previews.
    #[tool]
    async fn preview_draft(&self, Parameters(input): Parameters<DraftId>) -> CallToolResult {
        self.schema(SchemaOperation::PreviewDraft(input)).await
    }

    /// Explicitly approve the reviewed draft and preview IDs. Migrates facts and rules.
    #[tool]
    async fn apply_draft(&self, Parameters(input): Parameters<Approval>) -> CallToolResult {
        self.schema(SchemaOperation::ApplyDraft(input)).await
    }

    /// Drop the draft and its preview without activation.
    #[tool]
    async fn discard_draft(&self, Parameters(input): Parameters<DraftId>) -> CallToolResult {
        self.schema(SchemaOperation::DiscardDraft(input)).await
    }

    /// Publish the active release and all ancestors to the host-selected directory.
    #[tool]
    async fn export_release(&self, Parameters(input): Parameters<Export>) -> CallToolResult {
        self.schema(SchemaOperation::ExportRelease(input)).await
    }
}

#[tool_handler(name = "u-forge-author-mcp", router = self.router)]
impl ServerHandler for Author {}

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let mut args = Command::new("u-forge-author-mcp")
        .arg(
            Arg::new("workspace")
                .long("workspace")
                .help("Open an existing scratch universe")
                .required_unless_present("create-workspace")
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(
            Arg::new("create-workspace")
                .long("create-workspace")
                .value_name("NEW_PATH")
                .help("Allow MCP to create one new scratch universe here")
                .conflicts_with_all(["workspace", "author-schema"])
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(
            Arg::new("author-schema")
                .long("author-schema")
                .value_name("EXPORT_DIR")
                .help("Enable schema authoring with this existing output directory")
                .value_parser(value_parser!(PathBuf)),
        )
        .arg(Arg::new("export-world").long("export-world").value_name("NEW_DIR")
            .requires("workspace").value_parser(value_parser!(PathBuf))
            .help("Allow export_world to publish all GM facts here once"))
        .arg(Arg::new("import-world").long("import-world").value_name("DIR")
            .requires("create-workspace").value_parser(value_parser!(PathBuf))
            .help("Enable import_world instead of blank universe creation"))
        .arg(Arg::new("config").long("config").value_parser(value_parser!(PathBuf))
            .help("Read retrieval and storage dimensions from this u-forge.toml; ignore its db_path"))
        .arg(Arg::new("inference").long("inference").action(ArgAction::SetTrue)
            .help("Allow local models on the server selected by LEMONADE_URL"))
        .get_matches();
    let mut config = match args.remove_one::<PathBuf>("config") {
        Some(path) => AppConfig::load(&path.canonicalize()?)?,
        None => AppConfig::default(),
    };
    let mut router = Author::tool_router();
    router += Author::search_router();
    let mut session = None;
    let handoff;
    let destination = if let Some(root) = args.remove_one::<PathBuf>("create-workspace") {
        handoff = args.remove_one::<PathBuf>("import-world");
        if handoff.is_some() {
            router += Author::import_router();
        } else {
            router += Author::creation_router();
        }
        config.storage.db_path = std::path::absolute(root)?;
        Destination::New(Creation::configured(config.storage.clone()))
    } else {
        let root = args
            .remove_one::<PathBuf>("workspace")
            .expect("required workspace");
        config.storage.db_path = std::path::absolute(root)?;
        let binding = WorkspaceBinding::configured(config.storage.clone())?;
        handoff = args.remove_one::<PathBuf>("export-world");
        if let Some(output) = &handoff {
            let parent = std::path::absolute(output)?
                .parent()
                .ok_or_else(|| anyhow::anyhow!("Expected a new directory"))?
                .canonicalize()?;
            anyhow::ensure!(
                !parent.starts_with(config.storage.db_path.canonicalize()?),
                "Export outside the workspace"
            );
            router += Author::export_router();
        }
        if let Some(output) = args.remove_one::<PathBuf>("author-schema") {
            router += Author::schema_router();
            session = Some(Arc::new(Mutex::new(Session::launch(
                binding.clone(),
                Some(output),
            )?)));
        }
        Destination::Bound(binding)
    };
    let service = Author {
        destination: Arc::new(Mutex::new(destination)),
        session,
        handoff,
        search: Arc::new(SearchSession::new(config, args.get_flag("inference"))),
        router,
    }
    .serve(stdio())
    .await?;
    service.waiting().await?;
    Ok(())
}
