#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(super) mod precise;

use std::sync::Arc;

use crate::stream::{AgentTools, MutationDelivery};
use crate::{WriteOperation, report::Attempt};
use rig::tool::{Tool, ToolContext};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use u_forge_core::types::ObjectMetadata;
use u_forge_core::{Edge, EdgeEdit, EdgeType, EditReceipt, EmbeddingPlan};
use u_forge_core::{
    KnowledgeGraph,
    queue::{CancellationToken, InferenceQueue},
    types::ObjectId,
};
use u_forge_core::{MutationReceipt, MutationRequest};

use super::{ToolError, validation};

fn attempt(tools: Option<&AgentTools>, op: WriteOperation, call: Option<u64>) -> Attempt {
    tools
        .map(|t| t.writes.clone())
        .unwrap_or_default()
        .begin(op, call)
}

fn no_write(error: impl std::fmt::Display) -> ToolError {
    ToolError::Diagnostic(format!("No write: {error:#}"))
}

fn rejected(error: ToolError) -> ToolError {
    match error {
        ToolError::Input(message) => ToolError::Input(format!("No write: {message}")),
        ToolError::Diagnostic(_) => no_write(error),
    }
}

fn issue(
    tools: Option<&AgentTools>,
    standalone: Option<&MutationDelivery>,
    tool: &str,
    args: impl Serialize,
) -> Result<MutationRequest, ToolError> {
    let delivery = tools
        .map(AgentTools::issue)
        .or_else(|| standalone.cloned())
        .ok_or_else(|| no_write("Graph writes require a bound turn"))?;
    delivery
        .run
        .request(delivery.slot, tool, args)
        .map_err(no_write)
}

/// Only committed identities cross the native host boundary, never the
/// selection digest, publication work, or ordinary Rig response.
#[derive(Debug, Serialize)]
pub(crate) struct MutationOutcome {
    pub(crate) operation_id: String,
    pub(crate) node_id: ObjectId,
    pub(crate) edges: Vec<u_forge_core::EdgeKey>,
    pub(crate) replayed: bool,
    #[serde(skip)]
    message: String,
}

impl MutationOutcome {
    fn new(receipt: MutationReceipt, replayed: bool, message: String) -> Self {
        Self {
            operation_id: receipt.operation_id.to_string(),
            node_id: receipt.node,
            edges: receipt.edges,
            replayed,
            message,
        }
    }
}

fn replay(
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    receipt: MutationReceipt,
    fields: &str,
) -> MutationOutcome {
    let keyword = if matches!(graph.search_pending(), Ok(false)) {
        "Keyword search current."
    } else {
        "Keyword indexing pending."
    };
    let semantic = match queue.embedding_space() {
        None => "Semantic indexing unavailable (no verified provider).",
        Some(space) => match graph.standard_index_current(space) {
            Ok(true) => "Standard semantic indexing current.",
            Ok(false) => "Semantic indexing pending.",
            Err(_) => "Semantic indexing unavailable (check index compatibility).",
        },
    };
    let mut summary = format!(
        "Committed {} (replay). node_id: {}. {fields}",
        receipt.operation_id, receipt.node
    );
    for edge in &receipt.edges {
        summary.push_str(&format!(
            " Edge: {} -[{}]-> {}.",
            edge.from, edge.edge_type, edge.to
        ));
    }
    MutationOutcome::new(
        receipt,
        true,
        format!("{summary} Do not repeat the write. {keyword} {semantic}"),
    )
}

/// Arguments for [`UpsertNodeTool`].
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpsertNodeArgs {
    /// UUID of an existing node to update. Omit when creating.
    pub node_id: Option<String>,
    /// Display name, e.g. "Gandalf" or "Neverwinter".
    pub name: String,
    /// Must be a type from the schema (see system prompt). Examples: "character", "location", "faction", "item", "event", "session".
    pub object_type: String,
    /// Flat JSON object of properties for this node type — see the system prompt for valid keys per object_type.
    /// Example for a character: {"description": "An ancient wizard", "tags": ["wizard", "NPC"], "species": "Human", "age": "342"}.
    /// On update: omitted/null keys are kept, "" deletes a key.
    pub properties: Option<std::collections::BTreeMap<String, serde_json::Value>>,
}

