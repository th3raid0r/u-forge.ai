# Hand a universe to another GM

Use **universe handoff** for a playable copy of a committed campaign.
It preserves distinct identities even when items share a
display name. It includes private facts. **Do not send this to players as a redacted view.**
Use [checkpoints](graph-checkpoint.md) for recovery and [ontology packages](ontology-packages.md)
for rules without facts. Desktop **Import Data** is a different reader.

## Export and import in the desktop

1. Choose **File → Export Universe…**.
   Pick an existing folder and choose **Export Universe**. The desktop creates
   a new `world_…` directory there
   containing `manifest.json`, both fact streams, and the ontology with its icons.
   Keep the directory together and export beside it, not into it. Only saved
   edits are included.
2. Relaunch the desktop. Import creates a separate universe, even in the same
   profile. To resume the original instead, select it under **Saved universes**.
   Choose **Import Schema/Universe → Import Universe Handoff…**, select the export’s
   `manifest.json`, then choose **Import Universe → Open universe**. The rules and
   facts load together, without a separate schema selection. This is not a merge.

## Edit a copy

Open a copy of an export in a text editor. Change an NPC's role in
`nodes.jsonl`, or add an optional field to the Actor definition in
[`ontology/schema.json`](../defaults/example_data/asterion/ontology/schema.json).
Save and import the copy. No checksums, counts, version bump or earlier
schema are needed. Keep one JSON object per line in the fact files.
The manifest lists the files, not their contents.

To change only the rules of an existing universe, use **File → Import Schema**
and choose the `ontology` directory or enter the path to `schema.json`.
Review and apply the changes. Editing a file doesn't change an open universe.
If a change would invalidate a saved fact, the preview identifies the conflict.

## Try Asterion Station

**Demo Universe** opens [Asterion Station](../defaults/example_data/asterion/), a
15-item campaign with 36 relationships. The station's air is running out,
and Bren Kada has heard only part of what Rhea Olos knows. **Demo Universe**
saves the rules, icons, and facts together.
Choose **Empty Universe** to start with just the rules. Existing universes do not change.

To try the handoff workflow, select `manifest.json` from the complete
Asterion directory. The desktop seeds a copy under
`$XDG_DATA_HOME/u-forge/defaults/example_data/asterion/`. Keep the bundle
together; don't feed its individual fact streams to **Import Data**.

### Import Asterion through MCP

Once built, the Rust server needs neither this checkout nor a model to import it.

On Linux, build with `UFORGE_SKIP_EMBEDDED_LEMONADE=1 make author-mcp`.
Use the printed executable as your stdio MCP command. For its arguments,
choose an unused workspace path under an existing parent and the example's
absolute directory:

```text
--create-workspace /home/gm/worlds/first --import-world /path/to/defaults/example_data/asterion
```

Call **`import_world`** with `{}`. Check the returned counts, package and new revision.
Call `find` with `{"name":"Union Office Listening Device"}`. Follow `owned_by`
to Meridian Extraction Holdings and `carried_by` to Nix Copperwake. Then
check the `shared_with` edge from Rhea Olos to Bren Kada: her warning did
not include the device's ownership or origin.

The same connection now serves this universe. Reconnect with `--workspace
/home/gm/worlds/first` thereafter. Use [refresh_search](scratch-authoring.md#search-a-scratch-universe)
to build search data; ID lookups and graph traversal work immediately.

## Send a campaign

Start the server with the workspace and an unused
output path outside it:

```text
--workspace /home/gm/worlds/first --export-world /home/gm/outgoing/session-1
```

Call **`export_world`** with `{}`. Send the entire directory. If you want
to verify a transfer, checksum the archive you send, not the manifest.

Neither tool is enabled by default. No tool argument selects a file, changes
permissions or allows overwriting. Import replaces the blank creation tools,
not an existing universe. Check `status` if the import reply was lost. For a lost
export reply inspect the published directory and manifest; choose a different
new destination for a new export. Never retry by deleting an existing path.

## Format: u-forge.world 3

The [manifest](../defaults/example_data/asterion/manifest.json) lists
`ontology/schema.json`, `nodes.jsonl` and `edges.jsonl`. Its format version
is independent of the schema version. The schema contains definitions and
icons at the time of export. The reader also accepts original sealed format
1 and 2 exports with their original checks. Re-export to edit them.

The desktop exports saved snapshots and the original default v1 rules.
MCP exports the active release as a snapshot. Neither includes migration
history. Preserve UUIDs, bindings, timestamps, local visibility choices,
[directed keys](../ARCHITECTURE.md#editing-facts), selectors and metadata.

MCP import creates a new workspace identity, revision and empty retry ledger.
In the desktop, the new universe supplies the destination identity. Neither
reader imports physical rows, layout, derived indexes, chats, attachments,
credentials or configuration. Authored text and citations remain intact.

Exports sort nodes by UUID and edges by directed key. Readers accept
reordered records and normal JSON whitespace.

## Validation and publication

- Export checks the persisted schema against the verified view and reads
  both tables in the same SQLite read transaction. Concurrent commits cannot
  split history from current custody. Unsaved drafts are not included.
- Use trusted local parent directories with no concurrent filesystem edits.
  Only the four fixed regular files are accepted, not symlinks. Maximum
  manifest 4 KiB, package and each record 256 KiB, each fact stream 32 MiB
  and 100,000 rows. serde_json's recursion limit applies. The current reader
  buffers bounded streams and typed facts; benchmark streaming figures are
  not its peak memory.
- Validate bindings, facts, metadata and both endpoints against the
  included rules before accepting the staged universe.
- Desktop import checks for a blank graph and an empty write-retry ledger under
  the writer reservation, then commits definitions and facts together. Clearing
  a campaign does not discard its receipts; start a new universe for a handoff.
  Search indexing follows the commit.
- Export and MCP import build beside the destination in an owner-only directory
  (0700). Keep the absolute workspace path short enough for SQLite (under 512 bytes
  including `/knowledge.db-journal`). For import, close and reopen SQLite
  and compare every typed node and edge. Publish once by Linux no-replace
  rename under the cancellation permit. Fail closed without that primitive.
  Existing paths (even empty directories) are never replaced. A process crash
  before rename can leave a private `.handoff-*` directory; inspect before
  cleanup. This is atomic visibility, not a power-loss backup guarantee.

Run `make test-handoff` for an offline import, reopen and byte-for-byte export.
