# Hand a world to another GM

Use **world handoff** for a playable copy of a committed campaign using
u-forge-default-v1. It preserves distinct identities even when both assets
are named *Witness*.
It includes private facts. **Do not send this to players as a redacted view.**
Use [checkpoints](graph-checkpoint.md) for recovery and [ontology packages](ontology-packages.md)
for rules without facts. Desktop **Import Data** is a different reader.

## Export and import in the desktop

1. In a world using the bundled u-forge-default-v1 rules, choose **File → Export World…**.
   Pick an existing folder. The desktop creates a new `world_…` directory there
   containing `manifest.json`, both fact streams, and the ontology with its icons.
   Keep the directory together and export beside it, not into it. Only saved
   edits are included.
2. Start the desktop with a fresh profile. On the same machine, use separate
   `XDG_CONFIG_HOME` and `XDG_DATA_HOME` directories as in the
   [Linux launch example](../README.md#run-on-linux) to leave the original intact.
   Choose **Import Schema/World → Import World Handoff…**, select the export’s
   `manifest.json`, then choose **Import World → Open world**. The rules and
   facts load together, without a separate schema selection. This is not a merge.

Desktop and MCP use the same handoff format and require u-forge-default-v1.
Handoffs made before the ontology rename use a different package identity and
require a matching earlier build. Existing world databases and previously
seeded copies of Eel Gate are not rewritten. For custom rules, use
[a graph checkpoint](graph-checkpoint.md). **Export Data** remains the separate
JSONL exchange; it cannot export anchored links or relationship metadata.
Choose a handoff you trust: the desktop checks file hashes against the selected
manifest, but those hashes do not identify the sender.

## Try Asterion Station or Eel Gate

**Demo World** opens [Asterion Station](../defaults/example_data/asterion/), a
15-item campaign with 36 relationships. The station's air is running out,
and Bren Kada has heard only part of what Rhea Olos knows. **Demo World**
verifies the pinned handoff and saves the rules, icons, and facts together.
Choose **Empty World** to start with just the rules. Existing worlds do not change.

[**Eel Gate**](../defaults/example_data/eel-gate/) remains available for the
[walkthroughs](../README.md#start-a-world). Select `manifest.json` from the
whole directory, not a standalone download. The desktop also seeds the Eel Gate
folder under `$XDG_DATA_HOME/u-forge/defaults/example_data/` (by default,
`~/.local/share/u-forge/defaults/example_data/`). Eel Gate has 16 items and 31
relationships. Both worlds use the same eight u-forge-default-v1 definitions
and icons. Do not feed the individual fact streams to **Import Data**.

### Import Eel Gate through MCP

Once built, the Rust server needs neither this checkout nor a model to import it.

On Linux, build with `UFORGE_SKIP_EMBEDDED_LEMONADE=1 make author-mcp`.
Use the printed executable as your stdio MCP command. For its arguments,
choose an unused workspace path under an existing parent and the example's
absolute directory:

```text
--create-workspace /home/gm/worlds/first --import-world /path/to/defaults/example_data/eel-gate
```

Call **`import_world`** with:

```json
{"sha256":"b4a65412cadddd1b5aa28b6e809d72288b36b5c2b2beab86e6ab89a1bf4a4b68"}
```

This pins [manifest.json](../defaults/example_data/eel-gate/manifest.json), **not** the
ontology alone. Check the returned counts, package and new revision. Call
`find` with `{"name":"Witness"}`. Follow `current_recording` to the
write, then `involves` (role: operator) and `derived_from`. Siv recorded
the old pledge on ochre 18; Orra recorded the ruling on cobalt 17. The
current carriers are the other way round. Ask about the two completions on
Siv, the one promise heard at Eel Gate in the Iron Years, or why a skipped
fiddler says nothing about the eel seller.

The same connection now serves this world. Reconnect with `--workspace
/home/gm/worlds/first` thereafter. Use [refresh_search](scratch-authoring.md#search-a-scratch-world)
to build search data; ID lookups and graph traversal work immediately.

## Send a campaign

Start the server with **a workspace with the exact u-forge-default-v1 package** and an unused
output path outside it:

```text
--workspace /home/gm/worlds/first --export-world /home/gm/outgoing/session-1
```

Call **`export_world`** with `{}`. Send the directory and communicate the
returned `sha256` over a trusted channel. It equals the lowercase hex from
`sha256sum manifest.json` in that directory. Anyone who can change the files
can also recompute their hashes. Verify the sender separately.

Neither tool is enabled by default. No tool argument selects a file, changes
permissions or allows overwriting. Import replaces the blank creation tools,
not an existing world. Check `status` if the import reply was lost. For a lost
export reply inspect the published directory and manifest; choose a different
new destination for a new export. Never retry by deleting an existing path.

## Format: u-forge.world 1 and 2

The [four example files](../defaults/example_data/eel-gate/) keep records
individually inspectable and diffable without coupling readers to SQLite.
`make compare-handoff` compares containers, not the reader's peak memory.
The ontology stays at version 1. The writer emits format
**1** for worlds without local visibility choices. If any node has
a choice, it emits format **2** with `property-visibility` appended to
`requires`. Only nodes with choices carry `visibility_overrides`, a nonempty
map from declared top-level property names to `public` or `private`, beside
`properties`. The reader checks this exact pairing of records, version and
features. Older readers reject the world rather than losing the choices.
These are closed profiles: reject unknown versions, features, extra or missing
fields and files. A changed contract needs a new version, not silent defaults.

Both exporters require the exact [initial release](../defaults/example_data/eel-gate/ontology/)
and matching definitions in the sole `imported_schemas` namespace. MCP verifies
its installed package marker; the desktop matches the definition snapshot
including its icons. Preserve node UUIDs, names, explicit or null
bindings, typed properties, timestamps, and every [directed key](../ARCHITECTURE.md#editing-facts),
including retired selectors, string metadata and finite f32 weights (reject
negative zero). No coercion, inferred history or name matching.

MCP import creates a new workspace identity, revision and empty retry ledger.
In the desktop, the fresh profile supplies the destination identity. Neither
reader imports physical rows, layout, derived indexes, chats, attachments,
credentials or configuration. Authored text and citations remain intact.

Sort nodes by UUID bytes. Sort edges lexicographically by the five key
components above; absent selector first, then collection and key. Strings
compare by UTF-8 bytes. Use the Rust [wire codec](../crates/u-forge-core/src/graph/handoff/wire.rs):
compact UTF-8 JSON via `serde_json::to_value`, recursively sorted object
keys, unmodified arrays, one LF per record, UTC chrono timestamps (`Z`).
An empty stream has zero bytes. The manifest is one such record with counts,
fixed required features, namespace, package identity and byte lengths and
SHA-256 of **each complete file** other than itself. The ontology keeps its
own canonical pretty encoding. No volatile envelope fields or source token.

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
- MCP import and **Demo World** verify an independently supplied manifest hash.
  All handoff readers check the pinned package bytes, decode and re-encode
  strictly, and reconstruct the entire manifest. Reject noncanonical
  bytes, duplicate keys or identities, missing LF, bad digests or counts.
  Validate bindings, facts, metadata and both endpoints against installed
  rules before accepting the staged world.
- Desktop import checks for a blank graph and an empty write-retry ledger under
  the writer reservation, then commits definitions and facts together. Clearing
  a campaign does not discard its receipts; use a fresh profile for a handoff.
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
