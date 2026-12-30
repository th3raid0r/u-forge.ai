-- Keep the full conversion off the catalog and search paths. No backfill:
-- neither the PDF nor the quoted passages reproduce the original export.
CREATE TABLE conversions (
    revision TEXT PRIMARY KEY REFERENCES editions(revision),
    publication TEXT NOT NULL,
    markdown TEXT NOT NULL
) STRICT;
ALTER TABLE passages ADD COLUMN markdown_start INTEGER;
ALTER TABLE passages ADD COLUMN markdown_end INTEGER;
