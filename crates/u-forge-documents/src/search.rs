//! Rank passages, not books or graph nodes. Take every lane and its citations
//! from one library snapshot, then rerank only the fused shortlist.
mod semantic;

use rusqlite::{Connection, params};
use semantic::{Attempt, Spaces};
use serde::Serialize;
use std::collections::HashMap;
use u_forge_core::{
    queue::{CancellationToken, InferenceError, InferenceQueue},
    search::{
        GraphSearchMode, GraphSearchRequest, HybridSearchConfig, Reranking, RetrievalLane,
        SearchCaller, SearchStageOutcome as Stage, SearchStageOutcomes, SearchWindow,
        admission_denied, rank_contribution, rerank,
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

/// Queues and resolved policy belong to the initiating panel or run.
#[derive(Clone, Copy)]
pub struct PassageRequest<'a> {
    pub search: GraphSearchRequest,
    pub standard: Option<&'a InferenceQueue>,
    pub hq: Option<&'a InferenceQueue>,
    pub caller: SearchCaller,
}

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
    Hybrid,
}

#[derive(Debug, Serialize)]
#[serde(tag = "scope", rename = "documents")]
pub struct PassageEvidence {
    pub query_id: Uuid,
    pub query: String,
    pub document_id: Option<Uuid>,
    pub requested: PassageMode,
    pub generation_slot_fallback: bool,
    pub words_fallback: bool,
    pub outcomes: SearchStageOutcomes,
    /// Retain typed dispatch failures for the caller, not provider text in evidence.
    #[serde(skip)]
    pub embedding_error: Option<InferenceError>,
    #[serde(skip)]
    pub hq_error: Option<InferenceError>,
    /// Each applied lane has a window, including a successful empty read.
    pub fts: Option<SearchWindow>,
    pub standard_semantic: Option<SearchWindow>,
    pub high_quality_semantic: Option<SearchWindow>,
    pub selected: SearchWindow,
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
    pub high_quality: usize,
}

#[derive(Debug, Serialize)]
pub struct PassageHit {
    pub query_id: Uuid,
    /// One-based final rank. Lane ranks are zero-based, before fusion.
    pub rank: usize,
    pub passage: Passage,
    pub fts_rank: Option<usize>,
    pub semantic_rank: Option<usize>,
    pub hq_semantic_rank: Option<usize>,
    pub fts_score: Option<f64>,
    pub semantic_distance: Option<f32>,
    pub hq_semantic_distance: Option<f32>,
    pub rerank_score: Option<f32>,
    pub rrf_score: Option<f32>,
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

    /// Single-lane reads with an explicit window, including held-generation
    /// comparisons. Interactive callers use search_with and saved pool sizes.
    pub async fn search(
        &self,
        query: &str,
        document_id: Option<Uuid>,
        limit: usize,
        route: PassageSearch<'_>,
        cancel: &CancellationToken,
    ) -> Result<PassageEvidence> {
        let config = HybridSearchConfig {
            limit,
            fts_limit: limit,
            semantic_limit: limit,
            ..Default::default()
        };
        let request = PassageRequest {
            search: if matches!(route, PassageSearch::Words) {
                config.words(None)
            } else {
                config.meaning(None)
            },
            standard: match route {
                PassageSearch::Semantic(queue) | PassageSearch::UserSemantic(queue) => queue,
                _ => None,
            },
            hq: None,
            caller: if matches!(route, PassageSearch::UserSemantic(_)) {
                SearchCaller::User
            } else {
                SearchCaller::Unbound
            },
        };
        self.execute(
            query,
            document_id,
            request,
            matches!(route, PassageSearch::SemanticDuringGeneration),
            cancel,
        )
        .await
    }

    pub async fn search_with(
        &self,
        query: &str,
        document_id: Option<Uuid>,
        request: PassageRequest<'_>,
        cancel: &CancellationToken,
    ) -> Result<PassageEvidence> {
        self.execute(query, document_id, request, false, cancel)
            .await
    }