/// Rig tool: create or update a node in the knowledge graph.
///
/// When `node_id` is provided the existing node is updated in place;
/// otherwise a brand-new node is created. Keyword publication is independent
/// of the optional semantic worker and includes affected neighbors.
#[derive(Clone)]
pub struct UpsertNodeTool {
    graph: Arc<KnowledgeGraph>,
    queue: Arc<InferenceQueue>,
    hq_queue: Option<Arc<InferenceQueue>>,
    cancellation: CancellationToken,
    deferred: Option<AgentTools>,
    standalone: Option<MutationDelivery>,
}

impl UpsertNodeTool {
    pub fn new(
        graph: Arc<KnowledgeGraph>,
        queue: Arc<InferenceQueue>,
        hq_queue: Option<Arc<InferenceQueue>>,
    ) -> Self {
        Self {
            graph,
            queue,
            hq_queue,
            cancellation: CancellationToken::new(),
            deferred: None,
            standalone: None,
        }
    }

    /// Bind one explicit standalone delivery. Repeated calls replay that slot.
    pub fn with_delivery(mut self, delivery: MutationDelivery) -> Self {
        self.standalone = Some(delivery);
        self
    }

    fn advance_selection(&self, request: &MutationRequest, receipt: &MutationReceipt) {
        if let Some(tools) = &self.deferred {
            tools.advance_selection(request, receipt);
        }
    }

    pub(crate) fn during_generation(mut self, tools: crate::stream::AgentTools) -> Self {
        self.cancellation = tools.cancellation.clone();
        self.deferred = Some(tools);
        self
    }
}

#[derive(Debug, thiserror::Error)]
#[error("{details}")]
pub(crate) struct PreflightRefusal {
    guidance: &'static str,
    details: ToolError,
}

impl PreflightRefusal {
    fn input(guidance: &'static str, details: String) -> Self {
        Self {
            guidance,
            details: ToolError::Input(details),
        }
    }

    fn report(self, attempt: &Attempt) -> ToolError {
        attempt.refuse(self.guidance);
        rejected(self.details)
    }
}

pub(crate) fn preflight_node_properties(
    graph: &KnowledgeGraph,
    metadata: &mut ObjectMetadata,
) -> Result<(), PreflightRefusal> {
    use u_forge_core::PropertyIssue;
    const UNKNOWN: &str = "Unknown item type. Check the available world types.";
    const SHAPE: &str =
        "Wrong property shape. Check the expected types of fields and list entries.";
    let ontology = graph.ontology();
    if ontology.object(&metadata.object_type, None).is_none() {
        let valid = ontology.object_names().collect::<Vec<_>>().join(", ");
        return Err(PreflightRefusal::input(
            UNKNOWN,
            format!(
                "Unknown object_type \"{}\". Valid types: {valid}",
                metadata.object_type
            ),
        ));
    }

    let properties = metadata.properties.as_object_mut().ok_or_else(|| {
        PreflightRefusal::input(SHAPE, "Object properties must be a JSON object".into())
    })?;
    let property_issues = ontology.preflight_properties(
        &metadata.object_type,
        metadata.schema_name.as_deref(),
        properties,
    );
    let Some(issue) = property_issues.first() else {
        return Ok(());
    };
    let guidance = match issue {
        PropertyIssue::UnknownObjectType { .. } => UNKNOWN,
        PropertyIssue::MissingRequired { .. } => {
            "Missing required property. Check required fields on the item and each list entry."
        }
        PropertyIssue::TypeMismatch { .. } => SHAPE,
        PropertyIssue::UnknownProperty { .. } => {
            "Unknown property. Check the fields declared for this item type."
        }
        PropertyIssue::InvalidEnum { .. } => "Check the allowed choices for this property.",
        PropertyIssue::ValidationFailed { .. } => {
            "Check property values against the item type's rules."
        }
    };

    let details = property_issues
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ");
    Err(PreflightRefusal::input(
        guidance,
        format!("Node properties do not satisfy the loaded schema: {details}"),
    ))
}

impl Tool for UpsertNodeTool {
    const NAME: &'static str = validation::UPSERT_NODE_NAME;

    type Error = ToolError;
    type Args = serde_json::Value;
    type Output = String;

    fn map_error(&self, error: Self::Error) -> rig::tool::ToolExecutionError {
        error.into_rig()
    }

    fn description(&self) -> String {
        validation::find(Self::NAME)
            .expect("node mutation tool is present in the catalog")
            .description
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        validation::find(Self::NAME)
            .expect("node mutation tool is present in the catalog")
            .parameters()
    }

