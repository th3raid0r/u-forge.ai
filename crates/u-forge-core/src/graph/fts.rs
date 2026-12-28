//! Full-text and semantic search methods for KnowledgeGraphStorage.

#[cfg(test)]
mod tests;

use super::storage::*;
use anyhow::{Context, Result, anyhow};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use super::vector_space::{EmbeddingLaneAccess, RechunkAccess};
use crate::queue::CancellationToken;
use crate::{ChunkId, EmbeddingSpace, EmbeddingTarget, ObjectId};

/// Read the spelling in the same statement as the text and lane score.
/// Only the graph pipeline needs it; raw chunk APIs keep their tuple format.
type CitedChunk<S> = (ChunkId, ObjectId, String, S, String);

fn raw_chunks<S>(rows: Vec<CitedChunk<S>>) -> Vec<(ChunkId, ObjectId, String, S)> {
    rows.into_iter()
        .map(|(chunk, node, text, score, _)| (chunk, node, text, score))
        .collect()
}

/// Raw metadata is a compare-and-swap fence, never evidence of compatibility.
/// An unknown legacy identity requires full re-embedding, never relabeling.
#[derive(PartialEq, Eq)]
struct LaneStamp {
    width: usize,
    space: Option<String>,
    legacy: Option<String>,
    generation: Option<String>,
}

impl VectorLaneDescriptor {
    fn stamp(mut self, tx: &Transaction<'_>) -> Result<LaneStamp> {
        self.read_width(tx)?;
        Ok(LaneStamp {
            width: self.stored_dimensions,
            space: self.metadata(tx, self.space_key)?,
            legacy: self.metadata(tx, self.legacy_key)?,
            generation: self.metadata(tx, self.generation_key)?,
        })
    }
}

pub(crate) struct RepairGuard {
    target: EmbeddingTarget,
    replacement: EmbeddingSpace,
    previous: LaneStamp,
    standard: Option<EmbeddingLaneAccess>,
}

pub(crate) struct Rebuild {
    guard: RepairGuard,
    pub(crate) inputs: Vec<(ChunkId, String)>,
}

fn rebuild_inputs(conn: &rusqlite::Connection) -> Result<Vec<(ChunkId, String)>> {
    let mut stmt = conn.prepare("SELECT id, content FROM chunks ORDER BY rowid")?;
    let mut rows = stmt.query([])?;
    let mut inputs = Vec::new();
    while let Some(row) = rows.next()? {
        inputs.push((ChunkId::parse_str(&row.get::<_, String>(0)?)?, row.get(1)?));
    }
    Ok(inputs)
}

