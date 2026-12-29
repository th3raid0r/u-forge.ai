//! A draft retains values, not a connection or a transaction. Compare the
//! relevant rows under SQLite's writer reservation, never a world-wide counter.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use super::KnowledgeGraphStorage as Storage;
use crate::queue::{CancellationToken, InferenceError};
use crate::{
    Edge, EdgeAnchor, EdgeType, EffectiveOntology, GraphChange, KnowledgeGraph, ObjectId,
    ObjectMetadata,
};

mod mutation;
mod resolution;
pub use mutation::{MutationReceipt, MutationRequest, MutationRun};
#[cfg(test)]
mod tests;

/// The directed UNIQUE key. A self-loop has exactly one key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct EdgeKey {
    pub from: ObjectId,
    pub to: ObjectId,
    pub edge_type: EdgeType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_anchor: Option<Box<EdgeAnchor>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_anchor: Option<Box<EdgeAnchor>>,
}

impl EdgeKey {
    pub fn plain(from: ObjectId, to: ObjectId, edge_type: EdgeType) -> Self {
        Self {
            from,
            to,
            edge_type,
            from_anchor: None,
            to_anchor: None,
        }
    }

    pub fn is_anchored(&self) -> bool {
        self.from_anchor.is_some() || self.to_anchor.is_some()
    }
}

