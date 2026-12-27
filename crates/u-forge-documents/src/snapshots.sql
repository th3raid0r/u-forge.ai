-- Keep SQLite's overflow chains off the metadata and FTS publication paths.
CREATE TABLE snapshots (
    revision TEXT PRIMARY KEY REFERENCES editions(revision),
    pdf BLOB NOT NULL
) STRICT;
INSERT INTO snapshots (revision, pdf) SELECT revision, pdf FROM editions;
ALTER TABLE editions DROP COLUMN pdf;
