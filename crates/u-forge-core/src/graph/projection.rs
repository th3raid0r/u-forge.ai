//! Shared lexical projection for durable graph work and optional enrichment.
//! Only this writer assigns slots. Kind and text are never proof of ownership.

use std::collections::HashSet;

use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::storage::{KnowledgeGraphStorage, RawChunkRow, chunk_type_to_str};
use crate::queue::CancellationToken;
use crate::{ChunkId, ChunkType, ObjectId, TextChunk};

#[cfg(test)]
mod tests;

// A projection contract, not a database schema version. Missing means the
// original #127 writer. Unknown versions are readable, never overwritten.
const REVISION: &str =
    "paths-v2/text-splitter-0.33.6/tiktoken-rs-0.12.1/o200k-harmony-ordinary/1024/reserve-128";
// Same Harmony vocabulary, ordinary encoding and splitter. Leave existing
// bindings intact; plan() still checks saved counts before reusing slots.
const PATHS_V2_0120: &str =
    "paths-v2/text-splitter-0.33.6/tiktoken-rs-0.12.0/o200k-harmony-ordinary/1024/reserve-128";
const _: () = assert!(super::MAX_CHUNK_TOKENS == 1024 && CITATION_RESERVE == 128);

fn bound(conn: &Connection) -> Result<bool> {
    let revision: Option<String> = conn
        .prepare_cached("SELECT value FROM schema_metadata WHERE key='search_projection'")?
        .query_row([], |r| r.get(0))
        .optional()?;
    ensure!(
        revision
            .as_deref()
            .is_none_or(|v| matches!(v, REVISION | PATHS_V2_0120)),
        "Unsupported search projection revision; use a compatible build"
    );
    Ok(revision.is_some())
}

pub(super) fn needs_upgrade(conn: &Connection) -> Result<bool> {
    Ok(!bound(conn)?
        && conn
            .prepare_cached("SELECT 1 FROM chunks WHERE projection_slot IS NOT NULL LIMIT 1")?
            .exists([])?)
}

fn bind(tx: &Transaction<'_>) -> Result<()> {
    tx.execute(
        "INSERT INTO schema_metadata(key,value) VALUES ('search_projection',?1)",
        [REVISION],
    )?;
    Ok(())
}

/// Snapshot taken in one read transaction; no lock spans splitting or inference.
#[derive(PartialEq, Eq)]
pub(super) struct ProjectionSource {
    node: ObjectId,
    document: crate::types::SearchDocument,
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

// Leave room for the field citation on continuation chunks. Very long
// paths fall back to their byte offset rather than breaking the token cap.
const CITATION_RESERVE: usize = 128;

impl crate::types::SearchDocument {
    fn citation(&self, offset: usize) -> String {
        let path = self.continuation(offset);
        if path.is_empty() {
            return String::new();
        }
        let label = format!("{path} (continued): ");
        if crate::text::count_tokens(&label) < CITATION_RESERVE {
            label
        } else {
            format!("Continued at byte {offset}: ")
        }
    }

    fn matches_slots(&self, slots: &[&RawChunkRow]) -> bool {
        let mut source = self.text.trim_end();
        let len = source.len();
        for (index, slot) in slots.iter().enumerate() {
            let offset = len - source.len();
            if slot.projection_slot != Some(index as i64) {
                return false;
            }
            let Some(raw) = slot.content.strip_prefix(&self.citation(offset)) else {
                return false;
            };
            let Some(rest) = source.strip_prefix(raw) else {
                return false;
            };
            if raw.is_empty() {
                return false;
            }
            source = rest;
        }
        source.is_empty()
    }

    fn pieces(&self) -> Result<Vec<(String, usize)>> {
        let source = self.text.trim_end();
        let count = crate::text::count_tokens(source);
        if count <= super::MAX_CHUNK_TOKENS {
            return Ok(vec![(source.to_owned(), count)]);
        }
        crate::text::splitter(super::MAX_CHUNK_TOKENS - CITATION_RESERVE)
            .chunk_indices(source)
            .map(|(offset, body)| {
                let mut piece = self.citation(offset);
                piece.push_str(body);
                let count = crate::text::count_tokens(&piece);
                ensure!(
                    count <= super::MAX_CHUNK_TOKENS,
                    "Oversized generated evidence"
                );
                Ok((piece, count))
            })
            .collect()
    }
}

impl ProjectionSource {
    pub(super) fn read(conn: &Connection, node: ObjectId) -> Result<Option<Self>> {
        Self::read_bounded(conn, node, usize::MAX)
    }

