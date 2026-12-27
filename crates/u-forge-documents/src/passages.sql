ALTER TABLE editions ADD COLUMN state TEXT NOT NULL DEFAULT 'current'
    CHECK (state IN ('current', 'pending', 'historical'));
ALTER TABLE editions ADD COLUMN coverage TEXT;
CREATE UNIQUE INDEX one_edition_per_role ON editions(document_id, state)
    WHERE state != 'historical';

CREATE TABLE passages (
    id INTEGER PRIMARY KEY,
    revision TEXT NOT NULL REFERENCES editions(revision),
    item_ref TEXT NOT NULL,
    grid_row INTEGER NOT NULL, -- -1 for prose, including lists and checkboxes
    evidence TEXT NOT NULL,
    UNIQUE (revision, item_ref, grid_row)
) STRICT;
