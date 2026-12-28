//! Node CRUD methods for KnowledgeGraphStorage.

use super::storage::*;
use anyhow::{Context, Result};
use rusqlite::{OptionalExtension, params};

use crate::types::{ObjectId, ObjectMetadata};

impl KnowledgeGraphStorage {
    /// Atomically insert or update a batch of nodes.
    pub fn upsert_nodes(&self, metadata: &[ObjectMetadata]) -> Result<()> {
        self.upsert_nodes_checked(metadata, None)
    }

    pub(crate) fn upsert_nodes_checked(
        &self,
        metadata: &[ObjectMetadata],
        ontology: Option<&crate::EffectiveOntology>,
    ) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .context("Failed to begin node batch")?;
        if let Some(ontology) = ontology {
            super::edit::check_ontology(&tx, ontology)?;
        }
        Self::upsert_nodes_on(&tx, metadata)?;
        tx.commit().context("Failed to commit node batch")?;
        Ok(())
    }

    pub(super) fn upsert_nodes_on(
        tx: &rusqlite::Transaction<'_>,
        metadata: &[ObjectMetadata],
    ) -> Result<()> {
        let mut statement = tx.prepare(
            "INSERT INTO nodes
                     (id, object_type, schema_name, name, properties, created_at, updated_at, visibility_overrides)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(id) DO UPDATE SET
                     object_type = excluded.object_type,
                     schema_name = excluded.schema_name,
                     name = excluded.name,
                     properties = excluded.properties,
                     visibility_overrides = excluded.visibility_overrides,
                     updated_at = excluded.updated_at",
        )?;
        for node in metadata {
            let id = node.id.to_string();
            statement.execute(params![
                id,
                &node.object_type,
                &node.schema_name,
                &node.name,
                node.properties.to_string(),
                node.created_at.to_rfc3339(),
                node.updated_at.to_rfc3339(),
                serde_json::to_string(&node.visibility_overrides)?,
            ])?;
            super::citations::assign(tx, &id, &node.object_type, &node.name)?;
        }

        Ok(())
    }

    /// Insert or update a node.
    ///
    /// Uses `ON CONFLICT(id) DO UPDATE SET …` (the SQLite upsert syntax) rather
    /// than `INSERT OR REPLACE` because `INSERT OR REPLACE` performs a DELETE
    /// followed by an INSERT, which would fire the `ON DELETE CASCADE` on the
    /// `edges` and `chunks` tables and wipe out every relationship and text
    /// chunk every time a node property changes.
    pub fn upsert_node(&self, metadata: ObjectMetadata) -> Result<()> {
        self.upsert_nodes(&[metadata])
            .context("Failed to upsert node")
    }

    /// Retrieve a node by its UUID.  Returns `Ok(None)` when the ID is unknown.
    pub fn get_node(&self, id: ObjectId) -> Result<Option<ObjectMetadata>> {
        Self::get_node_on(&self.conn.lock(), id)
    }

    pub(super) fn get_node_on(
        conn: &rusqlite::Connection,
        id: ObjectId,
    ) -> Result<Option<ObjectMetadata>> {
        let result = conn
            .query_row(
                "SELECT id, object_type, schema_name, name, properties, created_at, updated_at, visibility_overrides
                 FROM nodes
                 WHERE id = ?1",
                params![id.hyphenated().to_string()],
                RawNodeRow::from_row,
            )
            .optional()
            .context("Failed to query node by id")?;

        result.map(RawNodeRow::into_metadata).transpose()
    }

    /// Hydrate the search identity and its spelling in the same SQLite snapshot.
    /// A later lookup by UUID could pick up a replacement during reranking.
    pub(crate) fn cited_node(&self, id: ObjectId) -> Result<Option<(ObjectMetadata, String)>> {
        let row = self
            .conn
            .lock()
            .query_row(
                "SELECT id, object_type, schema_name, name, properties, created_at, updated_at,
                    visibility_overrides, handle
             FROM nodes JOIN citation_handles ON node_id = id WHERE id = ?1",
                [id.to_string()],
                |row| Ok((RawNodeRow::from_row(row)?, row.get(8)?)),
            )
            .optional()
            .context("Failed to query search identity")?;
        row.map(|(node, handle)| Ok((node.into_metadata()?, handle)))
            .transpose()
    }

    /// Return every node stored in the graph.
    pub fn get_all_objects(&self) -> Result<Vec<ObjectMetadata>> {
        Self::get_all_objects_on(&self.conn.lock())
    }

    pub(super) fn get_all_objects_on(conn: &rusqlite::Connection) -> Result<Vec<ObjectMetadata>> {
        let mut stmt = conn.prepare(
            "SELECT id, object_type, schema_name, name, properties, created_at, updated_at, visibility_overrides
             FROM nodes",
        )?;
        let rows = stmt.query_map([], RawNodeRow::from_row)?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row?.into_metadata()?);
        }
        Ok(out)
    }

    /// Find nodes whose `object_type` **and** `name` both match exactly.
    ///
    /// Uses the composite index `idx_nodes_name (object_type, name)`.
    pub fn find_nodes_by_name(&self, object_type: &str, name: &str) -> Result<Vec<ObjectMetadata>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, object_type, schema_name, name, properties, created_at, updated_at, visibility_overrides
             FROM nodes
             WHERE object_type = ?1 AND name = ?2",
        )?;
        let rows = stmt.query_map(params![object_type, name], RawNodeRow::from_row)?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row?.into_metadata()?);
        }
        Ok(out)
    }

    /// Find every exact name match, regardless of object type.
    pub fn find_nodes_by_name_only(&self, name: &str) -> Result<Vec<ObjectMetadata>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, object_type, schema_name, name, properties, created_at, updated_at, visibility_overrides
             FROM nodes
             WHERE name = ?1",
        )?;
        let rows = stmt.query_map(params![name], RawNodeRow::from_row)?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row?.into_metadata()?);
        }
        Ok(out)
    }

    /// Return a page of nodes ordered by name.
    ///
    /// Suitable for building full-graph snapshots incrementally without loading
    /// every node into memory at once.
    pub fn get_nodes_paginated(&self, offset: usize, limit: usize) -> Result<Vec<ObjectMetadata>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, object_type, schema_name, name, properties, created_at, updated_at, visibility_overrides
             FROM nodes
             ORDER BY name
             LIMIT ?1 OFFSET ?2",
        )?;
        let rows = stmt.query_map(params![limit as i64, offset as i64], RawNodeRow::from_row)?;

        let mut out = Vec::new();
        for row in rows {
            out.push(row?.into_metadata()?);
        }
        Ok(out)
    }

    /// Atomically set a single property on a node using SQLite's `json_set`.
    ///
    /// Pass a JSON value, not serialized text. SQLite interprets `key` as the
    /// path suffix after `$.`. Only a matching row gets a new timestamp.
    pub fn set_node_property(
        &self,
        id: ObjectId,
        key: &str,
        value: &serde_json::Value,
    ) -> Result<()> {
        let conn = self.conn.lock();
        let json_path = format!("$.{key}");
        let now = chrono::Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE nodes
             SET properties = json_set(properties, ?1, json(?2)),
                 updated_at = ?3
             WHERE id = ?4",
            params![
                json_path,
                value.to_string(),
                now,
                id.hyphenated().to_string(),
            ],
        )
        .context("Failed to set node property")?;
        Ok(())
    }

    /// Delete a node by ID.
    ///
    /// `ON DELETE CASCADE` on `edges` and `chunks` handles all dependent rows
    /// automatically — no manual cleanup is required.
    pub fn delete_node(&self, id: ObjectId) -> Result<()> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM nodes WHERE id = ?1",
            params![id.hyphenated().to_string()],
        )
        .context("Failed to delete node")?;
        Ok(())
    }
}
