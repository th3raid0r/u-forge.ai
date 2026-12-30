ALTER TABLE editions ADD COLUMN format TEXT NOT NULL DEFAULT 'pdf';
ALTER TABLE snapshots RENAME COLUMN pdf TO bytes;

-- The existing PDF projection is unchanged, so its FTS and embedding rows
-- stay valid. Both indexes use these labels for new table passages.
DROP VIEW searchable;
CREATE VIEW searchable AS
SELECT p.id, json_extract(p.evidence, '$.text') AS body,
       (SELECT group_concat(value, ' ')
          FROM json_each(p.evidence, '$.headings')) AS headings,
       (SELECT group_concat(value, ' ')
          FROM json_each(coalesce(
              json_extract(p.evidence, '$.table.header.columns'),
              json_extract(p.evidence, '$.table.header.repeated_first_row')))) AS labels
FROM passages p JOIN editions e USING (revision)
WHERE e.state = 'current';
