# Offline graph checkpoint · format 1

A checkpoint protects one committed campaign graph, not an application profile.
It is a recovery input, **not** a working directory. Use a fresh, private local
path for each checkpoint and each restored world. Never open a checkpoint in the
desktop, overwrite an existing world, or use a JSONL export or a copy of the
live `knowledge.db` as a backup. A committed edit can still be in the WAL.

## Recovery contract

- SQLite's [online backup API](https://www.sqlite.org/backup.html) reads the
  existing graph through a separate read-only connection. The resulting
  `snapshot.sqlite` is self-contained. SQLite incorporates committed WAL
  frames; `knowledge.db-wal`, `knowledge.db-shm` and rollback journals are not
  individual backup files. Stop editing for a predictable recovery point.
- `manifest.json` is the completion marker. Version 1 binds the snapshot by
  SHA-256 and records the two required `[storage]` values,
  `embedding_dimensions` and `high_quality_embedding_dimensions`, from that
  snapshot's `schema_metadata`. The restored directory supplies `db_path`.
  Never infer widths from current defaults, model names or the operator profile.
- `nodes`, `edges`, `schemas`, `chunks`, `node_positions` and `schema_metadata`
  are preserved together, including identities, authored text, relationship
  direction, weight and metadata, and saved canvas positions. Pending import
  work (`pending_import_index`) is copied too. FTS5 (`chunks_fts`)
  and both derived vector indexes (`chunks_vec`, `chunks_vec_hq`) travel with
  their rowids; none is rebuilt. Keyword search needs no model. Copied vectors
  do not waive embedding-space checks or establish index freshness.
- No optional sidecars are included. `chat_history.db` and its SQLite journals,
  and the dock layout `workspace-ui.json`, have independent writers and no
  common snapshot boundary. Back them up separately with their writers stopped
  if needed. Unsaved drafts, import files and diagnostics, profile settings,
  credentials, model artifacts and caches are outside this contract.
- Restore only a complete checkpoint into a **new** world directory. Reject a
  missing or unsupported manifest, a changed image or inconsistent settings.
  Publish `knowledge.db` only after validation. Discard interrupted output;
  retry with a new path. No automatic cutover, migration, retention or repair.

Treat both directories as sensitive campaign data. The digest detects accidental
changes, not malicious replacement; only restore trusted local checkpoints.
