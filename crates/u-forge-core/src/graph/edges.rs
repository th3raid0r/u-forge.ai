//! Edge CRUD methods for KnowledgeGraphStorage.

use super::edit::{check_ontology, endpoint};
use super::storage::*;
use anyhow::{Context, Result};
use rusqlite::{Connection, TransactionBehavior, params};

use crate::{Edge, EdgeAnchor, EdgeKey, EdgeType, KnowledgeGraph, ObjectId};

impl KnowledgeGraph {
    /// Directed relationships at one exact embedded endpoint, in either direction.
    /// Owner-wide reads remain available through `get_relationships`.
    pub fn get_anchor_relationships(
        &self,
        owner: ObjectId,
        anchor: &EdgeAnchor,
    ) -> Result<Vec<Edge>> {
        let ontology = self.ontology();
        let mut conn = self.storage.conn.lock();
        let tx = conn.transaction()?;
        check_ontology(&tx, &ontology)?;
        let node = endpoint(&tx, owner)?;
        ontology.anchor_item(&node, anchor)?;
        let mut stmt = tx.prepare(
            "SELECT source_id, target_id, edge_type, weight, metadata, created_at,
                    source_collection, source_key, target_collection, target_key
             FROM edges
             WHERE (source_id = ?1 AND source_collection = ?2 AND source_key = ?3)
                OR (target_id = ?1 AND target_collection = ?2 AND target_key = ?3)",
        )?;
        let rows = stmt.query_map(
            params![owner.to_string(), anchor.collection, anchor.key],
            RawEdgeRow::from_row,
        )?;
        rows.map(|row| row?.into_edge()).collect()
    }

    /// Standalone edges and the import edge phase must not race a retype or
    /// validate against an old cache after a second connection changed rules.
    pub(crate) fn write_validated_edges(&self, edges: &[Edge]) -> Result<()> {
        let ontology = self.ontology();
        let mut conn = self.storage.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        check_ontology(&tx, &ontology)?;
        for edge in edges {
            let source = endpoint(&tx, edge.from)?;
            let target = endpoint(&tx, edge.to)?;
            self.schema_manager
                .validate_edge_strict(&ontology, edge, &source, &target)?;
            check_outgoing(&tx, &ontology, edge, &source.object_type)?;
            // Triple-only callers (including JSONL) cannot express a reviewed
            // deletion of existing fields. Use a revision-checked edit for that.
            if edge.metadata.is_empty() && !edge.is_anchored() {
                let occupied: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM edges WHERE source_id=?1 AND target_id=?2 AND edge_type=?3
                    AND source_collection='' AND target_collection='' AND metadata <> '{}')",
                    params![edge.from.to_string(), edge.to.to_string(), edge.edge_type.as_str()],
                    |row| row.get(0),
                )?;
                anyhow::ensure!(
                    !occupied,
                    "Cannot replace saved relationship metadata without an explicit edit"
                );
            }
            KnowledgeGraphStorage::upsert_edge_on(&tx, edge)?;
        }
        tx.commit().context("Failed to commit validated edges")
    }
}

pub(super) fn check_outgoing(
    conn: &Connection,
    ontology: &crate::schema::EffectiveOntology,
    edge: &Edge,
    source: &str,
) -> Result<()> {
    if ontology
        .edge(edge.edge_type.as_str())
        .is_some_and(|s| s.single_target(source))
    {
        ontology.check_cardinality(
            edge,
            source,
            KnowledgeGraphStorage::get_edges_on(conn, edge.from)?.iter(),
        )?;
    }
    Ok(())
}