    async fn execute(
        &self,
        query: &str,
        document_id: Option<Uuid>,
        request: PassageRequest<'_>,
        held: bool,
        cancel: &CancellationToken,
    ) -> Result<PassageEvidence> {
        cancel.check_cancelled()?;
        if query.trim().is_empty() {
            return Err(LibraryError::EmptyQuery);
        }
        let scope = Scope {
            world: self.world,
            document: document_id,
        };
        let policy = request.search;
        let (standard, hq) = if policy.config.alpha == 0. || held {
            let reason = if held {
                "generation holds the serving slot"
            } else {
                "semantic retrieval disabled"
            };
            (
                Attempt::skipped(Stage::skipped(reason)),
                Attempt::skipped(Stage::skipped(reason)),
            )
        } else if let Some(queue) = request.standard
            && let Some(space) = queue.embedding_space()
        {
            let standard = Attempt::query(
                self,
                query,
                scope,
                queue,
                Spaces::new(space, None)?,
                request.caller,
                cancel,
            )
            .await?;
            let hq = if standard.blocked() {
                Attempt::skipped(Stage::unavailable("embedding service busy"))
            } else if let Some(high) = request.hq
                && let Some(high_space) = high.embedding_space()
            {
                let caller = match request.caller {
                    SearchCaller::User => SearchCaller::UserHighQuality,
                    caller => caller,
                };
                Attempt::query(
                    self,
                    query,
                    scope,
                    high,
                    Spaces::new(space, Some(high_space))?,
                    caller,
                    cancel,
                )
                .await?
            } else {
                Attempt::skipped(Stage::unavailable("no verified HQ queue"))
            };
            (standard, hq)
        } else {
            (
                Attempt::skipped(Stage::unavailable("no verified Standard queue")),
                Attempt::skipped(Stage::unavailable("HQ requires a compatible Standard lane")),
            )
        };
        let blocked = standard.blocked() || hq.blocked();
        let attempts = [standard, hq];
        let recheck = policy.config.rerank.then(|| attempts.clone());
        let text = query.to_owned();
        let result = self
            .storage(cancel, move |library, token| {
                library.interruptible(token, |db| {
                    let editions = scoped_editions(db, scope)?;
                    PassageEvidence::read(db, scope, editions, text, policy, held, attempts)
                })
            })
            .await;
        cancel.check_cancelled()?;
        let mut result = result?;
        if let Some(attempts) = recheck
            && !(policy.allows_words_on_empty() && result.fts.is_some())
        {
            let documents = result
                .hits
                .iter()
                .map(|hit| {
                    let p = &hit.passage;
                    let mut lines = p.headings.clone();
                    if let Some(row) = &p.table {
                        match &row.header {
                            crate::Header::Columns(labels)
                            | crate::Header::RepeatedFirstRow(labels) => {
                                lines.push(labels.join(" "))
                            }
                            crate::Header::Ambiguous => (),
                        }
                    }
                    lines.push(p.text.clone());
                    lines.join("\n")
                })
                .collect();
            let ranking = rerank(
                request.standard,
                query,
                documents,
                cancel,
                request.caller,
                blocked,
            )
            .await?;

            let (current, same_shortlist) = self
                .storage(cancel, move |library, token| {
                    library.interruptible(token, |db| {
                        result.recheck(db, scope, policy, held, attempts)
                    })
                })
                .await?;
            result = current;
            result.outcomes.reranking = match ranking {
                _ if result.words_fallback => result.outcomes.reranking,
                Reranking::Applied(_) if !same_shortlist => {
                    Stage::skipped("shortlist changed during reranking; retained fusion order")
                }
                Reranking::Applied(scores) => {
                    for (hit, score) in result.hits.iter_mut().zip(scores) {
                        hit.rerank_score = Some(score);
                    }
                    result
                        .hits
                        .sort_by(|a, b| b.rerank_score.partial_cmp(&a.rerank_score).unwrap());
                    Stage::applied()
                }
                Reranking::Retained(stage) => stage,
            };
        }
        for (i, hit) in result.hits.iter_mut().enumerate() {
            hit.rank = i + 1;
        }
        cancel.check_cancelled()?;
        Ok(result)
    }
}

impl PassageEvidence {
    // Reranking runs outside the read transaction. A subscription change can
    // uncover hits below either pool limit. Reuse the query vectors to rebuild
    // every window, and only reuse scores for the exact same ordered passages.
    fn recheck(
        self,
        db: &Connection,
        scope: Scope,
        policy: GraphSearchRequest,
        held: bool,
        attempts: [Attempt; 2],
    ) -> Result<(Self, bool)> {
        let editions = scoped_editions(db, scope)?;
        if editions == self.editions {
            return Ok((self, true));
        }
        let current = Self::read(db, scope, editions, self.query, policy, held, attempts)?;
        let same = current
            .hits
            .iter()
            .map(|h| &h.passage)
            .eq(self.hits.iter().map(|h| &h.passage));
        Ok((current, same))
    }