    async fn call(
        &self,
        _: &mut ToolContext,
        raw: Self::Args,
    ) -> Result<Self::Output, Self::Error> {
        let write = NodeWrite::try_from(raw).inspect_err(|_| {
            attempt(self.deferred.as_ref(), WriteOperation::UpsertNode, None)
                .refuse("Check the required item name, type and properties.");
        })?;
        let outcome = self.upsert(write, None).await?;
        Ok(outcome.message)
    }
}

/// Only catalog-validated input can consume a delivery slot.
pub(crate) struct NodeWrite(UpsertNodeArgs);

impl TryFrom<serde_json::Value> for NodeWrite {
    type Error = ToolError;

    fn try_from(raw: serde_json::Value) -> Result<Self, ToolError> {
        validation::decode(UpsertNodeTool::NAME, raw)
            .map(Self)
            .map_err(rejected)
    }
}

impl UpsertNodeTool {
    /// Native host entry point. No caller-supplied delivery or fallback grant.
    pub(crate) async fn upsert(
        &self,
        NodeWrite(args): NodeWrite,
        call: Option<u64>,
    ) -> Result<MutationOutcome, ToolError> {
        let attempt = attempt(self.deferred.as_ref(), WriteOperation::UpsertNode, call);
        let request = issue(
            self.deferred.as_ref(),
            self.standalone.as_ref(),
            Self::NAME,
            &args,
        )?;
        let mut fields = String::from("Fields: /name /object_type");
        for (key, value) in args.properties.iter().flatten() {
            if !value.is_null() {
                fields.push_str(" /properties/");
                fields.push_str(&key.replace('~', "~0").replace('/', "~1"));
            }
        }
        if let Some(saved) = attempt.lookup(&self.graph, &request).map_err(no_write)? {
            self.advance_selection(&request, &saved);
            return Ok(replay(&self.graph, &self.queue, saved, &fields));
        }
        let mut edit = if let Some(id) = &args.node_id {
            let id = ObjectId::parse_str(id)
                .inspect_err(|_| attempt.refuse("Use a complete item UUID."))
                .map_err(|e| ToolError::Input(format!("No write: Invalid node_id UUID: {e}")))?;
            self.graph
                .begin_patch(id)
                .inspect_err(|_| attempt.refuse("Check that the item still exists."))
                .map_err(no_write)?
        } else {
            self.graph.begin_create(ObjectMetadata::new(
                args.object_type.clone(),
                args.name.clone(),
            ))
        };
        if let Some(run) = &self.deferred {
            run.check_revision(&edit)
                .inspect_err(|_| attempt.refuse("Reload the changed world rules."))
                .map_err(no_write)?;
        }
        let meta = &mut edit.node;

        // Apply caller-provided fields.
        meta.name = args.name;
        meta.object_type = args.object_type;
        if let Some(incoming) = args.properties
            && let serde_json::Value::Object(existing) = &mut meta.properties
        {
            // Merge: caller-supplied keys win; null/omitted keys are preserved.
            // An empty string removes the key.
            for (k, v) in incoming {
                if v.is_null() {
                    // null means "keep existing" — skip.
                    continue;
                } else if v == serde_json::Value::String(String::new()) {
                    existing.remove(&k);
                } else {
                    existing.insert(k, v);
                }
            }
        }

        // Validate and normalize before persistence so the tool can return
        // actionable nested/rule diagnostics without relying on the final guard.
        preflight_node_properties(&self.graph, meta).map_err(|refusal| refusal.report(&attempt))?;
        self.commit(&request, &edit, &fields, &attempt).await
    }

    async fn commit(
        &self,
        request: &MutationRequest,
        edit: &u_forge_core::GraphEdit,
        fields: &str,
        attempt: &Attempt,
    ) -> Result<MutationOutcome, ToolError> {
        let mut receipt = attempt
            .commit(&self.graph, request, edit, &self.cancellation)
            .map_err(no_write)?;
        self.advance_selection(request, &receipt);
        let Some(publication) = receipt.publication.take() else {
            return Ok(replay(&self.graph, &self.queue, receipt, fields));
        };
        let action = if edit.original().is_some() {
            "Updated"
        } else {
            "Created"
        };
        let node = publication.committed.node();
        let summary = format!(
            "{action} node \"{}\" ({}). node_id: {}. {fields}",
            node.name, node.object_type, node.id
        );
        let message = after_commit(
            summary,
            publication,
            &self.graph,
            &self.queue,
            self.hq_queue.as_deref(),
            &self.cancellation,
            self.deferred.as_ref(),
        )
        .await;
        Ok(MutationOutcome::new(receipt, false, message))
    }
}

