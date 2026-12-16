//! Identity and generation checks shared by vector reads and writes.

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use std::collections::HashSet;

use super::projection::{Projection, ProjectionSource};
use super::storage::{KnowledgeGraphStorage, VectorLane, VectorLaneDescriptor};
use crate::error::{
    EmbeddingDimensionMismatch, EmbeddingLaneChanged, EmbeddingSpaceMismatch,
    UnidentifiedEmbeddingSpace,
};
use crate::{ChunkId, ChunkType, EmbeddingSpace, EmbeddingTarget, ObjectId, TextChunk};

/// Preflight for operations that await inference. The checks are repeated in the
/// same SQLite transaction as ANN or publication; no lock spans inference.
#[derive(Clone)]
pub(crate) struct EmbeddingLaneAccess {
    pub(super) lane: VectorLane,
    pub(super) space: EmbeddingSpace,
    generation: Option<String>,
    // HQ work relies on the baseline even when repair preserves its own rows.
    standard_generation: Option<String>,
}

/// Missing rows are lane-specific. A repeat must not submit or overwrite a
/// compatible vector, including one filled by a concurrent backfill.
#[derive(Default, PartialEq, Eq)]
struct Coverage {
    standard: HashSet<ChunkId>,
    hq: HashSet<ChunkId>,
}

impl Coverage {
    fn read(conn: &Connection, node: ObjectId) -> Result<Self> {
        let mut coverage = Self::default();
        let mut stmt = conn.prepare_cached(
            "SELECT c.id, v.rowid IS NOT NULL, h.rowid IS NOT NULL FROM chunks c
             LEFT JOIN chunks_vec v ON v.rowid = c.rowid
             LEFT JOIN chunks_vec_hq h ON h.rowid = c.rowid
             WHERE c.object_id = ?1 AND c.projection_slot IS NOT NULL",
        )?;
        let mut rows = stmt.query([node.to_string()])?;
        while let Some(row) = rows.next()? {
            let id = ChunkId::parse_str(&row.get::<_, String>(0)?)?;
            if row.get(1)? {
                coverage.standard.insert(id);
            }
            if row.get(2)? {
                coverage.hq.insert(id);
            }
        }
        Ok(coverage)
    }
}

/// Retiring old projection slots can touch both vector lanes.
pub(crate) struct RechunkAccess {
    pub(super) node: ObjectId,
    pub(super) projection: Projection,
    coverage: Coverage,
    pub(super) standard: EmbeddingLaneAccess,
    pub(super) hq: Option<EmbeddingLaneAccess>,
    hq_generation: Option<String>,
}

impl RechunkAccess {
    pub(crate) fn missing(&self, target: EmbeddingTarget) -> impl Iterator<Item = &TextChunk> {
        let present = match target {
            EmbeddingTarget::Standard => &self.coverage.standard,
            EmbeddingTarget::HighQuality => &self.coverage.hq,
        };
        self.projection
            .chunks
            .iter()
            .filter(|chunk| !present.contains(&chunk.id))
    }

    pub(crate) fn has_hq_writer(&self) -> bool {
        self.hq.is_some()
    }
}

impl VectorLaneDescriptor {
    pub(super) fn metadata(self, conn: &Connection, key: &str) -> Result<Option<String>> {
        Ok(conn
            .query_row(
                "SELECT value FROM schema_metadata WHERE key = ?1",
                [key],
                |row| row.get(0),
            )
            .optional()?)
    }

    fn unidentified(self) -> UnidentifiedEmbeddingSpace {
        UnidentifiedEmbeddingSpace {
            lane: self.diagnostic_label.to_owned(),
        }
    }

    pub(super) fn check_configuration(self) -> Result<()> {
        if let Some(expected) = self.pinned_dimensions
            && self.stored_dimensions != expected
        {
            return Err(EmbeddingDimensionMismatch {
                table: self.table.to_owned(),
                stored: self.stored_dimensions,
                expected,
            }
            .into());
        }
        Ok(())
    }

    pub(super) fn check_target(self, space: &EmbeddingSpace) -> Result<()> {
        if !space.is_valid() {
            return Err(self.unidentified().into());
        }
        if let Some(pinned) = self.pinned_dimensions
            && space.dimensions != pinned
        {
            return Err(EmbeddingDimensionMismatch {
                table: self.table.to_owned(),
                stored: pinned,
                expected: space.dimensions,
            }
            .into());
        }
        Ok(())
    }

    /// Populated lanes must have a recognized identity. The old model-name and
    /// width fingerprints do not prove an immutable checkpoint or execution
    /// variant, including a single-provider fingerprint. No legacy mapping is
    /// approved. A dual-marked populated lane is ambiguous (e.g. after downgrade).
    pub(super) fn stored_space(mut self, conn: &Connection) -> Result<Option<EmbeddingSpace>> {
        // Another open handle may have atomically replaced this table.
        self.read_width(conn)?;
        self.read_space(conn)
    }

