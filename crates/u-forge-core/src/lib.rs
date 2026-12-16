//! u-forge.ai — Universe Forge
//!
//! Local-first TTRPG worldbuilding tool with AI-powered knowledge graphs.
//!
//! # Architecture
//!
//! The public API centres on [`KnowledgeGraph`], which owns:
//! * [`KnowledgeGraphStorage`] — SQLite-backed persistence (nodes, edges, chunks, schemas,
//!   full-text search via FTS5).
//! * [`SchemaManager`] — runtime schema registration and property validation.
//!
//! Embeddings are handled separately by [`LemonadeProvider`] and are *not* coupled to the
//! storage layer, making it straightforward to use the graph without a running Lemonade
//! Server (e.g. in tests).  AI capabilities are opt-in via [`InferenceQueue`].

#[cfg(test)]
pub(crate) mod test_helpers;

pub mod ai;
pub mod builder;
pub mod config;
pub mod error;
pub mod graph;
pub mod ingest;
pub mod lemonade;
pub mod mutation;
pub mod queue;
#[doc(hidden)] // Internal workspace contract shared with desktop Settings.
pub mod routing_activation;
pub mod routing_policy;
pub mod schema;
pub mod search;
pub(crate) mod text;
pub mod types;

// ── Re-exports ────────────────────────────────────────────────────────────────

pub use ai::embeddings::{
    EmbeddingModelInfo, EmbeddingProvider, EmbeddingProviderType, EmbeddingSpace, LemonadeProvider,
};
pub use builder::ObjectBuilder;
pub use config::{
    AgentBudgetConfig, AppConfig, ChatConfig, ChatDevice, ChatDeviceConfig, DataConfig,
    EffectiveAgentBudget, EmbeddingDeviceConfig, EmbeddingLaneConfig, GpuRuntimePreference,
    LemonadeConfig, LlamaCppDevice, ModelConfig, ModelLoadParams, ReasoningControl,
    RerankingConfig, StorageConfig, UiConfig, UserPaths,
};
pub use error::{EmbeddingDimensionMismatch, EmbeddingSpaceMismatch, UnidentifiedEmbeddingSpace};
pub use graph::edit::{
    EdgeEdit, EdgeKey, EditError, EditReceipt, EditSnapshot, GraphEdit, MutationReceipt,
    MutationRequest, MutationRun,
};
pub use graph::{
    DEFAULT_EMBEDDING_CONTEXT_TOKENS, EMBEDDING_DIMENSIONS, GraphStats,
    HIGH_QUALITY_EMBEDDING_DIMENSIONS, KnowledgeGraphStorage, MAX_CHUNK_TOKENS,
};
pub use graph::{PreviousSchemas, SchemaPreview};
pub use ingest::{
    DataIngestion, EmbeddingOutcome, EmbeddingPlan, EmbeddingProgress, EmbeddingResult,
    EmbeddingTarget, IngestionStats, SetupResult, build_hq_embed_queue,
    build_hq_embed_queue_with_connection, embed_all_chunks, embed_all_chunks_with_cancellation,
    import_data_only, import_data_only_with_cancellation, import_schemas_and_data,
    import_schemas_and_data_with_cancellation, rechunk_and_embed,
    rechunk_and_embed_with_cancellation, setup_and_index, setup_and_index_with_cancellation,
};
pub use lemonade::{
    ChatChoice, ChatCompletionResponse, ChatMessage, ChatRequest, ChatUsage, KokoroVoice,
    LemonadeChatProvider, LemonadeHealth, LemonadeRuntime, LemonadeRuntimeLease,
    LemonadeRuntimeProfile, LemonadeSttProvider, LemonadeTtsProvider, LoadedModelEntry,
    ModelLoadOptions, ReasoningPolicy, RerankDocument, RerankProvider, StreamToken,
    TranscriptionResult, load_model, reload_model,
};
pub use mutation::{GraphChange, GraphMutation};
pub use schema::{
    EdgeTypeSchema, EffectiveOntology, ObjectTypeSchema, PropertyIssue, PropertySchema,
    PropertyType, SchemaDefinition, SchemaIngestion, SchemaManager, SchemaStats, ValidationResult,
};
pub use search::{
    ConnectedNode, HybridSearchConfig, MatchedChunk, NodeSearchResult, SearchResponse,
    SearchSources, SearchStageOutcome, SearchStageOutcomes, SearchStageStatus, search_hybrid,
    search_hybrid_response, search_hybrid_response_with_cancellation,
    search_hybrid_with_cancellation,
};
pub use types::*;

