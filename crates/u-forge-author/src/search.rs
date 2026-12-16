//! Independent operations over core's projection and indexes. No retrieval policy.
mod providers;

use crate::{Issue, Workspace};
use providers::{Providers, failed, incompatible};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    sync::Arc,
};
use tokio::sync::Mutex;
use u_forge_core::{
    AppConfig, EmbeddingDimensionMismatch, EmbeddingSpace, EmbeddingSpaceMismatch, EmbeddingTarget,
    UnidentifiedEmbeddingSpace, embed_all_chunks_with_cancellation, queue::CancellationToken,
};
use uuid::Uuid;

#[derive(Clone, Copy, Deserialize, Serialize, JsonSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Lane {
    Standard,
    Hq,
}

impl Lane {
    fn target(self) -> EmbeddingTarget {
        match self {
            Self::Standard => EmbeddingTarget::Standard,
            Self::Hq => EmbeddingTarget::HighQuality,
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fts {
    /// FTS5 expression, e.g. "safe house" or fugit*.
    query: String,
    #[schemars(range(min = 1, max = 50))]
    limit: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Backfill {
    lane: Lane,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EmbedQuery {
    lane: Lane,
    query: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Semantic {
    lane: Lane,
    /// From embed_query on this connection, for the same lane.
    embedding_id: Uuid,
    #[schemars(range(min = 1, max = 50))]
    limit: usize,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Candidate {
    id: String,
    text: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rerank {
    query: String,
    #[schemars(length(min = 1, max = 32))]
    candidates: Vec<Candidate>,
}

fn check_limit(limit: usize) -> Result<(), Issue> {
    if !(1..=50).contains(&limit) {
        return Err(Issue::new("invalid_limit", "Use a limit from 1 to 50"));
    }
    Ok(())
}

fn check_query(query: &str) -> Result<(), Issue> {
    if query.trim().is_empty() || query.len() > 4096 || query.contains('\0') {
        return Err(Issue::new(
            "invalid_query",
            "Use 1–4096 bytes of nonblank text without NUL",
        ));
    }
    Ok(())
}

fn index_error(error: anyhow::Error) -> Issue {
    if error.is::<EmbeddingDimensionMismatch>()
        || error.is::<EmbeddingSpaceMismatch>()
        || error.is::<UnidentifiedEmbeddingSpace>()
    {
        incompatible()
    } else {
        failed()
    }
}

impl Workspace {
    pub fn search_status(&self) -> Result<Value, Issue> {
        let stats = self.graph.get_stats()?;
        Ok(json!({
            "projection_pending": self.graph.search_pending()?,
            "chunks": stats.chunk_count,
            "standard": stats.embedded_count,
            "hq": stats.embedded_hq_count
        }))
    }

    pub fn refresh_search(&self, token: &CancellationToken) -> Result<Value, Issue> {
        let published = self.graph.refresh_search(token)?;
        Ok(json!({"published":published, "index":self.search_status()?}))
    }

    pub fn search_fts(&self, input: Fts) -> Result<Value, Issue> {
        check_limit(input.limit)?;
        check_query(&input.query)?;
        // This is MATCH syntax, not prose. Sanitizing would erase quotes and '*'.
        let rows = self
            .graph
            .search_chunks_fts_scored(&input.query, input.limit)
            .map_err(|_| Issue::new("fts_failed", "FTS5 search failed; check MATCH syntax"))?;
        let hits = rows
            .into_iter()
            .enumerate()
            .map(|(i, (chunk_id, object_id, text, score))| {
                json!({
                    "chunk_id": chunk_id, "object_id": object_id, "text": text,
                    "rank": i + 1, "score": score
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({"hits": hits, "projection_pending": self.graph.search_pending()?}))
    }
}

struct Query {
    id: Uuid,
    lane: Lane,
    space: EmbeddingSpace,
    vector: Vec<f32>,
}

/// One host-bound world per stdio connection. Neither vectors nor space
/// descriptors ever round-trip through untrusted tool arguments.
pub struct SearchSession {
    providers: Providers,
    queries: Mutex<VecDeque<Arc<Query>>>,
}

impl SearchSession {
    pub fn new(config: AppConfig, inference: bool) -> Self {
        Self {
            providers: Providers::new(config, inference),
            queries: Mutex::default(),
        }
    }

    pub async fn embed_query(
        &self,
        world: &Workspace,
        input: EmbedQuery,
        token: CancellationToken,
    ) -> Result<Value, Issue> {
        check_query(&input.query)?;
        let queue = self.providers.embedding(world, input.lane).await?;
        let space = queue.embedding_space().ok_or_else(incompatible)?;
        let vector = queue
            .submit_embed_with_cancellation(input.query, token)
            .await
            .map_err(providers::inference_error)?;
        if vector.len() != space.dimensions
            || !vector.iter().all(|n| n.is_finite())
            || vector.iter().all(|n| *n == 0.)
        {
            return Err(failed());
        }
        let id = Uuid::new_v4();
        let mut queries = self.queries.lock().await;
        if queries.len() == 32 {
            queries.pop_front();
        }
        queries.push_back(Arc::new(Query {
            id,
            lane: input.lane,
            space: space.clone(),
            vector,
        }));
        Ok(json!({"embedding_id":id,"lane":input.lane,"dimensions":space.dimensions}))
    }

    pub async fn semantic(&self, world: &Workspace, input: Semantic) -> Result<Value, Issue> {
        check_limit(input.limit)?;
        let query = self
            .queries
            .lock()
            .await
            .iter()
            .find(|q| q.id == input.embedding_id)
            .cloned()
            .ok_or_else(|| {
                Issue::new(
                    "unknown_embedding",
                    "Unknown or expired handle; call embed_query",
                )
            })?;
        if query.lane != input.lane {
            return Err(incompatible());
        }
        let rows = match input.lane {
            Lane::Standard => {
                world
                    .graph
                    .search_chunks_semantic(&query.space, &query.vector, input.limit)
            }
            Lane::Hq => {
                world
                    .graph
                    .search_chunks_semantic_hq(&query.space, &query.vector, input.limit)
            }
        }
        .map_err(index_error)?;
        let hits = rows
            .into_iter()
            .enumerate()
            .map(|(i, (chunk_id, object_id, text, distance))| {
                json!({
                    "chunk_id": chunk_id, "object_id": object_id, "text": text,
                    "rank": i + 1, "distance": distance
                })
            })
            .collect::<Vec<_>>();
        Ok(json!({"hits": hits, "projection_pending": world.graph.search_pending()?}))
    }

    pub async fn backfill(
        &self,
        world: &Workspace,
        input: Backfill,
        token: CancellationToken,
    ) -> Result<Value, Issue> {
        if world.graph.search_pending()? {
            return Err(Issue::new("projection_pending", "Run refresh_search first"));
        }
        if input.lane == Lane::Hq {
            let stats = world.graph.get_stats()?;
            if stats.embedded_count < stats.chunk_count {
                return Err(Issue::new(
                    "standard_incomplete",
                    "Backfill standard embeddings first",
                ));
            }
        }
        let queue = self.providers.indexing_queue(world, input.lane).await?;
        let result =
            embed_all_chunks_with_cancellation(&world.graph, queue, input.lane.target(), token)
                .await
                .map_err(index_error)?;
        if result.skipped != 0 {
            return Err(failed());
        }
        Ok(json!({"stored":result.stored,"rebuilt":result.rebuilt,"index":world.search_status()?}))
    }

    pub async fn rerank(
        &self,
        world: &Workspace,
        input: Rerank,
        token: CancellationToken,
    ) -> Result<Value, Issue> {
        check_query(&input.query)?;
        let candidates = input.candidates;
        let mut ids = HashSet::new();
        if !(1..=32).contains(&candidates.len())
            || candidates.iter().any(|c| {
                c.id.trim().is_empty()
                    || c.id.len() > 128
                    || !ids.insert(&c.id)
                    || c.text.trim().is_empty()
                    || c.text.len() > 16384
            })
        {
            return Err(Issue::new(
                "invalid_candidates",
                "Supply 1–32 nonblank texts (≤16384 bytes) with unique nonblank IDs (≤128 bytes)",
            ));
        }
        let queue = self.providers.reranker(world).await?;
        let texts = candidates.iter().map(|c| c.text.clone()).collect();
        let scores = queue
            .submit_rerank_with_cancellation(input.query, texts, None, token)
            .await
            .map_err(providers::inference_error)?;
        let mut seen = HashSet::new();
        if scores.len() != candidates.len()
            || scores.iter().any(|s| {
                s.index >= candidates.len() || !seen.insert(s.index) || !s.score.is_finite()
            })
        {
            return Err(failed());
        }
        let results = scores
            .iter()
            .enumerate()
            .map(|(i, s)| json!({"id":candidates[s.index].id,"rank":i+1,"score":s.score}))
            .collect::<Vec<_>>();
        Ok(json!({"results":results}))
    }
}
