//! Preflight avoids unnecessary inference. Only the final transaction decides
//! which passages, bindings and subscriptions contribute to the result.
use super::*;
use u_forge_core::EmbeddingSpace;

#[derive(Clone)]
pub(super) struct Spaces {
    standard: String,
    hq: Option<String>,
    width: i64,
}

impl Spaces {
    pub fn new(standard: &EmbeddingSpace, hq: Option<&EmbeddingSpace>) -> Result<Self> {
        Ok(Self {
            standard: serde_json::to_string(standard)?,
            hq: hq.map(serde_json::to_string).transpose()?,
            width: standard.dimensions as i64 * 4,
        })
    }
}

// The same predicate gates preflight, per-edition counts and top-k. A NULL
// fourth parameter selects Standard. HQ is never eligible independently.
macro_rules! eligible {
    ($query:literal) => {
        concat!(
            include_str!("../scope.sql"),
            "
        , eligible AS (
            SELECT p.id, p.revision,
                CASE WHEN ?4 IS NULL THEN v.embedding ELSE v.hq_embedding END AS vector
            FROM scoped e JOIN semantic_editions s USING (revision)
            JOIN passages p USING (revision) JOIN passage_vectors v ON v.passage_id = p.id
            WHERE e.state = 'current' AND s.space = ?3
              AND (?4 IS NULL OR (s.hq_space = ?4 AND v.hq_embedding IS NOT NULL
                   AND length(v.embedding) = ?5))
        ) ",
            $query
        )
    };
}

type Neighbors = (SearchWindow, Vec<(Passage, f32)>);

#[derive(Clone)]
pub(super) struct Attempt {
    pub outcome: Stage,
    pub error: Option<InferenceError>,
    vector: Option<Vec<u8>>,
    spaces: Option<Spaces>,
}

impl Attempt {
    pub fn skipped(outcome: Stage) -> Self {
        Self {
            outcome,
            vector: None,
            error: None,
            spaces: None,
        }
    }

    pub fn blocked(&self) -> bool {
        self.error.as_ref().is_some_and(admission_denied)
    }

    pub async fn query(
        reader: &Retrieval,
        query: &str,
        scope: Scope,
        queue: &InferenceQueue,
        spaces: Spaces,
        caller: SearchCaller,
        cancel: &CancellationToken,
    ) -> Result<Self> {
        let Some(space) = queue.embedding_space() else {
            return Ok(Self::skipped(Stage::unavailable(
                "no verified embedding space",
            )));
        };
        let expected = spaces.clone();
        let ready = reader
            .storage(cancel, move |library, token| {
                library.interruptible(token, |db| {
                    let [world, document] = scope.bindings();
                    Ok(db
                        .prepare(eligible!("SELECT 1 FROM eligible"))?
                        .exists(params![
                            world,
                            document,
                            expected.standard,
                            expected.hq,
                            expected.width
                        ])?)
                })
            })
            .await;
        cancel.check_cancelled()?;
        let mut attempt = Self::skipped(Stage::unavailable(
            "no compatible indexed passages in scope",
        ));
        attempt.spaces = Some(spaces);
        match ready {
            Ok(true) => (),
            Ok(false) => return Ok(attempt),
            Err(LibraryError::Storage(_)) => {
                return Ok(Self::skipped(Stage::failed("passage index lookup failed")));
            }
            Err(error) => return Err(error),
        }
        let result = queue
            .submit_search_embedding(query, cancel.clone(), caller)
            .await;
        cancel.check_cancelled()?;
        match result {
            Ok(vector) => match encode(space, &vector) {
                Ok(bytes) => attempt.vector = Some(bytes),
                Err(_) => attempt.outcome = Stage::failed("invalid query embedding"),
            },
            Err(error) => {
                attempt.outcome = if admission_denied(&error)
                    || matches!(error, InferenceError::CapabilityUnavailable { .. })
                {
                    Stage::unavailable("query embedding unavailable")
                } else {
                    Stage::failed("query embedding failed")
                };
                attempt.error = Some(error);
            }
        }
        Ok(attempt)
    }

    pub fn read(
        &mut self,
        db: &Connection,
        scope: Scope,
        limit: usize,
        coverage: &mut [SemanticCoverage],
    ) -> Result<Option<Neighbors>> {
        let Some(spaces) = &self.spaces else {
            return Ok(None);
        };
        let [world, document] = scope.bindings();
        let mut counts = db.prepare(eligible!(
            "SELECT revision, count(*) FROM eligible GROUP BY revision"
        ))?;
        let mut rows = counts.query(params![
            world,
            document,
            spaces.standard,
            spaces.hq,
            spaces.width
        ])?;
        let mut indexed = HashMap::new();
        while let Some(row) = rows.next()? {
            indexed.insert(row.get::<_, String>(0)?, row.get::<_, i64>(1)? as usize);
        }
        // Counts do not establish usable vectors. Don't publish them if
        // cosine lookup or citation decoding fails for this lane.
        let neighbors = if let Some(vector) = &self.vector {
            if indexed.is_empty() {
                self.outcome = Stage::unavailable("no compatible indexed passages remain in scope");
                return Ok(None);
            }
            let matches = spaces.nearest(db, scope, limit, vector)?;
            self.outcome = Stage::applied();
            Some(matches)
        } else {
            None
        };
        for edition in coverage {
            let count = indexed
                .get(&edition.source.revision)
                .copied()
                .unwrap_or_default();
            if spaces.hq.is_some() {
                edition.high_quality = count;
            } else {
                edition.indexed = count;
            }
        }
        Ok(neighbors)
    }
}

impl Spaces {
    fn nearest(
        &self,
        db: &Connection,
        scope: Scope,
        limit: usize,
        vector: &[u8],
    ) -> Result<Neighbors> {
        let [world, document] = scope.bindings();
        let mut statement = db.prepare(eligible!(
            "
            , nearest AS MATERIALIZED (
                SELECT id, vec_distance_cosine(vector, ?6) AS distance FROM eligible
                ORDER BY distance, id LIMIT ?7
            ) SELECT p.evidence, n.distance FROM nearest n JOIN passages p USING (id)
              ORDER BY n.distance, n.id"
        ))?;
        let mut rows = statement.query(params![
            world,
            document,
            self.standard,
            self.hq,
            self.width,
            vector,
            i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX)
        ])?;
        let mut hits = Vec::new();
        while let Some(row) = rows.next()? {
            let distance: f32 = row.get(1)?;
            if !distance.is_finite() {
                return Err(LibraryError::InvalidEmbedding);
            }
            hits.push((serde_json::from_str(&row.get::<_, String>(0)?)?, distance));
        }
        Ok((SearchWindow::take(&mut hits, limit), hits))
    }
}