    fn read_space(self, conn: &Connection) -> Result<Option<EmbeddingSpace>> {
        self.check_configuration()?;
        let stored = self.metadata(conn, self.space_key)?;
        let legacy = self.metadata(conn, self.legacy_key)?;
        if stored.is_some() && legacy.is_some() {
            return Err(self.unidentified().into());
        }
        if stored.is_none() {
            let has_vectors: bool = conn.query_row(
                &format!("SELECT EXISTS (SELECT 1 FROM {})", self.table),
                [],
                |row| row.get(0),
            )?;
            if has_vectors {
                return Err(self.unidentified().into());
            }
        }
        stored
            .map(|value| {
                let space: EmbeddingSpace =
                    serde_json::from_str(&value).map_err(|_| self.unidentified())?;
                if !space.is_valid() || space.dimensions != self.stored_dimensions {
                    return Err(self.unidentified().into());
                }
                Ok(space)
            })
            .transpose()
    }

    pub(super) fn check_space(mut self, conn: &Connection, space: &EmbeddingSpace) -> Result<bool> {
        self.read_width(conn)?;
        let stored = self.read_space(conn)?;
        self.check_target(space)?;
        if space.dimensions != self.stored_dimensions {
            return Err(EmbeddingDimensionMismatch {
                table: self.table.to_owned(),
                stored: self.stored_dimensions,
                expected: space.dimensions,
            }
            .into());
        }
        match stored {
            Some(stored) if stored == *space => Ok(true),
            Some(stored) => Err(EmbeddingSpaceMismatch {
                lane: self.diagnostic_label.to_owned(),
                stored: stored.model,
                current: space.model.clone(),
            }
            .into()),
            None => Ok(false),
        }
    }

    /// Only an identity/width mismatch justifies a replacement. A failed
    /// SQLite read or invalid provider must never be treated as stale data.
    pub(super) fn needs_rebuild(self, conn: &Connection, space: &EmbeddingSpace) -> Result<bool> {
        self.check_target(space)?;
        match self.check_space(conn, space) {
            Ok(_) => Ok(false),
            Err(error)
                if error.is::<EmbeddingDimensionMismatch>()
                    || error.is::<EmbeddingSpaceMismatch>()
                    || error.is::<UnidentifiedEmbeddingSpace>() =>
            {
                Ok(true)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn bind(self, conn: &Connection, space: &EmbeddingSpace) -> Result<()> {
        conn.execute(
            "DELETE FROM schema_metadata WHERE key = ?1",
            [self.legacy_key],
        )?;
        conn.execute(
            "INSERT INTO schema_metadata (key, value) VALUES (?1, ?2)",
            params![self.space_key, serde_json::to_string(space)?],
        )?;
        Ok(())
    }
}

impl KnowledgeGraphStorage {
    pub(crate) fn stored_embedding_space(
        &self,
        target: EmbeddingTarget,
    ) -> Result<Option<EmbeddingSpace>> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        self.vector_lane(target.into()).stored_space(&tx)
    }

    pub(crate) fn needs_embedding_rebuild(
        &self,
        target: EmbeddingTarget,
        space: &EmbeddingSpace,
    ) -> Result<bool> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        self.vector_lane(target.into()).needs_rebuild(&tx, space)
    }

    /// Read-only feasibility check. An empty lane can accept the proposed
    /// space, but only its first successful write establishes a binding.
    pub fn check_embedding_space(
        &self,
        target: EmbeddingTarget,
        space: &EmbeddingSpace,
    ) -> Result<()> {
        self.prepare_embedding_lane(target, space).map(drop)
    }

    pub(crate) fn prepare_embedding_lane(
        &self,
        target: EmbeddingTarget,
        space: &EmbeddingSpace,
    ) -> Result<EmbeddingLaneAccess> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        self.embedding_access(&tx, target.into(), space)
    }

    pub(super) fn embedding_access(
        &self,
        conn: &Connection,
        lane: VectorLane,
        space: &EmbeddingSpace,
    ) -> Result<EmbeddingLaneAccess> {
        let descriptor = self.vector_lane(lane);
        self.check_lane_space(conn, lane, space)?;
        let generation = descriptor.metadata(conn, descriptor.generation_key)?;
        Ok(EmbeddingLaneAccess {
            lane,
            space: space.clone(),
            generation,
            standard_generation: self.standard_generation_for(conn, lane)?,
        })
    }

    fn standard_generation_for(
        &self,
        conn: &Connection,
        lane: VectorLane,
    ) -> Result<Option<String>> {
        if lane == VectorLane::Standard {
            return Ok(None);
        }
        let standard = self.vector_lane(VectorLane::Standard);
        standard.metadata(conn, standard.generation_key)
    }

    /// An HQ identity cannot make an incompatible standard lane eligible.
    /// An empty standard lane is allowed here for staged two-lane publication;
    /// the write transaction requires a standard row for each HQ vector.
    fn check_lane_space(
        &self,
        conn: &Connection,
        lane: VectorLane,
        space: &EmbeddingSpace,
    ) -> Result<bool> {
        let bound = self.vector_lane(lane).check_space(conn, space)?;
        if lane == VectorLane::HighQuality {
            self.vector_lane(VectorLane::Standard).stored_space(conn)?;
        }
        Ok(bound)
    }