impl KnowledgeGraphStorage {
    pub(crate) fn repair_guard(
        &self,
        target: EmbeddingTarget,
        replacement: &EmbeddingSpace,
        standard: &EmbeddingSpace,
    ) -> Result<RepairGuard> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let descriptor = self.vector_lane(target.into());
        descriptor.check_target(replacement)?;
        let standard = (target == EmbeddingTarget::HighQuality)
            .then(|| self.embedding_access(&tx, VectorLane::Standard, standard))
            .transpose()?;
        Ok(RepairGuard {
            target,
            replacement: replacement.clone(),
            previous: descriptor.stamp(&tx)?,
            standard,
        })
    }

    fn validate_repair(&self, tx: &Transaction<'_>, guard: &RepairGuard) -> Result<()> {
        anyhow::ensure!(
            self.vector_lane(guard.target.into()).stamp(tx)? == guard.previous,
            "embedding lane changed during rebuild"
        );
        if let Some(access) = &guard.standard {
            anyhow::ensure!(
                self.validate_embedding_access(tx, access)?,
                "Standard index required"
            );
            self.require_complete_standard_coverage(tx)?;
        }
        Ok(())
    }

    pub(crate) fn prepare_rebuild(&self, guard: RepairGuard) -> Result<Rebuild> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        self.validate_repair(&tx, &guard)?;
        Ok(Rebuild {
            guard,
            inputs: rebuild_inputs(&tx)?,
        })
    }

    /// Decide and fence the transition in one snapshot. Even a fully populated
    /// table may need replacement. HQ captures the actual standard binding;
    /// it never starts a second model just to backfill one lane.
    pub(crate) fn indexing_rebuild(
        &self,
        target: EmbeddingTarget,
        replacement: &EmbeddingSpace,
    ) -> Result<Option<Rebuild>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let lane = self.vector_lane(target.into());
        if !lane.needs_rebuild(&tx, replacement)? {
            return Ok(None);
        }
        let standard = if target == EmbeddingTarget::HighQuality {
            let standard = self
                .vector_lane(VectorLane::Standard)
                .stored_space(&tx)?
                .context("Standard index required")?;
            self.require_complete_standard_coverage(&tx)?;
            Some(self.embedding_access(&tx, VectorLane::Standard, &standard)?)
        } else {
            None
        };
        Ok(Some(Rebuild {
            guard: RepairGuard {
                target,
                replacement: replacement.clone(),
                previous: lane.stamp(&tx)?,
                standard,
            },
            inputs: rebuild_inputs(&tx)?,
        }))
    }

    /// No persisted change until every vector is available. Recheck generation
    /// and the entire input snapshot under the same write lock as the swap.
    pub(crate) fn publish_rebuild(
        &self,
        snapshot: Rebuild,
        vectors: Vec<Vec<f32>>,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        anyhow::ensure!(
            vectors.len() == snapshot.inputs.len()
                && vectors.iter().all(|v| v.iter().all(|x| x.is_finite())),
            "invalid replacement batch"
        );
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        cancellation.check_cancelled()?;
        self.validate_repair(&tx, &snapshot.guard)?;
        anyhow::ensure!(
            !tx.prepare(
                "SELECT 1 FROM pending_import_index p JOIN chunks c
                    ON c.object_id=p.object_id WHERE c.projection_slot IS NOT NULL"
            )?
            .exists([])?
                && rebuild_inputs(&tx)? == snapshot.inputs,
            "embedding rebuild superseded"
        );
        let target = snapshot.guard.target;
        let space = &snapshot.guard.replacement;
        self.reset_lane_on(&tx, target, space)?;
        let access = self.embedding_access(&tx, target.into(), space)?;
        self.write_embedding_rows(
            &tx,
            &access,
            snapshot
                .inputs
                .iter()
                .zip(&vectors)
                .map(|((id, _), vector)| (*id, vector.as_slice())),
            Some(cancellation),
        )?;
        self.require_complete_standard_coverage(&tx)?;
        let _permit = cancellation.bulk_publication_permit()?;
        tx.commit()?;
        Ok(())
    }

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
        Ok(self
            .search_chunks_fts_scored(query, limit)?
            .into_iter()
            .map(|(chunk, object, text, _)| (chunk, object, text))
            .collect())
    }

    /// Same FTS5 order, retaining SQLite's native rank (lower is better).
    pub fn search_chunks_fts_scored(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(ChunkId, ObjectId, String, f64)>> {
        self.cited_fts(query, limit).map(raw_chunks)
    }

    pub(crate) fn cited_fts(&self, query: &str, limit: usize) -> Result<Vec<CitedChunk<f64>>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT c.id, c.object_id, c.content, chunks_fts.rank, h.handle
             FROM chunks_fts
             JOIN chunks c ON c.rowid = chunks_fts.rowid
             JOIN citation_handles h ON h.node_id = c.object_id
             WHERE chunks_fts MATCH ?1
             ORDER BY chunks_fts.rank, c.id
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![query, limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, f64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?;

        let mut results = Vec::new();
        for row in rows {
            let (chunk_id_s, obj_id_s, content, score, handle) = row?;
            results.push((
                ChunkId::parse_str(&chunk_id_s)
                    .with_context(|| format!("Invalid chunk UUID in FTS result: '{chunk_id_s}'"))?,
                ObjectId::parse_str(&obj_id_s)
                    .with_context(|| format!("Invalid object UUID in FTS result: '{obj_id_s}'"))?,
                content,
                score,
                handle,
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
        self.publish_backfill_embeddings(access, embeddings, cancellation, None, &[])
    }

    pub(crate) fn publish_backfill_embeddings<'a>(
        &self,
        access: &EmbeddingLaneAccess,
        embeddings: impl IntoIterator<Item = (ChunkId, &'a [f32])>,
        cancellation: Option<&CancellationToken>,
        complete_standard: Option<&EmbeddingLaneAccess>,
        inputs: &[crate::TextChunk],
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
        // Batch results may arrive after a public in-place edit (same UUID)
        // or a graph commit whose old generated slot still awaits projection.
        if !inputs.is_empty() {
            let mut current =
                tx.prepare_cached("SELECT 1 FROM chunks WHERE id = ?1 AND content = ?2")?;
            for input in inputs {
                if let Some(token) = cancellation {
                    token.check_cancelled()?;
                }
                anyhow::ensure!(
                    current.exists(params![input.id.to_string(), input.content])?,
                    "Embedding input superseded"
                );
            }
        }
        self.write_embedding_rows(&tx, access, embeddings, cancellation)?;
        let _permit = cancellation
            .map(CancellationToken::bulk_publication_permit)
            .transpose()?;
        tx.commit()?;
        Ok(())
    }

    /// Replace derived text, FTS and vectors together. Both lanes are checked
    /// before the cascade; inference never runs inside this transaction.
    pub(crate) fn replace_rechunked_node(
        &self,
        access: &RechunkAccess,
        standard: &[Vec<f32>],
        hq: Option<&[Vec<f32>]>,
        cancellation: &CancellationToken,
    ) -> Result<()> {
        anyhow::ensure!(
            standard.len() == access.missing(EmbeddingTarget::Standard).count(),
            "Incomplete standard rechunk embeddings"
        );
        let hq = hq
            .map(|vectors| -> Result<_> {
                anyhow::ensure!(
                    vectors.len() == access.missing(EmbeddingTarget::HighQuality).count(),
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
            access.projection.publish(&tx, cancellation)?.is_some(),
            "Node {} source, chunks or ticket changed during rechunking",
            access.node
        );
        let rows = |target, vectors| {
            access
                .missing(target)
                .zip(vectors)
                .map(|(chunk, vector): (_, &Vec<f32>)| (chunk.id, vector.as_slice()))
        };
        self.write_embedding_rows(
            &tx,
            &access.standard,
            rows(EmbeddingTarget::Standard, standard),
            Some(cancellation),
        )?;
        if let Some((hq_access, vectors)) = hq {
            self.write_embedding_rows(
                &tx,
                hq_access,
                rows(EmbeddingTarget::HighQuality, vectors),
                Some(cancellation),
            )?;
        }
        let _permit = cancellation.bulk_publication_permit()?;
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
        // Every vector producer (including standard rebuild and direct puts)
        // shares the same final fence. Authored rows are revision-independent.
        let mut revision_checked = false;
        let mut target = tx.prepare_cached(
            "SELECT c.rowid, c.projection_slot IS NOT NULL, p.object_id IS NOT NULL
             FROM chunks c LEFT JOIN pending_import_index p ON p.object_id = c.object_id
             WHERE c.id = ?1",
        )?;
        for (chunk_id, embedding) in rows {
            if let Some(token) = cancellation {
                token.check_cancelled()?;
            }
            if embedding.len() != access.space.dimensions {
                return Err(anyhow!(
                    "{} dimension mismatch: expected {}, got {}.",
                    lane.dimension_subject(),
                    access.space.dimensions,
                    embedding.len()
                ));
            }
            let (rowid, generated, pending): (i64, bool, bool) = target
                .query_row([chunk_id.hyphenated().to_string()], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })
                .with_context(|| {
                    format!(
                        "{}: chunk '{chunk_id}' not found in chunks table",
                        lane.upsert_operation()
                    )
                })?;
            if generated {
                anyhow::ensure!(!pending, "Embedding input superseded");
                if !revision_checked {
                    anyhow::ensure!(
                        !super::projection::needs_upgrade(tx)?,
                        "Refresh offline search before embedding legacy projections"
                    );
                    revision_checked = true;
                }
            }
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
        self.cited_embedding_lane(access, query_embedding, limit)
            .map(raw_chunks)
    }

    pub(crate) fn cited_embedding_lane(
        &self,
        access: &EmbeddingLaneAccess,
        query_embedding: &[f32],
        limit: usize,
    ) -> Result<Vec<CitedChunk<f32>>> {
        let lane = access.lane;
        let descriptor = self.vector_lane(lane);
        if query_embedding.len() != access.space.dimensions {
            return Err(anyhow!(
                "{} dimension mismatch: expected {}, got {}.",
                lane.dimension_subject(),
                access.space.dimensions,
                query_embedding.len()
            ));
        }
        let mut guard = self.conn.lock();
        let conn = guard.transaction()?;
        if !self.validate_embedding_access(&conn, access)? {
            return Ok(Vec::new());
        }
        // A standard reset preserves HQ rows, but they are not independent
        // evidence until their own standard rows are present again.
        let eligible = match lane {
            VectorLane::Standard => "1",
            VectorLane::HighQuality => {
                "EXISTS (SELECT 1 FROM chunks_vec s WHERE s.rowid = c.rowid)"
            }
        };
        let bytes = vector_bytes(query_embedding);
        let mut constraint = "";
        loop {
            let mut missing = false;
            let mut stmt = conn.prepare(&format!(
                "SELECT c.id, c.object_id, c.content, v.distance, {eligible}, h.handle
             FROM chunks c
             JOIN citation_handles h ON h.node_id = c.object_id
             INNER JOIN (
                 SELECT rowid, distance
                 FROM   {}
                 WHERE  embedding MATCH ?1 {constraint}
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
                    row.get::<_, bool>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?;

            let mut results = Vec::new();
            for row in rows {
                let (chunk_id, object_id, content, distance, eligible, handle) = row?;
                if !eligible {
                    missing = true;
                    break;
                }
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
                    handle,
                ));
            }
            if !missing {
                return Ok(results);
            }
            // Retry only when an HQ-only hit crowded out an eligible candidate.
            // vec0 applies its rowid IN constraint before top-k in this snapshot.
            anyhow::ensure!(constraint.is_empty(), "ineligible filtered HQ result");
            constraint = "AND rowid IN (SELECT rowid FROM chunks_vec)";
        }
    }
}

/// Encode f32 values for sqlite-vec.
pub fn vector_bytes(embedding: &[f32]) -> Vec<u8> {
    embedding
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}