impl KnowledgeGraphStorage {
    pub(super) fn edge_lines_on(
        conn: &rusqlite::Connection,
        id: ObjectId,
        mut remaining: usize,
    ) -> Result<Option<Vec<crate::types::EvidenceField>>> {
        let mut stmt = conn.prepare_cached(
            "SELECT e.source_id, e.target_id, e.edge_type, e.weight, e.metadata, e.created_at,
                    e.source_collection, e.source_key, e.target_collection, e.target_key,
                    src.name, dst.name FROM edges e
             JOIN nodes src ON src.id = e.source_id JOIN nodes dst ON dst.id = e.target_id
             WHERE e.source_id = ?1 OR e.target_id = ?1",
        )?;
        let rows = stmt.query_map([id.to_string()], |row| {
            Ok((
                RawEdgeRow::from_row(row)?,
                row.get::<_, String>(10)?,
                row.get::<_, String>(11)?,
            ))
        })?;
        let mut fields = Vec::new();
        for row in rows {
            let (edge, from, to) = row?;
            // Each metadata key repeats the complete directed path. Stop
            // expanding before collecting and sorting an oversized edge.
            for (path, value) in edge.into_edge()?.evidence(&from, &to) {
                let Some(left) = remaining.checked_sub(path.len() + value.len() + 3) else {
                    return Ok(None);
                };
                remaining = left;
                fields.push((path, value));
            }
        }
        Ok(Some(fields))
    }

