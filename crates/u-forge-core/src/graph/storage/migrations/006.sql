-- A deletion retires the spelling, even if the same UUID is later imported.
CREATE TABLE citation_handles (
    handle TEXT PRIMARY KEY NOT NULL,
    node_id TEXT UNIQUE REFERENCES nodes(id) ON DELETE SET NULL,
    next_suffix INTEGER NOT NULL DEFAULT 2
) STRICT;
