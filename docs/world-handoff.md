# Hand a world to another GM

Use **world handoff** for a playable copy of a committed Sine Nomine campaign.
It preserves distinct identities even when both assets are named *Witness*.
It includes private facts. **Do not send this to players as a redacted view.**
Use [checkpoints](graph-checkpoint.md) for recovery and [ontology packages](ontology-packages.md)
for rules without facts. Desktop **Import Data** is a different reader.

## Try the included universe

[**Eel Gate**](../defaults/example_data/eel-gate/) is a complete v1 handoff: 16 nodes, 31
relationships, eight definitions and their icons. Copy the whole directory.
New desktop profiles select its `ontology/` directory and `manifest.json` by
default. Create World verifies the pinned example and saves the rules, icons
and facts together. Clear the initial data field to use just the rules. Existing
profiles keep their own settings and worlds. The desktop stores a definition
snapshot, not an authoring workspace. Use MCP for portable import and re-export;
do not feed the two streams separately to **Import Data**.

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
{"sha256":"a1e6c81f5c83bdad421e9d6d325ffdf6a99127cc7631e2750d26e2d7405518ad"}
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

Start the server with **an existing package-backed workspace** and an unused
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

The four example files are normative. A directory wins over a single JSON
document and portable SQLite for [inspection, diffs and streaming](drafts/sine-nomine/proposal/handoff-comparison.md).
There is **no archive layer**. Neither extraction nor network resolution is
part of the reader. The ontology stays at version 1. The writer emits format
**1** unchanged for worlds without local visibility choices. If any node has
a choice, it emits format **2** with `property-visibility` appended to
`requires`. Only nodes with choices carry `visibility_overrides`, a nonempty
map from declared top-level property names to `public` or `private`, beside
`properties`. The reader checks this exact pairing of records, version and
features. Older readers reject the world rather than losing the choices.
These are closed profiles: reject unknown versions, features, extra or missing
fields and files. A changed contract needs a new version, not silent defaults.

| Source | Portable representation |
|---|---|
| Active ontology | [Exact initial release](../defaults/example_data/eel-gate/ontology/sine-nomine.v1.ontology.json), including assets, under `ontology/`. The chain has one entry. Require the package marker and equal compiled definitions in the sole `imported_schemas` namespace. Reject loose schemas, other packages and extra namespaces. |
| [Nodes](../defaults/example_data/eel-gate/nodes.jsonl) | `id` (lowercase hyphenated UUID), `object_type`, `name`, `schema_name` (explicit namespace or null for unbound), `properties`, `created_at`, `updated_at`. No second name in properties. No matching by type or display name. |
| Properties | Native schema-validated JSON. Keep array order, absent fields, zero, false, nested keys, retirement and fictional coordinates. No coercion, defaults or flattening. Preserve rules, exceptions, calendars, events and authored history as ordinary nodes. No inferred history. |
| [Edges](../defaults/example_data/eel-gate/edges.jsonl) | `from`, optional `from_anchor`, `edge_type`, `to`, optional `to_anchor` form the entire directed key. Also preserve finite f32 `weight` (zero must be positive; SQLite can lose the sign), string map `metadata` and `created_at`. Only edges express relationships; the proposal declares no property projections. |
| [Selectors](edge-anchor-design.md) | Omit for plain owners. Otherwise `{"collection":"objectives","key":"toll"}` selects one declared, owner-local item, never an index. A retained link may address a retired item. Enforce exact endpoint pairs and outgoing cardinality. |
| Local only | Fresh workspace ID, rule revision and empty retry ledger. No source authority, physical rows, canvas layout, indexes, vectors, UI state, chats, credentials, local configuration, binaries, attachments or implicit document/PDF copies. Authored text and citations are not scrubbed. |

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
- Verify the supplied manifest hash and pinned package bytes, decode and
  re-encode strictly, and reconstruct the entire manifest. Reject noncanonical
  bytes, duplicate keys or identities, missing LF, bad digests or counts.
  Validate bindings, facts, metadata and both endpoints against installed
  rules before accepting the staged world.
- Build beside the destination in an owner-only directory (0700).
  Keep the absolute workspace path short enough for SQLite (under 512 bytes
  including `/knowledge.db-journal`). For import, close and reopen SQLite
  and compare every typed node and edge. Publish once by Linux no-replace
  rename under the cancellation permit. Fail closed without that primitive.
  Existing paths (even empty directories) are never replaced. A process crash
  before rename can leave a private `.handoff-*` directory; inspect before
  cleanup. This is atomic visibility, not a power-loss backup guarantee.
- A desktop adapter can use the same [core API](../crates/u-forge-core/src/graph/handoff.rs)
  with a host file chooser and a new workspace. Do not route this through
  desktop JSONL, project the canvas, or expose arbitrary paths to an agent.

Run `make test-handoff` offline. The [stdio tests](../crates/u-forge-author/tests/stdio/handoff.rs)
author both an ambiguous and an enriched hearing, remove the original,
import, reopen, check the answers and compare the re-export byte for byte.
A schema-valid shell swap must fail the story check, not generic validation.