// ── UpsertEdgeTool ────────────────────────────────────────────────────────────

/// Arguments for [`UpsertEdgeTool`].
#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpsertEdgeArgs {
    /// Exact name or UUID of the source node.
    pub source: String,
    /// Exact name or UUID of the target node.
    pub target: String,
    /// Must be an edge type from the active schema, and the resolved source/target node types must be a permitted endpoint pair.
    pub edge_type: String,
    /// Optional weight (0.0–1.0). Defaults to 1.0.
    pub weight: Option<f32>,
}

/// Rig tool: create or update an edge (relationship) between two nodes.
///
/// Nodes can be referenced by UUID or by exact name. Both endpoints
/// are journaled by the graph, including when no provider is available.
#[derive(Clone)]
pub struct UpsertEdgeTool {
    graph: Arc<KnowledgeGraph>,
    queue: Arc<InferenceQueue>,
    hq_queue: Option<Arc<InferenceQueue>>,
    cancellation: CancellationToken,
    deferred: Option<AgentTools>,
    standalone: Option<MutationDelivery>,
}

impl UpsertEdgeTool {
    pub fn new(
        graph: Arc<KnowledgeGraph>,
        queue: Arc<InferenceQueue>,
        hq_queue: Option<Arc<InferenceQueue>>,
    ) -> Self {
        Self {
            graph,
            queue,
            hq_queue,
            cancellation: CancellationToken::new(),
            deferred: None,
            standalone: None,
        }
    }

    /// Bind one explicit standalone delivery. Repeated calls replay that slot.
    pub fn with_delivery(mut self, delivery: MutationDelivery) -> Self {
        self.standalone = Some(delivery);
        self
    }

    pub(crate) fn with_cancellation(mut self, cancellation: CancellationToken) -> Self {
        self.cancellation = cancellation;
        self
    }

    pub(crate) fn during_generation(self, tools: crate::stream::AgentTools) -> Self {
        let mut tool = self.with_cancellation(tools.cancellation.clone());
        tool.deferred = Some(tools);
        tool
    }
}

/// Try to parse `input` as a UUID; if that fails, do an exact name lookup.
pub(crate) fn resolve_node(graph: &KnowledgeGraph, input: &str) -> Result<ObjectId, ToolError> {
    // Try UUID first.
    if let Ok(oid) = ObjectId::parse_str(input) {
        // A deleted UUID must not fall through to a same-named object.
        return Ok(oid);
    }
    // Fall back to name lookup.
    let matches = graph
        .find_by_name_only(input)
        .map_err(|e| ToolError::Diagnostic(format!("Name lookup failed: {e:#}")))?;
    match matches.len() {
        0 => Err(ToolError::Input(format!(
            "No node found matching \"{input}\". Check the name or provide a UUID."
        ))),
        1 => Ok(matches[0].id),
        n => {
            let mut grouped = std::collections::BTreeMap::<&str, Vec<&ObjectMetadata>>::new();
            for candidate in &matches {
                grouped
                    .entry(candidate.object_type.as_str())
                    .or_default()
                    .push(candidate);
            }
            let mut lines = Vec::new();
            for (object_type, mut candidates) in grouped {
                candidates
                    .sort_by_key(|candidate| (candidate.name.as_str(), candidate.id.to_string()));
                lines.push(format!("  {object_type} ({}):", candidates.len()));
                lines.extend(
                    candidates
                        .into_iter()
                        .map(|candidate| format!("    • {} [{}]", candidate.name, candidate.id)),
                );
            }
            Err(ToolError::Input(format!(
                "\"{input}\" matched {n} nodes, grouped by object type:\n{}\nProvide one complete UUID in the source or target field to disambiguate.",
                lines.join("\n")
            )))
        }
    }
}

