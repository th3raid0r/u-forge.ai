//! Full-text and semantic search methods for KnowledgeGraphStorage.

#[cfg(test)]
mod tests;

use super::storage::*;
use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::vector_space::{EmbeddingLaneAccess, RechunkAccess};
use crate::queue::CancellationToken;
use crate::{ChunkId, EmbeddingSpace, EmbeddingTarget, ObjectId, TextChunk};

/// Plan-local snapshot of the source and of the exact chunk rows to be replaced.
#[derive(PartialEq, Eq)]
pub(super) struct RechunkSource {
    pub(super) text: String,
    created_at: chrono::DateTime<chrono::Utc>,
    updated_at: chrono::DateTime<chrono::Utc>,
    chunks: Vec<RawChunkRow>,
}

impl RechunkSource {
    pub(super) fn read(conn: &Connection, node: ObjectId) -> Result<Option<Self>> {
        let Some(meta) = KnowledgeGraphStorage::get_node_on(conn, node)? else {
            return Ok(None);
        };
        let edges = KnowledgeGraphStorage::edge_lines_on(conn, node)?;
        Ok(Some(Self {
            text: meta.flatten_for_embedding(&edges),
            created_at: meta.created_at,
            updated_at: meta.updated_at,
            chunks: KnowledgeGraphStorage::chunk_rows_for_node_on(conn, node)?,
        }))
    }
}

impl KnowledgeGraphStorage {
    /// Full-text search over chunk content using the FTS5 index.
    ///
    /// `query` is an FTS5 query string — simple terms (`"wizard"`), phrases
    /// (`"grey hat"`), and prefix queries (`"wiz*"`) are all supported.
    ///
    /// Returns at most `limit` results as `(ChunkId, ObjectId, content)` triples,
    /// ordered by FTS5 relevance rank (lower is better), then stable chunk ID.
    pub fn search_chunks_fts(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(ChunkId, ObjectId, String)>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT c.id, c.object_id, c.content
             FROM chunks_fts
             JOIN chunks c ON c.rowid = chunks_fts.rowid
             WHERE chunks_fts MATCH ?1
             ORDER BY chunks_fts.rank, c.id
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![query, limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;

        let mut results = Vec::new();
        for row in rows {
            let (chunk_id_s, obj_id_s, content) = row?;
            results.push((
                ChunkId::parse_str(&chunk_id_s)
                    .with_context(|| format!("Invalid chunk UUID in FTS result: '{chunk_id_s}'"))?,
                ObjectId::parse_str(&obj_id_s)
                    .with_context(|| format!("Invalid object UUID in FTS result: '{obj_id_s}'"))?,
                content,
            ));
        }
        Ok(results)
    }

    /// Store one embedding produced in the given space.
    pub fn upsert_chunk_embedding(
        &self,
        space: &EmbeddingSpace,
        chunk_id: ChunkId,
        embedding: &[f32],
    ) -> Result<()> {
        let access = self.prepare_embedding_lane(EmbeddingTarget::Standard, space)?;
        self.write_embeddings(&access, [(chunk_id, embedding)], None)
    }

    /// Store one HQ embedding. A standard vector must already exist for the chunk.
    pub fn upsert_chunk_embedding_hq(
        &self,
        space: &EmbeddingSpace,
        chunk_id: ChunkId,
        embedding: &[f32],
    ) -> Result<()> {
        let access = self.prepare_embedding_lane(EmbeddingTarget::HighQuality, space)?;
        self.write_embeddings(&access, [(chunk_id, embedding)], None)
    }

    /// Approximate nearest-neighbour search within a compatible standard space.
    pub fn search_chunks_semantic(
        &self,
        space: &EmbeddingSpace,
        query_embedding: &[f32],
        limit: usize,
    ) -> Result<Vec<(ChunkId, ObjectId, String, f32)>> {
        let access = self.prepare_embedding_lane(EmbeddingTarget::Standard, space)?;
        self.search_embedding_lane(&access, query_embedding, limit)
    }

    /// Approximate nearest-neighbour search within a compatible HQ space.
    pub fn search_chunks_semantic_hq(
        &self,
        space: &EmbeddingSpace,
        query_embedding: &[f32],
        limit: usize,
    ) -> Result<Vec<(ChunkId, ObjectId, String, f32)>> {
        let access = self.prepare_embedding_lane(EmbeddingTarget::HighQuality, space)?;
        self.search_embedding_lane(&access, query_embedding, limit)
    }

    pub(crate) fn write_embeddings<'a>(
        &self,
        access: &EmbeddingLaneAccess,
        embeddings: impl IntoIterator<Item = (ChunkId, &'a [f32])>,
        cancellation: Option<&CancellationToken>,
    ) -> Result<()> {
        self.publish_backfill_embeddings(access, embeddings, cancellation, None)
    }

    pub(crate) fn publish_backfill_embeddings<'a>(
        &self,
        access: &EmbeddingLaneAccess,
        embeddings: impl IntoIterator<Item = (ChunkId, &'a [f32])>,
        cancellation: Option<&CancellationToken>,
        complete_standard: Option<&EmbeddingLaneAccess>,
    ) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(token) = cancellation {
            token.check_cancelled()?;
        }
        if let Some(standard) = complete_standard {
            anyhow::ensure!(
                self.validate_embedding_access(&tx, standard)?,
                "The standard embedding binding is no longer available"
            );
            self.require_complete_standard_coverage(&tx)?;
        }
        self.write_embedding_rows(&tx, access, embeddings, cancellation)?;
        let _permit = cancellation
            .map(CancellationToken::publication_permit)
            .transpose()?;
        tx.commit()?;
        Ok(())
    }

