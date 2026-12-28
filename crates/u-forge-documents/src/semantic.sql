-- A single Standard embedding space per indexed edition. An edition's
-- vectors and binding are published together, independently of Words.
CREATE TABLE semantic_editions (
    revision TEXT PRIMARY KEY REFERENCES editions(revision),
    space TEXT NOT NULL
) STRICT;
CREATE TABLE passage_vectors (
    passage_id INTEGER PRIMARY KEY REFERENCES passages(id) ON DELETE CASCADE,
    embedding BLOB NOT NULL
) STRICT;

-- A retry republishes coverage and passages even if row IDs are reused.
-- Retiring an edition keeps the cited passages, but not their vectors.
CREATE TRIGGER invalidate_semantic AFTER UPDATE OF coverage, state ON editions
BEGIN
    DELETE FROM passage_vectors WHERE passage_id IN
        (SELECT id FROM passages WHERE revision = OLD.revision);
    DELETE FROM semantic_editions WHERE revision = OLD.revision;
END;