// ── Facade ────────────────────────────────────────────────────────────────────

use anyhow::Result;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use tracing::info;

use text::split_text_with_counts;

/// Data for one canvas build, read from a single SQLite transaction.
pub struct CanvasRows {
    pub objects: Vec<ObjectMetadata>,
    pub edges: Vec<Edge>,
    pub positions: HashMap<ObjectId, (f32, f32)>,
}

/// Central knowledge graph interface.
///
/// Composes storage and schema management.  Embedding / vector search are
/// intentionally *not* members of this struct — they are opt-in via
/// [`InferenceQueue`](queue::InferenceQueue) so that the graph can be used
/// synchronously in tests and CLI tooling without a running Lemonade Server.
///
/// # Example
/// ```no_run
/// use u_forge_core::{KnowledgeGraph, ObjectBuilder};
/// let graph = KnowledgeGraph::new("./data/kg").unwrap();
/// let id = ObjectBuilder::character("Gandalf".to_string())
///     .with_description("A wizard of great power".to_string())
///     .add_to_graph(&graph)
///     .unwrap();
/// ```
// KnowledgeGraph is Send + Sync: KnowledgeGraphStorage wraps its rusqlite
// connection in Arc<parking_lot::Mutex<_>>, and SchemaManager owns the same
// storage plus a parking_lot::RwLock-protected cache.
pub struct KnowledgeGraph {
    storage: Arc<KnowledgeGraphStorage>,
    schema_manager: Arc<SchemaManager>,
    changes: tokio::sync::broadcast::Sender<GraphChange>,
    canvas_revision: AtomicU64,
}

impl KnowledgeGraph {
    /// Open (or create) a knowledge graph at `db_path`.
    ///
    /// `db_path` should be a directory; the SQLite file is created at
    /// `<db_path>/knowledge.db`. Opening fails if any persisted schema is unreadable.
    pub fn new<P: AsRef<Path>>(db_path: P) -> Result<Self> {
        Self::from_storage(KnowledgeGraphStorage::new(db_path.as_ref())?)
    }

    /// Ordinary profiles follow the verified model. Only explicit programmatic
    /// overrides (e.g. fixed-layout fixtures) pin the storage widths.
    pub fn with_storage_config(config: &StorageConfig) -> Result<Self> {
        if config.embedding_dimensions == EMBEDDING_DIMENSIONS
            && config.high_quality_embedding_dimensions == HIGH_QUALITY_EMBEDDING_DIMENSIONS
        {
            return Self::new(&config.db_path);
        }
        Self::from_storage(KnowledgeGraphStorage::new_with_embedding_dimensions(
            &config.db_path,
            config.embedding_dimensions,
            config.high_quality_embedding_dimensions,
        )?)
    }

    fn from_storage(storage: KnowledgeGraphStorage) -> Result<Self> {
        let storage = Arc::new(storage);
        let schema_manager = Arc::new(SchemaManager::new(storage.clone())?);
        let (changes, _) = tokio::sync::broadcast::channel(256);
        Ok(Self {
            storage,
            schema_manager,
            changes,
            canvas_revision: AtomicU64::new(0),
        })
    }

    /// Subscribe to successfully committed graph changes. A lagged receiver
    /// should rebuild its read model from storage before resuming.
    pub fn subscribe_changes(&self) -> tokio::sync::broadcast::Receiver<GraphChange> {
        self.changes.subscribe()
    }

    fn emit_change(&self, change: GraphChange) {
        self.canvas_revision.fetch_add(1, Ordering::Release);
        let _ = self.changes.send(change);
    }