    /// Replace derived text, FTS and vectors together. Both lanes are checked
    /// before the cascade; inference never runs inside this transaction.
    pub(crate) fn replace_rechunked_node(
        &self,
        access: &RechunkAccess,
        chunks: &[TextChunk],
        standard: &[Vec<f32>],
        hq: Option<&[Vec<f32>]>,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        anyhow::ensure!(
            standard.len() == chunks.len(),
            "Incomplete standard rechunk embeddings"
        );
        let hq = hq
            .map(|vectors| -> Result<_> {
                anyhow::ensure!(
                    vectors.len() == chunks.len(),
                    "Incomplete HQ rechunk embeddings"
                );
                Ok((
                    access.hq.as_ref().context("Missing HQ rechunk access")?,
                    vectors,
                ))
            })
            .transpose()?;
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        cancellation.check_cancelled()?;
        self.validate_rechunk_access(&tx, access, hq.is_some())?;
        anyhow::ensure!(
            RechunkSource::read(&tx, access.node)?.as_ref() == Some(&access.source),
            "Node {} source or chunks changed during rechunking",
            access.node
        );
        tx.execute(
            "DELETE FROM chunks WHERE object_id = ?1",
            [access.node.to_string()],
        )?;
        for chunk in chunks {
            cancellation.check_cancelled()?;
            anyhow::ensure!(
                chunk.object_id == access.node,
                "Chunk belongs to a different node"
            );
            Self::upsert_chunk_on(&tx, chunk)?;
        }
        let rows = |vectors| {
            chunks
                .iter()
                .zip(vectors)
                .map(|(chunk, vector): (_, &Vec<f32>)| (chunk.id, vector.as_slice()))
        };
        self.write_embedding_rows(&tx, &access.standard, rows(standard), Some(cancellation))?;
        if let Some((hq_access, vectors)) = hq {
            self.write_embedding_rows(&tx, hq_access, rows(vectors), Some(cancellation))?;
        }
        let _permit = cancellation.publication_permit()?;
        tx.commit()?;
        Ok(())
    }

