use super::{AnchorInput, Issue, Workspace, duplicate_edge};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use u_forge_core::{
    Edge, EdgeEdit, EdgeKey, EdgeType, EditError, GraphEdit, MutationReceipt, MutationRequest,
    ObjectId, queue::CancellationToken,
};
use uuid::Uuid;

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateProperties {
    /// New UUID per intent. Use the same UUID and arguments to recover a lost reply.
    pub request_id: Uuid,
    pub expected_revision: String,
    /// The fact_version from node.
    pub expected_fact_version: String,
    #[schemars(with = "Uuid")]
    pub id: ObjectId,
    pub change: PropertyChange,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PropertyChange {
    /// Replace one existing value within properties, leaving siblings intact.
    Patch {
        /// Nonempty JSON Pointer relative to properties (e.g. /objectives/0/progress).
        path: String,
        value: Value,
    },
    /// Replace the entire properties object. Omitted fields are removed.
    Replace { properties: Map<String, Value> },
}

impl PropertyChange {
    fn apply(&self, properties: &mut Value) -> Result<(), Issue> {
        match self {
            Self::Patch { path, value } => {
                if !path.starts_with('/')
                    || path.split('~').skip(1).any(|s| !s.starts_with(['0', '1']))
                {
                    return Err(Issue::new(
                        "invalid_patch",
                        "Expected a non-root JSON Pointer relative to properties",
                    ));
                }
                let current = properties.pointer_mut(path).ok_or_else(|| {
                    Issue::new("invalid_patch", format!("No property value at {path:?}"))
                })?;
                *current = value.clone();
            }
            Self::Replace { properties: new } => *properties = Value::Object(new.clone()),
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplaceRelationship {
    /// Full reviewed payload. Required when moving a disclosure; otherwise omission preserves metadata.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<std::collections::BTreeMap<String, String>>")]
    pub metadata: Option<Metadata>,
    /// New UUID per intent. Use the same UUID and arguments to recover a lost reply.
    pub request_id: Uuid,
    pub expected_revision: String,
    /// The fact_version of the old directed edge from edges.
    pub expected_fact_version: String,
    #[schemars(with = "Uuid")]
    pub from: ObjectId,
    #[schemars(with = "Uuid")]
    pub old_to: ObjectId,
    #[schemars(with = "Uuid")]
    pub new_to: ObjectId,
    #[schemars(with = "String")]
    pub edge_type: EdgeType,
    /// Fixed source selector for both edges. Omit for a plain source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_anchor: Option<AnchorInput>,
    /// Exact old target selector; omitted means the owner itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_to_anchor: Option<AnchorInput>,
    /// Desired target selector; omitted means the owner itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_to_anchor: Option<AnchorInput>,
}

#[derive(Debug, Serialize)]
pub struct FactCommit<T> {
    pub request_id: Uuid,
    pub committed: T,
    pub replayed: bool,
}

#[derive(Debug, Serialize)]
pub struct ReplacedRelationship {
    pub removed: EdgeKey,
    pub added: EdgeKey,
}

// Keep malformed values until validation so both transports identify the field.
pub type Metadata = std::collections::BTreeMap<String, Value>;

pub(super) fn apply_metadata(
    edit: &GraphEdit,
    edge: &mut Edge,
    metadata: Metadata,
) -> Result<(), Issue> {
    // Core tolerates opaque legacy metadata on existing rows. This interface
    // authors only declared fields; rich contracts are validated at commit.
    if let Some(selected) = edit.ontology().edge(edge.edge_type.as_str())
        && selected.definition.rule.is_none()
        && let Some(field) = metadata
            .keys()
            .find(|key| !selected.definition.properties.contains_key(*key))
    {
        return Err(Issue::new(
            "invalid_edge",
            format!("metadata.{field}: undeclared field"),
        ));
    }
    edge.metadata = metadata
        .into_iter()
        .map(|(field, value)| {
            let Value::String(text) = value else {
                return Err(Issue::new(
                    "invalid_edge",
                    format!("metadata.{field}: expected a string"),
                ));
            };
            Ok((field, text))
        })
        .collect::<Result<_, Issue>>()?;
    Ok(())
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExactRelationship {
    pub request_id: Uuid,
    pub expected_revision: String,
    pub expected_fact_version: String,
    #[schemars(with = "Uuid")]
    pub from: ObjectId,
    #[schemars(with = "Uuid")]
    pub to: ObjectId,
    #[schemars(with = "String")]
    pub edge_type: EdgeType,
    pub from_anchor: Option<AnchorInput>,
    pub to_anchor: Option<AnchorInput>,
}

#[derive(Debug, Deserialize, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateRelationship {
    #[serde(flatten)]
    pub exact: ExactRelationship,
    /// Complete replacement; include any optional fields to keep.
    #[schemars(with = "std::collections::BTreeMap<String, String>")]
    pub metadata: Metadata,
}

fn guarded_edge(edit: &GraphEdit, key: &EdgeKey, version: &str) -> Result<Edge, Issue> {
    let old = edit
        .original()
        .expect("patch has a baseline")
        .edges()
        .get(key)
        .ok_or_else(|| EditError::EdgeChanged(key.clone()))?;
    if hex::encode(old.revision_digest()?) != version {
        return Err(EditError::EdgeChanged(key.clone()).into());
    }
    Ok(old.clone())
}

impl Workspace {
    pub(super) fn commit_once(
        &self,
        request: &MutationRequest,
        expected: &str,
        subject: ObjectId,
        token: &CancellationToken,
        prepare: impl FnOnce(&mut GraphEdit) -> Result<(), Issue>,
    ) -> Result<MutationReceipt, Issue> {
        if let Some(saved) = self.graph.lookup_mutation(request)? {
            return Ok(saved);
        }
        token.check_cancelled().map_err(EditError::from)?;
        let edit = (|| {
            let mut edit = self.graph.begin_patch(subject)?;
            if self.revision(edit.ontology())? != expected {
                return Err(EditError::OntologyChanged.into());
            }
            prepare(&mut edit)?;
            Ok(edit)
        })();
        let edit = match edit {
            Ok(edit) => edit,
            // A concurrent identical submission may have committed since the
            // first lookup and invalidated this submission's read baseline.
            Err(issue) => return self.graph.lookup_mutation(request)?.ok_or(issue),
        };
        Ok(self.graph.commit_mutation(request, &edit, token)?)
    }

    pub fn update_properties(
        &self,
        input: UpdateProperties,
        token: &CancellationToken,
    ) -> Result<FactCommit<ObjectId>, Issue> {
        let request =
            self.graph
                .explicit_mutation_request(input.request_id, "update_properties", &input)?;
        let receipt = self.commit_once(
            &request,
            &input.expected_revision,
            input.id,
            token,
            |edit| {
                if hex::encode(edit.node.revision_digest()?) != input.expected_fact_version {
                    return Err(EditError::NodeChanged(input.id).into());
                }
                input.change.apply(&mut edit.node.properties)
            },
        )?;
        Ok(FactCommit {
            request_id: input.request_id,
            committed: receipt.node,
            replayed: receipt.publication.is_none(),
        })
    }

    pub fn update_relationship(
        &self,
        input: UpdateRelationship,
        token: &CancellationToken,
    ) -> Result<FactCommit<EdgeKey>, Issue> {
        let request = self.graph.explicit_mutation_request(
            input.exact.request_id,
            "update_relationship",
            &input,
        )?;
        self.edit_relationship(input.exact, Some(input.metadata), request, token)
    }

    pub fn unlink(
        &self,
        input: ExactRelationship,
        token: &CancellationToken,
    ) -> Result<FactCommit<EdgeKey>, Issue> {
        let request = self
            .graph
            .explicit_mutation_request(input.request_id, "unlink", &input)?;
        self.edit_relationship(input, None, request, token)
    }

    fn edit_relationship(
        &self,
        input: ExactRelationship,
        metadata: Option<Metadata>,
        request: MutationRequest,
        token: &CancellationToken,
    ) -> Result<FactCommit<EdgeKey>, Issue> {
        let key = EdgeKey {
            from_anchor: input.from_anchor.map(Into::into),
            to_anchor: input.to_anchor.map(Into::into),
            ..EdgeKey::plain(input.from, input.to, input.edge_type)
        };
        let receipt = self.commit_once(
            &request,
            &input.expected_revision,
            input.from,
            token,
            |edit| {
                let mut edge = guarded_edge(edit, &key, &input.expected_fact_version)?;
                let change = if let Some(metadata) = metadata {
                    apply_metadata(edit, &mut edge, metadata)?;
                    EdgeEdit::Put(edge)
                } else {
                    EdgeEdit::Remove(key.clone())
                };
                edit.edges.push(change);
                Ok(())
            },
        )?;
        Ok(FactCommit {
            request_id: input.request_id,
            committed: key,
            replayed: receipt.publication.is_none(),
        })
    }

    pub fn replace_relationship(
        &self,
        input: ReplaceRelationship,
        token: &CancellationToken,
    ) -> Result<FactCommit<ReplacedRelationship>, Issue> {
        let request = self.graph.explicit_mutation_request(
            input.request_id,
            "replace_relationship",
            &input,
        )?;
        let mut edge = Edge::new(input.from, input.new_to, input.edge_type);
        edge.from_anchor = input.from_anchor.map(Into::into);
        edge.to_anchor = input.new_to_anchor.map(Into::into);
        let removed = EdgeKey {
            from_anchor: edge.from_anchor.clone(),
            to_anchor: input.old_to_anchor.map(Into::into),
            ..EdgeKey::plain(input.from, input.old_to, edge.edge_type.clone())
        };
        let added = EdgeKey::from(&edge);
        let receipt = self.commit_once(
            &request,
            &input.expected_revision,
            input.from,
            token,
            |edit| {
                if removed == added {
                    return Err(Issue::new(
                        "invalid_request",
                        "Replacement must change the target owner or selector",
                    ));
                }
                let edges = edit.original().expect("patch has a baseline").edges();
                let old = guarded_edge(edit, &removed, &input.expected_fact_version)?;
                if edges.contains_key(&added) {
                    return Err(duplicate_edge(added.clone()));
                }
                let rule = edit.ontology().edge(edge.edge_type.as_str())
                    .and_then(|e| e.definition.rule.as_ref());
                // Legacy replacement creates a fresh row with default weight.
                if rule.is_some() {
                    edge.weight = old.weight;
                    edge.created_at = old.created_at;
                }
                if let Some(metadata) = input.metadata {
                    apply_metadata(edit, &mut edge, metadata)?;
                } else if rule.is_some_and(|r| r.disclosure.is_some()) {
                    return Err(Issue::new(
                        "review_required",
                        "Moving a disclosure requires explicit reviewed metadata for the new recipient",
                    ));
                } else {
                    edge.metadata = old.metadata;
                }
                edit.edges.push(EdgeEdit::Remove(removed.clone()));
                edit.edges.push(EdgeEdit::Put(edge));
                Ok(())
            },
        )?;
        Ok(FactCommit {
            request_id: input.request_id,
            committed: ReplacedRelationship { removed, added },
            replayed: receipt.publication.is_none(),
        })
    }
}
