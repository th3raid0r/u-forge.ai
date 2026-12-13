-- FTS5 and both vec0 tables refer to chunks by integer rowid, not UUID.
-- Preserve even sparse identities and make the alias stable under VACUUM.
CREATE TABLE chunks_new (
    rowid       INTEGER PRIMARY KEY,
    id          TEXT NOT NULL UNIQUE,
    object_id   TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    chunk_type  TEXT NOT NULL,
    content     TEXT NOT NULL,
    token_count INTEGER NOT NULL,
    created_at  TEXT NOT NULL,
    projection_slot INTEGER CHECK (projection_slot IS NULL OR
                                   (typeof(projection_slot) = 'integer' AND projection_slot >= 0)),
    UNIQUE (object_id, projection_slot)
);

-- NULL is unowned, including every legacy kind and even exact text matches.
-- Copy before installing triggers. DROP TABLE removes the old triggers before
-- its implicit delete; the external FTS and vector indexes stay in place.
INSERT INTO chunks_new (rowid, id, object_id, chunk_type, content, token_count, created_at)
SELECT rowid, id, object_id, chunk_type, content, token_count, created_at FROM chunks;
DROP TABLE chunks;
ALTER TABLE chunks_new RENAME TO chunks;

CREATE INDEX idx_chunks_object   ON chunks(object_id);

CREATE TRIGGER chunks_ai AFTER INSERT ON chunks BEGIN
    INSERT INTO chunks_fts(rowid, content) VALUES (new.rowid, new.content);
END;
CREATE TRIGGER chunks_ad AFTER DELETE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, content) VALUES('delete', old.rowid, old.content);
END;
CREATE TRIGGER chunks_au AFTER UPDATE ON chunks BEGIN
    INSERT INTO chunks_fts(chunks_fts, rowid, content) VALUES('delete', old.rowid, old.content);
    INSERT INTO chunks_fts(rowid, content) VALUES (new.rowid, new.content);
END;

CREATE TRIGGER chunks_vec_ad AFTER DELETE ON chunks BEGIN
    DELETE FROM chunks_vec WHERE rowid = old.rowid;
END;

CREATE TRIGGER chunks_vec_hq_ad AFTER DELETE ON chunks BEGIN
    DELETE FROM chunks_vec_hq WHERE rowid = old.rowid;
END;