    /// Atomically insert or update a batch of edges.
    pub fn upsert_edges(&self, edges: &[Edge]) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .context("Failed to begin edge batch")?;
        // Raw storage historically permits ungoverned legacy rows. Exact
        // contracts opt in even here; compile the persisted view under lock.
        let schemas = Self::load_schemas_on(&tx)?;
        let view = schemas
            .iter()
            .any(|s| s.edge_types.values().any(|e| e.rule.is_some()))
            .then(|| crate::EffectiveOntology::new(schemas))
            .transpose()?;
        for edge in edges {
            if let Some(ontology) = &view
                && ontology
                    .edge(edge.edge_type.as_str())
                    .is_some_and(|s| s.definition.rule.is_some())
            {
                let source = endpoint(&tx, edge.from)?;
                let target = endpoint(&tx, edge.to)?;
                crate::SchemaManager::check_edge(
                    ontology,
                    edge,
                    &source,
                    &target,
                    crate::schema::AnchorCheck::New,
                )?;
                check_outgoing(&tx, ontology, edge, &source.object_type)?;
            }
            Self::upsert_edge_on(&tx, edge)?;
        }
        tx.commit().context("Failed to commit edge batch")?;
        Ok(())
    }

    /// Insert or replace an edge.
    ///
    /// `INSERT OR REPLACE` is safe here because the `edges` table has no
    /// cascading children. Uniqueness includes both endpoint selectors;
    /// a plain edge never replaces an anchored sibling.
    ///
    /// `EdgeType` is stored via `as_str()` and read back via `EdgeType::new(s)`,
    /// which round-trips correctly.
    pub fn upsert_edge(&self, edge: Edge) -> Result<()> {
        self.upsert_edges(&[edge])
    }

    pub(super) fn upsert_edge_on(conn: &Connection, edge: &Edge) -> Result<()> {
        anyhow::ensure!(edge.weight.is_finite(), "Edge weight must be finite");
        let (src, src_key) = EdgeAnchor::columns(edge.from_anchor.as_deref())?;
        let (dst, dst_key) = EdgeAnchor::columns(edge.to_anchor.as_deref())?;
        let meta_json =
            serde_json::to_string(&edge.metadata).context("Failed to serialise edge metadata")?;
        let written = conn
            .prepare_cached(
                "INSERT OR REPLACE INTO edges
                 (source_id, target_id, edge_type, weight, metadata, created_at,
                  source_collection, source_key, target_collection, target_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )?
            .execute(params![
                edge.from.hyphenated().to_string(),
                edge.to.hyphenated().to_string(),
                edge.edge_type.as_str(),
                edge.weight as f64,
                meta_json,
                edge.created_at.to_rfc3339(),
                src,
                src_key,
                dst,
                dst_key,
            ])
            .context("Failed to upsert edge")?;
        anyhow::ensure!(written == 1, "Edge write was ignored");
        Ok(())
    }

    /// Return all edges incident on `node_id` (both outgoing **and** incoming).
    ///
    /// Each `Edge` is returned exactly once with its canonical `from`/`to`
    /// direction as stored; the caller should check both fields when the
    /// direction matters.
    pub fn get_edges(&self, node_id: ObjectId) -> Result<Vec<Edge>> {
        Self::get_edges_on(&self.conn.lock(), node_id)
    }

    pub(super) fn get_edges_on(conn: &Connection, node_id: ObjectId) -> Result<Vec<Edge>> {
        let id_str = node_id.hyphenated().to_string();
        let mut stmt = conn.prepare(
            "SELECT source_id, target_id, edge_type, weight, metadata, created_at,
                    source_collection, source_key, target_collection, target_key
             FROM edges
             WHERE source_id = ?1 OR target_id = ?1",
        )?;
        let rows = stmt.query_map(params![id_str], RawEdgeRow::from_row)?;

        let mut edges = Vec::new();
        for row in rows {
            edges.push(row?.into_edge()?);
        }
        Ok(edges)
    }

    /// Return every edge stored in the graph in a single query.
    ///
    /// Prefer this over repeated `get_edges()` calls when building a full graph
    /// snapshot — one `SELECT * FROM edges` is far cheaper than N per-node
    /// round-trips.
    pub fn get_all_edges(&self) -> Result<Vec<Edge>> {
        Self::get_all_edges_on(&self.conn.lock())
    }

    pub(super) fn get_all_edges_on(conn: &rusqlite::Connection) -> Result<Vec<Edge>> {
        let mut stmt = conn.prepare(
            "SELECT source_id, target_id, edge_type, weight, metadata, created_at,
                    source_collection, source_key, target_collection, target_key
             FROM edges",
        )?;
        let rows = stmt.query_map([], RawEdgeRow::from_row)?;

        let mut edges = Vec::new();
        for row in rows {
            edges.push(row?.into_edge()?);
        }
        Ok(edges)
    }

    /// Return the IDs of all nodes reachable in exactly one hop from
    /// `node_id`, following both outgoing and incoming edges.
    ///
    /// Results are deduplicated via `SELECT DISTINCT`.
    pub fn get_neighbors(&self, node_id: ObjectId) -> Result<Vec<ObjectId>> {
        let conn = self.conn.lock();
        let id_str = node_id.hyphenated().to_string();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT
                 CASE WHEN source_id = ?1 THEN target_id ELSE source_id END
             FROM edges
             WHERE source_id = ?1 OR target_id = ?1",
        )?;
        let rows = stmt.query_map(params![id_str], |row| row.get::<_, String>(0))?;

        let mut neighbors = Vec::new();
        for row in rows {
            let uuid_str = row?;
            neighbors.push(
                ObjectId::parse_str(&uuid_str)
                    .with_context(|| format!("Invalid neighbor UUID: '{uuid_str}'"))?,
            );
        }
        Ok(neighbors)
    }

    /// Delete a specific edge identified by its (source, target, edge_type) triplet.
    ///
    /// Returns `Ok(())` even if the edge did not exist (idempotent delete).
    pub fn delete_edge(&self, from: ObjectId, to: ObjectId, edge_type: &str) -> Result<()> {
        let key = EdgeKey::plain(from, to, EdgeType::new(edge_type));
        Self::delete_edge_on(&self.conn.lock(), &key)?;
        Ok(())
    }

    pub(super) fn delete_edge_on(conn: &Connection, key: &EdgeKey) -> Result<usize> {
        let (src, src_key) = EdgeAnchor::columns(key.from_anchor.as_deref())?;
        let (dst, dst_key) = EdgeAnchor::columns(key.to_anchor.as_deref())?;
        conn.execute(
            "DELETE FROM edges WHERE source_id = ?1 AND target_id = ?2 AND edge_type = ?3
             AND source_collection = ?4 AND source_key = ?5 AND target_collection = ?6 AND target_key = ?7",
            params![
                key.from.to_string(), key.to.to_string(), key.edge_type.as_str(),
                src, src_key, dst, dst_key,
            ],
        )
        .context("Failed to delete edge")
    }
}
