# Offline graph checkpoint · format 1

A checkpoint protects one committed campaign graph, not an application profile.
It is a recovery input, **not** a working directory. Use a fresh, private local
path for each checkpoint and each restored universe. Never open a checkpoint in the
desktop, overwrite an existing universe, or use a JSONL export or a copy of the
live `knowledge.db` as a backup. A committed edit can still be in the WAL.

## Before a persisted change

1. Use **this checkout** for the entire drill, before opening the universe with
   the new app. The released v0.1.1 app did not ship the checkpoint tool.
   Run `make test-graph-checkpoint` with cached Cargo dependencies. This
   exercises only temporary universes. Save edits and stop writers first.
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

SQLite backup reads a consistent snapshot including committed WAL frames.
The source connection is read-only but may need writable WAL coordination
files. Stop writers; exclude concurrent access to the output. Keep
`snapshot.sqlite` with its completion marker, `manifest.json`. Format 1
binds the image digest, pending work and both vector widths. Use only
trusted local copies: the digest detects changes, not malicious replacement.

Both restore modes verify the image, manifest, [catalog](../ARCHITECTURE.md#opening-and-upgrading-a-universe),
widths, pending journal, integrity and foreign keys before publication. They
preserve IDs, bindings, receipts where present, facts, chunks, layout positions,
FTS and vector rowids. Neither rebuilds indexes nor certifies model compatibility.
Only `restore` runs the migrating graph opener. Discard incomplete output and
retry at a new path. There is no automatic cutover or power-loss guarantee.

With writers stopped, separately back up `chat_history.db` and its journals,
`workspace-ui.json` and [portraits](../crates/u-forge/src/avatar.rs) in
`<db_path>/workspace-avatars/<ObjectId>.png`. Restore these only with the
matching universe. They have no shared snapshot with the graph. **Don't
pair newer chat history with a rolled-back graph:** Retry bindings are in chat,
but receipts for later commits are missing. Also retain any scratch package
lineage and workspace marker separately. Drafts, source files, profiles,
credentials and model caches are outside the graph.