    pub(crate) fn prepare_rechunk(
        &self,
        node: ObjectId,
        standard: &EmbeddingSpace,
        hq: Option<&EmbeddingSpace>,
    ) -> Result<RechunkAccess> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        let standard = self.embedding_access(&tx, VectorLane::Standard, standard)?;
        let hq_descriptor = self.vector_lane(VectorLane::HighQuality);
        let hq_generation = hq_descriptor.metadata(&tx, hq_descriptor.generation_key)?;
        let hq = match hq.map(|space| self.embedding_access(&tx, VectorLane::HighQuality, space)) {
            Some(Ok(access)) => Some(access),
            Some(Err(error))
                if error.is::<EmbeddingSpaceMismatch>()
                    || error.is::<UnidentifiedEmbeddingSpace>()
                    || error.is::<EmbeddingDimensionMismatch>() =>
            {
                // Quarantine the writer, not the whole rechunk. This is safe only if
                // the target has no HQ rows, which we recheck in the write transaction.
                tracing::debug!(%error, "Skipping incompatible optional HQ embedding writer");
                None
            }
            Some(Err(error)) => return Err(error),
            None => None,
        };
        if hq.is_none() {
            self.require_node_without_hq_vectors(&tx, node)?;
        }
        let source =
            ProjectionSource::read(&tx, node)?.with_context(|| format!("Node {node} not found"))?;
        let coverage = Coverage::read(&tx, node)?;
        drop(tx);
        drop(conn);
        Ok(RechunkAccess {
            node,
            projection: source.plan(ChunkType::Description)?,
            coverage,
            standard,
            hq,
            hq_generation,
        })
    }

    pub(super) fn validate_rechunk_access(
        &self,
        conn: &Connection,
        access: &RechunkAccess,
        replacing_hq: bool,
    ) -> Result<()> {
        self.validate_embedding_access(conn, &access.standard)?;
        anyhow::ensure!(
            Coverage::read(conn, access.node)? == access.coverage,
            "Projection vector coverage changed during rechunking"
        );
        let hq = self.vector_lane(VectorLane::HighQuality);
        if let Some(hq_access) = &access.hq {
            self.validate_embedding_access(conn, hq_access)?;
        } else if hq.metadata(conn, hq.generation_key)? != access.hq_generation {
            return Err(EmbeddingLaneChanged {
                lane: hq.diagnostic_label,
            }
            .into());
        }
        if !replacing_hq {
            self.require_node_without_hq_vectors(conn, access.node)?;
        }
        Ok(())
    }

    fn require_node_without_hq_vectors(&self, conn: &Connection, node: ObjectId) -> Result<()> {
        let has_hq: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM chunks c JOIN chunks_vec_hq v ON v.rowid = c.rowid
                            WHERE c.object_id = ?1)",
            [node.to_string()],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            !has_hq,
            "A compatible HQ provider and successful embedding are required to replace this node's indexed chunks"
        );
        Ok(())
    }

    /// Capture the typed standard lane and its generation before HQ backfill
    /// inference. Unlike per-node writes, a sweep depends on full coverage.
    pub(crate) fn prepare_standard_backfill_dependency(&self) -> Result<EmbeddingLaneAccess> {
        let lane = VectorLane::Standard;
        let descriptor = self.vector_lane(lane);
        let mut conn = self.conn.lock();
        let tx = conn.transaction()?;
        self.require_complete_standard_coverage(&tx)?;
        let space = descriptor.stored_space(&tx)?.ok_or_else(|| {
            anyhow::anyhow!(
                "A compatible standard index is required before adding high-quality vectors"
            )
        })?;
        let generation = descriptor.metadata(&tx, descriptor.generation_key)?;
        Ok(EmbeddingLaneAccess {
            lane,
            space,
            generation,
            standard_generation: None,
        })
    }

    pub(super) fn require_complete_standard_coverage(&self, conn: &Connection) -> Result<()> {
        anyhow::ensure!(
            self.complete_standard_coverage(conn)?,
            "High-quality embeddings require a complete standard embedding lane"
        );
        Ok(())
    }

    fn complete_standard_coverage(&self, conn: &Connection) -> Result<bool> {
        let missing: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM chunks c LEFT JOIN chunks_vec v ON v.rowid = c.rowid
                            WHERE v.rowid IS NULL)",
            [],
            |row| row.get(0),
        )?;
        Ok(!missing)
    }

    pub(super) fn validate_embedding_access(
        &self,
        conn: &Connection,
        access: &EmbeddingLaneAccess,
    ) -> Result<bool> {
        let descriptor = self.vector_lane(access.lane);
        if descriptor.metadata(conn, descriptor.generation_key)? != access.generation
            || self.standard_generation_for(conn, access.lane)? != access.standard_generation
        {
            return Err(EmbeddingLaneChanged {
                lane: descriptor.diagnostic_label,
            }
            .into());
        }
        self.check_lane_space(conn, access.lane, &access.space)
    }

    /// Construct historical partial-reset fixtures without exposing a
    /// production clear-before-inference path.
    #[cfg(test)]
    pub fn reset_embedding_space(
        &self,
        target: EmbeddingTarget,
        replacement: &EmbeddingSpace,
    ) -> Result<()> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let mut descriptor = self.vector_lane(target.into());
        descriptor.read_width(&tx)?;
        descriptor.check_configuration()?;
        self.reset_lane_on(&tx, target, replacement)?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn reset_lane_on(
        &self,
        tx: &rusqlite::Transaction<'_>,
        target: EmbeddingTarget,
        replacement: &EmbeddingSpace,
    ) -> Result<()> {
        let mut descriptor = self.vector_lane(target.into());
        descriptor.check_target(replacement)?;
        descriptor.read_width(tx)?;
        if descriptor.stored_dimensions != replacement.dimensions {
            descriptor.replace_table(tx, replacement.dimensions)?;
        } else {
            tx.execute(&format!("DELETE FROM {}", descriptor.table), [])?;
        }
        tx.execute(
            "DELETE FROM schema_metadata WHERE key = ?1",
            [descriptor.space_key],
        )?;
        descriptor.bind(tx, replacement)?;
        tx.execute(
            "INSERT INTO schema_metadata (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![descriptor.generation_key, uuid::Uuid::new_v4().to_string()],
        )?;
        Ok(())
    }
}