pub(crate) fn preflight_edge_contract(
    graph: &KnowledgeGraph,
    source_id: ObjectId,
    target_id: ObjectId,
    edge_type: &str,
) -> Result<(ObjectMetadata, ObjectMetadata), PreflightRefusal> {
    let schema_manager = graph.get_schema_manager();
    if !schema_manager.is_valid_edge_type(edge_type) {
        let valid = schema_manager.all_edge_type_names();
        let choices = if valid.is_empty() {
            "no edge types are loaded".to_string()
        } else {
            valid.join(", ")
        };
        return Err(PreflightRefusal::input(
            "Unknown link type. Check the available world links.",
            format!("Unknown edge_type \"{edge_type}\". Valid edge types: {choices}"),
        ));
    }

    let endpoint = |id, role, missing| {
        graph
            .get_object(id)
            .map_err(|error| PreflightRefusal {
                guidance: "Could not load a link endpoint. Check the world before retrying.",
                details: ToolError::Diagnostic(format!("Failed to load {role} node: {error:#}")),
            })?
            .ok_or_else(|| {
                PreflightRefusal::input(missing, format!("{role} node {id} no longer exists"))
            })
    };
    let source = endpoint(
        source_id,
        "Source",
        "The source item no longer exists. Choose an existing source.",
    )?;
    let target = endpoint(
        target_id,
        "Target",
        "The target item no longer exists. Choose an existing target.",
    )?;
    let candidate =
        u_forge_core::Edge::new(source_id, target_id, u_forge_core::EdgeType::new(edge_type));
    schema_manager
        .validate_edge_cached_strict(&candidate, &source, &target)
        .map_err(|error| {
            PreflightRefusal::input(
                "Check the link direction and allowed endpoint types.",
                format!(
                    "Edge type \"{edge_type}\" does not permit endpoint pair {} -> {}: {error:#}",
                    source.object_type, target.object_type
                ),
            )
        })?;

    Ok((source, target))
}

impl Tool for UpsertEdgeTool {
    const NAME: &'static str = validation::UPSERT_EDGE_NAME;

    type Error = ToolError;
    type Args = serde_json::Value;
    type Output = String;

    fn map_error(&self, error: Self::Error) -> rig::tool::ToolExecutionError {
        error.into_rig()
    }

    fn description(&self) -> String {
        validation::find(Self::NAME)
            .expect("edge mutation tool is present in the catalog")
            .description
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        validation::find(Self::NAME)
            .expect("edge mutation tool is present in the catalog")
            .parameters()
    }

    async fn call(
        &self,
        _: &mut ToolContext,
        raw: Self::Args,
    ) -> Result<Self::Output, Self::Error> {
        let write = EdgeWrite::try_from(raw).inspect_err(|_| {
            attempt(self.deferred.as_ref(), WriteOperation::UpsertEdge, None)
                .refuse("Check the required source, target and link type.");
        })?;
        let outcome = self.upsert(write, None).await?;
        Ok(outcome.message)
    }
}

/// Only catalog-validated input can consume a delivery slot.
pub(crate) struct EdgeWrite(UpsertEdgeArgs);

impl TryFrom<serde_json::Value> for EdgeWrite {
    type Error = ToolError;

    fn try_from(raw: serde_json::Value) -> Result<Self, ToolError> {
        validation::decode(UpsertEdgeTool::NAME, raw)
            .map(Self)
            .map_err(rejected)
    }
}

