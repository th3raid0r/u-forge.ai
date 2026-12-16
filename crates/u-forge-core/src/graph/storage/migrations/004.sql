-- Existing edges link whole nodes. Empty pairs keep those facts unique
-- without relying on SQLite's treatment of NULL in composite keys.
CREATE TABLE edges_new (
    source_id         TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    target_id         TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    edge_type         TEXT NOT NULL,
    weight            REAL NOT NULL DEFAULT 1.0,
    metadata          TEXT NOT NULL DEFAULT '{}',
    created_at        TEXT NOT NULL,
    source_collection TEXT NOT NULL DEFAULT '',
    source_key        TEXT NOT NULL DEFAULT '',
    target_collection TEXT NOT NULL DEFAULT '',
    target_key        TEXT NOT NULL DEFAULT '',
    CHECK ((source_collection = '') = (source_key = '')),
    CHECK ((target_collection = '') = (target_key = '')),
    UNIQUE (source_id, target_id, edge_type, source_collection, source_key, target_collection, target_key)
);

INSERT INTO edges_new (rowid, source_id, target_id, edge_type, weight, metadata, created_at)
SELECT rowid, source_id, target_id, edge_type, weight, metadata, created_at FROM edges;
DROP TABLE edges;
ALTER TABLE edges_new RENAME TO edges;

CREATE INDEX idx_edges_source    ON edges(source_id);
CREATE INDEX idx_edges_target    ON edges(target_id);
