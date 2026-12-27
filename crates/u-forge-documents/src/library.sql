CREATE TABLE editions (
    revision TEXT PRIMARY KEY,
    document_id TEXT NOT NULL,
    title TEXT NOT NULL,
    pdf BLOB NOT NULL
) STRICT;
