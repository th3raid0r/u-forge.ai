//! Shared lexical projection for durable import work and optional enrichment.
//! Only this writer assigns slots. Kind and text are never proof of ownership.

use std::collections::HashSet;

use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::storage::{KnowledgeGraphStorage, RawChunkRow, chunk_type_to_str};
use crate::queue::CancellationToken;
use crate::{ChunkId, ChunkType, ObjectId, TextChunk};

#[cfg(test)]
mod tests;

/// Snapshot taken in one read transaction; no lock spans splitting or inference.
#[derive(PartialEq, Eq)]
pub(super) struct ProjectionSource {
    node: ObjectId,
    text: String,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
    chunks: Vec<RawChunkRow>,
    ticket: Option<Vec<u8>>,
}

pub(super) struct Projection {
    source: ProjectionSource,
    pub(super) chunks: Vec<TextChunk>,
    reused: HashSet<i64>,
}

impl ProjectionSource {
    pub(super) fn read(conn: &Connection, node: ObjectId) -> Result<Option<Self>> {
        let Some(meta) = KnowledgeGraphStorage::get_node_on(conn, node)? else {
            return Ok(None);
        };
        let edges = KnowledgeGraphStorage::edge_lines_on(conn, node)?;
        let ticket = conn
            .prepare_cached("SELECT ticket FROM pending_import_index WHERE object_id = ?1")?
            .query_row([node.to_string()], |r| r.get(0))
            .optional()?;
        Ok(Some(Self {
            node,
            text: meta.flatten_for_embedding(&edges),
            created_at: meta.created_at,
            updated_at: meta.updated_at,
            chunks: KnowledgeGraphStorage::chunk_rows_for_node_on(conn, node)?,
            ticket,
        }))
    }

    pub(super) fn plan(self, kind: ChunkType) -> Result<Projection> {
        let mut chunks: Vec<_> = crate::text::split_text_with_counts(&self.text)
            .into_iter()
            .map(|(piece, count)| {
                TextChunk::with_token_count(self.node, piece, kind.clone(), count)
            })
            .collect();
        let mut reused = HashSet::new();
        for old in &self.chunks {
            // The two producers share one document. Unchanged slots keep the
            // original UUID, timestamp, kind, FTS entry and any compatible vectors.
            if let Some(slot) = old.projection_slot
                && let Some(chunk) = chunks.get_mut(usize::try_from(slot)?)
                && old.content == chunk.content
                && old.token_count == chunk.token_count as i64
            {
                chunk.id = ChunkId::parse_str(&old.id)?;
                reused.insert(slot);
            }
        }
        Ok(Projection {
            source: self,
            chunks,
            reused,
        })
    }
}

impl Projection {
    /// None means superseded. No writes are made until the entire source,
    /// including the ticket and ownership of each chunk, has been rechecked.
    pub(super) fn publish(
        &self,
        tx: &Transaction<'_>,
        token: &CancellationToken,
    ) -> Result<Option<usize>> {
        let node = self.source.node;
        if ProjectionSource::read(tx, node)?.as_ref() != Some(&self.source) {
            return Ok(None);
        }
        let key = node.to_string();
        let mut delete = tx.prepare_cached(
            "DELETE FROM chunks WHERE object_id = ?1 AND projection_slot = ?2 AND id = ?3",
        )?;
        for old in &self.source.chunks {
            if let Some(slot) = old.projection_slot
                && !self.reused.contains(&slot)
            {
                token.check_cancelled()?;
                delete.execute(params![key, slot, old.id])?;
            }
        }
        // A UUID collision must abort, never upsert over someone else's text.
        let mut insert = tx.prepare_cached(
            "INSERT INTO chunks (id, object_id, chunk_type, content, token_count, created_at, projection_slot)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        let mut written = 0;
        for (slot, chunk) in self.chunks.iter().enumerate() {
            let slot = i64::try_from(slot)?;
            if self.reused.contains(&slot) {
                continue;
            }
            token.check_cancelled()?;
            written += insert.execute(params![
                chunk.id.to_string(),
                key,
                chunk_type_to_str(&chunk.chunk_type),
                chunk.content,
                chunk.token_count as i64,
                chunk.created_at.to_rfc3339(),
                slot,
            ])?;
        }
        if let Some(ticket) = &self.source.ticket {
            token.check_cancelled()?;
            let acknowledged = tx
                .prepare_cached(
                    "DELETE FROM pending_import_index WHERE object_id = ?1 AND ticket = ?2",
                )?
                .execute(params![key, ticket])?;
            ensure!(
                acknowledged == 1,
                "Projection ticket changed during publication"
            );
        }
        Ok(Some(written))
    }
}

impl KnowledgeGraphStorage {
    /// Finish only work journaled by committed imports, including interrupted ones.
    pub(crate) fn project_pending_chunks(&self, token: &CancellationToken) -> Result<usize> {
        token.check_cancelled()?;
        let pending = {
            let conn = self.conn.lock();
            conn.prepare("SELECT object_id FROM pending_import_index")?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut plans = Vec::with_capacity(pending.len());
        for id in pending {
            token.check_cancelled()?;
            let source = {
                let mut conn = self.conn.lock();
                let tx = conn.transaction()?;
                ProjectionSource::read(&tx, ObjectId::parse_str(&id)?)?
            };
            if let Some(source) = source.filter(|s| s.ticket.is_some()) {
                plans.push(source.plan(ChunkType::Imported)?);
            }
        }
        token.check_cancelled()?;
        if plans.is_empty() {
            return Ok(0);
        }
        self.publish_pending(&plans, token)
    }

    fn publish_pending(&self, plans: &[Projection], token: &CancellationToken) -> Result<usize> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut written = 0;
        for plan in plans {
            token.check_cancelled()?;
            written += plan.publish(&tx, token)?.unwrap_or(0);
        }
        let _permit = token.publication_permit()?;
        tx.commit()?;
        Ok(written)
    }
}
