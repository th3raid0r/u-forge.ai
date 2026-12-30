-- Bind ?1 to the universe UUID (NULL only for global operations), ?2 to
-- the optional book. Re-evaluate membership in each search snapshot.
WITH scoped AS (
    SELECT e.*, d.group_id
    FROM editions e JOIN documents d USING (document_id)
    LEFT JOIN subscriptions s ON s.group_id = d.group_id AND s.world_id = ?1
    WHERE (?1 IS NULL OR coalesce(s.subscribed, d.group_id = 1))
      AND (?2 IS NULL OR e.document_id = ?2)
      AND e.state != 'historical'
)
