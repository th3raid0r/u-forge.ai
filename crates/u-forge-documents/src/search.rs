//! One passage lane per invocation. Preserve requested intent even when a
//! semantic operation can only return Words. No graph hydration or formatting.
use rusqlite::{Connection, params};
use serde::Serialize;
use u_forge_core::{
    queue::{CancellationToken, InferenceError, InferenceQueue},
    search::{
        SearchStageOutcome as Stage, SearchStageOutcomes, SearchWindow, admission_denied,
        rank_contribution,
    },
};
use uuid::Uuid;

use crate::{
    Edition, LibraryError, Passage, Retrieval, Source,
    index::encode,
    library::Scope,
    words::{scoped_editions, word_hits},
};

type Result<T> = std::result::Result<T, LibraryError>;

pub enum PassageSearch<'a> {
    Words,
    /// Explicit desktop search, with the queue's user admission preference.
    UserSemantic(Option<&'a InferenceQueue>),
    /// Standalone retrieval or a tool using its chat-bound Standard queue.
    Semantic(Option<&'a InferenceQueue>),
    /// An active generation with no settled tool pause cannot lend its slot.
    SemanticDuringGeneration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PassageMode {
    Words,
    Semantic,
}

#[derive(Debug, Serialize)]
#[serde(tag = "scope", rename = "documents")]
pub struct PassageEvidence {
    pub query_id: Uuid,
    pub query: String,
    pub document_id: Option<Uuid>,
    pub requested: PassageMode,
    pub generation_slot_fallback: bool,
    pub outcomes: SearchStageOutcomes,
    /// Retain typed dispatch failures for the caller, not provider text in evidence.
    #[serde(skip)]
    pub embedding_error: Option<InferenceError>,
    /// Only the applied lane has a window, including a successful empty read.
    pub fts: Option<SearchWindow>,
    pub standard_semantic: Option<SearchWindow>,
    pub editions: Vec<Edition>,
    /// Current revisions and usable vector counts for the semantic read.
    /// Compare with each edition's passage count and page coverage separately.
    pub semantic_coverage: Vec<SemanticCoverage>,
    pub hits: Vec<PassageHit>,
}

#[derive(Debug, Serialize)]
pub struct SemanticCoverage {
    pub source: Source,
    pub indexed: usize,
}

#[derive(Debug, Serialize)]
pub struct PassageHit {
    pub query_id: Uuid,
    /// One-based final rank. The original lane position is rank - 1.
    pub rank: usize,
    pub passage: Passage,
    pub fts_score: Option<f64>,
    pub semantic_distance: Option<f32>,
    pub rrf_score: Option<f32>,
}

enum QueryAttempt {
    Ready(QueryVector),
    NotRun(Stage),
    Failed(InferenceError),
}

struct QueryVector {
    binding: String,
    bytes: Vec<u8>,
}

impl Retrieval {
    /// Inspect current and pending editions without reading passage or PDF data.
    pub async fn editions(&self, cancel: &CancellationToken) -> Result<Vec<Edition>> {
        let scope = Scope {
            world: self.world,
            document: None,
        };
        self.storage(cancel, move |library, token| {
            library.interruptible(token, |db| scoped_editions(db, scope))
        })
        .await
    }

    pub async fn search(
        &self,
        query: &str,
        document_id: Option<Uuid>,
        limit: usize,
        route: PassageSearch<'_>,
        cancel: &CancellationToken,
    ) -> Result<PassageEvidence> {
        cancel.check_cancelled()?;
        if query.trim().is_empty() {
            return Err(LibraryError::EmptyQuery);
        }
        let requested = if matches!(route, PassageSearch::Words) {
            PassageMode::Words
        } else {
            PassageMode::Semantic
        };
        let generation_slot_fallback = matches!(route, PassageSearch::SemanticDuringGeneration);
        let scope = Scope {
            world: self.world,
            document: document_id,
        };
        let vector = match route {
            PassageSearch::Words => QueryAttempt::NotRun(Stage::skipped("Words only")),
            PassageSearch::SemanticDuringGeneration => {
                QueryAttempt::NotRun(Stage::skipped("generation holds the serving slot"))
            }
            PassageSearch::UserSemantic(None) | PassageSearch::Semantic(None) => {
                QueryAttempt::NotRun(Stage::unavailable("no embedding queue"))
            }
            PassageSearch::UserSemantic(Some(queue)) | PassageSearch::Semantic(Some(queue)) => {
                self.query_vector(
                    query,
                    scope,
                    queue,
                    matches!(route, PassageSearch::UserSemantic(_)),
                    cancel,
                )
                .await?
            }
        };
        let query = query.to_owned();
        let response = self
            .storage(cancel, move |library, token| {
                library.interruptible(token, |db| {
                    let editions = scoped_editions(db, scope)?;
                    let mut evidence = PassageEvidence {
                        query_id: Uuid::new_v4(),
                        query,
                        document_id,
                        requested,
                        generation_slot_fallback,
                        outcomes: SearchStageOutcomes {
                            fts: Stage::skipped("semantic retrieval"),
                            standard_semantic: Stage::skipped("Words only"),
                            high_quality_semantic: Stage::skipped("no HQ stage requested"),
                            reranking: Stage::skipped("no reranking requested"),
                        },
                        embedding_error: None,
                        fts: None,
                        standard_semantic: None,
                        editions,
                        semantic_coverage: Vec::new(),
                        hits: Vec::new(),
                    };
                    evidence.outcomes.standard_semantic = match vector {
                        QueryAttempt::Ready(vector) => evidence
                            .semantic(db, scope, limit, vector)
                            .unwrap_or_else(|_| Stage::failed("passage vector lookup failed")),
                        QueryAttempt::NotRun(outcome) => outcome,
                        QueryAttempt::Failed(error) => {
                            let outcome = if admission_denied(&error)
                                || matches!(error, InferenceError::CapabilityUnavailable { .. })
                            {
                                Stage::unavailable("query embedding unavailable")
                            } else {
                                Stage::failed("query embedding failed")
                            };
                            evidence.embedding_error = Some(error);
                            outcome
                        }
                    };
                    token.check_cancelled()?;
                    if evidence.standard_semantic.is_none() {
                        evidence.words(db, scope, limit)?;
                    }
                    Ok(evidence)
                })
            })
            .await;
        cancel.check_cancelled()?;
        response
    }

    async fn query_vector(
        &self,
        query: &str,
        scope: Scope,
        queue: &InferenceQueue,
        user_search: bool,
        cancel: &CancellationToken,
    ) -> Result<QueryAttempt> {
        let Some(space) = queue.embedding_space() else {
            return Ok(QueryAttempt::NotRun(Stage::unavailable(
                "no verified query embedding space",
            )));
        };
        let binding = serde_json::to_string(space)?;
        let expected = binding.clone();
        // Avoid a provider request for an unindexed or incompatible scope.
        // This is only a hint: recheck the binding in the final read snapshot.
        let ready = self
            .storage(cancel, move |library, token| {
                library.interruptible(token, |db| {
                    let [world, document] = scope.bindings();
                    Ok(db
                        .prepare(concat!(
                            include_str!("scope.sql"),
                            "SELECT 1 FROM semantic_editions s JOIN scoped e USING (revision)
                     JOIN passages p USING (revision) JOIN passage_vectors v ON v.passage_id = p.id
                     WHERE e.state = 'current' AND s.space = ?3",
                        ))?
                        .exists(params![world, document, expected])?)
                })
            })
            .await;
        cancel.check_cancelled()?;
        match ready {
            Ok(true) => (),
            Ok(false) => {
                return Ok(QueryAttempt::NotRun(Stage::unavailable(
                    "no compatible indexed passages in scope",
                )));
            }
            Err(LibraryError::Storage(_)) => {
                return Ok(QueryAttempt::NotRun(Stage::failed(
                    "passage index lookup failed",
                )));
            }
            Err(error) => return Err(error),
        }
        let result = if user_search {
            queue.submit_user_search_embedding(query, cancel.clone())
        } else {
            queue.submit_unbound_search_embedding(query, cancel.clone())
        }
        .await;
        cancel.check_cancelled()?;
        Ok(match result {
            Ok(vector) => match encode(space, &vector) {
                Ok(bytes) => QueryAttempt::Ready(QueryVector { binding, bytes }),
                Err(_) => QueryAttempt::NotRun(Stage::failed("invalid query embedding")),
            },
            Err(error) => QueryAttempt::Failed(error),
        })
    }
}

impl PassageEvidence {
    fn words(&mut self, db: &Connection, scope: Scope, limit: usize) -> Result<()> {
        match word_hits(db, &self.query, scope, limit) {
            Ok(mut hits) => {
                self.fts = Some(SearchWindow::take(&mut hits, limit));
                self.hits = hits
                    .into_iter()
                    .enumerate()
                    .map(|(index, hit)| PassageHit {
                        query_id: self.query_id,
                        rank: index + 1,
                        passage: hit.passage,
                        fts_score: Some(hit.score),
                        semantic_distance: None,
                        rrf_score: None,
                    })
                    .collect();
                self.outcomes.fts = Stage::applied();
            }
            Err(LibraryError::EmptyQuery) if self.requested == PassageMode::Words => {
                return Err(LibraryError::EmptyQuery);
            }
            Err(LibraryError::EmptyQuery) => {
                self.outcomes.fts = Stage::skipped("no searchable terms")
            }
            Err(_) => self.outcomes.fts = Stage::failed("Words lookup failed"),
        }
        Ok(())
    }

    fn semantic(
        &mut self,
        db: &Connection,
        scope: Scope,
        limit: usize,
        vector: QueryVector,
    ) -> Result<Stage> {
        let mut count = db.prepare(
            "SELECT count(*) FROM passages p JOIN semantic_editions s USING (revision)
             JOIN passage_vectors v ON v.passage_id = p.id WHERE p.revision = ?1 AND s.space = ?2",
        )?;
        let mut coverage = Vec::new();
        for edition in self.editions.iter().filter(|e| e.current) {
            let indexed: i64 = count
                .query_row(params![edition.source.revision, vector.binding], |row| {
                    row.get(0)
                })?;
            coverage.push(SemanticCoverage {
                source: edition.source.clone(),
                indexed: indexed as usize,
            });
        }
        if coverage.iter().all(|e| e.indexed == 0) {
            return Ok(Stage::unavailable(
                "no compatible indexed passages remain in scope",
            ));
        }
        // Exact sqlite-vec cosine over eligible rows. Apply scope and space
        // before LIMIT, and only fetch passage JSON for the nearest rows.
        let mut statement = db.prepare(concat!(
            include_str!("scope.sql"),
            ", nearest AS MATERIALIZED (
                 SELECT p.id, vec_distance_cosine(v.embedding, ?3) AS distance
                 FROM scoped e JOIN semantic_editions s USING (revision)
                 JOIN passages p USING (revision) JOIN passage_vectors v ON v.passage_id = p.id
                 WHERE e.state = 'current' AND s.space = ?4
                 ORDER BY distance, p.id LIMIT ?5
             ) SELECT p.evidence, n.distance FROM nearest n JOIN passages p USING (id)
               ORDER BY n.distance, n.id",
        ))?;
        let [world, document] = scope.bindings();
        let mut rows = statement.query(params![
            world,
            document,
            vector.bytes,
            vector.binding,
            i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX)
        ])?;
        let mut hits = Vec::new();
        while let Some(row) = rows.next()? {
            let distance: f32 = row.get(1)?;
            if !distance.is_finite() {
                return Err(LibraryError::InvalidEmbedding);
            }
            hits.push(PassageHit {
                query_id: self.query_id,
                rank: hits.len() + 1,
                passage: serde_json::from_str(&row.get::<_, String>(0)?)?,
                fts_score: None,
                semantic_distance: Some(distance),
                rrf_score: Some(rank_contribution(1., hits.len())),
            });
        }
        // Counts alone don't establish usable vectors. Publish them only
        // after cosine lookup and citation decoding have both succeeded.
        self.semantic_coverage = coverage;
        self.standard_semantic = Some(SearchWindow::take(&mut hits, limit));
        self.hits = hits;
        Ok(Stage::applied())
    }
}