    fn read(
        db: &Connection,
        scope: Scope,
        editions: Vec<Edition>,
        query: String,
        policy: GraphSearchRequest,
        held: bool,
        [mut standard, mut hq]: [Attempt; 2],
    ) -> Result<Self> {
        let requested = match policy.requested {
            GraphSearchMode::Fts => PassageMode::Words,
            GraphSearchMode::Semantic => PassageMode::Semantic,
            GraphSearchMode::Hybrid { .. } => PassageMode::Hybrid,
        };
        let config = policy.config;
        let mut semantic_coverage = editions
            .iter()
            .filter(|e| e.current)
            .map(|e| SemanticCoverage {
                source: e.source.clone(),
                indexed: 0,
                high_quality: 0,
            })
            .collect::<Vec<_>>();
        let query_id = Uuid::new_v4();
        let mut fusion = Fusion::default();
        let mut read = |attempt: &mut Attempt, lane| match attempt.read(
            db,
            scope,
            config.semantic_limit,
            &mut semantic_coverage,
        ) {
            Ok(Some((window, hits))) => {
                for (rank, (passage, distance)) in hits.into_iter().enumerate() {
                    let hit = fusion.entry(query_id, passage);
                    hit.add(config, lane, rank);
                    if lane == RetrievalLane::StandardSemantic {
                        hit.semantic_rank = Some(rank);
                        hit.semantic_distance = Some(distance);
                    } else {
                        hit.hq_semantic_rank = Some(rank);
                        hit.hq_semantic_distance = Some(distance);
                    }
                }
                Some(window)
            }
            Ok(None) => None,
            Err(_) => {
                attempt.outcome = Stage::failed("passage vector lookup failed");
                None
            }
        };
        let standard_semantic = read(&mut standard, RetrievalLane::StandardSemantic);
        let high_quality_semantic = read(&mut hq, RetrievalLane::HighQualitySemantic);
        if standard_semantic.is_none() && high_quality_semantic.is_none() {
            semantic_coverage.clear();
        }
        let fallback = (requested == PassageMode::Semantic
            && standard_semantic.is_none()
            && high_quality_semantic.is_none())
            || (policy.allows_words_on_empty() && fusion.hits.is_empty());
        let mut words = Stage::skipped("semantic retrieval");
        let mut fts = None;
        if config.alpha < 1. || fallback {
            match word_hits(db, &query, scope, config.fts_limit) {
                Ok(mut hits) => {
                    fts = Some(SearchWindow::take(&mut hits, config.fts_limit));
                    for (rank, word) in hits.into_iter().enumerate() {
                        let hit = fusion.entry(query_id, word.passage);
                        if requested == PassageMode::Hybrid && !fallback {
                            hit.add(config, RetrievalLane::Fts, rank);
                        }
                        hit.fts_rank = Some(rank);
                        hit.fts_score = Some(word.score);
                    }
                    words = Stage::applied();
                }
                Err(LibraryError::EmptyQuery) if requested == PassageMode::Words => {
                    return Err(LibraryError::EmptyQuery);
                }
                Err(LibraryError::EmptyQuery) => words = Stage::skipped("no searchable terms"),
                Err(_) => words = Stage::failed("Words lookup failed"),
            }
        }
        let mut hits = fusion.hits;
        hits.sort_by(|a, b| {
            b.rrf_score
                .partial_cmp(&a.rrf_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let selected = SearchWindow::take(&mut hits, config.limit);
        Ok(Self {
            query_id,
            query,
            document_id: scope.document,
            requested,
            generation_slot_fallback: held,
            words_fallback: fallback && fts.is_some(),
            outcomes: SearchStageOutcomes {
                fts: words,
                standard_semantic: standard.outcome,
                high_quality_semantic: hq.outcome,
                reranking: Stage::skipped(if fallback {
                    "Words fallback"
                } else {
                    "reranking disabled"
                }),
            },
            embedding_error: standard.error,
            hq_error: hq.error,
            fts,
            standard_semantic,
            high_quality_semantic,
            selected,
            editions,
            semantic_coverage,
            hits,
        })
    }
}

// Within the read transaction a revision and item/row identify one passage.
// Keep the original evidence, including any non-page location, through sorting.
#[derive(Default)]
struct Fusion {
    positions: HashMap<(String, (String, Option<usize>)), usize>,
    hits: Vec<PassageHit>,
}

impl Fusion {
    fn entry(&mut self, query_id: Uuid, passage: Passage) -> &mut PassageHit {
        let key = (passage.source.revision.clone(), passage.locator());
        let i = *self.positions.entry(key).or_insert_with(|| {
            self.hits.push(PassageHit {
                query_id,
                passage,
                rank: 0,
                fts_rank: None,
                semantic_rank: None,
                hq_semantic_rank: None,
                fts_score: None,
                semantic_distance: None,
                hq_semantic_distance: None,
                rrf_score: None,
                rerank_score: None,
            });
            self.hits.len() - 1
        });
        &mut self.hits[i]
    }
}

impl PassageHit {
    fn add(&mut self, config: HybridSearchConfig, lane: RetrievalLane, rank: usize) {
        *self.rrf_score.get_or_insert(0.) +=
            rank_contribution(lane.contribution_weight(config), rank);
    }
}
