# Offline graph checkpoint · format 1

A checkpoint protects one committed campaign graph, not an application profile.
It is a recovery input, **not** a working directory. Use a fresh, private local
path for each checkpoint and each restored world. Never open a checkpoint in the
desktop, overwrite an existing world, or use a JSONL export or a copy of the
live `knowledge.db` as a backup. A committed edit can still be in the WAL.

## Before a persisted change

1. Use **this checkout** for the entire drill, before opening the world with
   the new app. The released v0.1.1 app did not ship the checkpoint tool.
   Run `make test-graph-checkpoint` with cached Cargo dependencies. This
   exercises only temporary worlds. Save edits and stop writers first.
2. Set `WORLD` to the directory containing `knowledge.db`. Set `SAVE` and
   `COPY` to two different **nonexistent** paths with existing parents outside
   the source. Use a private local filesystem with space for the checkpoint,
   upgraded copy and rollback copy.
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
   `[storage].db_path` in an isolated test profile. Widths are read from the database.
   Confirm a known authored phrase finds the expected object, not just its name.
4. `restore` upgrades **only the staged copy**. Open it twice with the new
   build. Keep the original and sealed checkpoint intact. To rehearse rollback,
   set `ROLLBACK` to another nonexistent path outside the source, checkpoint
   and upgraded copy, then run:

   ```bash
   make graph-checkpoint ACTION=restore-original SOURCE_DIR="$SAVE" DEST_DIR="$ROLLBACK"
   ```

   This validates and restores the **checkpoint's own schema** without running
   the migrating opener. Open `$ROLLBACK` with the source build and recorded
   widths. Use a **pre-upgrade** checkpoint: this is not a downgrade and will
   not undo changes in a newer snapshot. Never point older code at `$COPY`.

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
  SHA-256 and records the two stored table widths,
  `embedding_dimensions` and `high_quality_embedding_dimensions`, from that
  snapshot's `schema_metadata`. The restored directory supplies `db_path`.
  Never infer widths from current defaults, model names or the operator profile.
- `nodes`, `edges`, `schemas`, `chunks`, `node_positions` and `schema_metadata`
  are preserved together, including identities, authored text, relationship
  direction, weight and metadata, and saved canvas positions. Pending import
  work (`pending_import_index`) is copied when present. For released v0.1.1,
  the manifest records `"pending_work": []`; upgrade creates the journal
  empty. No tickets are inferred. FTS5 (`chunks_fts`)
  and both derived vector indexes (`chunks_vec`, `chunks_vec_hq`) travel with
  their rowids; none is rebuilt. Keyword search needs no model. Copied vectors
  do not waive embedding-space checks or establish index freshness.
- No optional sidecars are included. `chat_history.db` and its SQLite journals,
  and the dock layout `workspace-ui.json`, have independent writers and no
  common snapshot boundary. Back them up separately with their writers stopped
  if needed. The graph preserves committed Assistant receipts and the world
  ID, but Retry buttons and their original turn bindings live in chat history.
  Do not pair a newer history with a rolled-back graph: receipts from after
  that checkpoint are absent. Unsaved drafts, import files and diagnostics, profile settings,
  credentials, model artifacts and caches are outside this contract.
- Restore only a complete checkpoint into a **new** world directory. Reject a
  missing or unsupported manifest, a changed image or inconsistent settings.
  Publish `knowledge.db` only after validation. Discard interrupted output;
  retry with a new path. No automatic cutover, retention or repair.
- Backup and both restore modes check the [same catalogs as the graph
  opener](../ARCHITECTURE.md#opening-and-upgrading-a-world): exact v0.1.1
  (`31acc767`) and `35eac3e` at SQLite `user_version=0`, versions 2–4,
  or current version 5. Versions 3 onward also seal `mutation_receipts` as
  authoritative retry evidence. Version 4 adds endpoint selectors to edges.
  Version 5 adds node visibility overrides, empty on upgrade.
  Restore upgrades older edges as whole-node links; restore-original keeps
  the original schema and version.
  Missing widths, other partial schemas, version 1 and newer formats fail
  closed. Both restore modes verify the digest, declared journal, widths,
  SQLite integrity and foreign keys. Only `restore` runs the graph opener
  and graph/FTS smoke test. Manifest version 1 is independent of SQLite
  `user_version`.

## Tested boundary

Format 1 was first exercised on x86_64 Linux with a pre-migration development
schema (`f2cf056`), rusqlite 0.40.2, bundled SQLite 3.53.2 and
sqlite-vec 0.1.9. The disposable drill checks duplicate names and UUIDs, typed
fields, schema definitions, directed weighted edges with metadata, parallel
embedded endpoints resolved through the restored schema, authored chunks,
positions, a pending import ticket, both vector lanes with synthetic
inputs and FTS hits by chunk and owner ID. One edit exists only in the WAL;
a later commit during a different snapshot is excluded. Interruption is
injected between real SQLite backup steps in both directions.

The [release fixture](../crates/u-forge-core/tests/fixtures/v0.1.1.sql)
uses v0.1.1's DDL, widths and legacy provider fingerprints. Its WAL-only
chunks retain UUIDs, rowids, FTS matches and both lanes' vector bytes across
upgrade and two reopens. Legacy fingerprints do not authorize semantic
search. A separate rollback copy retains version zero without a journal.

The development fixture additionally restores a `35eac3e` graph at versions 0, 2 and 3
with WAL-only notes, sparse chunk rowids, both vector lanes and a pending
ticket. It checks that only the copy upgrades, exercises `VACUUM` on that
copy, then reopens and retries the ticket without a server.

The drill does not qualify power-loss behavior, network filesystems, future
storage versions, semantic model compatibility or application-wide consistency.
Stop concurrent access to checkpoint and output directories. Treat all copies
as sensitive campaign data. The digest detects accidental changes, not
malicious replacement; only restore trusted local checkpoints.
