-- Never index JSON field names, coordinates, UUIDs or inferred column labels.
CREATE VIEW searchable AS
SELECT p.id, json_extract(p.evidence, '$.text') AS body,
       (SELECT group_concat(value, ' ')
          FROM json_each(p.evidence, '$.headings')) AS headings,
       (SELECT group_concat(value, ' ')
          FROM json_each(p.evidence, '$.table.header.repeated_first_row')) AS labels
FROM passages p JOIN editions e USING (revision)
WHERE e.state = 'current';

CREATE VIRTUAL TABLE words USING fts5(body, headings, labels);
INSERT INTO words(rowid, body, headings, labels) SELECT * FROM searchable;

CREATE TRIGGER index_passage AFTER INSERT ON passages BEGIN
    INSERT INTO words(rowid, body, headings, labels)
        SELECT * FROM searchable WHERE id = NEW.id;
END;
CREATE TRIGGER forget_passage AFTER DELETE ON passages BEGIN
    DELETE FROM words WHERE rowid = OLD.id;
END;
-- A replacement republishes all new passages in the same transaction.
-- Remove retired hits from the corpus itself, not just the returned page.
CREATE TRIGGER retire_words AFTER UPDATE OF state ON editions
WHEN OLD.state = 'current' AND NEW.state != 'current' BEGIN
    DELETE FROM words WHERE rowid IN (SELECT id FROM passages WHERE revision = OLD.revision);
END;