    /// Apply one typed mutation through the same validation, persistence, and
    /// event boundary used by the convenience CRUD methods.
    pub fn apply_mutation(&self, mutation: GraphMutation) -> Result<GraphChange> {
        match mutation {
            GraphMutation::CreateObject(metadata) => {
                let id = self.add_object(metadata)?;
                Ok(GraphChange::ObjectUpserted { id, created: true })
            }
            GraphMutation::DeleteObject(id) => {
                self.delete_object(id)?;
                Ok(GraphChange::ObjectDeleted { id })
            }
            GraphMutation::UpsertEdge(edge) => {
                self.upsert_edge_validated(edge.clone())?;
                Ok(GraphChange::EdgeUpserted(edge))
            }
            GraphMutation::DeleteEdge {
                from,
                to,
                edge_type,
            } => {
                self.delete_edge(from, to, &edge_type)?;
                Ok(GraphChange::EdgeDeleted {
                    from,
                    to,
                    edge_type,
                })
            }
            GraphMutation::ClearData => {
                self.clear_data()?;
                Ok(GraphChange::DataCleared)
            }
            GraphMutation::ClearSchemas => {
                self.clear_schemas()?;
                Ok(GraphChange::SchemasCleared)
            }
            GraphMutation::ClearAll => {
                self.clear_all()?;
                Ok(GraphChange::AllCleared)
            }
        }
    }

    // ── Node / object operations ──────────────────────────────────────────────

    /// Persist a new object, returning its [`ObjectId`].
    pub fn add_object(&self, metadata: ObjectMetadata) -> Result<ObjectId> {
        let edit = self.begin_create(metadata);
        self.commit_edit(&edit, &queue::CancellationToken::new())?;
        Ok(edit.node.id)
    }

    #[cfg(test)]
    pub(crate) fn add_objects(&self, metadata: Vec<ObjectMetadata>) -> Result<()> {
        self.import_objects(metadata)
    }

