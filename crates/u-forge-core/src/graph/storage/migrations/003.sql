-- Receipts outlive their subjects: deletion must not turn a retry into a create.
INSERT INTO schema_metadata (key, value) VALUES ('world_id', lower(hex(randomblob(16))));

CREATE TABLE mutation_receipts (
    request_id TEXT PRIMARY KEY NOT NULL,
    intent_hash BLOB NOT NULL CHECK(length(intent_hash) = 32),
    outcome TEXT NOT NULL
) STRICT;
