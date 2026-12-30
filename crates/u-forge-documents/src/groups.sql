CREATE TABLE groups (
    group_id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE
) STRICT;
INSERT INTO groups VALUES (1, 'Ungrouped');

-- Membership follows the document, never a particular revision.
CREATE TABLE documents (
    document_id TEXT PRIMARY KEY,
    group_id INTEGER NOT NULL REFERENCES groups(group_id)
) STRICT;
INSERT INTO documents SELECT DISTINCT document_id, 1 FROM editions;

-- Absent rows use the group default. An explicit false survives reopening.
CREATE TABLE subscriptions (
    world_id TEXT NOT NULL,
    group_id INTEGER NOT NULL REFERENCES groups(group_id),
    subscribed INTEGER NOT NULL,
    PRIMARY KEY (world_id, group_id)
) STRICT;
