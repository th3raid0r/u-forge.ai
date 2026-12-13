# Offline graph checkpoint · format 1

A checkpoint protects one committed campaign graph, not an application profile.
It is a recovery input, **not** a working directory. Use a fresh, private local
path for each checkpoint and each restored world. Never open a checkpoint in the
desktop, overwrite an existing world, or use a JSONL export or a copy of the
live `knowledge.db` as a backup. A committed edit can still be in the WAL.

## Before a persisted change

1. Use a checkout that supports the **current** storage format, before the
   proposed change. Run `make test-graph-checkpoint` with cached Cargo
   dependencies. This exercises only temporary worlds. Stop editing and save
   pending changes before choosing a recovery point.
2. Set `WORLD` to the directory containing `knowledge.db`. Set `SAVE` and
   `COPY` to two different **nonexistent** paths with existing parents outside
   the source. Use a private local filesystem with space for two graph copies.
   Run from the repository root:

   ```bash
   make graph-checkpoint ACTION=backup SOURCE_DIR="$WORLD" DEST_DIR="$SAVE"
   make graph-checkpoint ACTION=restore SOURCE_DIR="$SAVE" DEST_DIR="$COPY"
   ```

3. Require success from both commands. Keep the two files in `$SAVE` together
   and unmodified, with nothing else in that directory. Record the source build,
   digest, widths, and the results of the drill before proceeding. Restore
   checks the manifest, SQLite integrity and foreign keys, opens the staged copy
   with the recorded widths and exercises the graph and FTS APIs. It does not
   change desktop settings. For application-level validation use `$COPY` as
   `[storage].db_path` and **both** printed widths in an isolated test profile.
   Confirm a known authored phrase finds the expected object, not just its name.
4. Try the change only on a disposable copy. Keep the original and checkpoint
   as rollback points. On failure, use the original checkout to restore into
   another fresh directory; do not run an older binary against an upgraded
   world. There is no in-place restore or automatic profile switch.

## Recovery contract

- SQLite's [online backup API](https://www.sqlite.org/backup.html) reads the
  existing graph through a separate read-only connection. The resulting
  `snapshot.sqlite` is self-contained. SQLite incorporates committed WAL
  frames; `knowledge.db-wal`, `knowledge.db-shm` and rollback journals are not
  individual backup files. As for any SQLite WAL reader, the source may need
  writable coordination files: SQLite can create an empty WAL and shared-memory
  index or update reader locks. The tool never requests a source checkpoint,
  edits graph rows, or removes live journals. Restore reads only `$SAVE`.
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
  retry with a new path. No automatic cutover, retention or repair. The
  staged copy passes through the ordinary graph opener, including its
  [ordered graph migrations](../ARCHITECTURE.md#opening-and-upgrading-a-world).
  Use the **old** build for the pre-change recovery drill and rollback;
  the checkpoint manifest version is independent of SQLite `user_version`.

## Tested boundary

Format 1 was exercised on x86_64 Linux with the pre-migration u-forge-core
0.1.1 graph schema (`f2cf056`), rusqlite 0.40.2, bundled SQLite 3.53.2 and
sqlite-vec 0.1.9. The disposable drill checks duplicate names and UUIDs, typed
fields, schema definitions, directed weighted edges with metadata, authored
chunks, positions, a pending import ticket, both vector lanes with synthetic
inputs and FTS hits by chunk and owner ID. One edit exists only in the WAL;
a later commit during a different snapshot is excluded. Interruption is
injected between real SQLite backup steps in both directions.

The migration fixture additionally restores an unversioned `35eac3e` graph
with WAL-only notes, sparse chunk rowids, both vector lanes and a pending
ticket. It checks that only the copy upgrades, exercises `VACUUM` on that
copy, then reopens and retries the ticket without a server.

The drill does not qualify power-loss behavior, network filesystems, future
storage versions, semantic model compatibility or application-wide consistency.
Stop concurrent access to checkpoint and output directories. Treat all copies
as sensitive campaign data. The digest detects accidental changes, not
malicious replacement; only restore trusted local checkpoints.
