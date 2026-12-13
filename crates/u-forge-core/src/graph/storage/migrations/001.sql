-- Frozen graph schema from 35eac3e. Only used to initialize an empty database
-- or recognize a populated unversioned one. Widths are nonnegative integers.
CREATE TABLE IF NOT EXISTS nodes (
    id          TEXT PRIMARY KEY,
    object_type TEXT NOT NULL,
    schema_name TEXT,
    name        TEXT NOT NULL,
    properties  TEXT NOT NULL DEFAULT '{{}}',
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS edges (
    source_id  TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    target_id  TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    edge_type  TEXT NOT NULL,
    weight     REAL NOT NULL DEFAULT 1.0,
    metadata   TEXT NOT NULL DEFAULT '{{}}',
    created_at TEXT NOT NULL,
    UNIQUE(source_id, target_id, edge_type)
);

-- Only indexed imports enqueue work. A new ticket invalidates older snapshots
-- even when an object is dirtied again while another importer flattens it.
CREATE TABLE IF NOT EXISTS pending_import_index (
    object_id TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
    ticket BLOB NOT NULL
);

CREATE TABLE IF NOT EXISTS chunks (
    id          TEXT PRIMARY KEY,
    object_id   TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    chunk_type  TEXT NOT NULL,
    content     TEXT NOT NULL,
    token_count INTEGER NOT NULL,
    created_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS schemas (
    name       TEXT PRIMARY KEY,
    definition TEXT NOT NULL
);

CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
    content,
    content='chunks',
    content_rowid='rowid'
);

CREATE INDEX IF NOT EXISTS idx_nodes_type      ON nodes(object_type);
CREATE INDEX IF NOT EXISTS idx_nodes_name      ON nodes(object_type, name);
CREATE INDEX IF NOT EXISTS idx_nodes_name_only ON nodes(name);
CREATE INDEX IF NOT EXISTS idx_edges_source    ON edges(source_id);
CREATE INDEX IF NOT EXISTS idx_edges_target    ON edges(target_id);
CREATE INDEX IF NOT EXISTS idx_chunks_object   ON chunks(object_id);

CREATE TRIGGER IF NOT EXISTS chunks_ai AFTER INSERT ON chunks BEGIN
    INSERT INTO chunks_fts(rowid, content) VALUES (new.rowid, new.content);
END;
CREATE TRIGGER IF NOT EXISTS chunks_ad AFTER DELETE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, content) VALUES('delete', old.rowid, old.content);
END;
CREATE TRIGGER IF NOT EXISTS chunks_au AFTER UPDATE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, content) VALUES('delete', old.rowid, old.content);
    INSERT INTO chunks_fts(rowid, content) VALUES (new.rowid, new.content);
END;

-- ── ANN vector search (sqlite-vec) ────────────────────────────────────────────
-- Each row maps a chunk rowid → its configured-dim embedding (cosine distance).
-- Rows are inserted explicitly via upsert_chunk_embedding(); not every chunk
-- has a vector immediately after creation (embeddings are populated async).
CREATE VIRTUAL TABLE IF NOT EXISTS chunks_vec USING vec0(
    embedding float[{embedding_dimensions}] distance_metric=cosine
);

-- Keep chunks_vec clean when a chunk is hard-deleted (via cascade or directly).
CREATE TRIGGER IF NOT EXISTS chunks_vec_ad AFTER DELETE ON chunks BEGIN
    DELETE FROM chunks_vec WHERE rowid = old.rowid;
END;

-- ── UI layout positions ────────────────────────────────────────────────────────
-- Persists node canvas positions from the graph view UI.
-- ON DELETE CASCADE keeps this table clean when nodes are removed.
CREATE TABLE IF NOT EXISTS node_positions (
    node_id        TEXT PRIMARY KEY REFERENCES nodes(id) ON DELETE CASCADE,
    x              REAL NOT NULL,
    y              REAL NOT NULL,
    layout_version INTEGER NOT NULL DEFAULT 1
);

-- ── High-quality ANN vector search (sqlite-vec) ─────────────────────────────
-- Configured high-quality index for embedding models (e.g. Qwen3-Embedding-8B-GGUF).
-- Populated only when high_quality_embedding is enabled in config.
CREATE VIRTUAL TABLE IF NOT EXISTS chunks_vec_hq USING vec0(
    embedding float[{high_quality_embedding_dimensions}] distance_metric=cosine
);

CREATE TRIGGER IF NOT EXISTS chunks_vec_hq_ad AFTER DELETE ON chunks BEGIN
    DELETE FROM chunks_vec_hq WHERE rowid = old.rowid;
END;

-- ── Embedding schema metadata ─────────────────────────────────────────────────
-- Records the dimensionality baked into each vec0 virtual table at creation
-- time.  On open, KnowledgeGraphStorage compares these stored values against
-- the configured dimensions and returns EmbeddingDimensionMismatch if they
-- diverge — making a model-change failure loud rather than silently corrupt.
CREATE TABLE IF NOT EXISTS schema_metadata (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

INSERT INTO schema_metadata (key, value) VALUES
    ('chunks_vec_dims', '{embedding_dimensions}'),
    ('chunks_vec_hq_dims', '{high_quality_embedding_dimensions}');
