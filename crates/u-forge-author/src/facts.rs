use crate::{Page, Workspace};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use u_forge_core::{
    Edge, EdgeEdit, EdgeKey, EdgeType, EditError, EditReceipt, GraphEdit, ObjectId, ObjectMetadata,
    PropertyIssue, queue::CancellationToken, schema::InvalidProperties,
};

mod edit;
pub use edit::*;

#[derive(Debug, Serialize)]
pub struct Issue {
    pub code: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<PropertyIssue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<ObjectId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge: Option<Box<EdgeKey>>,
}

impl Issue {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            fields: vec![],
            endpoint: None,
            edge: None,
        }
    }
}

impl std::fmt::Display for Issue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Issue {}

impl From<anyhow::Error> for Issue {
    fn from(error: anyhow::Error) -> Self {
        Self::new("storage", format!("{error:#}"))
    }
}

impl From<EditError> for Issue {
    fn from(error: EditError) -> Self {
        let mut issue = Self::new("conflict", error.to_string());
        issue.code = match error {
            EditError::OntologyChanged => "stale_revision",
            EditError::InvalidNode(reason) => {
                if let Ok(InvalidProperties(fields)) = reason.downcast() {
                    issue.fields = fields;
                }
                "invalid_node"
            }
            EditError::InvalidEdge { key, .. } | EditError::PreexistingViolation { key, .. } => {
                issue.edge = Some(Box::new(key));
                "invalid_edge"
            }
            EditError::MissingEndpoint(id) | EditError::Deleted(id) => {
                issue.endpoint = Some(id);
                "missing_endpoint"
            }
            EditError::RequestConflict(_) => {
                return Self::new(
                    "request_conflict",
                    "Request ID already committed a different edit",
                );
            }
            EditError::Cancelled(_) => "cancelled",
            EditError::NodeChanged(id) => {
                issue.endpoint = Some(id);
                "stale_fact"
            }
            EditError::EdgeChanged(key) => {
                issue.edge = Some(Box::new(key));
                "stale_fact"
            }
            EditError::Database(_) | EditError::Storage(_) => "storage",
            _ => "conflict",
        };
        issue
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Find {
    pub name: String,
    #[serde(default)]
    pub offset: usize,
}

pub use u_forge_core::graph::read::{CandidateId, Lookup, Match};

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Node {
    #[schemars(with = "uuid::Uuid")]
    pub id: ObjectId,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edges {
    #[schemars(with = "uuid::Uuid")]
    pub id: ObjectId,
    #[serde(default)]
    pub offset: usize,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Insert {
    pub expected_revision: String,
    pub object_type: String,
    pub name: String,
    pub properties: Map<String, Value>,
}

/// A literal owner-local item key, not the key field name or array index.
#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AnchorInput {
    pub collection: String,
    pub key: String,
}

impl From<AnchorInput> for Box<u_forge_core::EdgeAnchor> {
    fn from(value: AnchorInput) -> Self {
        Box::new(u_forge_core::EdgeAnchor::new(value.collection, value.key))
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Viewpoint {
    #[schemars(with = "uuid::Uuid")]
    pub viewpoint_id: ObjectId,
    #[schemars(with = "Option<uuid::Uuid>")]
    pub subject_id: Option<ObjectId>,
    #[serde(default)]
    pub offset: usize,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Connect {
    /// Optional UUID for replay after a lost reply.
    pub request_id: Option<uuid::Uuid>,
    /// Declared string fields only; inspect relationship before writing.
    #[serde(default)]
    #[schemars(with = "std::collections::BTreeMap<String, String>")]
    pub metadata: Metadata,
    pub from_anchor: Option<AnchorInput>,
    pub to_anchor: Option<AnchorInput>,
    pub expected_revision: String,
    #[schemars(with = "uuid::Uuid")]
    pub from: ObjectId,
    #[schemars(with = "uuid::Uuid")]
    pub to: ObjectId,
    #[schemars(with = "String")]
    pub edge_type: EdgeType,
}

#[derive(Debug, Serialize)]
pub struct Committed<T> {
    pub committed: T,
}

/// The token describes this exact row, not the active rules or other rows.
#[derive(Debug, Serialize)]
pub struct VersionedFact<T> {
    pub fact_version: String,
    #[serde(flatten)]
    pub fact: T,
}

impl<T> std::ops::Deref for VersionedFact<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.fact
    }
}

impl Workspace {
    pub fn viewpoint(
        &self,
        request: Viewpoint,
    ) -> Result<u_forge_core::graph::viewpoint::ContextPage, Issue> {
        self.graph
            .viewpoint(
                Some(request.viewpoint_id),
                request.subject_id,
                request.offset,
                32,
            )
            .map_err(|e| Issue::new("viewpoint", format!("{e:#}")))
    }

    pub fn find(&self, request: Find) -> Result<Lookup, Issue> {
        Ok(self.graph.find_exact(&request.name, request.offset)?)
    }

    pub fn node(&self, request: Node) -> Result<VersionedFact<ObjectMetadata>, Issue> {
        let fact = self
            .graph
            .get_object(request.id)?
            .ok_or_else(|| missing_node(request.id))?;
        Ok(VersionedFact {
            fact_version: hex::encode(fact.revision_digest()?),
            fact,
        })
    }

    pub fn edges(&self, request: Edges) -> Result<Page<VersionedFact<Edge>>, Issue> {
        let Page { items, next_offset } = self
            .graph
            .incident_edges(request.id, request.offset)?
            .ok_or_else(|| missing_node(request.id))?;
        let items = items
            .into_iter()
            .map(|fact| {
                Ok(VersionedFact {
                    fact_version: hex::encode(fact.revision_digest()?),
                    fact,
                })
            })
            .collect::<anyhow::Result<_>>()?;
        Ok(Page { items, next_offset })
    }

    fn commit(
        &self,
        edit: &GraphEdit,
        expected: &str,
        token: &CancellationToken,
    ) -> Result<EditReceipt, Issue> {
        // Compare the actual edit baseline; commit_edit then checks that full
        // snapshot against persisted definitions under its writer reservation.
        if self.revision(edit.ontology())? != expected {
            return Err(EditError::OntologyChanged.into());
        }
        Ok(self.graph.commit_edit(edit, token)?)
    }

    pub fn insert(&self, request: Insert) -> Result<Committed<ObjectId>, Issue> {
        let mut node = ObjectMetadata::new(request.object_type, request.name);
        node.schema_name = Some(self.release.definition().name.clone());
        node.properties = Value::Object(request.properties);
        let receipt = self.commit(
            &self.graph.begin_create(node),
            &request.expected_revision,
            &CancellationToken::new(),
        )?;
        Ok(Committed {
            committed: receipt.committed.node().id,
        })
    }

    pub fn connect(&self, input: Connect, token: &CancellationToken) -> Result<Connected, Issue> {
        let request = input
            .request_id
            .map(|id| self.graph.explicit_mutation_request(id, "connect", &input))
            .transpose()?;
        let mut edge = Edge::new(input.from, input.to, input.edge_type);
        edge.from_anchor = input.from_anchor.map(Into::into);
        edge.to_anchor = input.to_anchor.map(Into::into);
        let key = EdgeKey::from(&edge);
        let prepare = |edit: &mut GraphEdit| {
            if edit
                .original()
                .is_some_and(|snapshot| snapshot.edges().contains_key(&key))
            {
                return Err(duplicate_edge(key.clone()));
            }
            apply_metadata(edit, &mut edge, input.metadata)?;
            edit.edges.push(EdgeEdit::Put(edge));
            Ok(())
        };
        let replayed = if let Some(request) = request {
            let receipt = self.commit_once(
                &request,
                &input.expected_revision,
                input.from,
                token,
                prepare,
            )?;
            Some(receipt.publication.is_none())
        } else {
            let mut edit = self.graph.begin_patch(input.from)?;
            prepare(&mut edit)?;
            self.commit(&edit, &input.expected_revision, token)?;
            None
        };
        Ok(Connected {
            committed: key,
            request_id: input.request_id,
            replayed,
        })
    }
}

#[derive(Debug, Serialize)]
pub struct Connected {
    pub committed: EdgeKey,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<uuid::Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replayed: Option<bool>,
}

fn missing_node(id: ObjectId) -> Issue {
    Issue::new("missing_node", format!("No node {id}"))
}

fn duplicate_edge(key: EdgeKey) -> Issue {
    let mut issue = Issue::new(
        "duplicate_edge",
        "Directed edge already exists; inspect it instead",
    );
    issue.edge = Some(Box::new(key));
    issue
}