impl crate::KnowledgeGraph {
    /// Read-only replay check. Never provision, bind a lane, or collect missing chunks.
    pub fn standard_index_current(&self, space: &EmbeddingSpace) -> Result<bool> {
        let mut conn = self.storage.conn.lock();
        let tx = conn.transaction()?;
        self.storage
            .embedding_access(&tx, VectorLane::Standard, space)?;
        Ok(!super::projection::needs_upgrade(&tx)?
            && !tx
                .prepare("SELECT 1 FROM pending_import_index LIMIT 1")?
                .exists([])?
            && self.storage.complete_standard_coverage(&tx)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChunkId, ChunkType, ObjectMetadata, TextChunk, queue::CancellationToken};

    const TARGET: EmbeddingTarget = EmbeddingTarget::Standard;
    const VECTOR: &[f32] = &[1.0, 0.0];
    const OTHER_VECTOR: &[f32] = &[0.0, 1.0];

    fn open(path: &std::path::Path) -> KnowledgeGraphStorage {
        KnowledgeGraphStorage::new_with_embedding_dimensions(path, 2, 2).unwrap()
    }

    fn insert_chunk(storage: &KnowledgeGraphStorage) -> ChunkId {
        let node = ObjectMetadata::new("location".into(), "Harbor".into());
        let chunk = TextChunk::new(
            node.id,
            "Harbor beside a reef".into(),
            ChunkType::Description,
        );
        let id = chunk.id;
        storage.upsert_node(node).unwrap();
        storage.upsert_chunk(chunk).unwrap();
        id
    }

    #[test]
    fn partial_standard_recovery_filters_before_hq_limit() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let storage = open(dir.path());
        let standard = EmbeddingSpace::fixture("baseline", 2);
        let hq = EmbeddingSpace::fixture("extra", 2);
        let near = insert_chunk(&storage);
        let far = insert_chunk(&storage);
        for (id, vector) in [(near, VECTOR), (far, OTHER_VECTOR)] {
            storage.upsert_chunk_embedding(&standard, id, vector)?;
            storage.upsert_chunk_embedding_hq(&hq, id, vector)?;
        }
        storage.reset_embedding_space(TARGET, &standard)?;
        storage.upsert_chunk_embedding(&standard, far, OTHER_VECTOR)?;
        let hits = storage.search_chunks_semantic_hq(&hq, VECTOR, 1)?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, far);
        storage.upsert_chunk_embedding(&standard, near, VECTOR)?;
        assert_eq!(
            storage.search_chunks_semantic_hq(&hq, VECTOR, 1)?[0].0,
            near
        );
        Ok(())
    }

    #[test]
    fn same_width_drift_preserves_offline_edits_and_original_vectors() {
        let dir = tempfile::tempdir().unwrap();
        let storage = open(dir.path());
        let chunk = insert_chunk(&storage);
        let original = EmbeddingSpace::fixture("original", 2);
        storage
            .upsert_chunk_embedding(&original, chunk, VECTOR)
            .unwrap();
        drop(storage);

        let drift = open(dir.path());
        let changed = EmbeddingSpace::fixture("changed", 2);
        for error in [
            drift
                .search_chunks_semantic(&changed, VECTOR, 1)
                .unwrap_err(),
            drift
                .upsert_chunk_embedding(&changed, chunk, OTHER_VECTOR)
                .unwrap_err(),
        ] {
            assert!(error.is::<EmbeddingSpaceMismatch>());
        }
        insert_chunk(&drift);
        drop(drift);

        let reopened = open(dir.path());
        assert_eq!(reopened.search_chunks_fts("reef", 5).unwrap().len(), 2);
        let hits = reopened
            .search_chunks_semantic(&original, VECTOR, 5)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, chunk);
        assert!(hits[0].3 < 1e-6);
    }

    #[test]
    fn changed_width_blocks_even_original_credentials_but_not_graph_or_fts() -> Result<()> {
        let hq = EmbeddingTarget::HighQuality;
        let space = EmbeddingSpace::fixture("original", 2);
        let changed = EmbeddingSpace::fixture("changed", 3);
        for (std_width, hq_width, table) in [(3, 2, "chunks_vec"), (2, 3, "chunks_vec_hq")] {
            let dir = tempfile::tempdir()?;
            let initial = open(dir.path());
            let id = insert_chunk(&initial);
            initial.upsert_chunk_embedding(&space, id, VECTOR)?;
            initial.upsert_chunk_embedding_hq(&space, id, VECTOR)?;
            drop(initial);

            let drift = KnowledgeGraphStorage::new_with_embedding_dimensions(
                dir.path(),
                std_width,
                hq_width,
            )?;
            let target = if std_width == 3 { TARGET } else { hq };
            for proposed in [&space, &changed] {
                for error in [
                    drift.check_embedding_space(target, proposed).unwrap_err(),
                    drift.reset_embedding_space(target, proposed).unwrap_err(),
                ] {
                    let mismatch = error.downcast::<EmbeddingDimensionMismatch>()?;
                    assert_eq!(mismatch.table, table);
                    assert_eq!((mismatch.stored, mismatch.expected), (2, 3));
                }
            }
            assert!(drift.search_chunks_semantic_hq(&space, VECTOR, 1).is_err());
            assert!(
                drift
                    .upsert_chunk_embedding_hq(&space, id, OTHER_VECTOR)
                    .is_err()
            );
            if std_width == 3 {
                assert!(drift.search_chunks_semantic(&space, VECTOR, 1).is_err());
                assert!(
                    drift
                        .upsert_chunk_embedding(&space, id, OTHER_VECTOR)
                        .is_err()
                );
                assert!(drift.prepare_standard_backfill_dependency().is_err());
            } else {
                assert_eq!(drift.search_chunks_semantic(&space, VECTOR, 1)?[0].0, id);
            }
            let added = insert_chunk(&drift);
            drop(drift);

            let reopened = open(dir.path());
            let hits = reopened.search_chunks_fts("reef", 5)?;
            let node = hits.iter().find(|hit| hit.0 == added).unwrap().1;
            assert_eq!(reopened.get_node(node)?.unwrap().name, "Harbor");
            assert!(reopened.search_chunks_semantic(&space, VECTOR, 1)?[0].3 < 1e-6);
            assert!(reopened.search_chunks_semantic_hq(&space, VECTOR, 1)?[0].3 < 1e-6);
        }
        Ok(())
    }

    #[test]
    fn quarantined_vectors_still_follow_chunk_edits_and_cascades() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let initial = open(dir.path());
        let space = EmbeddingSpace::fixture("original", 2);
        for _ in 0..2 {
            let id = insert_chunk(&initial);
            initial.upsert_chunk_embedding(&space, id, VECTOR)?;
            initial.upsert_chunk_embedding_hq(&space, id, VECTOR)?;
        }
        drop(initial);

        let drift = KnowledgeGraphStorage::new_with_embedding_dimensions(dir.path(), 3, 4)?;
        let hits = drift.search_chunks_fts("reef", 5)?;
        let mut chunk = drift.get_chunks_for_node(hits[0].1)?.remove(0);
        chunk.content = "Coral lagoon".into();
        drift.upsert_chunk(chunk)?;
        drift.delete_node(hits[1].1)?;
        drop(drift);

        let reopened = open(dir.path());
        assert!(reopened.search_chunks_fts("reef", 5)?.is_empty());
        assert_eq!(reopened.search_chunks_fts("lagoon", 5)?[0].0, hits[0].0);
        let stats = reopened.get_stats()?;
        assert_eq!(stats.embedded_count, 0);
        assert_eq!(stats.embedded_hq_count, 0);
        Ok(())
    }

    #[test]
    fn repair_swap_survives_rollback_reopen_and_old_connections() -> Result<()> {
        for target in [TARGET, EmbeddingTarget::HighQuality] {
            for width in [2, 3] {
                let dir = tempfile::tempdir()?;
                let original = open(dir.path());
                let id = insert_chunk(&original);
                let old = EmbeddingSpace::fixture("original", 2);
                original.upsert_chunk_embedding(&old, id, VECTOR)?;
                original.upsert_chunk_embedding_hq(&old, id, OTHER_VECTOR)?;
                let stale = original.prepare_embedding_lane(target, &old)?;
                let replacement = EmbeddingSpace::fixture("replacement", width);
                let vector = vec![0.5; width];
                let reopen = || {
                    KnowledgeGraphStorage::new_with_embedding_dimensions(
                        dir.path(),
                        if target == TARGET { width } else { 2 },
                        if target == TARGET { 2 } else { width },
                    )
                };
                let prepare = |storage: &KnowledgeGraphStorage| {
                    storage.prepare_rebuild(storage.repair_guard(target, &replacement, &old)?)
                };
                let token = CancellationToken::new();
                {
                    let repair = reopen()?;
                    // Interrupt after the tentative swap, during row insertion.
                    assert!(
                        repair
                            .publish_rebuild(prepare(&repair)?, vec![vec![1.]], &token)
                            .is_err()
                    );
                }
                let resumed = reopen()?;
                assert_eq!(original.search_chunks_semantic(&old, VECTOR, 1)?[0].0, id);
                assert_eq!(
                    original.search_chunks_semantic_hq(&old, OTHER_VECTOR, 1)?[0].0,
                    id
                );
                assert!(resumed.check_embedding_space(target, &replacement).is_err());
                let competing = reopen()?;
                let lost = prepare(&competing)?;
                resumed.publish_rebuild(prepare(&resumed)?, vec![vector.clone()], &token)?;
                assert!(
                    competing
                        .publish_rebuild(lost, vec![vector.clone()], &token)
                        .is_err()
                );
                assert!(
                    original
                        .write_embeddings(&stale, [(id, VECTOR)], None)
                        .is_err()
                );
                assert!(original.search_embedding_lane(&stale, VECTOR, 1).is_err());
                assert!(original.check_embedding_space(target, &old).is_err());
                if width != 2 {
                    assert!(original.reset_embedding_space(target, &old).is_err());
                }
                for graph in [&resumed, &competing, &reopen()?] {
                    let access = graph.prepare_embedding_lane(target, &replacement)?;
                    assert_eq!(graph.search_embedding_lane(&access, &vector, 1)?[0].0, id);
                    let distance = if target == TARGET {
                        graph.search_chunks_semantic_hq(&old, OTHER_VECTOR, 1)?[0].3
                    } else {
                        graph.search_chunks_semantic(&old, VECTOR, 1)?[0].3
                    };
                    assert!(distance < 1e-6);
                }
                let lexical = original.search_chunks_fts("reef", 1)?;
                assert_eq!(lexical[0].0, id);
                original.delete_node(lexical[0].1)?;
                let stats = resumed.get_stats()?;
                assert_eq!(
                    (
                        stats.chunk_count,
                        stats.embedded_count,
                        stats.embedded_hq_count
                    ),
                    (0, 0, 0)
                );
            }
        }
        Ok(())
    }

    #[test]
    fn hq_repair_and_inflight_reads_depend_on_current_complete_standard() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let storage = open(dir.path());
        let peer = open(dir.path());
        let chunk = insert_chunk(&storage);
        let target = EmbeddingTarget::HighQuality;
        let old = EmbeddingSpace::fixture("old", 2);
        let new = EmbeddingSpace::fixture("new", 2);
        let prepare = || storage.prepare_rebuild(storage.repair_guard(target, &new, &old)?);
        assert!(prepare().is_err());
        storage.upsert_chunk_embedding(&old, chunk, VECTOR)?;
        storage.upsert_chunk_embedding_hq(&old, chunk, VECTOR)?;
        let read = storage.prepare_embedding_lane(target, &old)?;
        let stale = prepare()?;
        // Same identity and complete coverage after the swap, but a newer generation.
        let baseline = peer.prepare_rebuild(peer.repair_guard(TARGET, &old, &old)?)?;
        let token = CancellationToken::new();
        peer.publish_rebuild(baseline, vec![OTHER_VECTOR.to_vec()], &token)?;
        assert!(storage.search_embedding_lane(&read, VECTOR, 1).is_err());
        assert!(
            storage
                .publish_rebuild(stale, vec![OTHER_VECTOR.to_vec()], &token)
                .is_err()
        );
        assert!(storage.search_chunks_semantic_hq(&old, VECTOR, 1)?[0].3 < 1e-6);
        let missing = insert_chunk(&peer);
        assert!(prepare().is_err());
        peer.upsert_chunk_embedding(&old, missing, VECTOR)?;
        storage.publish_rebuild(prepare()?, vec![OTHER_VECTOR.to_vec(); 2], &token)?;
        assert_eq!(peer.search_chunks_semantic_hq(&new, VECTOR, 2)?.len(), 2);
        Ok(())
    }

    #[test]
    fn standard_gemma_rebuild_is_atomic_and_fenced() {
        let dir = tempfile::tempdir().unwrap();
        let storage =
            KnowledgeGraphStorage::new_with_embedding_dimensions(dir.path(), 768, 2).unwrap();
        let chunk = insert_chunk(&storage);
        let old = EmbeddingSpace::old_cpu_fixture();
        let hq = EmbeddingSpace::fixture("HQ", 2);
        let new = EmbeddingSpace::standard_gemma();
        let vector = vec![0.25; 768];
        storage
            .upsert_chunk_embedding(&old, chunk, &vector)
            .unwrap();
        storage
            .upsert_chunk_embedding_hq(&hq, chunk, VECTOR)
            .unwrap();
        let prepare = || storage.indexing_rebuild(TARGET, &new).unwrap().unwrap();
        let token = CancellationToken::new();
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        assert!(
            storage
                .publish_rebuild(prepare(), vec![vector.clone()], &cancelled)
                .is_err()
        );
        // Fail during insertion, after the tentative delete and generation bump.
        assert!(
            storage
                .publish_rebuild(prepare(), vec![vec![1.0]], &token)
                .is_err()
        );
        assert_eq!(
            storage.search_chunks_semantic(&old, &vector, 1).unwrap()[0].0,
            chunk
        );
        let obsolete = prepare();
        insert_chunk(&storage);
        assert!(
            storage
                .publish_rebuild(obsolete, vec![vector.clone()], &token)
                .is_err()
        );
        let stale = prepare();
        storage.reset_embedding_space(TARGET, &old).unwrap();
        storage
            .upsert_chunk_embedding(&old, chunk, &vector)
            .unwrap();
        assert!(
            storage
                .publish_rebuild(stale, vec![vector.clone(); 2], &token)
                .is_err()
        );
        let old_access = storage.prepare_embedding_lane(TARGET, &old).unwrap();
        storage
            .publish_rebuild(prepare(), vec![vector.clone(); 2], &token)
            .unwrap();
        assert!(
            storage
                .write_embeddings(&old_access, [(chunk, &vector[..])], None)
                .is_err()
        );
        assert_eq!(
            storage
                .search_chunks_semantic(&new, &vector, 2)
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            storage.search_chunks_semantic_hq(&hq, VECTOR, 1).unwrap()[0].0,
            chunk
        );
        assert_eq!(storage.search_chunks_fts("reef", 2).unwrap().len(), 2);
        assert!(storage.indexing_rebuild(TARGET, &new).unwrap().is_none());
    }

    #[test]
    fn competing_first_writes_and_queries_revalidate_on_separate_connections() {
        let dir = tempfile::tempdir().unwrap();
        let a = open(dir.path());
        let b = open(dir.path());
        let chunk = insert_chunk(&a);
        let original = EmbeddingSpace::fixture("same alias", 2);
        let changed = EmbeddingSpace {
            checkpoint_revision: "different quantization".into(),
            ..original.clone()
        };
        // Both callers pass preflight against an empty lane. A read alone
        // does not reserve it. The first committed writer establishes the space.
        let pending_a = a.prepare_embedding_lane(TARGET, &original).unwrap();
        assert!(
            a.search_embedding_lane(&pending_a, VECTOR, 5)
                .unwrap()
                .is_empty()
        );
        let pending_b = b.prepare_embedding_lane(TARGET, &changed).unwrap();
        a.write_embeddings(&pending_a, [(chunk, VECTOR)], None)
            .unwrap();
        assert!(
            b.write_embeddings(&pending_b, [(chunk, OTHER_VECTOR)], None)
                .unwrap_err()
                .is::<EmbeddingSpaceMismatch>()
        );
        assert!(
            b.search_embedding_lane(&pending_b, OTHER_VECTOR, 5)
                .unwrap_err()
                .is::<EmbeddingSpaceMismatch>()
        );
        drop((a, b));

        let reopened = open(dir.path());
        let hits = reopened
            .search_chunks_semantic(&original, VECTOR, 5)
            .unwrap();
        assert_eq!(hits[0].0, chunk);
        assert!(hits[0].3 < 1e-6);
        assert!(
            reopened
                .search_chunks_semantic(&changed, VECTOR, 5)
                .is_err()
        );
        assert_eq!(reopened.search_chunks_fts("reef", 5).unwrap().len(), 1);
    }

    #[test]
    fn reset_fences_inflight_even_for_the_same_space_and_cancellation_keeps_fts() {
        let dir = tempfile::tempdir().unwrap();
        let storage = open(dir.path());
        let chunk = insert_chunk(&storage);
        let space = EmbeddingSpace::fixture("model", 2);
        storage
            .upsert_chunk_embedding(&space, chunk, VECTOR)
            .unwrap();
        let stale = storage.prepare_embedding_lane(TARGET, &space).unwrap();
        let reset = open(dir.path());
        reset.reset_embedding_space(TARGET, &space).unwrap();
        let current = storage.prepare_embedding_lane(TARGET, &space).unwrap();
        let cancellation = CancellationToken::new();
        cancellation.cancel();
        assert!(
            storage
                .write_embeddings(&current, [(chunk, VECTOR)], Some(&cancellation))
                .is_err()
        );
        assert_eq!(storage.get_stats().unwrap().embedded_count, 0);
        assert_eq!(storage.search_chunks_fts("reef", 5).unwrap().len(), 1);
        let after_cancel = open(dir.path());
        assert!(
            after_cancel
                .check_embedding_space(TARGET, &EmbeddingSpace::fixture("another model", 2))
                .unwrap_err()
                .is::<EmbeddingSpaceMismatch>()
        );
        reset
            .upsert_chunk_embedding(&space, chunk, OTHER_VECTOR)
            .unwrap();
        assert!(
            storage
                .search_embedding_lane(&stale, VECTOR, 5)
                .unwrap_err()
                .is::<EmbeddingLaneChanged>()
        );
        assert!(
            storage
                .write_embeddings(&stale, [(chunk, VECTOR)], None)
                .unwrap_err()
                .is::<EmbeddingLaneChanged>()
        );
        assert!(
            storage
                .search_embedding_lane(&current, OTHER_VECTOR, 5)
                .unwrap()[0]
                .3
                < 1e-6
        );
    }

    #[test]
    fn supersession_and_sqlite_commit_use_the_same_publication_gate() {
        let dir = tempfile::tempdir().unwrap();
        let storage = open(dir.path());
        let observer = open(dir.path());
        let chunk = insert_chunk(&storage);
        let space = EmbeddingSpace::fixture("first", 2);
        let different = EmbeddingSpace::fixture("other", 2);
        let access = storage.prepare_embedding_lane(TARGET, &space).unwrap();

        // Supersede from another thread after the only vector and its lane
        // binding have been staged, but before the writer requests COMMIT.
        let cancelled_first = CancellationToken::new();
        let superseder = cancelled_first.clone();
        let rows = [(chunk, VECTOR)].into_iter().chain(std::iter::from_fn(|| {
            std::thread::scope(|scope| scope.spawn(|| superseder.supersede()).join().unwrap());
            None
        }));
        assert!(matches!(
            storage
                .write_embeddings(&access, rows, Some(&cancelled_first))
                .unwrap_err()
                .downcast_ref::<crate::queue::InferenceError>(),
            Some(crate::queue::InferenceError::Superseded)
        ));
        assert_eq!(observer.get_stats().unwrap().embedded_count, 0);
        observer.check_embedding_space(TARGET, &different).unwrap();

        // Conversely, inspect the permit from SQLite's actual commit hook
        // (after staging and after any final token poll, before publication).
        // Without the permit here, a racing supersede could win in this gap.
        let commit_first = CancellationToken::new();
        let at_commit = commit_first.clone();
        let (send, receive) = std::sync::mpsc::channel();
        storage
            .conn
            .lock()
            .commit_hook(Some(move || {
                let _ = send.send(at_commit.publication_locked() && !at_commit.is_cancelled());
                false
            }))
            .unwrap();
        storage
            .write_embeddings(&access, [(chunk, VECTOR)], Some(&commit_first))
            .unwrap();
        assert!(
            receive.try_recv().unwrap(),
            "SQLite COMMIT ran outside the cancellation gate"
        );
        commit_first.supersede();
        assert_eq!(observer.get_stats().unwrap().embedded_count, 1);
        assert!(
            observer
                .check_embedding_space(TARGET, &different)
                .unwrap_err()
                .is::<EmbeddingSpaceMismatch>()
        );
    }

    #[test]
    fn failed_batch_cannot_bind_or_partially_replace_vectors() {
        let dir = tempfile::tempdir().unwrap();
        let storage = open(dir.path());
        let chunk = insert_chunk(&storage);
        let space = EmbeddingSpace::fixture("first", 2);
        let different = EmbeddingSpace::fixture("second", 2);
        let missing_chunk = ChunkId::new_v4();
        let access = storage.prepare_embedding_lane(TARGET, &space).unwrap();
        assert!(
            storage
                .write_embeddings(&access, [(chunk, VECTOR), (missing_chunk, VECTOR)], None)
                .is_err()
        );
        assert_eq!(storage.get_stats().unwrap().embedded_count, 0);
        storage
            .upsert_chunk_embedding(&different, chunk, OTHER_VECTOR)
            .unwrap();
        let access = storage.prepare_embedding_lane(TARGET, &different).unwrap();
        assert!(
            storage
                .write_embeddings(&access, [(chunk, VECTOR), (missing_chunk, VECTOR)], None)
                .is_err()
        );
        assert!(
            storage
                .search_embedding_lane(&access, OTHER_VECTOR, 5)
                .unwrap()[0]
                .3
                < 1e-6
        );
    }

    #[test]
    fn unknown_populated_lanes_are_not_read_written_or_relabelled() {
        for (legacy, typed) in [
            (None, None),
            (Some("same alias@2"), None),
            (Some("same alias@2|other alias@2"), None),
            (None, Some(r#"{"format":"unknown"}"#)),
            (Some("same alias@2"), Some("valid")),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let storage = open(dir.path());
            let chunk = insert_chunk(&storage);
            let space = EmbeddingSpace::fixture("same alias", 2);
            let descriptor = storage.vector_lane(VectorLane::Standard);
            let bytes: Vec<u8> = VECTOR.iter().flat_map(|x| x.to_le_bytes()).collect();
            {
                let conn = storage.conn.lock();
                conn.execute(
                    "INSERT INTO chunks_vec(rowid, embedding) SELECT rowid, ?1 FROM chunks",
                    [&bytes],
                )
                .unwrap();
                if let Some(value) = legacy {
                    conn.execute(
                        "INSERT INTO schema_metadata(key, value) VALUES (?1, ?2)",
                        [descriptor.legacy_key, value],
                    )
                    .unwrap();
                }
                if let Some(value) = typed {
                    let value = if value == "valid" {
                        serde_json::to_string(&space).unwrap()
                    } else {
                        value.to_owned()
                    };
                    conn.execute(
                        "INSERT INTO schema_metadata(key, value) VALUES (?1, ?2)",
                        [descriptor.space_key, &value],
                    )
                    .unwrap();
                }
            }
            assert!(
                storage
                    .search_chunks_semantic(&space, VECTOR, 5)
                    .unwrap_err()
                    .is::<UnidentifiedEmbeddingSpace>()
            );
            assert!(
                storage
                    .upsert_chunk_embedding(&space, chunk, OTHER_VECTOR)
                    .unwrap_err()
                    .is::<UnidentifiedEmbeddingSpace>()
            );
            assert_eq!(storage.search_chunks_fts("reef", 5).unwrap().len(), 1);
            let conn = storage.conn.lock();
            let stored: Vec<u8> = conn
                .query_row("SELECT embedding FROM chunks_vec", [], |row| row.get(0))
                .unwrap();
            assert_eq!(stored, bytes);
            assert_eq!(
                descriptor
                    .metadata(&conn, descriptor.legacy_key)
                    .unwrap()
                    .as_deref(),
                legacy
            );
            let expected = typed.map(|value| {
                if value == "valid" {
                    serde_json::to_string(&space).unwrap()
                } else {
                    value.to_owned()
                }
            });
            assert_eq!(
                descriptor.metadata(&conn, descriptor.space_key).unwrap(),
                expected
            );
            drop(conn);
            let snapshot = storage.indexing_rebuild(TARGET, &space).unwrap().unwrap();
            storage
                .publish_rebuild(
                    snapshot,
                    vec![OTHER_VECTOR.to_vec()],
                    &CancellationToken::new(),
                )
                .unwrap();
            let repaired = open(dir.path());
            let hits = repaired
                .search_chunks_semantic(&space, OTHER_VECTOR, 1)
                .unwrap();
            assert_eq!(hits[0].0, chunk);
            assert!(hits[0].3 < 1e-6);
        }
    }
}