impl UpsertEdgeTool {
    /// Native host entry point. No caller-supplied delivery or fallback grant.
    pub(crate) async fn upsert(
        &self,
        EdgeWrite(args): EdgeWrite,
        call: Option<u64>,
    ) -> Result<MutationOutcome, ToolError> {
        let attempt = attempt(self.deferred.as_ref(), WriteOperation::UpsertEdge, call);
        let mut request = issue(
            self.deferred.as_ref(),
            self.standalone.as_ref(),
            Self::NAME,
            &args,
        )?;
        if let Some(saved) = attempt.lookup(&self.graph, &request).map_err(no_write)? {
            return Ok(replay(&self.graph, &self.queue, saved, ""));
        }
        let source_id = resolve_node(&self.graph, &args.source)
            .inspect_err(|_| attempt.refuse("Use a unique source name or its full UUID."))
            .map_err(rejected)?;
        let target_id = resolve_node(&self.graph, &args.target)
            .inspect_err(|_| attempt.refuse("Use a unique target name or its full UUID."))
            .map_err(rejected)?;
        for (input, id) in [(&args.source, source_id), (&args.target, target_id)] {
            if ObjectId::parse_str(input).is_err() {
                request.expect_name(input, id);
            }
        }
        let mut edit = self
            .graph
            .begin_patch(source_id)
            .inspect_err(|_| attempt.refuse("Check that the source item still exists."))
            .map_err(no_write)?;
        if let Some(run) = &self.deferred {
            run.check_revision(&edit)
                .inspect_err(|_| attempt.refuse("Reload the changed world rules."))
                .map_err(no_write)?;
        }
        let (source, target) =
            preflight_edge_contract(&self.graph, source_id, target_id, &args.edge_type)
                .map_err(|refusal| refusal.report(&attempt))?;

        let weight = args.weight.unwrap_or(1.0);
        let mut edge =
            Edge::new(source_id, target_id, EdgeType::new(&args.edge_type)).with_weight(weight);
        if let Some(old) = edit
            .original()
            .and_then(|s| s.edges().get(&u_forge_core::EdgeKey::from(&edge)))
        {
            edge.metadata.clone_from(&old.metadata);
        }
        edit.edges.push(EdgeEdit::Put(edge));
        let mut receipt = attempt
            .commit(&self.graph, &request, &edit, &self.cancellation)
            .map_err(no_write)?;
        let Some(publication) = receipt.publication.take() else {
            return Ok(replay(&self.graph, &self.queue, receipt, ""));
        };
        let summary = format!(
            "Edge upserted: {} -[{}]-> {} (weight: {weight:.2}). source: {source_id}, target: {target_id}.",
            source.name, args.edge_type, target.name,
        );
        let message = after_commit(
            summary,
            publication,
            &self.graph,
            &self.queue,
            self.hq_queue.as_deref(),
            &self.cancellation,
            self.deferred.as_ref(),
        )
        .await;
        Ok(MutationOutcome::new(receipt, false, message))
    }
}

// Everything after commit is a successful tool result, even if publication
// is cancelled. A projection page may include unrelated edits or have been
// drained by another caller; only the receipt tells us what this write touched.
async fn after_commit(
    summary: String,
    receipt: EditReceipt,
    graph: &KnowledgeGraph,
    queue: &InferenceQueue,
    hq: Option<&InferenceQueue>,
    token: &CancellationToken,
    deferred: Option<&crate::stream::AgentTools>,
) -> String {
    let mut ids: Vec<_> = receipt.affected_ids.into_iter().collect();
    ids.sort_unstable_by_key(|id| id.0);
    let saved = format!(
        "Committed {}. {summary} Affected: [{}]. Do not repeat the write.",
        receipt.operation_id,
        ids.iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    );

    let current = match graph.refresh_search_after_save_with_cancellation(token) {
        Ok(Some(_)) => true,
        Ok(None) if deferred.is_some() => false,
        Ok(None) => {
            graph.refresh_search(token).is_ok() && matches!(graph.search_pending(), Ok(false))
        }
        Err(error) => {
            tracing::warn!(%error, "Committed tool edit awaiting keyword indexing");
            false
        }
    };
    let keyword = if current {
        "Keyword search current."
    } else {
        "Keyword indexing pending."
    };
    // An unchanged patch has no dirty IDs; still verify the subject before
    // promising semantic coverage (it may have been created offline).
    if ids.is_empty() {
        ids.push(receipt.committed.node().id);
    }
    drop(receipt.committed);
    let semantic = if token.is_cancelled() {
        "Semantic indexing pending (cancelled).".into()
    } else if !queue.has_embedding() {
        if !current && let Some(tools) = deferred {
            tools.defer(None);
        }
        "Semantic indexing unavailable (no provider).".into()
    } else if let Some(tools) = deferred {
        tools.defer(current.then_some(ids));
        "Semantic indexing pending. Indexing deferred until generation ends.".into()
    } else if !current {
        "Semantic indexing pending keyword refresh.".into()
    } else {
        let outcome = EmbeddingPlan::rechunk(ids)
            .execute_with_cancellation(graph, queue, hq, token.clone(), |_| {})
            .await;
        if token.is_cancelled() {
            "Semantic indexing pending (cancelled).".into()
        } else if outcome.skipped > 0 {
            "Semantic indexing failed.".into()
        } else {
            format!(
                "Standard semantic indexing current. chunks_embedded: {}.",
                outcome.stored
            )
        }
    };
    format!("{saved} {keyword} {semantic}")
}