    fn import_objects(&self, metadata: Vec<ObjectMetadata>) -> Result<()> {
        let ontology = self.ontology();
        for node in &metadata {
            self.schema_manager
                .validate_object_strict(&ontology, node)?;
        }
        let changes = metadata
            .iter()
            .map(|node| {
                Ok(GraphChange::ObjectUpserted {
                    id: node.id,
                    created: self.storage.get_node(node.id)?.is_none(),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        self.storage
            .upsert_nodes_checked(&metadata, Some(&ontology))?;
        for change in changes {
            self.emit_change(change);
        }
        Ok(())
    }

    /// Retrieve an object by its [`ObjectId`], or `None` if it does not exist.
    pub fn get_object(&self, id: ObjectId) -> Result<Option<ObjectMetadata>> {
        self.storage.get_node(id)
    }

    /// Return every object stored in the graph.
    pub fn get_all_objects(&self) -> Result<Vec<ObjectMetadata>> {
        self.storage.get_all_objects()
    }

    /// Overwrite an existing object, never create one. This convenience call
    /// captures its baseline now; long-lived drafts must use [Self::begin_patch]
    /// at read time and [Self::commit_edit] at save time.
    pub fn update_object(&self, metadata: ObjectMetadata) -> Result<()> {
        let mut edit = self.begin_patch(metadata.id)?;
        edit.node = metadata;
        self.commit_edit(&edit, &queue::CancellationToken::new())?;
        Ok(())
    }

    /// Delete an object and, via `ON DELETE CASCADE`, all its edges and chunks.
    pub fn delete_object(&self, id: ObjectId) -> Result<()> {
        self.storage.delete_node(id)?;
        self.emit_change(GraphChange::ObjectDeleted { id });
        Ok(())
    }

    /// Delete all data from the graph (nodes, edges, chunks, schemas, vectors).
    pub fn clear_all(&self) -> Result<()> {
        self.schema_manager.clear_world()?;
        self.emit_change(GraphChange::AllCleared);
        Ok(())
    }

    /// Delete node data only (nodes, edges, chunks, vectors) — schemas are preserved.
    pub fn clear_data(&self) -> Result<()> {
        self.storage.clear_data_only()?;
        self.emit_change(GraphChange::DataCleared);
        Ok(())
    }

    /// Delete all schemas from the graph — node data is preserved.
    pub fn clear_schemas(&self) -> Result<()> {
        let preview = self.preview_clear_schemas()?;
        self.activate_schemas(&preview, &queue::CancellationToken::new())?;
        Ok(())
    }

    // ── Edge / relationship operations ────────────────────────────────────────

    /// Create a typed relationship between two objects.
    pub fn connect_objects(&self, from: ObjectId, to: ObjectId, edge_type: EdgeType) -> Result<()> {
        self.upsert_edge_validated(Edge::new(from, to, edge_type))
    }

    /// Create a relationship using a plain string edge type.
    pub fn connect_objects_str(&self, from: ObjectId, to: ObjectId, edge_type: &str) -> Result<()> {
        self.upsert_edge_validated(Edge::new(from, to, EdgeType::new(edge_type)))
    }

    fn import_edges(&self, edges: Vec<Edge>) -> Result<()> {
        self.write_validated_edges(&edges)?;
        for edge in edges {
            self.emit_change(GraphChange::EdgeUpserted(edge));
        }
        Ok(())
    }

    /// Create a weighted relationship.
    pub fn connect_objects_weighted(
        &self,
        from: ObjectId,
        to: ObjectId,
        edge_type: EdgeType,
        weight: f32,
    ) -> Result<()> {
        self.upsert_edge_validated(Edge::new(from, to, edge_type).with_weight(weight))
    }

    /// Create a weighted relationship using a plain string edge type.
    pub fn connect_objects_weighted_str(
        &self,
        from: ObjectId,
        to: ObjectId,
        edge_type: &str,
        weight: f32,
    ) -> Result<()> {
        self.upsert_edge_validated(
            Edge::new(from, to, EdgeType::new(edge_type)).with_weight(weight),
        )
    }

    fn upsert_edge_validated(&self, edge: Edge) -> Result<()> {
        self.write_validated_edges(std::slice::from_ref(&edge))?;
        self.emit_change(GraphChange::EdgeUpserted(edge));
        Ok(())
    }

    /// All directed edges incident to this owner, including its embedded items.
    /// For an exact selector, use [Self::get_anchor_relationships].
    pub fn get_relationships(&self, id: ObjectId) -> Result<Vec<Edge>> {
        self.storage.get_edges(id)
    }

    /// Format all edges incident on `node` as human-readable `"From edgeType To"` strings.
    ///
    /// Endpoint names are resolved by looking up the connected node; edges
    /// whose endpoints cannot be resolved are silently dropped.
    pub fn edge_display_lines(&self, node: &ObjectMetadata) -> Vec<String> {
        self.get_relationships(node.id)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|e| {
                let from = if e.from == node.id {
                    node.name.clone()
                } else {
                    self.get_object(e.from).ok().flatten()?.name
                };
                let to = if e.to == node.id {
                    node.name.clone()
                } else {
                    self.get_object(e.to).ok().flatten()?.name
                };
                Some(e.display_line(&from, &to))
            })
            .collect()
    }

    /// Return every edge in the graph in a single query.
    ///
    /// Prefer this over repeated `get_relationships()` calls when building a
    /// full graph snapshot.
    pub fn get_all_edges(&self) -> Result<Vec<Edge>> {
        self.storage.get_all_edges()
    }

    /// Delete only the unanchored edge by its (from, to, edge_type) triplet.
    /// Use [EdgeEdit::Remove] for an exact key with embedded endpoints.
    ///
    /// This is idempotent — deleting a non-existent edge succeeds silently.
    pub fn delete_edge(&self, from: ObjectId, to: ObjectId, edge_type: &str) -> Result<()> {
        self.storage.delete_edge(from, to, edge_type)?;
        self.emit_change(GraphChange::EdgeDeleted {
            from,
            to,
            edge_type: edge_type.to_string(),
        });
        Ok(())
    }

    /// Return a page of nodes ordered by name.
    ///
    /// Use for incremental full-graph snapshots without loading all nodes at once.
    pub fn get_nodes_paginated(&self, offset: usize, limit: usize) -> Result<Vec<ObjectMetadata>> {
        self.storage.get_nodes_paginated(offset, limit)
    }

    /// IDs of every object directly connected to `id` (1-hop neighbours).
    pub fn get_neighbors(&self, id: ObjectId) -> Result<Vec<ObjectId>> {
        self.storage.get_neighbors(id)
    }

    // ── Chunk / text operations ───────────────────────────────────────────────

    /// Attach text to an object, splitting into ≤[`MAX_CHUNK_TOKENS`] pieces at
    /// word boundaries as needed.
    ///
    /// Each piece is stored as a separate [`TextChunk`] row, FTS5-indexed
    /// automatically via the `chunks_ai` trigger.  Returns the [`ChunkId`] of
    /// every piece created, in order.  The vast majority of calls produce a
    /// single-element `Vec`; splitting only occurs when `content` exceeds
    /// `MAX_CHUNK_TOKENS` (currently 500 tokens ≈ 1 500 characters).
    pub fn add_text_chunk(
        &self,
        object_id: ObjectId,
        content: String,
        chunk_type: ChunkType,
    ) -> Result<Vec<ChunkId>> {
        let pieces = split_text_with_counts(&content);
        let mut ids = Vec::with_capacity(pieces.len());
        for (piece, token_count) in pieces {
            let chunk =
                TextChunk::with_token_count(object_id, piece, chunk_type.clone(), token_count);
            ids.push(chunk.id);
            self.storage.upsert_chunk(chunk)?;
        }
        Ok(ids)
    }

    /// Attach multiple text payloads using the same splitting rules as
    /// [`Self::add_text_chunk`].
    pub fn add_text_chunks(
        &self,
        inputs: Vec<(ObjectId, String, ChunkType)>,
    ) -> Result<Vec<ChunkId>> {
        let start = Instant::now();
        let input_count = inputs.len();
        let mut ids = Vec::new();
        let split_start = Instant::now();
        let mut chunks = Vec::new();
        for (object_id, content, chunk_type) in inputs {
            for (piece, token_count) in split_text_with_counts(&content) {
                let chunk =
                    TextChunk::with_token_count(object_id, piece, chunk_type.clone(), token_count);
                ids.push(chunk.id);
                chunks.push(chunk);
            }
        }
        let split_and_build_duration_ms = split_start.elapsed().as_millis() as u64;
        let chunk_count = chunks.len();
        let storage_start = Instant::now();
        for chunk in chunks {
            self.storage.upsert_chunk(chunk)?;
        }
        info!(
            inputs = input_count,
            chunks = chunk_count,
            split_and_build_duration_ms,
            storage_duration_ms = storage_start.elapsed().as_millis() as u64,
            duration_ms = start.elapsed().as_millis() as u64,
            "Text chunk batch add finished"
        );
        Ok(ids)
    }

    /// Store a vector for an existing chunk using its proven standard space.
    pub fn upsert_chunk_embedding(
        &self,
        space: &EmbeddingSpace,
        chunk_id: ChunkId,
        embedding: &[f32],
    ) -> Result<()> {
        self.storage
            .upsert_chunk_embedding(space, chunk_id, embedding)
    }

    /// Check vector lane compatibility without claiming an empty index.
    pub fn check_embedding_space(
        &self,
        target: EmbeddingTarget,
        space: &EmbeddingSpace,
    ) -> Result<()> {
        self.storage.check_embedding_space(target, space)
    }

    /// Read-only preflight for an indexing sweep, independent of row counts.
    pub fn needs_embedding_rebuild(
        &self,
        target: EmbeddingTarget,
        space: &EmbeddingSpace,
    ) -> Result<bool> {
        self.storage.needs_embedding_rebuild(target, space)
    }

    /// A true result schedules a full atomic standard replacement. This is
    /// never permission to read or append to the incompatible old index.
    pub fn needs_standard_rebuild(&self, space: &EmbeddingSpace) -> Result<bool> {
        Ok(*space == EmbeddingSpace::standard_gemma()
            && self
                .storage
                .stored_embedding_space(EmbeddingTarget::Standard)?
                .is_some_and(|old| old.legacy_cpu_gemma()))
    }

    /// Fixture for historical partial resets. Production repair never clears first.
    #[cfg(test)]
    pub fn reset_embedding_space(
        &self,
        target: EmbeddingTarget,
        space: &EmbeddingSpace,
    ) -> Result<()> {
        self.storage.reset_embedding_space(target, space)
    }

    /// All text chunks belonging to `object_id`.
    pub fn get_text_chunks(&self, object_id: ObjectId) -> Result<Vec<TextChunk>> {
        self.storage.get_chunks_for_node(object_id)
    }

    /// All chunks that have no 768-dim embedding in `chunks_vec` yet.
    ///
    /// Use this for incremental embedding passes: only process what's new
    /// rather than re-embedding the entire graph on each call.
    pub fn get_unembedded_chunks(&self) -> Result<Vec<TextChunk>> {
        self.storage.get_unembedded_chunks()
    }

    /// All chunks that have no HQ embedding in `chunks_vec_hq` yet.
    pub fn get_unembedded_chunks_hq(&self) -> Result<Vec<TextChunk>> {
        self.storage.get_unembedded_chunks_hq()
    }

    /// Delete all text chunks belonging to `object_id`.
    ///
    /// Triggers on `chunks` automatically clean up FTS5 and vector-index rows.
    /// Returns the number of chunks deleted.
    pub fn delete_chunks_for_node(&self, object_id: ObjectId) -> Result<usize> {
        self.storage.delete_chunks_for_node(object_id)
    }

    // ── Search ────────────────────────────────────────────────────────────────

    /// Exact name lookup scoped to a single object type.
    pub fn find_by_name(&self, object_type: &str, name: &str) -> Result<Vec<ObjectMetadata>> {
        self.storage.find_nodes_by_name(object_type, name)
    }

    /// Exact name lookup across **all** object types.
    ///
    /// O(log N) via the `idx_nodes_name_only` index — slower than
    /// [`find_by_name`](Self::find_by_name) but useful when the type is unknown
    /// (e.g. cross-session edge resolution, BUG-7 fix).
    pub fn find_by_name_only(&self, name: &str) -> Result<Vec<ObjectMetadata>> {
        self.storage.find_nodes_by_name_only(name)
    }

    /// Full-text search over chunk content using SQLite FTS5.
    ///
    /// `query` accepts the full FTS5 query syntax (phrase, prefix, boolean, etc.).
    /// Returns at most `limit` results as `(chunk_id, object_id, content)` tuples,
    /// ordered by relevance rank.
    pub fn search_chunks_fts(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(ChunkId, ObjectId, String)>> {
        self.storage.search_chunks_fts(query, limit)
    }

    /// FTS5 chunks with native rank (lower is better), before any fusion.
    pub fn search_chunks_fts_scored(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(ChunkId, ObjectId, String, f64)>> {
        self.storage.search_chunks_fts_scored(query, limit)
    }

    /// Approximate nearest-neighbour search of the compatible standard index.
    pub fn search_chunks_semantic(
        &self,
        space: &EmbeddingSpace,
        query_embedding: &[f32],
        limit: usize,
    ) -> Result<Vec<(ChunkId, ObjectId, String, f32)>> {
        self.storage
            .search_chunks_semantic(space, query_embedding, limit)
    }

    /// Store an HQ vector for a chunk with a standard vector.
    pub fn upsert_chunk_embedding_hq(
        &self,
        space: &EmbeddingSpace,
        chunk_id: ChunkId,
        embedding: &[f32],
    ) -> Result<()> {
        self.storage
            .upsert_chunk_embedding_hq(space, chunk_id, embedding)
    }

    /// Approximate nearest-neighbour search of the compatible HQ index.
    pub fn search_chunks_semantic_hq(
        &self,
        space: &EmbeddingSpace,
        query_embedding: &[f32],
        limit: usize,
    ) -> Result<Vec<(ChunkId, ObjectId, String, f32)>> {
        self.storage
            .search_chunks_semantic_hq(space, query_embedding, limit)
    }

    // ── Graph traversal ───────────────────────────────────────────────────────

    /// BFS subgraph rooted at `start`, expanding up to `max_hops` hops.
    pub fn query_subgraph(&self, start: ObjectId, max_hops: usize) -> Result<QueryResult> {
        self.storage.query_subgraph(start, max_hops)
    }

    // ── Statistics ────────────────────────────────────────────────────────────

    /// Counts of nodes, edges, chunks, and total tokens.  O(1) via SQL aggregates.
    pub fn get_stats(&self) -> Result<GraphStats> {
        self.storage.get_stats()
    }

    // ── Layout persistence ────────────────────────────────────────────────────

    /// Persist canvas positions for the graph-view UI.
    ///
    /// `positions` is a slice of `(node_id, x, y)` triples.  Each call is an
    /// upsert — existing rows are updated in place.
    pub fn save_layout(&self, positions: &[(ObjectId, f32, f32)]) -> Result<()> {
        let result = self.storage.save_layout(positions);
        // Even a failed multi-row save may have written a prefix.
        self.canvas_revision.fetch_add(1, Ordering::Release);
        result
    }

    /// In-process invalidation fence, including saves that emit no graph event.
    pub fn canvas_revision(&self) -> u64 {
        self.canvas_revision.load(Ordering::Acquire)
    }

    /// Release the read transaction before running layout or building indexes.
    pub fn canvas_rows(&self) -> Result<CanvasRows> {
        self.storage.canvas_rows()
    }

    /// Load all previously saved canvas positions as an `ObjectId → (x, y)` map.
    ///
    /// Returns an empty map when no positions have been saved yet.
    pub fn load_layout(&self) -> Result<HashMap<ObjectId, (f32, f32)>> {
        self.storage.load_layout()
    }

    // ── Schema ────────────────────────────────────────────────────────────────

    /// Access the underlying [`SchemaManager`].
    pub fn get_schema_manager(&self) -> Arc<SchemaManager> {
        self.schema_manager.clone()
    }

    /// Snapshot the active ontology without I/O or a lock held by the caller.
    pub fn ontology(&self) -> Arc<EffectiveOntology> {
        self.schema_manager.ontology()
    }

    /// Validate `object` against its registered schema.
    pub async fn validate_object(&self, object: &ObjectMetadata) -> Result<ValidationResult> {
        self.schema_manager.validate_object(object).await
    }

    /// Validate and coerce `properties` for `object_type` against the cached schema.
    ///
    /// See [`SchemaManager::validate_and_coerce_properties`] for full semantics.
    pub fn validate_and_coerce_properties(
        &self,
        object_type: &str,
        properties: &mut serde_json::Map<String, serde_json::Value>,
    ) -> Vec<PropertyIssue> {
        self.schema_manager
            .validate_and_coerce_properties(object_type, properties)
    }

    /// Persist `metadata` only if it passes schema validation.
    pub async fn add_object_validated(&self, metadata: ObjectMetadata) -> Result<ObjectId> {
        let result = self.validate_object(&metadata).await?;
        if !result.valid {
            return Err(anyhow::anyhow!(
                "Object validation failed: {:?}",
                result.errors
            ));
        }
        self.add_object(metadata)
    }

    /// Register a new object type in the `"default"` schema.
    pub async fn register_object_type(
        &self,
        type_name: &str,
        type_schema: ObjectTypeSchema,
    ) -> Result<()> {
        self.schema_manager
            .register_object_type("default", type_name, type_schema)
            .await
    }

    /// Register a new edge type in the `"default"` schema.
    pub async fn register_edge_type(
        &self,
        edge_name: &str,
        edge_schema: EdgeTypeSchema,
    ) -> Result<()> {
        self.schema_manager
            .register_edge_type("default", edge_name, edge_schema)
            .await
    }

    /// Schema-level statistics for the named schema.
    pub async fn get_schema_stats(&self, schema_name: &str) -> Result<SchemaStats> {
        self.schema_manager.get_schema_stats(schema_name).await
    }

    /// Names of all schemas currently persisted.
    pub fn list_schemas(&self) -> Result<Vec<String>> {
        self.schema_manager.list_schemas()
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
