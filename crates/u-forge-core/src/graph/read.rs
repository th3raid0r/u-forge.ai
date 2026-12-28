//! Unprojected facts for trusted callers. For viewpoint-scoped reads use
//! [`KnowledgeGraph::viewpoint`] instead. Fetch a node by UUID with
//! [`KnowledgeGraph::get_object`]; a missing ID returns `None`.
//!
//! Offset pages bound row counts, not bytes or storage work: storage loads
//! all matching nodes or incident edges before sorting and slicing. Offsets
//! apply to an unchanged graph; separate calls do not share a snapshot.

use crate::{Edge, KnowledgeGraph, ObjectId};
use anyhow::{Context, Result, ensure};
use rusqlite::params;
use serde::Serialize;

pub const PAGE_SIZE: usize = 32;

#[derive(Debug, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_offset: Option<usize>,
}

/// Take a page from an already ordered sequence.
pub fn page<T>(items: impl Iterator<Item = T>, offset: usize) -> Page<T> {
    let mut rest = items.skip(offset);
    let items = rest.by_ref().take(PAGE_SIZE).collect();
    let next_offset = rest.next().map(|_| offset + PAGE_SIZE);
    Page { items, next_offset }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Match {
    Missing,
    Unique,
    Ambiguous,
}

#[derive(Debug, Serialize)]
pub struct Lookup {
    pub outcome: Match,
    pub candidates: Page<CandidateId>,
}

#[derive(Debug, Serialize)]
pub struct CandidateId {
    pub id: ObjectId,
    pub object_type: String,
}

/// A GM identity, not a projected viewpoint fact or a hydrated node.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct InventoryItem {
    pub id: ObjectId,
    pub name: String,
    pub object_type: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct InventoryPage {
    pub items: Vec<InventoryItem>,
    pub next_cursor: Option<String>,
    /// Compare with a fresh first page after downstream reads to detect edits.
    pub revision: String,
}

impl KnowledgeGraph {
    /// Enumerate all GM identities by UUID without loading properties or edges.
    /// Start with None. Follow the opaque cursor until None; restart on error.
    /// Writes (including index updates) can invalidate the scan. Never hold a
    /// snapshot or the connection lock between calls.
    pub fn inventory(&self, cursor: Option<&str>) -> Result<InventoryPage> {
        let mut conn = self.storage.conn.lock();
        let tx = conn.transaction()?;
        // data_version sees other connections; total_changes sees our writes.
        // Read both and the rows in the same SQLite read transaction.
        let external: i64 = tx.query_row("PRAGMA data_version", [], |row| row.get(0))?;
        let revision = format!(
            "{}:{}:{external}",
            self.storage.connection_id,
            tx.total_changes()
        );
        let after = match cursor {
            None => String::new(),
            Some(cursor) => {
                let (prior, id) = cursor
                    .rsplit_once('/')
                    .context("Invalid inventory cursor")?;
                ensure!(prior == revision, "Inventory changed; restart the scan");
                ObjectId::parse_str(id)?.to_string()
            }
        };
        let mut stmt = tx.prepare(
            "SELECT id, name, object_type FROM nodes WHERE id > ?1 ORDER BY id LIMIT ?2",
        )?;
        let mut rows = stmt.query(params![after, (PAGE_SIZE + 1) as i64])?;
        let mut items = Vec::with_capacity(PAGE_SIZE);
        while let Some(row) = rows.next()? {
            items.push(InventoryItem {
                id: ObjectId::parse_str(row.get_ref(0)?.as_str()?)?,
                name: row.get(1)?,
                object_type: row.get(2)?,
            });
        }
        let next_cursor = if items.len() > PAGE_SIZE {
            items.pop();
            Some(format!("{revision}/{}", items[PAGE_SIZE - 1].id))
        } else {
            None
        };
        Ok(InventoryPage {
            items,
            next_cursor,
            revision,
        })
    }

    /// Exact name across all types, ordered by UUID. Outcome describes
    /// the entire match set even when the requested page is empty.
    pub fn find_exact(&self, name: &str, offset: usize) -> Result<Lookup> {
        let mut nodes = self.find_by_name_only(name)?;
        nodes.sort_by_key(|node| node.id.0);
        let outcome = match nodes.len() {
            0 => Match::Missing,
            1 => Match::Unique,
            _ => Match::Ambiguous,
        };
        let candidates = page(
            nodes.into_iter().map(|node| CandidateId {
                id: node.id,
                object_type: node.object_type,
            }),
            offset,
        );
        Ok(Lookup {
            outcome,
            candidates,
        })
    }

    /// Incoming and outgoing facts in directed key order, including both
    /// selectors. A missing owner is distinct from an empty page.
    pub fn incident_edges(&self, id: ObjectId, offset: usize) -> Result<Option<Page<Edge>>> {
        if self.get_object(id)?.is_none() {
            return Ok(None);
        }
        let mut edges = self.get_relationships(id)?;
        edges.sort_by(|a, b| {
            (
                a.from.0,
                a.to.0,
                &a.edge_type.0,
                &a.from_anchor,
                &a.to_anchor,
            )
                .cmp(&(
                    b.from.0,
                    b.to.0,
                    &b.edge_type.0,
                    &b.from_anchor,
                    &b.to_anchor,
                ))
        });
        Ok(Some(page(edges.into_iter(), offset)))
    }
}