    fn read_bounded(conn: &Connection, node: ObjectId, limit: usize) -> Result<Option<Self>> {
        ensure!(
            !needs_upgrade(conn)?,
            "Refresh offline search before rechunking legacy projections"
        );
        let Some(meta) = KnowledgeGraphStorage::get_node_on(conn, node)? else {
            return Ok(None);
        };
        let Some(edges) = KnowledgeGraphStorage::edge_lines_on(conn, node, limit)? else {
            return Ok(None);
        };
        let Some(document) = meta.bounded_search_document(edges, limit) else {
            return Ok(None);
        };
        let ticket = conn
            .prepare_cached("SELECT ticket FROM pending_import_index WHERE object_id = ?1")?
            .query_row([node.to_string()], |r| r.get(0))
            .optional()?;
        Ok(Some(Self {
            node,
            document,
            created_at: meta.created_at,
            updated_at: meta.updated_at,
            chunks: KnowledgeGraphStorage::chunk_rows_for_node_on(conn, node)?,
            ticket,
        }))
    }

    pub(super) fn plan(self, kind: ChunkType) -> Result<Projection> {
        // Preserve the actual published boundaries, not merely the splitter
        // version: a transitive Unicode update must not silently redistribute
        // unchanged prose. Only the projection writer can assign these slots.
        let mut owned: Vec<_> = self
            .chunks
            .iter()
            .filter(|c| c.projection_slot.is_some())
            .collect();
        owned.sort_unstable_by_key(|c| c.projection_slot);
        let pieces = if self.document.matches_slots(&owned) {
            owned
                .into_iter()
                .map(|c| {
                    let count = crate::text::count_tokens(&c.content);
                    ensure!(
                        count <= super::MAX_CHUNK_TOKENS && c.token_count == count as i64,
                        "Token counts changed; review the search projection revision"
                    );
                    Ok((c.content.clone(), count))
                })
                .collect::<Result<Vec<_>>>()?
        } else {
            self.document.pieces()?
        };
        let mut chunks: Vec<_> = pieces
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
        if !bound(tx)? {
            bind(tx)?;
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

// Bound both retained plans and each write transaction. Never attempt a
// partial fan-out on the Details thread (the hub itself may be expensive).
const PAGE: usize = 32;
const INLINE: usize = 8;

impl crate::KnowledgeGraph {
    /// Replay committed edits offline, including interrupted imports. The
    /// return value counts new chunks, not tickets (unchanged slots are free).
    pub fn refresh_search(&self, token: &CancellationToken) -> Result<usize> {
        self.storage.project_pending_chunks(token)
    }

    /// Whether a committed edit still needs offline lexical publication.
    pub fn search_pending(&self) -> Result<bool> {
        if needs_upgrade(&self.storage.conn.lock())? {
            return Ok(true);
        }
        Ok(!self.storage.pending_page("", 1)?.is_empty())
    }

    /// After Save, publish small edits inline. Some contains the refreshed
    /// objects as optional semantic priority hints. None means committed but
    /// pending: run refresh_search off the foreground thread. An error here
    /// is also retryable and never means that the edit itself failed.
    pub fn refresh_search_after_save(&self) -> Result<Option<Vec<ObjectId>>> {
        self.refresh_search_after_save_with_cancellation(&CancellationToken::new())
    }

    /// As above, sharing the caller's publication gate (e.g. an agent turn).
    pub fn refresh_search_after_save_with_cancellation(
        &self,
        token: &CancellationToken,
    ) -> Result<Option<Vec<ObjectId>>> {
        token.check_cancelled()?;
        if needs_upgrade(&self.storage.conn.lock())? {
            return Ok(None);
        }
        let ids = self.storage.pending_page("", INLINE + 1)?;
        if ids.len() > INLINE {
            return Ok(None);
        }
        let Some(sources) = self.storage.inline_sources(&ids, token)? else {
            return Ok(None);
        };
        let mut plans = Vec::with_capacity(sources.len());
        for source in sources {
            token.check_cancelled()?;
            plans.push(source.plan(ChunkType::Imported)?);
        }
        if !plans.is_empty() {
            self.storage.publish_pending(&plans, token)?;
        }
        Ok(self.storage.pending_page("", 1)?.is_empty().then_some(ids))
    }
}

impl KnowledgeGraphStorage {
    // Probe raw inputs and snapshot the exact documents in the same read
    // transaction. No tokenization until the entire page fits the Save budget.
    fn inline_sources(
        &self,
        ids: &[ObjectId],
        token: &CancellationToken,
    ) -> Result<Option<Vec<ProjectionSource>>> {
        const INLINE_BYTES: usize = 16 * 1024;
        let mut remaining = INLINE_BYTES;
        let mut sources = Vec::with_capacity(ids.len());
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let mut large = tx.prepare_cached(
            "SELECT 1 FROM nodes WHERE id = ?1 AND (
                length(CAST(properties AS BLOB)) + length(CAST(name AS BLOB)) +
                length(CAST(object_type AS BLOB)) > ?2 OR
                EXISTS (SELECT 1 FROM edges WHERE source_id = ?1 OR target_id = ?1
                        LIMIT 1 OFFSET 32) OR
                EXISTS (SELECT 1 FROM edges e JOIN nodes src ON src.id = e.source_id
                        JOIN nodes dst ON dst.id = e.target_id
                        WHERE (e.source_id = ?1 OR e.target_id = ?1) AND
                        length(CAST(e.metadata AS BLOB)) + length(CAST(e.edge_type AS BLOB)) +
                        length(CAST(src.name AS BLOB)) + length(CAST(dst.name AS BLOB)) > ?2))",
        )?;
        for &id in ids {
            token.check_cancelled()?;
            if large.exists(params![id.to_string(), remaining as i64])? {
                return Ok(None);
            }
            let Some(source) = ProjectionSource::read_bounded(&tx, id, remaining)? else {
                return Ok(None);
            };
            if source.ticket.is_some() {
                remaining -= source.document.text.len();
                sources.push(source);
            }
        }
        Ok(Some(sources))
    }

    fn pending_page(&self, after: &str, limit: usize) -> Result<Vec<ObjectId>> {
        let conn = self.conn.lock();
        conn.prepare_cached(
            "SELECT object_id FROM pending_import_index
            WHERE object_id > ?1 ORDER BY object_id LIMIT ?2",
        )?
        .query_map(params![after, limit as i64], |r| r.get::<_, String>(0))?
        .map(|id| Ok(ObjectId::parse_str(&id?)?))
        .collect()
    }

    pub(crate) fn project_pending_chunks(&self, token: &CancellationToken) -> Result<usize> {
        token.check_cancelled()?;
        // Never mutate on open/checkpoint. The first offline refresh of an
        // unversioned projection queues only proven-owned documents, retaining
        // any newer tickets. Crash recovery uses the normal paged replay.
        {
            let mut conn = self.conn.lock();
            if needs_upgrade(&conn)? {
                let tx =
                    conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                if needs_upgrade(&tx)? {
                    tx.execute("INSERT INTO pending_import_index(object_id,ticket)
                        SELECT object_id,randomblob(16) FROM chunks WHERE projection_slot IS NOT NULL
                        GROUP BY object_id ON CONFLICT(object_id) DO NOTHING", [])?;
                    bind(&tx)?;
                }
                let _permit = token.publication_permit()?;
                tx.commit()?;
            }
        }
        // Keyset traversal: a concurrent edit cannot cause us to spin retrying
        // a hot object. Superseding tickets remain for the next pass.
        let mut after = String::new();
        let mut written = 0;
        loop {
            token.check_cancelled()?;
            let ids = self.pending_page(&after, PAGE)?;
            let Some(last) = ids.last() else {
                return Ok(written);
            };
            after = last.to_string();
            written += self.project_page(&ids, token)?;
        }
    }

    pub(crate) fn project_page(
        &self,
        pending: &[ObjectId],
        token: &CancellationToken,
    ) -> Result<usize> {
        ensure!(pending.len() <= PAGE, "Oversized projection page");
        let mut plans = Vec::with_capacity(pending.len());
        for id in pending {
            token.check_cancelled()?;
            let source = {
                let mut conn = self.conn.lock();
                let tx = conn.transaction()?;
                ProjectionSource::read(&tx, *id)?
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