impl From<&Edge> for EdgeKey {
    fn from(edge: &Edge) -> Self {
        Self {
            from: edge.from,
            to: edge.to,
            edge_type: edge.edge_type.clone(),
            from_anchor: edge.from_anchor.clone(),
            to_anchor: edge.to_anchor.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum EdgeEdit {
    Put(Edge),
    Remove(EdgeKey),
}

/// One node and its incident edges from the same SQLite snapshot. Full values
/// are the revisions: neither updated_at nor edge creation time is unique.
#[derive(Debug, Clone)]
pub struct EditSnapshot {
    node: ObjectMetadata,
    edges: HashMap<EdgeKey, Edge>,
    ontology: Arc<EffectiveOntology>,
}

impl EditSnapshot {
    pub fn node(&self) -> &ObjectMetadata {
        &self.node
    }

    pub fn edges(&self) -> &HashMap<EdgeKey, Edge> {
        &self.edges
    }

    /// Start another edit from precisely the committed state, not a later read.
    pub fn patch(self) -> GraphEdit {
        GraphEdit {
            operation_id: Uuid::new_v4(),
            node: self.node.clone(),
            subject: self.node.id,
            ontology: self.ontology.clone(),
            original: Some(self),
            resolutions: HashMap::new(),
            edges: Vec::new(),
        }
    }
}

/// One create or conditional patch. Keep the operation ID on retry of this
/// intent. The ID is correlation, not durable deduplication.
#[derive(Debug, Clone)]
pub struct GraphEdit {
    pub operation_id: Uuid,
    pub node: ObjectMetadata,
    pub edges: Vec<EdgeEdit>,
    subject: ObjectId,
    ontology: Arc<EffectiveOntology>,
    original: Option<EditSnapshot>,
    resolutions: HashMap<String, ObjectId>,
}

impl GraphEdit {
    pub fn original(&self) -> Option<&EditSnapshot> {
        self.original.as_ref()
    }

    pub fn ontology(&self) -> &EffectiveOntology {
        &self.ontology
    }
}

#[derive(Debug)]
pub struct EditReceipt {
    pub operation_id: Uuid,
    pub committed: EditSnapshot,
    /// Exactly the events published after commit, in submission order.
    pub changes: Vec<GraphChange>,
    /// Includes both ends of changed edges and neighbors displaying a rename.
    pub affected_ids: HashSet<ObjectId>,
}

#[derive(Debug, thiserror::Error)]
pub enum EditError {
    #[error("Request {0} already committed a different operation; start a new turn")]
    RequestConflict(Uuid),
    #[error("Node {0} already exists")]
    AlreadyExists(ObjectId),
    #[error("Node {0} no longer exists")]
    Deleted(ObjectId),
    #[error("Node {0} changed since the edit began")]
    NodeChanged(ObjectId),
    #[error("Relationship changed since the edit began: {0:?}")]
    EdgeChanged(EdgeKey),
    #[error("The active ontology changed; reload the universe before editing")]
    OntologyChanged,
    #[error("Cannot change the subject ID of an edit")]
    WrongSubject,
    #[error("Expected one operation per incident relationship: {0:?}")]
    InvalidOperation(EdgeKey),
    #[error("Edge endpoint {0} does not exist")]
    MissingEndpoint(ObjectId),
    #[error("Invalid node: {0}")]
    InvalidNode(#[source] anyhow::Error),
    #[error("Invalid relationship {key:?}: {reason}")]
    InvalidEdge {
        key: EdgeKey,
        #[source]
        reason: anyhow::Error,
    },
    #[error("Pre-existing invalid relationship {key:?}; repair explicitly: {reason}")]
    PreexistingViolation {
        key: EdgeKey,
        #[source]
        reason: anyhow::Error,
    },
    #[error(transparent)]
    Cancelled(#[from] InferenceError),
    #[error(transparent)]
    Database(#[from] rusqlite::Error),
    #[error(transparent)]
    Storage(#[from] anyhow::Error),
}

impl KnowledgeGraph {
    /// Reserve nothing. An existing ID at commit is a conflict, never an update.
    pub fn begin_create(&self, node: ObjectMetadata) -> GraphEdit {
        GraphEdit {
            operation_id: Uuid::new_v4(),
            subject: node.id,
            node,
            ontology: self.ontology(),
            original: None,
            resolutions: HashMap::new(),
            edges: Vec::new(),
        }
    }

    /// Capture the baseline before presenting a draft to its author.
    pub fn begin_patch(&self, id: ObjectId) -> Result<GraphEdit, EditError> {
        // Always acquire the ontology before SQLite, as schema publication does.
        let ontology = self.ontology();
        let mut conn = self.storage.conn.lock();
        let tx = conn.transaction()?;
        let node = Storage::get_node_on(&tx, id)?.ok_or(EditError::Deleted(id))?;
        let edges = incident(&tx, id)?;
        tx.commit()?;
        Ok(EditSnapshot {
            node,
            edges,
            ontology,
        }
        .patch())
    }

    /// Commit the node and its explicit edge diff, without inference, projection
    /// or layout writes. A failed attempt leaves the draft intact and publishes
    /// nothing. Once COMMIT wins the cancellation permit the result is success.
    ///
    /// A patch protects the original node and each submitted relationship key
    /// (including expected absence). Retyping also protects and validates every
    /// retained incident edge. Unrelated edits are merged into the returned
    /// snapshot; omitted edges are never interpreted as deletions.
    ///
    /// # Legacy repair
    ///
    /// A schema-invalid legacy relationship may contain useful evidence. A GM
    /// can defer repair and edit unrelated fields without touching that row.
    /// On retype, [EditError::PreexistingViolation] distinguishes a retained
    /// violation from one introduced by the edit. Show the original directed
    /// edge and payload from [GraphEdit::original] alongside the proposed rules;
    /// let the GM cancel, correct an endpoint type (preserving the exact row),
    /// or explicitly remove that key and put a confirmed replacement together.
    /// Do not reconstruct a relationship from prose or discard omitted rows.
    /// Every new or changed edge and the result of a retype must be valid.
    pub fn commit_edit(
        &self,
        edit: &GraphEdit,
        token: &CancellationToken,
    ) -> Result<EditReceipt, EditError> {
        self.write_edit(
            token,
            |tx| self.stage_edit(tx, edit),
            |receipt| &receipt.changes,
        )
    }

    fn write_edit<T>(
        &self,
        token: &CancellationToken,
        stage: impl FnOnce(&Transaction<'_>) -> Result<T, EditError>,
        events: impl FnOnce(&T) -> &[GraphChange],
    ) -> Result<T, EditError> {
        token.check_cancelled()?;
        let mut conn = self.storage.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        token.check_cancelled()?;
        let result = stage(&tx)?;
        {
            let _permit = token.publication_permit()?;
            tx.commit()?;
        }
        for change in events(&result) {
            self.emit_change(change.clone());
        }
        Ok(result)
    }

    fn stage_edit(&self, tx: &Transaction<'_>, edit: &GraphEdit) -> Result<EditReceipt, EditError> {
        check_ontology(tx, &edit.ontology)?;
        let prepared = edit.prepare_resolutions().map_err(EditError::InvalidNode)?;
        let edit = prepared.as_ref();
        let id = edit.subject;
        if edit.node.id != id {
            return Err(EditError::WrongSubject);
        }
        let original = edit.original();
        match (original, Storage::get_node_on(tx, id)?) {
            (None, Some(_)) => return Err(EditError::AlreadyExists(id)),
            (Some(_), None) => return Err(EditError::Deleted(id)),
            (Some(before), Some(current)) if before.node != current => {
                return Err(EditError::NodeChanged(id));
            }
            _ => {}
        }
        let mut edges = incident(tx, id)?;
        edit.check_resolution_baseline(&edges)?;
        let retyped = original.is_some_and(|old| old.node.object_type != edit.node.object_type);
        let renamed = original.is_some_and(|old| old.node.name != edit.node.name);
        let rebound = original.is_some_and(|old| old.node.schema_name != edit.node.schema_name);
        let owner_changed = retyped
            || rebound
            || original.is_some_and(|old| old.node.properties != edit.node.properties);
        let operations = edit.checked_operations(&edges, retyped)?;
        self.schema_manager
            .validate_object_strict(&edit.ontology, &edit.node)
            .map_err(EditError::InvalidNode)?;

        let mut changes = Vec::new();
        let mut affected_ids = HashSet::new();
        let node = stage_node(tx, edit, &mut changes)?;
        if !changes.is_empty() {
            affected_ids.insert(id);
        }

        for (key, operation) in operations {
            if key.from != id
                && let Some(previous) = edges.get(&key)
                && !matches!(operation, EdgeEdit::Put(edge) if edge == previous)
            {
                edit.check_incoming_evidence(tx, &key)?;
            }
            match operation {
                EdgeEdit::Put(edge) => {
                    if edges.get(&key) == Some(edge) {
                        continue;
                    }
                    self.validate_incident(tx, edit, edge, None)?;
                    Storage::upsert_edge_on(tx, edge)?;
                    changes.push(GraphChange::EdgeUpserted(edge.clone()));
                    edges.insert(key.clone(), edge.clone());
                }
                EdgeEdit::Remove(_) => {
                    if edges.remove(&key).is_none() {
                        continue;
                    }
                    if Storage::delete_edge_on(tx, &key)? != 1 {
                        return Err(anyhow::anyhow!("Edge removal was ignored").into());
                    }
                    changes.push(if key.is_anchored() {
                        GraphChange::AnchoredEdgeDeleted(key.clone())
                    } else {
                        GraphChange::EdgeDeleted {
                            from: key.from,
                            to: key.to,
                            edge_type: key.edge_type.to_string(),
                        }
                    });
                }
            }
            affected_ids.extend([key.from, key.to]);
        }
        if let Some(before) = original {
            for (key, edge) in &edges {
                if renamed {
                    affected_ids.extend([key.from, key.to]);
                }
                // Even an explicit payload change retains the old selector.
                // Resolving the same key under a different key field can pick
                // another item without making the new endpoint invalid.
                if retyped && before.edges.contains_key(key) {
                    for (owner, anchor) in [(key.from, &key.from_anchor), (key.to, &key.to_anchor)]
                    {
                        if owner == id
                            && let Some(anchor) = anchor
                        {
                            edit.ontology
                                .check_anchor_owner(&edit.ontology, &before.node, &node, anchor)
                                .map_err(|reason| EditError::InvalidEdge {
                                    key: key.clone(),
                                    reason,
                                })?;
                        }
                    }
                }
                // A retained edge can become invalid without an explicit Put.
                // Check current rows, including peer writes since begin_patch.
                // Even plain exact rules bind both endpoints to their namespace.
                let rebound_exact = rebound
                    && edit
                        .ontology
                        .edge(edge.edge_type.as_str())
                        .is_some_and(|s| s.definition.rule.is_some());
                if rebound_exact
                    || (owner_changed && edge.is_anchored())
                    || (retyped && before.edges.get(key) == Some(edge))
                {
                    self.validate_incident(tx, edit, edge, Some(&before.node))?;
                }
            }
        }
        // Validate the final set, never an intermediate Put before its Remove.
        // A retype may narrow a retained field from many to one.
        for (key, edge) in &edges {
            if !retyped && original.and_then(|s| s.edges.get(key)) == Some(edge) {
                continue;
            }
            let result = if edge.from == id {
                edit.ontology
                    .check_cardinality(edge, &node.object_type, edges.values())
            } else if edit
                .ontology
                .edge(edge.edge_type.as_str())
                .is_some_and(|s| !s.pairs.is_empty() || s.definition.rule.is_some())
            {
                let source = endpoint(tx, edge.from)?;
                super::edges::check_outgoing(tx, &edit.ontology, edge, &source.object_type)
            } else {
                continue;
            };
            result.map_err(|reason| EditError::InvalidEdge {
                key: key.clone(),
                reason,
            })?;
        }
        edit.check_resolution_targets(&edges)
            .map_err(EditError::InvalidNode)?;
        Ok(EditReceipt {
            operation_id: edit.operation_id,
            committed: EditSnapshot {
                node,
                edges,
                ontology: edit.ontology.clone(),
            },
            changes,
            affected_ids,
        })
    }

    fn validate_incident(
        &self,
        tx: &Transaction<'_>,
        edit: &GraphEdit,
        edge: &Edge,
        previous: Option<&ObjectMetadata>,
    ) -> Result<(), EditError> {
        let other_id = if edge.from == edit.subject {
            edge.to
        } else {
            edge.from
        };
        let other = if other_id == edit.subject {
            None
        } else {
            Some(endpoint(tx, other_id)?)
        };
        let validate = |node: &ObjectMetadata| {
            let peer = other.as_ref().unwrap_or(node);
            let (source, target) = if edge.from == edit.subject {
                (node, peer)
            } else {
                (peer, node)
            };
            if previous.is_some() {
                self.schema_manager
                    .validate_retained_edge(&edit.ontology, edge, source, target)
            } else {
                self.schema_manager
                    .validate_edge_strict(&edit.ontology, edge, source, target)
            }
        };
        validate(&edit.node).map_err(|reason| {
            let key = EdgeKey::from(edge);
            if previous.is_some_and(|old| validate(old).is_err()) {
                EditError::PreexistingViolation { key, reason }
            } else {
                EditError::InvalidEdge { key, reason }
            }
        })
    }
}

impl GraphEdit {
    fn checked_operations(
        &self,
        current: &HashMap<EdgeKey, Edge>,
        retyped: bool,
    ) -> Result<Vec<(EdgeKey, &EdgeEdit)>, EditError> {
        let baseline = self.original().map(|before| &before.edges);
        if let Some(before) = baseline
            && retyped
        {
            for key in before.keys().chain(current.keys()) {
                if before.get(key) != current.get(key) {
                    return Err(EditError::EdgeChanged(key.clone()));
                }
            }
        }
        let mut seen = HashSet::new();
        self.edges
            .iter()
            .map(|operation| {
                let key = match operation {
                    EdgeEdit::Put(edge) => EdgeKey::from(edge),
                    EdgeEdit::Remove(key) => key.clone(),
                };
                if (key.from != self.subject && key.to != self.subject) || !seen.insert(key.clone())
                {
                    return Err(EditError::InvalidOperation(key));
                }
                if baseline.and_then(|before| before.get(&key)) != current.get(&key) {
                    return Err(EditError::EdgeChanged(key));
                }
                Ok((key, operation))
            })
            .collect()
    }
}

fn incident(conn: &Connection, id: ObjectId) -> Result<HashMap<EdgeKey, Edge>, EditError> {
    Ok(Storage::get_edges_on(conn, id)?
        .into_iter()
        .map(|edge| (EdgeKey::from(&edge), edge))
        .collect())
}

pub(super) fn endpoint(conn: &Connection, id: ObjectId) -> Result<ObjectMetadata, EditError> {
    Storage::get_node_on(conn, id)?.ok_or(EditError::MissingEndpoint(id))
}

pub(super) fn check_ontology(
    conn: &Connection,
    ontology: &EffectiveOntology,
) -> Result<(), EditError> {
    if !ontology.matches_definitions(&Storage::load_schemas_on(conn)?) {
        return Err(EditError::OntologyChanged);
    }
    Ok(())
}

fn stage_node(
    tx: &Transaction<'_>,
    edit: &GraphEdit,
    changes: &mut Vec<GraphChange>,
) -> Result<ObjectMetadata, EditError> {
    let mut node = edit.node.clone();
    let written = if let Some(before) = edit.original() {
        node.created_at = before.node.created_at;
        node.updated_at = before.node.updated_at;
        if before.node == node {
            return Ok(node);
        }
        node.touch();
        tx.execute(
            "UPDATE nodes SET object_type=?2, schema_name=?3, name=?4, properties=?5, updated_at=?6, visibility_overrides=?7 WHERE id=?1",
            params![node.id.to_string(), node.object_type, node.schema_name, node.name,
                node.properties.to_string(), node.updated_at.to_rfc3339(),
                serde_json::to_string(&node.visibility_overrides).map_err(anyhow::Error::from)?],
        )?
    } else {
        tx.execute(
            "INSERT INTO nodes (id, object_type, schema_name, name, properties, created_at, updated_at, visibility_overrides)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![node.id.to_string(), node.object_type, node.schema_name, node.name,
                node.properties.to_string(), node.created_at.to_rfc3339(), node.updated_at.to_rfc3339(),
                serde_json::to_string(&node.visibility_overrides).map_err(anyhow::Error::from)?],
        )?
    };
    if written != 1 {
        return Err(anyhow::anyhow!("Node write was ignored").into());
    }
    if edit.original.is_none() {
        super::citations::assign(tx, &node.id.to_string(), &node.object_type, &node.name)?;
    }
    changes.push(GraphChange::ObjectUpserted {
        id: node.id,
        created: edit.original.is_none(),
    });
    Ok(node)
}
