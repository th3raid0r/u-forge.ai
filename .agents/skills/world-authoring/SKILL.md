---
name: world-authoring
description: Install, configure or verify world_author in Pi for this checkout, build the u-forge MCP server, create a scratch world, look up facts, add people and places, or preview rule changes.
---

# Create or author a scratch world

For “install the MCP server”, “configure MCP” or “make world_author available
only in this project”, [run the setup yourself](references/setup.md). Build
the server, register it in Pi's project-local `.pi/mcp.json` and verify it.
Don't hand the user shell commands or ask for paths or confirmation. Use Pi
regardless of the frontend. Setup alone creates no world.

For a verification-only request or “reloaded”, [check the connection](references/setup.md#check-the-connection)
without reinstalling.

For a fresh world, [design a new ontology and initialize an empty world](references/setup.md#create-a-scratch-world).
Start from the user’s setting and the questions the world should answer.
Use MCP `validate_world` and `create_world` on the unused project path. Verify
the active rules and zero facts before adding any requested records. Use an
existing ruleset only when the user selects one.

For an existing world, start with MCP `status`. Check the package and revision
against the request, then use MCP for discovery, reads, writes, verification and exports.
Check `types` and `describe` for the world’s rules and use fictional data.

## Hand off a complete world using u-forge-default-v1

Confirm the user intends a full GM copy including private facts. With the
host's `--export-world` grant, call `export_world` with no arguments. Give the
sender the manifest `sha256` separately. For a fresh `--import-world` grant,
call `import_world` with the trusted manifest `sha256`, **not** the package
hash. Check counts and the new revision with the response and `status`.
If the tools aren't enabled, report the required [launch mode](../../../docs/world-handoff.md);
never use `create_world`, desktop JSONL or `export_release` as a substitute.

## Read and change facts

Follow the [edit contract](../../../docs/scratch-authoring.md#update-saved-facts).
Resolve exact IDs with `find` and `node`. Page to null `next_offset` (under
`candidates` for `find`). Use context to disambiguate; ask if still uncertain.
Use fictional data, verify the package and copy the current `revision` from
`status` as `expected_revision` on writes.

- **Where does Iva live?** Report a missing Iva. Otherwise look for outgoing
  `lives_in` in `edges` and follow each place ID. No link means unrecorded.
  To save a home, check `relationship` and `targets` for a plain person → place
  pair. Report existing links. Insert missing records, then connect. Ask before
  displacing a known home unless the move is clear. Use `replace_relationship`
  for a move or change of carrier; preserve ownership and history.
- **Update Rhea's progress.** Verify objective, index, progress and threshold
  from `node`. Patch the existing value with `update_properties`; replacement
  deletes omitted fields. Keep occurrences as Events. Progress isn't a
  [completion link](../../../docs/scratch-authoring.md#link-an-event-to-one-objective).
  Check `anchored_pairs`, declared key and retirement field. Never substitute
  an index, plain edge or patch for a missing rule. Verify both ends. Keep the
  source fixed on replacement; omitted target selectors mean plain.
- **What did Mara tell Ivo?** Page [viewpoint](../../../docs/scratch-authoring.md#narrative-facts-and-viewpoint)
  as Ivo about Mara. Separate speech from public context; neither proves belief.
  Don't substitute GM notes or search. For new speech check visibility, exact
  endpoints and metadata. Use the source item key, recipient ID, fresh request
  UUID and actual words, never inferred secret text. Confirm recipient and
  wording before moving speech. For edits copy direction, both selectors and
  fact version. Supply complete reviewed metadata on update, none on unlink.

For guarded edits retain the original arguments and a fresh request UUID per
intent. Use the row's `fact_version` as `expected_fact_version`. Require
`committed`, then read back. A failed link doesn't undo inserts. For [lost
replies](../../../docs/scratch-authoring.md#lost-replies), replay receipt-backed
edits **unchanged in the same world**; otherwise inspect before retrying. Never
automatically refresh stale guards. Receipts aren't current facts.

## “Can we track who’s on duty?”

Check the current fields first. For a new field, use the requested policy
for existing people. If it’s unspecified, ask whether Iva starts off duty
or her status stays unknown.

With permission, call `start_draft` for the next version, then `edit_draft`.
To mark any top-level property, use change kind `visibility` with `object`,
`field` and `visibility` (public/private). For one source `edgeRules` entry,
use `edge_rule` with `object`, `edge_type` and its complete `declaration`.
Use the latest draft ID for `inspect_draft`, `validate_draft` and `preview_draft`.
Show the exact preview. Explain whose records would change and flag conflicts.

**Wait for explicit approval of that preview.** If declined, use `discard_draft`.
If approved, call `apply_draft` once in the same session with those draft and
preview IDs. Recheck the rules, facts and links after applying.
If the outcome is unclear, inspect the world and report what changed.
Each new apply attempt requires a fresh preview and explicit approval.

To reuse the rules elsewhere, `export_release` saves rules only, not facts.
On a separate connection to a matching world, pass the exported release’s
hash as `exported_sha256` to `start_draft`. Verify the target and get approval
for that world’s own preview.
