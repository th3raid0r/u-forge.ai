-- Install on every graph connection after migration. TEMP keeps this writer
-- policy out of the persisted layout; the tickets themselves are durable.
CREATE TEMP TRIGGER project_insert AFTER INSERT ON main.nodes BEGIN
    INSERT INTO pending_import_index VALUES (NEW.id, randomblob(16))
    ON CONFLICT(object_id) DO UPDATE SET ticket = excluded.ticket;
END;

CREATE TEMP TRIGGER project_update AFTER UPDATE ON main.nodes BEGIN
    INSERT INTO pending_import_index VALUES (NEW.id, randomblob(16))
    ON CONFLICT(object_id) DO UPDATE SET ticket = excluded.ticket;
END;

-- Edge evidence renders endpoint names, not their other properties.
CREATE TEMP TRIGGER project_neighbors AFTER UPDATE OF name ON main.nodes
WHEN NEW.name <> OLD.name BEGIN
    INSERT INTO pending_import_index
    SELECT CASE WHEN source_id = NEW.id THEN target_id ELSE source_id END, randomblob(16)
    FROM edges WHERE source_id = NEW.id OR target_id = NEW.id
    ON CONFLICT(object_id) DO UPDATE SET ticket = excluded.ticket;
END;

-- All edge puts use INSERT OR REPLACE on the immutable endpoint/type key.
CREATE TEMP TRIGGER project_link AFTER INSERT ON main.edges BEGIN
    INSERT INTO pending_import_index VALUES
        (NEW.source_id, randomblob(16)), (NEW.target_id, randomblob(16))
    ON CONFLICT(object_id) DO UPDATE SET ticket = excluded.ticket;
END;

-- Also fires on cascading deletion. Do not resurrect the removed endpoint.
CREATE TEMP TRIGGER project_unlink AFTER DELETE ON main.edges BEGIN
    INSERT INTO pending_import_index
    SELECT id, randomblob(16) FROM nodes WHERE id IN (OLD.source_id, OLD.target_id)
    ON CONFLICT(object_id) DO UPDATE SET ticket = excluded.ticket;
END;

-- Public upserts preserve rowid, so the delete triggers won't run.
CREATE TEMP TRIGGER invalidate_vectors AFTER UPDATE OF content ON main.chunks
WHEN NEW.content <> OLD.content BEGIN
    DELETE FROM chunks_vec WHERE rowid = OLD.rowid;
    DELETE FROM chunks_vec_hq WHERE rowid = OLD.rowid;
END;