    fn write_embedding_rows<'a>(
        &self,
        tx: &Transaction<'_>,
        access: &EmbeddingLaneAccess,
        embeddings: impl IntoIterator<Item = (ChunkId, &'a [f32])>,
        cancellation: Option<&CancellationToken>,
    ) -> Result<()> {
        let mut rows = embeddings.into_iter().peekable();
        if rows.peek().is_none() {
            return Ok(());
        }
        let lane = access.lane;
        let descriptor = self.vector_lane(lane);
        if !self.validate_embedding_access(tx, access)? {
            descriptor.bind(tx, &access.space)?;
        }
        if lane == VectorLane::HighQuality {
            let standard = self.vector_lane(VectorLane::Standard);
            if standard.stored_space(tx)?.is_none() {
                anyhow::bail!(
                    "A compatible standard index is required before adding high-quality vectors"
                );
            }
        }
        for (chunk_id, embedding) in rows {
            if let Some(token) = cancellation {
                token.check_cancelled()?;
            }
            if embedding.len() != descriptor.expected_dimensions {
                return Err(anyhow!(
                    "{} dimension mismatch: expected {}, got {}.",
                    lane.dimension_subject(),
                    descriptor.expected_dimensions,
                    embedding.len()
                ));
            }
            let rowid: i64 = tx
                .query_row(
                    "SELECT rowid FROM chunks WHERE id = ?1",
                    [chunk_id.hyphenated().to_string()],
                    |row| row.get(0),
                )
                .with_context(|| {
                    format!(
                        "{}: chunk '{chunk_id}' not found in chunks table",
                        lane.upsert_operation()
                    )
                })?;
            if lane == VectorLane::HighQuality
                && tx
                    .query_row(
                        "SELECT rowid FROM chunks_vec WHERE rowid = ?1",
                        [rowid],
                        |row| row.get::<_, i64>(0),
                    )
                    .optional()?
                    .is_none()
            {
                anyhow::bail!(
                    "A standard vector is required before adding an HQ vector for chunk '{chunk_id}'"
                );
            }
            let bytes = vector_bytes(embedding);
            // vec0 doesn't support UPSERT. The transaction makes both the
            // delete/insert pair and the entire lane batch atomic.
            tx.execute(
                &format!("DELETE FROM {} WHERE rowid = ?1", descriptor.table),
                params![rowid],
            )?;
            tx.execute(
                &format!(
                    "INSERT INTO {}(rowid, embedding) VALUES (?1, ?2)",
                    descriptor.table
                ),
                params![rowid, bytes],
            )?;
        }
        Ok(())
    }

    pub(crate) fn search_embedding_lane(
        &self,
        access: &EmbeddingLaneAccess,
        query_embedding: &[f32],
        limit: usize,
    ) -> Result<Vec<(ChunkId, ObjectId, String, f32)>> {
        let lane = access.lane;
        let descriptor = self.vector_lane(lane);
        if query_embedding.len() != descriptor.expected_dimensions {
            return Err(anyhow!(
                "{} dimension mismatch: expected {}, got {}.",
                lane.dimension_subject(),
                descriptor.expected_dimensions,
                query_embedding.len()
            ));
        }
        let mut guard = self.conn.lock();
        let conn = guard.transaction()?;
        if !self.validate_embedding_access(&conn, access)? {
            return Ok(Vec::new());
        }
        let bytes = vector_bytes(query_embedding);
        let mut stmt = conn.prepare(&format!(
            "SELECT c.id, c.object_id, c.content, v.distance
             FROM chunks c
             INNER JOIN (
                 SELECT rowid, distance
                 FROM   {}
                 WHERE  embedding MATCH ?1
                 ORDER  BY distance
                 LIMIT  ?2
             ) v ON c.rowid = v.rowid
             ORDER BY v.distance",
            descriptor.table
        ))?;
        let rows = stmt.query_map(params![bytes, limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, f64>(3)? as f32,
            ))
        })?;

        let mut results = Vec::new();
        for row in rows {
            let (chunk_id, object_id, content, distance) = row?;
            results.push((
                ChunkId::parse_str(&chunk_id).with_context(|| {
                    format!(
                        "Invalid chunk UUID in {} result: '{chunk_id}'",
                        lane.result_context()
                    )
                })?,
                ObjectId::parse_str(&object_id).with_context(|| {
                    format!(
                        "Invalid object UUID in {} result: '{object_id}'",
                        lane.result_context()
                    )
                })?,
                content,
                distance,
            ));
        }
        Ok(results)
    }
}

fn vector_bytes(embedding: &[f32]) -> Vec<u8> {
    embedding
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}
